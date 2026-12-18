//! The cloud providers a [`Client`](crate::Client) reaches beside STT Server: what each offers,
//! where it lives and how its key is sent. Each provider's own request and answer shapes are in
//! its file; the rest of the crate speaks the one OpenAI-shaped contract. Groq, Gemini and
//! OpenRouter speak OpenAI's shape, as a custom endpoint does ([`Client::compatible`](crate::Client::compatible)).

pub(crate) mod anthropic;
pub(crate) mod deepgram;
pub(crate) mod openai;
pub(crate) mod openrouter;

use std::fmt;

use reqwest::header::{HeaderMap, HeaderName, HeaderValue, AUTHORIZATION};
use serde::{Deserialize, Serialize};

use crate::ApiKey;

/// A cloud provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    #[serde(rename = "openai")]
    OpenAi,
    Anthropic,
    Groq,
    Deepgram,
    Gemini,
    #[serde(rename = "openrouter")]
    OpenRouter,
}

/// A model task a provider may offer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Task {
    /// Chat completions, whole and streamed.
    Chat,
    /// Speech to text from one file.
    Transcription,
    /// Speech to text in another language.
    Translation,
    /// Live transcription over a socket.
    Live,
    /// Read-aloud: text to speech.
    Speech,
}

impl fmt::Display for Task {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Task::Chat => "chat",
            Task::Transcription => "transcription",
            Task::Translation => "translation",
            Task::Live => "live transcription",
            Task::Speech => "read-aloud",
        })
    }
}

impl Provider {
    /// Every provider.
    pub const ALL: [Provider; 6] = [
        Provider::OpenAi,
        Provider::Anthropic,
        Provider::Groq,
        Provider::Deepgram,
        Provider::Gemini,
        Provider::OpenRouter,
    ];

    /// The provider's id: `openai`, `anthropic`, `groq`, `deepgram`, `gemini`, `openrouter`.
    pub fn id(self) -> &'static str {
        match self {
            Provider::OpenAi => "openai",
            Provider::Anthropic => "anthropic",
            Provider::Groq => "groq",
            Provider::Deepgram => "deepgram",
            Provider::Gemini => "gemini",
            Provider::OpenRouter => "openrouter",
        }
    }

    /// The provider with this id.
    pub fn from_id(id: &str) -> Option<Provider> {
        Provider::ALL.into_iter().find(|p| p.id() == id)
    }

    /// The provider's address; every call path is joined under it. Gemini's already holds its API
    /// version ([`Provider::address_has_version`]).
    pub fn address(self) -> &'static str {
        match self {
            Provider::OpenAi => "https://api.openai.com/",
            Provider::Anthropic => "https://api.anthropic.com/",
            Provider::Groq => "https://api.groq.com/openai/",
            Provider::Deepgram => "https://api.deepgram.com/",
            Provider::Gemini => "https://generativelanguage.googleapis.com/v1beta/openai/",
            Provider::OpenRouter => "https://openrouter.ai/api/",
        }
    }

    /// True when the provider's address ends at its API version, as an OpenAI base URL does
    /// (Gemini's `.../v1beta/openai/`): the call paths are joined under it without their `/v1`.
    pub fn address_has_version(self) -> bool {
        self == Provider::Gemini
    }

    /// The tasks the provider offers.
    pub fn tasks(self) -> &'static [Task] {
        match self {
            Provider::OpenAi => &[
                Task::Chat,
                Task::Transcription,
                Task::Translation,
                Task::Live,
                Task::Speech,
            ],
            Provider::Anthropic => &[Task::Chat],
            Provider::Groq => &[
                Task::Chat,
                Task::Transcription,
                Task::Translation,
                Task::Speech,
            ],
            Provider::Deepgram => &[Task::Transcription, Task::Live, Task::Speech],
            Provider::Gemini => &[Task::Chat],
            Provider::OpenRouter => &[Task::Chat, Task::Speech],
        }
    }

    pub fn offers(self, task: Task) -> bool {
        self.tasks().contains(&task)
    }

    /// The headers that carry `key`, marked sensitive so nothing prints them.
    pub(crate) fn auth(self, key: &ApiKey) -> HeaderMap {
        let (name, value) = match self {
            Provider::OpenAi | Provider::Groq | Provider::Gemini | Provider::OpenRouter => {
                (AUTHORIZATION, format!("Bearer {}", key.expose()))
            }
            Provider::Deepgram => (AUTHORIZATION, format!("Token {}", key.expose())),
            Provider::Anthropic => (HeaderName::from_static("x-api-key"), key.expose().to_owned()),
        };
        let mut headers = HeaderMap::new();
        // A key is printable ASCII by construction (`ApiKey::new`), so this always parses.
        if let Ok(mut value) = HeaderValue::from_str(&value) {
            value.set_sensitive(true);
            headers.insert(name, value);
        }
        if self == Provider::Anthropic {
            headers.insert(
                HeaderName::from_static("anthropic-version"),
                HeaderValue::from_static(anthropic::VERSION),
            );
        }
        headers
    }

    /// A cheap call that answers only to a valid key: how a key is checked when it is added.
    /// OpenRouter lists its models to anyone, so its key is checked by its own key call.
    pub(crate) fn key_check_path(self) -> &'static str {
        match self {
            Provider::OpenAi | Provider::Groq | Provider::Anthropic | Provider::Gemini => crate::models::MODELS,
            Provider::Deepgram => "/v1/projects",
            Provider::OpenRouter => "/v1/key",
        }
    }
}

impl fmt::Display for Provider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Provider::OpenAi => "OpenAI",
            Provider::Anthropic => "Anthropic",
            Provider::Groq => "Groq",
            Provider::Deepgram => "Deepgram",
            Provider::Gemini => "Gemini",
            Provider::OpenRouter => "OpenRouter",
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_key_goes_in_its_providers_header() {
        let key = ApiKey::new("key-12345678").unwrap();
        let openai = Provider::OpenAi.auth(&key);
        assert_eq!(openai[AUTHORIZATION], "Bearer key-12345678");
        assert!(openai[AUTHORIZATION].is_sensitive());
        assert_eq!(Provider::Deepgram.auth(&key)[AUTHORIZATION], "Token key-12345678");
        let anthropic = Provider::Anthropic.auth(&key);
        assert_eq!(anthropic["x-api-key"], "key-12345678");
        assert_eq!(anthropic["anthropic-version"], anthropic::VERSION);
        assert!(anthropic.get(AUTHORIZATION).is_none());
        for bearer in [Provider::Gemini, Provider::OpenRouter] {
            assert_eq!(bearer.auth(&key)[AUTHORIZATION], "Bearer key-12345678");
        }
    }

    #[test]
    fn ids_round_trip() {
        for provider in Provider::ALL {
            assert_eq!(Provider::from_id(provider.id()), Some(provider));
            assert_eq!(serde_json::to_value(provider).unwrap(), provider.id());
        }
        assert_eq!(Provider::from_id("mistral"), None);
        assert_eq!(serde_json::to_value(Provider::OpenRouter).unwrap(), "openrouter");
        assert!(Provider::Gemini.offers(Task::Chat) && !Provider::Gemini.offers(Task::Speech));
        assert!(Provider::OpenRouter.offers(Task::Speech) && !Provider::OpenRouter.offers(Task::Transcription));
        assert!(Provider::Anthropic.offers(Task::Chat));
        assert!(!Provider::Anthropic.offers(Task::Speech));
        assert!(!Provider::Deepgram.offers(Task::Chat));
    }
}
