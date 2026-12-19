use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::fmt;
use std::time::Duration;

use crate::model::{Config, Credential, QuotaData};
use crate::util;
use crate::util::{DaemonInfo, arch_name, os_name};

pub const DEFAULT_PROJECT: &str = "aicode-consumers";
const BASE: &str = "https://daily-cloudcode-pa.googleapis.com/v1internal";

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
    http: ureq::Agent,
    version: String,
}

impl ApiClient {
    pub fn new(config: &Config) -> Result<Self> {
        let http: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(30)))
            .http_status_as_error(false)
            .user_agent(format!("agswitch/{}", env!("CARGO_PKG_VERSION")))
            .tls_config(
                ureq::tls::TlsConfig::builder()
                    .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                    .build(),
            )
            .build()
            .into();
        Ok(Self {
            http,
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
        let mut response = self
            .http
            .post(format!("{BASE}:{path}"))
            .header("Authorization", format!("Bearer {token}"))
            .header("User-Agent", &ua)
            .header("Content-Type", "application/json")
            .send(body_str.as_str())
            .map_err(|e| QuotaError::Other(format!("request to {path} failed: {e}")))?;
        let status = response.status().as_u16();
        let text = response
            .body_mut()
            .read_to_string()
            .map_err(|e| QuotaError::Other(format!("reading {path} response: {e}")))?;
        if status == 401 {
            return Err(QuotaError::Unauthorized);
        }
        if status == 403 {
            return Err(QuotaError::Forbidden(util::truncate_display(&text, 400)));
        }
        if !(200..300).contains(&status) {
            return Err(QuotaError::Other(format!(
                "HTTP {status} from {path}: {}",
                util::truncate_display(&text, 400)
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
    http: ureq::Agent,
    base: String,
    csrf: String,
}

impl LsClient {
    pub fn new(daemon: &DaemonInfo) -> Result<Self> {
        Self::with_timeout(daemon, Duration::from_secs(5))
    }

    pub fn with_timeout(daemon: &DaemonInfo, timeout: Duration) -> Result<Self> {
        let http: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(timeout))
            .http_status_as_error(false)
            .tls_config(
                ureq::tls::TlsConfig::builder()
                    .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                    .build(),
            )
            .build()
            .into();
        Ok(Self {
            http,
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
        let mut response = self
            .http
            .post(&url)
            .header("x-antigravity-csrf-token", &self.csrf)
            .header("Content-Type", "application/json")
            .send(body_str.as_str())
            .with_context(|| format!("calling language server {method}"))?;
        let status = response.status().as_u16();
        let text = response.body_mut().read_to_string().unwrap_or_default();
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

    pub fn quota(&self) -> Result<QuotaData> {
        let v = self.rpc("RetrieveUserQuotaSummary", json!({}))?;
        let root = v.get("response").unwrap_or(&v);
        QuotaData::from_api(root)
    }

    pub fn auth_logout(&self) -> Result<()> {
        self.rpc("AuthLogout", json!({}))?;
        Ok(())
    }
}
