//! Self-update from GitHub Releases.
//!
//! Official releases contain one raw Linux x86_64 binary (`ag-linux-x86_64`)
//! and a `SHA256SUMS` file. The download is verified before it replaces the
//! running executable.

use anyhow::{Context, Result, ensure};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::Path;
use std::time::Duration;

pub const GITHUB_REPO: &str = "rohityadav-sas/agswitch";
pub const CURRENT: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Clone, Serialize)]
pub struct UpdateOutcome {
    pub current: String,
    pub latest: String,
    pub update_available: bool,
    pub updated: bool,
}

/// This platform's release asset, e.g. `ag-linux-x86_64`.
pub fn asset_name() -> Option<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => Some("ag-linux-x86_64"),
        _ => None,
    }
}

fn version_parts(value: &str) -> Option<(u64, u64, u64)> {
    let core = value.trim().trim_start_matches('v');
    let core = core.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    Some((
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
    ))
}

pub fn is_newer(latest: &str, current: &str) -> bool {
    matches!(
        (version_parts(latest), version_parts(current)),
        (Some(latest), Some(current)) if latest > current
    )
}

fn same_version(latest: &str, current: &str) -> bool {
    matches!(
        (version_parts(latest), version_parts(current)),
        (Some(latest), Some(current)) if latest == current
    )
}

fn offers_update(latest: &str, current: &str, force: bool) -> bool {
    is_newer(latest, current) || (force && same_version(latest, current))
}

fn http() -> Result<reqwest::blocking::Client> {
    reqwest::blocking::Client::builder()
        .user_agent(format!("ag/{CURRENT}"))
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(60))
        .build()
        .context("building the update HTTP client")
}

fn download_http() -> Result<reqwest::blocking::Client> {
    reqwest::blocking::Client::builder()
        .user_agent(format!("ag/{CURRENT}"))
        .connect_timeout(Duration::from_secs(15))
        // A release is ~12 MB and some connections are slow but healthy; a
        // five-minute cap failed real updates. `download` retries a stalled
        // attempt.
        .timeout(Duration::from_secs(900))
        .build()
        .context("building the download HTTP client")
}

fn latest_tag(client: &reqwest::blocking::Client) -> Result<String> {
    let url = format!("https://github.com/{GITHUB_REPO}/releases/latest");
    let response = client
        .head(url)
        .send()
        .context("checking GitHub for the latest release")?
        .error_for_status()
        .context("GitHub did not return the latest release")?;
    let tag = response
        .url()
        .path()
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .to_string();
    ensure!(
        tag.starts_with('v') && tag.len() > 1,
        "GitHub returned an unexpected latest-release URL: {}",
        response.url()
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

fn ensure_writable(exe: &Path) -> Result<()> {
    let dir = exe
        .parent()
        .context("the ag executable has no parent directory")?;
    let probe = dir.join(format!(".ag-update-probe-{}", std::process::id()));
    File::create(&probe).with_context(|| {
        format!(
            "cannot write to {}; reinstall with install.sh or run the update \
             with enough permissions",
            dir.display()
        )
    })?;
    let _ = fs::remove_file(probe);
    Ok(())
}

fn download_once(client: &reqwest::blocking::Client, url: &str, path: &Path) -> Result<()> {
    let mut response = client
        .get(url)
        .send()
        .with_context(|| format!("downloading {url}"))?
        .error_for_status()
        .with_context(|| format!("downloading {url}"))?;
    let mut file = File::create(path).with_context(|| format!("creating {}", path.display()))?;
    std::io::copy(&mut response, &mut file)
        .with_context(|| format!("writing {}", path.display()))?;
    file.flush()?;
    Ok(())
}

fn download(client: &reqwest::blocking::Client, url: &str, path: &Path) -> Result<()> {
    let mut last = None;
    for attempt in 0..3 {
        match download_once(client, url, path) {
            Ok(()) => return Ok(()),
            Err(error) => {
                last = Some(error);
                let _ = fs::remove_file(path);
                if attempt < 2 {
                    std::thread::sleep(Duration::from_secs(2));
                }
            }
        }
    }
    Err(last.expect("download attempted at least once"))
}

/// Check for or install the latest release. `check_only` stops after reporting,
/// `force` reinstalls even when the current version is already latest.
pub fn run(check_only: bool, force: bool) -> Result<UpdateOutcome> {
    let asset = asset_name().context(
        "self-update is only supported on Linux x86_64. \
         Build from source for other platforms.",
    )?;
    let client = http()?;
    let tag = latest_tag(&client)?;
    let latest = tag.trim_start_matches('v').to_string();
    let update_available = offers_update(&latest, CURRENT, force);

    if check_only || !update_available {
        return Ok(UpdateOutcome {
            current: CURRENT.into(),
            latest,
            update_available,
            updated: false,
        });
    }

    let exe = executable_path()?;
    ensure_writable(&exe)?;
    let dir = exe
        .parent()
        .context("the ag executable has no parent directory")?;
    let temp = dir.join(format!(".ag-update-{}", std::process::id()));
    let _ = fs::remove_file(&temp);

    let result = (|| -> Result<()> {
        let base = format!("https://github.com/{GITHUB_REPO}/releases/download/{tag}");
        eprintln!("Downloading ag v{latest}...");
        let download_client = download_http()?;
        download(&download_client, &format!("{base}/{asset}"), &temp)?;

        let sums = client
            .get(format!("{base}/SHA256SUMS"))
            .send()
            .context("downloading SHA256SUMS")?
            .error_for_status()
            .context("downloading SHA256SUMS")?
            .text()
            .context("reading SHA256SUMS")?;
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

        self_replace::self_replace(&temp).context("replacing the running executable")?;
        let _ = fs::remove_file(&temp);
        Ok(())
    })();

    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result?;

    Ok(UpdateOutcome {
        current: CURRENT.into(),
        latest,
        update_available: true,
        updated: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_versions() {
        assert!(is_newer("1.2.0", "1.1.9"));
        assert!(is_newer("v2.0.0", "1.99.99"));
        assert!(!is_newer("1.1.0", "1.1.0"));
        assert!(!is_newer("1.0.9", "1.1.0"));
        assert!(!is_newer("main", "1.1.0"));
    }

    #[test]
    fn force_never_downgrades() {
        assert!(offers_update("1.1.0", "1.1.0", true));
        assert!(!offers_update("1.0.1", "1.1.0", true));
        assert!(offers_update("1.2.0", "1.1.0", false));
        assert!(!offers_update("1.1.0", "1.1.0", false));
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
        if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
            assert_eq!(asset_name(), Some("ag-linux-x86_64"));
        }
        if cfg!(all(windows, target_arch = "x86_64")) {
            assert_eq!(asset_name(), None);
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
