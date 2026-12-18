//! Anthropic's Messages API (`POST /v1/messages`) read into and out of the OpenAI chat shape:
//! the system messages become the `system` blocks, a tool's answer a `tool_result` block of a
//! user turn, OpenAI's tools and tool choice Anthropic's, a JSON schema `output_config.format`.
//! The answer's text blocks are the message (thinking blocks are not), its `tool_use` blocks
//! the tool calls. A streamed answer's events are read into OpenAI's chunks as they arrive.

use serde_json::{json, Map, Value};

use crate::chat::Piece;
use crate::{
    ChatChoice, ChatChunk, ChatChunkChoice, ChatCompletion, ChatRequest, Delta, Error, Message,
    Model, ModelKind, PromptTokensDetails, Provider, Result, ToolCall, ToolCallFunction, Usage,
};

/// The API version every call names.
pub(crate) const VERSION: &str = "2023-06-01";

pub(crate) const MESSAGES: &str = "/v1/messages";

/// Anthropic needs `max_tokens`; this one leaves room for thinking before the answer.
const MAX_TOKENS: u32 = 16_000;

/// The query of a model list call: one page holds every model, so `has_more` is never followed.
pub(crate) const MODELS_QUERY: [(&str, &str); 1] = [("limit", "1000")];

/// The models Anthropic lists (`GET /v1/models`, its `data`): every one chats; its display name
/// is the name.
pub(crate) fn models(rows: &[Value]) -> Vec<Model> {
    rows.iter()
        .filter_map(|row| {
            let mut model = Model::cloud(Provider::Anthropic, row["id"].as_str()?, ModelKind::Language);
            model.name = row["display_name"].as_str().map(str::to_owned);
            Some(model)
        })
        .collect()
}

/// The request in Anthropic's shape.
pub(crate) fn body(request: &ChatRequest, stream: bool) -> Result<Value> {
    let mut system = Vec::new();
    let mut messages: Vec<Value> = Vec::new();
    for message in &request.messages {
        let (role, content) = match message.role.as_str() {
            "system" | "developer" => {
                system.extend(blocks(&message.content));
                continue;
            }
            "tool" => (
                "user",
                vec![json!({
                    "type": "tool_result",
                    "tool_use_id": message.tool_call_id.clone().unwrap_or_default(),
                    "content": message.content_text(),
                })],
            ),
            "assistant" => ("assistant", assistant_blocks(message)?),
            _ => ("user", blocks(&message.content)),
        };
        push(&mut messages, role, content);
    }
    let mut body = Map::new();
    body.insert("model".into(), json!(request.model));
    body.insert(
        "max_tokens".into(),
        json!(request.max_tokens.unwrap_or(MAX_TOKENS)),
    );
    body.insert("messages".into(), Value::Array(messages));
    if !system.is_empty() {
        body.insert("system".into(), Value::Array(system));
    }
    if stream {
        body.insert("stream".into(), json!(true));
    }
    if let Some(temperature) = request.temperature {
        // OpenAI's scale ends at 2, Anthropic's at 1.
        body.insert("temperature".into(), json!(temperature.min(1.0)));
    }
    if let Some(Value::Array(list)) = &request.tools {
        body.insert("tools".into(), list.iter().map(tool).collect());
    }
    if let Some(choice) = &request.tool_choice {
        body.insert("tool_choice".into(), tool_choice(choice));
    }
    if let Some(schema) = request
        .response_format
        .as_ref()
        .filter(|f| f["type"] == "json_schema")
        .map(|f| f["json_schema"]["schema"].clone())
    {
        body.insert(
            "output_config".into(),
            json!({ "format": { "type": "json_schema", "schema": schema } }),
        );
    }
    for (key, value) in &request.extra {
        match (key.as_str(), value) {
            ("stop", Value::String(stop)) => body.insert("stop_sequences".into(), json!([stop])),
            ("stop", stops) => body.insert("stop_sequences".into(), stops.clone()),
            _ => body.insert(key.clone(), value.clone()),
        };
    }
    Ok(Value::Object(body))
}

