use std::fs;
use std::io::{ErrorKind, Write};
use std::process::{Command, Stdio};

use serde_json::Value;

use crate::shared::hidden;
use crate::shared::payload::{Payload, RateLimits, Window};
use crate::shared::time::parse_utc_millis;

const URL: &str = "https://api.anthropic.com/api/oauth/usage";
const BETA: &str = "oauth-2025-04-20";
const MAX_SECONDS: &str = "15";
const CREDENTIALS: &str = ".credentials.json";
const TOKEN_CHARS: &[u8] = b"-._~+/=";

const WRITE_OUT: &str = "\\n%{http_code} %header{retry-after}";

#[derive(Debug, PartialEq)]
pub struct Failure {
    pub message: String,
    pub retry_after_ms: Option<u64>,
}

impl From<String> for Failure {
    fn from(message: String) -> Self {
        Failure { message, retry_after_ms: None }
    }
}

pub fn fetch(now: u64) -> Result<Option<Payload>, Failure> {
    let Some(token) = token(now)? else { return Ok(None) };
    Ok(Some(parse(response(&request(&token)?)?)?))
}

fn token(now: u64) -> Result<Option<String>, String> {
    let Some(path) = super::user_dir().map(|dir| dir.join(CREDENTIALS)) else { return Ok(None) };
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(format!("{}: {err}", path.display())),
    };
    let value: Value =
        serde_json::from_slice(&bytes).map_err(|_| format!("{}: unreadable Claude Code login", path.display()))?;
    usable(&value["claudeAiOauth"], now)
}

fn usable(oauth: &Value, now: u64) -> Result<Option<String>, String> {
    let Some(token) = oauth["accessToken"].as_str() else { return Ok(None) };
    if oauth["expiresAt"].as_u64().is_some_and(|at| at <= now) {
        return Ok(None);
    }
    if token.is_empty() || !token.bytes().all(|b| b.is_ascii_alphanumeric() || TOKEN_CHARS.contains(&b)) {
        return Err("the Claude Code login token has an unexpected format".to_owned());
    }
    Ok(Some(token.to_owned()))
}

fn request(token: &str) -> Result<Vec<u8>, String> {
    let mut child = hidden(Command::new("curl"))
        .args(["--silent", "--show-error", "--proto", "=https", "--max-redirs", "0"])
        .args(["--max-time", MAX_SECONDS, "--write-out", WRITE_OUT, "--config", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| format!("curl is required to read Claude usage: {err}"))?;
    let config = format!(
        "url = \"{URL}\"\nheader = \"Authorization: Bearer {token}\"\nheader = \"anthropic-beta: {BETA}\"\n\
         header = \"User-Agent: status_cli/{}\"\n",
        env!("CARGO_PKG_VERSION")
    );
    let sent = child
        .stdin
        .take()
        .ok_or_else(|| "curl stdin unavailable".to_owned())
        .and_then(|mut stdin| stdin.write_all(config.as_bytes()).map_err(|err| format!("curl: {err}")));
    let out = child.wait_with_output().map_err(|err| format!("curl: {err}"))?;
    sent?;
    if !out.status.success() {
        return Err(format!("Claude usage request failed: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(out.stdout)
}

fn response(output: &[u8]) -> Result<&[u8], Failure> {
    let split =
        output.iter().rposition(|byte| *byte == b'\n').ok_or_else(|| "curl reported no HTTP status".to_owned())?;
    let trailer = String::from_utf8_lossy(&output[split + 1..]);
    let (status, retry_after) = trailer.split_once(' ').unwrap_or((&trailer, ""));
    if status.len() == 3 && status.starts_with('2') {
        return Ok(&output[..split]);
    }
    Err(Failure {
        message: format!("Claude usage request failed: HTTP {status}"),
        retry_after_ms: retry_after.trim().parse::<u64>().ok().map(|seconds| seconds.saturating_mul(1000)),
    })
}

fn parse(body: &[u8]) -> Result<Payload, String> {
    let value: Value = serde_json::from_slice(body).map_err(|err| format!("unreadable Claude usage: {err}"))?;
    let window = |key: &str| {
        let window = &value[key];
        let used = window["utilization"].as_f64().filter(|used| used.is_finite())?.clamp(0.0, 100.0);
        let resets_at = match window["resets_at"].as_str() {
            Some(at) => parse_utc_millis(at)? as f64 / 1000.0,
            None => 0.0,
        };
        Some(Window { used_percentage: Some(used), resets_at: Some(resets_at), window_minutes: None })
    };
    let limits = RateLimits { five_hour: window("five_hour"), seven_day: window("seven_day") };
    if limits.five_hour.is_none() && limits.seven_day.is_none() {
        return Err("Claude usage has no five_hour or seven_day window".to_owned());
    }
    Ok(Payload { rate_limits: Some(limits), ..Payload::default() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reads_both_windows_and_marks_an_unstarted_one() {
        let body = br#"{"five_hour":{"utilization":12.0,"resets_at":"2026-12-02T18:30:00.123456+00:00"},
                        "seven_day":{"utilization":0.0,"resets_at":null},"seven_day_opus":null}"#;
        let limits = parse(body).unwrap().rate_limits.unwrap();
        let five = limits.five_hour.unwrap();
        assert_eq!((five.used_percentage, five.resets_at), (Some(12.0), Some(1_796_236_200.0)));
        let week = limits.seven_day.unwrap();
        assert_eq!((week.used_percentage, week.resets_at), (Some(0.0), Some(0.0)));
        assert!(parse(br#"{"error":"x"}"#).is_err());
    }

    #[test]
    fn a_refused_request_keeps_its_status_and_retry_after() {
        assert_eq!(response(b"{\n}\n200 "), Ok(&b"{\n}"[..]));
        let limited = response(b"{}\n429 30").unwrap_err();
        assert_eq!(limited.retry_after_ms, Some(30_000));
        assert!(limited.message.ends_with("HTTP 429"));
        let dated = response(b"\n503 Wed, 21 Oct 2026 07:28:00 GMT").unwrap_err();
        assert_eq!(dated.retry_after_ms, None);
        assert!(response(b"").is_err());
    }

    #[test]
    fn only_a_live_well_formed_token_is_used() {
        let oauth = |token: &str, expires: u64| json!({"accessToken": token, "expiresAt": expires});
        assert_eq!(usable(&oauth("sk-ant-oat01-Ab_9", 2_000), 1_000), Ok(Some("sk-ant-oat01-Ab_9".to_owned())));
        assert_eq!(usable(&oauth("sk-ant-oat01-Ab_9", 1_000), 1_000), Ok(None));
        assert!(usable(&oauth("bad\"\nurl = \"http://evil", 2_000), 1_000).is_err());
        assert_eq!(usable(&json!({}), 1_000), Ok(None));
    }
}
