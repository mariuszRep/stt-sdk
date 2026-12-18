use std::time::Duration;

use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::client::{segment, Client};
use crate::{Error, Result};

/// One model the server knows, installed or not (`GET /models/manage`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManagedModel {
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    /// The model's file is on disk.
    #[serde(default)]
    pub downloaded: bool,
    /// The default speech model.
    #[serde(default)]
    pub default: bool,
    /// Downloaded but not checked yet: not callable until verified.
    #[serde(default)]
    pub needs_verification: bool,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// A long-running job (install, verify, refresh) has started.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OperationStarted {
    pub operation_id: String,
    #[serde(default)]
    pub state: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OperationState {
    Queued,
    Running,
    Completed,
    Failed,
    Cancelled,
    #[serde(other)]
    Other,
}

impl OperationState {
    pub fn is_finished(&self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }
}

/// Where a long-running job stands.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Operation {
    pub operation_id: String,
    pub state: OperationState,
    #[serde(default)]
    pub progress_bytes: Option<u64>,
    #[serde(default)]
    pub total_bytes: Option<u64>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub error_code: Option<String>,
    #[serde(default)]
    pub result: Option<Value>,
}

/// The default speech model.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DefaultModel {
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effective_capabilities: Option<Value>,
}

/// The answer to [`Client::set_default_model`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetDefault {
    pub model: String,
    #[serde(default)]
    pub backend: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemovedModel {
    #[serde(default)]
    pub removed: bool,
    #[serde(default)]
    pub file_deleted: bool,
}

/// The server's settings (`GET /v1/local/config`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LocalConfig {
    #[serde(default)]
    pub user_models_dir: Option<String>,
    #[serde(default)]
    pub keep_alive: Option<Value>,
    #[serde(default)]
    pub network_mode: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Where the server finds models dropped in by hand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelsFolder {
    /// The server's own folder.
    Default,
    /// Ollama's models folder.
    Ollama,
    /// An absolute path to an existing folder.
    Path(String),
}

impl ModelsFolder {
    fn as_setting(&self) -> String {
        match self {
            ModelsFolder::Default => "default".into(),
            ModelsFolder::Ollama => "ollama".into(),
            ModelsFolder::Path(p) => p.clone(),
        }
    }

    fn from_setting(value: &str) -> Self {
        match value {
            "" | "default" => ModelsFolder::Default,
            "ollama" => ModelsFolder::Ollama,
            other => ModelsFolder::Path(other.to_owned()),
        }
    }
}

#[derive(Deserialize)]
struct List<T> {
    #[serde(default = "Vec::new")]
    data: Vec<T>,
}

/// How often [`Client::wait_operation`] asks.
const POLL_EVERY: Duration = Duration::from_millis(500);

impl Client {
    /// Every model the server knows, installed or not (admin).
    pub async fn managed_models(&self) -> Result<Vec<ManagedModel>> {
        Ok(self.get::<List<ManagedModel>>("/models/manage").await?.data)
    }

    /// The server's recommended models for this machine.
    pub async fn recommendations(&self) -> Result<Vec<Value>> {
        Ok(self
            .get::<List<Value>>("/models/manage/recommendations")
            .await?
            .data)
    }

    /// Starts installing (downloading) a catalog model; see [`Client::wait_operation`].
    pub async fn install(&self, id: &str) -> Result<OperationStarted> {
        self.post_empty(&format!("/models/manage/{}/download", segment(id)))
            .await
    }

    /// Starts checking an installed model's file.
    pub async fn verify(&self, id: &str) -> Result<OperationStarted> {
        self.post_empty(&format!("/models/manage/{}/verify", segment(id)))
            .await
    }

    /// Looks again for models dropped into the models folder.
    pub async fn refresh_models(&self) -> Result<OperationStarted> {
        self.post_empty("/models/manage/refresh").await
    }

    /// Removes an installed model.
    pub async fn remove(&self, id: &str) -> Result<RemovedModel> {
        self.delete(&format!("/models/manage/{}", segment(id))).await
    }

    /// The default speech model.
    pub async fn default_model(&self) -> Result<DefaultModel> {
        self.get("/models/manage/default").await
    }

    /// Makes `id` the default speech model.
    pub async fn set_default_model(&self, id: &str) -> Result<SetDefault> {
        self.post_empty(&format!("/models/manage/{}/default", segment(id)))
            .await
    }

    /// Clears the default speech model.
    pub async fn clear_default_model(&self) -> Result<()> {
        let _: Value = self.delete("/models/manage/default").await?;
        Ok(())
    }

    /// Where a long-running job stands.
    pub async fn operation(&self, id: &str) -> Result<Operation> {
        self.get(&format!("/models/manage/operations/{}", segment(id)))
            .await
    }

    /// Cancels a long-running job.
    pub async fn cancel_operation(&self, id: &str) -> Result<()> {
        let _: Value = self
            .post_empty(&format!("/models/manage/operations/{}/cancel", segment(id)))
            .await?;
        Ok(())
    }

    /// Asks until the job ends, calling `progress` with each answer. A failed or cancelled job
    /// becomes [`Error::Operation`].
    pub async fn wait_operation(
        &self,
        id: &str,
        mut progress: impl FnMut(&Operation),
    ) -> Result<Operation> {
        loop {
            let operation = self.operation(id).await?;
            progress(&operation);
            match operation.state {
                OperationState::Completed => return Ok(operation),
                OperationState::Failed | OperationState::Cancelled => {
                    return Err(Error::Operation {
                        id: id.to_owned(),
                        state: format!("{:?}", operation.state).to_lowercase(),
                        code: operation.error_code.clone(),
                        message: operation.error.clone().unwrap_or_default(),
                    })
                }
                _ => tokio::time::sleep(POLL_EVERY).await,
            }
        }
    }

    /// The server's settings (admin).
    pub async fn config(&self) -> Result<LocalConfig> {
        self.get("/v1/local/config").await
    }

    /// Changes the server's settings: only the fields in `patch` change (admin).
    pub async fn update_config(&self, patch: &Value) -> Result<LocalConfig> {
        self.json(self.request(Method::PATCH, "/v1/local/config")?.json(patch))
            .await
    }

    /// The models folder.
    pub async fn models_folder(&self) -> Result<ModelsFolder> {
        let config = self.config().await?;
        Ok(ModelsFolder::from_setting(
            config.user_models_dir.as_deref().unwrap_or("default"),
        ))
    }

    /// Changes the models folder.
    pub async fn set_models_folder(&self, folder: &ModelsFolder) -> Result<ModelsFolder> {
        let config = self
            .update_config(&serde_json::json!({ "user_models_dir": folder.as_setting() }))
            .await?;
        Ok(ModelsFolder::from_setting(
            config.user_models_dir.as_deref().unwrap_or("default"),
        ))
    }

    /// The machine the server runs on: system, memory, graphics, server version.
    pub async fn system(&self) -> Result<Value> {
        self.get("/v1/local/system").await
    }

    /// Asks the server to stop (admin). It answers before it is gone: the caller that started it
    /// waits for it to end. The SDK never starts a server; this is for the app that did.
    pub async fn shutdown(&self) -> Result<()> {
        let _: Value = self.post_empty("/v1/local/shutdown").await?;
        Ok(())
    }
}
