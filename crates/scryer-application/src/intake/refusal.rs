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

/// The caller has no live execution review with that ID.
pub const EXEC_REVIEW_NOT_FOUND: &str = "INTAKE_EXEC_REVIEW_NOT_FOUND";
/// The inventory, plan or Drive credentials changed.
pub const EXEC_REVIEW_STALE: &str = "INTAKE_EXEC_REVIEW_STALE";
/// The review is not ready to select or page.
pub const EXEC_REVIEW_STATE: &str = "INTAKE_EXEC_REVIEW_STATE";
/// The selection changed since the caller read it.
pub const EXEC_SELECTION_STALE: &str = "INTAKE_EXEC_SELECTION_STALE";
/// At least one requested group cannot be selected.
pub const EXEC_SELECTION_INELIGIBLE: &str = "INTAKE_EXEC_SELECTION_INELIGIBLE";
/// The source and destination use different drives.
pub const EXEC_CROSS_DRIVE: &str = "INTAKE_EXEC_CROSS_DRIVE";
/// The archive scope needs verified library root bindings.
pub const EXEC_ROOT_BINDING_REQUIRED: &str = "INTAKE_EXEC_ROOT_BINDING_REQUIRED";
/// The selected library root does not exist.
pub const EXEC_BINDING_ROOT_NOT_FOUND: &str = "INTAKE_EXEC_BINDING_ROOT_NOT_FOUND";
/// The binding must explicitly choose a folder or declare the root outside this drive.
pub const EXEC_BINDING_TARGET: &str = "INTAKE_EXEC_BINDING_TARGET";
/// There are too few cataloged files to verify the binding.
pub const EXEC_BINDING_SAMPLE_INSUFFICIENT: &str = "INTAKE_EXEC_BINDING_SAMPLE_INSUFFICIENT";
/// The catalog sample did not match the proposed Drive folder.
pub const EXEC_BINDING_SAMPLE_MISMATCH: &str = "INTAKE_EXEC_BINDING_SAMPLE_MISMATCH";
/// At least one catalog sample matched a file in the shared drive.
pub const EXEC_BINDING_PRESENT_ON_DRIVE: &str = "INTAKE_EXEC_BINDING_PRESENT_ON_DRIVE";
/// Some catalog samples were found on the drive and others were absent.
pub const EXEC_BINDING_SAMPLE_MIXED: &str = "INTAKE_EXEC_BINDING_SAMPLE_MIXED";
/// The archive path has a forbidden or invalid component.
pub const EXEC_DISCARD_PATH_INVALID: &str = "INTAKE_EXEC_DISCARD_PATH_INVALID";
/// The local custom recycle bin cannot be located by Drive ID.
pub const EXEC_DISCARD_RECYCLE_UNPROVED: &str = "INTAKE_EXEC_DISCARD_RECYCLE_UNPROVED";
/// The destination has no resolvable existing anchor.
pub const EXEC_DESTINATION_MISSING: &str = "INTAKE_EXEC_DESTINATION_MISSING";
/// A distinct, live and stationary equal file could not be proved.
pub const EXEC_SURVIVOR_UNSAFE: &str = "INTAKE_EXEC_SURVIVOR_UNSAFE";
/// The entry, archive or published area overlap.
pub const EXEC_AREA_OVERLAP: &str = "INTAKE_EXEC_AREA_OVERLAP";
/// Drive evidence is incomplete or could not be read.
pub const EXEC_DRIVE_READ: &str = "INTAKE_EXEC_DRIVE_READ";
/// The entry includes the archive area.
pub const EXEC_ENTRY_ARCHIVE_ANCESTOR: &str = "INTAKE_EXEC_ENTRY_ARCHIVE_ANCESTOR";
/// The catalog pair has no verified Drive file ID.
pub const EXEC_CATALOG_SURVIVOR_UNPROVED: &str = "INTAKE_EXEC_CATALOG_SURVIVOR_UNPROVED";
/// Preparation stopped after a permanent review failure.
pub const EXEC_REVIEW_FAILED: &str = "INTAKE_EXEC_REVIEW_FAILED";
/// Preparation will retry after a temporary failure.
pub const EXEC_REVIEW_RETRY: &str = "INTAKE_EXEC_REVIEW_RETRY";

