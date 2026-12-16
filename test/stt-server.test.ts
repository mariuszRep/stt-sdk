import { describe, it, expect, vi } from "vitest";
import { SttServerProvider } from "../src/providers/stt-server";
import {
  AdminRequiredError,
  ConnectionError,
  ModelLoadingError,
  ModelNotInstalledError,
  NetworkNotPrivateError,
  ServerBusyError,
  ServerError,
  ServerNotReadyError,
  ServerUnsupportedCapabilityError,
  ServerVersionError,
  UnauthorizedError,
  UnsupportedCapabilityError,
} from "../src/errors";

const HEALTH_OK = {
  status: "ok",
  service: "stt-server",
  version: "0.1.0",
  api_level: 1,
};

const MODELS_RESPONSE = {
  object: "list",
  data: [
    {
      id: "whisper-tiny",
      object: "model",
      owned_by: "local",
      default: true,
      capabilities: {
        prompt: { status: "supported" },
        language_hint: { status: "supported" },
        translation: { status: "supported" },
        temperature: { status: "supported" },
        timestamp_granularity: { status: "supported" },
        word_timestamps: { status: "supported" },
      },
    },
    {
      id: "no-frills-model",
      object: "model",
      owned_by: "local",
      default: false,
      capabilities: {
        prompt: { status: "unsupported" },
        language_hint: { status: "unknown" },
        translation: { status: "unsupported" },
        temperature: { status: "unknown" },
        timestamp_granularity: { status: "unsupported" },
        word_timestamps: { status: "unsupported" },
      },
    },
  ],
};

function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json" },
  });
}

interface Capture {
  url: string;
  init?: RequestInit;
}

type FetchInput = Parameters<typeof fetch>[0];

/** Routes fetch by suffix; each handler returns the next Response for that path. */
function mockFetch(
  captures: Capture[],
  routes: Record<string, () => Response>,
): typeof fetch {
  return vi.fn(async (input: FetchInput, init?: RequestInit) => {
    const url = String(input);
    captures.push({ url, init });
    for (const [suffix, handler] of Object.entries(routes)) {
      if (url.endsWith(suffix)) return handler();
    }
    throw new Error(`Unhandled route in mockFetch: ${url}`);
  }) as unknown as typeof fetch;
}

function makeProvider(routes: Record<string, () => Response>, captures: Capture[] = []) {
  return new SttServerProvider({
    baseUrl: "http://127.0.0.1:54321",
    token: "test-token",
    fetchImpl: mockFetch(captures, routes),
  });
}

describe("SttServerProvider — version check", () => {
  it("passes with a matching service and sufficient api_level", async () => {
    const captures: Capture[] = [];
    const provider = makeProvider(
      {
        "/health": () => jsonResponse(HEALTH_OK),
        "/v1/models": () => jsonResponse(MODELS_RESPONSE),
      },
      captures,
    );
    const models = await provider.listModels();
    expect(models).toHaveLength(2);
    expect(captures[0]!.url).toBe("http://127.0.0.1:54321/health");
  });

  it("throws ServerVersionError(not_stt_server) for a wrong service", async () => {
    const provider = makeProvider({
      "/health": () => jsonResponse({ status: "ok", service: "something-else", api_level: 1 }),
    });
    const err = await provider.listModels().catch((e) => e);
    expect(err).toBeInstanceOf(ServerVersionError);
    expect(err.code).toBe("not_stt_server");
  });

  it("throws ServerVersionError(server_too_old) for an insufficient api_level", async () => {
    const provider = makeProvider({
      "/health": () => jsonResponse({ status: "ok", service: "stt-server", api_level: 0 }),
    });
    const err = await provider.listModels().catch((e) => e);
    expect(err).toBeInstanceOf(ServerVersionError);
    expect(err.code).toBe("server_too_old");
  });

  it("wraps a network failure on /health as ConnectionError", async () => {
    const provider = new SttServerProvider({
      baseUrl: "http://127.0.0.1:54321",
      token: "test-token",
      fetchImpl: vi.fn(async () => {
        throw new TypeError("fetch failed");
      }) as unknown as typeof fetch,
    });
    await expect(provider.listModels()).rejects.toBeInstanceOf(ConnectionError);
  });
});

