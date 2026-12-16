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
