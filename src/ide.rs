//! Antigravity IDE runs a separate agy hub. A HasAuthToken request makes
//! it reread the unified session immediately. Its status bar is owned by
//! the built-in panel and requires a separate rerender.
use crate::{
    quota::LsClient,
    util::{self, DaemonInfo},
};
use anyhow::{Context, Result, bail};
use std::time::{Duration, Instant};

#[cfg(unix)]
#[path = "linux_ide.rs"]
mod platform;
#[cfg(windows)]
use crate::windows as platform;

pub(crate) use platform::ide_daemons;

pub struct Ide {
    hubs: Vec<DaemonInfo>,
    refresh_panel: bool,
}

impl Ide {
    pub fn discover(refresh_panel: bool) -> Self {
        Self {
            hubs: ide_daemons(),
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
            platform::cancel_onboarding(d.pid);
            if let Ok(client) = LsClient::with_timeout(d, Duration::from_millis(500)) {
                let _ = client.has_auth_token();
            }
        }
    }

    pub fn after_switch(&self, config: &crate::model::Config, email: &str) {
        if config.skip_onboarding {
            for hub in &self.hubs {
                if let Err(e) = platform::start_onboarding(hub, email) {
                    eprintln!("warning: could not start IDE onboarding helper: {e:#}");
                }
            }
        }
    }

    pub fn verify(&self, email: &str) -> Result<()> {
        if !self.running() {
            return Ok(());
        }
        // Wait for the settings file to be restored before returning, including
        // on failure. Independent hubs can pick up the credential concurrently.
        std::thread::scope(|scope| {
            if self.refresh_panel {
                scope.spawn(|| {
                    if let Err(e) = platform::refresh_ide(&self.hubs) {
                        eprintln!("warning: IDE status may be stale: {e:#}");
                    }
                });
            }
            let checks: Vec<_> = self
                .hubs
                .iter()
                .filter(|d| util::pid_alive(d.pid))
                .map(|d| {
                    scope.spawn(move || {
                        let client = LsClient::with_timeout(d, Duration::from_secs(4))?;
                        confirm(&client, email, Duration::from_secs(12))
                            .context("Antigravity IDE did not confirm the account")
                    })
                })
                .collect();
            for check in checks {
                check
                    .join()
                    .map_err(|_| anyhow::anyhow!("IDE verification thread failed"))??;
            }
            Ok(())
        })
    }
}

fn confirm(client: &LsClient, email: &str, timeout: Duration) -> Result<()> {
    let start = Instant::now();
    let mut last_notify = start;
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
        // A successful wake-up still leaves the old identity visible while
        // the IDE fetches status. Avoid repeating the token RPC on every poll.
        std::thread::sleep(Duration::from_millis(60));
        if last_notify.elapsed() >= Duration::from_secs(1) {
            let _ = client.has_auth_token();
            last_notify = Instant::now();
        }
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
    fn verifies_every_running_ide_hub() {
        let hub = || {
            mock_language_server(vec![(
                "GetUserStatus",
                "{}",
                json!({"userStatus":{"email":"a@test.dev"}}),
            )])
        };
        let (first, first_server) = hub();
        let (second, second_server) = hub();
        let ide = Ide {
            hubs: vec![first, second],
            refresh_panel: false,
        };
        ide.verify("A@test.dev").unwrap();
        first_server.join().unwrap();
        second_server.join().unwrap();
    }

    #[test]
    fn ide_wakes_once_and_checks_identity_until_it_matches() {
        let (hub, server) = mock_language_server(vec![
            ("HasAuthToken", "{}", json!({"hasToken":true})),
            (
                "GetUserStatus",
                "{}",
                json!({"userStatus":{"email":"other@test.dev"}}),
            ),
            (
                "GetUserStatus",
                "{}",
                json!({"userStatus":{"email":"A@test.dev"}}),
            ),
        ]);
        let ide = Ide {
            hubs: vec![hub],
            refresh_panel: false,
        };
        ide.notify();
        ide.verify("a@test.dev").unwrap();
        server.join().unwrap();
    }
}