describe("SttServerProvider — listModels mapping", () => {
  it("maps default flag and derives conservative capability booleans", async () => {
    const provider = makeProvider({
      "/health": () => jsonResponse(HEALTH_OK),
      "/v1/models": () => jsonResponse(MODELS_RESPONSE),
    });
    const models = await provider.listModels();

    const tiny = models.find((m) => m.id === "whisper-tiny")!;
    expect(tiny.isDefault).toBe(true);
    expect(tiny.capabilities).toEqual({
      prompt: true,
      languageHint: true,
      languageDetect: false,
      translation: true,
      streaming: false,
      temperature: true,
      timestamps: { segment: true, word: true },
    });

    const plain = models.find((m) => m.id === "no-frills-model")!;
    expect(plain.isDefault).toBe(false);
    // "unknown" is treated the same as "unsupported" — never sent.
    expect(plain.capabilities).toEqual({
      prompt: false,
      languageHint: false,
      languageDetect: false,
      translation: false,
      streaming: false,
      temperature: false,
      timestamps: { segment: false, word: false },
    });
  });

  it("prefers top-level languages/language_detect fields (0.1.1+)", async () => {
    const provider = makeProvider({
      "/health": () => jsonResponse(HEALTH_OK),
      "/v1/models": () =>
        jsonResponse({
          object: "list",
          data: [
            {
              id: "whisper-tiny",
              object: "model",
              owned_by: "local",
              default: true,
              languages: ["en", "es"],
              language_detect: true,
              capabilities: {
                language_hint: { status: "supported", languages: ["en"] },
                language_detect: { status: "unsupported" },
              },
            },
          ],
        }),
    });
    const models = await provider.listModels();
    const tiny = models.find((m) => m.id === "whisper-tiny")!;
    expect(tiny.languages).toEqual(["en", "es"]);
    // Top-level language_detect wins over the (contradictory) capability status.
    expect(tiny.capabilities?.languageDetect).toBe(true);
  });

  it("falls back to capabilities.language_hint.extra.languages/model_claim and language_detect status", async () => {
    const provider = makeProvider({
      "/health": () => jsonResponse(HEALTH_OK),
      "/v1/models": () =>
        jsonResponse({
          object: "list",
          data: [
            {
              id: "live-model",
              object: "model",
              owned_by: "local",
              default: false,
              capabilities: {
                language_hint: { status: "supported", extra: { languages: ["en", "no"] } },
                language_detect: { status: "supported" },
              },
            },
            {
              id: "catalog-model",
              object: "model",
              owned_by: "local",
              default: false,
              capabilities: {
                language_hint: { status: "unknown", model_claim: ["en", "fr"] },
                language_detect: { status: "unknown" },
              },
            },
          ],
        }),
    });
    const models = await provider.listModels();

    const live = models.find((m) => m.id === "live-model")!;
    expect(live.languages).toEqual(["en", "no"]);
    expect(live.capabilities?.languageDetect).toBe(true);

    const catalog = models.find((m) => m.id === "catalog-model")!;
    expect(catalog.languages).toEqual(["en", "fr"]);
    expect(catalog.capabilities?.languageDetect).toBe(false);
    // The catalog's list of languages is enough to send the hint; an unknown status with no list is not.
    expect(catalog.capabilities?.languageHint).toBe(true);
    expect(live.capabilities?.languageHint).toBe(true);
  });

  it("maps the server's name field through when present", async () => {
    const provider = makeProvider({
      "/health": () => jsonResponse(HEALTH_OK),
      "/v1/models": () =>
        jsonResponse({
          object: "list",
          data: [
            {
              id: "whisper-tiny",
              object: "model",
              owned_by: "local",
              default: true,
              name: "Whisper Tiny (fast)",
            },
          ],
        }),
    });
    const models = await provider.listModels();
    const tiny = models.find((m) => m.id === "whisper-tiny")!;
    expect(tiny.name).toBe("Whisper Tiny (fast)");
  });

  it("falls back to id as name when the server omits or blanks name", async () => {
    const provider = makeProvider({
      "/health": () => jsonResponse(HEALTH_OK),
      "/v1/models": () =>
        jsonResponse({
          object: "list",
          data: [
            { id: "no-name-model", object: "model", owned_by: "local", default: false },
            { id: "blank-name-model", object: "model", owned_by: "local", default: false, name: "" },
            { id: "whitespace-name-model", object: "model", owned_by: "local", default: false, name: "   " },
          ],
        }),
    });
    const models = await provider.listModels();
    expect(models.find((m) => m.id === "no-name-model")!.name).toBe("no-name-model");
    expect(models.find((m) => m.id === "blank-name-model")!.name).toBe("blank-name-model");
    expect(models.find((m) => m.id === "whitespace-name-model")!.name).toBe("whitespace-name-model");
  });
});

describe("SttServerProvider — word boost", () => {
  const BOOST_MODELS = {
    object: "list",
    data: [
      { id: "parakeet", object: "model", owned_by: "local", default: true, capabilities: { word_boost: { status: "supported" } } },
      { id: "not-loaded", object: "model", owned_by: "local", default: false, capabilities: { word_boost: { status: "unknown" } } },
    ],
  };

  async function formFor(request: { model: string; boostWords?: string[]; boostWeight?: number }): Promise<FormData> {
    const captures: Capture[] = [];
    const provider = makeProvider(
      {
        "/health": () => jsonResponse(HEALTH_OK),
        "/v1/models": () => jsonResponse(BOOST_MODELS),
        "/v1/audio/transcriptions": () => jsonResponse({ text: "hello" }),
      },
      captures,
    );
    await provider.transcribe({ file: new Uint8Array([1, 2, 3]), ...request });
    return captures.find((c) => c.url.endsWith("/v1/audio/transcriptions"))!.init!.body as FormData;
  }

  it("lists the capability only for a model that confirms it", async () => {
    const provider = makeProvider({ "/health": () => jsonResponse(HEALTH_OK), "/v1/models": () => jsonResponse(BOOST_MODELS) });
    const models = await provider.listModels();
    expect(models.find((m) => m.id === "parakeet")!.capabilities?.wordBoost).toBe(true);
    expect(models.find((m) => m.id === "not-loaded")!.capabilities?.wordBoost).toBeUndefined();
  });

  it("sends one boost field per word, as written, and the weight when given", async () => {
    const form = await formFor({ model: "parakeet", boostWords: ["Stanzo", "New Relic"], boostWeight: 2.5 });
    expect(form.getAll("boost")).toEqual(["Stanzo", "New Relic"]);
    expect(form.get("boost_weight")).toBe("2.5");
  });

  it("leaves the weight to the server when none is given", async () => {
    const form = await formFor({ model: "parakeet", boostWords: ["Stanzo"] });
    expect(form.getAll("boost")).toEqual(["Stanzo"]);
    expect(form.get("boost_weight")).toBeNull();
  });

  it("sends nothing without words, or to a model that has not confirmed it", async () => {
    const none = await formFor({ model: "parakeet", boostWords: [], boostWeight: 2 });
    expect(none.getAll("boost")).toEqual([]);
    expect(none.get("boost_weight")).toBeNull();
    const unconfirmed = await formFor({ model: "not-loaded", boostWords: ["Stanzo"], boostWeight: 2 });
    expect(unconfirmed.getAll("boost")).toEqual([]);
    expect(unconfirmed.get("boost_weight")).toBeNull();
  });
});

