---
id: goal:stt-sdk:rust-cloud-providers
title: Cloud providers and keys in the Rust SDK
status: draft
description: "OpenAI, Anthropic, Groq and Deepgram behind the same client; the SDK keeps and checks the keys."
---

# Cloud providers and keys in the Rust SDK

**Gap.** Stanzo has its own Rust clients for OpenAI, Anthropic, Groq and Deepgram (`models/providers/llm_openai.rs`, `llm_anthropic.rs`, `cloud.rs`, `transcribe.rs`, `speech.rs`) and keeps the keys itself (`models/keys`).

**Outcome.**
1. The same `Client` reaches OpenAI, Anthropic, Groq and Deepgram for every task each offers (chat, transcription, live, read-aloud), in the one contract.
2. The SDK keeps each provider's key in the Windows credential store, checks a key when it is added, and never hands it to the page.
3. Keys syncing with the Stanzo account stays the app's job; the SDK takes and gives keys through one interface.

**Done when:**
- Tests cover each provider's request and its errors.
- A key added once is used by every call to that provider.

**Needs first:** `goal:stt-sdk:rust-core`.

**Changes:** crate `src/providers/`, `src/keys/`.

## Verification log

- 2026-12-18: `cargo test` 46 pass (28 unit, 8 cloud stand-ins, 8 STT Server stand-in, 2 doc), `cargo clippy --all-targets -- -D warnings` clean (fac14e6). The stand-ins for OpenAI, Groq, Anthropic and Deepgram check each call's key in the provider's header and answer in the provider's own shapes, errors included: every task each provider offers (chat whole and streamed with tools and JSON schema, transcription, translation, live, read-aloud), a refused key, a missing model, rate limits, a mid-stream error and a refused socket handshake. One test adds an OpenAI key once and every call to OpenAI carries it, a client made later with the same keys too. Keys live in memory in tests; no network, no real keys, the credential store untouched.
- Not checked against the real services: the Windows credential store (`CredentialStore`), OpenAI's realtime session shape (`session.update` with `type: transcription`), Anthropic's `output_config.format` for a JSON schema, Deepgram's `Finalize` answer.
