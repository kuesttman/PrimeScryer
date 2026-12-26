//! Stable names for what a folder episode map decided, and why it did not.
//!
//! A proposal never carries a score. Each file is either placed, with the
//! named evidence that placed it, or refused, with the one named condition
//! that stopped it. A name states the condition, never the wording, and is API
//! once released: reword a sentence freely, but do not rename or reuse a name.

/// Evidence: a condition that held and counted towards a placement.
pub mod evidence {
    /// The written season and episode exist in the catalog as written.
    pub const LITERAL_IN_CATALOG: &str = "FOLDER_MAP_LITERAL_IN_CATALOG";
    /// The season came from the enclosing folder, not from the file name.
    pub const SEASON_FROM_FOLDER: &str = "FOLDER_MAP_SEASON_FROM_FOLDER";
    /// The stored numbering bridge translated the file onto catalog episodes.
    pub const BRIDGE_TRANSLATED: &str = "FOLDER_MAP_BRIDGE_TRANSLATED";
    /// The number, written with no season, is a catalog absolute number.
    pub const ABSOLUTE_IN_CATALOG: &str = "FOLDER_MAP_ABSOLUTE_IN_CATALOG";
    /// Season zero is written in the file name and the catalog holds the
    /// special.
    pub const SPECIAL_SEASON_WRITTEN: &str = "FOLDER_MAP_SPECIAL_SEASON_WRITTEN";
    /// The catalog has no season with the written number.
    pub const SEASON_ABSENT_FROM_CATALOG: &str = "FOLDER_MAP_SEASON_ABSENT_FROM_CATALOG";
    /// The written season exists but holds no episode with the written number.
    pub const NUMBER_BEYOND_SEASON: &str = "FOLDER_MAP_NUMBER_BEYOND_SEASON";
    /// The number is larger than every catalog season, so it cannot count
    /// within any one of them.
    pub const ABSOLUTE_BEYOND_EVERY_SEASON: &str = "FOLDER_MAP_ABSOLUTE_BEYOND_EVERY_SEASON";
    /// Read as an absolute number, the file lands in the season it names.
    pub const ABSOLUTE_IN_WRITTEN_SEASON: &str = "FOLDER_MAP_ABSOLUTE_IN_WRITTEN_SEASON";
    /// Read as an absolute number, the file lands in the catalog's last
    /// season, and it names a season past every one the catalog holds.
    pub const ABSOLUTE_IN_LATEST_SEASON: &str = "FOLDER_MAP_ABSOLUTE_IN_LATEST_SEASON";
    /// The block counts from one without a gap and ends exactly where a
    /// catalog season ends, so it runs through whole seasons.
    pub const BLOCK_RUNS_THROUGH_SEASONS: &str = "FOLDER_MAP_BLOCK_RUNS_THROUGH_SEASONS";
    /// The catalog season breaks into stretches at a long pause in its air
    /// dates, and the written season is one of those stretches.
    pub const AIR_GAP_SEGMENT: &str = "FOLDER_MAP_AIR_GAP_SEGMENT";
    /// The block holds exactly the aired episodes of that stretch.
    pub const BLOCK_FILLS_SEGMENT: &str = "FOLDER_MAP_BLOCK_FILLS_SEGMENT";
    /// The folder's blocks, each complete, add up to one catalog season.
    pub const BLOCKS_TILE_SEASON: &str = "FOLDER_MAP_BLOCKS_TILE_SEASON";
    /// The block holds every episode of the season it names.
    pub const BLOCK_FILLS_SEASON: &str = "FOLDER_MAP_BLOCK_FILLS_SEASON";
    /// The files numbered past the season are as many as the specials that
    /// aired between that season and the next.
    pub const OVERFLOW_MATCHES_SPECIALS: &str = "FOLDER_MAP_OVERFLOW_MATCHES_SPECIALS";
    /// The file's known duration agrees with the catalog episode's.
    pub const DURATION_COMPATIBLE: &str = "FOLDER_MAP_DURATION_COMPATIBLE";
    /// The block's seasonless numbers reach past what any later season or
    /// cour could hold counted from its own start, so they count from the
    /// catalog's first episode.
    pub const BLOCK_TOO_LONG_TO_RESTART: &str = "FOLDER_MAP_BLOCK_TOO_LONG_TO_RESTART";
    /// The directory's seasonless numbers run without a hole from where a
    /// catalog season or cour begins to where one ends, or to the last
    /// episode a season has aired.
    pub const BLOCK_SPANS_WHOLE_STRETCHES: &str = "FOLDER_MAP_BLOCK_SPANS_WHOLE_STRETCHES";

