//! STT Server's speaker calls on a finished WAV recording (its extensions to OpenAI's API): where
//! the speech is (`POST /v1/audio/vad`), a voice fingerprint per stretch (`POST
//! /v1/audio/embeddings`) and who spoke when (`POST /v1/audio/diarize`). None needs a loaded model
//! or waits behind a transcription; a server older than a call answers 404 ([`Error::Api`]). The
//! caller compares fingerprints; the server never decides who a voice is.

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use reqwest::multipart::{Form, Part};
use reqwest::Method;
use serde::{Deserialize, Deserializer, Serialize};

use crate::{Client, Error, Result};

/// A stretch of audio, in seconds from its start.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SpeechSegment {
    pub start: f64,
    pub end: f64,
}

/// `POST /v1/audio/vad`: where the speech is in a WAV file. A setting left `None` takes the
/// server's default.
#[derive(Debug, Clone)]
pub struct SpeechDetectionRequest {
    pub audio: Vec<u8>,
    pub file_name: String,
    /// The speech probability from which a frame counts as speech, 0.05 to 0.95 (0.5).
    pub threshold: Option<f64>,
    /// Shorter speech is dropped (250).
    pub min_speech_ms: Option<u32>,
    /// A shorter pause does not split the speech (100).
    pub min_silence_ms: Option<u32>,
    /// Added to both ends of every stretch (30).
    pub speech_pad_ms: Option<u32>,
}

impl SpeechDetectionRequest {
    pub fn new(audio: Vec<u8>, file_name: impl Into<String>) -> Self {
        SpeechDetectionRequest {
            audio,
            file_name: file_name.into(),
            threshold: None,
            min_speech_ms: None,
            min_silence_ms: None,
            speech_pad_ms: None,
        }
    }
}

/// The speech found in a recording.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpeechDetection {
    pub segments: Vec<SpeechSegment>,
    /// The share of the audio inside the segments, 0 to 1.
    #[serde(default)]
    pub speech_ratio: f64,
    #[serde(default)]
    pub speech_seconds: f64,
    /// The audio's length in seconds.
    #[serde(default)]
    pub duration: f64,
}

/// `POST /v1/audio/embeddings`: the voice fingerprint of each stretch of a WAV file.
#[derive(Debug, Clone)]
pub struct SpeakerEmbeddingRequest {
    pub audio: Vec<u8>,
    pub file_name: String,
    /// The stretches to fingerprint; `None`: every stretch of speech the server finds itself.
    pub segments: Option<Vec<SpeechSegment>>,
}

impl SpeakerEmbeddingRequest {
    pub fn new(audio: Vec<u8>, file_name: impl Into<String>) -> Self {
        SpeakerEmbeddingRequest {
            audio,
            file_name: file_name.into(),
            segments: None,
        }
    }
}

/// The fingerprints of a recording: unit vectors of one model. Fingerprints of different models
/// never compare, so `model` is kept beside saved ones.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpeakerEmbeddings {
    pub model: String,
    /// The length of every fingerprint.
    pub dim: usize,
    /// The audio's length in seconds.
    #[serde(default)]
    pub duration: f64,
    pub segments: Vec<SpeakerSegment>,
}

/// One stretch's fingerprint; `None` when the stretch was too short (under 0.5 s) to describe a
/// voice.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpeakerSegment {
    pub start: f64,
    pub end: f64,
    #[serde(default, deserialize_with = "embedding")]
    pub embedding: Option<Vec<f32>>,
}

/// `POST /v1/audio/diarize`: who spoke when in a WAV file. A setting left `None` takes the server's
/// default.
#[derive(Debug, Clone)]
pub struct DiarizationRequest {
    pub audio: Vec<u8>,
    pub file_name: String,
    /// The speech to label; `None`: the speech the server finds itself.
    pub segments: Option<Vec<SpeechSegment>>,
    /// Two voices are one speaker from this cosine similarity, 0.05 to 0.95 (0.4).
    pub threshold: Option<f64>,
    /// At most this many speakers, 1 to 26 (26).
    pub max_speakers: Option<u32>,
    /// Up to 26 voices to name: all by fingerprint, or all (at most four) by a clip.
    pub known_speakers: Vec<KnownSpeaker>,
}

