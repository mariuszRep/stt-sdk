//! Deepgram's own API read into the contract: a file to `POST /v1/listen` (the audio as the
//! body, the settings in the query), live transcription over `/v1/listen` as a socket (raw PCM
//! in, `Results` out), read-aloud by `POST /v1/speak` and its models from `GET /v1/models`.
//! Deepgram takes no prompt; the words to favour go as `keyterm`.

use std::collections::HashSet;

use reqwest::header::CONTENT_TYPE;
use reqwest::RequestBuilder;
use serde_json::{json, Map, Value};
use url::Url;

use crate::live::chosen_model;
use crate::models::speech_capabilities;
use crate::{
    Error, LiveConfig, LiveEvent, Model, ModelKind, Provider, Result, SpeechRequest, Transcription,
    TranscriptionRequest,
};

pub(crate) const LISTEN: &str = "/v1/listen";
pub(crate) const SPEAK: &str = "/v1/speak";

/// The models Deepgram lists (`GET /v1/models`), one per canonical name with every language of
/// its versions: the speech models that take a file in some version (live too when one says
/// `streaming`) and the voices that read aloud.
pub(crate) fn models(answer: &Value) -> Vec<Model> {
    let mut list: Vec<Model> = Vec::new();
    let mut take_a_file = HashSet::new();
    let rows = |part: &str| answer[part].as_array().into_iter().flatten();
    let speech = rows("stt").map(|row| (row, ModelKind::Speech));
    let voices = rows("tts").map(|row| (row, ModelKind::Voice));
    for (row, kind) in speech.chain(voices) {
        let Some(id) = row["canonical_name"].as_str() else {
            continue;
        };
        let at = list.iter().position(|model| model.id == id).unwrap_or_else(|| {
            list.push(Model::cloud(Provider::Deepgram, id, kind));
            list.len() - 1
        });
        let model = &mut list[at];
        if kind == ModelKind::Speech {
            let streaming = model.can("streaming") || row["streaming"] == true;
            model.capabilities = speech_capabilities(false, streaming, false);
            if row["batch"] == true {
                take_a_file.insert(id.to_owned());
            }
        }
        for language in row["languages"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            if !model.languages.iter().any(|known| known == language) {
                model.languages.push(language.to_owned());
            }
        }
    }
    list.retain(|model| model.kind != Some(ModelKind::Speech) || take_a_file.contains(&model.id));
    list
}

/// The audio's type, by its file name's extension.
fn audio_type(file_name: &str) -> &'static str {
    let extension = file_name.rsplit('.').next().unwrap_or_default().to_ascii_lowercase();
    match extension.as_str() {
        "wav" => "audio/wav",
        "mp3" => "audio/mpeg",
        "flac" => "audio/flac",
        "ogg" | "opus" => "audio/ogg",
        "webm" => "audio/webm",
        "m4a" | "mp4" => "audio/mp4",
        _ => "application/octet-stream",
    }
}

/// A file to transcribe: the model, punctuation and capitals, the language or that it is to be
/// found out, and the words to favour (`keyterm` on Nova-3, `keywords` on older models).
pub(crate) fn listen(builder: RequestBuilder, request: &TranscriptionRequest) -> RequestBuilder {
    let mut query: Vec<(&str, &str)> = vec![("smart_format", "true")];
    if let Some(model) = &request.model {
        query.push(("model", model));
    }
    match &request.language {
        Some(language) => query.push(("language", language)),
        None => query.push(("detect_language", "true")),
    }
    let boost = match &request.model {
        Some(model) if !model.starts_with("nova-3") => "keywords",
        _ => "keyterm",
    };
    query.extend(request.boost.iter().map(|word| (boost, word.as_str())));
    builder
        .query(&query)
        .header(CONTENT_TYPE, audio_type(&request.file_name))
        .body(request.audio.clone())
}

/// The answer's first channel's first transcript, its language and words.
pub(crate) fn transcription(answer: Value) -> Result<Transcription> {
    let channel = &answer["results"]["channels"][0];
    let best = &channel["alternatives"][0];
    let text = best["transcript"]
        .as_str()
        .ok_or_else(|| Error::Protocol("the answer holds no text".into()))?;
    Ok(Transcription {
        text: text.to_owned(),
        language: channel["detected_language"].as_str().map(str::to_owned),
        duration: answer["metadata"]["duration"].as_f64(),
        segments: None,
        words: best.get("words").cloned(),
        extra: Map::new(),
    })
}

