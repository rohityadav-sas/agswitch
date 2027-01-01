#[cfg(windows)]
pub use crate::windows::*;
use anyhow::{Context, Result, bail};
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

#[cfg(unix)]
pub const APP_BINARY: &str = "/usr/bin/antigravity-app";

pub const SIGTERM: i32 = 15;
pub const SIGKILL: i32 = 9;

static COLOR_ENABLED: AtomicBool = AtomicBool::new(true);

pub fn set_color_enabled(enabled: bool) {
    COLOR_ENABLED.store(enabled, Ordering::Relaxed);
}

fn paint(text: &str, code: &str) -> String {
    if text.is_empty() || !COLOR_ENABLED.load(Ordering::Relaxed) {
        return text.to_string();
    }
    format!("\x1b[{code}m{text}\x1b[0m")
}

/// Minimal ANSI styling that honors `NO_COLOR` and pipes.
pub trait Styled {
    fn bold(&self) -> String;
    fn dimmed(&self) -> String;
    fn green(&self) -> String;
    fn yellow(&self) -> String;
    fn red(&self) -> String;
    fn blue(&self) -> String;
}

impl<T: std::fmt::Display + ?Sized> Styled for T {
    fn bold(&self) -> String {
        self.styled("1")
    }

    fn dimmed(&self) -> String {
        self.styled("2")
    }

    fn green(&self) -> String {
        self.styled("32")
    }

    fn yellow(&self) -> String {
        self.styled("33")
    }

    fn red(&self) -> String {
        self.styled("31")
    }

    fn blue(&self) -> String {
        self.styled("34")
    }
}

trait StyledExt: std::fmt::Display {
    fn styled(&self, code: &str) -> String {
        if !COLOR_ENABLED.load(Ordering::Relaxed) {
            return self.to_string();
        }
        paint(&self.to_string(), code)
    }
}

impl<T: std::fmt::Display + ?Sized> StyledExt for T {}

/// Width of a string after removing ANSI SGR sequences.
pub fn visible_width(s: &str) -> usize {
    let mut width = 0usize;
    let mut chars = s.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for c in chars.by_ref() {
                    if c.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
            continue;
        }
        width += UnicodeWidthChar::width(ch).unwrap_or(0);
    }
    width
}

pub fn pad_visible(s: &str, width: usize) -> String {
    let w = visible_width(s);
    format!("{s}{}", " ".repeat(width.saturating_sub(w)))
}

pub fn pad_left_visible(s: &str, width: usize) -> String {
    let w = visible_width(s);
    format!("{}{s}", " ".repeat(width.saturating_sub(w)))
}
#[cfg(unix)]
pub const APP_FALLBACK_BINARY: &str = "/opt/antigravity-app/antigravity";
pub const DAEMON_DIR_REL: &str = ".gemini/antigravity/daemon";

#[cfg(unix)]
fn xdg_dir(var: &str, fallback_rel: &str) -> PathBuf {
    // Per the XDG spec, relative (or empty) values are invalid and ignored.
    std::env::var_os(var)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home_dir().join(fallback_rel))
}

#[cfg(unix)]
pub fn home_dir() -> PathBuf {
    if let Some(v) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        let path = PathBuf::from(v);
        if path.is_absolute() {
            return path;
        }
    }
    // HOME unset/relative (cron, sudo, containers): fall back to the passwd
    // entry for this uid instead of silently relocating the store to CWD.
    if let Some(path) = passwd_home() {
        return path;
    }
    PathBuf::from(".")
}

#[cfg(unix)]
fn passwd_home() -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    unsafe {
        let mut pwd: libc::passwd = std::mem::zeroed();
        let mut buf = vec![0u8; 4096];
        let mut result: *mut libc::passwd = std::ptr::null_mut();
        let rc = libc::getpwuid_r(
            libc::getuid(),
            &mut pwd,
            buf.as_mut_ptr().cast(),
            buf.len(),
            &mut result,
        );
        if rc != 0 || result.is_null() || pwd.pw_dir.is_null() {
            return None;
        }
        let bytes = std::ffi::CStr::from_ptr(pwd.pw_dir).to_bytes();
        let path = PathBuf::from(std::ffi::OsStr::from_bytes(bytes));
        path.is_absolute().then_some(path)
    }
}

