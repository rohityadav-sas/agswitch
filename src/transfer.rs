//! Portable, passphrase-protected snapshots of ag's saved accounts only.
use crate::{
    model::{SavedAccount, Vault, normalize_email},
    store, util,
};
use anyhow::{Context, Result, ensure};
use orion::{aead, kdf};
use std::{
    collections::HashSet,
    fs::{File, OpenOptions},
    io::{Read, Write},
    path::Path,
};
use zeroize::Zeroizing;

pub const EXPORT_HELP: &str = "\
Save all saved accounts to an encrypted file.

Usage: ag export [FILE]

Defaults to ag-accounts.agx. Existing files are never overwritten.
Choose a strong passphrase when prompted. Keep it separate from the file.";

pub const IMPORT_HELP: &str = "\
Merge an encrypted ag backup into your saved accounts.

Usage: ag import [FILE]

Defaults to ag-accounts.agx. Existing accounts and the active session stay
unchanged. Import only backups you created and trust.";

// Version 1: magic, 16-byte salt, Orion XChaCha20-Poly1305 sealed message.
// Never accept attacker-selected Argon2 costs from the file.
const MAGIC: &[u8] = b"AGSWITCH\x01";
const SALT_LEN: usize = 16;
const MAX_BYTES: usize = 16 * 1024 * 1024;

fn key(password: &str, salt: &kdf::Salt) -> Result<aead::SecretKey> {
    let password = kdf::Password::try_from(password.as_bytes())?;
    let cost = kdf::CostParams::new(3, 64 * 1024, 1)?;
    Ok(kdf::derive_key(&password, salt, &cost, 32)?)
}

fn seal(accounts: &[SavedAccount], password: &str) -> Result<Vec<u8>> {
    let plain = Zeroizing::new(serde_json::to_vec(accounts)?);
    let salt = kdf::Salt::generate()?;
    let sealed = aead::seal(&key(password, &salt)?, &plain)?;
    let bytes = [MAGIC, salt.as_ref(), &sealed].concat();
    ensure!(bytes.len() <= MAX_BYTES, "backup exceeds 16 MiB");
    Ok(bytes)
}

fn split(bytes: &[u8]) -> Result<(&[u8], &[u8])> {
    bytes
        .strip_prefix(MAGIC)
        .and_then(|body| body.split_at_checked(SALT_LEN))
        .filter(|(_, body)| body.len() > 40)
        .context("invalid, truncated or unsupported ag backup")
}

fn open(bytes: &[u8], password: &str) -> Result<Vec<SavedAccount>> {
    let (salt, sealed) = split(bytes)?;
    let key = key(password, &kdf::Salt::try_from(salt)?)?;
    let plain =
        Zeroizing::new(aead::open(&key, sealed).context("wrong passphrase or damaged backup")?);
    let accounts: Vec<SavedAccount> = serde_json::from_slice(&plain)
        .map_err(|_| anyhow::anyhow!("invalid account data in backup"))?;
    validate(&accounts)?;
    Ok(accounts)
}

fn validate(accounts: &[SavedAccount]) -> Result<()> {
    ensure!(!accounts.is_empty(), "no saved accounts to transfer");
    let mut seen = HashSet::new();
    for (i, a) in accounts.iter().enumerate() {
        let email = normalize_email(&a.email);
        ensure!(
            email.contains('@')
                && email == a.email.to_ascii_lowercase()
                && !email.chars().any(char::is_control)
                && seen.insert(email),
            "invalid or duplicate address at account {}",
            i + 1
        );
        let c = a.credential().with_context(|| {
            format!(
                "missing credential for account {}. Sign in again with ag add",
                i + 1
            )
        })?;
        ensure!(
            c.belongs_to(&a.email) && c.refresh_token().is_some_and(|s| !s.trim().is_empty()),
            "account {} has a mismatched or missing refresh credential. Sign in again with ag add",
            i + 1
        );
    }
    Ok(())
}

fn prompt(label: &str) -> Result<Zeroizing<String>> {
    let text = Zeroizing::new(
        rpassword::prompt_password(label)
            .context("enter the passphrase in an interactive terminal")?,
    );
    ensure!(!text.trim().is_empty(), "empty passphrase");
    Ok(text)
}

fn save(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(path)
        .with_context(|| format!("creating {}", path.display()))?;
    if let Err(e) = file.write_all(bytes).and_then(|_| file.sync_all()) {
        drop(file);
        let _ = std::fs::remove_file(path);
        return Err(e.into());
    }
    Ok(())
}

pub fn export(path: &Path) -> Result<()> {
    ensure!(
        !path.try_exists()?,
        "{} already exists, choose another filename",
        path.display()
    );
    let vault = {
        let _lock = util::lock_exclusive()?;
        store::read_vault_locked()?
    };
    validate(&vault.accounts)?;
    let password = prompt("New backup passphrase (12+ characters): ")?;
    ensure!(
        password.trim().chars().count() >= 12,
        "use at least 12 characters"
    );
    let confirm = prompt("Confirm passphrase: ")?;
    ensure!(password == confirm, "passphrases do not match");
    save(path, &seal(&vault.accounts, &password)?)?;
    println!(
        "Exported {} accounts to {}. Keep the passphrase separate.",
        vault.accounts.len(),
        path.display()
    );
    Ok(())
}

