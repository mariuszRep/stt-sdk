//! Deepgram's own API read into the contract: a file to `POST /v1/listen` (the audio as the
//! body, the settings in the query), live transcription over `/v1/listen` as a socket (raw PCM
//! in, `Results` out), and read-aloud by `POST /v1/speak`. Deepgram takes no prompt; the words to
//! favour go as `keyterm`.

use reqwest::header::CONTENT_TYPE;
use reqwest::RequestBuilder;
use serde_json::{json, Map, Value};
use url::Url;

use crate::{Error, LiveConfig, LiveEvent, Result, SpeechRequest, Transcription, TranscriptionRequest};

pub(crate) const LISTEN: &str = "/v1/listen";
pub(crate) const SPEAK: &str = "/v1/speak";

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
/// found out, and the words to favour.
pub(crate) fn listen(builder: RequestBuilder, request: &TranscriptionRequest) -> RequestBuilder {
    let mut query: Vec<(&str, &str)> = vec![("smart_format", "true")];
    if let Some(model) = &request.model {
        query.push(("model", model));
    }
    match &request.language {
        Some(language) => query.push(("language", language)),
        None => query.push(("detect_language", "true")),
    }
    query.extend(request.boost.iter().map(|word| ("keyterm", word.as_str())));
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
    if let Some(model) = &config.model {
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

/// A live session being read: the text Deepgram has made final in this utterance, and whether
/// audio was sent since the last commit (a commit with none gives empty text at once).
#[derive(Debug, Default)]
pub(crate) struct Live {
    utterance: u64,
    committed: String,
    revision: u64,
    unsent: bool,
}

impl Live {
    /// Audio went out.
    pub(crate) fn sent(&mut self) {
        self.unsent = true;
    }

    /// A commit went out.
    pub(crate) fn committed(&mut self) {
        self.unsent = false;
    }

    pub(crate) fn has_unsent(&self) -> bool {
        self.unsent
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
                if is_final && !text.is_empty() {
                    if !self.committed.is_empty() {
                        self.committed.push(' ');
                    }
                    self.committed.push_str(text);
                }
                if value["from_finalize"] == true {
                    self.utterance += 1;
                    self.revision = 0;
                    return LiveEvent::Final {
                        item_id,
                        text: std::mem::take(&mut self.committed),
                    };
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

    fn results(text: &str, is_final: bool, from_finalize: bool) -> Value {
        json!({
            "type": "Results", "is_final": is_final, "from_finalize": from_finalize,
            "channel": {"alternatives": [{"transcript": text}]}
        })
    }

    #[test]
    fn live_results_read_as_partials_and_a_commit_as_final() {
        let mut live = Live::default();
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