#[cfg(unix)]
pub fn config_dir() -> PathBuf {
    xdg_dir("XDG_CONFIG_HOME", ".config").join("agswitch")
}

#[cfg(unix)]
pub fn cache_dir() -> PathBuf {
    xdg_dir("XDG_CACHE_HOME", ".cache").join("agswitch")
}

#[cfg(unix)]
pub fn data_dir() -> PathBuf {
    xdg_dir("XDG_DATA_HOME", ".local/share").join("agswitch")
}

pub fn state_path() -> PathBuf {
    cache_dir().join("state.json")
}

pub fn config_path() -> PathBuf {
    config_dir().join("config.json")
}

pub fn accounts_path() -> PathBuf {
    data_dir().join("accounts.json")
}

pub fn lock_path() -> PathBuf {
    cache_dir().join("switch.lock")
}

pub fn restarts_path() -> PathBuf {
    cache_dir().join("restarts.json")
}

pub fn daemon_dir() -> PathBuf {
    home_dir().join(DAEMON_DIR_REL)
}

pub fn ensure_layout() -> Result<()> {
    // Cheap per-process cache: the three dirs only change if the environment
    // changes mid-process (tests), so key the cache on the resolved paths.
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    use std::sync::Mutex;
    static ENSURED: Mutex<Option<(PathBuf, PathBuf, PathBuf)>> = Mutex::new(None);
    let dirs = (config_dir(), cache_dir(), data_dir());
    {
        let cached = ENSURED.lock().unwrap_or_else(|e| e.into_inner());
        if cached.as_ref() == Some(&dirs) {
            return Ok(());
        }
    }
    for dir in [&dirs.0, &dirs.1, &dirs.2] {
        fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        #[cfg(unix)]
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    }
    let mut cached = ENSURED.lock().unwrap_or_else(|e| e.into_inner());
    *cached = Some(dirs);
    Ok(())
}

pub fn now_ts() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

/// Howard Hinnant's civil-from-days algorithm (days since 1970-01-01).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (y + i64::from(m <= 2), m as u32, d as u32)
}

/// Howard Hinnant's days-from-civil algorithm (days since 1970-01-01).
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = y - i64::from(m <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = m as u64;
    let d = d as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

pub fn format_rfc3339(secs: i64, nanos: u32) -> String {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let hour = rem / 3_600;
    let min = (rem % 3_600) / 60;
    let sec = rem % 60;
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{min:02}:{sec:02}.{nanos:09}Z")
}

pub fn now_rfc3339() -> String {
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    format_rfc3339(dur.as_secs() as i64, dur.subsec_nanos())
}

#[cfg(unix)]
pub fn fill_random(buf: &mut [u8]) -> Result<()> {
    // Fail closed: OAuth state/PKCE material must never degrade to a
    // predictable PRNG when the system RNG is unavailable.
    let mut file = File::open("/dev/urandom").context("opening /dev/urandom")?;
    file.read_exact(buf).context("reading /dev/urandom")
}

pub fn read_json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    match fs::read(path) {
        Ok(bytes) => {
            let value = serde_json::from_slice(&bytes)
                .with_context(|| format!("parsing {}", path.display()))?;
            Ok(Some(value))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

pub fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(value)?;
    write_atomic(path, &bytes, 0o600)
}

pub fn write_atomic(path: &Path, data: &[u8], mode: u32) -> Result<()> {
    #[cfg(unix)]
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
        #[cfg(unix)]
        let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
    }
    // Exclusive-create temp under a per-process counter + pid: never follow a
    // pre-planted symlink or another writer's temp, and clean up on error.
    static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = TMP_COUNTER.fetch_add(1, AtomicOrdering::Relaxed);
    let tmp = path.with_extension(format!("tmp.{}-{n}", std::process::id()));
    let write_result = (|| -> Result<()> {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        opts.mode(mode);
        #[cfg(windows)]
        let _ = mode;
        let mut file = opts.open(&tmp)?;
        file.write_all(data)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, path)?;
        #[cfg(unix)]
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(mode));
        Ok(())
    })();
    if write_result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    write_result?;
    // Fsync the parent directory so the rename itself survives a power loss.
    if let Some(parent) = path.parent()
        && let Ok(dir) = File::open(parent)
    {
        let _ = dir.sync_all();
    }
    Ok(())
}

