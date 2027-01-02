//! HTTP for `ag` without a built-in TLS stack.
//!
//! * `https://` goes through libcurl, loaded at runtime with `dlopen`
//!   (`libcurl.so.4`, then `libcurl-gnutls.so.4`), and falls back to the
//!   `curl` command when no libcurl can be loaded.
//! * `http://127.0.0.1:...` (language server, DevTools) uses a tiny
//!   `TcpStream` client, so local calls never depend on libcurl.
//!
//! Secrets never appear on a command line: libcurl takes them in-process and
//! the `curl` fallback reads its whole config from stdin.
use anyhow::{Context, Result, bail};
use std::io::{ErrorKind, Read, Write};
use std::net::TcpStream;
use std::process::{Command, Stdio};
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use std::time::Duration;

pub struct Response {
    pub status: u16,
    pub body: String,
    pub location: Option<String>,
    /// Delta-seconds form of the `Retry-After` response header, when sent.
    pub retry_after: Option<u64>,
}

/// Reject header names/values that could split or inject HTTP headers.
fn validate_headers(headers: &[(&str, &str)]) -> Result<()> {
    for &(name, value) in headers {
        if name.is_empty() || name.chars().any(|c| c.is_control() || c == ':' || c == ' ') {
            bail!("invalid header name");
        }
        if value.chars().any(|c| c == '\r' || c == '\n') {
            bail!("invalid header value for {name}");
        }
    }
    Ok(())
}

// Script token and quota responses on one test thread. Unexpected
// requests fail the test rather than contacting the real service.
#[cfg(test)]
pub(crate) mod fixture {
    use super::Response;
    use std::{cell::RefCell, collections::VecDeque};
    type Replies = VecDeque<(&'static str, u16, serde_json::Value)>;
    thread_local! { static REPLIES: RefCell<Option<Replies>> = const {RefCell::new(None)}; }

    pub fn run<T>(responses: impl Into<Replies>, f: impl FnOnce() -> T) -> T {
        assert!(REPLIES.replace(Some(responses.into())).is_none());
        let result = f();
        assert!(REPLIES.take().unwrap().is_empty());
        result
    }

    pub(super) fn reply(url: &str) -> Option<Response> {
        REPLIES.with_borrow_mut(|responses| {
            let (suffix, status, body) =
                responses.as_mut()?.pop_front().expect("unexpected request");
            assert!(url.ends_with(suffix));
            Some(Response {
                status,
                body: body.to_string(),
                location: None,
                retry_after: None,
            })
        })
    }
}

pub fn request(
    method: &str,
    url: &str,
    headers: &[(&str, &str)],
    body: Option<&str>,
    timeout: Duration,
) -> Result<Response> {
    request_inner(method, url, headers, body, timeout, false)
}

// Only updater requests opt into cancellation. Other commands may need to
// complete a rollback after Ctrl+C.
pub fn update_request(method: &str, url: &str, headers: &[(&str, &str)]) -> Result<Response> {
    request_inner(method, url, headers, None, Duration::from_secs(60), true)
}

fn request_inner(
    method: &str,
    url: &str,
    headers: &[(&str, &str)],
    body: Option<&str>,
    timeout: Duration,
    cancellable: bool,
) -> Result<Response> {
    validate_headers(headers)?;
    #[cfg(test)]
    if let Some(response) = fixture::reply(url) {
        return Ok(response);
    }
    if url.starts_with("http://") {
        return local(method, url, headers, body, timeout);
    }
    if !url.starts_with("https://") {
        bail!("unsupported URL scheme (only http:// loopback and https:// are allowed)");
    }
    #[cfg(unix)]
    if let Some(lib) = libcurl::lib() {
        let mut sink = libcurl::Sink::Mem(Vec::new());
        let (status, location, retry_after) = libcurl::perform(
            lib,
            method,
            url,
            headers,
            body,
            timeout,
            method != "HEAD",
            cancellable,
            &mut sink,
        )?;
        let libcurl::Sink::Mem(bytes) = sink else {
            unreachable!()
        };
        return Ok(Response {
            status,
            body: String::from_utf8_lossy(&bytes).into_owned(),
            location,
            retry_after,
        });
    }
    cli_request(method, url, headers, body, timeout, cancellable)
}

pub fn download(
    url: &str,
    path: &std::path::Path,
    headers: &[(&str, &str)],
    timeout: Duration,
) -> Result<()> {
    validate_headers(headers)?;
    if !url.starts_with("https://") {
        bail!("unsupported URL scheme for download (https:// only)");
    }
    crate::ui::download_progress(path, |total| {
        download_to_file(url, path, headers, timeout, total)
    })
}

// Ignore redirect body lengths. A new response may also have no length.
fn observe_header(line: &[u8], total: &AtomicU64) {
    if line.starts_with(b"HTTP/") {
        total.store(0, Ordering::Relaxed);
    } else if let Ok(line) = std::str::from_utf8(line)
        && let Some((key, value)) = line.split_once(':')
        && key.eq_ignore_ascii_case("content-length")
    {
        total.store(value.trim().parse().unwrap_or(0), Ordering::Relaxed);
    }
}

fn download_to_file(
    url: &str,
    path: &std::path::Path,
    headers: &[(&str, &str)],
    timeout: Duration,
    total: Option<Arc<AtomicU64>>,
) -> Result<()> {
    #[cfg(unix)]
    if let Some(lib) = libcurl::lib() {
        // O_NOFOLLOW: refuse to write through a planted symlink at `path`.
        use std::os::unix::fs::OpenOptionsExt;
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)
            .with_context(|| format!("creating {}", path.display()))?;
        let mut sink = libcurl::Sink::File(file, 0, total);
        libcurl::perform(
            lib, "GET", url, headers, None, timeout, true, true, &mut sink,
        )?;
        if let libcurl::Sink::File(f, ..) = &mut sink {
            f.flush()?;
        }
        return Ok(());
    }
    cli_download(url, path, headers, timeout, total)
}