    pub const ALL: &[&str] = &[
        LITERAL_IN_CATALOG,
        SEASON_FROM_FOLDER,
        BRIDGE_TRANSLATED,
        ABSOLUTE_IN_CATALOG,
        SPECIAL_SEASON_WRITTEN,
        SEASON_ABSENT_FROM_CATALOG,
        NUMBER_BEYOND_SEASON,
        ABSOLUTE_BEYOND_EVERY_SEASON,
        ABSOLUTE_IN_WRITTEN_SEASON,
        ABSOLUTE_IN_LATEST_SEASON,
        BLOCK_RUNS_THROUGH_SEASONS,
        AIR_GAP_SEGMENT,
        BLOCK_FILLS_SEGMENT,
        BLOCKS_TILE_SEASON,
        BLOCK_FILLS_SEASON,
        OVERFLOW_MATCHES_SPECIALS,
        DURATION_COMPATIBLE,
        BLOCK_TOO_LONG_TO_RESTART,
        BLOCK_SPANS_WHOLE_STRETCHES,
    ];
}

/// Refusals: the one condition that kept a file, or a reading of it, from
/// being placed.
pub mod refusal {
    /// The file name carries no episode number.
    pub const NO_EPISODE_NUMBER: &str = "FOLDER_MAP_NO_EPISODE_NUMBER";
    /// The file is an extra (creditless opening or ending, preview), not an
    /// episode.
    pub const EXTRA_NOT_EPISODE: &str = "FOLDER_MAP_EXTRA_NOT_EPISODE";
    /// The name describes a whole season or series, not one file's episodes.
    pub const PACK_NOT_A_FILE: &str = "FOLDER_MAP_PACK_NOT_A_FILE";
    /// The folder holds files under another title beside the catalog's own.
    pub const FOREIGN_TITLE: &str = "FOLDER_MAP_FOREIGN_TITLE";
    /// The folder holds several titles and none is a known name of the
    /// catalog title.
    pub const MIXED_TITLES: &str = "FOLDER_MAP_MIXED_TITLES";
    /// The file is written under a name the catalog title is not known by.
    pub const NAME_NOT_KNOWN: &str = "FOLDER_MAP_NAME_NOT_KNOWN";
    /// A folder above the file names a sequel, a remake or another work: it
    /// carries the title's name and more, another year, or a lone number that
    /// is not the file's.
    pub const FOLDER_NAMES_OTHER_WORK: &str = "FOLDER_MAP_FOLDER_NAMES_OTHER_WORK";
    /// A folder above the file carries a name the title is not known by, and
    /// the file writes no season of its own to settle what its number counts.
    pub const FOLDER_NAME_NOT_KNOWN: &str = "FOLDER_MAP_FOLDER_NAME_NOT_KNOWN";
    /// The file or a folder above it names a later part or cour, and the
    /// number may count from where that part begins.
    pub const PART_MAY_RESTART: &str = "FOLDER_MAP_PART_MAY_RESTART";
    /// The number is written without a season and could as well count from
    /// the start of a later season or cour of the catalog.
    pub const BARE_NUMBER_MAY_RESTART: &str = "FOLDER_MAP_BARE_NUMBER_MAY_RESTART";
    /// The number is written without a season, and the directory's numbers do
    /// not run whole from the start of a catalog season or cour to the end of
    /// one, so nothing shows they count this title's episodes.
    pub const BARE_NUMBERS_NOT_WHOLE_RUN: &str = "FOLDER_MAP_BARE_NUMBERS_NOT_WHOLE_RUN";
    /// No reading lands the written number on a catalog episode.
    pub const EPISODE_NOT_IN_CATALOG: &str = "FOLDER_MAP_EPISODE_NOT_IN_CATALOG";
    /// The catalog holds the written season and episode more than once.
    pub const CATALOG_NUMBER_REPEATED: &str = "FOLDER_MAP_CATALOG_NUMBER_REPEATED";
    /// The catalog lists the episode under more than one season and episode
    /// number, and nothing says which row the library keeps.
    pub const EPISODE_LISTED_TWICE: &str = "FOLDER_MAP_EPISODE_LISTED_TWICE";
    /// The season ended so recently that the catalog may simply not list the
    /// written episode yet.
    pub const CATALOG_MAY_BE_BEHIND: &str = "FOLDER_MAP_CATALOG_MAY_BE_BEHIND";
    /// The catalog episode has not aired, so no file can hold it.
    pub const EPISODE_NOT_AIRED: &str = "FOLDER_MAP_EPISODE_NOT_AIRED";
    /// The file is dated before the catalog episode aired.
    pub const DATED_BEFORE_AIRING: &str = "FOLDER_MAP_DATED_BEFORE_AIRING";
    /// Two supported readings place the file on different episodes.
    pub const READINGS_DISAGREE: &str = "FOLDER_MAP_READINGS_DISAGREE";
    /// A reading lands the file, but nothing in the folder or the catalog
    /// confirms it.
    pub const READING_UNCORROBORATED: &str = "FOLDER_MAP_READING_UNCORROBORATED";
    /// The stored numbering bridge reads the file differently and outranks
    /// this reading.
    pub const OVERRULED_BY_BRIDGE: &str = "FOLDER_MAP_OVERRULED_BY_BRIDGE";
    /// The stored numbering bridge could not place the file.
    pub const BRIDGE_AMBIGUOUS: &str = "FOLDER_MAP_BRIDGE_AMBIGUOUS";
    /// The file is a special whose catalog entry the name does not identify.
    pub const SPECIAL_UNPLACED: &str = "FOLDER_MAP_SPECIAL_UNPLACED";
    /// The file is numbered past the season and no special accounts for it.
    pub const EXTRA_EPISODE_UNPLACED: &str = "FOLDER_MAP_EXTRA_EPISODE_UNPLACED";
    /// An interleaved special may have been counted as a regular episode,
    /// shifting the numbers that follow it.
    pub const SPECIAL_MAY_SHIFT_NUMBERS: &str = "FOLDER_MAP_SPECIAL_MAY_SHIFT_NUMBERS";
    /// Runtimes are needed to tell whether a short or long special was counted.
    pub const SPECIAL_SHIFT_NEEDS_DURATION: &str = "FOLDER_MAP_SPECIAL_SHIFT_NEEDS_DURATION";
    /// Another file already holds the episode by a direct reading.
    pub const EPISODE_ALREADY_HELD: &str = "FOLDER_MAP_EPISODE_ALREADY_HELD";
    /// Files written as different episodes land on the same catalog episode.
    pub const EPISODE_CLAIMED_TWICE: &str = "FOLDER_MAP_EPISODE_CLAIMED_TWICE";
    /// The file's known duration cannot be the catalog episode's.
    pub const DURATION_MISMATCH: &str = "FOLDER_MAP_DURATION_MISMATCH";