describe("SttServerProvider — transcribe", () => {
  it("sends model, prompt, language, temperature and word timestamps when supported", async () => {
    const captures: Capture[] = [];
    const provider = makeProvider(
      {
        "/health": () => jsonResponse(HEALTH_OK),
        "/v1/models": () => jsonResponse(MODELS_RESPONSE),
        "/v1/audio/transcriptions": () =>
          jsonResponse({ text: "hello", language: "en", duration: 1.5 }),
      },
      captures,
    );

    await provider.transcribe({
      file: new Uint8Array([1, 2, 3]),
      model: "whisper-tiny",
      prompt: "some vocabulary",
      language: "en",
      temperature: 0.2,
      wordTimestamps: true,
    });

    const transcribeCall = captures.find((c) => c.url.endsWith("/v1/audio/transcriptions"))!;
    const form = transcribeCall.init!.body as FormData;
    expect(form.get("model")).toBe("whisper-tiny");
    expect(form.get("prompt")).toBe("some vocabulary");
    expect(form.get("language")).toBe("en");
    expect(form.get("temperature")).toBe("0.2");
    expect(form.get("response_format")).toBe("verbose_json");
    expect(form.get("timestamp_granularities")).toBe("word");
  });

  it("drops prompt, language, temperature and timestamps for a model that doesn't support them", async () => {
    const captures: Capture[] = [];
    const provider = makeProvider(
      {
        "/health": () => jsonResponse(HEALTH_OK),
        "/v1/models": () => jsonResponse(MODELS_RESPONSE),
        "/v1/audio/transcriptions": () => jsonResponse({ text: "hi" }),
      },
      captures,
    );

    await provider.transcribe({
      file: new Uint8Array([1, 2, 3]),
      model: "no-frills-model",
      prompt: "ignored",
      language: "en",
      temperature: 0.2,
      wordTimestamps: true,
    });

    const transcribeCall = captures.find((c) => c.url.endsWith("/v1/audio/transcriptions"))!;
    const form = transcribeCall.init!.body as FormData;
    expect(form.get("model")).toBe("no-frills-model");
    expect(form.get("prompt")).toBeNull();
    expect(form.get("language")).toBeNull();
    expect(form.get("temperature")).toBeNull();
    expect(form.get("response_format")).toBeNull();
    expect(form.get("timestamp_granularities")).toBeNull();
  });

  it("omits model field when none is given (server default resolves)", async () => {
    const captures: Capture[] = [];
    const provider = makeProvider(
      {
        "/health": () => jsonResponse(HEALTH_OK),
        "/v1/models": () => jsonResponse(MODELS_RESPONSE),
        "/v1/audio/transcriptions": () => jsonResponse({ text: "hi" }),
      },
      captures,
    );

    await provider.transcribe({ file: new Uint8Array([1, 2, 3]) });

    const transcribeCall = captures.find((c) => c.url.endsWith("/v1/audio/transcriptions"))!;
    const form = transcribeCall.init!.body as FormData;
    expect(form.get("model")).toBeNull();
  });

  it("maps the response, including segments/words and x_diagnostics", async () => {
    const provider = makeProvider({
      "/health": () => jsonResponse(HEALTH_OK),
      "/v1/models": () => jsonResponse(MODELS_RESPONSE),
      "/v1/audio/transcriptions": () =>
        jsonResponse({
          text: "hello world",
          language: "en",
          duration: 1.5,
          segments: [
            {
              text: "hello world",
              start: 0,
              end: 1.5,
              avg_logprob: -0.2,
              no_speech_prob: 0.01,
              compression_ratio: 1.1,
              words: [{ word: "hello", start: 0, end: 0.6, probability: 0.98 }],
            },
          ],
          x_diagnostics: { queue_wait_ms: 5, model: "whisper-tiny" },
        }),
    });

    const result = await provider.transcribe({ file: new Uint8Array([1, 2, 3]) });

    expect(result.text).toBe("hello world");
    expect(result.language).toBe("en");
    expect(result.durationMs).toBe(1500);
    expect(result.segments).toEqual([
      {
        text: "hello world",
        startMs: 0,
        endMs: 1500,
        avgLogprob: -0.2,
        noSpeechProb: 0.01,
        compressionRatio: 1.1,
        words: [{ word: "hello", startMs: 0, endMs: 600, probability: 0.98 }],
      },
    ]);
    expect(result.diagnostics).toEqual({ queue_wait_ms: 5, model: "whisper-tiny" });
  });
});

describe("SttServerProvider — transcribe, the server's top-level word timings", () => {
  // Shaped like stt-server's verbose_json with timestamp_granularities=word: seconds, no probability, `words` beside `segments`.
  const SERVER_VERBOSE = {
    task: "transcribe",
    duration: 4,
    text: "hello there general kenobi",
    language: "en",
    segments: [
      { id: 0, start: 0, end: 1.5, text: "hello there" },
      { id: 1, start: 2, end: 4, text: "general kenobi" },
    ],
    words: [
      { word: "hello", start: 0.1, end: 0.6 },
      { word: "there", start: 0.7, end: 1.4 },
      { word: "general", start: 2.1, end: 3.0 },
      { word: "kenobi", start: 3.2, end: 3.9 },
    ],
    x_diagnostics: { model: "parakeet" },
  };

  const transcribe = (body: unknown) =>
    makeProvider({
      "/health": () => jsonResponse(HEALTH_OK),
      "/v1/models": () => jsonResponse(MODELS_RESPONSE),
      "/v1/audio/transcriptions": () => jsonResponse(body),
    }).transcribe({ file: new Uint8Array([1]), model: "whisper-tiny", wordTimestamps: true });

  it("puts each word into the segment that contains its midpoint", async () => {
    const result = await transcribe(SERVER_VERBOSE);

    expect(result.segments!.map((s) => s.words!.map((w) => w.word))).toEqual([["hello", "there"], ["general", "kenobi"]]);
    expect(result.segments![1]!.words![0]).toEqual({ word: "general", startMs: 2100, endMs: 3000, probability: 0 });
    expect(result.segments![0]).toMatchObject({ text: "hello there", startMs: 0, endMs: 1500 });
  });

  it("puts a word in the gap between segments into the nearest one", async () => {
    const result = await transcribe({ ...SERVER_VERBOSE, words: [{ word: "um", start: 1.6, end: 1.8 }] });

    expect(result.segments![0]!.words!.map((w) => w.word)).toEqual(["um"]);
    expect(result.segments![1]!.words).toEqual([]);
  });

  it("keeps the words a segment already carries and leaves the top-level list unused", async () => {
    const result = await transcribe({
      ...SERVER_VERBOSE,
      segments: [{ text: "hello", start: 0, end: 4, words: [{ word: "hello", start: 0, end: 0.5, probability: 0.9 }] }],
    });

    expect(result.segments![0]!.words).toEqual([{ word: "hello", startMs: 0, endMs: 500, probability: 0.9 }]);
  });

  it("covers words that come without segments with one segment holding the whole text", async () => {
    const result = await transcribe({ ...SERVER_VERBOSE, segments: undefined });

    expect(result.segments).toHaveLength(1);
    expect(result.segments![0]).toMatchObject({ text: "hello there general kenobi", startMs: 100, endMs: 3900 });
    expect(result.segments![0]!.words).toHaveLength(4);
  });

  it("leaves the segments as they are when the response has no words", async () => {
    const { words: _words, ...noWords } = SERVER_VERBOSE;
    const result = await transcribe(noWords);

    expect(result.segments!.map((s) => s.words)).toEqual([undefined, undefined]);
  });
});

