//! Minimal Chrome DevTools Protocol client used to refresh Antigravity's
//! window after an in-place account switch.
//!
//! The Antigravity UI only reloads its account label on a window reload or its
//! own ten-minute poll. When the app was started with
//! `--remote-debugging-port`, reloading the renderer is much faster than
//! restarting the language server and still updates the label immediately.

use anyhow::{Context, Result, bail};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::Value;
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

/// DevTools port of the running app, if it was launched with one. Invalid
/// values from one source fall through to the next instead of giving up.
///
/// Candidates (env override, launch flag, Chromium's DevToolsActivePort
/// file) are validated against a live `/json/list` probe: after a relaunch
/// the old port can be dead (bind failure) while argv still advertises it,
/// and trusting it would silently disable every DevTools feature.
pub fn app_port(args: &[String]) -> Option<u16> {
    let mut candidates: Vec<u16> = Vec::new();
    let mut push = |port: u16| {
        if port > 0 && !candidates.contains(&port) {
            candidates.push(port);
        }
    };
    if let Ok(value) = std::env::var("AGSWITCH_CDP_PORT")
        && let Ok(port) = value.trim().parse::<u16>()
    {
        push(port);
    }
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if let Some(value) = arg.strip_prefix("--remote-debugging-port=") {
            if let Ok(port) = value.parse::<u16>() {
                push(port);
            }
            continue;
        }
        if arg == "--remote-debugging-port"
            && let Some(next) = iter.next()
            && let Ok(port) = next.parse::<u16>()
        {
            push(port);
        }
    }
    if let Some(port) = devtools_active_port(args) {
        push(port);
    }
    for &port in &candidates {
        if probe_targets(port) {
            return Some(port);
        }
    }
    candidates.into_iter().next()
}

fn probe_targets(port: u16) -> bool {
    crate::http::request(
        "GET",
        &format!("http://127.0.0.1:{port}/json/list"),
        &[],
        None,
        Duration::from_secs(1),
    )
    .is_ok()
}

/// Port from Chromium's DevToolsActivePort file in the user-data dir.
fn devtools_active_port(args: &[String]) -> Option<u16> {
    let mut dir: Option<std::path::PathBuf> = None;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if let Some(value) = arg.strip_prefix("--user-data-dir=") {
            if !value.is_empty() {
                dir = Some(std::path::PathBuf::from(value));
            }
            continue;
        }
        if arg == "--user-data-dir"
            && let Some(next) = iter.next()
            && !next.starts_with("--")
            && !next.is_empty()
        {
            dir = Some(std::path::PathBuf::from(next));
        }
    }
    let dir = dir.unwrap_or_else(crate::onboarding::profile_dir);
    let text = std::fs::read_to_string(dir.join("DevToolsActivePort")).ok()?;
    text.lines().next()?.trim().parse::<u16>().ok()
}

fn targets(port: u16) -> Result<Vec<Value>> {
    let text = crate::http::request(
        "GET",
        &format!("http://127.0.0.1:{port}/json/list"),
        &[],
        None,
        Duration::from_secs(1),
    )
    .context("connecting to Antigravity's DevTools port")?
    .body;
    serde_json::from_str(&text).context("parsing Antigravity's DevTools targets")
}

fn desktop_target(targets: &[Value], hub: u16) -> Option<&str> {
    let origin = format!("http://127.0.0.1:{hub}/");
    page_targets(targets).into_iter().find_map(|t| {
        t["url"]
            .as_str()?
            .starts_with(&origin)
            .then_some(t["webSocketDebuggerUrl"].as_str()?)
    })
}

/// Notify the live desktop even if its on-disk onboarding marker already
/// matches. Never send account data to an arbitrary DevTools page.
pub fn publish_onboarding(port: u16, hub: u16, changes: &Value) -> Result<()> {
    let pages = targets(port)?;
    let url = desktop_target(&pages, hub).context("no matching desktop window")?;
    let (mut stream, deadline) = ws_open(url)?;
    let deadline = deadline.min(Instant::now() + Duration::from_secs(1));
    let expression = format!(
        "location.origin === 'http://127.0.0.1:{hub}' && window.nativeStorage.updateItems({changes}).then(() => true)"
    );
    let payload = serde_json::json!({
        "id": 1, "method": "Runtime.evaluate",
        "params": {"expression": expression, "awaitPromise": true, "returnByValue": true}
    });
    ws_send(&mut stream, &payload.to_string(), deadline)?;
    let reply: Value = serde_json::from_str(&ws_recv(&mut stream, deadline)?)?;
    if reply
        .pointer("/result/result/value")
        .and_then(Value::as_bool)
        != Some(true)
    {
        bail!("desktop storage update unavailable");
    }
    Ok(())
}

