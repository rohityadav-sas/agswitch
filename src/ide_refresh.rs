//! The built-in panel rerenders on showInstanceHeader configuration
//! changes. Only touch the end of the object, under a file lock,
//! and restore it before returning to account verification.
#[cfg(windows)]
use super::{app_args, ide_servers, roaming};
use anyhow::{Context, Result, ensure};
#[cfg(windows)]
use std::os::windows::fs::OpenOptionsExt;
use std::{
    collections::HashSet,
    fs::OpenOptions,
    io::{Read, Seek, SeekFrom, Write},
    path::Path,
    time::Duration,
};
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_DELETE_ON_CLOSE, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
};

pub fn refresh_ide(hubs: &[crate::util::DaemonInfo]) -> Result<()> {
    refresh_for(hubs, Duration::from_millis(550))
}

pub(super) fn refresh_for(hubs: &[crate::util::DaemonInfo], hold: Duration) -> Result<()> {
    let mut seen = HashSet::new();
    #[cfg(windows)]
    let servers = ide_servers();
    #[cfg(unix)]
    let servers = hubs
        .iter()
        .filter_map(|hub| super::host(hub).map(|pid| (hub.pid, pid)));
    for (pid, parent) in servers {
        if !hubs.iter().any(|d| d.pid == pid) {
            continue;
        }
        #[cfg(unix)]
        let root = super::profile(parent)?;
        #[cfg(windows)]
        let root = {
            let args = app_args(parent);
            ensure!(!args.is_empty(), "cannot identify the IDE profile");
            crate::onboarding::user_data_dir(&args)
                .unwrap_or_else(|| roaming().join("Antigravity IDE"))
        };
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
    // Allow the IDE file watcher to debounce even on a busy desktop.
    with_header_change(path, || std::thread::sleep(hold))
}

fn with_header_change(path: &Path, refresh: impl FnOnce()) -> Result<()> {
    #[cfg(windows)]
    let mut options = OpenOptions::new();
    #[cfg(windows)]
    options
        .read(true)
        .write(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    #[cfg(windows)]
    let mut file = match options.open(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => options
            .create_new(true)
            .custom_flags(FILE_FLAG_DELETE_ON_CLOSE)
            .open(path)?,
        other => other?,
    };
    #[cfg(unix)]
    let (mut file, created) = {
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
        let mut options = OpenOptions::new();
        options
            .read(true)
            .write(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        let (file, created) = match options.open(path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                (options.create_new(true).open(path)?, true)
            }
            other => (other?, false),
        };
        let meta = file.metadata()?;
        ensure!(
            meta.nlink() == 1 && meta.uid() == unsafe { libc::geteuid() },
            "unexpected settings owner or link"
        );
        // SAFETY: the file owns a valid descriptor throughout this call.
        use std::os::fd::AsRawFd;
        ensure!(
            unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0,
            "settings file busy"
        );
        (file, created)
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
        refresh();
        Ok(())
    })();
    #[cfg(unix)]
    if result.is_ok() {
        // Linux locks are advisory. Preserve edits and atomic replacements.
        use std::os::unix::fs::MetadataExt;
        let current = std::fs::symlink_metadata(path)?;
        ensure!(
            current.dev() == meta.dev() && current.ino() == meta.ino(),
            "settings replaced during refresh"
        );
        file.rewind()?;
        let mut contents = Vec::new();
        (&mut file)
            .take(original.len() as u64 + tail.len() as u64 + 1)
            .read_to_end(&mut contents)?;
        ensure!(
            contents.strip_prefix(&original[..offset]) == Some(tail.as_bytes()),
            "settings edited during refresh"
        );
        if created {
            return Ok(std::fs::remove_file(path)?);
        }
    }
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

    #[cfg(unix)]
    #[test]
    fn refresh_preserves_concurrent_edits_and_rejects_links() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("agswitch-edit-test-{}", std::process::id()));
        fs::create_dir(&dir)?;
        let path = dir.join("settings.json");
        let edit = br#"{"editor.fontSize":16}"#;
        for replace in [false, true] {
            let result = with_header_change(&path, || {
                assert!(
                    fs::read_to_string(&path)
                        .unwrap()
                        .contains("showInstanceHeader")
                );
                if replace {
                    let temp = dir.join("new");
                    fs::write(&temp, edit).unwrap();
                    fs::rename(temp, &path).unwrap();
                } else {
                    fs::write(&path, edit).unwrap();
                }
            });
            assert!(result.is_err());
            assert_eq!(fs::read(&path)?, edit);
        }
        let link = dir.join("link");
        std::os::unix::fs::symlink(&path, &link)?;
        assert!(pulse(&link, Duration::ZERO).is_err());
        assert_eq!(fs::read(&path)?, edit);
        fs::remove_dir_all(dir)?;
        Ok(())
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
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            assert_eq!(unsafe { libc::flock(writer.as_raw_fd(), libc::LOCK_EX) }, 0);
        }
        assert!(pulse(&path, Duration::ZERO).is_err());
        drop(writer);
        pulse(&path, Duration::ZERO)?;
        assert_eq!(fs::read(&path)?, contents);
        fs::remove_file(path)?;
        fs::remove_dir(dir)?;
        Ok(())
    }
}
