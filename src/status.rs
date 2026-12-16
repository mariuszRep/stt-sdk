use std::time::Duration;

use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::client::Client;
use crate::{Error, Result};

/// Health and readiness answer fast or not at all.
const STATUS_WITHIN: Duration = Duration::from_secs(5);

/// `GET /health`: the server is up.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Health {
    pub status: String,
    #[serde(default)]
    pub service: Option<String>,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub api_level: Option<u32>,
    #[serde(default)]
    pub default_model: Option<String>,
    #[serde(default)]
    pub loaded_model: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// `GET /readiness`: whether the default speech model is loaded and ready.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Readiness {
    /// `ready` or `not_ready`.
    pub status: String,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub elapsed_ms: Option<u64>,
    #[serde(default)]
    pub default_model: Option<String>,
    #[serde(default)]
    pub loaded_model: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Readiness {
    pub fn is_ready(&self) -> bool {
        self.status == "ready"
    }
}

impl Client {
    /// Whether the server is up, and which version it is.
    pub async fn health(&self) -> Result<Health> {
        self.json(self.request(Method::GET, "/health")?.timeout(STATUS_WITHIN))
            .await
    }

    /// Whether the server is ready to transcribe. A server still loading answers
    /// `not_ready` with a reason, not an error.
    pub async fn readiness(&self) -> Result<Readiness> {
        let response = self
            .request(Method::GET, "/readiness")?
            .timeout(STATUS_WITHIN)
            .send()
            .await?;
        let status = response.status();
        let body = response.text().await?;
        if status.is_success() || status.as_u16() == 503 {
            if let Ok(readiness) = serde_json::from_str::<Readiness>(&body) {
                return Ok(readiness);
            }
        }
        Err(Error::from_body(status.as_u16(), &body))
    }
}
