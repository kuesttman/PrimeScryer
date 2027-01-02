//! Stable reasons for refused library rule changes. A released code is API.

/// The rules changed after the revision the caller read.
pub const STALE_REVISION: &str = "LIBRARY_RULES_STALE_REVISION";
/// A list of accepted formats has no entries.
pub const EMPTY_ALLOWLIST: &str = "LIBRARY_RULES_EMPTY_ALLOWLIST";
/// A video or audio codec is not one file analysis reports.
pub const UNKNOWN_CODEC: &str = "LIBRARY_RULES_UNKNOWN_CODEC";
/// A container code is malformed or does not identify a video container.
pub const INVALID_CONTAINER: &str = "LIBRARY_RULES_INVALID_CONTAINER";
/// A preferred or tie-breaking container is not among the accepted containers.
pub const CONTAINER_NOT_ALLOWED: &str = "LIBRARY_RULES_CONTAINER_NOT_ALLOWED";
/// A list has more entries than allowed.
pub const LIMIT_OUT_OF_RANGE: &str = "LIBRARY_RULES_LIMIT_OUT_OF_RANGE";
/// The library named by the scope does not exist.
pub const SCOPE_NOT_FOUND: &str = "LIBRARY_RULES_SCOPE_NOT_FOUND";
/// The scope names both a facet and a library.
pub const SCOPE_AMBIGUOUS: &str = "LIBRARY_RULES_SCOPE_AMBIGUOUS";

pub const ALL: &[&str] = &[
    STALE_REVISION,
    EMPTY_ALLOWLIST,
    UNKNOWN_CODEC,
    INVALID_CONTAINER,
    CONTAINER_NOT_ALLOWED,
    LIMIT_OUT_OF_RANGE,
    SCOPE_NOT_FOUND,
    SCOPE_AMBIGUOUS,
];

#[test]
fn library_rule_reasons_are_distinct_and_prefixed() {
    let mut seen = std::collections::HashSet::new();
    for code in ALL {
        assert!(code.starts_with("LIBRARY_RULES_"));
        assert!(code.bytes().all(|b| b.is_ascii_uppercase() || b == b'_'));
        assert!(seen.insert(code));
    }
}
