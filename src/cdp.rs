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
use std::net::TcpStream;
use std::time::Duration;

/// DevTools port of the running app, if it was launched with one.
pub fn app_port() -> Option<u16> {
    if let Ok(value) = std::env::var("AGSWITCH_CDP_PORT") {
        let port = value.trim().parse::<u16>().ok()?;
        return (port > 0).then_some(port);
    }
    let args = crate::util::find_app_args();
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if let Some(value) = arg.strip_prefix("--remote-debugging-port=") {
            let port = value.parse::<u16>().ok()?;
            return (port > 0).then_some(port);
        }
        if arg == "--remote-debugging-port" {
            let port = iter.next()?.parse::<u16>().ok()?;
            return (port > 0).then_some(port);
        }
    }
    None
}

/// Ask the Antigravity window to reload its renderer, leaving the app and its
/// language server running.
pub fn reload_renderer(port: u16) -> Result<()> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_millis(900)))
        .build()
        .into();
    let text = agent
        .get(format!("http://127.0.0.1:{port}/json/list"))
        .call()
        .context("connecting to Antigravity's DevTools port")?
        .body_mut()
        .read_to_string()
        .context("reading Antigravity's DevTools targets")?;
    let targets: Vec<Value> =
        serde_json::from_str(&text).context("parsing Antigravity's DevTools targets")?;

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

/// Minimal RFC 6455 WebSocket client for localhost `ws://` DevTools endpoints.
fn ws_send_text(url: &str, payload: &str) -> Result<()> {
    let rest = url
        .strip_prefix("ws://")
        .context("unsupported DevTools WebSocket URL")?;
    let (host_port, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    let mut stream = TcpStream::connect(host_port).context("opening the DevTools connection")?;
    let timeout = Some(Duration::from_millis(900));
    let _ = stream.set_read_timeout(timeout);
    let _ = stream.set_write_timeout(timeout);

    let mut key_bytes = [0u8; 16];
    crate::util::fill_random(&mut key_bytes);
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
    if !header.lines().next().unwrap_or("").contains("101") {
        bail!("DevTools rejected the WebSocket upgrade");
    }

    let data = payload.as_bytes();
    let mut mask = [0u8; 4];
    crate::util::fill_random(&mut mask);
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
    stream.write_all(&frame)?;
    stream.flush()?;
    Ok(())
}
