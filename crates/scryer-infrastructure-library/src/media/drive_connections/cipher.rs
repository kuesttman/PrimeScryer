//! Drive credentials are sealed with the instance's key and the same helper as
//! catalog source URLs, with the key required. The helper takes no associated
//! data, so the domain, account and revision go inside the authenticated
//! plaintext and are checked on opening. Errors from the helper carry their own
//! text; it is dropped and only the area's code goes out.

use std::sync::{Arc, RwLock};

use scryer_application::drive_connections::ports::{DriveResult, DriveSecretCipher};
use scryer_application::drive_connections::{SealedSecret, SecretText, refusal};
use scryer_infrastructure_crypto::is_encrypted;
use serde::{Deserialize, Serialize};

use crate::config_store::{current_encryption_key, decrypt_value, encrypt_value};
use crate::encryption::EncryptionKey;

/// Label the helper would put in its own error; never surfaced.
const LABEL: &str = "drive credential";
const DOMAIN: &str = "drive";

#[derive(Serialize, Deserialize)]
struct Envelope {
    domain: String,
    account: String,
    revision: i64,
    key: String,
}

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
    fn seal(
        &self,
        account_id: &str,
        revision: i64,
        secret: &SecretText,
    ) -> DriveResult<SealedSecret> {
        let key = self.key()?;
        let envelope = serde_json::to_string(&Envelope {
            domain: DOMAIN.to_owned(),
            account: account_id.to_owned(),
            revision,
            key: secret.expose().to_owned(),
        })
        .map_err(|_| refusal::ENCRYPTION_KEY_UNAVAILABLE)?;
        encrypt_value(Some(&key), &envelope, LABEL, true)
            .map(SealedSecret::new)
            .map_err(|_| refusal::ENCRYPTION_KEY_UNAVAILABLE)
    }

    fn open(
        &self,
        account_id: &str,
        revision: i64,
        secret: &SealedSecret,
    ) -> DriveResult<SecretText> {
        let key = self.key()?;
        // The helper passes unencrypted text through; nothing here may.
        if !is_encrypted(secret.stored()) {
            return Err(refusal::SECRET_UNREADABLE);
        }
        let plain = decrypt_value(Some(&key), secret.stored().to_owned(), LABEL, true)
            .map_err(|_| refusal::SECRET_UNREADABLE)?;
        let envelope: Envelope =
            serde_json::from_str(&plain).map_err(|_| refusal::SECRET_UNREADABLE)?;
        if envelope.domain != DOMAIN
            || envelope.account != account_id
            || envelope.revision != revision
        {
            return Err(refusal::SECRET_UNREADABLE);
        }
        Ok(SecretText::new(envelope.key))
    }
}
