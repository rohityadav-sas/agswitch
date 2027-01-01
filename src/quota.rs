use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::fmt;
use std::time::Duration;

use crate::model::{Config, Credential, QuotaData};
use crate::util;
use crate::util::{DaemonInfo, arch_name, os_name};

pub const DEFAULT_PROJECT: &str = "aicode-consumers";
const BASE: &str = "https://daily-cloudcode-pa.googleapis.com/v1internal";

const QUOTA_FALLBACK: &str = "https://cloudcode-pa.googleapis.com/v1internal";

fn extract_api_error(body: &str) -> String {
    if let Ok(value) = serde_json::from_str::<Value>(body)
        && let Some(msg) = value
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(Value::as_str)
            .filter(|m| !m.trim().is_empty())
    {
        return util::truncate_display(msg, 400);
    }
    util::truncate_display(body, 400)
}

#[derive(Debug)]
pub enum QuotaError {
    Unauthorized,
    Forbidden(String),
    /// The Google account must be re-verified interactively (complete the
    /// validation URL in a browser) before the quota API accepts requests.
    ValidationRequired {
        message: String,
        url: String,
    },
    Other(String),
}

impl fmt::Display for QuotaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unauthorized => write!(f, "access token expired or invalid"),
            Self::Forbidden(msg) => write!(f, "quota API rejected the request: {msg}"),
            Self::ValidationRequired { message, .. } => {
                write!(f, "quota API rejected the request: {message}")
            }
            Self::Other(msg) => write!(f, "{msg}"),
        }
    }
}

/// Extract a Google account-validation URL from a 403 response body
/// (`details[].metadata.validation_url` with reason `VALIDATION_REQUIRED`).
pub fn validation_url_from_body(text: &str) -> Option<String> {
    let value: Value = serde_json::from_str(text).ok()?;
    let details = value.get("error")?.get("details")?.as_array()?;
    for detail in details {
        let is_error_info = detail
            .get("@type")
            .and_then(Value::as_str)
            .is_some_and(|t| t.ends_with("google.rpc.ErrorInfo"));
        if !is_error_info {
            continue;
        }
        let reason_ok = detail
            .get("reason")
            .and_then(Value::as_str)
            .is_none_or(|r| r == "VALIDATION_REQUIRED");
        if !reason_ok {
            continue;
        }
        if let Some(url) = detail
            .get("metadata")
            .and_then(|m| m.get("validation_url"))
            .and_then(Value::as_str)
            .filter(|u| u.starts_with("https://accounts.google.com/"))
        {
            return Some(url.to_string());
        }
    }
    None
}

impl std::error::Error for QuotaError {}

#[derive(Clone)]
pub struct ApiClient {
    version: String,
}

impl ApiClient {
    pub fn new(config: &Config) -> Result<Self> {
        Ok(Self {
            version: config.ua_version(),
        })
    }

    pub fn user_agent(&self, auth_method: &str) -> String {
        format!(
            "antigravity/hub/{} (aidev_client; os_type={}; arch={}; auth_method={})",
            self.version,
            os_name(),
            arch_name(),
            auth_method
        )
    }