pub fn parse_rfc3339(s: &str) -> Option<i64> {
    let b = s.trim().as_bytes();
    if b.len() < 20
        || b[4] != b'-'
        || b[7] != b'-'
        || !matches!(b[10], b'T' | b't' | b' ')
        || b[13] != b':'
        || b[16] != b':'
    {
        return None;
    }
    let year: i64 = std::str::from_utf8(&b[0..4]).ok()?.parse().ok()?;
    let month: u32 = std::str::from_utf8(&b[5..7]).ok()?.parse().ok()?;
    let day: u32 = std::str::from_utf8(&b[8..10]).ok()?.parse().ok()?;
    let hour: u32 = std::str::from_utf8(&b[11..13]).ok()?.parse().ok()?;
    let min: u32 = std::str::from_utf8(&b[14..16]).ok()?.parse().ok()?;
    let sec: u32 = std::str::from_utf8(&b[17..19]).ok()?.parse().ok()?;
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let max_day = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return None,
    };
    if day == 0 || day > max_day || hour > 23 || min > 59 || sec > 59 {
        return None;
    }
    let (hour, min, sec) = (hour as i64, min as i64, sec as i64);
    let mut i = 19;
    if i < b.len() && b[i] == b'.' {
        i += 1;
        let start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == start {
            return None;
        }
    }
    let offset_secs: i64 = if i < b.len() && matches!(b[i], b'Z' | b'z') && i + 1 == b.len() {
        0
    } else if i + 6 == b.len() && matches!(b[i], b'+' | b'-') && b[i + 3] == b':' {
        let sign = if b[i] == b'+' { 1 } else { -1 };
        let oh: i64 = std::str::from_utf8(&b[i + 1..i + 3]).ok()?.parse().ok()?;
        let om: i64 = std::str::from_utf8(&b[i + 4..i + 6]).ok()?.parse().ok()?;
        if oh < 0 || om < 0 {
            return None;
        }
        if oh > 23 || om > 59 {
            return None;
        }
        sign * (oh * 3_600 + om * 60)
    } else {
        return None;
    };
    let days = days_from_civil(year, month, day);
    Some(days * 86_400 + hour * 3_600 + min * 60 + sec - offset_secs)
}

pub fn pct(fraction: f64) -> u8 {
    (fraction.clamp(0.0, 1.0) * 100.0).round() as u8
}

pub fn truncate_display(s: &str, max_width: usize) -> String {
    if max_width == 0 {
        return String::new();
    }
    let clean: std::borrow::Cow<'_, str> = if s.chars().any(char::is_control) {
        let sanitized: String = s
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect();
        std::borrow::Cow::Owned(sanitized.split_whitespace().collect::<Vec<_>>().join(" "))
    } else {
        std::borrow::Cow::Borrowed(s)
    };
    if UnicodeWidthStr::width(clean.as_ref()) <= max_width {
        return clean.into_owned();
    }
    if max_width <= 3 {
        return ".".repeat(max_width);
    }
    let mut out = String::new();
    let mut width = 0usize;
    for ch in clean.chars() {
        let w = ch.width().unwrap_or(0);
        if width + w > max_width - 3 {
            break;
        }
        out.push(ch);
        width += w;
    }
    out.push_str("...");
    out
}

pub fn pad_display(s: &str, width: usize) -> String {
    let s = truncate_display(s, width);
    let w = UnicodeWidthStr::width(s.as_str());
    format!("{s}{}", " ".repeat(width.saturating_sub(w)))
}

pub fn app_version() -> String {
    // Resolved once per process: detection can spawn `rpm` and read a large
    // ASAR header, and the app version cannot change under a running `ag`.
    static CACHED: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    CACHED
        .get_or_init(|| {
            if let Some(v) = daemon_ls_version() {
                return v;
            }
            #[cfg(windows)]
            if let Ok(path) = app_binary_path()
                && let Some(root) = path.parent()
                && let Some(v) = asar_package_version(&root.join("resources/app.asar"))
            {
                return v;
            }
            #[cfg(unix)]
            if let Some(v) = rpm_version() {
                return v;
            }
            #[cfg(unix)]
            if let Some(v) =
                asar_package_version(Path::new("/opt/antigravity-app/resources/app.asar"))
            {
                return v;
            }
            "2.39.0".to_string()
        })
        .clone()
}

