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
