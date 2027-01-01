//! Antigravity IDE runs a separate agy hub. A HasAuthToken request makes
//! it reread the unified session immediately. Its status bar is owned by
//! the built-in panel and requires a separate rerender.
use crate::{
    quota::LsClient,
    util::{self, DaemonInfo},
};
use anyhow::{Context, Result, bail};
use std::time::{Duration, Instant};

pub struct Ide {
    hubs: Vec<DaemonInfo>,
    #[cfg(windows)]
    refresh_panel: bool,
}

impl Ide {
    pub fn discover(refresh_panel: bool) -> Self {
        #[cfg(windows)]
        let hubs = crate::windows::ide_daemons();
        #[cfg(not(windows))]
        let hubs = {
            let _ = refresh_panel;
            Vec::new()
        };
        Self {
            hubs,
            #[cfg(windows)]
            refresh_panel,
        }
    }

    pub fn running(&self) -> bool {
        !self.hubs.is_empty()
    }

    // Start IDE work in parallel with any desktop verification. Errors
    // after a credential write are handled by verify, inside rollback.
    pub fn notify(&self) {
        for d in &self.hubs {
            #[cfg(windows)]
            crate::windows::cancel_onboarding(d.pid);
            if let Ok(client) = LsClient::with_timeout(d, Duration::from_millis(500)) {
                let _ = client.has_auth_token();
            }
        }
        #[cfg(windows)]
        if self.refresh_panel
            && self.running()
            && let Err(e) = crate::windows::refresh_ide(&self.hubs)
        {
            eprintln!("warning: IDE status may be stale: {e:#}");
        }
    }

    pub fn after_switch(&self, config: &crate::model::Config) {
        #[cfg(not(windows))]
        let _ = config;
        #[cfg(windows)]
        if config.skip_onboarding {
            for hub in &self.hubs {
                if let Err(e) = crate::windows::start_onboarding(hub.pid) {
                    eprintln!("warning: could not start IDE onboarding helper: {e:#}");
                }
            }
        }
    }

    pub fn verify(&self, email: &str) -> Result<()> {
        for d in &self.hubs {
            if !util::pid_alive(d.pid) {
                continue;
            }
            let client = LsClient::with_timeout(d, Duration::from_secs(2))?;
            confirm(&client, email, Duration::from_secs(12))
                .context("Antigravity IDE did not confirm the account")?;
        }
        Ok(())
    }
}

fn confirm(client: &LsClient, email: &str, timeout: Duration) -> Result<()> {
    let start = Instant::now();
    loop {
        if util::interrupted() {
            bail!("interrupted by user");
        }
        if let Ok(status) = client.get_user_status()
            && crate::model::ls_email(&status).is_some_and(|e| e.eq_ignore_ascii_case(email))
        {
            return Ok(());
        }
        if start.elapsed() >= timeout {
            bail!("no matching identity from IDE");
        }
        std::thread::sleep(Duration::from_millis(100));
        let _ = client.has_auth_token();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accounts::tests::mock_language_server;
    use serde_json::json;

    #[test]
    fn rejects_stale_or_missing_ide_identity() {
        for status in [json!({}), json!({"userStatus":{"email":"a@test.dev.au"}})] {
            let (hub, server) = mock_language_server(vec![("GetUserStatus", "{}", status)]);
            assert!(confirm(&LsClient::new(&hub).unwrap(), "a@test.dev", Duration::ZERO).is_err());
            server.join().unwrap();
        }
    }

    #[test]
    fn ide_rereads_token_until_identity_matches() {
        let (hub, server) = mock_language_server(vec![
            ("HasAuthToken", "{}", json!({"hasToken":true})),
            (
                "GetUserStatus",
                "{}",
                json!({"userStatus":{"email":"other@test.dev"}}),
            ),
            ("HasAuthToken", "{}", json!({"hasToken":true})),
            (
                "GetUserStatus",
                "{}",
                json!({"userStatus":{"email":"A@test.dev"}}),
            ),
        ]);
        let ide = Ide {
            hubs: vec![hub],
            #[cfg(windows)]
            refresh_panel: false,
        };
        ide.notify();
        ide.verify("a@test.dev").unwrap();
        server.join().unwrap();
    }
}