    fn headers<'a>(
        cred: &Credential,
        authorization: &'a str,
        ua: &'a str,
    ) -> Vec<(&'static str, &'a str)> {
        let mut headers = vec![
            ("Authorization", authorization),
            ("User-Agent", ua),
            ("Content-Type", "application/json"),
        ];
        // Unified consumer sessions otherwise get model availability instead
        // of the IDE's shared weekly and five-hour windows on both hosts.
        if cred.value.get("unified").and_then(Value::as_bool) == Some(true)
            && cred.auth_method() == "consumer"
        {
            headers.push(("X-Aicode-Account-Track", "consumer"));
        }
        headers
    }

    fn call(
        &self,
        base: &str,
        path: &str,
        cred: &Credential,
        body: Value,
    ) -> Result<Value, QuotaError> {
        let token = cred.access_token().ok_or(QuotaError::Unauthorized)?;
        let ua = self.user_agent(cred.auth_method());
        let authorization = format!("Bearer {token}");
        let headers = Self::headers(cred, &authorization, &ua);
        let body_str = serde_json::to_string(&body)
            .map_err(|e| QuotaError::Other(format!("serializing {path} request: {e}")))?;
        // Retry transient failures (429/5xx) with backoff, honoring
        // Retry-After when the server sends it. Auth errors are not retried:
        // the caller handles 401 by refreshing the token exactly once.
        let mut attempt = 0u32;
        loop {
            let r = crate::http::request(
                "POST",
                &format!("{base}:{path}"),
                &headers,
                Some(body_str.as_str()),
                Duration::from_secs(if base == BASE { 30 } else { 3 }),
            )
            .map_err(|e| QuotaError::Other(format!("request to {path} failed: {e}")))?;
            let (status, text) = (r.status, r.body);
            if status == 401 {
                return Err(QuotaError::Unauthorized);
            }
            if status == 403 {
                if let Some(url) = validation_url_from_body(&text) {
                    return Err(QuotaError::ValidationRequired {
                        message: extract_api_error(&text),
                        url,
                    });
                }
                return Err(QuotaError::Forbidden(extract_api_error(&text)));
            }
            if base == BASE && (status == 429 || status >= 500) && attempt < 2 {
                let backoff = r.retry_after.unwrap_or(1u64 << attempt).min(20);
                // Interruptible sleep: Ctrl-C must not wait out the backoff.
                let deadline = std::time::Instant::now() + Duration::from_secs(backoff.max(1));
                while std::time::Instant::now() < deadline && !util::interrupted() {
                    std::thread::sleep(Duration::from_millis(100));
                }
                if util::interrupted() {
                    return Err(QuotaError::Other("interrupted by user".into()));
                }
                attempt += 1;
                continue;
            }
            if !(200..300).contains(&status) {
                return Err(QuotaError::Other(format!(
                    "HTTP {status} from {path}: {}",
                    extract_api_error(&text)
                )));
            }
            return serde_json::from_str(&text)
                .map_err(|e| QuotaError::Other(format!("parsing {path} response: {e}")));
        }
    }

    pub fn load_code_assist(&self, cred: &Credential) -> Result<Value, QuotaError> {
        self.call(
            BASE,
            "loadCodeAssist",
            cred,
            json!({"metadata": {"ideType": "ANTIGRAVITY"}}),
        )
    }

    pub fn quota(&self, cred: &Credential, project: Option<&str>) -> Result<QuotaData, QuotaError> {
        let fetch = |base: &str| {
            let value = self.call(
                base,
                "retrieveUserQuotaSummary",
                cred,
                json!({"project": project.unwrap_or(DEFAULT_PROJECT)}),
            )?;
            QuotaData::from_api(value.get("response").unwrap_or(&value))
                .map_err(|e| QuotaError::Other(e.to_string()))
        };
        let quota = fetch(BASE)?;
        // Request the same project on Google's standard endpoint only for
        // model-only responses. No subprocess or on-disk token profile.
        Ok(prefer_limits(quota, || fetch(QUOTA_FALLBACK)))
    }
}

fn prefer_limits(
    model: QuotaData,
    fallback: impl FnOnce() -> Result<QuotaData, QuotaError>,
) -> QuotaData {
    if model.model_only()
        && !util::interrupted()
        && let Ok(q) = fallback()
        && q.groups
            .iter()
            .flat_map(|g| &g.buckets)
            .any(|b| matches!(b.period(), Some("weekly" | "5h")))
    {
        return q;
    }
    model
}

pub struct LsClient {
    timeout: Duration,
    base: String,
    csrf: String,
}

impl LsClient {
    pub fn new(daemon: &DaemonInfo) -> Result<Self> {
        Self::with_timeout(daemon, Duration::from_secs(5))
    }

    pub fn with_timeout(daemon: &DaemonInfo, timeout: Duration) -> Result<Self> {
        Ok(Self {
            timeout,
            base: format!("http://127.0.0.1:{}", daemon.http_port),
            csrf: daemon.csrf_token.clone(),
        })
    }

    pub fn rpc(&self, method: &str, body: Value) -> Result<Value> {
        let url = format!(
            "{}/exa.language_server_pb.LanguageServerService/{method}",
            self.base
        );
        let body_str = serde_json::to_string(&body)?;
        let r = crate::http::request(
            "POST",
            &url,
            &[
                ("x-antigravity-csrf-token", &self.csrf),
                ("Content-Type", "application/json"),
            ],
            Some(body_str.as_str()),
            self.timeout,
        )
        .with_context(|| format!("calling language server {method}"))?;
        let (status, text) = (r.status, r.body);
        if !(200..300).contains(&status) {
            bail!(
                "language server {method} returned HTTP {status}: {}",
                util::truncate_display(&text, 300)
            );
        }
        if text.trim().is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_str(&text)
            .with_context(|| format!("parsing language server {method} response"))
    }

    pub fn get_user_status(&self) -> Result<Value> {
        self.rpc("GetUserStatus", json!({}))
    }

    pub fn has_auth_token(&self) -> Result<bool> {
        let v = self.rpc("HasAuthToken", json!({}))?;
        Ok(v.get("hasToken").and_then(Value::as_bool).unwrap_or(false))
    }

