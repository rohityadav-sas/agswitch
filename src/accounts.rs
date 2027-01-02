use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::sync::{Mutex, mpsc};
use std::time::{Duration, Instant};

use crate::auth::{self, RefreshOutcome};
use crate::cdp;
use crate::model::{
    AccountView, Config, Credential, ModelInfo, QuotaData, SavedAccount, SortBy, SortOrder, State,
    TierData, Vault, best_match_candidates, ls_email, ls_name, ls_tier_name, resolve_index,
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
    is_ide: bool,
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
            is_ide: false,
            client,
            status,
            email,
        })
    }

    // The IDE's View Usage panel queries its own hub. Its result can differ
    // from the direct cloud response, especially just after a request.
    // Never infer the active account from an unrelated IDE window.
    fn matching_ide(hubs: &[DaemonInfo], expected: &str) -> Option<Self> {
        let mut session = hubs
            .iter()
            .filter_map(Self::load)
            .find(|ls| ls.email.eq_ignore_ascii_case(expected))?;
        session.is_ide = true;
        Some(session)
    }

    fn live_ide_account(&self, email: &str) -> bool {
        self.is_ide && self.email.eq_ignore_ascii_case(email)
    }

    fn quota_for(&self, job: &Job, force: bool) -> Option<QuotaData> {
        if !self.email.eq_ignore_ascii_case(&job.email) || !job.credential.belongs_to(&job.email) {
            return None;
        }
        let quota = self.client.quota(force).ok()?;
        // A panel can switch accounts while the quota request is in flight.
        // Quota responses carry no identity of their own.
        if self.is_ide
            && !ls_email(&self.client.get_user_status().ok()?)?.eq_ignore_ascii_case(&job.email)
        {
            return None;
        }
        Some(quota)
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
    pub ide_running: bool,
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

// The active Windows session is always marked unified. Copying it back
// must not relabel the original grant or replace a newer vault token.
fn sync_active(account: &mut SavedAccount, active: &Credential) -> bool {
    if account.credential == active.value || !active.belongs_to(&account.email) {
        return false;
    }
    let mut updated = active.clone();
    if let Ok(old) = account.credential() {
        if old.refresh_token().is_some() && active.refresh_token().is_none() {
            return false;
        }
        if old
            .expires_at()
            .is_some_and(|expiry| active.expires_at().is_none_or(|t| t <= expiry))
        {
            return false;
        }
        if old.refresh_token().is_some() && old.refresh_token() == active.refresh_token() {
            if let Some(flag) = old.value.get("unified") {
                updated.value["unified"] = flag.clone();
            } else if let Some(obj) = updated.value.as_object_mut() {
                obj.remove("unified");
            }
        }
    }
    if updated.value == account.credential {
        return false;
    }
    account.set_credential(&updated);
    true
}

fn active_update(
    existing: Option<&SavedAccount>,
    email: &str,
    credential: &Credential,
    name: Option<&str>,
) -> Option<SavedAccount> {
    if let Some(previous) = existing {
        let mut account = previous.clone();
        let changed = sync_active(&mut account, credential);
        if account.name.is_none() && name.is_some() {
            account.name = name.map(str::to_owned);
        } else if !changed {
            return None;
        }
        Some(account)
    } else {
        Some(SavedAccount {
            email: email.to_owned(),
            name: name.map(str::to_owned),
            credential: credential.value.clone(),
            added_at: util::now_rfc3339(),
            last_used_at: None,
            order: i64::MAX,
        })
    }
}

pub fn load_context() -> Result<AppContext> {
    load_context_for(None)
}

pub fn selected_context(list: &str) -> Result<(AppContext, Vec<String>)> {
    let (vault, selected) = {
        let _lock = util::lock_exclusive()?;
        let mut vault = store::switch_metadata_locked()?;
        let selected = refresh_selection(&vault, list)?;
        store::load_refresh_accounts(&mut vault, &selected)?;
        (vault, selected)
    };
    Ok((load_context_for(Some((vault, &selected)))?, selected))
}

fn load_context_for(selection: Option<(Vault, &[String])>) -> Result<AppContext> {
    util::ensure_layout()?;
    let config = store::load_config()?;
    let active = store::read_active_credential()?;
    let credential_email = active.as_ref().and_then(|c| c.email());
    let check_active = selection.as_ref().is_none_or(|(_, list)| {
        credential_email
            .as_ref()
            .is_none_or(|email| list.iter().any(|s| s.eq_ignore_ascii_case(email)))
    });
    let read = || match selection {
        Some((vault, _)) => Ok(vault),
        None => store::read_vault(),
    };
    // Keep IDE discovery separate from desktop restart/kill logic.
    let (mut vault, session) = if active.is_some() && check_active {
        std::thread::scope(|scope| -> Result<_> {
            let session = scope.spawn(|| {
                credential_email
                    .as_deref()
                    .and_then(|email| LocalSession::matching_ide(&crate::ide::ide_daemons(), email))
                    .or_else(|| util::current_daemon().as_ref().and_then(LocalSession::load))
            });
            let vault = read()?;
            Ok((vault, session.join().ok().flatten()))
        })?
    } else {
        (read()?, None)
    };
    let mut state = store::load_state()?;
    let reported_email = session.as_ref().map(|ls| ls.email.clone());
    let (active_email, identity_mismatch) = active_identity(
        credential_email.clone(),
        reported_email,
        state.last_active.clone(),
    );

    if let (Some(cred), Some(email)) = (&active, &credential_email)
        && check_active
        && !identity_mismatch
    {
        let ls_name = session.as_ref().and_then(|ls| ls_name(&ls.status));
        if active_update(vault.find_email(email), email, cred, ls_name.as_deref()).is_some() {
            let (_, updated) = store::update_vault(|vault| {
                if let Some(account) =
                    active_update(vault.find_email(email), email, cred, ls_name.as_deref())
                {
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

/// Config without the keyring/vault/session discovery in `load_context`
/// (used by `ag add`, which needs only OAuth client settings).
pub fn config_only() -> Result<Config> {
    util::ensure_layout()?;
    store::load_config()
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
    if ctx
        .state
        .get_cache(&job.email)
        .is_none_or(|c| !c.reauth_required && c.last_error.is_none())
        && let Some(ls) = &ctx.session
        && let Some(quota) = ls.quota_for(&job, force)
        && !quota.model_only()
    {
        return RefreshResult::Local(quota, util::now_ts());
    }
    // Per-job wall-clock budget: the sequential calls below each carry their
    // own timeout, but one slow account must not delay the whole refresh
    // without bound (queued jobs start their clock when a worker picks them).
    let deadline = Instant::now() + Duration::from_secs(240);
    RefreshResult::Cloud(Box::new(refresh_one(job, &ctx.config, api, deadline)))
}

fn refresh_one(job: Job, config: &Config, api: &ApiClient, deadline: Instant) -> AccountFetch {
    let original_credential = job.credential.clone();
    let mut cred = job.credential;
    let mut error = None;
    let mut reauth = false;
    let mut name = None;
    let now = util::now_ts();

    let renewal = auth::ensure_fresh(&mut cred, config);
    let can_retry_401 = matches!(renewal, RefreshOutcome::StillValid);
    let fresh_failed = matches!(renewal, RefreshOutcome::Error(_));
    match renewal {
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
            error = Some(format!("token refresh failed: {msg}"));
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
    let needs_tier = (tier.is_none() || tier_fetched_at.map(|ts| now - ts > 600).unwrap_or(true))
        && Instant::now() < deadline
        && !util::interrupted();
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
    if !reauth && credential_valid && Instant::now() < deadline && !util::interrupted() {
        match api.quota(&cred, project.as_deref()) {
            Ok(q) => {
                quota = Some(q);
                if !fresh_failed {
                    error = None;
                }
            }
            // A quota response cannot prove renewal succeeded. Preserve the
            // original failure, and never renew a newly issued token twice.
            Err(_) if fresh_failed => {}
            Err(QuotaError::Unauthorized) if can_retry_401 => {
                if Instant::now() >= deadline {
                    error = Some("refresh timed out".into());
                } else if cred.refresh_token().is_some() {
                    match auth::refresh_token(config, &cred) {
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
                        RefreshOutcome::Error(msg) => {
                            error = Some(format!("token refresh failed: {msg}"))
                        }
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

// Resolve the entire list before starting any quota requests. Follow the
// selected identities, not their positions, if the vault changes mid-refresh.
fn refresh_selection(vault: &Vault, list: &str) -> Result<Vec<String>> {
    let mut selected = Vec::new();
    for query in list.split(',') {
        if query.trim().starts_with('-') {
            bail!("invalid account reference: {query}");
        }
        let index = resolve_index(&vault.accounts, query)?;
        let email = &vault.accounts[index].email;
        if !selected.contains(email) {
            selected.push(email.clone());
        }
    }
    Ok(selected)
}

/// Optimistically show cached views and stream quota updates as each account
/// finishes fetching in parallel. Inside the TTL, check only the active
/// IDE account against its hub. Forced refreshes ask for fresh data for all.
pub fn refresh_views_streaming(
    ctx: &AppContext,
    force: bool,
    selection: Option<&[String]>,
    on_update: &mut dyn FnMut(&[AccountView], usize),
) -> Result<RefreshOutput> {
    let config = &ctx.config;
    let now = util::now_ts();
    let ttl = config.cache_ttl().as_secs() as i64;

    let snapshot_vault = &ctx.vault;
    let snapshot_state = &ctx.state;
    let snapshot_active_email = &ctx.active_email;

    let selected = |email: &str| {
        selection.is_none_or(|list| list.iter().any(|e| e.eq_ignore_ascii_case(email)))
    };
    let mut jobs: Vec<Job> = snapshot_vault
        .accounts
        .iter()
        .filter(|account| selected(&account.email))
        .filter_map(|account| {
            let cache = snapshot_state.get_cache(&account.email);
            let stale = force
                || cache.is_some_and(|c| c.last_error.is_some() && !c.reauth_required)
                || ctx
                    .session
                    .as_ref()
                    .is_some_and(|ls| ls.live_ide_account(&account.email))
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
    live_views.retain(|view| selected(&view.email));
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
                    let job = queue
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .next();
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
                    if util::interrupted() {
                        break;
                    }
                    if pending > 0 {
                        on_update(&live_views, pending);
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        Ok(spawned)
    })?;

    if util::interrupted() {
        bail!("interrupted by user");
    }
    let saving = Instant::now();
    let _lock = util::lock_exclusive()?;
    let mut vault = if let Some(emails) = selection {
        let mut vault = store::switch_metadata_locked()?;
        store::load_refresh_accounts(&mut vault, emails)?;
        vault
    } else {
        store::read_vault_locked()?
    };
    let mut state = store::load_state()?;
    let active = store::read_active_credential()?;
    // Identity priority: the freshly-read active credential, then the
    // identity derived at load time (which may come from the language
    // server for anonymous credentials), then the on-disk snapshot. The
    // load-time value must win over disk: when they differ, disk is the
    // stale one (load_context only ever *enriches* the in-memory copy).
    // A concurrent switch is still caught below via last_switch_ts.
    let active_email = active
        .as_ref()
        .and_then(|c| c.email())
        .or_else(|| ctx.active_email.clone())
        .or_else(|| state.last_active.clone())
        .filter(|email| vault.find_email(email).is_some());

    // A switch may have finished while local or cloud requests were in flight.
    // Verify the session before applying any of this refresh's changes.
    let ls_sync = ctx.session.as_ref().filter(|ls| {
        selected(&ls.email)
            && active_email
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

    store::write_vault_locked(&vault)?;
    store::save_state(&state)?;
    drop(_lock);

    let mut views = views_from(
        &vault,
        &state,
        active_email.as_deref(),
        active.as_ref(),
        true,
    );
    views.retain(|view| selected(&view.email));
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

/// Compare the first group's real time windows at full precision. A second
/// group or an individual model estimate cannot compensate for an empty window.
pub fn best_account(views: &[AccountView], since: i64) -> Result<&AccountView> {
    let mut best: Option<(&AccountView, f64)> = None;
    for view in views {
        if view.error.is_some()
            || view.reauth_required
            || view.fetched_at.is_none_or(|ts| ts < since)
        {
            continue;
        }
        let Some(group) = view.quota.as_ref().and_then(|q| q.groups.first()) else {
            continue;
        };
        let Some(score) = group
            .buckets
            .iter()
            .filter(|b| matches!(b.period(), Some("weekly" | "5h")))
            .map(|b| b.remaining)
            .reduce(f64::min)
        else {
            continue;
        };
        if score > 0.0
            && best.is_none_or(|(prev, top)| {
                score > top || (score == top && view.active && !prev.active)
            })
        {
            best = Some((view, score));
        }
    }
    best.map(|(view, _)| view)
        .context("no healthy account has available quota; run ag -r to check")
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
                && v.error.is_none()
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

/// Honor the profile preference on every switching path.
fn mark_onboarding(config: &Config, state: &mut State, email: &str, args: &[String]) {
    if !config.skip_onboarding {
        return;
    }
    let _ = handle_onboarding_write(crate::onboarding::mark_accepted(email, args), state, email);
}

pub enum SwitchTarget<'a> {
    Query(&'a str),
    SelectedEmail(&'a str),
}

enum Pick {
    Choice(usize),
    Cancel,
    Invalid,
}

/// Parse one picker answer: a candidate's serial number, its exact
/// address/local part, or q/empty to cancel.
fn parse_pick(accounts: &[SavedAccount], candidates: &[usize], answer: &str) -> Pick {
    let a = answer.trim();
    if a.is_empty()
        || a.eq_ignore_ascii_case("q")
        || a.eq_ignore_ascii_case("quit")
        || a.eq_ignore_ascii_case("cancel")
    {
        return Pick::Cancel;
    }
    if a.chars().all(|c| c.is_ascii_digit())
        && let Ok(n) = a.parse::<usize>()
        && n > 0
        && candidates.contains(&(n - 1))
    {
        return Pick::Choice(n - 1);
    }
    for &idx in candidates {
        let email = &accounts[idx].email;
        let local = email.split('@').next().unwrap_or("");
        if email.eq_ignore_ascii_case(a) || local.eq_ignore_ascii_case(a) {
            return Pick::Choice(idx);
        }
    }
    Pick::Invalid
}

/// Resolve a free-text query to one account, prompting when several match
/// at the best rank. Serial numbers keep their strict index semantics;
/// non-interactive stdin (EOF) degrades to the usual ambiguous error.
pub fn resolve_account(accounts: &[SavedAccount], query: &str) -> Result<usize> {
    use std::io::{BufRead, Write};
    let q = query.trim();
    if !q.is_empty() && q.chars().all(|c| c.is_ascii_digit()) {
        return resolve_index(accounts, q);
    }
    let candidates = best_match_candidates(accounts, q);
    match candidates.as_slice() {
        [] => resolve_index(accounts, q),
        [one] => Ok(*one),
        many => {
            let many: Vec<usize> = many.to_vec();
            let mut stderr = std::io::stderr().lock();
            let _ = writeln!(stderr, "'{q}' matches multiple accounts:");
            for &idx in &many {
                let _ = writeln!(stderr, "  {}) {}", idx + 1, accounts[idx].email);
            }
            let numbers: Vec<String> = many.iter().map(|i| (i + 1).to_string()).collect();
            loop {
                let _ = write!(
                    stderr,
                    "Switch to which number? ({} or q): ",
                    numbers.join("/")
                );
                let _ = stderr.flush();
                let mut line = String::new();
                let read = std::io::stdin().lock().read_line(&mut line);
                match read {
                    Ok(0) | Err(_) => {
                        let emails: Vec<&str> =
                            many.iter().map(|&i| accounts[i].email.as_str()).collect();
                        bail!(
                            "'{q}' is ambiguous: {}. Re-run with a number, e.g. `ag {}`.",
                            emails.join(", "),
                            many[0] + 1
                        );
                    }
                    Ok(_) => match parse_pick(accounts, &many, &line) {
                        Pick::Choice(idx) => return Ok(idx),
                        Pick::Cancel => bail!("cancelled"),
                        Pick::Invalid => {
                            let _ = writeln!(
                                stderr,
                                "Please enter one of: {} (or q).",
                                numbers.join(", ")
                            );
                        }
                    },
                }
            }
        }
    }
}

// Once selected, never reinterpret a disappeared email as a prefix.
fn exact_index(vault: &Vault, email: &str) -> Result<usize> {
    let key = crate::model::normalize_email(email);
    vault
        .accounts
        .iter()
        .position(|a| crate::model::normalize_email(&a.email) == key)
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
        SwitchTarget::Query(query) => resolve_account(&vault.accounts, query)?,
        SwitchTarget::SelectedEmail(email) => exact_index(&vault, email)?,
    };
    let target_email = vault.accounts[idx].email.clone();
    let active_email = active.as_ref().and_then(|c| c.email());
    let already_active = active_email
        .as_ref()
        .map(|e| e.eq_ignore_ascii_case(&target_email))
        .unwrap_or(false);

    store::load_switch_accounts(&mut vault, idx, active_email.as_deref())?;
    if already_active {
        let ide = crate::ide::Ide::discover(config.ui_reload);
        ide.notify();
        // Still do the housekeeping a real switch would: repair a stale
        // onboarding modal, snapshot the active credential into the vault if
        // Antigravity rotated it, and refresh usage metadata. This makes
        // `ag <current>` a valid repair command.
        let mut state = store::load_state()?;
        let app_pid = util::find_app_pid();
        let app_args = app_pid.map(util::app_args).unwrap_or_default();
        mark_onboarding(config, &mut state, &target_email, &app_args);
        if let Some(cred) = &active {
            sync_active(&mut vault.accounts[idx], cred);
        }
        ide.verify(&target_email)?;
        finish_switch(&mut vault, &mut state, &target_email)?;
        ide.after_switch(config, &target_email);
        return Ok(SwitchOutcome {
            email: target_email,
            restarted: false,
            hot_swap: false,
            ui_reloaded: false,
            ide_running: ide.running(),
            app_was_running: app_pid.is_some(),
            already_active: true,
            duration_ms: started.elapsed().as_millis(),
        });
    }

    let mut state = store::load_state()?;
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
    // The token refresh above can take seconds; snapshot the app/daemon
    // only now so path decisions below (app-not-running fast path, hot-swap
    // target) are not made from a stale view of the running app.
    let daemon = util::current_daemon();
    let app_pid = util::find_app_pid();
    let app_args = app_pid.map(util::app_args).unwrap_or_default();
    // Remember the window's current route (e.g. the open conversation) so
    // it can be restored after a restart/reload changes the serving port.
    let route = daemon
        .as_ref()
        .and_then(|_| cdp::app_port(&app_args))
        .and_then(cdp::current_route);
    // Credentials without an embedded email (legacy vaults) cannot be
    // identity-checked locally. Verify against Google's userinfo endpoint
    // before this credential can be installed as the active account.
    if !target.email_known()
        && let Some(access) = target.access_token().map(str::to_string)
    {
        match auth::verify_access_token_email(&access) {
            Ok(email) if email.eq_ignore_ascii_case(&target_email) => {
                target.set_email(&email);
            }
            Ok(email) => {
                bail!(
                    "the saved credential for {target_email} belongs to {email}; refusing to switch. Run `ag add` to sign in again."
                );
            }
            Err(e) => {
                bail!(
                    "could not verify the saved credential for {target_email} ({e}); refusing to switch. Run `ag add` to sign in again."
                );
            }
        }
    }
    let mut changed = vault.accounts[idx].credential != target.value;
    if changed {
        vault.accounts[idx].set_credential(&target);
    }
    stamp("target credential ready");

    // Re-read the active credential: Antigravity may have rotated it while
    // the refresh was in flight, and the snapshot above can be stale.
    let active_now = store::read_active_credential()?;
    let (active_cred, email) = match (&active_now, &active_email) {
        (Some(cred), Some(email))
            if cred.email().is_some_and(|e| e.eq_ignore_ascii_case(email)) =>
        {
            (Some(cred), Some(email.clone()))
        }
        _ => (None, None),
    };
    if let (Some(active_cred), Some(email)) = (&active_cred, &email)
        && let Some(account) = vault.find_email_mut(email)
    {
        changed |= sync_active(account, active_cred);
    }

    // Persist renewed credentials before the swap. Otherwise finish_switch
    // will write the usage metadata in a single pass.
    if changed {
        store::write_vault_locked(&vault)?;
        stamp("vault saved");
    }

    let ide = crate::ide::Ide::discover(config.ui_reload);
    with_switch_rollback(
        || {
            store::write_active_credential(&target)?;
            ide.notify();
            Ok(())
        },
        || {
            if config.skip_onboarding
                && let Some(email) = active_email.as_deref()
            {
                let _ = crate::onboarding::mark_accepted(email, &app_args);
            }
            restore_previous(active.as_ref(), app_pid.is_some(), &app_args, &ide)
        },
        |apply, mark_touched| {
            if app_pid.is_none() {
                apply()?;
                mark_onboarding(config, &mut state, &target_email, &app_args);
                ide.verify(&target_email)?;
                finish_switch(&mut vault, &mut state, &target_email)?;
                ide.after_switch(config, &target_email);
                return Ok(SwitchOutcome {
                    email: target_email,
                    restarted: false,
                    hot_swap: false,
                    ui_reloaded: false,
                    ide_running: ide.running(),
                    app_was_running: false,
                    already_active: false,
                    duration_ms: started.elapsed().as_millis(),
                });
            }

            if config.fast_switch
                && let Some(d) = &daemon
            {
                progress(&format!("Switching to {target_email}..."));
                match fast_swap(d, active.as_ref(), apply, &target_email, mark_touched) {
                    Ok(()) => {
                        stamp("hot swap verified");
                        mark_onboarding(config, &mut state, &target_email, &app_args);
                        ide.verify(&target_email)?;
                        finish_switch(&mut vault, &mut state, &target_email)?;
                        ide.after_switch(config, &target_email);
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
                        if let Some(d) = &daemon {
                            restore_route(&route, &app_args, d.http_port);
                        }
                        stamp("finished");
                        return Ok(SwitchOutcome {
                            email: target_email,
                            restarted: false,
                            hot_swap: true,
                            ui_reloaded,
                            ide_running: ide.running(),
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

            mark_onboarding(config, &mut state, &target_email, &app_args);
            let restart_log = store::load_restarts();
            let recent = store::recent_kills(&restart_log);
            let old_ls = daemon.as_ref().map(|d| d.pid).or_else(util::find_ls_pid);

            let new_daemon: DaemonInfo = if recent.len() >= 2 || old_ls.is_none() {
                progress("Restarting Antigravity...");
                let d = full_restart(
                    apply,
                    app_pid.unwrap_or(0),
                    &app_args,
                    progress,
                    mark_touched,
                )?;
                let _ = store::save_restarts(&store::RestartLog::default());
                d
            } else {
                let Some(old_pid) = old_ls else {
                    bail!("internal error: language server disappeared during switch");
                };
                progress("Restarting Antigravity's language server...");
                // Write the credential first: if it fails, nothing has been
                // disturbed yet. The running LS ignores keyring changes, so
                // the write is safe to do before the kill.
                apply()?;
                stamp("active credential written");
                // From here on the switch is destructive: a failure must
                // trigger restore of the previous account.
                mark_touched();
                util::send_signal(old_pid, util::SIGTERM);
                let exited = util::wait_pid_gone(old_pid, Duration::from_millis(600));
                stamp(if exited {
                    "language server exited"
                } else {
                    "language server did not exit"
                });
                if !exited {
                    util::send_signal(old_pid, util::SIGKILL);
                    let _ = util::wait_pid_gone(old_pid, Duration::from_secs(1));
                }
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
                        full_restart(
                            apply,
                            app_pid.unwrap_or(0),
                            &app_args,
                            progress,
                            mark_touched,
                        )?
                    }
                }
            };

            progress("Verifying the active account...");
            verify_active(&new_daemon, &target_email)
                .context("the switch could not be verified")?;
            stamp("account verified");

            ide.verify(&target_email)?;
            finish_switch(&mut vault, &mut state, &target_email)?;
            ide.after_switch(config, &target_email);
            restore_route(&route, &app_args, new_daemon.http_port);
            stamp("finished");
            Ok(SwitchOutcome {
                email: target_email,
                restarted: true,
                hot_swap: false,
                ui_reloaded: true,
                ide_running: ide.running(),
                app_was_running: true,
                already_active: false,
                duration_ms: started.elapsed().as_millis(),
            })
        },
    )
}

/// A working access token can mask a missing renewal grant until it expires.
/// A temporary API failure by itself does not justify replacing credentials.
pub fn needs_repair(view: &AccountView, saved: &SavedAccount) -> bool {
    view.reauth_required
        || !saved
            .credential()
            .is_ok_and(|c| c.refresh_token().is_some())
}

// Recheck the exact saved account on both sides of the browser interaction.
fn repair_vault_locked(expected: &SavedAccount) -> Result<Vault> {
    let mut vault = store::switch_metadata_locked()?;
    store::load_refresh_accounts(&mut vault, std::slice::from_ref(&expected.email))?;
    let index = exact_index(&vault, &expected.email)?;
    if vault.accounts[index].credential != expected.credential {
        bail!("saved credentials changed during repair; run ag repair again");
    }
    Ok(vault)
}

pub fn prepare_repair(expected: &SavedAccount) -> Result<()> {
    // Missing credentials have no refresh job to record their failure. Keep
    // that status visible offline if the browser flow is interrupted.
    let _lock = util::lock_exclusive()?;
    repair_vault_locked(expected)?;
    let mut state = store::load_state()?;
    let cache = state.cache_for(&expected.email);
    if !cache.reauth_required {
        cache.reauth_required = true;
        cache.last_error =
            Some("sign-in required: missing saved credentials or refresh token".into());
        store::save_state(&state)?;
    }
    Ok(())
}

fn check_replacement(expected: &SavedAccount, replacement: &SavedAccount) -> Result<Credential> {
    let cred = replacement.credential()?;
    if !replacement.email.eq_ignore_ascii_case(&expected.email) || !cred.belongs_to(&expected.email)
    {
        bail!(
            "expected {}, received a different Google identity; nothing was saved",
            expected.email
        );
    }
    if cred.refresh_token().is_none() || cred.access_token().is_none() {
        bail!("Google did not return a usable sign-in");
    }
    Ok(cred)
}

/// Never hold the vault lock during browser interaction or a network request.
pub fn repair_account(
    expected: &SavedAccount,
    replacement: SavedAccount,
    config: &Config,
    progress: &dyn Fn(&str),
) -> Result<()> {
    let email = &expected.email;
    let cred = check_replacement(expected, &replacement)?;
    let quota = match ApiClient::new(config)?.quota(&cred, None) {
        Ok(quota) => Some(quota),
        Err(QuotaError::ValidationRequired { .. }) => None,
        Err(error) => bail!("could not verify the new sign-in: {error}"),
    };
    {
        let _lock = util::lock_exclusive()?;
        let mut vault = repair_vault_locked(expected)?;
        let current = vault
            .find_email_mut(email)
            .context("account is no longer saved")?;
        if util::interrupted() {
            bail!("repair interrupted");
        }
        current.set_credential(&cred);
        if replacement.name.is_some() {
            current.name = replacement.name;
        }
        store::write_vault_locked(&vault)?;
        if let Some(quota) = quota {
            let mut state = store::load_state()?;
            let cache = state.cache_for(email);
            cache.reauth_required = false;
            cache.last_error = None;
            cache.token_expires_at = cred.expires_at();
            cache.quota = Some(quota);
            cache.fetched_at = Some(util::now_ts());
            return store::save_state(&state);
        }
    }
    complete_account_verification(email, config, progress)?;
    let ctx = load_context()?;
    let out = refresh_views_streaming(
        &ctx,
        true,
        Some(std::slice::from_ref(email)),
        &mut |_, _| {},
    )?;
    if out
        .views
        .first()
        .is_none_or(|v| v.error.is_some() || v.reauth_required)
    {
        bail!("sign-in saved but verification could not be confirmed");
    }
    Ok(())
}

/// Outcome of `complete_account_verification`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VerificationOutcome {
    /// Quota API already accepts the account; nothing to do.
    AlreadyHealthy,
    /// The account required interactive verification and it completed.
    Completed,
}

fn validation_url_for(cred: &Credential, config: &Config) -> Result<Option<String>, String> {
    let api = ApiClient::new(config).map_err(|e| e.to_string())?;
    match api.quota(cred, None) {
        Ok(_) => Ok(None),
        Err(QuotaError::ValidationRequired { url, .. }) => Ok(Some(url)),
        Err(e) => Err(e.to_string()),
    }
}

fn poll_credential(email: &str, vault_cred: &Credential, config: &Config) -> Result<Credential> {
    // The in-app sign-in may rotate the active keyring credential; prefer it
    // whenever it now belongs to this account.
    let mut cred = match store::read_active_credential()? {
        Some(active)
            if active
                .email()
                .is_some_and(|e| e.eq_ignore_ascii_case(email)) =>
        {
            active
        }
        _ => vault_cred.clone(),
    };
    match auth::ensure_fresh(&mut cred, config) {
        RefreshOutcome::StillValid | RefreshOutcome::Refreshed(_) => Ok(cred),
        RefreshOutcome::ReauthRequired(msg) => {
            bail!("{email} needs to sign in again ({msg}). Run `ag add` to refresh it.")
        }
        RefreshOutcome::Error(msg) => bail!("could not refresh {email}: {msg}"),
    }
}

/// Return the window to the route captured before the switch (e.g. the
/// open conversation) when a restart/reload landed elsewhere. The route is
/// a path+query on the language server's HTTP origin; the port changes
/// across restarts, so rebuild it against the current daemon port.
fn restore_route(route: &Option<String>, app_args: &[String], ls_http_port: u16) {
    let Some(route) = route.as_deref() else {
        return;
    };
    if route.starts_with("/onboarding") {
        return;
    }
    let Some(port) = cdp::app_port(app_args) else {
        return;
    };
    // Raise/focus the window first: an occluded Electron window throttles
    // JS timers, so the app may neither finish loading the new account nor
    // accept navigation until the user clicks it. Focusing un-throttles it.
    let _ = cdp::bring_to_front(port);
    // The window may still be landing (onboarding redirect, placeholder
    // pages) right after a restart, and the app's own router can redirect
    // away from the captured route *after* an initial match (observed:
    // reload lands on the conversation URL, then the router settles to
    // `/` seconds later). So do not exit on the first match: require the
    // route to be stable for a couple of seconds (and a minimum settle
    // time) before returning, re-navigating whenever it drifts.
    let started = Instant::now();
    let deadline = started + Duration::from_secs(12);
    let trivial = route == "/";
    let mut navigations = 0;
    let mut matched_since: Option<Instant> = None;
    while Instant::now() < deadline {
        if util::interrupted() {
            return;
        }
        match cdp::current_route(port) {
            Some(current) if current == route => {
                let since = *matched_since.get_or_insert_with(Instant::now);
                let settled = trivial
                    || (since.elapsed() >= Duration::from_secs(2)
                        && started.elapsed() >= Duration::from_secs(3));
                if settled {
                    return;
                }
            }
            Some(_) => {
                matched_since = None;
                if navigations < 4 {
                    let url = format!("http://127.0.0.1:{ls_http_port}{route}");
                    let _ = cdp::navigate(port, &url);
                    navigations += 1;
                } else if started.elapsed() >= Duration::from_secs(3) {
                    // The app refuses this route under the new account
                    // (e.g. conversation belongs to the previous account's
                    // backend); stop fighting its router.
                    return;
                }
            }
            None => matched_since = None,
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// Finish the in-app sign-in step when the window is stuck on the
/// onboarding page: click its "Continue with Google" button over DevTools
/// (which opens the browser OAuth flow), wait for the page to clear, then
/// reload the window. Best effort throughout — except one hazard: the
/// browser flow signs in whichever Google account the browser defaults
/// to, which may not be `email`. If the active credential afterwards
/// belongs to someone else, switch back to the intended account.
fn finish_in_app_sign_in(
    email: &str,
    config: &Config,
    app_args: &[String],
    progress: &dyn Fn(&str),
) {
    if let Some(port) = cdp::app_port(app_args)
        && matches!(cdp::click_onboarding_sign_in(port), Ok(true))
    {
        progress("Completing sign-in in Antigravity (approve in the browser if asked)...");
        if cdp::wait_onboarding_cleared(port, Duration::from_secs(180)) {
            let signed_in = store::read_active_credential()
                .ok()
                .flatten()
                .and_then(|c| c.email());
            if let Some(other) = signed_in
                && !other.eq_ignore_ascii_case(email)
            {
                progress(&format!(
                    "The browser signed in {other}; switching back to {email}..."
                ));
                let _ = switch_to(SwitchTarget::SelectedEmail(email), config, progress);
            }
        } else {
            eprintln!(
                "warning: Antigravity still shows its sign-in screen. Click \
                 \"Continue with Google\" in the window and approve in the browser."
            );
        }
    }
    if let Some(port) = cdp::app_port(app_args) {
        let _ = cdp::reload_renderer(port);
    }
}

/// Drive the in-app sign-in surface for `email`: install it as the active
/// account (full switch machinery) or, when it already is active, restart
/// the language server so the window re-renders its sign-in screen. Launches
/// the app when it is not running. Best effort: verification can also be
/// completed from the browser alone, which the caller falls back to.
fn surface_app_sign_in(email: &str, config: &Config, progress: &dyn Fn(&str)) -> Result<()> {
    let active_email = store::read_active_credential()?
        .and_then(|c| c.email())
        .unwrap_or_default();
    if active_email.eq_ignore_ascii_case(email) {
        if util::find_app_pid().is_none() {
            progress("Launching Antigravity for sign-in...");
            util::launch_app_with_args(&[])?;
            let _ = util::wait_for_new_daemon_excluding(&[], Duration::from_secs(25));
        } else if let Some(daemon) = util::current_daemon() {
            let _lock = util::lock_exclusive()?;
            progress("Restarting Antigravity's sign-in...");
            util::send_signal(daemon.pid, util::SIGTERM);
            if !util::wait_pid_gone(daemon.pid, Duration::from_secs(6)) {
                util::send_signal(daemon.pid, util::SIGKILL);
                let _ = util::wait_pid_gone(daemon.pid, Duration::from_secs(2));
            }
            let _ = util::wait_for_new_daemon(daemon.pid, Duration::from_secs(25));
        }
        return Ok(());
    }
    match switch_to(SwitchTarget::SelectedEmail(email), config, progress) {
        Ok(_) => Ok(()),
        Err(e) => {
            progress(&format!(
                "could not switch in the app ({e:#}); continuing in the browser"
            ));
            Ok(())
        }
    }
}

/// Complete interactive account verification for a just-added (or repaired)
/// account in one go:
///
/// 1. Check the quota API; healthy accounts return immediately.
/// 2. Accounts Google flags `VALIDATION_REQUIRED` need the user to re-verify
///    in a browser. Antigravity first requires its own sign-in, so surface
///    the app sign-in screen, then open Google's validation URL.
/// 3. Poll the quota API until verification clears, then sync the (possibly
///    rotated) credential back to the vault and reload the app window.
pub fn complete_account_verification(
    email: &str,
    config: &Config,
    progress: &dyn Fn(&str),
) -> Result<VerificationOutcome> {
    let vault = store::read_vault()?;
    let account = vault
        .find_email(email)
        .with_context(|| format!("{email} is not saved"))?;
    // Start with the newly saved sign-in. The active session may still
    // hold the expired grant that prompted this repair.
    let cred = account.credential()?;
    let url = validation_url_for(&cred, config)
        .map_err(|e| anyhow::anyhow!("could not check verification status: {e}"))?;
    let Some(url) = url else {
        // Quota is healthy, but the window can still be stuck on the
        // onboarding sign-in screen (e.g. after a repair). Finish that
        // step too so `ag add` leaves the app fully signed in.
        let app_args = util::find_app_pid().map(util::app_args).unwrap_or_default();
        finish_in_app_sign_in(email, config, &app_args, progress);
        return Ok(VerificationOutcome::AlreadyHealthy);
    };

    progress(&format!(
        "{email} must verify the account before Antigravity accepts it."
    ));
    surface_app_sign_in(email, config, progress)?;

    if auth::open_browser(&url) {
        progress("Finish the verification in your browser (sign in if prompted)...");
    } else {
        eprintln!("  Open this link to verify {email}:\n  {url}");
        progress("Finish the verification at the link above...");
    }

    let deadline = Instant::now() + Duration::from_secs(300);
    let mut last_error = String::new();
    let verified_cred = loop {
        if util::interrupted() {
            bail!("verification interrupted; re-run `ag add` to continue");
        }
        if Instant::now() >= deadline {
            bail!(
                "verification did not complete within 5 minutes ({last_error}). \
                 Finish it in the browser, then re-run `ag add` and sign in again."
            );
        }
        for _ in 0..20 {
            if util::interrupted() {
                bail!("verification interrupted; re-run `ag add` to continue");
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        progress("Waiting for verification to complete...");
        let candidate = poll_credential(email, &cred, config)?;
        match validation_url_for(&candidate, config) {
            Ok(None) => break candidate,
            Ok(Some(_)) => {}
            Err(e) => last_error = e,
        }
    };

    // Verification done. Persist the credential the app may have rotated,
    // mark onboarding accepted, and refresh the window label.
    let mut state = store::load_state()?;
    let vault_now = store::read_vault()?;
    let stored = vault_now
        .find_email(email)
        .map(|a| a.credential.clone())
        .unwrap_or_default();
    if verified_cred.value != stored && verified_cred.belongs_to(email) {
        store::update_vault(|vault| {
            if let Some(account) = vault.find_email_mut(email)
                && verified_cred.belongs_to(&account.email)
            {
                account.set_credential(&verified_cred);
            }
            Ok(())
        })?;
    }
    let app_args = util::find_app_pid().map(util::app_args).unwrap_or_default();
    mark_onboarding(config, &mut state, email, &app_args);
    state.last_active = Some(email.to_string());
    store::save_state(&state)?;
    finish_in_app_sign_in(email, config, &app_args, progress);
    Ok(VerificationOutcome::Completed)
}

// All paths that can install the target use this writer, including the fallback
// from a language-server restart to a full app restart. `mark_touched` must be
// called before any destructive step that precedes the credential write
// (signing out, killing the language server or the app): from that point a
// failure needs restore even though nothing was applied yet.
fn with_switch_rollback<T>(
    mut write: impl FnMut() -> Result<()>,
    restore: impl FnOnce() -> Result<()>,
    switch: impl FnOnce(&mut dyn FnMut() -> Result<()>, &dyn Fn()) -> Result<T>,
) -> Result<T> {
    let mut applied = false;
    let touched = std::cell::Cell::new(false);
    let result = switch(
        &mut || {
            write()?;
            applied = true;
            Ok(())
        },
        &|| touched.set(true),
    );
    match result {
        Err(error) if applied || touched.get() => match restore() {
            Ok(()) => Err(error.context("switch failed; restored the previous account")),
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
    mark_touched: &dyn Fn(),
) -> Result<()> {
    let timing = std::env::var_os("AGSWITCH_TIMING").is_some();
    let started = Instant::now();
    let stamp = |label: String| {
        if timing {
            eprintln!("[fast {:>5.2}s] {label}", started.elapsed().as_secs_f64());
        }
    };
    let control = LsClient::with_timeout(daemon, Duration::from_millis(400))?;
    // AuthLogout already requires a successful response before applying the
    // target. A separate GetUserStatus can wait on a remote cache refresh.
    control
        .auth_logout()
        .context("the language server refused to sign out the current account")?;
    // The running session is now signed out: destructive even if the
    // credential write below fails.
    mark_touched();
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
    // Budget sized by measurement: after logout the LS re-reads the keyring
    // on its own cycle, flipping in ~3-9s (variable). A restart costs ~6.5s
    // end-to-end, so probing up to 4s wins whenever the flip is on the fast
    // side (the common case) and bounds the loss when it is not.
    let deadline = Instant::now() + Duration::from_secs(4);
    let mut last = String::new();
    let mut attempt = 0;
    // Only GetUserStatus with the expected email can confirm the switch.
    // HasAuthToken is probed too: it reflects keyring pickup sooner.
    while Instant::now() < deadline {
        if util::interrupted() {
            bail!("interrupted by user");
        }
        let _ = control.has_auth_token();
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
        std::thread::sleep(Duration::from_millis(25));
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
    store::write_vault_locked(vault)?;
    store::save_state(state)?;
    Ok(())
}

fn full_restart(
    apply: &mut dyn FnMut() -> Result<()>,
    old_app_pid: u32,
    app_args: &[String],
    progress: &dyn Fn(&str),
    mark_touched: &dyn Fn(),
) -> Result<DaemonInfo> {
    let old_ls_pid = util::current_daemon()
        .map(|d| d.pid)
        .or_else(util::find_ls_pid);
    // Closing the app / killing the language server precedes the credential
    // write; a failure anywhere past here must trigger restore.
    mark_touched();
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
        if !util::wait_pid_gone(pid, Duration::from_millis(600)) {
            util::send_signal(pid, util::SIGKILL);
            let _ = util::wait_pid_gone(pid, Duration::from_secs(1));
        }
    }
    std::thread::sleep(Duration::from_millis(150));
    apply()?;
    // The old instance's DevTools socket may linger briefly; launching now
    // makes Chromium fail to bind the debugging port and silently run
    // without DevTools for the whole session (disabling reload/route
    // features). Wait for the port to actually refuse connections.
    if let Some(port) = cdp::app_port(app_args) {
        let deadline = Instant::now() + Duration::from_secs(10);
        let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
        while Instant::now() < deadline
            && std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(100)).is_ok()
        {
            if util::interrupted() {
                bail!("interrupted by user");
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    progress("Launching Antigravity...");
    let mut excluded = vec![old_app_pid];
    if let Some(pid) = old_ls_pid {
        excluded.push(pid);
    }
    util::launch_app_with_args(app_args)?;
    util::wait_for_new_daemon_excluding(&excluded, Duration::from_secs(25))
}

fn verify_active(daemon: &DaemonInfo, expected_email: &str) -> Result<()> {
    verify_active_with_timeout(daemon, expected_email, Duration::from_secs(8))
}

fn verify_active_with_timeout(
    daemon: &DaemonInfo,
    expected_email: &str,
    identity_timeout: Duration,
) -> Result<()> {
    let timing = std::env::var_os("AGSWITCH_TIMING").is_some();
    let started = Instant::now();
    // A freshly (re)started LS may take seconds to answer its first
    // GetUserStatus (auth validation + config fetch on the handler path).
    // Per-attempt timeouts must exceed that, or every attempt times out and
    // verification false-negatives even though the switch worked.
    let client = LsClient::with_timeout(daemon, Duration::from_secs(1))?;
    let mut last = String::new();
    let mut attempt = 0;
    let mut first_ok: Option<Instant> = None;
    loop {
        if util::interrupted() {
            bail!("interrupted by user");
        }
        let result = client.get_user_status();
        if timing {
            let detail = match &result {
                Ok(status) => ls_email(status).unwrap_or_else(|| "no email".into()),
                Err(e) => format!("error: {e:#}"),
            };
            eprintln!(
                "[verify {:>5.2}s] attempt {attempt}: {detail}",
                started.elapsed().as_secs_f64()
            );
        }
        match result {
            Ok(status) => {
                first_ok.get_or_insert_with(Instant::now);
                if let Some(email) = ls_email(&status) {
                    if email.eq_ignore_ascii_case(expected_email) {
                        return Ok(());
                    }
                    last = email;
                } else if let Some(name) = ls_name(&status) {
                    last = name;
                }
            }
            Err(e) => last = util::truncate_display(&format!("{e:#}"), 200),
        }
        attempt += 1;
        // Adaptive deadline: while no RPC has ever succeeded the LS is
        // plausibly still initializing — allow up to 25s. Once it answers,
        // 8s of wrong/no identity is conclusive.
        let give_up = match first_ok {
            Some(t) => t.elapsed() >= identity_timeout,
            None => started.elapsed() >= Duration::from_secs(25),
        };
        if give_up {
            break;
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    // A token alone cannot tell us which account the restarted app loaded.
    bail!(
        "Antigravity reports '{}' instead of '{}'",
        if last.is_empty() { "no account" } else { &last },
        expected_email
    )
}

fn restore_previous(
    previous: Option<&Credential>,
    app_was_running: bool,
    app_args: &[String],
    ide: &crate::ide::Ide,
) -> Result<()> {
    let daemon = util::current_daemon();
    let old_ls_pid = daemon.as_ref().map(|d| d.pid);
    if let Some(d) = &daemon {
        util::send_signal(d.pid, util::SIGTERM);
        if !util::wait_pid_gone(d.pid, Duration::from_secs(6)) {
            util::send_signal(d.pid, util::SIGKILL);
            let _ = util::wait_pid_gone(d.pid, Duration::from_secs(2));
        }
    }
    match previous {
        Some(cred) => store::write_active_credential(cred)?,
        None => store::delete_active_credential()?,
    }
    ide.notify();
    if app_was_running {
        // The failed switch may have closed the app or killed its language
        // server. Relaunch if needed, wait for the server, and verify the
        // restored identity instead of merely hoping the keyring is enough
        // (the previous session may already have been signed out).
        if util::find_app_pid().is_none() {
            util::launch_app_with_args(app_args)?;
        }
        let new_daemon = match old_ls_pid {
            Some(pid) => util::wait_for_new_daemon(pid, Duration::from_secs(25))?,
            None => util::wait_for_new_daemon_excluding(&[], Duration::from_secs(25))?,
        };
        if let Some(email) = previous.and_then(|c| c.email()) {
            verify_active(&new_daemon, &email)
                .context("the restored credential could not be verified")?;
        }
    }
    if let Some(email) = previous.and_then(|c| c.email()) {
        ide.verify(&email)?;
    }
    Ok(())
}

pub fn find_account(query: &str) -> Result<SavedAccount> {
    let vault = store::read_vault()?;
    let idx = resolve_account(&vault.accounts, query)?;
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
    store::write_vault_locked(&vault)?;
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
    state.accounts.remove(&crate::model::normalize_email(email));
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
pub(crate) mod tests {
    use super::*;

    fn imported_job(expiry: Value) -> Job {
        let credential = Credential::from_value(serde_json::json!({
            "id_token_email":"a@test.dev",
            "token":{"expiry":expiry, "access_token":"active", "refresh_token":"fixture"}
        }))
        .unwrap();
        Job {
            email: "a@test.dev".into(),
            credential,
            cached_tier: Some(TierData::default()),
            tier_fetched_at: Some(util::now_ts()),
        }
    }

    fn fixture_config() -> Config {
        Config {
            client_id: Some("custom".into()),
            client_secret: Some("fixture".into()),
            ua_version_override: Some("test".into()),
            ..Default::default()
        }
    }

    #[test]
    fn unauthorized_quota_renews_at_most_once_and_preserves_the_grant() {
        use serde_json::json;
        let config = fixture_config();
        let api = ApiClient::new(&config).unwrap();
        for expired in [true, false] {
            let mut replies = vec![];
            if !expired {
                replies.push(("retrieveUserQuotaSummary", 401, json!({})));
            }
            replies.push((
                "/token",
                200,
                json!({"access_token":"new","refresh_token":""}),
            ));
            replies.push(("retrieveUserQuotaSummary", 401, json!({})));
            let job = imported_job(json!(if expired { 0 } else { util::now_ts() + 3600 }));
            let result = crate::http::fixture::run(replies, || {
                refresh_one(job, &config, &api, Instant::now() + Duration::from_secs(5))
            });
            assert!(result.error.is_some());
            assert!(result.credential.access_token() == Some("new"));
            assert!(result.credential.refresh_token() == Some("fixture"));
        }
    }

    #[test]
    fn successful_quota_does_not_hide_failure_to_renew_imported_session() {
        use serde_json::json;
        let config = fixture_config();
        let api = ApiClient::new(&config).unwrap();
        let quota = json!({"groups":[{"displayName":"Gemini","buckets":[{"bucketId":"gemini-weekly","remainingFraction":1.0}]}]});
        for expiry in [Value::Null, json!(util::now_ts() + 30)] {
            for status in [200, 401, 403] {
                let job = imported_job(expiry.clone());
                let result = crate::http::fixture::run(
                    [
                        ("/token", 400, json!({"error":"unauthorized_client"})),
                        ("retrieveUserQuotaSummary", status, quota.clone()),
                    ],
                    || refresh_one(job, &config, &api, Instant::now() + Duration::from_secs(5)),
                );
                assert_eq!(result.quota.is_some(), status == 200);
                assert!(result.error.unwrap().contains("unauthorized_client"));
                assert!(!result.reauth);
            }
        }
    }

    #[test]
    fn session_sync_keeps_newer_vault_tokens_and_original_grant_type() {
        let mut account = saved("a@test.dev");
        account.credential["token"] =
            serde_json::json!({"expiry":200,"refresh_token":"grant","access_token":"newer"});
        let mut active = account.credential().unwrap();
        active.value["unified"] = true.into();
        active.value["token"]["expiry"] = 100.into();
        let named = active_update(Some(&account), &account.email, &active, Some("Alice")).unwrap();
        assert_eq!(named.name.as_deref(), Some("Alice"));
        assert_eq!(named.credential, account.credential);
        active.value["token"]["expiry"] = 300.into();
        assert!(sync_active(&mut account, &active));
        assert!(account.credential.get("unified").is_none());
        assert_eq!(account.credential().unwrap().expires_at(), Some(300));
        active.value["token"]["expiry"] = 400.into();
        active.value["token"]["refresh_token"] = Value::Null;
        assert!(!sync_active(&mut account, &active));
        active.value["token"]["refresh_token"] = "different".into();
        assert!(sync_active(&mut account, &active));
        assert_eq!(account.credential["unified"], true);
    }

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
    fn refresh_selection_validates_all_targets_and_deduplicates_aliases() {
        let mut vault = Vault::default();
        vault.upsert(saved("alice@test.dev"));
        vault.upsert(saved("albert@test.dev"));
        vault.upsert(saved("bob@test.dev"));
        assert_eq!(
            refresh_selection(&vault, "3, Alice,1,bob@test.dev").unwrap(),
            ["bob@test.dev", "alice@test.dev"]
        );
        for input in ["", "1,", "1,,3", "0", "-1", "1,4", "al", "1,unknown"] {
            assert!(refresh_selection(&vault, input).is_err(), "{input}");
        }
    }

    #[test]
    fn selective_refresh_keeps_original_numbers_and_filters_invalid_credentials() {
        let mut vault = Vault::default();
        vault.upsert(saved("one@test.dev"));
        let mut missing = saved("two@test.dev");
        missing.credential = Value::Null;
        vault.upsert(missing);
        let ctx = AppContext {
            config: fixture_config(),
            vault,
            state: State::default(),
            active: None,
            active_email: None,
            session: None,
        };
        let ids = refresh_selection(&ctx.vault, "2").unwrap();
        let mut frames = 0;
        let result = refresh_views_streaming(&ctx, true, Some(&ids), &mut |rows, pending| {
            assert_eq!(pending, 0);
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].number, 2);
            frames += 1;
        })
        .unwrap();
        assert_eq!(frames, 1);
        assert!(result.views[0].reauth_required);
    }

    fn candidate(number: usize, weekly: f64, five: Option<f64>) -> AccountView {
        let mut buckets = vec![serde_json::json!({"id":"wk","name":"Weekly","remaining":weekly})];
        if let Some(five) = five {
            buckets.push(serde_json::json!({"id":"5h","name":"5h","remaining":five}));
        }
        AccountView {
            number,
            fetched_at: Some(100),
            saved: true,
            quota: Some(
                serde_json::from_value(serde_json::json!({"groups":[
                    {"name":"Primary", "buckets":buckets},
                    {"name":"Extra", "buckets":[{"id":"wk","name":"Weekly","remaining":1.0}]}
                ]}))
                .unwrap(),
            ),
            ..Default::default()
        }
    }

    #[test]
    fn best_uses_limiting_window_and_precise_quota_then_prefers_active() {
        let mut views = vec![
            candidate(1, 1.0, Some(0.1)),
            candidate(2, 0.918, None),
            candidate(3, 0.919, None),
            candidate(4, 0.919, None),
        ];
        assert_eq!(best_account(&views, 100).unwrap().number, 3);
        views[3].active = true;
        assert_eq!(best_account(&views, 100).unwrap().number, 4);
        views[3].error = Some("failed".into());
        views[2].reauth_required = true;
        assert_eq!(best_account(&views, 100).unwrap().number, 2);
    }

    #[test]
    fn best_rejects_stale_exhausted_missing_and_non_window_data() {
        let mut views = vec![
            candidate(1, 1.0, Some(0.0)),
            candidate(2, 0.0, None),
            candidate(3, 1.0, None),
            candidate(4, 1.0, None),
            candidate(5, 1.0, None),
        ];
        views[2].fetched_at = Some(99);
        views[3].quota = None;
        views[4].quota.as_mut().unwrap().groups[0].buckets[0].name = "Estimate".into();
        assert!(best_account(&views, 100).is_err());
        assert!(best_account(&[], 100).is_err());
    }

    #[test]
    fn repair_skips_transient_errors_but_catches_missing_grants() {
        let mut account = saved("a@test.dev");
        let mut view = AccountView::default();
        assert!(needs_repair(&view, &account));
        account.credential["token"]["refresh_token"] = "grant".into();
        assert!(!needs_repair(&view, &account));
        view.error = Some("timeout".into());
        assert!(!needs_repair(&view, &account));
        view.reauth_required = true;
        assert!(needs_repair(&view, &account));
    }

    #[test]
    fn repair_checks_both_identities_and_requires_a_renewable_grant() {
        let old = saved("a@test.dev");
        let mut new = saved("A@test.dev");
        assert!(check_replacement(&old, &new).is_err());
        new.credential["token"]["refresh_token"] = "new".into();
        new.credential["id_token_email"] = "a@test.dev".into();
        assert!(check_replacement(&old, &new).is_ok());
        new.credential["id_token_email"] = "other@test.dev".into();
        assert!(check_replacement(&old, &new).is_err());
        new.email = "other@test.dev".into();
        assert!(check_replacement(&old, &new).is_err());
    }

    #[test]
    fn repair_distinguishes_revocation_from_temporary_errors() {
        let config = fixture_config();
        let api = ApiClient::new(&config).unwrap();
        for (status, code, needs_login) in
            [(400, "invalid_grant", true), (503, "unavailable", false)]
        {
            let mut replies = vec![("/token", status, serde_json::json!({"error":code}))];
            if !needs_login {
                replies.push(("retrieveUserQuotaSummary", 401, serde_json::json!({})));
            }
            let result = crate::http::fixture::run(replies, || {
                refresh_one(
                    imported_job(0.into()),
                    &config,
                    &api,
                    Instant::now() + Duration::from_secs(3),
                )
            });
            assert_eq!(result.reauth, needs_login);
            assert!(result.error.is_some());
        }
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
            |apply, _mark| {
                apply()?;
                assert_eq!(keyring.get(), "target");
                bail!("daemon startup timeout")
            },
        );
        assert!(format!("{:#}", result.unwrap_err()).contains("daemon startup timeout"));
        assert_eq!(keyring.get(), "previous");
    }

    #[test]
    fn rollback_runs_after_write_or_destructive_step_and_reports_both_failures() {
        let unexpected = || -> Result<()> { panic!("unexpected rollback") };
        assert!(with_switch_rollback(|| Ok(()), unexpected, |apply, _| apply()).is_ok());
        assert!(
            with_switch_rollback(
                || Ok(()),
                unexpected,
                |_, _| Err::<(), _>(anyhow::anyhow!("before write"))
            )
            .is_err()
        );
        // Failure after a destructive step (e.g. LS killed) but before the
        // credential write must still restore the previous account.
        let restored = std::cell::Cell::new(false);
        let err = with_switch_rollback(
            || Ok(()),
            || {
                restored.set(true);
                Ok(())
            },
            |_, mark_touched| {
                mark_touched();
                Err::<(), _>(anyhow::anyhow!("keyring write failed"))
            },
        )
        .unwrap_err();
        assert!(restored.get());
        assert!(format!("{err:#}").contains("restored the previous account"));
        let err = with_switch_rollback(
            || Ok(()),
            || bail!("restore failed"),
            |apply, _| {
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
        views[0].error = Some("token refresh failed: unauthorized_client".into());
        assert!(next_account_email(&views, SortBy::Default, SortOrder::Asc, true).is_err());
        views[0].error = None;
        views[0].reauth_required = true;
        assert!(next_account_email(&views, SortBy::Quota, SortOrder::Desc, true).is_err());
    }

    pub(crate) fn mock_language_server(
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
    fn restart_requires_an_exact_account_identity() {
        for (user, accepted) in [
            (serde_json::json!({}), false),
            (serde_json::json!({"email":"wrong@ag.test"}), false),
            (serde_json::json!({"email":"RIGHT@ag.test"}), true),
        ] {
            let (daemon, server) = mock_language_server(vec![(
                "GetUserStatus",
                "{}",
                serde_json::json!({"userStatus":user}),
            )]);
            let result = verify_active_with_timeout(&daemon, "right@ag.test", Duration::ZERO);
            server.join().unwrap();
            assert_eq!(result.is_ok(), accepted);
        }
    }

    #[test]
    fn switch_waits_for_exact_email_without_rechecking_a_positive_token() {
        // HasAuthToken is probed alongside GetUserStatus (it reflects
        // keyring pickup sooner), but only an exact GetUserStatus email
        // confirms the switch — token presence alone never accepts.
        let (daemon, server) = mock_language_server(vec![
            ("HasAuthToken", "{}", serde_json::json!({"hasToken":true})),
            (
                "GetUserStatus",
                "{}",
                serde_json::json!({"userStatus":{"email":"a@test.dev.au"}}),
            ),
            ("HasAuthToken", "{}", serde_json::json!({"hasToken":true})),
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
    fn picker_accepts_serial_number_email_and_cancel() {
        let accounts = vec![
            crate::model::SavedAccount {
                email: "rohityadav.spam@gmail.com".into(),
                name: None,
                credential: serde_json::json!({"token": {}}),
                added_at: String::new(),
                last_used_at: None,
                order: 0,
            },
            crate::model::SavedAccount {
                email: "rohitkumar.spam@gmail.com".into(),
                name: None,
                credential: serde_json::json!({"token": {}}),
                added_at: String::new(),
                last_used_at: None,
                order: 1,
            },
        ];
        let candidates = vec![0, 1];
        assert!(matches!(
            parse_pick(&accounts, &candidates, "2"),
            Pick::Choice(1)
        ));
        assert!(matches!(
            parse_pick(&accounts, &candidates, "1"),
            Pick::Choice(0)
        ));
        // Prompt only offers candidates: other serial numbers are invalid.
        assert!(matches!(
            parse_pick(&accounts, &candidates, "3"),
            Pick::Invalid
        ));
        assert!(matches!(
            parse_pick(&accounts, &candidates, "RohitKumar.Spam@Gmail.com"),
            Pick::Choice(1)
        ));
        assert!(matches!(
            parse_pick(&accounts, &candidates, "q"),
            Pick::Cancel
        ));
        assert!(matches!(
            parse_pick(&accounts, &candidates, "  "),
            Pick::Cancel
        ));
        assert!(matches!(
            parse_pick(&accounts, &candidates, "spam"),
            Pick::Invalid
        ));
    }

    #[test]
    fn ide_quota_uses_matching_hub_and_rejects_mid_request_switch() {
        let status = |email| serde_json::json!({"userStatus":{"email":email}});
        let quota = serde_json::json!({"response":{"groups":[{"displayName":"Gemini Models",
            "buckets":[{"bucketId":"gemini-weekly","window":"weekly","remainingFraction":0.9896464}]}]}});
        let (other, wrong_server) =
            mock_language_server(vec![("GetUserStatus", "{}", status("a@test.dev.au"))]);
        let (hub, server) = mock_language_server(vec![
            ("GetUserStatus", "{}", status("A@test.dev")),
            (
                "RetrieveUserQuotaSummary",
                r#"{"forceRefresh":false}"#,
                quota.clone(),
            ),
            ("GetUserStatus", "{}", status("a@test.dev")),
            (
                "RetrieveUserQuotaSummary",
                r#"{"forceRefresh":true}"#,
                quota,
            ),
            ("GetUserStatus", "{}", status("other@test.dev")),
        ]);
        let ls = LocalSession::matching_ide(&[other, hub], "a@test.dev").unwrap();
        let job = Job {
            email: "a@test.dev".into(),
            credential: saved("a@test.dev").credential().unwrap(),
            cached_tier: None,
            tier_fetched_at: None,
        };
        assert!(ls.live_ide_account(&job.email));
        assert!(!ls.live_ide_account("other@test.dev"));
        let fresh = ls.quota_for(&job, false).unwrap();
        assert_eq!(util::pct(fresh.groups[0].buckets[0].remaining), 99);
        assert!(ls.quota_for(&job, true).is_none());
        wrong_server.join().unwrap();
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

#[cfg(all(test, windows))]
#[test]
#[ignore = "requires a signed-in, closed Antigravity desktop app"]
fn windows_desktop_smoke() -> Result<()> {
    ensure_closed()?;
    fn ensure_closed() -> Result<()> {
        if util::find_app_pid().is_some() || util::find_ls_pid().is_some() {
            bail!("close Antigravity before running this test");
        }
        Ok(())
    }
    let email = store::read_active_credential()?
        .and_then(|c| c.email())
        .context("sign into Antigravity first")?;
    util::launch_app_with_args(&[])?;
    let result = (|| -> Result<()> {
        let daemon = util::wait_for_new_daemon(0, Duration::from_secs(45))?;
        verify_active(&daemon, &email)?;
        let pid = util::find_app_pid().context("desktop process missing")?;
        let args = util::app_args(pid);
        let fresh = full_restart(&mut || Ok(()), pid, &args, &|_| {}, &|| {})?;
        verify_active(&fresh, &email)?;
        anyhow::ensure!(fresh.pid != daemon.pid);
        Ok(())
    })();
    anyhow::ensure!(util::terminate_app(Duration::from_secs(8)));
    result
}

/// Run only against an explicitly selected release build and real accounts.
/// Keep email addresses, token material and application output out of test logs.
#[cfg(all(test, windows))]
#[test]
#[ignore = "requires AG_TEST_EXE, two signed-in accounts and a closed desktop"]
fn windows_live_roundtrip() -> Result<()> {
    use anyhow::ensure;
    let binary = std::env::var_os("AG_TEST_EXE").context("set AG_TEST_EXE to ag.exe")?;
    ensure!(
        util::find_app_pid().is_none() && util::find_ls_pid().is_none(),
        "close the desktop first"
    );
    let original = store::read_active_credential()?.context("no active credential")?;
    let email = original.email().context("missing identity")?;
    let vault = store::read_vault()?;
    ensure!(
        vault.accounts.len() >= 2,
        "expected at least two saved accounts"
    );
    let first = exact_index(&vault, &email)?;
    let other = (first + 1) % vault.accounts.len();
    let hubs = crate::windows::ide_daemons();
    let check = |idx: usize| -> Result<()> {
        let expected = &vault.accounts[idx].email;
        for hub in &hubs {
            ensure!(util::pid_alive(hub.pid), "IDE backend exited");
            let client = LsClient::new(hub)?;
            let status = client.get_user_status()?;
            ensure!(
                crate::model::ls_email(&status).is_some_and(|v| v.eq_ignore_ascii_case(expected)),
                "IDE identity mismatch"
            );
            client.quota(true)?;
            eprintln!(
                "IDE hub {} confirmed account {} and quota",
                hub.pid,
                idx + 1
            );
        }
        let daemon = util::current_daemon().context("no live server")?;
        verify_active(&daemon, expected)?;
        let session = LocalSession::load(&daemon).context("no session")?;
        ensure!(
            expected.eq_ignore_ascii_case(&session.email),
            "desktop identity mismatch"
        );
        session.client.quota(true)?;
        let active = store::read_active_credential()?.context("missing credential")?;
        ensure!(
            active
                .email()
                .is_some_and(|v| v.eq_ignore_ascii_case(expected)),
            "Credential Manager mismatch"
        );
        eprintln!(
            "account {} confirmed in desktop, credential store and quota RPC",
            idx + 1
        );
        Ok(())
    };
    let switch = |arg: &str| -> Result<()> {
        let out = std::process::Command::new(&binary).arg(arg).output()?;
        let log = format!(
            "{} {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        for note in [
            "switched in place",
            "window refreshed",
            "LS restarted",
            "applies on next launch",
            "restored the previous account",
        ] {
            if log.contains(note) {
                eprintln!("{note}");
            }
        }
        ensure!(out.status.success(), "CLI switch failed");
        ensure!(
            !log.contains("IDE status may be stale"),
            "panel refresh failed"
        );
        Ok(())
    };
    let launch = || -> Result<()> {
        util::launch_app_with_args(&[])?;
        util::wait_for_new_daemon(0, Duration::from_secs(45))?;
        Ok(())
    };
    let close = || -> Result<()> {
        ensure!(
            util::terminate_app(Duration::from_secs(8)),
            "desktop still running"
        );
        if let Some(pid) = util::find_ls_pid() {
            ensure!(
                util::wait_pid_gone(pid, Duration::from_secs(10)),
                "server still running"
            );
        }
        Ok(())
    };
    let result = (|| -> Result<()> {
        launch()?;
        check(first)?;
        for offset in 1..=vault.accounts.len() {
            switch("next")?;
            check((first + offset) % vault.accounts.len())?;
        }
        close()?;
        switch(&(other + 1).to_string())?;
        launch()?;
        check(other)?;
        switch(&(first + 1).to_string())?;
        check(first)
    })();
    close()?;
    if !store::read_active_credential()?
        .and_then(|c| c.email())
        .is_some_and(|e| e.eq_ignore_ascii_case(&email))
        && switch(&(first + 1).to_string()).is_err()
    {
        store::write_active_credential(&original)?;
        bail!("restored original credential after CLI error");
    }
    result
}
