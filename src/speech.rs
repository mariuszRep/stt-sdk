use reqwest::header::CONTENT_TYPE;
use reqwest::Method;
use serde::Serialize;

use crate::client::{Client, Wire};
use crate::cloud::{deepgram, openai};
use crate::{Error, KeepAlive, Provider, Result, Task};

/// `POST /v1/audio/speech`: text to read aloud, in the OpenAI shape plus `keep_alive`.
#[derive(Debug, Clone, Serialize)]
pub struct SpeechRequest {
    pub model: String,
    pub input: String,
    /// The voice; Deepgram's voice is its model, so it takes none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub voice: Option<String>,
    /// `mp3`, `wav`, `pcm`, `opus`, `flac` or `aac`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response_format: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub speed: Option<f64>,
    /// How to read it (OpenAI's newer voices).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keep_alive: Option<KeepAlive>,
}

impl SpeechRequest {
    pub fn new(model: impl Into<String>, input: impl Into<String>) -> Self {
        SpeechRequest {
            model: model.into(),
            input: input.into(),
            voice: None,
            response_format: None,
            speed: None,
            instructions: None,
            keep_alive: None,
        }
    }

    pub fn voice(mut self, voice: impl Into<String>) -> Self {
        self.voice = Some(voice.into());
        self
    }

    pub fn response_format(mut self, format: impl Into<String>) -> Self {
        self.response_format = Some(format.into());
        self
    }

    pub fn keep_alive(mut self, keep_alive: impl Into<KeepAlive>) -> Self {
        self.keep_alive = Some(keep_alive.into());
        self
    }
}

/// The audio read aloud, as the service sent it.
#[derive(Debug, Clone)]
pub struct Speech {
    pub audio: Vec<u8>,
    /// `audio/mpeg`, `audio/wav`, ...
    pub content_type: String,
}

impl Client {
    /// Read-aloud: the audio of `request.input`. An answer in words (a gateway's text or JSON)
    /// or empty audio is an error, never audio.
    pub async fn speech(&self, request: &SpeechRequest) -> Result<Speech> {
        const SPEECH: &str = "/v1/audio/speech";
        let builder = match self.offering(Task::Speech)? {
            Wire::SttServer => self.call(Method::POST, SPEECH)?.json(request),
            Wire::OpenAi => self.call(Method::POST, SPEECH)?.json(&openai::body(request)?),
            Wire::Deepgram => deepgram::speak(self.call(Method::POST, deepgram::SPEAK)?, request),
            Wire::Anthropic => return Err(Error::unsupported(Provider::Anthropic, Task::Speech)),
        };
        let response = self.send(builder).await?;
        let content_type = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        if content_type.starts_with("text/") || content_type.starts_with("application/json") {
            return Err(Error::Protocol(format!("the answer is {content_type}, not audio")));
        }
        let audio = response.bytes().await?;
        if audio.is_empty() {
            return Err(Error::Protocol("the audio is empty".into()));
        }
        Ok(Speech {
            audio: Vec::from(audio),
            content_type,
        })
    }
}
