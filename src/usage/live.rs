use std::env;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::shared::payload::{Host, Payload};
use crate::shared::{hidden, postpone, schedule};

pub const COMMAND: &str = "usage-refresh";
pub const SOURCE: &str = "live";
pub const NO_LIVE_USAGE: &str = "STATUS_CLI_NO_LIVE_USAGE";
const EVERY_MS: u64 = 60_000;
const FAILED_MS: u64 = 5 * 60_000;
const TIMEOUT: Duration = Duration::from_secs(30);
const EXIT_GRACE: Duration = Duration::from_secs(3);

pub fn schedule_refresh(dir: &Path, host: Host, now: u64) {
    if env::var_os(NO_LIVE_USAGE).is_some() {
        return;
    }
    schedule(dir, &stamp(host), EVERY_MS, now, "usage.live", &[COMMAND, host.name()]);
}

pub fn refresh(dir: &Path, host: Host, now: u64) -> Result<String, String> {
    let fetched = match host {
        Host::Claude => crate::claude::usage::fetch(now),
        Host::Codex => codex().map(Some),
        Host::Agy => crate::agy::refresh(dir, now).map(Some),
    };
    match fetched {
        Ok(Some(payload)) => {
            super::record(dir, host, &payload, now);
            Ok(format!("{} usage refreshed", host.name()))
        }
        Ok(None) => {
            postpone(dir, &stamp(host), now + FAILED_MS, "usage.live");
            Ok(format!("{}: no subscription login to read usage from", host.name()))
        }
        Err(err) => {
            postpone(dir, &stamp(host), now + FAILED_MS, "usage.live");
            Err(err)
        }
    }
}

fn stamp(host: Host) -> String {
    format!("live-{}.stamp", host.name())
}

fn codex() -> Result<Payload, String> {
    let launch = crate::codex::command(&["app-server".to_owned()], None);
    let mut child = hidden(Command::new(&launch.program))
        .args(&launch.args)
        .envs(launch.env.iter().cloned())
        .current_dir(env::temp_dir())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|err| format!("could not start codex app-server: {err}"))?;
    let reply = ask(&mut child);
    finish(&mut child);
    codex_payload(&reply?)
}

fn ask(child: &mut Child) -> Result<Value, String> {
    let mut stdin = child.stdin.take().ok_or("codex app-server stdin unavailable")?;
    let stdout = child.stdout.take().ok_or("codex app-server stdout unavailable")?;
    let (lines, received) = mpsc::channel();
    thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if lines.send(line).is_err() {
                break;
            }
        }
    });
    let version = env!("CARGO_PKG_VERSION");
    let requests = [
        json!({"id": 1, "method": "initialize", "params": {"clientInfo": {"name": "status_cli", "version": version}}}),
        json!({"method": "initialized"}),
        json!({"id": 2, "method": "account/rateLimits/read"}),
    ];
    requests
        .iter()
        .try_for_each(|request| writeln!(stdin, "{request}"))
        .and_then(|()| stdin.flush())
        .map_err(|err| format!("codex app-server: {err}"))?;
    answer(&received, 2)
}

fn answer(lines: &Receiver<String>, id: u64) -> Result<Value, String> {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let line = lines
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|_| format!("codex app-server gave no rate limits within {}s", TIMEOUT.as_secs()))?;
        let Ok(message) = serde_json::from_str::<Value>(&line) else { continue };
        if message["id"].as_u64() != Some(id) {
            continue;
        }
        if let Some(error) = message.get("error") {
            return Err(format!("codex app-server: {}", error["message"].as_str().unwrap_or("request failed")));
        }
        return Ok(message["result"].clone());
    }
}

fn finish(child: &mut Child) {
    let started = Instant::now();
    while started.elapsed() < EXIT_GRACE {
        if !matches!(child.try_wait(), Ok(None)) {
            return;
        }
        thread::sleep(Duration::from_millis(100));
    }
    crate::shared::telemetry::logged("usage.live", child.kill().and_then(|()| child.wait()));
}

fn codex_payload(result: &Value) -> Result<Payload, String> {
    let snapshot = result["rateLimitsByLimitId"].get("codex").unwrap_or(&result["rateLimits"]);
    let window = |w: &Value| json!({"used_percent": w["usedPercent"], "window_minutes": w["windowDurationMins"], "resets_at": w["resetsAt"]});
    let limits = crate::codex::rate_limits(&json!({
        "primary": window(&snapshot["primary"]),
        "secondary": window(&snapshot["secondary"]),
    }));
    if limits.five_hour.is_none() && limits.seven_day.is_none() {
        return Err("codex app-server reported no rate limit windows".to_owned());
    }
    Ok(Payload { product: Some("codex".to_owned()), rate_limits: Some(limits), ..Payload::default() }.validated())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_limits_come_from_the_codex_bucket_of_the_app_server() {
        let result = json!({
            "rateLimits": {"primary": {"usedPercent": 90, "windowDurationMins": 300, "resetsAt": 1}},
            "rateLimitsByLimitId": {"codex": {
                "primary": {"usedPercent": 4, "windowDurationMins": 300, "resetsAt": 2_000_000_000},
                "secondary": {"usedPercent": 30, "windowDurationMins": 10080, "resetsAt": 2_000_500_000}
            }}
        });
        let limits = codex_payload(&result).unwrap().rate_limits.unwrap();
        let five = limits.five_hour.unwrap();
        assert_eq!((five.used_percentage, five.resets_at), (Some(4.0), Some(2_000_000_000.0)));
        assert_eq!(limits.seven_day.unwrap().used_percentage, Some(30.0));
        assert!(codex_payload(&json!({"rateLimits": {"primary": null}})).is_err());
    }
}