/// Ask the Antigravity window to reload its renderer, leaving the app and its
/// language server running.
pub fn reload_renderer(port: u16) -> Result<()> {
    let targets = targets(port)?;

    let is_page = |t: &&Value| t.get("type").and_then(Value::as_str) == Some("page");
    let target = targets
        .iter()
        .find(|t| {
            is_page(t)
                && t.get("url")
                    .and_then(Value::as_str)
                    .map(|u| u.starts_with("https://127.0.0.1:"))
                    .unwrap_or(false)
        })
        .or_else(|| {
            targets.iter().find(|t| {
                is_page(t)
                    && t.get("url")
                        .and_then(Value::as_str)
                        .map(|u| !u.starts_with("data:") && !u.starts_with("devtools:"))
                        .unwrap_or(false)
            })
        })
        .context("no Antigravity window found on its DevTools port")?;

    let url = target
        .get("webSocketDebuggerUrl")
        .and_then(Value::as_str)
        .context("the Antigravity window has no DevTools URL")?;
    ws_send_text(
        url,
        r#"{"id":1,"method":"Page.reload","params":{"ignoreCache":false}}"#,
    )
    .context("asking Antigravity's window to reload")?;
    Ok(())
}

/// Overall budget for the whole DevTools exchange (connect + handshake +
/// reload). The switch runs under the store lock, so this must be bounded
/// even against a server that connects but then trickles bytes.
const WS_BUDGET: Duration = Duration::from_secs(5);

fn remaining(deadline: Instant) -> Result<Duration> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
        .ok_or_else(|| anyhow::anyhow!("DevTools exchange timed out"))
}

fn read_exact_deadline(stream: &mut TcpStream, buf: &mut [u8], deadline: Instant) -> Result<()> {
    let _ = stream.set_read_timeout(Some(remaining(deadline)?));
    stream.read_exact(buf).context("reading from DevTools")
}

