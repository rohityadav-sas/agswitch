use anyhow::{Result, bail};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

use crate::util;

#[derive(Clone, Debug)]
pub struct Credential {
    pub value: Value,
}

impl Credential {
    pub fn parse(text: &str) -> Result<Self> {
        let value: Value = serde_json::from_str(text)?;
        Self::from_value(value)
    }

    pub fn from_value(value: Value) -> Result<Self> {
        if !value.get("token").map(Value::is_object).unwrap_or(false) {
            bail!("credential JSON has no token object");
        }
        Ok(Self { value })
    }

    pub fn to_text(&self) -> String {
        serde_json::to_string(&self.value).unwrap_or_else(|_| "{}".into())
    }

    pub fn token(&self) -> Option<&Value> {
        self.value.get("token")
    }

    pub fn access_token(&self) -> Option<&str> {
        self.token()?.get("access_token")?.as_str()
    }

    pub fn refresh_token(&self) -> Option<&str> {
        self.token()?.get("refresh_token")?.as_str()
    }

    pub fn auth_method(&self) -> &str {
        self.value
            .get("auth_method")
            .and_then(Value::as_str)
            .unwrap_or("consumer")
    }

    pub fn email(&self) -> Option<String> {
        self.value
            .get("id_token_email")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty() && !s.ends_with("@example.com"))
    }

    pub fn writer_id(&self) -> Option<&str> {
        self.value.get("writer_id").and_then(Value::as_str)
    }

    /// Whether this credential is allowed to represent `email`.
    ///
    /// Credentials without an embedded address are accepted for backward
    /// compatibility; a known address must match.
    pub fn belongs_to(&self, email: &str) -> bool {
        self.email()
            .map(|saved| saved.eq_ignore_ascii_case(email))
            .unwrap_or(true)
    }

    pub fn expires_at(&self) -> Option<DateTime<Utc>> {
        self.token()
            .and_then(|t| t.get("expiry"))
            .and_then(Value::as_str)
            .and_then(util::parse_rfc3339)
    }

    pub fn is_expiring(&self, within: Duration) -> bool {
        match self.expires_at() {
            Some(exp) => exp <= Utc::now() + chrono::Duration::seconds(within.as_secs() as i64),
            None => true,
        }
    }

    pub fn set_tokens(
        &mut self,
        access_token: &str,
        expires_in: i64,
        refresh_token: Option<&str>,
        id_token: Option<&str>,
    ) -> Option<(Option<String>, Option<String>)> {
        if !self
            .value
            .get("token")
            .map(Value::is_object)
            .unwrap_or(false)
        {
            self.value["token"] = json!({});
        }
        let expiry = Utc::now()
            + chrono::Duration::seconds(expires_in.max(1)).max(chrono::Duration::seconds(1));
        self.value["token"]["access_token"] = json!(access_token);
        self.value["token"]["token_type"] = json!("Bearer");
        self.value["token"]["expires_in"] = json!(expires_in.max(1));
        self.value["token"]["expiry"] = json!(expiry.to_rfc3339_opts(SecondsFormat::Nanos, true));
        if let Some(rt) = refresh_token {
            self.value["token"]["refresh_token"] = json!(rt);
        }
        if self.value.get("auth_method").is_none() {
            self.value["auth_method"] = json!("consumer");
        }
        if let Some(idt) = id_token {
            let claims = decode_jwt_payload(idt);
            let email = claims
                .as_ref()
                .and_then(|c| c.get("email"))
                .and_then(Value::as_str)
                .map(str::to_string);
            let name = claims
                .as_ref()
                .and_then(|c| c.get("name"))
                .and_then(Value::as_str)
                .map(str::to_string);
            if let Some(ref e) = email {
                self.value["id_token_email"] = json!(e);
            }
            return Some((email, name));
        }
        None
    }

    pub fn set_email(&mut self, email: &str) {
        self.value["id_token_email"] = json!(email);
    }
}

pub fn decode_jwt_payload(token: &str) -> Option<Value> {
    let payload = token.split('.').nth(1)?;
    let bytes = URL_SAFE_NO_PAD.decode(payload).ok()?;
    serde_json::from_slice(&bytes).ok()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Vault {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default)]
    pub accounts: Vec<SavedAccount>,
}

