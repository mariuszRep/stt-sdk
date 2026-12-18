use std::time::Duration;

use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use reqwest::redirect::Policy;
use reqwest::{Method, RequestBuilder, Response};
use serde::de::DeserializeOwned;
use url::Url;

use crate::{ApiKey, Error, Keys, Provider, Result, Task};

/// How long the client waits to open a connection.
const CONNECT_WITHIN: Duration = Duration::from_secs(5);

/// The single entry point to one service: STT Server (an address and an optional token), a
/// cloud provider (its key from [`Keys`]) or a custom OpenAI-compatible endpoint (an address and
/// an optional key). Every call speaks the same OpenAI-shaped contract; a call the service does
/// not offer fails with [`Error::Unsupported`].
///
/// Cheap to clone; clones share one connection pool.
#[derive(Clone, Debug)]
pub struct Client {
    base: Url,
    service: Service,
    http: reqwest::Client,
    /// Headers of the caller's own, sent with every call ([`Client::with_header`]).
    headers: HeaderMap,
}

#[derive(Clone)]
enum Service {
    SttServer { token: Option<String> },
    Cloud { provider: Provider, keys: Keys },
    /// A custom OpenAI-compatible endpoint: it answers for itself what it offers.
    Compatible { key: Option<ApiKey> },
}

impl std::fmt::Debug for Service {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Service::SttServer { token } => f
                .debug_struct("SttServer")
                .field("token", &token.as_ref().map(|_| "[set]"))
                .finish(),
            Service::Cloud { provider, .. } => f.debug_struct("Cloud").field("provider", provider).finish(),
            Service::Compatible { key } => f
                .debug_struct("Compatible")
                .field("key", &key.as_ref().map(|_| "[set]"))
                .finish(),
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

/// The `Authorization` header that carries `secret` as a bearer token, marked sensitive so nothing
/// prints it.
fn bearer(secret: &str) -> Result<HeaderMap> {
    let mut value: HeaderValue = format!("Bearer {secret}")
        .parse()
        .map_err(|_| Error::InvalidAddress("the token is not header text".into()))?;
    value.set_sensitive(true);
    Ok(HeaderMap::from_iter([(reqwest::header::AUTHORIZATION, value)]))
}

/// The pooled HTTP client every constructor starts from.
fn http(redirect: Policy) -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .connect_timeout(CONNECT_WITHIN)
        .redirect(redirect)
        .build()
        .map_err(|e| Error::Connection(e.to_string()))
}

/// The wire shape a call speaks: STT Server's own, or a provider's. Groq, Gemini, OpenRouter and
/// a custom endpoint speak OpenAI's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Wire {
    SttServer,
    OpenAi,
    Anthropic,
    Deepgram,
}

impl Client {
    /// A client for the server at `address` (`http://127.0.0.1:8765`), with the token the
    /// server gave (`None` for a server that needs none).
    pub fn new(address: &str, token: Option<String>) -> Result<Self> {
        Self::with_http(address, token, http(Policy::default())?)
    }

