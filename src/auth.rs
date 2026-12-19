use anyhow::{Context, Result, bail};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
#[cfg(unix)]
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use crate::model::{Credential, SavedAccount};
use crate::ui;
use crate::util::{self, Styled};

const CLIENT_ID_SUFFIX: &str = ".apps.googleusercontent.com";
const CLIENT_SECRET_PREFIX: &str = "GOCSPX-";
const CONSUMER_CLIENT_PROJECT: &str = "1071006060591-";
static CLIENT_ID_CACHE: OnceLock<Option<String>> = OnceLock::new();
static CLIENT_SECRET_CACHE: OnceLock<Option<String>> = OnceLock::new();
const UA: &str = concat!("agswitch/", env!("CARGO_PKG_VERSION"));
const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const USERINFO_URL: &str = "https://www.googleapis.com/oauth2/v2/userinfo";
const CALLBACK_PATH: &str = "/auth/callback";

pub const SCOPES: &[&str] = &[
    "https://www.googleapis.com/auth/cloud-platform",
    "https://www.googleapis.com/auth/userinfo.email",
    "https://www.googleapis.com/auth/userinfo.profile",
    "https://www.googleapis.com/auth/cclog",
    "https://www.googleapis.com/auth/experimentsandconfigs",
    "https://www.googleapis.com/auth/aicode",
];

/// Antigravity ships its consumer OAuth client inside the language server
/// binary. Read it from the installed app instead of hardcoding credentials in
/// this repository.
pub fn detected_client_id() -> Option<String> {
    CLIENT_ID_CACHE
        .get_or_init(|| {
            detect_tokens(CLIENT_ID_SUFFIX, true)
                .into_iter()
                .find(|client| client.starts_with(CONSUMER_CLIENT_PROJECT))
        })
        .clone()
}

pub fn detected_client_secret() -> Option<String> {
    CLIENT_SECRET_CACHE
        .get_or_init(|| {
            let secrets = detect_tokens(CLIENT_SECRET_PREFIX, false);
            // The language server contains secrets for several environments.
            // The consumer/production secret is the second entry in the
            // Antigravity 2.x binary; keep the first as a fallback for builds
            // that only ship one.
            secrets.get(1).cloned().or_else(|| secrets.first().cloned())
        })
        .clone()
}

fn detect_tokens(needle: &str, is_client_id: bool) -> Vec<String> {
    let mut out = Vec::new();
    for path in ls_binary_candidates() {
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        for token in scan_binary(&bytes, needle, is_client_id) {
            if !out.contains(&token) {
                out.push(token);
            }
        }
        if !out.is_empty() {
            break;
        }
    }
    out
}

fn ls_binary_candidates() -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut push = |path: PathBuf| {
        if !out.contains(&path) {
            out.push(path);
        }
    };
    if let Some(path) = std::env::var_os("AGSWITCH_LS_BINARY") {
        push(PathBuf::from(path));
    }
    push(PathBuf::from(
        "/opt/antigravity-app/resources/bin/language_server",
    ));
    if let Some(path) = util::find_ls_binary() {
        push(path);
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        let local = PathBuf::from(local);
        push(
            local
                .join("Programs")
                .join("Antigravity")
                .join("resources")
                .join("bin")
                .join("language_server.exe"),
        );
    }
    if let Some(program_files) = std::env::var_os("PROGRAMFILES") {
        push(
            PathBuf::from(program_files)
                .join("Antigravity")
                .join("resources")
                .join("bin")
                .join("language_server.exe"),
        );
    }
    out
}