    pub fn quota(&self, force: bool) -> Result<QuotaData> {
        let v = self.rpc("RetrieveUserQuotaSummary", json!({"forceRefresh": force}))?;
        let root = v.get("response").unwrap_or(&v);
        QuotaData::from_api(root)
    }

    pub fn auth_logout(&self) -> Result<()> {
        self.rpc("AuthLogout", json!({}))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_unified_consumer_requests_set_account_track() {
        for (unified, method, expected) in [
            (Some(true), Some("consumer"), true),
            (Some(true), None, true),
            (Some(false), Some("consumer"), false),
            (None, Some("consumer"), false),
            (Some(true), Some("business"), false),
        ] {
            let mut value = json!({"token":{}});
            if let Some(flag) = unified {
                value["unified"] = flag.into();
            }
            if let Some(name) = method {
                value["auth_method"] = name.into();
            }
            let cred = Credential::from_value(value).unwrap();
            let headers = ApiClient::headers(&cred, "Bearer test", "ag-test");
            assert_eq!(
                headers.contains(&("X-Aicode-Account-Track", "consumer")),
                expected
            );
            assert!(headers.contains(&("Authorization", "Bearer test")));
        }
    }

    #[test]
    fn unified_session_keeps_account_track_after_token_refresh() {
        let mut cred = Credential::from_value(json!({
            "unified":true, "auth_method":"consumer",
            "token":{"access_token":"old","refresh_token":"fixture"}
        }))
        .unwrap();
        cred.set_tokens("new", 3600, None, None);
        let headers = ApiClient::headers(&cred, "Bearer new", "ag-test");
        assert_eq!(
            headers
                .iter()
                .filter(|(key, _)| *key == "X-Aicode-Account-Track")
                .count(),
            1
        );
        assert!(headers.contains(&("X-Aicode-Account-Track", "consumer")));
    }

    #[test]
    fn fallback_requires_real_windows_and_skips_complete_results() {
        let quota = |id: &str| {
            QuotaData::from_api(&json!({"groups":[{
                "displayName":"All Models","buckets":[{"bucketId":id,"remainingFraction":0.93}]
            }]}))
            .unwrap()
        };
        for id in ["gemini-weekly", "3p-5h"] {
            let windows = prefer_limits(quota("carbon"), || Ok(quota(id)));
            let unchanged = prefer_limits(windows, || panic!("redundant fallback"));
            assert_eq!(unchanged.groups[0].buckets[0].id, id);
        }
        for fallback in [Ok(quota("other-model")), Err(QuotaError::Unauthorized)] {
            let result = prefer_limits(quota("carbon"), || fallback);
            assert_eq!(result.groups[0].buckets[0].id, "carbon");
        }
    }

    #[test]
    fn unknown_fractions_cannot_become_full_quota() {
        for b in [
            json!({}),
            json!({"remainingFraction":null}),
            json!({"remainingFraction":-1}),
            json!({"remainingFraction":1.01}),
        ] {
            assert!(QuotaData::from_api(&json!({"groups":[{"buckets":[b]}]})).is_err());
        }
        let zero = QuotaData::from_api(&json!({"groups":[{"buckets":[
            {"remainingFraction":0}, {"resetTime":"2027-01-01T01:00:00Z"}
        ]}]}))
        .unwrap();
        assert_eq!(zero.groups[0].buckets.len(), 2);
        assert!(zero.groups[0].buckets.iter().all(|b| b.remaining == 0.0));
    }

    #[test]
    fn extracts_validation_url_from_403_body() {
        let body = r#"{
          "error": {
            "code": 403,
            "message": "Verify your account to continue.",
            "status": "PERMISSION_DENIED",
            "details": [
              {
                "@type": "type.googleapis.com/google.rpc.ErrorInfo",
                "reason": "VALIDATION_REQUIRED",
                "domain": "cloudcode-pa.googleapis.com",
                "metadata": {
                  "validation_url": "https://accounts.google.com/v3/signin/continue?plt=abc&flowName=GlifWebSignIn",
                  "validation_error_message": "Verify your account to continue."
                }
              }
            ]
          }
        }"#;
        assert_eq!(
            validation_url_from_body(body).as_deref(),
            Some("https://accounts.google.com/v3/signin/continue?plt=abc&flowName=GlifWebSignIn")
        );
        // Non-validation bodies yield nothing.
        assert_eq!(
            validation_url_from_body(r#"{"error":{"message":"nope"}}"#),
            None
        );
        // Hostile non-Google URLs are rejected.
        let evil = body.replace(
            "https://accounts.google.com/",
            "https://accounts.google.com.evil.example/",
        );
        assert_eq!(validation_url_from_body(&evil), None);
    }
}