    /// A client that uses a `reqwest::Client` of the caller's (proxy, TLS or pool settings).
    pub fn with_http(address: &str, token: Option<String>, http: reqwest::Client) -> Result<Self> {
        Ok(Client {
            base: base_url(address)?,
            service: Service::SttServer {
                token: token.filter(|t| !t.is_empty()),
            },
            http,
            headers: HeaderMap::new(),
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
        Ok(Client {
            base: base_url(address)?,
            service: Service::Cloud { provider, keys },
            http: http(Policy::none())?,
            headers: HeaderMap::new(),
        })
    }

    /// A client for a custom OpenAI-compatible endpoint at `address`, its OpenAI base URL (the part
    /// before `/chat/completions`, such as `http://127.0.0.1:1234/v1`), with its key when it needs
    /// one. The endpoint answers for itself what it offers; it is never sent STT Server's calls.
    /// Like a cloud provider's client it never follows a redirect: the key goes only to `address`.
    /// The key is held by this client; [`Keys`] keeps the named providers' keys only.
    pub fn compatible(address: &str, key: Option<&str>) -> Result<Self> {
        let key = key
            .map(str::trim)
            .filter(|key| !key.is_empty())
            .map(ApiKey::new)
            .transpose()?;
        Ok(Client {
            base: base_url(address)?,
            service: Service::Compatible { key },
            http: http(Policy::none())?,
            headers: HeaderMap::new(),
        })
    }

    /// Opens the pooled connection to the service ahead of a call, so the call does not wait for
    /// it: one `HEAD` of the address, without the token or key, whatever it answers. The pool keeps
    /// the connection while it is idle (90 s). The status the service answered.
    pub async fn connect(&self) -> Result<u16> {
        Ok(self.http.head(self.base.clone()).send().await?.status().as_u16())
    }

    /// This client with a header of the caller's (an app's name for a provider that credits it)
    /// sent with every request but a live session's socket, as a clone that shares the connection
    /// pool: a header for one call is a clone made for it. The token or key always goes in its own
    /// header, whatever is set here.
    pub fn with_header(&self, name: &str, value: &str) -> Result<Self> {
        let invalid = |what: &str| Error::InvalidRequest(format!("the header {name} is not a valid {what}"));
        let name = HeaderName::from_bytes(name.as_bytes()).map_err(|_| invalid("name"))?;
        let mut value = HeaderValue::from_str(value).map_err(|_| invalid("value"))?;
        // It may carry a secret of the caller's (another service's key header): nothing prints it.
        value.set_sensitive(true);
        let mut client = self.clone();
        client.headers.insert(name, value);
        Ok(client)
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
            Service::SttServer { .. } | Service::Compatible { .. } => None,
        }
    }

    /// The wire this client speaks: STT Server's, or its provider's.
    pub(crate) fn wire(&self) -> Wire {
        match &self.service {
            Service::SttServer { .. } => Wire::SttServer,
            Service::Compatible { .. } => Wire::OpenAi,
            Service::Cloud { provider, .. } => match provider {
                Provider::OpenAi | Provider::Groq | Provider::Gemini | Provider::OpenRouter => Wire::OpenAi,
                Provider::Anthropic => Wire::Anthropic,
                Provider::Deepgram => Wire::Deepgram,
            },
        }
    }

    /// The wire a `task` call speaks: STT Server's or a custom endpoint's (each answers for
    /// itself), or the provider's when it offers the task; [`Error::Unsupported`] when it does not.
    pub(crate) fn offering(&self, task: Task) -> Result<Wire> {
        match self.provider() {
            Some(provider) if !provider.offers(task) => Err(Error::unsupported(provider, task)),
            _ => Ok(self.wire()),
        }
    }

    /// The provider's or the custom endpoint's key, when it has one.
    pub(crate) fn key(&self) -> Result<Option<ApiKey>> {
        match &self.service {
            Service::Cloud { provider, keys } => keys.get(*provider),
            Service::Compatible { key } => Ok(key.clone()),
            Service::SttServer { .. } => Ok(None),
        }
    }

    /// The headers that carry the token or the key.
    pub(crate) fn auth(&self) -> Result<HeaderMap> {
        match &self.service {
            Service::SttServer { token: Some(token) } => bearer(token),
            Service::Compatible { key: Some(key) } => bearer(key.expose()),
            Service::SttServer { token: None } | Service::Compatible { key: None } => Ok(HeaderMap::new()),
            Service::Cloud { provider, .. } => Ok(provider.auth(&self.key()?.ok_or(Error::NoKey(*provider))?)),
        }
    }

    /// The address of `path` (`/v1/...`). An address that ends at its API version (a custom
    /// endpoint's base URL, Gemini's) takes the path without its `/v1`.
    pub(crate) fn url(&self, path: &str) -> Result<Url> {
        let path = path.trim_start_matches('/');
        let versioned = match &self.service {
            Service::Compatible { .. } => true,
            Service::Cloud { provider, .. } => provider.address_has_version(),
            Service::SttServer { .. } => false,
        };
        let path = if versioned { path.strip_prefix("v1/").unwrap_or(path) } else { path };
        self.base
            .join(path)
            .map_err(|e| Error::InvalidAddress(e.to_string()))
    }

    /// A request to `path` with the caller's headers, without the token or key.
    pub(crate) fn builder(&self, method: Method, path: &str) -> Result<RequestBuilder> {
        Ok(self.http.request(method, self.url(path)?).headers(self.headers.clone()))
    }

    /// A request to `path` on whichever service this client reaches, with its token or key.
    pub(crate) fn call(&self, method: Method, path: &str) -> Result<RequestBuilder> {
        Ok(self.builder(method, path)?.headers(self.auth()?))
    }

    /// A request for a call only STT Server has (models, loading, management, status, speakers).
    pub(crate) fn request(&self, method: Method, path: &str) -> Result<RequestBuilder> {
        match &self.service {
            Service::SttServer { .. } => self.call(method, path),
            Service::Cloud { provider, .. } => Err(Error::Unsupported {
                provider: *provider,
                task: format!("the STT Server call {path}"),
            }),
            Service::Compatible { .. } => Err(Error::InvalidRequest(format!(
                "the STT Server call {path} does not go to a custom endpoint"
            ))),
        }
    }

    /// Sends the request; a non-success status becomes [`Error::Api`], with the provider's key
    /// taken out of the provider's words (the key is read only then).
    pub(crate) async fn send(&self, builder: RequestBuilder) -> Result<Response> {
        let response = builder.send().await?;
        if response.status().is_success() {
            return Ok(response);
        }
        Err(failure(response, self.key().ok().flatten().as_ref()).await)
    }

    /// [`Client::send`] for a request that carries `key`, kept or not.
    pub(crate) async fn send_with_key(builder: RequestBuilder, key: &ApiKey) -> Result<Response> {
        let response = builder.send().await?;
        if response.status().is_success() {
            return Ok(response);
        }
        Err(failure(response, Some(key)).await)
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

/// The error of a failed response, with `key` taken out of its body.
async fn failure(response: Response, key: Option<&ApiKey>) -> Error {
    let status = response.status().as_u16();
    let body = response.text().await.unwrap_or_default();
    Error::from_failure(status, &body, key)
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
    fn a_versioned_address_takes_the_paths_without_their_v1() {
        let custom = Client::compatible("http://127.0.0.1:1234/v1", Some(" sk-custom-1234 ")).unwrap();
        assert_eq!(custom.url("/v1/chat/completions").unwrap().as_str(), "http://127.0.0.1:1234/v1/chat/completions");
        assert_eq!(custom.auth().unwrap()[reqwest::header::AUTHORIZATION], "Bearer sk-custom-1234");
        assert!(!format!("{custom:?}").contains("sk-custom"));
        assert!(Client::compatible("http://x/v1", Some("")).unwrap().auth().unwrap().is_empty());
        assert!(Client::compatible("http://x/v1", Some("short")).is_err());
        let gemini = Client::cloud(Provider::Gemini, Keys::in_memory()).unwrap();
        assert_eq!(
            gemini.url("/v1/models").unwrap().as_str(),
            "https://generativelanguage.googleapis.com/v1beta/openai/models"
        );
        let openrouter = Client::cloud(Provider::OpenRouter, Keys::in_memory()).unwrap();
        assert_eq!(openrouter.url("/v1/chat/completions").unwrap().as_str(), "https://openrouter.ai/api/v1/chat/completions");
    }

    #[test]
    fn a_header_of_the_callers_goes_with_every_call_and_never_in_place_of_the_key() {
        let keys = Keys::in_memory();
        keys.put(Provider::OpenRouter, ApiKey::new("or-key-12345678").unwrap()).unwrap();
        let client = Client::cloud(Provider::OpenRouter, keys).unwrap();
        let titled = client.with_header("X-Title", "ExampleApp").unwrap();
        let request = titled.call(Method::POST, "/v1/chat/completions").unwrap().build().unwrap();
        assert_eq!(request.headers()["x-title"], "ExampleApp");
        let keyed = client.with_header("Authorization", "Bearer other").unwrap();
        let request = keyed.call(Method::POST, "/v1/chat/completions").unwrap().build().unwrap();
        assert_eq!(request.headers()[reqwest::header::AUTHORIZATION], "Bearer or-key-12345678");
        let plain = client.call(Method::POST, "/v1/chat/completions").unwrap().build().unwrap();
        assert!(plain.headers().get("x-title").is_none(), "the clone's header stays on the clone");
        assert!(client.with_header("bad name", "x").is_err());
        assert!(client.with_header("X-Title", "line\nbreak").is_err());
    }

    #[test]
    fn escapes_model_ids() {
        assert_eq!(segment("qwen3:8b"), "qwen3:8b");
        assert_eq!(segment("org/model name"), "org%2Fmodel%20name");
    }
}