fn scan_binary(bytes: &[u8], needle: &str, is_client_id: bool) -> Vec<String> {
    let needle = needle.as_bytes();
    let mut out = Vec::new();
    let mut offset = 0;
    while offset + needle.len() <= bytes.len() {
        let Some(relative) = bytes[offset..]
            .windows(needle.len())
            .position(|window| window == needle)
        else {
            break;
        };
        let start = offset + relative;
        let end = start + needle.len();
        offset = end;

        if is_client_id {
            // A client id is <digits>-<random>.apps.googleusercontent.com.
            // Walk back to the nearest hyphen, then to the start of the digits.
            // This avoids swallowing the strings that precede it in the binary.
            let mut cursor = start;
            loop {
                if cursor == 0 {
                    break;
                }
                let mut hyphen = cursor;
                while hyphen > 0 && bytes[hyphen - 1] != b'-' {
                    hyphen -= 1;
                }
                if hyphen == 0 {
                    break;
                }
                let digit_end = hyphen - 1;
                let mut from = digit_end;
                while from > 0 && bytes[from - 1].is_ascii_digit() {
                    from -= 1;
                }
                if digit_end - from >= 6 && end - from <= 200 {
                    out.push(String::from_utf8_lossy(&bytes[from..end]).to_string());
                    break;
                }
                cursor = hyphen - 1;
            }
        } else {
            // GOCSPX- is followed by exactly 28 characters.
            let to = end + 28;
            if to <= bytes.len()
                && bytes[end..to]
                    .iter()
                    .all(|byte| byte.is_ascii_alphanumeric() || *byte == b'-' || *byte == b'_')
            {
                out.push(String::from_utf8_lossy(&bytes[start..to]).to_string());
            }
        }
    }
    out
}

#[derive(Debug, Clone)]
pub struct TokenData {
    pub access_token: String,
    pub expires_in: i64,
    pub refresh_token: Option<String>,
    pub id_token: Option<String>,
}

#[derive(Debug, Clone)]
pub enum RefreshOutcome {
    Refreshed(TokenData),
    StillValid,
    ReauthRequired(String),
    Error(String),
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    #[serde(default)]
    expires_in: Option<i64>,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    id_token: Option<String>,
}

#[derive(Deserialize)]
struct UserInfo {
    email: String,
    #[serde(default)]
    name: Option<String>,
}

fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char);
            }
            _ => {
                const HEX: &[u8; 16] = b"0123456789ABCDEF";
                out.push('%');
                out.push(HEX[(byte >> 4) as usize] as char);
                out.push(HEX[(byte & 0x0f) as usize] as char);
            }
        }
    }
    out
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
        } else if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn encode_form(pairs: &[(&str, &str)]) -> String {
    let mut out = String::new();
    for (i, (k, v)) in pairs.iter().enumerate() {
        if i > 0 {
            out.push('&');
        }
        out.push_str(&percent_encode(k));
        out.push('=');
        out.push_str(&percent_encode(v));
    }
    out
}

#[cfg(unix)]
fn open_browser(url: &str) -> bool {
    Command::new("xdg-open")
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .is_ok()
}

#[cfg(windows)]
fn open_browser(url: &str) -> bool {
    #[link(name = "shell32")]
    unsafe extern "system" {
        fn ShellExecuteW(
            hwnd: *mut std::ffi::c_void,
            operation: *const u16,
            file: *const u16,
            parameters: *const u16,
            directory: *const u16,
            show_cmd: i32,
        ) -> isize;
    }
    let op: Vec<u16> = "open\0".encode_utf16().collect();
    let target: Vec<u16> = url.encode_utf16().chain(std::iter::once(0)).collect();
    let rc = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            op.as_ptr(),
            target.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            1, // SW_SHOWNORMAL
        )
    };
    rc > 32
}

pub fn refresh_token(config: &crate::model::Config, refresh_token: &str) -> RefreshOutcome {
    let id = config.oauth_client_id();
    let secret = config.oauth_client_secret();
    if id.is_empty() || secret.is_empty() {
        return RefreshOutcome::Error(
            "could not detect Antigravity's OAuth client. Set client_id and client_secret \
             in the agswitch config, or set AGSWITCH_CLIENT_ID and AGSWITCH_CLIENT_SECRET."
                .into(),
        );
    }
    let body = encode_form(&[
        ("client_id", id.as_str()),
        ("client_secret", secret.as_str()),
        ("refresh_token", refresh_token),
        ("grant_type", "refresh_token"),
    ]);
    let (status, text) = match crate::http::request(
        "POST",
        TOKEN_URL,
        &[
            ("Content-Type", "application/x-www-form-urlencoded"),
            ("User-Agent", UA),
        ],
        Some(body.as_str()),
        30,
    ) {
        Ok(r) => (r.status, r.body),
        Err(e) => return RefreshOutcome::Error(format!("token refresh failed: {e}")),
    };
    if !(200..300).contains(&status) {
        let (reauth, msg) = parse_error(&text);
        return if reauth {
            RefreshOutcome::ReauthRequired(msg)
        } else {
            RefreshOutcome::Error(msg)
        };
    }
    match serde_json::from_str::<TokenResponse>(&text) {
        Ok(t) => RefreshOutcome::Refreshed(TokenData {
            access_token: t.access_token,
            expires_in: t.expires_in.unwrap_or(3599),
            refresh_token: t.refresh_token,
            id_token: t.id_token,
        }),
        Err(e) => RefreshOutcome::Error(format!("parsing token response: {e}")),
    }
}

