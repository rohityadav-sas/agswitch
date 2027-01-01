//! Windows-only removal of the invoked installation and optional user data.
use crate::{Cli, Command, ParseExit, util, windows};
use anyhow::{Context, Result, bail, ensure};
use std::{
    env, fs,
    io::{self, IsTerminal},
    os::windows::{fs::MetadataExt, process::CommandExt},
    path::Path,
    process::{Command as Process, Stdio},
};
use windows_sys::Win32::{
    Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT, System::Threading::CREATE_NO_WINDOW,
};

pub const HELP: &str = "\
Uninstall ag for Windows. Saved accounts and configuration are kept by default.

Usage: ag uninstall [--purge] [--yes]

Options:
      --purge  Delete agswitch accounts, configuration and cache for this user
  -y, --yes    Skip the purge confirmation
  -h, --help   Print help

Antigravity and its active Google session are left intact.";

pub fn parse(args: &[String]) -> std::result::Result<Cli, ParseExit> {
    let (mut purge, mut yes) = (false, false);
    for arg in args {
        match arg.as_str() {
            "--purge" => purge = true,
            "--yes" | "-y" => yes = true,
            "-h" | "--help" => return Err(ParseExit::Help(HELP)),
            other => return Err(ParseExit::Error(format!("unexpected argument '{other}'"))),
        }
    }
    Ok(Cli {
        command: Some(Command::Uninstall { purge, yes }),
        ..Cli::default()
    })
}

fn check_dir(dir: &Path) -> Result<bool> {
    match fs::symlink_metadata(dir) {
        Ok(m) => {
            ensure!(
                m.is_dir() && m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
                "refusing to follow a linked or invalid folder: {}",
                dir.display()
            );
            Ok(true)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

fn remove_empty(dir: &Path) -> Result<()> {
    match fs::remove_dir(dir) {
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::DirectoryNotEmpty | io::ErrorKind::NotFound
            ) =>
        {
            Ok(())
        }
        result => Ok(result?),
    }
}

fn digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit())
}

fn data_file(name: &str) -> bool {
    matches!(
        name,
        "config.json"
            | "accounts.json"
            | "state.json"
            | "restarts.json"
            | "ide-ack"
            | "ide-refresh"
            | "switch.lock"
    ) || name.strip_prefix("ide-onboarding-").is_some_and(digits)
        || name.strip_prefix("accounts.corrupt-").is_some_and(digits)
}

fn purge_files(dir: &Path, vault: bool) -> Result<()> {
    if !check_dir(dir)? {
        return Ok(());
    }
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let name = entry.file_name();
        let name = name.to_string_lossy();
        // Interrupted atomic writes use <stem>.tmp.<pid>-<counter>.
        let key = match name.split_once(".tmp.") {
            Some((stem, suffix))
                if suffix
                    .split_once('-')
                    .is_some_and(|(p, n)| digits(p) && digits(n)) =>
            {
                stem
            }
            _ => &name,
        };
        let owned = if vault {
            key.len() == 64 && key.bytes().all(|c| c.is_ascii_hexdigit())
        } else {
            data_file(key)
                || (key != name && matches!(key, "config" | "accounts" | "state" | "restarts"))
        };
        if owned {
            fs::remove_file(entry.path())
                .with_context(|| format!("removing {}", entry.path().display()))?;
        }
    }
    Ok(())
}

fn purge_data() -> Result<()> {
    let local = util::data_dir();
    let roaming = util::config_dir();
    let vault = local.join("vault");
    check_dir(&local)?;
    check_dir(&roaming)?;
    check_dir(&vault)?;
    let lock = util::lock_exclusive()?;
    #[cfg(not(test))]
    purge_legacy_credentials()?;
    purge_files(&vault, true)?;
    remove_empty(&vault)?;
    purge_files(&roaming, false)?;
    purge_files(&local, false)?;
    drop(lock);
    remove_empty(&local)?;
    remove_empty(&roaming)
}

// A shared bin directory may also contain The Silver Searcher (ag.exe).
// Inspect the embedded project identifier, never run a sibling executable.
fn is_ag_binary(path: &Path) -> Result<bool> {
    if fs::metadata(path)?.len() > 32 * 1024 * 1024 {
        return Ok(false);
    }
    let bytes = fs::read(path)?;
    let repo = crate::update::GITHUB_REPO.as_bytes();
    Ok(bytes.starts_with(b"MZ") && bytes.windows(repo.len()).any(|b| b == repo))
}

fn old_binary(name: &str) -> bool {
    if let Some(pid) = name
        .strip_prefix(".ag-old-")
        .and_then(|s| s.strip_suffix(".exe"))
    {
        return digits(pid);
    }
    name.strip_prefix(".ag-update-")
        .and_then(|s| s.strip_suffix(".old"))
        .and_then(|s| s.split_once('-'))
        .is_some_and(|(pid, hex)| {
            digits(pid) && hex.len() == 16 && hex.bytes().all(|c| c.is_ascii_hexdigit())
        })
}

