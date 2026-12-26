//! Stable names for the conditions an episode link repair refuses on.
//!
//! A repair moves the stored episode links of a title's files to the episodes
//! their own names state, and only when the name leaves no doubt. Every other
//! file is refused with one of the reasons below, and stays as it is.
//!
//! A request-level reason travels beside the English sentence as
//! `extensions.reason` on a `VALIDATION_ERROR`. A file-level reason is a field
//! of the preview item. A name states the condition, never the wording, and is
//! API once released: reword a sentence freely, but do not rename or reuse it.

/// The title is not a series or anime, so its files have no episode links.
pub const NOT_EPISODIC_TITLE: &str = "EPISODE_LINK_REPAIR_NOT_EPISODIC_TITLE";
/// The title's files or catalog changed since the preview the request names,
/// so nothing was written. Carries [`FILE_ID_FACT`] when one file is known.
pub const PREVIEW_STALE: &str = "EPISODE_LINK_REPAIR_PREVIEW_STALE";
/// No repair of this title carries the id the revert names, or its history
/// is incomplete or was already pruned.
pub const RUN_NOT_FOUND: &str = "EPISODE_LINK_REPAIR_RUN_NOT_FOUND";

/// The link came from an import or a bind made by hand, which may disagree
/// with the file's name on purpose.
pub const IMPORTED_FILE: &str = "EPISODE_LINK_REPAIR_IMPORTED_FILE";
/// The file serves a series movie.
pub const UNSUPPORTED_FILE: &str = "EPISODE_LINK_REPAIR_UNSUPPORTED_FILE";
/// An ordinary series repair never reassigns a season-zero special.
pub const SERIES_SPECIAL: &str = "EPISODE_LINK_REPAIR_SERIES_SPECIAL";
/// The name states a season and episode the catalog does not have.
pub const LITERAL_EPISODE_MISSING: &str = "EPISODE_LINK_REPAIR_LITERAL_EPISODE_MISSING";
/// The name does not resolve to one exact set of episodes: a pack, a range the
/// catalog only partly holds, or a number two catalog episodes share.
pub const NAME_AMBIGUOUS: &str = "EPISODE_LINK_REPAIR_NAME_AMBIGUOUS";
/// An anime file names a season other than the first and the title has no
/// numbering bridge, so the season may be release numbering.
pub const SEASON_NUMBERING_UNPROVEN: &str = "EPISODE_LINK_REPAIR_SEASON_NUMBERING_UNPROVEN";
/// The catalog reads the name as an episode at another position than the one
/// written (absolute or release numbering). A translated reading is never
/// treated as proof.
pub const TRANSLATED_NUMBERING: &str = "EPISODE_LINK_REPAIR_TRANSLATED_NUMBERING";
/// An anime file names a first-season episode whose absolute number in the
/// catalog is another one, so the two readings of the name disagree.
pub const ABSOLUTE_NUMBER_DISAGREES: &str = "EPISODE_LINK_REPAIR_ABSOLUTE_NUMBER_DISAGREES";
/// The episode the name states shares its provider id with another episode
/// row of the title. A metadata refresh has to settle the doubled rows first.
pub const DUPLICATE_EPISODE_ROW: &str = "EPISODE_LINK_REPAIR_DUPLICATE_EPISODE_ROW";
/// The file is the primary file of the episode it leaves, and the episode it
/// goes to already has another primary file in the same quality profile.
pub const PRIMARY_CONFLICT: &str = "EPISODE_LINK_REPAIR_PRIMARY_CONFLICT";
/// The file is the primary file of a monitored episode that would be left
/// without one, and so would be searched for again. The operator makes another
/// file primary there, or stops monitoring that episode, first.
pub const SOURCE_NEEDS_PRIMARY: &str = "EPISODE_LINK_REPAIR_SOURCE_NEEDS_PRIMARY";
/// Revert only: the file is gone, or its links are no longer the ones the
/// repair left.
pub const LINKS_CHANGED: &str = "EPISODE_LINK_REPAIR_LINKS_CHANGED";
/// Revert only: an episode the file was linked to no longer exists.
pub const EPISODE_GONE: &str = "EPISODE_LINK_REPAIR_EPISODE_GONE";

/// Reasons a whole request is refused with.
pub const ALL_REQUEST: &[&str] = &[NOT_EPISODIC_TITLE, PREVIEW_STALE, RUN_NOT_FOUND];

/// Reasons one file is left as it is.
pub const ALL_FILE: &[&str] = &[
    IMPORTED_FILE,
    UNSUPPORTED_FILE,
    SERIES_SPECIAL,
    LITERAL_EPISODE_MISSING,
    NAME_AMBIGUOUS,
    SEASON_NUMBERING_UNPROVEN,
    TRANSLATED_NUMBERING,
    ABSOLUTE_NUMBER_DISAGREES,
    DUPLICATE_EPISODE_ROW,
    PRIMARY_CONFLICT,
    SOURCE_NEEDS_PRIMARY,
    LINKS_CHANGED,
    EPISODE_GONE,
];

/// The id of the file a stale preview was detected on.
pub const FILE_ID_FACT: &str = "fileId";

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn every_reason_is_a_distinct_episode_link_repair_name_in_screaming_snake() {
        let all = ALL_REQUEST.iter().chain(ALL_FILE).collect::<Vec<_>>();
        let distinct = all.iter().collect::<BTreeSet<_>>();
        assert_eq!(distinct.len(), all.len(), "a reason is listed twice");
        assert_eq!(all.len(), 16, "a reason is missing from its list");
        for reason in all {
            assert!(reason.starts_with("EPISODE_LINK_REPAIR_"), "{reason}");
            assert!(
                reason
                    .chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_'),
                "{reason}"
            );
            assert!(!reason.ends_with('_') && !reason.contains("__"), "{reason}");
        }
    }
}
