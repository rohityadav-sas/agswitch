//! The built-in panel rerenders on showInstanceHeader configuration
//! changes. Only touch the end of the object, under a Windows sharing
//! lock, and restore it before returning to account verification.
use super::{app_args, ide_servers, roaming};
use anyhow::{Context, Result, ensure};
use std::{
    collections::HashSet,
    fs::OpenOptions,
    io::{Read, Seek, SeekFrom, Write},
    os::windows::fs::OpenOptionsExt,
    path::Path,
    time::Duration,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_DELETE_ON_CLOSE, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
};

pub fn refresh_ide(hubs: &[crate::util::DaemonInfo]) -> Result<()> {
    refresh_for(hubs, Duration::from_millis(550))
}

pub(super) fn refresh_for(hubs: &[crate::util::DaemonInfo], hold: Duration) -> Result<()> {
    let mut seen = HashSet::new();
    for (pid, parent) in ide_servers() {
        if !hubs.iter().any(|d| d.pid == pid) {
            continue;
        }
        let args = app_args(parent);
        ensure!(!args.is_empty(), "cannot identify the IDE profile");
        let root = crate::onboarding::user_data_dir(&args)
            .unwrap_or_else(|| roaming().join("Antigravity IDE"));
        ensure!(root.is_absolute(), "ambiguous IDE profile");
        let path = root.join("User/settings.json");
        if seen.insert(path.clone()) {
            pulse(&path, hold).context("could not refresh the IDE panel")?;
        }
    }
    ensure!(!seen.is_empty(), "IDE backend exited");
    Ok(())
}

// Locate the closing brace and decide whether a separator is needed.
// JSONC permits comments after the brace and a trailing comma.
fn suffix(data: &[u8]) -> Result<(usize, String)> {
    let input = std::str::from_utf8(data)?.trim_start_matches('\u{feff}');
    let mut chars = input.char_indices().peekable();
    let mut tokens = String::new();
    let mut end = 0;
    while let Some((i, c)) = chars.next() {
        match c {
            '/' if chars.next_if(|(_, v)| *v == '/').is_some() => {
                chars.by_ref().find(|(_, v)| *v == '\n');
            }
            '/' if chars.next_if(|(_, v)| *v == '*').is_some() => loop {
                let (_, v) = chars.next().context("unterminated comment")?;
                if v == '*' && chars.next_if(|(_, w)| *w == '/').is_some() {
                    break;
                }
            },
            '"' => {
                let mut escaped = false;
                loop {
                    let (j, v) = chars.next().context("unterminated string")?;
                    if !escaped && v == '"' {
                        tokens.push_str(&input[i..=j]);
                        break;
                    }
                    escaped = !escaped && v == '\\';
                }
            }
            v if v.is_whitespace() => {}
            v => {
                tokens.push(v);
                end = data.len() - input.len() + i;
            }
        }
    }
    let value = !tokens.contains(r#""antigravity.showInstanceHeader":true"#);
    let key = format!(r#""antigravity.showInstanceHeader":{value}}}"#);
    if tokens.is_empty() {
        return Ok((data.len(), format!("\n{{{key}")));
    }
    ensure!(
        tokens.starts_with('{') && tokens.ends_with('}'),
        "unexpected settings format"
    );
    tokens.pop();
    let comma = if tokens.ends_with(['{', ',']) {
        ""
    } else {
        ","
    };
    Ok((end, format!("{comma}{key}")))
}

fn pulse(path: &Path, hold: Duration) -> Result<()> {
    let mut options = OpenOptions::new();
    options
        .read(true)
        .write(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    let mut file = match options.open(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => options
            .create_new(true)
            .custom_flags(FILE_FLAG_DELETE_ON_CLOSE)
            .open(path)?,
        other => other?,
    };
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.len() <= 4 * 1024 * 1024,
        "unexpected settings file"
    );
    let mut original = Vec::new();
    file.read_to_end(&mut original)?;
    let (offset, mut tail) = suffix(&original)?;
    tail.push_str(
        std::str::from_utf8(&original[offset..])?
            .strip_prefix('}')
            .unwrap_or(""),
    );
    let result = (|| -> Result<()> {
        file.seek(SeekFrom::Start(offset as u64))?;
        file.write_all(tail.as_bytes())?;
        file.sync_data()?;
        // Allow the IDE file watcher to debounce even on a busy desktop.
        std::thread::sleep(hold);
        Ok(())
    })();
    file.seek(SeekFrom::Start(offset as u64))?;
    file.write_all(&original[offset..])?;
    file.set_len(original.len() as u64)?;
    file.sync_data()?;
    result
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn handles_jsonc_and_preserves_the_original() {
        for (input, expected) in [
            ("{}", "\"antigravity.showInstanceHeader\":true}"),
            (
                "\u{feff}{\"x\": \"//}\"} // end",
                ",\"antigravity.showInstanceHeader\":true}",
            ),
            (
                "{ \"x\": 1, /* } */ }",
                "\"antigravity.showInstanceHeader\":true}",
            ),
            (
                "{\"antigravity.showInstanceHeader\": true}",
                ",\"antigravity.showInstanceHeader\":false}",
            ),
        ] {
            let (offset, tail) = suffix(input.as_bytes()).unwrap();
            assert_eq!(tail, expected);
            assert_eq!(input.as_bytes()[offset], b'}');
        }
        assert!(suffix(b"{/*").is_err());
        assert!(suffix(b"[]").is_err());
    }

    #[test]
    fn refresh_restores_existing_or_absent_file_and_respects_writer() -> Result<()> {
        let dir =
            std::env::temp_dir().join(format!("agswitch-refresh-test-{}", std::process::id()));
        fs::create_dir(&dir)?;
        let path = dir.join("settings.json");
        pulse(&path, Duration::ZERO)?;
        assert!(!path.exists());
        let contents = b"// settings\r\n{\"editor.fontSize\": 14,}\r\n";
        fs::write(&path, contents)?;
        let writer = OpenOptions::new().write(true).open(&path)?;
        assert!(pulse(&path, Duration::ZERO).is_err());
        drop(writer);
        pulse(&path, Duration::ZERO)?;
        assert_eq!(fs::read(&path)?, contents);
        fs::remove_file(path)?;
        fs::remove_dir(dir)?;
        Ok(())
    }
}
