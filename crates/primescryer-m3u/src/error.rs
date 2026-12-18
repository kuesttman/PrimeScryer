//! Typed error for the one failure the parser cannot recover from.

use std::fmt;
use std::io;

/// Failure that ends the iteration. Bad input is never an error: it is counted
/// as a rejection (see [`RejectReason`](crate::RejectReason)).
#[derive(Debug)]
pub enum M3uError {
    /// The underlying reader failed. The iterator yields this once and then
    /// stops; the partially read entry is not emitted.
    Read(io::Error),
}

impl M3uError {
    /// Stable code for clients. Never match the display text instead.
    pub const fn as_code(&self) -> &'static str {
        match self {
            Self::Read(_) => "M3U_READ_FAILED",
        }
    }

    /// Kind of the underlying I/O failure.
    pub fn io_kind(&self) -> io::ErrorKind {
        match self {
            Self::Read(error) => error.kind(),
        }
    }
}

impl fmt::Display for M3uError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read(error) => write!(f, "failed to read the playlist: {}", error.kind()),
        }
    }
}

impl std::error::Error for M3uError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Read(error) => Some(error),
        }
    }
}
