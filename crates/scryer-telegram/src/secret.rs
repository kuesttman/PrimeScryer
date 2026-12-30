use std::fmt;

use zeroize::{Zeroize, Zeroizing};

use crate::{Error, Result};

/// Owned plaintext. Borrow only for the RPC or for sealing by the caller.
pub struct Secret<T: Zeroize>(Zeroizing<T>);

impl<T: Zeroize> Secret<T> {
    pub fn new(value: T) -> Self {
        Self(Zeroizing::new(value))
    }

    pub fn expose(&self) -> &T {
        &self.0
    }
}

impl<T: Zeroize> fmt::Debug for Secret<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[redacted]")
    }
}

#[derive(Debug)]
pub struct Credentials {
    pub(crate) id: Secret<i32>,
    pub(crate) hash: Secret<String>,
}

impl Credentials {
    pub fn new(id: i32, hash: Secret<String>) -> Result<Self> {
        if id <= 0 || hash.expose().trim().is_empty() {
            return Err(Error::InvalidCredentials);
        }
        Ok(Self {
            id: Secret::new(id),
            hash,
        })
    }
}
