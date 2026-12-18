//! OpenRouter speaks OpenAI's shape; only its model list is its own: the chat models are its
//! plain list, the voices a second list of the models that put out speech. Each row names the
//! model and its context length, and a chat model's row what it takes: tools, reasoning, pictures.

use std::collections::HashSet;

use serde_json::{json, Map, Value};

use crate::{Model, ModelKind, Provider};

/// The query of the list of voices.
pub(crate) const VOICES_QUERY: [(&str, &str); 1] = [("output_modalities", "speech")];

/// The chat models and the voices OpenRouter lists (`GET /v1/models`, and with
/// [`VOICES_QUERY`]), each with its name and context length. A model in both lists is listed
/// once, as a chat model; a row of the chat list whose output is not text has no call here.
pub(crate) fn models(chat: &[Value], voices: &[Value]) -> Vec<Model> {
    let chat = chat.iter().map(|row| (row, chat_kind(row)));
    let voices = voices.iter().map(|row| (row, ModelKind::Voice));
    let mut seen = HashSet::new();
    chat.chain(voices)
        .filter_map(|(row, kind)| {
            let id = row["id"].as_str()?;
            if !seen.insert(id) {
                return None;
            }
            let mut model = Model::cloud(Provider::OpenRouter, id, kind);
            model.name = row["name"].as_str().map(str::to_owned);
            model.context_length = row["context_length"].as_u64();
            if kind == ModelKind::Language {
                model.capabilities = chat_capabilities(row);
            }
            Some(model)
        })
        .collect()
}

/// What a chat model's row says it takes: `tools` and `thinking` from the parameters it lists,
/// `vision` from a picture among its inputs. A row that lists neither says nothing.
fn chat_capabilities(row: &Value) -> Value {
    let lists = |list: &Value, word: &str| list.as_array().map(|items| items.iter().any(|item| item == word));
    let status = |yes: bool| json!({ "status": if yes { "supported" } else { "unsupported" } });
    let parameters = &row["supported_parameters"];
    let claims = [
        ("tools", lists(parameters, "tools")),
        ("thinking", lists(parameters, "reasoning")),
        ("vision", lists(&row["architecture"]["input_modalities"], "image")),
    ];
    Value::Object(Map::from_iter(claims.into_iter().filter_map(|(name, yes)| Some((name.to_owned(), status(yes?))))))
}

/// A chat-list row is a language model unless it says its output holds no text.
fn chat_kind(row: &Value) -> ModelKind {
    match row["architecture"]["output_modalities"].as_array() {
        Some(outputs) if !outputs.iter().any(|output| output == "text") => ModelKind::Other,
        _ => ModelKind::Language,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::Task;

    #[test]
    fn chat_models_and_voices_are_read_from_their_two_lists() {
        let chat = [
            json!({"id": "anthropic/claude-sonnet-5-5", "name": "Anthropic: Claude Sonnet 5.5", "context_length": 200000,
                   "supported_parameters": ["tools", "reasoning", "max_tokens"],
                   "architecture": {"input_modalities": ["text", "image"], "output_modalities": ["text"]}}),
            json!({"id": "openai/gpt-5-audio", "architecture": {"output_modalities": ["text", "audio"]}}),
            json!({"id": "openai/text-embedding-3-small", "architecture": {"output_modalities": ["embeddings"]}}),
            json!({"id": "meta-llama/llama-4"}),
        ];
        let voices = [
            json!({"id": "hexgrad/kokoro-82m", "name": "Kokoro", "architecture": {"output_modalities": ["speech"]}}),
            json!({"id": "openai/gpt-5-audio"}),
        ];
        let list = models(&chat, &voices);
        assert_eq!(crate::models::tasks_by_id(&list), [
            ("anthropic/claude-sonnet-5-5", vec![Task::Chat]),
            ("openai/gpt-5-audio", vec![Task::Chat]),
            ("openai/text-embedding-3-small", vec![]),
            ("meta-llama/llama-4", vec![Task::Chat]),
            ("hexgrad/kokoro-82m", vec![Task::Speech]),
        ]);
        assert_eq!(list[0].name.as_deref(), Some("Anthropic: Claude Sonnet 5.5"));
        assert_eq!(list[0].context_length, Some(200000));
        assert!(list[0].can("tools") && list[0].can("thinking") && list[0].can("vision"));
        assert_eq!(list[3].capabilities, json!({}), "a row that lists nothing claims nothing");
        assert!(list.iter().all(|model| model.provider() == Some(Provider::OpenRouter)));
    }
}
