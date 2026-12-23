mod launch;
mod sessions;
mod turn;
mod window;

pub use launch::{GUARD_VAR, SHIM_VAR, command, installed_status_cli, interactive, without};
pub use sessions::same_dir;

use std::env;
use std::error::Error;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde_json::Value;

use crate::shared::payload::{ContextWindow, Cost, Effort, Model, Payload, RateLimits, Window};
use crate::shared::telemetry;
use crate::shared::time::parse_utc_millis;

const TAIL_BYTES: u64 = 256 * 1024;
const RESCAN_MS: u64 = 5_000;

const CONTEXT_BASELINE_TOKENS: f64 = 12_000.0;
const DAY_MINUTES: u64 = 1_440;
const LAUNCH_RESCAN_MS: u64 = 1_000;
const RESUME_GRACE_MS: u64 = 60_000;
pub const RESUME_PROMPT: &str = "Your usage limit has reset. Continue where you left off.";
pub const NO_AUTO_RESUME_VAR: &str = "STATUS_CLI_NO_AUTO_RESUME";

#[derive(Default)]
pub struct Reader {
    home: Option<PathBuf>,
    launch: Option<(u64, PathBuf)>,
    pending: Option<Payload>,
    file: Option<PathBuf>,
    settled: bool,
    scanned_at: u64,
    stamp: Option<(u64, SystemTime)>,
    parsed: Option<(Payload, Option<u64>)>,
    turns: turn::Turns,
}

impl Reader {
    pub fn latest() -> Self {
        Self { home: codex_home(), ..Self::default() }
    }

    pub fn for_launch(since: u64, cwd: PathBuf) -> Self {
        Self { home: codex_home(), launch: Some((since, cwd)), ..Self::default() }
    }

    pub fn read(&mut self, now: u64) -> Result<Payload, Box<dyn Error>> {
        let missing = self.file.as_deref().is_none_or(|file| !file.exists());
        let interval = if self.launch.is_some() { LAUNCH_RESCAN_MS } else { RESCAN_MS };
        let due = self.scanned_at == 0 || now.saturating_sub(self.scanned_at) >= interval;
        if due && (missing || !self.settled || self.launch.is_none()) {
            let root = self.home.as_deref().ok_or("Codex home directory not found")?.join("sessions");
            let file = match &self.launch {
                Some((since, cwd)) => {
                    let found = sessions::launched(&root, *since, cwd);
                    self.settled = found.as_ref().is_some_and(|(_, fresh)| *fresh);
                    found.map(|(path, _)| path)
                }
                None => sessions::latest(&root),
            };
            if file != self.file {
                self.parsed = None;
                self.file = file;
            }
            self.scanned_at = now;
        }
        let Some(file) = self.file.as_deref() else {
            let (Some((since, _)), Some(home)) = (&self.launch, &self.home) else {
                return Err("no Codex session found".into());
            };
            let mut payload = self.pending.get_or_insert_with(|| before_first_message(home)).clone();
            payload.cost = Some(Cost { total_duration_ms: Some(now.saturating_sub(*since)) });
            return Ok(payload);
        };
        let metadata = fs::metadata(file)?;
        let stamp = Some((metadata.len(), metadata.modified()?));
        if self.stamp != stamp || self.parsed.is_none() {
            let meta = sessions::meta(file);
            let mut payload = parse(file, &mut self.turns)?;
            payload.session_id = meta.as_ref().and_then(|meta| meta.id.clone());
            self.parsed = Some((payload, meta.and_then(|meta| meta.started)));
            self.stamp = stamp;
        }
        let (payload, started) = self.parsed.as_ref().ok_or("no Codex session found")?;
        let mut payload = payload.clone();
        let opened = self.launch.as_ref().map(|(since, _)| *since);
        let started = started.iter().copied().chain(opened).max();
        payload.cost = started.map(|started| Cost { total_duration_ms: Some(now.saturating_sub(started)) });
        Ok(payload)
    }
}

pub fn parse_session(file: &Path) -> Result<Payload, Box<dyn Error>> {
    parse(file, &mut turn::Turns::default())
}

