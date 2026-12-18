//! What the stand-in servers share: recording what each call was sent, reading a form, serving.

#![allow(dead_code)] // Each test file uses part of it.

use std::sync::{Arc, Mutex};

use axum::extract::Multipart;
use axum::Router;
use serde_json::{json, Value};

/// A stand-in's memory that keeps the calls it got, by name.
pub trait Calls {
    fn calls(&mut self) -> &mut Vec<(String, Value)>;
}

pub fn record<S: Calls>(seen: &Arc<Mutex<S>>, what: &str, body: Value) {
    seen.lock().unwrap().calls().push((what.to_owned(), body));
}

/// What the last call named `what` was sent.
pub fn last<S: Calls>(seen: &Arc<Mutex<S>>, what: &str) -> Value {
    seen.lock()
        .unwrap()
        .calls()
        .iter()
        .rev()
        .find(|(w, _)| w == what)
        .map(|(_, b)| b.clone())
        .unwrap_or_else(|| panic!("{what} was not called"))
}

/// A multipart form as JSON: the file's name and length, each text field, `name[]` fields as
/// lists.
pub async fn read_form(mut form: Multipart) -> Value {
    let mut fields = serde_json::Map::new();
    while let Some(field) = form.next_field().await.unwrap() {
        let name = field.name().unwrap().to_owned();
        if name == "file" {
            let file_name = field.file_name().unwrap().to_owned();
            let bytes = field.bytes().await.unwrap();
            fields.insert("file_name".into(), json!(file_name));
            fields.insert("file_len".into(), json!(bytes.len()));
        } else {
            let text = field.text().await.unwrap();
            match fields.get_mut(&name) {
                Some(Value::Array(list)) => list.push(json!(text)),
                _ if name.ends_with("[]") => {
                    fields.insert(name, json!([text]));
                }
                _ => {
                    fields.insert(name, json!(text));
                }
            }
        }
    }
    Value::Object(fields)
}

/// One STT Server `/v1/models` row: it streams, does not translate, knows English and Polish.
pub fn model_row(id: &str, kind: &str, default: bool) -> Value {
    json!({
        "id": id, "object": "model", "owned_by": "local", "name": id.to_uppercase(),
        "default": default, "type": kind, "roles": [kind],
        "capabilities": {"streaming": {"status": "supported"}, "translation": {"status": "unsupported"}},
        "languages": ["en", "pl"], "language_detect": true, "tasks": ["x"]
    })
}

/// Serves `app` on a free local port; its address.
pub async fn serve(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    address
}
