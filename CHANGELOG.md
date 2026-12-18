# Changelog

## 0.4.2

Since 0.4.1.

Added
- Rust crate `stt-sdk`: one client for every STT Server call (speech, speech detection, speaker fingerprints and
  diarization), with shutdown and a header of the caller's.
- Rust: cloud providers and keys behind the same client: OpenAI, Anthropic, Groq, Deepgram, Gemini, OpenRouter and
  custom OpenAI-compatible endpoints; read-aloud; connect ahead of a call.
- Rust: each provider's live model list and one master list of the picks, kept when STT Server is unreachable.
- Rust: usage keeps cached and reasoning tokens; a stream says whether it ended or was cut off.

Changed
- The vision: the SDK owns every provider, keys and the master model list, in Rust. The npm package is unchanged.

## 0.4.1

Since 0.4.0.

Added
- Registry: the cloud model list as of 2026-12-03 (`catalogVersion` `"2026-12-03"`). New AI models: OpenAI
  `gpt-6.2-astra` and `gpt-6.2-sol`, Anthropic `claude-fable-5-2`, Gemini `gemini-4-carbon`, and on OpenRouter
  `openai/gpt-6.2-sol`, `anthropic/claude-fable-5.2` and `google/gemini-4-neon`. Each is listed ahead of the older models of its family.
  No model is removed.

Changed
- Registry: Gemini 4 Argon's description says Google deprecated it: it shuts down 2026-12-15, after which its calls go
  to Gemini 4 Carbon.

## 0.4.0

Since 0.3.9.

Added
- `OpenAIProvider` and `GroqProvider` transcribe for real: batch transcription over the OpenAI audio API
  (`POST /audio/transcriptions`) on your own key, with language, prompt, temperature and, when asked, word timings.
  `listModels()` lists the SDK's known speech models of the provider. No live stream (`createStream` throws
  `UnsupportedCapabilityError`). Their endpoints, names and retryable refusals are the registry's provider data, and the
  answer is read as stt-server's is (words in their segments). A call without a signal of its own gives up after the
  provider's time in the registry (60 s); an upload without a filename is named by its audio type. They were typed
  seams that threw on every call.
- `SttServerManagement.setDefaultModelWhenIdle` verifies a model the server says needs verification
  (`needs_verification`) once, reporting progress through `onVerifying`, then selects it.
  `SttServerManagement.verifyModelAndWait`, `isNeedsVerificationError` and the `PollOptions` type are new.
- `wordBoost` capability and `boostWords` / `boostWeight` on a batch request, for stt-server's Parakeet models.
- Registry: OpenRouter's speech-out (`tts`) service and five models with their voices, audio format and pcm rate.

Breaking (0.x: the minor version is the breaking one)
- `ManagedModel.cloud` is gone: whether a model runs in the cloud is its `locality` label (`"cloud"`), as on every
  registry entry. No server ever set `cloud`; read `locality === "cloud"` instead.
- `OpenAIProvider` / `GroqProvider`: `baseUrl` now includes the version path (`https://api.openai.com/v1`,
  `https://api.groq.com/openai/v1`), as the registry's provider data has it, and the stubs' public `options` property is
  gone. Both only threw before, so no working call changes.

Fixed
- `setDefaultModelWhenIdle` waits for a busy server for its full time after a verification, however long that took.

Deprecated (unchanged since 0.3.8, removed in 1.0)
- `LocalRuntimeProvider`, `FasterWhisperProvider`, `WhisperCppProvider`, `createProvider` and
  `RuntimeConnectionDescriptor`: use `SttServerProvider` (and `SttServerManagement`).
