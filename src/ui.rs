use std::fmt::Display;
use std::io::{self, IsTerminal, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::util::Styled;

const SPINNER_FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Ok,
    Warn,
    Err,
}

/// Leading glyph shared by status lines and `ag doctor`.
pub fn glyph(level: Level) -> String {
    match level {
        Level::Ok => "✓".green().bold(),
        Level::Warn => "!".yellow().bold(),
        Level::Err => "✗".red().bold(),
    }
}

/// One-line command result with a consistent leading glyph.
pub fn status(level: Level, msg: impl Display) {
    let line = format!("{} {msg}", glyph(level));
    if level == Level::Err {
        eprintln!("{line}");
    } else {
        println!("{line}");
    }
}

/// Dim follow-up line shown under a status.
pub fn hint(msg: impl Display) {
    println!("  {}", msg.to_string().dimmed());
}

struct SpinnerState {
    message: Arc<Mutex<String>>,
    stop: Arc<AtomicBool>,
    started_at: Instant,
    handle: Option<JoinHandle<()>>,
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

fn draw_progress(message: &str, frame: usize, started_at: Instant) {
    let line = format_progress_line(message, frame, started_at.elapsed().as_secs());
    print!("\r\x1b[K{line}");
    let _ = io::stdout().flush();
}

/// In-place animated progress line on a terminal. `quiet` suppresses output entirely.
pub fn progress_line(message: &str, quiet: bool) {
    if quiet || !io::stdout().is_terminal() {
        return;
    }
    let mut guard = spinner_slot().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(state) = guard.as_ref() {
        if let Ok(mut msg) = state.message.lock() {
            *msg = message.to_string();
        }
        draw_progress(message, 0, state.started_at);
        return;
    }

    let msg_arc = Arc::new(Mutex::new(message.to_string()));
    let stop = Arc::new(AtomicBool::new(false));
    let started_at = Instant::now();
    draw_progress(message, 0, started_at);

    let msg_bg = Arc::clone(&msg_arc);
    let stop_bg = Arc::clone(&stop);
    let handle = thread::spawn(move || {
        let mut frame: usize = 1;
        while !stop_bg.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(80));
            if stop_bg.load(Ordering::Relaxed) {
                break;
            }
            let current = msg_bg
                .lock()
                .map(|m| m.clone())
                .unwrap_or_default();
            draw_progress(&current, frame, started_at);
            frame = frame.wrapping_add(1);
        }
    });

    *guard = Some(SpinnerState {
        message: msg_arc,
        stop,
        started_at,
        handle: Some(handle),
    });
}

pub fn clear_progress(quiet: bool) {
    if quiet || !io::stdout().is_terminal() {
        return;
    }
    let taken = {
        let mut guard = spinner_slot().lock().unwrap_or_else(|e| e.into_inner());
        guard.take()
    };
    if let Some(mut state) = taken {
        state.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = state.handle.take() {
            let _ = handle.join();
        }
    }
    print!("\r\x1b[K");
    let _ = io::stdout().flush();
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
