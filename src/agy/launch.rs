use std::env;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use super::Groups;
use super::quota::exhausted_until;
use crate::codex::without;
use crate::shared::payload::Payload;
use crate::shared::state::write_atomic;
use crate::shared::telemetry;
use crate::wrap::Launch;

pub const GUARD_VAR: &str = "STATUS_CLI_IN_AGY";
pub const FEED_VAR: &str = "STATUS_CLI_AGY_FEED";
pub const RESUME_PROMPT: &str = "Your quota has reset. Continue where you left off.";
const PROGRAM_VAR: &str = "STATUS_CLI_AGY";
const FEED_PREFIX: &str = "agy-feed-";
const RESUME_GRACE_MS: u64 = 60_000;
const ONE_SHOT_FLAGS: [&str; 7] = ["h", "help", "version", "p", "print", "prompt", "hub"];
const SUBCOMMANDS: [&str; 18] = [
    "acp",
    "agent",
    "agents",
    "changelog",
    "conversations",
    "help",
    "install",
    "login",
    "logout",
    "mcp",
    "mic-serve",
    "models",
    "plugin",
    "plugins",
    "remote-control",
    "server",
    "update",
    "usage",
];

pub fn interactive(args: &[String]) -> bool {
    let one_shot = args.iter().filter_map(|arg| flag_name(arg)).any(|flag| ONE_SHOT_FLAGS.contains(&flag));
    !one_shot && args.first().is_none_or(|first| !SUBCOMMANDS.contains(&first.as_str()))
}

fn flag_name(arg: &str) -> Option<&str> {
    let name = arg.strip_prefix('-')?.trim_start_matches('-');
    name.split('=').next()
}

pub fn command(args: &[String], shim: Option<&Path>, feed: Option<(&str, &Path)>) -> Launch {
    let mut env = vec![(GUARD_VAR.to_owned(), OsString::from("1"))];
    let mut launch_args = Vec::new();
    if let Some((key, exe)) = feed {
        env.push((FEED_VAR.to_owned(), OsString::from(key)));
        if !args.iter().any(|arg| flag_name(arg) == Some("settings")) {
            let line = shell_path(exe);
            launch_args.push("--settings".to_owned());
            launch_args.push(json!({ "statusLine": { "type": "command", "command": line } }).to_string());
        }
    }
    if let (Some(shim), Some(path)) = (shim, env::var_os("PATH"))
        && let Some(path) = without(&path, shim)
    {
        env.push(("PATH".to_owned(), path));
    }
    let program = env::var(PROGRAM_VAR).unwrap_or_else(|_| "agy".to_owned());
    launch_args.extend_from_slice(args);
    Launch { program, args: launch_args, env }
}

fn shell_path(exe: &Path) -> String {
    let path = exe.display().to_string();
    if !cfg!(windows) {
        return format!("'{}'", path.replace('\'', r"'\''"));
    }
    if !path.contains(char::is_whitespace) {
        return path;
    }
    let short = exe.parent().and_then(short_path).zip(exe.file_name()).map(|(dir, name)| dir.join(name));
    match short.map(|short| short.display().to_string()) {
        Some(short) if !short.contains(char::is_whitespace) => short,
        _ => format!("\"{path}\""),
    }
}

#[cfg(windows)]
fn short_path(path: &Path) -> Option<PathBuf> {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows_sys::Win32::Storage::FileSystem::GetShortPathNameW;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let needed = unsafe { GetShortPathNameW(wide.as_ptr(), std::ptr::null_mut(), 0) };
    if needed == 0 {
        return None;
    }
    let mut buffer = vec![0u16; needed as usize];
    let written = unsafe { GetShortPathNameW(wide.as_ptr(), buffer.as_mut_ptr(), needed) };
    (written > 0 && written < needed).then(|| OsString::from_wide(&buffer[..written as usize]).into())
}

#[cfg(not(windows))]
fn short_path(_: &Path) -> Option<PathBuf> {
    None
}

pub fn feed_file(dir: &Path, key: &str) -> Option<PathBuf> {
    (!key.is_empty() && key.chars().all(|c| c.is_ascii_digit())).then(|| dir.join(format!("{FEED_PREFIX}{key}.json")))
}

