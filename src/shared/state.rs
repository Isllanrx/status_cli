use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::shared::telemetry;
use serde::{Deserialize, Serialize};

pub const FILE_PREFIX: &str = "status_cli-";
const TTL: Duration = Duration::from_secs(7 * 86_400);
const FEED_TTL: Duration = Duration::from_secs(86_400);
const LEFTOVER_TTL: Duration = Duration::from_secs(3_600);
const TRANSITION_MS: u64 = 3_000;
const CLOCK_DRIFT_MS: u64 = 2_000;

#[derive(Clone, Default, Serialize, Deserialize, PartialEq)]
struct Snapshot {
    clock: Option<Seen>,
    gauges: BTreeMap<String, Trend>,
}

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq)]
struct Seen {
    ms: u64,
    at: u64,
}

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq)]
struct Trend {
    from: f64,
    to: f64,
    changed_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    resets_at: Option<u64>,
}

pub struct Motion {
    pub shown: f64,
    pub growing: bool,
}

impl Trend {
    fn shown(&self, now: u64) -> f64 {
        let t = (now.saturating_sub(self.changed_at) as f64 / TRANSITION_MS as f64).min(1.0);
        let eased = 1.0 - (1.0 - t).powi(2);
        self.from + (self.to - self.from) * eased
    }
}

pub struct Session {
    file: Option<PathBuf>,
    saved: Snapshot,
    current: Snapshot,
    now: u64,
    animate: bool,
}

impl Session {
    pub fn open(dir: &Path, key: Option<&str>, now: u64) -> Self {
        let file = key.map(|k| dir.join(format!("{FILE_PREFIX}{k}")));
        let saved = file.as_deref().and_then(load);
        if file.is_some() && saved.is_none() {
            prune(dir);
        }
        let saved = saved.unwrap_or_default();
        let current = Snapshot { clock: saved.clock, gauges: saved.gauges.clone() };
        Self { file, saved, current, now, animate: true }
    }

    pub fn without_motion(mut self) -> Self {
        self.animate = false;
        self
    }

    #[cfg(test)]
    pub fn detached(now: u64) -> Self {
        Self { file: None, saved: Snapshot::default(), current: Snapshot::default(), now, animate: true }
    }

    pub fn elapsed(&mut self, base_ms: u64) -> u64 {
        match self.current.clock {
            Some(seen) if seen.ms == base_ms => base_ms + self.now.saturating_sub(seen.at),
            Some(seen) if (seen.ms + self.now.saturating_sub(seen.at)).abs_diff(base_ms) < CLOCK_DRIFT_MS => base_ms,
            _ => {
                self.current.clock = Some(Seen { ms: base_ms, at: self.now });
                base_ms
            }
        }
    }

    pub fn track(&mut self, label: &str, pct: Option<f64>) -> Option<Motion> {
        let Some(pct) = pct else {
            self.current.gauges.remove(label);
            return None;
        };
        let now = self.now;
        let trend = self.current.gauges.entry(label.to_owned()).or_insert(Trend {
            from: pct,
            to: pct,
            changed_at: 0,
            resets_at: None,
        });
        if pct.round() != trend.to.round() {
            let from = if self.animate { trend.shown(now) } else { pct };
            *trend = Trend { from, to: pct, changed_at: now, ..*trend };
        } else {
            let shift = pct - trend.to;
            trend.from += shift;
            trend.to = pct;
        }
        let shown = trend.shown(now);
        Some(Motion { shown, growing: trend.to > trend.from && shown < trend.to })
    }

    pub fn resets(&mut self, label: &str, at: Option<u64>) {
        if let Some(trend) = self.current.gauges.get_mut(label) {
            trend.resets_at = at;
        }
    }

    pub fn advance(&mut self, now: u64) {
        self.now = now;
    }

    pub fn save(&mut self) {
        let Some(file) = &self.file else { return };
        if self.current == self.saved {
            return;
        }
        let Some(json) = telemetry::logged("state.save", serde_json::to_string(&self.current)) else { return };
        let written = write_atomic(file, json.as_bytes()).or_else(|_| {
            fs::create_dir_all(file.parent().ok_or(io::ErrorKind::NotFound)?)?;
            write_atomic(file, json.as_bytes())
        });
        if telemetry::logged("state.save", written.map_err(|err| format!("{}: {err}", file.display()))).is_some() {
            self.saved = self.current.clone();
        }
    }
}

pub struct Reading {
    pub pct: f64,
    pub resets_at: Option<u64>,
}

pub fn read(dir: &Path, key: &str, labels: &[&str]) -> Option<Reading> {
    let snapshot = load(&dir.join(format!("{FILE_PREFIX}{key}")))?;
    let trend = labels.iter().find_map(|label| snapshot.gauges.get(*label))?;
    Some(Reading { pct: trend.to, resets_at: trend.resets_at })
}

pub fn write_atomic(file: &Path, bytes: &[u8]) -> io::Result<()> {
    let staging = file.with_extension(format!("tmp{}", std::process::id()));
    let written =
        fs::write(&staging, bytes).and_then(|()| fs::rename(&staging, file).or_else(|_| fs::rename(&staging, file)));
    if written.is_err() {
        telemetry::remove("state.save", &staging);
    }
    written
}

