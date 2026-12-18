//! OpenAI's own API, which Groq speaks too: the contract is its shape, so only what STT Server
//! adds is taken off a request, and the realtime session is set up in OpenAI's form.

use serde_json::{json, Map, Value};

use crate::{ChatRequest, LiveConfig, Result};

/// The chat body for OpenAI or Groq: no `keep_alive` (warming is STT Server's), `max_tokens`
/// sent as `max_completion_tokens` (the newer models take only that one), and a stream asks for
/// the usage at its end.
pub(crate) fn chat_body(request: &ChatRequest, stream: bool) -> Result<Value> {
    let mut body = serde_json::to_value(request)?;
    if let Some(fields) = body.as_object_mut() {
        fields.remove("keep_alive");
        if let Some(max) = fields.remove("max_tokens") {
            fields.entry("max_completion_tokens").or_insert(max);
        }
        if stream {
            fields.insert("stream".into(), json!(true));
            fields
                .entry("stream_options")
                .or_insert(json!({ "include_usage": true }));
        } else {
            fields.remove("stream");
        }
    }
    Ok(body)
}

/// OpenAI's realtime transcription setup: 16-bit PCM at the configured rate (OpenAI takes
/// 24000), no turn detection (the caller commits), the model, language and prompt when set.
pub(crate) fn realtime_update(config: &LiveConfig) -> Value {
    let mut transcription = Map::new();
    for (key, value) in [
        ("model", &config.model),
        ("language", &config.language),
        ("prompt", &config.prompt),
    ] {
        if let Some(value) = value {
            transcription.insert(key.to_owned(), json!(value));
        }
    }
    json!({
        "type": "session.update",
        "session": {
            "type": "transcription",
            "audio": {
                "input": {
                    "format": { "type": "audio/pcm", "rate": config.sample_rate },
                    "transcription": transcription,
                    "turn_detection": null,
                }
            }
        }
    })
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
