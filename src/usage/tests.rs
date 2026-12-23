use super::*;
use crate::shared::payload::parse;

const NOW: u64 = 1_000_000_000;

fn reading(used: f64, resets_at: u64) -> Reading {
    Reading { used, resets_at, changed_at: NOW }
}

fn one(key: &str, r: Reading) -> Readings {
    Readings::from([(key.to_owned(), r)])
}

fn store(source: &str, key: &str, r: Reading) -> Store {
    Store { shared: one(key, r), sources: BTreeMap::from([(source.to_owned(), one(key, r))]), ..Store::default() }
}

#[test]
fn the_latest_change_wins_even_when_usage_drops() {
    let stored = store("a", "five_hour", reading(97.0, NOW + 3_600_000));
    let merged = merge(&stored, Some("a".to_owned()), one("five_hour", reading(93.0, NOW + 3_600_000)), NOW);
    assert_eq!(merged.shared["five_hour"].used, 93.0);
}

#[test]
fn an_unchanged_terminal_does_not_override_a_fresher_one() {
    let mut stored = store("busy", "five_hour", reading(15.0, NOW + 3_600_000));
    stored.sources.insert("idle".to_owned(), one("five_hour", reading(10.0, NOW + 3_600_000)));
    let merged = merge(&stored, Some("idle".to_owned()), one("five_hour", reading(10.0, NOW + 3_600_000)), NOW);
    assert_eq!(merged.shared["five_hour"].used, 15.0);
    let anonymous = merge(&stored, None, one("five_hour", reading(1.0, NOW + 3_600_000)), NOW);
    assert_eq!(anonymous.shared["five_hour"].used, 15.0);
}

#[test]
fn a_new_terminal_raises_but_never_lowers_the_same_window() {
    let stored = store("old", "seven_day", reading(40.0, NOW + 3_600_000));
    let lower = merge(&stored, Some("new".to_owned()), one("seven_day", reading(38.0, NOW + 3_600_000)), NOW);
    assert_eq!(lower.shared["seven_day"].used, 40.0);
    let higher = merge(&stored, Some("new".to_owned()), one("seven_day", reading(42.0, NOW + 3_600_000)), NOW);
    assert_eq!(higher.shared["seven_day"].used, 42.0);
}

#[test]
fn a_lagging_terminal_does_not_lower_a_newer_live_reading() {
    let mut stored = store(live::SOURCE, "five_hour", reading(45.0, NOW + 3_600_000));
    stored.sources.insert("lagging".to_owned(), one("five_hour", reading(43.0, NOW + 3_600_000)));
    let merged = merge(&stored, Some("lagging".to_owned()), one("five_hour", reading(44.0, NOW + 3_600_000)), NOW);
    assert_eq!(merged.shared["five_hour"].used, 45.0);
    let live = merge(&merged, Some(live::SOURCE.to_owned()), one("five_hour", reading(46.0, NOW + 3_600_000)), NOW);
    assert_eq!(live.shared["five_hour"].used, 46.0);
    let lower = merge(&live, Some(live::SOURCE.to_owned()), one("five_hour", reading(2.0, NOW + 3_600_000)), NOW);
    assert_eq!(lower.shared["five_hour"].used, 2.0);
}

#[test]
fn the_source_that_wrote_a_window_can_move_its_reset_earlier() {
    let stored = store("a", "five_hour", reading(100.0, NOW + 5 * 3_600_000));
    let early = reading(3.0, NOW + 3_600_000);
    let merged = merge(&stored, Some("a".to_owned()), one("five_hour", early), NOW);
    assert_eq!(merged.shared["five_hour"], early);
    let mut lagging = merged.clone();
    lagging.sources.insert("b".to_owned(), one("five_hour", reading(100.0, NOW + 5 * 3_600_000)));
    let stale = merge(&lagging, Some("b".to_owned()), one("five_hour", reading(100.0, NOW + 5 * 3_600_000)), NOW);
    assert_eq!(stale.shared["five_hour"], early);
    let other = merge(&stored, Some("c".to_owned()), one("five_hour", early), NOW);
    assert_eq!(other.shared["five_hour"].used, 100.0);
    let live = merge(&stored, Some(live::SOURCE.to_owned()), one("five_hour", early), NOW);
    assert_eq!(live.shared["five_hour"], early);
}

