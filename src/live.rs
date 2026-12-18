use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

use crate::client::Client;
use crate::cloud::{deepgram, openai};
use crate::{Error, Provider, Result, Task};

/// How live transcription is set up.
#[derive(Debug, Clone)]
pub struct LiveConfig {
    /// The speech model; `None` uses the server's default.
    pub model: Option<String>,
    pub language: Option<String>,
    /// Translate into this language.
    pub target_language: Option<String>,
    pub prompt: Option<String>,
    /// The sample rate of the 16-bit mono PCM sent (16000, 24000, ...). OpenAI takes 24000.
    pub sample_rate: u32,
}

impl Default for LiveConfig {
    fn default() -> Self {
        LiveConfig {
            model: None,
            language: None,
            target_language: None,
            prompt: None,
            sample_rate: 16_000,
        }
    }
}

/// What the server says during live transcription.
#[derive(Debug, Clone, PartialEq)]
pub enum LiveEvent {
    /// Text so far: `committed` will not change, `tentative` may.
    Partial {
        item_id: String,
        committed: String,
        tentative: String,
        revision: u64,
    },
    /// The final text of everything sent since the last commit.
    Final { item_id: String, text: String },
    /// The server refused something; the session may still be open.
    Error { code: String, message: String },
    /// Any other event, as it came.
    Other(Value),
}

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// One live transcription: STT Server's or OpenAI's realtime socket, or Deepgram's.
pub struct LiveSession {
    socket: Socket,
    closed: bool,
    protocol: Protocol,
}

/// What the socket speaks.
enum Protocol {
    /// OpenAI's realtime events (STT Server's too); OpenAI's text deltas are joined here.
    Realtime(Deltas),
    Deepgram(deepgram::Live),
}

/// The text of one item so far, from OpenAI's deltas.
#[derive(Default)]
struct Deltas {
    item_id: String,
    text: String,
    revision: u64,
}

impl Protocol {
    fn event(&mut self, value: Value) -> LiveEvent {
        match self {
            Protocol::Deepgram(live) => live.event(value),
            Protocol::Realtime(deltas) => {
                if value["type"] != "conversation.item.input_audio_transcription.delta" {
                    return event_of(value);
                }
                let item_id = value["item_id"].as_str().unwrap_or_default();
                if deltas.item_id != item_id {
                    *deltas = Deltas {
                        item_id: item_id.to_owned(),
                        ..Deltas::default()
                    };
                }
                deltas.text.push_str(value["delta"].as_str().unwrap_or_default());
                deltas.revision += 1;
                LiveEvent::Partial {
                    item_id: deltas.item_id.clone(),
                    committed: deltas.text.clone(),
                    tentative: String::new(),
                    revision: deltas.revision,
                }
            }
        }
    }
}

impl std::fmt::Debug for LiveSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveSession").field("closed", &self.closed).finish_non_exhaustive()
    }
}

impl Client {
    /// Opens live transcription. Answers once the service has accepted the setup.
    pub async fn live(&self, config: &LiveConfig) -> Result<LiveSession> {
        let provider = self.offering(Task::Live)?;
        let deepgram = provider == Some(Provider::Deepgram);
        let mut url = self.url(if deepgram { deepgram::LISTEN } else { "/v1/realtime" })?;
        let scheme = if url.scheme() == "https" { "wss" } else { "ws" };
        url.set_scheme(scheme)
            .map_err(|_| Error::InvalidAddress(url.to_string()))?;
        if deepgram {
            deepgram::live_url(&mut url, config);
        } else {
            url.query_pairs_mut().append_pair("intent", "transcription");
        }
        if provider.is_none() {
            if let Some(model) = config.model.as_deref().filter(|m| *m != "default") {
                url.query_pairs_mut().append_pair("model", model);
            }
        }
        let mut request = url.as_str().into_client_request()?;
        request.headers_mut().extend(self.auth()?);
        let (socket, _) = tokio_tungstenite::connect_async(request).await?;
        let mut session = LiveSession {
            socket,
            closed: false,
            protocol: if deepgram {
                Protocol::Deepgram(deepgram::Live::default())
            } else {
                Protocol::Realtime(Deltas::default())
            },
        };
        let (created, update, updated) = match provider {
            Some(Provider::Deepgram) => return Ok(session),
            Some(_) => ("session.created", openai::realtime_update(config), "session.updated"),
            None => (
                "transcription_session.created",
                session_update(config),
                "transcription_session.updated",
            ),
        };
        session.expect(created).await?;
        session.send_json(&update).await?;
        session.expect(updated).await?;
        Ok(session)
    }
}

