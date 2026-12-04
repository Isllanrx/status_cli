use std::cmp::Reverse;
use std::collections::HashMap;
use std::fs;
use std::iter::repeat_n;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::transcript::{self, Transcript};
use crate::codex::same_dir;
use crate::shared::telemetry;

const LAUNCH_TOLERANCE_MS: u64 = 2_000;
const MAX_SLUG: usize = 200;

pub type Stamp = (u64, SystemTime);

#[derive(Default)]
pub struct Seen(HashMap<PathBuf, (Stamp, Transcript)>);

impl Seen {
    pub fn get(&mut self, path: &Path, stamp: Stamp) -> Option<&Transcript> {
        if self.0.get(path).is_none_or(|(seen, _)| *seen != stamp) {
            let read = transcript::read(path).map_err(|err| format!("{}: {err}", path.display()));
            let read = telemetry::logged("claude_rs.transcript", read)?;
            self.0.insert(path.to_path_buf(), (stamp, read));
        }
        self.0.get(path).map(|(_, transcript)| transcript)
    }
}

pub fn stamp(path: &Path) -> Option<Stamp> {
    let metadata = fs::metadata(path).ok()?;
    Some((metadata.len(), metadata.modified().ok()?))
}

pub fn launched(projects: &Path, cwd: &Path, since: u64, seen: &mut Seen) -> Option<(PathBuf, Stamp)> {
    let since = UNIX_EPOCH + Duration::from_millis(since.saturating_sub(LAUNCH_TOLERANCE_MS));
    let mut candidates: Vec<(Stamp, PathBuf)> = project_dirs(projects, cwd)
        .iter()
        .flat_map(|dir| fs::read_dir(dir).into_iter().flatten().flatten())
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "jsonl"))
        .filter_map(|path| Some((stamp(&path)?, path)))
        .filter(|((_, modified), _)| *modified >= since)
        .collect();
    candidates.sort_by_key(|((_, modified), _)| Reverse(*modified));
    seen.0.retain(|path, _| candidates.iter().any(|(_, candidate)| candidate == path));
    candidates
        .into_iter()
        .find(|(stamp, path)| {
            seen.get(path, *stamp).is_some_and(|t| t.sdk && t.cwd.as_deref().is_some_and(|dir| same_dir(dir, cwd)))
        })
        .map(|(stamp, path)| (path, stamp))
}

fn project_dirs(projects: &Path, cwd: &Path) -> Vec<PathBuf> {
    let slug = slug(cwd);
    if slug.len() <= MAX_SLUG {
        return vec![projects.join(slug)];
    }
    fs::read_dir(projects)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.file_name().is_some_and(|name| name.to_string_lossy().starts_with(&slug[..MAX_SLUG])))
        .collect()
}

fn slug(cwd: &Path) -> String {
    cwd.to_string_lossy()
        .chars()
        .flat_map(|c| if c.is_ascii_alphanumeric() { repeat_n(c, 1) } else { repeat_n('-', c.len_utf16()) })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;

    fn record(entrypoint: &str, cwd: &Path, model: &str) -> String {
        let cwd = serde_json::to_string(&cwd.to_string_lossy()).unwrap();
        format!(
            r#"{{"type":"assistant","entrypoint":"{entrypoint}","cwd":{cwd},"sessionId":"s","isSidechain":false,"message":{{"model":"{model}","usage":{{"input_tokens":1}}}}}}"#
        )
    }

    fn write(dir: &Path, name: &str, line: &str, age_ms: u64) -> PathBuf {
        let file = dir.join(name);
        fs::write(&file, format!("{line}\n")).unwrap();
        let modified = SystemTime::now() - Duration::from_millis(age_ms);
        File::options().write(true).open(&file).unwrap().set_modified(modified).unwrap();
        file
    }

    #[test]
    fn the_slug_matches_the_claude_projects_folder() {
        assert_eq!(slug(Path::new(r"C:\Users\Isllan Toso")), "C--Users-Isllan-Toso");
        assert_eq!(slug(Path::new("/home/a.b/ação")), "-home-a-b-a--o");
    }

    #[test]
    fn the_newest_claude_rs_session_of_this_folder_is_followed() {
        let root = std::env::temp_dir().join(format!("status_cli-claude_rs-sessions-{}", std::process::id()));
        let cwd = root.join("work");
        let projects = root.join("projects");
        let dir = projects.join(slug(&cwd));
        fs::create_dir_all(&dir).unwrap();
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as u64;
        let since = now - 60_000;
        let mut seen = Seen::default();
        write(&dir, "old.jsonl", &record("sdk-ts", &cwd, "claude-opus-5-5"), 600_000);
        assert_eq!(launched(&projects, &cwd, since, &mut seen), None);
        let first = write(&dir, "first.jsonl", &record("sdk-ts", &cwd, "claude-opus-5-5"), 30_000);
        write(&dir, "cli.jsonl", &record("cli", &cwd, "claude-opus-5-5"), 10_000);
        write(&dir, "elsewhere.jsonl", &record("sdk-ts", &root, "claude-opus-5-5"), 5_000);
        assert_eq!(launched(&projects, &cwd, since, &mut seen).map(|(path, _)| path), Some(first));
        let switched = write(&dir, "new.jsonl", &record("sdk-ts", &cwd, "claude-haiku-5-5"), 1_000);
        let found = launched(&projects, &cwd, since, &mut seen);
        assert_eq!(found.as_ref().map(|(path, _)| path), Some(&switched));
        let (path, stamp) = found.unwrap();
        let model = seen.get(&path, stamp).and_then(|t| t.payload.model.clone()).and_then(|m| m.display_name);
        assert_eq!(model.as_deref(), Some("Haiku 5.5"));
        fs::remove_dir_all(&root).unwrap();
    }
}