describe("SttServerProvider — translate", () => {
  it("posts to /v1/audio/translations when the model supports translation", async () => {
    const captures: Capture[] = [];
    const provider = makeProvider(
      {
        "/health": () => jsonResponse(HEALTH_OK),
        "/v1/models": () => jsonResponse(MODELS_RESPONSE),
        "/v1/audio/translations": () => jsonResponse({ text: "translated" }),
      },
      captures,
    );

    const result = await provider.translate({ file: new Uint8Array([1]), model: "whisper-tiny" });
    expect(result.text).toBe("translated");
    expect(captures.some((c) => c.url.endsWith("/v1/audio/translations"))).toBe(true);
  });

  it("throws UnsupportedCapabilityError when the model doesn't support translation", async () => {
    const provider = makeProvider({
      "/health": () => jsonResponse(HEALTH_OK),
      "/v1/models": () => jsonResponse(MODELS_RESPONSE),
    });

    await expect(
      provider.translate({ file: new Uint8Array([1]), model: "no-frills-model" }),
    ).rejects.toBeInstanceOf(UnsupportedCapabilityError);
  });
});

describe("SttServerProvider — translation targets", () => {
  const translating = (target_languages: string[] | null | undefined, status = "supported") => ({
    status,
    ...(target_languages === undefined ? {} : { target_languages }),
  });
  const modelsWith = (translation: Record<string, unknown>) => ({
    object: "list",
    data: [{ id: "m", default: true, capabilities: { translation, language_hint: { status: "supported" } } }],
  });
  const providerFor = (translation: Record<string, unknown>, captures: Capture[] = []) =>
    makeProvider(
      {
        "/health": () => jsonResponse(HEALTH_OK),
        "/v1/models": () => jsonResponse(modelsWith(translation)),
        "/v1/audio/translations": () => jsonResponse({ text: "translated" }),
      },
      captures,
    );
  const posted = (captures: Capture[]) => captures.filter((c) => c.url.endsWith("/v1/audio/translations"));
  const sentTarget = (capture: Capture) => (capture.init?.body as FormData).get("target_language");
  const audio = new Uint8Array([1]);

  it("reads the model's own target list, and nothing when it does not advertise one", async () => {
    const targets = async (translation: Record<string, unknown>) =>
      (await providerFor(translation).listModels())[0]!.capabilities!.translationTargets;
    expect(await targets(translating(["en", "de"]))).toEqual(["en", "de"]);
    expect(await targets(translating(null))).toBeUndefined();
    expect(await targets(translating([]))).toBeUndefined();
    expect(await targets(translating(["en"], "unknown"))).toBeUndefined();
  });

  it("lets a model translate that only the catalog claims translates, English only", async () => {
    // The catalog view of a model that is not loaded: unverified, and it does not say into what.
    const claimed = { status: "unknown", model_claim: true, target_languages: null };
    const caps = (await providerFor(claimed).listModels())[0]!.capabilities!;
    expect(caps.translation).toBe(true);
    expect(caps.translationTargets).toBeUndefined();
    const captures: Capture[] = [];
    const provider = providerFor(claimed, captures);
    await provider.translate({ file: audio });
    expect(posted(captures)).toHaveLength(1);
    await expect(provider.translate({ file: audio, targetLanguage: "de" })).rejects.toBeInstanceOf(
      UnsupportedCapabilityError,
    );
    const denied = { status: "unsupported", model_claim: false, target_languages: [] };
    expect((await providerFor(denied).listModels())[0]!.capabilities!.translation).toBe(false);
  });

  it("sends target_language for a target the model offers", async () => {
    const captures: Capture[] = [];
    const provider = providerFor(translating(["en", "de"]), captures);
    const result = await provider.translate({ file: audio, targetLanguage: " de " });
    expect(result.text).toBe("translated");
    expect(sentTarget(posted(captures)[0]!)).toBe("de");
  });

  it("leaves the field out for English, the endpoint's default, so older servers keep working", async () => {
    const captures: Capture[] = [];
    const provider = providerFor(translating(["en", "de"]), captures);
    await provider.translate({ file: audio });
    await provider.translate({ file: audio, targetLanguage: "en" });
    expect(posted(captures)).toHaveLength(2);
    expect(posted(captures).map(sentTarget)).toEqual([null, null]);
  });

  it("refuses a target the model does not offer, without posting", async () => {
    const captures: Capture[] = [];
    const provider = providerFor(translating(["en", "de"]), captures);
    const error = await provider.translate({ file: audio, targetLanguage: "fr" }).catch((e) => e);
    expect(error).toBeInstanceOf(UnsupportedCapabilityError);
    expect(error.message).toContain("en, de");
    expect(posted(captures)).toHaveLength(0);
  });

  it("treats a translating model with no advertised list as English only", async () => {
    const captures: Capture[] = [];
    const provider = providerFor(translating(null), captures);
    await expect(provider.translate({ file: audio, targetLanguage: "de" })).rejects.toBeInstanceOf(
      UnsupportedCapabilityError,
    );
    await provider.translate({ file: audio, targetLanguage: "en" });
    expect(posted(captures)).toHaveLength(1);
  });

  it("does not refuse a target equal to the source language, which the server transcribes", async () => {
    const captures: Capture[] = [];
    const provider = providerFor(translating(["en"]), captures);
    await provider.translate({ file: audio, language: "fr-FR", targetLanguage: "fr" });
    expect(sentTarget(posted(captures)[0]!)).toBe("fr");
  });

  it("passes the server's unsupported_target_language through with its code", async () => {
    const provider = makeProvider({
      "/health": () => jsonResponse(HEALTH_OK),
      "/v1/models": () => jsonResponse(modelsWith(translating(["en", "de"]))),
      "/v1/audio/translations": () =>
        jsonResponse({ error: { code: "unsupported_target_language", message: "no" } }, 422),
    });
    const error = await provider.translate({ file: audio, targetLanguage: "de" }).catch((e) => e);
    expect(error.code).toBe("unsupported_target_language");
    expect(error.status).toBe(422);
  });
});

