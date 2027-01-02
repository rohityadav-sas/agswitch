use std::fmt::Display;
use std::io::{self, IsTerminal, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::util::Styled;

pub(crate) const SPINNER_FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Ok,
    Warn,
    Err,
}

/// Leading glyph shared by status lines.
pub fn glyph(level: Level) -> String {
    match level {
        Level::Ok => "✓".green().bold(),
        Level::Warn => "!".yellow().bold(),
        Level::Err => "✗".red().bold(),
    }
}

/// One-line command result with a consistent leading glyph. Uses locked
/// writes that ignore output errors instead of panicking (e.g. /dev/full or
/// a closed pipe), unlike `println!`.
pub fn status(level: Level, msg: impl Display) {
    let line = format!("{} {msg}", glyph(level));
    if level == Level::Err {
        let mut stderr = io::stderr().lock();
        let _ = writeln!(stderr, "{line}");
    } else {
        let mut stdout = io::stdout().lock();
        let _ = writeln!(stdout, "{line}");
    }
}

/// Dim follow-up line shown under a status.
pub fn hint(msg: impl Display) {
    let mut stdout = io::stdout().lock();
    let _ = writeln!(stdout, "  {}", msg.to_string().dimmed());
}

// The panic hook also needs to restore the cursor in panic=abort builds.
static CURSOR_HIDDEN: AtomicBool = AtomicBool::new(false);

pub struct HiddenCursor;

pub fn hide_cursor() -> HiddenCursor {
    let mut out = io::stdout().lock();
    CURSOR_HIDDEN.store(true, Ordering::SeqCst);
    let _ = out.write_all(b"\x1b[?25l");
    let _ = out.flush();
    HiddenCursor
}

pub fn restore_cursor() {
    if CURSOR_HIDDEN.swap(false, Ordering::SeqCst) {
        let mut out = io::stdout().lock();
        let _ = out.write_all(b"\x1b[?25h");
        let _ = out.flush();
    }
}

impl Drop for HiddenCursor {
    fn drop(&mut self) {
        restore_cursor();
    }
}

struct SpinnerState {
    message: Arc<Mutex<String>>,
    stop: Arc<AtomicBool>,
    started_at: Instant,
    handle: Option<JoinHandle<()>>,
    /// True when stdout is piped but stderr is a terminal: draw there so
    /// piped progress is visible without polluting stdout (keeps --json pure).
    to_stderr: bool,
}

/// RAII guard: clears the progress line on drop, including error returns.
pub struct ProgressGuard;

impl Drop for ProgressGuard {
    fn drop(&mut self) {
        clear_progress();
    }
}

fn dumb_terminal() -> bool {
    std::env::var_os("TERM").is_some_and(|v| v == "dumb")
}

static SPINNER: OnceLock<Mutex<Option<SpinnerState>>> = OnceLock::new();

fn spinner_slot() -> &'static Mutex<Option<SpinnerState>> {
    SPINNER.get_or_init(|| Mutex::new(None))
}

fn format_progress_line(message: &str, frame: usize, elapsed_secs: u64) -> String {
    let glyph = SPINNER_FRAMES[frame % SPINNER_FRAMES.len()].dimmed();
    let elapsed = format!("({elapsed_secs}s)").dimmed();
    format!("{glyph} {}  {elapsed}", message.dimmed())
}

fn draw_progress(message: &str, frame: usize, started_at: Instant, to_stderr: bool) {
    let line = format_progress_line(message, frame, started_at.elapsed().as_secs());
    if to_stderr {
        let mut stderr = io::stderr().lock();
        let _ = write!(stderr, "\r\x1b[K{line}");
        let _ = stderr.flush();
    } else {
        let mut stdout = io::stdout().lock();
        let _ = write!(stdout, "\r\x1b[K{line}");
        let _ = stdout.flush();
    }
}

/// In-place animated progress line on a terminal. Falls back to stderr when
/// stdout is piped (so `ag --json | jq` still shows progress on a terminal).
pub fn progress_line(message: &str) {
    if dumb_terminal() {
        return;
    }
    let stdout_tty = io::stdout().is_terminal();
    let to_stderr = !stdout_tty && io::stderr().is_terminal();
    if !stdout_tty && !to_stderr {
        return;
    }
    let mut guard = spinner_slot().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(state) = guard.as_ref() {
        if let Ok(mut msg) = state.message.lock() {
            *msg = message.to_string();
        }
        draw_progress(message, 0, state.started_at, state.to_stderr);
        return;
    }

    let msg_arc = Arc::new(Mutex::new(message.to_string()));
    let stop = Arc::new(AtomicBool::new(false));
    let started_at = Instant::now();
    draw_progress(message, 0, started_at, to_stderr);

    let msg_bg = Arc::clone(&msg_arc);
    let stop_bg = Arc::clone(&stop);
    let handle = thread::spawn(move || {
        let mut frame: usize = 1;
        while !stop_bg.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(80));
            if stop_bg.load(Ordering::Relaxed) {
                break;
            }
            let current = msg_bg.lock().map(|m| m.clone()).unwrap_or_default();
            draw_progress(&current, frame, started_at, to_stderr);
            frame = frame.wrapping_add(1);
        }
    });

    *guard = Some(SpinnerState {
        message: msg_arc,
        stop,
        started_at,
        handle: Some(handle),
        to_stderr,
    });
}