/// Read-aloud: the voice is the model (`aura-2-thalia-en`), the format Deepgram's encoding.
pub(crate) fn speak(builder: RequestBuilder, request: &SpeechRequest) -> RequestBuilder {
    let mut query = vec![("model", request.model.as_str())];
    query.extend(match request.response_format.as_deref() {
        None => vec![],
        Some("wav") => vec![("encoding", "linear16"), ("container", "wav")],
        Some("pcm") => vec![("encoding", "linear16"), ("container", "none")],
        Some(encoding) => vec![("encoding", encoding)],
    });
    builder.query(&query).json(&json!({ "text": request.input }))
}

/// The live socket's settings: 16-bit mono PCM at the configured rate, text so far as it
/// changes, punctuation and capitals.
pub(crate) fn live_url(url: &mut Url, config: &LiveConfig) {
    let mut query = url.query_pairs_mut();
    if let Some(model) = chosen_model(config) {
        query.append_pair("model", model);
    }
    if let Some(language) = &config.language {
        query.append_pair("language", language);
    }
    query
        .append_pair("encoding", "linear16")
        .append_pair("sample_rate", &config.sample_rate.to_string())
        .append_pair("channels", "1")
        .append_pair("interim_results", "true")
        .append_pair("smart_format", "true");
}

/// Audio Deepgram has not made final for longer than this is still waiting for a `Finalize`.
const PENDING_SECONDS: f64 = 0.05;

/// A live session being read: the text Deepgram has made final in this utterance, how much
/// audio went out and how far Deepgram's final text reaches. Deepgram answers a `Finalize` only
/// while it holds audio not yet final, so a commit with none ends the utterance at once.
#[derive(Debug)]
pub(crate) struct Live {
    bytes_per_second: f64,
    sent_seconds: f64,
    final_end: f64,
    utterance: u64,
    committed: String,
    revision: u64,
    ready: Option<LiveEvent>,
}

impl Live {
    /// A session of 16-bit mono PCM at `sample_rate`.
    pub(crate) fn new(sample_rate: u32) -> Self {
        Live {
            bytes_per_second: f64::from(sample_rate.max(1)) * 2.0,
            sent_seconds: 0.0,
            final_end: 0.0,
            utterance: 0,
            committed: String::new(),
            revision: 0,
            ready: None,
        }
    }

    /// `bytes` of audio went out.
    pub(crate) fn sent(&mut self, bytes: usize) {
        self.sent_seconds += bytes as f64 / self.bytes_per_second;
    }

    /// What a commit sends: `Finalize` while Deepgram holds audio not yet final; otherwise
    /// nothing, and the utterance ends now (its event comes next, from [`Live::ready`]).
    pub(crate) fn commit(&mut self) -> Option<Value> {
        if self.sent_seconds - self.final_end > PENDING_SECONDS {
            return Some(json!({ "type": "Finalize" }));
        }
        self.ready = Some(self.end());
        None
    }

    /// An event the session made itself, before any from the socket.
    pub(crate) fn ready(&mut self) -> Option<LiveEvent> {
        self.ready.take()
    }

    /// Ends the utterance with the text made final in it.
    fn end(&mut self) -> LiveEvent {
        let item_id = format!("dg-{}", self.utterance);
        self.utterance += 1;
        self.revision = 0;
        LiveEvent::Final {
            item_id,
            text: std::mem::take(&mut self.committed),
        }
    }