describe("SttServerProvider — error mapping", () => {
  const cases: Array<{
    code: string;
    status: number;
    ctor: new (...args: any[]) => Error;
    retryable: boolean;
  }> = [
    { code: "server_not_ready", status: 503, ctor: ServerNotReadyError, retryable: false },
    { code: "model_loading", status: 503, ctor: ModelLoadingError, retryable: true },
    { code: "model_not_installed", status: 404, ctor: ModelNotInstalledError, retryable: false },
    {
      code: "unsupported_capability",
      status: 422,
      ctor: ServerUnsupportedCapabilityError,
      retryable: false,
    },
    { code: "queue_full", status: 429, ctor: ServerBusyError, retryable: true },
    { code: "engine_busy", status: 503, ctor: ServerBusyError, retryable: true },
    { code: "admin_required", status: 403, ctor: AdminRequiredError, retryable: false },
    { code: "unauthorized", status: 401, ctor: UnauthorizedError, retryable: false },
    {
      code: "network_not_private",
      status: 403,
      ctor: NetworkNotPrivateError,
      retryable: false,
    },
  ];

  for (const { code, status, ctor, retryable } of cases) {
    it(`maps "${code}" (${status}) to ${ctor.name} with retryable=${retryable}`, async () => {
      const provider = makeProvider({
        "/health": () => jsonResponse(HEALTH_OK),
        "/v1/models": () => jsonResponse(MODELS_RESPONSE),
        "/v1/audio/transcriptions": () =>
          jsonResponse({ error: { code, message: `boom: ${code}` } }, status),
      });

      const err = await provider
        .transcribe({ file: new Uint8Array([1]), model: "whisper-tiny" })
        .catch((e) => e);

      expect(err).toBeInstanceOf(ctor);
      expect(err.code).toBe(code === "engine_busy" || code === "queue_full" ? code : code);
      expect(err.retryable).toBe(retryable);
      expect(err.status).toBe(status);
    });
  }

  it("passes an unrecognized server code through verbatim", async () => {
    const provider = makeProvider({
      "/health": () => jsonResponse(HEALTH_OK),
      "/v1/models": () => jsonResponse(MODELS_RESPONSE),
      "/v1/audio/transcriptions": () =>
        jsonResponse({ error: { code: "some_future_code", message: "new thing" } }, 500),
    });

    const err = await provider
      .transcribe({ file: new Uint8Array([1]), model: "whisper-tiny" })
      .catch((e) => e);
    expect(err.code).toBe("some_future_code");
    expect(err.retryable).toBe(false);
  });
});

describe("SttServerProvider — detectSpeech", () => {
  const VAD_RESPONSE = {
    duration: 6.165,
    speech_seconds: 5.048,
    speech_ratio: 0.8188,
    segments: [
      { start: 0.258, end: 2.942 },
      { start: 3.074, end: 5.438 },
    ],
  };

  it("posts the audio to /v1/audio/vad with the bearer token and maps the response", async () => {
    const captures: Capture[] = [];
    const provider = makeProvider(
      {
        "/health": () => jsonResponse(HEALTH_OK),
        "/v1/audio/vad": () => jsonResponse(VAD_RESPONSE),
      },
      captures,
    );

    const result = await provider.detectSpeech(new Uint8Array([1, 2, 3]));

    expect(result).toEqual({
      segments: [
        { start: 0.258, end: 2.942 },
        { start: 3.074, end: 5.438 },
      ],
      speechRatio: 0.8188,
      duration: 6.165,
    });
    const call = captures.find((c) => c.url.endsWith("/v1/audio/vad"))!;
    expect(call.init!.method).toBe("POST");
    expect((call.init!.headers as Record<string, string>).Authorization).toBe("Bearer test-token");
    const form = call.init!.body as FormData;
    expect((form.get("file") as File).name).toBe("recording.wav");
    // No model is involved, so the model list is never fetched; unset options are not sent.
    expect(captures.some((c) => c.url.endsWith("/v1/models"))).toBe(false);
    for (const field of ["threshold", "min_speech_ms", "min_silence_ms", "speech_pad_ms"]) {
      expect(form.has(field)).toBe(false);
    }
  });

  it("sends the options it is given", async () => {
    const captures: Capture[] = [];
    const provider = makeProvider(
      {
        "/health": () => jsonResponse(HEALTH_OK),
        "/v1/audio/vad": () => jsonResponse({ ...VAD_RESPONSE, segments: [] }),
      },
      captures,
    );

    const result = await provider.detectSpeech(new Blob(["x"]), {
      filename: "clip.wav",
      threshold: 0.6,
      minSpeechMs: 300,
      minSilenceMs: 150,
      speechPadMs: 40,
    });

    expect(result.segments).toEqual([]);
    const form = captures.find((c) => c.url.endsWith("/v1/audio/vad"))!.init!.body as FormData;
    expect((form.get("file") as File).name).toBe("clip.wav");
    expect(form.get("threshold")).toBe("0.6");
    expect(form.get("min_speech_ms")).toBe("300");
    expect(form.get("min_silence_ms")).toBe("150");
    expect(form.get("speech_pad_ms")).toBe("40");
  });

  it("passes the server's invalid_request_error through with its code and status", async () => {
    const provider = makeProvider({
      "/health": () => jsonResponse(HEALTH_OK),
      "/v1/audio/vad": () =>
        jsonResponse(
          { error: { code: "invalid_request_error", message: "threshold must be between 0.05 and 0.95" } },
          400,
        ),
    });

    const err = await provider.detectSpeech(new Uint8Array([1]), { threshold: 2 }).catch((e) => e);

    expect(err).toBeInstanceOf(ServerError);
    expect(err.code).toBe("invalid_request_error");
    expect(err.status).toBe(400);
  });

  it("maps an unauthorized answer to UnauthorizedError", async () => {
    const provider = makeProvider({
      "/health": () => jsonResponse(HEALTH_OK),
      "/v1/audio/vad": () => jsonResponse({ error: { code: "unauthorized", message: "no" } }, 401),
    });

    await expect(provider.detectSpeech(new Uint8Array([1]))).rejects.toBeInstanceOf(UnauthorizedError);
  });

  it("wraps a network failure as ConnectionError", async () => {
    const provider = new SttServerProvider({
      baseUrl: "http://127.0.0.1:54321",
      token: "test-token",
      fetchImpl: vi.fn(async (input: FetchInput) => {
        if (String(input).endsWith("/health")) return jsonResponse(HEALTH_OK);
        throw new TypeError("fetch failed");
      }) as unknown as typeof fetch,
    });

    await expect(provider.detectSpeech(new Uint8Array([1]))).rejects.toBeInstanceOf(ConnectionError);
  });
});

