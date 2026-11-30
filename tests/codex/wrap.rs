use std::io::{Read, Write};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use crate::common::*;
use portable_pty::{CommandBuilder, PtySize, native_pty_system};

#[test]
fn wraps_the_child_and_keeps_the_last_two_rows_for_the_status() {
    let temp = TempDir::new();
    let pair = native_pty_system().openpty(PtySize { rows: 24, cols: 100, pixel_width: 0, pixel_height: 0 }).unwrap();
    let mut command = CommandBuilder::new(env!("CARGO_BIN_EXE_status_cli"));
    command.arg("codex");
    if cfg!(windows) {
        command.env("STATUS_CLI_CODEX", "cmd");
        command.args(["/d", "/c", "echo READY& ping -n 2 127.0.0.1 >nul& exit /b 3"]);
    } else {
        command.env("STATUS_CLI_CODEX", "sh");
        command.args(["-c", "printf READY; sleep 1; exit 3"]);
    }
    command.env("CODEX_HOME", &temp.0);
    command.env("XDG_RUNTIME_DIR", &temp.0);
    command.env("NO_COLOR", "1");
    command.env("STATUS_CLI_LANG", "pt");
    let mut child = pair.slave.spawn_command(command).unwrap();
    drop(pair.slave);

    let mut reader = pair.master.try_clone_reader().unwrap();
    let mut terminal = pair.master.take_writer().unwrap();
    let (sender, received) = mpsc::channel();
    thread::spawn(move || {
        let mut output = Vec::new();
        let mut buffer = [0u8; 4096];
        while let Ok(read @ 1..) = reader.read(&mut buffer) {
            if buffer[..read].windows(4).any(|window| window == b"[6n") {
                let _ = terminal.write_all(b"[1;1R");
            }
            output.extend_from_slice(&buffer[..read]);
        }
        let _ = sender.send(output);
    });
    let status = child.wait().unwrap();
    drop(pair.master);
    let output = String::from_utf8_lossy(&received.recv_timeout(Duration::from_secs(10)).unwrap()).into_owned();

    assert_eq!(status.exit_code(), 3);
    assert!(output.contains("READY"), "{output:?}");
    assert!(cfg!(windows) || output.contains("\x1b[1;22r"), "{output:?}");
    assert!(output.contains("\x1b[23;1H"), "{output:?}");
    assert!(output.contains("By Isllan T."), "{output:?}");
    assert!(output.contains("Sessão") && output.contains("Tempo"), "{output:?}");
}

#[cfg(unix)]
#[test]
fn a_turn_stopped_by_the_usage_limit_is_continued_after_the_reset() {
    let temp = TempDir::new();
    let pair = native_pty_system().openpty(PtySize { rows: 24, cols: 100, pixel_width: 0, pixel_height: 0 }).unwrap();
    let mut command = CommandBuilder::new(env!("CARGO_BIN_EXE_status_cli"));
    command.arg("codex");
    command.env("STATUS_CLI_CODEX", "sh");
    command.args(["-c", FAKE_CODEX]);
    command.env("CODEX_HOME", &temp.0);
    command.env("XDG_RUNTIME_DIR", &temp.0);
    command.env("NO_COLOR", "1");
    command.env_remove("STATUS_CLI_NO_AUTO_RESUME");
    let mut child = pair.slave.spawn_command(command).unwrap();
    drop(pair.slave);

    let mut reader = pair.master.try_clone_reader().unwrap();
    let mut terminal = pair.master.take_writer().unwrap();
    let (sender, received) = mpsc::channel();
    thread::spawn(move || {
        let mut output = Vec::new();
        let mut buffer = [0u8; 4096];
        while let Ok(read @ 1..) = reader.read(&mut buffer) {
            if buffer[..read].windows(4).any(|window| window == b"[6n") {
                let _ = terminal.write_all(b"\x1b[1;1R");
            }
            output.extend_from_slice(&buffer[..read]);
        }
        let _ = sender.send(output);
    });
    let status = child.wait().unwrap();
    drop(pair.master);
    let output = String::from_utf8_lossy(&received.recv_timeout(Duration::from_secs(10)).unwrap()).into_owned();

    assert_eq!(status.exit_code(), 3);
    assert!(output.contains("GOT[Your usage limit has reset. Continue where you left off.]"), "{output:?}");
}