fn merge(vault: &mut Vault, accounts: Vec<SavedAccount>) -> Result<usize> {
    let before = vault.accounts.len();
    let existing: HashSet<_> = vault
        .accounts
        .iter()
        .map(|a| normalize_email(&a.email))
        .collect();
    let mut order = vault.accounts.iter().map(|a| a.order).max().unwrap_or(-1);
    for mut account in accounts {
        if !existing.contains(&normalize_email(&account.email)) {
            order = order.checked_add(1).context("account order overflow")?;
            account.order = order;
            vault.accounts.push(account);
        }
    }
    Ok(vault.accounts.len() - before)
}

fn invalidate_imported(state: &mut crate::model::State, added: &[SavedAccount]) -> bool {
    let before = state.accounts.len();
    for account in added {
        state.accounts.remove(&normalize_email(&account.email));
        state.accounts.remove(&account.email.trim().to_lowercase());
    }
    state.accounts.len() != before
}

pub fn import(path: &Path) -> Result<()> {
    ensure!(
        path.metadata()
            .with_context(|| format!("opening {}", path.display()))?
            .is_file(),
        "expected a regular backup file"
    );
    let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut bytes = Vec::new();
    file.take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= MAX_BYTES, "backup exceeds 16 MiB");
    split(&bytes)?;
    let accounts = open(&bytes, &prompt("Backup passphrase: ")?)?;
    let count = accounts.len();
    let _lock = util::lock_exclusive()?;
    let mut vault = store::switch_metadata_locked()?;
    let added = merge(&mut vault, accounts)?;
    if added > 0 {
        // A restored account can still have an old quota/error cache on this
        // PC. Invalidate only new rows, leaving skipped duplicates untouched.
        let mut state = store::load_state()?;
        store::write_import_locked(&vault, added)?;
        if invalidate_imported(&mut state, &vault.accounts[vault.accounts.len() - added..]) {
            store::save_state(&state)
                .context("accounts imported, but clearing old quota data failed. Run ag -r")?;
        }
    }
    println!(
        "Imported {added} accounts. Skipped {} already saved. Active session unchanged.",
        count - added
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn account(email: &str) -> SavedAccount {
        serde_json::from_value(json!({
            "email":email, "credential":{"id_token_email":email,"token":{"refresh_token":"test"}},
            "order":9
        }))
        .unwrap()
    }

    #[test]
    fn malformed_or_mismatched_accounts_are_rejected_before_writes() {
        let a = account("one@test.invalid");
        assert!(validate(std::slice::from_ref(&a)).is_ok());
        assert!(validate(&[]).is_err());
        assert!(validate(&[a.clone(), account("ONE@test.invalid")]).is_err());
        for value in [
            json!({}),
            json!({"token":{}}),
            account("two@test.invalid").credential,
        ] {
            let mut invalid = a.clone();
            invalid.credential = value;
            assert!(validate(&[invalid]).is_err());
        }
    }

    #[test]
    fn merge_preserves_local_credentials_and_source_order() -> Result<()> {
        let mut existing = account("one@test.invalid");
        existing.credential["token"]["refresh_token"] = json!("local");
        let mut vault = Vault {
            accounts: vec![existing],
            ..Vault::default()
        };
        let incoming = vec![
            account("two@test.invalid"),
            account("ONE@test.invalid"),
            account("three@test.invalid"),
        ];
        assert_eq!(merge(&mut vault, incoming.clone())?, 2);
        let mut state = crate::model::State::default();
        state.cache_for("TWO@test.invalid").reauth_required = true;
        state.cache_for("one@test.invalid").fetched_at = Some(12);
        assert!(invalidate_imported(&mut state, &vault.accounts[1..]));
        assert!(state.get_cache("two@test.invalid").is_none());
        assert_eq!(
            state.get_cache("one@test.invalid").unwrap().fetched_at,
            Some(12)
        );
        assert_eq!(merge(&mut vault, incoming)?, 0);
        assert_eq!(
            vault.accounts[0].credential["token"]["refresh_token"],
            "local"
        );
        assert_eq!(vault.accounts[1].email, "two@test.invalid");
        assert_eq!(vault.accounts[2].order, 11);
        Ok(())
    }

    #[test]
    fn rejects_unsupported_or_incomplete_backup_headers() {
        assert!(split(b"[]").is_err());
        assert!(split(MAGIC).is_err());
        assert!(split(&[MAGIC, &[0; SALT_LEN + 40]].concat()).is_err());
        assert!(split(&[b"AGSWITCH\x02".as_slice(), &[0; 100]].concat()).is_err());
    }

    #[test]
    fn authenticated_roundtrip_rejects_modified_data() -> Result<()> {
        let a = account("one@test.invalid");
        let mut data = seal(std::slice::from_ref(&a), "example passphrase")?;
        let restored = open(&data, "example passphrase")?;
        assert_eq!(restored[0].credential, a.credential);
        *data.last_mut().unwrap() ^= 1;
        assert!(open(&data, "example passphrase").is_err());
        Ok(())
    }
}
