---
id: goal:stt-sdk:picked-models
title: Picked models and one master list
status: draft
description: "Pick each provider's models when adding it; the SDK saves the picks and returns one combined list; no bundled list."
---

# Picked models and one master list

**Gap.** There is no per-provider model picking. Stanzo builds its list in the page from the SDK's bundled `src/registry/data/cloud-models.json` plus the server's list.

**Outcome.**
1. When a provider is added, the SDK reads that provider's live model list and returns it for picking.
2. The SDK saves the picks per provider and returns one master list: the picks of every signed-in provider plus STT Server's models, in the OpenAI format with what each can do.
3. The SDK keeps no bundled model list.

**Done when:**
- With two cloud providers and STT Server, the master list holds exactly the picked models and the server's.
- A new pick appears in the list at once; removing a provider removes its models.

**Needs first:** `goal:stt-sdk:rust-cloud-providers`.

**Changes:** crate `src/models/`, saved picks file.

## Follow-up: gaps from Stanzo

Stanzo still calls some providers itself (marked "SDK gap" in its code). The SDK manages all of them:

1. Gemini and OpenRouter as providers (chat, OpenRouter's voices, keys, live model lists to pick from), and custom OpenAI-compatible endpoints (an address and an optional key).
2. STT Server's speech detection, speaker fingerprints and diarization, as Stanzo's `embed-client.ts` uses them.
3. The usage keeps cached and reasoning token counts.
4. A stream's end marker can be told from a closed connection.
5. A connection can be opened ahead of a call.

## Verification log

- 2026-12-18: `cargo test` 53 pass (32 unit, 10 cloud stand-ins, 8 STT Server stand-in, 3 doc), `cargo clippy --all-targets -- -D warnings` clean (42188c1). Stand-ins for OpenAI, Groq, Anthropic and Deepgram answer `GET /v1/models` in each provider's own shape, and every list call carries the key. With OpenAI and Anthropic keys added and STT Server beside them, the master list (`Catalog::list`) holds exactly STT Server's two models and the picks, each with its tasks. A new pick shows at once. Removing Anthropic's key takes its models out, and putting the key back returns them. A catalog made later reads the same picks from the file. Keys are in memory, the picks file is in a temp folder, there is no network, and nothing uses real keys.
- Not checked against the real services: the live `/v1/models` answers of OpenAI, Groq, Anthropic and Deepgram, and the id rule for OpenAI and Groq (what each model is for).
- 2026-12-18: decision (coordinator, for the owner): when STT Server cannot be reached, `Catalog::list()` still returns the cloud picks; `MasterList.server` is `ServerState::Unreachable(why)` so the app can show the local part is not reachable. Test `an_unreachable_server_still_lists_the_cloud_picks`; 54 tests pass, clippy clean.
- 2026-12-18: follow-up gaps from Stanzo written, **untested** (owner order: no test, check, clippy or build was run). Tests are written, not run: `src/cloud/openrouter.rs`, `src/speakers.rs`, unit tests in `chat.rs`, `anthropic.rs`, `openai.rs`, `client.rs`, `error.rs`, `cloud/mod.rs`; stand-ins in `tests/compatible.rs` (Gemini, OpenRouter, a custom endpoint, `connect`) and `tests/stand_in.rs` (speaker calls).
   1. `Provider::Gemini` (chat; address `https://generativelanguage.googleapis.com/v1beta/openai/`, paths without `/v1`), `Provider::OpenRouter` (chat and read-aloud; key checked by `GET /v1/key`; live list = `/v1/models` plus `/v1/models?output_modalities=speech`), `Client::compatible(base_url, key)`. Untested.
   2. `Client::detect_speech`, `embed_speakers`, `diarize`, `speaker_embedding_supported`. Untested.
   3. `Usage.prompt_tokens_details` (`cached_tokens`, `cache_write_tokens`), `Usage.completion_tokens_details` (`reasoning_tokens`); Anthropic's cache counts read into them. Untested.
   4. `ChatStream::finished()`. Untested.
   5. `Client::connect()`: one keyless `HEAD` of the address. Untested.
- Not checked against the real services: Gemini's and OpenRouter's live answers (model lists, key refusals, `output_modalities=speech`, `GET /v1/key`), and whether Gemini takes `stream_options`.
- 2026-12-18: second follow-up from Stanzo (goal `models-through-sdk`), **untested** (owner order: no test, check, clippy or build was run; the tests are written, not run):
   1. `Client::shutdown()`: `POST /v1/local/shutdown` (admin), for the app that started the server. Stand-in route and assertion in `tests/stand_in.rs`.
   2. `Client::with_header(name, value)`: a clone of the client that sends a header of the caller's with every request (OpenRouter's `X-Title`); the key's own header always wins. Unit test in `client.rs`.
   3. A cloud speech model's capabilities say `prompt` (not Deepgram) and `language_hint`; an OpenRouter chat model's say `tools`, `thinking` and `vision` when its row lists `supported_parameters` or `architecture.input_modalities`. Unit tests in `deepgram.rs`, `openai.rs`, `openrouter.rs`.
- 2026-12-18: /code-review of `feature/picked-models` against `feature/rust-cloud-providers`, fixes in 2a4ceda, **untested** (owner order; nothing compiled or run, the new test lines are written, not run):
   1. A provider error inside a chat stream keeps its numeric `error.code` as the status (401, 402, 429, 502); a code in words stays 500. A chunk with `"error": null` is no error.
   2. The words that mark OpenAI's completion-only and Responses-only models (`instruct`, `-pro`, `codex` ...) apply to OpenAI's list only, so Groq's instruct models and Gemini's Pro models can be picked.
   3. A header added with `with_header` is marked sensitive.
   - Left: a picks file naming a provider this build does not know makes `Catalog::list` fail (needs its own reader); `Client::compatible(..).live(..)` tries OpenAI's realtime socket instead of saying a custom endpoint has no live call.