// ---------------------------------------------------------------- libcurl --

#[cfg(unix)]
mod libcurl {
    use anyhow::{Context, Result, bail};
    use std::ffi::{CStr, CString, c_char, c_int, c_long, c_void};
    use std::io::Write;
    use std::sync::{Mutex, OnceLock};
    use std::time::Duration;

    type Setopt = unsafe extern "C" fn(*mut c_void, c_int, ...) -> c_int;
    type Getinfo = unsafe extern "C" fn(*mut c_void, c_int, ...) -> c_int;
    type GlobalInitFn = unsafe extern "C" fn(c_long) -> c_int;
    type InitFn = unsafe extern "C" fn() -> *mut c_void;
    type HandleFn = unsafe extern "C" fn(*mut c_void);
    type PerformFn = unsafe extern "C" fn(*mut c_void) -> c_int;
    type SlistAppendFn = unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void;
    type StrerrorFn = unsafe extern "C" fn(c_int) -> *const c_char;

    type MultiHandle = unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int;
    type MultiPerform = unsafe extern "C" fn(*mut c_void, *mut c_int) -> c_int;
    type MultiWait =
        unsafe extern "C" fn(*mut c_void, *mut c_void, u32, c_int, *mut c_int) -> c_int;
    type MultiRead = unsafe extern "C" fn(*mut c_void, *mut c_int) -> *const CurlMsg;

    // CURLMsg from curl/multi.h. Only CURLMSG_DONE carries a result code.
    #[repr(C)]
    struct CurlMsg {
        kind: c_int,
        easy: *mut c_void,
        data: MsgData,
    }
    #[repr(C)]
    union MsgData {
        result: c_int,
        whatever: *mut c_void,
    }

    pub struct Lib {
        multi_init: InitFn,
        multi_add: MultiHandle,
        multi_remove: MultiHandle,
        multi_perform: MultiPerform,
        multi_wait: MultiWait,
        multi_read: MultiRead,
        multi_cleanup: PerformFn,
        init: InitFn,
        cleanup: HandleFn,
        reset: HandleFn,
        perform: PerformFn,
        setopt: Setopt,
        getinfo: Getinfo,
        slist_append: SlistAppendFn,
        slist_free_all: HandleFn,
        strerror: StrerrorFn,
    }

    // Stable libcurl ABI constants (curl/curl.h).
    const OPT_WRITEDATA: c_int = 10001;
    const OPT_URL: c_int = 10002;
    const OPT_POSTFIELDS: c_int = 10015;
    const OPT_HTTPHEADER: c_int = 10023;
    const OPT_WRITEFUNCTION: c_int = 20011;
    const OPT_TIMEOUT_MS: c_int = 155;
    const OPT_NOBODY: c_int = 44;
    const OPT_FAILONERROR: c_int = 45;
    const OPT_FOLLOWLOCATION: c_int = 52;
    const OPT_POSTFIELDSIZE: c_int = 60;
    const OPT_MAXREDIRS: c_int = 68;
    const OPT_CONNECTTIMEOUT_MS: c_int = 156;
    const OPT_NOSIGNAL: c_int = 99;
    const OPT_HTTPGET: c_int = 80;
    const OPT_CUSTOMREQUEST: c_int = 10036;
    const OPT_HEADERFUNCTION: c_int = 20079;
    const OPT_HEADERDATA: c_int = 10029;
    // Long-bitmask protocol whitelists (deprecated in favour of the _STR
    // variants but part of the stable ABI and present in every libcurl
    // since 7.62; verified against the system libcurl).
    const OPT_PROTOCOLS: c_int = 181;
    const OPT_REDIR_PROTOCOLS: c_int = 182;
    const CURLPROTO_HTTPS: c_long = 2;
    const INFO_RESPONSE_CODE: c_int = 0x20_0002;
    const INFO_REDIRECT_URL: c_int = 0x10_001F;

    /// Cap in-memory response bodies; a hostile endpoint must not OOM us.
    const MAX_MEM_BODY: usize = 32 * 1024 * 1024;
    /// Cap streamed downloads (release assets are ~1 MiB).
    const MAX_FILE_BODY: u64 = 512 * 1024 * 1024;