    /// One message of the socket as an event. Text Deepgram makes final joins `committed`; the
    /// answer to a commit (`from_finalize`) ends the utterance as [`LiveEvent::Final`].
    pub(crate) fn event(&mut self, value: Value) -> LiveEvent {
        let item_id = format!("dg-{}", self.utterance);
        match value["type"].as_str() {
            Some("Results") => {
                let text = value["channel"]["alternatives"][0]["transcript"]
                    .as_str()
                    .unwrap_or_default();
                let is_final = value["is_final"] == true;
                if is_final {
                    let end = value["start"].as_f64().unwrap_or(0.0)
                        + value["duration"].as_f64().unwrap_or(0.0);
                    self.final_end = self.final_end.max(end);
                    if !text.is_empty() {
                        if !self.committed.is_empty() {
                            self.committed.push(' ');
                        }
                        self.committed.push_str(text);
                    }
                }
                if value["from_finalize"] == true {
                    return self.end();
                }
                self.revision += 1;
                LiveEvent::Partial {
                    item_id,
                    committed: self.committed.clone(),
                    tentative: if is_final { String::new() } else { text.to_owned() },
                    revision: self.revision,
                }
            }
            Some("Error") => LiveEvent::Error {
                code: value["variant"].as_str().unwrap_or("deepgram_error").to_owned(),
                message: value["description"]
                    .as_str()
                    .or(value["message"].as_str())
                    .unwrap_or_default()
                    .to_owned(),
            },
            _ => LiveEvent::Other(value),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Task;

    #[test]
    fn models_are_merged_by_canonical_name() {
        let answer = json!({
            "stt": [
                {"name": "nova-3", "canonical_name": "nova-3", "languages": ["en"], "batch": true, "streaming": false},
                {"name": "nova-3", "canonical_name": "nova-3", "languages": ["en", "pl"], "batch": false, "streaming": true},
                {"name": "general", "canonical_name": "whisper-large", "languages": ["en"], "batch": true, "streaming": false},
                {"name": "flux", "canonical_name": "flux-general-en", "languages": ["en"], "batch": false, "streaming": true},
            ],
            "tts": [{"name": "thalia", "canonical_name": "aura-2-thalia-en", "languages": ["en"]}],
        });
        let list = models(&answer);
        assert_eq!(crate::models::tasks_by_id(&list), [
            ("nova-3", vec![Task::Transcription, Task::Live]),
            ("whisper-large", vec![Task::Transcription]),
            ("aura-2-thalia-en", vec![Task::Speech]),
        ]);
        assert_eq!(list[0].languages, ["en", "pl"]);
        assert!(list[0].can("language_hint") && !list[0].can("prompt"), "Deepgram is sent the language, never a prompt");
        assert!(list.iter().all(|m| m.provider() == Some(Provider::Deepgram)));
    }

    fn results(text: &str, is_final: bool, from_finalize: bool) -> Value {
        json!({
            "type": "Results", "is_final": is_final, "from_finalize": from_finalize,
            "channel": {"alternatives": [{"transcript": text}]}
        })
    }

    #[test]
    fn a_commit_waits_for_deepgram_only_while_it_holds_audio() {
        let mut live = Live::new(16_000);
        assert_eq!(live.commit(), None, "nothing sent");
        assert_eq!(live.ready(), Some(LiveEvent::Final { item_id: "dg-0".into(), text: "".into() }));
        live.sent(32_000);
        assert_eq!(live.commit(), Some(json!({"type": "Finalize"})), "one second not final yet");
        let mut covered = results("all of it", true, false);
        covered["start"] = json!(0.0);
        covered["duration"] = json!(1.0);
        live.event(covered);
        assert_eq!(live.commit(), None, "Deepgram made it all final already");
        assert_eq!(live.ready(), Some(LiveEvent::Final { item_id: "dg-1".into(), text: "all of it".into() }));
        assert_eq!(live.ready(), None);
    }

    #[test]
    fn live_results_read_as_partials_and_a_commit_as_final() {
        let mut live = Live::new(16_000);
        assert_eq!(
            live.event(results("hel", false, false)),
            LiveEvent::Partial { item_id: "dg-0".into(), committed: "".into(), tentative: "hel".into(), revision: 1 }
        );
        assert_eq!(
            live.event(results("hello", true, false)),
            LiveEvent::Partial { item_id: "dg-0".into(), committed: "hello".into(), tentative: "".into(), revision: 2 }
        );
        assert_eq!(
            live.event(results("world", true, true)),
            LiveEvent::Final { item_id: "dg-0".into(), text: "hello world".into() }
        );
        assert!(matches!(live.event(results("next", false, false)), LiveEvent::Partial { item_id, .. } if item_id == "dg-1"));
        assert!(matches!(live.event(json!({"type": "Metadata"})), LiveEvent::Other(_)));
    }

    #[test]
    fn the_audio_type_comes_from_the_file_name() {
        assert_eq!(audio_type("a.WAV"), "audio/wav");
        assert_eq!(audio_type("a.mp3"), "audio/mpeg");
        assert_eq!(audio_type("noextension"), "application/octet-stream");
    }

    #[test]
    fn the_live_url_carries_the_settings() {
        let mut url = Url::parse("wss://api.deepgram.com/v1/listen").unwrap();
        live_url(&mut url, &LiveConfig { model: Some("nova-3".into()), ..Default::default() });
        let query = url.query().unwrap();
        assert!(query.contains("model=nova-3"));
        assert!(query.contains("encoding=linear16&sample_rate=16000&channels=1"));
        assert!(!query.contains("language"));
    }
}
