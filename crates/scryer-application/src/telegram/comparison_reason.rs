//! Stable Telegram comparison evidence. Uncertain catalog outcomes
//! retain the catalog policy's original reason codes.

/// Independent message fields disagree about the release.
pub const CONFLICT: &str = "TELEGRAM_CONFLICT";
/// A nearby poster is insufficient for automatic matching.
pub const POSTER: &str = "TELEGRAM_POSTER";
/// The file has no accepted video container.
pub const UNSUPPORTED_FORMAT: &str = "TELEGRAM_UNSUPPORTED_FORMAT";
/// The parser could not recover a title.
pub const NO_TITLE: &str = "TELEGRAM_NO_TITLE";
/// The saved release metadata cannot be decoded.
pub const INVALID_PARSED: &str = "TELEGRAM_INVALID_PARSED";
/// The episode span exceeds a single catalog batch.
pub const EPISODE_LIMIT: &str = "TELEGRAM_EPISODE_LIMIT";
/// The library holds this edition.
pub const LINKED_FILE: &str = "TELEGRAM_LINKED_FILE";
/// No eligible title fits the parsed release.
pub const NOT_IN_CATALOG: &str = "TELEGRAM_NOT_IN_CATALOG";
/// The library has no file for this edition.
pub const NO_LINKED_FILE: &str = "TELEGRAM_NO_LINKED_FILE";
/// This edition has a higher resolution than the linked files.
pub const HIGHER_RESOLUTION: &str = "TELEGRAM_HIGHER_RESOLUTION";
/// Waiting for the next comparison pass.
pub const PENDING: &str = "TELEGRAM_PENDING";
/// At least one part is missing or the declared totals disagree.
pub const INCOMPLETE: &str = "TELEGRAM_INCOMPLETE";
/// The originating message has been removed.
pub const DELETED: &str = "TELEGRAM_DELETED";

pub const ALL: &[&str] = &[
    CONFLICT,
    POSTER,
    UNSUPPORTED_FORMAT,
    NO_TITLE,
    INVALID_PARSED,
    EPISODE_LIMIT,
    LINKED_FILE,
    NOT_IN_CATALOG,
    NO_LINKED_FILE,
    HIGHER_RESOLUTION,
    PENDING,
    INCOMPLETE,
    DELETED,
];

#[test]
fn distinct_telegram_comparison_codes() {
    let mut seen = std::collections::HashSet::new();
    for &code in ALL {
        assert!(seen.insert(code));
        assert!(code.starts_with("TELEGRAM_"));
        assert!(code.bytes().all(|b| b.is_ascii_uppercase() || b == b'_'));
    }
}