fn parse(file: &Path, turns: &mut turn::Turns) -> Result<Payload, Box<dyn Error>> {
    let mut payload = Payload { product: Some("codex".to_owned()), ..Payload::default() };
    let mut tokens = None;
    let mut turn_seen = false;
    for record in tail_records(file)?.iter().rev() {
        let body = &record["payload"];
        match (record["type"].as_str(), body["type"].as_str()) {
            (Some("event_msg"), Some("task_started" | "turn_started" | "turn_aborted")) => turn_seen = true,
            (Some("event_msg"), Some("task_complete" | "turn_complete")) if !turn_seen => {
                turn_seen = true;
                if body["error"]["codex_error_info"] == "usage_limit_exceeded" {
                    payload.usage_limited_at = record["timestamp"].as_str().and_then(parse_utc_millis);
                }
            }
            (Some("turn_context"), _) if payload.model.is_none() => apply_turn(&mut payload, body),
            (Some("event_msg"), Some("thread_settings_applied")) if payload.model.is_none() => {
                apply_turn(&mut payload, &body["thread_settings"])
            }
            (Some("event_msg"), Some("token_count")) => {
                let limits = &body["rate_limits"];
                if payload.rate_limits.is_none()
                    && limits.is_object()
                    && matches!(limits["limit_id"].as_str(), None | Some("codex"))
                {
                    payload.rate_limits = Some(rate_limits(limits));
                }
                let info = &body["info"];
                if tokens.is_none() && info.is_object() {
                    tokens = Some((
                        info["last_token_usage"]["total_tokens"].as_f64(),
                        info["model_context_window"].as_f64(),
                    ));
                }
            }
            _ => {}
        }
        if payload.model.is_some() && payload.rate_limits.is_some() && tokens.is_some() && turn_seen {
            break;
        }
    }
    if payload.model.is_none()
        && let Some(body) = turns.latest(file)
    {
        apply_turn(&mut payload, body);
    }
    if let Some((used, size)) = tokens {
        let model = payload.model.as_ref().and_then(|m| m.id.as_deref());
        let size = size.or_else(|| window::usable(&codex_home()?, model?));
        payload.context_window = Some(context(used, size));
    }
    Ok(payload)
}

fn apply_turn(payload: &mut Payload, body: &Value) {
    payload.model = body["model"].as_str().map(|model| Model {
        id: Some(model.to_owned()),
        display_name: Some(model.to_owned()),
        effort: None,
    });
    let effort = body["effort"].as_str().or_else(|| body["reasoning_effort"].as_str());
    payload.effort = effort.map(|level| Effort { level: level.to_owned() });
}

pub fn resume_due(payload: &Payload, now: u64) -> Option<u64> {
    let limited_at = payload.usage_limited_at?;
    let limits = payload.rate_limits.as_ref()?;
    let windows: Vec<(f64, u64)> = [&limits.five_hour, &limits.seven_day]
        .into_iter()
        .flatten()
        .filter_map(|w| Some((w.used_percentage?, (w.resets_at? * 1000.0) as u64)))
        .filter(|(_, at)| *at > limited_at)
        .collect();
    let blocked = windows.iter().filter(|(used, _)| *used >= 100.0).map(|(_, at)| *at).max();
    let reset = blocked.or_else(|| windows.iter().map(|(_, at)| *at).min())?;
    (now >= reset + RESUME_GRACE_MS).then_some(limited_at)
}

pub fn rate_limits(limits: &Value) -> RateLimits {
    let mut out = RateLimits::default();
    for (key, primary) in [("primary", true), ("secondary", false)] {
        let Some(mut window) = window(&limits[key]) else { continue };
        window.window_minutes = limits[key]["window_minutes"].as_u64();
        let short = window.window_minutes.map_or(primary, |minutes| minutes <= DAY_MINUTES);
        if short {
            out.five_hour = Some(window);
        } else {
            out.seven_day = Some(window);
        }
    }
    out
}

fn context(used: Option<f64>, size: Option<f64>) -> ContextWindow {
    let used_percentage = used.zip(size).and_then(|(used, size)| {
        let effective = size - CONTEXT_BASELINE_TOKENS;
        let remaining = (effective - (used - CONTEXT_BASELINE_TOKENS).max(0.0)) / effective;
        (effective > 0.0).then(|| (1.0 - remaining.clamp(0.0, 1.0)) * 100.0)
    });
    ContextWindow { used_percentage, context_window_size: size, ..ContextWindow::default() }
}

