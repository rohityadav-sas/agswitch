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
