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
const LEGACY_PROJECT: &str = "1071006060591-";
const UNIFIED_PROJECT: &str = "884354919052-";
#[cfg(unix)]
const CLIENT_PROJECT: &str = LEGACY_PROJECT;
// Antigravity Desktop 2.43 uses Unified Google Login for the Windows credential.
#[cfg(windows)]
const CLIENT_PROJECT: &str = UNIFIED_PROJECT;
static CLIENT_ID_CACHE: OnceLock<Option<String>> = OnceLock::new();
static CLIENT_SECRET_CACHE: OnceLock<Option<String>> = OnceLock::new();
const UA: &str = concat!("agswitch/", env!("CARGO_PKG_VERSION"));
const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const USERINFO_URL: &str = "https://www.googleapis.com/oauth2/v2/userinfo";
const CALLBACK_PATH: &str = "/auth/callback";

// The Windows unified client requires flexible-api for the desktop to
// load the active user. OpenID email identifies the account being saved.
#[cfg(windows)]
pub const SCOPES: &[&str] = &[
    "https://www.googleapis.com/auth/flexible-api",
    "openid",
    "email",
];

#[cfg(unix)]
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
/// this repository. Both tokens are scanned in a single pass over the binary
/// (it can be hundreds of MiB) and cached for the process lifetime.
fn detected_tokens() -> &'static (Vec<String>, Vec<String>) {
    static CACHE: OnceLock<(Vec<String>, Vec<String>)> = OnceLock::new();
    CACHE.get_or_init(|| detect_from(ls_binary_candidates()))
}

fn detect_from(paths: impl IntoIterator<Item = PathBuf>) -> (Vec<String>, Vec<String>) {
    let mut partial = None;
    for path in paths {
        let Ok(bytes) = std::fs::read(path) else {
            continue;
        };
        let ids = scan_binary(&bytes, CLIENT_ID_SUFFIX, true);
        let mut secrets = Vec::new();
        for token in scan_binary(&bytes, CLIENT_SECRET_PREFIX, false) {
            if !secrets.contains(&token) {
                secrets.push(token);
            }
        }
        // A different project's client must not mask the next installation.
        // Keep candidates from a single build together, including their order.
        let matches = ids.iter().any(|id| id.starts_with(CLIENT_PROJECT));
        if matches && !secrets.is_empty() {
            return (ids, secrets);
        }
        // A user may explicitly supply just one half of the configuration.
        if matches || (partial.is_none() && !secrets.is_empty()) {
            partial = Some((ids, secrets));
        }
    }
    partial.unwrap_or_default()
}

pub fn detected_client_id() -> Option<String> {
    CLIENT_ID_CACHE
        .get_or_init(|| {
            detected_tokens()
                .0
                .iter()
                .find(|client| client.starts_with(CLIENT_PROJECT))
                .cloned()
        })
        .clone()
}

pub fn detected_client_secret() -> Option<String> {
    CLIENT_SECRET_CACHE
        .get_or_init(|| detected_client_secrets().into_iter().next())
        .clone()
}

/// All detected client secrets, most-likely-production first.
///
/// The language server contains secrets for several environments. The
/// consumer/production secret is the second entry in the Antigravity 2.x
/// binary; the rest follow as fallbacks in case a future build reorders
/// them (token requests retry the next candidate on `invalid_client`).
pub fn detected_client_secrets() -> Vec<String> {
    let secrets = &detected_tokens().1;
    let mut out: Vec<String> = Vec::new();
    for idx in [1usize, 0] {
        if let Some(secret) = secrets.get(idx)
            && !out.contains(secret)
        {
            out.push(secret.clone());
        }
    }
    for secret in secrets {
        if !out.contains(secret) {
            out.push(secret.clone());
        }
    }
    out
}

// A dashboard can refresh grants for two clients at once. Keep their
// remembered configuration separate, and always honor explicit settings.
static WORKING_SECRETS: std::sync::Mutex<std::collections::BTreeMap<String, String>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

