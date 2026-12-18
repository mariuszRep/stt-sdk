//! The models: one service's live list ([`Client::models`]) and the one list of every model
//! picked ([`Catalog`]).

mod catalog;

use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

pub use catalog::{Catalog, MasterList, ServerState};

use crate::client::{segment, Client, Wire};
use crate::cloud::{anthropic, deepgram, openai, openrouter};
use crate::{KeepAlive, Provider, Result, Task};

/// What a model is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ModelKind {
    /// Speech to text.
    Speech,
    /// A language model for chat.
    Language,
    /// Text or audio embeddings.
    Embedding,
    /// Text to speech: read-aloud.
    Voice,
    /// A kind this SDK does not know yet.
    #[serde(other)]
    Other,
}

/// One callable model in the OpenAI shape: STT Server's or a cloud provider's.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Model {
    pub id: String,
    /// Who serves the model: `local` for STT Server, a cloud provider's id (`openai`, ...) for
    /// a provider's ([`Model::provider`]), `custom` for a custom endpoint's.
    #[serde(default)]
    pub owned_by: Option<String>,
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

/// Who serves a custom endpoint's models ([`Model::owned_by`]).
pub(crate) const CUSTOM: &str = "custom";

impl Model {
    /// A cloud provider's model, served by `provider`.
    pub(crate) fn cloud(provider: Provider, id: &str, kind: ModelKind) -> Model {
        Model::served_by(provider.id(), id, kind)
    }

    /// A model of a cloud provider or a custom endpoint, served by `owner`.
    pub(crate) fn served_by(owner: &str, id: &str, kind: ModelKind) -> Model {
        Model {
            id: id.to_owned(),
            owned_by: Some(owner.to_owned()),
            name: None,
            kind: Some(kind),
            default: false,
            capabilities: json!({}),
            languages: Vec::new(),
            language_detect: false,
            context_length: None,
            extra: Map::from_iter([("object".to_owned(), json!("model"))]),
        }
    }

    /// True when the capability `name` is reported `supported`.
    pub fn can(&self, name: &str) -> bool {
        match &self.capabilities[name] {
            Value::Bool(b) => *b,
            Value::Object(o) => o.get("status").and_then(Value::as_str) == Some("supported"),
            _ => false,
        }
    }

    /// The cloud provider that serves the model; `None` for STT Server's.
    pub fn provider(&self) -> Option<Provider> {
        self.owned_by.as_deref().and_then(Provider::from_id)
    }

    /// What the model can do through this SDK: a language model chats, a voice reads aloud, a
    /// speech model transcribes a file, translates when it can `translation` and transcribes
    /// live when it can `streaming`.
    pub fn tasks(&self) -> Vec<Task> {
        match self.kind {
            Some(ModelKind::Language) => vec![Task::Chat],
            Some(ModelKind::Voice) => vec![Task::Speech],
            Some(ModelKind::Speech) => [
                (Task::Transcription, true),
                (Task::Translation, self.can("translation")),
                (Task::Live, self.can("streaming")),
            ]
            .into_iter()
            .filter_map(|(task, yes)| yes.then_some(task))
            .collect(),
            _ => Vec::new(),
        }
    }
}

/// Each model's id with its tasks, for the tests.
#[cfg(test)]
pub(crate) fn tasks_by_id(models: &[Model]) -> Vec<(&str, Vec<Task>)> {
    models.iter().map(|model| (model.id.as_str(), model.tasks())).collect()
}

/// One control of a capability matrix: supported or not.
pub(crate) fn status(yes: bool) -> Value {
    json!({ "status": if yes { "supported" } else { "unsupported" } })
}

/// The capability matrix of a cloud speech model: whether it translates, transcribes live and is
/// sent a prompt (Deepgram takes none). Every one is sent the language when it is given one.
pub(crate) fn speech_capabilities(translation: bool, streaming: bool, prompt: bool) -> Value {
    json!({
        "translation": status(translation),
        "streaming": status(streaming),
        "prompt": status(prompt),
        "language_hint": status(true),
    })
}

/// Every service lists its models here.
pub(crate) const MODELS: &str = "/v1/models";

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
    /// Every callable model, of every kind: STT Server's, or the cloud provider's or custom
    /// endpoint's live list with what each model is for (the list to pick from when a provider is
    /// added; see [`Catalog`]). A model the SDK has no call for, or whose task its provider does
    /// not offer, is left out.
    pub async fn models(&self) -> Result<Vec<Model>> {
        let wire = self.wire();
        if wire == Wire::SttServer {
            return Ok(self.get::<List<Model>>(MODELS).await?.data);
        }
        let provider = self.provider();
        let request = self.call(Method::GET, MODELS)?;
        let mut models = match (wire, provider) {
            (Wire::Anthropic, _) => {
                let request = request.query(&anthropic::MODELS_QUERY);
                anthropic::models(&self.json::<List<Value>>(request).await?.data)
            }
            (Wire::OpenAi, Some(Provider::OpenRouter)) => {
                let voices = self.call(Method::GET, MODELS)?.query(&openrouter::VOICES_QUERY);
                let (chat, voices) =
                    tokio::try_join!(self.json::<List<Value>>(request), self.json::<List<Value>>(voices))?;
                openrouter::models(&chat.data, &voices.data)
            }
            (Wire::OpenAi, _) => openai::models(provider, &self.json::<List<Value>>(request).await?.data),
            _ => deepgram::models(&self.json(request).await?),
        };
        models.retain(|model| {
            let tasks = model.tasks();
            !tasks.is_empty() && provider.map_or(true, |p| tasks.iter().all(|task| p.offers(*task)))
        });
        Ok(models)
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
