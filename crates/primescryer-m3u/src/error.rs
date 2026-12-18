//! Typed errors for the failures the parser cannot recover from.

use std::fmt;
use std::io;

/// Failure that ends the iteration. Bad input is never an error: it is counted
/// as a rejection (see [`RejectReason`](crate::RejectReason)).
///
/// `Debug` and `Display` show only the kind of failure, never the message of the
/// underlying error: a reader that talks to a provider can put a URL with
/// credentials in it. [`source`](std::error::Error::source) does expose the
/// raw I/O error, so it can carry sensitive data and must not be logged.
#[non_exhaustive]
pub enum M3uError {
    /// The underlying reader failed. The iterator yields this once and then
    /// stops; the partially read entry is not emitted.
    Read(io::Error),
    /// The reader supplied more than
    /// [`M3uLimits::max_total_bytes`](crate::M3uLimits::max_total_bytes). The
    /// playlist is incomplete and must not be treated as a full snapshot.
    TotalBytesExceeded {
        /// The limit that was exceeded.
        limit: u64,
    },
}

impl M3uError {
    /// Stable code for clients. Never match the display text instead.
    pub const fn as_code(&self) -> &'static str {
        match self {
            Self::Read(_) => "M3U_READ_FAILED",
            Self::TotalBytesExceeded { .. } => "M3U_TOTAL_BYTES_EXCEEDED",
        }
    }

    /// Kind of the underlying I/O failure, for [`Read`](Self::Read).
    pub fn io_kind(&self) -> Option<io::ErrorKind> {
        match self {
            Self::Read(error) => Some(error.kind()),
            Self::TotalBytesExceeded { .. } => None,
        }
    }
}

impl fmt::Debug for M3uError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read(error) => f
                .debug_struct("M3uError::Read")
                .field("kind", &error.kind())
                .finish(),
            Self::TotalBytesExceeded { limit } => f
                .debug_struct("M3uError::TotalBytesExceeded")
                .field("limit", limit)
                .finish(),
        }
    }
}

impl fmt::Display for M3uError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read(error) => write!(f, "failed to read the playlist: {}", error.kind()),
            Self::TotalBytesExceeded { limit } => {
                write!(f, "the playlist is larger than {limit} bytes")
            }
        }
    }
}

impl std::error::Error for M3uError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Read(error) => Some(error),
            Self::TotalBytesExceeded { .. } => None,
        }
    }
}
