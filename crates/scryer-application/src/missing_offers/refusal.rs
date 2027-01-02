use crate::{AppError, RefusalFact};

/// The caller is not signed in with a full session or an API key.
pub const AUTHENTICATION_REQUIRED: &str = "MISSING_OFFERS_AUTHENTICATION_REQUIRED";
/// The format version, a line or a value is not one this version reads.
pub const FORMAT_UNSUPPORTED: &str = "MISSING_OFFERS_FORMAT_UNSUPPORTED";
/// The send ended early, or its closing line does not match what arrived.
pub const INCOMPLETE: &str = "MISSING_OFFERS_INCOMPLETE";
/// The send has more bytes, lines or sources than one list may hold.
pub const TOO_LARGE: &str = "MISSING_OFFERS_TOO_LARGE";
/// Another send is being received.
pub const BUSY: &str = "MISSING_OFFERS_BUSY";
/// The send would drop more than half of the stored list.
pub const SHRINK_REFUSED: &str = "MISSING_OFFERS_SHRINK_REFUSED";
/// A text has an address, a login, a key, a path or a control character.
pub const UNSAFE_TEXT: &str = "MISSING_OFFERS_UNSAFE_TEXT";
/// The list could not be stored. The send can be repeated.
pub const STORAGE_FAILED: &str = "MISSING_OFFERS_STORAGE_FAILED";

pub const ALL: &[&str] = &[
    AUTHENTICATION_REQUIRED,
    FORMAT_UNSUPPORTED,
    INCOMPLETE,
    TOO_LARGE,
    BUSY,
    SHRINK_REFUSED,
    UNSAFE_TEXT,
    STORAGE_FAILED,
];

/// Number of the refused line, counted from one.
pub const LINE_FACT: &str = "line";
/// Offers of the catalog in the stored list.
pub const STORED_FACT: &str = "stored";
/// Offers of the catalog in the refused send.
pub const RECEIVED_FACT: &str = "received";

pub(super) fn at_line(reason: &'static str, line: usize) -> AppError {
    // The text of the line never leaves the parser.
    AppError::validation_refused_with_facts(
        reason,
        "A line of the source index was refused",
        vec![RefusalFact::new(LINE_FACT, line.to_string())],
    )
}

pub fn incomplete() -> AppError {
    AppError::validation_refused(INCOMPLETE, "The source index arrived incomplete")
}

pub fn too_large() -> AppError {
    AppError::validation_refused(TOO_LARGE, "The source index is too large")
}

pub(super) fn busy() -> AppError {
    AppError::validation_refused(BUSY, "Another source index is being received")
}

pub(super) fn shrink(stored: i64, received: i64) -> AppError {
    AppError::validation_refused_with_facts(
        SHRINK_REFUSED,
        "The source index has less than half of the stored offers",
        vec![
            RefusalFact::new(STORED_FACT, stored.to_string()),
            RefusalFact::new(RECEIVED_FACT, received.to_string()),
        ],
    )
}