fn codex_home() -> Option<PathBuf> {
    env::var_os("CODEX_HOME").map(PathBuf::from).or_else(|| {
        let user = env::var_os("HOME").or_else(|| env::var_os("USERPROFILE"))?;
        Some(PathBuf::from(user).join(".codex"))
    })
}

fn configured_model(home: &Path) -> Option<(String, Option<String>)> {
    let path = home.join("config.toml");
    let text = String::from_utf8_lossy(&telemetry::read_optional("codex.config", &path)?).into_owned();
    let parsed = text.parse::<toml_edit::DocumentMut>().map_err(|err| format!("{}: {err}", path.display()));
    let config = telemetry::logged("codex.config", parsed)?;
    let model = config.get("model")?.as_str()?.to_owned();
    Some((model, config.get("model_reasoning_effort").and_then(|e| e.as_str()).map(str::to_owned)))
}

fn before_first_message(home: &Path) -> Payload {
    let mut payload = sessions::latest(&home.join("sessions"))
        .and_then(|file| {
            telemetry::logged("codex.session", parse_session(&file).map_err(|err| format!("{}: {err}", file.display())))
        })
        .unwrap_or_else(|| Payload { product: Some("codex".to_owned()), ..Payload::default() });
    payload.context_window = None;
    if let Some((model, effort)) = configured_model(home) {
        payload.model = Some(Model { id: Some(model.clone()), display_name: Some(model), effort: None });
        payload.effort = effort.map(|level| Effort { level });
    }
    payload
}

fn tail_records(file: &Path) -> Result<Vec<Value>, Box<dyn Error>> {
    let mut handle = File::open(file)?;
    let start = handle.metadata()?.len().saturating_sub(TAIL_BYTES);
    handle.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    handle.read_to_end(&mut bytes)?;
    let text = String::from_utf8_lossy(&bytes);
    let mut lines = text.lines();
    if start > 0 {
        lines.next();
    }
    let records: Vec<Option<Value>> = lines.map(|line| serde_json::from_str(line).ok()).collect();
    let broken = records.iter().rev().skip(1).filter(|record| record.is_none()).count();
    if broken > 0 {
        telemetry::error("codex.rollout", format_args!("{}: {broken} unreadable lines", file.display()));
    }
    Ok(records.into_iter().flatten().collect())
}

