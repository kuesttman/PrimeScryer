//! Stable names for the conditions a doubled episode merge refuses on.
//!
//! A merge folds the rows a provider's renumbering doubled into the ones it
//! names, one title at a time, exactly as the metadata refresh does. A whole
//! request is refused with `extensions.reason` on a `VALIDATION_ERROR`; a pair
//! left as it is carries its reason as a field. A name states the condition,
//! never the wording, and is API once released: reword a sentence freely, but
//! do not rename or reuse it.

/// The title is not a series or anime, so it has no episode rows.
pub const NOT_EPISODIC_TITLE: &str = "EPISODE_MERGE_NOT_EPISODIC_TITLE";
/// The provider's answer or the title changed since the preview the request
/// names, so nothing was written.
pub const PREVIEW_STALE: &str = "EPISODE_MERGE_PREVIEW_STALE";
/// The provider could not be asked, or does not know the title.
pub const PROVIDER_UNAVAILABLE: &str = "EPISODE_MERGE_PROVIDER_UNAVAILABLE";
/// The answer was cut short: it lacks episodes the catalog knows.
pub const ANSWER_INCOMPLETE: &str = "EPISODE_MERGE_ANSWER_INCOMPLETE";
/// The operator chose how the title is numbered, so no row is renumbered.
pub const NUMBERING_PINNED: &str = "EPISODE_MERGE_NUMBERING_PINNED";
/// The stored release order reads the old numbers otherwise.
pub const RELEASE_ORDER_CONFLICT: &str = "EPISODE_MERGE_RELEASE_ORDER_CONFLICT";
/// A scan, import or other change of the title's files is running.
pub const TITLE_BUSY: &str = "EPISODE_MERGE_TITLE_BUSY";
/// A download of the title is still being submitted.
pub const DOWNLOAD_BUSY: &str = "EPISODE_MERGE_DOWNLOAD_BUSY";
/// A row has to move to a season the title does not have yet; a metadata
/// refresh creates it.
pub const SEASON_MISSING: &str = "EPISODE_MERGE_SEASON_MISSING";

/// The two rows' provider ids disagree, or the position they share is held for
/// review.
pub const IDS_DISAGREE: &str = "EPISODE_MERGE_IDS_DISAGREE";
/// The old row's number now names another episode, or already leads elsewhere.
pub const NUMBER_REUSED: &str = "EPISODE_MERGE_NUMBER_REUSED";
/// The provider still names the old row's season.
pub const SEASON_STILL_NAMED: &str = "EPISODE_MERGE_SEASON_STILL_NAMED";
/// One of the two rows is a special.
pub const SPECIAL: &str = "EPISODE_MERGE_SPECIAL";
/// A release using the old number would not reach the kept row.
pub const NUMBER_UNRESOLVED: &str = "EPISODE_MERGE_NUMBER_UNRESOLVED";
/// An open source download holds both rows, or a reserved one is still being
/// submitted.
pub const OFFER_CONFLICT: &str = "EPISODE_MERGE_OFFER_CONFLICT";
/// A disc maps one title to each of the two rows, or would after the merge.
pub const DISC_CONFLICT: &str = "EPISODE_MERGE_DISC_CONFLICT";
/// A lifecycle deletion waiting on the title would reach more files through
/// the kept row or its season than it does today.
pub const PENDING_DELETION: &str = "EPISODE_MERGE_PENDING_DELETION";
/// An operator restored this pair and chose to keep its rows apart.
pub const KEPT_APART: &str = "EPISODE_MERGE_KEPT_APART";
/// A pair or complete run is absent from the title's retained history.
pub const RUN_NOT_FOUND: &str = "EPISODE_MERGE_RUN_NOT_FOUND";
/// A requested pair was already restored.
pub const ALREADY_UNDONE: &str = "EPISODE_MERGE_ALREADY_UNDONE";
/// File links or roles no longer match the state left by the merge.
pub const LINKS_CHANGED: &str = "EPISODE_MERGE_LINKS_CHANGED";
/// Another episode occupies the restored row's id or position.
pub const POSITION_TAKEN: &str = "EPISODE_MERGE_POSITION_TAKEN";
/// The request must select one pair or one run.
pub const INVALID_UNDO_TARGET: &str = "EPISODE_MERGE_INVALID_UNDO_TARGET";

/// Reasons a whole request is refused with.
pub const ALL_REQUEST: &[&str] = &[
    NOT_EPISODIC_TITLE,
    PREVIEW_STALE,
    PROVIDER_UNAVAILABLE,
    ANSWER_INCOMPLETE,
    NUMBERING_PINNED,
    RELEASE_ORDER_CONFLICT,
    TITLE_BUSY,
    DOWNLOAD_BUSY,
    SEASON_MISSING,
    RUN_NOT_FOUND,
    ALREADY_UNDONE,
    LINKS_CHANGED,
    POSITION_TAKEN,
    INVALID_UNDO_TARGET,
];

/// Reasons one pair of rows is left as it is.
pub const ALL_PAIR: &[&str] = &[
    IDS_DISAGREE,
    NUMBER_REUSED,
    SEASON_STILL_NAMED,
    SPECIAL,
    NUMBER_UNRESOLVED,
    OFFER_CONFLICT,
    DISC_CONFLICT,
    PENDING_DELETION,
    KEPT_APART,
];

/// All stable episode merge reasons.
pub const ALL: &[&str] = &[
    NOT_EPISODIC_TITLE,
    PREVIEW_STALE,
    PROVIDER_UNAVAILABLE,
    ANSWER_INCOMPLETE,
    NUMBERING_PINNED,
    RELEASE_ORDER_CONFLICT,
    TITLE_BUSY,
    DOWNLOAD_BUSY,
    SEASON_MISSING,
    RUN_NOT_FOUND,
    ALREADY_UNDONE,
    LINKS_CHANGED,
    POSITION_TAKEN,
    INVALID_UNDO_TARGET,
    IDS_DISAGREE,
    NUMBER_REUSED,
    SEASON_STILL_NAMED,
    SPECIAL,
    NUMBER_UNRESOLVED,
    OFFER_CONFLICT,
    DISC_CONFLICT,
    PENDING_DELETION,
    KEPT_APART,
];

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn every_reason_is_a_distinct_episode_merge_name_in_screaming_snake() {
        let all = ALL_REQUEST.iter().chain(ALL_PAIR).collect::<Vec<_>>();
        let distinct = all.iter().collect::<BTreeSet<_>>();
        assert_eq!(distinct.len(), all.len(), "a reason is listed twice");
        assert_eq!(all, ALL.iter().collect::<Vec<_>>());
        assert_eq!(all.len(), 23, "a reason is missing from its list");
        for reason in all {
            assert!(reason.starts_with("EPISODE_MERGE_"), "{reason}");
            assert!(
                reason
                    .chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_'),
                "{reason}"
            );
        }
    }
}
