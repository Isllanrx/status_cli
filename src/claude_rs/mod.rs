mod sessions;
mod transcript;

use std::env;
use std::error::Error;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::claude;
use crate::shared::payload::{Cost, Effort, Payload, Workspace};
use crate::shared::telemetry;
use crate::wrap::{Launch, STATUS_ROWS};
use sessions::{Seen, Stamp};

const RESCAN_MS: u64 = 1_000;
const API_KEY_VAR: &str = "ANTHROPIC_API_KEY";
const PROGRAM_VAR: &str = "STATUS_CLI_CLAUDE_RS";
const PROGRAM: &str = "claude-rs";
const PLAIN_FLAGS: [&str; 4] = ["-h", "--help", "-V", "--version"];
const SUBCOMMANDS: [&str; 7] = ["help", "completions", "man", "update-worker", "doctor", "logs", "config"];
pub const ONCE_FLAG: &str = "--once";
pub const CHILD: &str = "claude-rs-child";

pub struct Reader {
    projects: Option<PathBuf>,
    cwd: PathBuf,
    since: u64,
    requested: Payload,
    seen: Seen,
    file: Option<(PathBuf, Stamp)>,
    scanned_at: u64,
}

impl Reader {
    pub fn new(since: u64, cwd: &Path, args: &[String]) -> Self {
        let requested = Payload {
            product: Some(transcript::PRODUCT.to_owned()),
            model: flag(args, "--model").map(transcript::model),
            effort: flag(args, "--effort").map(|level| Effort { level: level.to_owned() }),
            ..Payload::default()
        };
        Self {
            projects: claude::user_dir().map(|dir| dir.join("projects")),
            cwd: flag(args, "--dir")
                .or_else(|| flag(args, "-C"))
                .map_or_else(|| cwd.to_path_buf(), |dir| cwd.join(dir)),
            since,
            requested,
            seen: Seen::default(),
            file: None,
            scanned_at: 0,
        }
    }

    pub fn read(&mut self, now: u64) -> Payload {
        if let Some(projects) = &self.projects
            && (self.scanned_at == 0 || now.saturating_sub(self.scanned_at) >= RESCAN_MS)
        {
            self.file = sessions::launched(projects, &self.cwd, self.since, &mut self.seen);
            self.scanned_at = now;
        }
        let current = self.file.as_ref().and_then(|(path, stamp)| {
            let stamp = sessions::stamp(path).unwrap_or(*stamp);
            self.seen.get(path, stamp)
        });
        let (mut payload, started) = match current {
            Some(transcript) => (transcript.payload.clone(), transcript.started),
            None => (self.requested.clone(), None),
        };
        if payload.model.is_none() {
            payload.model.clone_from(&self.requested.model);
            payload.effort.clone_from(&self.requested.effort);
        }
        let started = started.max(Some(self.since).filter(|since| *since > 0));
        payload.cost = started.map(|started| Cost { total_duration_ms: Some(now.saturating_sub(started)) });
        payload.workspace = Some(Workspace { project_dir: Some(self.cwd.to_string_lossy().into_owned()) });
        payload.metered = metered();
        payload
    }
}

pub fn metered() -> bool {
    env::var_os(API_KEY_VAR).is_some_and(|key| !key.is_empty())
}

pub fn interactive(args: &[String]) -> bool {
    if args.iter().any(|arg| PLAIN_FLAGS.contains(&arg.as_str())) {
        return false;
    }
    args.iter().find(|arg| !arg.starts_with('-')).is_none_or(|first| !SUBCOMMANDS.contains(&first.as_str()))
}

pub fn command(args: &[String]) -> Launch {
    let (program, args) = match env::var(PROGRAM_VAR) {
        Ok(program) => (program, args.to_vec()),
        Err(_) if cfg!(windows) => {
            let mut wrapped = vec!["/d".to_owned(), "/c".to_owned(), PROGRAM.to_owned()];
            wrapped.extend_from_slice(args);
            ("cmd".to_owned(), wrapped)
        }
        Err(_) => (PROGRAM.to_owned(), args.to_vec()),
    };
    Launch { program, args, env: Vec::new() }
}

