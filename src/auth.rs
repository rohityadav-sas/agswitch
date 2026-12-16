use anyhow::{Context, Result, bail};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use rand::RngCore;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::{IsTerminal, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use url::Url;

use crate::model::{Credential, SavedAccount, suggest_label};
use crate::store;
use crate::ui;
use crate::util::{self, Styled};

const CLIENT_ID_SUFFIX: &str = ".apps.googleusercontent.com";
const CLIENT_SECRET_PREFIX: &str = "GOCSPX-";
const CONSUMER_CLIENT_PROJECT: &str = "1071006060591-";
static CLIENT_ID_CACHE: OnceLock<Option<String>> = OnceLock::new();
static CLIENT_SECRET_CACHE: OnceLock<Option<String>> = OnceLock::new();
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

fn http() -> Result<reqwest::blocking::Client> {
    reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(30))
        .user_agent(format!("agswitch/{}", env!("CARGO_PKG_VERSION")))
        .build()
        .context("creating HTTP client")
}

pub fn refresh_token(config: &crate::model::Config, refresh_token: &str) -> RefreshOutcome {
    let client = match http() {
        Ok(c) => c,
        Err(e) => return RefreshOutcome::Error(e.to_string()),
    };
    let id = config.oauth_client_id();
    let secret = config.oauth_client_secret();
    if id.is_empty() || secret.is_empty() {
        return RefreshOutcome::Error(
            "could not detect Antigravity's OAuth client. Set client_id and client_secret \
             in the agswitch config, or set AGSWITCH_CLIENT_ID and AGSWITCH_CLIENT_SECRET."
                .into(),
        );
    }
    let mut form = HashMap::new();
    form.insert("client_id", id.as_str());
    form.insert("client_secret", secret.as_str());
    form.insert("refresh_token", refresh_token);
    form.insert("grant_type", "refresh_token");
    let response = match client.post(TOKEN_URL).form(&form).send() {
        Ok(r) => r,
        Err(e) => return RefreshOutcome::Error(format!("token refresh failed: {e}")),
    };
    let status = response.status();
    let text = match response.text() {
        Ok(t) => t,
        Err(e) => return RefreshOutcome::Error(format!("reading token response: {e}")),
    };
    if !status.is_success() {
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
    label: Option<&str>,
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

    let mut url = Url::parse(AUTH_URL)?;
    {
        let mut q = url.query_pairs_mut();
        q.append_pair("client_id", &client_id);
        q.append_pair("redirect_uri", &redirect_uri);
        q.append_pair("response_type", "code");
        q.append_pair("scope", &SCOPES.join(" "));
        q.append_pair("access_type", "offline");
        q.append_pair("prompt", "select_account consent");
        q.append_pair("include_granted_scopes", "true");
        q.append_pair("code_challenge", &challenge);
        q.append_pair("code_challenge_method", "S256");
        q.append_pair("state", &state);
        if let Some(email) = email_hint.filter(|e| !e.trim().is_empty()) {
            q.append_pair("login_hint", email.trim());
        }
    }

    let opened = open::that(url.as_str()).is_ok();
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

    let suggested = suggest_label(&email);
    let label = match label {
        Some(l) if !l.trim().is_empty() => l.trim().to_string(),
        _ => suggested,
    };

    Ok(SavedAccount {
        email,
        name,
        label,
        credential: credential.value,
        added_at: util::now_rfc3339(),
        last_used_at: None,
        order: 0,
    })
}

fn random_urlsafe(len: usize) -> String {
    let mut buf = vec![0u8; len];
    rand::rng().fill_bytes(&mut buf);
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
                ui::clear_progress(false);
            }
            bail!("sign-in timed out after {} minutes", timeout.as_secs() / 60);
        }
        // Password + 2FA can take well over ten seconds; wait 45 before
        // falling back to dumping the URL, so a normal sign-in is not
        // interrupted by a wall of text.
        if on_slow.is_some() && elapsed > Duration::from_secs(45) {
            if line_visible {
                ui::clear_progress(false);
                line_visible = false;
            }
            if let Some(callback) = on_slow.take() {
                callback();
            }
            shown_remaining = None;
        }
        let remaining = timeout.saturating_sub(elapsed).as_secs();
        if show_ui && shown_remaining != Some(remaining) {
            ui::progress_line(
                &format!(
                    "◐ Waiting for Google sign-in… {}:{:02}",
                    remaining / 60,
                    remaining % 60
                ),
                false,
            );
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
                        ui::clear_progress(false);
                    }
                    return result;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(60));
            }
            Err(e) => {
                if line_visible {
                    ui::clear_progress(false);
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
    let path = first.split_whitespace().nth(1).unwrap_or("/");
    let Ok(url) = Url::parse(&format!("http://127.0.0.1{path}")) else {
        let _ = respond(&mut stream, 400, "Bad request");
        return None;
    };
    if url.path() != CALLBACK_PATH {
        let _ = respond(&mut stream, 404, "Not found");
        return None;
    }
    let mut code = None;
    let mut state = None;
    let mut error = None;
    let mut error_desc = None;
    for (k, v) in url.query_pairs() {
        match k.as_ref() {
            "code" => code = Some(v.to_string()),
            "state" => state = Some(v.to_string()),
            "error" => error = Some(v.to_string()),
            "error_description" => error_desc = Some(v.to_string()),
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
    let client = http()?;
    let id = config.oauth_client_id();
    let secret = config.oauth_client_secret();
    if id.is_empty() || secret.is_empty() {
        bail!("could not detect Antigravity's OAuth client");
    }
    let mut form = HashMap::new();
    form.insert("client_id", id.as_str());
    form.insert("client_secret", secret.as_str());
    form.insert("code", code);
    form.insert("code_verifier", verifier);
    form.insert("redirect_uri", redirect_uri);
    form.insert("grant_type", "authorization_code");
    let response = client
        .post(TOKEN_URL)
        .form(&form)
        .send()
        .context("exchanging authorization code")?;
    let status = response.status();
    let text = response.text().context("reading token response")?;
    if !status.is_success() {
        let (_, msg) = parse_error(&text);
        bail!("token exchange failed: {msg}");
    }
    let t: TokenResponse = serde_json::from_str(&text).context("parsing token response")?;
    if t.refresh_token.is_none() {
        bail!(
            "Google did not return a refresh token. Remove ag's access at \
             myaccount.google.com/permissions and try again, or use `ag add --via-cli`."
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
    let client = http()?;
    let response = client
        .get(USERINFO_URL)
        .bearer_auth(access_token)
        .send()
        .context("fetching Google user info")?;
    let status = response.status();
    let text = response.text().context("reading user info")?;
    if !status.is_success() {
        bail!(
            "user info request failed: {}",
            util::truncate_display(&text, 240)
        );
    }
    serde_json::from_str(&text).context("parsing user info")
}

pub fn add_via_cli(
    _config: &crate::model::Config,
    label: Option<&str>,
    email_hint: Option<&str>,
    interactive: bool,
) -> Result<SavedAccount> {
    let agy = find_agy()?;
    // The active keyring slot is temporarily emptied while the official CLI
    // signs in. Prevent a concurrent switch or login from racing that window.
    let _lock = util::lock_exclusive()?;
    let previous = store::read_active_credential()?;
    eprintln!(
        "Temporarily signing out of the active account to capture a new one with the official CLI."
    );
    eprintln!("Do not use Antigravity until this finishes.");
    let _ = Command::new(&agy).arg("logout").status();
    let mut cmd = Command::new(&agy);
    cmd.args(["login", "--no-browser"]);
    if let Some(email) = email_hint {
        eprintln!("Tip: sign in with {email} in the browser window.");
    }
    if interactive && std::io::stdin().is_terminal() {
        cmd.stdin(Stdio::inherit());
    } else {
        cmd.stdin(Stdio::null());
    }
    if interactive {
        cmd.stdout(Stdio::inherit());
    } else {
        cmd.stdout(Stdio::null());
    }
    cmd.stderr(Stdio::inherit());
    let captured = (|| -> Result<Credential> {
        let status = cmd.status().context("running `agy login --no-browser`")?;
        if !status.success() {
            bail!("`agy login` failed with {status}");
        }
        store::read_active_credential()
            .context("reading the credential captured by `agy login`")?
            .context("agy login finished but no credential appeared in the keyring")
    })();
    let had_previous = previous.is_some();
    let restored = previous
        .map(|prev| store::write_active_credential(&prev))
        .transpose()
        .context("restoring the previous active account");
    let fresh = match (captured, restored) {
        (Ok(fresh), Ok(_)) => {
            if had_previous {
                eprintln!("Restored the previously active account.");
            }
            fresh
        }
        (Err(error), Ok(_)) | (Ok(_), Err(error)) => return Err(error),
        (Err(error), Err(restore_error)) => {
            return Err(error.context(format!(
                "the previous active account also could not be restored: {restore_error:#}"
            )));
        }
    };
    let email = fresh
        .email()
        .context("the captured credential has no email address")?;
    let suggested = suggest_label(&email);
    let label = match label {
        Some(l) if !l.trim().is_empty() => l.trim().to_string(),
        _ => suggested,
    };
    Ok(SavedAccount {
        email,
        name: None,
        label,
        credential: fresh.value,
        added_at: util::now_rfc3339(),
        last_used_at: None,
        order: 0,
    })
}

fn find_agy() -> Result<String> {
    let candidate = util::home_dir().join(".gemini/bin/agy");
    if candidate.exists() {
        return Ok(candidate.to_string_lossy().to_string());
    }
    if Command::new("agy").arg("--help").output().is_ok() {
        return Ok("agy".into());
    }
    bail!("the `agy` CLI was not found (looked in ~/.gemini/bin/agy and PATH)")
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
