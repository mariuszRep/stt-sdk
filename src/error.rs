use serde_json::Value;

/// Every failure of the SDK, in one type.
///
/// [`Error::Api`] carries STT Server's own `{"error":{code,message,details}}` answer, so a
/// caller branches on `code` (`model_loading`, `engine_busy`, `invalid_keep_alive`, ...)
/// instead of reading message text.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The server answered with an error.
    #[error("STT Server refused ({status} {code}): {message}")]
    Api {
        status: u16,
        code: String,
        message: String,
        details: Option<Value>,
    },
    /// The server could not be reached, or the connection broke.
    #[error("could not reach STT Server: {0}")]
    Connection(String),
    /// The call took longer than allowed.
    #[error("STT Server did not answer in time")]
    Timeout,
    /// The server answered something the SDK does not understand.
    #[error("unexpected answer from STT Server: {0}")]
    Protocol(String),
    /// The address given to the client is not usable.
    #[error("invalid STT Server address: {0}")]
    InvalidAddress(String),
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

    /// True when the server is only busy loading or serving: wait and try again.
    pub fn is_busy(&self) -> bool {
        matches!(self.code(), Some("model_loading" | "engine_busy"))
    }

    /// Builds the error for a failed response body.
    pub(crate) fn from_body(status: u16, body: &str) -> Error {
        let parsed: Option<Value> = serde_json::from_str(body).ok();
        let error = parsed.as_ref().and_then(|v| v.get("error"));
        let text = |key: &str| {
            error
                .and_then(|e| e.get(key))
                .and_then(Value::as_str)
                .map(str::to_owned)
        };
        let code = text("code").unwrap_or_else(|| format!("http_{status}"));
        let message = text("message").unwrap_or_else(|| {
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
        use tokio_tungstenite::tungstenite::Error as WsError;
        match err {
            WsError::Http(response) => {
                let status = response.status().as_u16();
                let body = response
                    .body()
                    .as_ref()
                    .map(|b| String::from_utf8_lossy(b).into_owned())
                    .unwrap_or_default();
                Error::from_body(status, &body)
            }
            other => Error::Connection(other.to_string()),
        }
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
    fn a_plain_body_still_makes_an_error() {
        let err = Error::from_body(502, "bad gateway");
        assert_eq!(err.code(), Some("http_502"));
        assert!(err.to_string().contains("bad gateway"));
    }
}