describe("SttServerProvider — embedSpeakers", () => {
  const embedding = (values: number[]) => Buffer.from(new Float32Array(values).buffer).toString("base64");
  const EMBEDDING_RESPONSE = {
    model: "campplus-voxceleb-v1",
    dim: 4,
    duration: 6.5,
    segments: [
      { start: 0.25, end: 2.5, embedding: embedding([0.5, -0.5, 0.25, 0.75]) },
      { start: 3, end: 3.25, embedding: null },
    ],
  };

  it("posts the audio and the segments to /v1/audio/embeddings and decodes the base64 embeddings", async () => {
    const captures: Capture[] = [];
    const provider = makeProvider(
      {
        "/health": () => jsonResponse(HEALTH_OK),
        "/v1/audio/embeddings": () => jsonResponse(EMBEDDING_RESPONSE),
      },
      captures,
    );

    const result = await provider.embedSpeakers(new Uint8Array([1, 2, 3]), {
      segments: [
        { start: 0.25, end: 2.5 },
        { start: 3, end: 3.25 },
      ],
    });

    expect(result).toEqual({
      model: "campplus-voxceleb-v1",
      dim: 4,
      duration: 6.5,
      segments: [
        { start: 0.25, end: 2.5, embedding: [0.5, -0.5, 0.25, 0.75] },
        { start: 3, end: 3.25, embedding: null },
      ],
    });
    const call = captures.find((c) => c.url.endsWith("/v1/audio/embeddings"))!;
    expect(call.init!.method).toBe("POST");
    expect((call.init!.headers as Record<string, string>).Authorization).toBe("Bearer test-token");
    const form = call.init!.body as FormData;
    expect((form.get("file") as File).name).toBe("recording.wav");
    expect(JSON.parse(form.get("segments") as string)).toEqual([
      { start: 0.25, end: 2.5 },
      { start: 3, end: 3.25 },
    ]);
    expect(form.get("encoding_format")).toBe("base64");
    // No model is involved, so the model list is never fetched.
    expect(captures.some((c) => c.url.endsWith("/v1/models"))).toBe(false);
  });

  it("leaves segments out so the server runs its own speech detection, and sends only start and end", async () => {
    const captures: Capture[] = [];
    const provider = makeProvider(
      {
        "/health": () => jsonResponse(HEALTH_OK),
        "/v1/audio/embeddings": () => jsonResponse({ ...EMBEDDING_RESPONSE, segments: [] }),
      },
      captures,
    );

    await provider.embedSpeakers(new Blob(["x"]), { filename: "clip.wav" });
    await provider.embedSpeakers(new Blob(["x"]), { segments: [{ start: 1, end: 2, speaker: "A" } as never] });

    const forms = captures.filter((c) => c.url.endsWith("/v1/audio/embeddings")).map((c) => c.init!.body as FormData);
    expect((forms[0]!.get("file") as File).name).toBe("clip.wav");
    expect(forms[0]!.has("segments")).toBe(false);
    expect(JSON.parse(forms[1]!.get("segments") as string)).toEqual([{ start: 1, end: 2 }]);
  });

  it("also takes plain float arrays", async () => {
    const provider = makeProvider({
      "/health": () => jsonResponse(HEALTH_OK),
      "/v1/audio/embeddings": () =>
        jsonResponse({ ...EMBEDDING_RESPONSE, segments: [{ start: 0, end: 1, embedding: [1, 0, 0, 0] }] }),
    });

    const result = await provider.embedSpeakers(new Uint8Array([1]));

    expect(result.segments[0]!.embedding).toEqual([1, 0, 0, 0]);
  });

  it("passes the server's invalid_request_error through with its code and status", async () => {
    const provider = makeProvider({
      "/health": () => jsonResponse(HEALTH_OK),
      "/v1/audio/embeddings": () =>
        jsonResponse({ error: { code: "invalid_request_error", message: "segments must be a JSON array" } }, 400),
    });

    const err = await provider.embedSpeakers(new Uint8Array([1]), { segments: [] }).catch((e) => e);

    expect(err).toBeInstanceOf(ServerError);
    expect(err.code).toBe("invalid_request_error");
    expect(err.status).toBe(400);
  });

  it("maps an unauthorized answer to UnauthorizedError and an older server's 404 to ServerError", async () => {
    const unauthorized = makeProvider({
      "/health": () => jsonResponse(HEALTH_OK),
      "/v1/audio/embeddings": () => jsonResponse({ error: { code: "unauthorized", message: "no" } }, 401),
    });
    await expect(unauthorized.embedSpeakers(new Uint8Array([1]))).rejects.toBeInstanceOf(UnauthorizedError);

    const older = makeProvider({
      "/health": () => jsonResponse(HEALTH_OK),
      "/v1/audio/embeddings": () => jsonResponse({ error: { code: "not_found", message: "no route" } }, 404),
    });
    const err = await older.embedSpeakers(new Uint8Array([1])).catch((e) => e);
    expect(err).toBeInstanceOf(ServerError);
    expect(err.status).toBe(404);
  });

  it("wraps a network failure as ConnectionError", async () => {
    const provider = new SttServerProvider({
      baseUrl: "http://127.0.0.1:54321",
      token: "test-token",
      fetchImpl: vi.fn(async (input: FetchInput) => {
        if (String(input).endsWith("/health")) return jsonResponse(HEALTH_OK);
        throw new TypeError("fetch failed");
      }) as unknown as typeof fetch,
    });

    await expect(provider.embedSpeakers(new Uint8Array([1]))).rejects.toBeInstanceOf(ConnectionError);
  });
});

