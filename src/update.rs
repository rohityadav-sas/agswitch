//! Self-update from GitHub Releases.
//!
//! Official releases contain raw Linux and Windows x86_64 binaries
//! and a `SHA256SUMS` file. The download is verified before it replaces the
//! running executable.
//!
//! Threat model: the checksum file is served unsigned from the same release,
//! so it protects against corruption and truncated/mixed transfers, while
//! authenticity rests on TLS to github.com and control of the release
//! itself. A compromised release can therefore ship a matching checksum.
//! Hardening beyond this needs release signing, which is out of scope here.

use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;
use std::time::Duration;

pub const GITHUB_REPO: &str = "rohityadav-sas/agswitch";
pub const CURRENT: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Clone)]
pub struct UpdateOutcome {
    pub current: String,
    pub latest: String,
    pub updated: bool,
}

/// This platform's release asset, e.g. `ag-linux-x86_64`.
pub fn asset_name() -> Option<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => Some("ag-windows-x86_64.exe"),
        ("linux", "x86_64") => Some("ag-linux-x86_64"),
        _ => None,
    }
}

#[derive(Clone, PartialEq, Eq)]
enum PrePart {
    Num(u64),
    Str(String),
}

fn parse_version(value: &str) -> Option<(Vec<u64>, Option<Vec<PrePart>>)> {
    let value = value.trim().trim_start_matches('v');
    let (core, pre) = match value.split_once('-') {
        Some((core, pre)) => (core, Some(pre.split('+').next().unwrap_or(pre))),
        None => (value.split('+').next().unwrap_or(value), None),
    };
    let mut nums = Vec::new();
    for part in core.split('.') {
        nums.push(part.parse::<u64>().ok()?);
    }
    if nums.is_empty() {
        return None;
    }
    let pre = match pre {
        Some(text) if !text.is_empty() => Some(
            text.split('.')
                .map(|part| match part.parse::<u64>() {
                    Ok(n) => PrePart::Num(n),
                    Err(_) => PrePart::Str(part.to_string()),
                })
                .collect::<Vec<_>>(),
        ),
        _ => None,
    };
    Some((nums, pre))
}

fn compare_versions(a: &str, b: &str) -> Option<std::cmp::Ordering> {
    use std::cmp::Ordering;
    let (a_core, a_pre) = parse_version(a)?;
    let (b_core, b_pre) = parse_version(b)?;
    for i in 0..a_core.len().max(b_core.len()) {
        let ord = a_core
            .get(i)
            .copied()
            .unwrap_or(0)
            .cmp(&b_core.get(i).copied().unwrap_or(0));
        if ord != Ordering::Equal {
            return Some(ord);
        }
    }
    // A release outranks any of its prereleases (1.0.0 > 1.0.0-alpha).
    match (a_pre, b_pre) {
        (None, None) => Some(Ordering::Equal),
        (None, Some(_)) => Some(Ordering::Greater),
        (Some(_), None) => Some(Ordering::Less),
        (Some(a_parts), Some(b_parts)) => {
            for i in 0..a_parts.len().max(b_parts.len()) {
                let ord = match (a_parts.get(i), b_parts.get(i)) {
                    (None, Some(_)) => Ordering::Less,
                    (Some(_), None) => Ordering::Greater,
                    (Some(PrePart::Num(x)), Some(PrePart::Num(y))) => x.cmp(y),
                    (Some(PrePart::Num(_)), Some(PrePart::Str(_))) => Ordering::Less,
                    (Some(PrePart::Str(_)), Some(PrePart::Num(_))) => Ordering::Greater,
                    (Some(PrePart::Str(x)), Some(PrePart::Str(y))) => x.cmp(y),
                    (None, None) => Ordering::Equal,
                };
                if ord != Ordering::Equal {
                    return Some(ord);
                }
            }
            Some(Ordering::Equal)
        }
    }
}

