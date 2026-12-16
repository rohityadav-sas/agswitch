use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

use crate::model::{CONFIG_VERSION, Config, Credential, State, Vault, suggest_label};
use crate::util;

pub const ACTIVE_SERVICE: &str = "gemini";
pub const ACTIVE_USER: &str = "antigravity";
pub const VAULT_SERVICE: &str = "agswitch";
/// The pre-1.2 single-blob entry. It is kept as a migration backup and is no
/// longer written.
pub const LEGACY_VAULT_USER: &str = "vault";
const ACCOUNT_USER_PREFIX: &str = "account:";
/// Small metadata backup, so losing `accounts.json` does not hide or orphan
/// per-account keyring entries. Credentials are not stored here.
const INDEX_USER: &str = "index";
const INDEX_VERSION: u32 = 2;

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

/// Metadata for one saved account. The credential itself lives in its own
/// keyring entry; only a hash is kept here so unchanged credentials are not
/// rewritten on every refresh.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct AccountMeta {
    email: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    label: String,
    #[serde(default)]
    added_at: String,
    #[serde(default)]
    last_used_at: Option<String>,
    #[serde(default)]
    order: i64,
    #[serde(default)]
    credential_sha256: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct VaultIndex {
    #[serde(default = "index_version")]
    version: u32,
    #[serde(default)]
    accounts: Vec<AccountMeta>,
}

impl Default for VaultIndex {
    fn default() -> Self {
        Self {
            version: INDEX_VERSION,
            accounts: Vec::new(),
        }
    }
}

fn index_version() -> u32 {
    INDEX_VERSION
}

fn account_user(email: &str) -> String {
    format!("{ACCOUNT_USER_PREFIX}{}", email.trim().to_ascii_lowercase())
}

fn account_key(email: &str) -> String {
    email.trim().to_ascii_lowercase()
}

fn credential_sha(credential: &Credential) -> Option<String> {
    let bytes = serde_json::to_vec(&credential.value).ok()?;
    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    Some(
        hasher
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect(),
    )
}

fn validate_identity(vault: &Vault) -> Result<()> {
    for account in &vault.accounts {
        if let Ok(credential) = account.credential()
            && !credential.belongs_to(&account.email)
        {
            bail!(
                "refusing to store {}'s credential under {}",
                credential
                    .email()
                    .unwrap_or_else(|| "another account".into()),
                account.email
            );
        }
    }
    Ok(())
}

fn read_index() -> Result<Option<VaultIndex>> {
    util::read_json::<VaultIndex>(&util::accounts_path())
}

