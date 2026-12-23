use crate::claude::AutoCompact;
use crate::i18n::labels;
use crate::render::style::{Cell, Frame, Gauge};
use crate::render::terminal::caps;
use crate::shared::payload::{ContextWindow, Host, Payload};
use crate::shared::state::{Motion, Session};

const AUTOCOMPACT_BUFFER: f64 = 33_000.0;
const WINDOW_RELATIVE_SINCE: (u32, u32, u32) = (2, 1, 336);

pub struct Context {
    label: &'static str,
    motion: Option<Motion>,
}

pub fn read(payload: &Payload, auto_compact: AutoCompact, session: &mut Session) -> Context {
    let window = payload.context_window.as_ref();
    let relative = window_relative(payload.version.as_deref());
    let (label, pct) = match payload.host() {
        Host::Claude if auto_compact.enabled => {
            (labels().compact, window.and_then(|w| compact_progress(w, relative, auto_compact)))
        }
        Host::Claude if relative => (labels().context, window.and_then(full_window_usage)),
        _ => (labels().context, window.and_then(|w| w.used_percentage)),
    };
    Context { label, motion: session.track(label, pct) }
}

fn window_relative(version: Option<&str>) -> bool {
    let parts: Vec<u32> = version.unwrap_or_default().split('.').map_while(|part| part.trim().parse().ok()).collect();
    parts.len() == 3 && (parts[0], parts[1], parts[2]) >= WINDOW_RELATIVE_SINCE
}

fn full_window_usage(window: &ContextWindow) -> Option<f64> {
    let tokens = window.total_input_tokens?;
    Some((tokens / window.context_window_size? * 100.0).min(100.0))
}

fn compact_progress(context: &ContextWindow, relative: bool, auto_compact: AutoCompact) -> Option<f64> {
    let used = context.used_percentage?;
    let size = context.context_window_size?;
    let configured = auto_compact.window.filter(|w| *w > 0.0).map(|w| w.min(size));
    let (window, tokens) = if relative {
        let tokens = context.total_input_tokens;
        let derived = tokens.filter(|_| used > 0.0).map(|t| (t * 100.0 / used).min(size));
        let reported = |window: &f64| tokens.is_none_or(|t| used <= 0.0 || (t * 100.0 / window - used).abs() <= 1.0);
        let window = configured.filter(reported).or(derived).unwrap_or(size);
        (window, tokens.unwrap_or(used / 100.0 * window))
    } else {
        (configured.unwrap_or(size), used / 100.0 * size)
    };
    let mut threshold = window - AUTOCOMPACT_BUFFER;
    if let Some(percent) = auto_compact.percent.filter(|p| *p > 0.0 && *p < 100.0) {
        threshold = threshold.min(window * percent / 100.0);
    }
    (threshold > 0.0 && size > 0.0).then(|| (tokens / threshold * 100.0).min(100.0))
}

