//! Every cloud provider's calls against stand-ins that answer the way OpenAI, Groq, Anthropic and
//! Deepgram do, check the key each was sent and record what they got. No network, no real keys:
//! the keys live in memory.

use std::sync::{Arc, Mutex};

use axum::body::Bytes;
use axum::extract::ws::{Message as WsMessage, WebSocket, WebSocketUpgrade};
use axum::extract::{Multipart, RawQuery, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::{from_fn_with_state, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};
use stt_sdk::{
    ApiKey, Catalog, ChatRequest, Client, Error, KeepAlive, Keys, LiveConfig, LiveEvent, Message,
    Provider, SpeechRequest, Task, TranscriptionRequest,
};

mod common;

use common::{last, read_form, record, serve, Calls};

const KEY: &str = "good-key-1234";

#[derive(Default)]
struct Seen {
    calls: Vec<(String, Value)>,
    /// Every call's path and the key it carried.
    keys: Vec<(String, String)>,
}

type Shared = Arc<Mutex<Seen>>;

impl Calls for Seen {
    fn calls(&mut self) -> &mut Vec<(String, Value)> {
        &mut self.calls
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Style {
    OpenAi,
    Anthropic,
    Deepgram,
}

#[derive(Clone)]
struct Ctx {
    seen: Shared,
    name: &'static str,
}

/// The key a call carried, in its provider's header.
fn key_of(style: Style, headers: &HeaderMap) -> Option<String> {
    let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok()).map(str::to_owned);
    match style {
        Style::OpenAi => header("authorization")?.strip_prefix("Bearer ").map(str::to_owned),
        Style::Deepgram => header("authorization")?.strip_prefix("Token ").map(str::to_owned),
        Style::Anthropic => header("anthropic-version").and(header("x-api-key")),
    }
}

/// Each provider's answer to a key it does not take; OpenAI repeats the key, as it does.
fn key_refused(style: Style, sent: &str) -> Response {
    let body = match style {
        Style::OpenAi => json!({"error": {"message": format!("Incorrect API key provided: {sent}."),
                                "type": "invalid_request_error", "param": null, "code": "invalid_api_key"}}),
        Style::Anthropic => json!({"type": "error", "error": {"type": "authentication_error", "message": "invalid x-api-key"}}),
        Style::Deepgram => json!({"err_code": "INVALID_AUTH", "err_msg": "Invalid credentials.", "request_id": "r1"}),
    };
    (StatusCode::UNAUTHORIZED, Json(body)).into_response()
}

async fn guard(State((seen, style)): State<(Shared, Style)>, request: Request, next: Next) -> Response {
    let sent = key_of(style, request.headers()).unwrap_or_default();
    seen.lock().unwrap().keys.push((request.uri().path().to_owned(), sent.clone()));
    if sent == KEY {
        next.run(request).await
    } else {
        key_refused(style, &sent)
    }
}

fn guarded(router: Router, seen: &Shared, style: Style) -> Router {
    router.layer(from_fn_with_state((seen.clone(), style), guard))
}

// --- OpenAI and Groq -------------------------------------------------------------------------

async fn openai_models(State(ctx): State<Ctx>) -> Json<Value> {
    let ids: &[&str] = match ctx.name {
        "openai" => &["gpt-5", "whisper-1", "gpt-4o-mini-tts", "dall-e-3", "text-embedding-3-small"],
        _ => &["llama-3.3-70b-versatile", "whisper-large-v3-turbo"],
    };
    let data: Vec<Value> = ids.iter().map(|id| json!({"id": id, "object": "model", "owned_by": "system"})).collect();
    Json(json!({"object": "list", "data": data}))
}

fn sse(events: &[Value], done: bool) -> Response {
    let mut text = String::from(": keep-alive\n\n");
    for event in events {
        text.push_str(&format!("data: {event}\n\n"));
    }
    if done {
        text.push_str("data: [DONE]\n\n");
    }
    ([("content-type", "text/event-stream")], text).into_response()
}

async fn openai_chat(State(ctx): State<Ctx>, Json(body): Json<Value>) -> Response {
    record(&ctx.seen, &format!("{} chat", ctx.name), body.clone());
    match body["model"].as_str() {
        Some("missing") => {
            return (StatusCode::NOT_FOUND, Json(json!({"error": {
                "message": "The model `missing` does not exist", "type": "invalid_request_error",
                "param": null, "code": "model_not_found"}}))).into_response()
        }
        Some("busy") => {
            return (StatusCode::TOO_MANY_REQUESTS, Json(json!({"error": {
                "message": "Rate limit reached", "type": "requests", "code": "rate_limit_exceeded"}}))).into_response()
        }
        _ => {}
    }
    if body["stream"] == true {
        let piece = |text: &str| json!({"id": "c1", "choices": [{"index": 0, "delta": {"content": text}}]});
        return sse(&[piece("Hel"), piece("lo"), json!({"id": "c1", "choices": [],
            "usage": {"prompt_tokens": 3, "completion_tokens": 2, "total_tokens": 5}})], true);
    }
    let message = if body.get("tools").is_some() {
        json!({"role": "assistant", "content": null, "tool_calls": [
            {"id": "t1", "type": "function", "function": {"name": "lookup", "arguments": "{\"q\":\"x\"}"}}]})
    } else {
        json!({"role": "assistant", "content": "Hello"})
    };
    Json(json!({"id": "c1", "object": "chat.completion", "model": body["model"],
        "choices": [{"index": 0, "message": message, "finish_reason": "stop"}]})).into_response()
}

/// A transcription or translation handler: records the form as `<provider> <what>`.
fn openai_audio(what: &'static str, text: &'static str) -> axum::routing::MethodRouter<Ctx> {
    post(move |State(ctx): State<Ctx>, form: Multipart| async move {
        record(&ctx.seen, &format!("{} {what}", ctx.name), read_form(form).await);
        Json(json!({ "text": text }))
    })
}

async fn openai_speech(State(ctx): State<Ctx>, Json(body): Json<Value>) -> Response {
    record(&ctx.seen, &format!("{} speech", ctx.name), body.clone());
    if body["model"] == "gateway" {
        return ([("content-type", "text/plain")], "the voice is down").into_response();
    }
    ([("content-type", "audio/mpeg")], vec![1u8, 2, 3]).into_response()
}

async fn openai_realtime(State(ctx): State<Ctx>, RawQuery(query): RawQuery, ws: WebSocketUpgrade) -> Response {
    record(&ctx.seen, "openai live_connect", json!(query));
    ws.on_upgrade(move |socket| openai_live(socket, ctx.seen))
}

async fn openai_live(mut socket: WebSocket, seen: Shared) {
    let send = |v: Value| WsMessage::Text(v.to_string().into());
    socket.send(send(json!({"type": "session.created"}))).await.unwrap();
    while let Some(Ok(WsMessage::Text(text))) = socket.recv().await {
        let event: Value = serde_json::from_str(text.as_str()).unwrap();
        match event["type"].as_str() {
            Some("session.update") => {
                record(&seen, "openai live_update", event.clone());
                socket.send(send(json!({"type": "session.updated"}))).await.unwrap();
            }
            Some("input_audio_buffer.append") => {
                for delta in ["Hel", "lo"] {
                    let event = json!({"type": "conversation.item.input_audio_transcription.delta",
                                       "item_id": "i1", "delta": delta});
                    socket.send(send(event)).await.unwrap();
                }
            }
            Some("input_audio_buffer.commit") => {
                let done = json!({"type": "conversation.item.input_audio_transcription.completed",
                                  "item_id": "i1", "transcript": "Hello"});
                socket.send(send(done)).await.unwrap();
            }
            _ => {}
        }
    }
}

fn openai_like(name: &'static str, seen: &Shared) -> Router {
    let router = Router::new()
        .route("/v1/models", get(openai_models))
        .route("/v1/chat/completions", post(openai_chat))
        .route("/v1/audio/transcriptions", openai_audio("transcribe", "hello world"))
        .route("/v1/audio/translations", openai_audio("translate", "hello"))
        .route("/v1/audio/speech", post(openai_speech))
        .route("/v1/realtime", get(openai_realtime))
        .with_state(Ctx { seen: seen.clone(), name });
    guarded(router, seen, Style::OpenAi)
}

// --- Anthropic -------------------------------------------------------------------------------

async fn messages(State(seen): State<Shared>, Json(body): Json<Value>) -> Response {
    record(&seen, "anthropic messages", body.clone());
    if body["model"] == "missing" {
        return (StatusCode::NOT_FOUND, Json(json!({"type": "error",
            "error": {"type": "not_found_error", "message": "model: missing"}}))).into_response();
    }
    if body["stream"] == true {
        let start = json!({"type": "message_start", "message": {"id": "msg_1", "model": body["model"],
                           "usage": {"input_tokens": 4}}});
        if body["model"] == "overloaded" {
            return sse(&[start, json!({"type": "error", "error": {"type": "overloaded_error", "message": "Overloaded"}})], false);
        }
        return sse(&[
            start,
            json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}}),
            json!({"type": "ping"}),
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "Hel"}}),
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "lo"}}),
            json!({"type": "content_block_stop", "index": 0}),
            json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 2}}),
            json!({"type": "message_stop"}),
        ], false);
    }
    let content = if body.get("tools").is_some() {
        json!([{"type": "text", "text": "Looking."},
               {"type": "tool_use", "id": "toolu_1", "name": "lookup", "input": {"q": "x"}}])
    } else {
        json!([{"type": "text", "text": "Hello"}])
    };
    Json(json!({"id": "msg_1", "type": "message", "role": "assistant", "model": body["model"],
        "content": content, "stop_reason": if body.get("tools").is_some() { "tool_use" } else { "end_turn" },
        "usage": {"input_tokens": 7, "output_tokens": 1}})).into_response()
}