pub fn padded(args: &[String], rows: u16) -> Launch {
    let pad = rows.saturating_sub(STATUS_ROWS + 1);
    match env::current_exe() {
        Ok(exe) if pad > 0 => {
            let mut wrapped = vec![CHILD.to_owned(), pad.to_string()];
            wrapped.extend_from_slice(args);
            Launch { program: exe.to_string_lossy().into_owned(), args: wrapped, env: Vec::new() }
        }
        Ok(_) => command(args),
        Err(err) => {
            telemetry::error("claude_rs.exe", &err);
            command(args)
        }
    }
}

pub fn child(args: &[String]) -> Result<i32, Box<dyn Error>> {
    let (pad, rest) = args.split_first().ok_or("claude-rs child: missing row count")?;
    let pad: usize = pad.parse().map_err(|err| format!("claude-rs child: row count {pad:?}: {err}"))?;
    let mut stdout = io::stdout().lock();
    stdout.write_all("\n".repeat(pad).as_bytes())?;
    stdout.flush()?;
    drop(stdout);
    let launch = command(rest);
    Ok(Command::new(&launch.program).args(&launch.args).status()?.code().unwrap_or(1))
}

fn flag<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter()
        .enumerate()
        .rev()
        .find_map(|(at, arg)| match arg.strip_prefix(name)? {
            "" => args.get(at + 1).map(String::as_str),
            rest => rest.strip_prefix('='),
        })
        .filter(|value| !value.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|arg| (*arg).to_owned()).collect()
    }

    #[test]
    fn only_the_interactive_tui_is_wrapped() {
        assert!(interactive(&args(&[])));
        assert!(interactive(&args(&["--model", "opus", "fix the build"])));
        assert!(interactive(&args(&["resume", "abc"])));
        assert!(interactive(&args(&["--continue"])));
        assert!(!interactive(&args(&["doctor"])));
        assert!(!interactive(&args(&["logs", "--latest"])));
        assert!(!interactive(&args(&["completions", "bash"])));
        assert!(!interactive(&args(&["--version"])));
    }

    #[test]
    fn the_child_pads_the_screen_down_to_the_status_rows() {
        let launch = padded(&args(&["--model", "opus"]), 30);
        assert_eq!(launch.program, env::current_exe().unwrap().to_string_lossy());
        assert_eq!(launch.args, args(&[CHILD, "27", "--model", "opus"]));
        assert_eq!(padded(&args(&["--model", "opus"]), 3).args, command(&args(&["--model", "opus"])).args);
    }

    #[test]
    fn flags_take_the_next_argument_or_an_equals_value() {
        let list = args(&["--model", "claude-opus-5-5", "--effort=high", "-C", "sub", "--model-x", "y"]);
        assert_eq!(flag(&list, "--model"), Some("claude-opus-5-5"));
        assert_eq!(flag(&list, "--effort"), Some("high"));
        assert_eq!(flag(&list, "-C"), Some("sub"));
        assert_eq!(flag(&list, "--dir"), None);
        assert_eq!(flag(&args(&["--model"]), "--model"), None);
    }

    #[test]
    fn before_the_first_turn_the_requested_model_and_launch_clock_show() {
        let root = std::env::temp_dir().join(format!("status_cli-claude_rs-pending-{}", std::process::id()));
        let since = 1_796_412_579_141;
        let mut reader = Reader::new(since, &root, &args(&["--model", "claude-opus-5-5", "--effort", "high"]));
        reader.projects = Some(root.join("projects"));
        let payload = reader.read(since + 61_000);
        assert_eq!(payload.model.and_then(|m| m.display_name).as_deref(), Some("Opus 5.5"));
        assert_eq!(payload.effort.map(|e| e.level).as_deref(), Some("high"));
        assert!(payload.context_window.is_none() && payload.session_id.is_none());
        assert_eq!(payload.cost.and_then(|c| c.total_duration_ms), Some(61_000));
        assert_eq!(payload.workspace.and_then(|w| w.project_dir), Some(root.to_string_lossy().into_owned()));
    }
}
