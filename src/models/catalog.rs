//! The one list of every model a person uses: the models picked of each cloud provider, kept in
//! a file, and STT Server's models.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::Mutex;

use crate::{Client, Error, Keys, Model, Provider, Result};

/// The picks of every provider, by provider.
type Picks = BTreeMap<Provider, Vec<Model>>;

/// The master list: every model to choose from, and whether STT Server's part is in it.
#[derive(Debug, Clone)]
pub struct MasterList {
    pub models: Vec<Model>,
    pub server: ServerState,
}

/// Whether the master list holds STT Server's models.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerState {
    /// Its models are in the list.
    Reached,
    /// It did not answer; the list holds the cloud picks only. The text says why.
    Unreachable(String),
    /// The catalog has no STT Server.
    None,
}

/// The master list: the models picked of every provider that has a key, and STT Server's.
/// One catalog per picks file: two writing the same file at once may lose a pick.
///
/// When a provider is added, its live list ([`Client::models`]) is what a person picks from;
/// [`Catalog::pick`] keeps the picks in a JSON file and [`Catalog::list`] gives every pick of a
/// provider with a key plus STT Server's models, each with what it can do ([`Model::tasks`]).
/// A pick is listed at once; a provider whose key is removed drops out of the list, and its
/// picks come back with its key. The SDK keeps no model list of its own.
#[derive(Debug)]
pub struct Catalog {
    keys: Keys,
    path: PathBuf,
    server: Option<Client>,
    /// Held while the picks file is read, changed and written back.
    writing: Mutex<()>,
}

impl Catalog {
    /// A catalog for the providers in `keys`, keeping the picks in the file at `path` (made when
    /// the first pick is kept), with the models of `server` when there is one.
    pub fn new(keys: Keys, path: impl Into<PathBuf>, server: Option<Client>) -> Self {
        Catalog {
            keys,
            path: path.into(),
            server,
            writing: Mutex::new(()),
        }
    }

    /// The models picked of `provider`, with or without its key.
    pub fn picked(&self, provider: Provider) -> Result<Vec<Model>> {
        Ok(self.read()?.remove(&provider).unwrap_or_default())
    }

    /// Makes `models` the picks of `provider` (none forgets them) and keeps them in the file.
    /// Each must be one of `provider`'s ([`Model::provider`]); an id picked twice is kept once.
    pub fn pick(&self, provider: Provider, mut models: Vec<Model>) -> Result<()> {
        if let Some(model) = models.iter().find(|model| model.provider() != Some(provider)) {
            return Err(Error::InvalidRequest(format!("{} is not a model of {provider}", model.id)));
        }
        let mut seen = HashSet::new();
        models.retain(|model| seen.insert(model.id.clone()));
        let _writing = self.writing.lock().unwrap_or_else(|e| e.into_inner());
        let mut picks = self.read()?;
        if models.is_empty() {
            picks.remove(&provider);
        } else {
            picks.insert(provider, models);
        }
        self.write(&picks)
    }

    /// STT Server's models, then the picks of every provider that has a key. When STT Server cannot
    /// be reached the cloud picks are still listed and `server` says why the local part is missing.
    pub async fn list(&self) -> Result<MasterList> {
        let picks = self.read()?;
        let (mut models, server) = match &self.server {
            Some(server) => match server.models().await {
                Ok(models) => (models, ServerState::Reached),
                Err(err) => (Vec::new(), ServerState::Unreachable(err.to_string())),
            },
            None => (Vec::new(), ServerState::None),
        };
        for (provider, picked) in picks {
            if self.keys.get(provider)?.is_some() {
                models.extend(picked);
            }
        }
        Ok(MasterList { models, server })
    }

    fn failed(&self, err: impl std::fmt::Display) -> Error {
        Error::Storage(format!("{}: {err}", self.path.display()))
    }

    /// The picks in the file; none when there is no file yet.
    fn read(&self) -> Result<Picks> {
        match fs::read(&self.path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| self.failed(e)),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Picks::new()),
            Err(err) => Err(self.failed(err)),
        }
    }

    fn write(&self, picks: &Picks) -> Result<()> {
        let bytes = serde_json::to_vec_pretty(picks)?;
        self.write_whole(&bytes).map_err(|e| self.failed(e))
    }

    /// Writes `bytes` to a file of this process beside the picks file, then moves it over the old
    /// one, so the file is always whole; a failed write leaves no file behind.
    fn write_whole(&self, bytes: &[u8]) -> io::Result<()> {
        if let Some(dir) = self.path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
            fs::create_dir_all(dir)?;
        }
        let mut temp = self.path.clone().into_os_string();
        temp.push(format!(".{}.tmp", std::process::id()));
        let written = fs::File::create(&temp)
            .and_then(|mut file| file.write_all(bytes).and_then(|()| file.sync_all()))
            .and_then(|()| fs::rename(&temp, &self.path));
        if written.is_err() {
            let _ = fs::remove_file(&temp);
        }
        written
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ApiKey, ModelKind};

    fn temp_path(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("stt-sdk-catalog-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir.join("picks.json")
    }

    #[tokio::test]
    async fn an_unreachable_server_still_lists_the_cloud_picks() {
        let path = temp_path("unreachable");
        let keys = Keys::in_memory();
        keys.put(Provider::Groq, ApiKey::new("gsk-12345678").unwrap()).unwrap();
        // Nothing listens on port 1.
        let server = Client::new("http://127.0.0.1:1", None).unwrap();
        let catalog = Catalog::new(keys, &path, Some(server));
        catalog.pick(Provider::Groq, vec![Model::cloud(Provider::Groq, "llama", ModelKind::Language)]).unwrap();
        let list = catalog.list().await.unwrap();
        assert_eq!(list.models.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["llama"]);
        assert!(matches!(list.server, ServerState::Unreachable(_)), "{:?}", list.server);
        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[tokio::test]
    async fn picks_are_kept_whole_in_the_file() {
        let path = temp_path("file");
        let keys = Keys::in_memory();
        keys.put(Provider::Groq, ApiKey::new("gsk-12345678").unwrap()).unwrap();
        let catalog = Catalog::new(keys.clone(), &path, None);
        assert!(catalog.list().await.unwrap().models.is_empty(), "no file yet");

        let llama = Model::cloud(Provider::Groq, "llama", ModelKind::Language);
        catalog.pick(Provider::Groq, vec![llama.clone(), llama]).unwrap();
        let again = Catalog::new(keys, &path, None);
        let list = again.list().await.unwrap().models;
        assert_eq!(list.len(), 1, "an id picked twice is kept once");
        assert_eq!(list[0].provider(), Some(Provider::Groq));
        let files = fs::read_dir(path.parent().unwrap()).unwrap().count();
        assert_eq!(files, 1, "no temporary file is left");

        let claude = Model::cloud(Provider::Anthropic, "claude", ModelKind::Language);
        assert!(matches!(again.pick(Provider::Groq, vec![claude]), Err(Error::InvalidRequest(_))));
        again.pick(Provider::Groq, Vec::new()).unwrap();
        assert!(again.picked(Provider::Groq).unwrap().is_empty());

        fs::write(&path, "not json").unwrap();
        assert!(matches!(again.list().await, Err(Error::Storage(_))));
        let _ = fs::remove_dir_all(path.parent().unwrap());
    }
}