async fn anthropic_models(State(seen): State<Shared>, RawQuery(query): RawQuery) -> Json<Value> {
    record(&seen, "anthropic models", json!(query));
    Json(json!({"data": [
        {"type": "model", "id": "claude-sonnet-5-5", "display_name": "Claude Sonnet 5.5", "created_at": "2026-09-01T00:00:00Z"},
        {"type": "model", "id": "claude-haiku-5-5", "display_name": "Claude Haiku 5.5", "created_at": "2026-09-01T00:00:00Z"},
    ], "has_more": false, "first_id": "claude-sonnet-5-5", "last_id": "claude-haiku-5-5"}))
}

fn anthropic(seen: &Shared) -> Router {
    let router = Router::new()
        .route("/v1/models", get(anthropic_models))
        .route("/v1/messages", post(messages))
        .with_state(seen.clone());
    guarded(router, seen, Style::Anthropic)
}

// --- Deepgram --------------------------------------------------------------------------------

fn pairs(query: &Option<String>) -> Vec<(String, String)> {
    url::form_urlencoded::parse(query.as_deref().unwrap_or_default().as_bytes())
        .into_owned()
        .collect()
}

async fn listen(State(seen): State<Shared>, RawQuery(query): RawQuery, headers: HeaderMap, body: Bytes) -> Response {
    let query = pairs(&query);
    record(&seen, "deepgram listen", json!({
        "query": query, "content_type": headers["content-type"].to_str().unwrap(), "audio_len": body.len()
    }));
    if query.iter().any(|(k, v)| k == "model" && v == "bad") {
        return (StatusCode::BAD_REQUEST, Json(json!({"err_code": "Bad Request",
            "err_msg": "No such model/language/tier combination found.", "request_id": "r2"}))).into_response();
    }
    Json(json!({"metadata": {"duration": 1.25}, "results": {"channels": [{
        "detected_language": "en",
        "alternatives": [{"transcript": "hello world", "confidence": 0.9, "words": [{"word": "hello"}]}]
    }]}})).into_response()
}