pub fn is_newer(latest: &str, current: &str) -> bool {
    use std::cmp::Ordering;
    compare_versions(latest, current) == Some(Ordering::Greater)
}

fn ua() -> String {
    format!("ag/{CURRENT}")
}

fn latest_tag() -> Result<String> {
    let url = format!("https://github.com/{GITHUB_REPO}/releases/latest");
    let response = crate::http::update_request("HEAD", &url, &[("User-Agent", &ua())])
        .context("checking GitHub for the latest release")?;
    let status = response.status;
    ensure!(
        (200..400).contains(&status),
        "GitHub did not return the latest release (HTTP {status})"
    );
    let target = response.location.clone().unwrap_or_else(|| url.clone());
    let path = target
        .split('?')
        .next()
        .unwrap_or(&target)
        .trim_end_matches('/');
    let tag = path.rsplit('/').next().unwrap_or_default().to_string();
    ensure!(
        tag.starts_with('v') && tag.len() > 1,
        "GitHub returned an unexpected latest-release URL: {target}"
    );
    Ok(tag)
}

fn expected_sha(sums: &str, asset: &str) -> Option<String> {
    for line in sums.lines() {
        let mut fields = line.split_whitespace();
        let (Some(hash), Some(name)) = (fields.next(), fields.next()) else {
            continue;
        };
        let name = name.trim_start_matches('*');
        if name == asset && hash.len() == 64 && hash.chars().all(|c| c.is_ascii_hexdigit()) {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

fn sha256_of(path: &Path) -> Result<String> {
    let mut file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .with_context(|| format!("reading {}", path.display()))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

fn executable_path() -> Result<std::path::PathBuf> {
    let path = std::env::current_exe().context("locating the running ag executable")?;
    Ok(path.canonicalize().unwrap_or(path))
}

/// Create a uniquely-named file in `dir` with exclusive-create semantics
/// and a random suffix, so a pre-planted symlink or another process's file
/// at a predictable temp path is never followed or truncated.
fn exclusive_temp(dir: &Path, prefix: &str) -> Result<std::path::PathBuf> {
    #[cfg(unix)]
    use std::os::unix::fs::OpenOptionsExt;
    for _ in 0..16 {
        let mut suffix = [0u8; 8];
        crate::util::fill_random(&mut suffix)?;
        let hex: String = suffix.iter().map(|b| format!("{b:02x}")).collect();
        let path = dir.join(format!(".{prefix}-{}-{hex}", std::process::id()));
        #[cfg(windows)]
        let path = path.with_extension("exe");
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        opts.mode(0o600);
        match opts.open(&path) {
            Ok(_file) => return Ok(path),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e).with_context(|| format!("creating {}", path.display())),
        }
    }
    anyhow::bail!(
        "could not create a unique temporary file in {}",
        dir.display()
    )
}

fn ensure_writable(exe: &Path) -> Result<()> {
    let dir = exe
        .parent()
        .context("the ag executable has no parent directory")?;
    let probe = exclusive_temp(dir, "ag-update-probe").with_context(|| {
        format!(
            "cannot write to {}; reinstall in a user-writable directory or run the update \
             with enough permissions",
            dir.display()
        )
    })?;
    let _ = fs::remove_file(probe);
    Ok(())
}

fn check_cancelled() -> Result<()> {
    ensure!(!crate::util::interrupted(), "update cancelled");
    Ok(())
}

fn download_once(url: &str, path: &Path) -> Result<()> {
    crate::http::download(
        url,
        path,
        &[("User-Agent", &ua())],
        Duration::from_secs(900),
    )
}

fn download(url: &str, path: &Path) -> Result<()> {
    let mut last = None;
    for attempt in 0..3 {
        check_cancelled()?;
        let result = download_once(url, path);
        check_cancelled()?;
        match result {
            Ok(()) => return Ok(()),
            Err(error) => {
                last = Some(error);
                let _ = fs::remove_file(path);
                if attempt < 2 {
                    for _ in 0..20 {
                        check_cancelled()?;
                        std::thread::sleep(Duration::from_millis(100));
                    }
                }
            }
        }
    }
    Err(last.expect("download attempted at least once"))
}

#[cfg(any(windows, test))]
fn check_startup(success: bool, stdout: &[u8], expected: &str) -> Result<()> {
    ensure!(
        success && std::str::from_utf8(stdout).is_ok_and(|s| s.trim() == format!("ag {expected}")),
        "downloaded executable failed to report ag {expected}; keeping the current installation"
    );
    Ok(())
}

/// Check for and install the latest release if newer than the current version.
pub fn run() -> Result<UpdateOutcome> {
    let asset = asset_name().context(
        "self-update is only supported on Linux and Windows x86_64. \
         Build from source for other platforms.",
    )?;
    check_cancelled()?;
    let tag = latest_tag();
    check_cancelled()?;
    let tag = tag?;
    let latest = tag.trim_start_matches('v').to_string();
    if !is_newer(&latest, CURRENT) {
        return Ok(UpdateOutcome {
            current: CURRENT.into(),
            latest,
            updated: false,
        });
    }

    let exe = executable_path()?;
    ensure_writable(&exe)?;
    let dir = exe
        .parent()
        .context("the ag executable has no parent directory")?;
    // Reserve the name exclusively up front; the download then writes to a
    // path that cannot have been pre-planted as a symlink.
    let temp = exclusive_temp(dir, "ag-update")?;

    let result = (|| -> Result<()> {
        let base = format!("https://github.com/{GITHUB_REPO}/releases/download/{tag}");
        eprintln!("  Downloading ag v{latest}");
        download(&format!("{base}/{asset}"), &temp)?;

        let sums_resp = crate::http::update_request(
            "GET",
            &format!("{base}/SHA256SUMS"),
            &[("User-Agent", &ua())],
        )
        .context("downloading SHA256SUMS")?;
        ensure!(
            (200..300).contains(&sums_resp.status),
            "downloading SHA256SUMS failed (HTTP {})",
            sums_resp.status
        );
        check_cancelled()?;
        let sums = sums_resp.body;
        let expected = expected_sha(&sums, asset)
            .with_context(|| format!("SHA256SUMS has no entry for {asset}"))?;
        let actual = sha256_of(&temp)?;
        ensure!(
            actual == expected,
            "checksum mismatch, refusing to install a corrupted download"
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&temp, fs::Permissions::from_mode(0o755))
                .context("making the update executable")?;
        }

        // `temp` lives in the same directory as `exe`, so rename(2) atomically
        // replaces the running binary.
        #[cfg(windows)]
        {
            let probe = std::process::Command::new(&temp)
                .arg("--version")
                .output()
                .context("starting the downloaded ag executable before installation")?;
            check_startup(probe.status.success(), &probe.stdout, &latest)
                .with_context(|| format!("Windows startup check returned {}", probe.status))?;
            check_cancelled()?;
            crate::windows::replace_exe(&temp, &exe)?;
        }
        #[cfg(unix)]
        {
            check_cancelled()?;
            fs::rename(&temp, &exe).context("replacing the running executable")?;
        }
        if let Ok(dir_file) = File::open(dir) {
            let _ = dir_file.sync_all();
        }
        Ok(())
    })();

    if result.is_err() {
        let _ = fs::remove_file(&temp);
        check_cancelled()?;
    }
    result?;

    Ok(UpdateOutcome {
        current: CURRENT.into(),
        latest,
        updated: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interrupted_download_aborts_a_stalled_connection_without_retrying() {
        // The Ctrl+C flag is process-wide. Keep other parallel tests isolated.
        const CHILD: &str = "AG_TEST_STALLED_UPDATE";
        if std::env::var_os(CHILD).is_none() {
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "update::tests::interrupted_download_aborts_a_stalled_connection_without_retrying"])
                .env(CHILD, "1")
                .env("NO_PROXY", "*")
                .env("no_proxy", "*")
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stdout)
            );
            return;
        }

        // Accept the connection but never complete the TLS handshake.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("https://{}/asset", listener.local_addr().unwrap());
        let path = exclusive_temp(&std::env::temp_dir(), "ag-test-update").unwrap();
        let target = path.clone();
        let worker = std::thread::spawn(move || download(&url, &target));
        listener.set_nonblocking(true).unwrap();
        let start = std::time::Instant::now();
        let _connection = loop {
            if let Ok(connection) = listener.accept() {
                break connection;
            }
            assert!(start.elapsed() < Duration::from_secs(5), "no connection");
            std::thread::sleep(Duration::from_millis(10));
        };
        crate::util::INTERRUPTED.store(true, std::sync::atomic::Ordering::SeqCst);
        let interrupted = std::time::Instant::now();
        while !worker.is_finished() {
            assert!(
                interrupted.elapsed() < Duration::from_secs(4),
                "transfer did not stop"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        let error = worker.join().unwrap().unwrap_err();
        let _ = fs::remove_file(path);
        assert_eq!(error.to_string(), "update cancelled");
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }

    #[test]
    fn startup_requires_success_and_the_requested_version() {
        assert!(check_startup(true, b"ag 3.6.2\r\n", "3.6.2").is_ok());
        assert!(check_startup(false, b"ag 3.6.2", "3.6.2").is_err());
        for bad in ["", "ag 3.6.1", "ag 3.6.20", "other 3.6.2"] {
            assert!(check_startup(true, bad.as_bytes(), "3.6.2").is_err());
        }
    }

    #[test]
    fn compares_versions() {
        assert!(is_newer("1.2.0", "1.1.9"));
        assert!(is_newer("v2.0.0", "1.99.99"));
        assert!(!is_newer("1.1.0", "1.1.0"));
        assert!(!is_newer("1.0.9", "1.1.0"));
        assert!(!is_newer("main", "1.1.0"));
        // Extra core components and prerelease ordering.
        assert!(is_newer("1.2.3.4", "1.2.3"));
        assert!(is_newer("2.0.0", "2.0.0-alpha"));
        assert!(!is_newer("2.0.0-alpha", "2.0.0"));
        assert!(is_newer("2.0.0-beta", "2.0.0-alpha"));
        assert!(!is_newer("2.0.0-alpha.1", "2.0.0-alpha.beta"));
        assert!(!is_newer("2.0.0+build5", "2.0.0"));
    }

    #[test]
    fn parses_checksum_entries() {
        let sums = "aaaa  other\n\
                    bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb  ag-linux-x86_64\n";
        assert_eq!(
            expected_sha(sums, "ag-linux-x86_64").as_deref(),
            Some("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb")
        );
        assert_eq!(expected_sha(sums, "missing"), None);
    }

    #[test]
    fn rejects_non_sha_entries() {
        assert_eq!(
            expected_sha("nope  ag-linux-x86_64\n", "ag-linux-x86_64"),
            None
        );
    }

    #[test]
    fn asset_matches_the_platform() {
        #[cfg(all(windows, target_arch = "x86_64"))]
        assert_eq!(asset_name(), Some("ag-windows-x86_64.exe"));
        if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
            assert_eq!(asset_name(), Some("ag-linux-x86_64"));
        }
    }

    #[test]
    fn skips_blank_and_malformed_lines() {
        let sha = "a".repeat(64);
        let sums = format!("\n   \nnot-a-hash ag-linux-x86_64\n{sha}  ag-linux-x86_64\n");
        assert_eq!(
            expected_sha(&sums, "ag-linux-x86_64").as_deref(),
            Some(sha.as_str())
        );
    }
}