pub fn daemon_ls_version() -> Option<String> {
    for d in daemon_files() {
        if let Ok(bytes) = fs::read(&d)
            && let Ok(v) = serde_json::from_slice::<serde_json::Value>(&bytes)
            && let Some(ver) = v.get("lsVersion").and_then(|x| x.as_str())
        {
            return Some(ver.to_string());
        }
    }
    None
}

#[cfg(unix)]
fn rpm_version() -> Option<String> {
    let out = Command::new("rpm")
        .args(["-q", "--qf", "%{VERSION}", "antigravity-app"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let v = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if v.is_empty() { None } else { Some(v) }
}

fn asar_package_version(path: &Path) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let mut head = [0u8; 8];
    file.read_exact(&mut head).ok()?;
    let header_size = u32::from_le_bytes(head[4..8].try_into().ok()?) as usize;
    if !(8..=32 * 1024 * 1024).contains(&header_size) {
        return None;
    }
    let mut header = vec![0u8; header_size];
    file.read_exact(&mut header).ok()?;
    // The ASAR header is a Chromium pickle: the JSON string starts after two
    // u32 length prefixes, at byte 8 of the pickle.
    let json_len = u32::from_le_bytes(header[4..8].try_into().ok()?) as usize;
    if json_len == 0 || json_len > header_size - 8 {
        return None;
    }
    let json: serde_json::Value = serde_json::from_slice(&header[8..8 + json_len]).ok()?;
    let entry = find_asar_entry(&json, "package.json")?;
    let size: u64 = entry
        .get("size")?
        .as_u64()
        .or_else(|| entry.get("size")?.as_str()?.parse().ok())?;
    let offset: u64 = entry.get("offset")?.as_str()?.parse().ok()?;
    if size > 1024 * 1024 {
        return None;
    }
    let start = 8u64.checked_add(header_size as u64)?.checked_add(offset)?;
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = vec![0u8; size as usize];
    file.read_exact(&mut buf).ok()?;
    let pkg: serde_json::Value = serde_json::from_slice(&buf).ok()?;
    pkg.get("version")?.as_str().map(|s| s.to_string())
}

fn find_asar_entry<'a>(node: &'a serde_json::Value, name: &str) -> Option<&'a serde_json::Value> {
    let files = node.get("files")?.as_object()?;
    if let Some(entry) = files.get(name)
        && entry.get("offset").is_some()
    {
        return Some(entry);
    }
    for (key, value) in files {
        if key == name {
            continue;
        }
        if let Some(found) = find_asar_entry(value, name) {
            return Some(found);
        }
    }
    None
}

pub fn arch_name() -> String {
    match std::env::consts::ARCH {
        "x86_64" => "amd64".into(),
        "aarch64" => "arm64".into(),
        other => other.into(),
    }
}

pub fn os_name() -> &'static str {
    match std::env::consts::OS {
        "linux" => "linux",
        "macos" => "darwin",
        other => other,
    }
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DaemonInfo {
    pub pid: u32,
    pub https_port: u16,
    pub http_port: u16,
    #[serde(default)]
    pub ls_version: String,
    pub csrf_token: String,
}

pub fn daemon_files() -> Vec<PathBuf> {
    let mut files: Vec<(SystemTime, PathBuf)> = fs::read_dir(daemon_dir())
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            let name = p.file_name()?.to_string_lossy().to_string();
            if name.starts_with("hub_") && name.ends_with(".json") {
                let m = e.metadata().ok()?.modified().ok()?;
                Some((m, p))
            } else {
                None
            }
        })
        .collect();
    files.sort_by_key(|(m, _)| std::cmp::Reverse(*m));
    files.into_iter().map(|(_, p)| p).collect()
}

pub fn read_daemon_file(path: &Path) -> Option<DaemonInfo> {
    let bytes = fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

pub fn current_daemon() -> Option<DaemonInfo> {
    for path in daemon_files() {
        if let Some(info) = read_daemon_file(&path)
            && pid_alive(info.pid)
            && pid_looks_like_ls(info.pid)
        {
            return Some(info);
        }
    }
    None
}

/// Guard against PID reuse: a stale hub file whose pid now belongs to an
/// unrelated process must not be trusted. When the cmdline is unreadable
/// (permissions), fall back to liveness alone.
#[cfg(unix)]
fn pid_looks_like_ls(pid: u32) -> bool {
    match proc_cmdline(pid) {
        Some(args) => args
            .iter()
            .any(|arg| arg.contains("language_server") || arg.contains("antigravity")),
        None => true,
    }
}

#[cfg(unix)]
pub fn pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return false;
    };
    let state = stat
        .rsplit_once(')')
        .and_then(|(_, rest)| rest.split_whitespace().next());
    matches!(state, Some(s) if s != "Z")
}

