use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

use crate::model::{
    CONFIG_VERSION, Config, Credential, STATE_VERSION, State, Vault, normalize_email,
};
use crate::util;

pub const ACTIVE_SERVICE: &str = "gemini";
#[cfg(windows)]
pub const ACTIVE_USER: &str = "antigravity-unified";
#[cfg(unix)]
pub const ACTIVE_USER: &str = "antigravity";
pub const VAULT_SERVICE: &str = "agswitch";
/// The pre-1.2 single-blob entry holding every credential. Read once during
/// migration, then deleted so removed/rotated tokens do not linger.
pub const LEGACY_VAULT_USER: &str = "vault";
const ACCOUNT_USER_PREFIX: &str = "account:";
/// Small metadata backup, so losing `accounts.json` does not hide or orphan
/// per-account keyring entries. Credentials are not stored here.
const INDEX_USER: &str = "index";
const INDEX_VERSION: u32 = 2;

/// Lightweight Linux Secret Service backend using `libsecret-1.so.0` via
/// `dlopen` (zero build-time C linkage) with `secret-tool` CLI fallback.
///
/// Uses the exact same attributes (`service`, `username`), default collection,
/// and `keyring:{user}@{service}` label as `keyring = "4"` so existing entries
/// remain 100% readable and writable without migration.
#[cfg(unix)]
mod secret_store {
    use anyhow::{Context, Result, anyhow, bail};
    use std::ffi::{CStr, CString, c_char, c_int, c_void};
    use std::io::Write;
    use std::process::{Command, Stdio};
    use std::ptr;
    use std::sync::OnceLock;

    const SECRET_SCHEMA_DONT_MATCH_NAME: c_int = 1 << 1;
    const SECRET_SCHEMA_ATTRIBUTE_STRING: c_int = 0;

    #[repr(C)]
    struct GError {
        domain: u32,
        code: c_int,
        message: *const c_char,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct SecretSchemaAttribute {
        name: *const c_char,
        attr_type: c_int,
    }

    #[repr(C)]
    struct SecretSchema {
        name: *const c_char,
        flags: c_int,
        attributes: [SecretSchemaAttribute; 32],
        reserved: c_int,
        reserved1: *mut c_void,
        reserved2: *mut c_void,
        reserved3: *mut c_void,
        reserved4: *mut c_void,
        reserved5: *mut c_void,
        reserved6: *mut c_void,
        reserved7: *mut c_void,
    }

    // SAFETY: The pointers inside `SCHEMA` point exclusively to `'static`
    // C string literals or null and are never mutated.
    unsafe impl Send for SecretSchema {}
    unsafe impl Sync for SecretSchema {}

    type LookupFn = unsafe extern "C" fn(
        *const SecretSchema,
        *mut c_void,
        *mut *mut GError,
        ...
    ) -> *mut c_char;
    type StoreFn = unsafe extern "C" fn(
        *const SecretSchema,
        *const c_char,
        *const c_char,
        *const c_char,
        *mut c_void,
        *mut *mut GError,
        ...
    ) -> c_int;
    type ClearFn =
        unsafe extern "C" fn(*const SecretSchema, *mut c_void, *mut *mut GError, ...) -> c_int;
    type FreePasswordFn = unsafe extern "C" fn(*mut c_char);
    type FreeErrorFn = unsafe extern "C" fn(*mut GError);

    struct LibSecret {
        lookup: LookupFn,
        store: StoreFn,
        clear: ClearFn,
        free_password: FreePasswordFn,
        free_error: FreeErrorFn,
    }

    fn schema() -> &'static SecretSchema {
        static SCHEMA: OnceLock<SecretSchema> = OnceLock::new();
        SCHEMA.get_or_init(|| {
            let mut attributes = [SecretSchemaAttribute {
                name: ptr::null(),
                attr_type: 0,
            }; 32];
            attributes[0] = SecretSchemaAttribute {
                name: c"service".as_ptr(),
                attr_type: SECRET_SCHEMA_ATTRIBUTE_STRING,
            };
            attributes[1] = SecretSchemaAttribute {
                name: c"username".as_ptr(),
                attr_type: SECRET_SCHEMA_ATTRIBUTE_STRING,
            };
            SecretSchema {
                name: c"org.freedesktop.Secret.Generic".as_ptr(),
                flags: SECRET_SCHEMA_DONT_MATCH_NAME,
                attributes,
                reserved: 0,
                reserved1: ptr::null_mut(),
                reserved2: ptr::null_mut(),
                reserved3: ptr::null_mut(),
                reserved4: ptr::null_mut(),
                reserved5: ptr::null_mut(),
                reserved6: ptr::null_mut(),
                reserved7: ptr::null_mut(),
            }
        })
    }