pub fn clear_progress() {
    let taken = {
        let mut guard = spinner_slot().lock().unwrap_or_else(|e| e.into_inner());
        guard.take()
    };
    let to_stderr = taken.as_ref().is_some_and(|state| state.to_stderr);
    if let Some(mut state) = taken {
        state.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = state.handle.take() {
            let _ = handle.join();
        }
    }
    if io::stdout().is_terminal() && !to_stderr {
        let mut stdout = io::stdout().lock();
        let _ = write!(stdout, "\r\x1b[K");
        let _ = stdout.flush();
    } else if to_stderr {
        let mut stderr = io::stderr().lock();
        let _ = write!(stderr, "\r\x1b[K");
        let _ = stderr.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util;

    #[test]
    fn progress_line_includes_spinner_message_and_elapsed_time() {
        util::set_color_enabled(false);
        let line = format_progress_line("Switching to rohit@gmail.com...", 1, 2);
        assert_eq!(line, "⠙ Switching to rohit@gmail.com...  (2s)");
    }
}

fn transfer_size(bytes: u64) -> String {
    match bytes {
        0..=999 => format!("{bytes} B"),
        1000..=999_999 => format!("{} KB", bytes / 1000),
        _ => format!("{:.2} MB", bytes as f64 / 1_000_000.0),
    }
}

fn transfer_line(
    bytes: u64,
    total: u64,
    speed: u64,
    frame: usize,
    waiting: bool,
    done: bool,
    width: usize,
) -> String {
    let amount = transfer_size(bytes);
    let rate = if waiting {
        "waiting…".into()
    } else {
        format!("{}/s", transfer_size(speed))
    };
    let glyph = SPINNER_FRAMES[frame % SPINNER_FRAMES.len()];
    if !done && (total == 0 || bytes > total) {
        return if bytes == 0 {
            format!("  {glyph} Connecting…")
        } else {
            format!("  {glyph} {amount}   {rate}")
        };
    }
    let pct = if done {
        100
    } else {
        (bytes.saturating_mul(100) / total).min(99)
    };
    let blocks = if width < 65 { 10 } else { 20 };
    let filled = pct as usize * blocks / 100;
    let bar = format!(
        "{}{}",
        "▰".repeat(filled).green(),
        "▱".repeat(blocks - filled).dimmed()
    );
    let prefix = format!("  {bar}  {pct:>3}%");
    if width < 51 {
        return format!("{prefix}   {rate}");
    }
    format!("{prefix}   {amount} / {}   {rate}", transfer_size(total))
}

pub fn interactive_download() -> bool {
    !dumb_terminal() && io::stderr().is_terminal() && io::stdout().is_terminal()
}

fn download_frame(line: &str, previous: &str, done: bool) -> Option<String> {
    if !done && line == previous {
        return None;
    }
    // Overwrite first. Clearing before writing exposes a blank frame over RDP.
    let end = if done { "\n" } else { "" };
    Some(format!("\r{line}\x1b[K{end}"))
}

/// Use the real file size for both curl backends. Wake immediately at EOF
/// so even a fast download gets a final frame without a polling delay.
pub fn download_progress(
    path: &std::path::Path,
    transfer: impl FnOnce(Option<Arc<std::sync::atomic::AtomicU64>>) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    if !interactive_download() {
        return transfer(None);
    }
    let total = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let width = crate::render::terminal_width();
    thread::scope(|scope| {
        let (tx, rx) = std::sync::mpsc::channel();
        let size = total.clone();
        scope.spawn(move || {
            let started = Instant::now();
            let mut last = started;
            let mut prev = 0;
            let mut previous_line = String::new();
            let mut done = false;
            for frame in 0.. {
                let bytes = std::fs::metadata(path).map_or(0, |m| m.len());
                if bytes != prev {
                    last = Instant::now();
                    prev = bytes;
                }
                let speed = (bytes as f64 / started.elapsed().as_secs_f64().max(0.001)) as u64;
                let line = transfer_line(
                    bytes,
                    if done {
                        bytes
                    } else {
                        size.load(Ordering::Relaxed)
                    },
                    speed,
                    frame,
                    !done && last.elapsed() >= Duration::from_secs(3),
                    done,
                    width,
                );
                if let Some(output) = download_frame(&line, &previous_line, done) {
                    let _ = io::stderr().lock().write_all(output.as_bytes());
                    previous_line = line;
                }
                if done {
                    break;
                }
                match rx.recv_timeout(Duration::from_millis(150)) {
                    Ok(true) => done = true,
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                    _ => {
                        let _ = write!(io::stderr(), "\r\x1b[K");
                        break;
                    }
                }
            }
        });
        let result = transfer(Some(total));
        let _ = tx.send(result.is_ok());
        result
    })
}

#[test]
fn download_redraw_overwrites_before_erasing_the_tail() {
    assert_eq!(
        download_frame("Connecting…", "", false).unwrap(),
        "\rConnecting…\x1b[K"
    );
    assert_eq!(
        download_frame("100%", "100%", true).unwrap(),
        "\r100%\x1b[K\n"
    );
}

#[test]
fn unchanged_download_frames_are_silent() {
    assert!(download_frame("65% waiting", "65% waiting", false).is_none());
    assert!(download_frame("65% waiting", "65% 128 KB/s", false).is_some());
}

#[test]
fn download_frames_handle_unknown_sizes_stalls_and_completion() {
    let line = transfer_line(650000, 1000000, 128000, 0, false, false, 80);
    assert_eq!(line.matches('▰').count(), 13);
    assert!(line.contains("65%   650 KB / 1.00 MB   128 KB/s"));
    assert!(!line.contains("ETA"));
    assert!(!transfer_line(1234, 0, 20, 1, false, false, 80).contains('%'));
    assert!(transfer_line(2000, 3000, 0, 2, true, false, 80).contains("waiting"));
    assert!(transfer_line(100, 100, 200, 3, false, true, 80).contains("100%"));
}
