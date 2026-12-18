use std::time::Duration;

use reqwest::header::HeaderMap;
use reqwest::redirect::Policy;
use reqwest::{Method, RequestBuilder, Response};
use serde::de::DeserializeOwned;
use url::Url;

use crate::{ApiKey, Error, Keys, Provider, Result, Task};

/// How long the client waits to open a connection.
const CONNECT_WITHIN: Duration = Duration::from_secs(5);

/// The single entry point to one service: STT Server (an address and an optional token) or a
/// cloud provider (its key from [`Keys`]). Every call speaks the same OpenAI-shaped contract;
/// a call the service does not offer fails with [`Error::Unsupported`].
///
/// Cheap to clone; clones share one connection pool.
#[derive(Clone, Debug)]
pub struct Client {
    base: Url,
    service: Service,
    http: reqwest::Client,
}

#[derive(Clone)]
enum Service {
    SttServer { token: Option<String> },
    Cloud { provider: Provider, keys: Keys },
}

impl std::fmt::Debug for Service {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Service::SttServer { token } => f
                .debug_struct("SttServer")
                .field("token", &token.as_ref().map(|_| "[set]"))
                .finish(),
            Service::Cloud { provider, .. } => f.debug_struct("Cloud").field("provider", provider).finish(),
        }
    }
}

fn base_url(address: &str) -> Result<Url> {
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
    Ok(base)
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
        Ok(Client {
            base: base_url(address)?,
            service: Service::SttServer {
                token: token.filter(|t| !t.is_empty()),
            },
            http,
        })
    }

    /// A client for `provider` at its own address, with its key from `keys`. The key is read
    /// on each call, so a key added later is used at once.
    pub fn cloud(provider: Provider, keys: Keys) -> Result<Self> {
        Self::cloud_at(provider, provider.address(), keys)
    }

    /// A client for `provider` at another address (a proxy, or a stand-in in tests). It never
    /// follows a redirect: a key goes only to the address it was given for.
    pub fn cloud_at(provider: Provider, address: &str, keys: Keys) -> Result<Self> {
        let http = reqwest::Client::builder()
            .connect_timeout(CONNECT_WITHIN)
            .redirect(Policy::none())
            .build()
            .map_err(|e| Error::Connection(e.to_string()))?;
        Ok(Client {
            base: base_url(address)?,
            service: Service::Cloud { provider, keys },
            http,
        })
    }

    /// The service's address.
    pub fn address(&self) -> &Url {
        &self.base
    }

    /// The cloud provider; `None` for STT Server.
    pub fn provider(&self) -> Option<Provider> {
        self.cloud_keys().map(|(provider, _)| provider)
    }

    pub(crate) fn cloud_keys(&self) -> Option<(Provider, &Keys)> {
        match &self.service {
            Service::Cloud { provider, keys } => Some((*provider, keys)),
            Service::SttServer { .. } => None,
        }
    }

    /// The provider for a `task` call: `None` for STT Server (which answers for itself), the
    /// provider when it offers the task, [`Error::Unsupported`] when it does not.
    pub(crate) fn offering(&self, task: Task) -> Result<Option<Provider>> {
        match self.provider() {
            Some(provider) if !provider.offers(task) => Err(Error::Unsupported {
                provider,
                task: task.to_string(),
            }),
            provider => Ok(provider),
        }
    }

    /// The provider's key, when it has one.
    fn key(&self) -> Result<Option<ApiKey>> {
        match self.cloud_keys() {
            Some((provider, keys)) => keys.get(provider),
            None => Ok(None),
        }
    }

    /// The headers that carry the token or the provider's key.
    pub(crate) fn auth(&self) -> Result<HeaderMap> {
        let mut headers = HeaderMap::new();
        match &self.service {
            Service::SttServer { token: Some(token) } => {
                let value = format!("Bearer {token}")
                    .parse()
                    .map_err(|_| Error::InvalidAddress("the token is not header text".into()))?;
                headers.insert(reqwest::header::AUTHORIZATION, value);
            }
            Service::SttServer { token: None } => {}
            Service::Cloud { provider, keys } => {
                let key = keys.get(*provider)?.ok_or(Error::NoKey(*provider))?;
                headers = provider.auth(&key);
            }
        }
        Ok(headers)
    }

    pub(crate) fn url(&self, path: &str) -> Result<Url> {
        self.base
            .join(path.trim_start_matches('/'))
            .map_err(|e| Error::InvalidAddress(e.to_string()))
    }

    /// A request to `path`, without the token or key.
    pub(crate) fn builder(&self, method: Method, path: &str) -> Result<RequestBuilder> {
        Ok(self.http.request(method, self.url(path)?))
    }

    /// A request to `path` on whichever service this client reaches, with its token or key.
    pub(crate) fn call(&self, method: Method, path: &str) -> Result<RequestBuilder> {
        Ok(self.builder(method, path)?.headers(self.auth()?))
    }

    /// A request for a call only STT Server has (models, loading, management, status).
    pub(crate) fn request(&self, method: Method, path: &str) -> Result<RequestBuilder> {
        if let Some(provider) = self.provider() {
            return Err(Error::Unsupported {
                provider,
                task: format!("the STT Server call {path}"),
            });
        }
        self.call(method, path)
    }

    /// Sends the request; a non-success status becomes [`Error::Api`], with the provider's key
    /// taken out of the provider's words.
    pub(crate) async fn send(&self, builder: RequestBuilder) -> Result<Response> {
        self.send_with_key(builder, self.key()?.as_ref()).await
    }

    /// [`Client::send`] for a request that carries `key`.
    pub(crate) async fn send_with_key(&self, builder: RequestBuilder, key: Option<&ApiKey>) -> Result<Response> {
        let response = builder.send().await?;
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        let body = response.text().await.unwrap_or_default();
        Err(Error::from_failure(status.as_u16(), &body, key))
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
        assert!(proxied.auth().unwrap().is_empty());
        assert!(!format!("{:?}", Client::new("http://x", Some("secret".into())).unwrap()).contains("secret"));
        assert!(Client::new("ftp://x", None).is_err());
        assert!(Client::new("not an address", None).is_err());
    }

    #[test]
    fn escapes_model_ids() {
        assert_eq!(segment("qwen3:8b"), "qwen3:8b");
        assert_eq!(segment("org/model name"), "org%2Fmodel%20name");
    }
}
