use std::fmt::Display;
use std::io::{self, IsTerminal, Write};

use crate::util::Styled;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Ok,
    Warn,
    Err,
    Info,
}

/// Leading glyph shared by status lines and `ag doctor`.
pub fn glyph(level: Level) -> String {
    match level {
        Level::Ok => "✓".green().bold(),
        Level::Warn => "!".yellow().bold(),
        Level::Err => "✗".red().bold(),
        Level::Info => "·".dimmed(),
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

/// In-place progress line on a terminal. `quiet` suppresses output entirely.
pub fn progress_line(message: &str, quiet: bool) {
    if !quiet && io::stdout().is_terminal() {
        print!("\r\x1b[K  {}", message.dimmed());
        let _ = io::stdout().flush();
    }
}

pub fn clear_progress(quiet: bool) {
    if !quiet && io::stdout().is_terminal() {
        print!("\r\x1b[K");
        let _ = io::stdout().flush();
    }
}