impl DiarizationRequest {
    pub fn new(audio: Vec<u8>, file_name: impl Into<String>) -> Self {
        DiarizationRequest {
            audio,
            file_name: file_name.into(),
            segments: None,
            threshold: None,
            max_speakers: None,
            known_speakers: Vec::new(),
        }
    }
}

/// A voice the caller knows, and the name its speech is labelled with (1 to 64 characters,
/// distinct).
#[derive(Debug, Clone)]
pub enum KnownSpeaker {
    /// A fingerprint from [`Client::embed_speakers`], of the model the server uses.
    Embedding { name: String, embedding: Vec<f32> },
    /// A WAV clip of 2 to 10 s of the person speaking; the server fingerprints it.
    Reference { name: String, audio: Vec<u8> },
}

impl KnownSpeaker {
    fn name(&self) -> &str {
        match self {
            KnownSpeaker::Embedding { name, .. } | KnownSpeaker::Reference { name, .. } => name,
        }
    }
}

/// Who spoke when in a recording. There is no text: transcribe it apart and join by time.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Diarization {
    /// The engine that gave the labels.
    pub model: String,
    /// The audio's length in seconds.
    #[serde(default)]
    pub duration: f64,
    /// In time order; a stretch under 0.5 s is too short to tell and is left out.
    pub segments: Vec<DiarizedSegment>,
}

/// Who spoke between `start` and `end`: an element of OpenAI's `diarized_json` segments, without
/// the text.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DiarizedSegment {
    #[serde(default)]
    pub id: String,
    pub start: f64,
    pub end: f64,
    /// `A`, `B`, ... in order of appearance, or a known speaker's name.
    pub speaker: String,
    /// `transcript.text.segment`.
    #[serde(default, rename = "type")]
    pub kind: String,
}

/// A fingerprint as the server sends it: base64 of little-endian `f32` bytes, or a list of numbers.
fn embedding<'de, D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Option<Vec<f32>>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Sent {
        Base64(String),
        Numbers(Vec<f32>),
    }
    match Option::<Sent>::deserialize(deserializer)? {
        None => Ok(None),
        Some(Sent::Numbers(numbers)) => Ok(Some(numbers)),
        Some(Sent::Base64(text)) => {
            let bytes = STANDARD.decode(text).map_err(serde::de::Error::custom)?;
            if bytes.len() % 4 != 0 {
                return Err(serde::de::Error::custom("a fingerprint is whole 4-byte numbers"));
            }
            Ok(Some(
                bytes
                    .chunks_exact(4)
                    .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
                    .collect(),
            ))
        }
    }
}

/// Base64 of a fingerprint's little-endian `f32` bytes, as the server takes it.
fn base64_of(embedding: &[f32]) -> String {
    let bytes: Vec<u8> = embedding.iter().flat_map(|value| value.to_le_bytes()).collect();
    STANDARD.encode(bytes)
}