    fn libsecret() -> Option<&'static LibSecret> {
        static LIB: OnceLock<Option<LibSecret>> = OnceLock::new();
        LIB.get_or_init(|| unsafe {
            let handle = libc::dlopen(
                c"libsecret-1.so.0".as_ptr(),
                libc::RTLD_LAZY | libc::RTLD_LOCAL,
            );
            if handle.is_null() {
                return None;
            }
            let lookup = libc::dlsym(handle, c"secret_password_lookup_sync".as_ptr());
            let store = libc::dlsym(handle, c"secret_password_store_sync".as_ptr());
            let clear = libc::dlsym(handle, c"secret_password_clear_sync".as_ptr());
            let free_password = libc::dlsym(handle, c"secret_password_free".as_ptr());
            let free_error = libc::dlsym(handle, c"g_error_free".as_ptr());
            if lookup.is_null()
                || store.is_null()
                || clear.is_null()
                || free_password.is_null()
                || free_error.is_null()
            {
                return None;
            }
            Some(LibSecret {
                lookup: std::mem::transmute::<*mut c_void, LookupFn>(lookup),
                store: std::mem::transmute::<*mut c_void, StoreFn>(store),
                clear: std::mem::transmute::<*mut c_void, ClearFn>(clear),
                free_password: std::mem::transmute::<*mut c_void, FreePasswordFn>(free_password),
                free_error: std::mem::transmute::<*mut c_void, FreeErrorFn>(free_error),
            })
        })
        .as_ref()
    }

    unsafe fn take_gerror(lib: &LibSecret, err: *mut GError) -> anyhow::Error {
        let msg = unsafe {
            if !err.is_null() && !(*err).message.is_null() {
                CStr::from_ptr((*err).message)
                    .to_string_lossy()
                    .into_owned()
            } else {
                "unknown Secret Service error".into()
            }
        };
        if !err.is_null() {
            unsafe { (lib.free_error)(err) };
        }
        anyhow!("{msg}")
    }

    pub fn get(service: &str, user: &str) -> Result<Option<String>> {
        if let Some(lib) = libsecret() {
            let c_service = CString::new(service)?;
            let c_user = CString::new(user)?;
            let mut err: *mut GError = ptr::null_mut();
            let secret = unsafe {
                (lib.lookup)(
                    schema(),
                    ptr::null_mut(),
                    &mut err,
                    c"service".as_ptr(),
                    c_service.as_ptr(),
                    c"username".as_ptr(),
                    c_user.as_ptr(),
                    ptr::null::<c_char>(),
                )
            };
            if !err.is_null() {
                return Err(unsafe { take_gerror(lib, err) });
            }
            if secret.is_null() {
                return Ok(None);
            }
            let text = unsafe { CStr::from_ptr(secret).to_string_lossy().into_owned() };
            unsafe { (lib.free_password)(secret) };
            return Ok(Some(text));
        }

        let output = Command::new("secret-tool")
            .args(["lookup", "service", service, "username", user])
            .output()
            .context("neither libsecret-1.so.0 nor secret-tool is available")?;
        if output.status.success() {
            return Ok(Some(String::from_utf8_lossy(&output.stdout).into_owned()));
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        if stderr.trim().is_empty() {
            Ok(None)
        } else {
            bail!("{}", stderr.trim())
        }
    }

    pub fn set(service: &str, user: &str, password: &str) -> Result<()> {
        let label = format!("keyring:{user}@{service}");
        if let Some(lib) = libsecret() {
            let c_service = CString::new(service)?;
            let c_user = CString::new(user)?;
            let c_label = CString::new(label)?;
            let c_password = CString::new(password)?;
            let mut err: *mut GError = ptr::null_mut();
            let ok = unsafe {
                (lib.store)(
                    schema(),
                    c"default".as_ptr(),
                    c_label.as_ptr(),
                    c_password.as_ptr(),
                    ptr::null_mut(),
                    &mut err,
                    c"service".as_ptr(),
                    c_service.as_ptr(),
                    c"username".as_ptr(),
                    c_user.as_ptr(),
                    ptr::null::<c_char>(),
                )
            };
            if !err.is_null() {
                return Err(unsafe { take_gerror(lib, err) });
            }
            if ok == 0 {
                bail!("Secret Service refused to store the keyring item");
            }
            return Ok(());
        }

        let mut child = Command::new("secret-tool")
            .args([
                "store", "--label", &label, "service", service, "username", user,
            ])
            .stdin(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("neither libsecret-1.so.0 nor secret-tool is available")?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(password.as_bytes())?;
        }
        let output = child.wait_with_output()?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            bail!("secret-tool store failed: {}", stderr.trim());
        }
        Ok(())
    }

    pub fn delete(service: &str, user: &str) -> Result<()> {
        clear(service, Some(user))
    }

    #[cfg(target_os = "linux")]
    pub fn purge_vault() -> Result<()> {
        // The service attribute covers the index, legacy vault and orphaned
        // credentials even if both account indexes were lost. The running
        // Antigravity session has a different service and must survive.
        clear(super::VAULT_SERVICE, None)?;
        // libsecret can silently skip locked items. Check object paths only,
        // without reading passwords, where the GLib command is available.
        let result = Command::new("gdbus")
            .args([
                "call",
                "--session",
                "--dest",
                "org.freedesktop.secrets",
                "--object-path",
                "/org/freedesktop/secrets",
                "--method",
                "org.freedesktop.Secret.Service.SearchItems",
                &format!("{{'service':'{}'}}", super::VAULT_SERVICE),
            ])
            .output();
        match result {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
            Ok(out) if !out.status.success() => bail!("could not verify keyring cleanup"),
            Ok(out) if out.stdout.contains(&b'/') => {
                bail!("some agswitch entries remain; unlock the keyring and retry")
            }
            Ok(_) => Ok(()),
        }
    }

    fn clear(service: &str, user: Option<&str>) -> Result<()> {
        if let Some(lib) = libsecret() {
            let c_service = CString::new(service)?;
            let c_user = user.map(CString::new).transpose()?;
            let mut err: *mut GError = ptr::null_mut();
            // A null attribute name terminates libsecret's variadic list.
            unsafe {
                (lib.clear)(
                    schema(),
                    ptr::null_mut(),
                    &mut err,
                    c"service".as_ptr(),
                    c_service.as_ptr(),
                    if c_user.is_some() {
                        c"username".as_ptr()
                    } else {
                        ptr::null()
                    },
                    c_user.as_ref().map_or(ptr::null(), |name| name.as_ptr()),
                    ptr::null::<c_char>(),
                );
            }
            if !err.is_null() {
                return Err(unsafe { take_gerror(lib, err) });
            }
            return Ok(());
        }
        let mut attrs = vec!["service", service];
        if let Some(name) = user {
            attrs.extend(["username", name]);
        }
        let output = Command::new("secret-tool")
            .arg("clear")
            .args(attrs)
            .output()
            .context("neither libsecret-1.so.0 nor secret-tool is available")?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            if !stderr.trim().is_empty() || output.status.code() != Some(1) {
                bail!("secret-tool clear failed: {}", stderr.trim());
            }
        }
        Ok(())
    }
}