    pub fn lib() -> Option<&'static Lib> {
        static LIB: OnceLock<Option<Lib>> = OnceLock::new();
        LIB.get_or_init(|| {
            [c"libcurl.so.4", c"libcurl-gnutls.so.4"]
                .into_iter()
                .find_map(load_from)
        })
        .as_ref()
    }

    pub fn load_from(name: &CStr) -> Option<Lib> {
        let h = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        if h.is_null() {
            return None;
        }
        let lib = bind(h);
        if lib.is_none() {
            // Never leave a half-usable libcurl mapped next to the next candidate.
            unsafe { libc::dlclose(h) };
        }
        lib
    }

    fn bind(h: *mut c_void) -> Option<Lib> {
        macro_rules! sym {
            ($n:literal, $t:ty) => {{
                let p = unsafe { libc::dlsym(h, concat!($n, "\0").as_ptr().cast()) };
                if p.is_null() {
                    return None;
                }
                unsafe { std::mem::transmute::<*mut c_void, $t>(p) }
            }};
        }
        let global_init = sym!("curl_global_init", GlobalInitFn);
        let lib = Lib {
            multi_init: sym!("curl_multi_init", InitFn),
            multi_add: sym!("curl_multi_add_handle", MultiHandle),
            multi_remove: sym!("curl_multi_remove_handle", MultiHandle),
            multi_perform: sym!("curl_multi_perform", MultiPerform),
            multi_wait: sym!("curl_multi_wait", MultiWait),
            multi_read: sym!("curl_multi_info_read", MultiRead),
            multi_cleanup: sym!("curl_multi_cleanup", PerformFn),
            init: sym!("curl_easy_init", InitFn),
            cleanup: sym!("curl_easy_cleanup", HandleFn),
            reset: sym!("curl_easy_reset", HandleFn),
            perform: sym!("curl_easy_perform", PerformFn),
            setopt: sym!("curl_easy_setopt", Setopt),
            getinfo: sym!("curl_easy_getinfo", Getinfo),
            slist_append: sym!("curl_slist_append", SlistAppendFn),
            slist_free_all: sym!("curl_slist_free_all", HandleFn),
            strerror: sym!("curl_easy_strerror", StrerrorFn),
        };
        // CURL_GLOBAL_DEFAULT; must run once, before any other thread uses curl.
        (unsafe { global_init(3) } == 0).then_some(lib)
    }

    pub enum Sink {
        Mem(Vec<u8>),
        File(std::fs::File, u64, Option<std::sync::Arc<super::AtomicU64>>),
    }

    extern "C" fn write_cb(
        ptr: *const c_char,
        size: usize,
        nmemb: usize,
        user: *mut c_void,
    ) -> usize {
        // Returning less than size*nmemb aborts the transfer with an error.
        let Some(n) = size.checked_mul(nmemb) else {
            return 0;
        };
        if n > 0 && ptr.is_null() {
            return 0;
        }
        let data = if n == 0 {
            &[][..]
        } else {
            unsafe { std::slice::from_raw_parts(ptr.cast::<u8>(), n) }
        };
        match unsafe { &mut *user.cast::<Sink>() } {
            Sink::Mem(v) => {
                if v.len().saturating_add(n) > MAX_MEM_BODY || v.try_reserve(n).is_err() {
                    return 0;
                }
                v.extend_from_slice(data);
                n
            }
            Sink::File(f, written, _) => {
                if *written + n as u64 > MAX_FILE_BODY {
                    return 0;
                }
                if f.write_all(data).is_ok() {
                    *written += n as u64;
                    n
                } else {
                    0
                }
            }
        }
    }

    /// Raw response headers, scanned afterwards for `Retry-After`.
    struct HeaderSink(Vec<u8>, Option<std::sync::Arc<super::AtomicU64>>);

    extern "C" fn header_cb(
        ptr: *const c_char,
        size: usize,
        nmemb: usize,
        user: *mut c_void,
    ) -> usize {
        let Some(n) = size.checked_mul(nmemb) else {
            return 0;
        };
        if n > 0 && ptr.is_null() {
            return 0;
        }
        let data = if n == 0 {
            &[][..]
        } else {
            unsafe { std::slice::from_raw_parts(ptr.cast::<u8>(), n) }
        };
        let sink = unsafe { &mut *user.cast::<HeaderSink>() };
        if sink.0.len().saturating_add(n) > 64 * 1024 || sink.0.try_reserve(n).is_err() {
            return 0;
        }
        if let Some(total) = &sink.1 {
            super::observe_header(data, total);
        }
        sink.0.extend_from_slice(data);
        n
    }

    fn retry_after_from_headers(raw: &[u8]) -> Option<u64> {
        let text = String::from_utf8_lossy(raw);
        let mut found = None;
        for line in text.lines() {
            if let Some((name, value)) = line.split_once(':')
                && name.trim().eq_ignore_ascii_case("retry-after")
                && let Ok(secs) = value.trim().parse::<u64>()
            {
                found = Some(secs);
            }
        }
        found
    }

    // curl_easy_perform can block during a stalled TLS handshake without
    // invoking a progress callback. Drive one transfer in bounded waits so
    // Ctrl+C can interrupt the handshake as well as the response body.
    unsafe fn perform_update(lib: &Lib, easy: *mut c_void) -> c_int {
        const CURLE_FAILED_INIT: c_int = 2;
        const CURLE_ABORTED_BY_CALLBACK: c_int = 42;
        const CURLMSG_DONE: c_int = 1;
        // SAFETY: easy and its callback data stay live through removal. The
        // result is copied before the multi handle releases its messages.
        unsafe {
            let multi = (lib.multi_init)();
            if multi.is_null() {
                return CURLE_FAILED_INIT;
            }
            if (lib.multi_add)(multi, easy) != 0 {
                (lib.multi_cleanup)(multi);
                return CURLE_FAILED_INIT;
            }
            let result = loop {
                if crate::util::interrupted() {
                    break CURLE_ABORTED_BY_CALLBACK;
                }
                let mut running = 0;
                if (lib.multi_perform)(multi, &mut running) != 0 {
                    break CURLE_FAILED_INIT;
                }
                if running == 0 {
                    let mut left = 0;
                    let msg = (lib.multi_read)(multi, &mut left);
                    if msg.is_null() || (*msg).kind != CURLMSG_DONE {
                        break CURLE_FAILED_INIT;
                    }
                    break (*msg).data.result;
                }
                let mut ready = 0;
                if (lib.multi_wait)(multi, std::ptr::null_mut(), 0, 100, &mut ready) != 0 {
                    break CURLE_FAILED_INIT;
                }
            };
            (lib.multi_remove)(multi, easy);
            (lib.multi_cleanup)(multi);
            result
        }
    }

    /// Idle easy handles. A handle keeps its connection alive between requests, so
    /// the per-account refresh threads reuse each other's TLS sessions.
    struct Handle(*mut c_void);
    unsafe impl Send for Handle {}

    fn pool() -> &'static Mutex<Vec<Handle>> {
        static POOL: OnceLock<Mutex<Vec<Handle>>> = OnceLock::new();
        POOL.get_or_init(|| Mutex::new(Vec::new()))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn perform(
        lib: &Lib,
        method: &str,
        url: &str,
        headers: &[(&str, &str)],
        body: Option<&str>,
        timeout: Duration,
        follow: bool,
        cancellable: bool,
        sink: &mut Sink,
    ) -> Result<(u16, Option<String>, Option<u64>)> {
        let c_url = CString::new(url).context("invalid URL")?;
        let c_method = CString::new(method).context("invalid method")?;
        let c_headers = headers
            .iter()
            .map(|(k, v)| CString::new(format!("{k}: {v}")))
            .collect::<Result<Vec<_>, _>>()
            .context("invalid header")?;
        let timeout_ms = timeout.as_millis().clamp(1, i64::MAX as u128) as c_long;
        unsafe {
            let pooled = pool().lock().ok().and_then(|mut p| p.pop());
            let h = match pooled {
                Some(Handle(h)) => h,
                None => (lib.init)(),
            };
            if h.is_null() {
                bail!("libcurl could not create a request handle");
            }
            let mut list = std::ptr::null_mut();
            for c in &c_headers {
                let next = (lib.slist_append)(list, c.as_ptr());
                if next.is_null() {
                    (lib.cleanup)(h);
                    if !list.is_null() {
                        (lib.slist_free_all)(list);
                    }
                    bail!("out of memory building request headers");
                }
                list = next;
            }
            let mut rc = 0;
            rc |= (lib.setopt)(h, OPT_NOSIGNAL, 1 as c_long);
            rc |= (lib.setopt)(h, OPT_URL, c_url.as_ptr());
            rc |= (lib.setopt)(h, OPT_TIMEOUT_MS, timeout_ms);
            rc |= (lib.setopt)(h, OPT_CONNECTTIMEOUT_MS, timeout_ms.min(15_000));
            rc |= (lib.setopt)(h, OPT_HTTPHEADER, list);
            rc |= (lib.setopt)(h, OPT_WRITEFUNCTION, write_cb as *const c_void);
            rc |= (lib.setopt)(h, OPT_WRITEDATA, sink as *mut Sink as *mut c_void);
            let mut header_sink = HeaderSink(
                Vec::new(),
                match sink {
                    Sink::File(_, _, total) => total.clone(),
                    Sink::Mem(_) => None,
                },
            );
            rc |= (lib.setopt)(h, OPT_HEADERFUNCTION, header_cb as *const c_void);
            rc |= (lib.setopt)(
                h,
                OPT_HEADERDATA,
                &mut header_sink as *mut HeaderSink as *mut c_void,
            );
            // HTTPS only, including after redirects: never let a redirect
            // downgrade a credential-bearing request to plaintext HTTP.
            rc |= (lib.setopt)(h, OPT_PROTOCOLS, CURLPROTO_HTTPS);
            rc |= (lib.setopt)(h, OPT_REDIR_PROTOCOLS, CURLPROTO_HTTPS);
            match method {
                "HEAD" => {
                    rc |= (lib.setopt)(h, OPT_NOBODY, 1 as c_long);
                }
                "GET" => {
                    rc |= (lib.setopt)(h, OPT_HTTPGET, 1 as c_long);
                }
                "POST" => {
                    rc |= (lib.setopt)(h, OPT_POSTFIELDSIZE, body.map_or(0, str::len) as c_long);
                    if let Some(b) = body {
                        rc |= (lib.setopt)(h, OPT_POSTFIELDS, b.as_ptr().cast::<c_void>());
                    }
                }
                _ => {
                    rc |= (lib.setopt)(h, OPT_CUSTOMREQUEST, c_method.as_ptr());
                    if let Some(b) = body {
                        rc |= (lib.setopt)(h, OPT_POSTFIELDSIZE, b.len() as c_long);
                        rc |= (lib.setopt)(h, OPT_POSTFIELDS, b.as_ptr().cast::<c_void>());
                    }
                }
            }
            if follow {
                rc |= (lib.setopt)(h, OPT_FOLLOWLOCATION, 1 as c_long);
                rc |= (lib.setopt)(h, OPT_MAXREDIRS, 10 as c_long);
            }
            if matches!(sink, Sink::File(..)) {
                rc |= (lib.setopt)(h, OPT_FAILONERROR, 1 as c_long);
            }
            let perform_rc = if rc != 0 {
                -1
            } else if cancellable {
                perform_update(lib, h)
            } else {
                (lib.perform)(h)
            };
            if perform_rc != 0 {
                let msg = if rc != 0 {
                    "this libcurl rejected a request option".to_string()
                } else {
                    CStr::from_ptr((lib.strerror)(perform_rc))
                        .to_string_lossy()
                        .into_owned()
                };
                (lib.cleanup)(h);
                (lib.slist_free_all)(list);
                bail!("{msg}");
            }
            let mut code: c_long = 0;
            let info_rc = (lib.getinfo)(h, INFO_RESPONSE_CODE, &mut code as *mut c_long);
            let mut redirect: *const c_char = std::ptr::null();
            let info_rc2 = (lib.getinfo)(h, INFO_REDIRECT_URL, &mut redirect as *mut *const c_char);
            if info_rc != 0 || info_rc2 != 0 {
                (lib.cleanup)(h);
                (lib.slist_free_all)(list);
                bail!("libcurl could not read the response information");
            }
            let location = (!redirect.is_null())
                .then(|| CStr::from_ptr(redirect).to_string_lossy().into_owned());
            (lib.reset)(h); // drops options, keeps the live connection
            (lib.slist_free_all)(list);
            match pool().lock() {
                Ok(mut p) if p.len() < 64 => p.push(Handle(h)),
                _ => (lib.cleanup)(h),
            }
            Ok((
                code as u16,
                location,
                retry_after_from_headers(&header_sink.0),
            ))
        }
    }
}