fn load(file: &Path) -> Option<Snapshot> {
    telemetry::read_json("state.load", file)
}

fn prune(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let Some(ttl) = lifetime(&entry.file_name().to_string_lossy()) else { continue };
        let modified = entry.metadata().and_then(|m| m.modified());
        if modified.is_ok_and(|m| SystemTime::now().duration_since(m).unwrap_or_default() > ttl) {
            telemetry::remove("state.prune", &entry.path());
        }
    }
}

fn lifetime(name: &str) -> Option<Duration> {
    let staging =
        name.rsplit_once(".tmp").is_some_and(|(_, pid)| !pid.is_empty() && pid.bytes().all(|b| b.is_ascii_digit()));
    if staging || name == "agy-quota-groups.lock" {
        Some(LEFTOVER_TTL)
    } else if name.starts_with("agy-feed-") && name.ends_with(".json") {
        Some(FEED_TTL)
    } else {
        name.starts_with(FILE_PREFIX).then_some(TTL)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atomic_write_replaces_without_leftovers() {
        let dir = std::env::temp_dir().join(format!("status_cli-unit-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("state");
        write_atomic(&file, b"old").unwrap();
        write_atomic(&file, b"new").unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"new");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_failed_write_leaves_no_staging_file() {
        let dir = std::env::temp_dir().join(format!("status_cli-staging-{}", std::process::id()));
        fs::create_dir_all(dir.join("taken").join("child")).unwrap();
        assert!(write_atomic(&dir.join("taken"), b"new").is_err());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn pruning_drops_only_expired_leftovers() {
        let dir = std::env::temp_dir().join(format!("status_cli-prune-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let aged = |name: &str, hours: u64| {
            let file = fs::File::create(dir.join(name)).unwrap();
            file.set_modified(SystemTime::now() - Duration::from_secs(hours * 3_600)).unwrap();
        };
        aged("agy-feed-1.json", 25);
        aged("agy-feed-2.json", 23);
        aged("usage-claude.tmp42", 2);
        aged("agy-quota-groups.lock", 2);
        aged("status_cli-old", 8 * 24);
        aged("status_cli-recent", 25);
        aged("usage-claude.json", 8 * 24);
        aged("status_cli.log", 8 * 24);
        prune(&dir);
        let mut left: Vec<String> =
            fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        left.sort();
        assert_eq!(left, ["agy-feed-2.json", "status_cli-recent", "status_cli.log", "usage-claude.json"]);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn clock_extrapolates_until_the_base_changes() {
        let mut s = Session::detached(1_000);
        assert_eq!(s.elapsed(60_000), 60_000);
        s.now = 126_000;
        assert_eq!(s.elapsed(60_000), 185_000);
        assert_eq!(s.elapsed(90_000), 90_000);
    }

    #[test]
    fn host_ticking_duration_keeps_the_anchor() {
        let mut s = Session::detached(0);
        s.elapsed(10_000);
        s.now = 5_000;
        assert_eq!(s.elapsed(15_200), 15_200);
        assert!(s.current.clock == Some(Seen { ms: 10_000, at: 0 }));
    }

    #[test]
    fn changes_ease_towards_the_new_value() {
        let mut s = Session::detached(0);
        let shown = |s: &mut Session, pct| s.track("x", Some(pct)).map(|m| (m.shown.round(), m.growing));
        assert_eq!(shown(&mut s, 10.0), Some((10.0, false)));
        s.now = 10_000;
        assert_eq!(shown(&mut s, 40.0), Some((10.0, true)));
        s.now = 11_500;
        assert_eq!(shown(&mut s, 40.0), Some((33.0, true)));
        s.now = 13_000;
        assert_eq!(shown(&mut s, 40.0), Some((40.0, false)));
        assert_eq!(shown(&mut s, 20.0), Some((40.0, false)));
        assert!(s.track("x", None).is_none());
    }

    #[test]
    fn hosts_without_a_refresh_timer_show_the_new_value_at_once() {
        let mut s = Session::detached(0).without_motion();
        s.track("x", Some(22.0));
        s.now = 400;
        assert_eq!(s.track("x", Some(0.0)).map(|m| (m.shown, m.growing)), Some((0.0, false)));
        s.now = 800;
        assert_eq!(s.track("x", Some(69.0)).map(|m| (m.shown, m.growing)), Some((69.0, false)));
    }

    #[test]
    fn sub_percent_changes_update_the_value_immediately() {
        let mut s = Session::detached(0);
        s.track("x", Some(79.1));
        s.now = 10_000;
        assert_eq!(s.track("x", Some(79.4)).map(|m| m.shown), Some(79.4));
    }

    #[test]
    fn reset_survives_value_changes_and_is_saved() {
        let mut s = Session::detached(0);
        s.resets("x", Some(9_000));
        assert!(s.current.gauges.is_empty());
        s.track("x", Some(10.0));
        s.resets("x", Some(9_000));
        s.track("x", Some(40.0));
        assert_eq!(s.current.gauges["x"].resets_at, Some(9_000));
        let json = serde_json::to_string(&s.current).unwrap();
        assert!(json.contains(r#""resets_at":9000"#));
        s.track("x", None);
        assert!(s.current.gauges.is_empty());
    }
}
