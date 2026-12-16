use anyhow::{Context, Result};
use serde_json::{Map, Value};
use std::fs;
use std::io::Write;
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
pub fn mark_accepted(email: &str) -> Result<bool> {
    let path = storage_path()?;
    let mut root = read_storage(&path)?;
    let object = root
        .as_object_mut()
        .context("Antigravity's app_storage.json is not a JSON object")?;
    let email_matches = object
        .get("agy.onboarding.lastLoginUsername")
        .and_then(Value::as_str)
        .is_some_and(|saved| saved.eq_ignore_ascii_case(email));
    let tos_present = object.contains_key("agy.onboarding.lastLoginIsGcpTos");
    if email_matches && tos_present {
        return Ok(false);
    }
    object.insert(
        "agy.onboarding.lastLoginUsername".into(),
        Value::String(email.to_string()),
    );
    // The app compares the stored TOS type too. Consumer accounts use "false";
    // preserve an existing value so enterprise/GCP accounts keep their own.
    object
        .entry("agy.onboarding.lastLoginIsGcpTos".to_string())
        .or_insert_with(|| Value::String("false".into()));
    write_storage(&path, &root)?;
    Ok(true)
}

fn storage_path() -> Result<PathBuf> {
    if let Some(dir) = user_data_dir() {
        return Ok(dir.join("app_storage.json"));
    }
    let config = directories::BaseDirs::new()
        .map(|b| b.config_dir().to_path_buf())
        .or_else(|| std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from))
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .context("could not locate the user configuration directory")?;
    Ok(config.join("Antigravity").join("app_storage.json"))
}

fn user_data_dir() -> Option<PathBuf> {
    let args = crate::util::find_app_args();
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if let Some(value) = arg.strip_prefix("--user-data-dir=") {
            return (!value.is_empty()).then(|| PathBuf::from(value));
        }
        if arg == "--user-data-dir" {
            let value = iter.next()?;
            return (!value.is_empty()).then(|| PathBuf::from(value));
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
    let dir = path
        .parent()
        .context("Antigravity's storage path has no parent directory")?;
    fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let tmp = dir.join(format!(".app_storage.json.agswitch-{}", std::process::id()));
    let data = serde_json::to_vec_pretty(value).context("serializing app_storage.json")?;
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(&tmp)
        .with_context(|| format!("writing {}", tmp.display()))?;
    file.write_all(&data)?;
    file.write_all(b"\n")?;
    file.sync_all()?;
    if let Ok(meta) = fs::metadata(path) {
        let _ = fs::set_permissions(&tmp, meta.permissions());
    }
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(e).with_context(|| format!("replacing {}", path.display()));
    }
    Ok(())
}
