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
use std::time::Duration;

pub struct Response {
    pub status: u16,
    pub body: String,
    pub location: Option<String>,
}

pub fn request(
    method: &str,
    url: &str,
    headers: &[(&str, &str)],
    body: Option<&str>,
    timeout_s: u64,
) -> Result<Response> {
    if url.starts_with("http://") {
        return local(method, url, headers, body, timeout_s);
    }
    #[cfg(unix)]
    if let Some(lib) = libcurl::lib() {
        let head = method == "HEAD";
        let mut sink = libcurl::Sink::Mem(Vec::new());
        let (status, location) = libcurl::perform(
            lib, url, headers, body, timeout_s, head, !head, false, &mut sink,
        )?;
        let libcurl::Sink::Mem(bytes) = sink else {
            unreachable!()
        };
        return Ok(Response {
            status,
            body: String::from_utf8_lossy(&bytes).into_owned(),
            location,
        });
    }
    cli_request(method, url, headers, body, timeout_s)
}

pub fn download(
    url: &str,
    path: &std::path::Path,
    headers: &[(&str, &str)],
    timeout_s: u64,
) -> Result<()> {
    #[cfg(unix)]
    if let Some(lib) = libcurl::lib() {
        let file =
            std::fs::File::create(path).with_context(|| format!("creating {}", path.display()))?;
        let mut sink = libcurl::Sink::File(file);
        libcurl::perform(
            lib, url, headers, None, timeout_s, false, true, true, &mut sink,
        )?;
        if let libcurl::Sink::File(f) = &mut sink {
            f.flush()?;
        }
        return Ok(());
    }
    cli_download(url, path, headers, timeout_s)
}

// ---------------------------------------------------------------- libcurl --

#[cfg(unix)]
mod libcurl {
    use anyhow::{Context, Result, bail};
    use std::ffi::{CStr, CString, c_char, c_int, c_long, c_void};
    use std::io::Write;
    use std::sync::{Mutex, OnceLock};

    type Setopt = unsafe extern "C" fn(*mut c_void, c_int, ...) -> c_int;
    type Getinfo = unsafe extern "C" fn(*mut c_void, c_int, ...) -> c_int;
    type GlobalInitFn = unsafe extern "C" fn(c_long) -> c_int;
    type InitFn = unsafe extern "C" fn() -> *mut c_void;
    type HandleFn = unsafe extern "C" fn(*mut c_void);
    type PerformFn = unsafe extern "C" fn(*mut c_void) -> c_int;
    type SlistAppendFn = unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void;
    type StrerrorFn = unsafe extern "C" fn(c_int) -> *const c_char;

    pub struct Lib {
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
    const OPT_TIMEOUT: c_int = 13;
    const OPT_NOBODY: c_int = 44;
    const OPT_FAILONERROR: c_int = 45;
    const OPT_FOLLOWLOCATION: c_int = 52;
    const OPT_POSTFIELDSIZE: c_int = 60;
    const OPT_MAXREDIRS: c_int = 68;
    const OPT_CONNECTTIMEOUT: c_int = 78;
    const OPT_NOSIGNAL: c_int = 99;
    const INFO_RESPONSE_CODE: c_int = 0x20_0002;
    const INFO_REDIRECT_URL: c_int = 0x10_001F;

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
        let h = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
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
        File(std::fs::File),
    }

