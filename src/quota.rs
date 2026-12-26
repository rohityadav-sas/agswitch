use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::fmt;
use std::time::Duration;

use crate::model::{Config, Credential, QuotaData};
use crate::util;
use crate::util::{DaemonInfo, arch_name, os_name};

pub const DEFAULT_PROJECT: &str = "aicode-consumers";
const BASE: &str = "https://daily-cloudcode-pa.googleapis.com/v1internal";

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
    Other(String),
}

impl fmt::Display for QuotaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unauthorized => write!(f, "access token expired or invalid"),
            Self::Forbidden(msg) => write!(f, "quota API rejected the request: {msg}"),
            Self::Other(msg) => write!(f, "{msg}"),
        }
    }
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

    fn call(&self, path: &str, cred: &Credential, body: Value) -> Result<Value, QuotaError> {
        let token = cred.access_token().ok_or(QuotaError::Unauthorized)?;
        let ua = self.user_agent(cred.auth_method());
        let body_str = serde_json::to_string(&body)
            .map_err(|e| QuotaError::Other(format!("serializing {path} request: {e}")))?;
        let r = crate::http::request(
            "POST",
            &format!("{BASE}:{path}"),
            &[
                ("Authorization", &format!("Bearer {token}")),
                ("User-Agent", &ua),
                ("Content-Type", "application/json"),
            ],
            Some(body_str.as_str()),
            30,
        )
        .map_err(|e| QuotaError::Other(format!("request to {path} failed: {e}")))?;
        let (status, text) = (r.status, r.body);
        if status == 401 {
            return Err(QuotaError::Unauthorized);
        }
        if status == 403 {
            return Err(QuotaError::Forbidden(extract_api_error(&text)));
        }
        if !(200..300).contains(&status) {
            return Err(QuotaError::Other(format!(
                "HTTP {status} from {path}: {}",
                extract_api_error(&text)
            )));
        }
        serde_json::from_str(&text)
            .map_err(|e| QuotaError::Other(format!("parsing {path} response: {e}")))
    }

    pub fn load_code_assist(&self, cred: &Credential) -> Result<Value, QuotaError> {
        self.call(
            "loadCodeAssist",
            cred,
            json!({"metadata": {"ideType": "ANTIGRAVITY"}}),
        )
    }

    pub fn quota(&self, cred: &Credential, project: Option<&str>) -> Result<QuotaData, QuotaError> {
        let value = self.call(
            "retrieveUserQuotaSummary",
            cred,
            json!({"project": project.unwrap_or(DEFAULT_PROJECT)}),
        )?;
        let root = value.get("response").unwrap_or(&value);
        QuotaData::from_api(root).map_err(|e| QuotaError::Other(e.to_string()))
    }
}

pub struct LsClient {
    timeout_s: u64,
    base: String,
    csrf: String,
}

impl LsClient {
    pub fn new(daemon: &DaemonInfo) -> Result<Self> {
        Self::with_timeout(daemon, Duration::from_secs(5))
    }

    pub fn with_timeout(daemon: &DaemonInfo, timeout: Duration) -> Result<Self> {
        Ok(Self {
            timeout_s: timeout.as_secs().max(1),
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
            self.timeout_s,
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
        let quota = QuotaData::from_api(root)?;
        if !quota.groups.iter().any(|g| !g.buckets.is_empty()) {
            bail!("language server returned no quota buckets");
        }
        Ok(quota)
    }

    pub fn auth_logout(&self) -> Result<()> {
        self.rpc("AuthLogout", json!({}))?;
        Ok(())
    }
}
