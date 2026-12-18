//! The providers that speak OpenAI's shape at their own addresses: Gemini (whose address holds its
//! API version), OpenRouter (its own model lists and key call) and a custom OpenAI-compatible
//! endpoint (an address and an optional key), against stand-ins that answer the way each does.
//! Also the end marker of a stream, the usage details and opening a connection ahead of a call.
//! No network, no real keys.

use std::sync::{Arc, Mutex};

use axum::extract::{RawQuery, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::{from_fn_with_state, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};
use stt_sdk::{ChatRequest, Client, Error, Keys, Message, Model, Provider, SpeechRequest, Task};

mod common;

use common::{last, record, serve, Calls};

const KEY: &str = "good-key-1234";

#[derive(Default)]
struct Seen {
    calls: Vec<(String, Value)>,
    /// Every call's method, path and the `Authorization` header it carried.
    requests: Vec<(String, String, Option<String>)>,
}

type Shared = Arc<Mutex<Seen>>;

impl Calls for Seen {
    fn calls(&mut self) -> &mut Vec<(String, Value)> {
        &mut self.calls
    }
}

#[derive(Clone)]
struct Ctx {
    seen: Shared,
    name: &'static str,
}

fn authorization(headers: &HeaderMap) -> Option<String> {
    headers.get("authorization").and_then(|v| v.to_str().ok()).map(str::to_owned)
}

/// Records every call; with `key_needed`, one without the good key gets the provider's refusal.
async fn guard(State((ctx, key_needed)): State<(Ctx, bool)>, request: Request, next: Next) -> Response {
    let sent = authorization(request.headers());
    ctx.seen.lock().unwrap().requests.push((request.method().to_string(), request.uri().path().to_owned(), sent.clone()));
    if !key_needed || sent.as_deref() == Some(&format!("Bearer {KEY}")) {
        return next.run(request).await;
    }
    let body = match ctx.name {
        // Google's OpenAI-compatible API answers an unknown key with a 400, in a list.
        "gemini" => json!([{"error": {"code": 400, "message": "API key not valid. Please pass a valid API key.",
            "status": "INVALID_ARGUMENT", "details": [{"@type": "type.googleapis.com/google.rpc.ErrorInfo", "reason": "API_KEY_INVALID"}]}}]),
        _ => json!({"error": {"code": 401, "message": "No auth credentials found"}}),
    };
    let status = if ctx.name == "gemini" { StatusCode::BAD_REQUEST } else { StatusCode::UNAUTHORIZED };
    (status, Json(body)).into_response()
}

fn sse(events: &[Value], done: bool) -> Response {
    let mut text = String::from(": OPENROUTER PROCESSING\n\n");
    for event in events {
        text.push_str(&format!("data: {event}\n\n"));
    }
    if done {
        text.push_str("data: [DONE]\n\n");
    }
    ([("content-type", "text/event-stream")], text).into_response()
}

async fn chat(State(ctx): State<Ctx>, Json(body): Json<Value>) -> Response {
    record(&ctx.seen, &format!("{} chat", ctx.name), body.clone());
    let usage = json!({"prompt_tokens": 100, "completion_tokens": 30, "total_tokens": 130,
        "prompt_tokens_details": {"cached_tokens": 80, "cache_write_tokens": 20},
        "completion_tokens_details": {"reasoning_tokens": 12}});
    if body["stream"] == true {
        let piece = |text: &str| json!({"id": "c1", "choices": [{"index": 0, "delta": {"content": text}}]});
        let ends = body["model"] != "cut";
        return sse(&[piece("Hel"), piece("lo"), json!({"id": "c1", "choices": [], "usage": usage})], ends);
    }
    Json(json!({"id": "c1", "object": "chat.completion", "model": body["model"], "usage": usage,
        "choices": [{"index": 0, "message": {"role": "assistant", "content": "Hello"}, "finish_reason": "stop"}]}))
    .into_response()
}

async fn models(State(ctx): State<Ctx>, RawQuery(query): RawQuery) -> Json<Value> {
    record(&ctx.seen, &format!("{} models", ctx.name), json!(query));
    let rows: Vec<Value> = match (ctx.name, query.as_deref()) {
        ("gemini", _) => ["models/gemini-4-flash", "models/gemini-embedding-001", "models/gemini-4-flash-preview-tts"]
            .iter()
            .map(|id| json!({"id": id, "object": "model", "owned_by": "google"}))
            .collect(),
        ("openrouter", Some("output_modalities=speech")) => vec![
            json!({"id": "hexgrad/kokoro-82m", "name": "Kokoro", "architecture": {"output_modalities": ["speech"]}}),
        ],
        ("openrouter", _) => vec![
            json!({"id": "anthropic/claude-sonnet-5-5", "name": "Anthropic: Claude Sonnet 5.5", "context_length": 200000,
                   "architecture": {"output_modalities": ["text"]}}),
        ],
        _ => ["qwen3:8b", "whisper-large-v3", "nomic-embed-text"]
            .iter()
            .map(|id| json!({"id": id, "object": "model", "owned_by": "lmstudio"}))
            .collect(),
    };
    Json(json!({"object": "list", "data": rows}))
}

async fn speech(State(ctx): State<Ctx>, Json(body): Json<Value>) -> Response {
    record(&ctx.seen, &format!("{} speech", ctx.name), body);
    ([("content-type", "audio/mpeg")], vec![1u8, 2, 3]).into_response()
}

async fn key_info() -> Json<Value> {
    Json(json!({"data": {"label": "sk-or-...1234", "limit": null}}))
}

/// One OpenAI-shaped stand-in; `prefix` is where its paths start under its address.
fn stand_in_for(name: &'static str, prefix: &str, key_needed: bool, seen: &Shared) -> Router {
    let ctx = Ctx { seen: seen.clone(), name };
    Router::new()
        .route(&format!("{prefix}/models"), get(models))
        .route(&format!("{prefix}/chat/completions"), post(chat))
        .route(&format!("{prefix}/audio/speech"), post(speech))
        .route(&format!("{prefix}/key"), get(key_info))
        .with_state(ctx.clone())
        .layer(from_fn_with_state((ctx, key_needed), guard))
}

struct StandIn {
    address: String,
    seen: Shared,
}

impl StandIn {
    fn client(&self, provider: Provider, keys: &Keys) -> Client {
        Client::cloud_at(provider, &format!("{}/{}/", self.address, provider.id()), keys.clone()).unwrap()
    }

    fn keyed(&self, provider: Provider) -> Client {
        let keys = Keys::in_memory();
        keys.put(provider, stt_sdk::ApiKey::new(KEY).unwrap()).unwrap();
        self.client(provider, &keys)
    }

    fn requests(&self) -> Vec<(String, String, Option<String>)> {
        self.seen.lock().unwrap().requests.clone()
    }
}

async fn stand_in() -> StandIn {
    let seen = Shared::default();
    let app = Router::new()
        // Gemini's address holds its version: its paths have no `/v1`.
        .nest("/gemini", stand_in_for("gemini", "", true, &seen))
        .nest("/openrouter", stand_in_for("openrouter", "/v1", true, &seen))
        .nest("/custom", stand_in_for("custom", "/v1", true, &seen))
        .nest("/open", stand_in_for("open", "/v1", false, &seen));
    StandIn { address: serve(app).await, seen }
}

fn listed(models: &[Model]) -> Vec<(&str, Vec<Task>)> {
    models.iter().map(|m| (m.id.as_str(), m.tasks())).collect()
}

fn hello(model: &str) -> ChatRequest {
    ChatRequest::new(model, vec![Message::user("hi")]).max_tokens(64)
}

// --- Tests -----------------------------------------------------------------------------------

#[tokio::test]
async fn gemini_checks_its_key_lists_its_models_and_chats() {
    let server = stand_in().await;
    let keys = Keys::in_memory();
    let gemini = server.client(Provider::Gemini, &keys);

    let refused = gemini.add_key("wrong-key-9999").await.unwrap_err();
    assert!(refused.is_key_rejected(), "{refused:?}");
    assert_eq!(refused.code(), Some("INVALID_ARGUMENT"));
    assert!(keys.get(Provider::Gemini).unwrap().is_none(), "a refused key is not kept");
    gemini.add_key(KEY).await.unwrap();

    let offered = gemini.models().await.unwrap();
    assert_eq!(listed(&offered), [("gemini-4-flash", vec![Task::Chat])], "bare ids; no embeddings, no voice Gemini has no call for");
    assert_eq!(offered[0].provider(), Some(Provider::Gemini));

    let answer = gemini.chat(&hello("gemini-4-flash")).await.unwrap();
    assert_eq!(answer.text(), "Hello");
    let sent = last(&server.seen, "gemini chat");
    assert_eq!(sent["max_tokens"], 64, "Gemini takes max_tokens");
    assert!(sent.get("max_completion_tokens").is_none());
    assert!(matches!(gemini.speech(&SpeechRequest::new("x", "Hi")).await.unwrap_err(), Error::Unsupported { .. }));

    let paths: Vec<String> = server.requests().into_iter().map(|(_, path, _)| path).collect();
    assert!(paths.iter().all(|path| path == "/gemini/models" || path == "/gemini/chat/completions"), "{paths:?}");
}

#[tokio::test]
async fn openrouter_checks_its_key_by_its_key_call_and_lists_chat_models_and_voices() {
    let server = stand_in().await;
    let keys = Keys::in_memory();
    let openrouter = server.client(Provider::OpenRouter, &keys);
    assert!(openrouter.add_key("wrong-key-9999").await.unwrap_err().is_key_rejected());
    openrouter.add_key(KEY).await.unwrap();
    assert!(server.requests().iter().any(|(_, path, _)| path == "/openrouter/v1/key"));

    let offered = openrouter.models().await.unwrap();
    assert_eq!(listed(&offered), [
        ("anthropic/claude-sonnet-5-5", vec![Task::Chat]),
        ("hexgrad/kokoro-82m", vec![Task::Speech]),
    ]);
    assert_eq!(offered[0].context_length, Some(200000));
    let queries: Vec<Value> = server.seen.lock().unwrap().calls.iter()
        .filter(|(what, _)| what == "openrouter models").map(|(_, query)| query.clone()).collect();
    assert_eq!(queries.len(), 2);
    assert!(queries.contains(&json!("output_modalities=speech")) && queries.contains(&Value::Null), "{queries:?}");

    let mut stream = openrouter.chat_stream(&hello("anthropic/claude-sonnet-5-5")).await.unwrap();
    let mut usage = None;
    while let Some(chunk) = stream.next().await {
        usage = chunk.unwrap().usage.or(usage);
    }
    assert!(stream.finished());
    let usage = usage.unwrap();
    assert_eq!((usage.cached_tokens(), usage.reasoning_tokens()), (Some(80), Some(12)));
    assert_eq!(usage.prompt_tokens_details.unwrap().cache_write_tokens, Some(20));

    let voice = openrouter.speech(&SpeechRequest::new("hexgrad/kokoro-82m", "Read me").voice("af_heart")).await.unwrap();
    assert_eq!(voice.audio, vec![1, 2, 3]);
    assert_eq!(last(&server.seen, "openrouter speech")["voice"], "af_heart");
    let requests = server.requests();
    assert!(requests.iter().filter(|(_, path, _)| path != "/openrouter/v1/key")
        .all(|(_, _, sent)| sent.as_deref() == Some("Bearer good-key-1234")), "{requests:?}");
}

#[tokio::test]
async fn a_stream_closed_before_its_end_marker_is_not_finished() {
    let server = stand_in().await;
    let openrouter = server.keyed(Provider::OpenRouter);
    let mut cut = openrouter.chat_stream(&hello("cut")).await.unwrap();
    let mut text = String::new();
    while let Some(chunk) = cut.next().await {
        text.push_str(chunk.unwrap().text());
    }
    assert_eq!(text, "Hello");
    assert!(!cut.finished(), "the connection closed without [DONE]");
}

#[tokio::test]
async fn a_custom_endpoint_takes_an_address_and_an_optional_key() {
    let server = stand_in().await;
    let custom = Client::compatible(&format!("{}/custom/v1", server.address), Some(KEY)).unwrap();
    assert_eq!(custom.provider(), None);
    assert_eq!(custom.chat(&hello("qwen3:8b")).await.unwrap().text(), "Hello");
    assert_eq!(last(&server.seen, "custom chat")["max_tokens"], 64);
    let offered = custom.models().await.unwrap();
    assert_eq!(listed(&offered), [
        ("qwen3:8b", vec![Task::Chat]),
        ("whisper-large-v3", vec![Task::Transcription, Task::Translation]),
    ]);
    assert!(offered.iter().all(|m| m.owned_by.as_deref() == Some("custom")));

    let wrong = Client::compatible(&format!("{}/custom/v1", server.address), Some("wrong-key-9999")).unwrap();
    let refused = wrong.chat(&hello("qwen3:8b")).await.unwrap_err();
    assert!(refused.is_key_rejected());
    assert!(!refused.to_string().contains("wrong-key"));

    let open = Client::compatible(&format!("{}/open/v1", server.address), None).unwrap();
    assert_eq!(open.chat(&hello("qwen3:8b")).await.unwrap().text(), "Hello");
    let open_calls: Vec<_> = server.requests().into_iter().filter(|(_, path, _)| path.starts_with("/open/")).collect();
    assert!(open_calls.iter().all(|(_, _, sent)| sent.is_none()), "no key, no header: {open_calls:?}");

    // STT Server's calls never go to a custom endpoint, and its key is not added like a provider's.
    let before = server.requests().len();
    assert!(matches!(custom.warm("qwen3:8b", None).await.unwrap_err(), Error::InvalidRequest(_)));
    assert!(matches!(custom.health().await.unwrap_err(), Error::InvalidRequest(_)));
    assert!(matches!(custom.add_key(KEY).await.unwrap_err(), Error::InvalidKey(_)));
    assert_eq!(server.requests().len(), before, "nothing reached the stand-in");
}

async fn any_call(State(seen): State<Shared>, request: Request) -> StatusCode {
    let sent = authorization(request.headers());
    seen.lock().unwrap().requests.push((request.method().to_string(), request.uri().path().to_owned(), sent));
    StatusCode::NO_CONTENT
}

#[tokio::test]
async fn connect_opens_the_connection_without_the_key() {
    let seen = Shared::default();
    let address = serve(Router::new().fallback(any_call).with_state(seen.clone())).await;
    let custom = Client::compatible(&format!("{address}/v1"), Some(KEY)).unwrap();
    assert_eq!(custom.connect().await.unwrap(), 204);
    let keys = Keys::in_memory();
    keys.put(Provider::Gemini, stt_sdk::ApiKey::new(KEY).unwrap()).unwrap();
    let gemini = Client::cloud_at(Provider::Gemini, &address, keys).unwrap();
    assert_eq!(gemini.connect().await.unwrap(), 204);
    let requests = seen.lock().unwrap().requests.clone();
    assert_eq!(requests, [
        ("HEAD".to_owned(), "/v1/".to_owned(), None),
        ("HEAD".to_owned(), "/".to_owned(), None),
    ]);
}