/// Connect to a loopback DevTools WebSocket and complete the upgrade
/// handshake (verified). Returns the stream and the overall deadline.
fn ws_open(url: &str) -> Result<(TcpStream, Instant)> {
    let rest = url
        .strip_prefix("ws://")
        .context("unsupported DevTools WebSocket URL")?;
    let (host_port, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    // The URL comes from whatever answers on the debugging port; only ever
    // dial loopback DevTools paths, and never let host/path inject headers.
    let host = host_port
        .strip_prefix('[')
        .and_then(|h| h.split(']').next())
        .unwrap_or_else(|| host_port.rsplit(':').nth(1).unwrap_or(host_port));
    let is_loopback = matches!(host, "127.0.0.1" | "::1" | "localhost");
    if !is_loopback
        || !path.starts_with("/devtools/")
        || host_port.chars().any(|c| c.is_control() || c == ' ')
        || path.chars().any(|c| c.is_control() || c == ' ')
    {
        bail!("refusing non-loopback or malformed DevTools URL");
    }
    let deadline = Instant::now() + WS_BUDGET;
    let addr = host_port
        .to_socket_addrs()
        .context("resolving the DevTools endpoint")?
        .next()
        .context("no address for the DevTools endpoint")?;
    let mut stream = TcpStream::connect_timeout(&addr, remaining(deadline)?)
        .context("opening the DevTools connection")?;
    let _ = stream.set_write_timeout(Some(remaining(deadline)?));

    let mut key_bytes = [0u8; 16];
    crate::util::fill_random(&mut key_bytes)?;
    let key = STANDARD.encode(key_bytes);

    let req = format!(
        "GET {path} HTTP/1.1\r\n\
         Host: {host_port}\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Key: {key}\r\n\
         Sec-WebSocket-Version: 13\r\n\r\n"
    );
    stream.write_all(req.as_bytes())?;

    let mut resp = Vec::with_capacity(512);
    let mut buf = [0u8; 512];
    loop {
        let _ = stream.set_read_timeout(Some(remaining(deadline)?));
        let n = stream.read(&mut buf)?;
        if n == 0 {
            bail!("DevTools closed the connection during handshake");
        }
        resp.extend_from_slice(&buf[..n]);
        if resp.windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
        if resp.len() > 8192 {
            bail!("DevTools handshake response too large");
        }
    }
    let header = String::from_utf8_lossy(&resp);
    let status_line = header.lines().next().unwrap_or("");
    let upgraded = status_line.starts_with("HTTP/")
        && status_line
            .split_whitespace()
            .nth(1)
            .is_some_and(|code| code == "101");
    let has_accept = header.lines().any(|line| {
        line.split_once(':')
            .is_some_and(|(name, _)| name.trim().eq_ignore_ascii_case("sec-websocket-accept"))
    });
    if !upgraded || !has_accept {
        bail!("DevTools rejected the WebSocket upgrade");
    }
    Ok((stream, deadline))
}

fn ws_send(stream: &mut TcpStream, payload: &str, deadline: Instant) -> Result<()> {
    let data = payload.as_bytes();
    let mut mask = [0u8; 4];
    crate::util::fill_random(&mut mask)?;
    let mut frame = Vec::with_capacity(14 + data.len());
    frame.push(0x81); // FIN + text frame
    if data.len() < 126 {
        frame.push(0x80 | data.len() as u8);
    } else if data.len() <= u16::MAX as usize {
        frame.push(0x80 | 126);
        frame.extend_from_slice(&(data.len() as u16).to_be_bytes());
    } else {
        frame.push(0x80 | 127);
        frame.extend_from_slice(&(data.len() as u64).to_be_bytes());
    }
    frame.extend_from_slice(&mask);
    for (i, &b) in data.iter().enumerate() {
        frame.push(b ^ mask[i & 3]);
    }
    let _ = stream.set_write_timeout(Some(remaining(deadline)?));
    stream.write_all(&frame)?;
    stream.flush()?;
    Ok(())
}

/// Receive one complete text message, reassembling fragmented frames.
fn ws_recv(stream: &mut TcpStream, deadline: Instant) -> Result<String> {
    let mut message = Vec::new();
    loop {
        let mut head = [0u8; 2];
        read_exact_deadline(stream, &mut head, deadline)?;
        let fin = head[0] & 0x80 != 0;
        let opcode = head[0] & 0x0f;
        let mut len = u64::from(head[1] & 0x7f);
        if len == 126 {
            let mut ext = [0u8; 2];
            read_exact_deadline(stream, &mut ext, deadline)?;
            len = u64::from(u16::from_be_bytes(ext));
        } else if len == 127 {
            let mut ext = [0u8; 8];
            read_exact_deadline(stream, &mut ext, deadline)?;
            len = u64::from_be_bytes(ext);
        }
        if len > 1024 * 1024 {
            bail!("DevTools message too large");
        }
        let mut payload = vec![0u8; len as usize];
        read_exact_deadline(stream, &mut payload, deadline)?;
        match opcode {
            1 | 0 => message.extend_from_slice(&payload), // text / continuation
            8 => bail!("DevTools closed the connection"),
            _ => {} // ping/pong/binary: skip
        }
        if fin {
            return Ok(String::from_utf8_lossy(&message).into_owned());
        }
    }
}

/// Minimal RFC 6455 WebSocket client for localhost `ws://` DevTools endpoints.
fn ws_send_text(url: &str, payload: &str) -> Result<()> {
    let (mut stream, deadline) = ws_open(url)?;
    // Un-throttle the renderer for this session: an unfocused/occluded
    // Electron window may otherwise not load the new account or process
    // navigation until the user clicks it. Focus emulation makes
    // document.hasFocus() true without needing WM focus (Wayland denies
    // focus-stealing to DevTools clients).
    let _ = ws_send(
        &mut stream,
        r#"{"id":90,"method":"Emulation.setFocusEmulationEnabled","params":{"enabled":true}}"#,
        deadline,
    );
    let _ = ws_recv(&mut stream, deadline);
    ws_send(&mut stream, payload, deadline)?;

    // Best-effort: read the reload acknowledgment within the same overall
    // budget. An explicit protocol error is a failure; a quiet timeout after
    // a successful write is not (Chromium reloads asynchronously).
    match ws_recv(&mut stream, deadline) {
        Ok(reply) => {
            if reply.contains("\"error\"") {
                bail!("DevTools reported an error for Page.reload");
            }
            Ok(())
        }
        Err(_) => Ok(()),
    }
}

fn page_target<'a>(targets: &'a [Value], needle: &str) -> Option<&'a Value> {
    targets.iter().find(|t| {
        t.get("type").and_then(Value::as_str) == Some("page")
            && t.get("url")
                .and_then(Value::as_str)
                .is_some_and(|u| u.contains(needle))
    })
}

/// The current route (path + query) of the main Antigravity page, when it
/// is showing the IDE (not onboarding or a data: placeholder). Used to
/// return the window to the same conversation after a switch.
pub fn current_route(port: u16) -> Option<String> {
    let targets = targets(port).ok()?;
    for target in page_targets(&targets) {
        let Some(url) = target.get("url").and_then(Value::as_str) else {
            continue;
        };
        let Some(rest) = url.split_once("127.0.0.1:").map(|(_, rest)| rest) else {
            continue;
        };
        let (host, path) = match rest.find('/') {
            Some(i) => (&rest[..i], &rest[i..]),
            None => continue,
        };
        if host.is_empty() || path.starts_with("/onboarding") {
            continue;
        }
        return Some(path.to_string());
    }
    None
}

fn page_targets(targets: &[Value]) -> Vec<&Value> {
    targets
        .iter()
        .filter(|t| t.get("type").and_then(Value::as_str) == Some("page"))
        .collect()
}

