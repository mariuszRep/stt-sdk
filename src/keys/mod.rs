//! Each cloud provider's API key, kept by the SDK in a [`SecretStore`] (the Windows credential
//! store in an app, [`MemoryStore`] in tests) and in memory, so a call never waits on the store.
//!
//! A key is checked against its provider when it is added ([`Client::add_key`]). Keeping keys in
//! step with an account elsewhere is the app's job: [`Keys::put`] takes a key in and
//! [`Keys::get`] gives it back, and nothing else ever sees one. An [`ApiKey`] prints redacted
//! and cannot be serialized, so it never lands in a log line or an answer to a page.

mod store;

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex};

use reqwest::Method;
use serde::Serialize;

#[cfg(windows)]
pub use store::CredentialStore;
pub use store::{MemoryStore, SecretStore};

use crate::{Client, Error, Provider, Result};

/// A key, held so it cannot be printed by accident: `Debug` and `Display` show its last four
/// characters only, and it has no `Serialize`.
#[derive(Clone, PartialEq, Eq)]
pub struct ApiKey(String);

impl ApiKey {
    /// 8 to 512 printable ASCII characters without spaces (what providers issue); whitespace
    /// around it is dropped.
    pub fn new(text: &str) -> Result<Self> {
        let key = text.trim();
        if !(8..=512).contains(&key.len()) || !key.bytes().all(|b| (b'!'..=b'~').contains(&b)) {
            return Err(Error::InvalidKey(
                "a key is 8 to 512 letters, digits and signs, without spaces".into(),
            ));
        }
        Ok(ApiKey(key.to_owned()))
    }

    /// The key itself: for a request header, the credential store and the app's account sync.
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// What a person sees in place of the key.
    pub fn last4(&self) -> &str {
        &self.0[self.0.len() - 4..]
    }
}

impl fmt::Debug for ApiKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ApiKey(…{})", self.last4())
    }
}

impl fmt::Display for ApiKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "…{}", self.last4())
    }
}

/// What a page may learn of a key: which provider has one and its last four characters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct KeyStatus {
    pub provider: Provider,
    pub last4: String,
}

impl KeyStatus {
    fn of(provider: Provider, key: &ApiKey) -> Self {
        KeyStatus {
            provider,
            last4: key.last4().to_owned(),
        }
    }
}

/// The keys of every provider. Cheap to clone; clones share one store and one memory, so a key
/// put through any clone is used by every client built with one.
#[derive(Clone)]
pub struct Keys(Arc<Inner>);

struct Inner {
    store: Box<dyn SecretStore>,
    memory: Mutex<HashMap<Provider, ApiKey>>,
}

/// The store's name for a provider's key.
fn entry(provider: Provider) -> String {
    format!("key:{}", provider.id())
}

impl Keys {
    pub fn new(store: impl SecretStore + 'static) -> Self {
        Keys(Arc::new(Inner {
            store: Box::new(store),
            memory: Mutex::new(HashMap::new()),
        }))
    }

    /// Keys kept in memory only: gone when the process ends.
    pub fn in_memory() -> Self {
        Keys::new(MemoryStore::default())
    }

    /// Keys kept in the Windows credential store under `service` (`StanzoSDK`); a test instance
    /// gives its own name so it never touches real entries.
    #[cfg(windows)]
    pub fn credential_store(service: impl Into<String>) -> Self {
        Keys::new(CredentialStore::new(service))
    }

    fn memory(&self) -> std::sync::MutexGuard<'_, HashMap<Provider, ApiKey>> {
        self.0.memory.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Keeps `key` for `provider` without checking it: for a key that comes from the app's
    /// account. A key a person types goes through [`Client::add_key`].
    pub fn put(&self, provider: Provider, key: ApiKey) -> Result<KeyStatus> {
        self.0.store.set(&entry(provider), key.expose())?;
        let status = KeyStatus::of(provider, &key);
        self.memory().insert(provider, key);
        Ok(status)
    }

    /// The key for `provider`, from memory or, the first time, the store. An entry that is
    /// not a key (the SDK never writes one) counts as none.
    pub fn get(&self, provider: Provider) -> Result<Option<ApiKey>> {
        if let Some(key) = self.memory().get(&provider) {
            return Ok(Some(key.clone()));
        }
        let Some(key) = self.0.store.get(&entry(provider))?.and_then(|text| ApiKey::new(&text).ok()) else {
            return Ok(None);
        };
        self.memory().insert(provider, key.clone());
        Ok(Some(key))
    }

    /// Forgets the key for `provider`; one that is not there is not an error.
    pub fn remove(&self, provider: Provider) -> Result<()> {
        self.0.store.delete(&entry(provider))?;
        self.memory().remove(&provider);
        Ok(())
    }

    /// Which providers have a key, with its last four characters.
    pub fn list(&self) -> Result<Vec<KeyStatus>> {
        let mut list = Vec::new();
        for provider in Provider::ALL {
            if let Some(key) = self.get(provider)? {
                list.push(KeyStatus::of(provider, &key));
            }
        }
        Ok(list)
    }
}

impl fmt::Debug for Keys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Keys").finish_non_exhaustive()
    }
}

impl Client {
    /// Checks `key` against this client's provider and, when the provider takes it, keeps it:
    /// every call to the provider uses it from then on. A refused key is not kept
    /// ([`Error::is_key_rejected`]).
    pub async fn add_key(&self, key: &str) -> Result<KeyStatus> {
        let Some((provider, keys)) = self.cloud_keys() else {
            return Err(Error::InvalidKey(
                "a key is added to a cloud provider; STT Server takes a token, a custom endpoint its key when it is made".into(),
            ));
        };
        let key = ApiKey::new(key)?;
        let check = self
            .builder(Method::GET, provider.key_check_path())?
            .headers(provider.auth(&key));
        Client::send_with_key(check, &key).await?;
        keys.put(provider, key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_prints_redacted() {
        let key = ApiKey::new("  sk-abcdefgh1234 ").unwrap();
        assert_eq!(key.expose(), "sk-abcdefgh1234");
        assert_eq!(format!("{key:?}"), "ApiKey(…1234)");
        assert_eq!(key.to_string(), "…1234");
        assert!(ApiKey::new("short").is_err());
        assert!(ApiKey::new("has a space inside").is_err());
    }

    #[test]
    fn keys_are_kept_in_the_store_and_shared_by_clones() {
        let keys = Keys::in_memory();
        assert!(keys.get(Provider::Groq).unwrap().is_none());
        let status = keys.put(Provider::Groq, ApiKey::new("gsk-12345678").unwrap()).unwrap();
        assert_eq!(status, KeyStatus { provider: Provider::Groq, last4: "5678".into() });
        let clone = keys.clone();
        assert_eq!(clone.get(Provider::Groq).unwrap().unwrap().expose(), "gsk-12345678");
        assert_eq!(clone.list().unwrap(), vec![status]);
        keys.remove(Provider::Groq).unwrap();
        assert!(clone.get(Provider::Groq).unwrap().is_none());
        keys.remove(Provider::Groq).unwrap();
    }

    #[test]
    fn a_key_already_in_the_store_is_read_once() {
        let store = MemoryStore::default();
        store.set("key:deepgram", "dg-12345678").unwrap();
        store.set("key:openai", "not a key").unwrap();
        let keys = Keys::new(store);
        let list = keys.list().unwrap();
        assert_eq!(list.len(), 1, "an entry that is not a key counts as none");
        assert_eq!(list[0].provider, Provider::Deepgram);
    }
}
