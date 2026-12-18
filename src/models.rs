use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::client::{segment, Client};
use crate::{KeepAlive, Result};

/// What a model is for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ModelKind {
    /// Speech to text.
    Speech,
    /// A language model for chat.
    Language,
    /// Text or audio embeddings.
    Embedding,
    /// A kind this SDK does not know yet.
    #[serde(other)]
    Other,
}

/// One callable model on the server (`GET /v1/models`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Model {
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    /// What the model is for; `None` on a server that does not say.
    #[serde(default, rename = "type")]
    pub kind: Option<ModelKind>,
    /// True for the server's default speech model.
    #[serde(default)]
    pub default: bool,
    /// What the model can do (the server's capability matrix).
    #[serde(default)]
    pub capabilities: Value,
    #[serde(default)]
    pub languages: Vec<String>,
    #[serde(default)]
    pub language_detect: bool,
    #[serde(default)]
    pub context_length: Option<u64>,
    /// Every other field the server sends, kept as it came.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Model {
    /// True when the capability `name` is reported `supported`.
    pub fn can(&self, name: &str) -> bool {
        match &self.capabilities[name] {
            Value::Bool(b) => *b,
            Value::Object(o) => o.get("status").and_then(Value::as_str) == Some("supported"),
            _ => false,
        }
    }
}

#[derive(Deserialize)]
struct List<T> {
    data: Vec<T>,
}

/// The answer to [`Client::warm`]: the load has started (or the model was already loaded).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoadStarted {
    pub model: String,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub state: Option<String>,
    #[serde(default)]
    pub loaded: bool,
    /// The keep-alive the server will use, in its own form (`"1800s"`).
    #[serde(default)]
    pub keep_alive: Option<Value>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// One model loaded or loading now.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoadedModel {
    #[serde(default, alias = "id")]
    pub model: String,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// The models loaded now and the server's default keep-alive (`GET /models/manage/loaded`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoadedModels {
    #[serde(default)]
    pub data: Vec<LoadedModel>,
    #[serde(default)]
    pub default_keep_alive: Option<Value>,
}

impl Client {
    /// Every callable model, of every kind.
    pub async fn models(&self) -> Result<Vec<Model>> {
        Ok(self.get::<List<Model>>("/v1/models").await?.data)
    }

    /// One model by id.
    pub async fn model(&self, id: &str) -> Result<Model> {
        self.get(&format!("/v1/models/{}", segment(id))).await
    }

    /// Starts loading `model` in the background and keeps it loaded for `keep_alive`
    /// (the server's default when `None`). Answers before the load ends.
    pub async fn warm(&self, model: &str, keep_alive: Option<KeepAlive>) -> Result<LoadStarted> {
        let body = match keep_alive {
            Some(keep) => serde_json::json!({ "keep_alive": keep }),
            None => serde_json::json!({}),
        };
        self.post_json(&format!("/models/manage/{}/load", segment(model)), &body)
            .await
    }

    /// Frees `model` now and cancels a load of it in flight. True if anything changed.
    pub async fn unload(&self, model: &str) -> Result<bool> {
        let answer: Value = self
            .post_empty(&format!("/models/manage/{}/unload", segment(model)))
            .await?;
        Ok(answer["unloaded"].as_bool().unwrap_or(false))
    }

    /// Frees the loaded speech model (admin).
    pub async fn unload_speech(&self) -> Result<()> {
        let _: Value = self.post_empty("/models/manage/unload").await?;
        Ok(())
    }

    /// The models loaded or loading now.
    pub async fn loaded(&self) -> Result<LoadedModels> {
        self.get("/models/manage/loaded").await
    }
}
