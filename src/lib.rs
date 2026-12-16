//! # stt-sdk
//!
//! One client, [`Client`], for every STT Server call, in the OpenAI shape:
//!
//! - the model list, every kind (speech, language, embeddings), with what each can do;
//! - [`Client::warm`] with a [`KeepAlive`], unload, the loaded models, and a `keep_alive`
//!   option on every model call, passed to the server unchanged;
//! - chat completions (whole and streamed, tools, JSON schema), transcription, translation and
//!   live transcription (`/v1/realtime`);
//! - health and readiness;
//! - model management: install, remove, default model, models folder.
//!
//! Every failure is one [`Error`]. An address and a token are all the client needs:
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
//! The SDK connects to STT Server; it never starts or runs one.

mod audio;
mod chat;
mod client;
mod error;
mod keep_alive;
mod live;
mod manage;
mod models;
mod status;

pub use audio::{Transcription, TranscriptionRequest};
pub use chat::{
    ChatChunk, ChatChunkChoice, ChatChoice, ChatCompletion, ChatRequest, ChatStream, Delta,
    Message, ToolCall, ToolCallFunction, Usage,
};
pub use client::Client;
pub use error::Error;
pub use keep_alive::KeepAlive;
pub use live::{LiveConfig, LiveEvent, LiveSession};
pub use manage::{
    DefaultModel, LocalConfig, ManagedModel, ModelsFolder, Operation, OperationStarted,
    OperationState, RemovedModel, SetDefault,
};
pub use models::{LoadStarted, LoadedModel, LoadedModels, Model, ModelKind};
pub use status::{Health, Readiness};

/// The result of every call.
pub type Result<T> = std::result::Result<T, Error>;
