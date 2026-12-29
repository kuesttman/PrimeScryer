//! Public reason codes for intake filters and inventory.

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

/// A scan already holds the global inventory slot.
pub const INVENTORY_BUSY: &str = "INTAKE_INVENTORY_BUSY";
/// The observed-entry budget was reached.
pub const ENTRY_LIMIT: &str = "INTAKE_ENTRY_LIMIT";
/// The caller has no live batch with that ID.
pub const BATCH_NOT_FOUND: &str = "INTAKE_BATCH_NOT_FOUND";
/// The action is unavailable in this batch state.
pub const BATCH_STATE: &str = "INTAKE_BATCH_STATE";
/// The batch revision changed before saving.
pub const BATCH_REVISION: &str = "INTAKE_BATCH_REVISION";
/// The request ID was used for another configuration.
pub const REQUEST_REUSED: &str = "INTAKE_REQUEST_REUSED";
/// The profile name is empty or exceeds its limits.
pub const PROFILE_NAME: &str = "INTAKE_PROFILE_NAME";
/// The caller already has the maximum number of saved intake profiles.
pub const PROFILE_LIMIT: &str = "INTAKE_PROFILE_LIMIT";
/// The root or intake folder can no longer anchor the scan.
pub const ANCHOR_UNUSABLE: &str = "INTAKE_ANCHOR_UNUSABLE";
/// The caller has no profile with that ID.
pub const PROFILE_NOT_FOUND: &str = "INTAKE_PROFILE_NOT_FOUND";
/// An unexpected worker failure stopped the scan.
pub const SCAN_FAILED: &str = "INTAKE_SCAN_FAILED";

/// A destination route is missing, invalid or inaccessible.
pub const PLAN_ROUTE: &str = "INTAKE_PLAN_ROUTE";
/// The identification plan is not ready for this operation.
pub const PLAN_STATE: &str = "INTAKE_PLAN_STATE";
/// The preview changed after the operator read it.
pub const PLAN_VERSION: &str = "INTAKE_PLAN_VERSION";
/// More than one route fits a title without a catalog match.
pub const PLAN_KIND_REQUIRED: &str = "INTAKE_PLAN_KIND_REQUIRED";
/// An unreadable checkpoint or repeated failures stopped identification.
pub const PLAN_FAILED: &str = "INTAKE_PLAN_FAILED";
/// The requested group correction is invalid.
pub const GROUP_RESOLUTION: &str = "INTAKE_GROUP_RESOLUTION";
/// The group changed after it was opened.
pub const GROUP_VERSION: &str = "INTAKE_GROUP_VERSION";
/// The identification group was not found.
pub const GROUP_NOT_FOUND: &str = "INTAKE_GROUP_NOT_FOUND";
/// The entry does not have a supported video filename.
pub const NOT_VIDEO: &str = "INTAKE_NOT_VIDEO";
/// The available title or episode evidence is inconclusive.
pub const IDENTITY_UNCERTAIN: &str = "INTAKE_IDENTITY_UNCERTAIN";
/// The inventory or catalog does not have sufficient file evidence.
pub const EVIDENCE_MISSING: &str = "INTAKE_EVIDENCE_MISSING";
/// A proposed destination conflicts with another file or the configured name cannot be resolved.
pub const PLAN_DESTINATION_CONFLICT: &str = "INTAKE_PLAN_DESTINATION_CONFLICT";
/// The destination facet is disabled.
pub const PLAN_FACET_DISABLED: &str = "INTAKE_PLAN_FACET_DISABLED";
/// The operator chose to leave this group in place.
pub const GROUP_KEPT: &str = "INTAKE_GROUP_KEPT";
/// The identified title is absent from the catalog.
pub const PLAN_NEW_TITLE: &str = "INTAKE_PLAN_NEW_TITLE";
/// The identified season is absent from the catalog.
pub const PLAN_NEW_SEASON: &str = "INTAKE_PLAN_NEW_SEASON";
/// No file is linked for the identified movie or episode.
pub const PLAN_NEW_EPISODE: &str = "INTAKE_PLAN_NEW_EPISODE";
/// The known existing file differs in size or checksum.
pub const PLAN_DIFFERENT_BYTES: &str = "INTAKE_PLAN_DIFFERENT_BYTES";
/// The existing file has the same MD5 and size.
pub const PLAN_EQUAL_BYTES: &str = "INTAKE_PLAN_EQUAL_BYTES";
/// The source is already at its catalogued destination.
pub const PLAN_CATALOG_PATH: &str = "INTAKE_PLAN_CATALOG_PATH";