fn session_update(config: &LiveConfig) -> Value {
    let mut transcription = serde_json::Map::new();
    let mut put = |key: &str, value: &Option<String>| {
        if let Some(v) = value {
            transcription.insert(key.to_owned(), json!(v));
        }
    };
    put(
        "model",
        &config.model.clone().filter(|m| m != "default"),
    );
    put("language", &config.language);
    put("target_language", &config.target_language);
    put("prompt", &config.prompt);
    json!({
        "type": "transcription_session.update",
        "session": {
            "input_audio_format": "pcm16",
            "input_audio_sample_rate": config.sample_rate,
            "input_audio_transcription": transcription,
            "turn_detection": null,
        }
    })
}

impl LiveSession {
    async fn send_json(&mut self, value: &Value) -> Result<()> {
        self.socket
            .send(WsMessage::Text(value.to_string().into()))
            .await
            .map_err(Into::into)
    }

    /// Reads messages until one of type `kind`; an `error` event before it fails.
    async fn expect(&mut self, kind: &str) -> Result<Value> {
        loop {
            let value = self.read_json().await?.ok_or_else(|| {
                Error::Connection(format!("the live socket closed before {kind}"))
            })?;
            match value["type"].as_str() {
                Some(t) if t == kind => return Ok(value),
                Some("error") => return Err(error_of(&value)),
                _ => continue,
            }
        }
    }

    async fn read_json(&mut self) -> Result<Option<Value>> {
        loop {
            match self.socket.next().await {
                None => return Ok(None),
                Some(Err(e)) => return Err(e.into()),
                Some(Ok(WsMessage::Text(text))) => {
                    return serde_json::from_str(text.as_str()).map(Some).map_err(Into::into)
                }
                Some(Ok(WsMessage::Close(_))) => return Ok(None),
                Some(Ok(_)) => continue,
            }
        }
    }

    /// Sends 16-bit little-endian mono PCM at the configured sample rate.
    pub async fn send_audio(&mut self, pcm: &[u8]) -> Result<()> {
        match &mut self.protocol {
            Protocol::Deepgram(live) => {
                live.unsent = true;
                self.socket
                    .send(WsMessage::Binary(pcm.to_vec().into()))
                    .await
                    .map_err(Into::into)
            }
            Protocol::Realtime(_) => {
                let audio = base64::engine::general_purpose::STANDARD.encode(pcm);
                self.send_json(&json!({ "type": "input_audio_buffer.append", "audio": audio }))
                    .await
            }
        }
    }

    /// Ends the current utterance: the service answers with [`LiveEvent::Final`].
    pub async fn commit(&mut self) -> Result<()> {
        let message = match &mut self.protocol {
            Protocol::Deepgram(live) => {
                live.unsent = false;
                json!({ "type": "Finalize" })
            }
            Protocol::Realtime(_) => json!({ "type": "input_audio_buffer.commit" }),
        };
        self.send_json(&message).await
    }

    /// Drops the audio sent since the last commit. Deepgram cannot.
    pub async fn clear(&mut self) -> Result<()> {
        if let Protocol::Deepgram(_) = self.protocol {
            return Err(Error::Unsupported {
                provider: Provider::Deepgram,
                task: "clearing live audio".into(),
            });
        }
        self.send_json(&json!({ "type": "input_audio_buffer.clear" }))
            .await
    }

