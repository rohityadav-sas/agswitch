use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::auth::{self, RefreshOutcome};
use crate::cdp;
use crate::history;
use crate::model::{
    AccountView, Config, Credential, ModelInfo, QuotaData, SavedAccount, State, TierData, Vault,
    ls_email, ls_name, ls_tier_name, resolve_index, suggest_label,
};
use crate::quota::{ApiClient, LsClient, QuotaError};
use crate::store;
use crate::util::{self, DaemonInfo};

pub struct AppContext {
    pub config: Config,
    pub vault: Vault,
    pub state: State,
    pub active: Option<Credential>,
    pub active_email: Option<String>,
    pub daemon: Option<DaemonInfo>,
}

#[derive(Debug)]
pub struct RefreshOutput {
    pub views: Vec<AccountView>,
    pub vault: Vault,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct SwitchOutcome {
    pub email: String,
    pub label: String,
    pub restarted: bool,
    pub hot_swap: bool,
    pub ui_reloaded: bool,
    pub app_was_running: bool,
    pub already_active: bool,
    /// Whether this switch should show the one-time onboarding notice.
    pub onboarding_notice: bool,
    pub duration_ms: u128,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReloadMode {
    Window,
    LanguageServer,
}

#[derive(Debug, Clone)]
pub struct ReloadOutcome {
    pub mode: ReloadMode,
    pub email: Option<String>,
    pub label: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DoctorLevel {
    Good,
    Warn,
    Bad,
    Info,
}

#[derive(Debug, Clone)]
pub struct DoctorLine {
    pub level: DoctorLevel,
    pub title: String,
    pub detail: String,
}

impl DoctorLine {
    pub fn new(level: DoctorLevel, title: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            level,
            title: title.into(),
            detail: detail.into(),
        }
    }
}

/// Choose the identity to show for the active keyring credential.
///
/// The credential's own e-mail wins. The language server is only a fallback
/// when the credential has no embedded address, and a disagreement is
/// reported so callers never save one account's tokens under another's e-mail.
fn active_identity(
    credential_email: Option<String>,
    reported_email: Option<String>,
    last_active: Option<String>,
) -> (Option<String>, bool) {
    let mismatch = match (&credential_email, &reported_email) {
        (Some(credential), Some(reported)) => !credential.eq_ignore_ascii_case(reported),
        _ => false,
    };
    (
        credential_email.or(reported_email).or(last_active),
        mismatch,
    )
}

pub fn load_context() -> Result<AppContext> {
    util::ensure_layout()?;
    let config = store::load_config()?;
    let mut vault = store::read_vault()?;
    let mut state = store::load_state()?;
    let active = store::read_active_credential()?;
    let daemon = util::current_daemon();
    let credential_email = active.as_ref().and_then(|c| c.email());
    let mut ls_status: Option<Value> = None;

    if active.is_some()
        && let Some(d) = &daemon
        && let Ok(client) = LsClient::new(d)
        && let Ok(status) = client.get_user_status()
    {
        ls_status = Some(status);
    }
    let reported_email = ls_status.as_ref().and_then(ls_email);
    // Display the keyring credential's account when we know it. The language
    // server can lag behind a switch and must never supply the identity that
    // the credential is saved under.
    let (active_email, identity_mismatch) = active_identity(
        credential_email.clone(),
        reported_email,
        state.last_active.clone(),
    );

    if let (Some(cred), Some(email)) = (&active, &credential_email)
        && !identity_mismatch
    {
        let ls_name = ls_status.as_ref().and_then(ls_name);
        let existing = vault.find_email(email);
        let vault_expiry = existing
            .and_then(|a| a.credential().ok())
            .and_then(|c| c.expires_at());
        let keyring_is_newer = match vault_expiry {
            Some(vault_exp) => cred.expires_at().map(|k| k > vault_exp).unwrap_or(false),
            None => true,
        };
        let needs = match existing {
            None => true,
            Some(a) => {
                (keyring_is_newer && a.credential != cred.value)
                    || (a.name.is_none() && ls_name.is_some())
            }
        };
        if needs {
            let email = email.clone();
            let credential = cred.clone();
            let (_, updated) = store::update_vault(|vault| {
                let existing = vault.find_email(&email).cloned();
                let vault_expiry = existing
                    .as_ref()
                    .and_then(|a| a.credential().ok())
                    .and_then(|c| c.expires_at());
                let keyring_is_newer = match vault_expiry {
                    Some(vault_exp) => credential
                        .expires_at()
                        .map(|keyring_exp| keyring_exp > vault_exp)
                        .unwrap_or(false),
                    None => true,
                };
                let needs = match &existing {
                    None => true,
                    Some(a) => {
                        (keyring_is_newer && a.credential != credential.value)
                            || (a.name.is_none() && ls_name.is_some())
                    }
                };
                if needs {
                    let mut account = SavedAccount {
                        email: email.clone(),
                        name: ls_name.clone(),
                        label: existing
                            .as_ref()
                            .map(|a| a.label.clone())
                            .filter(|label| !label.trim().is_empty())
                            .unwrap_or_else(|| suggest_label(&email)),
                        credential: credential.value.clone(),
                        added_at: util::now_rfc3339(),
                        last_used_at: None,
                        order: existing.as_ref().map(|a| a.order).unwrap_or(i64::MAX),
                    };
                    if let Some(previous) = &existing {
                        account.added_at = previous.added_at.clone();
                        account.last_used_at = previous.last_used_at.clone();
                        account.order = previous.order;
                    }
                    vault.upsert(account);
                }
                Ok(())
            })?;
            vault = updated;
        }
    }

    if let Some(email) = &active_email {
        state.last_active = Some(email.clone());
    }

    Ok(AppContext {
        config,
        vault,
        state,
        active,
        active_email,
        daemon,
    })
}

pub fn cached_views(ctx: &AppContext) -> Vec<AccountView> {
    views_from(
        &ctx.vault,
        &ctx.state,
        ctx.active_email.as_deref(),
        ctx.active.as_ref(),
    )
}

fn views_from(
    vault: &Vault,
    state: &State,
    active_email: Option<&str>,
    active: Option<&Credential>,
) -> Vec<AccountView> {
    let mut out = Vec::new();
    for account in &vault.accounts {
        let cache = state.get_cache(&account.email);
        let is_active = active_email
            .map(|e| e.eq_ignore_ascii_case(&account.email))
            .unwrap_or(false);
        let active_cred = if is_active { active } else { None };
        let credential = account.credential().ok();
        let credential_invalid = credential.is_none();
        let token_expires_at = credential
            .as_ref()
            .and_then(|c| c.expires_at())
            .map(|d| d.timestamp())
            .or_else(|| {
                active_cred
                    .and_then(|c| c.expires_at())
                    .map(|d| d.timestamp())
            })
            .or_else(|| cache.and_then(|c| c.token_expires_at));
        let refresh_token_present = credential
            .as_ref()
            .and_then(|c| c.refresh_token().map(str::to_string))
            .is_some();
        out.push(AccountView {
            number: out.len() + 1,
            email: account.email.clone(),
            label: account.display_label(),
            name: account
                .name
                .clone()
                .or_else(|| cache.and_then(|c| c.user_name.clone())),
            active: is_active,
            saved: true,
            tier: cache.and_then(|c| c.tier.clone()),
            quota: cache.and_then(|c| c.quota.clone()),
            models: cache.and_then(|c| c.models.clone()),
            credits: cache.and_then(|c| c.credits.clone()),
            fetched_at: cache.and_then(|c| c.fetched_at),
            error: if credential_invalid {
                Some("saved credential is missing or invalid".into())
            } else {
                cache.and_then(|c| c.last_error.clone())
            },
            reauth_required: credential_invalid
                || cache.map(|c| c.reauth_required).unwrap_or(false),
            token_expires_at,
            refresh_token_present,
            plan_name: cache.and_then(|c| c.plan_name.clone()),
        });
    }
    out
}

struct Job {
    email: String,
    credential: Credential,
    cached_tier: Option<TierData>,
    tier_fetched_at: Option<i64>,
}

struct AccountFetch {
    credential: Credential,
    credential_valid: bool,
    name: Option<String>,
    tier: Option<TierData>,
    tier_fetched_at: Option<i64>,
    quota: Option<QuotaData>,
    models: Option<Vec<ModelInfo>>,
    credits: Option<crate::model::Credits>,
    plan_name: Option<String>,
    error: Option<String>,
    reauth: bool,
    token_expires_at: Option<i64>,
    fetched_at: Option<i64>,
}

fn refresh_one(job: Job, config: &Config, api: &ApiClient, include_models: bool) -> AccountFetch {
    let original_credential = job.credential.clone();
    let mut cred = job.credential;
    let mut error = None;
    let mut reauth = false;
    let mut name = None;
    let now = util::now_ts();

    match auth::ensure_fresh(&mut cred, config) {
        RefreshOutcome::StillValid => {}
        RefreshOutcome::Refreshed(t) => {
            if let Some(idt) = t.id_token.as_deref()
                && let Some(claims) = crate::model::decode_jwt_payload(idt)
            {
                name = claims
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::to_string);
            }
        }
        RefreshOutcome::ReauthRequired(msg) => {
            reauth = true;
            error = Some(format!("sign-in required: {msg}"));
        }
        RefreshOutcome::Error(msg) => {
            error = Some(msg);
        }
    }
    let mut credential_valid = cred.belongs_to(&job.email);
    if !credential_valid {
        error = Some(format!(
            "saved credential belongs to {}, not {}",
            cred.email().unwrap_or_else(|| "another account".into()),
            job.email
        ));
        name = None;
    }
    let mut token_expires_at = cred.expires_at().map(|d| d.timestamp());

    let mut tier = job.cached_tier.clone();
    let mut tier_fetched_at = job.tier_fetched_at;
    let needs_tier = tier.is_none() || tier_fetched_at.map(|ts| now - ts > 600).unwrap_or(true);
    if needs_tier && !reauth && credential_valid {
        match api.load_code_assist(&cred) {
            Ok(v) => {
                let t = TierData::from_load_code_assist(&v);
                if !t.name.is_empty() {
                    tier = Some(t);
                    tier_fetched_at = Some(now);
                }
            }
            Err(e) => {
                if error.is_none() {
                    error = Some(format!("could not read plan: {e}"));
                }
            }
        }
    }

    let project = tier.as_ref().and_then(|t| t.project.clone());
    let mut quota = None;
    let mut models = None;
    if !reauth && credential_valid {
        match api.quota(&cred, project.as_deref()) {
            Ok(q) => {
                quota = Some(q);
                error = None;
            }
            Err(QuotaError::Unauthorized) => {
                if let Some(rt) = cred.refresh_token().map(str::to_string) {
                    match auth::refresh_token(config, &rt) {
                        RefreshOutcome::Refreshed(t) => {
                            cred.set_tokens(
                                &t.access_token,
                                t.expires_in,
                                t.refresh_token.as_deref(),
                                t.id_token.as_deref(),
                            );
                            token_expires_at = cred.expires_at().map(|d| d.timestamp());
                            credential_valid = cred.belongs_to(&job.email);
                            if !credential_valid {
                                error = Some(format!(
                                    "refreshed credential belongs to {}, not {}",
                                    cred.email().unwrap_or_else(|| "another account".into()),
                                    job.email
                                ));
                                name = None;
                            } else {
                                if let Some(idt) = t.id_token.as_deref()
                                    && let Some(claims) = crate::model::decode_jwt_payload(idt)
                                {
                                    name = claims
                                        .get("name")
                                        .and_then(Value::as_str)
                                        .map(str::to_string);
                                }
                                match api.quota(&cred, project.as_deref()) {
                                    Ok(q) => {
                                        quota = Some(q);
                                        error = None;
                                    }
                                    Err(e) => error = Some(e.to_string()),
                                }
                            }
                        }
                        RefreshOutcome::ReauthRequired(msg) => {
                            reauth = true;
                            error = Some(format!("sign-in required: {msg}"));
                        }
                        RefreshOutcome::Error(msg) => error = Some(msg),
                        RefreshOutcome::StillValid => {}
                    }
                } else {
                    reauth = true;
                    error = Some("access token expired and no refresh token is saved".into());
                }
            }
            Err(e) => error = Some(e.to_string()),
        }
    }

    if include_models && quota.is_some() && !reauth && credential_valid {
        match api.models(&cred, project.as_deref()) {
            Ok(m) => models = Some(m),
            Err(e) => {
                // Model data is optional; a failure here must not hide quota.
                if quota.is_none() && error.is_none() {
                    error = Some(format!("could not list models: {e}"));
                }
            }
        }
    }

    let has_quota = quota.is_some();
    AccountFetch {
        credential: if credential_valid {
            cred
        } else {
            original_credential
        },
        credential_valid,
        name,
        tier,
        tier_fetched_at,
        quota,
        models,
        credits: None,
        plan_name: None,
        error,
        reauth,
        token_expires_at,
        fetched_at: if has_quota { Some(now) } else { None },
    }
}

pub fn refresh_views(ctx: &AppContext, force: bool, include_models: bool) -> Result<RefreshOutput> {
    let config = ctx.config.clone();
    let now = util::now_ts();
    let ttl = config.cache_ttl().as_secs() as i64;

    // Snapshot for deciding what is stale and doing network work without
    // holding the vault lock. The lock is re-taken only for the merge below.
    let snapshot_vault = store::read_vault()?;
    let snapshot_state = store::load_state()?;
    let snapshot_active = store::read_active_credential()?;
    let snapshot_active_email = snapshot_active
        .as_ref()
        .and_then(|c| c.email())
        .or_else(|| ctx.active_email.clone());

    let jobs: Vec<Job> = snapshot_vault
        .accounts
        .iter()
        .filter_map(|account| {
            let cache = snapshot_state.get_cache(&account.email);
            let stale = force
                || cache
                    .and_then(|c| c.fetched_at)
                    .map(|ts| now - ts >= ttl)
                    .unwrap_or(true);
            if !stale {
                return None;
            }
            let credential = account.credential().ok()?;
            Some(Job {
                email: account.email.clone(),
                credential,
                cached_tier: cache.and_then(|c| c.tier.clone()),
                tier_fetched_at: cache.and_then(|c| c.tier_fetched_at),
            })
        })
        .collect();

    let api = ApiClient::new(&config)?;
    let results: Vec<(String, AccountFetch)> = if jobs.is_empty() {
        Vec::new()
    } else {
        std::thread::scope(|scope| {
            let mut handles = Vec::new();
            for job in jobs {
                let cfg = config.clone();
                let api = api.clone();
                handles.push(scope.spawn(move || {
                    let email = job.email.clone();
                    (email, refresh_one(job, &cfg, &api, include_models))
                }));
            }
            handles.into_iter().filter_map(|h| h.join().ok()).collect()
        })
    };

    // Fetch language-server data before taking the lock. Only accept it when
    // the server reports the same account as the active keyring credential.
    let mut ls_sync: Option<(String, Value, Option<QuotaData>)> = None;
    if let (Some(daemon), Some(active_email)) = (&ctx.daemon, &snapshot_active_email)
        && let Ok(ls) = LsClient::new(daemon)
        && let Ok(status) = ls.get_user_status()
        && let Some(reported) = ls_email(&status)
        && reported.eq_ignore_ascii_case(active_email)
    {
        let quota_is_stale = force
            || snapshot_state
                .get_cache(active_email)
                .and_then(|c| c.fetched_at)
                .map(|ts| now - ts >= ttl)
                .unwrap_or(true);
        let quota = if quota_is_stale {
            ls.quota().ok()
        } else {
            None
        };
        ls_sync = Some((reported, status, quota));
    }

    let _lock = util::lock_exclusive()?;
    let mut vault = store::read_vault_locked()?;
    let mut state = store::load_state()?;
    let active = store::read_active_credential()?;
    let active_email = active
        .as_ref()
        .and_then(|c| c.email())
        .or_else(|| ctx.active_email.clone());
    let mut history_updates: Vec<(String, QuotaData, &'static str)> = Vec::new();

    for (email, fetch) in results {
        let Some(index) = vault
            .accounts
            .iter()
            .position(|account| account.email.eq_ignore_ascii_case(&email))
        else {
            continue;
        };
        let current_credential = vault.accounts[index].credential.clone();
        let snapshot_credential = snapshot_vault
            .find_email(&email)
            .map(|account| account.credential.clone());
        let credential_unchanged = snapshot_credential.as_ref() == Some(&current_credential);

        if fetch.credential_valid && credential_unchanged {
            if vault.accounts[index].credential != fetch.credential.value {
                vault.accounts[index].set_credential(&fetch.credential);
            }
            if let Some(name) = fetch.name.clone()
                && vault.accounts[index].name.as_deref() != Some(name.as_str())
            {
                vault.accounts[index].name = Some(name);
            }
        }

        let cache = state.cache_for(&email);
        if !fetch.credential_valid {
            // Do not keep showing quota that may have come from the account
            // this credential actually belongs to.
            cache.quota = None;
            cache.models = None;
            cache.credits = None;
            cache.plan_name = None;
            cache.tier = None;
            cache.tier_fetched_at = None;
        }
        if let Some(quota) = fetch.quota {
            history_updates.push((email.clone(), quota.clone(), "api"));
            cache.quota = Some(quota);
            cache.fetched_at = fetch.fetched_at;
        }
        if fetch.tier.is_some() {
            cache.tier = fetch.tier;
            cache.tier_fetched_at = fetch.tier_fetched_at;
        }
        if fetch.models.is_some() {
            cache.models = fetch.models;
        }
        if fetch.credits.is_some() {
            cache.credits = fetch.credits;
        }
        if fetch.plan_name.is_some() {
            cache.plan_name = fetch.plan_name;
        }
        if credential_unchanged {
            if fetch.credential_valid {
                cache.token_expires_at = fetch.token_expires_at;
            }
            cache.reauth_required = fetch.reauth;
            cache.last_error = fetch.error;
        }
    }

    if let Some((reported, status, quota)) = ls_sync {
        let still_active = active
            .as_ref()
            .and_then(|credential| credential.email())
            .or_else(|| active_email.clone())
            .map(|email| email.eq_ignore_ascii_case(&reported))
            .unwrap_or(false);
        if still_active {
            let cache = state.cache_for(&reported);
            let name = ls_name(&status);
            if let Some(name) = name.clone() {
                cache.user_name = Some(name.clone());
                if let Some(account) = vault.find_email_mut(&reported) {
                    account.name = Some(name);
                }
            }
            if let Some(tier_name) = ls_tier_name(&status) {
                cache.plan_name = Some(tier_name.clone());
                let id = status
                    .pointer("/userStatus/userTier/id")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
                    .to_string();
                let project = cache.tier.as_ref().and_then(|t| t.project.clone());
                let upgrade = cache.tier.as_ref().and_then(|t| t.upgrade_url.clone());
                let paid = cache.tier.as_ref().map(|t| t.paid).unwrap_or(false);
                cache.tier = Some(TierData {
                    id,
                    name: tier_name,
                    description: None,
                    project,
                    paid,
                    upgrade_url: upgrade,
                });
            }
            cache.credits = crate::model::credits_from_ls(&status);
            cache.reauth_required = false;
            if let Some(expiry) = active
                .as_ref()
                .and_then(|credential| credential.expires_at())
            {
                cache.token_expires_at = Some(expiry.timestamp());
            }
            if let Some(quota) = quota {
                history_updates.push((reported.clone(), quota.clone(), "ls"));
                let cache = state.cache_for(&reported);
                cache.quota = Some(quota);
                cache.fetched_at = Some(util::now_ts());
                cache.last_error = None;
                cache.reauth_required = false;
            }
        }
    }

    store::write_vault(&vault)?;
    store::save_state(&state)?;
    drop(_lock);

    // History is useful, but a locked or corrupt database must never discard
    // freshly refreshed tokens or fail a switch.
    for (email, quota, source) in history_updates {
        let _ = history::record_quota(&email, &quota, source);
    }

    let views = views_from(&vault, &state, active_email.as_deref(), active.as_ref());
    Ok(RefreshOutput { views, vault })
}

pub fn list_views(force: bool, include_models: bool) -> Result<RefreshOutput> {
    let ctx = load_context()?;
    refresh_views(&ctx, force, include_models)
}

pub fn adopt_active(label: Option<&str>) -> Result<SavedAccount> {
    let ctx = load_context()?;
    let cred = ctx
        .active
        .clone()
        .context("no active Antigravity credential was found")?;
    let email = cred
        .email()
        .context("the active credential has no email address; use `ag login` instead")?;
    let status = ctx
        .daemon
        .as_ref()
        .and_then(|daemon| LsClient::new(daemon).ok())
        .and_then(|client| client.get_user_status().ok());
    if let Some(reported) = status.as_ref().and_then(ls_email)
        && !reported.eq_ignore_ascii_case(&email)
    {
        bail!(
            "the language server reports {reported}, but the keyring credential belongs to {email}; refusing to save a mismatched account"
        );
    }
    let name = status.as_ref().and_then(ls_name);
    let email_for_update = email.clone();
    let label = label.map(str::to_string).filter(|l| !l.trim().is_empty());
    let (_, vault) = store::update_vault(|vault| {
        let existing = vault.find_email(&email_for_update).cloned();
        let account = SavedAccount {
            email: email_for_update.clone(),
            name: name
                .clone()
                .or_else(|| existing.as_ref().and_then(|a| a.name.clone())),
            label: label
                .clone()
                .or_else(|| existing.as_ref().map(|a| a.label.clone()))
                .unwrap_or_else(|| suggest_label(&email_for_update)),
            credential: cred.value.clone(),
            added_at: existing
                .as_ref()
                .map(|a| a.added_at.clone())
                .unwrap_or_else(util::now_rfc3339),
            last_used_at: existing.as_ref().and_then(|a| a.last_used_at.clone()),
            order: existing.as_ref().map(|a| a.order).unwrap_or(i64::MAX),
        };
        vault.upsert(account);
        Ok(())
    })?;
    vault
        .find_email(&email)
        .cloned()
        .context("adopted account disappeared from the vault")
}

/// Persist whether the one-time notice should be shown. The caller stores
/// `state` through `finish_switch`.
fn take_onboarding_notice(marked: bool, state: &mut State) -> bool {
    if marked && !state.onboarding_notice_shown {
        state.onboarding_notice_shown = true;
        true
    } else {
        false
    }
}

fn warn_onboarding_failure(state: &mut State, email: &str, error: &anyhow::Error) {
    if state.onboarding_warning_shown {
        return;
    }
    state.onboarding_warning_shown = true;
    eprintln!("warning: could not mark Antigravity onboarding as seen for {email}: {error:#}");
}

fn handle_onboarding_write(result: Result<bool>, state: &mut State, email: &str) -> bool {
    match result {
        Ok(marked) => {
            // A later success re-arms the warning for a future failure.
            state.onboarding_warning_shown = false;
            marked
        }
        Err(e) => {
            warn_onboarding_failure(state, email, &e);
            false
        }
    }
}

/// Write the onboarding marker and return whether to show the one-time notice.
fn mark_onboarding(config: &Config, state: &mut State, email: &str) -> bool {
    if !config.skip_onboarding {
        return false;
    }
    let marked = handle_onboarding_write(crate::onboarding::mark_accepted(email), state, email);
    take_onboarding_notice(marked, state)
}

pub fn switch_to(
    query: &str,
    config: &Config,
    force: bool,
    force_restart: bool,
    progress: &dyn Fn(&str),
) -> Result<SwitchOutcome> {
    let started = Instant::now();
    let timing = std::env::var_os("AGSWITCH_TIMING").is_some();
    let stamp = |label: &str| {
        if timing {
            eprintln!("[timing {:>6.2}s] {label}", started.elapsed().as_secs_f64());
        }
    };
    util::ensure_layout()?;
    let _lock = util::lock_exclusive()?;
    let mut vault = store::read_vault_locked()?;
    let mut state = store::load_state()?;
    let active = store::read_active_credential()?;
    let daemon = util::current_daemon();
    let app_pid = util::find_app_pid();
    stamp("loaded state");

    let idx = resolve_index(&vault.accounts, query)?;
    let target_email = vault.accounts[idx].email.clone();
    let target_label = vault.accounts[idx].display_label();
    let active_email = active.as_ref().and_then(|c| c.email());
    let already_active = active_email
        .as_ref()
        .map(|e| e.eq_ignore_ascii_case(&target_email))
        .unwrap_or(false);

    if already_active && !force {
        return Ok(SwitchOutcome {
            email: target_email,
            label: target_label,
            restarted: false,
            hot_swap: false,
            ui_reloaded: false,
            app_was_running: app_pid.is_some(),
            already_active: true,
            onboarding_notice: false,
            duration_ms: started.elapsed().as_millis(),
        });
    }

    progress(&format!("Preparing {}...", target_label));
    let mut target = vault.accounts[idx].credential()?;
    if let Some(saved_email) = target.email()
        && !saved_email.eq_ignore_ascii_case(&target_email)
    {
        bail!(
            "the saved credential for {target_email} belongs to {saved_email}; refusing to switch. Run `ag login {target_email}` to repair it."
        );
    }
    // When forcing a switch/reload on the active account, use whichever copy
    // is newest instead of downgrading the keyring to the vault's older token.
    if already_active && let Some(active_cred) = &active {
        let active_newer = match (active_cred.expires_at(), target.expires_at()) {
            (Some(active_exp), Some(target_exp)) => active_exp > target_exp,
            (Some(_), None) => true,
            _ => false,
        };
        if active_newer {
            target = active_cred.clone();
        }
    }
    match auth::ensure_fresh(&mut target, config) {
        RefreshOutcome::StillValid | RefreshOutcome::Refreshed(_) => {}
        RefreshOutcome::ReauthRequired(msg) => {
            bail!(
                "{} needs to sign in again ({msg}). Run `ag login` to refresh it.",
                target_email
            )
        }
        RefreshOutcome::Error(msg) => {
            bail!("could not refresh {target_email}: {msg}");
        }
    }
    if let Some(saved_email) = target.email()
        && !saved_email.eq_ignore_ascii_case(&target_email)
    {
        bail!(
            "refreshing {target_email} returned a credential for {saved_email}; refusing to switch"
        );
    }
    vault.accounts[idx].set_credential(&target);
    stamp("target credential ready");

    if let (Some(active_cred), Some(email)) = (&active, &active_email)
        && let Some(account) = vault.find_email_mut(email)
    {
        let keyring_expiry = active_cred.expires_at();
        let vault_expiry = account.credential().ok().and_then(|c| c.expires_at());
        let keyring_is_newer = match vault_expiry {
            Some(vault_exp) => keyring_expiry.map(|k| k > vault_exp).unwrap_or(false),
            None => true,
        };
        if keyring_is_newer {
            account.credential = active_cred.value.clone();
        }
    }

    if let Some(active_cred) = &active {
        let email = active_email
            .clone()
            .or_else(|| active_cred.email())
            .unwrap_or_else(|| "active".into());
        let _ = history::record_event(Some(&email), "snapshot", None);
    }
    store::write_vault(&vault)?;
    stamp("vault saved");

    if app_pid.is_none() {
        let onboarding_notice = mark_onboarding(config, &mut state, &target_email);
        store::write_active_credential(&target)?;
        finish_switch(&mut vault, &mut state, &target_email, started, false, false)?;
        return Ok(SwitchOutcome {
            email: target_email,
            label: target_label,
            restarted: false,
            hot_swap: false,
            ui_reloaded: false,
            app_was_running: false,
            already_active: false,
            onboarding_notice,
            duration_ms: started.elapsed().as_millis(),
        });
    }

    if config.fast_switch
        && !force_restart
        && let Some(d) = &daemon
    {
        progress(&format!("Switching to {}...", target_label));
        match fast_swap(d, active.as_ref(), &target, &target_email) {
            Ok(()) => {
                stamp("hot swap verified");
                let onboarding_notice = mark_onboarding(config, &mut state, &target_email);
                finish_switch(&mut vault, &mut state, &target_email, started, false, true)?;
                let ui_reloaded = if config.ui_reload {
                    match cdp::app_port() {
                        Some(port) => {
                            progress("Refreshing the Antigravity window...");
                            match cdp::reload_renderer(port) {
                                Ok(()) => {
                                    stamp("window reload requested");
                                    true
                                }
                                Err(e) => {
                                    stamp(&format!("window reload failed ({e:#})"));
                                    false
                                }
                            }
                        }
                        None => false,
                    }
                } else {
                    false
                };
                stamp("finished");
                return Ok(SwitchOutcome {
                    email: target_email,
                    label: target_label,
                    restarted: false,
                    hot_swap: true,
                    ui_reloaded,
                    app_was_running: true,
                    already_active: false,
                    onboarding_notice,
                    duration_ms: started.elapsed().as_millis(),
                });
            }
            Err(e) => {
                stamp(&format!(
                    "hot swap failed ({e:#}); falling back to a restart"
                ));
                progress("The in-place switch did not take; restarting the language server...");
            }
        }
    }

    let onboarding_notice = mark_onboarding(config, &mut state, &target_email);
    let restart_log = store::load_restarts();
    let recent = store::recent_kills(&restart_log);
    let old_ls = daemon.as_ref().map(|d| d.pid).or_else(util::find_ls_pid);

    let new_daemon: DaemonInfo = if recent.len() >= 2 || old_ls.is_none() {
        progress("Restarting Antigravity...");
        let d = full_restart(&target, app_pid.unwrap_or(0), progress)?;
        let _ = store::save_restarts(&store::RestartLog::default());
        d
    } else {
        let Some(old_pid) = old_ls else {
            unreachable!("the full-restart branch handles a missing language server")
        };
        progress("Restarting Antigravity's language server...");
        util::send_signal(old_pid, util::SIGTERM);
        let exited = util::wait_pid_gone(old_pid, Duration::from_secs(6));
        stamp(if exited {
            "language server exited"
        } else {
            "language server did not exit"
        });
        if !exited {
            util::send_signal(old_pid, util::SIGKILL);
            let _ = util::wait_pid_gone(old_pid, Duration::from_secs(2));
        }
        progress("Applying the account...");
        store::write_active_credential(&target)?;
        stamp("active credential written");
        let mut log = store::load_restarts();
        log.kills.push(util::now_ts());
        log.kills.retain(|ts| *ts >= util::now_ts() - 120);
        let _ = store::save_restarts(&log);
        progress("Waiting for Antigravity to come back...");
        match util::wait_for_new_daemon(old_pid, Duration::from_secs(10)) {
            Ok(d) => {
                stamp("new language server is up");
                d
            }
            Err(_) => {
                progress("The language server did not return; restarting Antigravity...");
                full_restart(&target, app_pid.unwrap_or(0), progress)?
            }
        }
    };

    progress("Verifying the active account...");
    if let Err(e) = verify_active(&new_daemon, &target_email) {
        return match restore_previous(active.as_ref(), app_pid.is_some()) {
            Ok(()) => Err(
                e.context("the switch could not be verified; the previous account was restored"),
            ),
            Err(restore_error) => Err(e.context(format!(
                "the switch could not be verified, and restoring the previous account failed: {restore_error:#}"
            ))),
        };
    }
    stamp("account verified");

    finish_switch(&mut vault, &mut state, &target_email, started, true, true)?;
    stamp("finished");
    Ok(SwitchOutcome {
        email: target_email,
        label: target_label,
        restarted: true,
        hot_swap: false,
        ui_reloaded: true,
        app_was_running: true,
        already_active: false,
        onboarding_notice,
        duration_ms: started.elapsed().as_millis(),
    })
}

/// Refresh Antigravity's window without changing the active account.
///
/// When the app exposes a DevTools port this reloads just the renderer. Without
/// one, it restarts the language server so the app reloads its windows itself.
pub fn reload_ui(config: &Config, progress: &dyn Fn(&str)) -> Result<ReloadOutcome> {
    if util::find_app_pid().is_none() {
        bail!("Antigravity is not running; there is no window to reload");
    }

    let active = store::read_active_credential()?;
    let active_email = active.as_ref().and_then(|c| c.email());
    let label = active_email.as_ref().and_then(|email| {
        store::read_vault()
            .ok()
            .and_then(|vault| vault.find_email(email).map(|a| a.display_label()))
    });
    if let Some(port) = cdp::app_port() {
        progress("Refreshing the Antigravity window...");
        match cdp::reload_renderer(port) {
            Ok(()) => {
                return Ok(ReloadOutcome {
                    mode: ReloadMode::Window,
                    email: active_email,
                    label,
                });
            }
            Err(e) => {
                progress(&format!(
                    "The DevTools reload failed ({e:#}); restarting the language server..."
                ));
            }
        }
    } else {
        progress("No DevTools port; restarting Antigravity's language server...");
    }

    let email = active_email.context("no active account; run `ag <account>` first")?;
    // `ag reload` must not accept terms on the user's behalf.
    let mut reload_config = config.clone();
    reload_config.skip_onboarding = false;
    let outcome = switch_to(&email, &reload_config, true, true, progress)?;
    Ok(ReloadOutcome {
        mode: ReloadMode::LanguageServer,
        email: Some(outcome.email),
        label: Some(outcome.label),
    })
}

/// Switch the account inside the running language server: sign the current
/// session out, write the target credential to the keyring, then nudge the
/// server to load it. The UI observes the auth change and refreshes in place.
/// On failure the previous credential is restored and the caller falls back to
/// restarting the language server.
fn fast_swap(
    daemon: &DaemonInfo,
    previous: Option<&Credential>,
    target: &Credential,
    expected_email: &str,
) -> Result<()> {
    let timing = std::env::var_os("AGSWITCH_TIMING").is_some();
    let started = Instant::now();
    let stamp = |label: String| {
        if timing {
            eprintln!("[fast {:>5.2}s] {label}", started.elapsed().as_secs_f64());
        }
    };
    let control = LsClient::with_timeout(daemon, Duration::from_secs(3))?;
    control
        .get_user_status()
        .context("the language server is not responding")?;
    stamp("language server reachable".into());
    control
        .auth_logout()
        .context("the language server refused to sign out the current account")?;
    stamp("signed out the old session".into());

    if let Err(e) = store::write_active_credential(target) {
        rollback_keyring(previous, &control);
        return Err(e).context("writing the new account to the keyring");
    }
    stamp("wrote the new credential".into());

    // The LS re-authenticates with Google after the swap. That bootstrap often
    // takes 2-4 seconds, so do not fall back to the much slower LS restart
    // while it is still working.
    let verify_client = LsClient::with_timeout(daemon, Duration::from_secs(2))?;
    let deadline = Instant::now() + Duration::from_secs(6);
    let mut last = String::new();
    let mut attempt = 0;
    while Instant::now() < deadline {
        let has = control.has_auth_token().unwrap_or(false);
        stamp(format!("attempt {attempt}: has token={has}"));
        match verify_client.get_user_status() {
            Ok(status) => {
                if let Some(email) = ls_email(&status) {
                    stamp(format!("attempt {attempt}: status email={email}"));
                    if email.eq_ignore_ascii_case(expected_email) {
                        return Ok(());
                    }
                    last = email;
                }
            }
            Err(e) => {
                stamp(format!("attempt {attempt}: status error={e}"));
                last = e.to_string();
            }
        }
        attempt += 1;
        std::thread::sleep(Duration::from_millis(80));
    }

    rollback_keyring(previous, &control);
    bail!(
        "Antigravity kept reporting '{}' instead of '{}'",
        if last.is_empty() { "no account" } else { &last },
        expected_email
    )
}

fn rollback_keyring(previous: Option<&Credential>, ls: &LsClient) {
    match previous {
        Some(cred) => {
            let _ = store::write_active_credential(cred);
        }
        None => {
            let _ = store::delete_active_credential();
        }
    }
    let _ = ls.has_auth_token();
}

fn finish_switch(
    vault: &mut Vault,
    state: &mut State,
    email: &str,
    _started: Instant,
    _restarted: bool,
    _app_was_running: bool,
) -> Result<()> {
    if let Some(account) = vault.find_email_mut(email) {
        account.last_used_at = Some(util::now_rfc3339());
    }
    state.last_active = Some(email.to_string());
    state.last_switch_ts = Some(util::now_ts());
    store::write_vault(vault)?;
    store::save_state(state)?;
    let _ = history::record_event(Some(email), "switch", None);
    Ok(())
}

fn full_restart(
    target: &Credential,
    old_app_pid: u32,
    progress: &dyn Fn(&str),
) -> Result<DaemonInfo> {
    let app_args = util::find_app_args();
    let old_ls_pid = util::current_daemon()
        .map(|d| d.pid)
        .or_else(util::find_ls_pid);
    if old_app_pid > 0 || util::find_app_pid().is_some() {
        progress("Closing Antigravity...");
        if !util::terminate_app(Duration::from_secs(8)) {
            bail!("could not close Antigravity; close it manually and try again");
        }
    }
    if let Some(pid) = old_ls_pid
        && util::pid_alive(pid)
    {
        util::send_signal(pid, util::SIGTERM);
        if !util::wait_pid_gone(pid, Duration::from_secs(4)) {
            util::send_signal(pid, util::SIGKILL);
            let _ = util::wait_pid_gone(pid, Duration::from_secs(2));
        }
    }
    std::thread::sleep(Duration::from_millis(300));
    store::write_active_credential(target)?;
    progress("Launching Antigravity...");
    let mut excluded = vec![old_app_pid];
    if let Some(pid) = old_ls_pid {
        excluded.push(pid);
    }
    util::launch_app_with_args(&app_args)?;
    util::wait_for_new_daemon_excluding(&excluded, Duration::from_secs(25))
}

fn verify_active(daemon: &DaemonInfo, expected_email: &str) -> Result<()> {
    let timing = std::env::var_os("AGSWITCH_TIMING").is_some();
    let started = Instant::now();
    let client = LsClient::with_timeout(daemon, Duration::from_secs(2))?;
    let deadline = Instant::now() + Duration::from_secs(8);
    let mut last = String::new();
    let mut attempt = 0;
    while Instant::now() < deadline {
        let result = client.get_user_status();
        if timing {
            let detail = match &result {
                Ok(status) => ls_email(status).unwrap_or_else(|| "no email".into()),
                Err(e) => format!("error: {e}"),
            };
            eprintln!(
                "[verify {:>5.2}s] attempt {attempt}: {detail}",
                started.elapsed().as_secs_f64()
            );
        }
        match result {
            Ok(status) => {
                if let Some(email) = ls_email(&status) {
                    if email.eq_ignore_ascii_case(expected_email) {
                        return Ok(());
                    }
                    last = email;
                } else if let Some(name) = ls_name(&status) {
                    last = name;
                }
            }
            Err(e) => last = e.to_string(),
        }
        attempt += 1;
        std::thread::sleep(Duration::from_millis(80));
    }
    if client.has_auth_token().unwrap_or(false) && last.is_empty() {
        return Ok(());
    }
    bail!(
        "Antigravity reports '{}' instead of '{}'",
        if last.is_empty() { "no account" } else { &last },
        expected_email
    )
}

fn restore_previous(previous: Option<&Credential>, app_was_running: bool) -> Result<()> {
    let daemon = util::current_daemon();
    if app_was_running {
        if let Some(d) = &daemon {
            util::send_signal(d.pid, util::SIGTERM);
            let _ = util::wait_pid_gone(d.pid, Duration::from_secs(6));
        }
        match previous {
            Some(cred) => store::write_active_credential(cred)?,
            None => store::delete_active_credential()?,
        }
        if let Some(d) = &daemon {
            let _ = util::wait_for_new_daemon(d.pid, Duration::from_secs(10));
        }
    } else {
        match previous {
            Some(cred) => store::write_active_credential(cred)?,
            None => store::delete_active_credential()?,
        }
    }
    Ok(())
}

pub fn find_account(query: &str) -> Result<SavedAccount> {
    let vault = store::read_vault()?;
    let idx = resolve_index(&vault.accounts, query)?;
    Ok(vault.accounts[idx].clone())
}

pub fn remove_account(query: &str) -> Result<SavedAccount> {
    let _lock = util::lock_exclusive()?;
    let mut vault = store::read_vault_locked()?;
    let active_email = store::read_active_credential()?.and_then(|c| c.email());
    let idx = resolve_index(&vault.accounts, query)?;
    let target_email = vault.accounts[idx].email.clone();
    if active_email
        .as_ref()
        .map(|e| e.eq_ignore_ascii_case(&target_email))
        .unwrap_or(false)
    {
        bail!(
            "{target_email} is the active account. Switch to another account first, or run `ag logout` to sign out."
        );
    }
    let removed = vault.accounts.remove(idx);
    store::write_vault(&vault)?;
    let _ = history::record_event(Some(&removed.email), "remove", None);
    Ok(removed)
}

pub fn rename_account(query: &str, label: &str) -> Result<SavedAccount> {
    let label = label.trim();
    if label.is_empty() {
        bail!("the new name cannot be empty");
    }
    let _lock = util::lock_exclusive()?;
    let mut vault = store::read_vault_locked()?;
    let idx = resolve_index(&vault.accounts, query)?;
    if vault
        .accounts
        .iter()
        .enumerate()
        .any(|(i, account)| i != idx && account.display_label().eq_ignore_ascii_case(label))
    {
        bail!("another account already uses the name '{label}'");
    }
    vault.accounts[idx].label = label.to_string();
    let out = vault.accounts[idx].clone();
    store::write_vault(&vault)?;
    let _ = history::record_event(Some(&out.email), "rename", Some(label));
    Ok(out)
}

pub fn logout() -> Result<Option<String>> {
    let _lock = util::lock_exclusive()?;
    let mut state = store::load_state()?;
    let active = store::read_active_credential()?;
    let email = active.as_ref().and_then(|c| c.email());
    let daemon = util::current_daemon();
    let app_running = util::find_app_pid().is_some();
    if app_running {
        if let Some(d) = &daemon {
            util::send_signal(d.pid, util::SIGTERM);
            let _ = util::wait_pid_gone(d.pid, Duration::from_secs(6));
        }
        store::delete_active_credential()?;
        if let Some(d) = &daemon {
            let _ = util::wait_for_new_daemon(d.pid, Duration::from_secs(10));
        }
    } else {
        store::delete_active_credential()?;
    }
    state.last_active = None;
    store::save_state(&state)?;
    let _ = history::record_event(email.as_deref(), "logout", None);
    Ok(email)
}

fn onboarding_doctor_line(config: &Config, state: &State) -> DoctorLine {
    let failed = config.skip_onboarding && state.onboarding_warning_shown;
    DoctorLine::new(
        if failed {
            DoctorLevel::Warn
        } else {
            DoctorLevel::Info
        },
        "Onboarding",
        if !config.skip_onboarding {
            "leaves the terms modal unchanged (ag onboarding on to enable)"
        } else if failed {
            "last marker write failed; the terms modal may still appear"
        } else {
            "marks the terms modal as seen (ag onboarding off to stop)"
        },
    )
}

pub fn doctor(config: &Config, state: &State) -> Vec<DoctorLine> {
    let mut lines = Vec::new();
    lines.push(DoctorLine::new(
        DoctorLevel::Info,
        "ag",
        format!("version {}", env!("CARGO_PKG_VERSION")),
    ));
    lines.push(DoctorLine::new(
        DoctorLevel::Info,
        "Antigravity version",
        util::app_version(),
    ));
    lines.push(onboarding_doctor_line(config, state));

    match keyring::Entry::new(store::ACTIVE_SERVICE, store::ACTIVE_USER) {
        Ok(_) => lines.push(DoctorLine::new(
            DoctorLevel::Good,
            "Secret Service",
            "keyring is reachable",
        )),
        Err(e) => lines.push(DoctorLine::new(
            DoctorLevel::Bad,
            "Secret Service",
            format!("keyring is not available: {e}"),
        )),
    }

    match store::read_active_credential() {
        Ok(Some(cred)) => {
            let email = cred.email().unwrap_or_else(|| "(unknown)".into());
            let refresh = cred.refresh_token().map(|_| "present").unwrap_or("missing");
            let expiry = cred
                .expires_at()
                .map(util::local_time)
                .unwrap_or_else(|| "unknown".into());
            lines.push(DoctorLine::new(
                DoctorLevel::Good,
                "Active credential",
                format!("{email} | refresh token {refresh} | access token expires {expiry}"),
            ));
            if let Some(writer) = cred.writer_id() {
                lines.push(DoctorLine::new(
                    DoctorLevel::Info,
                    "Writer ID",
                    format!("{}...", &writer[..writer.len().min(12)]),
                ));
            }
        }
        Ok(None) => lines.push(DoctorLine::new(
            DoctorLevel::Warn,
            "Active credential",
            "signed out (no gemini/antigravity keyring item)",
        )),
        Err(e) => lines.push(DoctorLine::new(
            DoctorLevel::Bad,
            "Active credential",
            e.to_string(),
        )),
    }

    match store::read_vault() {
        Ok(vault) => {
            lines.push(DoctorLine::new(
                DoctorLevel::Good,
                "Saved accounts",
                format!(
                    "{} in the agswitch account store ({})",
                    vault.accounts.len(),
                    util::accounts_path().display()
                ),
            ));
            for account in &vault.accounts {
                if let Ok(cred) = account.credential() {
                    if cred.refresh_token().is_none() {
                        lines.push(DoctorLine::new(
                            DoctorLevel::Warn,
                            format!("Account: {}", account.display_label()),
                            "no refresh token; re-add this account",
                        ));
                    }
                } else {
                    lines.push(DoctorLine::new(
                        DoctorLevel::Bad,
                        format!("Account: {}", account.display_label()),
                        "credential JSON is invalid",
                    ));
                }
            }
            match store::index_backup_ok() {
                Ok(true) => lines.push(DoctorLine::new(
                    DoctorLevel::Good,
                    "Account index backup",
                    "in sync",
                )),
                Ok(false) => lines.push(DoctorLine::new(
                    DoctorLevel::Warn,
                    "Account index backup",
                    "missing or stale; run `ag list` to refresh it",
                )),
                Err(e) => lines.push(DoctorLine::new(
                    DoctorLevel::Warn,
                    "Account index backup",
                    e.to_string(),
                )),
            }
        }
        Err(e) => lines.push(DoctorLine::new(
            DoctorLevel::Bad,
            "Saved accounts",
            e.to_string(),
        )),
    }

    if let Some(pid) = util::find_app_pid() {
        lines.push(DoctorLine::new(
            DoctorLevel::Good,
            "Antigravity app",
            format!("running (pid {pid})"),
        ));
    } else {
        lines.push(DoctorLine::new(
            DoctorLevel::Warn,
            "Antigravity app",
            "not running; switches will only update the keyring",
        ));
    }

    if let Some(d) = util::current_daemon() {
        match LsClient::new(&d) {
            Ok(ls) => {
                let status = ls.get_user_status();
                let detail = match &status {
                    Ok(v) => format!(
                        "port {} | {} | {}",
                        d.http_port,
                        d.ls_version,
                        ls_email(v).unwrap_or_else(|| "signed out".into())
                    ),
                    Err(e) => format!("port {} | {e}", d.http_port),
                };
                let level = if status.is_ok() {
                    DoctorLevel::Good
                } else {
                    DoctorLevel::Warn
                };
                lines.push(DoctorLine::new(level, "Language server", detail));
            }
            Err(e) => lines.push(DoctorLine::new(
                DoctorLevel::Warn,
                "Language server",
                e.to_string(),
            )),
        }
    } else {
        lines.push(DoctorLine::new(
            DoctorLevel::Warn,
            "Language server",
            "no live daemon file in ~/.gemini/antigravity/daemon",
        ));
    }

    if util::find_app_pid().is_some() {
        match cdp::app_port() {
            Some(port) => lines.push(DoctorLine::new(
                DoctorLevel::Good,
                "Window refresh",
                format!("DevTools port {port} | fast switches can refresh the window label"),
            )),
            None => lines.push(DoctorLine::new(
                DoctorLevel::Info,
                "Window refresh",
                "no DevTools port | run `ag reload` to refresh the label",
            )),
        }
    }

    let agy = util::home_dir().join(".gemini/bin/agy");
    if agy.exists() {
        let status = std::process::Command::new(&agy)
            .args(["login", "--status"])
            .output();
        match status {
            Ok(o) if o.status.success() => lines.push(DoctorLine::new(
                DoctorLevel::Good,
                "agy CLI",
                "agy login --status: signed in",
            )),
            Ok(_) => lines.push(DoctorLine::new(
                DoctorLevel::Warn,
                "agy CLI",
                "agy login --status: signed out",
            )),
            Err(e) => lines.push(DoctorLine::new(DoctorLevel::Warn, "agy CLI", e.to_string())),
        }
    } else {
        lines.push(DoctorLine::new(
            DoctorLevel::Info,
            "agy CLI",
            "not installed; native OAuth add still works",
        ));
    }

    let api = ApiClient::new(config);
    match api {
        Ok(api) => {
            lines.push(DoctorLine::new(
                DoctorLevel::Info,
                "Quota User-Agent",
                api.user_agent("consumer"),
            ));
            if let Ok(Some(mut cred)) = store::read_active_credential() {
                match auth::ensure_fresh(&mut cred, config) {
                    RefreshOutcome::StillValid | RefreshOutcome::Refreshed(_) => {
                        match api.load_code_assist(&cred) {
                            Ok(v) => {
                                let tier = TierData::from_load_code_assist(&v);
                                lines.push(DoctorLine::new(
                                    DoctorLevel::Good,
                                    "Code Assist",
                                    format!(
                                        "{} | project {}",
                                        tier.name,
                                        tier.project
                                            .as_deref()
                                            .unwrap_or(crate::quota::DEFAULT_PROJECT)
                                    ),
                                ));
                            }
                            Err(e) => lines.push(DoctorLine::new(
                                DoctorLevel::Warn,
                                "Code Assist",
                                e.to_string(),
                            )),
                        }
                        match api.quota(&cred, None) {
                            Ok(q) => lines.push(DoctorLine::new(
                                DoctorLevel::Good,
                                "Quota API",
                                format!(
                                    "{} buckets across {} groups",
                                    q.groups.iter().map(|g| g.buckets.len()).sum::<usize>(),
                                    q.groups.len()
                                ),
                            )),
                            Err(e) => lines.push(DoctorLine::new(
                                DoctorLevel::Warn,
                                "Quota API",
                                e.to_string(),
                            )),
                        }
                    }
                    RefreshOutcome::ReauthRequired(msg) => {
                        lines.push(DoctorLine::new(DoctorLevel::Bad, "Token refresh", msg))
                    }
                    RefreshOutcome::Error(msg) => {
                        lines.push(DoctorLine::new(DoctorLevel::Warn, "Token refresh", msg))
                    }
                }
            }
        }
        Err(e) => lines.push(DoctorLine::new(
            DoctorLevel::Bad,
            "Quota client",
            e.to_string(),
        )),
    }

    let bin = "/opt/antigravity-app/resources/bin/language_server";
    let client_ids = grep_binary(bin, "[0-9]+-[a-z0-9]+\\.apps\\.googleusercontent\\.com");
    let secrets = grep_binary(bin, "GOCSPX-[A-Za-z0-9_-]+");
    let id = config.oauth_client_id();
    let secret = config.oauth_client_secret();
    if client_ids.is_empty() && secrets.is_empty() {
        lines.push(DoctorLine::new(
            DoctorLevel::Warn,
            "OAuth client",
            "could not inspect the language server binary",
        ));
    } else {
        let id_ok = client_ids.iter().any(|v| v.contains(&id));
        let secret_ok = secrets.iter().any(|v| v.contains(&secret));
        lines.push(DoctorLine::new(
            if id_ok && secret_ok {
                DoctorLevel::Good
            } else {
                DoctorLevel::Warn
            },
            "OAuth client",
            format!(
                "configured client id {} | secret {} (found {} ids, {} secrets)",
                if id_ok { "matches" } else { "not found" },
                if secret_ok { "matches" } else { "not found" },
                client_ids.len(),
                secrets.len()
            ),
        ));
    }

    lines.push(DoctorLine::new(
        DoctorLevel::Info,
        "Config",
        util::config_path().display().to_string(),
    ));
    lines.push(DoctorLine::new(
        DoctorLevel::Info,
        "State",
        util::state_path().display().to_string(),
    ));
    lines.push(DoctorLine::new(
        DoctorLevel::Info,
        "History",
        format!(
            "{} ({})",
            util::history_path().display(),
            history::open()
                .ok()
                .and_then(|c| {
                    c.query_row("SELECT COUNT(*) FROM snapshots", [], |r| r.get::<_, i64>(0))
                        .ok()
                })
                .map(|n| format!("{n} samples"))
                .unwrap_or_else(|| "empty".into())
        ),
    ));
    lines
}

fn grep_binary(path: &str, pattern: &str) -> Vec<String> {
    let Ok(out) = std::process::Command::new("grep")
        .args(["-aoE", pattern, path])
        .output()
    else {
        return Vec::new();
    };
    let mut v: Vec<String> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    v.sort();
    v.dedup();
    v
}

pub fn watch(config: &Config, interval: Duration, once: bool, filter: Option<&str>) -> Result<()> {
    let visible = |view: &AccountView| filter.is_none_or(|query| view.matches_filter(query));
    if once {
        let out = list_views(true, false)?;
        for view in out.views.iter().filter(|view| visible(view)) {
            println!("{}", crate::render::compact_view(view));
        }
        return Ok(());
    }
    println!(
        "Watching Antigravity quota every {}... (Ctrl+C to stop)",
        humantime::format_duration(interval)
    );
    let mut previous: HashMap<(String, String), f64> = HashMap::new();
    let mut previous_reauth: HashMap<String, bool> = HashMap::new();
    loop {
        let result = load_context().and_then(|ctx| refresh_views(&ctx, true, false));
        let out = match result {
            Ok(out) => out,
            Err(error) => {
                // A transient network or keyring failure must not kill a
                // monitor that is meant to run for hours.
                eprintln!(
                    "[{}] refresh failed: {error:#}",
                    chrono::Local::now().format("%H:%M")
                );
                std::thread::sleep(interval);
                continue;
            }
        };
        let mut current = HashMap::new();
        let mut current_reauth = HashMap::new();
        for view in &out.views {
            let show = visible(view);
            let mut parts = Vec::new();
            if let Some(q) = &view.quota {
                for g in &q.groups {
                    for b in &g.buckets {
                        let key = (view.email.clone(), b.id.clone());
                        current.insert(key.clone(), b.remaining);
                        if let Some(prev) = previous.get(&key) {
                            if *prev > config.low_quota_threshold
                                && b.remaining <= config.low_quota_threshold
                            {
                                notify(
                                    config,
                                    &format!("{} is low", view.display_label()),
                                    &format!(
                                        "{}: {}% remaining{}",
                                        b.name,
                                        util::pct(b.remaining),
                                        b.reset_time
                                            .as_deref()
                                            .and_then(util::reset_parts)
                                            .map(|(rel, _)| format!(" | resets {rel}"))
                                            .unwrap_or_default()
                                    ),
                                );
                            }
                            if b.remaining > *prev + 0.15 {
                                notify(
                                    config,
                                    &format!("{} quota reset", view.display_label()),
                                    &format!("{}: back to {}%", b.name, util::pct(b.remaining)),
                                );
                            }
                        }
                        if let Some((rel, _)) = b.reset_time.as_deref().and_then(util::reset_parts)
                        {
                            parts.push(format!("{} {}% ({rel})", b.name, util::pct(b.remaining)));
                        } else {
                            parts.push(format!("{} {}%", b.name, util::pct(b.remaining)));
                        }
                    }
                }
            }
            current_reauth.insert(view.email.clone(), view.reauth_required);
            if view.reauth_required && !previous_reauth.get(&view.email).copied().unwrap_or(false) {
                notify(
                    config,
                    &format!("{} needs attention", view.display_label()),
                    "Sign in again with `ag login`.",
                );
            }
            if show {
                let stamp = chrono::Local::now().format("%H:%M");
                println!(
                    "[{stamp}] {}{} | {}",
                    view.display_label(),
                    if view.active { " (active)" } else { "" },
                    if parts.is_empty() {
                        view.error.clone().unwrap_or_else(|| "no quota data".into())
                    } else {
                        parts.join(" | ")
                    }
                );
            }
        }
        previous = current;
        previous_reauth = current_reauth;
        std::thread::sleep(interval);
    }
}

fn notify(config: &Config, title: &str, body: &str) {
    if !config.notify {
        return;
    }
    let _ = std::process::Command::new("notify-send")
        .args(["-a", "ag", "-u", "normal", title, body])
        .status();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn onboarding_notice_is_shown_only_once() {
        let mut state = State::default();
        assert!(take_onboarding_notice(true, &mut state));
        assert!(state.onboarding_notice_shown);
        assert!(!take_onboarding_notice(true, &mut state));
        assert!(!take_onboarding_notice(false, &mut State::default()));
    }

    #[test]
    fn doctor_warns_after_onboarding_write_failure() {
        let config = Config::default();
        let state = State {
            onboarding_warning_shown: true,
            ..State::default()
        };
        let line = onboarding_doctor_line(&config, &state);
        assert_eq!(line.level, DoctorLevel::Warn);
        assert!(line.detail.contains("last marker write failed"));

        let line = onboarding_doctor_line(&config, &State::default());
        assert_eq!(line.level, DoctorLevel::Info);
    }

    #[test]
    fn onboarding_write_success_rearms_failure_warning() {
        let mut state = State::default();
        let failure = || Err(anyhow::anyhow!("permission denied"));

        assert!(!handle_onboarding_write(
            failure(),
            &mut state,
            "alice@example.com"
        ));
        assert!(state.onboarding_warning_shown);

        assert!(!handle_onboarding_write(
            failure(),
            &mut state,
            "alice@example.com"
        ));
        assert!(state.onboarding_warning_shown);

        assert!(handle_onboarding_write(
            Ok(true),
            &mut state,
            "alice@example.com"
        ));
        assert!(!state.onboarding_warning_shown);

        assert!(!handle_onboarding_write(
            failure(),
            &mut state,
            "alice@example.com"
        ));
        assert!(state.onboarding_warning_shown);
    }

    #[test]
    fn active_identity_prefers_the_credential() {
        let (email, mismatch) = active_identity(
            Some("alice@home.example".into()),
            Some("bob@work.example".into()),
            Some("carol@work.example".into()),
        );
        assert_eq!(email.as_deref(), Some("alice@home.example"));
        assert!(mismatch);

        let (email, mismatch) = active_identity(
            Some("alice@home.example".into()),
            Some("ALICE@home.example".into()),
            None,
        );
        assert_eq!(email.as_deref(), Some("alice@home.example"));
        assert!(!mismatch);
    }

    #[test]
    fn invalid_saved_credentials_surface_an_error() {
        let vault = Vault {
            version: 2,
            accounts: vec![SavedAccount {
                email: "alice@home.example".into(),
                name: None,
                label: "alice".into(),
                credential: serde_json::json!({}),
                added_at: String::new(),
                last_used_at: None,
                order: 0,
            }],
        };
        let views = views_from(&vault, &State::default(), None, None);
        assert_eq!(views.len(), 1);
        assert!(
            views[0]
                .error
                .as_deref()
                .unwrap_or_default()
                .contains("credential"),
            "{:?}",
            views[0].error
        );
        assert!(views[0].reauth_required);
    }

    #[test]
    fn active_identity_falls_back_when_the_credential_has_no_email() {
        let (email, mismatch) = active_identity(
            None,
            Some("bob@work.example".into()),
            Some("alice@home.example".into()),
        );
        assert_eq!(email.as_deref(), Some("bob@work.example"));
        assert!(!mismatch);

        let (email, mismatch) = active_identity(None, None, Some("alice@home.example".into()));
        assert_eq!(email.as_deref(), Some("alice@home.example"));
        assert!(!mismatch);
    }
}