// ------------------------------------------------------------ curl command --

fn cfg_quote(s: &str) -> String {
    let mut o = String::from("\"");
    for c in s.chars() {
        match c {
            '\\' => o.push_str("\\\\"),
            '"' => o.push_str("\\\""),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            _ => o.push(c),
        }
    }
    o.push('"');
    o
}

fn run_curl(
    cfg: &str,
    total: Option<Arc<AtomicU64>>,
    cancellable: bool,
) -> Result<std::process::Output> {
    // `-q` first: ignore any user ~/.curlrc (it could disable TLS checks or
    // inject proxies/headers into credential-bearing requests).
    #[cfg(windows)]
    let curl = crate::windows::system_binary("curl.exe")?;
    #[cfg(unix)]
    let curl = "curl";
    let mut child = Command::new(curl)
        .args(["-q", "-K", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("HTTPS requires curl")?;
    child
        .stdin
        .take()
        .context("curl stdin")?
        .write_all(cfg.as_bytes())?;
    if !cancellable {
        return Ok(child.wait_with_output()?);
    }

    // Keep ownership of curl so Ctrl+C can stop it even if the console
    // signal only reached ag. Drain both pipes while waiting to avoid stalls.
    let mut stdout = child.stdout.take().context("curl stdout")?;
    let mut stderr = child.stderr.take().context("curl stderr")?;
    let mut output = Vec::new();
    let mut errors = Vec::new();
    let status = std::thread::scope(|scope| -> Result<_> {
        let reader = scope.spawn(|| -> std::io::Result<()> {
            if let Some(total) = total {
                use std::io::{BufRead, BufReader};
                for line in BufReader::new(stdout).split(b'\n') {
                    observe_header(&line?, &total);
                }
            } else {
                stdout.read_to_end(&mut output)?;
            }
            Ok(())
        });
        let err_reader = scope.spawn(|| stderr.read_to_end(&mut errors));
        let status = loop {
            if crate::util::interrupted() {
                let _ = child.kill();
                child.wait()?;
                bail!("update cancelled");
            }
            if let Some(status) = child.try_wait()? {
                break status;
            }
            std::thread::sleep(Duration::from_millis(30));
        };
        reader.join().unwrap()?;
        err_reader.join().unwrap()?;
        Ok(status)
    })?;
    Ok(std::process::Output {
        status,
        stdout: output,
        stderr: errors,
    })
}

fn cli_common(url: &str, headers: &[(&str, &str)], timeout: Duration) -> String {
    let t = timeout.as_secs().max(1);
    // `=https` restricts both the initial protocol and redirect targets, so
    // a redirect can never downgrade a credential-bearing request to http.
    let mut cfg = format!(
        "url = {}\nsilent\nshow-error\nproto = \"=https\"\nproto-redir = \"=https\"\nmax-time = {t}\nconnect-timeout = {}\n",
        cfg_quote(url),
        t.min(15)
    );
    for (k, v) in headers {
        cfg.push_str(&format!("header = {}\n", cfg_quote(&format!("{k}: {v}"))));
    }
    cfg
}

fn cli_request(
    method: &str,
    url: &str,
    headers: &[(&str, &str)],
    body: Option<&str>,
    timeout: Duration,
    cancellable: bool,
) -> Result<Response> {
    let mut cfg = cli_common(url, headers, timeout);
    cfg.push_str("include\n");
    if method == "HEAD" {
        cfg.push_str("head\n");
    } else {
        cfg.push_str("location\nmax-redirs = 10\n");
        if method != "GET" {
            cfg.push_str(&format!("request = {}\n", cfg_quote(method)));
        }
        if let Some(b) = body {
            cfg.push_str(&format!("data-raw = {}\n", cfg_quote(b)));
        }
    }
    let out = run_curl(&cfg, None, cancellable)?;
    if !out.status.success() {
        // Transport failure: partial stdout must never be parsed as a
        // complete response. (We do not set `fail`, so HTTP error statuses
        // still exit 0 and reach the caller as statuses.)
        let stderr = String::from_utf8_lossy(&out.stderr);
        let stderr = stderr.trim();
        if stderr.is_empty() {
            bail!("curl failed with {}", out.status);
        }
        bail!("{stderr}");
    }
    parse(&out.stdout, false)
}

fn cli_download(
    url: &str,
    path: &std::path::Path,
    headers: &[(&str, &str)],
    timeout: Duration,
    total: Option<Arc<AtomicU64>>,
) -> Result<()> {
    let mut cfg = cli_common(url, headers, timeout);
    cfg.push_str(&format!(
        "fail\nlocation\nmax-redirs = 10\noutput = {}\n",
        cfg_quote(&path.to_string_lossy())
    ));
    if total.is_some() {
        cfg.push_str("no-buffer\ndump-header = \"-\"\n");
    }
    let out = run_curl(&cfg, total, true)?;
    if !out.status.success() {
        bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}

// ----------------------------------------------------------- local http:// --

/// Cap on plaintext local responses (language-server JSON is a few KiB).
const MAX_LOCAL_RESPONSE: usize = 8 * 1024 * 1024;

fn local(
    method: &str,
    url: &str,
    headers: &[(&str, &str)],
    body: Option<&str>,
    timeout: Duration,
) -> Result<Response> {
    use std::net::ToSocketAddrs;
    let rest = url.strip_prefix("http://").context("not an http:// URL")?;
    let (host, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    if host.is_empty()
        || host.chars().any(|c| c.is_control() || c == ' ')
        || path.chars().any(|c| c.is_control() || c == ' ')
    {
        bail!("invalid local URL");
    }
    // One overall deadline for connect + write + read: a server trickling
    // one byte at a time must not reset the clock forever.
    let budget = timeout.max(Duration::from_millis(1));
    let deadline = std::time::Instant::now() + budget;
    let remaining = |deadline: std::time::Instant| -> Result<Duration> {
        deadline
            .checked_duration_since(std::time::Instant::now())
            .filter(|d| !d.is_zero())
            .ok_or_else(|| anyhow::anyhow!("timed out contacting {host}"))
    };
    let mut addrs = host
        .to_socket_addrs()
        .with_context(|| format!("resolving {host}"))?;
    let addr = addrs
        .next()
        .ok_or_else(|| anyhow::anyhow!("no address for {host}"))?;
    let connect_timeout = remaining(deadline)?.min(Duration::from_secs(15));
    let mut s = TcpStream::connect_timeout(&addr, connect_timeout)
        .with_context(|| format!("connecting to {host}"))?;
    let body = body.unwrap_or("");
    let mut req = format!("{method} {path} HTTP/1.0\r\nHost: {host}\r\nConnection: close\r\n");
    if !body.is_empty() || method == "POST" {
        req.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    req.push_str(body);
    s.set_write_timeout(Some(remaining(deadline)?))?;
    s.write_all(req.as_bytes())?;

    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        if is_complete(&buf) {
            break; // do not wait for a server that keeps the socket open
        }
        let timeout = match remaining(deadline) {
            Ok(timeout) => timeout,
            Err(error) => {
                if is_complete(&buf) {
                    break;
                }
                return Err(error);
            }
        };
        s.set_read_timeout(Some(timeout))?;
        match s.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if buf.len() > MAX_LOCAL_RESPONSE {
                    bail!("local response from {host} exceeds {MAX_LOCAL_RESPONSE} bytes");
                }
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                if is_complete(&buf) {
                    break;
                }
                bail!("timed out waiting for {host}");
            }
            Err(e) => return Err(e.into()),
        }
    }
    parse(&buf, true)
}

fn split_head(buf: &[u8]) -> Option<(&str, &[u8])> {
    let i = buf.windows(4).position(|w| w == b"\r\n\r\n")?;
    Some((std::str::from_utf8(&buf[..i]).ok()?, &buf[i + 4..]))
}

fn header<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    head.lines()
        .filter_map(|l| l.split_once(':'))
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.trim())
}

