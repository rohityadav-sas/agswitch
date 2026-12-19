use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::collections::VecDeque;
use std::sync::{Mutex, mpsc};
use std::time::{Duration, Instant};

use crate::auth::{self, RefreshOutcome};
use crate::cdp;
use crate::model::{
    AccountView, Config, Credential, ModelInfo, QuotaData, SavedAccount, SortBy, SortOrder, State,
    TierData, Vault, ls_email, ls_name, ls_tier_name, resolve_index,
};
use crate::quota::{ApiClient, LsClient, QuotaError};
use crate::render;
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
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct SwitchOutcome {
    pub email: String,
    pub restarted: bool,
    pub hot_swap: bool,
    pub ui_reloaded: bool,
    pub app_was_running: bool,
    pub already_active: bool,
    pub duration_ms: u128,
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
            refreshing: false,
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

fn refresh_one(job: Job, config: &Config, api: &ApiClient) -> AccountFetch {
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
        models: None,
        credits: None,
        plan_name: None,
        error,
        reauth,
        token_expires_at,
        fetched_at: if has_quota { Some(now) } else { None },
    }
}

fn apply_fetch_to_view(view: &mut AccountView, fetch: &AccountFetch) {
    view.refreshing = false;
    if !fetch.credential_valid {
        view.quota = None;
        view.models = None;
        view.credits = None;
        view.plan_name = None;
        view.tier = None;
    }
    if let Some(quota) = &fetch.quota {
        view.quota = Some(quota.clone());
        view.fetched_at = fetch.fetched_at;
    }
    if let Some(tier) = &fetch.tier {
        view.tier = Some(tier.clone());
    }
    if let Some(name) = &fetch.name {
        view.name = Some(name.clone());
    }
    if fetch.credential_valid {
        view.token_expires_at = fetch.token_expires_at;
    }
    view.reauth_required = fetch.reauth;
    view.error = fetch.error.clone();
}

