//! Where keys are kept: any [`SecretStore`]. The SDK brings two: the Windows credential store and
//! one in memory, for tests and for an app that keeps keys elsewhere.

use std::collections::HashMap;
use std::sync::Mutex;

use crate::Result;

/// A place that keeps small secrets by name.
pub trait SecretStore: Send + Sync {
    fn get(&self, name: &str) -> Result<Option<String>>;
    fn set(&self, name: &str, value: &str) -> Result<()>;
    /// Removes the secret; one that is not there is not an error.
    fn delete(&self, name: &str) -> Result<()>;
}

/// Secrets kept in memory only.
#[derive(Default)]
pub struct MemoryStore(Mutex<HashMap<String, String>>);

impl MemoryStore {
    fn map(&self) -> std::sync::MutexGuard<'_, HashMap<String, String>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl SecretStore for MemoryStore {
    fn get(&self, name: &str) -> Result<Option<String>> {
        Ok(self.map().get(name).cloned())
    }

    fn set(&self, name: &str, value: &str) -> Result<()> {
        self.map().insert(name.to_owned(), value.to_owned());
        Ok(())
    }

    fn delete(&self, name: &str) -> Result<()> {
        self.map().remove(name);
        Ok(())
    }
}

#[cfg(windows)]
pub use credential::CredentialStore;

#[cfg(windows)]
mod credential {
    use std::ptr::null_mut;

    use windows_sys::Win32::Foundation::{GetLastError, ERROR_NOT_FOUND, FILETIME};
    use windows_sys::Win32::Security::Credentials::{
        CredDeleteW, CredFree, CredReadW, CredWriteW, CREDENTIALW, CRED_PERSIST_LOCAL_MACHINE,
        CRED_TYPE_GENERIC,
    };

    use super::SecretStore;
    use crate::{Error, Result};

    /// The Windows credential store (Credential Manager): one generic credential per secret,
    /// named `<service>:<name>`, kept for this user on this computer.
    #[derive(Debug, Clone)]
    pub struct CredentialStore {
        service: String,
    }

    impl CredentialStore {
        /// Secrets under `service`; a test instance gives a name of its own.
        pub fn new(service: impl Into<String>) -> Self {
            CredentialStore {
                service: service.into(),
            }
        }

        fn target(&self, name: &str) -> Vec<u16> {
            wide(&format!("{}:{name}", self.service))
        }
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn failed(what: &str) -> Error {
        // SAFETY: reads the calling thread's last error code; no memory is touched.
        let code = unsafe { GetLastError() };
        Error::KeyStore(format!("could not {what} the credential (Windows error {code})"))
    }

    fn not_found() -> bool {
        // SAFETY: as in `failed`.
        unsafe { GetLastError() == ERROR_NOT_FOUND }
    }

    impl SecretStore for CredentialStore {
        fn get(&self, name: &str) -> Result<Option<String>> {
            let target = self.target(name);
            let mut credential: *mut CREDENTIALW = null_mut();
            // SAFETY: `target` is NUL-terminated and outlives the call; on success `credential`
            // points to a block Windows allocated, freed below with `CredFree`.
            if unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut credential) } == 0 {
                return if not_found() { Ok(None) } else { Err(failed("read")) };
            }
            // SAFETY: `credential` is valid until `CredFree`; its blob is `CredentialBlobSize`
            // bytes (an empty blob may be a null pointer, so it is not read).
            let bytes = unsafe {
                let c = &*credential;
                let bytes = if c.CredentialBlobSize == 0 || c.CredentialBlob.is_null() {
                    Vec::new()
                } else {
                    std::slice::from_raw_parts(c.CredentialBlob, c.CredentialBlobSize as usize)
                        .to_vec()
                };
                CredFree(credential.cast());
                bytes
            };
            String::from_utf8(bytes)
                .map(Some)
                .map_err(|_| Error::KeyStore("the credential is not text".into()))
        }

        fn set(&self, name: &str, value: &str) -> Result<()> {
            let mut target = self.target(name);
            let mut user = wide(name);
            let mut blob = value.as_bytes().to_vec();
            let credential = CREDENTIALW {
                Flags: 0,
                Type: CRED_TYPE_GENERIC,
                TargetName: target.as_mut_ptr(),
                Comment: null_mut(),
                LastWritten: FILETIME {
                    dwLowDateTime: 0,
                    dwHighDateTime: 0,
                },
                CredentialBlobSize: blob.len() as u32,
                CredentialBlob: blob.as_mut_ptr(),
                Persist: CRED_PERSIST_LOCAL_MACHINE,
                AttributeCount: 0,
                Attributes: null_mut(),
                TargetAlias: null_mut(),
                UserName: user.as_mut_ptr(),
            };
            // SAFETY: every pointer in `credential` points into a buffer above that outlives
            // the call; Windows copies what it keeps.
            if unsafe { CredWriteW(&credential, 0) } == 0 {
                return Err(failed("write"));
            }
            Ok(())
        }

        fn delete(&self, name: &str) -> Result<()> {
            let target = self.target(name);
            // SAFETY: `target` is NUL-terminated and outlives the call.
            if unsafe { CredDeleteW(target.as_ptr(), CRED_TYPE_GENERIC, 0) } == 0 && !not_found() {
                return Err(failed("delete"));
            }
            Ok(())
        }
    }
}