/// The review already has an execution under a different request ID.
pub const EXEC_ALREADY_APPROVED: &str = "INTAKE_EXEC_ALREADY_APPROVED";
/// The requested groups contain no eligible archival effect.
pub const EXEC_EMPTY_SELECTION: &str = "INTAKE_EXEC_EMPTY_SELECTION";
/// The caller owns no execution with that ID.
pub const EXEC_NOT_FOUND: &str = "INTAKE_EXEC_NOT_FOUND";
/// A possibly dispatched Drive effect has no conclusive proof.
pub const EXEC_EFFECT_UNCERTAIN: &str = "INTAKE_EXEC_EFFECT_UNCERTAIN";
/// The Drive file matches neither the expected before nor after state.
pub const EXEC_EFFECT_DIVERGED: &str = "INTAKE_EXEC_EFFECT_DIVERGED";

/// The execution version has changed.
pub const EXEC_VERSION_CHANGED: &str = "INTAKE_EXEC_VERSION_CHANGED";
/// The requested action is unavailable in this execution state.
pub const EXEC_STATE: &str = "INTAKE_EXEC_STATE";
/// The Drive receipt expired before dispatch.
pub const EXEC_RECEIPT_EXPIRED: &str = "INTAKE_EXEC_RECEIPT_EXPIRED";
/// The approved Drive write grant is no longer current.
pub const EXEC_WRITE_GRANT_CHANGED: &str = "INTAKE_EXEC_WRITE_GRANT_CHANGED";
/// The executor no longer holds the required access.
pub const EXEC_PERMISSION_CHANGED: &str = "INTAKE_EXEC_PERMISSION_CHANGED";
/// A journaled effect already reserves the file, surviving copy or destination.
pub const EXEC_ITEM_BUSY: &str = "INTAKE_EXEC_ITEM_BUSY";
/// The source no longer matches the approved proof.
pub const EXEC_SOURCE_CHANGED: &str = "INTAKE_EXEC_SOURCE_CHANGED";
/// The approved surviving copy could not be proved safe.
pub const EXEC_SURVIVOR_UNPROVED: &str = "INTAKE_EXEC_SURVIVOR_UNPROVED";
/// The source is inside a published library.
pub const EXEC_SOURCE_PUBLISHED: &str = "INTAKE_EXEC_SOURCE_PUBLISHED";
/// The source could be a catalog file other than the proved survivor.
pub const EXEC_SOURCE_CATALOG_MATCH: &str = "INTAKE_EXEC_SOURCE_CATALOG_MATCH";

/// The source still matches the proof. Confirm explicitly to try the effect again.
pub const EXEC_RETRY_READY: &str = "INTAKE_EXEC_RETRY_READY";
/// This execution was restored and needs a fresh review.
pub const EXEC_RESTORED: &str = "INTAKE_EXEC_RESTORED";
/// Pause awaits proof of a possible Drive effect.
pub const EXEC_PAUSE_REQUESTED: &str = "INTAKE_EXEC_PAUSE_REQUESTED";
/// Cancellation awaits proof of a possible Drive effect.
pub const EXEC_CANCEL_REQUESTED: &str = "INTAKE_EXEC_CANCEL_REQUESTED";

