use std::pin::Pin;

use bytes_stream::ByteStream;
use futures_util::StreamExt;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::client::{Client, Wire};
use crate::cloud::{anthropic, openai};
use crate::{Error, KeepAlive, Provider, Result, Task};

/// The OpenAI-shaped chat path: STT Server and every service that speaks OpenAI's shape.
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

/// The tokens a call read and wrote, in OpenAI's shape.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    #[serde(default)]
    pub prompt_tokens: u64,
    #[serde(default)]
    pub completion_tokens: u64,
    #[serde(default)]
    pub total_tokens: u64,
    /// The prompt's tokens read from and written to the provider's cache, when it says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_tokens_details: Option<PromptTokensDetails>,
    /// The answer's reasoning tokens, when the provider says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completion_tokens_details: Option<CompletionTokensDetails>,
}

impl Usage {
    /// The prompt's tokens read from the provider's cache; `None` when it does not say.
    pub fn cached_tokens(&self) -> Option<u64> {
        self.prompt_tokens_details.as_ref()?.cached_tokens
    }

    /// The tokens the model spent thinking before it answered; `None` when it does not say.
    pub fn reasoning_tokens(&self) -> Option<u64> {
        self.completion_tokens_details.as_ref()?.reasoning_tokens
    }
}

/// What the prompt's tokens were (OpenAI's `prompt_tokens_details`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PromptTokensDetails {
    /// Read from the provider's cache (Anthropic's `cache_read_input_tokens`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_tokens: Option<u64>,
    /// Written to the provider's cache (OpenRouter's name; Anthropic's
    /// `cache_creation_input_tokens`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write_tokens: Option<u64>,
    /// Any other count (`audio_tokens`, ...), as it came.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// What the answer's tokens were (OpenAI's `completion_tokens_details`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CompletionTokensDetails {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_tokens: Option<u64>,
    /// Any other count (`audio_tokens`, ...), as it came.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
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

/// A streamed chat answer: call [`ChatStream::next`] until it gives `None`, then
/// [`ChatStream::finished`] says whether the answer ended or the connection closed under it.
pub struct ChatStream {
    bytes: Pin<ByteStream>,
    buffer: Vec<u8>,
    done: bool,
    finished: bool,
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
    /// One server-sent event: its `data:` lines as a chunk, `[DONE]`, or nothing (a comment).
    /// An `error` the service sends mid-stream is the error.
    fn parse(&mut self, event: &[u8]) -> Piece {
        let text = String::from_utf8_lossy(event);
        let data: Vec<&str> = text
            .lines()
            .filter_map(|line| line.strip_prefix("data:"))
            .map(str::trim_start)
            .collect();
        if data.is_empty() {
            return Piece::Skip;
        }
        let data = data.join("\n");
        if data.trim() == "[DONE]" {
            return Piece::Done;
        }
        let value: Value = match serde_json::from_str(&data) {
            Ok(v) => v,
            Err(e) => return Piece::Chunk(Err(e.into())),
        };
        if let Some(error) = value.get("error").filter(|error| !error.is_null()) {
            // The stream's own status was a success: the error's numeric `code` (OpenRouter's
            // 401, 402, 429, 502 ...) is the status; a code in words leaves it 500.
            let status = error["code"]
                .as_u64()
                .or_else(|| error["code"].as_str().and_then(|code| code.parse().ok()))
                .and_then(|code| u16::try_from(code).ok())
                .filter(|code| (400..=599).contains(code))
                .unwrap_or(500);
            let body = serde_json::json!({ "error": error }).to_string();
            return Piece::Chunk(Err(Error::from_body(status, &body)));
        }
        match self {
            Format::OpenAi => Piece::Chunk(serde_json::from_value(value).map_err(Into::into)),
            Format::Anthropic(stream) => stream.piece(value),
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
                match self.format.parse(&event) {
                    Piece::Skip => continue,
                    Piece::Done => {
                        self.done = true;
                        self.finished = true;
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
                    return match self.format.parse(&rest) {
                        Piece::Chunk(chunk) => Some(chunk),
                        Piece::Done => {
                            self.finished = true;
                            None
                        }
                        Piece::Skip => None,
                    };
                }
            }
        }
    }