    /// The next event; `None` once the socket is closed.
    pub async fn next_event(&mut self) -> Option<Result<LiveEvent>> {
        if self.closed {
            return None;
        }
        match self.read_json().await {
            Ok(Some(value)) => Some(Ok(self.protocol.event(value))),
            Ok(None) => {
                self.closed = true;
                None
            }
            Err(e) => {
                self.closed = true;
                Some(Err(e))
            }
        }
    }

    /// Commits and waits for the final text. Nothing said gives empty text.
    pub async fn finish(&mut self) -> Result<String> {
        if matches!(&self.protocol, Protocol::Deepgram(live) if !live.unsent) {
            return Ok(String::new());
        }
        self.commit().await?;
        while let Some(event) = self.next_event().await {
            match event? {
                LiveEvent::Final { text, .. } => return Ok(text),
                LiveEvent::Error { code, .. } if code == "input_audio_buffer_commit_empty" => {
                    return Ok(String::new())
                }
                LiveEvent::Error { code, message } => {
                    return Err(Error::Api {
                        status: 0,
                        code,
                        message,
                        details: None,
                    })
                }
                _ => continue,
            }
        }
        Err(Error::Connection(
            "the live socket closed before the final text".into(),
        ))
    }

    /// Closes the socket (Deepgram is told first, so it ends the stream cleanly).
    pub async fn close(mut self) -> Result<()> {
        self.closed = true;
        if let Protocol::Deepgram(_) = self.protocol {
            // The socket may already be gone; closing it below says so.
            let _ = self.send_json(&json!({ "type": "CloseStream" })).await;
        }
        self.socket.close(None).await.or_else(|e| match e {
            tokio_tungstenite::tungstenite::Error::ConnectionClosed
            | tokio_tungstenite::tungstenite::Error::AlreadyClosed => Ok(()),
            other => Err(other.into()),
        })
    }
}

fn error_of(value: &Value) -> Error {
    let code = value["error"]["code"]
        .as_str()
        .unwrap_or("server_error")
        .to_owned();
    let message = value["error"]["message"]
        .as_str()
        .unwrap_or(&code)
        .to_owned();
    Error::Api {
        status: 0,
        code,
        message,
        details: None,
    }
}

fn event_of(value: Value) -> LiveEvent {
    let text = |key: &str| value[key].as_str().unwrap_or("").to_owned();
    match value["type"].as_str() {
        Some("conversation.item.input_audio_transcription.partial") => LiveEvent::Partial {
            item_id: text("item_id"),
            committed: text("committed"),
            tentative: text("tentative"),
            revision: value["revision"].as_u64().unwrap_or(0),
        },
        Some("conversation.item.input_audio_transcription.completed") => LiveEvent::Final {
            item_id: text("item_id"),
            text: text("transcript"),
        },
        Some("error") => {
            let code = value["error"]["code"]
                .as_str()
                .unwrap_or("server_error")
                .to_owned();
            let message = value["error"]["message"]
                .as_str()
                .unwrap_or(&code)
                .to_owned();
            LiveEvent::Error { code, message }
        }
        _ => LiveEvent::Other(value),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_setup_names_only_what_is_set() {
        let update = session_update(&LiveConfig {
            model: Some("default".into()),
            language: Some("pl".into()),
            ..Default::default()
        });
        let t = &update["session"]["input_audio_transcription"];
        assert!(t.get("model").is_none());
        assert_eq!(t["language"], "pl");
        assert_eq!(update["session"]["input_audio_sample_rate"], 16000);
    }

    #[test]
    fn reads_server_events() {
        let partial = event_of(json!({
            "type": "conversation.item.input_audio_transcription.partial",
            "item_id": "i1", "committed": "Hel", "tentative": "lo", "revision": 2
        }));
        assert_eq!(
            partial,
            LiveEvent::Partial {
                item_id: "i1".into(),
                committed: "Hel".into(),
                tentative: "lo".into(),
                revision: 2
            }
        );
        let done = event_of(json!({
            "type": "conversation.item.input_audio_transcription.completed",
            "item_id": "i1", "transcript": "Hello"
        }));
        assert_eq!(done, LiveEvent::Final { item_id: "i1".into(), text: "Hello".into() });
    }
}
