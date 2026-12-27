/// The setting is not a movie placement object with the required fields.
pub(super) const INVALID_CONFIG: &str = "MOVIE_PLACEMENT_INVALID_CONFIG";
/// The setting uses a version this Scryer does not understand.
pub(super) const UNSUPPORTED_VERSION: &str = "MOVIE_PLACEMENT_UNSUPPORTED_VERSION";
/// The setting selects a mode this Scryer does not support.
pub(super) const UNSUPPORTED_MODE: &str = "MOVIE_PLACEMENT_UNSUPPORTED_MODE";
/// The list contains a blank, padded or repeated library ID.
pub(super) const INVALID_LIBRARY_IDS: &str = "MOVIE_PLACEMENT_INVALID_LIBRARY_IDS";

/// The category setting was sent for a facet other than Movie.
pub(super) const MOVIE_SCOPE_REQUIRED: &str = "MOVIE_PLACEMENT_MOVIE_SCOPE_REQUIRED";

/// A source selected for a kept move is outside the recorded title folder.
pub(in crate::library) const SOURCE_OUTSIDE_RECORDED_FOLDER: &str =
    "MOVIE_PLACEMENT_SOURCE_OUTSIDE_RECORDED_FOLDER";

/// Most primary files are outside the recorded title folder.
pub(in crate::library) const MAJORITY_OUTSIDE_RECORDED_FOLDER: &str =
    "MOVIE_PLACEMENT_MAJORITY_OUTSIDE_RECORDED_FOLDER";

#[cfg(test)]
const ALL: &[&str] = &[
    INVALID_CONFIG,
    UNSUPPORTED_VERSION,
    UNSUPPORTED_MODE,
    INVALID_LIBRARY_IDS,
    MOVIE_SCOPE_REQUIRED,
    SOURCE_OUTSIDE_RECORDED_FOLDER,
    MAJORITY_OUTSIDE_RECORDED_FOLDER,
];

#[test]
fn movie_placement_reasons_are_distinct_and_scoped() {
    assert_eq!(
        ALL.len(),
        ALL.iter().collect::<std::collections::HashSet<_>>().len()
    );
    for code in ALL {
        assert!(code.starts_with("MOVIE_PLACEMENT_"));
        assert!(
            code.bytes()
                .all(|byte| byte.is_ascii_uppercase() || byte == b'_')
        );
    }
}