fn parse_error(text: &str) -> (bool, String) {
    let value: Value = serde_json::from_str(text).unwrap_or(Value::Null);
    let err = value
        .get("error")
        .and_then(Value::as_str)
        .unwrap_or("token_error");
    let desc = value
        .get("error_description")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(text);
    (
        err == "invalid_grant",
        format!("{err}: {}", util::truncate_display(desc, 240)),
    )
}

pub fn ensure_fresh(credential: &mut Credential, config: &crate::model::Config) -> RefreshOutcome {
    if credential.access_token().is_some() && !credential.is_expiring(Duration::from_secs(120)) {
        return RefreshOutcome::StillValid;
    }
    let Some(refresh) = credential.refresh_token().map(str::to_string) else {
        return RefreshOutcome::ReauthRequired("no refresh token saved".into());
    };
    match refresh_token(config, &refresh) {
        RefreshOutcome::Refreshed(t) => {
            credential.set_tokens(
                &t.access_token,
                t.expires_in,
                t.refresh_token.as_deref(),
                t.id_token.as_deref(),
            );
            RefreshOutcome::Refreshed(t)
        }
        other => other,
    }
}

pub fn add_account(
    config: &crate::model::Config,
    email_hint: Option<&str>,
    show_ui: bool,
) -> Result<SavedAccount> {
    let client_id = config.oauth_client_id();
    let client_secret = config.oauth_client_secret();
    if client_id.is_empty() || client_secret.is_empty() {
        bail!(
            "could not detect Antigravity's OAuth client. Set client_id and client_secret \
             in ~/.config/agswitch/config.json, or set AGSWITCH_CLIENT_ID and \
             AGSWITCH_CLIENT_SECRET."
        );
    }
    let listener = TcpListener::bind(("127.0.0.1", 0)).context("starting local OAuth callback")?;
    listener.set_nonblocking(true)?;
    let port = listener.local_addr()?.port();
    let redirect_uri = format!("http://127.0.0.1:{port}{CALLBACK_PATH}");
    let verifier = random_urlsafe(48);
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let state = random_urlsafe(24);
    let scopes = SCOPES.join(" ");

    let mut params = vec![
        ("client_id", client_id.as_str()),
        ("redirect_uri", redirect_uri.as_str()),
        ("response_type", "code"),
        ("scope", scopes.as_str()),
        ("access_type", "offline"),
        ("prompt", "select_account consent"),
        ("include_granted_scopes", "true"),
        ("code_challenge", challenge.as_str()),
        ("code_challenge_method", "S256"),
        ("state", state.as_str()),
    ];
    if let Some(email) = email_hint.map(str::trim).filter(|e| !e.is_empty()) {
        params.push(("login_hint", email));
    }
    let url = format!("{AUTH_URL}?{}", encode_form(&params));

    let opened = open_browser(&url);
    if !opened {
        if show_ui {
            ui::status(
                ui::Level::Err,
                "Couldn't open a browser. Sign in with this link:",
            );
            eprintln!("  {url}");
        } else {
            eprintln!("Couldn't open a browser. Sign in with this link:\n{url}");
        }
    }
    let code = wait_for_callback(&listener, &state, Duration::from_secs(300), show_ui, || {
        if show_ui && opened {
            println!("  {} {url}", "link not opening?".dimmed());
        }
    })?;
    let token = exchange_code(config, &code, &verifier, &redirect_uri)?;
    let mut credential = Credential::from_value(json!({
        "token": {},
        "auth_method": "consumer",
        "id_token_email": ""
    }))?;
    let (email_from_token, name_from_token) = credential
        .set_tokens(
            &token.access_token,
            token.expires_in,
            token.refresh_token.as_deref(),
            token.id_token.as_deref(),
        )
        .unwrap_or((None, None));
    let (email, name) = match email_from_token {
        Some(e) => (e, name_from_token),
        None => {
            let info = fetch_userinfo(&token.access_token)?;
            credential.set_email(&info.email);
            (info.email, info.name)
        }
    };
    credential.set_email(&email);

    Ok(SavedAccount {
        email,
        name,
        credential: credential.value,
        added_at: util::now_rfc3339(),
        last_used_at: None,
        order: 0,
    })
}

