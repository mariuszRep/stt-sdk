//! Every client call against a stand-in STT Server that answers the way the real one does and
//! records what it was sent.

use std::sync::{Arc, Mutex};

use axum::body::Bytes;
use axum::extract::ws::{Message as WsMessage, WebSocket, WebSocketUpgrade};
use axum::extract::{Multipart, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde_json::{json, Value};
use stt_sdk::{
    ChatRequest, Client, DiarizationRequest, Error, KeepAlive, KnownSpeaker, LiveConfig, LiveEvent,
    Message, ModelKind, ModelsFolder, OperationState, SpeakerEmbeddingRequest,
    SpeechDetectionRequest, SpeechSegment, TranscriptionRequest,
};

mod common;

use common::{last, model_row, read_form, record, serve, Calls};

const TOKEN: &str = "secret";

#[derive(Default)]
struct Seen {
    calls: Vec<(String, Value)>,
    polls: u32,
    folder: String,
}

type Shared = Arc<Mutex<Seen>>;

impl Calls for Seen {
    fn calls(&mut self) -> &mut Vec<(String, Value)> {
        &mut self.calls
    }
}

fn refused(status: StatusCode, code: &str, message: &str) -> Response {
    (status, Json(json!({"error": {"code": code, "message": message, "details": null}})))
        .into_response()
}

fn authorized(headers: &HeaderMap) -> bool {
    headers.get("authorization").and_then(|v| v.to_str().ok()) == Some(&format!("Bearer {TOKEN}"))
}

async fn guard(headers: HeaderMap, request: axum::extract::Request, next: axum::middleware::Next) -> Response {
    if request.uri().path() == "/health" || authorized(&headers) {
        next.run(request).await
    } else {
        refused(StatusCode::UNAUTHORIZED, "unauthorized", "missing or wrong token")
    }
}

async fn models() -> Json<Value> {
    Json(json!({"object": "list", "data": [
        model_row("whisper-small", "speech", true),
        model_row("qwen3-4b", "language", false),
        model_row("nomic-embed", "embedding", false),
    ]}))
}

async fn model(Path(id): Path<String>) -> Response {
    if id == "missing" {
        return refused(StatusCode::NOT_FOUND, "model_not_found", "no such model");
    }
    Json(model_row(&id, "language", false)).into_response()
}

async fn load(State(seen): State<Shared>, Path(id): Path<String>, body: Bytes) -> Response {
    let body: Value = if body.is_empty() { json!({}) } else { serde_json::from_slice(&body).unwrap() };
    record(&seen, "load", json!({"id": id, "body": body}));
    if body["keep_alive"] == "soon" {
        return refused(StatusCode::BAD_REQUEST, "invalid_keep_alive", "not a duration");
    }
    let keep = match &body["keep_alive"] {
        Value::String(s) if s == "30m" => json!("1800s"),
        Value::Null => Value::Null,
        other => other.clone(),
    };
    (StatusCode::ACCEPTED, Json(json!({
        "model": id, "kind": "language", "state": "loading", "loaded": false, "keep_alive": keep
    }))).into_response()
}

async fn unload_one(State(seen): State<Shared>, Path(id): Path<String>) -> Json<Value> {
    record(&seen, "unload", json!({"id": id}));
    Json(json!({"model": id, "unloaded": id == "qwen3-4b", "loaded": false}))
}

async fn unload_speech(State(seen): State<Shared>) -> Json<Value> {
    record(&seen, "unload_speech", json!({}));
    Json(json!({"unloaded": true, "loaded": false}))
}

async fn loaded() -> Json<Value> {
    Json(json!({"object": "list", "data": [
        {"model": "qwen3-4b", "kind": "language", "pinned": false, "keep_alive": "1800s"}
    ], "default_keep_alive": "300s"}))
}

async fn chat(State(seen): State<Shared>, Json(body): Json<Value>) -> Response {
    record(&seen, "chat", body.clone());
    if body["model"] == "busy" {
        return refused(StatusCode::CONFLICT, "model_loading", "the model is loading");
    }
    if body["stream"] == true {
        let pieces = ["Hel", "lo"];
        let mut text = String::from(": keep-alive comment\n\n");
        text.push_str(&format!(
            "data: {}\n\n",
            json!({"id": "c1", "model": body["model"], "choices": [{"index": 0, "delta": {"role": "assistant"}}]})
        ));
        for piece in pieces {
            text.push_str(&format!(
                "data: {}\r\n\r\n",
                json!({"id": "c1", "model": body["model"], "choices": [{"index": 0, "delta": {"content": piece}}]})
            ));
        }
        text.push_str(&format!(
            "data: {}\n\ndata: [DONE]\n\n",
            json!({"id": "c1", "choices": [], "usage": {"prompt_tokens": 3, "completion_tokens": 2, "total_tokens": 5}})
        ));
        return ([("content-type", "text/event-stream")], text).into_response();
    }
    let message = if body.get("tools").is_some() {
        json!({"role": "assistant", "content": null, "tool_calls": [
            {"id": "t1", "type": "function", "function": {"name": "lookup", "arguments": "{\"q\":\"x\"}"}}
        ]})
    } else if body.get("response_format").is_some() {
        json!({"role": "assistant", "content": "{\"answer\":42}"})
    } else {
        json!({"role": "assistant", "content": "Hello"})
    };
    Json(json!({
        "id": "c1", "object": "chat.completion", "model": body["model"],
        "choices": [{"index": 0, "message": message, "finish_reason": "stop"}],
        "usage": {"prompt_tokens": 3, "completion_tokens": 1, "total_tokens": 4}
    })).into_response()
}

async fn transcriptions(State(seen): State<Shared>, form: Multipart) -> Response {
    let fields = read_form(form).await;
    record(&seen, "transcribe", fields.clone());
    if fields["response_format"] == "text" {
        return "plain words".into_response();
    }
    Json(json!({"text": "hello world", "language": "en", "duration": 1.5, "segments": []})).into_response()
}

async fn translations(State(seen): State<Shared>, form: Multipart) -> Json<Value> {
    let fields = read_form(form).await;
    record(&seen, "translate", fields);
    Json(json!({"text": "cześć"}))
}

async fn health() -> Json<Value> {
    Json(json!({"status": "ok", "service": "stt-server", "version": "9.9.9", "api_level": 3,
                "default_model": "whisper-small", "loaded_model": null}))
}

async fn readiness(State(seen): State<Shared>) -> Response {
    let first = {
        let mut s = seen.lock().unwrap();
        s.polls += 1;
        s.polls == 1
    };
    if first {
        (StatusCode::SERVICE_UNAVAILABLE, Json(json!({
            "status": "not_ready", "reason": "loading model", "model": "whisper-small", "elapsed_ms": 1200
        }))).into_response()
    } else {
        Json(json!({"status": "ready", "model": "whisper-small", "loaded_model": "whisper-small"})).into_response()
    }
}

async fn managed() -> Json<Value> {
    Json(json!({"object": "list", "data": [
        {"id": "whisper-small", "name": "Whisper small", "downloaded": true, "default": true, "size_bytes": 100},
        {"id": "whisper-large", "name": "Whisper large", "downloaded": false, "default": false}
    ]}))
}

async fn recommendations() -> Json<Value> {
    Json(json!({"object": "list", "data": [{"id": "whisper-small", "name": "Whisper small", "recommended_rank": 1}]}))
}

async fn started(State(seen): State<Shared>, Path(id): Path<String>) -> Json<Value> {
    record(&seen, "started", json!({"id": id}));
    seen.lock().unwrap().polls = 0;
    Json(json!({"operation_id": format!("op-{id}"), "state": "queued"}))
}

async fn refresh(State(seen): State<Shared>) -> Json<Value> {
    record(&seen, "refresh", json!({}));
    Json(json!({"operation_id": "op-refresh", "state": "queued"}))
}

async fn operation(State(seen): State<Shared>, Path(id): Path<String>) -> Json<Value> {
    let polls = {
        let mut s = seen.lock().unwrap();
        s.polls += 1;
        s.polls
    };
    if id == "op-bad" {
        return Json(json!({"operation_id": id, "state": "failed", "error": "checksum mismatch", "error_code": "checksum_mismatch"}));
    }
    let state = if polls < 2 { "running" } else { "completed" };
    Json(json!({"operation_id": id, "state": state, "progress_bytes": polls * 50, "total_bytes": 100}))
}

async fn cancel(State(seen): State<Shared>, Path(id): Path<String>) -> Json<Value> {
    record(&seen, "cancel", json!({"id": id}));
    Json(json!({"operation_id": id, "state": "cancelled"}))
}

async fn remove(State(seen): State<Shared>, Path(id): Path<String>) -> Json<Value> {
    record(&seen, "remove", json!({"id": id}));
    Json(json!({"removed": true, "file_deleted": true}))
}

async fn get_default() -> Json<Value> {
    Json(json!({"model": "whisper-small", "effective_capabilities": null}))
}

async fn clear_default(State(seen): State<Shared>) -> Json<Value> {
    record(&seen, "clear_default", json!({}));
    Json(json!({"model": null}))
}

async fn set_default(State(seen): State<Shared>, Path(id): Path<String>) -> Response {
    record(&seen, "set_default", json!({"id": id}));
    if id == "unverified" {
        return refused(StatusCode::CONFLICT, "needs_verification", "verify it first");
    }
    Json(json!({"model": id, "backend": {"observed_backend": "cpu"}})).into_response()
}

fn config_of(seen: &Shared) -> Value {
    let folder = seen.lock().unwrap().folder.clone();
    json!({"user_models_dir": if folder.is_empty() { "default".to_owned() } else { folder },
           "keep_alive": "300s", "network_mode": "local", "max_audio_bytes": 1})
}

async fn get_config(State(seen): State<Shared>) -> Json<Value> {
    Json(config_of(&seen))
}

async fn patch_config(State(seen): State<Shared>, Json(patch): Json<Value>) -> Response {
    record(&seen, "patch_config", patch.clone());
    if let Some(dir) = patch["user_models_dir"].as_str() {
        if dir.starts_with("relative") {
            return refused(StatusCode::BAD_REQUEST, "invalid_user_models_dir", "must be absolute");
        }
        seen.lock().unwrap().folder = dir.to_owned();
    }
    Json(config_of(&seen)).into_response()
}

async fn system() -> Json<Value> {
    Json(json!({"server": {"version": "9.9.9"}, "memory": {"total_bytes": 1},
                "speaker_embedding": {"model": "wespeaker-resnet34", "dim": 3}}))
}

async fn shutdown(State(seen): State<Shared>) -> Json<Value> {
    record(&seen, "shutdown", json!({}));
    Json(json!({"status": "stopping"}))
}

async fn vad(State(seen): State<Shared>, form: Multipart) -> Json<Value> {
    record(&seen, "vad", read_form(form).await);
    Json(json!({"duration": 4.0, "speech_seconds": 3.0, "speech_ratio": 0.75,
                "segments": [{"start": 0.5, "end": 2.0}, {"start": 2.5, "end": 4.0}]}))
}

/// Base64 of little-endian `f32` bytes, as the server sends a fingerprint.
fn base64_floats(values: &[f32]) -> String {
    use base64::Engine;
    let bytes: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

async fn embeddings(State(seen): State<Shared>, form: Multipart) -> Json<Value> {
    record(&seen, "embeddings", read_form(form).await);
    Json(json!({"model": "wespeaker-resnet34", "dim": 3, "duration": 4.0, "segments": [
        {"start": 0.5, "end": 2.0, "embedding": base64_floats(&[0.6, 0.8, 0.0])},
        {"start": 2.0, "end": 2.3, "embedding": null}
    ]}))
}

async fn diarize(State(seen): State<Shared>, form: Multipart) -> Json<Value> {
    record(&seen, "diarize", read_form(form).await);
    Json(json!({"model": "wespeaker-resnet34", "duration": 4.0, "segments": [
        {"type": "transcript.text.segment", "id": "seg_0", "start": 0.5, "end": 2.0, "speaker": "Ann"},
        {"type": "transcript.text.segment", "id": "seg_1", "start": 2.5, "end": 4.0, "speaker": "A"}
    ]}))
}

#[derive(serde::Deserialize)]
struct LiveQuery {
    intent: Option<String>,
    model: Option<String>,
}

async fn realtime(State(seen): State<Shared>, Query(q): Query<LiveQuery>, ws: WebSocketUpgrade) -> Response {
    record(&seen, "live_connect", json!({"intent": q.intent, "model": q.model}));
    ws.on_upgrade(move |socket| live_session(socket, seen))
}

async fn live_session(mut socket: WebSocket, seen: Shared) {
    let send = |v: Value| WsMessage::Text(v.to_string().into());
    socket.send(send(json!({"type": "transcription_session.created"}))).await.unwrap();
    let mut audio_bytes = 0usize;
    while let Some(Ok(message)) = socket.recv().await {
        let WsMessage::Text(text) = message else { continue };
        let event: Value = serde_json::from_str(text.as_str()).unwrap();
        match event["type"].as_str().unwrap() {
            "transcription_session.update" => {
                record(&seen, "live_update", event.clone());
                socket.send(send(json!({"type": "transcription_session.updated"}))).await.unwrap();
            }
            "input_audio_buffer.append" => {
                use base64::Engine;
                let pcm = base64::engine::general_purpose::STANDARD
                    .decode(event["audio"].as_str().unwrap())
                    .unwrap();
                audio_bytes += pcm.len();
                socket.send(send(json!({
                    "type": "conversation.item.input_audio_transcription.partial",
                    "item_id": "item-1", "committed": "hel", "tentative": "lo", "revision": 1
                }))).await.unwrap();
            }
            "input_audio_buffer.commit" if audio_bytes == 0 => {
                socket.send(send(json!({"type": "error", "error": {
                    "code": "input_audio_buffer_commit_empty", "message": "nothing to commit"}}))).await.unwrap();
            }
            "input_audio_buffer.commit" => {
                socket.send(send(json!({
                    "type": "conversation.item.input_audio_transcription.completed",
                    "item_id": "item-1", "transcript": format!("hello ({audio_bytes} bytes)")
                }))).await.unwrap();
                audio_bytes = 0;
            }
            "input_audio_buffer.clear" => audio_bytes = 0,
            _ => {}
        }
    }
}

async fn stand_in() -> (Client, Shared) {
    let seen: Shared = Arc::default();
    let app = Router::new()
        .route("/health", get(health))
        .route("/readiness", get(readiness))
        .route("/v1/models", get(models))
        .route("/v1/models/{id}", get(model))
        .route("/v1/chat/completions", post(chat))
        .route("/v1/audio/transcriptions", post(transcriptions))
        .route("/v1/audio/translations", post(translations))
        .route("/v1/realtime", get(realtime))
        .route("/v1/audio/vad", post(vad))
        .route("/v1/audio/embeddings", post(embeddings))
        .route("/v1/audio/diarize", post(diarize))
        .route("/v1/local/system", get(system))
        .route("/v1/local/config", get(get_config).patch(patch_config))
        .route("/v1/local/shutdown", post(shutdown))
        .route("/models/manage", get(managed))
        .route("/models/manage/refresh", post(refresh))
        .route("/models/manage/unload", post(unload_speech))
        .route("/models/manage/loaded", get(loaded))
        .route("/models/manage/recommendations", get(recommendations))
        .route("/models/manage/default", get(get_default).delete(clear_default))
        .route("/models/manage/{id}/default", post(set_default))
        .route("/models/manage/{id}", delete(remove))
        .route("/models/manage/{id}/download", post(started))
        .route("/models/manage/{id}/verify", post(started))
        .route("/models/manage/{id}/load", post(load))
        .route("/models/manage/{id}/unload", post(unload_one))
        .route("/models/manage/operations/{id}", get(operation))
        .route("/models/manage/operations/{id}/cancel", post(cancel))
        .layer(axum::middleware::from_fn(guard))
        .with_state(seen.clone());
    let address = serve(app).await;
    (Client::new(&address, Some(TOKEN.into())).unwrap(), seen)
}

#[tokio::test]
async fn models_of_every_kind_with_what_they_can_do() {
    let (client, _) = stand_in().await;
    let models = client.models().await.unwrap();
    let kinds: Vec<_> = models.iter().map(|m| m.kind.unwrap()).collect();
    assert_eq!(kinds, [ModelKind::Speech, ModelKind::Language, ModelKind::Embedding]);
    assert!(models[0].default);
    assert!(models[0].can("streaming"));
    assert!(!models[0].can("translation"));
    assert_eq!(models[0].languages, ["en", "pl"]);
    assert_eq!(models[0].extra["tasks"], json!(["x"]));

    let one = client.model("qwen3-4b").await.unwrap();
    assert_eq!(one.name.as_deref(), Some("QWEN3-4B"));
    let missing = client.model("missing").await.unwrap_err();
    assert_eq!(missing.code(), Some("model_not_found"));
    assert_eq!(missing.status(), Some(404));
}

#[tokio::test]
async fn warm_unload_and_loaded_pass_keep_alive_unchanged() {
    let (client, seen) = stand_in().await;
    let started = client.warm("qwen3-4b", Some(KeepAlive::text("30m"))).await.unwrap();
    assert_eq!(started.state.as_deref(), Some("loading"));
    assert_eq!(started.keep_alive, Some(json!("1800s")));
    assert_eq!(last(&seen, "load"), json!({"id": "qwen3-4b", "body": {"keep_alive": "30m"}}));

    client.warm("qwen3-4b", None).await.unwrap();
    assert_eq!(last(&seen, "load")["body"], json!({}));
    client.warm("qwen3-4b", Some(KeepAlive::forever())).await.unwrap();
    assert_eq!(last(&seen, "load")["body"]["keep_alive"], -1);
    client.warm("qwen3-4b", Some(KeepAlive::unload_now())).await.unwrap();
    assert_eq!(last(&seen, "load")["body"]["keep_alive"], 0);

    let bad = client.warm("qwen3-4b", Some(KeepAlive::text("soon"))).await.unwrap_err();
    assert_eq!(bad.code(), Some("invalid_keep_alive"));

    assert!(client.unload("qwen3-4b").await.unwrap());
    assert!(!client.unload("other model/x").await.unwrap());
    assert_eq!(last(&seen, "unload")["id"], "other model/x");
    client.unload_speech().await.unwrap();
    last(&seen, "unload_speech");

    let loaded = client.loaded().await.unwrap();
    assert_eq!(loaded.data[0].model, "qwen3-4b");
    assert_eq!(loaded.default_keep_alive, Some(json!("300s")));
}

#[tokio::test]
async fn chat_whole_streamed_tools_and_json_schema() {
    let (client, seen) = stand_in().await;
    let request = ChatRequest::new("qwen3-4b", vec![Message::system("Be brief."), Message::user("Hi")])
        .keep_alive(KeepAlive::minutes(30))
        .temperature(0.2)
        .max_tokens(64);
    let answer = client.chat(&request).await.unwrap();
    assert_eq!(answer.text(), "Hello");
    assert_eq!(answer.usage.unwrap().total_tokens, 4);
    let sent = last(&seen, "chat");
    assert_eq!(sent["keep_alive"], "30m");
    assert_eq!(sent["messages"][0]["role"], "system");
    assert_eq!(sent["max_tokens"], 64);
    assert!(sent.get("stream").is_none());

    let mut stream = client.chat_stream(&request).await.unwrap();
    let mut text = String::new();
    let mut usage = None;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.unwrap();
        text.push_str(chunk.text());
        usage = chunk.usage.or(usage);
    }
    assert_eq!(text, "Hello");
    assert_eq!(usage.unwrap().completion_tokens, 2);
    assert_eq!(last(&seen, "chat")["stream"], true);
    assert_eq!(client.chat_stream(&request).await.unwrap().collect_text().await.unwrap(), "Hello");

    let with_tools = ChatRequest::new("qwen3-4b", vec![Message::user("look x up")]).tools(json!([
        {"type": "function", "function": {"name": "lookup", "parameters": {"type": "object"}}}
    ]));
    let answer = client.chat(&with_tools).await.unwrap();
    assert_eq!(answer.tool_calls()[0].function.name, "lookup");
    let follow_up = Message::tool("t1", "found");
    assert_eq!(serde_json::to_value(&follow_up).unwrap()["tool_call_id"], "t1");

    let schema = ChatRequest::new("qwen3-4b", vec![Message::user("answer")])
        .json_schema("answer", json!({"type": "object", "properties": {"answer": {"type": "number"}}}));
    let answer = client.chat(&schema).await.unwrap();
    let parsed: Value = serde_json::from_str(&answer.text()).unwrap();
    assert_eq!(parsed["answer"], 42);
    assert_eq!(last(&seen, "chat")["response_format"]["json_schema"]["name"], "answer");

    let busy = client.chat(&ChatRequest::new("busy", vec![Message::user("x")])).await.unwrap_err();
    assert!(busy.is_busy());
    assert!(client.chat_stream(&ChatRequest::new("busy", vec![])).await.unwrap_err().is_busy());
}

#[tokio::test]
async fn transcription_and_translation() {
    let (client, seen) = stand_in().await;
    let mut request = TranscriptionRequest::new(vec![0u8; 320], "clip.wav")
        .model("whisper-small")
        .language("en")
        .prompt("Stanzo")
        .keep_alive(KeepAlive::seconds(600));
    request.boost = vec!["Stanzo".into(), "Repczyński".into()];
    request.timestamp_granularities = vec!["word".into()];
    let text = client.transcribe(&request).await.unwrap();
    assert_eq!(text.text, "hello world");
    assert_eq!(text.duration, Some(1.5));
    let sent = last(&seen, "transcribe");
    assert_eq!(sent["file_name"], "clip.wav");
    assert_eq!(sent["file_len"], 320);
    assert_eq!(sent["model"], "whisper-small");
    assert_eq!(sent["keep_alive"], "600");
    assert_eq!(sent["boost[]"], json!(["Stanzo", "Repczyński"]));
    assert_eq!(sent["timestamp_granularities[]"], json!(["word"]));
    assert!(sent.get("target_language").is_none());

    let plain = client
        .transcribe(&TranscriptionRequest::new(vec![1, 2], "a.mp3").response_format("text").keep_alive("5m"))
        .await
        .unwrap();
    assert_eq!(plain.text, "plain words");
    assert_eq!(last(&seen, "transcribe")["keep_alive"], "5m");

    let mut translation = TranscriptionRequest::new(vec![1], "a.wav");
    translation.target_language = Some("pl".into());
    assert_eq!(client.translate(&translation).await.unwrap().text, "cześć");
    assert_eq!(last(&seen, "translate")["target_language"], "pl");
}

#[tokio::test]
async fn live_transcription() {
    let (client, seen) = stand_in().await;
    let mut live = client
        .live(&LiveConfig {
            model: Some("whisper-small".into()),
            language: Some("en".into()),
            sample_rate: 24_000,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(last(&seen, "live_connect"), json!({"intent": "transcription", "model": "whisper-small"}));
    let update = last(&seen, "live_update");
    assert_eq!(update["session"]["input_audio_sample_rate"], 24000);
    assert_eq!(update["session"]["input_audio_transcription"]["language"], "en");

    live.send_audio(&[0u8; 640]).await.unwrap();
    match live.next_event().await.unwrap().unwrap() {
        LiveEvent::Partial { committed, tentative, .. } => assert_eq!(committed + &tentative, "hello"),
        other => panic!("expected a partial, got {other:?}"),
    }
    assert_eq!(live.finish().await.unwrap(), "hello (640 bytes)");

    // Nothing said: empty text, not an error.
    assert_eq!(live.finish().await.unwrap(), "");

    live.send_audio(&[0u8; 2]).await.unwrap();
    live.next_event().await.unwrap().unwrap();
    live.clear().await.unwrap();
    assert_eq!(live.finish().await.unwrap(), "");
    live.close().await.unwrap();

    // A wrong token is refused before the socket opens.
    let stranger = Client::new(client.address().as_str(), Some("wrong".into())).unwrap();
    let refused = stranger.live(&LiveConfig::default()).await.err().unwrap();
    assert_eq!(refused.code(), Some("unauthorized"));
    assert_eq!(refused.status(), Some(401));
}

#[tokio::test]
async fn health_and_readiness() {
    let (client, _) = stand_in().await;
    let health = client.health().await.unwrap();
    assert_eq!(health.version.as_deref(), Some("9.9.9"));
    assert_eq!(health.default_model.as_deref(), Some("whisper-small"));

    let first = client.readiness().await.unwrap();
    assert!(!first.is_ready());
    assert_eq!(first.reason.as_deref(), Some("loading model"));
    assert_eq!(first.elapsed_ms, Some(1200));
    assert!(client.readiness().await.unwrap().is_ready());
}

#[tokio::test]
async fn model_management() {
    let (client, seen) = stand_in().await;
    let managed = client.managed_models().await.unwrap();
    assert!(managed[0].downloaded && managed[0].default);
    assert!(!managed[1].downloaded);
    assert_eq!(client.recommendations().await.unwrap()[0]["recommended_rank"], 1);

    let started = client.install("whisper-large").await.unwrap();
    assert_eq!(started.operation_id, "op-whisper-large");
    let mut progress = Vec::new();
    let done = client
        .wait_operation(&started.operation_id, |op| progress.push(op.progress_bytes))
        .await
        .unwrap();
    assert_eq!(done.state, OperationState::Completed);
    assert_eq!(progress, [Some(50), Some(100)]);

    let failed = client.wait_operation("op-bad", |_| {}).await.unwrap_err();
    assert_eq!(failed.code(), Some("checksum_mismatch"));
    assert!(matches!(failed, Error::Operation { ref state, .. } if state == "failed"));

    client.verify("whisper-small").await.unwrap();
    assert_eq!(client.refresh_models().await.unwrap().operation_id, "op-refresh");
    client.cancel_operation("op-x").await.unwrap();
    assert_eq!(last(&seen, "cancel")["id"], "op-x");

    let removed = client.remove("whisper-large").await.unwrap();
    assert!(removed.removed && removed.file_deleted);

    assert_eq!(client.default_model().await.unwrap().model.as_deref(), Some("whisper-small"));
    assert_eq!(client.set_default_model("whisper-large").await.unwrap().model, "whisper-large");
    assert_eq!(client.set_default_model("unverified").await.unwrap_err().code(), Some("needs_verification"));
    client.clear_default_model().await.unwrap();
    last(&seen, "clear_default");

    assert_eq!(client.models_folder().await.unwrap(), ModelsFolder::Default);
    assert_eq!(client.set_models_folder(&ModelsFolder::Ollama).await.unwrap(), ModelsFolder::Ollama);
    assert_eq!(last(&seen, "patch_config"), json!({"user_models_dir": "ollama"}));
    let path = ModelsFolder::Path("D:\\Models".into());
    assert_eq!(client.set_models_folder(&path).await.unwrap(), path);
    let bad = client.set_models_folder(&ModelsFolder::Path("relative/x".into())).await.unwrap_err();
    assert_eq!(bad.code(), Some("invalid_user_models_dir"));

    let config = client.config().await.unwrap();
    assert_eq!(config.keep_alive, Some(json!("300s")));
    assert_eq!(config.extra["max_audio_bytes"], 1);
    client.update_config(&json!({"keep_alive": "30m"})).await.unwrap();
    assert_eq!(last(&seen, "patch_config"), json!({"keep_alive": "30m"}));
    assert_eq!(client.system().await.unwrap()["server"]["version"], "9.9.9");
    client.shutdown().await.unwrap();
    assert_eq!(last(&seen, "shutdown"), json!({}));
}

#[tokio::test]
async fn speech_detection_speaker_fingerprints_and_diarization() {
    let (client, seen) = stand_in().await;
    assert!(client.speaker_embedding_supported().await.unwrap());

    let mut vad = SpeechDetectionRequest::new(vec![0u8; 640], "chunk.wav");
    vad.threshold = Some(0.6);
    vad.min_silence_ms = Some(200);
    let speech = client.detect_speech(&vad).await.unwrap();
    assert_eq!(speech.segments, [SpeechSegment { start: 0.5, end: 2.0 }, SpeechSegment { start: 2.5, end: 4.0 }]);
    assert_eq!((speech.speech_ratio, speech.duration), (0.75, 4.0));
    let sent = last(&seen, "vad");
    assert_eq!((sent["file_name"].clone(), sent["file_len"].clone()), (json!("chunk.wav"), json!(640)));
    assert_eq!((sent["threshold"].clone(), sent["min_silence_ms"].clone()), (json!("0.6"), json!("200")));
    assert!(sent.get("min_speech_ms").is_none(), "a setting left out takes the server's default");

    let mut embed = SpeakerEmbeddingRequest::new(vec![0u8; 640], "chunk.wav");
    embed.segments = Some(speech.segments.clone());
    let prints = client.embed_speakers(&embed).await.unwrap();
    assert_eq!((prints.model.as_str(), prints.dim), ("wespeaker-resnet34", 3));
    assert_eq!(prints.segments[0].embedding.as_deref(), Some(&[0.6, 0.8, 0.0][..]));
    assert_eq!(prints.segments[1].embedding, None);
    let sent = last(&seen, "embeddings");
    assert_eq!(sent["encoding_format"], "base64");
    let segments: Value = serde_json::from_str(sent["segments"].as_str().unwrap()).unwrap();
    assert_eq!(segments, json!([{"start": 0.5, "end": 2.0}, {"start": 2.5, "end": 4.0}]));
    client.embed_speakers(&SpeakerEmbeddingRequest::new(vec![1], "a.wav")).await.unwrap();
    assert!(last(&seen, "embeddings").get("segments").is_none(), "the server finds the speech itself");

    let mut who = DiarizationRequest::new(vec![0u8; 640], "chunk.wav");
    who.max_speakers = Some(4);
    who.known_speakers = vec![KnownSpeaker::Embedding { name: "Ann".into(), embedding: vec![0.6, 0.8, 0.0] }];
    let labels = client.diarize(&who).await.unwrap();
    assert_eq!(labels.segments.iter().map(|s| s.speaker.as_str()).collect::<Vec<_>>(), ["Ann", "A"]);
    assert_eq!(labels.segments[0].kind, "transcript.text.segment");
    let sent = last(&seen, "diarize");
    assert_eq!(sent["max_speakers"], "4");
    assert_eq!(sent["known_speaker_names[]"], json!(["Ann"]));
    assert_eq!(sent["known_speaker_embeddings[]"], json!([base64_floats(&[0.6, 0.8, 0.0])]));

    who.known_speakers = vec![KnownSpeaker::Reference { name: "Bob".into(), audio: vec![1, 2, 3] }];
    client.diarize(&who).await.unwrap();
    assert_eq!(last(&seen, "diarize")["known_speaker_references[]"], json!(["data:audio/wav;base64,AQID"]));

    who.known_speakers.push(KnownSpeaker::Embedding { name: "Ann".into(), embedding: vec![1.0] });
    assert!(matches!(client.diarize(&who).await.unwrap_err(), Error::InvalidRequest(_)), "fingerprints and clips do not mix");

    let cloud = Client::cloud(stt_sdk::Provider::OpenAi, stt_sdk::Keys::in_memory()).unwrap();
    let refused = cloud.detect_speech(&SpeechDetectionRequest::new(vec![1], "a.wav")).await.unwrap_err();
    assert!(matches!(refused, Error::Unsupported { .. }), "a speaker call is STT Server's");
}

#[tokio::test]
async fn errors_in_one_type() {
    let (client, _) = stand_in().await;
    let stranger = Client::new(client.address().as_str(), None).unwrap();
    let err = stranger.models().await.unwrap_err();
    assert_eq!(err.code(), Some("unauthorized"));
    assert_eq!(err.status(), Some(401));
    assert!(!err.is_busy());

    let nobody = Client::new("http://127.0.0.1:9", None).unwrap();
    assert!(matches!(nobody.health().await.unwrap_err(), Error::Connection(_) | Error::Timeout));
}