fn token_secret_candidates(config: &crate::model::Config, id: &str) -> Vec<String> {
    if let Some(explicit) = config
        .client_secret
        .clone()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| std::env::var("AGSWITCH_CLIENT_SECRET").ok())
        .filter(|s| !s.trim().is_empty())
    {
        return vec![explicit];
    }
    let mut candidates = detected_client_secrets();
    if let Ok(known) = WORKING_SECRETS.lock()
        && let Some(secret) = known.get(id)
        && let Some(i) = candidates.iter().position(|s| s == secret)
    {
        candidates[..=i].rotate_right(1);
    }
    candidates
}

fn mark_working_secret(id: &str, secret: &str) {
    if let Ok(mut known) = WORKING_SECRETS.lock() {
        known.insert(id.to_owned(), secret.to_owned());
    }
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
    #[cfg(unix)]
    push(PathBuf::from(
        "/opt/antigravity-app/resources/bin/language_server",
    ));
    if let Some(path) = util::find_ls_binary() {
        push(path);
    }
    // IDE-only Windows installs have no Desktop executable. Keep this
    // separate from process discovery: agy must never be stopped as Desktop.
    #[cfg(windows)]
    push(crate::windows::ide_backend_path());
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

#[derive(Clone)]
pub struct TokenData {
    pub access_token: String,
    pub expires_in: i64,
    pub refresh_token: Option<String>,
    pub id_token: Option<String>,
}

impl std::fmt::Debug for TokenData {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never render secret material: token values must not reach logs.
        f.debug_struct("TokenData")
            .field("access_token", &"<redacted>")
            .field("expires_in", &self.expires_in)
            .field("has_refresh_token", &self.refresh_token.is_some())
            .field("has_id_token", &self.id_token.is_some())
            .finish()
    }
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

#[cfg(windows)]
pub use crate::windows::open_browser;
#[cfg(unix)]
pub fn open_browser(url: &str) -> bool {
    Command::new("xdg-open")
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .is_ok()
}

fn missing_client() -> &'static str {
    #[cfg(windows)]
    {
        if !ls_binary_candidates().iter().any(|path| path.is_file()) {
            return "could not detect Antigravity's OAuth client: no backend found. Open Antigravity IDE once to install %USERPROFILE%\\.gemini\\bin\\agy.exe, or install Antigravity Desktop. For a custom location, set AGSWITCH_LS_BINARY to the backend executable.";
        }
        "could not detect Antigravity's OAuth client in the installed backend. Update Antigravity or set AGSWITCH_LS_BINARY to a compatible agy.exe or language_server.exe. You can also set AGSWITCH_CLIENT_ID and AGSWITCH_CLIENT_SECRET."
    }
    #[cfg(unix)]
    {
        "could not detect Antigravity's OAuth client. Set client_id and client_secret in the agswitch config, or set AGSWITCH_CLIENT_ID and AGSWITCH_CLIENT_SECRET."
    }
}

// OAuth grants stay bound to the client used at sign-in across platforms.
// The Windows session store can set unified even for an imported legacy
// grant. Only retry the other installed consumer client on a client error.
fn refresh_clients(cred: &Credential, ids: &[String]) -> Vec<String> {
    let primary = if cred.auth_method() != "consumer" {
        CLIENT_PROJECT
    } else if cred.value.get("unified").and_then(Value::as_bool) == Some(true) {
        UNIFIED_PROJECT
    } else {
        LEGACY_PROJECT
    };
    let other = if primary == UNIFIED_PROJECT {
        LEGACY_PROJECT
    } else {
        UNIFIED_PROJECT
    };
    [primary, other]
        .into_iter()
        .filter(|project| *project == primary || cred.auth_method() == "consumer")
        .filter_map(|project| ids.iter().find(|id| id.starts_with(project)).cloned())
        .collect()
}

pub fn refresh_token(config: &crate::model::Config, cred: &Credential) -> RefreshOutcome {
    let Some(refresh_token) = cred.refresh_token() else {
        return RefreshOutcome::ReauthRequired("no refresh token saved".into());
    };
    let clients = match config.configured_client_id() {
        Some(id) => vec![id],
        None => refresh_clients(cred, &detected_tokens().0),
    };
    refresh_with_clients(config, refresh_token, &clients)
}

