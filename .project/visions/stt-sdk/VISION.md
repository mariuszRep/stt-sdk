---
id: vision:stt-sdk
title: STT SDK
status: approved
description: One interface for every model, local or cloud.
---
# STT SDK

STT SDK gives applications one consistent interface to STT Server and to cloud providers. An application picks a provider and a model without building provider-specific behavior into itself.

**One contract.** Capabilities, available models, transcription, live streaming, events, timestamps and errors look the same for every provider. STT Server is one provider beside the cloud providers, so its models of every kind are reached the same way as cloud models: an address and a token, callable models with capabilities, a model per request, options shown only where supported, structured errors and a version check. Speakers is a transcription option like any other: the SDK knows which providers and models offer it and calls them all the same way. The contract covers every model type in the OpenAI shape: chat (text, image and audio input, streaming, tools), transcription and translation, live transcription, read-aloud and embeddings. Each provider states which of these it offers.

**Sets the standard for models.** The SDK knows how to connect to each provider and list its models. It joins the models of every authenticated provider, STT Server included, into one structure in the OpenAI API format, with what each model can do. It keeps no model list of its own.

**Connects, never runs.** The SDK reaches services; it does not run models, detect hardware, or start and supervise processes. Model installation on STT Server is asked of the server, which does the work.

**Keeping models ready.** The SDK offers `warm(model, keepAlive)` and a `keepAlive` option on every call, passed to the provider unchanged (STT Server's Loading rules decide what happens). For a cloud provider it reports not applicable.

**Every cloud call.** Cloud speech, AI and read-aloud calls all go through the SDK; an application never calls a cloud provider on its own.

**Stands alone.** An application can use a cloud provider without STT Server. The SDK never depends on the server.

**Public and stable.** It is a public package that works in the browser and in Node, and stays compatible within a major version.
