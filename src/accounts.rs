use anyhow::{Context, Result, bail};
use serde_json::Value;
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
    session: Option<LocalSession>,
}

struct LocalSession {
    client: LsClient,
    status: Value,
    email: String,
}

impl LocalSession {
    fn load(daemon: &DaemonInfo) -> Option<Self> {
        let client = LsClient::new(daemon).ok()?;
        let status = client.get_user_status().ok()?;
        let email = ls_email(&status)?;
        Some(Self {
            client,
            status,
            email,
        })
    }

    fn quota_for(&self, job: &Job, force: bool) -> Option<QuotaData> {
        if !self.email.eq_ignore_ascii_case(&job.email) || !job.credential.belongs_to(&job.email) {
            return None;
        }
        self.client.quota(force).ok()
    }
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
    let active = store::read_active_credential()?;
    let credential_email = active.as_ref().and_then(|c| c.email());
    // Overlap the single status RPC with loading the saved keyring entries.
    let (mut vault, session) =
        if let Some(daemon) = active.as_ref().and_then(|_| util::current_daemon()) {
            std::thread::scope(|scope| -> Result<_> {
                let session = scope.spawn(|| LocalSession::load(&daemon));
                let vault = store::read_vault()?;
                Ok((vault, session.join().expect("status worker panicked")))
            })?
        } else {
            (store::read_vault()?, None)
        };
    let mut state = store::load_state()?;
    let reported_email = session.as_ref().map(|ls| ls.email.clone());
    let (active_email, identity_mismatch) = active_identity(
        credential_email.clone(),
        reported_email,
        state.last_active.clone(),
    );

    if let (Some(cred), Some(email)) = (&active, &credential_email)
        && !identity_mismatch
    {
        let ls_name = session.as_ref().and_then(|ls| ls_name(&ls.status));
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
        session: session.filter(|_| !identity_mismatch),
    })
}

pub fn offline_views() -> Result<Vec<AccountView>> {
    let vault = store::read_metadata()?;
    let state = store::load_state()?;
    Ok(views_from(
        &vault,
        &state,
        state.last_active.as_deref(),
        None,
        false,
    ))
}

/// Ordinary cycling needs only saved order, cached quota and the active email.
/// Keep full discovery for unsaved/anonymous accounts and credential checks
/// for --ready. The switch rechecks the selected email under the store lock.
pub fn next_views(ready: bool) -> Result<Vec<AccountView>> {
    if !ready && let Some(email) = store::read_active_credential()?.and_then(|c| c.email()) {
        let vault = store::read_metadata()?;
        if vault.find_email(&email).is_some() {
            return Ok(views_from(
                &vault,
                &store::load_state()?,
                Some(&email),
                None,
                false,
            ));
        }
    }
    Ok(cached_views(&load_context()?))
}

fn cached_views(ctx: &AppContext) -> Vec<AccountView> {
    views_from(
        &ctx.vault,
        &ctx.state,
        ctx.active_email.as_deref(),
        ctx.active.as_ref(),
        true,
    )
}

