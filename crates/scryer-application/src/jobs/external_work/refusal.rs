//! Stable external work validation reasons.

/// A required label is blank, too long or contains control characters.
pub const INVALID_TEXT: &str = "EXTERNAL_WORK_INVALID_TEXT";
/// A URL contains user information.
pub const CREDENTIAL_URL: &str = "EXTERNAL_WORK_CREDENTIAL_URL";
/// The kind is not a short SCREAMING_SNAKE identifier.
pub const INVALID_KIND: &str = "EXTERNAL_WORK_INVALID_KIND";
/// The signal timeout is outside 1 through 60 minutes.
pub const INVALID_TIMEOUT: &str = "EXTERNAL_WORK_INVALID_TIMEOUT";
/// Negative, out-of-range or inconsistent progress.
pub const INVALID_PROGRESS: &str = "EXTERNAL_WORK_INVALID_PROGRESS";
/// More than twenty recent items were supplied.
pub const TOO_MANY_ITEMS: &str = "EXTERNAL_WORK_TOO_MANY_ITEMS";
/// The id does not identify active external work.
pub const NOT_ACTIVE: &str = "EXTERNAL_WORK_NOT_ACTIVE";
/// The stored run or its progress cannot identify valid external work.
pub const INVALID_RECORD: &str = "EXTERNAL_WORK_INVALID_RECORD";
/// No report has arrived for more than a day.
pub const ORPHANED: &str = "EXTERNAL_WORK_ORPHANED";
/// The run is already stopping.
pub const STOPPING: &str = "EXTERNAL_WORK_STOPPING";
/// The maximum number of simultaneous external runs was reached.
pub const CAPACITY: &str = "EXTERNAL_WORK_CAPACITY";

pub const ALL: &[&str] = &[
    INVALID_TEXT,
    CREDENTIAL_URL,
    INVALID_KIND,
    INVALID_TIMEOUT,
    INVALID_PROGRESS,
    TOO_MANY_ITEMS,
    NOT_ACTIVE,
    INVALID_RECORD,
    ORPHANED,
    STOPPING,
    CAPACITY,
];

#[test]
fn external_work_reasons_are_distinct_and_prefixed() {
    let mut seen = std::collections::HashSet::new();
    for code in ALL {
        assert!(code.starts_with("EXTERNAL_WORK_"));
        assert!(code.bytes().all(|b| b.is_ascii_uppercase() || b == b'_'));
        assert!(seen.insert(code));
    }
}