#[cfg(unix)]
#[test]
fn the_agy_wrapper_draws_the_line_from_the_status_line_feed() {
    use std::os::unix::fs::PermissionsExt;
    let temp = TempDir::new();
    let fake = temp.0.join("agy");
    std::fs::write(&fake, FAKE_AGY).unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    let pair = native_pty_system().openpty(PtySize { rows: 24, cols: 120, pixel_width: 0, pixel_height: 0 }).unwrap();
    let mut command = CommandBuilder::new(env!("CARGO_BIN_EXE_status_cli"));
    command.arg("agy");
    command.env("STATUS_CLI_AGY", &fake);
    command.env("XDG_RUNTIME_DIR", &temp.0);
    command.env("HOME", &temp.0);
    command.env("NO_COLOR", "1");
    command.env("STATUS_CLI_LANG", "pt");
    command.env("STATUS_CLI_NO_AUTO_UPDATE", "1");
    let mut child = pair.slave.spawn_command(command).unwrap();
    drop(pair.slave);

    let mut reader = pair.master.try_clone_reader().unwrap();
    let mut terminal = pair.master.take_writer().unwrap();
    let (sender, received) = mpsc::channel();
    thread::spawn(move || {
        let mut output = Vec::new();
        let mut buffer = [0u8; 4096];
        while let Ok(read @ 1..) = reader.read(&mut buffer) {
            if buffer[..read].windows(4).any(|window| window == b"[6n") {
                let _ = terminal.write_all(b"\x1b[1;1R");
            }
            output.extend_from_slice(&buffer[..read]);
        }
        let _ = sender.send(output);
    });
    let status = child.wait().unwrap();
    drop(pair.master);
    let output = String::from_utf8_lossy(&received.recv_timeout(Duration::from_secs(10)).unwrap()).into_owned();

    assert_eq!(status.exit_code(), 3);
    assert!(output.contains("FED"), "{output:?}");
    assert!(output.contains("Gemini 3.8 Flash") && output.contains("40%"), "{output:?}");
}

#[cfg(unix)]
const FAKE_AGY: &str = r#"#!/bin/sh
[ "$1" = "--settings" ] && [ -n "$STATUS_CLI_AGY_FEED" ] || exit 9
line=$(printf '%s' "$2" | sed -e 's/.*"command":"//' -e 's/","type".*//' )
printf '{"product":"antigravity","conversation_id":"conv-1","agent_state":"idle","model":{"display_name":"Gemini 3.8 Flash (High)"},"quota":{"gemini-5h":{"remaining_fraction":0.6,"reset_in_seconds":3600}}}' | sh -c "$line" >/dev/null && printf FED
sleep 4
exit 3
"#;

#[cfg(unix)]
const FAKE_CODEX: &str = r#"
now=$(date -u +%s)
iso() { date -u -d "@$1" +%Y-%m-%dT%H:%M:%S.000Z 2>/dev/null || date -u -r "$1" +%Y-%m-%dT%H:%M:%S.000Z; }
dir="$CODEX_HOME/sessions/$(date -u +%Y/%m/%d)"
mkdir -p "$dir"
{
  printf '{"timestamp":"%s","type":"session_meta","payload":{"id":"t","timestamp":"%s","cwd":"%s","source":"cli"}}\n' "$(iso "$now")" "$(iso "$now")" "$(pwd -P)"
  printf '{"timestamp":"%s","type":"event_msg","payload":{"type":"token_count","info":null,"rate_limits":{"primary":{"used_percent":100.0,"window_minutes":300,"resets_at":%s}}}}\n' "$(iso $((now - 200)))" "$((now - 100))"
  printf '{"timestamp":"%s","type":"event_msg","payload":{"type":"task_complete","turn_id":"t","error":{"message":"limit","codex_error_info":"usage_limit_exceeded"}}}\n' "$(iso $((now - 200)))"
} > "$dir/rollout-test.jsonl"
(sleep 15; kill $$) </dev/null >/dev/null 2>&1 &
watchdog=$!
IFS= read -r line
kill "$watchdog" 2>/dev/null
printf 'GOT[%s]' "$line"
sleep 1
exit 3
"#;
