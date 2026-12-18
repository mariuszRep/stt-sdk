use std::pin::Pin;

use bytes_stream::ByteStream;
use futures_util::StreamExt;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::client::Client;
use crate::cloud::{anthropic, openai};
use crate::{Error, KeepAlive, Provider, Result, Task};

/// The OpenAI-shaped chat path: STT Server, OpenAI and Groq.
const CHAT: &str = "/v1/chat/completions";

mod bytes_stream {
    use futures_util::Stream;
    pub type ByteStream =
        Box<dyn Stream<Item = Result<bytes::Bytes, reqwest::Error>> + Send + Unpin>;
}

/// One chat message. `content` is text or an array of parts, as OpenAI sends it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub role: String,
    #[serde(default)]
    pub content: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<ToolCall>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
}

impl Message {
    fn text(role: &str, content: impl Into<String>) -> Self {
        Message {
            role: role.to_owned(),
            content: Value::String(content.into()),
            name: None,
            tool_calls: None,
            tool_call_id: None,
        }
    }

    pub fn system(content: impl Into<String>) -> Self {
        Self::text("system", content)
    }

    pub fn user(content: impl Into<String>) -> Self {
        Self::text("user", content)
    }

    pub fn assistant(content: impl Into<String>) -> Self {
        Self::text("assistant", content)
    }

    /// The answer to a tool call.
    pub fn tool(tool_call_id: impl Into<String>, content: impl Into<String>) -> Self {
        Message {
            tool_call_id: Some(tool_call_id.into()),
            ..Self::text("tool", content)
        }
    }

    /// The content as text: the string, or the text parts joined.
    pub fn content_text(&self) -> String {
        match &self.content {
            Value::String(s) => s.clone(),
            Value::Array(parts) => parts
                .iter()
                .filter_map(|p| p.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join(""),
            _ => String::new(),
        }
    }
}

/// A tool call the model asked for.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    #[serde(default)]
    pub id: String,
    #[serde(default, rename = "type")]
    pub kind: Option<String>,
    pub function: ToolCallFunction,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCallFunction {
    #[serde(default)]
    pub name: String,
    /// The arguments as JSON text.
    #[serde(default)]
    pub arguments: String,
}

/// `POST /v1/chat/completions`, in the OpenAI shape plus `keep_alive`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatRequest {
    pub model: String,
    pub messages: Vec<Message>,
    /// Set by [`Client::chat_stream`]; leave as it is.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stream: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_choice: Option<Value>,
    /// `{"type":"json_schema","json_schema":{...}}` or `{"type":"json_object"}`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_format: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_alive: Option<KeepAlive>,
    /// Any other OpenAI field (`top_p`, `stop`, `seed`, ...), sent as it is.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl ChatRequest {
    pub fn new(model: impl Into<String>, messages: Vec<Message>) -> Self {
        ChatRequest {
            model: model.into(),
            messages,
            stream: false,
            temperature: None,
            max_tokens: None,
            tools: None,
            tool_choice: None,
            response_format: None,
            keep_alive: None,
            extra: Map::new(),
        }
    }

    pub fn keep_alive(mut self, keep_alive: impl Into<KeepAlive>) -> Self {
        self.keep_alive = Some(keep_alive.into());
        self
    }

    pub fn temperature(mut self, temperature: f64) -> Self {
        self.temperature = Some(temperature);
        self
    }

    pub fn max_tokens(mut self, max_tokens: u32) -> Self {
        self.max_tokens = Some(max_tokens);
        self
    }

    /// The tools the model may call, as OpenAI's `tools` array.
    pub fn tools(mut self, tools: Value) -> Self {
        self.tools = Some(tools);
        self
    }

    /// Asks for an answer that matches the JSON schema `schema`, named `name`.
    pub fn json_schema(mut self, name: &str, schema: Value) -> Self {
        self.response_format = Some(serde_json::json!({
            "type": "json_schema",
            "json_schema": { "name": name, "schema": schema, "strict": true }
        }));
        self
    }

