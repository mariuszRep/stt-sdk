---
id: goal:stt-sdk:rust-core
title: Rust SDK with STT Server
status: draft
description: "A Rust crate with one client covering every STT Server call: models, warm and keepAlive, chat, transcription, live, management."
---

# Rust SDK with STT Server

**Gap.** STT SDK is a TypeScript package, and Stanzo's desktop side talks to STT Server with its own Rust code (`models/providers/llm_stt_server.rs`, `live_stream/client.rs`, `capacity/probe.rs`, `backend.rs`).

**Outcome.** A Rust crate `stt-sdk` in this repository with one client (`Client`) that is the single entry point to STT Server, in the OpenAI shape:
1. The model list, every kind (speech, language, embeddings), with what each can do.
2. `warm(model, keep_alive)`, unload, loaded models, and a `keep_alive` option on every call, passed on unchanged.
3. Chat completions (whole and streamed, tools, JSON schema), transcription and translation, live transcription (`/v1/realtime`).
4. Health and readiness.
5. Model management: install, remove, default model, models folder.
6. Errors in one structured type; an address and a token are all it needs.

**Done when:**
- `cargo test` covers every call against a stand-in server.
- One run against a real STT Server lists models, warms one and gets a chat answer.

**Needs first:** STT Server `goal:stt-server:smart-loading` (merged).

**Not in this goal:** cloud providers, keys, model picking; retiring the npm package.

**Changes:** new crate in this repository (`Cargo.toml`, `src/`), README.

## Verification log

- 2026-12-16: `cargo test` 19 pass, clippy clean (a1e0d8e).
- 2026-12-18: live check `cargo run --example real_server` against an own STT Server 0.3.8 copy (candidate 7ff6c212, port 54600, `--models-dir ollama` read-only, data dir in a temp folder): listed llama3.2, qwen3:4b-instruct, s1-mini; warmed llama3.2 (keep 300s); whole and streamed chat answered. Server copy stopped after.