#[cfg(target_os = "linux")]
pub use secret_store::purge_vault;

#[cfg(windows)]
#[path = "windows_store.rs"]
mod secret_store;
pub fn read_active_credential() -> Result<Option<Credential>> {
    match secret_store::get(ACTIVE_SERVICE, ACTIVE_USER)
        .context("reading the Antigravity keyring item")?
    {
        Some(text) => Ok(Some(Credential::parse(&text).with_context(
            || "the Antigravity keyring item contains unexpected JSON",
        )?)),
        None => Ok(None),
    }
}

pub fn write_active_credential(cred: &Credential) -> Result<()> {
    secret_store::set(ACTIVE_SERVICE, ACTIVE_USER, &cred.to_text())
        .context("writing the Antigravity keyring item")
}

pub fn delete_active_credential() -> Result<()> {
    secret_store::delete(ACTIVE_SERVICE, ACTIVE_USER)
        .context("deleting the Antigravity keyring item")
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
    format!("{ACCOUNT_USER_PREFIX}{}", normalize_email(email))
}

fn account_key(email: &str) -> String {
    normalize_email(email)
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
    match secret_store::get(VAULT_SERVICE, INDEX_USER)
        .context("reading the saved-account index backup from the keyring")?
    {
        Some(text) => Ok(Some(serde_json::from_str(&text).context(
            "the saved-account index backup in the keyring is not valid JSON",
        )?)),
        None => Ok(None),
    }
}