describe("SttServerProvider — diarize", () => {
  const DIARIZATION_RESPONSE = {
    model: "campplus-voxceleb-v1-average-linkage",
    duration: 11.67,
    segments: [
      { type: "transcript.text.segment", id: "seg_0", start: 0, end: 2.535, speaker: "A" },
      { type: "transcript.text.segment", id: "seg_1", start: 2.935, end: 5.77, speaker: "B" },
    ],
  };
  const diarizeCalls = (captures: Capture[]) =>
    captures.filter((c) => c.url.endsWith("/v1/audio/diarize")).map((c) => c.init!.body as FormData);
  const makeDiarizer = (captures: Capture[], respond: () => Response = () => jsonResponse(DIARIZATION_RESPONSE)) =>
    makeProvider({ "/health": () => jsonResponse(HEALTH_OK), "/v1/audio/diarize": respond }, captures);

  it("posts the audio, segments and tuning to /v1/audio/diarize and returns the server's segments", async () => {
    const captures: Capture[] = [];
    const provider = makeDiarizer(captures);

    const result = await provider.diarize(new Uint8Array([1, 2, 3]), {
      segments: [
        { start: 0, end: 2.5, speaker: "x" } as never,
        { start: 3, end: 5.5 },
      ],
      threshold: 0.5,
      maxSpeakers: 3,
    });

    expect(result).toEqual(DIARIZATION_RESPONSE);
    const call = captures.find((c) => c.url.endsWith("/v1/audio/diarize"))!;
    expect(call.init!.method).toBe("POST");
    expect((call.init!.headers as Record<string, string>).Authorization).toBe("Bearer test-token");
    const form = call.init!.body as FormData;
    expect((form.get("file") as File).name).toBe("recording.wav");
    expect(JSON.parse(form.get("segments") as string)).toEqual([
      { start: 0, end: 2.5 },
      { start: 3, end: 5.5 },
    ]);
    expect(form.get("threshold")).toBe("0.5");
    expect(form.get("max_speakers")).toBe("3");
    expect(form.has("known_speaker_names[]")).toBe(false);
    // No model is involved, so the model list is never fetched.
    expect(captures.some((c) => c.url.endsWith("/v1/models"))).toBe(false);
  });

  it("sends only the file when no option is given", async () => {
    const captures: Capture[] = [];
    await makeDiarizer(captures).diarize(new Blob(["x"]), { filename: "call.wav" });

    const [form] = diarizeCalls(captures);
    expect((form!.get("file") as File).name).toBe("call.wav");
    expect([...form!.keys()]).toEqual(["file"]);
  });

  it("sends known speakers by embedding as base64 f32, one name each, in order", async () => {
    const captures: Capture[] = [];
    await makeDiarizer(captures).diarize(new Blob(["x"]), {
      knownSpeakers: [
        { name: "Ann", embedding: [0.5, -0.5] },
        { name: "Bob", embedding: new Float32Array([0.25, 0.75]) },
      ],
    });

    const [form] = diarizeCalls(captures);
    expect(form!.getAll("known_speaker_names[]")).toEqual(["Ann", "Bob"]);
    const decode = (encoded: string) => [...new Float32Array(Uint8Array.from(Buffer.from(encoded, "base64")).buffer)];
    expect(form!.getAll("known_speaker_embeddings[]").map((e) => decode(e as string))).toEqual([
      [0.5, -0.5],
      [0.25, 0.75],
    ]);
    expect(form!.has("known_speaker_references[]")).toBe(false);
  });

  it("sends known speakers by reference clip as data URLs", async () => {
    const captures: Capture[] = [];
    await makeDiarizer(captures).diarize(new Blob(["x"]), {
      knownSpeakers: [
        { name: "Ann", audio: new Uint8Array([1, 2, 3]) },
        { name: "Bob", audio: new Blob([new Uint8Array([4, 5])]) },
      ],
    });

    const [form] = diarizeCalls(captures);
    expect(form!.getAll("known_speaker_names[]")).toEqual(["Ann", "Bob"]);
    expect(form!.getAll("known_speaker_references[]")).toEqual([
      `data:audio/wav;base64,${Buffer.from([1, 2, 3]).toString("base64")}`,
      `data:audio/wav;base64,${Buffer.from([4, 5]).toString("base64")}`,
    ]);
    expect(form!.has("known_speaker_embeddings[]")).toBe(false);
  });

  it("refuses embeddings and reference clips in one call, before any request", async () => {
    const captures: Capture[] = [];
    const mixed = [
      { name: "Ann", embedding: [1] },
      { name: "Bob", audio: new Uint8Array([1]) },
    ] as never;

    await expect(makeDiarizer(captures).diarize(new Blob(["x"]), { knownSpeakers: mixed })).rejects.toBeInstanceOf(TypeError);
    expect(diarizeCalls(captures)).toHaveLength(0);
  });

  it("passes the server's invalid_request_error through with its code and status", async () => {
    const provider = makeDiarizer([], () =>
      jsonResponse({ error: { code: "invalid_request_error", message: "max_speakers must be a whole number" } }, 400),
    );

    const err = await provider.diarize(new Uint8Array([1]), { maxSpeakers: 0 }).catch((e) => e);

    expect(err).toBeInstanceOf(ServerError);
    expect(err.code).toBe("invalid_request_error");
    expect(err.status).toBe(400);
  });

  it("maps an unauthorized answer to UnauthorizedError and an older server's 404 to ServerError", async () => {
    const unauthorized = makeDiarizer([], () => jsonResponse({ error: { code: "unauthorized", message: "no" } }, 401));
    await expect(unauthorized.diarize(new Uint8Array([1]))).rejects.toBeInstanceOf(UnauthorizedError);

    const older = makeDiarizer([], () => jsonResponse({ error: { code: "not_found", message: "no route" } }, 404));
    const err = await older.diarize(new Uint8Array([1])).catch((e) => e);
    expect(err).toBeInstanceOf(ServerError);
    expect(err.status).toBe(404);
  });

  it("wraps a network failure as ConnectionError", async () => {
    const provider = new SttServerProvider({
      baseUrl: "http://127.0.0.1:54321",
      token: "test-token",
      fetchImpl: vi.fn(async (input: FetchInput) => {
        if (String(input).endsWith("/health")) return jsonResponse(HEALTH_OK);
        throw new TypeError("fetch failed");
      }) as unknown as typeof fetch,
    });

    await expect(provider.diarize(new Uint8Array([1]))).rejects.toBeInstanceOf(ConnectionError);
  });
});

