//! The catalog source URL cipher: the instance's at-rest key and the same
//! helper as every other configuration secret, with the key required.
//!
//! Errors from the helper carry their own text; it is dropped here and only
//! the area's code goes out, so neither a URL nor a cipher detail reaches a
//! log or a caller.

use std::sync::{Arc, RwLock};

use scryer_application::catalog_sources::ports::EncryptedSourceUrl;
use scryer_application::catalog_sources::refusal::{self, CatalogRefusal};
use scryer_application::catalog_sources::{SourceUrl, SourceUrlCipher};

use crate::config_store::{current_encryption_key, decrypt_value, encrypt_value};
use crate::encryption::EncryptionKey;

/// Label the helper would put in its own error; never surfaced.
const LABEL: &str = "catalog source url";

/// Seals and opens source URLs with the instance's key.
#[derive(Clone)]
pub struct KeyedSourceUrlCipher {
    directory: Option<std::path::PathBuf>,
    key: Arc<RwLock<Option<EncryptionKey>>>,
}

impl std::fmt::Debug for KeyedSourceUrlCipher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KeyedSourceUrlCipher")
            .finish_non_exhaustive()
    }
}

impl KeyedSourceUrlCipher {
    /// The cipher over the instance's key state, the one every
    /// configuration secret uses.
    pub fn new(key: Arc<RwLock<Option<EncryptionKey>>>) -> Self {
        Self {
            key,
            directory: None,
        }
    }

    pub fn with_data_dir(mut self, path: &std::path::Path) -> Self {
        self.directory = Some(path.join("catalog-source-files"));
        self
    }

    fn key(&self) -> Result<EncryptionKey, CatalogRefusal> {
        current_encryption_key(&self.key)
            .ok()
            .flatten()
            .ok_or(CatalogRefusal::new(refusal::ENCRYPTION_KEY_UNAVAILABLE))
    }
}

impl SourceUrlCipher for KeyedSourceUrlCipher {
    fn file_vault(&self) -> Result<FileVault, CatalogRefusal> {
        let directory = self
            .directory
            .clone()
            .ok_or(CatalogRefusal::new(refusal::FILE_STORAGE_FAILED))?;
        Ok(FileVault::new(directory, Arc::new(VaultKey(self.key()?))))
    }

    fn encrypt(&self, url: &SourceUrl) -> Result<EncryptedSourceUrl, CatalogRefusal> {
        let key = self.key()?;
        let sealed = encrypt_value(Some(&key), url.expose_raw(), LABEL, true)
            .map_err(|_| CatalogRefusal::new(refusal::ENCRYPTION_KEY_UNAVAILABLE))?;
        EncryptedSourceUrl::parse(sealed)
            .map_err(|_| CatalogRefusal::new(refusal::ENCRYPTION_KEY_UNAVAILABLE))
    }

    fn decrypt(&self, url: &EncryptedSourceUrl) -> Result<SourceUrl, CatalogRefusal> {
        let key = self.key()?;
        // The key is there: a value it does not open is unreadable, not a
        // missing key.
        let raw = decrypt_value(Some(&key), url.stored().to_owned(), LABEL, true)
            .map_err(|_| CatalogRefusal::new(refusal::URL_UNREADABLE))?;
        SourceUrl::parse(&raw)
    }
}

use scryer_application::catalog_sources::stored_files::{FileKey, FileVault};

struct VaultKey(EncryptionKey);

impl FileKey for VaultKey {
    fn seal(&self, aad: &[u8], bytes: &[u8]) -> Option<Vec<u8>> {
        self.0.seal_catalog_block(aad, bytes)
    }

    fn open(&self, aad: &[u8], bytes: &[u8]) -> Option<Vec<u8>> {
        self.0.open_catalog_block(aad, bytes)
    }
}