pub fn wait_pid_gone(pid: u32, timeout: Duration) -> bool {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if !pid_alive(pid) {
            return true;
        }
        if interrupted() {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    !pid_alive(pid)
}

pub fn wait_for_new_daemon(old_pid: u32, timeout: Duration) -> Result<DaemonInfo> {
    wait_for_new_daemon_excluding(&[old_pid], timeout)
}

pub fn wait_for_new_daemon_excluding(excluded: &[u32], timeout: Duration) -> Result<DaemonInfo> {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if interrupted() {
            bail!("interrupted by user");
        }
        if let Some(d) = current_daemon()
            && !excluded.contains(&d.pid)
        {
            return Ok(d);
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    bail!(
        "language server did not come back within {}s",
        timeout.as_secs()
    )
}

#[cfg(unix)]
fn proc_cmdline(pid: u32) -> Option<Vec<String>> {
    let bytes = fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    let args: Vec<String> = bytes
        .split(|b| *b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect();
    if args.is_empty() { None } else { Some(args) }
}

#[cfg(unix)]
fn all_pids() -> Vec<u32> {
    fs::read_dir("/proc")
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().to_string_lossy().parse::<u32>().ok())
        .collect()
}

#[cfg(unix)]
pub fn find_app_pids() -> Vec<u32> {
    let mut out = Vec::new();
    for pid in all_pids() {
        let Some(args) = proc_cmdline(pid) else {
            continue;
        };
        // Electron's main process can expose its whole command line as a
        // single argv entry, while sidecars and children use normal argv.
        let tokens: Vec<&str> = args
            .iter()
            .flat_map(|arg| arg.split_ascii_whitespace())
            .collect();
        let Some(exe) = tokens.first().copied() else {
            continue;
        };
        let is_app = exe == APP_FALLBACK_BINARY
            || exe.ends_with("/antigravity-app")
            || exe.ends_with("/Antigravity")
            || exe.ends_with("/antigravity");
        if !is_app
            || (!exe.contains("/opt/antigravity-app") && !exe.contains("/usr/bin/antigravity"))
        {
            continue;
        }
        if tokens.iter().any(|t| t.starts_with("--type=")) {
            continue;
        }
        // Node sidecars run the same binary with a loader/script. They are
        // children of the language server, not the desktop app.
        if tokens.iter().any(|t| {
            t.starts_with("--import=") || t.contains("sidecar_sdk") || t.ends_with("main.mjs")
        }) {
            continue;
        }
        out.push(pid);
    }
    out.sort_unstable();
    out
}

pub fn find_app_pid() -> Option<u32> {
    find_app_pids().into_iter().next()
}

/// Arguments of the running main app, minus argv[0], so a relaunch can
/// preserve flags such as `--remote-debugging-port`. Real argv is preferred
/// (arguments may contain spaces); Electron sometimes exposes the whole
/// command line as one argv entry, which we then split on whitespace.
#[cfg(unix)]
pub fn app_args(pid: u32) -> Vec<String> {
    let Some(args) = proc_cmdline(pid) else {
        return Vec::new();
    };
    if args.len() == 1 {
        return args[0]
            .split_ascii_whitespace()
            .map(str::to_string)
            .skip(1)
            .collect();
    }
    args.into_iter().skip(1).collect()
}

/// Close every main Antigravity process, escalating to SIGKILL if graceful
/// termination does not finish in time.
pub fn terminate_app(timeout: Duration) -> bool {
    let timing = std::env::var_os("AGSWITCH_TIMING").is_some();
    let pids = find_app_pids();
    if timing {
        eprintln!("[kill] found app pids: {pids:?}");
    }
    if pids.is_empty() {
        return true;
    }
    for pid in &pids {
        send_signal(*pid, SIGTERM);
    }
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if interrupted() {
            return false;
        }
        if find_app_pids().is_empty() {
            if timing {
                eprintln!("[kill] app exited after SIGTERM");
            }
            return true;
        }
        std::thread::sleep(Duration::from_millis(60));
    }
    let alive = find_app_pids();
    if timing {
        eprintln!("[kill] escalating to SIGKILL for {alive:?}");
    }
    for pid in alive {
        send_signal(pid, SIGKILL);
    }
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if interrupted() {
            return false;
        }
        if find_app_pids().is_empty() {
            if timing {
                eprintln!("[kill] app exited after SIGKILL");
            }
            return true;
        }
        std::thread::sleep(Duration::from_millis(60));
    }
    let remaining = find_app_pids();
    if timing {
        eprintln!("[kill] app still alive: {remaining:?}");
    }
    remaining.is_empty()
}