fn random_urlsafe(len: usize) -> String {
    let mut buf = vec![0u8; len];
    util::fill_random(&mut buf);
    URL_SAFE_NO_PAD.encode(buf)
}

fn wait_for_callback(
    listener: &TcpListener,
    expected_state: &str,
    timeout: Duration,
    show_ui: bool,
    on_slow: impl FnOnce(),
) -> Result<String> {
    let start = Instant::now();
    let mut on_slow = Some(on_slow);
    let mut shown_remaining = None;
    let mut line_visible = false;
    loop {
        let elapsed = start.elapsed();
        if elapsed >= timeout {
            if line_visible {
                ui::clear_progress();
            }
            bail!("sign-in timed out after {} minutes", timeout.as_secs() / 60);
        }
        // Password + 2FA can take well over ten seconds; wait 45 before
        // falling back to dumping the URL, so a normal sign-in is not
        // interrupted by a wall of text.
        if on_slow.is_some() && elapsed > Duration::from_secs(45) {
            if line_visible {
                ui::clear_progress();
                line_visible = false;
            }
            if let Some(callback) = on_slow.take() {
                callback();
            }
            shown_remaining = None;
        }
        let remaining = timeout.saturating_sub(elapsed).as_secs();
        if show_ui && shown_remaining != Some(remaining) {
            ui::progress_line(&format!(
                "◐ Waiting for Google sign-in… {}:{:02}",
                remaining / 60,
                remaining % 60
            ));
            shown_remaining = Some(remaining);
            line_visible = true;
        }
        match listener.accept() {
            Ok((stream, _)) => {
                // accept(2) usually returns a blocking socket on Linux, but be
                // explicit so a platform that inherits non-blocking mode cannot
                // drop the callback.
                let _ = stream.set_nonblocking(false);
                if let Some(result) = handle_callback_connection(stream, expected_state) {
                    if line_visible {
                        ui::clear_progress();
                    }
                    return result;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(60));
            }
            Err(e) => {
                if line_visible {
                    ui::clear_progress();
                }
                return Err(e).context("accepting OAuth callback");
            }
        }
    }
}

fn handle_callback_connection(
    mut stream: TcpStream,
    expected_state: &str,
) -> Option<Result<String>> {
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    let mut buf = [0u8; 8192];
    let n = stream.read(&mut buf).ok()?;
    if n == 0 {
        return None;
    }
    let request = String::from_utf8_lossy(&buf[..n]);
    let first = request.lines().next().unwrap_or("");
    let raw_target = first.split_whitespace().nth(1).unwrap_or("/");
    let (path, query) = match raw_target.split_once('?') {
        Some((p, q)) => (p, q),
        None => (raw_target, ""),
    };
    if path != CALLBACK_PATH {
        let _ = respond(&mut stream, 404, "Not found");
        return None;
    }
    let mut code = None;
    let mut state = None;
    let mut error = None;
    let mut error_desc = None;
    for pair in query.split('&').filter(|s| !s.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let key = percent_decode(k);
        let val = percent_decode(v);
        match key.as_str() {
            "code" => code = Some(val),
            "state" => state = Some(val),
            "error" => error = Some(val),
            "error_description" => error_desc = Some(val),
            _ => {}
        }
    }
    if let Some(err) = error {
        let msg = error_desc.unwrap_or(err);
        let _ = respond(&mut stream, 400, "Sign-in was cancelled or failed.");
        return Some(Err(anyhow::anyhow!("Google sign-in failed: {msg}")));
    }
    if state.as_deref() != Some(expected_state) {
        // A stale tab, favicon request, or another local request must not abort
        // the sign-in that is still waiting for the real callback.
        let _ = respond(&mut stream, 400, "State mismatch. Please retry.");
        return None;
    }
    let Some(code) = code else {
        let _ = respond(&mut stream, 400, "No authorization code received.");
        return None;
    };
    let _ = respond(
        &mut stream,
        200,
        "Signed in to ag. You can close this tab and return to the terminal.",
    );
    Some(Ok(code))
}