pub fn store_feed(dir: &Path, key: &str, payload: &[u8]) -> Result<(), String> {
    let file = feed_file(dir, key).ok_or_else(|| format!("invalid feed key {key:?}"))?;
    fs::create_dir_all(dir)
        .and_then(|()| write_atomic(&file, payload))
        .map_err(|err| format!("{}: {err}", file.display()))
}

pub fn waiting() -> Payload {
    Payload { product: Some("antigravity".to_owned()), ..Payload::default() }
}

pub struct Feed {
    file: PathBuf,
    stamp: Option<SystemTime>,
    latest: Option<(Payload, u64)>,
    busy: bool,
    limited: Option<(u64, u64)>,
}

impl Feed {
    pub fn new(file: PathBuf) -> Self {
        Self { file, stamp: None, latest: None, busy: false, limited: None }
    }

    pub fn read(&mut self, now: u64) -> Option<Payload> {
        let modified = fs::metadata(&self.file).and_then(|meta| meta.modified()).ok();
        if modified.is_some() && modified != self.stamp {
            self.stamp = modified;
            let parsed = telemetry::read_optional("agy.feed", &self.file).map(|bytes| {
                serde_json::from_slice::<Payload>(&bytes).map_err(|err| format!("{}: {err}", self.file.display()))
            });
            if let Some(payload) = parsed.and_then(|parsed| telemetry::logged("agy.feed", parsed)) {
                let received =
                    modified.and_then(|at| at.duration_since(UNIX_EPOCH).ok()).map_or(now, |at| at.as_millis() as u64);
                self.latest = Some((payload.validated(), received.min(now)));
            }
        }
        let (payload, received) = self.latest.as_ref()?;
        Some(aged(payload, now.saturating_sub(*received)))
    }

    pub fn resume_due(&mut self, payload: &Payload, now: u64, groups: Option<&Groups>) -> Option<u64> {
        if matches!(payload.agent_state.as_deref(), Some("working" | "tool_use")) {
            self.busy = true;
            self.limited = None;
        } else if self.busy {
            self.busy = false;
            self.limited = exhausted_until(payload, now, groups).map(|reset| (now, reset));
        }
        let (limited_at, reset) = self.limited?;
        let claimable = payload.banked_resets.as_ref().is_some_and(claimable);
        (now >= reset + RESUME_GRACE_MS && !claimable).then_some(limited_at)
    }

    pub fn remove(&self) {
        telemetry::remove("agy.feed", &self.file);
    }
}

fn aged(payload: &Payload, elapsed_ms: u64) -> Payload {
    let mut payload = payload.clone();
    for quota in payload.quota.iter_mut().flat_map(|quotas| quotas.values_mut()) {
        quota.reset_in_seconds = quota.reset_in_seconds.map(|left| (left - elapsed_ms as f64 / 1000.0).max(0.0));
    }
    payload
}

