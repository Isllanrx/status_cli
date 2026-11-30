use std::cmp::Reverse;
use std::collections::BTreeMap;

use super::Groups;
use crate::shared::payload::{Payload, Quota};

const DAY_MS: u64 = 86_400_000;
const WEEK_MS: u64 = 7 * DAY_MS;
const EXHAUSTED_PCT: f64 = 99.5;

pub type Windows<'a> = Vec<(u64, Option<&'a Quota>)>;

pub fn model_name(payload: &Payload) -> String {
    payload
        .model
        .as_ref()
        .map(|m| [m.id.as_deref(), m.display_name.as_deref()].into_iter().flatten().collect::<Vec<_>>().join(" "))
        .unwrap_or_default()
}

pub fn windows<'a>(quotas: &'a BTreeMap<String, Quota>, model: &str, groups: Option<&Groups>) -> Windows<'a> {
    match groups.and_then(|groups| groups.group_for(model)) {
        Some(group) => group
            .buckets
            .iter()
            .filter_map(|bucket| Some((window_span(&bucket.window)?, quotas.get(&bucket.id))))
            .collect(),
        None => family_windows(quotas, model),
    }
}

pub fn pick<'a>(quotas: &'a BTreeMap<String, Quota>, model_id: &str) -> Option<&'a Quota> {
    let known = || {
        quotas.iter().filter(|(_, q)| !q.disabled).filter_map(|(key, q)| Some((key.as_str(), q, q.remaining_fraction?)))
    };
    let matches = |key: &str| !model_id.is_empty() && (key.contains(model_id) || model_id.contains(key));
    known().find(|(key, ..)| matches(key)).or_else(|| known().min_by(|a, b| a.2.total_cmp(&b.2))).map(|(_, q, _)| q)
}

pub fn exhausted_until(payload: &Payload, now: u64, groups: Option<&Groups>) -> Option<u64> {
    let quotas = payload.quota.as_ref()?;
    let model = model_name(payload);
    let mut current: Vec<&Quota> = windows(quotas, &model, groups).into_iter().filter_map(|(_, quota)| quota).collect();
    if current.is_empty() {
        current.extend(pick(quotas, &model));
    }
    current
        .into_iter()
        .filter(|quota| !quota.disabled && quota.used().is_some_and(|used| used >= EXHAUSTED_PCT))
        .filter_map(|quota| quota.resets_at(now))
        .filter(|at| *at > now)
        .max()
}

fn window_span(window: &str) -> Option<u64> {
    match window {
        "weekly" => Some(WEEK_MS),
        "daily" => Some(DAY_MS),
        hours => hours.strip_suffix('h')?.parse::<u64>().ok().map(|h| h * 3_600_000),
    }
}

fn family_windows<'a>(quotas: &'a BTreeMap<String, Quota>, model: &str) -> Windows<'a> {
    let entries: Vec<(&str, u64, &Quota)> = quotas
        .iter()
        .filter_map(|(key, q)| {
            let (family, window) = key.rsplit_once('-')?;
            Some((family, window_span(window)?, q))
        })
        .collect();
    let model = model.to_ascii_lowercase();
    let model: Vec<&str> = model.split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| !w.is_empty()).collect();
    let fit = |family: &str| {
        let parts = family.split('-').count();
        let hits = family.split('-').filter(|part| model.contains(&part.to_ascii_lowercase().as_str())).count();
        (hits, parts - hits)
    };
    let families = || entries.iter().map(|(family, ..)| *family);
    let Some(family) = families()
        .filter(|family| fit(family).0 > 0)
        .min_by_key(|family| {
            let (hits, misses) = fit(family);
            (Reverse(hits), misses)
        })
        .or_else(|| families().find(|family| family.chars().any(|c| c.is_ascii_digit())))
        .or_else(|| families().next())
    else {
        return Vec::new();
    };
    let mut windows: Windows<'a> =
        entries.into_iter().filter(|(f, ..)| *f == family).map(|(_, span, q)| (span, Some(q))).collect();
    windows.sort_by_key(|(span, _)| *span);
    windows
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shared::payload::parse;

    #[test]
    fn only_a_spent_window_of_the_current_model_counts_as_exhausted() {
        let now = 1_000_000;
        let json = |gemini: f64, third: f64| {
            format!(
                r#"{{"product":"antigravity","model":{{"display_name":"Gemini 3.8 Flash"}},"quota":{{
                    "gemini-5h":{{"remaining_fraction":{gemini},"reset_in_seconds":600}},
                    "gemini-weekly":{{"remaining_fraction":0.5,"reset_in_seconds":90000}},
                    "3p-5h":{{"remaining_fraction":{third},"reset_in_seconds":300}}}}}}"#
            )
        };
        assert_eq!(exhausted_until(&parse(&json(0.0, 1.0)), now, None), Some(now + 600_000));
        assert_eq!(exhausted_until(&parse(&json(0.004, 1.0)), now, None), Some(now + 600_000));
        assert_eq!(exhausted_until(&parse(&json(0.2, 0.0)), now, None), None);
    }
}
