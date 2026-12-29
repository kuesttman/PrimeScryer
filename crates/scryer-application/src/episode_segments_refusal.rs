/// The title and path do not name exactly one eligible catalog file.
pub const FILE_AMBIGUOUS: &str = "EPISODE_SEGMENTS_FILE_AMBIGUOUS";
/// A position does not resolve uniquely, or an episode occurs twice.
pub const EPISODE_UNRESOLVED: &str = "EPISODE_SEGMENTS_EPISODE_UNRESOLVED";
/// The catalog changed since the preview or since confirmation.
pub const PREVIEW_STALE: &str = "EPISODE_SEGMENTS_PREVIEW_STALE";
/// The operation conflicts with a protected file or an existing primary role.
pub const PROTECTED: &str = "EPISODE_SEGMENTS_PROTECTED";
/// The batch or an input row exceeds the accepted shape.
pub const INVALID_BATCH: &str = "EPISODE_SEGMENTS_INVALID_BATCH";
/// The request ID already names a different confirmation.
pub const REQUEST_CONFLICT: &str = "EPISODE_SEGMENTS_REQUEST_CONFLICT";
/// The operation could not verify whether its files are protected.
pub const LOOKUP_FAILED: &str = "EPISODE_SEGMENTS_LOOKUP_FAILED";
/// The batch ID does not name a stored confirmation.
pub const BATCH_NOT_FOUND: &str = "EPISODE_SEGMENTS_BATCH_NOT_FOUND";

/// The replacement file would have different episode links from its predecessor.
pub const REPLACEMENT_LINKS_CHANGED: &str = "EPISODE_SEGMENTS_REPLACEMENT_LINKS_CHANGED";

/// A byte-identical copy cannot inherit the source's confirmed segment record.
pub const IDENTICAL_COPY_CONFLICT: &str = "EPISODE_SEGMENTS_IDENTICAL_COPY_CONFLICT";

/// The record has no uniquely identified catalog file.
pub const ORPHANED: &str = "EPISODE_SEGMENTS_ORPHANED";

pub(crate) const IDENTICAL_COPY_CONFLICT_MESSAGE: &str = "The identical copies have conflicting episode links or segment records. Both files were preserved.";

/// Whether the refusal requires an automatic destructive action to hold.
pub(crate) fn holds_deletion(reason: Option<&str>) -> bool {
    matches!(reason, Some(PROTECTED | LOOKUP_FAILED))
}

/// All segment refusal codes.
pub const ALL: &[&str] = &[
    FILE_AMBIGUOUS,
    EPISODE_UNRESOLVED,
    PREVIEW_STALE,
    PROTECTED,
    INVALID_BATCH,
    REQUEST_CONFLICT,
    BATCH_NOT_FOUND,
    LOOKUP_FAILED,
    REPLACEMENT_LINKS_CHANGED,
    IDENTICAL_COPY_CONFLICT,
    ORPHANED,
];

#[test]
fn codes_are_distinct_and_stable_in_shape() {
    let mut seen = std::collections::HashSet::new();
    for code in ALL {
        assert!(code.starts_with("EPISODE_SEGMENTS_"));
        assert!(
            code.bytes()
                .all(|byte| byte.is_ascii_uppercase() || byte == b'_')
        );
        assert!(seen.insert(code));
    }
}