/// Navigate the main page to `url` (same conversation route after a switch
/// whose language-server restart changed the serving port).
pub fn navigate(port: u16, url: &str) -> Result<()> {
    let targets = targets(port)?;
    let Some(target) = page_targets(&targets)
        .into_iter()
        .find(|t| {
            t.get("url")
                .and_then(Value::as_str)
                .is_some_and(|u| u.starts_with("http://127.0.0.1:"))
        })
        .or_else(|| page_targets(&targets).into_iter().next())
    else {
        bail!("no Antigravity page to navigate");
    };
    let ws_url = target
        .get("webSocketDebuggerUrl")
        .and_then(Value::as_str)
        .context("the Antigravity window has no DevTools URL")?;
    let payload = serde_json::json!({
        "id": 1,
        "method": "Page.navigate",
        "params": {"url": url}
    })
    .to_string();
    ws_send_text(ws_url, &payload)
}

/// Raise and focus the main Antigravity window. An occluded/hidden Electron
/// window throttles its timers, so the app may not finish loading the new
/// account (or accept a navigation) until the user clicks it; bringing it
/// to front un-throttles it.
pub fn bring_to_front(port: u16) -> Result<()> {
    let targets = targets(port)?;
    let Some(target) = page_targets(&targets)
        .into_iter()
        .find(|t| {
            t.get("url")
                .and_then(Value::as_str)
                .is_some_and(|u| u.starts_with("http://127.0.0.1:"))
        })
        .or_else(|| page_targets(&targets).into_iter().next())
    else {
        bail!("no Antigravity page to focus");
    };
    let ws_url = target
        .get("webSocketDebuggerUrl")
        .and_then(Value::as_str)
        .context("the Antigravity window has no DevTools URL")?;
    ws_send_text(ws_url, r#"{"id":1,"method":"Page.bringToFront"}"#)
}

/// Whether any window currently shows the onboarding/sign-in page.
pub fn onboarding_visible(port: u16) -> bool {
    targets(port)
        .map(|ts| page_target(&ts, "/onboarding").is_some())
        .unwrap_or(false)
}

/// Click the onboarding page's "Continue with Google" button (the in-app
/// sign-in step), if that page is currently shown. Returns whether a click
/// happened. The click opens the browser OAuth flow; the caller waits for
/// the onboarding page to clear.
pub fn click_onboarding_sign_in(port: u16) -> Result<bool> {
    let targets = targets(port)?;
    let Some(target) = page_target(&targets, "/onboarding") else {
        return Ok(false);
    };
    let Some(url) = target.get("webSocketDebuggerUrl").and_then(Value::as_str) else {
        return Ok(false);
    };
    let (mut stream, deadline) = ws_open(url)?;
    let expression = "(() => { const els = Array.from(document.querySelectorAll('button, a')); \
        const label = e => (e.innerText || e.textContent || '').trim(); \
        const b = els.find(e => /continue with google/i.test(label(e))) \
            || els.find(e => /sign in/i.test(label(e))); \
        if (!b) return 'not-found'; b.click(); return 'clicked'; })()";
    let payload = serde_json::json!({
        "id": 1,
        "method": "Runtime.evaluate",
        "params": {"expression": expression, "returnByValue": true}
    })
    .to_string();
    ws_send(&mut stream, &payload, deadline)?;
    let reply = ws_recv(&mut stream, deadline)?;
    let value: Value = serde_json::from_str(&reply).context("parsing DevTools reply")?;
    let clicked = value
        .pointer("/result/result/value")
        .and_then(Value::as_str)
        == Some("clicked");
    Ok(clicked)
}

/// Wait (up to `timeout`) for the onboarding page to disappear from the
/// DevTools target list. Returns true when it cleared.
pub fn wait_onboarding_cleared(port: u16, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if crate::util::interrupted() {
            return false;
        }
        if !onboarding_visible(port) {
            return true;
        }
        std::thread::sleep(Duration::from_secs(2));
    }
    !onboarding_visible(port)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn onboarding_only_targets_the_running_desktop_origin() {
        let mut pages = vec![
            json!({"type":"page","url":"http://127.0.0.1:12345/","webSocketDebuggerUrl":"other"}),
            json!({"type":"page","url":"https://example.org/http://127.0.0.1:1234/","webSocketDebuggerUrl":"external"}),
            json!({"type":"worker","url":"http://127.0.0.1:1234/","webSocketDebuggerUrl":"worker"}),
        ];
        assert_eq!(desktop_target(&pages, 1234), None);
        pages.push(json!({"type":"page","url":"http://127.0.0.1:1234/chat","webSocketDebuggerUrl":"desktop"}));
        assert_eq!(desktop_target(&pages, 1234), Some("desktop"));
    }
}
