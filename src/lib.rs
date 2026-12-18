//! # stt-sdk
//!
//! One client, [`Client`], for STT Server, the cloud providers (OpenAI, Anthropic, Groq,
//! Deepgram, Gemini, OpenRouter) and custom OpenAI-compatible endpoints ([`Client::compatible`]),
//! in the OpenAI shape:
//!
//! - the model list, every kind (speech, language, embeddings, voices), with what each can do
//!   ([`Model::tasks`]): STT Server's, or a cloud provider's live list to pick from (without the
//!   models the SDK has no call for, embeddings included);
//! - one master list ([`Catalog`]): the models picked of every provider that has a key, kept in
//!   a file, and STT Server's; the SDK keeps no model list of its own;
//! - [`Client::warm`] with a [`KeepAlive`], unload, the loaded models, and a `keep_alive`
//!   option on every model call, passed to STT Server unchanged (a cloud provider has no
//!   warming, so it is not sent there);
//! - chat completions (whole and streamed, tools, JSON schema; the usage with cached and reasoning
//!   tokens; a stream that says whether it ended, [`ChatStream::finished`]), transcription,
//!   translation, live transcription and read-aloud, on every service that offers them
//!   ([`Provider::tasks`]);
//! - STT Server's speaker calls: where the speech is, voice fingerprints and who spoke when;
//! - health and readiness, and a connection opened ahead of a call ([`Client::connect`]);
//! - model management: install, remove, default model, models folder;
//! - each cloud provider's key, checked when it is added ([`Client::add_key`]) and kept in the
//!   Windows credential store ([`Keys`]).
//!
//! Every failure is one [`Error`]. An address and a token are all an STT Server client needs:
//!
//! ```no_run
//! # async fn run() -> Result<(), stt_sdk::Error> {
//! use stt_sdk::{ChatRequest, Client, KeepAlive, Message};
//!
//! let client = Client::new("http://127.0.0.1:8765", Some("token".into()))?;
//! let models = client.models().await?;
//! client.warm(&models[0].id, Some(KeepAlive::text("30m"))).await?;
//! let answer = client
//!     .chat(&ChatRequest::new(&models[0].id, vec![Message::user("Hello")]))
//!     .await?;
//! println!("{}", answer.text());
//! # Ok(()) }
//! ```
//!
//! A cloud provider needs its key, added once:
//!
//! ```no_run
//! # async fn run(keys: stt_sdk::Keys) -> Result<(), stt_sdk::Error> {
//! use stt_sdk::{ChatRequest, Client, Message, Provider};
//!
//! let claude = Client::cloud(Provider::Anthropic, keys)?;
//! claude.add_key("sk-ant-...").await?;
//! let answer = claude
//!     .chat(&ChatRequest::new("claude-sonnet-5-5", vec![Message::user("Hello")]))
//!     .await?;
//! # Ok(()) }
//! ```
//!
//! Its models are picked from its live list and kept; the master list holds every pick and
//! STT Server's models:
//!
//! ```no_run
//! # async fn run(keys: stt_sdk::Keys, server: stt_sdk::Client) -> Result<(), stt_sdk::Error> {
//! use stt_sdk::{Catalog, Client, Provider, Task};
//!
//! let catalog = Catalog::new(keys.clone(), "picks.json", Some(server));
//! let openai = Client::cloud(Provider::OpenAi, keys)?;
//! let offered = openai.models().await?;
//! let chat: Vec<_> = offered.into_iter().filter(|m| m.tasks().contains(&Task::Chat)).collect();
//! catalog.pick(Provider::OpenAi, chat)?;
//! for model in catalog.list().await?.models {
//!     println!("{} {:?} {:?}", model.id, model.provider(), model.tasks());
//! }
//! # Ok(()) }
//! ```
//!
//! The SDK connects to services; it never starts or runs one.

mod audio;
mod chat;
mod client;
mod cloud;
mod error;
mod keep_alive;
mod keys;
mod live;
mod manage;
mod models;
mod speakers;
mod speech;
mod status;

pub use audio::{Transcription, TranscriptionRequest};
pub use chat::{
    ChatChunk, ChatChunkChoice, ChatChoice, ChatCompletion, ChatRequest, ChatStream,
    CompletionTokensDetails, Delta, Message, PromptTokensDetails, ToolCall, ToolCallFunction,
    Usage,
};
pub use client::Client;
pub use cloud::{Provider, Task};
pub use error::Error;
pub use keep_alive::KeepAlive;
#[cfg(windows)]
pub use keys::CredentialStore;
pub use keys::{ApiKey, KeyStatus, Keys, MemoryStore, SecretStore};
pub use live::{LiveConfig, LiveEvent, LiveSession};
pub use manage::{
    DefaultModel, LocalConfig, ManagedModel, ModelsFolder, Operation, OperationStarted,
    OperationState, RemovedModel, SetDefault,
};
pub use models::{Catalog, LoadStarted, MasterList, ServerState, LoadedModel, LoadedModels, Model, ModelKind};
pub use speakers::{
    DiarizationRequest, Diarization, DiarizedSegment, KnownSpeaker, SpeakerEmbeddingRequest,
    SpeakerEmbeddings, SpeakerSegment, SpeechDetection, SpeechDetectionRequest, SpeechSegment,
};
pub use speech::{Speech, SpeechRequest};
pub use status::{Health, Readiness};

/// The result of every call.
pub type Result<T> = std::result::Result<T, Error>;
