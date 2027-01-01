use anyhow::{Context, Result};
use serde_json::{Map, Value};
use std::fs;
use std::path::{Path, PathBuf};

/// Mark an account as having seen Antigravity's post-onboarding terms modal.
///
/// The desktop app stores only the last accepted account in
/// `~/.config/Antigravity/app_storage.json`. When the window reloads on a
/// different account it shows the "One last thing before getting started..."
/// modal again. Writing the target email here is equivalent to clicking
/// Continue with both optional boxes left unchecked; it does not change the
/// telemetry or newsletter settings.
///
/// Returns whether the marker actually changed, so callers can show a one-time
/// notice instead of repeating it on every switch.
pub fn mark_accepted(email: &str, args: &[String]) -> Result<bool> {
    let path = storage_path(args)?;
    update_marker(&path, email, |changes| {
        let Some(hub) = crate::util::current_daemon() else {
            return false;
        };
        let Some(port) = crate::cdp::app_port(args) else {
            return false;
        };
        crate::cdp::publish_onboarding(port, hub.http_port, changes).is_ok()
    })
}

const USER: &str = "agy.onboarding.lastLoginUsername";
const TOS: &str = "agy.onboarding.lastLoginIsGcpTos";

fn update_marker(path: &Path, email: &str, publish: impl FnOnce(&Value) -> bool) -> Result<bool> {
    let mut root = read_storage(path)?;
    let object = root
        .as_object_mut()
        .context("Antigravity's app_storage.json is not a JSON object")?;
    // The renderer compares both fields exactly. Keep an existing enterprise
    // terms type and use the consumer default only for missing/invalid data.
    let tos = object
        .get(TOS)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("false");
    let changes = serde_json::json!({(USER): email, (TOS): tos});
    let changed =
        object.get(USER) != Some(&changes[USER]) || object.get(TOS) != Some(&changes[TOS]);
    // Even a matching file can leave a running renderer with a stale cache.
    // The native API serializes writes with the app and broadcasts the change.
    if !publish(&changes) && changed {
        object.insert(USER.into(), changes[USER].clone());
        object.insert(TOS.into(), changes[TOS].clone());
        write_storage(path, &root)?;
    }
    Ok(changed)
}

fn storage_path(args: &[String]) -> Result<PathBuf> {
    if let Some(dir) = user_data_dir(args) {
        return Ok(dir.join("app_storage.json"));
    }
    Ok(profile_dir().join("app_storage.json"))
}
pub fn profile_dir() -> PathBuf {
    #[cfg(windows)]
    let config = crate::windows::roaming();
    #[cfg(unix)]
    // Absolute XDG_CONFIG_HOME wins; empty/relative values are ignored (XDG
    // spec) and home_dir() itself falls back env -> passwd entry.
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| crate::util::home_dir().join(".config"));
    config.join("Antigravity")
}

pub(crate) fn user_data_dir(args: &[String]) -> Option<PathBuf> {
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if let Some(value) = arg.strip_prefix("--user-data-dir=") {
            if !value.is_empty() {
                return Some(PathBuf::from(value));
            }
            continue;
        }
        if arg == "--user-data-dir" {
            // A following flag is not a value; keep scanning instead of
            // treating "--something" as a directory path.
            match iter.next() {
                Some(value) if !value.starts_with("--") && !value.is_empty() => {
                    return Some(PathBuf::from(value));
                }
                _ => continue,
            }
        }
    }
    None
}

fn read_storage(path: &Path) -> Result<Value> {
    if !path.exists() {
        return Ok(Value::Object(Map::new()));
    }
    let data = fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    if data.trim().is_empty() {
        return Ok(Value::Object(Map::new()));
    }
    serde_json::from_str(&data).with_context(|| format!("parsing {}", path.display()))
}

fn write_storage(path: &Path, value: &Value) -> Result<()> {
    // Shared atomic writer: exclusive temp, cleanup on error, dir fsync.
    // Preserve the app file's existing permissions when there is one.
    #[cfg(windows)]
    let mode = 0o600;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    #[cfg(unix)]
    let mode = fs::metadata(path)
        .map(|meta| meta.permissions().mode() & 0o777)
        .unwrap_or(0o600);
    let mut data = serde_json::to_vec_pretty(value).context("serializing app_storage.json")?;
    data.push(b'\n');
    crate::util::write_atomic(path, &data, mode)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn matching_file_still_broadcasts_both_markers() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("agswitch-marker-{}", std::process::id()));
        fs::create_dir(&dir)?;
        let path = dir.join("app_storage.json");
        let mut data = json!({(USER):"a@example.org",(TOS):"true","telemetry":false});
        fs::write(&path, data.to_string())?;
        let mut published = false;
        assert!(!update_marker(&path, "a@example.org", |changes| {
            assert_eq!(changes, &json!({(USER):"a@example.org",(TOS):"true"}));
            published = true;
            true
        })?);
        assert!(published);
        assert!(update_marker(&path, "A@example.org", |_| false)?);
        data[USER] = json!("A@example.org");
        assert_eq!(read_storage(&path)?, data);
        fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn unavailable_bridge_falls_back_to_file() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("agswitch-offline-{}", std::process::id()));
        fs::create_dir(&dir)?;
        let path = dir.join("app_storage.json");
        assert!(update_marker(&path, "b@example.org", |_| false)?);
        assert_eq!(
            read_storage(&path)?,
            json!({(USER):"b@example.org",(TOS):"false"})
        );
        fs::remove_dir_all(dir)?;
        Ok(())
    }
}
