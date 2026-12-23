pub mod guard;
pub mod live;

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::shared::payload::{Host, Payload, RateLimits, Window};
use crate::shared::state::write_atomic;
use crate::shared::telemetry;

const SAME_WINDOW_MS: u64 = 15 * 60_000;
const NOT_STARTED: u64 = 0;
const NOT_STARTED_TTL_MS: u64 = 7 * 86_400_000;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
struct Reading {
    used: f64,
    resets_at: u64,
    #[serde(default)]
    changed_at: u64,
}

type Readings = BTreeMap<String, Reading>;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Store {
    shared: Readings,
    sources: BTreeMap<String, Readings>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    spans: BTreeMap<String, u64>,
}

pub fn share(dir: &Path, payload: &Payload, now: u64) -> Payload {
    shared(dir, payload.session_key(), payload, now)
}

pub fn view(dir: &Path, payload: &Payload, now: u64) -> Payload {
    shared(dir, None, payload, now)
}

fn shared(dir: &Path, source: Option<String>, payload: &Payload, now: u64) -> Payload {
    let merged = update(dir, payload.host(), source, payload, now);
    let mut shared = payload.clone();
    apply(&mut shared, &merged, now);
    shared
}

pub fn record(dir: &Path, host: Host, fetched: &Payload, now: u64) {
    update(dir, host, Some(live::SOURCE.to_owned()), fetched, now);
}

fn update(dir: &Path, host: Host, source: Option<String>, payload: &Payload, now: u64) -> Store {
    let path = file(dir, host);
    let stored: Store = telemetry::read_json("usage.load", &path).unwrap_or_default();
    let mut merged = merge(&stored, source, readings(payload, now), now);
    merged.spans.extend(spans(payload));
    if merged != stored
        && let Some(json) = telemetry::logged("usage.save", serde_json::to_vec(&merged))
    {
        let written = fs::create_dir_all(dir).and_then(|()| write_atomic(&path, &json));
        telemetry::logged("usage.save", written.map_err(|err| format!("{}: {err}", path.display())));
    }
    merged
}

fn file(dir: &Path, host: Host) -> PathBuf {
    let account = match host {
        Host::Claude => env::var("CLAUDE_CONFIG_DIR").ok(),
        Host::Codex => env::var("CODEX_HOME").ok(),
        Host::Agy => None,
    };
    let name = match account.filter(|dir| !dir.is_empty()) {
        Some(dir) => format!("usage-{}-{:016x}.json", host.name(), fnv1a(&dir)),
        None => format!("usage-{}.json", host.name()),
    };
    dir.join(name)
}

fn fnv1a(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3))
}

fn readings(payload: &Payload, now: u64) -> Readings {
    let mut out = Readings::new();
    if let Some(limits) = &payload.rate_limits {
        for (key, window) in [("five_hour", &limits.five_hour), ("seven_day", &limits.seven_day)] {
            if let Some(Window { used_percentage: Some(used), resets_at, .. }) = window {
                out.extend(observed(key, *used, resets_at.map(|at| (at * 1000.0) as u64), now));
            }
        }
    }
    for (key, quota) in payload.quota.iter().flatten() {
        if let Some(used) = quota.used() {
            out.extend(observed(key, used, quota.resets_at(now), now));
        }
    }
    out
}

fn spans(payload: &Payload) -> impl Iterator<Item = (String, u64)> + '_ {
    let limits = payload.rate_limits.as_ref();
    [("five_hour", limits.and_then(|l| l.five_hour.as_ref())), ("seven_day", limits.and_then(|l| l.seven_day.as_ref()))]
        .into_iter()
        .filter_map(|(key, window)| Some((key.to_owned(), window?.window_minutes?)))
}

fn observed(key: &str, used: f64, resets_at: Option<u64>, now: u64) -> Option<(String, Reading)> {
    let resets_at = match resets_at {
        Some(at) => at,
        None if used <= 0.0 => NOT_STARTED,
        None => return None,
    };
    Some((key.to_owned(), Reading { used, resets_at, changed_at: now }))
}

