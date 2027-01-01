//! Desktop integration for the current interactive Windows session.
use anyhow::{Context, Result, bail, ensure};
use std::{
    env,
    ffi::OsString,
    fs::{self, File},
    io,
    os::windows::{ffi::OsStringExt, io::AsRawHandle},
    path::{Path, PathBuf},
    process::Command,
    ptr::{null, null_mut},
    sync::atomic::Ordering,
};
use windows_sys::Win32::{
    Foundation::*,
    Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom},
    Storage::FileSystem::{LOCKFILE_EXCLUSIVE_LOCK, LockFileEx},
    System::{
        Console::*, Diagnostics::ToolHelp::*, RemoteDesktop::ProcessIdToSessionId, Threading::*,
    },
    UI::{
        Shell::{CommandLineToArgvW, ShellExecuteW},
        WindowsAndMessaging::*,
    },
};

fn absolute(var: &str) -> Option<PathBuf> {
    env::var_os(var)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
}
pub fn home_dir() -> PathBuf {
    absolute("USERPROFILE")
        .or_else(env::home_dir)
        .expect("Windows user profile unavailable")
}
pub fn roaming() -> PathBuf {
    absolute("APPDATA").unwrap_or_else(|| home_dir().join("AppData/Roaming"))
}
pub(crate) fn local() -> PathBuf {
    absolute("LOCALAPPDATA").unwrap_or_else(|| home_dir().join("AppData/Local"))
}
pub fn config_dir() -> PathBuf {
    roaming().join("agswitch")
}
pub fn cache_dir() -> PathBuf {
    local().join("agswitch")
}
pub fn data_dir() -> PathBuf {
    local().join("agswitch")
}
pub fn system_binary(name: &str) -> Result<PathBuf> {
    Ok(absolute("SystemRoot")
        .context("missing SystemRoot")?
        .join("System32")
        .join(name))
}
pub fn app_binary_path() -> Result<PathBuf> {
    if let Some(path) = env::var_os("AGSWITCH_APP_BINARY") {
        let path = PathBuf::from(path);
        ensure!(
            path.is_absolute() && path.is_file(),
            "invalid AGSWITCH_APP_BINARY"
        );
        return Ok(path);
    }
    for root in std::iter::once(local().join("Programs")).chain(absolute("ProgramFiles")) {
        let exe = root.join("Antigravity/Antigravity.exe");
        if exe.is_file() {
            return Ok(exe);
        }
    }
    bail!("Antigravity.exe not found. Set AGSWITCH_APP_BINARY to the installed executable.")
}
pub fn find_ls_binary() -> Option<PathBuf> {
    let path = app_binary_path()
        .ok()?
        .parent()?
        .join("resources/bin/language_server.exe");
    path.is_file().then_some(path)
}
pub fn fill_random(buf: &mut [u8]) -> Result<()> {
    let status = unsafe {
        BCryptGenRandom(
            null_mut(),
            buf.as_mut_ptr(),
            buf.len().try_into()?,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    ensure!(status == 0, "Windows RNG failed ({status})");
    Ok(())
}
pub fn lock_file(file: &File) -> Result<()> {
    if unsafe {
        LockFileEx(
            file.as_raw_handle(),
            LOCKFILE_EXCLUSIVE_LOCK,
            0,
            1,
            0,
            &mut Default::default(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error().into());
    }
    Ok(())
}
pub fn enable_console() {
    unsafe {
        for stream in [STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
            let h = GetStdHandle(stream);
            let mut mode = 0;
            if GetConsoleMode(h, &mut mode) != 0 {
                SetConsoleMode(h, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING);
            }
        }
    }
}
pub fn console_size() -> Option<(usize, usize)> {
    let mut info = CONSOLE_SCREEN_BUFFER_INFO::default();
    if unsafe { GetConsoleScreenBufferInfo(GetStdHandle(STD_OUTPUT_HANDLE), &mut info) } == 0 {
        return None;
    }
    let r = info.srWindow;
    Some((
        (r.Right - r.Left + 1) as usize,
        (r.Bottom - r.Top + 1) as usize,
    ))
}
pub fn install_sigint_handler() {
    unsafe extern "system" fn handler(event: u32) -> i32 {
        if matches!(event, CTRL_C_EVENT | CTRL_BREAK_EVENT) {
            crate::util::INTERRUPTED.store(true, Ordering::SeqCst);
            return 1;
        }
        0
    }
    unsafe {
        SetConsoleCtrlHandler(Some(handler), 1);
    }
}
pub fn open_browser(url: &str) -> bool {
    if !url.starts_with("https://") {
        return false;
    }
    let url: Vec<_> = url.encode_utf16().chain([0]).collect();
    unsafe {
        ShellExecuteW(
            null_mut(),
            null(),
            url.as_ptr(),
            null(),
            null(),
            SW_SHOWNORMAL,
        ) as usize
            > 32
    }
}

struct Handle(HANDLE);
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}
fn session(pid: u32) -> Option<u32> {
    let mut id = 0;
    (unsafe { ProcessIdToSessionId(pid, &mut id) } != 0).then_some(id)
}
fn process(pid: u32, rights: u32) -> Option<Handle> {
    if session(pid)? != session(std::process::id())? {
        return None;
    }
    let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | rights, 0, pid) };
    if h.is_null() { None } else { Some(Handle(h)) }
}
fn matches_image(h: &Handle, exe: &Path) -> bool {
    let mut buf = vec![0u16; 32768];
    let mut size = buf.len() as u32;
    if unsafe { QueryFullProcessImageNameW(h.0, 0, buf.as_mut_ptr(), &mut size) } == 0 {
        return false;
    }
    let actual = PathBuf::from(OsString::from_wide(&buf[..size as usize]));
    matches!((actual.canonicalize(),exe.canonicalize()),(Ok(a),Ok(b)) if a==b)
}
pub fn pid_alive(pid: u32) -> bool {
    let Some(h) = process(pid, 0) else {
        return false;
    };
    let mut code = 0;
    unsafe { GetExitCodeProcess(h.0, &mut code) != 0 && code == STILL_ACTIVE as u32 }
}
pub fn pid_looks_like_ls(pid: u32) -> bool {
    process(pid, 0)
        .zip(find_ls_binary())
        .is_some_and(|(h, exe)| matches_image(&h, &exe))
}
fn processes(exe: &Path) -> Vec<(u32, u32)> {
    let mut result = Vec::new();
    unsafe {
        let raw = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if raw == INVALID_HANDLE_VALUE {
            return result;
        }
        let snap = Handle(raw);
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut ok = Process32FirstW(snap.0, &mut entry);
        while ok != 0 {
            let pid = entry.th32ProcessID;
            let end = entry
                .szExeFile
                .iter()
                .position(|&x| x == 0)
                .unwrap_or(entry.szExeFile.len());
            if exe.file_name().is_some_and(|name| {
                name.eq_ignore_ascii_case(OsString::from_wide(&entry.szExeFile[..end]))
            }) && process(pid, 0).is_some_and(|h| matches_image(&h, exe))
            {
                result.push((pid, entry.th32ParentProcessID));
            }
            ok = Process32NextW(snap.0, &mut entry);
        }
    }
    result
}
/// IDE hubs run the shared agy.exe, also used by unrelated CLI sessions.
/// Require an IDE parent in our session and never pass these PIDs to the
/// desktop kill/restart code. Only use the newest discovery file per PID.
fn ide_paths() -> Vec<PathBuf> {
    let ide = Path::new("Antigravity IDE/Antigravity IDE.exe");
    std::iter::once(local().join("Programs"))
        .chain(absolute("ProgramFiles"))
        .map(|p| p.join(ide))
        .chain(absolute("AGSWITCH_IDE_BINARY"))
        .collect()
}
pub fn ide_backend_path() -> PathBuf {
    home_dir().join(".gemini/bin/agy.exe")
}
fn ide_servers() -> Vec<(u32, u32)> {
    let exe = ide_backend_path();
    let mut servers = processes(&exe);
    if servers.is_empty() {
        return Vec::new();
    }
    let paths = ide_paths();
    servers.retain(|(_, parent)| {
        process(*parent, 0).is_some_and(|h| paths.iter().any(|path| matches_image(&h, path)))
    });
    servers
}
fn skip_ide_onboarding(
    hub: &crate::util::DaemonInfo,
    email: &str,
    retry: bool,
    job: &str,
) -> Result<()> {
    use std::os::windows::process::CommandExt;
    use std::process::Stdio;
    use std::time::{Duration, Instant};
    let (_, mut owner) = ide_servers()
        .into_iter()
        .find(|(pid, _)| *pid == hub.pid)
        .context("IDE backend exited")?;
    let apps: Vec<_> = ide_paths().iter().flat_map(|exe| processes(exe)).collect();
    // The hub belongs to the extension host. Only inspect top-level
    // windows in its own verified IDE process tree.
    for _ in 0..apps.len() {
        let (_, parent) = apps
            .iter()
            .find(|(pid, _)| *pid == owner)
            .context("IDE host exited")?;
        if !apps.iter().any(|(pid, _)| pid == parent) {
            break;
        }
        owner = *parent;
    }
    let mut child = Command::new(system_binary("WindowsPowerShell/v1.0/powershell.exe")?)
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            include_str!("ide_onboarding.ps1"),
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .env("AG_IDE_JOB", job)
        .env("AG_IDE_MARKER", job_path(hub.pid))
        .env("AG_IDE_PID", owner.to_string())
        .env("AG_IDE_EMAIL", email)
        .env("AG_IDE_PORT", hub.http_port.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            if status.code() == Some(4) && retry && current_job(hub.pid, job) && pid_alive(hub.pid)
            {
                ide_refresh::refresh_for(std::slice::from_ref(hub), Duration::from_millis(1200))?;
                return skip_ide_onboarding(hub, email, false, job);
            }
            ensure!(
                status.code() != Some(4),
                "IDE account label not visible or still stale"
            );
            ensure!(
                status.code() != Some(2),
                "review the optional settings manually"
            );
            ensure!(status.success(), "could not confirm dialog dismissal");
            return Ok(());
        }
        if start.elapsed() > Duration::from_secs(9)
            || !current_job(hub.pid, job)
            || !pid_alive(hub.pid)
        {
            let _ = child.kill();
            let _ = child.wait();
            bail!("stopped waiting for the IDE dialog");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

// A new switch invalidates the previous helper, even if the new switch
// opts out. No credentials or account names are written to this file.
fn job_path(pid: u32) -> PathBuf {
    cache_dir().join(format!("ide-onboarding-{pid}"))
}
fn current_job(pid: u32, job: &str) -> bool {
    job.len() == 32 && fs::read(job_path(pid)).is_ok_and(|b| b == job.as_bytes())
}
pub fn cancel_onboarding(pid: u32) {
    let _ = fs::remove_file(job_path(pid));
}

pub fn start_onboarding(hub: &crate::util::DaemonInfo, _email: &str) -> Result<()> {
    let pid = hub.pid;
    use std::os::windows::ffi::OsStrExt;
    let mut nonce = [0; 16];
    fill_random(&mut nonce)?;
    let job: String = nonce.iter().map(|b| format!("{b:02x}")).collect();
    crate::util::write_atomic(&job_path(pid), job.as_bytes(), 0o600)?;
    // Redirecting standard streams alone still lets Windows inherit the
    // original pipe handles. Disable handle inheritance altogether so the
    // shell sees EOF immediately when the switching process exits.
    let exe: Vec<u16> = env::current_exe()?
        .as_os_str()
        .encode_wide()
        .chain([0])
        .collect();
    let mut args: Vec<u16> = format!("ag.exe --ide-onboarding-worker {pid} {job}")
        .encode_utf16()
        .chain([0])
        .collect();
    let startup = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let mut info = PROCESS_INFORMATION::default();
    // SAFETY: both strings are NUL-terminated, args is writable, and all
    // buffers live for the call. Only the two returned handles are ours.
    unsafe {
        if CreateProcessW(
            exe.as_ptr(),
            args.as_mut_ptr(),
            null(),
            null(),
            0,
            CREATE_NO_WINDOW,
            null(),
            null(),
            &startup,
            &mut info,
        ) == 0
        {
            return Err(io::Error::last_os_error().into());
        }
        CloseHandle(info.hThread);
        CloseHandle(info.hProcess);
    }
    Ok(())
}

pub fn onboarding_worker() -> Result<()> {
    let mut args = env::args().skip(2);
    let pid = args.next().context("missing hub")?.parse()?;
    let job = args.next().context("missing job")?;
    ensure!(current_job(pid, &job), "superseded switch");
    let config = crate::store::load_config()?;
    if !config.skip_onboarding {
        return Ok(());
    }
    let hub = ide_daemons()
        .into_iter()
        .find(|d| d.pid == pid)
        .context("IDE exited")?;
    let email = crate::store::read_active_credential()?
        .and_then(|c| c.email())
        .context("no active account")?;
    ensure!(current_job(pid, &job), "superseded switch");
    skip_ide_onboarding(&hub, &email, config.ui_reload, &job)
}

pub fn ide_daemons() -> Vec<crate::util::DaemonInfo> {
    let mut servers = ide_servers();
    if servers.is_empty() {
        return vec![];
    }
    let mut hubs = Vec::new();
    for path in crate::util::daemon_files() {
        if servers.is_empty() {
            break;
        }
        if let Some(d) = crate::util::read_daemon_file(&path)
            && let Some(i) = servers.iter().position(|(pid, _)| *pid == d.pid)
        {
            servers.swap_remove(i);
            hubs.push(d);
        }
    }
    hubs
}

#[path = "ide_refresh.rs"]
mod ide_refresh;
pub use ide_refresh::refresh_ide;

pub fn find_app_pids() -> Vec<u32> {
    let Ok(exe) = app_binary_path() else {
        return vec![];
    };
    let apps = processes(&exe);
    let servers = find_ls_binary().map(|p| processes(&p)).unwrap_or_default();
    apps.iter()
        .filter(|(_, parent)| !apps.iter().chain(&servers).any(|(pid, _)| pid == parent))
        .map(|x| x.0)
        .collect()
}
pub fn find_ls_pid() -> Option<u32> {
    crate::util::current_daemon()
        .map(|d| d.pid)
        .or_else(|| processes(&find_ls_binary()?).first().map(|x| x.0))
}
fn split_args(line: &str) -> Vec<String> {
    let wide: Vec<_> = line.encode_utf16().chain([0]).collect();
    unsafe {
        let mut count = 0;
        let argv = CommandLineToArgvW(wide.as_ptr(), &mut count);
        if argv.is_null() {
            return vec![];
        }
        let mut args = vec![];
        for i in 1..count as usize {
            let p = *argv.add(i);
            let mut len = 0;
            while *p.add(len) != 0 {
                len += 1;
            }
            args.push(String::from_utf16_lossy(std::slice::from_raw_parts(p, len)));
        }
        LocalFree(argv.cast());
        args
    }
}
pub fn app_args(pid: u32) -> Vec<String> {
    let Ok(ps) = system_binary("WindowsPowerShell/v1.0/powershell.exe") else {
        return vec![];
    };
    let script = format!(
        "[Console]::OutputEncoding=[Text.Encoding]::UTF8; (Get-CimInstance Win32_Process -Filter 'ProcessId={pid}').CommandLine"
    );
    match Command::new(ps)
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .output()
    {
        Ok(out) if out.status.success() => split_args(String::from_utf8_lossy(&out.stdout).trim()),
        _ => vec![],
    }
}
unsafe extern "system" fn close_window(hwnd: HWND, pid: LPARAM) -> i32 {
    unsafe {
        let mut owner = 0;
        GetWindowThreadProcessId(hwnd, &mut owner);
        if owner == pid as u32 && IsWindowVisible(hwnd) != 0 {
            PostMessageW(hwnd, WM_CLOSE, 0, 0);
        }
    }
    1
}
pub fn send_signal(pid: u32, sig: i32) {
    let Some(h) = process(pid, PROCESS_TERMINATE) else {
        return;
    };
    if app_binary_path().is_ok_and(|exe| matches_image(&h, &exe)) {
        if sig == crate::util::SIGTERM {
            unsafe {
                EnumWindows(Some(close_window), pid as isize);
            }
            return;
        }
    } else if !find_ls_binary().is_some_and(|exe| matches_image(&h, &exe)) {
        return;
    }
    unsafe {
        TerminateProcess(h.0, 1);
    }
}

// Windows permits moving the running image but not overwriting it.
pub fn replace_exe(temp: &Path, exe: &Path) -> Result<()> {
    let mut name = temp.as_os_str().to_owned();
    name.push(".old");
    let backup = PathBuf::from(name);
    ensure!(!backup.exists(), "update backup already exists");
    fs::rename(exe, &backup)?;
    if let Err(error) = fs::rename(temp, exe) {
        fs::rename(&backup, exe)
            .with_context(|| format!("restore previous executable from {}", backup.display()))?;
        return Err(error.into());
    }
    let _ = fs::remove_file(backup);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Cli, run, store, util};
    #[test]
    fn quoted_flags_survive_relaunch() {
        assert_eq!(
            split_args(
                r#""C:\Program Files\Antigravity.exe" "--user-data-dir=C:\A B\用户名" --remote-debugging-port=9090"#
            ),
            [
                r"--user-data-dir=C:\A B\用户名",
                "--remote-debugging-port=9090"
            ]
        );
        assert!(pid_alive(std::process::id()));
        assert!(!pid_looks_like_ls(std::process::id()));
    }

    #[test]
    fn windows_switch_roundtrip() {
        // Run in a separate process to isolate environment changes from other tests.
        if env::var_os("AG_TEST_CHILD").is_none() {
            let root = env::temp_dir().join(format!("ag test é {}", std::process::id()));
            fs::create_dir(&root).unwrap();
            let out = Command::new(env::current_exe().unwrap())
                .args(["--exact", "windows::tests::windows_switch_roundtrip"])
                .env("AG_TEST_CHILD", "1")
                .env("APPDATA", &root)
                .env("LOCALAPPDATA", &root)
                .env("USERPROFILE", &root)
                .env("AGSWITCH_APP_BINARY", root.join("absent.exe"))
                .output()
                .unwrap();
            fs::remove_dir_all(root).unwrap();
            assert!(
                out.status.success(),
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            return;
        }
        // A second request invalidates old workers even when selecting
        // the same account. This test uses the isolated cache above.
        let nonce = "a".repeat(32);
        crate::util::write_atomic(&job_path(42), nonce.as_bytes(), 0o600).unwrap();
        assert!(current_job(42, &nonce));
        assert!(!current_job(42, &"b".repeat(32)));
        cancel_onboarding(42);
        assert!(!current_job(42, &nonce));
        struct Cleanup;
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = store::delete_active_credential();
            }
        }
        let _cleanup = Cleanup;
        let emails = ["first@ag.test", "second@ag.test"];
        store::update_vault(|vault| {
            for email in emails {
                vault.upsert(serde_json::from_value(serde_json::json!({
                    "email":email,"credential":{"id_token_email":email,
                    "token":{"access_token":"fake","expiry":util::now_ts()+3600}}
                }))?);
            }
            Ok(())
        })
        .unwrap();
        let command = |args: &[&str]| run(Cli::try_parse_from(args.iter().copied()).ok().unwrap());
        let marker = home_dir().join(".gemini/antigravity-unified-session");
        for (query, expected) in [("1", emails[0]), ("second", emails[1]), ("next", emails[0])] {
            if marker.exists() {
                fs::remove_file(&marker).unwrap();
            }
            command(&["ag", query]).unwrap();
            assert_eq!(fs::metadata(&marker).unwrap().len(), 0);
            let cred = store::read_active_credential().unwrap().unwrap();
            assert_eq!(cred.email().as_deref(), Some(expected));
            assert_eq!(cred.value["unified"], true);
            assert_eq!(
                store::load_state().unwrap().last_active.as_deref(),
                Some(expected)
            );
        }
        // Deny replacement of state.json after the credential write. The
        // command must fail and put the old Credential Manager entry back.
        use std::os::windows::fs::OpenOptionsExt;
        let held = fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(util::state_path())
            .unwrap();
        let failure = command(&["ag", "2"]).unwrap_err();
        drop(held);
        assert!(
            format!("{failure:#}").contains("restored the previous account"),
            "{failure:#}"
        );
        assert_eq!(
            store::read_active_credential()
                .unwrap()
                .unwrap()
                .email()
                .as_deref(),
            Some(emails[0])
        );
        assert_eq!(
            store::load_state().unwrap().last_active.as_deref(),
            Some(emails[0])
        );
        let storage = crate::onboarding::profile_dir().join("app_storage.json");
        let before = fs::read(&storage).unwrap();
        let profile: serde_json::Value = serde_json::from_slice(&before).unwrap();
        assert_eq!(profile["agy.onboarding.lastLoginUsername"], emails[0]);
        let mut config = store::load_config().unwrap();
        config.skip_onboarding = false;
        store::save_config(&config).unwrap();
        command(&["ag", "2"]).unwrap();
        assert_eq!(fs::read(&storage).unwrap(), before);
        command(&["ag", "1"]).unwrap();
        assert!(command(&["ag", "remove", "1", "-y"]).is_err());
        command(&["ag", "rm", "2", "-y"]).unwrap();
        fs::remove_file(util::accounts_path()).unwrap();
        assert_eq!(store::read_vault().unwrap().accounts.len(), 1);
        store::delete_active_credential().unwrap();
        assert!(store::read_active_credential().unwrap().is_none());
        assert!(!marker.exists());
    }
}

#[cfg(test)]
#[test]
fn update_restores_previous_on_failure() {
    let dir = env::temp_dir().join(format!("ag-update-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let exe = dir.join("ag.exe");
    let temp = dir.join(".download");
    fs::write(&exe, b"old").unwrap();
    assert!(replace_exe(&temp, &exe).is_err());
    assert_eq!(fs::read(&exe).unwrap(), b"old");
    fs::write(&temp, b"new").unwrap();
    replace_exe(&temp, &exe).unwrap();
    assert_eq!(fs::read(&exe).unwrap(), b"new");
    fs::remove_dir_all(dir).unwrap();
}
