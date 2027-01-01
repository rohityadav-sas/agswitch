//! The IDE extension host runs agy with the same discovery directory as
//! the desktop and CLI. Require a live, same-user process chain and port.
use crate::util::{self, DaemonInfo};
use anyhow::{Context, Result, ensure};
use std::{
    fs,
    io::Write,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

#[path = "ide_refresh.rs"]
mod ide_refresh;
pub use ide_refresh::refresh_ide;

fn executable(pid: u32) -> Option<PathBuf> {
    let proc = PathBuf::from(format!("/proc/{pid}"));
    // SAFETY: geteuid has no preconditions.
    if proc.metadata().ok()?.uid() != unsafe { libc::geteuid() } {
        return None;
    }
    fs::read_link(proc.join("exe")).ok()
}

fn parent(pid: u32) -> Option<u32> {
    fs::read_to_string(format!("/proc/{pid}/status"))
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix("PPid:")?.trim().parse().ok())
}

fn matches_hub(args: &[String], port: u16, ide: &Path) -> bool {
    let port_arg = format!("--hub-port={port}");
    port != 0
        && args.iter().any(|a| a == "--hub")
        && args.contains(&port_arg)
        && (ide.file_name().is_some_and(|n| n == "antigravity-ide")
            || std::env::var_os("AGSWITCH_IDE_BINARY").as_deref() == Some(ide.as_os_str()))
}

fn host(hub: &DaemonInfo) -> Option<u32> {
    if executable(hub.pid)? != util::home_dir().join(".gemini/bin/agy") {
        return None;
    }
    let pid = parent(hub.pid)?;
    matches_hub(
        &util::proc_cmdline(hub.pid)?,
        hub.http_port,
        &executable(pid)?,
    )
    .then_some(pid)
}

fn profile(pid: u32) -> Result<PathBuf> {
    // The extension host gets an explicit profile even for a default launch.
    let args = util::proc_cmdline(pid).context("IDE host exited")?;
    crate::onboarding::user_data_dir(&args).context("cannot identify IDE profile")
}

pub fn ide_daemons() -> Vec<DaemonInfo> {
    let mut seen = std::collections::HashSet::new();
    util::daemon_files()
        .iter()
        .filter_map(|p| util::read_daemon_file(p))
        .filter(|hub| host(hub).is_some() && seen.insert(hub.pid))
        .collect()
}

fn marker(pid: u32) -> PathBuf {
    util::cache_dir().join(format!("ide-onboarding-{pid}"))
}

pub fn cancel_onboarding(pid: u32) {
    let _ = fs::remove_file(marker(pid));
}

pub fn start_onboarding(hub: &DaemonInfo, email: &str) -> Result<()> {
    let host = host(hub).context("IDE host exited")?;
    let owner = parent(host).context("IDE exited")?;
    let image = executable(owner).context("IDE exited")?;
    ensure!(Some(image) == executable(host), "unexpected IDE parent");
    let path = marker(hub.pid);
    let job = format!("{}-{}", std::process::id(), util::now_ts());
    util::write_atomic(&path, job.as_bytes(), 0o600)?;
    // Keep the email out of argv and the environment.
    let mut child = Command::new("/usr/bin/python3")
        .args(["-I", "-c", include_str!("ide_onboarding.py")])
        .arg(owner.to_string())
        .arg(hub.http_port.to_string())
        .arg(&path)
        .arg(job)
        .arg(util::lock_path())
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    child
        .stdin
        .take()
        .context("missing helper pipe")?
        .write_all(email.as_bytes())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "requires a running, signed-in Antigravity IDE"]
    fn linux_ide_smoke() -> Result<()> {
        let email = crate::store::read_active_credential()?
            .and_then(|c| c.email())
            .context("sign in first")?;
        let ide = super::super::Ide::discover(false);
        ensure!(ide.running(), "no IDE backend detected");
        for hub in &ide.hubs {
            ensure!(util::current_daemon().is_none_or(|desktop| desktop.pid != hub.pid));
            ensure!(profile(host(hub).context("IDE host exited")?)?.is_absolute());
        }
        ide.verify(&email)
    }

    #[test]
    fn requires_ide_parent_and_matching_hub_port() {
        let args = ["agy", "--hub", "--hub-port=1234"].map(String::from);
        let ide = Path::new("/opt/Antigravity IDE/antigravity-ide");
        assert!(matches_hub(&args, 1234, ide));
        assert!(!matches_hub(&args, 123, ide));
        assert!(!matches_hub(&args[2..], 1234, ide));
        for other in [
            "/bin/bash",
            "/opt/antigravity-app/antigravity-app",
            "/bin/antigravity-ide-helper",
        ] {
            assert!(!matches_hub(&args, 1234, Path::new(other)));
        }
    }
}
