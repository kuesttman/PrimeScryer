/// Both paths for an interrupted move exist.
pub const BOTH_PATHS_PRESENT: &str = "FILE_JOURNAL_BOTH_PATHS_PRESENT";
/// Neither path for an interrupted move exists.
pub const BOTH_PATHS_MISSING: &str = "FILE_JOURNAL_BOTH_PATHS_MISSING";
/// At least one of the recorded paths could not be read.
pub const PATH_UNREADABLE: &str = "FILE_JOURNAL_PATH_UNREADABLE";
/// The remaining path is not a regular file.
pub const UNEXPECTED_ENTRY_KIND: &str = "FILE_JOURNAL_UNEXPECTED_ENTRY_KIND";
/// The remaining file differs from the recorded size.
pub const SIZE_CHANGED: &str = "FILE_JOURNAL_SIZE_CHANGED";
/// The recorded or observed size is unavailable.
pub const PROOF_UNAVAILABLE: &str = "FILE_JOURNAL_PROOF_UNAVAILABLE";

/// An unfinished batch already reserves this title.
pub const TITLE_HAS_OPEN_MOVES: &str = "FILE_JOURNAL_TITLE_HAS_OPEN_MOVES";

/// The database did not accept this rename's intent.
pub const INTENT_REFUSED: &str = "FILE_JOURNAL_INTENT_REFUSED";
/// Recovery found the file at its original path.
pub const NOT_MOVED: &str = "FILE_JOURNAL_NOT_MOVED";

/// The catalog transaction failed before committing.
pub const CLOSE_FAILED: &str = "FILE_JOURNAL_CLOSE_FAILED";
/// The caller could not determine whether the catalog commit succeeded.
pub const COMMIT_UNKNOWN: &str = "FILE_JOURNAL_COMMIT_UNKNOWN";
/// The failed catalog update caused the move to be reverted.
pub const REVERTED: &str = "FILE_JOURNAL_REVERTED";

/// The existing title-folder policy refused to record the proposed folder.
pub const FOLDER_REFUSED: &str = "FILE_JOURNAL_FOLDER_REFUSED";

/// The proposed folder violates the title's library roots.
pub const FOLDER_ROOT_REFUSED: &str = "FILE_JOURNAL_FOLDER_ROOT_REFUSED";
/// Too few primary media files will be in the proposed folder.
pub const FOLDER_MAJORITY_REFUSED: &str = "FILE_JOURNAL_FOLDER_MAJORITY_REFUSED";

/// More than one spelling or reserved name exists for an interrupted rename.
pub const AMBIGUOUS_SPELLING: &str = "FILE_JOURNAL_AMBIGUOUS_SPELLING";
/// The affected directory could not be listed completely.
pub const LISTING_UNAVAILABLE: &str = "FILE_JOURNAL_LISTING_UNAVAILABLE";
/// The interrupted rename was returned to its original spelling.
pub const INTERMEDIATE_RESTORED: &str = "FILE_JOURNAL_INTERMEDIATE_RESTORED";
/// The companion was returned to its original spelling without size evidence.
pub const COMPANION_RESTORED_WITHOUT_PROOF: &str = "FILE_JOURNAL_COMPANION_RESTORED_WITHOUT_PROOF";
/// The intermediate could not be returned to the original spelling.
pub const INTERMEDIATE_RESTORE_FAILED: &str = "FILE_JOURNAL_INTERMEDIATE_RESTORE_FAILED";
/// The disk left the file at the journaled intermediate name.
pub const INTERMEDIATE_LEFT: &str = "FILE_JOURNAL_INTERMEDIATE_LEFT";

/// The library root of a recorded path is missing, empty or unreadable.
pub const ROOT_UNAVAILABLE: &str = "FILE_JOURNAL_ROOT_UNAVAILABLE";
/// The catalog row changed, or another row holds the recorded destination.
pub const CATALOG_CONFLICT: &str = "FILE_JOURNAL_CATALOG_CONFLICT";
/// The disk could not say where a failed move left the file.
pub const DISK_OUTCOME_UNKNOWN: &str = "FILE_JOURNAL_DISK_OUTCOME_UNKNOWN";
/// The title folder could not be read or written, and is tried again.
pub const FOLDER_RETRY: &str = "FILE_JOURNAL_FOLDER_RETRY";
/// The planned item belongs to no title.
pub const OWNER_MISSING: &str = "FILE_JOURNAL_OWNER_MISSING";
/// The file to move could not be read, so the move was not attempted.
pub const SOURCE_UNREADABLE: &str = "FILE_JOURNAL_SOURCE_UNREADABLE";
/// Both paths are absent and the destination folder holds a hidden staged file.
pub const STAGED_FILE_FOUND: &str = "FILE_JOURNAL_STAGED_FILE_FOUND";
/// A removal is using this title's files.
pub const TITLE_FILES_IN_REMOVAL: &str = "FILE_JOURNAL_TITLE_FILES_IN_REMOVAL";

pub const ALL: &[&str] = &[
    ROOT_UNAVAILABLE,
    CATALOG_CONFLICT,
    DISK_OUTCOME_UNKNOWN,
    FOLDER_RETRY,
    OWNER_MISSING,
    SOURCE_UNREADABLE,
    STAGED_FILE_FOUND,
    TITLE_FILES_IN_REMOVAL,
    BOTH_PATHS_PRESENT,
    BOTH_PATHS_MISSING,
    PATH_UNREADABLE,
    UNEXPECTED_ENTRY_KIND,
    SIZE_CHANGED,
    PROOF_UNAVAILABLE,
    TITLE_HAS_OPEN_MOVES,
    INTENT_REFUSED,
    NOT_MOVED,
    CLOSE_FAILED,
    COMMIT_UNKNOWN,
    REVERTED,
    FOLDER_REFUSED,
    FOLDER_ROOT_REFUSED,
    FOLDER_MAJORITY_REFUSED,
    AMBIGUOUS_SPELLING,
    LISTING_UNAVAILABLE,
    INTERMEDIATE_RESTORED,
    COMPANION_RESTORED_WITHOUT_PROOF,
    INTERMEDIATE_RESTORE_FAILED,
    INTERMEDIATE_LEFT,
];

#[cfg(test)]
#[test]
fn file_journal_reason_codes_are_distinct_and_prefixed() {
    let mut seen = std::collections::HashSet::new();
    for code in ALL {
        assert!(seen.insert(code));
        assert!(code.starts_with("FILE_JOURNAL_"));
        assert!(
            code.bytes()
                .all(|byte| byte.is_ascii_uppercase() || byte == b'_')
        );
    }
}