fn respond(stream: &mut TcpStream, status: u16, message: &str) -> std::io::Result<()> {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        _ => "Not Found",
    };
    let body = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>ag</title>\
         <style>body{{font-family:system-ui,sans-serif;background:#111;color:#eee;display:flex;\
         align-items:center;justify-content:center;height:100vh;margin:0}}\
         div{{max-width:520px;padding:32px;text-align:center}}h1{{font-size:20px}}\
         p{{color:#aaa;line-height:1.5}}</style></head><body><div><h1>ag</h1>\
         <p>{message}</p></div></body></html>"
    );
    let response = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: text/html; charset=utf-8\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(response.as_bytes())
}

fn exchange_code(
    config: &crate::model::Config,
    code: &str,
    verifier: &str,
    redirect_uri: &str,
) -> Result<TokenData> {
    let id = config.oauth_client_id();
    let secret = config.oauth_client_secret();
    if id.is_empty() || secret.is_empty() {
        bail!("could not detect Antigravity's OAuth client");
    }
    let body = encode_form(&[
        ("client_id", id.as_str()),
        ("client_secret", secret.as_str()),
        ("code", code),
        ("code_verifier", verifier),
        ("redirect_uri", redirect_uri),
        ("grant_type", "authorization_code"),
    ]);
    let r = crate::http::request(
        "POST",
        TOKEN_URL,
        &[
            ("Content-Type", "application/x-www-form-urlencoded"),
            ("User-Agent", UA),
        ],
        Some(body.as_str()),
        30,
    )
    .context("exchanging authorization code")?;
    let (status, text) = (r.status, r.body);
    if !(200..300).contains(&status) {
        let (_, msg) = parse_error(&text);
        bail!("token exchange failed: {msg}");
    }
    let t: TokenResponse = serde_json::from_str(&text).context("parsing token response")?;
    if t.refresh_token.is_none() {
        bail!(
            "Google did not return a refresh token. Remove ag's access at \
             myaccount.google.com/permissions and try again."
        );
    }
    Ok(TokenData {
        access_token: t.access_token,
        expires_in: t.expires_in.unwrap_or(3599),
        refresh_token: t.refresh_token,
        id_token: t.id_token,
    })
}

fn fetch_userinfo(access_token: &str) -> Result<UserInfo> {
    let r = crate::http::request(
        "GET",
        USERINFO_URL,
        &[
            ("Authorization", &format!("Bearer {access_token}")),
            ("User-Agent", UA),
        ],
        None,
        30,
    )
    .context("fetching Google user info")?;
    let (status, text) = (r.status, r.body);
    if !(200..300).contains(&status) {
        bail!(
            "user info request failed: {}",
            util::truncate_display(&text, 240)
        );
    }
    serde_json::from_str(&text).context("parsing user info")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_for_matching_oauth_callback() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let client = std::thread::spawn(move || {
            let mut stream = TcpStream::connect(addr).unwrap();
            stream
                .write_all(
                    b"GET /auth/callback?code=test-code&state=test-state HTTP/1.1\r\n\
                      Host: 127.0.0.1\r\n\r\n",
                )
                .unwrap();
        });
        let code = wait_for_callback(
            &listener,
            "test-state",
            Duration::from_secs(2),
            false,
            || panic!("slow callback should not run"),
        )
        .unwrap();
        assert_eq!(code, "test-code");
        client.join().unwrap();
    }
}
