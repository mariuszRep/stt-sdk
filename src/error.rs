use serde_json::Value;

use crate::{ApiKey, Provider, Task};

/// Every failure of the SDK, in one type.
///
/// [`Error::Api`] carries the service's own error answer, so a caller branches on `code`
/// (STT Server's `model_loading`, `engine_busy`, `invalid_keep_alive`, ...; a cloud provider's
/// `invalid_api_key`, `rate_limit_exceeded`, ...) instead of reading message text.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The service answered with an error.
    #[error("the service refused ({status} {code}): {message}")]
    Api {
        status: u16,
        code: String,
        message: String,
        details: Option<Value>,
    },
    /// The service could not be reached, or the connection broke.
    #[error("could not reach the service: {0}")]
    Connection(String),
    /// The call took longer than allowed.
    #[error("the service did not answer in time")]
    Timeout,
    /// The service answered something the SDK does not understand.
    #[error("unexpected answer from the service: {0}")]
    Protocol(String),
    /// The address given to the client is not usable.
    #[error("invalid address: {0}")]
    InvalidAddress(String),
    /// The request cannot go to this service as it is (a missing model, an audio rate it
    /// does not take).
    #[error("the request cannot be sent: {0}")]
    InvalidRequest(String),
    /// The provider does not offer this task, or the call is STT Server's only.
    #[error("{provider} does not offer {task}")]
    Unsupported { provider: Provider, task: String },
    /// No key is kept for the provider: add one first.
    #[error("no key for {0}")]
    NoKey(Provider),
    /// The text given as a key cannot be a key.
    #[error("not an API key: {0}")]
    InvalidKey(String),
    /// The credential store could not keep or read a key.
    #[error("the key store failed: {0}")]
    KeyStore(String),
    /// A file the SDK keeps (the picked models) could not be read or written.
    #[error("could not read or write the file {0}")]
    Storage(String),
    /// A long-running operation ended without success.
    #[error("operation {id} ended {state}: {message}")]
    Operation {
        id: String,
        state: String,
        code: Option<String>,
        message: String,
    },
}

impl Error {
    /// The server's error code, when it sent one.
    pub fn code(&self) -> Option<&str> {
        match self {
            Error::Api { code, .. } => Some(code),
            Error::Operation { code, .. } => code.as_deref(),
            _ => None,
        }
    }

    /// The HTTP status, when the server answered.
    pub fn status(&self) -> Option<u16> {
        match self {
            Error::Api { status, .. } => Some(*status),
            _ => None,
        }
    }

    /// True when the service is only busy loading, serving or limiting calls: wait and try
    /// again. A provider's "no credit" is not busy.
    pub fn is_busy(&self) -> bool {
        matches!(
            self.code(),
            Some(
                "model_loading"
                    | "engine_busy"
                    | "rate_limit_exceeded"
                    | "rate_limit_error"
                    | "overloaded_error"
            )
        )
    }

    /// True when a provider refused the key: 401 or 403, or Google's 400 whose details give the
    /// reason `API_KEY_INVALID` (Gemini answers an unknown key so).
    pub fn is_key_rejected(&self) -> bool {
        let google_says_invalid = match self {
            Error::Api { details: Some(details), .. } => details
                .as_array()
                .into_iter()
                .flatten()
                .any(|detail| detail["reason"] == "API_KEY_INVALID"),
            _ => false,
        };
        matches!(self.status(), Some(401 | 403)) || google_says_invalid
    }

    pub(crate) fn unsupported(provider: Provider, task: Task) -> Error {
        Error::Unsupported {
            provider,
            task: task.to_string(),
        }
    }

    /// A socket that would not open; a refusal's body has `key` taken out of it.
    pub(crate) fn from_socket(err: tokio_tungstenite::tungstenite::Error, key: Option<&ApiKey>) -> Error {
        use tokio_tungstenite::tungstenite::Error as WsError;
        match err {
            WsError::Http(response) => {
                let status = response.status().as_u16();
                let body = response
                    .body()
                    .as_ref()
                    .map(|b| String::from_utf8_lossy(b).into_owned())
                    .unwrap_or_default();
                Error::from_failure(status, &body, key)
            }
            other => Error::Connection(other.to_string()),
        }
    }

    /// The error for a failed response body, with `key` taken out of it first: a provider may
    /// repeat the key it was sent in its complaint.
    pub(crate) fn from_failure(status: u16, body: &str, key: Option<&ApiKey>) -> Error {
        match key {
            Some(key) => Error::from_body(status, &body.replace(key.expose(), "[key]")),
            None => Error::from_body(status, body),
        }
    }

