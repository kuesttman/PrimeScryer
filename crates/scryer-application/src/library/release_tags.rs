//! Pure assembly of the `{release_tags}` and `{episode_code}` rename tokens.

use crate::release_parser::StreamingService;

/// The facts of one file that its release tags are written from. An empty or
/// absent fact leaves its part out.
#[derive(Debug, Clone, Default)]
pub(crate) struct ReleaseTagFacts<'a> {
    pub quality: &'a str,
    pub bitrate_kbps: Option<u64>,
    pub edition: &'a str,
    pub streaming_service: Option<&'a StreamingService>,
    pub source: &'a str,
    pub dynamic_range: &'a str,
    /// Normalized codes of the audio languages.
    pub audio_languages: &'a [String],
    pub portuguese_tracks: usize,
    /// What the release name says, used when no language is known.
    pub dual_audio_hint: bool,
    pub video_codec: &'a str,
    pub audio_codec: &'a str,
    pub audio_channels: &'a str,
    /// Episodes spell the audio channels and tell `MULTi` apart; movies don't.
    pub episodic: bool,
}

pub(crate) fn release_tags(_facts: &ReleaseTagFacts<'_>) -> String {
    String::new()
}

/// The first block of `tags`: what a media server tells two versions apart by.
pub(crate) fn first_block(_tags: &str) -> &str {
    ""
}

/// `tags` with the source spelled without a hyphen, for versions that share
/// their first block: Jellyfin cuts a version label at its last `-`.
pub(crate) fn hyphenless_web_dl(tags: &str) -> String {
    tags.to_string()
}

/// `S01E05`, or `S01E02-E03` for a file spanning episodes. Empty without both
/// numbers.
pub(crate) fn episode_code(_season: &str, _episode: &str) -> String {
    String::new()
}
