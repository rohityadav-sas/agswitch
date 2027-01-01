//! Linux can unlink a running executable. Never search PATH for deletion.
use crate::{store, util};
use anyhow::{Context, Result, ensure};
use std::{
    env, fs,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::Path,
};

pub const HELP: &str = "\
Remove this installation of ag and its matching agswitch link.
Saved accounts, configuration and cache are kept by default.

Usage: ag uninstall [--purge]

Options:
      --purge  Permanently delete agswitch accounts, configuration and cache
  -h, --help   Print help

Antigravity and its signed-in session are left intact.";

fn check_executable(exe: &Path) -> Result<()> {
    let running = fs::metadata("/proc/self/exe")?;
    let installed = fs::symlink_metadata(exe)?;
    ensure!(
        installed.is_file() && installed.dev() == running.dev() && installed.ino() == running.ino(),
        "the installed executable changed; retry from the current installation"
    );
    Ok(())
}

fn purge(exe: &Path) -> Result<()> {
    let cache = util::cache_dir();
    let mut dirs = vec![util::config_dir(), util::data_dir()];
    // XDG roots may coincide. Keep the directory with the lock until last.
    dirs.dedup();
    dirs.retain(|dir| dir != &cache);
    dirs.push(cache);
    // Check before lock_exclusive creates directories or changes permissions.
    for dir in &dirs {
        ensure!(
            !dir.is_symlink(),
            "refusing to purge linked directory {}",
            dir.display()
        );
        if dir.try_exists()? {
            let resolved = dir.canonicalize()?;
            ensure!(
                dir.is_dir()
                    && !util::home_dir().canonicalize()?.starts_with(&resolved)
                    && !exe.starts_with(&resolved)
                    && !dir.join(".git").try_exists()?,
                "refusing to purge unexpected directory {}",
                dir.display()
            );
        }
    }
    ensure!(
        !util::lock_path().is_symlink(),
        "refusing a linked switch lock"
    );
    let _lock = util::lock_exclusive()?;
    check_executable(exe)?;
    store::purge_vault()
        .context("could not purge saved accounts; check the desktop keyring and retry")?;
    for dir in dirs {
        if dir.try_exists()? {
            fs::remove_dir_all(&dir).with_context(|| format!("removing {}", dir.display()))?;
        }
    }
    Ok(())
}

pub fn run(purge_data: bool) -> Result<()> {
    let exe = env::current_exe().context("locating the running ag executable")?;
    let bin = exe.parent().context("missing installation directory")?;
    check_executable(&exe)?;
    ensure!(
        matches!(
            exe.file_name().and_then(|n| n.to_str()),
            Some("ag" | "agswitch" | "ag-linux-x86_64")
        ),
        "unexpected executable name at {}",
        exe.display()
    );
    if purge_data {
        use std::os::unix::ffi::OsStrExt;
        let path = std::ffi::CString::new(bin.as_os_str().as_bytes())?;
        // SAFETY: path is a valid NUL-terminated directory name.
        ensure!(
            unsafe { libc::access(path.as_ptr(), libc::W_OK | libc::X_OK) } == 0,
            "cannot uninstall from {}; no data removed",
            bin.display()
        );
        purge(&exe)?;
    }
    let alias = bin.join("agswitch");
    if let Ok(link) = fs::read_link(&alias)
        && bin.join(link) == exe
    {
        fs::remove_file(&alias).with_context(|| format!("removing {}", alias.display()))?;
    }
    check_executable(&exe)?;
    fs::remove_file(&exe).with_context(|| format!("removing {}", exe.display()))?;
    println!("Removed {}", exe.display());
    if purge_data {
        println!("Removed saved accounts, configuration and cache. Antigravity session unchanged.");
    } else {
        println!("Kept saved accounts, configuration and cache.");
    }
    if let Some(path) = env::var_os("PATH")
        && let Some(other) = env::split_paths(&path).map(|p| p.join("ag")).find(|p| {
            p.metadata()
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
    {
        eprintln!(
            "Another ag executable remains on PATH at {}",
            other.display()
        );
    }
    Ok(())
}