/// No confirmed and reversible move is available for this selection.
pub const UNDO_NOT_AVAILABLE: &str = "INTAKE_UNDO_NOT_AVAILABLE";
/// Retention has begun removing the execution's journal.
pub const UNDO_EXPIRED: &str = "INTAKE_UNDO_EXPIRED";
/// The file no longer matches the proof recorded after the forward move.
pub const UNDO_EFFECT_CHANGED: &str = "INTAKE_UNDO_EFFECT_CHANGED";
/// The original parent cannot be verified in the approved intake scope.
pub const UNDO_ORIGIN_MISSING: &str = "INTAKE_UNDO_ORIGIN_MISSING";
/// The original name is already in use in the original parent.
pub const UNDO_ORIGIN_OCCUPIED: &str = "INTAKE_UNDO_ORIGIN_OCCUPIED";
/// A possible Drive write still needs proof in the original group.
pub const UNDO_GROUP_UNCERTAIN: &str = "INTAKE_UNDO_GROUP_UNCERTAIN";
/// An inverse execution is still open for the same original execution.
pub const UNDO_ALREADY_PENDING: &str = "INTAKE_UNDO_ALREADY_PENDING";
/// The original effect already has a confirmed inverse.
pub const UNDO_ALREADY_DONE: &str = "INTAKE_UNDO_ALREADY_DONE";

