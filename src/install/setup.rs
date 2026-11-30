use std::env;
use std::error::Error;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};
use toml_edit::{Array, DocumentMut, Item, Table, value};

use crate::install::hooks::{self, Event};
use crate::install::shim;
use crate::shared::telemetry;

const OLD_CODEX_ALIAS: &str = "codex-stt";
const QUIET_CODEX_ITEM: &str = "raw-output";

enum Config {
    Json { status_line: Option<Value>, guard: Option<(&'static [Event], &'static str)> },
    CodexToml,
    AgyPlugin,
}

struct Host {
    name: &'static str,
    settings: PathBuf,
    installed: PathBuf,
    config: Config,
    note: Option<&'static str>,
}

pub fn run() -> Vec<Result<String, String>> {
    let Some(home) = env::var_os("HOME").or_else(|| env::var_os("USERPROFILE")).map(PathBuf::from) else {
        return vec![Err("home directory not found; nothing configured".to_owned())];
    };
    let mut outcomes: Vec<Result<String, String>> = hosts(&home)
        .into_iter()
        .map(|host| {
            let outcome = if host.installed.is_dir() {
                configure(&host).map(|backup| {
                    let note = host.note.map(|note| format!("; {note}")).unwrap_or_default();
                    match backup {
                        Some(backup) => format!("configured (backup: {}){note}", backup.display()),
                        None => format!("configured{note}"),
                    }
                })
            } else {
                Ok("not installed, skipped".to_owned())
            };
            match outcome {
                Ok(message) => Ok(format!("{}: {message} -> {}", host.name, host.settings.display())),
                Err(err) => Err(format!("{}: not changed, {err} -> {}", host.name, host.settings.display())),
            }
        })
        .collect();
    match env::current_exe() {
        Ok(exe) => {
            outcomes.extend(remove_old_alias(&exe).map(Ok));
            if cfg!(windows) {
                outcomes.extend(shim::install(&exe));
            }
        }
        Err(err) => outcomes.push(Err(format!("codex: not intercepted ({err})"))),
    }
    outcomes
}

fn remove_old_alias(exe: &Path) -> Option<String> {
    let alias = exe.with_file_name(format!("{OLD_CODEX_ALIAS}{}", env::consts::EXE_SUFFIX));
    fs::symlink_metadata(&alias).ok()?;
    let removed = fs::remove_file(&alias).or_else(|_| {
        let stale = with_suffix(&alias, ".old");
        telemetry::remove("setup.alias", &stale);
        fs::rename(&alias, &stale)
    });
    Some(match removed {
        Ok(()) => format!("{OLD_CODEX_ALIAS}: removed, use `codex` -> {}", alias.display()),
        Err(err) => format!("{OLD_CODEX_ALIAS}: could not remove ({err}) -> {}", alias.display()),
    })
}

pub fn doctor() -> (Vec<String>, bool) {
    let exe = env::current_exe().ok();
    let mut lines = vec![format!(
        "status_cli {} at {}",
        env!("CARGO_PKG_VERSION"),
        exe.as_deref().map_or_else(|| "?".to_owned(), |exe| exe.display().to_string())
    )];
    let mut healthy = true;
    let binary = format!("status_cli{}", env::consts::EXE_SUFFIX);
    let on_path =
        env::var_os("PATH").is_some_and(|path| env::split_paths(&path).any(|dir| dir.join(&binary).is_file()));
    match (on_path, cfg!(windows)) {
        (true, _) => lines.push("ok      status_cli is on PATH".to_owned()),
        (false, true) => {
            healthy = false;
            lines.push("missing status_cli is not on PATH; rerun the installer".to_owned());
        }
        (false, false) => lines.push("info    status_cli is not on PATH; hosts use its full path".to_owned()),
    }
    let Some(home) = env::var_os("HOME").or_else(|| env::var_os("USERPROFILE")).map(PathBuf::from) else {
        lines.push("missing home directory not found".to_owned());
        return (lines, false);
    };
    let mut configured = 0;
    for host in hosts(&home) {
        let installed = host.installed.is_dir();
        let bytes = fs::read(&host.settings).ok();
        let zeroed = bytes.as_ref().is_some_and(|bytes| bytes.contains(&0));
        let ready = bytes.and_then(|bytes| String::from_utf8(bytes).ok()).is_some_and(|text| match &host.config {
            Config::Json { status_line, guard } => {
                (status_line.is_none() || text.contains("status_cli")) && (guard.is_none() || hooks::is_guard(&text))
            }
            Config::CodexToml => native_line_off(&text),
            Config::AgyPlugin => hooks::is_guard(&text),
        });
        lines.push(match (installed, ready) {
            (false, _) => format!("skip    {} is not installed", host.name),
            (true, _) if zeroed => {
                healthy = false;
                format!(
                    "broken  {} contains NUL bytes (a crash during a write, or a UTF-16 file); fix it or restore {} (taken before status_cli first changed it), then run status_cli setup",
                    host.settings.display(),
                    with_suffix(&host.settings, ".bak-status_cli").display()
                )
            }
            (true, true) => {
                configured += 1;
                format!("ok      {} -> {}", host.name, host.settings.display())
            }
            (true, false) => {
                healthy = false;
                format!("missing {} is not configured; run status_cli setup", host.name)
            }
        });
    }
    if configured == 0 {
        healthy = false;
        lines.push(
            "missing no host is configured; install Claude Code, agy or Codex and run status_cli setup".to_owned(),
        );
    }
    if cfg!(windows) {
        lines.extend(shim::doctor());
    }
    let errors = telemetry::recent_errors(5);
    lines.push(format!("info    error log: {} ({} recent)", telemetry::error_log().display(), errors.len()));
    lines.extend(errors.iter().map(|line| format!("        {line}")));
    let caps = crate::render::terminal::caps();
    lines.push(format!(
        "info    terminal: {:?} colors, {} glyphs, language {}",
        caps.depth,
        if caps.glyphs.pad == ' ' { "ASCII" } else { "Unicode" },
        crate::i18n::labels().code
    ));
    (lines, healthy)
}

