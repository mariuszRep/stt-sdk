//! OpenAI's own API, which Groq speaks too: the contract is its shape, so only what STT Server
//! adds is taken off a request, and the realtime session is set up in OpenAI's form.

use serde::Serialize;
use serde_json::{json, Value};

use crate::live::set_fields;
use crate::{ChatRequest, LiveConfig, LiveEvent, Result};

/// A request body for OpenAI or Groq: the contract's own shape, without `keep_alive` (warming
/// is STT Server's).
pub(crate) fn body(request: &impl Serialize) -> Result<Value> {
    let mut body = serde_json::to_value(request)?;
    if let Some(fields) = body.as_object_mut() {
        fields.remove("keep_alive");
    }
    Ok(body)
}

/// Sets or drops a chat body's `stream` flag.
pub(crate) fn set_stream(body: &mut Value, stream: bool) {
    if let Some(fields) = body.as_object_mut() {
        if stream {
            fields.insert("stream".into(), json!(true));
        } else {
            fields.remove("stream");
        }
    }
}

/// The chat body for OpenAI or Groq: `max_tokens` sent as `max_completion_tokens` (the newer
/// models take only that one), and a stream asks for the usage at its end.
pub(crate) fn chat_body(request: &ChatRequest, stream: bool) -> Result<Value> {
    let mut body = body(request)?;
    set_stream(&mut body, stream);
    if let Some(fields) = body.as_object_mut() {
        if let Some(max) = fields.remove("max_tokens") {
            fields.entry("max_completion_tokens").or_insert(max);
        }
        if stream {
            fields
                .entry("stream_options")
                .or_insert(json!({ "include_usage": true }));
        }
    }
    Ok(body)
}

/// The only sample rate OpenAI's realtime transcription takes.
pub(crate) const REALTIME_RATE: u32 = 24_000;

/// OpenAI's realtime transcription setup: 16-bit PCM at 24000 Hz, no turn detection (the caller
/// commits), the model, language and prompt when set.
pub(crate) fn realtime_update(config: &LiveConfig) -> Value {
    let transcription = set_fields(&[
        ("model", config.model.as_deref()),
        ("language", config.language.as_deref()),
        ("prompt", config.prompt.as_deref()),
    ]);
    json!({
        "type": "session.update",
        "session": {
            "type": "transcription",
            "audio": {
                "input": {
                    "format": { "type": "audio/pcm", "rate": REALTIME_RATE },
                    "transcription": transcription,
                    "turn_detection": null,
                }
            }
        }
    })
}

/// The text of one realtime item so far, joined from OpenAI's deltas.
#[derive(Default)]
pub(crate) struct Deltas {
    item_id: String,
    text: String,
    revision: u64,
}

impl Deltas {
    /// A delta event as the item's text so far; `None` for any other event.
    pub(crate) fn event(&mut self, value: &Value) -> Option<LiveEvent> {
        if value["type"] != "conversation.item.input_audio_transcription.delta" {
            return None;
        }
        let item_id = value["item_id"].as_str().unwrap_or_default();
        if self.item_id != item_id {
            *self = Deltas {
                item_id: item_id.to_owned(),
                ..Deltas::default()
            };
        }
        self.text.push_str(value["delta"].as_str().unwrap_or_default());
        self.revision += 1;
        Some(LiveEvent::Partial {
            item_id: self.item_id.clone(),
            committed: self.text.clone(),
            tentative: String::new(),
            revision: self.revision,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Message;

    #[test]
    fn the_chat_body_drops_what_only_stt_server_takes() {
        let request = ChatRequest::new("gpt", vec![Message::user("hi")])
            .keep_alive("30m")
            .max_tokens(64);
        let whole = chat_body(&request, false).unwrap();
        assert!(whole.get("keep_alive").is_none());
        assert!(whole.get("max_tokens").is_none());
        assert_eq!(whole["max_completion_tokens"], 64);
        assert!(whole.get("stream").is_none());
        let streamed = chat_body(&request, true).unwrap();
        assert_eq!(streamed["stream"], true);
        assert_eq!(streamed["stream_options"]["include_usage"], true);
    }

    #[test]
    fn the_realtime_setup_is_openais() {
        let update = realtime_update(&LiveConfig {
            model: Some("gpt-4o-transcribe".into()),
            sample_rate: 24_000,
            ..Default::default()
        });
        let input = &update["session"]["audio"]["input"];
        assert_eq!(update["session"]["type"], "transcription");
        assert_eq!(input["format"]["rate"], 24000);
        assert_eq!(input["transcription"]["model"], "gpt-4o-transcribe");
        assert!(input["transcription"].get("language").is_none());
    }
}
