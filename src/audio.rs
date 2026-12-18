use reqwest::multipart::{Form, Part};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::client::{Client, Wire};
use crate::cloud::deepgram;
use crate::{Error, KeepAlive, Provider, Result, Task};

/// `POST /v1/audio/transcriptions` or `/v1/audio/translations`: one audio file.
#[derive(Debug, Clone)]
pub struct TranscriptionRequest {
    /// The audio file's bytes (WAV, MP3, FLAC, ...).
    pub audio: Vec<u8>,
    /// The file name; its extension tells the server the format.
    pub file_name: String,
    /// The model; `None` uses the server's default speech model.
    pub model: Option<String>,
    pub language: Option<String>,
    /// For translation: the language to translate into.
    pub target_language: Option<String>,
    pub prompt: Option<String>,
    /// Words to favour.
    pub boost: Vec<String>,
    pub boost_weight: Option<f64>,
    pub temperature: Option<f64>,
    /// `json` (the default), `verbose_json`, `text`, `srt` or `vtt`.
    pub response_format: Option<String>,
    /// `word` and/or `segment`, with `verbose_json`.
    pub timestamp_granularities: Vec<String>,
    /// `normal` or `interactive`.
    pub priority: Option<String>,
    pub keep_alive: Option<KeepAlive>,
}

impl TranscriptionRequest {
    pub fn new(audio: Vec<u8>, file_name: impl Into<String>) -> Self {
        TranscriptionRequest {
            audio,
            file_name: file_name.into(),
            model: None,
            language: None,
            target_language: None,
            prompt: None,
            boost: Vec::new(),
            boost_weight: None,
            temperature: None,
            response_format: None,
            timestamp_granularities: Vec::new(),
            priority: None,
            keep_alive: None,
        }
    }

    pub fn model(mut self, model: impl Into<String>) -> Self {
        self.model = Some(model.into());
        self
    }

    pub fn language(mut self, language: impl Into<String>) -> Self {
        self.language = Some(language.into());
        self
    }

    pub fn prompt(mut self, prompt: impl Into<String>) -> Self {
        self.prompt = Some(prompt.into());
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

    /// The form; to STT Server with the fields only it takes (boost, priority, keep_alive, the
    /// target language).
    fn form(&self, translation: bool, wire: Wire) -> Form {
        let mut form = Form::new().part(
            "file",
            Part::bytes(self.audio.clone()).file_name(self.file_name.clone()),
        );
        let text = |form: Form, key: &str, value: &Option<String>| match value {
            Some(v) => form.text(key.to_owned(), v.clone()),
            None => form,
        };
        form = text(form, "model", &self.model);
        form = text(form, "language", &self.language);
        form = text(form, "prompt", &self.prompt);
        form = text(form, "response_format", &self.response_format);
        form = text(form, "temperature", &self.temperature.map(|t| t.to_string()));
        for granularity in &self.timestamp_granularities {
            form = form.text("timestamp_granularities[]", granularity.clone());
        }
        if wire != Wire::SttServer {
            return form;
        }
        if translation {
            form = text(form, "target_language", &self.target_language);
        }
        form = text(form, "priority", &self.priority);
        form = text(form, "boost_weight", &self.boost_weight.map(|w| w.to_string()));
        for word in &self.boost {
            form = form.text("boost[]", word.clone());
        }
        if let Some(keep) = &self.keep_alive {
            // A form field is text: a number is sent as its digits, text as it is.
            let value = match keep.as_json() {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            form = form.text("keep_alive", value);
        }
        form
    }
}

/// The answer to a transcription or translation.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Transcription {
    pub text: String,
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub duration: Option<f64>,
    #[serde(default)]
    pub segments: Option<Value>,
    #[serde(default)]
    pub words: Option<Value>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Client {
    /// Speech to text.
    pub async fn transcribe(&self, request: &TranscriptionRequest) -> Result<Transcription> {
        match self.offering(Task::Transcription)? {
            Wire::Deepgram => {
                let builder = self.call(Method::POST, deepgram::LISTEN)?;
                deepgram::transcription(self.json(deepgram::listen(builder, request)).await?)
            }
            Wire::Anthropic => Err(Error::unsupported(Provider::Anthropic, Task::Transcription)),
            wire => {
                self.audio("/v1/audio/transcriptions", request, false, wire)
                    .await
            }
        }
    }

    /// Speech to text in another language.
    pub async fn translate(&self, request: &TranscriptionRequest) -> Result<Transcription> {
        let wire = self.offering(Task::Translation)?;
        self.audio("/v1/audio/translations", request, true, wire)
            .await
    }

    /// An OpenAI-shaped audio call (STT Server, OpenAI, Groq).
    async fn audio(
        &self,
        path: &str,
        request: &TranscriptionRequest,
        translation: bool,
        wire: Wire,
    ) -> Result<Transcription> {
        let response = self
            .send(
                self.call(Method::POST, path)?
                    .multipart(request.form(translation, wire)),
            )
            .await?;
        let body = response.text().await?;
        match request.response_format.as_deref() {
            Some("text" | "srt" | "vtt") => Ok(Transcription {
                text: body,
                ..Default::default()
            }),
            _ => serde_json::from_str(&body).map_err(Into::into),
        }
    }
}
