use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Map, Value};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

use crate::client::{Client, Wire};
use crate::cloud::{deepgram, openai};
use crate::{Error, Provider, Result, Task};

/// How live transcription is set up.
#[derive(Debug, Clone)]
pub struct LiveConfig {
    /// The speech model; `None` uses the server's default. OpenAI needs one.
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

/// What the socket speaks: each service's frames and events.
enum Protocol {
    /// OpenAI's realtime events, with STT Server's text-so-far events.
    SttServer,
    /// OpenAI's realtime events; its text deltas are joined into text so far.
    OpenAi(openai::Deltas),
    Deepgram(deepgram::Live),
}

impl Protocol {
    fn event(&mut self, value: Value) -> LiveEvent {
        match self {
            Protocol::SttServer => event_of(value),
            Protocol::OpenAi(deltas) => deltas.event(&value).unwrap_or_else(|| event_of(value)),
            Protocol::Deepgram(live) => live.event(value),
        }
    }

    /// The frame that carries `pcm`: raw for Deepgram, base64 in an event for the others.
    fn audio(&mut self, pcm: &[u8]) -> WsMessage {
        if let Protocol::Deepgram(live) = self {
            live.sent(pcm.len());
            return WsMessage::Binary(pcm.to_vec().into());
        }
        let audio = base64::engine::general_purpose::STANDARD.encode(pcm);
        text(&json!({ "type": "input_audio_buffer.append", "audio": audio }))
    }

    /// What a commit sends; Deepgram sends nothing when it holds no audio to finalize.
    fn commit(&mut self) -> Option<Value> {
        match self {
            Protocol::Deepgram(live) => live.commit(),
            _ => Some(json!({ "type": "input_audio_buffer.commit" })),
        }
    }

    /// An event the session made itself, before any from the socket.
    fn ready(&mut self) -> Option<LiveEvent> {
        match self {
            Protocol::Deepgram(live) => live.ready(),
            _ => None,
        }
    }
}

fn text(value: &Value) -> WsMessage {
    WsMessage::Text(value.to_string().into())
}

impl std::fmt::Debug for LiveSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveSession").field("closed", &self.closed).finish_non_exhaustive()
    }
}

impl Client {
    /// Opens live transcription. Answers once the service has accepted the setup.
    pub async fn live(&self, config: &LiveConfig) -> Result<LiveSession> {
        let wire = self.offering(Task::Live)?;
        let mut url = self.url(if wire == Wire::Deepgram { deepgram::LISTEN } else { "/v1/realtime" })?;
        let scheme = if url.scheme() == "https" { "wss" } else { "ws" };
        url.set_scheme(scheme)
            .map_err(|_| Error::InvalidAddress(url.to_string()))?;
        let (protocol, setup) = match wire {
            Wire::Deepgram => {
                deepgram::live_url(&mut url, config);
                (Protocol::Deepgram(deepgram::Live::new(config.sample_rate)), None)
            }
            Wire::OpenAi => {
                if chosen_model(config).is_none() {
                    return Err(Error::InvalidRequest("OpenAI live transcription needs a model".into()));
                }
                if config.sample_rate != openai::REALTIME_RATE {
                    return Err(Error::InvalidRequest(format!(
                        "OpenAI takes live audio at {} Hz",
                        openai::REALTIME_RATE
                    )));
                }
                url.query_pairs_mut().append_pair("intent", "transcription");
                let setup = ("session.created", openai::realtime_update(config), "session.updated");
                (Protocol::OpenAi(openai::Deltas::default()), Some(setup))
            }
            Wire::SttServer => {
                url.query_pairs_mut().append_pair("intent", "transcription");
                if let Some(model) = chosen_model(config) {
                    url.query_pairs_mut().append_pair("model", model);
                }
                let setup = (
                    "transcription_session.created",
                    session_update(config),
                    "transcription_session.updated",
                );
                (Protocol::SttServer, Some(setup))
            }
            Wire::Anthropic => return Err(Error::unsupported(Provider::Anthropic, Task::Live)),
        };
        let mut request = url.as_str().into_client_request()?;
        request.headers_mut().extend(self.auth()?);
        let (socket, _) = tokio_tungstenite::connect_async(request)
            .await
            .map_err(|e| Error::from_socket(e, self.key().ok().flatten().as_ref()))?;
        let mut session = LiveSession {
            socket,
            closed: false,
            protocol,
        };
        if let Some((created, update, updated)) = setup {
            session.expect(created).await?;
            session.send_json(&update).await?;
            session.expect(updated).await?;
        }
        Ok(session)
    }
}

/// The model asked for; `default` (or none) leaves it to the service.
pub(crate) fn chosen_model(config: &LiveConfig) -> Option<&str> {
    config.model.as_deref().filter(|m| *m != "default")
}

/// The fields that are set, as a JSON object.
pub(crate) fn set_fields(fields: &[(&str, Option<&str>)]) -> Map<String, Value> {
    fields
        .iter()
        .filter_map(|(key, value)| value.map(|v| ((*key).to_owned(), json!(v))))
        .collect()
}

fn session_update(config: &LiveConfig) -> Value {
    let transcription = set_fields(&[
        ("model", chosen_model(config)),
        ("language", config.language.as_deref()),
        ("target_language", config.target_language.as_deref()),
        ("prompt", config.prompt.as_deref()),
    ]);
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
        self.socket.send(text(value)).await.map_err(Into::into)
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
        let frame = self.protocol.audio(pcm);
        self.socket.send(frame).await.map_err(Into::into)
    }

    /// Ends the current utterance: the service answers with [`LiveEvent::Final`].
    pub async fn commit(&mut self) -> Result<()> {
        match self.protocol.commit() {
            Some(message) => self.send_json(&message).await,
            None => Ok(()),
        }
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
        if let Some(event) = self.protocol.ready() {
            return Some(Ok(event));
        }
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

/// An `error` event's code and message.
fn code_and_message(value: &Value) -> (String, String) {
    let code = value["error"]["code"]
        .as_str()
        .unwrap_or("server_error")
        .to_owned();
    let message = value["error"]["message"]
        .as_str()
        .unwrap_or(&code)
        .to_owned();
    (code, message)
}

fn error_of(value: &Value) -> Error {
    let (code, message) = code_and_message(value);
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
            let (code, message) = code_and_message(&value);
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
