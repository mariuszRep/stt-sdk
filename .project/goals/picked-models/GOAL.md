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

## Verification log

- 2026-12-18: `cargo test` 53 pass (32 unit, 10 cloud stand-ins, 8 STT Server stand-in, 3 doc), `cargo clippy --all-targets -- -D warnings` clean (42188c1). Stand-ins for OpenAI, Groq, Anthropic and Deepgram answer `GET /v1/models` in each provider's own shape, and every list call carries the key. With OpenAI and Anthropic keys added and STT Server beside them, the master list (`Catalog::list`) holds exactly STT Server's two models and the picks, each with its tasks. A new pick shows at once. Removing Anthropic's key takes its models out, and putting the key back returns them. A catalog made later reads the same picks from the file. Keys are in memory, the picks file is in a temp folder, there is no network, and nothing uses real keys.
- Not checked against the real services: the live `/v1/models` answers of OpenAI, Groq, Anthropic and Deepgram, and the id rule for OpenAI and Groq (what each model is for).
- 2026-12-18: decision (coordinator, for the owner): when STT Server cannot be reached, `Catalog::list()` still returns the cloud picks; `MasterList.server` is `ServerState::Unreachable(why)` so the app can show the local part is not reachable. Test `an_unreachable_server_still_lists_the_cloud_picks`; 54 tests pass, clippy clean.