#[test]
fn newer_window_replaces_and_stale_window_is_ignored() {
    let stored = store("a", "five_hour", reading(90.0, NOW + 60_000));
    let fresh = merge(&stored, Some("b".to_owned()), one("five_hour", reading(2.0, NOW + 5 * 3_600_000)), NOW);
    assert_eq!(fresh.shared["five_hour"], reading(2.0, NOW + 5 * 3_600_000));
    let stale = merge(&fresh, Some("c".to_owned()), one("five_hour", reading(90.0, NOW + 60_000)), NOW);
    assert_eq!(stale.shared["five_hour"], reading(2.0, NOW + 5 * 3_600_000));
}

#[test]
fn a_reading_keeps_the_time_it_last_changed() {
    let stored = store("a", "five_hour", Reading { changed_at: NOW - 600_000, ..reading(20.0, NOW + 3_600_000) });
    let same = merge(&stored, Some("b".to_owned()), one("five_hour", reading(20.0, NOW + 3_600_000)), NOW);
    assert_eq!(same.shared["five_hour"].changed_at, NOW - 600_000);
    let moved = merge(&stored, Some("a".to_owned()), one("five_hour", reading(21.0, NOW + 3_600_000)), NOW);
    assert_eq!(moved.shared["five_hour"].changed_at, NOW);
}

#[test]
fn an_expired_window_reads_zero_until_the_next_one() {
    let stored = store("a", "seven_day", reading(50.0, NOW - 1));
    let merged = merge(&stored, None, Readings::new(), NOW);
    let cleared = Reading { used: 0.0, resets_at: NOT_STARTED, changed_at: NOW - 1 };
    assert_eq!(merged, Store { shared: one("seven_day", cleared), ..Store::default() });
    let next = merge(&merged, Some("a".to_owned()), one("seven_day", reading(3.0, NOW + 3_600_000)), NOW);
    assert_eq!(next.shared["seven_day"], reading(3.0, NOW + 3_600_000));
    let old = store("a", "seven_day", reading(50.0, NOW - NOT_STARTED_TTL_MS - 1));
    assert!(merge(&old, None, Readings::new(), NOW).shared.is_empty());
}