/// A message's content as Anthropic blocks: text as a text block, OpenAI's `image_url` part as
/// an image block, any other part (a native Anthropic block) as it is.
fn blocks(content: &Value) -> Vec<Value> {
    match content {
        Value::String(text) if !text.is_empty() => vec![json!({ "type": "text", "text": text })],
        Value::Array(parts) => parts
            .iter()
            .map(|part| match part["type"].as_str() {
                Some("image_url") => image(&part["image_url"]),
                _ => part.clone(),
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// OpenAI's image part as Anthropic's: a `data:` address as base64, any other as a URL.
fn image(image_url: &Value) -> Value {
    let url = image_url["url"].as_str().or(image_url.as_str()).unwrap_or_default();
    let source = url
        .strip_prefix("data:")
        .and_then(|rest| rest.split_once(";base64,"))
        .map(|(media_type, data)| json!({ "type": "base64", "media_type": media_type, "data": data }))
        .unwrap_or_else(|| json!({ "type": "url", "url": url }));
    json!({ "type": "image", "source": source })
}

/// An assistant turn: its text, then a `tool_use` block for each tool call.
fn assistant_blocks(message: &Message) -> Result<Vec<Value>> {
    let mut content = blocks(&message.content);
    for call in message.tool_calls.iter().flatten() {
        let arguments = call.function.arguments.trim();
        let input: Value = if arguments.is_empty() {
            json!({})
        } else {
            serde_json::from_str(arguments)?
        };
        content.push(json!({
            "type": "tool_use", "id": call.id, "name": call.function.name, "input": input
        }));
    }
    Ok(content)
}

/// Adds a turn; one with the same role as the last joins it (several tool answers are one user
/// turn), and an empty one is left out.
fn push(messages: &mut Vec<Value>, role: &str, content: Vec<Value>) {
    if content.is_empty() {
        return;
    }
    if let Some(last) = messages.last_mut().filter(|m| m["role"] == role) {
        if let Some(blocks) = last["content"].as_array_mut() {
            blocks.extend(content);
            return;
        }
    }
    messages.push(json!({ "role": role, "content": content }));
}

/// OpenAI's function tool as Anthropic's; any other (a native Anthropic tool) as it is.
fn tool(tool: &Value) -> Value {
    let function = &tool["function"];
    if tool["type"] != "function" || !function.is_object() {
        return tool.clone();
    }
    let mut out = json!({
        "name": function["name"],
        "input_schema": if function["parameters"].is_object() {
            function["parameters"].clone()
        } else {
            json!({ "type": "object" })
        },
    });
    if let Some(description) = function["description"].as_str() {
        out["description"] = json!(description);
    }
    out
}

fn tool_choice(choice: &Value) -> Value {
    match choice.as_str() {
        Some("auto") => json!({ "type": "auto" }),
        Some("required") => json!({ "type": "any" }),
        Some("none") => json!({ "type": "none" }),
        _ => match choice["function"]["name"].as_str() {
            Some(name) => json!({ "type": "tool", "name": name }),
            None => choice.clone(),
        },
    }
}

/// Anthropic's stop reason in OpenAI's words.
fn finish_reason(reason: &Value) -> Option<String> {
    reason.as_str().map(|reason| {
        match reason {
            "end_turn" | "stop_sequence" => "stop",
            "max_tokens" | "model_context_window_exceeded" => "length",
            "tool_use" => "tool_calls",
            "refusal" => "content_filter",
            other => other,
        }
        .to_owned()
    })
}

/// The prompt counts Anthropic may send; the rest of a prompt is `input_tokens`.
const PROMPT_COUNTS: [&str; 3] = ["input_tokens", "cache_read_input_tokens", "cache_creation_input_tokens"];

/// The tokens read and written. A prompt's cached part counts as prompt, as in OpenAI's usage, and
/// its details name it: read from the cache as `cached_tokens`, written to it as
/// `cache_write_tokens`. Anthropic counts thinking as output and does not say how much.
fn usage(counts: &Value) -> Usage {
    let count = |key: &str| counts[key].as_u64();
    let cached_tokens = count("cache_read_input_tokens");
    let cache_write_tokens = count("cache_creation_input_tokens");
    let prompt_tokens: u64 = PROMPT_COUNTS.iter().filter_map(|key| count(key)).sum();
    let completion_tokens = count("output_tokens").unwrap_or(0);
    Usage {
        prompt_tokens,
        completion_tokens,
        total_tokens: prompt_tokens + completion_tokens,
        prompt_tokens_details: (cached_tokens.is_some() || cache_write_tokens.is_some()).then(|| {
            PromptTokensDetails {
                cached_tokens,
                cache_write_tokens,
                extra: Map::new(),
            }
        }),
        completion_tokens_details: None,
    }
}

fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_owned()
}

/// A whole answer in the OpenAI shape.
pub(crate) fn completion(answer: Value) -> Result<ChatCompletion> {
    let blocks = answer["content"]
        .as_array()
        .ok_or_else(|| Error::Protocol("the answer has no content".into()))?;
    let text_of: String = blocks
        .iter()
        .filter(|b| b["type"] == "text")
        .filter_map(|b| b["text"].as_str())
        .collect();
    let tool_calls: Vec<ToolCall> = blocks
        .iter()
        .filter(|b| b["type"] == "tool_use")
        .map(|b| ToolCall {
            id: text(&b["id"]),
            kind: Some("function".into()),
            function: ToolCallFunction {
                name: text(&b["name"]),
                arguments: b["input"].to_string(),
            },
        })
        .collect();
    let content = if text_of.is_empty() && !tool_calls.is_empty() {
        Value::Null
    } else {
        Value::String(text_of)
    };
    Ok(ChatCompletion {
        id: text(&answer["id"]),
        model: text(&answer["model"]),
        choices: vec![ChatChoice {
            index: 0,
            message: Message {
                role: "assistant".into(),
                content,
                name: None,
                tool_calls: (!tool_calls.is_empty()).then_some(tool_calls),
                tool_call_id: None,
            },
            finish_reason: finish_reason(&answer["stop_reason"]),
        }],
        usage: Some(usage(&answer["usage"])),
        extra: Map::new(),
    })
}

/// A streamed answer being read: the message's id, model and prompt's usage from its start, and
/// which content blocks are tool calls (OpenAI numbers tool calls, Anthropic numbers blocks).
#[derive(Default)]
pub(crate) struct Stream {
    id: String,
    model: String,
    prompt: Usage,
    tool_blocks: Vec<u64>,
}

impl Stream {
    fn chunk(&self, delta: Delta, finish_reason: Option<String>, usage: Option<Usage>) -> Piece {
        Piece::Chunk(Ok(ChatChunk {
            id: self.id.clone(),
            model: self.model.clone(),
            choices: vec![ChatChunkChoice {
                index: 0,
                delta,
                finish_reason,
            }],
            usage,
        }))
    }

    fn tool_delta(&self, call: Value) -> Piece {
        self.chunk(
            Delta {
                tool_calls: Some(vec![call]),
                ..Delta::default()
            },
            None,
            None,
        )
    }

    /// One event of the stream as an OpenAI chunk.
    pub(crate) fn piece(&mut self, event: Value) -> Piece {
        match event["type"].as_str() {
            Some("message_start") => {
                let message = &event["message"];
                self.id = text(&message["id"]);
                self.model = text(&message["model"]);
                self.prompt = usage(&message["usage"]);
                let role = Delta {
                    role: Some("assistant".into()),
                    ..Delta::default()
                };
                self.chunk(role, None, None)
            }
            Some("content_block_start") if event["content_block"]["type"] == "tool_use" => {
                let block = &event["content_block"];
                let ordinal = self.tool_blocks.len();
                self.tool_blocks.push(event["index"].as_u64().unwrap_or(0));
                self.tool_delta(json!({
                    "index": ordinal, "id": block["id"], "type": "function",
                    "function": { "name": block["name"], "arguments": "" }
                }))
            }
            Some("content_block_delta") => {
                let delta = &event["delta"];
                match delta["type"].as_str() {
                    Some("text_delta") => self.chunk(
                        Delta {
                            content: Some(text(&delta["text"])),
                            ..Delta::default()
                        },
                        None,
                        None,
                    ),
                    Some("input_json_delta") => {
                        let index = event["index"].as_u64().unwrap_or(0);
                        let ordinal = self.tool_blocks.iter().position(|b| *b == index).unwrap_or(0);
                        self.tool_delta(json!({
                            "index": ordinal, "function": { "arguments": delta["partial_json"] }
                        }))
                    }
                    _ => Piece::Skip,
                }
            }
            Some("message_delta") => {
                // The delta's counts are the whole message's; prompt counts it leaves out come
                // from the start.
                let counts = &event["usage"];
                let mut whole = usage(counts);
                if !PROMPT_COUNTS.iter().any(|key| counts.get(*key).is_some()) {
                    whole.prompt_tokens = self.prompt.prompt_tokens;
                    whole.prompt_tokens_details = self.prompt.prompt_tokens_details.clone();
                    whole.total_tokens = whole.prompt_tokens + whole.completion_tokens;
                }
                self.chunk(
                    Delta::default(),
                    finish_reason(&event["delta"]["stop_reason"]),
                    Some(whole),
                )
            }
            Some("message_stop") => Piece::Done,
            _ => Piece::Skip,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Task;

    #[test]
    fn every_listed_model_chats() {
        let list = models(&[
            json!({"type": "model", "id": "claude-sonnet-5-5", "display_name": "Claude Sonnet 5.5", "created_at": "2026-09-01T00:00:00Z"}),
            json!({"type": "model", "id": "claude-haiku-5-5", "display_name": "Claude Haiku 5.5"}),
        ]);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].name.as_deref(), Some("Claude Sonnet 5.5"));
        assert_eq!(list[0].provider(), Some(Provider::Anthropic));
        assert!(list.iter().all(|m| m.tasks() == [Task::Chat]));
    }

    #[test]
    fn the_request_is_anthropics_shape() {
        let mut assistant = Message::assistant("");
        assistant.tool_calls = Some(vec![ToolCall {
            id: "t1".into(),
            kind: Some("function".into()),
            function: ToolCallFunction { name: "lookup".into(), arguments: "{\"q\":\"x\"}".into() },
        }]);
        let request = ChatRequest {
            tool_choice: Some(json!("required")),
            ..ChatRequest::new(
                "claude",
                vec![
                    Message::system("Be brief."),
                    Message::user("Find x"),
                    assistant,
                    Message::tool("t1", "found"),
                    Message::user(""),
                ],
            )
        }
        .keep_alive("5m")
        .temperature(1.5)
        .field("stop", json!("END"))
        .tools(json!([{"type": "function", "function": {"name": "lookup", "description": "Looks up", "parameters": {"type": "object"}}}]))
        .json_schema("answer", json!({"type": "object"}));
        let body = body(&request, true).unwrap();
        assert_eq!(body["system"], json!([{"type": "text", "text": "Be brief."}]));
        assert_eq!(body["max_tokens"], MAX_TOKENS);
        assert_eq!(body["stream"], true);
        assert!(body.get("keep_alive").is_none());
        let messages = body["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 3, "the empty user turn is left out");
        assert_eq!(messages[1]["content"][0]["type"], "tool_use");
        assert_eq!(messages[1]["content"][0]["input"]["q"], "x");
        assert_eq!(messages[2]["content"][0]["type"], "tool_result");
        assert_eq!(body["tools"][0]["input_schema"]["type"], "object");
        assert_eq!(body["tools"][0]["description"], "Looks up");
        assert_eq!(body["tool_choice"]["type"], "any");
        assert_eq!(body["output_config"]["format"]["type"], "json_schema");
        assert_eq!(body["temperature"], 1.0, "OpenAI's scale goes to 2, Anthropic's to 1");
        assert_eq!(body["stop_sequences"], json!(["END"]));
        assert!(body.get("stop").is_none());
    }

    #[test]
    fn a_delta_that_repeats_the_prompt_counts_it_once() {
        let mut stream = Stream::default();
        stream.piece(json!({"type": "message_start", "message": {"usage": {"input_tokens": 100}}}));
        let delta = json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"},
                           "usage": {"input_tokens": 100, "output_tokens": 20}});
        match stream.piece(delta) {
            Piece::Chunk(Ok(chunk)) => assert_eq!(chunk.usage.unwrap().total_tokens, 120),
            _ => panic!("expected a chunk"),
        }
    }

    #[test]
    fn a_streamed_answer_keeps_the_cache_counts_of_its_start() {
        let mut stream = Stream::default();
        stream.piece(json!({"type": "message_start", "message": {"usage": {
            "input_tokens": 10, "cache_read_input_tokens": 900, "cache_creation_input_tokens": 50}}}));
        let delta = json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 7}});
        let Piece::Chunk(Ok(chunk)) = stream.piece(delta) else { panic!("expected a chunk") };
        let usage = chunk.usage.unwrap();
        assert_eq!((usage.prompt_tokens, usage.total_tokens), (960, 967));
        assert_eq!(usage.cached_tokens(), Some(900));
        assert_eq!(usage.prompt_tokens_details.unwrap().cache_write_tokens, Some(50));
    }

    #[test]
    fn an_image_part_becomes_an_image_block() {
        let parts = json!([
            {"type": "text", "text": "What is it?"},
            {"type": "image_url", "image_url": {"url": "data:image/png;base64,AAAA"}},
            {"type": "image_url", "image_url": {"url": "https://x/y.png"}}
        ]);
        let blocks = blocks(&parts);
        assert_eq!(blocks[1]["source"], json!({"type": "base64", "media_type": "image/png", "data": "AAAA"}));
        assert_eq!(blocks[2]["source"], json!({"type": "url", "url": "https://x/y.png"}));
    }

    #[test]
    fn the_answer_reads_as_openais() {
        let answer = completion(json!({
            "id": "msg_1", "model": "claude", "stop_reason": "tool_use",
            "content": [
                {"type": "thinking", "thinking": "hm"},
                {"type": "tool_use", "id": "t1", "name": "lookup", "input": {"q": "x"}}
            ],
            "usage": {"input_tokens": 10, "cache_read_input_tokens": 90, "output_tokens": 5}
        }))
        .unwrap();
        assert_eq!(answer.choices[0].finish_reason.as_deref(), Some("tool_calls"));
        assert_eq!(answer.tool_calls()[0].function.arguments, "{\"q\":\"x\"}");
        assert_eq!(answer.choices[0].message.content, Value::Null);
        let usage = answer.usage.unwrap();
        assert_eq!((usage.prompt_tokens, usage.completion_tokens, usage.total_tokens), (100, 5, 105));
        assert_eq!(usage.cached_tokens(), Some(90));
        assert_eq!(usage.prompt_tokens_details.unwrap().cache_write_tokens, None);
        assert_eq!(usage.reasoning_tokens(), None);
    }

    #[test]
    fn stream_events_read_as_chunks() {
        let mut stream = Stream::default();
        let events = [
            json!({"type": "message_start", "message": {"id": "m", "model": "claude", "usage": {"input_tokens": 3}}}),
            json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}}),
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "Hi"}}),
            json!({"type": "content_block_start", "index": 1, "content_block": {"type": "tool_use", "id": "t1", "name": "f"}}),
            json!({"type": "content_block_delta", "index": 1, "delta": {"type": "input_json_delta", "partial_json": "{}"}}),
            json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 2}}),
            json!({"type": "message_stop"}),
        ];
        let pieces: Vec<Piece> = events.into_iter().map(|e| stream.piece(e)).collect();
        let chunk = |i: usize| match &pieces[i] {
            Piece::Chunk(Ok(chunk)) => chunk.clone(),
            _ => panic!("piece {i} is not a chunk"),
        };
        assert_eq!(chunk(0).choices[0].delta.role.as_deref(), Some("assistant"));
        assert!(matches!(pieces[1], Piece::Skip));
        assert_eq!(chunk(2).text(), "Hi");
        assert_eq!(chunk(3).choices[0].delta.tool_calls.as_ref().unwrap()[0]["function"]["name"], "f");
        assert_eq!(chunk(4).choices[0].delta.tool_calls.as_ref().unwrap()[0]["index"], 0);
        assert_eq!(chunk(5).choices[0].finish_reason.as_deref(), Some("stop"));
        assert_eq!(chunk(5).usage.unwrap().total_tokens, 5);
        assert!(matches!(pieces[6], Piece::Done));
    }
}