fn claimable(banked: &Value) -> bool {
    match banked {
        Value::Object(map) => map.iter().any(|(key, value)| match key.as_str() {
            "claimable" => value.as_bool() == Some(true),
            "claimable_count" => value.as_u64().is_some_and(|count| count > 0),
            _ => claimable(value),
        }),
        Value::Array(items) => items.iter().any(claimable),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shared::payload::parse;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|arg| (*arg).to_owned()).collect()
    }

    #[test]
    fn only_the_interactive_session_is_wrapped() {
        assert!(interactive(&args(&[])));
        assert!(interactive(&args(&["--model", "Gemini 3.8 Flash"])));
        assert!(interactive(&args(&["-i", "fix the build"])));
        assert!(interactive(&args(&["--prompt-interactive", "fix it"])));
        assert!(interactive(&args(&["-r", "c122ce77"])));
        assert!(!interactive(&args(&["-p", "/usage", "--output-format", "json"])));
        assert!(!interactive(&args(&["--print=hello"])));
        assert!(!interactive(&args(&["--version"])));
        assert!(!interactive(&args(&["plugin", "list"])));
        assert!(!interactive(&args(&["update"])));
        for command in ["usage", "server", "login", "logout"] {
            assert!(!interactive(&args(&[command])), "{command}");
        }
        assert!(!interactive(&args(&["--hub", "--hub-port", "0"])));
        assert!(interactive(&args(&["agentview"])));
    }

    #[test]
    fn the_wrapped_agy_runs_this_binary_as_its_status_line() {
        let exe = Path::new("/opt/status cli/status_cli");
        let launch = command(&args(&["-c"]), None, Some(("42", exe)));
        assert_eq!(launch.args[0], "--settings");
        let settings: Value = serde_json::from_str(&launch.args[1]).unwrap();
        let expected = if cfg!(windows) { "\"/opt/status cli/status_cli\"" } else { "'/opt/status cli/status_cli'" };
        assert_eq!(settings["statusLine"]["command"], expected);
        assert_eq!(launch.args[2], "-c");
        assert!(launch.env.iter().any(|(key, value)| key == FEED_VAR && value == "42"));
        let own = command(&args(&["--settings", "{}"]), None, Some(("42", exe)));
        assert_eq!(own.args, args(&["--settings", "{}"]));
        assert!(!command(&[], None, None).env.iter().any(|(key, _)| key == FEED_VAR));
        assert!(feed_file(Path::new("x"), "../evil").is_none());
    }

    #[cfg(windows)]
    #[test]
    fn a_status_line_path_with_spaces_runs_through_cmd() {
        use std::os::windows::process::CommandExt;
        let dir = env::temp_dir().join(format!("status cli {}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let script = dir.join("status_cli.cmd");
        fs::write(&script, "@echo ran").unwrap();
        let line = shell_path(&script);
        let output = std::process::Command::new("cmd").raw_arg("/c").raw_arg(&line).output().unwrap();
        fs::remove_dir_all(&dir).unwrap();
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "ran", "{line}");
        assert!(line.trim_end_matches('"').ends_with("status_cli.cmd"), "{line}");
    }

    #[test]
    fn a_stopped_turn_resumes_a_minute_after_the_spent_window_resets() {
        let now = 1_000_000;
        let payload = |state: &str, banked: &str| {
            parse(&format!(
                r#"{{"product":"antigravity","agent_state":"{state}","model":{{"display_name":"Gemini 3.8 Flash"}},
                    "quota":{{"gemini-5h":{{"remaining_fraction":0,"reset_in_seconds":600}}}}{banked}}}"#
            ))
        };
        let mut feed = Feed::new(PathBuf::from("unused"));
        let idle = payload("idle", "");
        let working = payload("working", "");
        assert_eq!(feed.resume_due(&idle, now, None), None);
        assert_eq!(feed.resume_due(&idle, now + 600_000 + RESUME_GRACE_MS, None), None);
        assert_eq!(feed.resume_due(&working, now, None), None);
        assert_eq!(feed.resume_due(&idle, now, None), None);
        assert_eq!(feed.resume_due(&idle, now + 600_000 + RESUME_GRACE_MS, None), Some(now));
        let claimable = payload("idle", r#","banked_resets":{"claimable_count":1}"#);
        assert_eq!(feed.resume_due(&claimable, now + 700_000, None), None);
        assert_eq!(feed.resume_due(&working, now + 700_000, None), None);
        assert_eq!(
            feed.resume_due(
                &parse(
                    r#"{"product":"antigravity","agent_state":"idle","quota":{"gemini-5h":{"remaining_fraction":1}}}"#
                ),
                now + 800_000,
                None
            ),
            None
        );
        assert_eq!(feed.resume_due(&idle, now + 900_000, None), None);
    }

    #[test]
    fn a_feed_ages_relative_resets_while_the_host_is_idle() {
        let payload = parse(r#"{"product":"antigravity","quota":{"gemini-5h":{"reset_in_seconds":10}}}"#);
        let aged = aged(&payload, 4_000);
        assert_eq!(aged.quota.unwrap()["gemini-5h"].reset_in_seconds, Some(6.0));
    }
}