#[test]
fn claude_dropping_a_window_at_its_reset_shows_zero() {
    let dir = std::env::temp_dir().join(format!("status_cli-usage-reset-{}", std::process::id()));
    let resets = (NOW + 60_000) / 1000;
    let before =
        format!(r#"{{"session_id":"s","rate_limits":{{"five_hour":{{"used_percentage":72,"resets_at":{resets}}}}}}}"#);
    share(&dir, &parse(&before), NOW);
    let after = share(&dir, &parse(r#"{"session_id":"s","rate_limits":{}}"#), NOW + 61_000);
    let five = after.rate_limits.unwrap().five_hour.unwrap();
    assert_eq!((five.used_percentage, five.resets_at), (Some(0.0), Some(0.0)));
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_window_that_has_not_started_clears_the_old_reading() {
    let stored = store("old", "3p-weekly", reading(100.0, NOW + 3_600_000));
    let idle = reading(0.0, NOT_STARTED);
    let merged = merge(&stored, Some("new".to_owned()), one("3p-weekly", idle), NOW);
    assert_eq!(merged.shared["3p-weekly"], idle);
    let again = merge(&merged, Some("new".to_owned()), one("3p-weekly", idle), NOW);
    assert_eq!(again, merged);
    let used = reading(40.0, NOW + 3_600_000);
    let other = merge(&again, Some("busy".to_owned()), one("3p-weekly", used), NOW);
    let repeated = merge(&other, Some("new".to_owned()), one("3p-weekly", idle), NOW + 1_000);
    assert_eq!(repeated.shared["3p-weekly"].used, 40.0);
}

#[test]
fn terminals_converge_on_the_latest_change() {
    let dir = std::env::temp_dir().join(format!("status_cli-usage-{}", std::process::id()));
    let resets = (NOW + 3_600_000) / 1000;
    let json = |session: &str, used: u32| {
        format!(
            r#"{{"session_id":"{session}","rate_limits":{{"five_hour":{{"used_percentage":{used},"resets_at":{resets}}}}}}}"#
        )
    };
    let used = |p: &Payload| p.rate_limits.as_ref().unwrap().five_hour.as_ref().unwrap().used_percentage;
    share(&dir, &parse(&json("idle", 10)), NOW);
    share(&dir, &parse(&json("busy", 10)), NOW);
    let busy = share(&dir, &parse(&json("busy", 15)), NOW);
    let idle = share(&dir, &parse(&json("idle", 10)), NOW);
    let fresh = share(&dir, &parse("{}"), NOW);
    assert_eq!((used(&busy), used(&idle), used(&fresh)), (Some(15.0), Some(15.0), Some(15.0)));
    let busy = share(&dir, &parse(&json("busy", 12)), NOW);
    assert_eq!(used(&busy), Some(12.0));
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn agy_quota_is_shared_per_bucket() {
    let dir = std::env::temp_dir().join(format!("status_cli-usage-agy-{}", std::process::id()));
    let json = |remaining: f64| {
        format!(
            r#"{{"product":"antigravity","quota":{{"gemini-5h":{{"remaining_fraction":{remaining},"reset_in_seconds":3600}}}}}}"#
        )
    };
    share(&dir, &parse(&json(0.6)), NOW);
    let second = share(&dir, &parse(&json(0.9)), NOW);
    let remaining = second.quota.unwrap()["gemini-5h"].remaining_fraction.unwrap();
    assert!((remaining - 0.6).abs() < 1e-9);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn an_agy_bucket_without_reset_is_idle_when_full_and_follows_the_store_when_empty() {
    let dir = std::env::temp_dir().join(format!("status_cli-usage-agy-idle-{}", std::process::id()));
    let bucket = |conversation: &str, body: &str| {
        parse(&format!(r#"{{"product":"antigravity","conversation_id":"{conversation}","quota":{{"3p-5h":{body}}}}}"#))
    };
    let remaining = |p: &Payload| p.quota.as_ref().unwrap()["3p-5h"].remaining_fraction.unwrap();
    share(&dir, &bucket("busy", r#"{"remaining_fraction":0.6,"reset_in_seconds":3600}"#), NOW);
    let idle = share(&dir, &bucket("idle", r#"{"remaining_fraction":1}"#), NOW);
    assert_eq!(remaining(&idle), 1.0);
    let newer = share(&dir, &bucket("busy", r#"{"remaining_fraction":0.5,"reset_in_seconds":3600}"#), NOW + 1);
    let exhausted = share(&dir, &bucket("stuck", r#"{"remaining_fraction":0,"reset_in_seconds":0}"#), NOW + 2);
    assert!((remaining(&newer) - 0.5).abs() < 1e-9);
    assert!((remaining(&exhausted) - 0.5).abs() < 1e-9);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_session_without_the_window_length_takes_it_from_the_store() {
    let dir = std::env::temp_dir().join(format!("status_cli-usage-span-{}", std::process::id()));
    let resets = (NOW + 3_600_000) / 1000;
    let known = format!(
        r#"{{"session_id":"a","rate_limits":{{"seven_day":{{"used_percentage":31,"resets_at":{resets},"window_minutes":43200}}}}}}"#
    );
    share(&dir, &parse(&known), NOW);
    let fresh = view(&dir, &parse("{}"), NOW).rate_limits.unwrap().seven_day.unwrap();
    assert_eq!((fresh.used_percentage, fresh.window_minutes), (Some(31.0), Some(43200)));
    fs::remove_dir_all(&dir).unwrap();
}
