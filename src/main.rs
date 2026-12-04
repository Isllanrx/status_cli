mod agy;
mod claude;
mod claude_rs;
mod codex;
mod i18n;
mod install;
mod render;
mod shared;
mod statusline;
mod usage;
mod wrap;

use std::env;
use std::error::Error;
use std::io::{self, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use install::{setup, update};
use render::style;
use shared::cache_dir;
use shared::payload::{self, Host, Payload};
use shared::state::Session;
use shared::telemetry::{self, Event, Timer};
use statusline::layout::Line;
use statusline::{clock, context, model, quota};
use usage::{guard, live};

const MAX_INPUT_BYTES: u64 = 1 << 20;
const PAD_CHARS: [char; 2] = ['\u{2800}', ' '];

fn main() {
    let invoked_as = env::args_os()
        .next()
        .and_then(|arg| PathBuf::from(arg).file_stem().map(|stem| stem.to_string_lossy().to_ascii_lowercase()));
    if let Some(name @ ("codex" | "agy")) = invoked_as.as_deref() {
        return run_shim(name, env::args().skip(1).collect());
    }
    match env::args().nth(1).as_deref() {
        Some("setup") => return run_setup(),
        Some("doctor") => {
            let (lines, healthy) = setup::doctor();
            lines.iter().for_each(|line| println!("{line}"));
            std::process::exit(if healthy { 0 } else { 1 });
        }
        Some("update") => match update::run() {
            Ok(message) => return println!("{message}"),
            Err(err) => {
                telemetry::error("update", &err);
                eprintln!("status_cli: {err}");
                std::process::exit(1);
            }
        },
        Some(live::COMMAND) => {
            let Some(host) = env::args().nth(2).as_deref().and_then(guard::host) else {
                eprintln!("status_cli: usage: status_cli {} <claude|codex|agy>", live::COMMAND);
                std::process::exit(2);
            };
            match live::refresh(&cache_dir(), host, now_millis()) {
                Ok(message) => return println!("{message}"),
                Err(err) => {
                    telemetry::error("usage.live", &err);
                    eprintln!("status_cli: {err}");
                    std::process::exit(1);
                }
            }
        }
        Some("agy") => {
            return run_agy(env::args().skip(2).collect(), env::var_os(codex::SHIM_VAR).map(PathBuf::from));
        }
        Some("codex") => {
            return run_codex(env::args().skip(2).collect(), env::var_os(codex::SHIM_VAR).map(PathBuf::from));
        }
        Some("claude-rs") => return run_claude_rs(env::args().skip(2).collect()),
        Some(claude_rs::CHILD) => exit_wrapped(claude_rs::child(&env::args().skip(2).collect::<Vec<_>>()), "claude-rs"),
        Some("guard") => {
            let Some(host) = env::args().nth(2).as_deref().and_then(guard::host) else {
                eprintln!("status_cli: usage: status_cli guard <claude|codex|agy>");
                std::process::exit(2);
            };
            if let Some(reply) = guard::run(host, &cache_dir(), now_millis()) {
                print!("{reply}");
            }
            return;
        }
        Some("--version" | "-V") => return println!("status_cli {}", env!("CARGO_PKG_VERSION")),
        _ => {}
    }
    let mut timer = Timer::start();
    let now = now_millis();
    let mut raw = None;
    let payload = read_input().and_then(|input| {
        timer.mark("stdin");
        let payload = parse(&input);
        timer.mark("parse");
        raw = Some(input);
        payload
    });
    if let (Ok(key), Ok(payload), Some(input)) = (env::var(agy::FEED_VAR), &payload, &raw)
        && payload.host() == Host::Agy
    {
        telemetry::logged("agy.feed", agy::store_feed(&cache_dir(), &key, input));
        return print!("{}", PAD_CHARS[0]);
    }
    let output = match &payload {
        Ok(payload) => {
            let session = Session::open(&cache_dir(), payload.session_key().as_deref(), now);
            let mut session = if payload.host() == Host::Agy { session.without_motion() } else { session };
            timer.mark("state_load");
            let line = line(payload, now, &mut session);
            timer.mark("features");
            let output = line.render(now);
            timer.mark("render");
            session.save();
            timer.mark("state_save");
            output
        }
        Err(err) => {
            telemetry::error("payload", err);
            format!("status_cli: {err}")
        }
    };
    telemetry::logged("stdout", io::stdout().lock().write_all(output.as_bytes()));
    timer.mark("stdout");
    update::auto(&cache_dir(), now);

    if let Some(path) = env::var_os("STATUS_CLI_LOG") {
        let error = payload.as_ref().err().map(ToString::to_string);
        let payload = payload.as_ref().ok();
        let event = Event {
            now,
            host: payload.map(|p| p.host().name()),
            session: payload.and_then(Payload::session_key),
            model: payload.and_then(|p| p.model.as_ref()?.display_name.clone()),
            effort: payload
                .and_then(|p| p.effort.as_ref().map(|e| e.level.clone()).or_else(|| p.execution_mode.clone())),
            line: style::strip(&output).trim_start_matches(PAD_CHARS).to_owned(),
            error,
        };
        telemetry::record(path.as_ref(), event, &timer);
    }
}

fn run_shim(name: &str, args: Vec<String>) {
    let shim = telemetry::logged("shim", env::current_exe()).and_then(|exe| exe.parent().map(Path::to_path_buf));
    let (guard, launch) = match name {
        "agy" => (agy::GUARD_VAR, agy::command(&args, shim.as_deref(), None)),
        _ => (codex::GUARD_VAR, codex::command(&args, shim.as_deref())),
    };
    if env::var_os(guard).is_some() || env::var_os(codex::SHIM_VAR).is_some() {
        let status = Command::new(&launch.program)
            .args(&launch.args)
            .envs(launch.env.iter().cloned())
            .env_remove(agy::FEED_VAR)
            .status();
        exit_with(status, &launch.program);
    }
    if let Some(dir) = &shim
        && let Some(exe) = codex::installed_status_cli(dir)
    {
        let forwarded = Command::new(&exe).arg(name).args(&args).env(codex::SHIM_VAR, dir).status();
        if let Some(status) = telemetry::logged("shim.forward", forwarded) {
            std::process::exit(status.code().unwrap_or(1));
        }
    }
    match name {
        "agy" => run_agy(args, shim),
        _ => run_codex(args, shim),
    }
}

fn exit_with(status: io::Result<ExitStatus>, program: &str) -> ! {
    match status {
        Ok(status) => std::process::exit(status.code().unwrap_or(1)),
        Err(err) => {
            telemetry::error("launch", format_args!("{program}: {err}"));
            eprintln!("status_cli: could not start {program}: {err}");
            std::process::exit(1);
        }
    }
}

fn run_codex(args: Vec<String>, shim: Option<PathBuf>) {
    let flag = |name: &str| args.iter().any(|arg| arg == name);
    let (watch, once) = (flag("--watch"), flag("--once"));
    let launching = !watch && !once;
    let launch = codex::command(&args, shim.as_deref());
    if launching && !codex::interactive(&args) {
        let status = Command::new(&launch.program).args(&launch.args).envs(launch.env.iter().cloned()).status();
        exit_with(status, &launch.program);
    }
    let mut reader = match env::current_dir() {
        Ok(cwd) if launching => codex::Reader::for_launch(now_millis(), cwd),
        _ => codex::Reader::latest(),
    };
    let mut sessions: Sessions = None;
    let auto_resume = env::var_os(codex::NO_AUTO_RESUME_VAR).is_none();
    let mut render = move |columns: Option<usize>| -> (String, Option<u64>) {
        let now = now_millis();
        let mut payload = match reader.read(now) {
            Ok(payload) => payload,
            Err(err) => {
                telemetry::error("codex.reader", &err);
                return (format!("status_cli: {err}"), None);
            }
        };
        payload.terminal_width = columns;
        let payload = payload.validated();
        (frame(&payload, now, &mut sessions), codex::resume_due(&payload, now).filter(|_| auto_resume))
    };
    let terminal_width = || terminal_size::terminal_size().map(|(width, _)| width.0 as usize);

    if once {
        println!("{}", render(terminal_width()).0);
        return;
    }
    if watch {
        loop {
            let mut stdout = io::stdout().lock();
            let (frame, _) = render(terminal_width());
            let (status, credit) = frame.split_once('\n').unwrap_or((&frame, ""));
            let written = write!(stdout, "\r\x1b[2K{status}\n\r\x1b[2K{credit}\x1b[1A\r").and_then(|()| stdout.flush());
            telemetry::logged("codex.watch", written);
            drop(stdout);
            thread::sleep(Duration::from_millis(1000 - now_millis() % 1000));
        }
    }
    let code = wrap::run(&launch, codex::RESUME_PROMPT, |columns| render(Some(columns)));
    exit_wrapped(code, &launch.program)
}

fn run_agy(args: Vec<String>, shim: Option<PathBuf>) {
    if !agy::interactive(&args) {
        let launch = agy::command(&args, shim.as_deref(), None);
        let status = Command::new(&launch.program)
            .args(&launch.args)
            .envs(launch.env.iter().cloned())
            .env_remove(agy::FEED_VAR)
            .status();
        exit_with(status, &launch.program);
    }
    let key = std::process::id().to_string();
    let Some(file) = agy::feed_file(&cache_dir(), &key) else { return };
    let exe = match env::current_exe() {
        Ok(exe) => exe,
        Err(err) => exit_wrapped(Err(err.into()), "status_cli"),
    };
    let launch = agy::command(&args, shim.as_deref(), Some((&key, &exe)));
    let mut feed = agy::Feed::new(file);
    let mut sessions: Sessions = None;
    let auto_resume = env::var_os(codex::NO_AUTO_RESUME_VAR).is_none();
    let code = wrap::run(&launch, agy::RESUME_PROMPT, |columns| {
        let now = now_millis();
        let mut payload = feed.read(now).unwrap_or_else(agy::waiting);
        payload.terminal_width = Some(columns);
        let due = feed.resume_due(&payload, now, agy_groups(&payload).as_ref()).filter(|_| auto_resume);
        (frame(&payload, now, &mut sessions), due)
    });
    feed.remove();
    exit_wrapped(code, &launch.program)
}

fn run_claude_rs(args: Vec<String>) {
    let once = args.iter().any(|arg| arg == claude_rs::ONCE_FLAG);
    let launch = claude_rs::command(&args);
    if !once && !claude_rs::interactive(&args) {
        exit_with(Command::new(&launch.program).args(&launch.args).status(), &launch.program);
    }
    let cwd = match env::current_dir() {
        Ok(cwd) => cwd,
        Err(err) => exit_wrapped(Err(err.into()), "status_cli"),
    };
    let mut reader = claude_rs::Reader::new(if once { 0 } else { now_millis() }, &cwd, &args);
    let mut sessions: Sessions = None;
    let mut render = move |columns: Option<usize>| {
        let now = now_millis();
        let mut payload = reader.read(now);
        payload.terminal_width = columns;
        frame(&payload.validated(), now, &mut sessions)
    };
    if once {
        return println!("{}", render(terminal_size::terminal_size().map(|(width, _)| width.0 as usize)));
    }
    let rows = terminal_size::terminal_size()
        .filter(|_| io::stdin().is_terminal() && io::stdout().is_terminal())
        .map_or(0, |(_, height)| height.0);
    let code = wrap::run(&claude_rs::padded(&args, rows), "", |columns| (render(Some(columns)), None));
    exit_wrapped(code, &launch.program)
}

type Sessions = Option<(Option<String>, Session)>;

fn frame(payload: &Payload, now: u64, sessions: &mut Sessions) -> String {
    let key = payload.session_key();
    if sessions.as_ref().is_none_or(|(open, _)| *open != key) {
        *sessions = Some((key.clone(), Session::open(&cache_dir(), key.as_deref(), now)));
    }
    let Some((_, state)) = sessions.as_mut() else { return String::new() };
    state.advance(now);
    let output = line(payload, now, state).render(now);
    state.save();
    output
}

fn exit_wrapped(code: Result<i32, Box<dyn Error>>, program: &str) -> ! {
    match code {
        Ok(code) => std::process::exit(code),
        Err(err) => {
            telemetry::error("wrap", format_args!("{program}: {err}"));
            eprintln!("status_cli: could not start {program}: {err}");
            std::process::exit(1);
        }
    }
}

fn now_millis() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

fn run_setup() {
    let mut failed = false;
    for outcome in setup::run() {
        match outcome {
            Ok(message) => println!("{message}"),
            Err(message) => {
                eprintln!("{message}");
                failed = true;
            }
        }
    }
    if failed {
        std::process::exit(1);
    }
}

fn read_input() -> Result<Vec<u8>, Box<dyn Error>> {
    let mut input = Vec::with_capacity(4096);
    io::stdin().lock().take(MAX_INPUT_BYTES).read_to_end(&mut input)?;
    Ok(input)
}

fn parse(input: &[u8]) -> Result<Payload, Box<dyn Error>> {
    Ok(serde_json::from_slice::<Payload>(input.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(input))?.validated())
}

fn line(payload: &Payload, now: u64, session: &mut Session) -> Line {
    let shared;
    let payload = if payload.metered {
        payload
    } else {
        live::schedule_refresh(&cache_dir(), payload.host(), now);
        shared = usage::share(&cache_dir(), payload, now);
        &shared
    };
    Line {
        model: model::read(payload),
        quotas: if payload.metered {
            Vec::new()
        } else {
            quota::read(payload, now, session, agy_groups(payload).as_ref())
        },
        context: context::read(
            payload,
            if payload.host() == Host::Claude { claude::auto_compact(payload) } else { claude::AutoCompact::default() },
            session,
        ),
        elapsed: clock::read(payload, session, now),
        columns: payload
            .terminal_width
            .or(env_number("COLUMNS").map(|c| (c as usize).min(payload::MAX_COLUMNS)))
            .filter(|&c| c > 0),
    }
}

fn agy_groups(payload: &Payload) -> Option<agy::Groups> {
    if payload.host() != Host::Agy {
        return None;
    }
    agy::load(&cache_dir())
}

fn env_number(name: &str) -> Option<f64> {
    let value = env::var(name).ok()?;
    telemetry::logged("env", value.trim().parse().map_err(|err| format!("{name}={value}: {err}")))
}