    extern "C" fn write_cb(
        ptr: *const c_char,
        size: usize,
        nmemb: usize,
        user: *mut c_void,
    ) -> usize {
        let n = size * nmemb;
        let data = unsafe { std::slice::from_raw_parts(ptr.cast::<u8>(), n) };
        match unsafe { &mut *user.cast::<Sink>() } {
            Sink::Mem(v) => {
                v.extend_from_slice(data);
                n
            }
            Sink::File(f) => {
                if f.write_all(data).is_ok() {
                    n
                } else {
                    0
                }
            }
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
        url: &str,
        headers: &[(&str, &str)],
        body: Option<&str>,
        timeout_s: u64,
        nobody: bool,
        follow: bool,
        fail_on_error: bool,
        sink: &mut Sink,
    ) -> Result<(u16, Option<String>)> {
        let c_url = CString::new(url).context("invalid URL")?;
        let c_headers = headers
            .iter()
            .map(|(k, v)| CString::new(format!("{k}: {v}")))
            .collect::<Result<Vec<_>, _>>()
            .context("invalid header")?;
        let timeout = timeout_s.max(1) as c_long;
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
                list = (lib.slist_append)(list, c.as_ptr());
            }
            let mut rc = 0;
            rc |= (lib.setopt)(h, OPT_NOSIGNAL, 1 as c_long);
            rc |= (lib.setopt)(h, OPT_URL, c_url.as_ptr());
            rc |= (lib.setopt)(h, OPT_TIMEOUT, timeout);
            rc |= (lib.setopt)(h, OPT_CONNECTTIMEOUT, timeout.min(15));
            rc |= (lib.setopt)(h, OPT_HTTPHEADER, list);
            rc |= (lib.setopt)(h, OPT_WRITEFUNCTION, write_cb as *const c_void);
            rc |= (lib.setopt)(h, OPT_WRITEDATA, sink as *mut Sink as *mut c_void);
            if nobody {
                rc |= (lib.setopt)(h, OPT_NOBODY, 1 as c_long);
            }
            if follow {
                rc |= (lib.setopt)(h, OPT_FOLLOWLOCATION, 1 as c_long);
                rc |= (lib.setopt)(h, OPT_MAXREDIRS, 10 as c_long);
            }
            if fail_on_error {
                rc |= (lib.setopt)(h, OPT_FAILONERROR, 1 as c_long);
            }
            if let Some(b) = body {
                rc |= (lib.setopt)(h, OPT_POSTFIELDSIZE, b.len() as c_long);
                rc |= (lib.setopt)(h, OPT_POSTFIELDS, b.as_ptr().cast::<c_void>());
            }
            let perform_rc = if rc == 0 { (lib.perform)(h) } else { -1 };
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
            (lib.getinfo)(h, INFO_RESPONSE_CODE, &mut code as *mut c_long);
            let mut redirect: *const c_char = std::ptr::null();
            (lib.getinfo)(h, INFO_REDIRECT_URL, &mut redirect as *mut *const c_char);
            let location = (!redirect.is_null())
                .then(|| CStr::from_ptr(redirect).to_string_lossy().into_owned());
            (lib.reset)(h); // drops options, keeps the live connection
            (lib.slist_free_all)(list);
            match pool().lock() {
                Ok(mut p) if p.len() < 64 => p.push(Handle(h)),
                _ => (lib.cleanup)(h),
            }
            Ok((code as u16, location))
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

fn run_curl(cfg: &str) -> Result<std::process::Output> {
    #[cfg(unix)]
    let mut cmd = Command::new("curl");
    #[cfg(windows)]
    let mut cmd = {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut c = Command::new("curl.exe");
        c.creation_flags(CREATE_NO_WINDOW);
        c
    };
    #[cfg(unix)]
    let missing_msg = "HTTPS needs libcurl (libcurl.so.4 or libcurl-gnutls.so.4) or the `curl`         command, and neither is available";
    #[cfg(windows)]
    let missing_msg = "HTTPS needs curl.exe (built into Windows 10 1803+ / Windows 11), which was         not found in PATH";
    let mut child = cmd
        .args(["-K", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context(missing_msg)?;
    child
        .stdin
        .take()
        .context("curl stdin")?
        .write_all(cfg.as_bytes())?;
    Ok(child.wait_with_output()?)
}

fn cli_common(url: &str, headers: &[(&str, &str)], timeout_s: u64) -> String {
    let t = timeout_s.max(1);
    let mut cfg = format!(
        "url = {}\nsilent\nshow-error\nmax-time = {t}\nconnect-timeout = {}\n",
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
    timeout_s: u64,
) -> Result<Response> {
    let mut cfg = cli_common(url, headers, timeout_s);
    cfg.push_str("include\n");
    if method == "HEAD" {
        cfg.push_str("head\n");
    } else {
        cfg.push_str("location\nmax-redirs = 10\n");
        if let Some(b) = body {
            cfg.push_str(&format!("data-raw = {}\n", cfg_quote(b)));
        }
    }
    let out = run_curl(&cfg)?;
    if !out.status.success() && out.stdout.is_empty() {
        bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    parse(&out.stdout, false)
}

fn cli_download(
    url: &str,
    path: &std::path::Path,
    headers: &[(&str, &str)],
    timeout_s: u64,
) -> Result<()> {
    let mut cfg = cli_common(url, headers, timeout_s);
    cfg.push_str(&format!(
        "fail\nlocation\nmax-redirs = 10\noutput = {}\n",
        cfg_quote(&path.to_string_lossy())
    ));
    let out = run_curl(&cfg)?;
    if !out.status.success() {
        bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}

// ----------------------------------------------------------- local http:// --

fn local(
    method: &str,
    url: &str,
    headers: &[(&str, &str)],
    body: Option<&str>,
    timeout_s: u64,
) -> Result<Response> {
    let rest = url.strip_prefix("http://").context("not an http:// URL")?;
    let (host, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let mut s = TcpStream::connect(host).with_context(|| format!("connecting to {host}"))?;
    let t = Some(Duration::from_secs(timeout_s.max(1)));
    s.set_read_timeout(t)?;
    s.set_write_timeout(t)?;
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
    s.write_all(req.as_bytes())?;

    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        match s.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if is_complete(&buf) {
                    break; // do not wait for a server that keeps the socket open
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
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
            3,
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
            3,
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
            3,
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
    #[cfg(unix)]
    #[test]
    #[ignore]
    fn net_libcurl_soname() {
        let ua = [("User-Agent", "ag-test")];
        let name = std::env::var("AG_TEST_SONAME").unwrap_or("libcurl.so.4".into());
        let name = std::ffi::CString::new(name).unwrap();
        let l = libcurl::load_from(&name).expect("soname not loadable");
        let mut sink = libcurl::Sink::Mem(Vec::new());
        let (st, _) = libcurl::perform(
            &l,
            "https://github.com/robots.txt",
            &ua,
            None,
            20,
            false,
            true,
            false,
            &mut sink,
        )
        .unwrap();
        assert_eq!(st, 200);
        let mut sink = libcurl::Sink::Mem(Vec::new());
        let (st, loc) = libcurl::perform(
            &l,
            "https://github.com/rohityadav-sas/agswitch/releases/latest",
            &ua,
            None,
            20,
            true,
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
        let r = cli_request("GET", "https://github.com/robots.txt", &ua, None, 20).unwrap();
        assert_eq!(r.status, 200);
        let r = cli_request(
            "HEAD",
            "https://github.com/rohityadav-sas/agswitch/releases/latest",
            &ua,
            None,
            20,
        )
        .unwrap();
        assert!(r.status == 302 && r.location.unwrap().contains("/releases/tag/v"));
        let dir = std::env::temp_dir().join(format!("ag-cli-dl-{}", std::process::id()));
        cli_download("https://github.com/robots.txt", &dir, &ua, 30).unwrap();
        assert!(std::fs::metadata(&dir).unwrap().len() > 100);
        let _ = std::fs::remove_file(&dir);
        assert!(
            cli_download(
                "https://github.com/rohityadav-sas/agswitch/nope-404",
                &dir,
                &ua,
                30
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
            20,
        )
        .unwrap();
        assert!(r.status >= 400, "{}", r.status);
        let dir = std::env::temp_dir().join(format!("ag-dl-{}", std::process::id()));
        download("https://github.com/robots.txt", &dir, &ua, 30).unwrap();
        assert!(std::fs::metadata(&dir).unwrap().len() > 100);
        let _ = std::fs::remove_file(&dir);
        // FAILONERROR must turn a 404 into an error and not write a file as success.
        assert!(
            download(
                "https://github.com/rohityadav-sas/agswitch/nope-404",
                &dir,
                &ua,
                30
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
            let r = request("GET", "https://github.com/robots.txt", &ua, None, 30).unwrap();
            assert_eq!(r.status, 200);
        };
        let cli_call = || {
            let r = cli_request("GET", "https://github.com/robots.txt", &ua, None, 30).unwrap();
            assert_eq!(r.status, 200);
        };
        lib_call(); // warm DNS / first handle
        run("libcurl  (56 requests, handle pool)", &lib_call);
        run("curl CLI (56 requests, one process each)", &cli_call);
    }
}