    /// True once the service sent its end marker (`[DONE]`, Anthropic's `message_stop`). After
    /// [`ChatStream::next`] gives `None`, false means the connection closed before the answer
    /// ended: what came so far may be cut off.
    pub fn finished(&self) -> bool {
        self.finished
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
        f.debug_struct("ChatStream")
            .field("done", &self.done)
            .field("finished", &self.finished)
            .finish_non_exhaustive()
    }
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
            finished: false,
            format,
        })
    }

    /// Where a chat call goes, what it sends and how its answer reads, for this service.
    fn chat_call(&self, request: &ChatRequest, stream: bool) -> Result<(&'static str, Value, Format)> {
        Ok(match self.offering(Task::Chat)? {
            Wire::SttServer => {
                let mut body = serde_json::to_value(request)?;
                openai::set_stream(&mut body, stream);
                (CHAT, body, Format::OpenAi)
            }
            Wire::OpenAi => (CHAT, openai::chat_body(request, stream, self.provider())?, Format::OpenAi),
            Wire::Anthropic => (
                anthropic::MESSAGES,
                anthropic::body(request, stream)?,
                Format::Anthropic(anthropic::Stream::default()),
            ),
            Wire::Deepgram => return Err(Error::unsupported(Provider::Deepgram, Task::Chat)),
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
        match Format::OpenAi.parse(&first) {
            Piece::Chunk(Ok(chunk)) => assert_eq!(chunk.text(), "Hi"),
            _ => panic!("expected a chunk"),
        }
        let second = take_event(&mut buffer).unwrap();
        assert!(matches!(Format::OpenAi.parse(&second), Piece::Done));
        assert!(take_event(&mut buffer).is_none());
        assert!(matches!(Format::OpenAi.parse(b": comment"), Piece::Skip));
    }

    /// A stream whose service sends `body`, then closes the connection.
    fn stream_of(body: String) -> ChatStream {
        let bytes = futures_util::stream::iter([Ok::<_, reqwest::Error>(bytes::Bytes::from(body))]);
        ChatStream {
            bytes: Box::pin(Box::new(bytes) as ByteStream),
            buffer: Vec::new(),
            done: false,
            finished: false,
            format: Format::OpenAi,
        }
    }

    #[tokio::test]
    async fn the_end_marker_tells_a_finished_answer_from_a_closed_connection() {
        let piece = "data: {\"choices\":[{\"delta\":{\"content\":\"Hi\"}}]}\n\n";
        let mut ended = stream_of(format!("{piece}data: [DONE]"));
        assert_eq!(ended.next().await.unwrap().unwrap().text(), "Hi");
        assert!(ended.next().await.is_none());
        assert!(ended.finished(), "a last [DONE] without its blank line still ends the answer");

        let mut cut = stream_of(piece.to_owned());
        assert_eq!(cut.next().await.unwrap().unwrap().text(), "Hi");
        assert!(cut.next().await.is_none());
        assert!(!cut.finished(), "the connection closed before the end marker");
    }

    #[test]
    fn usage_keeps_cached_and_reasoning_tokens() {
        let usage: Usage = serde_json::from_value(serde_json::json!({
            "prompt_tokens": 100, "completion_tokens": 30, "total_tokens": 130,
            "prompt_tokens_details": {"cached_tokens": 80, "cache_write_tokens": 20, "audio_tokens": 0},
            "completion_tokens_details": {"reasoning_tokens": 12}
        }))
        .unwrap();
        assert_eq!((usage.cached_tokens(), usage.reasoning_tokens()), (Some(80), Some(12)));
        let details = usage.prompt_tokens_details.as_ref().unwrap();
        assert_eq!(details.cache_write_tokens, Some(20));
        assert_eq!(details.extra["audio_tokens"], 0);
        let back = serde_json::to_value(&usage).unwrap();
        assert_eq!(back["completion_tokens_details"]["reasoning_tokens"], 12);

        let plain: Usage = serde_json::from_value(serde_json::json!({
            "prompt_tokens": 3, "completion_tokens": 2, "total_tokens": 5, "prompt_tokens_details": null
        }))
        .unwrap();
        assert_eq!((plain.cached_tokens(), plain.reasoning_tokens()), (None, None));
        assert!(serde_json::to_value(&plain).unwrap().get("prompt_tokens_details").is_none());
    }

    #[test]
    fn a_streamed_error_becomes_an_error() {
        match Format::OpenAi.parse(br#"data: {"error":{"code":"engine_busy","message":"busy"}}"#) {
            Piece::Chunk(Err(err)) => assert!(err.is_busy()),
            _ => panic!("expected an error"),
        }
        match Format::OpenAi.parse(br#"data: {"id":"c1","error":{"code":502,"message":"Provider disconnected"},"choices":[]}"#) {
            Piece::Chunk(Err(err)) => assert_eq!((err.status(), err.code()), (Some(502), Some("http_502"))),
            _ => panic!("expected an error"),
        }
        match Format::OpenAi.parse(br#"data: {"error":{"code":"server_error","message":"down"}}"#) {
            Piece::Chunk(Err(err)) => assert_eq!((err.status(), err.code()), (Some(500), Some("server_error"))),
            _ => panic!("expected an error"),
        }
        let piece = br#"data: {"error":null,"choices":[{"delta":{"content":"Hi"}}]}"#;
        assert!(matches!(Format::OpenAi.parse(piece), Piece::Chunk(Ok(_))), "a null error is no error");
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
