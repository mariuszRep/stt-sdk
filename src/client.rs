use std::time::Duration;

use reqwest::{Method, RequestBuilder, Response};
use serde::de::DeserializeOwned;
use url::Url;

use crate::{Error, Result};

/// How long the client waits to open a connection.
const CONNECT_WITHIN: Duration = Duration::from_secs(5);

/// The single entry point to one STT Server: an address and an optional token.
///
/// Cheap to clone; clones share one connection pool.
#[derive(Clone, Debug)]
pub struct Client {
    base: Url,
    token: Option<String>,
    http: reqwest::Client,
}

impl Client {
    /// A client for the server at `address` (`http://127.0.0.1:8765`), with the token the
    /// server gave (`None` for a server that needs none).
    pub fn new(address: &str, token: Option<String>) -> Result<Self> {
        let http = reqwest::Client::builder()
            .connect_timeout(CONNECT_WITHIN)
            .build()
            .map_err(|e| Error::Connection(e.to_string()))?;
        Self::with_http(address, token, http)
    }

    /// A client that uses a `reqwest::Client` of the caller's (proxy, TLS or pool settings).
    pub fn with_http(address: &str, token: Option<String>, http: reqwest::Client) -> Result<Self> {
        let mut base = Url::parse(address).map_err(|e| Error::InvalidAddress(e.to_string()))?;
        if !matches!(base.scheme(), "http" | "https") {
            return Err(Error::InvalidAddress(format!(
                "{address}: the address must start with http:// or https://"
            )));
        }
        if !base.path().ends_with('/') {
            let path = format!("{}/", base.path());
            base.set_path(&path);
        }
        Ok(Client {
            base,
            token: token.filter(|t| !t.is_empty()),
            http,
        })
    }

    /// The server's address.
    pub fn address(&self) -> &Url {
        &self.base
    }

    pub(crate) fn token(&self) -> Option<&str> {
        self.token.as_deref()
    }

    pub(crate) fn url(&self, path: &str) -> Result<Url> {
        self.base
            .join(path.trim_start_matches('/'))
            .map_err(|e| Error::InvalidAddress(e.to_string()))
    }

    pub(crate) fn request(&self, method: Method, path: &str) -> Result<RequestBuilder> {
        let mut builder = self.http.request(method, self.url(path)?);
        if let Some(token) = &self.token {
            builder = builder.bearer_auth(token);
        }
        Ok(builder)
    }

    /// Sends the request; a non-success status becomes [`Error::Api`].
    pub(crate) async fn send(&self, builder: RequestBuilder) -> Result<Response> {
        let response = builder.send().await?;
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        let body = response.text().await.unwrap_or_default();
        Err(Error::from_body(status.as_u16(), &body))
    }

    /// Sends the request and reads the JSON answer.
    pub(crate) async fn json<T: DeserializeOwned>(&self, builder: RequestBuilder) -> Result<T> {
        let response = self.send(builder).await?;
        let bytes = response.bytes().await?;
        if bytes.iter().all(u8::is_ascii_whitespace) {
            return serde_json::from_str("null").map_err(Into::into);
        }
        serde_json::from_slice(&bytes).map_err(|e| {
            Error::Protocol(format!(
                "{e}: {}",
                String::from_utf8_lossy(&bytes).chars().take(300).collect::<String>()
            ))
        })
    }

    pub(crate) async fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        self.json(self.request(Method::GET, path)?).await
    }

    pub(crate) async fn post_json<T: DeserializeOwned>(
        &self,
        path: &str,
        body: &impl serde::Serialize,
    ) -> Result<T> {
        self.json(self.request(Method::POST, path)?.json(body)).await
    }

    pub(crate) async fn post_empty<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        self.json(self.request(Method::POST, path)?).await
    }

    pub(crate) async fn delete<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        self.json(self.request(Method::DELETE, path)?).await
    }
}

/// A path segment with `/`, `?`, `#` and other reserved characters escaped.
pub(crate) fn segment(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b':' => {
                out.push(byte as char)
            }
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joins_paths_under_the_address() {
        let client = Client::new("http://127.0.0.1:8765", None).unwrap();
        assert_eq!(client.url("/v1/models").unwrap().as_str(), "http://127.0.0.1:8765/v1/models");
        let proxied = Client::new("https://host/stt", Some(String::new())).unwrap();
        assert_eq!(proxied.url("/health").unwrap().as_str(), "https://host/stt/health");
        assert!(proxied.token().is_none());
        assert!(Client::new("ftp://x", None).is_err());
        assert!(Client::new("not an address", None).is_err());
    }

    #[test]
    fn escapes_model_ids() {
        assert_eq!(segment("qwen3:8b"), "qwen3:8b");
        assert_eq!(segment("org/model name"), "org%2Fmodel%20name");
    }
}