fn default_version() -> u32 {
    1
}

impl Default for Vault {
    fn default() -> Self {
        Self {
            version: 1,
            accounts: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SavedAccount {
    pub email: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub label: String,
    pub credential: Value,
    #[serde(default)]
    pub added_at: String,
    #[serde(default)]
    pub last_used_at: Option<String>,
    #[serde(default)]
    pub order: i64,
}

impl SavedAccount {
    pub fn credential(&self) -> Result<Credential> {
        Credential::from_value(self.credential.clone())
    }

    pub fn set_credential(&mut self, cred: &Credential) {
        self.credential = cred.value.clone();
    }

    pub fn display_label(&self) -> String {
        if self.label.trim().is_empty() {
            suggest_label(&self.email)
        } else {
            self.label.clone()
        }
    }
}

impl Vault {
    pub fn find_email(&self, email: &str) -> Option<&SavedAccount> {
        self.accounts
            .iter()
            .find(|a| a.email.eq_ignore_ascii_case(email))
    }

    pub fn find_email_mut(&mut self, email: &str) -> Option<&mut SavedAccount> {
        self.accounts
            .iter_mut()
            .find(|a| a.email.eq_ignore_ascii_case(email))
    }

    pub fn upsert(&mut self, mut account: SavedAccount) -> bool {
        if let Some(existing) = self.find_email_mut(&account.email) {
            existing.credential = account.credential;
            existing.name = account.name.or(existing.name.clone());
            if !account.label.trim().is_empty() {
                existing.label = account.label;
            }
            existing.last_used_at = account.last_used_at.or(existing.last_used_at.clone());
            false
        } else {
            if account.label.trim().is_empty() {
                account.label = suggest_label(&account.email);
            }
            if account.added_at.is_empty() {
                account.added_at = util::now_rfc3339();
            }
            account.order = self.accounts.iter().map(|a| a.order).max().unwrap_or(-1) + 1;
            self.accounts.push(account);
            true
        }
    }

    pub fn sort(&mut self) {
        self.accounts.sort_by(|a, b| {
            a.order
                .cmp(&b.order)
                .then_with(|| a.email.to_lowercase().cmp(&b.email.to_lowercase()))
        });
    }
}

pub fn suggest_label(email: &str) -> String {
    email
        .split('@')
        .next()
        .unwrap_or(email)
        .replace(['.', '_', '+'], "-")
        .trim_matches('-')
        .to_string()
}

fn unique_match(accounts: &[SavedAccount], matches: Vec<usize>, query: &str) -> Result<usize> {
    match matches.as_slice() {
        [] => bail!("no account matches '{query}'. Run `ag list` to see saved accounts."),
        [i] => Ok(*i),
        many => {
            let names: Vec<String> = many
                .iter()
                .map(|i| {
                    let a = &accounts[*i];
                    format!("{} ({})", a.display_label(), a.email)
                })
                .collect();
            bail!("'{query}' is ambiguous: {}", names.join(", "))
        }
    }
}

pub fn resolve_index(accounts: &[SavedAccount], query: &str) -> Result<usize> {
    let q = query.trim();
    if q.is_empty() {
        bail!("no account specified");
    }
    // Numbers are indexes only. Never fall through to e-mail/label matching
    // for an out-of-range number, or `ag 7` can silently switch to `7seven@…`.
    if q.chars().all(|c| c.is_ascii_digit()) {
        let n = q.parse::<usize>().map_err(|_| {
            anyhow::anyhow!("no account {q}; valid numbers are 1..={}", accounts.len())
        })?;
        if n == 0 || n > accounts.len() {
            bail!("no account {n}; valid numbers are 1..={}", accounts.len());
        }
        return Ok(n - 1);
    }
    let matching = |predicate: &dyn Fn(&SavedAccount) -> bool| -> Vec<usize> {
        accounts
            .iter()
            .enumerate()
            .filter(|(_, a)| predicate(a))
            .map(|(i, _)| i)
            .collect()
    };

    let matches = matching(&|a| a.email.eq_ignore_ascii_case(q));
    if !matches.is_empty() {
        return unique_match(accounts, matches, q);
    }
    let matches = matching(&|a| a.label.eq_ignore_ascii_case(q));
    if !matches.is_empty() {
        return unique_match(accounts, matches, q);
    }
    let matches = matching(&|a| {
        a.email
            .split('@')
            .next()
            .unwrap_or("")
            .eq_ignore_ascii_case(q)
    });
    if !matches.is_empty() {
        return unique_match(accounts, matches, q);
    }
    let lower = q.to_lowercase();
    let matches = matching(&|a| {
        a.email.to_lowercase().starts_with(&lower) || a.label.to_lowercase().starts_with(&lower)
    });
    match matches.as_slice() {
        [] => bail!("no account matches '{q}'. Run `ag list` to see saved accounts."),
        _ => unique_match(accounts, matches, q),
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Config {
    #[serde(default = "default_poll_interval")]
    pub poll_interval_secs: u64,
    #[serde(default = "default_cache_ttl")]
    pub cache_ttl_secs: u64,
    #[serde(default = "default_threshold")]
    pub low_quota_threshold: f64,
    #[serde(default = "default_true")]
    pub notify: bool,
    /// Try to swap the account inside the running language server first.
    #[serde(default = "default_true")]
    pub fast_switch: bool,
    /// Reload Antigravity's window after an in-place switch when its DevTools
    /// port is available, so the account label updates immediately.
    #[serde(default = "default_true")]
    pub ui_reload: bool,
    /// Mark the target account as having seen Antigravity's post-onboarding
    /// terms modal. This is equivalent to clicking Continue with both
    /// optional boxes unchecked. Defaults on; set to false to opt out.
    #[serde(default = "default_true")]
    pub skip_onboarding: bool,
    /// Config schema version, used to migrate the old opt-in field.
    #[serde(default)]
    pub config_version: u32,
    #[serde(default)]
    pub app_binary: Option<String>,
    #[serde(default)]
    pub ua_version_override: Option<String>,
    #[serde(default)]
    pub client_id: Option<String>,
    #[serde(default)]
    pub client_secret: Option<String>,
}

fn default_poll_interval() -> u64 {
    300
}
fn default_cache_ttl() -> u64 {
    60
}
fn default_threshold() -> f64 {
    0.2
}
fn default_true() -> bool {
    true
}

/// Version of the config schema written by this release.
pub const CONFIG_VERSION: u32 = 1;

impl Default for Config {
    fn default() -> Self {
        Self {
            poll_interval_secs: default_poll_interval(),
            cache_ttl_secs: default_cache_ttl(),
            low_quota_threshold: default_threshold(),
            notify: true,
            fast_switch: true,
            ui_reload: true,
            skip_onboarding: true,
            config_version: CONFIG_VERSION,
            app_binary: None,
            ua_version_override: None,
            client_id: None,
            client_secret: None,
        }
    }
}

impl Config {
    pub fn poll_interval(&self) -> Duration {
        Duration::from_secs(self.poll_interval_secs.max(10))
    }
    pub fn cache_ttl(&self) -> Duration {
        Duration::from_secs(self.cache_ttl_secs.max(5))
    }
    pub fn ua_version(&self) -> String {
        self.ua_version_override
            .clone()
            .unwrap_or_else(util::app_version)
    }
    pub fn oauth_client_id(&self) -> String {
        self.client_id
            .clone()
            .filter(|value| !value.trim().is_empty())
            .or_else(|| std::env::var("AGSWITCH_CLIENT_ID").ok())
            .or_else(crate::auth::detected_client_id)
            .unwrap_or_default()
    }
    pub fn oauth_client_secret(&self) -> String {
        self.client_secret
            .clone()
            .filter(|value| !value.trim().is_empty())
            .or_else(|| std::env::var("AGSWITCH_CLIENT_SECRET").ok())
            .or_else(crate::auth::detected_client_secret)
            .unwrap_or_default()
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct State {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default)]
    pub accounts: BTreeMap<String, AccountCache>,
    #[serde(default)]
    pub last_active: Option<String>,
    #[serde(default)]
    pub last_switch_ts: Option<i64>,
    /// Whether the one-time onboarding-acceptance notice has been shown.
    #[serde(default)]
    pub onboarding_notice_shown: bool,
    /// Whether a failed onboarding-marker write has already been reported.
    #[serde(default)]
    pub onboarding_warning_shown: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AccountCache {
    #[serde(default)]
    pub fetched_at: Option<i64>,
    #[serde(default)]
    pub tier_fetched_at: Option<i64>,
    #[serde(default)]
    pub quota: Option<QuotaData>,
    #[serde(default)]
    pub tier: Option<TierData>,
    #[serde(default)]
    pub models: Option<Vec<ModelInfo>>,
    #[serde(default)]
    pub credits: Option<Credits>,
    #[serde(default)]
    pub plan_name: Option<String>,
    #[serde(default)]
    pub user_name: Option<String>,
    #[serde(default)]
    pub last_error: Option<String>,
    #[serde(default)]
    pub reauth_required: bool,
    #[serde(default)]
    pub token_expires_at: Option<i64>,
}

impl State {
    pub fn cache_for(&mut self, email: &str) -> &mut AccountCache {
        self.accounts.entry(email.to_lowercase()).or_default()
    }

    pub fn get_cache(&self, email: &str) -> Option<&AccountCache> {
        self.accounts.get(&email.to_lowercase())
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct QuotaData {
    #[serde(default)]
    pub groups: Vec<QuotaGroup>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct QuotaGroup {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub buckets: Vec<QuotaBucket>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct QuotaBucket {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub window: Option<String>,
    pub remaining: f64,
    #[serde(default)]
    pub reset_time: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct TierData {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    pub paid: bool,
    #[serde(default)]
    pub upgrade_url: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Credits {
    #[serde(default)]
    pub prompt: Option<i64>,
    #[serde(default)]
    pub flow: Option<i64>,
    #[serde(default)]
    pub monthly_prompt: Option<i64>,
    #[serde(default)]
    pub monthly_flow: Option<i64>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ModelInfo {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub remaining: Option<f64>,
    #[serde(default)]
    pub reset_time: Option<String>,
    #[serde(default)]
    pub recommended: bool,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct AccountView {
    /// 1-based position in the full saved-account list. Filtering preserves
    /// this so `ag <n>` still refers to the original account.
    #[serde(skip)]
    pub number: usize,
    pub email: String,
    pub label: String,
    pub name: Option<String>,
    pub active: bool,
    pub saved: bool,
    pub tier: Option<TierData>,
    pub quota: Option<QuotaData>,
    pub models: Option<Vec<ModelInfo>>,
    pub credits: Option<Credits>,
    pub fetched_at: Option<i64>,
    pub error: Option<String>,
    pub reauth_required: bool,
    pub token_expires_at: Option<i64>,
    pub refresh_token_present: bool,
    pub plan_name: Option<String>,
}

impl AccountView {
    pub fn matches_filter(&self, query: &str) -> bool {
        let query = query.trim().to_lowercase();
        if query.is_empty() {
            return true;
        }
        self.email.to_lowercase().contains(&query)
            || self.display_label().to_lowercase().contains(&query)
            || self
                .name
                .as_deref()
                .is_some_and(|name| name.to_lowercase().contains(&query))
    }

    pub fn display_label(&self) -> String {
        if self.label.trim().is_empty() {
            suggest_label(&self.email)
        } else {
            self.label.clone()
        }
    }

    pub fn tier_name(&self) -> String {
        self.tier
            .as_ref()
            .map(|t| t.name.clone())
            .filter(|s| !s.trim().is_empty())
            .or_else(|| self.plan_name.clone())
            .unwrap_or_else(|| "Antigravity".into())
    }

    pub fn token_status(&self) -> (String, TokenLevel) {
        if self.reauth_required {
            return ("sign-in required".into(), TokenLevel::Bad);
        }
        match self.token_expires_at {
            Some(exp) => {
                let secs = exp - util::now_ts();
                if secs <= 0 {
                    if self.refresh_token_present {
                        ("token expired (auto-refresh)".into(), TokenLevel::Warn)
                    } else {
                        ("token expired".into(), TokenLevel::Bad)
                    }
                } else {
                    (
                        format!("token {}", util::format_secs(secs)),
                        TokenLevel::Good,
                    )
                }
            }
            None => ("token ok".into(), TokenLevel::Good),
        }
    }

    pub fn updated(&self) -> String {
        match self.fetched_at {
            Some(ts) => util::relative_from_ts(ts),
            None => "not refreshed".into(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TokenLevel {
    Good,
    Warn,
    Bad,
}

impl QuotaData {
    pub fn from_api(value: &Value) -> Result<Self> {
        let groups = value
            .get("groups")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut out = Vec::new();
        for g in groups {
            let name = g
                .get("displayName")
                .and_then(Value::as_str)
                .unwrap_or("Quota")
                .to_string();
            let description = g
                .get("description")
                .and_then(Value::as_str)
                .map(str::to_string);
            let mut buckets = Vec::new();
            for b in g
                .get("buckets")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let id = b
                    .get("bucketId")
                    .and_then(Value::as_str)
                    .unwrap_or("bucket")
                    .to_string();
                let window = b.get("window").and_then(Value::as_str).map(str::to_string);
                let name = b
                    .get("displayName")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| bucket_name(&id, window.as_deref()));
                let remaining = b
                    .get("remainingFraction")
                    .and_then(Value::as_f64)
                    .unwrap_or(1.0);
                let reset_time = b
                    .get("resetTime")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                buckets.push(QuotaBucket {
                    id,
                    name,
                    window,
                    remaining,
                    reset_time,
                });
            }
            out.push(QuotaGroup {
                name,
                description,
                buckets,
            });
        }
        Ok(Self { groups: out })
    }

    pub fn is_empty(&self) -> bool {
        self.groups.iter().all(|g| g.buckets.is_empty())
    }
}

pub fn bucket_name(id: &str, window: Option<&str>) -> String {
    let window = window.unwrap_or("");
    let base = match id {
        "gemini-weekly" => "Gemini weekly",
        "gemini-5h" => "Gemini 5-hour",
        "3p-weekly" => "Claude/GPT weekly",
        "3p-5h" => "Claude/GPT 5-hour",
        other => other,
    };
    if base != id {
        return base.to_string();
    }
    let mut s = id.replace(['-', '_'], " ");
    if let Some(first) = s.get_mut(0..1) {
        first.make_ascii_uppercase();
    }
    if !window.is_empty() && !s.to_lowercase().contains(&window.to_lowercase()) {
        s = format!("{s} ({window})");
    }
    s
}

impl TierData {
    pub fn from_load_code_assist(value: &Value) -> Self {
        let current = value.get("currentTier");
        let paid = value.get("paidTier");
        let chosen = paid
            .filter(|p| p.get("name").and_then(Value::as_str).is_some())
            .or(current);
        let id = chosen
            .and_then(|t| t.get("id"))
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_string();
        let name = chosen
            .and_then(|t| t.get("name"))
            .and_then(Value::as_str)
            .unwrap_or("Antigravity")
            .to_string();
        let description = chosen
            .and_then(|t| t.get("description"))
            .and_then(Value::as_str)
            .map(str::to_string);
        let project = value
            .get("cloudaicompanionProject")
            .and_then(Value::as_str)
            .map(str::to_string);
        let upgrade_url = paid
            .and_then(|t| t.get("upgradeSubscriptionUri"))
            .and_then(Value::as_str)
            .or_else(|| {
                current
                    .and_then(|t| t.get("upgradeSubscriptionUri"))
                    .and_then(Value::as_str)
            })
            .map(str::to_string);
        Self {
            id,
            name,
            description,
            project,
            paid: paid.is_some(),
            upgrade_url,
        }
    }
}

pub fn credits_from_ls(value: &Value) -> Option<Credits> {
    let plan = value.pointer("/userStatus/planStatus")?;
    let prompt = plan.get("availablePromptCredits").and_then(as_i64);
    let flow = plan.get("availableFlowCredits").and_then(as_i64);
    let monthly_prompt = plan
        .pointer("/planInfo/monthlyPromptCredits")
        .and_then(as_i64);
    let monthly_flow = plan
        .pointer("/planInfo/monthlyFlowCredits")
        .and_then(as_i64);
    if prompt.is_none() && flow.is_none() && monthly_prompt.is_none() && monthly_flow.is_none() {
        None
    } else {
        Some(Credits {
            prompt,
            flow,
            monthly_prompt,
            monthly_flow,
        })
    }
}

pub fn as_i64(v: &Value) -> Option<i64> {
    v.as_i64()
        .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
}

pub fn ls_email(value: &Value) -> Option<String> {
    value
        .pointer("/userStatus/email")
        .and_then(Value::as_str)
        .map(str::to_string)
}

pub fn ls_name(value: &Value) -> Option<String> {
    value
        .pointer("/userStatus/name")
        .and_then(Value::as_str)
        .map(str::to_string)
}

pub fn ls_tier_name(value: &Value) -> Option<String> {
    value
        .pointer("/userStatus/userTier/name")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| {
            value
                .pointer("/userStatus/planStatus/planInfo/planName")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
}

pub fn models_from_api(value: &Value) -> Vec<ModelInfo> {
    let Some(models) = value.get("models").and_then(Value::as_object) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (id, m) in models {
        let name = m
            .get("displayName")
            .and_then(Value::as_str)
            .unwrap_or(id)
            .to_string();
        let provider = m
            .get("modelProvider")
            .and_then(Value::as_str)
            .map(str::to_string);
        let remaining = m
            .pointer("/quotaInfo/remainingFraction")
            .and_then(Value::as_f64);
        let reset_time = m
            .pointer("/quotaInfo/resetTime")
            .and_then(Value::as_str)
            .map(str::to_string);
        let recommended = m
            .get("recommended")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        out.push(ModelInfo {
            id: id.clone(),
            name,
            provider,
            remaining,
            reset_time,
            recommended,
        });
    }
    // Several model ids can share a display name (aliases and variants).
    // Keep one row per name, preferring the entry with the least remaining quota
    // so the card shows the tightest limit.
    let mut best: HashMap<String, ModelInfo> = HashMap::new();
    for model in out {
        let key = model.name.to_lowercase();
        match best.get_mut(&key) {
            Some(existing) => {
                let tighter = match (model.remaining, existing.remaining) {
                    (Some(a), Some(b)) => a < b,
                    (Some(_), None) => true,
                    _ => false,
                };
                if tighter {
                    *existing = model;
                }
            }
            None => {
                best.insert(key, model);
            }
        }
    }
    let mut out: Vec<ModelInfo> = best.into_values().collect();
    out.sort_by(|a, b| {
        b.recommended
            .cmp(&a.recommended)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_filter_matches_email_label_and_name() {
        let view = AccountView {
            number: 7,
            email: "alice@work.example".into(),
            label: "day-job".into(),
            name: Some("Alice Smith".into()),
            ..AccountView::default()
        };
        assert!(view.matches_filter("WORK.EXAMPLE"));
        assert!(view.matches_filter("day"));
        assert!(view.matches_filter("smith"));
        assert!(!view.matches_filter("bob"));
        assert!(view.matches_filter("  "));
        assert_eq!(view.number, 7);
    }

    #[test]
    fn config_skips_onboarding_by_default_but_can_opt_out() {
        let default: Config = serde_json::from_value(json!({})).unwrap();
        assert!(default.skip_onboarding);
        assert_eq!(default.config_version, 0);

        let opted_out: Config = serde_json::from_value(json!({
            "config_version": CONFIG_VERSION,
            "skip_onboarding": false
        }))
        .unwrap();
        assert!(!opted_out.skip_onboarding);
    }

    fn account(email: &str, label: &str, order: i64) -> SavedAccount {
        SavedAccount {
            email: email.into(),
            name: None,
            label: label.into(),
            credential: json!({"token": {}}),
            added_at: String::new(),
            last_used_at: None,
            order,
        }
    }

    fn accounts() -> Vec<SavedAccount> {
        vec![
            account("alice@example.com", "alice", 0),
            account("bob@work.example", "bob-work", 1),
            account("alice@work.example", "work", 2),
        ]
    }

    #[test]
    fn resolves_number_email_label_and_prefix() {
        let accounts = accounts();
        assert_eq!(resolve_index(&accounts, "2").unwrap(), 1);
        assert_eq!(resolve_index(&accounts, "bob@work.example").unwrap(), 1);
        assert_eq!(resolve_index(&accounts, "work").unwrap(), 2);
        assert_eq!(resolve_index(&accounts, "bob").unwrap(), 1);
    }

    #[test]
    fn rejects_ambiguous_prefixes() {
        let accounts = vec![
            account("alice@one.example", "alice", 0),
            account("alice@two.example", "alice-two", 1),
        ];
        let error = resolve_index(&accounts, "ali").unwrap_err().to_string();
        assert!(error.contains("ambiguous"), "{error}");
    }

    #[test]
    fn numbers_are_indexes_even_when_out_of_range() {
        let accounts = accounts();
        let error = resolve_index(&accounts, "7").unwrap_err().to_string();
        assert!(error.contains("no account 7"), "{error}");

        let numeric = vec![account("7seven@example.com", "seven", 0)];
        let error = resolve_index(&numeric, "7").unwrap_err().to_string();
        assert!(error.contains("no account 7"), "{error}");
    }

    #[test]
    fn rejects_duplicate_labels_and_local_parts() {
        let duplicate_labels = vec![
            account("sam@home.example", "sam", 0),
            account("sam@work.example", "sam", 1),
        ];
        let error = resolve_index(&duplicate_labels, "sam")
            .unwrap_err()
            .to_string();
        assert!(error.contains("ambiguous"), "{error}");

        let duplicate_local_parts = vec![
            account("alice@home.example", "home", 0),
            account("alice@work.example", "work", 1),
        ];
        let error = resolve_index(&duplicate_local_parts, "alice")
            .unwrap_err()
            .to_string();
        assert!(error.contains("ambiguous"), "{error}");
    }

    #[test]
    fn suggests_clean_labels() {
        assert_eq!(suggest_label("jane.doe+ag@example.com"), "jane-doe-ag");
    }

    #[test]
    fn upsert_preserves_identity_fields_and_adds_in_order() {
        let mut vault = Vault::default();
        let mut first = account("alice@home.example", "home", 0);
        first.added_at = "2025-01-01T00:00:00Z".into();
        first.last_used_at = Some("2025-02-01T00:00:00Z".into());
        assert!(vault.upsert(first));

        let mut update = account("alice@home.example", "", 99);
        update.credential = json!({"token": {"access_token": "new"}});
        assert!(!vault.upsert(update));
        assert_eq!(vault.accounts[0].display_label(), "home");
        assert_eq!(vault.accounts[0].added_at, "2025-01-01T00:00:00Z");
        assert_eq!(
            vault.accounts[0].last_used_at.as_deref(),
            Some("2025-02-01T00:00:00Z")
        );
        assert_eq!(vault.accounts[0].credential["token"]["access_token"], "new");

        assert!(vault.upsert(account("bob@work.example", "work", 0)));
        assert_eq!(vault.accounts[1].order, 1);
    }

    #[test]
    fn credential_identity_must_match_when_known() {
        let mut cred = Credential::from_value(json!({"token": {}})).unwrap();
        assert!(cred.belongs_to("alice@home.example"));

        cred.set_email("alice@home.example");
        assert!(cred.belongs_to("ALICE@home.example"));
        assert!(!cred.belongs_to("bob@work.example"));
    }

    #[test]
    fn rejects_malformed_credentials() {
        let bad = SavedAccount {
            email: "bad@work.example".into(),
            name: None,
            label: "bad".into(),
            credential: json!({}),
            added_at: String::new(),
            last_used_at: None,
            order: 0,
        };
        assert!(bad.credential().is_err());
    }
}
