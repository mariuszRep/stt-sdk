---
id: vision:stt-sdk
title: STT SDK
status: approved
description: One interface for every model, local or cloud.
---
# STT SDK

STT SDK manages every provider Stanzo uses and carries all communication with them. It is the single entry point to the cloud providers and to STT Server, so every application talks to any provider in one standard way and never on its own.

**Providers and keys.** The SDK signs in to each provider and manages its keys.

**Your models, one master list.** When you sign in to a provider, you pick which of its models you want listed. The SDK combines the picked lists of every provider you signed in to, STT Server included, into one master list in the OpenAI API format, with what each model can do. It keeps no model list of its own: each provider's models come from that provider.

**Every model task.** Listing, warming (`warm(model, keepAlive)` and a `keepAlive` option on every call, passed on unchanged; STT Server's Loading rules decide what happens), loading and unloading, chat (text, image and audio input, streaming, tools), transcription and translation, live transcription, speakers, read-aloud, embeddings, and asking STT Server to install or remove a model. The OpenAI shape is the contract. Each provider states which of these it offers; for a cloud provider, warming is not applicable.

**Written in Rust.** The SDK is a Rust library that an application's desktop side uses directly. Other applications can reach STT Server with any OpenAI client.

**Connects, never runs.** The SDK reaches services; it does not run models, detect hardware, or start and supervise processes. Model installation on STT Server is asked of the server, which does the work.

**Stands alone.** An application can use a cloud provider without STT Server. The SDK never depends on the server.

**Public and stable.** It is a public library and stays compatible within a major version.