/// The file evidence contradicts itself.
pub const PLAN_EVIDENCE_CONFLICT: &str = "INTAKE_PLAN_EVIDENCE_CONFLICT";

pub const ALL: &[(&str, &str)] = &[
    (
        PLAN_EVIDENCE_CONFLICT,
        "The file evidence contradicts itself.",
    ),
    (
        PLAN_ROUTE,
        "A destination route is missing, invalid or inaccessible.",
    ),
    (
        PLAN_STATE,
        "The identification plan is not ready for this operation.",
    ),
    (
        PLAN_VERSION,
        "The preview changed. Refresh before starting it again.",
    ),
    (
        PLAN_KIND_REQUIRED,
        "Choose a media category for the new title.",
    ),
    (
        PLAN_FAILED,
        "Identification stopped. Resume this preview or start a new one.",
    ),
    (
        GROUP_RESOLUTION,
        "The requested group correction is invalid.",
    ),
    (GROUP_VERSION, "The group changed after it was opened."),
    (GROUP_NOT_FOUND, "The identification group was not found."),
    (
        NOT_VIDEO,
        "The entry does not have a supported video filename.",
    ),
    (
        IDENTITY_UNCERTAIN,
        "The available title or episode evidence is inconclusive.",
    ),
    (
        EVIDENCE_MISSING,
        "The inventory or catalog does not have sufficient file evidence.",
    ),
    (
        PLAN_DESTINATION_CONFLICT,
        "A proposed destination conflicts with another file or the configured name cannot be resolved.",
    ),
    (PLAN_FACET_DISABLED, "The destination facet is disabled."),
    (
        GROUP_KEPT,
        "The operator chose to leave this group in place.",
    ),
    (
        PLAN_NEW_TITLE,
        "The identified title is absent from the catalog.",
    ),
    (
        PLAN_NEW_SEASON,
        "The identified season is absent from the catalog.",
    ),
    (
        PLAN_NEW_EPISODE,
        "No file is linked for the identified movie or episode.",
    ),
    (
        PLAN_DIFFERENT_BYTES,
        "The known existing file differs in size or checksum.",
    ),
    (
        PLAN_EQUAL_BYTES,
        "The existing file has the same MD5 and size.",
    ),
    (
        PLAN_CATALOG_PATH,
        "The source is already at its catalogued destination.",
    ),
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
    (INVENTORY_BUSY, "Another intake scan is running."),
    (ENTRY_LIMIT, "The intake scan reached its entry limit."),
    (
        BATCH_NOT_FOUND,
        "The intake batch was not found or has expired.",
    ),
    (
        BATCH_STATE,
        "This action is unavailable for the current scan state.",
    ),
    (
        BATCH_REVISION,
        "The scan changed. Refresh before saving the filters.",
    ),
    (
        REQUEST_REUSED,
        "This request ID belongs to a different intake scan.",
    ),
    (PROFILE_NAME, "Enter a profile name of up to 128 bytes."),
    (PROFILE_NOT_FOUND, "The intake profile was not found."),
    (PROFILE_LIMIT, "You can save up to 100 intake profiles."),
    (
        ANCHOR_UNUSABLE,
        "The Drive root or intake folder is no longer accessible.",
    ),
    (SCAN_FAILED, "The intake scan could not continue."),
];

pub fn refused(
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