/// Optimistically show cached views and stream quota updates as each account
/// finishes fetching in parallel. Accounts refreshed within the 1-minute TTL
/// are served directly from cache unless `force` is true.
pub fn refresh_views_streaming<F>(
    ctx: &AppContext,
    force: bool,
    mut on_update: F,
) -> Result<RefreshOutput>
where
    F: FnMut(&[AccountView], usize),
{
    let config = ctx.config.clone();
    let now = util::now_ts();
    let ttl = config.cache_ttl().as_secs() as i64;

    let snapshot_vault = ctx.vault.clone();
    let snapshot_state = ctx.state.clone();
    let snapshot_active_email = ctx.active_email.clone();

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

    let mut live_views = cached_views(ctx);
    if jobs.is_empty() {
        on_update(&live_views, 0);
        return Ok(RefreshOutput { views: live_views });
    }

    for job in &jobs {
        if let Some(view) = live_views
            .iter_mut()
            .find(|v| v.email.eq_ignore_ascii_case(&job.email))
        {
            view.refreshing = true;
        }
    }

    let mut pending = jobs.len();
    on_update(&live_views, pending);

    let api = ApiClient::new(&config)?;
    let mut results: Vec<(String, AccountFetch)> = Vec::with_capacity(jobs.len());

    let mut active_job: Option<Job> = None;
    let mut other_jobs: VecDeque<Job> = VecDeque::with_capacity(jobs.len());
    for job in jobs {
        if active_job.is_none()
            && snapshot_active_email
                .as_deref()
                .is_some_and(|e| e.eq_ignore_ascii_case(&job.email))
        {
            active_job = Some(job);
        } else {
            other_jobs.push_back(job);
        }
    }

    let has_active = active_job.is_some();
    let worker_count = other_jobs.len().min(6);
    let queue = Mutex::new(other_jobs);

    std::thread::scope(|scope| {
        let (tx, rx) = mpsc::channel::<(String, AccountFetch)>();

        if let Some(job) = active_job {
            let cfg = config.clone();
            let api = api.clone();
            let tx = tx.clone();
            scope.spawn(move || {
                let email = job.email.clone();
                let fetch = refresh_one(job, &cfg, &api);
                let _ = tx.send((email, fetch));
            });
        }

        for _ in 0..worker_count {
            let cfg = config.clone();
            let api = api.clone();
            let tx = tx.clone();
            let queue = &queue;
            scope.spawn(move || {
                if has_active {
                    std::thread::sleep(Duration::from_millis(50));
                }
                loop {
                    let next = queue.lock().unwrap_or_else(|e| e.into_inner()).pop_front();
                    let Some(job) = next else { break };
                    let email = job.email.clone();
                    let fetch = refresh_one(job, &cfg, &api);
                    let _ = tx.send((email, fetch));
                }
            });
        }
        drop(tx);

        loop {
            match rx.recv_timeout(std::time::Duration::from_millis(80)) {
                Ok((email, fetch)) => {
                    if let Some(view) = live_views
                        .iter_mut()
                        .find(|v| v.email.eq_ignore_ascii_case(&email))
                    {
                        apply_fetch_to_view(view, &fetch);
                    }
                    pending = pending.saturating_sub(1);
                    results.push((email, fetch));
                    if pending > 0 {
                        on_update(&live_views, pending);
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if pending > 0 {
                        on_update(&live_views, pending);
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
    });

    // Optional language-server sync for the active account.
    let mut ls_sync: Option<(String, Value, Option<QuotaData>)> = None;
    if let (Some(daemon), Some(active_email)) = (&ctx.daemon, &snapshot_active_email)
        && let Ok(ls) = LsClient::new(daemon)
        && let Ok(status) = ls.get_user_status()
        && let Some(reported) = ls_email(&status)
        && reported.eq_ignore_ascii_case(active_email)
    {
        let cloud_got_quota = results.iter().any(|(email, fetch)| {
            email.eq_ignore_ascii_case(active_email) && fetch.quota.is_some()
        });
        let quota_is_stale = force
            || snapshot_state
                .get_cache(active_email)
                .and_then(|c| c.fetched_at)
                .map(|ts| now - ts >= ttl)
                .unwrap_or(true);
        let quota = if !cloud_got_quota && quota_is_stale {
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
            cache.quota = None;
            cache.models = None;
            cache.credits = None;
            cache.plan_name = None;
            cache.tier = None;
            cache.tier_fetched_at = None;
        }
        if let Some(quota) = fetch.quota {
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

    let views = views_from(&vault, &state, active_email.as_deref(), active.as_ref());
    on_update(&views, 0);
    Ok(RefreshOutput { views })
}

/// Pick the next account email in order (wrapping around from last to first).
pub fn next_account_email(views: &[AccountView], sort: SortBy, order: SortOrder) -> Result<String> {
    if views.is_empty() {
        bail!("no saved accounts; run `ag add` first");
    }
    let mut ordered: Vec<&AccountView> = views.iter().collect();
    render::sort_view_refs(&mut ordered, sort, order);
    let next_idx = match ordered.iter().position(|v| v.active) {
        Some(idx) => (idx + 1) % ordered.len(),
        None => 0,
    };
    Ok(ordered[next_idx].email.clone())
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
            state.onboarding_warning_shown = false;
            marked
        }
        Err(e) => {
            warn_onboarding_failure(state, email, &e);
            false
        }
    }
}

/// Always mark onboarding as accepted on switch so Antigravity skips the terms modal.
fn mark_onboarding(state: &mut State, email: &str) {
    let _ = handle_onboarding_write(crate::onboarding::mark_accepted(email), state, email);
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
    let active_email = active.as_ref().and_then(|c| c.email());
    let already_active = active_email
        .as_ref()
        .map(|e| e.eq_ignore_ascii_case(&target_email))
        .unwrap_or(false);

    if already_active && !force {
        return Ok(SwitchOutcome {
            email: target_email,
            restarted: false,
            hot_swap: false,
            ui_reloaded: false,
            app_was_running: app_pid.is_some(),
            already_active: true,
            duration_ms: started.elapsed().as_millis(),
        });
    }

    progress(&format!("Preparing {target_email}..."));
    let mut target = vault.accounts[idx].credential()?;
    if let Some(saved_email) = target.email()
        && !saved_email.eq_ignore_ascii_case(&target_email)
    {
        bail!(
            "the saved credential for {target_email} belongs to {saved_email}; refusing to switch. Run `ag add` to sign in again."
        );
    }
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
            bail!("{target_email} needs to sign in again ({msg}). Run `ag add` to refresh it.")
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

    store::write_vault(&vault)?;
    stamp("vault saved");

    if app_pid.is_none() {
        mark_onboarding(&mut state, &target_email);
        store::write_active_credential(&target)?;
        finish_switch(&mut vault, &mut state, &target_email)?;
        return Ok(SwitchOutcome {
            email: target_email,
            restarted: false,
            hot_swap: false,
            ui_reloaded: false,
            app_was_running: false,
            already_active: false,
            duration_ms: started.elapsed().as_millis(),
        });
    }

    if config.fast_switch
        && !force_restart
        && let Some(d) = &daemon
    {
        progress(&format!("Switching to {target_email}..."));
        match fast_swap(d, active.as_ref(), &target, &target_email) {
            Ok(()) => {
                stamp("hot swap verified");
                mark_onboarding(&mut state, &target_email);
                finish_switch(&mut vault, &mut state, &target_email)?;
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
                    restarted: false,
                    hot_swap: true,
                    ui_reloaded,
                    app_was_running: true,
                    already_active: false,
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

    mark_onboarding(&mut state, &target_email);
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

    finish_switch(&mut vault, &mut state, &target_email)?;
    stamp("finished");
    Ok(SwitchOutcome {
        email: target_email,
        restarted: true,
        hot_swap: false,
        ui_reloaded: true,
        app_was_running: true,
        already_active: false,
        duration_ms: started.elapsed().as_millis(),
    })
}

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

fn finish_switch(vault: &mut Vault, state: &mut State, email: &str) -> Result<()> {
    if let Some(account) = vault.find_email_mut(email) {
        account.last_used_at = Some(util::now_rfc3339());
    }
    state.last_active = Some(email.to_string());
    state.last_switch_ts = Some(util::now_ts());
    store::write_vault(vault)?;
    store::save_state(state)?;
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
        bail!("{target_email} is the active account. Switch to another account first.");
    }
    let removed = vault.accounts.remove(idx);
    store::write_vault(&vault)?;
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;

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

        assert!(handle_onboarding_write(
            Ok(true),
            &mut state,
            "alice@example.com"
        ));
        assert!(!state.onboarding_warning_shown);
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

    #[test]
    fn invalid_saved_credentials_surface_an_error() {
        let vault = Vault {
            version: 2,
            accounts: vec![SavedAccount {
                email: "alice@home.example".into(),
                name: None,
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
    fn next_account_wraps_around_in_order() {
        let views = vec![
            AccountView {
                number: 1,
                email: "one@example.com".into(),
                active: false,
                ..AccountView::default()
            },
            AccountView {
                number: 2,
                email: "two@example.com".into(),
                active: true,
                ..AccountView::default()
            },
            AccountView {
                number: 3,
                email: "three@example.com".into(),
                active: false,
                ..AccountView::default()
            },
        ];
        assert_eq!(
            next_account_email(&views, SortBy::Default, SortOrder::Asc).unwrap(),
            "three@example.com"
        );

        let last_active = vec![
            AccountView {
                number: 1,
                email: "one@example.com".into(),
                active: false,
                ..AccountView::default()
            },
            AccountView {
                number: 2,
                email: "two@example.com".into(),
                active: true,
                ..AccountView::default()
            },
        ];
        assert_eq!(
            next_account_email(&last_active, SortBy::Default, SortOrder::Asc).unwrap(),
            "one@example.com"
        );
    }
}
