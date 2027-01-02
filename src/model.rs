use anyhow::{Result, bail};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::time::Duration;

use crate::util;

#[derive(Clone)]
pub struct Credential {
    pub value: Value,
}

impl std::fmt::Debug for Credential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never render secret material: token JSON must not reach logs.
        let keys: Vec<&str> = self
            .value
            .as_object()
            .map(|object| object.keys().map(String::as_str).collect())
            .unwrap_or_default();
        f.debug_struct("Credential")
            .field("keys", &keys)
            .finish_non_exhaustive()
    }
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
        self.token()?
            .get("access_token")?
            .as_str()
            .filter(|s| !s.trim().is_empty())
    }

    pub fn refresh_token(&self) -> Option<&str> {
        self.token()?
            .get("refresh_token")?
            .as_str()
            .filter(|s| !s.trim().is_empty())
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
            .filter(|s| !s.is_empty() && !s.to_ascii_lowercase().ends_with("@example.com"))
    }

    /// Whether this credential carries a usable embedded address. Callers on
    /// identity-sensitive paths (installing a credential as active) must
    /// verify through the language server when this is false.
    pub fn email_known(&self) -> bool {
        self.email().is_some()
    }

    /// Whether this credential is allowed to represent `email`.
    ///
    /// Credentials without an embedded address are accepted for backward
    /// compatibility; a known address must match.
    pub fn belongs_to(&self, email: &str) -> bool {
        self.email()
            .map(|saved| saved.eq_ignore_ascii_case(email.trim()))
            .unwrap_or(true)
    }

    pub fn expires_at(&self) -> Option<i64> {
        let expiry = self.token()?.get("expiry")?;
        expiry
            .as_i64()
            .or_else(|| expiry.as_str().and_then(util::parse_rfc3339))
    }

    pub fn is_expiring(&self, within: Duration) -> bool {
        match self.expires_at() {
            Some(exp) => exp <= util::now_ts().saturating_add(within.as_secs() as i64),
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
        let expiry = util::now_ts().saturating_add(expires_in.max(1));
        self.value["token"]["access_token"] = json!(access_token);
        self.value["token"]["token_type"] = json!("Bearer");
        self.value["token"]["expires_in"] = json!(expires_in.max(1));
        self.value["token"]["expiry"] = json!(util::format_rfc3339(expiry, 0));
        if let Some(rt) = refresh_token.filter(|s| !s.trim().is_empty()) {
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
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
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
    // Accept padded base64url too: some issuers emit `=` padding.
    let bytes = URL_SAFE_NO_PAD.decode(payload.trim_end_matches('=')).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Canonical key for email identity: trimmed, ASCII-lowercased. Used for
/// vault lookups, keyring usernames, and state-cache keys alike so the same
/// address cannot produce divergent identities across subsystems.
pub fn normalize_email(email: &str) -> String {
    email.trim().to_ascii_lowercase()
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
}

impl Vault {
    pub fn find_email(&self, email: &str) -> Option<&SavedAccount> {
        let key = normalize_email(email);
        self.accounts
            .iter()
            .find(|a| normalize_email(&a.email) == key)
    }

    pub fn find_email_mut(&mut self, email: &str) -> Option<&mut SavedAccount> {
        let key = normalize_email(email);
        self.accounts
            .iter_mut()
            .find(|a| normalize_email(&a.email) == key)
    }

    pub fn upsert(&mut self, mut account: SavedAccount) -> bool {
        if let Some(existing) = self.find_email_mut(&account.email) {
            existing.credential = account.credential;
            existing.name = account.name.or(existing.name.clone());
            existing.last_used_at = account.last_used_at.or(existing.last_used_at.clone());
            false
        } else {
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

fn unique_match(accounts: &[SavedAccount], matches: Vec<usize>, query: &str) -> Result<usize> {
    match matches.as_slice() {
        [] => bail!("no account matches '{query}'. Run `ag` to see saved accounts."),
        [i] => Ok(*i),
        many => {
            let emails: Vec<&str> = many.iter().map(|i| accounts[*i].email.as_str()).collect();
            bail!("'{query}' is ambiguous: {}", emails.join(", "))
        }
    }
}

/// How strongly an account matched a free-text query, best first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum MatchTier {
    /// Whole address, case-insensitive.
    ExactEmail,
    /// Whole local part (`name` in `name@domain`).
    ExactLocal,
    /// Address or local part starts with the query.
    Prefix,
    /// Query appears anywhere in the local part, address, or display name
    /// (so `ag spam` finds every `…spam…` account).
    Contains,
    /// Query is a subsequence of the local part or display name
    /// (so `ag rohityadavspam` finds `rohityadav.spam@…`).
    Fuzzy,
}

/// One ranked match: account index, winning tier, and a secondary score
/// (lower is closer; span/length based, only compared within a tier).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AccountMatch {
    pub index: usize,
    pub tier: MatchTier,
    pub score: (i64, i64),
}

fn subsequence_span(needle: &[char], haystack: &[char]) -> Option<i64> {
    let mut first = None;
    let mut pos = 0usize;
    for &ch in needle {
        let mut found = None;
        while pos < haystack.len() {
            if haystack[pos] == ch {
                found = Some(pos);
                pos += 1;
                break;
            }
            pos += 1;
        }
        let at = found?;
        first.get_or_insert(at);
    }
    Some((pos - 1 - first.unwrap_or(0)) as i64)
}

/// Rank accounts against a free-text query, best matches first. All-digit
/// queries are *not* handled here — serial numbers are indexes only (see
/// `resolve_index`) and never fall through to text matching.
pub fn rank_matches(accounts: &[SavedAccount], query: &str) -> Vec<AccountMatch> {
    let q = query.trim().to_lowercase();
    if q.is_empty() || q.chars().all(|c| c.is_ascii_digit()) {
        return Vec::new();
    }
    let needle: Vec<char> = q.chars().collect();
    let mut out = Vec::new();
    for (index, account) in accounts.iter().enumerate() {
        let email = account.email.trim().to_lowercase();
        let local = email.split('@').next().unwrap_or("").to_string();
        let name = account.name.as_deref().unwrap_or("").trim().to_lowercase();
        let local_len = local.chars().count() as i64;
        let m = if email == q {
            Some((MatchTier::ExactEmail, (0, local_len)))
        } else if local == q {
            Some((MatchTier::ExactLocal, (0, local_len)))
        } else if email.starts_with(&q) || local.starts_with(&q) {
            Some((MatchTier::Prefix, (0, local_len)))
        } else if let Some(pos) = local.find(&q) {
            Some((MatchTier::Contains, (pos as i64, local_len)))
        } else if email.contains(&q) {
            Some((MatchTier::Contains, (64, local_len)))
        } else if !name.is_empty() && name.contains(&q) {
            Some((MatchTier::Contains, (128, local_len)))
        } else if needle.len() >= 2 {
            let local_chars: Vec<char> = local.chars().collect();
            let name_chars: Vec<char> = name.chars().collect();
            let fuzzy = [(&local_chars, local_len), (&name_chars, 1024)]
                .iter()
                .filter_map(|(text, len)| subsequence_span(&needle, text).map(|span| (span, *len)))
                .min();
            fuzzy.map(|score| (MatchTier::Fuzzy, score))
        } else {
            None
        };
        if let Some((tier, score)) = m {
            out.push(AccountMatch { index, tier, score });
        }
    }
    out.sort_by(|a, b| {
        a.tier
            .cmp(&b.tier)
            .then_with(|| a.score.cmp(&b.score))
            .then_with(|| a.index.cmp(&b.index))
    });
    out
}

/// The candidate indexes tied at the best rank (after tier + fuzzy score),
/// in display order. Empty when nothing matched.
pub fn best_match_candidates(accounts: &[SavedAccount], query: &str) -> Vec<usize> {
    let ranked = rank_matches(accounts, query);
    let Some(first) = ranked.first() else {
        return Vec::new();
    };
    ranked
        .iter()
        .filter(|m| {
            m.tier == first.tier && (first.tier != MatchTier::Fuzzy || m.score == first.score)
        })
        .map(|m| m.index)
        .collect()
}

pub fn resolve_index(accounts: &[SavedAccount], query: &str) -> Result<usize> {
    let q = query.trim();
    if q.is_empty() {
        bail!("no account specified");
    }
    // Numbers are indexes only. Never fall through to e-mail matching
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
    let matches = best_match_candidates(accounts, q);
    if matches.is_empty() {
        bail!("no account matches '{q}'. Run `ag` to see saved accounts.");
    }
    unique_match(accounts, matches, q)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SortBy {
    /// Saved account order
    #[default]
    Default,
    /// Remaining quota (highest first by default)
    Quota,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SortOrder {
    Asc,
    Desc,
}

impl SortBy {
    pub fn default_order(self) -> SortOrder {
        match self {
            SortBy::Default => SortOrder::Asc,
            SortBy::Quota => SortOrder::Desc,
        }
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
    pub fn cache_ttl(&self) -> Duration {
        Duration::from_secs(self.cache_ttl_secs.max(5))
    }
    pub fn ua_version(&self) -> String {
        self.ua_version_override
            .clone()
            .unwrap_or_else(util::app_version)
    }
    pub fn configured_client_id(&self) -> Option<String> {
        self.client_id
            .clone()
            .filter(|value| !value.trim().is_empty())
            .or_else(|| std::env::var("AGSWITCH_CLIENT_ID").ok())
            .filter(|id| !id.trim().is_empty())
    }
    pub fn oauth_client_id(&self) -> String {
        self.configured_client_id()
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

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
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

/// State schema version written by this release. Files with a higher
/// version are rejected at load instead of silently dropping unknown fields.
pub const STATE_VERSION: u32 = 1;

impl State {
    pub fn cache_for(&mut self, email: &str) -> &mut AccountCache {
        self.accounts.entry(normalize_email(email)).or_default()
    }

    pub fn get_cache(&self, email: &str) -> Option<&AccountCache> {
        self.accounts
            .get(&normalize_email(email))
            // Back-compat: older files used full Unicode lowercase keys.
            .or_else(|| self.accounts.get(&email.trim().to_lowercase()))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct QuotaData {
    #[serde(default)]
    pub groups: Vec<QuotaGroup>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct QuotaGroup {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub buckets: Vec<QuotaBucket>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct QuotaBucket {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub window: Option<String>,
    pub remaining: f64,
    #[serde(default)]
    pub reset_time: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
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

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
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

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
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
    pub number: usize,
    pub email: String,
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
    pub plan_name: Option<String>,
    #[serde(skip)]
    pub refreshing: bool,
}

impl QuotaBucket {
    pub fn period(&self) -> Option<&str> {
        if let Some(w) = self.window.as_deref().filter(|w| !w.is_empty()) {
            return Some(w);
        }
        let name = self.name.to_ascii_lowercase();
        if self.id.ends_with("-weekly") || name.contains("weekly") {
            Some("weekly")
        } else if self.id.ends_with("-5h")
            || matches!(name.as_str(), "5h" | "five hour")
            || ["5-hour", "5 hour", "five hour"]
                .iter()
                .any(|s| name.contains(s))
        {
            Some("5h")
        } else {
            None
        }
    }
}

impl QuotaGroup {
    pub fn model_only(&self) -> bool {
        self.name.eq_ignore_ascii_case("All Models")
            && !self.buckets.is_empty()
            && self.buckets.iter().all(|b| b.period().is_none())
    }
}

impl QuotaData {
    pub fn model_only(&self) -> bool {
        self.groups.iter().any(QuotaGroup::model_only)
            && self
                .groups
                .iter()
                .all(|g| g.buckets.is_empty() || g.model_only())
    }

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
                let reset_time = b
                    .get("resetTime")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let remaining = match b.get("remainingFraction") {
                    Some(v) => match v.as_f64() {
                        Some(f) if (0.0..=1.0).contains(&f) => f,
                        _ => continue,
                    },
                    // Proto JSON can omit a zero fraction on exhausted buckets.
                    None if reset_time.is_some() => 0.0,
                    None => continue,
                };
                buckets.push(QuotaBucket {
                    id,
                    name,
                    window,
                    remaining,
                    reset_time,
                });
            }
            if buckets.is_empty() {
                continue;
            }
            out.push(QuotaGroup {
                name,
                description,
                buckets,
            });
        }
        anyhow::ensure!(!out.is_empty(), "no usable quota buckets");
        Ok(Self { groups: out })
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

#[cfg(test)]
mod tests {
    use super::*;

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

    fn account(email: &str, order: i64) -> SavedAccount {
        SavedAccount {
            email: email.into(),
            name: None,
            credential: json!({"token": {}}),
            added_at: String::new(),
            last_used_at: None,
            order,
        }
    }

    fn accounts() -> Vec<SavedAccount> {
        vec![
            account("rohit@gmail.com", 0),
            account("bob@work.example", 1),
            account("rohit.work@gmail.com", 2),
        ]
    }

    #[test]
    fn resolves_number_email_local_part_and_prefix() {
        let accounts = accounts();
        assert_eq!(resolve_index(&accounts, "1").unwrap(), 0);
        assert_eq!(resolve_index(&accounts, "2").unwrap(), 1);
        assert_eq!(resolve_index(&accounts, "rohit@gmail.com").unwrap(), 0);
        assert_eq!(resolve_index(&accounts, "rohit").unwrap(), 0);
        assert_eq!(resolve_index(&accounts, "bo").unwrap(), 1);
        assert_eq!(resolve_index(&accounts, "rohit.w").unwrap(), 2);
    }

    #[test]
    fn rejects_ambiguous_prefixes() {
        let accounts = accounts();
        let error = resolve_index(&accounts, "roh").unwrap_err().to_string();
        assert!(error.contains("ambiguous"), "{error}");
        assert!(error.contains("rohit@gmail.com"), "{error}");
        assert!(error.contains("rohit.work@gmail.com"), "{error}");
    }

    #[test]
    fn numbers_are_indexes_even_when_out_of_range() {
        let accounts = accounts();
        let error = resolve_index(&accounts, "7").unwrap_err().to_string();
        assert!(error.contains("no account 7"), "{error}");

        let numeric = vec![account("7seven@example.com", 0)];
        let error = resolve_index(&numeric, "7").unwrap_err().to_string();
        assert!(error.contains("no account 7"), "{error}");
    }

    #[test]
    fn contains_and_fuzzy_matching() {
        let accounts = vec![
            account("rohityadav.spam@gmail.com", 0),
            account("rohitkumar.spam@gmail.com", 1),
            account("other@work.example", 2),
        ];
        // "spam" is contained in two local parts: ambiguous at Contains tier.
        let ranked = rank_matches(&accounts, "spam");
        assert_eq!(ranked.len(), 2);
        assert!(ranked.iter().all(|m| m.tier == MatchTier::Contains));
        assert!(
            resolve_index(&accounts, "spam")
                .unwrap_err()
                .to_string()
                .contains("ambiguous")
        );
        // Unique contains resolves directly.
        assert_eq!(resolve_index(&accounts, "kumar.spam").unwrap(), 1);
        // Fuzzy subsequence (missing dot) resolves to the closest account.
        assert_eq!(resolve_index(&accounts, "rohityadavspam").unwrap(), 0);
        assert_eq!(resolve_index(&accounts, "rohitkumarspam").unwrap(), 1);
        // Name substring participates in Contains.
        let mut named = account("x@work.example", 0);
        named.name = Some("Smart Pulchowk".into());
        assert_eq!(resolve_index(&[named], "pulchowk").unwrap(), 0);
        // Digits never reach text matching.
        assert!(rank_matches(&accounts, "2").is_empty());
    }

    #[test]
    fn rejects_duplicate_local_parts() {
        let duplicate_local_parts = vec![
            account("alice@home.example", 0),
            account("alice@work.example", 1),
        ];
        let error = resolve_index(&duplicate_local_parts, "alice")
            .unwrap_err()
            .to_string();
        assert!(error.contains("ambiguous"), "{error}");
    }

    #[test]
    fn upsert_preserves_identity_fields_and_adds_in_order() {
        let mut vault = Vault::default();
        let mut first = account("alice@home.example", 0);
        first.added_at = "2025-01-01T00:00:00Z".into();
        first.last_used_at = Some("2025-02-01T00:00:00Z".into());
        assert!(vault.upsert(first));

        let mut update = account("alice@home.example", 99);
        update.credential = json!({"token": {"access_token": "new"}});
        assert!(!vault.upsert(update));
        assert_eq!(vault.accounts[0].added_at, "2025-01-01T00:00:00Z");
        assert_eq!(
            vault.accounts[0].last_used_at.as_deref(),
            Some("2025-02-01T00:00:00Z")
        );
        assert_eq!(vault.accounts[0].credential["token"]["access_token"], "new");

        assert!(vault.upsert(account("bob@work.example", 0)));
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
            credential: json!({}),
            added_at: String::new(),
            last_used_at: None,
            order: 0,
        };
        assert!(bad.credential().is_err());
    }
}