    /// Builds the error for a failed response body: STT Server's and OpenAI's
    /// `{"error":{code,message}}`, Anthropic's `{"error":{type,message}}`, Deepgram's
    /// `{err_code,err_msg}` or `{category,message}`, and Google's `{"error":{status,message}}`,
    /// which Gemini's OpenAI-compatible API sends in a list.
    pub(crate) fn from_body(status: u16, body: &str) -> Error {
        let parsed: Option<Value> = serde_json::from_str(body).ok().map(|value| match value {
            Value::Array(mut list) if !list.is_empty() => list.swap_remove(0),
            other => other,
        });
        let error = parsed.as_ref().and_then(|v| v.get("error"));
        let text = |keys: &[&str]| {
            keys.iter().find_map(|key| {
                error
                    .and_then(|e| e.get(key))
                    .or_else(|| parsed.as_ref().and_then(|v| v.get(key)))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
        };
        // Google's `status` is read inside its `error` only: a top-level `status` is a state.
        let google_status = || error.and_then(|e| e["status"].as_str()).map(str::to_owned);
        let code = text(&["code", "type", "err_code", "category"])
            .or_else(google_status)
            .filter(|c| c != "error")
            .unwrap_or_else(|| format!("http_{status}"));
        let message = text(&["message", "err_msg"]).unwrap_or_else(|| {
            let trimmed = body.trim();
            if trimmed.is_empty() {
                code.clone()
            } else {
                trimmed.chars().take(500).collect()
            }
        });
        let details = error
            .and_then(|e| e.get("details"))
            .filter(|d| !d.is_null())
            .cloned();
        Error::Api {
            status,
            code,
            message,
            details,
        }
    }
}

impl From<reqwest::Error> for Error {
    fn from(err: reqwest::Error) -> Self {
        if err.is_timeout() {
            Error::Timeout
        } else if err.is_decode() {
            Error::Protocol(err.to_string())
        } else {
            Error::Connection(err.to_string())
        }
    }
}

impl From<serde_json::Error> for Error {
    fn from(err: serde_json::Error) -> Self {
        Error::Protocol(err.to_string())
    }
}

impl From<tokio_tungstenite::tungstenite::Error> for Error {
    fn from(err: tokio_tungstenite::tungstenite::Error) -> Self {
        Error::from_socket(err, None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_server_error_envelope() {
        let err = Error::from_body(
            409,
            r#"{"error":{"code":"model_loading","message":"loading","details":{"model":"x"}}}"#,
        );
        assert_eq!(err.code(), Some("model_loading"));
        assert_eq!(err.status(), Some(409));
        assert!(err.is_busy());
        match err {
            Error::Api { details, .. } => assert_eq!(details.unwrap()["model"], "x"),
            _ => unreachable!(),
        }
    }

    #[test]
    fn reads_each_providers_error_shape() {
        let anthropic = Error::from_body(
            404,
            r#"{"type":"error","error":{"type":"not_found_error","message":"model: x"}}"#,
        );
        assert_eq!(anthropic.code(), Some("not_found_error"));
        let openai = Error::from_body(
            429,
            r#"{"error":{"message":"slow down","type":"requests","code":"rate_limit_exceeded"}}"#,
        );
        assert!(openai.is_busy());
        let no_code = Error::from_body(400, r#"{"error":{"message":"bad","type":"invalid_request_error","code":null}}"#);
        assert_eq!(no_code.code(), Some("invalid_request_error"));
        let deepgram = Error::from_body(401, r#"{"err_code":"INVALID_AUTH","err_msg":"Invalid credentials.","request_id":"r"}"#);
        assert_eq!(deepgram.code(), Some("INVALID_AUTH"));
        assert!(deepgram.is_key_rejected());
        assert!(deepgram.to_string().contains("Invalid credentials."));
        let newer = Error::from_body(400, r#"{"category":"INVALID_QUERY","message":"bad model"}"#);
        assert_eq!(newer.code(), Some("INVALID_QUERY"));
        let gemini = Error::from_body(400, r#"[{"error":{"code":400,"message":"API key not valid. Please pass a valid API key.",
            "status":"INVALID_ARGUMENT","details":[{"@type":"type.googleapis.com/google.rpc.ErrorInfo","reason":"API_KEY_INVALID"}]}}]"#);
        assert_eq!(gemini.code(), Some("INVALID_ARGUMENT"));
        assert!(gemini.to_string().contains("API key not valid"));
        assert!(gemini.is_key_rejected(), "Gemini refuses a key with a 400");
        let openrouter = Error::from_body(402, r#"{"error":{"code":402,"message":"Insufficient credits"}}"#);
        assert_eq!(openrouter.code(), Some("http_402"));
        assert!(!openrouter.is_key_rejected() && !openrouter.is_busy());
    }

    #[test]
    fn a_key_repeated_in_a_complaint_is_taken_out() {
        let key = ApiKey::new("sk-secret-1234").unwrap();
        let err = Error::from_failure(400, r#"{"error":{"message":"bad key sk-secret-1234"}}"#, Some(&key));
        assert!(!err.to_string().contains("sk-secret"));
        assert!(err.to_string().contains("[key]"));
    }

    #[test]
    fn a_plain_body_still_makes_an_error() {
        let err = Error::from_body(502, "bad gateway");
        assert_eq!(err.code(), Some("http_502"));
        assert!(err.to_string().contains("bad gateway"));
    }
}