#[cfg(unix)]
pub fn find_ls_pid() -> Option<u32> {
    if let Some(d) = current_daemon() {
        return Some(d.pid);
    }
    for pid in all_pids() {
        let Some(args) = proc_cmdline(pid) else {
            continue;
        };
        if args
            .iter()
            .flat_map(|arg| arg.split_ascii_whitespace())
            .next()
            .map(|exe| exe.contains("/resources/bin/language_server"))
            .unwrap_or(false)
        {
            return Some(pid);
        }
    }
    None
}

#[cfg(unix)]
pub fn find_ls_binary() -> Option<PathBuf> {
    for pid in all_pids() {
        let Some(args) = proc_cmdline(pid) else {
            continue;
        };
        if let Some(exe) = args
            .iter()
            .flat_map(|arg| arg.split_ascii_whitespace())
            .find(|arg| arg.contains("/resources/bin/language_server"))
        {
            let path = PathBuf::from(exe);
            if path.exists() {
                return Some(path);
            }
        }
    }
    None
}

#[cfg(unix)]
pub fn send_signal(pid: u32, sig: i32) {
    if pid > 0 {
        unsafe {
            libc::kill(pid as i32, sig);
        }
    }
}

#[cfg(unix)]
fn app_binary_path() -> Result<PathBuf> {
    if let Some(path) = std::env::var_os("AGSWITCH_APP_BINARY") {
        let path = PathBuf::from(path);
        if path.exists() {
            return Ok(path);
        }
    }
    if Path::new(APP_BINARY).exists() {
        return Ok(PathBuf::from(APP_BINARY));
    }
    if Path::new(APP_FALLBACK_BINARY).exists() {
        return Ok(PathBuf::from(APP_FALLBACK_BINARY));
    }
    bail!("Antigravity launcher not found at {APP_BINARY} or {APP_FALLBACK_BINARY}");
}

pub fn launch_app_with_args(extra_args: &[String]) -> Result<u32> {
    let binary = app_binary_path()?;
    let mut cmd = Command::new(&binary);
    cmd.args(extra_args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000200);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        unsafe {
            cmd.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
    }
    let child = cmd
        .spawn()
        .with_context(|| format!("launching {}", binary.display()))?;
    Ok(child.id())
}

/// Read one trimmed line from stdin. Returns `None` on EOF so interactive
/// loops can stop instead of treating EOF as an empty answer.
pub fn prompt_line(prompt: &str) -> Result<Option<String>> {
    use std::io::{self, BufRead, Write};
    let mut stdout = io::stdout().lock();
    stdout.write_all(prompt.as_bytes())?;
    stdout.flush()?;
    let mut line = String::new();
    if io::stdin().lock().read_line(&mut line)? == 0 {
        return Ok(None);
    }
    Ok(Some(line.trim().to_string()))
}

pub fn select_with_prompt(prompt: &str) -> Result<String> {
    Ok(prompt_line(prompt)?.unwrap_or_default())
}

/// Set by the SIGINT handler. Poll loops check this so Ctrl-C during a
/// switch/refresh unwinds through the normal error paths (including switch
/// rollback) instead of killing the process mid-transaction.
pub static INTERRUPTED: AtomicBool = AtomicBool::new(false);

pub fn interrupted() -> bool {
    INTERRUPTED.load(Ordering::SeqCst)
}

#[cfg(unix)]
extern "C" fn on_sigint(_sig: libc::c_int) {
    INTERRUPTED.store(true, Ordering::SeqCst);
}