fn refresh_with_clients(
    config: &crate::model::Config,
    refresh_token: &str,
    clients: &[String],
) -> RefreshOutcome {
    let mut last_error = missing_client().to_string();
    'client: for id in clients {
        let candidates = token_secret_candidates(config, id);
        for secret in &candidates {
            if crate::util::interrupted() {
                return RefreshOutcome::Error("interrupted by user".into());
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
                Duration::from_secs(30),
            ) {
                Ok(r) => (r.status, r.body),
                Err(e) => return RefreshOutcome::Error(format!("token request failed: {e}")),
            };
            if (200..300).contains(&status) {
                return match serde_json::from_str::<TokenResponse>(&text) {
                    Ok(t)
                        if t.access_token.trim().is_empty()
                            || t.expires_in.is_some_and(|n| n <= 0) =>
                    {
                        RefreshOutcome::Error(
                            "Google returned an empty or expired access token".into(),
                        )
                    }
                    Ok(t) => {
                        mark_working_secret(id, secret);
                        RefreshOutcome::Refreshed(TokenData {
                            access_token: t.access_token,
                            expires_in: t.expires_in.unwrap_or(3599),
                            refresh_token: t.refresh_token,
                            id_token: t.id_token,
                        })
                    }
                    Err(e) => RefreshOutcome::Error(format!("parsing token response: {e}")),
                };
            }
            let (reauth, msg) = parse_error(&text);
            // A wrong guessed secret is not fatal: try the next candidate.
            match error_code(&text).as_str() {
                "invalid_client" => {
                    last_error = msg;
                    continue;
                }
                // Windows marks every installed session unified, even if the
                // original grant was issued to the legacy client.
                "unauthorized_client" => {
                    last_error = msg;
                    continue 'client;
                }
                _ => {}
            }
            return if reauth {
                RefreshOutcome::ReauthRequired(msg)
            } else {
                RefreshOutcome::Error(msg)
            };
        }
    }
    RefreshOutcome::Error(last_error)
}

fn error_code(text: &str) -> String {
    let value: Value = serde_json::from_str(text).unwrap_or(Value::Null);
    value
        .get("error")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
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
    match refresh_token(config, credential) {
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
    add_with_browser(config, email_hint, show_ui, open_browser)
}

fn add_with_browser(
    config: &crate::model::Config,
    email_hint: Option<&str>,
    show_ui: bool,
    open_browser: impl FnOnce(&str) -> bool,
) -> Result<SavedAccount> {
    let client_id = config.oauth_client_id();
    let client_secret = config.oauth_client_secret();
    if client_id.is_empty() || client_secret.is_empty() {
        bail!(missing_client());
    }
    let listener = TcpListener::bind(("127.0.0.1", 0)).context("starting local OAuth callback")?;
    listener.set_nonblocking(true)?;
    let port = listener.local_addr()?.port();
    let redirect_uri = format!("http://127.0.0.1:{port}{CALLBACK_PATH}");
    let verifier = random_urlsafe(48)?;
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let state = random_urlsafe(24)?;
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
            use std::io::Write;
            let _ = writeln!(
                std::io::stdout().lock(),
                "  {} {url}",
                "link not opening?".dimmed()
            );
        }
    })?;
    let token = exchange_code(config, &code, &verifier, &redirect_uri)?;
    let mut credential = Credential::from_value(json!({
        "token": {},
        "auth_method": "consumer",
        "id_token_email": ""
    }))?;
    #[cfg(windows)]
    {
        credential.value["unified"] = true.into();
    }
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