fn powershell(script: &str) -> Result<Process> {
    let mut cmd = Process::new(windows::system_binary(
        "WindowsPowerShell/v1.0/powershell.exe",
    )?);
    cmd.creation_flags(CREATE_NO_WINDOW)
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .stdin(Stdio::null())
        .stdout(Stdio::null());
    Ok(cmd)
}

fn remove_path(dir: &Path) -> Result<()> {
    let status = powershell(include_str!("uninstall_path.ps1"))?
        .env("AG_REMOVE_DIR", dir)
        .status()?;
    ensure!(status.success(), "could not update user PATH");
    Ok(())
}

// A running image can be renamed but is locked until process exit.
// Retry deletion of only the unique retired file, never a new ag.exe.
fn retire(exe: &Path, dedicated: bool) -> Result<()> {
    let mut id = [0; 16];
    util::fill_random(&mut id)?;
    let retired = exe.with_file_name(format!(
        ".ag-uninstall-{:032x}.tmp",
        u128::from_le_bytes(id)
    ));
    let mut helper = powershell(
        r#"
$ErrorActionPreference = 'Stop'
$file = $env:AG_RETIRED
for ($i = 0; $i -lt 100; $i++) {
    try { [IO.File]::Delete($file); break } catch { Start-Sleep -Milliseconds 100 }
}
if ($env:AG_DEDICATED -eq 'true') {
    try { [IO.Directory]::Delete([IO.Path]::GetDirectoryName($file), $false) } catch {}
}
"#,
    )?;
    helper
        .env("AG_RETIRED", &retired)
        .env("AG_DEDICATED", dedicated.to_string())
        .stderr(Stdio::null());
    ensure!(!retired.try_exists()?, "temporary file already exists");
    fs::rename(exe, &retired).context("moving ag aside for removal")?;
    if let Err(e) = helper.spawn() {
        fs::rename(&retired, exe).context("restoring ag after cleanup failed to start")?;
        return Err(e.into());
    }
    Ok(())
}

pub fn run(purge: bool, yes: bool) -> Result<()> {
    if purge && !yes {
        ensure!(
            io::stdin().is_terminal(),
            "pass --yes (-y) to purge in a non-interactive shell"
        );
        let answer = util::select_with_prompt(
            "Uninstall ag and permanently delete all saved agswitch accounts, configuration and cache? [y/N] ",
        )?;
        if !matches!(answer.to_ascii_lowercase().as_str(), "y" | "yes") {
            bail!("cancelled");
        }
    }
    let exe = env::current_exe()?;
    let dir = exe.parent().context("missing installation directory")?;
    check_dir(dir)?;
    let programs = windows::local().join("Programs");
    let dedicated = ["ag", "agswitch"].iter().any(|name| {
        dir.as_os_str()
            .eq_ignore_ascii_case(programs.join(name).as_os_str())
    });
    let marker = dir.join(".agswitch-path");
    let marked = fs::symlink_metadata(&marker).is_ok_and(|m| m.is_file() && m.len() == 11)
        && fs::read(&marker).is_ok_and(|v| v == b"agswitch-v1");
    let managed = dedicated || marked;
    let mut shared = false;
    if purge {
        purge_data()?;
    }
    for item in fs::read_dir(dir)? {
        let item = item?;
        if item
            .path()
            .as_os_str()
            .eq_ignore_ascii_case(exe.as_os_str())
            || (marked && item.path() == marker)
        {
            continue;
        }
        let name = item.file_name().to_string_lossy().to_ascii_lowercase();
        let alias = matches!(name.as_str(), "ag.exe" | "agswitch.exe");
        if (alias || old_binary(&name))
            && item.file_type()?.is_file()
            && is_ag_binary(&item.path())?
        {
            fs::remove_file(item.path())
                .with_context(|| format!("removing {}", item.path().display()))?;
        } else {
            shared = true;
        }
    }
    if managed && !shared {
        remove_path(dir)?;
    }
    if marked {
        fs::remove_file(marker)?;
    }
    retire(&exe, dedicated)?;
    println!(
        "Uninstalled {}. {}",
        exe.display(),
        if purge {
            "Removed saved agswitch accounts, configuration and cache."
        } else {
            "Kept saved accounts and configuration."
        }
    );
    if managed && !shared {
        println!("Open a new terminal to refresh PATH.");
    }
    Ok(())
}

// Pre-3.4 Windows releases used generic Credential Manager entries.
// Match only agswitch-owned names. Never read credential payloads.
fn legacy_name(target: &str) -> bool {
    matches!(target, "index.agswitch" | "vault.agswitch")
        || target
            .strip_prefix("account:")
            .and_then(|n| n.strip_suffix(".agswitch"))
            .is_some_and(|email| email.contains('@'))
}

