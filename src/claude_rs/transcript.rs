use std::error::Error;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::claude::canonical;
use crate::render::style::capitalize;
use crate::shared::payload::{ContextWindow, Effort, Model, Payload};
use crate::shared::telemetry;
use crate::shared::time::parse_utc_millis;

const TAIL_BYTES: u64 = 256 * 1024;
const HEAD_BYTES: u64 = 64 * 1024;
const DEFAULT_WINDOW: f64 = 200_000.0;
const LONG_WINDOW: f64 = 1_000_000.0;
const NATIVE_LONG: [&str; 6] =
    ["claude-opus-5", "claude-sonnet-5", "claude-fable-", "claude-haiku-5-5", "claude-opus-4-7", "claude-opus-4-8"];
const SDK_ENTRYPOINT: &str = "sdk-ts";
const SYNTHETIC_MODEL: &str = "<synthetic>";
const FAMILIES: [&str; 4] = ["opus", "sonnet", "haiku", "fable"];
const INPUT_KEYS: [&str; 3] = ["input_tokens", "cache_creation_input_tokens", "cache_read_input_tokens"];
pub const PRODUCT: &str = "claude-rs";

#[derive(Clone)]
pub struct Transcript {
    pub cwd: Option<PathBuf>,
    pub sdk: bool,
    pub started: Option<u64>,
    pub payload: Payload,
}

pub fn read(file: &Path) -> Result<Transcript, Box<dyn Error>> {
    let mut handle = File::open(file)?;
    let len = handle.metadata()?.len();
    let mut head = Vec::new();
    (&mut handle).take(HEAD_BYTES).read_to_end(&mut head)?;
    let start = len.saturating_sub(TAIL_BYTES);
    handle.seek(SeekFrom::Start(start))?;
    let mut tail = Vec::new();
    handle.read_to_end(&mut tail)?;
    let text = String::from_utf8_lossy(&tail);
    let mut lines = text.lines();
    if start > 0 {
        lines.next();
    }
    let records: Vec<Option<Value>> = lines.map(|line| serde_json::from_str(line).ok()).collect();
    let broken = records.iter().rev().skip(1).filter(|record| record.is_none()).count();
    if broken > 0 {
        telemetry::error("claude_rs.transcript", format_args!("{}: {broken} unreadable lines", file.display()));
    }
    let records: Vec<Value> = records.into_iter().flatten().collect();
    let first = String::from_utf8_lossy(&head).lines().next().and_then(|line| serde_json::from_str::<Value>(line).ok());
    Ok(parse(&records, first.as_ref()))
}

fn parse(records: &[Value], first: Option<&Value>) -> Transcript {
    let owner = records.iter().rev().find(|record| record["entrypoint"].is_string());
    let mut payload = turn(records.iter().rev().find(|record| is_main_turn(record)));
    payload.session_id = records.iter().rev().find_map(|record| record["sessionId"].as_str()).map(str::to_owned);
    Transcript {
        cwd: owner.and_then(|record| record["cwd"].as_str()).map(PathBuf::from),
        sdk: owner.is_some_and(|record| record["entrypoint"] == SDK_ENTRYPOINT),
        started: first.and_then(|record| record["timestamp"].as_str()).and_then(parse_utc_millis),
        payload,
    }
}

fn is_main_turn(record: &Value) -> bool {
    record["type"] == "assistant"
        && record["isSidechain"] != true
        && record["message"]["model"].as_str().is_some_and(|model| model != SYNTHETIC_MODEL)
}

fn turn(record: Option<&Value>) -> Payload {
    let mut payload = Payload { product: Some(PRODUCT.to_owned()), ..Payload::default() };
    let Some(record) = record else { return payload };
    let id = record["message"]["model"].as_str();
    payload.model = id.map(model);
    payload.effort = record["effort"].as_str().map(|level| Effort { level: level.to_owned() });
    let usage = &record["message"]["usage"];
    let counts: Vec<f64> = INPUT_KEYS.iter().filter_map(|key| usage[*key].as_f64()).collect();
    let requested = [id, record["requestedModel"].as_str()];
    let long = requested.into_iter().flatten().any(|m| m.to_lowercase().contains("[1m]"))
        || (!std::env::var("CLAUDE_CODE_DISABLE_1M_CONTEXT").is_ok_and(|value| crate::claude::truthy(&value))
            && id.is_some_and(native_long));
    let size = if long { LONG_WINDOW } else { DEFAULT_WINDOW };
    let used = (!counts.is_empty()).then(|| counts.iter().sum::<f64>() / size * 100.0);
    payload.context_window =
        Some(ContextWindow { used_percentage: used, context_window_size: Some(size), ..ContextWindow::default() });
    payload
}

fn native_long(id: &str) -> bool {
    let id = id.to_ascii_lowercase();
    NATIVE_LONG.iter().any(|prefix| id.starts_with(prefix))
}

pub fn model(id: &str) -> Model {
    Model { id: Some(id.to_owned()), display_name: Some(display_name(id)), effort: None }
}