fn random_urlsafe(len: usize) -> Result<String> {
    let mut buf = vec![0u8; len];
    util::fill_random(&mut buf)?;
    Ok(URL_SAFE_NO_PAD.encode(buf))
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
        if util::interrupted() {
            if line_visible {
                ui::clear_progress();
            }
            bail!("sign-in interrupted by user");
        }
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
    // Read until the header block is complete; a single read can return a
    // fragmented request line, which would look like a stray request.
    let mut buf = Vec::with_capacity(4096);
    let mut chunk = [0u8; 2048];
    loop {
        if buf.windows(4).any(|w| w == b"\r\n\r\n") || buf.len() >= 16384 {
            break;
        }
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(_) => break,
        }
    }
    if buf.is_empty() {
        return None;
    }
    let request = String::from_utf8_lossy(&buf);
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
    // State is verified before the error parameter is honored: without this,
    // any local process could abort an in-progress sign-in with a forged
    // `?error=...` request to the loopback listener.
    if state.as_deref() != Some(expected_state) {
        // A stale tab, favicon request, or another local request must not abort
        // the sign-in that is still waiting for the real callback.
        let _ = respond(&mut stream, 400, "State mismatch. Please retry.");
        return None;
    }
    if let Some(err) = error {
        let msg = error_desc.unwrap_or(err);
        let _ = respond(&mut stream, 400, "Sign-in was cancelled or failed.");
        return Some(Err(anyhow::anyhow!("Google sign-in failed: {msg}")));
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
    let candidates = token_secret_candidates(config, &id);
    if id.is_empty() || candidates.is_empty() {
        bail!(missing_client());
    }
    let mut last_error = String::new();
    let mut text = String::new();
    for secret in &candidates {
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
            Duration::from_secs(30),
        )
        .context("exchanging authorization code")?;
        if (200..300).contains(&r.status) {
            mark_working_secret(&id, secret);
            text = r.body;
            break;
        }
        // Wrong guessed secret: try the next candidate.
        if error_code(&r.body) == "invalid_client" {
            let (_, msg) = parse_error(&r.body);
            last_error = msg;
            continue;
        }
        let (_, msg) = parse_error(&r.body);
        bail!("token exchange failed: {msg}");
    }
    if text.is_empty() {
        bail!("token exchange failed: {last_error}");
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

/// Resolve the email an access token belongs to via Google's userinfo
/// endpoint. Used to identity-check legacy credentials that carry no
/// embedded email before they are installed as the active account.
pub fn verify_access_token_email(access_token: &str) -> Result<String> {
    Ok(fetch_userinfo(access_token)?.email)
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
        Duration::from_secs(30),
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
    fn client_mismatch_retries_but_revocation_and_server_errors_stop() {
        use crate::http::fixture::run;
        let config = crate::model::Config {
            client_secret: Some("fixture".into()),
            ..Default::default()
        };
        let clients = ["first".to_string(), "second".to_string()];
        let refresh = || refresh_with_clients(&config, "fixture", &clients);
        let success = (TOKEN_URL, 200, json!({"access_token":"new"}));
        assert!(matches!(
            run(
                [
                    (TOKEN_URL, 401, json!({"error":"unauthorized_client"})),
                    success
                ],
                refresh
            ),
            RefreshOutcome::Refreshed(_)
        ));
        assert!(matches!(
            run(
                [(TOKEN_URL, 400, json!({"error":"invalid_grant"}))],
                refresh
            ),
            RefreshOutcome::ReauthRequired(_)
        ));
        for reply in [
            (TOKEN_URL, 503, json!({"error":"unavailable"})),
            (TOKEN_URL, 200, json!({"access_token":""})),
            (
                TOKEN_URL,
                200,
                json!({"access_token":"expired","expires_in":0}),
            ),
        ] {
            assert!(matches!(run([reply], refresh), RefreshOutcome::Error(_)));
        }
    }

    #[test]
    fn imported_grants_prefer_their_source_client_after_refresh() {
        let legacy = format!("{LEGACY_PROJECT}test{CLIENT_ID_SUFFIX}");
        let unified = format!("{UNIFIED_PROJECT}test{CLIENT_ID_SUFFIX}");
        let ids = vec![unified.clone(), legacy.clone(), "unrelated".into()];
        let mut cred =
            Credential::from_value(json!({"token":{}, "auth_method":"consumer"})).unwrap();
        cred.set_tokens("updated", 3600, None, None);
        assert_eq!(
            refresh_clients(&cred, &ids),
            [legacy.clone(), unified.clone()]
        );
        cred.value["unified"] = true.into();
        assert_eq!(refresh_clients(&cred, &ids), [unified, legacy]);

        assert!(refresh_clients(&cred, &["unrelated".into()]).is_empty());
        cred.value["auth_method"] = "business".into();
        let business = refresh_clients(&cred, &ids);
        assert_eq!(business.len(), 1);
        assert!(business[0].starts_with(CLIENT_PROJECT));
    }

    #[test]
    fn detection_skips_incomplete_or_unrelated_backends() {
        let root = std::env::temp_dir().join(format!("agswitch-oauth-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let desktop = root.join("language_server.exe");
        let ide = root.join("agy.exe");
        let id = format!("{CLIENT_PROJECT}test{CLIENT_ID_SUFFIX}");
        let dummy = format!("{CLIENT_SECRET_PREFIX}{}", "a".repeat(28));
        let other = format!("{CLIENT_SECRET_PREFIX}{}", "b".repeat(28));
        std::fs::write(&ide, format!("{id}\0{dummy}")).unwrap();
        let detect = || detect_from([desktop.clone(), ide.clone()]);
        assert_eq!(detect().1, std::slice::from_ref(&dummy));
        std::fs::write(&desktop, format!("999999-test{CLIENT_ID_SUFFIX}\0{other}")).unwrap();
        assert_eq!(detect(), (vec![id.clone()], vec![dummy.clone()]));
        std::fs::write(&desktop, &id).unwrap();
        assert_eq!(detect().1, [dummy]);
        std::fs::write(&desktop, format!("{id}\0{other}")).unwrap();
        assert_eq!(detect().1, [other]);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "requires installed IDE backend and no Desktop or OAuth overrides"]
    fn windows_ide_only_add() {
        assert!(util::find_ls_binary().is_none());
        assert_eq!(ls_binary_candidates(), [crate::windows::ide_backend_path()]);
        let config = crate::model::Config::default();
        // Exercise ag add through callback validation. Simulate cancelling
        // consent without opening a browser or saving a real account.
        let result = add_with_browser(&config, None, false, |url| {
            assert!(url.starts_with(AUTH_URL));
            let param = |key: &str| {
                let query = url.split_once('?').unwrap().1;
                let (_, value) = query
                    .split('&')
                    .filter_map(|p| p.split_once('='))
                    .find(|(k, _)| *k == key)
                    .unwrap();
                percent_decode(value)
            };
            assert!(param("client_id").starts_with(CLIENT_PROJECT));
            let redirect = param("redirect_uri");
            let addr = redirect
                .strip_prefix("http://")
                .unwrap()
                .strip_suffix(CALLBACK_PATH)
                .unwrap();
            let mut stream = TcpStream::connect(addr).unwrap();
            write!(
                stream,
                "GET {CALLBACK_PATH}?error=access_denied&state={} HTTP/1.1\r\nHost: {addr}\r\n\r\n",
                param("state")
            )
            .unwrap();
            true
        });
        assert_eq!(
            result.err().unwrap().to_string(),
            "Google sign-in failed: access_denied"
        );
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "requires installed Antigravity Desktop and IDE backends"]
    fn windows_ide_oauth_compatibility() {
        let desktop = util::find_ls_binary().expect("Desktop backend");
        let ide = crate::windows::ide_backend_path();
        assert!(ide.is_file());
        let (ids, secrets) = detect_from([desktop]);
        let (ide_ids, ide_secrets) = detect_from([ide]);
        let client = ids
            .iter()
            .find(|v| v.starts_with(CLIENT_PROJECT))
            .expect("Desktop OAuth client");
        assert!(
            ide_ids.iter().any(|v| v == client),
            "IDE lacks the Desktop client"
        );
        assert!(!ide_secrets.is_empty(), "IDE lacks client configuration");
        assert!(
            secrets.iter().any(|v| ide_secrets.contains(v)),
            "no shared configuration"
        );
    }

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