/// A form with the WAV file, the stretches when given, and each setting that is set.
fn file_form(
    audio: &[u8],
    file_name: &str,
    segments: Option<&[SpeechSegment]>,
    settings: &[(&'static str, Option<String>)],
) -> Result<Form> {
    let mut form = Form::new().part("file", Part::bytes(audio.to_vec()).file_name(file_name.to_owned()));
    if let Some(segments) = segments {
        form = form.text("segments", serde_json::to_string(segments)?);
    }
    for (name, value) in settings {
        if let Some(value) = value {
            form = form.text(*name, value.clone());
        }
    }
    Ok(form)
}

impl Client {
    /// True when the server has speaker fingerprints (`speaker_embedding` in its system
    /// answer); an older one does not.
    pub async fn speaker_embedding_supported(&self) -> Result<bool> {
        Ok(!self.system().await?["speaker_embedding"].is_null())
    }

    /// Where the speech is in a finished recording.
    pub async fn detect_speech(&self, request: &SpeechDetectionRequest) -> Result<SpeechDetection> {
        let form = file_form(&request.audio, &request.file_name, None, &[
            ("threshold", request.threshold.map(|v| v.to_string())),
            ("min_speech_ms", request.min_speech_ms.map(|v| v.to_string())),
            ("min_silence_ms", request.min_silence_ms.map(|v| v.to_string())),
            ("speech_pad_ms", request.speech_pad_ms.map(|v| v.to_string())),
        ])?;
        self.json(self.request(Method::POST, "/v1/audio/vad")?.multipart(form)).await
    }

    /// The voice fingerprint of each stretch of a finished recording. They come as base64 (a third
    /// of the size of the numbers) and are read back into numbers.
    pub async fn embed_speakers(&self, request: &SpeakerEmbeddingRequest) -> Result<SpeakerEmbeddings> {
        let form = file_form(&request.audio, &request.file_name, request.segments.as_deref(), &[
            ("encoding_format", Some("base64".to_owned())),
        ])?;
        self.json(self.request(Method::POST, "/v1/audio/embeddings")?.multipart(form)).await
    }

    /// Who spoke when in a finished recording: the server fingerprints the speech, groups it by
    /// voice and labels it `A`, `B`, ... or with the known speakers' names. Known speakers given
    /// both by fingerprint and by clip are [`Error::InvalidRequest`].
    pub async fn diarize(&self, request: &DiarizationRequest) -> Result<Diarization> {
        let known = &request.known_speakers;
        let clips = known.iter().filter(|speaker| matches!(speaker, KnownSpeaker::Reference { .. })).count();
        if clips > 0 && clips < known.len() {
            return Err(Error::InvalidRequest(
                "known speakers are all fingerprints or all clips, not both".into(),
            ));
        }
        let mut form = file_form(&request.audio, &request.file_name, request.segments.as_deref(), &[
            ("threshold", request.threshold.map(|v| v.to_string())),
            ("max_speakers", request.max_speakers.map(|v| v.to_string())),
        ])?;
        for speaker in known {
            form = form.text("known_speaker_names[]", speaker.name().to_owned());
        }
        for speaker in known {
            // A clip goes as a data URL, as OpenAI takes `known_speaker_references[]`.
            let (field, value) = match speaker {
                KnownSpeaker::Reference { audio, .. } => {
                    ("known_speaker_references[]", format!("data:audio/wav;base64,{}", STANDARD.encode(audio)))
                }
                KnownSpeaker::Embedding { embedding, .. } => ("known_speaker_embeddings[]", base64_of(embedding)),
            };
            form = form.text(field, value);
        }
        self.json(self.request(Method::POST, "/v1/audio/diarize")?.multipart(form)).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fingerprint_reads_from_base64_or_numbers() {
        let encoded = base64_of(&[0.5, -1.0, 0.25]);
        let answer = serde_json::json!({"model": "m", "dim": 3, "duration": 2.0, "segments": [
            {"start": 0.0, "end": 1.0, "embedding": encoded},
            {"start": 1.0, "end": 1.2, "embedding": null},
            {"start": 1.2, "end": 2.0, "embedding": [0.1, 0.2, 0.3]}
        ]});
        let read: SpeakerEmbeddings = serde_json::from_value(answer).unwrap();
        assert_eq!(read.segments[0].embedding.as_deref(), Some(&[0.5, -1.0, 0.25][..]));
        assert_eq!(read.segments[1].embedding, None, "too short to describe a voice");
        assert_eq!(read.segments[2].embedding.as_ref().map(Vec::len), Some(3));
        let broken = serde_json::json!({"start": 0.0, "end": 1.0, "embedding": "AAA="});
        assert!(serde_json::from_value::<SpeakerSegment>(broken).is_err(), "not whole 4-byte numbers");
    }
}
