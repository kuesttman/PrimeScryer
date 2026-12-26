//! The service account key: parsed, held and used only to sign the token
//! assertion.

use std::fmt;
use std::sync::Arc;

use aws_lc_rs::rsa::KeyPair;
use aws_lc_rs::signature::RSA_PKCS1_SHA256;
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use serde::Deserialize;

use crate::error::DriveError;

/// A service account key file is about 2.5 KiB.
const MAX_CREDENTIAL_BYTES: usize = 64 * 1024;
const PEM_LABEL: &str = "PRIVATE KEY";
const ASSERTION_LIFETIME_SECONDS: u64 = 3600;

/// The three fields read from the file. `token_uri` and everything else are
/// ignored, so an altered file cannot redirect the signed assertion.
#[derive(Deserialize)]
struct KeyFile {
    client_email: String,
    private_key_id: String,
    private_key: String,
}

/// A parsed service account. `Debug` shows nothing of it.
#[derive(Clone)]
pub struct ServiceAccountCredential {
    client_email: String,
    private_key_id: String,
    key: Arc<KeyPair>,
}

impl fmt::Debug for ServiceAccountCredential {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ServiceAccountCredential")
            .finish_non_exhaustive()
    }
}

impl ServiceAccountCredential {
    /// Parses the JSON key file. Parser errors are dropped on purpose: they can
    /// quote the input.
    pub fn from_json(json: &str) -> Result<Self, DriveError> {
        let invalid = DriveError::CredentialInvalid;
        if json.len() > MAX_CREDENTIAL_BYTES {
            return Err(invalid);
        }
        let file: KeyFile = serde_json::from_str(json).map_err(|_| invalid)?;
        if file.client_email.trim().is_empty() || file.private_key_id.trim().is_empty() {
            return Err(invalid);
        }
        let der = decode_pem(&file.private_key).ok_or(invalid)?;
        let key = KeyPair::from_pkcs8(&der).map_err(|_| invalid)?;
        Ok(Self {
            client_email: file.client_email,
            private_key_id: file.private_key_id,
            key: Arc::new(key),
        })
    }

    pub fn client_email(&self) -> &str {
        &self.client_email
    }

    /// The RS256 JWT exchanged for an access token.
    pub(crate) fn signed_assertion(
        &self,
        audience: &str,
        scope: &str,
        issued_at: u64,
    ) -> Result<String, DriveError> {
        let header = serde_json::json!({
            "alg": "RS256",
            "typ": "JWT",
            "kid": self.private_key_id,
        });
        let claims = serde_json::json!({
            "iss": self.client_email,
            "scope": scope,
            "aud": audience,
            "iat": issued_at,
            "exp": issued_at.saturating_add(ASSERTION_LIFETIME_SECONDS),
        });
        let mut assertion = format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(header.to_string()),
            URL_SAFE_NO_PAD.encode(claims.to_string())
        );
        let mut signature = vec![0; self.key.public_modulus_len()];
        self.key
            .sign(
                &RSA_PKCS1_SHA256,
                &aws_lc_rs::rand::SystemRandom::new(),
                assertion.as_bytes(),
                &mut signature,
            )
            .map_err(|_| DriveError::CredentialInvalid)?;
        assertion.push('.');
        assertion.push_str(&URL_SAFE_NO_PAD.encode(signature));
        Ok(assertion)
    }
}

/// PKCS#8 bytes of a `PRIVATE KEY` PEM block.
fn decode_pem(pem: &str) -> Option<Vec<u8>> {
    let body = pem
        .trim()
        .strip_prefix(&format!("-----BEGIN {PEM_LABEL}-----"))?
        .strip_suffix(&format!("-----END {PEM_LABEL}-----"))?;
    let compact: String = body.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    STANDARD.decode(compact).ok()
}
