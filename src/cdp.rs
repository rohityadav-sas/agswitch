//! Minimal Chrome DevTools Protocol client used to refresh Antigravity's
//! window after an in-place account switch.
//!
//! The Antigravity UI only reloads its account label on a window reload or its
//! own ten-minute poll. When the app was started with
//! `--remote-debugging-port`, reloading the renderer is much faster than
//! restarting the language server and still updates the label immediately.

use anyhow::{Context, Result};
use serde_json::Value;
use std::time::Duration;
use tungstenite::Message;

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
    let http = reqwest::blocking::Client::builder()
        .timeout(Duration::from_millis(900))
        .build()
        .context("building the DevTools client")?;
    let targets: Vec<Value> = http
        .get(format!("http://127.0.0.1:{port}/json/list"))
        .send()
        .context("connecting to Antigravity's DevTools port")?
        .error_for_status()
        .context("Antigravity's DevTools port returned an error")?
        .json()
        .context("reading Antigravity's DevTools targets")?;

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
    let (mut socket, _) = tungstenite::connect(url).context("opening the DevTools connection")?;
    socket
        .send(Message::Text(
            r#"{"id":1,"method":"Page.reload","params":{"ignoreCache":false}}"#.into(),
        ))
        .context("asking Antigravity's window to reload")?;
    Ok(())
}