async fn speak(State(seen): State<Shared>, RawQuery(query): RawQuery, Json(body): Json<Value>) -> Response {
    let query = pairs(&query);
    record(&seen, "deepgram speak", json!({"query": query, "body": body}));
    if query.iter().any(|(k, v)| k == "model" && v == "bad") {
        return (StatusCode::BAD_REQUEST, Json(json!({"category": "INVALID_QUERY_PARAMETER",
            "message": "No such model.", "request_id": "r3"}))).into_response();
    }
    ([("content-type", "audio/mpeg")], vec![9u8; 4]).into_response()
}

async fn listen_live(State(seen): State<Shared>, RawQuery(query): RawQuery, ws: WebSocketUpgrade) -> Response {
    record(&seen, "deepgram live_connect", json!(pairs(&query)));
    ws.on_upgrade(move |socket| deepgram_live(socket, seen))
}

async fn deepgram_live(mut socket: WebSocket, seen: Shared) {
    let results = |text: &str, is_final: bool, from_finalize: bool| {
        WsMessage::Text(json!({"type": "Results", "is_final": is_final, "speech_final": false,
            "from_finalize": from_finalize, "channel": {"alternatives": [{"transcript": text}]}}).to_string().into())
    };
    let mut audio = 0;
    while let Some(Ok(message)) = socket.recv().await {
        match message {
            WsMessage::Binary(bytes) => {
                audio += bytes.len();
                socket.send(results("hel", false, false)).await.unwrap();
                socket.send(results("hello", true, false)).await.unwrap();
            }
            WsMessage::Text(text) => {
                let event: Value = serde_json::from_str(text.as_str()).unwrap();
                match event["type"].as_str() {
                    Some("Finalize") => socket.send(results("world", true, true)).await.unwrap(),
                    Some("CloseStream") => {
                        record(&seen, "deepgram live_closed", json!({"audio": audio}));
                        let _ = socket.send(WsMessage::Close(None)).await;
                        return;
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

async fn deepgram_models() -> Json<Value> {
    Json(json!({
        "stt": [
            {"name": "nova-3", "canonical_name": "nova-3", "architecture": "nova-3", "languages": ["en"],
             "version": "2025-01-01.0", "uuid": "u1", "batch": true, "streaming": true, "formatted_output": true},
            {"name": "nova-3", "canonical_name": "nova-3", "architecture": "nova-3", "languages": ["pl"],
             "version": "2025-02-01.0", "uuid": "u2", "batch": true, "streaming": true, "formatted_output": true},
        ],
        "tts": [{"name": "thalia", "canonical_name": "aura-2-thalia-en", "architecture": "aura-2",
                 "languages": ["en"], "version": "2025-01-01.0", "uuid": "u3", "metadata": {"accent": "American"}}],
    }))
}

fn deepgram(seen: &Shared) -> Router {
    let router = Router::new()
        .route("/v1/models", get(deepgram_models))
        .route("/v1/projects", get(|| async { Json(json!({"projects": []})) }))
        .route("/v1/listen", post(listen).get(listen_live))
        .route("/v1/speak", post(speak))
        .with_state(seen.clone());
    guarded(router, seen, Style::Deepgram)
}

// --- STT Server ------------------------------------------------------------------------------

async fn stt_server_models() -> Json<Value> {
    let row = |id: &str, kind: &str| json!({"id": id, "object": "model", "owned_by": "local", "type": kind,
        "provider": "stt-server", "capabilities": {"streaming": {"status": "supported"}}});
    Json(json!({"object": "list", "data": [row("parakeet", "speech"), row("qwen3-4b", "language")]}))
}

// --- Harness ---------------------------------------------------------------------------------

struct StandIn {
    address: String,
    seen: Shared,
}

impl StandIn {
    fn client(&self, provider: Provider, keys: &Keys) -> Client {
        Client::cloud_at(provider, &format!("{}/{}/", self.address, provider.id()), keys.clone()).unwrap()
    }

    /// A client for the STT Server stand-in beside the providers.
    fn stt_server(&self) -> Client {
        Client::new(&format!("{}/stt/", self.address), None).unwrap()
    }

    /// A client whose provider already has the good key.
    fn keyed(&self, provider: Provider) -> Client {
        let keys = Keys::in_memory();
        keys.put(provider, ApiKey::new(KEY).unwrap()).unwrap();
        self.client(provider, &keys)
    }
}

async fn stand_in() -> StandIn {
    let seen = Shared::default();
    let app = Router::new()
        .nest("/openai", openai_like("openai", &seen))
        .nest("/groq", openai_like("groq", &seen))
        .nest("/anthropic", anthropic(&seen))
        .nest("/deepgram", deepgram(&seen))
        .route("/stt/v1/models", get(stt_server_models));
    StandIn { address: serve(app).await, seen }
}

fn audio() -> TranscriptionRequest {
    TranscriptionRequest::new(vec![0u8; 320], "clip.wav")
}

fn unsupported(err: Error) -> (Provider, String) {
    match err {
        Error::Unsupported { provider, task } => (provider, task),
        other => panic!("expected Unsupported, got {other:?}"),
    }
}

// --- Tests -----------------------------------------------------------------------------------

#[tokio::test]
async fn a_key_added_once_is_used_by_every_call_to_that_provider() {
    let server = stand_in().await;
    let keys = Keys::in_memory();
    let openai = server.client(Provider::OpenAi, &keys);
    let hello = ChatRequest::new("gpt", vec![Message::user("hi")]);

    assert!(matches!(openai.chat(&hello).await.unwrap_err(), Error::NoKey(Provider::OpenAi)));

    let refused = openai.add_key("wrong-key-9999").await.unwrap_err();
    assert!(refused.is_key_rejected());
    assert_eq!(refused.code(), Some("invalid_api_key"));
    assert!(!refused.to_string().contains("wrong-key"), "the key is taken out: {refused}");
    assert!(keys.get(Provider::OpenAi).unwrap().is_none(), "a refused key is not kept");

    let status = openai.add_key(KEY).await.unwrap();
    assert_eq!((status.provider, status.last4.as_str()), (Provider::OpenAi, "1234"));

    assert_eq!(openai.chat(&hello).await.unwrap().text(), "Hello");
    assert_eq!(openai.chat_stream(&hello).await.unwrap().collect_text().await.unwrap(), "Hello");
    assert_eq!(openai.transcribe(&audio().model("whisper-1")).await.unwrap().text, "hello world");
    assert_eq!(openai.translate(&audio().model("whisper-1")).await.unwrap().text, "hello");
    let speech = SpeechRequest::new("gpt-4o-mini-tts", "Hi").voice("alloy");
    assert_eq!(openai.speech(&speech).await.unwrap().audio, vec![1, 2, 3]);
    let realtime = LiveConfig { model: Some("gpt-4o-transcribe".into()), sample_rate: 24_000, ..Default::default() };
    let mut live = openai.live(&realtime).await.unwrap();
    live.send_audio(&[0u8; 480]).await.unwrap();
    assert_eq!(live.finish().await.unwrap(), "Hello");
    live.close().await.unwrap();

    // A client made later with the same keys has the key too; another provider's has none.
    let later = server.client(Provider::OpenAi, &keys);
    assert_eq!(later.chat(&hello).await.unwrap().text(), "Hello");
    let groq = server.client(Provider::Groq, &keys);
    assert!(matches!(groq.chat(&hello).await.unwrap_err(), Error::NoKey(Provider::Groq)));

    let seen = server.seen.lock().unwrap();
    let openai_calls: Vec<_> = seen.keys.iter().filter(|(path, _)| path != "/v1/models").collect();
    assert_eq!(openai_calls.len(), 7, "{openai_calls:?}");
    assert!(openai_calls.iter().all(|(_, key)| key == KEY), "{openai_calls:?}");
}

#[tokio::test]
async fn openai_chat_whole_streamed_tools_schema_and_errors() {
    let server = stand_in().await;
    let openai = server.keyed(Provider::OpenAi);
    let request = ChatRequest::new("gpt", vec![Message::system("Be brief."), Message::user("hi")])
        .keep_alive(KeepAlive::text("30m"))
        .max_tokens(50)
        .json_schema("answer", json!({"type": "object"}));
    openai.chat(&request).await.unwrap();
    let sent = last(&server.seen, "openai chat");
    assert!(sent.get("keep_alive").is_none(), "warming is STT Server's");
    assert_eq!(sent["max_completion_tokens"], 50);
    assert_eq!(sent["response_format"]["json_schema"]["name"], "answer");
    assert_eq!(sent["messages"][0]["role"], "system");

    let with_tools = ChatRequest::new("gpt", vec![Message::user("find x")])
        .tools(json!([{"type": "function", "function": {"name": "lookup", "parameters": {"type": "object"}}}]));
    let answer = openai.chat(&with_tools).await.unwrap();
    assert_eq!(answer.tool_calls()[0].function.name, "lookup");

    let mut stream = openai.chat_stream(&request).await.unwrap();
    let mut text = String::new();
    let mut usage = None;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.unwrap();
        text.push_str(chunk.text());
        usage = chunk.usage.or(usage);
    }
    assert_eq!(text, "Hello");
    assert_eq!(usage.unwrap().total_tokens, 5);
    assert_eq!(last(&server.seen, "openai chat")["stream_options"]["include_usage"], true);

    let missing = openai.chat(&ChatRequest::new("missing", vec![Message::user("hi")])).await.unwrap_err();
    assert_eq!((missing.status(), missing.code()), (Some(404), Some("model_not_found")));
    assert!(!missing.is_busy());
}

#[tokio::test]
async fn openai_audio_speech_and_live() {
    let server = stand_in().await;
    let openai = server.keyed(Provider::OpenAi);
    let mut request = audio().model("gpt-4o-transcribe").language("pl").prompt("Stanzo").keep_alive("5m");
    request.boost = vec!["Stanzo".into()];
    request.priority = Some("interactive".into());
    openai.transcribe(&request).await.unwrap();
    let form = last(&server.seen, "openai transcribe");
    assert_eq!(form["model"], "gpt-4o-transcribe");
    assert_eq!(form["language"], "pl");
    assert_eq!(form["prompt"], "Stanzo");
    assert_eq!(form["file_name"], "clip.wav");
    for server_only in ["keep_alive", "boost[]", "priority"] {
        assert!(form.get(server_only).is_none(), "{server_only} is STT Server's");
    }

    let speech = SpeechRequest::new("gpt-4o-mini-tts", "Read me").voice("alloy").response_format("mp3").keep_alive("1m");
    let audio_out = openai.speech(&speech).await.unwrap();
    assert_eq!(audio_out.content_type, "audio/mpeg");
    let sent = last(&server.seen, "openai speech");
    assert_eq!(sent, json!({"model": "gpt-4o-mini-tts", "input": "Read me", "voice": "alloy", "response_format": "mp3"}));
    let words = openai.speech(&SpeechRequest::new("gateway", "x")).await.unwrap_err();
    assert!(matches!(words, Error::Protocol(_)), "words are never audio: {words:?}");

    for (wrong, why) in [
        (LiveConfig { sample_rate: 24_000, ..Default::default() }, "no model"),
        (LiveConfig { model: Some("gpt-4o-transcribe".into()), ..Default::default() }, "16000 Hz"),
    ] {
        let err = openai.live(&wrong).await.unwrap_err();
        assert!(matches!(err, Error::InvalidRequest(_)), "{why}: {err:?}");
    }
    let config = LiveConfig { model: Some("gpt-4o-transcribe".into()), language: Some("en".into()), sample_rate: 24_000, ..Default::default() };
    let mut live = openai.live(&config).await.unwrap();
    assert_eq!(last(&server.seen, "openai live_connect"), json!("intent=transcription"));
    let update = last(&server.seen, "openai live_update");
    assert_eq!(update["session"]["audio"]["input"]["format"]["rate"], 24000);
    assert_eq!(update["session"]["audio"]["input"]["transcription"]["model"], "gpt-4o-transcribe");
    live.send_audio(&[0u8; 480]).await.unwrap();
    let first = live.next_event().await.unwrap().unwrap();
    assert!(matches!(first, LiveEvent::Partial { ref committed, revision: 1, .. } if committed == "Hel"));
    let second = live.next_event().await.unwrap().unwrap();
    assert!(matches!(second, LiveEvent::Partial { ref committed, revision: 2, .. } if committed == "Hello"));
    assert_eq!(live.finish().await.unwrap(), "Hello");
    live.close().await.unwrap();
}

#[tokio::test]
async fn groq_chat_audio_speech_and_errors() {
    let server = stand_in().await;
    let groq = server.keyed(Provider::Groq);
    assert_eq!(groq.address().path(), format!("/{}/", Provider::Groq.id()));
    assert_eq!(groq.chat(&ChatRequest::new("llama", vec![Message::user("hi")])).await.unwrap().text(), "Hello");
    assert_eq!(last(&server.seen, "groq chat")["model"], "llama");
    groq.transcribe(&audio().model("whisper-large-v3-turbo")).await.unwrap();
    assert_eq!(last(&server.seen, "groq transcribe")["model"], "whisper-large-v3-turbo");
    groq.translate(&audio().model("whisper-large-v3")).await.unwrap();
    assert_eq!(last(&server.seen, "groq translate")["model"], "whisper-large-v3");
    groq.speech(&SpeechRequest::new("playai-tts", "Hi").voice("Fritz-PlayAI").response_format("wav")).await.unwrap();
    assert_eq!(last(&server.seen, "groq speech")["voice"], "Fritz-PlayAI");

    let busy = groq.chat(&ChatRequest::new("busy", vec![Message::user("hi")])).await.unwrap_err();
    assert_eq!(busy.status(), Some(429));
    assert!(busy.is_busy());
    let (provider, task) = unsupported(groq.live(&LiveConfig::default()).await.unwrap_err());
    assert_eq!((provider, task.as_str()), (Provider::Groq, "live transcription"));
}

#[tokio::test]
async fn anthropic_chat_whole_streamed_and_errors() {
    let server = stand_in().await;
    let keys = Keys::in_memory();
    let claude = server.client(Provider::Anthropic, &keys);
    let refused = claude.add_key("not-the-key-0000").await.unwrap_err();
    assert!(refused.is_key_rejected());
    assert_eq!(refused.code(), Some("authentication_error"));
    claude.add_key(KEY).await.unwrap();

    let request = ChatRequest::new("claude-sonnet", vec![Message::system("Be brief."), Message::user("hi")])
        .max_tokens(100)
        .temperature(0.2);
    let answer = claude.chat(&request).await.unwrap();
    assert_eq!(answer.text(), "Hello");
    assert_eq!(answer.choices[0].finish_reason.as_deref(), Some("stop"));
    assert_eq!(answer.usage.as_ref().unwrap().prompt_tokens, 7);
    let sent = last(&server.seen, "anthropic messages");
    assert_eq!(sent["system"], json!([{"type": "text", "text": "Be brief."}]));
    assert_eq!(sent["messages"], json!([{"role": "user", "content": [{"type": "text", "text": "hi"}]}]));
    assert_eq!(sent["max_tokens"], 100);

    let with_tools = request.clone().tools(json!([{"type": "function",
        "function": {"name": "lookup", "description": "Looks up", "parameters": {"type": "object"}}}]));
    let answer = claude.chat(&with_tools).await.unwrap();
    assert_eq!(answer.text(), "Looking.");
    assert_eq!(answer.tool_calls()[0].id, "toolu_1");
    assert_eq!(answer.tool_calls()[0].function.arguments, "{\"q\":\"x\"}");
    assert_eq!(answer.choices[0].finish_reason.as_deref(), Some("tool_calls"));
    assert_eq!(last(&server.seen, "anthropic messages")["tools"][0]["name"], "lookup");

    let mut stream = claude.chat_stream(&request).await.unwrap();
    let mut text = String::new();
    let mut finish = None;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.unwrap();
        text.push_str(chunk.text());
        finish = chunk.choices.first().and_then(|c| c.finish_reason.clone()).or(finish);
    }
    assert_eq!((text.as_str(), finish.as_deref()), ("Hello", Some("stop")));
    assert_eq!(last(&server.seen, "anthropic messages")["stream"], true);

    let missing = claude.chat(&ChatRequest::new("missing", vec![Message::user("hi")])).await.unwrap_err();
    assert_eq!((missing.status(), missing.code()), (Some(404), Some("not_found_error")));
    let mut overloaded = claude.chat_stream(&ChatRequest::new("overloaded", vec![Message::user("hi")])).await.unwrap();
    overloaded.next().await.unwrap().unwrap();
    let mid_stream = overloaded.next().await.unwrap().unwrap_err();
    assert!(mid_stream.is_busy(), "{mid_stream:?}");

    let (provider, task) = unsupported(claude.transcribe(&audio()).await.unwrap_err());
    assert_eq!((provider, task.as_str()), (Provider::Anthropic, "transcription"));
    unsupported(claude.speech(&SpeechRequest::new("x", "y")).await.unwrap_err());
}

#[tokio::test]
async fn deepgram_transcription_speech_live_and_errors() {
    let server = stand_in().await;
    let keys = Keys::in_memory();
    let deepgram = server.client(Provider::Deepgram, &keys);
    assert_eq!(deepgram.add_key("wrong-key-0000").await.unwrap_err().code(), Some("INVALID_AUTH"));
    deepgram.add_key(KEY).await.unwrap();

    let mut request = audio().model("nova-3");
    request.boost = vec!["Stanzo".into(), "Deepgram".into()];
    let text = deepgram.transcribe(&request).await.unwrap();
    assert_eq!((text.text.as_str(), text.language.as_deref(), text.duration), ("hello world", Some("en"), Some(1.25)));
    assert_eq!(text.words.unwrap()[0]["word"], "hello");
    let sent = last(&server.seen, "deepgram listen");
    assert_eq!(sent["content_type"], "audio/wav");
    assert_eq!(sent["audio_len"], 320);
    let query = sent["query"].to_string();
    for pair in [r#"["model","nova-3"]"#, r#"["smart_format","true"]"#, r#"["detect_language","true"]"#,
                 r#"["keyterm","Stanzo"]"#, r#"["keyterm","Deepgram"]"#] {
        assert!(query.contains(pair), "{pair} in {query}");
    }
    let mut older = audio().model("nova-2").language("pl");
    older.boost = vec!["Stanzo".into()];
    deepgram.transcribe(&older).await.unwrap();
    let query = last(&server.seen, "deepgram listen")["query"].to_string();
    assert!(query.contains(r#"["language","pl"]"#) && query.contains(r#"["keywords","Stanzo"]"#), "{query}");

    let bad = deepgram.transcribe(&audio().model("bad")).await.unwrap_err();
    assert_eq!((bad.status(), bad.code()), (Some(400), Some("Bad Request")));
    assert!(bad.to_string().contains("No such model/language/tier"));

    let speech = deepgram.speech(&SpeechRequest::new("aura-2-thalia-en", "Read me").response_format("wav")).await.unwrap();
    assert_eq!(speech.audio, vec![9; 4]);
    let sent = last(&server.seen, "deepgram speak");
    assert_eq!(sent["body"], json!({"text": "Read me"}));
    assert_eq!(sent["query"], json!([["model", "aura-2-thalia-en"], ["encoding", "linear16"], ["container", "wav"]]));
    let bad = deepgram.speech(&SpeechRequest::new("bad", "x")).await.unwrap_err();
    assert_eq!(bad.code(), Some("INVALID_QUERY_PARAMETER"));

    let mut live = deepgram.live(&LiveConfig { model: Some("nova-3".into()), ..Default::default() }).await.unwrap();
    let connect = last(&server.seen, "deepgram live_connect").to_string();
    assert!(connect.contains(r#"["encoding","linear16"]"#) && connect.contains(r#"["sample_rate","16000"]"#), "{connect}");
    assert_eq!(live.finish().await.unwrap(), "", "nothing sent, nothing to wait for");
    live.send_audio(&[0u8; 3200]).await.unwrap(); // 0.1 s at 16 kHz
    assert!(matches!(live.next_event().await.unwrap().unwrap(), LiveEvent::Partial { ref tentative, .. } if tentative == "hel"));
    assert!(matches!(live.next_event().await.unwrap().unwrap(), LiveEvent::Partial { ref committed, .. } if committed == "hello"));
    assert_eq!(live.finish().await.unwrap(), "hello world");
    unsupported(live.clear().await.unwrap_err());
    live.close().await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert_eq!(last(&server.seen, "deepgram live_closed")["audio"], 3200);

    let (provider, task) = unsupported(deepgram.chat(&ChatRequest::new("x", vec![])).await.unwrap_err());
    assert_eq!((provider, task.as_str()), (Provider::Deepgram, "chat"));
    unsupported(deepgram.translate(&audio()).await.unwrap_err());
}

#[tokio::test]
async fn a_live_socket_refuses_a_wrong_key_at_the_handshake() {
    let server = stand_in().await;
    let keys = Keys::in_memory();
    keys.put(Provider::Deepgram, ApiKey::new("stale-key-0000").unwrap()).unwrap();
    let err = server.client(Provider::Deepgram, &keys).live(&LiveConfig::default()).await.unwrap_err();
    assert!(err.is_key_rejected(), "{err:?}");
    assert_eq!(err.code(), Some("INVALID_AUTH"));
}

#[tokio::test]
async fn stt_server_calls_are_not_sent_to_a_cloud_provider() {
    let server = stand_in().await;
    let openai = server.keyed(Provider::OpenAi);
    let (provider, task) = unsupported(openai.warm("gpt", None).await.unwrap_err());
    assert_eq!(provider, Provider::OpenAi);
    assert!(task.contains("/models/manage/gpt/load"), "{task}");
    unsupported(openai.model("gpt").await.unwrap_err());
    unsupported(openai.health().await.unwrap_err());
    let stt_server = Client::new(&server.address, None).unwrap();
    assert!(matches!(stt_server.add_key(KEY).await.unwrap_err(), Error::InvalidKey(_)));
    assert_eq!(stt_server.provider(), None);
    let calls = &server.seen.lock().unwrap().keys;
    assert!(calls.is_empty(), "nothing reached the stand-in: {calls:?}");
}

#[tokio::test]
async fn each_providers_live_model_list_with_what_each_can_do() {
    let server = stand_in().await;
    let listed = |models: Vec<stt_sdk::Model>| -> Vec<(String, Vec<Task>)> {
        models.into_iter().map(|m| (m.id.clone(), m.tasks())).collect()
    };
    let openai = server.keyed(Provider::OpenAi).models().await.unwrap();
    assert!(openai.iter().all(|m| m.provider() == Some(Provider::OpenAi)));
    assert_eq!(listed(openai), [
        ("gpt-5".into(), vec![Task::Chat]),
        ("whisper-1".into(), vec![Task::Transcription, Task::Translation, Task::Live]),
        ("gpt-4o-mini-tts".into(), vec![Task::Speech]),
        ("text-embedding-3-small".into(), vec![]),
    ]);
    assert_eq!(listed(server.keyed(Provider::Groq).models().await.unwrap()), [
        ("llama-3.3-70b-versatile".into(), vec![Task::Chat]),
        ("whisper-large-v3-turbo".into(), vec![Task::Transcription]),
    ]);
    let anthropic = server.keyed(Provider::Anthropic).models().await.unwrap();
    assert_eq!(anthropic[0].name.as_deref(), Some("Claude Sonnet 5.5"));
    assert_eq!(listed(anthropic), [
        ("claude-sonnet-5-5".into(), vec![Task::Chat]),
        ("claude-haiku-5-5".into(), vec![Task::Chat]),
    ]);
    assert_eq!(last(&server.seen, "anthropic models"), json!("limit=1000"));
    let deepgram = server.keyed(Provider::Deepgram).models().await.unwrap();
    assert_eq!(deepgram[0].languages, ["en", "pl"]);
    assert_eq!(listed(deepgram), [
        ("nova-3".into(), vec![Task::Transcription, Task::Live]),
        ("aura-2-thalia-en".into(), vec![Task::Speech]),
    ]);
    let keyless = server.client(Provider::OpenAi, &Keys::in_memory());
    assert!(matches!(keyless.models().await.unwrap_err(), Error::NoKey(Provider::OpenAi)));
    let keys = &server.seen.lock().unwrap().keys;
    assert!(keys.iter().all(|(_, key)| key == KEY), "every list call carried the key: {keys:?}");
}

#[tokio::test]
async fn the_master_list_holds_the_picks_of_each_provider_with_a_key_and_stt_servers_models() {
    let server = stand_in().await;
    let dir = std::env::temp_dir().join(format!("stt-sdk-master-list-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let keys = Keys::in_memory();
    let catalog = Catalog::new(keys.clone(), dir.join("picks.json"), Some(server.stt_server()));
    let ids = |list: Vec<stt_sdk::Model>| -> Vec<String> { list.into_iter().map(|m| m.id).collect() };

    // Adding a provider: its key, then its live list to pick from.
    let openai = server.client(Provider::OpenAi, &keys);
    openai.add_key(KEY).await.unwrap();
    let offered = openai.models().await.unwrap();
    let pick = |names: &[&str]| -> Vec<stt_sdk::Model> {
        offered.iter().filter(|m| names.contains(&m.id.as_str())).cloned().collect()
    };
    catalog.pick(Provider::OpenAi, pick(&["gpt-5", "whisper-1"])).unwrap();
    let anthropic = server.client(Provider::Anthropic, &keys);
    anthropic.add_key(KEY).await.unwrap();
    let claude = anthropic.models().await.unwrap();
    catalog.pick(Provider::Anthropic, claude[..1].to_vec()).unwrap();

    let list = catalog.list().await.unwrap();
    assert_eq!(ids(list.clone()), ["parakeet", "qwen3-4b", "gpt-5", "whisper-1", "claude-sonnet-5-5"]);
    let tasks: Vec<_> = list.iter().map(|m| (m.provider(), m.tasks())).collect();
    assert_eq!(tasks, [
        (None, vec![Task::Transcription, Task::Live]),
        (None, vec![Task::Chat]),
        (Some(Provider::OpenAi), vec![Task::Chat]),
        (Some(Provider::OpenAi), vec![Task::Transcription, Task::Translation, Task::Live]),
        (Some(Provider::Anthropic), vec![Task::Chat]),
    ]);

    // A new pick is listed at once.
    catalog.pick(Provider::OpenAi, pick(&["gpt-5", "whisper-1", "gpt-4o-mini-tts"])).unwrap();
    assert!(ids(catalog.list().await.unwrap()).contains(&"gpt-4o-mini-tts".to_owned()));

    // A provider's key removed: its models leave the list; they come back with the key.
    keys.remove(Provider::Anthropic).unwrap();
    assert_eq!(
        ids(catalog.list().await.unwrap()),
        ["parakeet", "qwen3-4b", "gpt-5", "whisper-1", "gpt-4o-mini-tts"]
    );
    keys.put(Provider::Anthropic, ApiKey::new(KEY).unwrap()).unwrap();
    assert!(ids(catalog.list().await.unwrap()).contains(&"claude-sonnet-5-5".to_owned()));

    // The picks live in the file: a catalog made later lists the same.
    let later = Catalog::new(keys, dir.join("picks.json"), None);
    assert_eq!(ids(later.list().await.unwrap()), ["gpt-5", "whisper-1", "gpt-4o-mini-tts", "claude-sonnet-5-5"]);
    let _ = std::fs::remove_dir_all(&dir);
}
