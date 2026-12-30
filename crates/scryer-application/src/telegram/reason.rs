//! Stable evidence codes. Counts, denominators and points travel separately.

/// The text names one or more kinds of content.
pub const CONTENT: &str = "TELEGRAM_CONTENT";
/// The text names a release format or resolution.
pub const FORMAT: &str = "TELEGRAM_FORMAT";
/// The text mentions dubbing or subtitles.
pub const LANGUAGE: &str = "TELEGRAM_LANGUAGE";
/// The text suggests an unrelated purpose.
pub const CONTRARY: &str = "TELEGRAM_CONTRARY";
/// The dialog is a group.
pub const GROUP: &str = "TELEGRAM_GROUP";
/// The video counter is positive.
pub const VIDEOS: &str = "TELEGRAM_VIDEOS";
/// Documents may contain videos sent as files.
pub const DOCUMENTS: &str = "TELEGRAM_DOCUMENTS";
/// Both counters are known to be zero.
pub const EMPTY: &str = "TELEGRAM_EMPTY";
/// No text, counters or sample provided a signal.
pub const NO_EVIDENCE: &str = "TELEGRAM_NO_EVIDENCE";
/// No sampled file was recognizable as a release.
pub const NO_MATCHES: &str = "TELEGRAM_NO_MATCHES";
/// Files recognized as episodes out of the sample.
pub const EPISODES: &str = "TELEGRAM_EPISODES";
/// Files recognized as movies out of the sample.
pub const MOVIES: &str = "TELEGRAM_MOVIES";
/// Combined evidence when the sample contains both movies and episodes.
pub const MIXED_SAMPLE: &str = "TELEGRAM_MIXED_SAMPLE";

pub const ALL: &[&str] = &[
    CONTENT,
    FORMAT,
    LANGUAGE,
    CONTRARY,
    GROUP,
    VIDEOS,
    DOCUMENTS,
    EMPTY,
    NO_EVIDENCE,
    NO_MATCHES,
    EPISODES,
    MOVIES,
    MIXED_SAMPLE,
];

#[test]
fn codes_are_distinct_and_area_prefixed() {
    let mut seen = std::collections::HashSet::new();
    for &code in ALL {
        assert!(seen.insert(code), "{code}");
        assert!(code.starts_with("TELEGRAM_"));
        assert!(code.split('_').all(|word| {
            !word.is_empty()
                && word
                    .bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        }));
    }
}
