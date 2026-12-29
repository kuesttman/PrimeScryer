use crate::AppError;

/// The source no longer exists.
pub const NOT_FOUND: &str = "ACQUISITION_SOURCE_NOT_FOUND";
/// The linked native indexer no longer exists or changed protocol.
pub const INDEXER_MISSING: &str = "ACQUISITION_SOURCE_INDEXER_MISSING";
/// Only native Torznab and Newznab configurations can be linked.
pub const INDEXER_UNSUPPORTED: &str = "ACQUISITION_SOURCE_INDEXER_UNSUPPORTED";
/// This indexer is managed or active in the native acquisition workflow.
pub const INDEXER_EDIT_BLOCKED: &str = "ACQUISITION_SOURCE_INDEXER_EDIT_BLOCKED";
/// The native indexer already has a source.
pub const ALREADY_LINKED: &str = "ACQUISITION_SOURCE_ALREADY_LINKED";
/// Revisions changed before an update could be committed.
pub const STALE: &str = "ACQUISITION_SOURCE_STALE";
/// Quota or concurrency settings are inconsistent.
pub const INVALID_LIMITS: &str = "ACQUISITION_SOURCE_INVALID_LIMITS";
/// The order is duplicated or outside supported batch sizes.
pub const INVALID_ORDER: &str = "ACQUISITION_SOURCE_INVALID_ORDER";
/// The configuration failed local validation.
pub const INVALID_CONFIGURATION: &str = "ACQUISITION_SOURCE_INVALID_CONFIGURATION";

pub const ALL: &[&str] = &[
    NOT_FOUND,
    INDEXER_MISSING,
    INDEXER_UNSUPPORTED,
    INDEXER_EDIT_BLOCKED,
    ALREADY_LINKED,
    STALE,
    INVALID_LIMITS,
    INVALID_ORDER,
    INVALID_CONFIGURATION,
];

pub fn not_found() -> AppError {
    AppError::not_found_reason(NOT_FOUND, "Acquisition source was not found")
}

pub fn missing_indexer() -> AppError {
    AppError::validation_refused(INDEXER_MISSING, "The linked indexer is unavailable")
}

pub fn unsupported_indexer() -> AppError {
    AppError::validation_refused(INDEXER_UNSUPPORTED, "Select a Torznab or Newznab indexer")
}

pub fn stale() -> AppError {
    AppError::validation_refused(STALE, "Source settings changed. Reload and try again")
}

pub fn invalid_configuration() -> AppError {
    AppError::validation_refused(INVALID_CONFIGURATION, "Check the indexer configuration")
}

#[cfg(test)]
#[test]
fn acquisition_source_reasons_are_distinct() {
    let mut seen = std::collections::HashSet::new();
    for &code in ALL {
        assert!(code.starts_with("ACQUISITION_SOURCE_"));
        assert!(
            code.bytes()
                .all(|byte| byte.is_ascii_uppercase() || byte == b'_')
        );
        assert!(seen.insert(code));
    }
}