fn merge(stored: &Store, source: Option<String>, current: Readings, now: u64) -> Store {
    let kept = |r: &Reading| {
        r.resets_at > now || (r.resets_at == NOT_STARTED && now.saturating_sub(r.changed_at) < NOT_STARTED_TTL_MS)
    };
    let live = |readings: &Readings| -> Readings {
        readings.iter().filter(|(_, r)| kept(r)).map(|(k, r)| (k.clone(), *r)).collect()
    };
    let cleared = |r: &Reading| match r.resets_at {
        at if at != NOT_STARTED && at <= now => Reading { used: 0.0, resets_at: NOT_STARTED, changed_at: at },
        _ => *r,
    };
    let mut shared: Readings =
        stored.shared.iter().map(|(k, r)| (k.clone(), cleared(r))).filter(|(_, r)| kept(r)).collect();
    let mut sources: BTreeMap<String, Readings> =
        stored.sources.iter().map(|(k, r)| (k.clone(), live(r))).filter(|(_, r)| !r.is_empty()).collect();
    let previous = source.as_ref().map(|source| stored.sources.get(source).cloned().unwrap_or_default());
    let mut reported = Readings::new();
    let authoritative = source.as_deref() == Some(live::SOURCE);
    for (key, reading) in current {
        let prior = previous.as_ref().and_then(|p| p.get(&key));
        let last = prior.filter(|old| same(old, &reading));
        let changed = previous.is_some() && last.is_none();
        if reading.resets_at == NOT_STARTED {
            if changed {
                shared.insert(key.clone(), Reading { used: 0.0, resets_at: NOT_STARTED, changed_at: now });
            }
            reported.insert(key, last.copied().unwrap_or(reading));
            continue;
        }
        if reading.resets_at <= now {
            continue;
        }
        let known = shared.get(&key);
        let owner = known.is_some_and(|known| {
            prior.is_some_and(|prior| same(prior, known)) || (authoritative && !same_window(known, &reading))
        });
        let mut next = match known {
            Some(known) if !changed && known.resets_at != NOT_STARTED => *known,
            Some(known) if owner || newer_window(&reading, known) => reading,
            Some(known) if newer_window(known, &reading) || known.used >= reading.used => *known,
            _ => reading,
        };
        next.changed_at = match known {
            Some(known) if same(known, &next) && known.changed_at > 0 => known.changed_at,
            _ => now,
        };
        shared.insert(key.clone(), next);
        reported.insert(key, last.copied().unwrap_or(reading));
    }
    if let Some(source) = source {
        if reported.is_empty() {
            sources.remove(&source);
        } else {
            sources.insert(source, reported);
        }
    }
    Store { shared, sources, spans: stored.spans.clone() }
}

fn same(a: &Reading, b: &Reading) -> bool {
    a.used == b.used && same_window(a, b)
}

fn same_window(a: &Reading, b: &Reading) -> bool {
    a.resets_at.abs_diff(b.resets_at) <= SAME_WINDOW_MS
}

fn newer_window(a: &Reading, b: &Reading) -> bool {
    a.resets_at > b.resets_at + SAME_WINDOW_MS
}

fn apply(payload: &mut Payload, store: &Store, now: u64) {
    let merged = &store.shared;
    if merged.is_empty() {
        return;
    }
    let shown: Vec<&str> = match payload.host() {
        Host::Agy => payload.quota.iter().flat_map(|quota| quota.keys().map(String::as_str)).collect(),
        _ => vec!["five_hour", "seven_day"],
    };
    payload.usage_changed_at =
        shown.iter().filter_map(|key| merged.get(*key)).map(|r| r.changed_at).filter(|at| *at > 0).max();
    match payload.host() {
        Host::Claude | Host::Codex => {
            let limits = payload.rate_limits.get_or_insert_with(RateLimits::default);
            for (key, slot) in [("five_hour", &mut limits.five_hour), ("seven_day", &mut limits.seven_day)] {
                if let Some(reading) = merged.get(key) {
                    let window_minutes = slot
                        .as_ref()
                        .and_then(|window| window.window_minutes)
                        .or_else(|| store.spans.get(key).copied());
                    *slot = Some(Window {
                        used_percentage: Some(reading.used),
                        resets_at: Some(reading.resets_at as f64 / 1000.0),
                        window_minutes,
                    });
                }
            }
        }
        Host::Agy => {
            for (key, quota) in payload.quota.iter_mut().flatten() {
                let Some(reading) = merged.get(key) else { continue };
                quota.remaining_fraction = Some(1.0 - reading.used / 100.0);
                quota.reset_time = None;
                quota.reset_in_seconds = Some(reading.resets_at.saturating_sub(now) as f64 / 1000.0);
            }
        }
    }
}

#[cfg(test)]
mod tests;
