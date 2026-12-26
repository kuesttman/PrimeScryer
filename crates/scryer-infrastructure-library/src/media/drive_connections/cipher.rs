//! Drive credentials are sealed with the instance's key and the same helper as
//! catalog source URLs, with the key required. Errors from the helper carry
//! their own text; it is dropped and only the area's code goes out.

use std::sync::{Arc, RwLock};

use scryer_application::drive_connections::ports::{DriveResult, DriveSecretCipher};
use scryer_application::drive_connections::{SealedSecret, SecretText, refusal};

use crate::config_store::{current_encryption_key, decrypt_value, encrypt_value};
use crate::encryption::EncryptionKey;

/// Label the helper would put in its own error; never surfaced.
const LABEL: &str = "drive credential";

#[derive(Clone)]
pub struct KeyedDriveSecretCipher {
    key: Arc<RwLock<Option<EncryptionKey>>>,
}

impl std::fmt::Debug for KeyedDriveSecretCipher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KeyedDriveSecretCipher")
            .finish_non_exhaustive()
    }
}

impl KeyedDriveSecretCipher {
    pub fn new(key: Arc<RwLock<Option<EncryptionKey>>>) -> Self {
        Self { key }
    }

    fn key(&self) -> DriveResult<EncryptionKey> {
        current_encryption_key(&self.key)
            .ok()
            .flatten()
            .ok_or(refusal::ENCRYPTION_KEY_UNAVAILABLE)
    }
}

impl DriveSecretCipher for KeyedDriveSecretCipher {
    fn seal(&self, secret: &SecretText) -> DriveResult<SealedSecret> {
        let key = self.key()?;
        encrypt_value(Some(&key), secret.expose(), LABEL, true)
            .map(SealedSecret::new)
            .map_err(|_| refusal::ENCRYPTION_KEY_UNAVAILABLE)
    }

    fn open(&self, secret: &SealedSecret) -> DriveResult<SecretText> {
        let key = self.key()?;
        decrypt_value(Some(&key), secret.stored().to_owned(), LABEL, true)
            .map(SecretText::new)
            .map_err(|_| refusal::SECRET_UNREADABLE)
    }
}