    /// Sets any other field.
    pub fn field(mut self, key: &str, value: Value) -> Self {
        self.extra.insert(key.to_owned(), value);
        self
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    #[serde(default)]
    pub prompt_tokens: u64,
    #[serde(default)]
    pub completion_tokens: u64,
    #[serde(default)]
    pub total_tokens: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatChoice {
    #[serde(default)]
    pub index: u32,
    pub message: Message,
    #[serde(default)]
    pub finish_reason: Option<String>,
}

/// A whole chat answer.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatCompletion {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub model: String,
    pub choices: Vec<ChatChoice>,
    #[serde(default)]
    pub usage: Option<Usage>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl ChatCompletion {
    /// The first choice's text.
    pub fn text(&self) -> String {
        self.choices
            .first()
            .map(|c| c.message.content_text())
            .unwrap_or_default()
    }

    /// The first choice's tool calls.
    pub fn tool_calls(&self) -> &[ToolCall] {
        self.choices
            .first()
            .and_then(|c| c.message.tool_calls.as_deref())
            .unwrap_or(&[])
    }
}

/// What one streamed piece adds.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Delta {
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default)]
    pub tool_calls: Option<Vec<Value>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatChunkChoice {
    #[serde(default)]
    pub index: u32,
    #[serde(default)]
    pub delta: Delta,
    #[serde(default)]
    pub finish_reason: Option<String>,
}

/// One streamed piece of a chat answer.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatChunk {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub choices: Vec<ChatChunkChoice>,
    #[serde(default)]
    pub usage: Option<Usage>,
}

impl ChatChunk {
    /// The text this piece adds.
    pub fn text(&self) -> &str {
        self.choices
            .first()
            .and_then(|c| c.delta.content.as_deref())
            .unwrap_or("")
    }
}

/// A streamed chat answer: call [`ChatStream::next`] until it gives `None`.
pub struct ChatStream {
    bytes: Pin<ByteStream>,
    buffer: Vec<u8>,
    done: bool,
    format: Format,
}

/// How the service streams: OpenAI's chunks as they are, or Anthropic's events read into them.
enum Format {
    OpenAi,
    Anthropic(anthropic::Stream),
}

/// What one event of the stream gives.
pub(crate) enum Piece {
    Chunk(Result<ChatChunk>),
    Skip,
    Done,
}

impl Format {
    fn piece(&mut self, data: Result<Value>) -> Piece {
        match (self, data) {
            (_, Err(err)) => Piece::Chunk(Err(err)),
            (Format::OpenAi, Ok(value)) => Piece::Chunk(serde_json::from_value(value).map_err(Into::into)),
            (Format::Anthropic(stream), Ok(value)) => stream.piece(value),
        }
    }
}

impl ChatStream {
    /// The next piece; `None` once the server sent `[DONE]` or closed the stream.
    pub async fn next(&mut self) -> Option<Result<ChatChunk>> {
        loop {
            if self.done {
                return None;
            }
            if let Some(event) = take_event(&mut self.buffer) {
                let piece = match parse_event(&event) {
                    Event::Skip => Piece::Skip,
                    Event::Done => Piece::Done,
                    Event::Data(data) => self.format.piece(data),
                };
                match piece {
                    Piece::Skip => continue,
                    Piece::Done => {
                        self.done = true;
                        return None;
                    }
                    Piece::Chunk(chunk) => return Some(chunk),
                }
            }
            match self.bytes.next().await {
                Some(Ok(bytes)) => self.buffer.extend_from_slice(&bytes),
                Some(Err(err)) => {
                    self.done = true;
                    return Some(Err(err.into()));
                }
                None => {
                    self.done = true;
                    // A last event without its blank line.
                    let rest = std::mem::take(&mut self.buffer);
                    return match parse_event(&rest) {
                        Event::Data(data) => match self.format.piece(data) {
                            Piece::Chunk(chunk) => Some(chunk),
                            Piece::Skip | Piece::Done => None,
                        },
                        _ => None,
                    };
                }
            }
        }
    }

    /// Reads the whole stream and joins the text.
    pub async fn collect_text(mut self) -> Result<String> {
        let mut text = String::new();
        while let Some(chunk) = self.next().await {
            text.push_str(chunk?.text());
        }
        Ok(text)
    }
}

impl std::fmt::Debug for ChatStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChatStream").field("done", &self.done).finish_non_exhaustive()
    }
}

enum Event {
    Skip,
    Done,
    /// An event's JSON; an `error` the service sent mid-stream is the error.
    Data(Result<Value>),
}

/// Takes one server-sent event (up to a blank line) off the front of `buffer`.
fn take_event(buffer: &mut Vec<u8>) -> Option<Vec<u8>> {
    let mut i = 0;
    while i + 1 < buffer.len() {
        if buffer[i] == b'\n' && buffer[i + 1] == b'\n' {
            let event = buffer[..i].to_vec();
            buffer.drain(..i + 2);
            return Some(event);
        }
        if i + 3 < buffer.len() && &buffer[i..i + 4] == b"\r\n\r\n" {
            let event = buffer[..i].to_vec();
            buffer.drain(..i + 4);
            return Some(event);
        }
        i += 1;
    }
    None
}