#[cfg(unix)]
pub fn install_sigint_handler() {
    unsafe {
        let handler: extern "C" fn(libc::c_int) = on_sigint;
        libc::signal(libc::SIGINT, handler as usize);
    }
}

pub fn lock_exclusive() -> Result<File> {
    ensure_layout()?;
    let mut options = OpenOptions::new();
    options.create(true).truncate(false).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(lock_path())?;
    #[cfg(windows)]
    lock_file(&file)?;
    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd;
        loop {
            let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
            if rc == 0 {
                break;
            }
            let err = std::io::Error::last_os_error();
            if err.kind() != std::io::ErrorKind::Interrupted {
                return Err(err.into());
            }
        }
    }
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_test_asar(version: &str) -> PathBuf {
        let pkg = format!("{{\"name\":\"antigravity\",\"version\":\"{version}\"}}");
        let json = format!(
            "{{\"files\":{{\"package.json\":{{\"size\":\"{}\",\"offset\":\"0\"}}}}}}",
            pkg.len()
        );
        let json_len = json.len() as u32;
        let padding = (4 - json_len as usize % 4) % 4;
        let payload = 4 + json_len as usize + padding;
        let header_size = 4 + payload;
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("ag-asar-test-{}-{stamp}.asar", std::process::id()));
        let mut file = File::create(&path).unwrap();
        file.write_all(&4u32.to_le_bytes()).unwrap();
        file.write_all(&(header_size as u32).to_le_bytes()).unwrap();
        file.write_all(&(payload as u32).to_le_bytes()).unwrap();
        file.write_all(&json_len.to_le_bytes()).unwrap();
        file.write_all(json.as_bytes()).unwrap();
        file.write_all(&vec![0u8; padding]).unwrap();
        file.write_all(pkg.as_bytes()).unwrap();
        path
    }

    #[test]
    fn reads_asar_package_version() {
        let path = write_test_asar("2.39.0");
        assert_eq!(asar_package_version(&path).as_deref(), Some("2.39.0"));
        let _ = fs::remove_file(path);
    }

    #[test]
    fn rejects_truncated_asar_headers() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("ag-asar-bad-{}-{stamp}.asar", std::process::id()));
        fs::write(&path, [4u8, 0, 0, 0, 8, 0, 0, 0]).unwrap();
        assert_eq!(asar_package_version(&path), None);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn parses_and_formats_rfc3339_timestamps() {
        assert_eq!(parse_rfc3339("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(
            parse_rfc3339("2024-02-29T12:34:56.789Z"),
            Some(1_709_210_096)
        );
        assert_eq!(
            parse_rfc3339("2024-02-29T18:19:56+05:45"),
            Some(1_709_210_096)
        );
        assert_eq!(
            format_rfc3339(1_709_210_096, 123_000_000),
            "2024-02-29T12:34:56.123000000Z"
        );
        let now = now_ts();
        assert_eq!(parse_rfc3339(&format_rfc3339(now, 0)), Some(now));
        assert_eq!(parse_rfc3339("not-a-timestamp"), None);
        // Out-of-range fields are rejected instead of normalizing silently.
        assert_eq!(parse_rfc3339("2023-02-29T00:00:00Z"), None); // not a leap year
        assert_eq!(parse_rfc3339("2024-02-30T00:00:00Z"), None);
        assert_eq!(parse_rfc3339("2024-04-31T00:00:00Z"), None);
        assert_eq!(parse_rfc3339("2024-01-01T24:00:00Z"), None);
        assert_eq!(parse_rfc3339("2024-01-01T00:60:00Z"), None);
        assert_eq!(parse_rfc3339("2024-01-01T00:00:60Z"), None);
        assert_eq!(parse_rfc3339("2024-13-01T00:00:00Z"), None);
        assert_eq!(parse_rfc3339("2024-01-00T00:00:00Z"), None);
        assert!(parse_rfc3339("2024-02-29T00:00:00Z").is_some());
    }

    #[test]
    fn truncate_display_collapses_newlines_and_control_chars() {
        let raw = "{\n  \"error\": {\r\n    \"message\": \"denied\"\n  }\n}";
        let out = truncate_display(raw, 40);
        assert!(!out.contains('\n'));
        assert!(!out.contains('\r'));
        assert_eq!(out, "{ \"error\": { \"message\": \"denied\" } }");
    }
}