fn views_from(
    vault: &Vault,
    state: &State,
    active_email: Option<&str>,
    active: Option<&Credential>,
    check_credentials: bool,
) -> Vec<AccountView> {
    let mut out = Vec::new();
    for account in &vault.accounts {
        let cache = state.get_cache(&account.email);
        let is_active = active_email
            .map(|e| e.eq_ignore_ascii_case(&account.email))
            .unwrap_or(false);
        let active_cred = if is_active { active } else { None };
        let credential = check_credentials
            .then(|| account.credential().ok())
            .flatten();
        let credential_invalid = check_credentials && credential.is_none();
        let token_expires_at = credential
            .as_ref()
            .and_then(|c| c.expires_at())
            .or_else(|| active_cred.and_then(|c| c.expires_at()))
            .or_else(|| cache.and_then(|c| c.token_expires_at));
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

enum RefreshResult {
    Local(QuotaData, i64),
    Cloud(Box<AccountFetch>),
}

fn refresh_job(job: Job, ctx: &AppContext, force: bool, api: &ApiClient) -> RefreshResult {
    if let Some(ls) = &ctx.session
        && let Some(quota) = ls.quota_for(&job, force)
    {
        return RefreshResult::Local(quota, util::now_ts());
    }
    RefreshResult::Cloud(Box::new(refresh_one(job, &ctx.config, api)))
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
    let mut token_expires_at = cred.expires_at();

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
                            token_expires_at = cred.expires_at();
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

fn refresh_still_current(ctx: &AppContext, account: &SavedAccount, state: &State) -> bool {
    ctx.vault
        .find_email(&account.email)
        .is_some_and(|old| old.credential == account.credential)
        && ctx.state.get_cache(&account.email) == state.get_cache(&account.email)
}

// Forced refreshes are dominated by independent network waits. Keep automatic
// refreshes conservative, and bound the number of simultaneous curl processes
// even on systems without libcurl.
fn refresh_workers(jobs: usize, force: bool) -> usize {
    jobs.min(if force { 32 } else { 8 })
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
    let config = &ctx.config;
    let now = util::now_ts();
    let ttl = config.cache_ttl().as_secs() as i64;

    let snapshot_vault = &ctx.vault;
    let snapshot_state = &ctx.state;
    let snapshot_active_email = &ctx.active_email;

    let mut jobs: Vec<Job> = snapshot_vault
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

    let job_count = jobs.len();
    let mut pending = job_count;
    on_update(&live_views, pending);

    let api = ApiClient::new(config)?;
    let mut results = Vec::with_capacity(jobs.len());
    if let Some(i) = jobs.iter().position(|job| {
        snapshot_active_email
            .as_deref()
            .is_some_and(|e| e.eq_ignore_ascii_case(&job.email))
    }) {
        jobs.swap(0, i);
    }
    let workers = refresh_workers(jobs.len(), force);
    let timing = std::env::var_os("AGSWITCH_TIMING").is_some();
    let started = Instant::now();
    let mut last_start = Duration::ZERO;
    let queue = Mutex::new(jobs.into_iter());
    let worker_count = std::thread::scope(|scope| -> Result<usize> {
        let (tx, rx) = mpsc::channel();
        let mut spawned = 0;
        for _ in 0..workers {
            let tx = tx.clone();
            let queue = &queue;
            let api = &api;
            let worker = std::thread::Builder::new().spawn_scoped(scope, move || {
                loop {
                    let job = queue.lock().expect("refresh queue poisoned").next();
                    let Some(job) = job else { break };
                    let email = job.email.clone();
                    let queued = started.elapsed();
                    let fetch = refresh_job(job, ctx, force, api);
                    if tx.send((email, fetch, queued)).is_err() {
                        break;
                    }
                }
            });
            // Existing workers can drain the queue if the OS limits thread creation.
            if let Err(error) = worker {
                if spawned == 0 {
                    return Err(error).context("starting quota refresh worker");
                }
                break;
            }
            spawned += 1;
        }
        drop(tx);

        loop {
            match rx.recv_timeout(std::time::Duration::from_millis(80)) {
                Ok((email, fetch, queued)) => {
                    last_start = last_start.max(queued);
                    if let Some(view) = live_views
                        .iter_mut()
                        .find(|v| v.email.eq_ignore_ascii_case(&email))
                    {
                        match &fetch {
                            RefreshResult::Cloud(result) => apply_fetch_to_view(view, result),
                            RefreshResult::Local(quota, ts) => {
                                view.refreshing = false;
                                view.quota = Some(quota.clone());
                                view.fetched_at = Some(*ts);
                                view.error = None;
                                view.reauth_required = false;
                            }
                        }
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
        Ok(spawned)
    })?;

    let saving = Instant::now();
    let _lock = util::lock_exclusive()?;
    let mut vault = store::read_vault_locked()?;
    let mut state = store::load_state()?;
    let active = store::read_active_credential()?;
    let active_email = active
        .as_ref()
        .and_then(|c| c.email())
        .or_else(|| {
            if state.last_active != ctx.state.last_active {
                state.last_active.clone()
            } else {
                ctx.active_email.clone()
            }
        })
        .filter(|email| vault.find_email(email).is_some());

    // A switch may have finished while local or cloud requests were in flight.
    // Verify the session before applying any of this refresh's changes.
    let ls_sync = ctx.session.as_ref().filter(|ls| {
        active_email
            .as_deref()
            .is_some_and(|e| e.eq_ignore_ascii_case(&ls.email))
            && active.as_ref().map(|c| &c.value) == ctx.active.as_ref().map(|c| &c.value)
            && state.last_switch_ts == ctx.state.last_switch_ts
            && vault
                .find_email(&ls.email)
                .is_some_and(|a| refresh_still_current(ctx, a, &state))
    });
    state.last_active.clone_from(&active_email);
    for (email, fetch) in results {
        let Some(index) = vault
            .accounts
            .iter()
            .position(|account| account.email.eq_ignore_ascii_case(&email))
        else {
            continue;
        };
        if !refresh_still_current(ctx, &vault.accounts[index], &state) {
            continue;
        }
        let fetch = match fetch {
            RefreshResult::Cloud(fetch) => fetch,
            RefreshResult::Local(quota, ts) => {
                if ls_sync.is_some() {
                    let cache = state.cache_for(&email);
                    cache.quota = Some(quota);
                    cache.fetched_at = Some(ts);
                    cache.last_error = None;
                    cache.reauth_required = false;
                }
                continue;
            }
        };
        if fetch.credential_valid {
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
        if fetch.credential_valid {
            cache.token_expires_at = fetch.token_expires_at;
        }
        cache.reauth_required = fetch.reauth;
        cache.last_error = fetch.error;
    }

    if let Some(ls) = ls_sync {
        let reported = &ls.email;
        let status = &ls.status;
        let cache = state.cache_for(reported);
        let name = ls_name(status);
        if let Some(name) = name.clone() {
            cache.user_name = Some(name.clone());
            if let Some(account) = vault.find_email_mut(reported) {
                account.name = Some(name);
            }
        }
        if let Some(tier_name) = ls_tier_name(status) {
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
        cache.credits = crate::model::credits_from_ls(status);
        if let Some(expiry) = active
            .as_ref()
            .and_then(|credential| credential.expires_at())
        {
            cache.token_expires_at = Some(expiry);
        }
    }

    store::write_vault(&vault)?;
    store::save_state(&state)?;
    drop(_lock);

    let views = views_from(
        &vault,
        &state,
        active_email.as_deref(),
        active.as_ref(),
        true,
    );
    if timing {
        eprintln!(
            "[quota] {} accounts, {worker_count} workers, last job started at {} ms, refresh {} ms, save {} ms",
            job_count,
            last_start.as_millis(),
            saving.duration_since(started).as_millis(),
            saving.elapsed().as_millis()
        );
    }
    on_update(&views, 0);
    Ok(RefreshOutput { views })
}

/// Pick the next account email in order (wrapping around from last to first).
pub fn next_account_email(
    views: &[AccountView],
    sort: SortBy,
    order: SortOrder,
    ready: bool,
) -> Result<String> {
    if views.is_empty() {
        bail!("no saved accounts; run `ag add` first");
    }
    let mut ordered: Vec<&AccountView> = views.iter().collect();
    render::sort_view_refs(&mut ordered, sort, order);
    let next_idx = match ordered.iter().position(|v| v.active) {
        Some(idx) => (idx + 1) % ordered.len(),
        None => 0,
    };
    if !ready {
        return Ok(ordered[next_idx].email.clone());
    }
    let names = render::visible_group_names(&ordered);
    ordered.rotate_left(next_idx);
    ordered
        .into_iter()
        .find(|v| {
            !v.active
                && !v.reauth_required
                && render::quota_rank(v, &names).is_some_and(|rank| rank.0 > 0)
        })
        .map(|v| v.email.clone())
        .context("no other account has usable cached quota; run `ag -r` to refresh")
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
fn mark_onboarding(state: &mut State, email: &str, args: &[String]) {
    let _ = handle_onboarding_write(crate::onboarding::mark_accepted(email, args), state, email);
}

pub enum SwitchTarget<'a> {
    Query(&'a str),
    SelectedEmail(&'a str),
}

// Once selected, never reinterpret a disappeared email as a prefix.
fn exact_index(vault: &Vault, email: &str) -> Result<usize> {
    vault
        .accounts
        .iter()
        .position(|a| a.email.eq_ignore_ascii_case(email))
        .with_context(|| format!("{email} is no longer saved"))
}

pub fn switch_to(
    selection: SwitchTarget<'_>,
    config: &Config,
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
    let mut vault = store::switch_metadata_locked()?;
    let active = store::read_active_credential()?;
    stamp("loaded account index and active account");

    let idx = match selection {
        SwitchTarget::Query(query) => resolve_index(&vault.accounts, query)?,
        SwitchTarget::SelectedEmail(email) => exact_index(&vault, email)?,
    };
    let target_email = vault.accounts[idx].email.clone();
    let active_email = active.as_ref().and_then(|c| c.email());
    let already_active = active_email
        .as_ref()
        .map(|e| e.eq_ignore_ascii_case(&target_email))
        .unwrap_or(false);

    if already_active {
        return Ok(SwitchOutcome {
            email: target_email,
            restarted: false,
            hot_swap: false,
            ui_reloaded: false,
            app_was_running: util::find_app_pid().is_some(),
            already_active: true,
            duration_ms: started.elapsed().as_millis(),
        });
    }

    let mut state = store::load_state()?;
    let daemon = util::current_daemon();
    let app_pid = util::find_app_pid();
    let app_args = app_pid.map(util::app_args).unwrap_or_default();
    store::load_switch_accounts(&mut vault, idx, active_email.as_deref())?;
    progress(&format!("Preparing {target_email}..."));
    let mut target = vault.accounts[idx].credential()?;
    if let Some(saved_email) = target.email()
        && !saved_email.eq_ignore_ascii_case(&target_email)
    {
        bail!(
            "the saved credential for {target_email} belongs to {saved_email}; refusing to switch. Run `ag add` to sign in again."
        );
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
    let mut changed = vault.accounts[idx].credential != target.value;
    if changed {
        vault.accounts[idx].set_credential(&target);
    }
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
        if keyring_is_newer && account.credential != active_cred.value {
            account.credential = active_cred.value.clone();
            changed = true;
        }
    }

    // Persist renewed credentials before the swap. Otherwise finish_switch
    // will write the usage metadata in a single pass.
    if changed {
        store::write_vault(&vault)?;
        stamp("vault saved");
    }

    with_switch_rollback(
        || store::write_active_credential(&target),
        || restore_previous(active.as_ref(), app_pid.is_some()),
        |apply| {
            if app_pid.is_none() {
                mark_onboarding(&mut state, &target_email, &app_args);
                apply()?;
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
                && let Some(d) = &daemon
            {
                progress(&format!("Switching to {target_email}..."));
                match fast_swap(d, active.as_ref(), apply, &target_email) {
                    Ok(()) => {
                        stamp("hot swap verified");
                        mark_onboarding(&mut state, &target_email, &app_args);
                        finish_switch(&mut vault, &mut state, &target_email)?;
                        let ui_reloaded = if config.ui_reload {
                            match cdp::app_port(&app_args) {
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
                        progress(
                            "The in-place switch did not take; restarting the language server...",
                        );
                    }
                }
            }

            mark_onboarding(&mut state, &target_email, &app_args);
            let restart_log = store::load_restarts();
            let recent = store::recent_kills(&restart_log);
            let old_ls = daemon.as_ref().map(|d| d.pid).or_else(util::find_ls_pid);

            let new_daemon: DaemonInfo = if recent.len() >= 2 || old_ls.is_none() {
                progress("Restarting Antigravity...");
                let d = full_restart(apply, app_pid.unwrap_or(0), &app_args, progress)?;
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
                apply()?;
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
                        full_restart(apply, app_pid.unwrap_or(0), &app_args, progress)?
                    }
                }
            };

            progress("Verifying the active account...");
            verify_active(&new_daemon, &target_email)
                .context("the switch could not be verified")?;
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
        },
    )
}

// All paths that can install the target use this writer, including the fallback
// from a language-server restart to a full app restart.
fn with_switch_rollback<T>(
    mut write: impl FnMut() -> Result<()>,
    restore: impl FnOnce() -> Result<()>,
    switch: impl FnOnce(&mut dyn FnMut() -> Result<()>) -> Result<T>,
) -> Result<T> {
    let mut applied = false;
    let result = switch(&mut || {
        write()?;
        applied = true;
        Ok(())
    });
    match result {
        Err(error) if applied => match restore() {
            Ok(()) => Err(error.context("switch failed; restored the previous keyring state")),
            Err(rollback) => Err(error.context(format!(
                "switch failed; restoring the previous account also failed: {rollback:#}"
            ))),
        },
        other => other,
    }
}

fn fast_swap(
    daemon: &DaemonInfo,
    previous: Option<&Credential>,
    apply: &mut dyn FnMut() -> Result<()>,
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
    // AuthLogout already requires a successful response before applying the
    // target. A separate GetUserStatus can wait on a remote cache refresh.
    control
        .auth_logout()
        .context("the language server refused to sign out the current account")?;
    stamp("signed out the old session".into());

    if let Err(e) = apply() {
        rollback_keyring(previous, &control);
        return Err(e).context("writing the new account to the keyring");
    }
    stamp("wrote the new credential".into());

    let result = wait_for_switch(&control, expected_email, stamp);
    if result.is_err() {
        rollback_keyring(previous, &control);
    }
    result
}

fn wait_for_switch(
    control: &LsClient,
    expected_email: &str,
    mut stamp: impl FnMut(String),
) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(6);
    let mut last = String::new();
    let mut attempt = 0;
    // The first positive response is sufficient to stop checking token presence.
    // Only GetUserStatus with the expected email can confirm the switch.
    let mut token_seen = false;
    while Instant::now() < deadline {
        if !token_seen {
            token_seen = control.has_auth_token().unwrap_or(false);
        }
        match control.get_user_status() {
            Ok(status) => {
                if let Some(email) = ls_email(&status) {
                    if email.eq_ignore_ascii_case(expected_email) {
                        stamp(format!(
                            "account verified after {} status calls",
                            attempt + 1
                        ));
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
    apply: &mut dyn FnMut() -> Result<()>,
    old_app_pid: u32,
    app_args: &[String],
    progress: &dyn Fn(&str),
) -> Result<DaemonInfo> {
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
    apply()?;
    progress("Launching Antigravity...");
    let mut excluded = vec![old_app_pid];
    if let Some(pid) = old_ls_pid {
        excluded.push(pid);
    }
    util::launch_app_with_args(app_args)?;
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
    let daemon = app_was_running.then(util::current_daemon).flatten();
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
    Ok(())
}

pub fn find_account(query: &str) -> Result<SavedAccount> {
    let vault = store::read_vault()?;
    let idx = resolve_index(&vault.accounts, query)?;
    Ok(vault.accounts[idx].clone())
}

pub fn remove_account(confirmed_email: &str) -> Result<SavedAccount> {
    let _lock = util::lock_exclusive()?;
    let mut vault = store::read_vault_locked()?;
    let mut state = store::load_state()?;
    let active_email = store::read_active_credential()?.and_then(|c| c.email());
    let removed = remove_confirmed(
        &mut vault,
        &mut state,
        confirmed_email,
        active_email.as_deref(),
    )?;
    // Evict first so a failed cache write cannot leave stale data for a re-add.
    store::save_state(&state)?;
    store::write_vault(&vault)?;
    Ok(removed)
}

fn remove_confirmed(
    vault: &mut Vault,
    state: &mut State,
    email: &str,
    active: Option<&str>,
) -> Result<SavedAccount> {
    let idx = exact_index(vault, email)?;
    if active.is_some_and(|e| e.eq_ignore_ascii_case(email)) {
        bail!("{email} is the active account. Switch to another account first.");
    }
    state.accounts.remove(&email.to_lowercase());
    if state
        .last_active
        .as_deref()
        .is_some_and(|e| e.eq_ignore_ascii_case(email))
    {
        state.last_active = None;
        state.last_switch_ts = None;
    }
    Ok(vault.accounts.remove(idx))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forced_refresh_scales_to_a_full_dashboard_but_stays_bounded() {
        assert_eq!(refresh_workers(0, true), 0);
        assert_eq!(refresh_workers(3, true), 3);
        assert_eq!(refresh_workers(28, true), 28);
        assert_eq!(refresh_workers(1000, true), 32);
        assert_eq!(refresh_workers(28, false), 8);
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
        let views = views_from(&vault, &State::default(), None, None, true);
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
            next_account_email(&views, SortBy::Default, SortOrder::Asc, false).unwrap(),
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
            next_account_email(&last_active, SortBy::Default, SortOrder::Asc, false).unwrap(),
            "one@example.com"
        );
    }

    fn saved(email: &str) -> SavedAccount {
        serde_json::from_value(serde_json::json!({
            "email":email,"credential":{"token":{"access_token":"original"}}
        }))
        .unwrap()
    }

    #[test]
    fn confirmed_removal_never_falls_back_to_a_prefix() {
        let mut vault = Vault::default();
        vault.upsert(saved("a@example.com"));
        vault.upsert(saved("a@example.com.au"));
        let email = vault.accounts[resolve_index(&vault.accounts, "1").unwrap()]
            .email
            .clone();
        vault.accounts.remove(0);
        let mut state = State::default();
        assert!(remove_confirmed(&mut vault, &mut state, &email, None).is_err());
        assert_eq!(vault.accounts[0].email, "a@example.com.au");
    }

    #[test]
    fn removal_evicts_only_the_selected_cache_and_protects_active_account() {
        let mut vault = Vault::default();
        let email = "Alice@example.com";
        vault.upsert(saved(email));
        let mut state = State {
            last_active: Some(email.to_lowercase()),
            last_switch_ts: Some(123),
            ..State::default()
        };
        state.cache_for(email).last_error = Some("old".into());
        state.cache_for("other@example.com").fetched_at = Some(88);
        assert!(
            remove_confirmed(&mut vault, &mut state, email, Some("alice@example.com")).is_err()
        );
        assert!(state.get_cache(email).is_some());
        remove_confirmed(&mut vault, &mut state, email, None).unwrap();
        vault.upsert(saved(email));
        assert!(state.get_cache(email).is_none());
        assert_eq!(
            state.get_cache("other@example.com").unwrap().fetched_at,
            Some(88)
        );
        assert!(state.last_active.is_none() && state.last_switch_ts.is_none());
    }

    #[test]
    fn refresh_rejects_changed_credentials_and_concurrent_cache_updates() {
        let mut vault = Vault::default();
        vault.upsert(saved("a@example.com"));
        let ctx = AppContext {
            vault,
            config: Config::default(),
            state: State::default(),
            active: None,
            active_email: None,
            session: None,
        };
        let mut current = ctx.vault.accounts[0].clone();
        assert!(refresh_still_current(&ctx, &current, &ctx.state));
        current.credential["token"]["access_token"] = Value::from("replacement");
        assert!(!refresh_still_current(&ctx, &current, &ctx.state));
        let mut state = ctx.state.clone();
        state.cache_for(&current.email).fetched_at = Some(500);
        assert!(!refresh_still_current(&ctx, &ctx.vault.accounts[0], &state));
    }

    #[test]
    fn restart_failure_after_applying_target_restores_previous() {
        use std::cell::Cell;
        let keyring = Cell::new("previous");
        let result: Result<()> = with_switch_rollback(
            || {
                keyring.set("target");
                Ok(())
            },
            || {
                keyring.set("previous");
                Ok(())
            },
            |apply| {
                apply()?;
                assert_eq!(keyring.get(), "target");
                bail!("daemon startup timeout")
            },
        );
        assert!(format!("{:#}", result.unwrap_err()).contains("daemon startup timeout"));
        assert_eq!(keyring.get(), "previous");
    }

    #[test]
    fn rollback_runs_only_after_a_write_and_reports_both_failures() {
        let unexpected = || -> Result<()> { panic!("unexpected rollback") };
        assert!(with_switch_rollback(|| Ok(()), unexpected, |apply| apply()).is_ok());
        assert!(
            with_switch_rollback(
                || Ok(()),
                unexpected,
                |_| Err::<(), _>(anyhow::anyhow!("before write"))
            )
            .is_err()
        );
        let err = with_switch_rollback(
            || Ok(()),
            || bail!("restore failed"),
            |apply| {
                apply()?;
                Err::<(), _>(anyhow::anyhow!("launch failed"))
            },
        )
        .unwrap_err();
        let text = format!("{err:#}");
        assert!(text.contains("restore failed") && text.contains("launch failed"));
    }

    #[test]
    fn next_ready_wraps_and_skips_missing_exhausted_and_reauth_accounts() {
        let mut views: Vec<_> = (1..=5)
            .map(|number| AccountView {
                number,
                email: format!("{number}@example.com"),
                active: number == 2,
                reauth_required: number == 4,
                quota: Some(
                    serde_json::from_value(
                        serde_json::json!({"groups":[{"name":"Gemini","buckets":[
                            {"id":"wk","name":"Weekly","remaining":1.0},
                            {"id":"5h","name":"5-hour","remaining":if number==3 {0.0} else {0.5}}
                        ]}]}),
                    )
                    .unwrap(),
                ),
                ..AccountView::default()
            })
            .collect();
        views[4].quota = None;
        assert_eq!(
            next_account_email(&views, SortBy::Default, SortOrder::Asc, true).unwrap(),
            "1@example.com"
        );
        views[0].reauth_required = true;
        assert!(next_account_email(&views, SortBy::Quota, SortOrder::Desc, true).is_err());
    }

    fn mock_language_server(
        requests: Vec<(&'static str, &'static str, Value)>,
    ) -> (DaemonInfo, std::thread::JoinHandle<()>) {
        use std::io::{BufRead, BufReader, Read, Write};
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let daemon = DaemonInfo {
            pid: std::process::id(),
            http_port: listener.local_addr().unwrap().port(),
            https_port: 0,
            ls_version: String::new(),
            csrf_token: "test".into(),
        };
        let server = std::thread::spawn(move || {
            for (method, body, reply) in requests {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(&stream);
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                assert!(line.starts_with(&format!(
                    "POST /exa.language_server_pb.LanguageServerService/{method} "
                )));
                loop {
                    line.clear();
                    assert!(reader.read_line(&mut line).unwrap() > 0);
                    if line == "\r\n" {
                        break;
                    }
                }
                let mut buf = vec![0; body.len()];
                reader.read_exact(&mut buf).unwrap();
                assert_eq!(buf, body.as_bytes());
                let reply = reply.to_string();
                write!(
                    stream,
                    "HTTP/1.0 200 OK\r\nContent-Length: {}\r\n\r\n{}",
                    reply.len(),
                    reply
                )
                .unwrap();
            }
        });
        (daemon, server)
    }

    #[test]
    fn switch_waits_for_exact_email_without_rechecking_a_positive_token() {
        let (daemon, server) = mock_language_server(vec![
            ("HasAuthToken", "{}", serde_json::json!({"hasToken":true})),
            (
                "GetUserStatus",
                "{}",
                serde_json::json!({"userStatus":{"email":"a@test.dev.au"}}),
            ),
            (
                "GetUserStatus",
                "{}",
                serde_json::json!({"userStatus":{"email":"A@test.dev"}}),
            ),
        ]);
        let mut calls = Vec::new();
        wait_for_switch(&LsClient::new(&daemon).unwrap(), "a@test.dev", |m| {
            calls.push(m)
        })
        .unwrap();
        assert_eq!(
            calls.last().unwrap(),
            "account verified after 2 status calls"
        );
        server.join().unwrap();
    }

    #[test]
    fn local_quota_only_for_matching_account_and_reuses_status() {
        let quota = serde_json::json!({"response":{"groups":[{"displayName":"Gemini","buckets":[{"remainingFraction":0.7}]}]}});
        let (daemon, server) = mock_language_server(vec![
            (
                "GetUserStatus",
                "{}",
                serde_json::json!({"userStatus":{"email":"a@test.dev"}}),
            ),
            (
                "RetrieveUserQuotaSummary",
                r#"{"forceRefresh":false}"#,
                quota.clone(),
            ),
            (
                "RetrieveUserQuotaSummary",
                r#"{"forceRefresh":true}"#,
                quota,
            ),
            (
                "RetrieveUserQuotaSummary",
                r#"{"forceRefresh":false}"#,
                serde_json::json!({"response":{"groups":[]}}),
            ),
        ]);
        let ls = LocalSession::load(&daemon).unwrap();
        let mut job = Job {
            email: "other@test.dev".into(),
            credential: saved("other@test.dev").credential().unwrap(),
            cached_tier: None,
            tier_fetched_at: None,
        };
        assert!(ls.quota_for(&job, false).is_none());
        job.email = "A@test.dev".into();
        job.credential.set_email("wrong@test.dev");
        assert!(ls.quota_for(&job, false).is_none());
        job.credential.set_email("a@test.dev");
        for force in [false, true] {
            assert_eq!(
                ls.quota_for(&job, force).unwrap().groups[0].buckets[0].remaining,
                0.7
            );
        }
        assert!(ls.quota_for(&job, false).is_none());
        server.join().unwrap();
        assert!(ls.quota_for(&job, true).is_none());
    }

    #[test]
    #[ignore = "uses the signed-in desktop account and sends real quota requests"]
    fn bench_active_quota() -> Result<()> {
        let ctx = load_context()?;
        let session = ctx
            .session
            .as_ref()
            .context("open Antigravity and sign in first")?;
        let account = ctx
            .vault
            .find_email(&session.email)
            .context("active account is not saved")?;
        let credential = account.credential()?;
        anyhow::ensure!(credential.belongs_to(&session.email), "account mismatch");
        let project = ctx
            .state
            .get_cache(&session.email)
            .and_then(|c| c.tier.as_ref())
            .and_then(|t| t.project.as_deref());
        let api = ApiClient::new(&ctx.config)?;
        let mut samples = [Vec::new(), Vec::new(), Vec::new()];
        for i in 0..5 {
            let order = if i % 2 == 0 { [0, 1, 2] } else { [1, 2, 0] };
            for path in order {
                let start = Instant::now();
                let quota = match path {
                    0 => api.quota(&credential, project)?,
                    1 => session.client.quota(true)?,
                    _ => session.client.quota(false)?,
                };
                let ms = start.elapsed().as_secs_f64() * 1000.0;
                anyhow::ensure!(
                    quota.groups.iter().any(|g| !g.buckets.is_empty()),
                    "empty quota response"
                );
                samples[path].push(ms);
            }
        }
        for (label, mut times) in ["direct cloud", "local forced", "local cached"]
            .into_iter()
            .zip(samples)
        {
            times.sort_by(f64::total_cmp);
            println!("{label}: median {:.2} ms, samples {times:.2?}", times[2]);
        }
        Ok(())
    }
}