fn window(value: &Value) -> Option<Window> {
    let used = value["used_percent"].as_f64()?;
    Some(Window { used_percentage: Some(used), resets_at: value["resets_at"].as_f64(), window_minutes: None })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_turn_stopped_by_the_usage_limit_resumes_after_the_reset() {
        let dir = std::env::temp_dir().join(format!("status_cli-codex-limit-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("rollout.jsonl");
        let started = r#"{"timestamp":"2026-11-30T12:00:00.000Z","type":"event_msg","payload":{"type":"task_started","turn_id":"t"}}"#;
        let mut lines = vec![
            started,
            r#"{"timestamp":"2026-11-30T12:00:01.000Z","type":"event_msg","payload":{"type":"token_count","info":null,"rate_limits":{"primary":{"used_percent":100.0,"window_minutes":300,"resets_at":1796090400},"secondary":{"used_percent":40.0,"window_minutes":10080,"resets_at":1796600000}}}}"#,
            r#"{"timestamp":"2026-11-30T12:00:01.500Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"t","error":{"message":"You've hit your usage limit.","codex_error_info":"usage_limit_exceeded"}}}"#,
        ];
        fs::write(&file, lines.join("\n") + "\n").unwrap();
        let payload = parse_session(&file).unwrap().validated();
        let limited = parse_utc_millis("2026-11-30T12:00:01.500Z");
        assert_eq!(payload.usage_limited_at, limited);
        assert_eq!(resume_due(&payload, 1_796_090_400_000), None);
        assert_eq!(resume_due(&payload, 1_796_090_400_000 + RESUME_GRACE_MS), limited);
        lines.push(started);
        fs::write(&file, lines.join("\n") + "\n").unwrap();
        assert_eq!(parse_session(&file).unwrap().usage_limited_at, None);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_model_switch_shows_before_the_next_turn() {
        let dir = std::env::temp_dir().join(format!("status_cli-codex-switch-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("rollout.jsonl");
        let lines = [
            r#"{"type":"turn_context","payload":{"model":"gpt-a","effort":"medium"}}"#,
            r#"{"type":"event_msg","payload":{"type":"thread_settings_applied","thread_settings":{"model":"gpt-b","reasoning_effort":"xhigh"}}}"#,
        ];
        fs::write(&file, lines.join("\n") + "\n").unwrap();
        let payload = parse_session(&file).unwrap();
        assert_eq!(payload.model.and_then(|m| m.display_name).as_deref(), Some("gpt-b"));
        assert_eq!(payload.effort.map(|e| e.level).as_deref(), Some("xhigh"));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn launch_shows_the_configured_model_and_account_limits_before_the_first_message() {
        let home = std::env::temp_dir().join(format!("status_cli-codex-pending-{}", std::process::id()));
        let day = home.join("sessions").join("2026").join("10").join("07");
        fs::create_dir_all(&day).unwrap();
        fs::write(home.join("config.toml"), "model = \"gpt-6-luna\"\nmodel_reasoning_effort = \"high\"\n").unwrap();
        let previous = r#"{"type":"event_msg","payload":{"type":"token_count","info":{"model_context_window":100,"last_token_usage":{"total_tokens":90}},"rate_limits":{"primary":{"used_percent":12.0,"window_minutes":300}}}}"#;
        fs::write(day.join("rollout-old.jsonl"), previous).unwrap();
        let since = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_millis() as u64 + 3_600_000;
        let mut reader = Reader { home: Some(home.clone()), launch: Some((since, home.clone())), ..Reader::default() };
        let payload = reader.read(since + 61_000).unwrap();
        assert_eq!(payload.model.and_then(|m| m.display_name).as_deref(), Some("gpt-6-luna"));
        assert_eq!(payload.effort.map(|e| e.level).as_deref(), Some("high"));
        assert_eq!(payload.rate_limits.and_then(|l| l.five_hour).and_then(|w| w.used_percentage), Some(12.0));
        assert!(payload.context_window.is_none());
        assert_eq!(payload.cost.and_then(|c| c.total_duration_ms), Some(61_000));
        fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn windows_are_labelled_by_their_length() {
        let limits = serde_json::json!({
            "primary": {"used_percent": 70.0, "window_minutes": 10080, "resets_at": 1},
            "secondary": {"used_percent": 5.0, "window_minutes": 300, "resets_at": 2}
        });
        let out = rate_limits(&limits);
        assert_eq!(out.five_hour.unwrap().used_percentage, Some(5.0));
        assert_eq!(out.seven_day.unwrap().used_percentage, Some(70.0));
    }

    #[test]
    fn context_matches_the_codex_formula() {
        assert_eq!(context(Some(50_000.0), Some(200_000.0)).used_percentage.map(f64::round), Some(20.0));
        assert_eq!(context(Some(8_000.0), Some(258_400.0)).used_percentage, Some(0.0));
    }

    #[test]
    fn only_codex_limits_are_used() {
        let dir = std::env::temp_dir().join(format!("status_cli-codex-unit-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("rollout.jsonl");
        let lines = [
            r#"{"type":"event_msg","payload":{"type":"token_count","info":null,"rate_limits":{"limit_id":"codex","primary":{"used_percent":40.0,"window_minutes":300}}}}"#,
            r#"{"type":"event_msg","payload":{"type":"token_count","info":null,"rate_limits":{"limit_id":"codex_other","primary":{"used_percent":99.0,"window_minutes":300}}}}"#,
        ];
        fs::write(&file, lines.join("\n")).unwrap();
        let payload = parse_session(&file).unwrap();
        assert_eq!(payload.rate_limits.unwrap().five_hour.unwrap().used_percentage, Some(40.0));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn missing_limits_stay_absent() {
        assert!(window(&serde_json::json!(null)).is_none());
        assert_eq!(
            window(&serde_json::json!({"used_percent": 4.0, "resets_at": 10})).unwrap().used_percentage,
            Some(4.0)
        );
    }
}
