use anyhow::{Context, Result, bail};
use chrono::{DateTime, Local, SecondsFormat, TimeZone, Utc};
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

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

/// Minimal ANSI styling that honors `--no-color`, `NO_COLOR`, and pipes.
pub trait Styled {
    fn bold(&self) -> String;
    fn dimmed(&self) -> String;
    fn green(&self) -> String;
    fn yellow(&self) -> String;
    fn red(&self) -> String;
    fn blue(&self) -> String;
    fn violet(&self) -> String;
}

impl<T: std::fmt::Display + ?Sized> Styled for T {
    fn bold(&self) -> String {
        paint(&self.to_string(), "1")
    }

    fn dimmed(&self) -> String {
        paint(&self.to_string(), "2")
    }

    fn green(&self) -> String {
        paint(&self.to_string(), "32")
    }

    fn yellow(&self) -> String {
        paint(&self.to_string(), "33")
    }

    fn red(&self) -> String {
        paint(&self.to_string(), "31")
    }

    fn blue(&self) -> String {
        paint(&self.to_string(), "34")
    }

    fn violet(&self) -> String {
        paint(&self.to_string(), "35")
    }
}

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
pub const APP_FALLBACK_BINARY: &str = "/opt/antigravity-app/antigravity";
pub const DAEMON_DIR_REL: &str = ".gemini/antigravity/daemon";

pub fn home_dir() -> PathBuf {
    directories::BaseDirs::new()
        .map(|b| b.home_dir().to_path_buf())
        .unwrap_or_else(|| PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".into())))
}

pub fn config_dir() -> PathBuf {
    directories::BaseDirs::new()
        .map(|b| b.config_dir().join("agswitch"))
        .unwrap_or_else(|| home_dir().join(".config/agswitch"))
}

pub fn cache_dir() -> PathBuf {
    directories::BaseDirs::new()
        .map(|b| b.cache_dir().join("agswitch"))
        .unwrap_or_else(|| home_dir().join(".cache/agswitch"))
}

pub fn data_dir() -> PathBuf {
    directories::BaseDirs::new()
        .map(|b| b.data_dir().join("agswitch"))
        .unwrap_or_else(|| home_dir().join(".local/share/agswitch"))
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

pub fn history_path() -> PathBuf {
    data_dir().join("history.db")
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
    for dir in [config_dir(), cache_dir(), data_dir()] {
        fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
        }
    }
    Ok(())
}

pub fn now_ts() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

pub fn now_rfc3339() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true)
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
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
        }
    }
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    let mut opts = OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(mode);
    }
    let mut file = opts.open(&tmp)?;
    file.write_all(data)?;
    file.sync_all()?;
    drop(file);
    fs::rename(&tmp, path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(mode));
    }
    Ok(())
}

pub fn parse_rfc3339(s: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|d| d.with_timezone(&Utc))
}

pub fn local_time(dt: DateTime<Utc>) -> String {
    dt.with_timezone(&Local)
        .format("%a %d %b, %H:%M")
        .to_string()
}

pub fn local_short(dt: DateTime<Utc>) -> String {
    dt.with_timezone(&Local).format("%a %H:%M").to_string()
}

pub fn format_secs(secs: i64) -> String {
    if secs <= 0 {
        return "now".into();
    }
    let d = secs / 86_400;
    let h = (secs % 86_400) / 3_600;
    let m = (secs % 3_600) / 60;
    let s = secs % 60;
    if d > 0 {
        format!("{d}d {h}h")
    } else if h > 0 {
        format!("{h}h {m}m")
    } else if m > 0 {
        format!("{m}m")
    } else {
        format!("{s}s")
    }
}

pub fn relative_time(dt: DateTime<Utc>) -> String {
    let delta = dt.timestamp() - now_ts();
    if delta.abs() < 60 {
        "now".into()
    } else if delta > 0 {
        format!("in {}", format_secs(delta))
    } else {
        format!("{} ago", format_secs(-delta))
    }
}

pub fn relative_from_ts(ts: i64) -> String {
    relative_time(Utc.timestamp_opt(ts, 0).single().unwrap_or_else(Utc::now))
}

pub fn reset_parts(reset: &str) -> Option<(String, String)> {
    let dt = parse_rfc3339(reset)?;
    let rel = relative_time(dt);
    let abs = local_time(dt);
    Some((rel, abs))
}

pub fn pct(fraction: f64) -> u8 {
    (fraction.clamp(0.0, 1.0) * 100.0).round() as u8
}

