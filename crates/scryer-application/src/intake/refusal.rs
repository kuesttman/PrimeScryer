//! Public reason codes for intake filter previews.

use crate::{AppError, RefusalFact};

/// The pattern is outside the supported glob grammar.
pub const GLOB_INVALID: &str = "INTAKE_GLOB_INVALID";
/// The regular expression has invalid syntax.
pub const REGEX_INVALID: &str = "INTAKE_REGEX_INVALID";
/// The regular expression exceeds the compiled program budget.
pub const REGEX_TOO_LARGE: &str = "INTAKE_REGEX_TOO_LARGE";
/// A preview bound was exceeded.
pub const FILTER_LIMIT: &str = "INTAKE_FILTER_LIMIT";
/// Another preview holds the worker slot.
pub const FILTER_BUSY: &str = "INTAKE_FILTER_BUSY";
/// The continuation is malformed or belongs to another query.
pub const CURSOR_INVALID: &str = "INTAKE_CURSOR_INVALID";
/// The folder is outside the configured root.
pub const FOLDER_OUTSIDE_ROOT: &str = "INTAKE_FOLDER_OUTSIDE_ROOT";
/// An observed name cannot be represented as a path segment.
pub const PATH_INVALID: &str = "INTAKE_PATH_INVALID";

pub const ALL: &[(&str, &str)] = &[
    (
        GLOB_INVALID,
        "The glob pattern is invalid or uses unsupported syntax.",
    ),
    (REGEX_INVALID, "The regular expression is invalid."),
    (
        REGEX_TOO_LARGE,
        "The compiled regular expression is too large.",
    ),
    (FILTER_LIMIT, "The intake filter preview exceeds a limit."),
    (
        FILTER_BUSY,
        "Another intake filter preview is running. Try again.",
    ),
    (
        CURSOR_INVALID,
        "The page cursor is invalid. Start a new preview.",
    ),
    (
        FOLDER_OUTSIDE_ROOT,
        "Choose a folder in the configured Drive root.",
    ),
    (
        PATH_INVALID,
        "A Drive name cannot be represented in an intake path.",
    ),
];

pub(crate) fn refused(
    code: &'static str,
    rule: Option<usize>,
    bound: Option<(&'static str, usize)>,
) -> AppError {
    let message = ALL.iter().find(|(name, _)| *name == code).unwrap().1;
    let mut facts = Vec::new();
    if let Some(index) = rule {
        facts.push(RefusalFact::new("ruleIndex", index.to_string()));
    }
    if let Some((kind, limit)) = bound {
        facts.push(RefusalFact::new("limitKind", kind));
        facts.push(RefusalFact::new("limit", limit.to_string()));
    }
    AppError::validation_refused_with_facts(code, message, facts)
}

#[test]
fn intake_filter_codes_are_distinct_screaming_snake_and_prefixed() {
    let mut seen = std::collections::HashSet::new();
    for &(code, _) in ALL {
        assert!(seen.insert(code), "{code}");
        assert!(code.starts_with("INTAKE_"), "{code}");
        assert!(code.bytes().all(|b| b.is_ascii_uppercase() || b == b'_'));
    }
}