impl Context {
    pub fn cell(&self, frame: &Frame) -> Cell {
        let (pct, growing) = self.motion.as_ref().map_or((None, false), |m| (Some(m.shown), m.growing));
        let gauge = Gauge { label: self.label, pct, growing, missing: None };
        Cell { icon: caps().icons.context(), head: gauge.head(), body: gauge.body(frame) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::style::strip;
    use crate::shared::payload::parse;

    fn line(json: &str, auto_compact: AutoCompact) -> String {
        let mut session = Session::detached(0);
        let context = read(&parse(json), auto_compact, &mut session);
        let cell = context.cell(&Frame { now: 0, bar_width: 0, tight: false });
        strip(&format!("{} {}", cell.head, cell.body))
    }

    fn legacy(used: f64, size: f64, auto_compact: AutoCompact) -> Option<f64> {
        let context =
            ContextWindow { used_percentage: Some(used), context_window_size: Some(size), ..Default::default() };
        compact_progress(&context, false, auto_compact)
    }

    #[test]
    fn claude_measures_progress_towards_auto_compact() {
        let json = r#"{"context_window":{"used_percentage":48,"context_window_size":200000}}"#;
        assert_eq!(line(json, AutoCompact::default()), "Compactar 57%");
    }

    #[test]
    fn override_only_lowers_the_threshold() {
        assert_eq!(legacy(40.0, 200_000.0, AutoCompact { percent: Some(50.0), ..AutoCompact::default() }), Some(80.0));
        assert_eq!(
            legacy(40.0, 200_000.0, AutoCompact { percent: Some(99.0), ..AutoCompact::default() }),
            legacy(40.0, 200_000.0, AutoCompact::default())
        );
    }

    #[test]
    fn a_smaller_auto_compact_window_moves_the_threshold() {
        let window = AutoCompact { window: Some(100_000.0), ..AutoCompact::default() };
        assert_eq!(legacy(30.0, 200_000.0, window).map(f64::round), Some(90.0));
        let full_1m = legacy(96.7, 1_000_000.0, AutoCompact::default()).map(f64::round);
        assert_eq!(full_1m, Some(100.0));
    }

    #[test]
    fn tiny_windows_have_no_threshold() {
        assert_eq!(legacy(10.0, 1_000.0, AutoCompact::default()), None);
    }

    #[test]
    fn a_saved_600k_window_measures_against_its_threshold() {
        let window = AutoCompact { window: Some(600_000.0), ..AutoCompact::default() };
        let used = 219_371.0 / 1_000_000.0 * 100.0;
        assert_eq!(legacy(used, 1_000_000.0, window).map(|p| (p * 10.0).round() / 10.0), Some(38.7));
    }

    #[test]
    fn claude_without_auto_compact_shows_raw_context() {
        let json = r#"{"context_window":{"used_percentage":48,"context_window_size":200000}}"#;
        assert_eq!(line(json, AutoCompact { enabled: false, ..AutoCompact::default() }), "Contexto 48%");
    }

    #[test]
    fn agy_shows_raw_context_usage() {
        let json = r#"{"product":"antigravity","context_window":{"used_percentage":40}}"#;
        assert_eq!(line(json, AutoCompact::default()), "Contexto 40%");
    }

    #[test]
    fn newer_claude_reports_usage_against_the_auto_compact_window() {
        let json = r#"{"version":"2.1.356","context_window":{"used_percentage":50,"context_window_size":1000000,
                       "total_input_tokens":200000}}"#;
        assert_eq!(line(json, AutoCompact::default()), "Compactar 54%");
    }

    #[test]
    fn a_configured_window_needs_no_token_count() {
        let json = r#"{"version":"2.1.400","context_window":{"used_percentage":50,"context_window_size":1000000}}"#;
        let window = AutoCompact { window: Some(400_000.0), ..AutoCompact::default() };
        assert_eq!(line(json, window), "Compactar 54%");
    }

    #[test]
    fn a_window_the_settings_do_not_show_follows_the_host() {
        let json = r#"{"version":"2.1.356","context_window":{"used_percentage":40,"context_window_size":1000000,
                       "total_input_tokens":200000}}"#;
        let saved = AutoCompact { window: Some(300_000.0), ..AutoCompact::default() };
        assert_eq!(line(json, saved), "Compactar 43%");
        let matching = AutoCompact { window: Some(500_000.0), ..AutoCompact::default() };
        assert_eq!(line(json, matching), "Compactar 43%");
    }

    #[test]
    fn older_claude_keeps_the_full_window_reading() {
        let json = r#"{"version":"2.1.335","context_window":{"used_percentage":20,"context_window_size":1000000,
                       "total_input_tokens":9000000}}"#;
        assert_eq!(line(json, AutoCompact { window: Some(400_000.0), ..AutoCompact::default() }), "Compactar 54%");
    }

    #[test]
    fn newer_claude_without_auto_compact_shows_the_full_window() {
        let json = r#"{"version":"2.1.356","context_window":{"used_percentage":50,"context_window_size":1000000,
                       "total_input_tokens":200000}}"#;
        assert_eq!(line(json, AutoCompact { enabled: false, ..AutoCompact::default() }), "Contexto 20%");
    }

    #[test]
    fn versions_are_compared_numerically() {
        assert!(window_relative(Some("2.1.336")) && window_relative(Some("2.10.0")) && window_relative(Some("3.0.0")));
        assert!(!window_relative(Some("2.1.99")) && !window_relative(Some("2.1")) && !window_relative(None));
    }
}