pub fn truncate_display(s: &str, max_width: usize) -> String {
    if max_width == 0 {
        return String::new();
    }
    if UnicodeWidthStr::width(s) <= max_width {
        return s.to_string();
    }
    if max_width <= 3 {
        return ".".repeat(max_width);
    }
    let mut out = String::new();
    let mut width = 0usize;
    for ch in s.chars() {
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

pub fn parse_human_duration(s: &str) -> Result<Duration> {
    humantime::parse_duration(s)
        .with_context(|| format!("invalid duration '{s}' (try 30s, 5m, 1h, 7d)"))
}

pub fn app_version() -> String {
    if let Some(v) = daemon_ls_version() {
        return v;
    }
    if let Some(v) = rpm_version() {
        return v;
    }
    if let Some(v) = asar_package_version(Path::new("/opt/antigravity-app/resources/app.asar")) {
        return v;
    }
    "2.39.0".to_string()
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
    let size: u64 = entry.get("size")?.as_str()?.parse().ok()?;
    let offset: u64 = entry.get("offset")?.as_str()?.parse().ok()?;
    if size > 1024 * 1024 {
        return None;
    }
    file.seek(SeekFrom::Start(8 + header_size as u64 + offset))
        .ok()?;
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
        "windows" => "windows",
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
        {
            return Some(info);
        }
    }
    None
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
    state != Some("Z")
}

#[cfg(windows)]
pub fn pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    let output = Command::new("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/NH", "/FO", "CSV"])
        .output();
    match output {
        Ok(output) if output.status.success() => {
            let text = String::from_utf8_lossy(&output.stdout);
            text.contains(&format!("\"{pid}\""))
        }
        _ => false,
    }
}

pub fn wait_pid_gone(pid: u32, timeout: Duration) -> bool {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if !pid_alive(pid) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(60));
    }
    !pid_alive(pid)
}

pub fn wait_for_new_daemon(old_pid: u32, timeout: Duration) -> Result<DaemonInfo> {
    wait_for_new_daemon_excluding(&[old_pid], timeout)
}

pub fn wait_for_new_daemon_excluding(excluded: &[u32], timeout: Duration) -> Result<DaemonInfo> {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if let Some(d) = current_daemon()
            && !excluded.contains(&d.pid)
        {
            return Ok(d);
        }
        std::thread::sleep(Duration::from_millis(100));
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

#[cfg(windows)]
#[derive(Clone, Debug)]
struct WinProcess {
    pid: u32,
    name: String,
    cmdline: String,
}

#[cfg(windows)]
fn windows_processes() -> Vec<WinProcess> {
    let script = "Get-CimInstance Win32_Process | Select-Object ProcessId,Name,CommandLine | ConvertTo-Json -Compress";
    let output = match Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .output()
    {
        Ok(output) if output.status.success() => output,
        _ => return Vec::new(),
    };
    let value: serde_json::Value = match serde_json::from_slice(&output.stdout) {
        Ok(value) => value,
        Err(_) => return Vec::new(),
    };
    let items = match &value {
        serde_json::Value::Array(items) => items.clone(),
        serde_json::Value::Object(_) => vec![value.clone()],
        _ => return Vec::new(),
    };
    items
        .into_iter()
        .filter_map(|item| {
            Some(WinProcess {
                pid: item.get("ProcessId")?.as_u64()? as u32,
                name: item
                    .get("Name")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                cmdline: item
                    .get("CommandLine")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
            })
        })
        .collect()
}

#[cfg(windows)]
fn split_windows_command_line(command: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut chars = command.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => quoted = !quoted,
            '\\' if chars.peek() == Some(&'"') => {
                current.push('"');
                chars.next();
            }
            ch if ch.is_whitespace() && !quoted => {
                if !current.is_empty() {
                    args.push(std::mem::take(&mut current));
                }
            }
            ch => current.push(ch),
        }
    }
    if !current.is_empty() {
        args.push(current);
    }
    args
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

#[cfg(windows)]
pub fn find_app_pids() -> Vec<u32> {
    let mut out = Vec::new();
    for process in windows_processes() {
        let name = process.name.to_lowercase();
        if !name.contains("antigravity") {
            continue;
        }
        let cmdline = process.cmdline.to_lowercase();
        if cmdline.contains("--type=")
            || cmdline.contains("--import=")
            || cmdline.contains("sidecar_sdk")
            || cmdline.contains("main.mjs")
        {
            continue;
        }
        out.push(process.pid);
    }
    out.sort_unstable();
    out.dedup();
    out
}

