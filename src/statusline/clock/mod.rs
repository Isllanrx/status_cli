mod process;

use std::env;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use crate::i18n::labels;
use crate::render::style::{Cell, Frame, LABEL, TRACK, VALUE, paint, title};
use crate::render::terminal::caps;
use crate::shared::payload::{Host, Payload};
use crate::shared::state::Session;
use crate::shared::telemetry;
use crate::shared::time::parse_utc_millis;

const MAX_RUN_LOGS: usize = 100;

pub fn read(payload: &Payload, session: &mut Session, now: u64) -> Option<u64> {
    let base_ms = match payload.host() {
        Host::Claude => {
            let total = payload.cost.as_ref()?.total_duration_ms?;
            in_window(total, process::ancestor_started("claude", now), now)
        }
        Host::Codex => payload.cost.as_ref()?.total_duration_ms?,
        Host::Agy => {
            payload.session_key()?;
            process::ancestor_started("agy", now)
                .or_else(|| conversation_started(payload))
                .map_or(0, |started| now.saturating_sub(started))
        }
    };
    Some(session.elapsed(base_ms))
}

fn in_window(total: u64, window_started: Option<u64>, now: u64) -> u64 {
    window_started.map_or(total, |started| total.min(now.saturating_sub(started)))
}

fn conversation_started(payload: &Payload) -> Option<u64> {
    let id = [payload.conversation_id.as_deref(), payload.session_id.as_deref()]
        .into_iter()
        .flatten()
        .find(|id| !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))?;
    let home = PathBuf::from(env::var_os("HOME").or_else(|| env::var_os("USERPROFILE"))?)
        .join(".gemini")
        .join("antigravity-cli");
    let transcript = home.join("brain").join(id).join(".system_generated").join("logs").join("transcript.jsonl");
    run_started(&home.join("log"), id)
        .or_else(|| first_created_at(&transcript))
        .or_else(|| payload.transcript_path.as_deref().and_then(|path| first_created_at(Path::new(path))))
        .or_else(|| file_created(&home.join("conversations").join(format!("{id}.db"))))
}

fn run_started(logs: &Path, id: &str) -> Option<u64> {
    let mut runs: Vec<PathBuf> = fs::read_dir(logs)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .is_some_and(|name| name.starts_with("cli-") && name.ends_with(".log"))
        })
        .collect();
    runs.sort();
    let run = runs.iter().rev().take(MAX_RUN_LOGS).find(|log| {
        telemetry::read_optional("clock.runs", log).is_some_and(|text| String::from_utf8_lossy(&text).contains(id))
    })?;
    file_created(run)
}

fn first_created_at(transcript: &Path) -> Option<u64> {
    let mut line = String::new();
    let file = telemetry::open_optional("clock.transcript", transcript)?;
    telemetry::logged("clock.transcript", BufReader::new(file).read_line(&mut line))?;
    if line.trim().is_empty() {
        return None;
    }
    let parsed =
        serde_json::from_str::<serde_json::Value>(&line).map_err(|err| format!("{}: {err}", transcript.display()));
    let record = telemetry::logged("clock.transcript", parsed)?;
    parse_utc_millis(record["created_at"].as_str()?)
}

fn file_created(path: &Path) -> Option<u64> {
    let created = fs::metadata(path).ok()?.created().ok()?;
    Some(created.duration_since(UNIX_EPOCH).ok()?.as_millis() as u64)
}

pub fn cell(ms: u64, frame: &Frame) -> Cell {
    let minutes = ms / 60_000;
    let minute_turned = (ms / 1000) % 60 == 0 && ms > 0;
    let digits = VALUE.bold();
    let colon = paint(if frame.odd_second() { TRACK } else { digits }, ':');
    let minutes_style = if minute_turned { digits.underline() } else { digits };
    let days = minutes / (24 * 60);
    let days = if days > 0 { paint(digits, format_args!("{days}d ")) } else { String::new() };
    let body = format!(
        "{days}{}{colon}{}{}",
        paint(digits, format_args!("{:02}", minutes / 60 % 24)),
        paint(minutes_style, format_args!("{:02}", minutes % 60)),
        paint(VALUE, format_args!(":{:02}", (ms / 1000) % 60)),
    );
    Cell { icon: caps().icons.timer(frame.now), head: paint(LABEL, title(labels().time)), body }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::style::strip;

    #[test]
    fn renders_animated_hh_mm() {
        let frame = Frame { now: 1_000, bar_width: 0, tight: false };
        let flat = |cell: Cell| strip(&format!("{} {}", cell.head, cell.body));
        assert_eq!(flat(cell(3_900_000, &frame)), "Tempo 01:05:00");
        assert_eq!(flat(cell(59_000, &Frame { tight: true, ..frame })), "Tempo 00:00:59");
        assert_eq!(flat(cell(86_399_000, &frame)), "Tempo 23:59:59");
        assert_eq!(flat(cell(2 * 86_400_000 + 12_324_000, &frame)), "Tempo 2d 03:25:24");
    }

    #[test]
    fn claude_counts_a_resumed_session_from_its_window() {
        let now = 10_000_000_000;
        assert_eq!(in_window(352_337_000, Some(now - 360_000), now), 360_000);
        assert_eq!(in_window(5_000, Some(now - 60_000), now), 5_000);
        assert_eq!(in_window(7_000, None, now), 7_000);
    }

    #[test]
    fn underlines_minutes_on_the_second_they_turn() {
        let frame = Frame { now: 0, bar_width: 0, tight: true };
        let digits = VALUE.bold();
        let tail = |style, minutes, seconds| format!("{}{}", paint(style, minutes), paint(VALUE, seconds));
        assert!(cell(120_000, &frame).body.ends_with(&tail(digits.underline(), "02", ":00")));
        assert!(cell(121_000, &frame).body.ends_with(&tail(digits, "02", ":01")));
    }
}