fn is_complete(buf: &[u8]) -> bool {
    let Some((head, body)) = split_head(buf) else {
        return false;
    };
    if header(head, "transfer-encoding").is_some_and(|v| v.eq_ignore_ascii_case("chunked")) {
        return body.ends_with(b"0\r\n\r\n");
    }
    header(head, "content-length")
        .and_then(|v| v.parse::<usize>().ok())
        .is_some_and(|n| body.len() >= n)
}

fn dechunk(mut b: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some(i) = b.windows(2).position(|w| w == b"\r\n") {
        let size = std::str::from_utf8(&b[..i])
            .ok()
            .and_then(|s| usize::from_str_radix(s.split(';').next()?.trim(), 16).ok())
            .unwrap_or(0);
        b = &b[i + 2..];
        if size == 0 {
            break;
        }
        if b.len() < size {
            out.extend_from_slice(b);
            break;
        }
        out.extend_from_slice(&b[..size]);
        b = b.get(size + 2..).unwrap_or(&[]);
    }
    out
}

/// Parse a raw response. `curl -i` can emit several header blocks (redirects,
/// `100 Continue`); the last one wins.
fn parse(raw: &[u8], dechunk_body: bool) -> Result<Response> {
    let mut rest = raw;
    loop {
        let (head, tail) = split_head(rest).context("malformed HTTP response")?;
        if tail.starts_with(b"HTTP/") {
            rest = tail;
            continue;
        }
        let status = head
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|s| s.parse().ok())
            .context("malformed HTTP status line")?;
        let body = if dechunk_body
            && header(head, "transfer-encoding").is_some_and(|v| v.eq_ignore_ascii_case("chunked"))
        {
            dechunk(tail)
        } else {
            tail.to_vec()
        };
        return Ok(Response {
            status,
            body: String::from_utf8_lossy(&body).into_owned(),
            location: header(head, "location").map(str::to_string),
            retry_after: header(head, "retry-after").and_then(|v| v.parse().ok()),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_discards_redirect_lengths() {
        let total = AtomicU64::new(0);
        observe_header(b"Content-Length: 123", &total);
        assert_eq!(total.load(Ordering::Relaxed), 123);
        observe_header(b"HTTP/2 200", &total);
        assert_eq!(total.load(Ordering::Relaxed), 0);
        observe_header(b"content-length: 54321\r\n", &total);
        assert_eq!(total.load(Ordering::Relaxed), 54321);
    }
    use std::net::TcpListener;
    use std::time::Instant;

    fn serve_once(reply: &'static [u8], hold: Duration) -> u16 {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let mut req_buf = Vec::new();
            let mut b = [0u8; 4096];
            while !is_complete(&req_buf) {
                let n = s.read(&mut b).unwrap();
                if n == 0 {
                    break;
                }
                req_buf.extend_from_slice(&b[..n]);
            }
            let req = String::from_utf8_lossy(&req_buf);
            assert!(req.starts_with("POST /x HTTP/1.0"), "{req}");
            assert!(req.contains("Connection: close"));
            assert!(req.contains("x-csrf: abc"));
            assert!(req.ends_with("{\"a\":1}"));
            s.write_all(reply).unwrap();
            std::thread::sleep(hold); // keep the socket open like a keep-alive server
        });
        port
    }

    #[test]
    fn local_content_length_does_not_wait_for_close() {
        let port = serve_once(
            b"HTTP/1.1 200 OK\r\nContent-Length: 11\r\n\r\n{\"ok\":true}",
            Duration::from_secs(5),
        );
        let t = Instant::now();
        let r = request(
            "POST",
            &format!("http://127.0.0.1:{port}/x"),
            &[("x-csrf", "abc")],
            Some("{\"a\":1}"),
            Duration::from_secs(3),
        )
        .unwrap();
        assert_eq!((r.status, r.body.as_str()), (200, "{\"ok\":true}"));
        assert!(t.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn local_chunked() {
        let port = serve_once(
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\nabcd\r\n3\r\nefg\r\n0\r\n\r\n",
            Duration::from_secs(5),
        );
        let r = request(
            "POST",
            &format!("http://127.0.0.1:{port}/x"),
            &[("x-csrf", "abc")],
            Some("{\"a\":1}"),
            Duration::from_secs(3),
        )
        .unwrap();
        assert_eq!(r.body, "abcdefg");
    }

    #[test]
    fn local_eof_delimited_and_error_status() {
        let port = serve_once(b"HTTP/1.0 500 Oops\r\n\r\nboom", Duration::from_millis(0));
        let r = request(
            "POST",
            &format!("http://127.0.0.1:{port}/x"),
            &[("x-csrf", "abc")],
            Some("{\"a\":1}"),
            Duration::from_secs(3),
        )
        .unwrap();
        assert_eq!((r.status, r.body.as_str()), (500, "boom"));
    }

    #[test]
    fn parse_last_block_and_location() {
        let r = parse(
            b"HTTP/1.1 100 Continue\r\n\r\nHTTP/2 302\r\nLocation: https://x/y/tag/v1\r\n\r\n",
            false,
        )
        .unwrap();
        assert_eq!(r.status, 302);
        assert_eq!(r.location.as_deref(), Some("https://x/y/tag/v1"));
    }

    #[test]
    fn config_quoting_keeps_secrets_intact() {
        assert_eq!(cfg_quote("Bearer a\"b\\c\n"), "\"Bearer a\\\"b\\\\c\\n\"");
    }

    // ---- network tests: run with `cargo test -- --ignored` -----------------

    /// Mixing libcurl.so.4 and libcurl-gnutls.so.4 in one process is unsupported by
    /// libcurl itself, so run once per soname:
    /// `AG_TEST_SONAME=libcurl-gnutls.so.4 cargo test -- --ignored net_libcurl`
    #[test]
    #[ignore]
    #[cfg(unix)]
    fn net_libcurl_soname() {
        let ua = [("User-Agent", "ag-test")];
        let name = std::env::var("AG_TEST_SONAME").unwrap_or("libcurl.so.4".into());
        let name = std::ffi::CString::new(name).unwrap();
        let l = libcurl::load_from(&name).expect("soname not loadable");
        let mut sink = libcurl::Sink::Mem(Vec::new());
        let (st, _, _) = libcurl::perform(
            &l,
            "GET",
            "https://github.com/robots.txt",
            &ua,
            None,
            Duration::from_secs(20),
            true,
            false,
            &mut sink,
        )
        .unwrap();
        assert_eq!(st, 200);
        let mut sink = libcurl::Sink::Mem(Vec::new());
        let (st, loc, _) = libcurl::perform(
            &l,
            "HEAD",
            "https://github.com/rohityadav-sas/agswitch/releases/latest",
            &ua,
            None,
            Duration::from_secs(20),
            false,
            false,
            &mut sink,
        )
        .unwrap();
        assert_eq!(st, 302);
        assert!(loc.unwrap().contains("/releases/tag/v"));
        eprintln!("{name:?}: ok");
    }

    #[test]
    #[ignore]
    fn net_curl_cli() {
        let ua = [("User-Agent", "ag-test")];
        let r = cli_request(
            "GET",
            "https://github.com/robots.txt",
            &ua,
            None,
            Duration::from_secs(20),
            true,
        )
        .unwrap();
        assert_eq!(r.status, 200);
        let r = cli_request(
            "HEAD",
            "https://github.com/rohityadav-sas/agswitch/releases/latest",
            &ua,
            None,
            Duration::from_secs(20),
            true,
        )
        .unwrap();
        assert!(r.status == 302 && r.location.unwrap().contains("/releases/tag/v"));
        let dir = std::env::temp_dir().join(format!("ag-cli-dl-{}", std::process::id()));
        cli_download(
            "https://github.com/robots.txt",
            &dir,
            &ua,
            Duration::from_secs(30),
            None,
        )
        .unwrap();
        assert!(std::fs::metadata(&dir).unwrap().len() > 100);
        let _ = std::fs::remove_file(&dir);
        assert!(
            cli_download(
                "https://github.com/rohityadav-sas/agswitch/nope-404",
                &dir,
                &ua,
                Duration::from_secs(30),
                None
            )
            .is_err()
        );
        let _ = std::fs::remove_file(&dir);
    }

    #[test]
    #[ignore]
    fn net_post_body_and_download() {
        let ua = [("User-Agent", "ag-test")];
        // POST with a body: GitHub answers a POST to a static page with 404/405,
        // which is enough to prove the body/headers path performs cleanly.
        let r = request(
            "POST",
            "https://github.com/robots.txt",
            &ua,
            Some("a=1"),
            Duration::from_secs(20),
        )
        .unwrap();
        assert!(r.status >= 400, "{}", r.status);
        let dir = std::env::temp_dir().join(format!("ag-dl-{}", std::process::id()));
        download(
            "https://github.com/robots.txt",
            &dir,
            &ua,
            Duration::from_secs(30),
        )
        .unwrap();
        assert!(std::fs::metadata(&dir).unwrap().len() > 100);
        let _ = std::fs::remove_file(&dir);
        // FAILONERROR must turn a 404 into an error and not write a file as success.
        assert!(
            download(
                "https://github.com/rohityadav-sas/agswitch/nope-404",
                &dir,
                &ua,
                Duration::from_secs(30)
            )
            .is_err()
        );
        let _ = std::fs::remove_file(&dir);
    }

    #[test]
    #[ignore]
    fn bench_parallel_28_accounts_x2_calls() {
        let ua = [("User-Agent", "ag-bench")];
        let run = |label: &str, f: &(dyn Fn() + Sync)| {
            let t = Instant::now();
            std::thread::scope(|s| {
                for _ in 0..28 {
                    s.spawn(|| {
                        f();
                        f();
                    });
                }
            });
            eprintln!("{label}: {} ms", t.elapsed().as_millis());
        };
        let lib_call = || {
            let r = request(
                "GET",
                "https://github.com/robots.txt",
                &ua,
                None,
                Duration::from_secs(30),
            )
            .unwrap();
            assert_eq!(r.status, 200);
        };
        let cli_call = || {
            let r = cli_request(
                "GET",
                "https://github.com/robots.txt",
                &ua,
                None,
                Duration::from_secs(30),
                true,
            )
            .unwrap();
            assert_eq!(r.status, 200);
        };
        lib_call(); // warm DNS / first handle
        run("libcurl  (56 requests, handle pool)", &lib_call);
        run("curl CLI (56 requests, one process each)", &cli_call);
    }
}