fn write_index_backup(index: &VaultIndex) -> Result<()> {
    secret_store::set(VAULT_SERVICE, INDEX_USER, &serde_json::to_string(index)?)
        .context("writing the saved-account index backup to the keyring")
}

fn read_account_credential(email: &str) -> Result<Option<Value>> {
    match secret_store::get(VAULT_SERVICE, &account_user(email))
        .with_context(|| format!("reading the saved credential for {email}"))?
    {
        Some(text) => match serde_json::from_str::<Value>(&text) {
            Ok(value) if value.get("token").map(Value::is_object).unwrap_or(false) => {
                Ok(Some(value))
            }
            _ => Ok(None),
        },
        None => Ok(None),
    }
}

fn write_account_credential(email: &str, credential: &Credential) -> Result<()> {
    secret_store::set(VAULT_SERVICE, &account_user(email), &credential.to_text())
        .with_context(|| format!("saving the credential for {email}"))
}

fn delete_account_credential(email: &str) {
    if let Err(error) = secret_store::delete(VAULT_SERVICE, &account_user(email)) {
        eprintln!("warning: could not delete the saved credential for {email}: {error}");
    }
}

/// Quarantine a corrupt local file (best effort) so recovery can proceed
/// without destroying the evidence.
fn quarantine_file(path: &std::path::Path) {
    let stamp = util::now_ts();
    let target = path.with_extension(format!("corrupt-{stamp}"));
    let _ = std::fs::rename(path, &target);
}

/// Read the index, recovering from corruption and loss via the keyring
/// backup. A corrupt `accounts.json` no longer bricks every command while a
/// valid backup exists.
fn read_index_recovering() -> Result<Option<VaultIndex>> {
    match read_index() {
        Ok(index) => Ok(index),
        Err(error) => {
            quarantine_file(&util::accounts_path());
            match read_index_backup()? {
                Some(index) => {
                    util::write_json(&util::accounts_path(), &index)?;
                    // Loss is recoverable now; keep the original error visible
                    // in logs but do not fail the command.
                    eprintln!(
                        "warning: {} was corrupt and has been restored from the keyring backup ({error})",
                        util::accounts_path().display()
                    );
                    Ok(Some(index))
                }
                None => Err(error),
            }
        }
    }
}

pub fn read_metadata() -> Result<Vault> {
    // Metadata-only read used by offline/listing paths: a missing index is
    // an empty vault here (the `--cached` contract is "no keyring"), while
    // corruption still recovers via quarantine + backup. Full recovery from
    // a missing index happens in the locked vault paths.
    match read_index_recovering()? {
        Some(index) => metadata_from_index(index),
        None => metadata_from_index(VaultIndex::default()),
    }
}

/// Resolve the selection from the full, ordered index under the switch lock.
/// Only recovery and migration need the complete vault.
pub fn switch_metadata_locked() -> Result<Vault> {
    match read_index_recovering()? {
        Some(index) => metadata_from_index(index),
        None => read_vault_locked(),
    }
}

/// Preserve the full index and its numbering, but only unlock the requested
/// credentials. write_vault_locked retains hashes for unloaded entries.
pub fn load_refresh_accounts(vault: &mut Vault, emails: &[String]) -> Result<()> {
    for email in emails {
        let account = vault
            .find_email_mut(email)
            .with_context(|| format!("{email} is no longer saved"))?;
        if account.credential.is_null() {
            account.credential = read_account_credential(email)?.unwrap_or_else(|| json!({}));
        }
    }
    Ok(())
}

pub fn load_switch_accounts(vault: &mut Vault, target: usize, active: Option<&str>) -> Result<()> {
    load_selected(vault, target, active, read_account_credential)
}

fn load_selected(
    vault: &mut Vault,
    target: usize,
    active: Option<&str>,
    mut read: impl FnMut(&str) -> Result<Option<Value>>,
) -> Result<()> {
    for (i, account) in vault.accounts.iter_mut().enumerate() {
        if account.credential.is_null()
            && (i == target
                || active.is_some_and(|email| email.eq_ignore_ascii_case(&account.email)))
        {
            account.credential = read(&account.email)?.unwrap_or_else(|| json!({}));
        }
    }
    Ok(())
}

