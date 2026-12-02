pub mod payload;
pub mod state;
pub mod telemetry;
pub mod time;

use std::env;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

const MAX_DELAY_MS: u64 = 86_400_000;

pub fn schedule(dir: &Path, stamp: &str, next_in_ms: u64, now: u64, scope: &str, args: &[&str]) {
    let file = dir.join(stamp);
    let due_at = telemetry::read_optional(scope, &file)
        .and_then(|bytes| String::from_utf8_lossy(&bytes).split_whitespace().next()?.parse::<u64>().ok());
    if !due(due_at, now) {
        return;
    }
    let Some(exe) = telemetry::logged(scope, env::current_exe()) else { return };
    if exe.components().any(|part| part == Component::Normal("target".as_ref())) {
        return;
    }
    let claim = format!("{} {}", now + next_in_ms, std::process::id());
    let written = fs::create_dir_all(dir).and_then(|()| fs::write(&file, &claim));
    if telemetry::logged(scope, written.map_err(|err| format!("{}: {err}", file.display()))).is_none()
        || fs::read_to_string(&file).ok().as_deref() != Some(claim.as_str())
    {
        return;
    }
    spawn_detached(scope, || {
        let mut command = Command::new(&exe);
        command.args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        command
    });
}

fn due(due_at: Option<u64>, now: u64) -> bool {
    due_at.is_none_or(|at| now >= at || at > now + MAX_DELAY_MS)
}

pub fn postpone(dir: &Path, stamp: &str, until: u64, scope: &str) {
    let file = dir.join(stamp);
    let written = fs::create_dir_all(dir).and_then(|()| fs::write(&file, format!("{until} {}", std::process::id())));
    telemetry::logged(scope, written.map_err(|err| format!("{}: {err}", file.display())));
}

#[cfg(windows)]
pub fn hidden(mut command: Command) -> Command {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    command.creation_flags(CREATE_NO_WINDOW);
    command
}

#[cfg(not(windows))]
pub fn hidden(command: Command) -> Command {
    command
}

pub fn cache_dir() -> PathBuf {
    let base = ["XDG_RUNTIME_DIR", "LOCALAPPDATA", "XDG_CACHE_HOME"]
        .into_iter()
        .find_map(env::var_os)
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache")))
        .unwrap_or_else(env::temp_dir);
    base.join("status_cli")
}

#[cfg(windows)]
pub fn spawn_detached(scope: &str, command: impl Fn() -> Command) {
    use std::os::windows::process::CommandExt;
    use windows_sys::Win32::Foundation::{HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, SetHandleInformation};
    use windows_sys::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE};
    for id in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        let handle = unsafe { GetStdHandle(id) };
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            continue;
        }
        if unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) } == 0 {
            telemetry::error(scope, std::io::Error::last_os_error());
        }
    }
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
    let flags = DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP;
    if command().creation_flags(flags | CREATE_BREAKAWAY_FROM_JOB).spawn().is_err() {
        telemetry::logged(scope, command().creation_flags(flags).spawn());
    }
}

#[cfg(not(windows))]
pub fn spawn_detached(scope: &str, command: impl Fn() -> Command) {
    telemetry::logged(scope, command().spawn());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_job_runs_once_its_time_comes_and_after_a_clock_jump() {
        assert!(due(None, 0));
        assert!(!due(Some(61_000), 60_999));
        assert!(due(Some(61_000), 61_000));
        assert!(due(Some(1_000 + MAX_DELAY_MS + 1), 1_000));
    }
}
