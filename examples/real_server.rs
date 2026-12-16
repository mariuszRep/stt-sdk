//! One run against a real STT Server: lists the models, warms a language model and gets a chat
//! answer.
//!
//! ```text
//! STT_SERVER_URL=http://127.0.0.1:8765 STT_SERVER_TOKEN=... cargo run --example real_server [model]
//! ```

use std::time::{Duration, Instant};

use stt_sdk::{ChatRequest, Client, KeepAlive, Message, ModelKind};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let address = std::env::var("STT_SERVER_URL").unwrap_or_else(|_| "http://127.0.0.1:8765".into());
    let token = std::env::var("STT_SERVER_TOKEN").ok();
    let client = Client::new(&address, token)?;

    let health = client.health().await?;
    println!("server {} {}", health.service.unwrap_or_default(), health.version.unwrap_or_default());

    let models = client.models().await?;
    for model in &models {
        println!("  {:<40} {:?}", model.id, model.kind);
    }
    let wanted = std::env::args().nth(1);
    let model = models
        .iter()
        .find(|m| match &wanted {
            Some(id) => &m.id == id,
            None => m.kind == Some(ModelKind::Language),
        })
        .ok_or("no language model on this server")?;

    let started = client.warm(&model.id, Some(KeepAlive::minutes(5))).await?;
    println!("warm {}: {:?}, keep {:?}", model.id, started.state, started.keep_alive);
    let since = Instant::now();
    while !client.loaded().await?.data.iter().any(|m| m.model == model.id) {
        if since.elapsed() > Duration::from_secs(300) {
            return Err("the model did not load in 5 minutes".into());
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    println!("loaded in {:.1}s", since.elapsed().as_secs_f64());

    let request = ChatRequest::new(&model.id, vec![Message::user("Say hello in five words.")])
        .max_tokens(48)
        .keep_alive(KeepAlive::minutes(5));
    let answer = client.chat(&request).await?;
    println!("chat: {}", answer.text().trim());
    let streamed = client.chat_stream(&request).await?.collect_text().await?;
    println!("streamed: {}", streamed.trim());
    Ok(())
}