describe("SttServerProvider — embed", () => {
  const encode = (values: number[]) => Buffer.from(new Float32Array(values).buffer).toString("base64");
  const response = (vectors: number[][], model = "nomic-embed-text-v1.5") => ({
    object: "list",
    model,
    data: vectors.map((vector, index) => ({ object: "embedding", index, embedding: encode(vector) })),
    usage: { prompt_tokens: 7, total_tokens: 7 },
  });

  it("posts a list of strings in OpenAI's shape with keep_alive and decodes the vectors in order", async () => {
    const captures: Capture[] = [];
    const body = response([
      [0.6, 0.8],
      [1, 0],
    ]);
    // Out of order on the wire: the result follows `index`.
    body.data.reverse();
    const provider = makeProvider(
      { "/health": () => jsonResponse(HEALTH_OK), "/v1/embeddings": () => jsonResponse(body) },
      captures,
    );

    const result = await provider.embed(["search_document: a", "search_document: b"], {
      model: "nomic-embed-text-v1.5",
      keepAlive: "10m",
      dimensions: 2,
    });

    expect(result.model).toBe("nomic-embed-text-v1.5");
    expect(result.dim).toBe(2);
    expect(result.embeddings).toHaveLength(2);
    expect(result.embeddings[0]![0]).toBeCloseTo(0.6);
    expect(result.embeddings[0]![1]).toBeCloseTo(0.8);
    expect(result.embeddings[1]).toEqual([1, 0]);
    expect(result.usage).toEqual({ promptTokens: 7, totalTokens: 7 });
    const call = captures.find((c) => c.url.endsWith("/v1/embeddings"))!;
    expect(call.init!.method).toBe("POST");
    const headers = call.init!.headers as Record<string, string>;
    expect(headers.Authorization).toBe("Bearer test-token");
    expect(headers["Content-Type"]).toBe("application/json");
    expect(JSON.parse(call.init!.body as string)).toEqual({
      model: "nomic-embed-text-v1.5",
      input: ["search_document: a", "search_document: b"],
      encoding_format: "base64",
      dimensions: 2,
      keep_alive: "10m",
    });
    // No model list is needed.
    expect(captures.some((c) => c.url.endsWith("/v1/models"))).toBe(false);
  });

  it("sends one string as a string and accepts float arrays too", async () => {
    const captures: Capture[] = [];
    const provider = makeProvider(
      {
        "/health": () => jsonResponse(HEALTH_OK),
        "/v1/embeddings": () =>
          jsonResponse({ object: "list", model: "m", data: [{ object: "embedding", index: 0, embedding: [0, 1] }] }),
      },
      captures,
    );
    const result = await provider.embed("search_query: hello", { model: "m", keepAlive: 0 });
    expect(result.embeddings).toEqual([[0, 1]]);
    expect(result.usage).toEqual({ promptTokens: 0, totalTokens: 0 });
    const sent = JSON.parse(captures.find((c) => c.url.endsWith("/v1/embeddings"))!.init!.body as string);
    expect(sent.input).toBe("search_query: hello");
    expect(sent.keep_alive).toBe(0);
    expect(sent).not.toHaveProperty("dimensions");
  });

  it("surfaces the server's error code, a missing model, and an unreachable server", async () => {
    const provider = makeProvider({
      "/health": () => jsonResponse(HEALTH_OK),
      "/v1/embeddings": () =>
        jsonResponse(
          {
            error: {
              code: "model_not_embedding",
              message: "The model 'qwen3-0.6b' is not an embedding model",
              type: "invalid_request_error",
              param: "model",
            },
          },
          400,
        ),
    });
    const error = await provider.embed("x", { model: "qwen3-0.6b" }).catch((e: unknown) => e);
    expect(error).toBeInstanceOf(ServerError);
    expect((error as ServerError).code).toBe("model_not_embedding");
    expect((error as ServerError).status).toBe(400);

    const missing = makeProvider({
      "/health": () => jsonResponse(HEALTH_OK),
      "/v1/embeddings": () => jsonResponse({ error: { code: "model_not_installed", message: "no" } }, 404),
    });
    await expect(missing.embed("x", { model: "nomic-embed-text-v1.5" })).rejects.toBeInstanceOf(
      ModelNotInstalledError,
    );

    const down = new SttServerProvider({
      baseUrl: "http://127.0.0.1:54321",
      token: "t",
      fetchImpl: vi.fn(async (input: FetchInput) => {
        if (String(input).endsWith("/health")) return jsonResponse(HEALTH_OK);
        throw new TypeError("fetch failed");
      }) as unknown as typeof fetch,
    });
    await expect(down.embed("x", { model: "m" })).rejects.toBeInstanceOf(ConnectionError);

    await expect(provider.embed([], { model: "m" })).rejects.toBeInstanceOf(TypeError);
    await expect(provider.embed("x", { model: "" })).rejects.toBeInstanceOf(TypeError);
  });
});
