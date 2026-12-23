#![cfg(unix)]

use std::io::{Read, Write};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use crate::common::*;
use portable_pty::{CommandBuilder, PtySize, native_pty_system};

const FAKE_CLAUDE_RS: &str = r#"
[ "$1" = "--model" ] || exit 9
here=$(pwd -P)
dir="$CLAUDE_CONFIG_DIR/projects/$(printf '%s' "$here" | sed 's/[^a-zA-Z0-9]/-/g')"
mkdir -p "$dir"
sleep 2
printf '{"type":"queue-operation","timestamp":"2026-12-04T19:29:43.794Z","sessionId":"rs-1"}\n{"type":"assistant","entrypoint":"sdk-ts","cwd":"%s","sessionId":"rs-1","isSidechain":false,"effort":"high","message":{"model":"claude-opus-5-5","usage":{"input_tokens":300000,"cache_creation_input_tokens":0,"cache_read_input_tokens":0}}}\n' "$here" > "$dir/rs-1.jsonl"
printf WROTE
sleep 3
exit 3
"#;

fn run(api_key: Option<&str>) -> (u32, String) {
    let temp = TempDir::new();
    let pair = native_pty_system().openpty(PtySize { rows: 24, cols: 160, pixel_width: 0, pixel_height: 0 }).unwrap();
    let mut command = CommandBuilder::new(env!("CARGO_BIN_EXE_status_cli"));
    command.args(["claude-rs", "-c", FAKE_CLAUDE_RS, "sh", "--model", "claude-haiku-5-5"]);
    command.env("STATUS_CLI_CLAUDE_RS", "sh");
    command.env("CLAUDE_CONFIG_DIR", &temp.0);
    command.env("XDG_RUNTIME_DIR", &temp.0);
    command.env("HOME", &temp.0);
    command.env("NO_COLOR", "1");
    command.env("STATUS_CLI_LANG", "pt");
    command.env("STATUS_CLI_NO_AUTO_UPDATE", "1");
    command.env("STATUS_CLI_NO_LIVE_USAGE", "1");
    command.env_remove("ANTHROPIC_API_KEY");
    if let Some(key) = api_key {
        command.env("ANTHROPIC_API_KEY", key);
    }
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
    (status.exit_code(), output)
}

#[test]
fn the_claude_rs_wrapper_follows_the_session_transcript() {
    let (code, output) = run(None);
    assert_eq!(code, 3);
    assert!(output.contains("WROTE"), "{output:?}");
    assert!(output.contains("Haiku 5.5"), "{output:?}");
    assert!(output.contains("Opus 5.5 High") && output.contains("31%"), "{output:?}");
    assert!(output.contains("Sessão") && output.contains("Semana"), "{output:?}");
    assert!(output.contains("Compactar") && output.contains("Tempo"), "{output:?}");
}

#[test]
fn an_api_key_hides_the_account_quota() {
    let (code, output) = run(Some("sk-test"));
    assert_eq!(code, 3);
    assert!(output.contains("Opus 5.5 High") && output.contains("Compactar"), "{output:?}");
    assert!(!output.contains("Sessão") && !output.contains("Semana"), "{output:?}");
}
