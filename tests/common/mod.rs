#![allow(dead_code)]

use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

pub struct TempDir(pub PathBuf);

impl TempDir {
    pub fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let name = format!("status_cli-test-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        let path = std::env::temp_dir().join(name);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    pub fn cache_files(&self) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(self.0.join("status_cli"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| !name.starts_with("status_cli.log"))
            .collect();
        names.sort();
        names
    }

    pub fn errors(&self) -> String {
        fs::read_to_string(self.0.join("status_cli").join("status_cli.log")).unwrap_or_default()
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub struct Output {
    pub raw: String,
    pub visible: String,
    pub text: String,
    pub width: usize,
    pub head: String,
}

fn inherited_from_host(name: &str) -> bool {
    const PREFIXES: [&str; 5] = ["STATUS_CLI_", "CLAUDE_", "CODEX_", "ANTHROPIC_", "CLICOLOR"];
    const NAMES: [&str; 14] = [
        "COLUMNS",
        "DISABLE_AUTO_COMPACT",
        "NO_COLOR",
        "FORCE_COLOR",
        "COLORTERM",
        "TERM",
        "TERM_PROGRAM",
        "VTE_VERSION",
        "CONEMUANSI",
        "WT_SESSION",
        "KONSOLE_VERSION",
        "KITTY_WINDOW_ID",
        "ZELLIJ",
        "LANG",
    ];
    let name = name.to_ascii_uppercase();
    PREFIXES.iter().any(|prefix| name.starts_with(prefix)) || name.starts_with("LC_") || NAMES.contains(&name.as_str())
}

pub fn run(temp: &TempDir, input: &str, columns: Option<usize>) -> Output {
    run_with(temp, input, columns, &[])
}

pub fn run_raw(temp: &TempDir, input: &str, vars: &[(&str, &str)]) -> String {
    run_with(temp, input, None, vars).raw
}

pub fn run_with(temp: &TempDir, input: &str, columns: Option<usize>, vars: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_status_cli"));
    for (name, _) in std::env::vars_os() {
        if inherited_from_host(&name.to_string_lossy()) {
            cmd.env_remove(name);
        }
    }
    cmd.env("TMPDIR", &temp.0)
        .env("TEMP", &temp.0)
        .env("TMP", &temp.0)
        .env("XDG_RUNTIME_DIR", &temp.0)
        .env("STATUS_CLI_LANG", "pt")
        .env("STATUS_CLI_ICONS", "plain")
        .env("STATUS_CLI_NO_AUTO_UPDATE", "1")
        .env("STATUS_CLI_NO_LIVE_USAGE", "1")
        .envs(vars.iter().copied())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    if let Some(c) = columns {
        cmd.env("COLUMNS", c.to_string());
    }
    let mut child = cmd.spawn().unwrap();
    let _ = child.stdin.take().unwrap().write_all(input.as_bytes());
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let raw = String::from_utf8(out.stdout).unwrap();
    let mut visible = String::new();
    let mut in_escape = false;
    for c in raw.chars() {
        match c {
            '\x1b' => in_escape = true,
            'm' if in_escape => in_escape = false,
            _ if !in_escape => visible.push(c),
            _ => {}
        }
    }
    let (head, visible) = match visible.split_once('\n') {
        Some((head, body)) => (head.replace('\u{2800}', "").trim().to_owned(), body.to_owned()),
        None => (String::new(), visible),
    };
    let text = flatten(&head, &visible.replace('\u{2800}', ""));
    Output { text, width: visible.chars().count(), visible, raw, head }
}

fn flatten(head: &str, body: &str) -> String {
    let split = |row: &str| row.split(['│', '|']).map(|cell| cell.trim().to_owned()).collect::<Vec<_>>();
    let icon = |cell: &str| {
        let mut chars = cell.chars();
        match (chars.next(), chars.next()) {
            (Some('◆' | '◷' | '▦' | '≡' | '◴' | '◵' | '◶'), Some(' ')) => chars.as_str().to_owned(),
            _ => cell.to_owned(),
        }
    };
    let heads = split(head);
    let bodies = split(body);
    let offset = bodies.len().saturating_sub(heads.len());
    bodies
        .iter()
        .enumerate()
        .map(|(i, body)| {
            let head = i.checked_sub(offset).and_then(|i| heads.get(i)).map(|h| icon(h)).unwrap_or_default();
            format!("{head} {}", icon(body)).trim().to_owned()
        })
        .collect::<Vec<_>>()
        .join(" | ")
}

pub fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs()
}

pub fn claude(session: &str, duration_ms: u64) -> String {
    let now = now_secs();
    format!(
        r#"{{"session_id":"{session}","model":{{"display_name":"Opus 5.5"}},"effort":{{"level":"high"}},
            "rate_limits":{{"five_hour":{{"used_percentage":72,"resets_at":{}}},
                            "seven_day":{{"used_percentage":31,"resets_at":{}}}}},
            "context_window":{{"used_percentage":48,"context_window_size":200000}},
            "cost":{{"total_duration_ms":{duration_ms}}}}}"#,
        now + 5400,
        now + 300_000
    )
}

pub fn assert_clock(text: &str, hhmm: &str) {
    let cell = text.split(" | ").find(|cell| cell.starts_with("Tempo ")).unwrap_or_default();
    let clock = cell.rsplit(' ').next().unwrap_or_default();
    assert!(clock.starts_with(hhmm) && clock.len() == hhmm.len() + 3, "{text:?} should show {hhmm}:ss");
}

pub fn output(command: &mut Command) -> std::process::Output {
    for _ in 0..50 {
        match command.output() {
            Err(err) if err.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            result => return result.unwrap(),
        }
    }
    command.output().unwrap()
}
