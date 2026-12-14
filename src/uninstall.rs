use anyhow::{Context, Result};
use serde::Serialize;
use std::fs;
use std::path::{Path, PathBuf};

use crate::{store, util};

#[derive(Debug, Serialize)]
pub struct UninstallOutcome {
    pub uninstalled: bool,
    pub binary: PathBuf,
    pub alias: Option<PathBuf>,
    pub removed_paths: Vec<PathBuf>,
    pub keyring_entries_removed: usize,
    pub kept_data: bool,
    pub warnings: Vec<String>,
}

/// The running binary, resolved through symlinks such as `agswitch`.
pub fn binary_path() -> Result<PathBuf> {
    let path = std::env::current_exe().context("locating the running ag executable")?;
    Ok(path.canonicalize().unwrap_or(path))
}

/// The installer-created `agswitch` alias, when it points at this binary.
fn alias_path(binary: &Path) -> Option<PathBuf> {
    let alias = binary.parent()?.join("agswitch");
    if !fs::symlink_metadata(&alias).ok()?.file_type().is_symlink() {
        return None;
    }
    let target = fs::read_link(&alias).ok()?;
    let target = if target.is_absolute() {
        target
    } else {
        alias.parent()?.join(target)
    };
    (target.canonicalize().ok()? == binary).then_some(alias)
}

fn remove_data_dirs(dirs: &[PathBuf], warnings: &mut Vec<String>) -> Vec<PathBuf> {
    let mut removed = Vec::new();
    for dir in dirs {
        match fs::remove_dir_all(dir) {
            Ok(()) => removed.push(dir.clone()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                warnings.push(format!("could not remove {}: {error}", dir.display()));
            }
        }
    }
    removed
}

/// Remove ag itself. Data is kept when `keep_data` is set; Antigravity's own
/// active credential is never touched.
pub fn run(keep_data: bool) -> Result<UninstallOutcome> {
    let binary = binary_path()?;
    let alias = alias_path(&binary);
    let mut warnings = Vec::new();

    fs::remove_file(&binary).with_context(|| {
        format!(
            "could not remove {}; check the file permissions or remove it manually",
            binary.display()
        )
    })?;

    let mut removed_paths = vec![binary.clone()];
    let mut removed_alias = None;
    if let Some(alias) = alias {
        match fs::remove_file(&alias) {
            Ok(()) => {
                removed_paths.push(alias.clone());
                removed_alias = Some(alias);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                warnings.push(format!("could not remove {}: {error}", alias.display()));
            }
        }
    }

    let mut keyring_entries_removed = 0;
    if !keep_data {
        let purged = store::purge_saved_credentials();
        keyring_entries_removed = purged.removed;
        warnings.extend(purged.warnings);
        removed_paths.extend(remove_data_dirs(
            &[util::config_dir(), util::cache_dir(), util::data_dir()],
            &mut warnings,
        ));
    }

    Ok(UninstallOutcome {
        uninstalled: true,
        binary,
        alias: removed_alias,
        removed_paths,
        keyring_entries_removed,
        kept_data: keep_data,
        warnings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(name: &str) -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "ag-uninstall-{name}-{}-{stamp}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn finds_only_the_installer_alias() {
        let dir = temp_dir("alias");
        let binary = dir.join("ag");
        fs::write(&binary, b"binary").unwrap();
        std::os::unix::fs::symlink("ag", dir.join("agswitch")).unwrap();

        assert_eq!(alias_path(&binary), Some(dir.join("agswitch")));

        fs::remove_file(dir.join("agswitch")).unwrap();
        std::os::unix::fs::symlink("other", dir.join("agswitch")).unwrap();
        fs::write(dir.join("other"), b"other").unwrap();
        assert_eq!(alias_path(&binary), None);

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn removes_data_directories_and_ignores_missing_ones() {
        let dir = temp_dir("data");
        let config = dir.join("config");
        let cache = dir.join("cache");
        let data = dir.join("data");
        let missing = dir.join("missing");
        for path in [&config, &cache, &data] {
            fs::create_dir_all(path).unwrap();
        }
        fs::write(config.join("config.json"), b"{}").unwrap();

        let mut warnings = Vec::new();
        let removed = remove_data_dirs(
            &[config.clone(), cache.clone(), data.clone(), missing],
            &mut warnings,
        );
        assert_eq!(removed, vec![config.clone(), cache.clone(), data.clone()]);
        assert!(warnings.is_empty());
        for path in [&config, &cache, &data] {
            assert!(!path.exists());
        }

        let _ = fs::remove_dir_all(dir);
    }
}