#[cfg(not(test))]
fn purge_legacy_credentials() -> Result<()> {
    use std::ptr::null_mut;
    use windows_sys::Win32::{Foundation::ERROR_NOT_FOUND, Security::Credentials::*};
    for prefix in ["account:*", "index.agswitch*", "vault.agswitch*"] {
        let filter: Vec<u16> = prefix.encode_utf16().chain([0]).collect();
        let mut count = 0;
        let mut entries = null_mut();
        // SAFETY: Windows owns the returned array and its NUL-terminated
        // target names until CredFree. Copy only names before deleting.
        let names = unsafe {
            if CredEnumerateW(filter.as_ptr(), 0, &mut count, &mut entries) == 0 {
                let e = io::Error::last_os_error();
                if e.raw_os_error() == Some(ERROR_NOT_FOUND as i32) {
                    continue;
                }
                return Err(e.into());
            }
            let mut names = Vec::new();
            for i in 0..count as usize {
                let entry = &**entries.add(i);
                if entry.Type != CRED_TYPE_GENERIC {
                    continue;
                }
                let p = entry.TargetName;
                let mut len = 0;
                while *p.add(len) != 0 {
                    len += 1;
                }
                let name = std::slice::from_raw_parts(p, len);
                if legacy_name(&String::from_utf16_lossy(name)) {
                    names.push(std::slice::from_raw_parts(p, len + 1).to_vec());
                }
            }
            CredFree(entries.cast());
            names
        };
        for name in names {
            if unsafe { CredDeleteW(name.as_ptr(), CRED_TYPE_GENERIC, 0) } == 0 {
                let e = io::Error::last_os_error();
                if e.raw_os_error() != Some(ERROR_NOT_FOUND as i32) {
                    return Err(e.into());
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_flags_and_help() {
        for flag in ["--yes", "-y"] {
            let cli = Cli::try_parse_from(["ag", "uninstall", flag, "--purge"])
                .ok()
                .unwrap();
            assert!(matches!(
                cli.command,
                Some(Command::Uninstall {
                    purge: true,
                    yes: true
                })
            ));
        }
        assert!(matches!(
            Cli::try_parse_from(["ag", "uninstall", "--help"]),
            Err(ParseExit::Help(_))
        ));
        assert!(matches!(
            Cli::try_parse_from(["ag", "help", "uninstall"]),
            Err(ParseExit::Help(_))
        ));
        assert!(Cli::try_parse_from(["ag", "uninstall", "--all"]).is_err());
        assert!(Cli::try_parse_from(["ag", "--purge"]).is_err());
    }

    #[test]
    fn cleanup_is_scoped_to_agswitch() {
        assert!(legacy_name("account:foo@example.invalid.agswitch"));
        assert!(legacy_name("index.agswitch"));
        assert!(legacy_name("vault.agswitch"));
        assert!(!legacy_name("gemini:antigravity-unified"));
        assert!(!legacy_name("account:foo@example.invalid.other"));
        assert!(!legacy_name("vault.agswitch-other"));
        assert!(old_binary(".ag-update-123-1234567890abcdef.old"));
        assert!(old_binary(".ag-old-9.exe"));
        assert!(!old_binary(".ag-old-test.exe"));
        assert!(!old_binary(".ag-update-123-user.old"));
    }

    #[test]
    fn isolated_purge_preserves_foreign_files() {
        if env::var_os("AG_PURGE_FIXTURE").is_none() {
            let dir = env::temp_dir().join(format!("agswitch purge {}", std::process::id()));
            fs::create_dir(&dir).unwrap();
            let out = Process::new(env::current_exe().unwrap())
                .args([
                    "--exact",
                    "uninstall::tests::isolated_purge_preserves_foreign_files",
                ])
                .env("AG_PURGE_FIXTURE", &dir)
                .env("APPDATA", dir.join("roaming"))
                .env("LOCALAPPDATA", dir.join("local"))
                .output()
                .unwrap();
            fs::remove_dir_all(&dir).unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stdout)
            );
            return;
        }
        let root = std::path::PathBuf::from(env::var_os("AG_PURGE_FIXTURE").unwrap());
        assert_eq!(util::data_dir(), root.join("local/agswitch"));
        assert_eq!(util::config_dir(), root.join("roaming/agswitch"));
        util::ensure_layout().unwrap();
        let vault = util::data_dir().join("vault");
        fs::create_dir(&vault).unwrap();
        let test_files = [
            util::accounts_path(),
            util::config_path(),
            util::state_path(),
            util::restarts_path(),
            util::cache_dir().join("ide-onboarding-1"),
            util::cache_dir().join("accounts.corrupt-123"),
            vault.join("b".repeat(64)),
        ];
        for path in &test_files {
            fs::write(path, b"dummy").unwrap();
        }
        let keep = vault.join("unrelated.txt");
        fs::write(&keep, b"keep").unwrap();
        purge_data().unwrap();
        assert!(test_files.iter().all(|p| !p.exists()));
        assert_eq!(fs::read(keep).unwrap(), b"keep");
    }
}