fn parse_event(event: &[u8]) -> Event {
    let text = String::from_utf8_lossy(event);
    let data: Vec<&str> = text
        .lines()
        .filter_map(|line| line.strip_prefix("data:"))
        .map(str::trim_start)
        .collect();
    if data.is_empty() {
        return Event::Skip;
    }
    let data = data.join("\n");
    if data.trim() == "[DONE]" {
        return Event::Done;
    }
    let value: Value = match serde_json::from_str(&data) {
        Ok(v) => v,
        Err(e) => return Event::Data(Err(e.into())),
    };
    if let Some(error) = value.get("error") {
        let body = serde_json::json!({ "error": error }).to_string();
        return Event::Data(Err(Error::from_body(500, &body)));
    }
    Event::Data(Ok(value))
}

impl Client {
    /// A whole chat answer.
    pub async fn chat(&self, request: &ChatRequest) -> Result<ChatCompletion> {
        let (path, body, format) = self.chat_call(request, false)?;
        let builder = self.call(Method::POST, path)?.json(&body);
        match format {
            Format::OpenAi => self.json(builder).await,
            Format::Anthropic(_) => anthropic::completion(self.json(builder).await?),
        }
    }

    /// A chat answer streamed piece by piece.
    pub async fn chat_stream(&self, request: &ChatRequest) -> Result<ChatStream> {
        let (path, body, format) = self.chat_call(request, true)?;
        let response = self
            .send(
                self.call(Method::POST, path)?
                    .header("accept", "text/event-stream")
                    .json(&body),
            )
            .await?;
        Ok(ChatStream {
            bytes: Box::pin(Box::new(response.bytes_stream()) as ByteStream),
            buffer: Vec::new(),
            done: false,
            format,
        })
    }

    /// Where a chat call goes, what it sends and how its answer reads, for this service.
    fn chat_call(&self, request: &ChatRequest, stream: bool) -> Result<(&'static str, Value, Format)> {
        Ok(match self.offering(Task::Chat)? {
            None => {
                let mut request = request.clone();
                request.stream = stream;
                (CHAT, serde_json::to_value(request)?, Format::OpenAi)
            }
            Some(Provider::Anthropic) => (
                anthropic::MESSAGES,
                anthropic::body(request, stream)?,
                Format::Anthropic(anthropic::Stream::default()),
            ),
            Some(_) => (CHAT, openai::chat_body(request, stream)?, Format::OpenAi),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_server_sent_events() {
        let mut buffer = b"data: {\"choices\":[{\"delta\":{\"content\":\"Hi\"}}]}\n\ndata: [DONE]\n\n".to_vec();
        let first = take_event(&mut buffer).unwrap();
        match parse_event(&first) {
            Event::Data(data) => match Format::OpenAi.piece(data) {
                Piece::Chunk(Ok(chunk)) => assert_eq!(chunk.text(), "Hi"),
                _ => panic!("expected a chunk"),
            },
            _ => panic!("expected data"),
        }
        let second = take_event(&mut buffer).unwrap();
        assert!(matches!(parse_event(&second), Event::Done));
        assert!(take_event(&mut buffer).is_none());
        assert!(matches!(parse_event(b": comment"), Event::Skip));
    }

    #[test]
    fn a_streamed_error_becomes_an_error() {
        match parse_event(br#"data: {"error":{"code":"engine_busy","message":"busy"}}"#) {
            Event::Data(Err(err)) => assert!(err.is_busy()),
            _ => panic!("expected an error"),
        }
    }

    #[test]
    fn the_request_carries_keep_alive_and_extra_fields() {
        let request = ChatRequest::new("m", vec![Message::user("hi")])
            .keep_alive("30m")
            .json_schema("answer", serde_json::json!({"type":"object"}))
            .field("seed", serde_json::json!(7));
        let body = serde_json::to_value(&request).unwrap();
        assert_eq!(body["keep_alive"], "30m");
        assert_eq!(body["seed"], 7);
        assert_eq!(body["response_format"]["type"], "json_schema");
        assert!(body.get("stream").is_none());
        assert!(body.get("tools").is_none());
    }
}
