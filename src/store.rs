use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::model::{Config, Credential, State, Vault};
use crate::util;

pub const ACTIVE_SERVICE: &str = "gemini";
pub const ACTIVE_USER: &str = "antigravity";
pub const VAULT_SERVICE: &str = "agswitch";
pub const VAULT_USER: &str = "vault";

fn entry(service: &str, user: &str) -> Result<keyring::Entry> {
    keyring::Entry::new(service, user)
        .with_context(|| format!("opening keyring entry {service}/{user}"))
}

pub fn read_active_credential() -> Result<Option<Credential>> {
    let e = entry(ACTIVE_SERVICE, ACTIVE_USER)?;
    match e.get_password() {
        Ok(text) => Ok(Some(Credential::parse(&text).with_context(
            || "the Antigravity keyring item contains unexpected JSON",
        )?)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(e) => Err(e).context("reading the Antigravity keyring item"),
    }
}

pub fn write_active_credential(cred: &Credential) -> Result<()> {
    let e = entry(ACTIVE_SERVICE, ACTIVE_USER)?;
    e.set_password(&cred.to_text())
        .context("writing the Antigravity keyring item")
}

pub fn delete_active_credential() -> Result<()> {
    let e = entry(ACTIVE_SERVICE, ACTIVE_USER)?;
    match e.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(e) => Err(e).context("deleting the Antigravity keyring item"),
    }
}

pub fn read_vault() -> Result<Vault> {
    let e = entry(VAULT_SERVICE, VAULT_USER)?;
    match e.get_password() {
        Ok(text) => {
            let mut vault: Vault = serde_json::from_str(&text)
                .context("the agswitch vault in the keyring is not valid JSON")?;
            vault.sort();
            Ok(vault)
        }
        Err(keyring::Error::NoEntry) => Ok(Vault::default()),
        Err(e) => Err(e).context("reading the agswitch vault from the keyring"),
    }
}

pub fn write_vault(vault: &Vault) -> Result<()> {
    let e = entry(VAULT_SERVICE, VAULT_USER)?;
    let text = serde_json::to_string_pretty(vault)?;
    e.set_password(&text)
        .context("writing the agswitch vault to the keyring")
}

/// Lock the store, re-read the vault, apply a change, and write it back.
///
/// Network work must happen before this call; the lock is only held for the
/// read-modify-write itself. This prevents a command that spent minutes in
/// OAuth from overwriting a switch or refresh that finished in the meantime.
pub fn update_vault<T>(f: impl FnOnce(&mut Vault) -> Result<T>) -> Result<(T, Vault)> {
    let _lock = util::lock_exclusive()?;
    let mut vault = read_vault()?;
    let out = f(&mut vault)?;
    write_vault(&vault)?;
    Ok((out, vault))
}

pub fn load_config() -> Result<Config> {
    let path = util::config_path();
    let mut cfg = util::read_json::<Config>(&path)?.unwrap_or_default();
    if cfg.cache_ttl_secs < 5 {
        cfg.cache_ttl_secs = 5;
    }
    if cfg.poll_interval_secs < 10 {
        cfg.poll_interval_secs = 10;
    }
    if !path.exists() {
        save_config(&cfg)?;
    }
    Ok(cfg)
}

pub fn save_config(cfg: &Config) -> Result<()> {
    util::write_json(&util::config_path(), cfg)
}

pub fn load_state() -> Result<State> {
    Ok(util::read_json::<State>(&util::state_path())?.unwrap_or_default())
}

pub fn save_state(state: &State) -> Result<()> {
    util::write_json(&util::state_path(), state)
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct RestartLog {
    #[serde(default)]
    pub kills: Vec<i64>,
}

pub fn load_restarts() -> RestartLog {
    util::read_json::<RestartLog>(&util::restarts_path())
        .ok()
        .flatten()
        .unwrap_or_default()
}

pub fn save_restarts(log: &RestartLog) -> Result<()> {
    util::write_json(&util::restarts_path(), log)
}

pub fn recent_kills(log: &RestartLog) -> Vec<i64> {
    let cutoff = util::now_ts() - 60;
    log.kills.iter().copied().filter(|t| *t >= cutoff).collect()
}