fn vault_from_index(index: VaultIndex) -> Result<Vault> {
    let mut vault = metadata_from_index(index)?;
    for account in &mut vault.accounts {
        account.credential = read_account_credential(&account.email)?.unwrap_or_else(|| json!({}));
    }
    Ok(vault)
}

fn metadata_from_index(index: VaultIndex) -> Result<Vault> {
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
        vault.accounts.push(crate::model::SavedAccount {
            email: meta.email,
            name: meta.name,
            credential: Value::Null,
            added_at: meta.added_at,
            last_used_at: meta.last_used_at,
            order: meta.order,
        });
    }
    vault.sort();
    Ok(vault)
}

fn read_legacy_vault() -> Result<Option<Vault>> {
    match secret_store::get(VAULT_SERVICE, LEGACY_VAULT_USER)
        .context("reading the legacy agswitch vault from the keyring")?
    {
        Some(text) => {
            let mut vault: Vault = serde_json::from_str(&text)
                .context("the legacy agswitch vault in the keyring is not valid JSON")?;
            vault.sort();
            Ok(Some(vault))
        }
        None => Ok(None),
    }
}

fn sanitize_legacy(mut vault: Vault) -> Vault {
    // Deduplicate by normalized email. If the first copy was quarantined
    // (identity mismatch) but a later duplicate is valid, prefer the valid
    // copy instead of discarding it behind the broken first one.
    let mut order: Vec<String> = Vec::new();
    let mut by_key: BTreeMap<String, crate::model::SavedAccount> = BTreeMap::new();
    for mut account in std::mem::take(&mut vault.accounts) {
        let key = account_key(&account.email);
        if key.is_empty() {
            continue;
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
        match by_key.get(&key) {
            None => {
                order.push(key.clone());
                by_key.insert(key, account);
            }
            Some(existing) => {
                let existing_valid = existing
                    .credential()
                    .map(|credential| credential.belongs_to(&existing.email))
                    .unwrap_or(false);
                if !existing_valid && valid {
                    by_key.insert(key, account);
                }
            }
        }
    }
    let mut out = vault;
    out.accounts = order
        .into_iter()
        .filter_map(|key| by_key.remove(&key))
        .collect();
    out
}

/// Read the vault while the caller already holds the store lock.
pub fn read_vault_locked() -> Result<Vault> {
    util::ensure_layout()?;
    if let Some(index) = read_index_recovering()? {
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
    // Persist the new layout, then delete the legacy all-credentials blob so
    // removed or rotated tokens do not remain recoverable indefinitely.
    write_vault_locked(&vault)?;
    if let Err(error) = secret_store::delete(VAULT_SERVICE, LEGACY_VAULT_USER) {
        eprintln!("warning: could not delete the legacy vault entry: {error}");
    }
    Ok(vault)
}

/// Read the vault without holding the store lock. This is safe because the
/// index and credentials are replaced atomically; only first-run migration
/// takes the lock.
pub fn read_vault() -> Result<Vault> {
    util::ensure_layout()?;
    // Fast path only for a cleanly-parsing index; corruption or absence goes
    // through the locked recovery/migration path.
    if let Ok(Some(index)) = read_index() {
        return vault_from_index(index);
    }
    let _lock = util::lock_exclusive()?;
    read_vault_locked()
}

/// True when the keyring entry for `email` exists and hashes to `hash`.
/// The index hash alone must not be trusted: an externally deleted entry
/// would otherwise stay missing forever ("unchanged" on every write).
fn keyring_matches(email: &str, hash: &str) -> bool {
    match read_account_credential(email) {
        Ok(Some(value)) => Credential::from_value(value)
            .ok()
            .and_then(|credential| credential_sha(&credential))
            .is_some_and(|actual| actual == hash),
        _ => false,
    }
}

/// Persist the vault. Callers must hold the store lock (`update_vault`, or an
/// explicit `lock_exclusive` as in switch/refresh/remove).
pub(crate) fn write_vault_locked(vault: &Vault) -> Result<()> {
    util::ensure_layout()?;
    validate_identity(vault)?;
    let previous = read_index_recovering()?.unwrap_or_default();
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
            let index_unchanged = previous_hashes
                .get(&key)
                .and_then(|value| value.as_ref())
                .map(|previous| previous == hash)
                .unwrap_or(false);
            // Verify against the real keyring entry, not just the index, so a
            // deleted/corrupted entry is restored instead of masked forever.
            if !index_unchanged || !keyring_matches(&account.email, hash) {
                write_account_credential(&account.email, credential)?;
            }
        }
        accounts.push(AccountMeta {
            email: account.email.clone(),
            name: account.name.clone(),
            added_at: account.added_at.clone(),
            last_used_at: account.last_used_at.clone(),
            order: account.order,
            // Preserve hashes for unrelated accounts skipped during switching
            // and for credentials that could not be read.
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
        // refresh or switch, but it must not be silent either — the backup is
        // the only recovery path if this file is later lost.
        if let Err(error) = write_index_backup(&index) {
            eprintln!("warning: could not update the keyring index backup: {error}");
        }
    }

    for key in previous_hashes.keys() {
        if !current.contains(key) {
            delete_account_credential(key);
        }
    }
    Ok(())
}

/// Commit an append-only import under the switch lock. Credentials are
/// written before the index, so undo new entries if a later write fails.
/// An orphaned credential may be the only surviving copy of a login.
pub fn write_import_locked(vault: &Vault, added: usize) -> Result<()> {
    let new = &vault.accounts[vault.accounts.len() - added..];
    for account in new {
        if secret_store::get(VAULT_SERVICE, &account_user(&account.email))?.is_some() {
            bail!(
                "unindexed credential for {} already exists; refusing to overwrite it",
                account.email
            );
        }
    }
    if let Err(error) = write_vault_locked(vault) {
        for account in new {
            delete_account_credential(&account.email);
        }
        return Err(error);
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
    let state = util::read_json::<State>(&util::state_path())?.unwrap_or_default();
    if state.version > STATE_VERSION {
        bail!(
            "the quota cache was created by a newer ag (version {}); upgrade ag or delete {}",
            state.version,
            util::state_path().display()
        );
    }
    Ok(state)
}

pub fn save_state(state: &State) -> Result<()> {
    let mut stamped = state.clone();
    stamped.version = STATE_VERSION;
    // Skip the rewrite (and fsync) when nothing changed; refreshes re-save
    // the state on every run.
    if let Ok(existing) = std::fs::read(util::state_path())
        && let Ok(bytes) = serde_json::to_vec_pretty(&stamped)
        && existing == bytes
    {
        return Ok(());
    }
    util::write_json(&util::state_path(), &stamped)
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
    let now = util::now_ts();
    let cutoff = now.saturating_sub(60);
    // Future timestamps indicate corruption (or a backwards clock jump);
    // treat them as stale except for small clock skew.
    log.kills
        .iter()
        .copied()
        .filter(|t| *t >= cutoff && *t <= now.saturating_add(300))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::SavedAccount;

    fn account(email: &str, credential: Value) -> SavedAccount {
        SavedAccount {
            email: email.into(),
            name: None,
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
            accounts: vec![account("alice@home.example", credential.value)],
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
                account("alice@home.example", alice.value),
                account("ALICE@home.example", json!({"token": {}})),
                account("carol@work.example", bob.value),
            ],
        };
        let sanitized = sanitize_legacy(vault);
        assert_eq!(sanitized.accounts.len(), 2);
        assert_eq!(sanitized.accounts[0].email, "alice@home.example");
        assert_eq!(sanitized.accounts[1].credential, json!({}));
        assert!(sanitized.accounts[1].credential().is_err());
    }

    #[test]
    fn switching_reads_only_selected_accounts_and_keeps_the_full_index() {
        let mut vault = Vault::default();
        for name in ["active@test.dev", "other@test.dev", "target@test.dev"] {
            vault.upsert(account(name, Value::Null));
        }
        let mut reads = Vec::new();
        load_selected(&mut vault, 2, Some("ACTIVE@test.dev"), |email| {
            reads.push(email.to_string());
            Ok(Some(json!({"token":{},"id_token_email":email})))
        })
        .unwrap();
        assert_eq!(reads, ["active@test.dev", "target@test.dev"]);
        assert_eq!(vault.accounts.len(), 3);
        assert!(vault.accounts[1].credential.is_null());
        assert_eq!(
            vault.accounts[2].credential().unwrap().email().as_deref(),
            Some("target@test.dev")
        );
        load_selected(&mut vault, 2, Some("active@test.dev"), |_| {
            panic!("already loaded")
        })
        .unwrap();
    }
}