    pub const ALL: &[&str] = &[
        NO_EPISODE_NUMBER,
        EXTRA_NOT_EPISODE,
        PACK_NOT_A_FILE,
        FOREIGN_TITLE,
        MIXED_TITLES,
        NAME_NOT_KNOWN,
        FOLDER_NAMES_OTHER_WORK,
        FOLDER_NAME_NOT_KNOWN,
        PART_MAY_RESTART,
        BARE_NUMBER_MAY_RESTART,
        BARE_NUMBERS_NOT_WHOLE_RUN,
        EPISODE_NOT_IN_CATALOG,
        CATALOG_NUMBER_REPEATED,
        EPISODE_LISTED_TWICE,
        CATALOG_MAY_BE_BEHIND,
        EPISODE_NOT_AIRED,
        DATED_BEFORE_AIRING,
        READINGS_DISAGREE,
        READING_UNCORROBORATED,
        OVERRULED_BY_BRIDGE,
        BRIDGE_AMBIGUOUS,
        SPECIAL_UNPLACED,
        EXTRA_EPISODE_UNPLACED,
        SPECIAL_MAY_SHIFT_NUMBERS,
        SPECIAL_SHIFT_NEEDS_DURATION,
        EPISODE_ALREADY_HELD,
        EPISODE_CLAIMED_TWICE,
        DURATION_MISMATCH,
    ];
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn every_name_is_a_distinct_folder_map_name_in_screaming_snake() {
        let all = evidence::ALL
            .iter()
            .chain(refusal::ALL)
            .copied()
            .collect::<Vec<_>>();
        let distinct = all.iter().collect::<BTreeSet<_>>();
        assert_eq!(distinct.len(), all.len(), "a name is listed twice");
        for name in all {
            assert!(name.starts_with("FOLDER_MAP_"), "{name}");
            assert!(
                name.chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_'),
                "{name}"
            );
            assert!(!name.ends_with('_') && !name.contains("__"), "{name}");
        }
    }
}