pub fn find_app_pid() -> Option<u32> {
    find_app_pids().into_iter().next()
}

/// Arguments of the running main app, minus argv[0], so a relaunch can
/// preserve flags such as `--remote-debugging-port`.
#[cfg(unix)]
pub fn find_app_args() -> Vec<String> {
    let Some(pid) = find_app_pid() else {
        return Vec::new();
    };
    let Some(args) = proc_cmdline(pid) else {
        return Vec::new();
    };
    let tokens: Vec<String> = args
        .iter()
        .flat_map(|arg| arg.split_ascii_whitespace())
        .map(str::to_string)
        .collect();
    tokens.into_iter().skip(1).collect()
}

#[cfg(windows)]
pub fn find_app_args() -> Vec<String> {
    let Some(pid) = find_app_pid() else {
        return Vec::new();
    };
    let Some(process) = windows_processes()
        .into_iter()
        .find(|process| process.pid == pid)
    else {
        return Vec::new();
    };
    split_windows_command_line(&process.cmdline)
        .into_iter()
        .skip(1)
        .collect()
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

#[cfg(windows)]
pub fn find_ls_pid() -> Option<u32> {
    if let Some(d) = current_daemon() {
        return Some(d.pid);
    }
    windows_processes()
        .into_iter()
        .find(|process| {
            process.name.to_lowercase().contains("language_server")
                || process.cmdline.to_lowercase().contains("language_server")
        })
        .map(|process| process.pid)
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

#[cfg(windows)]
pub fn find_ls_binary() -> Option<PathBuf> {
    for process in windows_processes() {
        let args = split_windows_command_line(&process.cmdline);
        if let Some(exe) = args
            .iter()
            .find(|arg| arg.to_lowercase().contains("language_server"))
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

#[cfg(windows)]
pub fn send_signal(pid: u32, sig: i32) {
    if pid == 0 {
        return;
    }
    let mut command = Command::new("taskkill");
    command.args(["/PID", &pid.to_string(), "/T"]);
    if sig == SIGKILL {
        command.arg("/F");
    }
    let _ = command.status();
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

#[cfg(windows)]
fn app_binary_path() -> Result<PathBuf> {
    if let Some(path) = std::env::var_os("AGSWITCH_APP_BINARY") {
        let path = PathBuf::from(path);
        if path.exists() {
            return Ok(path);
        }
    }
    let mut candidates = Vec::new();
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        let local = PathBuf::from(local);
        candidates.push(
            local
                .join("Programs")
                .join("Antigravity")
                .join("Antigravity.exe"),
        );
        candidates.push(local.join("Antigravity").join("Antigravity.exe"));
    }
    if let Some(program_files) = std::env::var_os("PROGRAMFILES") {
        candidates.push(
            PathBuf::from(program_files)
                .join("Antigravity")
                .join("Antigravity.exe"),
        );
    }
    if let Some(program_files) = std::env::var_os("PROGRAMFILES(X86)") {
        candidates.push(
            PathBuf::from(program_files)
                .join("Antigravity")
                .join("Antigravity.exe"),
        );
    }
    for candidate in candidates {
        if candidate.exists() {
            return Ok(candidate);
        }
    }
    if let Ok(output) = Command::new("where").arg("Antigravity.exe").output()
        && output.status.success()
    {
        let text = String::from_utf8_lossy(&output.stdout);
        if let Some(first) = text.lines().map(str::trim).find(|line| !line.is_empty()) {
            let path = PathBuf::from(first);
            if path.exists() {
                return Ok(path);
            }
        }
    }
    bail!(
        "Antigravity.exe was not found. Set AGSWITCH_APP_BINARY to its full path, \
         or install the Antigravity desktop app in the default location."
    );
}

pub fn launch_app_with_args(extra_args: &[String]) -> Result<u32> {
    let binary = app_binary_path()?;
    let mut cmd = Command::new(&binary);
    cmd.args(extra_args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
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
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        cmd.creation_flags(DETACHED_PROCESS);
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
    print!("{prompt}");
    io::stdout().flush()?;
    let mut line = String::new();
    if io::stdin().lock().read_line(&mut line)? == 0 {
        return Ok(None);
    }
    Ok(Some(line.trim().to_string()))
}

pub fn select_with_prompt(prompt: &str) -> Result<String> {
    Ok(prompt_line(prompt)?.unwrap_or_default())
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
    fs2::FileExt::lock_exclusive(&file)?;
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
}
