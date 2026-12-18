//! URL text that may carry credentials.

use std::fmt;

/// URL text that must never reach a log by accident.
///
/// Provider playlists carry credentials in URLs. `Debug` and `Display` print a
/// fixed placeholder; the raw text is only reachable through
/// [`expose_raw`](Self::expose_raw), which names the intent at the call site.
#[derive(Clone, PartialEq, Eq)]
pub struct SecretUrl {
    raw: String,
}

impl SecretUrl {
    /// Wraps raw URL text.
    pub fn new(raw: impl Into<String>) -> Self {
        Self { raw: raw.into() }
    }

    /// The raw URL, credentials included. Call it only to encrypt or to use
    /// the URL; never to log it.
    pub fn expose_raw(&self) -> &str {
        &self.raw
    }

    /// Text that is safe to log.
    pub fn redacted(&self) -> String {
        "<redacted url>".to_owned()
    }
}

impl fmt::Debug for SecretUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SecretUrl({})", self.redacted())
    }
}

impl fmt::Display for SecretUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.redacted())
    }
}
