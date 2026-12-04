mod console;
mod input;
mod stream;

use std::error::Error;
use std::ffi::OsString;
use std::io::{self, IsTerminal, Read, Write};
use std::process::Command;
use std::sync::atomic::{AtomicU16, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crossterm::terminal;
use portable_pty::{CommandBuilder, PtySize, native_pty_system};

pub use stream::STATUS_ROWS;
use stream::Stream;

use crate::shared::telemetry;

const MIN_ROWS: u16 = STATUS_ROWS + 2;
const TICK: Duration = Duration::from_millis(250);
const QUIET: Duration = Duration::from_millis(30);
const DRAIN: Duration = Duration::from_millis(60);
const SUBMIT_DELAY: Duration = Duration::from_millis(300);

type Writer = Mutex<Box<dyn Write + Send>>;

pub struct Launch {
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<(String, OsString)>,
}

enum Event {
    Output(Vec<u8>),
    Tick,
    Exit(u32),
}

pub fn run(
    launch: &Launch,
    resume_prompt: &'static str,
    mut status: impl FnMut(usize) -> (String, Option<u64>),
) -> Result<i32, Box<dyn Error>> {
    let Launch { program, args, env } = launch;
    let direct = || -> Result<i32, Box<dyn Error>> {
        Ok(Command::new(program).args(args).envs(env.iter().cloned()).status()?.code().unwrap_or(1))
    };
    let size = telemetry::logged("wrap.terminal", terminal::size()).filter(|(_, rows)| *rows >= MIN_ROWS);
    let Some((cols, rows)) = size.filter(|_| io::stdin().is_terminal() && io::stdout().is_terminal()) else {
        return direct();
    };

    let Ok(pair) = native_pty_system().openpty(pty_size(cols, rows)) else { return direct() };
    let mut command = CommandBuilder::new(program);
    command.args(args);
    for (key, value) in env {
        command.env(key, value);
    }
    command.cwd(std::env::current_dir()?);
    let Ok(console) = console::Mode::enter() else { return direct() };
    let mut child = match pair.slave.spawn_command(command) {
        Ok(child) => child,
        Err(_) => {
            drop(console);
            return direct();
        }
    };
    drop(pair.slave);

    let mut stream = Stream::new(cols, rows);
    let mut stdout = io::stdout().lock();
    stdout.write_all(&stream.reserve())?;
    stdout.flush()?;
    if cfg!(not(windows))
        && let Ok((col, row)) = crossterm::cursor::position()
    {
        stream.seed_cursor(row, col);
    }

    let (sender, events) = mpsc::channel();
    let mut reader = pair.master.try_clone_reader()?;
    let output = sender.clone();
    thread::spawn(move || {
        let mut buffer = [0u8; 16 * 1024];
        while let Ok(read @ 1..) = reader.read(&mut buffer) {
            if output.send(Event::Output(buffer[..read].to_vec())).is_err() {
                break;
            }
        }
    });
    let status_row = Arc::new(AtomicU16::new(*stream.status_rows().start()));
    let input_row = Arc::clone(&status_row);
    let writer: Arc<Writer> = Arc::new(Mutex::new(pair.master.take_writer()?));
    let last_key = Arc::new(AtomicU64::new(0));
    let (keys_writer, typed) = (Arc::clone(&writer), Arc::clone(&last_key));
    thread::spawn(move || {
        let mut buffer = [0u8; 4096];
        let mut stdin = io::stdin().lock();
        while let Ok(read @ 1..) = stdin.read(&mut buffer) {
            if input::is_typing(&buffer[..read]) {
                typed.store(epoch_millis(), Ordering::Relaxed);
            }
            let keys = input::drop_status_row_mouse(&buffer[..read], input_row.load(Ordering::Relaxed));
            if send(&keys_writer, &keys).is_err() {
                break;
            }
        }
    });
    let mut resumed = None;
    let resume = |limited_at: u64| {
        if resumed.replace(limited_at) == Some(limited_at) || last_key.load(Ordering::Relaxed) > limited_at {
            return;
        }
        let writer = Arc::clone(&writer);
        thread::spawn(move || {
            let typed = send(&writer, resume_prompt.as_bytes()).and_then(|()| {
                thread::sleep(SUBMIT_DELAY);
                send(&writer, b"\r")
            });
            telemetry::logged("wrap.resume", typed);
        });
    };
    let ticks = sender.clone();
    thread::spawn(move || {
        while ticks.send(Event::Tick).is_ok() {
            thread::sleep(TICK);
        }
    });
    thread::spawn(move || {
        let code = telemetry::logged("wrap.child", child.wait()).map_or(1, |status| status.exit_code());
        let _ = sender.send(Event::Exit(code));
    });

    let code = pump(
        &events,
        &mut stream,
        &mut stdout,
        &mut status,
        |cols, rows| {
            status_row.store(rows - STATUS_ROWS + 1, Ordering::Relaxed);
            telemetry::logged("wrap.pty", pair.master.resize(pty_size(cols, rows)));
        },
        resume,
    );
    stdout.write_all(&stream.release())?;
    stdout.flush()?;
    drop(console);
    Ok(code as i32)
}

fn pump(
    events: &Receiver<Event>,
    stream: &mut Stream,
    stdout: &mut impl Write,
    status: &mut impl FnMut(usize) -> (String, Option<u64>),
    mut resize: impl FnMut(u16, u16),
    mut resume: impl FnMut(u64),
) -> u32 {
    let mut frame = |cols: u16| {
        let (line, due) = status(cols as usize);
        if let Some(limited_at) = due {
            resume(limited_at);
        }
        line
    };
    let mut line = frame(stream.cols);
    let mut exit = None;
    let mut dirty = true;
    let mut awaiting_redraw = false;
    let mut last_output = Instant::now();
    loop {
        match events.recv_timeout(if exit.is_some() { DRAIN } else { QUIET }) {
            Ok(Event::Output(bytes)) => {
                telemetry::logged("wrap.stdout", stdout.write_all(&stream.child_output(&bytes)));
                last_output = Instant::now();
                awaiting_redraw = false;
                dirty = true;
            }
            Ok(Event::Tick) => {
                if let Some((cols, rows)) = telemetry::logged("wrap.terminal", terminal::size())
                    && rows >= MIN_ROWS
                    && (cols, rows) != (stream.cols, stream.rows)
                {
                    telemetry::logged("wrap.stdout", stdout.write_all(&stream.resize(cols, rows)));
                    resize(cols, rows);
                    awaiting_redraw = true;
                }
                line = frame(stream.cols);
                dirty = true;
            }
            Ok(Event::Exit(code)) => exit = Some(code),
            Err(RecvTimeoutError::Timeout) if exit.is_some() => return exit.unwrap_or(1),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return exit.unwrap_or(1),
        }
        if dirty && !awaiting_redraw && last_output.elapsed() >= QUIET && stream.can_draw() {
            telemetry::logged("wrap.stdout", stdout.write_all(&stream.status(&line)));
            dirty = false;
        }
        telemetry::logged("wrap.stdout", stdout.flush());
    }
}

fn pty_size(cols: u16, rows: u16) -> PtySize {
    PtySize { rows: rows - STATUS_ROWS, cols, pixel_width: 0, pixel_height: 0 }
}

fn send(writer: &Writer, bytes: &[u8]) -> io::Result<()> {
    let mut writer = writer.lock().map_err(|_| io::Error::other("PTY writer lock poisoned"))?;
    writer.write_all(bytes).and_then(|()| writer.flush())
}

fn epoch_millis() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}
