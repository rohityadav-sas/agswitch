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
    let mut root = read_storage(&path)?;
    let object = root
        .as_object_mut()
        .context("Antigravity's app_storage.json is not a JSON object")?;
    let email_matches = object
        .get("agy.onboarding.lastLoginUsername")
        .and_then(Value::as_str)
        .is_some_and(|saved| saved.eq_ignore_ascii_case(email));
    // The app compares the stored TOS type too. Consumer accounts use
    // "false"; enterprise/GCP accounts keep their own non-empty string
    // value. Anything else (missing, null, boolean, empty) is garbage left
    // by another writer and must be repaired, not treated as accepted:
    // mere key presence previously made the modal reappear forever.
    let tos_key = "agy.onboarding.lastLoginIsGcpTos";
    let tos_ok = matches!(
        object.get(tos_key),
        Some(Value::String(s)) if !s.is_empty()
    );
    if email_matches && tos_ok {
        return Ok(false);
    }
    object.insert(
        "agy.onboarding.lastLoginUsername".into(),
        Value::String(email.to_string()),
    );
    if !tos_ok {
        object.insert(tos_key.into(), Value::String("false".into()));
    }
    write_storage(&path, &root)?;
    Ok(true)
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