fn read_index_backup() -> Result<Option<VaultIndex>> {
    let e = entry(VAULT_SERVICE, INDEX_USER)?;
    match e.get_password() {
        Ok(text) => Ok(Some(serde_json::from_str(&text).context(
            "the saved-account index backup in the keyring is not valid JSON",
        )?)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(e) => Err(e).context("reading the saved-account index backup from the keyring"),
    }
}

/// Whether the metadata backup matches the on-disk index. An absent local
/// index (fresh install) counts as in sync.
pub fn index_backup_ok() -> Result<bool> {
    let Some(index) = read_index()? else {
        return Ok(true);
    };
    Ok(read_index_backup()?.as_ref() == Some(&index))
}

fn write_index_backup(index: &VaultIndex) -> Result<()> {
    let e = entry(VAULT_SERVICE, INDEX_USER)?;
    e.set_password(&serde_json::to_string(index)?)
        .context("writing the saved-account index backup to the keyring")
}

fn read_account_credential(email: &str) -> Result<Option<Value>> {
    let e = entry(VAULT_SERVICE, &account_user(email))?;
    match e.get_password() {
        Ok(text) => match serde_json::from_str::<Value>(&text) {
            Ok(value) if value.get("token").map(Value::is_object).unwrap_or(false) => {
                Ok(Some(value))
            }
            _ => Ok(None),
        },
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(e) => Err(e).with_context(|| format!("reading the saved credential for {email}")),
    }
}

fn write_account_credential(email: &str, credential: &Credential) -> Result<()> {
    let e = entry(VAULT_SERVICE, &account_user(email))?;
    e.set_password(&credential.to_text())
        .with_context(|| format!("saving the credential for {email}"))
}

fn delete_account_credential(email: &str) {
    if let Ok(e) = entry(VAULT_SERVICE, &account_user(email)) {
        let _ = e.delete_credential();
    }
}

fn vault_from_index(index: VaultIndex) -> Result<Vault> {
    if index.version > INDEX_VERSION {
        bail!(
            "the saved-account index was created by a newer ag (version {}); upgrade ag",
            index.version
        );
    }
    let mut vault = Vault {
        version: INDEX_VERSION,
        accounts: Vec::with_capacity(index.accounts.len()),
    };
    for meta in index.accounts {
        let credential = read_account_credential(&meta.email)?.unwrap_or_else(|| json!({}));
        vault.accounts.push(crate::model::SavedAccount {
            email: meta.email,
            name: meta.name,
            label: meta.label,
            credential,
            added_at: meta.added_at,
            last_used_at: meta.last_used_at,
            order: meta.order,
        });
    }
    vault.sort();
    Ok(vault)
}

fn read_legacy_vault() -> Result<Option<Vault>> {
    let e = entry(VAULT_SERVICE, LEGACY_VAULT_USER)?;
    match e.get_password() {
        Ok(text) => {
            let mut vault: Vault = serde_json::from_str(&text)
                .context("the legacy agswitch vault in the keyring is not valid JSON")?;
            vault.sort();
            Ok(Some(vault))
        }
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(e) => Err(e).context("reading the legacy agswitch vault from the keyring"),
    }
}

fn sanitize_legacy(mut vault: Vault) -> Vault {
    let mut seen = BTreeSet::new();
    vault.accounts.retain_mut(|account| {
        let key = account_key(&account.email);
        if key.is_empty() || !seen.insert(key) {
            return false;
        }
        let valid = account
            .credential()
            .map(|credential| credential.belongs_to(&account.email))
            .unwrap_or(false);
        if !valid {
            // The 1.1.1 identity bug could have saved a credential under the
            // wrong e-mail. Quarantine it instead of propagating the mix-up.
            account.credential = json!({});
        }
        if account.label.trim().is_empty() {
            account.label = suggest_label(&account.email);
        }
        true
    });
    vault
}

/// Read the vault while the caller already holds the store lock.
pub fn read_vault_locked() -> Result<Vault> {
    util::ensure_layout()?;
    if let Some(index) = read_index()? {
        return vault_from_index(index);
    }
    if let Some(index) = read_index_backup()? {
        // The local index was removed but the keyring backup still knows the
        // account list. Restore it before reading credentials.
        util::write_json(&util::accounts_path(), &index)?;
        return vault_from_index(index);
    }
    let Some(legacy) = read_legacy_vault()? else {
        return Ok(Vault {
            version: INDEX_VERSION,
            accounts: Vec::new(),
        });
    };
    let vault = sanitize_legacy(legacy);
    // Persist the new layout before returning. The legacy entry is left
    // untouched as a recovery backup.
    write_vault_locked(&vault)?;
    Ok(vault)
}

/// Read the vault without holding the store lock. This is safe because the
/// index and credentials are replaced atomically; only first-run migration
/// takes the lock.
pub fn read_vault() -> Result<Vault> {
    util::ensure_layout()?;
    if let Some(index) = read_index()? {
        return vault_from_index(index);
    }
    let _lock = util::lock_exclusive()?;
    read_vault_locked()
}

/// Persist the vault. Callers must hold the store lock (see `update_vault`).
pub fn write_vault(vault: &Vault) -> Result<()> {
    write_vault_locked(vault)
}

fn write_vault_locked(vault: &Vault) -> Result<()> {
    util::ensure_layout()?;
    validate_identity(vault)?;
    let previous = read_index()?.unwrap_or_default();
    let previous_hashes: BTreeMap<String, Option<String>> = previous
        .accounts
        .iter()
        .map(|meta| (account_key(&meta.email), meta.credential_sha256.clone()))
        .collect();
    let mut accounts = Vec::with_capacity(vault.accounts.len());
    let mut current = BTreeSet::new();

    for account in &vault.accounts {
        let key = account_key(&account.email);
        current.insert(key.clone());
        let credential = account.credential().ok();
        let hash = credential.as_ref().and_then(credential_sha);
        if let (Some(credential), Some(hash)) = (&credential, &hash) {
            let unchanged = previous_hashes
                .get(&key)
                .and_then(|value| value.as_ref())
                .map(|previous| previous == hash)
                .unwrap_or(false);
            if !unchanged {
                write_account_credential(&account.email, credential)?;
            }
        }
        accounts.push(AccountMeta {
            email: account.email.clone(),
            name: account.name.clone(),
            label: account.label.clone(),
            added_at: account.added_at.clone(),
            last_used_at: account.last_used_at.clone(),
            order: account.order,
            // Keep the old hash when the credential could not be read, so a
            // malformed read does not look like a changed credential.
            credential_sha256: hash.or_else(|| previous_hashes.get(&key).cloned().flatten()),
        });
    }

    let index = VaultIndex {
        version: INDEX_VERSION,
        accounts,
    };
    // Refreshes often leave the index untouched. Skip the atomic rewrite (and
    // its fsync) when no metadata or credential hash changed.
    if previous != index {
        util::write_json(&util::accounts_path(), &index)?;
        // Redundancy only: a keyring hiccup must not fail an otherwise saved
        // refresh or switch.
        let _ = write_index_backup(&index);
    }

    for key in previous_hashes.keys() {
        if !current.contains(key) {
            delete_account_credential(key);
        }
    }
    Ok(())
}

/// Lock the store, re-read the vault, apply a change, and write it back.
///
/// Network work must happen before this call; the lock is only held for the
/// read-modify-write itself. This prevents a command that spent minutes in
/// OAuth from overwriting a switch or refresh that finished in the meantime.
pub fn update_vault<T>(f: impl FnOnce(&mut Vault) -> Result<T>) -> Result<(T, Vault)> {
    let _lock = util::lock_exclusive()?;
    let mut vault = read_vault_locked()?;
    let out = f(&mut vault)?;
    write_vault_locked(&vault)?;
    Ok((out, vault))
}

pub struct PurgeOutcome {
    pub removed: usize,
    pub warnings: Vec<String>,
}

fn remove_keyring_entry(user: &str, removed: &mut usize, warnings: &mut Vec<String>) {
    match entry(VAULT_SERVICE, user) {
        Ok(e) => match e.delete_credential() {
            Ok(()) => *removed += 1,
            Err(keyring::Error::NoEntry) => {}
            Err(error) => warnings.push(format!(
                "could not remove keyring entry {VAULT_SERVICE}/{user}: {error}"
            )),
        },
        Err(error) => warnings.push(format!(
            "could not open keyring entry {VAULT_SERVICE}/{user}: {}",
            error.root_cause()
        )),
    }
}

/// Delete every credential owned by ag (`service=agswitch`).
///
/// Antigravity's active credential (`service=gemini, username=antigravity`)
/// is deliberately left alone so the desktop app stays signed in.
pub fn purge_saved_credentials() -> PurgeOutcome {
    let mut emails = BTreeSet::new();
    let mut warnings = Vec::new();

    match read_index() {
        Ok(Some(index)) => {
            emails.extend(
                index
                    .accounts
                    .into_iter()
                    .map(|meta| account_key(&meta.email)),
            );
        }
        Ok(None) => {}
        Err(error) => warnings.push(format!("could not read saved accounts: {error:#}")),
    }
    // The keyring backup and the legacy vault catch installs whose local
    // index was already removed.
    if let Ok(Some(index)) = read_index_backup() {
        emails.extend(
            index
                .accounts
                .into_iter()
                .map(|meta| account_key(&meta.email)),
        );
    }
    if let Ok(Some(vault)) = read_legacy_vault() {
        emails.extend(
            vault
                .accounts
                .into_iter()
                .map(|account| account_key(&account.email)),
        );
    }

    let mut removed = 0;
    for email in emails {
        remove_keyring_entry(&account_user(&email), &mut removed, &mut warnings);
    }
    remove_keyring_entry(INDEX_USER, &mut removed, &mut warnings);
    remove_keyring_entry(LEGACY_VAULT_USER, &mut removed, &mut warnings);

    PurgeOutcome { removed, warnings }
}

/// Bring an older config up to the current schema.
///
/// Before 1.3.1 `skip_onboarding` was an opt-in field that defaulted to
/// false, so existing files store `false` even though the user never chose it.
/// The new default is on; treat files without a schema version as legacy and
/// preserve explicit opt-outs only once they carry `config_version`.
fn migrate_config(cfg: &mut Config) -> bool {
    if cfg.config_version >= CONFIG_VERSION {
        return false;
    }
    cfg.skip_onboarding = true;
    cfg.config_version = CONFIG_VERSION;
    true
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
    let migrated = migrate_config(&mut cfg);
    if !path.exists() {
        save_config(&cfg)?;
    } else if migrated {
        // A read-only config directory must not break every command. The
        // in-memory config is still migrated; only persistence is optional.
        let _ = save_config(&cfg);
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::SavedAccount;

    fn account(email: &str, label: &str, credential: Value) -> SavedAccount {
        SavedAccount {
            email: email.into(),
            name: None,
            label: label.into(),
            credential,
            added_at: String::new(),
            last_used_at: None,
            order: 0,
        }
    }

    #[test]
    fn legacy_config_migrates_to_onboarding_by_default() {
        let mut cfg: Config = serde_json::from_value(json!({
            "skip_onboarding": false
        }))
        .unwrap();
        assert_eq!(cfg.config_version, 0);
        assert!(migrate_config(&mut cfg));
        assert!(cfg.skip_onboarding);
        assert_eq!(cfg.config_version, CONFIG_VERSION);

        cfg.skip_onboarding = false;
        assert!(!migrate_config(&mut cfg));
        assert!(!cfg.skip_onboarding);
    }

    #[test]
    fn keyring_user_is_stable_and_case_insensitive() {
        assert_eq!(
            account_user("Alice@Work.Example"),
            "account:alice@work.example"
        );
        assert_eq!(
            account_user("alice@work.example"),
            "account:alice@work.example"
        );
    }

    #[test]
    fn credential_hash_changes_with_the_token() {
        let first = Credential::from_value(json!({"token": {"access_token": "a"}})).unwrap();
        let second = Credential::from_value(json!({"token": {"access_token": "b"}})).unwrap();
        assert!(credential_sha(&first).is_some());
        assert_ne!(credential_sha(&first), credential_sha(&second));
    }

    #[test]
    fn rejects_a_credential_saved_under_the_wrong_email() {
        let mut credential = Credential::from_value(json!({"token": {}})).unwrap();
        credential.set_email("bob@work.example");
        let vault = Vault {
            version: 1,
            accounts: vec![account("alice@home.example", "alice", credential.value)],
        };
        let error = validate_identity(&vault).unwrap_err().to_string();
        assert!(error.contains("refusing to store"), "{error}");
    }

    #[test]
    fn index_backup_roundtrips_without_credentials() {
        let index = VaultIndex {
            version: INDEX_VERSION,
            accounts: vec![AccountMeta {
                email: "alice@home.example".into(),
                name: Some("Alice".into()),
                label: "alice".into(),
                added_at: "2025-01-01T00:00:00Z".into(),
                last_used_at: None,
                order: 0,
                credential_sha256: Some("a".repeat(64)),
            }],
        };
        let text = serde_json::to_string(&index).unwrap();
        assert!(!text.contains("access_token"));
        assert_eq!(serde_json::from_str::<VaultIndex>(&text).unwrap(), index);
    }

    #[test]
    fn legacy_migration_drops_duplicates_and_quarantines_mismatches() {
        let mut alice = Credential::from_value(json!({"token": {}})).unwrap();
        alice.set_email("alice@home.example");
        let mut bob = Credential::from_value(json!({"token": {}})).unwrap();
        bob.set_email("bob@work.example");
        let vault = Vault {
            version: 1,
            accounts: vec![
                account("alice@home.example", "", alice.value),
                account("ALICE@home.example", "duplicate", json!({"token": {}})),
                account("carol@work.example", "carol", bob.value),
            ],
        };
        let sanitized = sanitize_legacy(vault);
        assert_eq!(sanitized.accounts.len(), 2);
        assert_eq!(sanitized.accounts[0].display_label(), "alice");
        assert_eq!(sanitized.accounts[1].credential, json!({}));
        assert!(sanitized.accounts[1].credential().is_err());
    }
}