fn hosts(home: &Path) -> [Host; 5] {
    let command = command();
    let config_dir = |var: &str, default: PathBuf| env::var_os(var).map_or(default, PathBuf::from);
    let claude = config_dir("CLAUDE_CONFIG_DIR", home.join(".claude"));
    let agy = home.join(".gemini").join("antigravity-cli");
    let codex = config_dir("CODEX_HOME", home.join(".codex"));
    [
        Host {
            name: "Claude Code",
            settings: claude.join("settings.json"),
            installed: claude,
            config: Config::Json {
                status_line: Some(json!({ "type": "command", "command": command, "refreshInterval": 1 })),
                guard: Some((hooks::CLAUDE_EVENTS, "claude")),
            },
            note: None,
        },
        Host {
            name: "Antigravity CLI",
            settings: agy.join("settings.json"),
            installed: agy.clone(),
            config: Config::Json {
                status_line: Some(json!({ "type": "command", "command": command, "enabled": true })),
                guard: None,
            },
            note: None,
        },
        Host {
            name: "Antigravity CLI usage guard",
            settings: home.join(".gemini").join("config").join("plugins").join(hooks::AGY_PLUGIN).join("hooks.json"),
            installed: agy,
            config: Config::AgyPlugin,
            note: None,
        },
        Host {
            name: "Codex CLI",
            settings: codex.join("config.toml"),
            installed: codex.clone(),
            config: Config::CodexToml,
            note: None,
        },
        Host {
            name: "Codex CLI usage guard",
            settings: codex.join("hooks.json"),
            installed: codex,
            config: Config::Json { status_line: None, guard: Some((hooks::CODEX_EVENTS, "codex")) },
            note: Some("trust the new hooks once with /hooks in Codex"),
        },
    ]
}

fn command() -> String {
    if cfg!(windows) {
        return "status_cli".to_owned();
    }
    match env::current_exe().and_then(|exe| exe.canonicalize()) {
        Ok(exe) => shell_quote(&exe.to_string_lossy()),
        Err(_) => "status_cli".to_owned(),
    }
}

fn shell_quote(path: &str) -> String {
    let plain = path.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_' | '-'));
    if plain { path.to_owned() } else { format!("'{}'", path.replace('\'', r"'\''")) }
}

fn configure(host: &Host) -> Result<Option<PathBuf>, Box<dyn Error>> {
    let existing = match fs::read(&host.settings) {
        Ok(bytes) => Some(bytes),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(err) => return Err(err.into()),
    };
    let text = existing.as_deref().map(|bytes| bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes));
    let updated = match &host.config {
        Config::Json { status_line, guard } => merge_json(text, status_line.as_ref(), *guard)?,
        Config::CodexToml => merge_codex(text.map(std::str::from_utf8).transpose()?.unwrap_or_default())?,
        Config::AgyPlugin => {
            let (manifest, hooks) = hooks::agy_plugin(&hooks::command(&command(), "agy"));
            let dir = host.settings.parent().ok_or("plugin directory not found")?;
            fs::create_dir_all(dir)?;
            fs::write(dir.join("plugin.json"), manifest)?;
            hooks
        }
    };
    let backup = match existing {
        Some(bytes) => {
            let backup = with_suffix(&host.settings, ".bak-status_cli");
            if !backup.exists() {
                write_synced(&backup, &bytes)?;
            }
            Some(backup)
        }
        None => None,
    };
    let staging = with_suffix(&host.settings, ".tmp-status_cli");
    write_synced(&staging, updated.as_bytes())?;
    fs::rename(&staging, &host.settings)?;
    Ok(backup)
}

