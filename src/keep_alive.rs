use serde::{Deserialize, Serialize};
use serde_json::Value;

/// How long the server keeps a model loaded after a call, in Ollama's values:
/// `"30m"`, `"1h"`, `300` (seconds), `-1` or `"forever"` (never unload), `0` (unload now).
///
/// The SDK passes it to the server unchanged; the server checks it and answers 400
/// `invalid_keep_alive` when it is not usable.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct KeepAlive(Value);

impl KeepAlive {
    /// A duration as text: `"30m"`, `"90s"`, `"1h"`.
    pub fn text(value: impl Into<String>) -> Self {
        KeepAlive(Value::String(value.into()))
    }

    /// A number of seconds.
    pub fn seconds(seconds: i64) -> Self {
        KeepAlive(Value::from(seconds))
    }

    /// A number of minutes, sent as `"<n>m"`.
    pub fn minutes(minutes: u64) -> Self {
        KeepAlive::text(format!("{minutes}m"))
    }

    /// Never unload.
    pub fn forever() -> Self {
        KeepAlive(Value::from(-1))
    }

    /// Unload as soon as the call ends.
    pub fn unload_now() -> Self {
        KeepAlive(Value::from(0))
    }

    /// The value as it is sent.
    pub fn as_json(&self) -> &Value {
        &self.0
    }
}

impl From<&str> for KeepAlive {
    fn from(value: &str) -> Self {
        KeepAlive::text(value)
    }
}

impl From<std::time::Duration> for KeepAlive {
    fn from(value: std::time::Duration) -> Self {
        KeepAlive::text(format!("{}s", value.as_secs()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sends_the_values_unchanged() {
        assert_eq!(serde_json::to_string(&KeepAlive::text("30m")).unwrap(), r#""30m""#);
        assert_eq!(serde_json::to_string(&KeepAlive::minutes(5)).unwrap(), r#""5m""#);
        assert_eq!(serde_json::to_string(&KeepAlive::seconds(300)).unwrap(), "300");
        assert_eq!(serde_json::to_string(&KeepAlive::forever()).unwrap(), "-1");
        assert_eq!(serde_json::to_string(&KeepAlive::unload_now()).unwrap(), "0");
        let from_duration: KeepAlive = std::time::Duration::from_secs(90).into();
        assert_eq!(from_duration, KeepAlive::text("90s"));
    }
}