pub const ALL: &[(&str, &str)] = &[
    (
        EXEC_DISCARD_PATH_INVALID,
        "Enter a relative Drive path outside the recycle bin.",
    ),
    (
        EXEC_DISCARD_RECYCLE_UNPROVED,
        "The custom recycle bin could not be located on the drive.",
    ),
    (
        EXEC_BINDING_ROOT_NOT_FOUND,
        "The library root was not found.",
    ),
    (
        EXEC_BINDING_TARGET,
        "Choose a folder or declare the library root outside this drive.",
    ),
    (
        EXEC_BINDING_SAMPLE_INSUFFICIENT,
        "There are too few cataloged files to verify the library root.",
    ),
    (
        EXEC_BINDING_SAMPLE_MISMATCH,
        "The cataloged files did not match the selected Drive folder.",
    ),
    (
        EXEC_BINDING_PRESENT_ON_DRIVE,
        "Cataloged files from this library root were found in the drive.",
    ),
    (EXEC_VERSION_CHANGED, "The execution version has changed."),
    (
        EXEC_STATE,
        "The requested action is unavailable in this execution state.",
    ),
    (
        EXEC_RECEIPT_EXPIRED,
        "The Drive receipt expired before dispatch.",
    ),
    (
        EXEC_WRITE_GRANT_CHANGED,
        "The approved Drive write grant is no longer current.",
    ),
    (
        EXEC_PERMISSION_CHANGED,
        "The executor no longer holds the required access.",
    ),
    (
        EXEC_ITEM_BUSY,
        "A journaled effect already reserves the file, surviving copy or destination.",
    ),
    (
        EXEC_SOURCE_CHANGED,
        "The source no longer matches the approved proof.",
    ),
    (
        EXEC_SURVIVOR_UNPROVED,
        "The approved surviving copy could not be proved safe.",
    ),
    (
        EXEC_SOURCE_CATALOG_MATCH,
        "The source path and size match a catalog file whose identity could not be proved as the surviving copy.",
    ),
    (
        EXEC_BINDING_SAMPLE_MIXED,
        "Some catalog samples were found on this Drive and others were absent.",
    ),
    (
        EXEC_SOURCE_PUBLISHED,
        "The source is inside a published library.",
    ),
    (
        EXEC_RETRY_READY,
        "The source still matches the proof. Confirm explicitly to try the effect again.",
    ),
    (
        EXEC_RESTORED,
        "This execution was restored and needs a fresh review.",
    ),
    (
        EXEC_PAUSE_REQUESTED,
        "Pause awaits proof of a possible Drive effect.",
    ),
    (
        EXEC_CANCEL_REQUESTED,
        "Cancellation awaits proof of a possible Drive effect.",
    ),
    (
        UNDO_NOT_AVAILABLE,
        "No confirmed move is available to undo.",
    ),
    (
        UNDO_EXPIRED,
        "The execution's journal has expired and can no longer be undone.",
    ),
    (
        UNDO_EFFECT_CHANGED,
        "The file no longer matches the proof recorded after moving it.",
    ),
    (
        UNDO_ORIGIN_MISSING,
        "The original folder could not be verified in the approved intake area.",
    ),
    (
        UNDO_ORIGIN_OCCUPIED,
        "The original name is already in use in that folder.",
    ),
    (
        UNDO_GROUP_UNCERTAIN,
        "A possible Drive write still needs to be verified in this group.",
    ),
    (
        UNDO_ALREADY_PENDING,
        "An undo for this execution is already open.",
    ),
    (UNDO_ALREADY_DONE, "The move has already been undone."),
    (
        EXEC_ALREADY_APPROVED,
        "This review already has an approval.",
    ),
    (
        EXEC_EMPTY_SELECTION,
        "There are no eligible archival effects to approve.",
    ),
    (EXEC_NOT_FOUND, "The execution was not found."),
    (
        EXEC_EFFECT_UNCERTAIN,
        "The Drive effect could not be confirmed.",
    ),
    (
        EXEC_EFFECT_DIVERGED,
        "The Drive file diverged from the approved intent.",
    ),
    (
        EXEC_REVIEW_NOT_FOUND,
        "The execution review was not found or has expired.",
    ),
    (EXEC_REVIEW_STALE, "Start a new execution review."),
    (EXEC_REVIEW_STATE, "The execution review is not ready."),
    (EXEC_SELECTION_STALE, "Refresh the current selection."),
    (
        EXEC_SELECTION_INELIGIBLE,
        "Only eligible groups can be selected.",
    ),
    (
        EXEC_CROSS_DRIVE,
        "The destination belongs to another shared drive.",
    ),
    (
        EXEC_ROOT_BINDING_REQUIRED,
        "Verify the library roots before continuing.",
    ),
    (
        EXEC_DESTINATION_MISSING,
        "The destination anchor cannot be resolved.",
    ),
    (
        EXEC_SURVIVOR_UNSAFE,
        "A surviving copy could not be verified.",
    ),
    (
        EXEC_AREA_OVERLAP,
        "The source or destination overlaps a protected area.",
    ),
    (EXEC_DRIVE_READ, "The Drive evidence could not be verified."),
    (
        EXEC_ENTRY_ARCHIVE_ANCESTOR,
        "The entry folder includes the archive area.",
    ),
    (
        EXEC_CATALOG_SURVIVOR_UNPROVED,
        "The catalog copy has no verified Drive file ID.",
    ),
    (EXEC_REVIEW_FAILED, "Execution review preparation failed."),
    (
        EXEC_REVIEW_RETRY,
        "Preparation will retry after a temporary failure.",
    ),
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
    let mut facts = Vec::new();
    if let Some(index) = rule {
        facts.push(RefusalFact::new("ruleIndex", index.to_string()));
    }
    if let Some((kind, limit)) = bound {
        facts.push(RefusalFact::new("limitKind", kind));
        facts.push(RefusalFact::new("limit", limit.to_string()));
    }
    AppError::validation_refused_with_facts(code, message(code), facts)
}

pub(super) fn execution_boundary(code: &'static str) -> AppError {
    if let Some((_, sentence)) = ALL.iter().find(|(known, _)| *known == code) {
        AppError::validation_refused(code, *sentence)
    } else {
        crate::drive_connections::refusal::refused(code)
    }
}

pub fn execution_already_approved(id: String) -> AppError {
    AppError::validation_refused_with_facts(
        EXEC_ALREADY_APPROVED,
        message(EXEC_ALREADY_APPROVED),
        vec![RefusalFact::new("executionId", id)],
    )
}

pub(super) fn binding_proof(
    code: &'static str,
    sampled: usize,
    matched: usize,
    minimum: usize,
) -> AppError {
    AppError::validation_refused_with_facts(
        code,
        message(code),
        vec![
            RefusalFact::new("sampleCount", sampled.to_string()),
            RefusalFact::new("matchedCount", matched.to_string()),
            RefusalFact::new("minimumSampleCount", minimum.to_string()),
        ],
    )
}

fn message(code: &str) -> &'static str {
    ALL.iter().find(|(name, _)| *name == code).unwrap().1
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