fn write_synced(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut file = fs::File::create(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

fn merge_json(
    existing: Option<&[u8]>,
    wanted: Option<&Value>,
    guard: Option<(&[Event], &str)>,
) -> Result<String, Box<dyn Error>> {
    let mut settings = match existing.map(serde_json::from_slice).transpose()? {
        Some(Value::Object(map)) => map,
        Some(_) => return Err("settings file is not a JSON object".into()),
        None => Map::new(),
    };
    if let Some(Value::Object(wanted)) = wanted {
        let mut status_line = match settings.remove("statusLine") {
            Some(Value::Object(map)) => map,
            _ => Map::new(),
        };
        status_line.extend(wanted.clone());
        settings.insert("statusLine".to_owned(), Value::Object(status_line));
    }
    if let Some((events, host)) = guard {
        let Value::Object(map) = settings.entry("hooks").or_insert_with(|| json!({})) else {
            return Err("\"hooks\" in the settings file is not a JSON object".into());
        };
        hooks::merge(map, events, &hooks::command(&command(), host));
    }
    Ok(serde_json::to_string_pretty(&Value::Object(settings))? + "\n")
}

fn merge_codex(existing: &str) -> Result<String, Box<dyn Error>> {
    let mut document: DocumentMut = existing.parse()?;
    let tui = document.entry("tui").or_insert(Item::Table(Table::new()));
    let tui = tui.as_table_like_mut().ok_or("[tui] in config.toml is not a table")?;
    tui.insert("status_line", value([QUIET_CODEX_ITEM].into_iter().collect::<Array>()));
    Ok(document.to_string())
}

fn native_line_off(text: &str) -> bool {
    text.parse::<DocumentMut>().ok().is_some_and(|document| {
        let items = document.get("tui").and_then(|tui| tui.get("status_line")).and_then(Item::as_array);
        items.is_some_and(|items| {
            items.len() == 1 && items.get(0).and_then(toml_edit::Value::as_str) == Some(QUIET_CODEX_ITEM)
        })
    })
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_paths_only_when_a_shell_would_split_them() {
        assert_eq!(shell_quote("/home/ana/.local/bin/status_cli"), "/home/ana/.local/bin/status_cli");
        assert_eq!(shell_quote("/Users/Ana Lu/bin/status_cli"), "'/Users/Ana Lu/bin/status_cli'");
        assert_eq!(shell_quote("/tmp/o'neil/status_cli"), r"'/tmp/o'\''neil/status_cli'");
    }

    #[test]
    fn codex_merge_keeps_comments_and_other_settings() {
        let before =
            "# mine\nmodel = \"gpt\"\n\n[tui]\nscreen_reader_detection_done = true\n\n[tui.model_availability_nux]\n";
        let after = merge_codex(before).unwrap();
        assert!(after.starts_with("# mine\nmodel = \"gpt\"\n"));
        assert!(after.contains("screen_reader_detection_done = true"));
        assert!(after.contains("status_line = [\"raw-output\"]"));
        assert!(after.contains("[tui.model_availability_nux]"));
        assert!(merge_codex(&after).unwrap() == after);
        assert!(native_line_off(&after));
    }

    #[test]
    fn codex_native_line_counts_as_on_until_it_is_emptied() {
        assert!(!native_line_off(""));
        assert!(!native_line_off("[tui]\nstatus_line = []\n"));
        assert!(!native_line_off("[tui]\nstatus_line = [\"context-used\"]\n"));
        let replaced = merge_codex("[tui]\nstatus_line = [\"model-with-reasoning\", \"weekly-limit\"]\n").unwrap();
        assert!(native_line_off(&replaced));
    }

    #[test]
    fn codex_merge_creates_the_table_and_rejects_broken_toml() {
        assert!(merge_codex("").unwrap().contains("[tui]"));
        assert!(merge_codex("tui = 3").is_err());
        assert!(merge_codex("[broken").is_err());
    }
}