fn display_name(id: &str) -> String {
    let canonical = canonical(id);
    let parts: Vec<&str> = canonical.strip_prefix("claude-").unwrap_or(&canonical).split('-').collect();
    let Some(family) = parts.iter().find(|part| FAMILIES.contains(part)) else { return id.trim().to_owned() };
    let version: Vec<&str> =
        parts.iter().copied().filter(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit())).collect();
    if version.is_empty() { capitalize(family) } else { format!("{} {}", capitalize(family), version.join(".")) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;

    fn assistant(model: &str, sidechain: bool, input: u64) -> Value {
        json!({"type": "assistant", "entrypoint": "sdk-ts", "cwd": "/work", "sessionId": "s-1",
               "isSidechain": sidechain, "effort": "medium", "requestedModel": model,
               "message": {"model": model, "usage": {"input_tokens": input, "cache_creation_input_tokens": 1000,
                           "cache_read_input_tokens": 9000, "output_tokens": 500}}})
    }

    #[test]
    fn model_ids_read_like_the_claude_code_display_name() {
        for (id, name) in [
            ("claude-opus-5-5", "Opus 5.5"),
            ("claude-haiku-5-5", "Haiku 5.5"),
            ("claude-opus-5-5[1m]", "Opus 5.5"),
            ("claude-haiku-4-5-20251001", "Haiku 4.5"),
            ("claude-3-5-sonnet-20241022", "Sonnet 3.5"),
            ("opus", "Opus"),
            ("gpt-oss-120b", "gpt-oss-120b"),
        ] {
            assert_eq!(display_name(id), name, "{id}");
        }
    }

    #[test]
    fn the_latest_main_turn_sets_model_effort_and_context() {
        let records = [
            json!({"type": "queue-operation", "timestamp": "2026-12-04T19:29:43.794Z", "sessionId": "s-1"}),
            assistant("claude-opus-5-5", false, 10_000),
            assistant("claude-haiku-5-5", true, 90_000),
            json!({"type": "assistant", "isSidechain": false, "message": {"model": "<synthetic>", "usage": {}}}),
            json!({"type": "cost-state", "sessionId": "s-1"}),
        ];
        let transcript = parse(&records, Some(&records[0]));
        let payload = transcript.payload;
        assert!(transcript.sdk);
        assert_eq!(transcript.cwd, Some(PathBuf::from("/work")));
        assert_eq!(transcript.started, parse_utc_millis("2026-12-04T19:29:43.794Z"));
        assert_eq!(payload.session_id.as_deref(), Some("s-1"));
        assert_eq!(payload.model.and_then(|m| m.display_name).as_deref(), Some("Opus 5.5"));
        assert_eq!(payload.effort.map(|e| e.level).as_deref(), Some("medium"));
        let context = payload.context_window.unwrap();
        assert_eq!((context.used_percentage, context.context_window_size), (Some(2.0), Some(1_000_000.0)));
    }

    #[test]
    fn an_older_model_keeps_the_standard_window() {
        let context = parse(&[assistant("claude-sonnet-4-5", false, 10_000)], None).payload.context_window.unwrap();
        assert_eq!((context.used_percentage, context.context_window_size), (Some(10.0), Some(200_000.0)));
    }

    #[test]
    fn a_1m_request_measures_against_the_long_window() {
        let mut record = assistant("claude-opus-5-5", false, 90_000);
        record["requestedModel"] = json!("claude-opus-5-5[1m]");
        let context = parse(&[record], None).payload.context_window.unwrap();
        assert_eq!((context.used_percentage, context.context_window_size), (Some(10.0), Some(1_000_000.0)));
    }

    #[test]
    fn a_cli_session_is_not_taken_for_claude_rs() {
        let mut record = assistant("claude-opus-5-5", false, 1);
        record["entrypoint"] = json!("cli");
        assert!(!parse(&[record], None).sdk);
        let transcript = parse(&[json!({"type": "queue-operation", "sessionId": "s"})], None);
        assert!(!transcript.sdk && transcript.payload.model.is_none() && transcript.payload.context_window.is_none());
    }

    #[test]
    fn reads_the_tail_and_the_first_timestamp_from_disk() {
        let dir = std::env::temp_dir().join(format!("status_cli-claude_rs-transcript-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("s-1.jsonl");
        let first = r#"{"type":"queue-operation","timestamp":"2026-12-04T19:29:43.794Z","sessionId":"s-1"}"#;
        let filler =
            format!(r#"{{"type":"attachment","entrypoint":"sdk-ts","cwd":"/old","pad":"{}"}}"#, "x".repeat(4096));
        let mut lines = vec![first.to_owned()];
        lines.extend(std::iter::repeat_n(filler, 80));
        lines.push(assistant("claude-haiku-5-5", false, 10_000).to_string());
        fs::write(&file, lines.join("\n") + "\n").unwrap();
        let transcript = read(&file).unwrap();
        assert_eq!(transcript.started, parse_utc_millis("2026-12-04T19:29:43.794Z"));
        assert_eq!(transcript.cwd, Some(PathBuf::from("/work")));
        assert_eq!(transcript.payload.model.and_then(|m| m.display_name).as_deref(), Some("Haiku 5.5"));
        fs::remove_dir_all(&dir).unwrap();
    }
}
