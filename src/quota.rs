use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::time::Duration;

use crate::model::{Config, Credential, ModelInfo, QuotaData, models_from_api};
use crate::util;
use crate::util::{DaemonInfo, arch_name, os_name};

pub const DEFAULT_PROJECT: &str = "aicode-consumers";
const BASE: &str = "https://daily-cloudcode-pa.googleapis.com/v1internal";

#[derive(Debug, thiserror::Error)]
pub enum QuotaError {
    #[error("access token expired or invalid")]
    Unauthorized,
    #[error("quota API rejected the request: {0}")]
    Forbidden(String),
    #[error("{0}")]
    Other(String),
}

#[derive(Clone)]
pub struct ApiClient {
    http: reqwest::blocking::Client,
    version: String,
}

impl ApiClient {
    pub fn new(config: &Config) -> Result<Self> {
        let http = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(30))
            .user_agent(format!("agswitch/{}", env!("CARGO_PKG_VERSION")))
            .build()
            .context("creating quota HTTP client")?;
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
        let response = self
            .http
            .post(format!("{BASE}:{path}"))
            .bearer_auth(token)
            .header(reqwest::header::USER_AGENT, ua)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .json(&body)
            .send()
            .map_err(|e| QuotaError::Other(format!("request to {path} failed: {e}")))?;
        let status = response.status();
        let text = response
            .text()
            .map_err(|e| QuotaError::Other(format!("reading {path} response: {e}")))?;
        if status == reqwest::StatusCode::UNAUTHORIZED {
            return Err(QuotaError::Unauthorized);
        }
        if status == reqwest::StatusCode::FORBIDDEN {
            return Err(QuotaError::Forbidden(util::truncate_display(&text, 400)));
        }
        if !status.is_success() {
            return Err(QuotaError::Other(format!(
                "HTTP {} from {path}: {}",
                status.as_u16(),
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

    pub fn models(
        &self,
        cred: &Credential,
        project: Option<&str>,
    ) -> Result<Vec<ModelInfo>, QuotaError> {
        let value = self.call(
            "fetchAvailableModels",
            cred,
            json!({"project": project.unwrap_or(DEFAULT_PROJECT)}),
        )?;
        Ok(models_from_api(&value))
    }
}

pub struct LsClient {
    http: reqwest::blocking::Client,
    base: String,
    csrf: String,
}

impl LsClient {
    pub fn new(daemon: &DaemonInfo) -> Result<Self> {
        Self::with_timeout(daemon, Duration::from_secs(5))
    }

    pub fn with_timeout(daemon: &DaemonInfo, timeout: Duration) -> Result<Self> {
        let http = reqwest::blocking::Client::builder()
            .timeout(timeout)
            .build()
            .context("creating language server HTTP client")?;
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
        let response = self
            .http
            .post(&url)
            .header("x-antigravity-csrf-token", &self.csrf)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .json(&body)
            .send()
            .with_context(|| format!("calling language server {method}"))?;
        let status = response.status();
        let text = response.text().unwrap_or_default();
        if !status.is_success() {
            bail!(
                "language server {method} returned HTTP {}: {}",
                status.as_u16(),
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
