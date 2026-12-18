//! Deterministic, explainable classification of an entry.
//!
//! The rules form an ordered table; the first one that matches decides, and its
//! [`ClassificationReason`] says which. There is no scoring and no hidden
//! heuristic. The order, strongest evidence first:
//!
//! 1. **URL path format**: an account-style path names its family
//!    (`/live/`, `/movie/`, `/series/`; the unprefixed form counts as live).
//! 2. **Title episode marker**: `S01E02`, `1x02` and friends mean an episode.
//! 3. **Group keyword**: a word of the group name found in [`GROUP_WORDS`].
//! 4. **Container extension**: [`MOVIE_EXTENSIONS`] or [`LIVE_EXTENSIONS`].
//! 5. **No evidence**: unknown.
//!
//! `.m3u8` and `.mpd` carry no kind (they are segmented streaming and say
//! nothing about the content), so they fall through to the next rule.

use crate::title::TitleInfo;
use crate::url::{UrlFacts, UrlFormat, XtreamKind};

/// What an entry is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ContentKind {
    /// A live channel.
    Live,
    /// A film.
    Movie,
    /// One episode of a series.
    Episode,
    /// Nothing in the entry says.
    Unknown,
}

/// The rule that decided the [`ContentKind`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ClassificationReason {
    /// Rule 1: account-style URL path.
    UrlPathFormat,
    /// Rule 2: season/episode marker in the title.
    TitleEpisodeMarker,
    /// Rule 3: keyword in the group name.
    GroupKeyword,
    /// Rule 4: container extension of the URL.
    ContainerExtension,
    /// Rule 5: no rule matched.
    NoEvidence,
}

impl ClassificationReason {
    /// Every reason, in rule order.
    pub const ALL: [ClassificationReason; 5] = [
        Self::UrlPathFormat,
        Self::TitleEpisodeMarker,
        Self::GroupKeyword,
        Self::ContainerExtension,
        Self::NoEvidence,
    ];

    /// Stable `SCREAMING_SNAKE` code. A released code is never renamed or reused.
    pub const fn as_code(self) -> &'static str {
        match self {
            Self::UrlPathFormat => "M3U_CLASS_URL_PATH_FORMAT",
            Self::TitleEpisodeMarker => "M3U_CLASS_TITLE_EPISODE_MARKER",
            Self::GroupKeyword => "M3U_CLASS_GROUP_KEYWORD",
            Self::ContainerExtension => "M3U_CLASS_CONTAINER_EXTENSION",
            Self::NoEvidence => "M3U_CLASS_NO_EVIDENCE",
        }
    }
}

/// Result of [`classify`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Classification {
    /// What the entry is.
    pub kind: ContentKind,
    /// Which rule said so.
    pub reason: ClassificationReason,
}

/// Group-name words and the kind they mean. Compared in lowercase against the
/// words of the group (split on anything that is not a letter or digit). The
/// first row, in table order, that matches any word wins.
pub const GROUP_WORDS: &[(&str, ContentKind)] = &[
    ("series", ContentKind::Episode),
    ("serie", ContentKind::Episode),
    ("séries", ContentKind::Episode),
    ("série", ContentKind::Episode),
    ("shows", ContentKind::Episode),
    ("show", ContentKind::Episode),
    ("season", ContentKind::Episode),
    ("seasons", ContentKind::Episode),
    ("temporada", ContentKind::Episode),
    ("temporadas", ContentKind::Episode),
    ("episodes", ContentKind::Episode),
    ("movies", ContentKind::Movie),
    ("movie", ContentKind::Movie),
    ("films", ContentKind::Movie),
    ("film", ContentKind::Movie),
    ("filmes", ContentKind::Movie),
    ("filme", ContentKind::Movie),
    ("cinema", ContentKind::Movie),
    ("live", ContentKind::Live),
    ("vivo", ContentKind::Live),
    ("channels", ContentKind::Live),
    ("channel", ContentKind::Live),
    ("canais", ContentKind::Live),
    ("canal", ContentKind::Live),
];

/// Container extensions that mean a film.
pub const MOVIE_EXTENSIONS: &[&str] = &[
    "mp4", "mkv", "avi", "mov", "wmv", "flv", "mpg", "mpeg", "m4v", "webm", "ogv", "divx",
];

/// Extensions that mean a live stream (raw MPEG transport stream).
pub const LIVE_EXTENSIONS: &[&str] = &["ts"];

/// Classifies an entry from its parsed title, its group and its URL facts.
pub fn classify(title: &TitleInfo, group: Option<&str>, url: &UrlFacts) -> Classification {
    let decided = |kind, reason| Classification { kind, reason };

    if let UrlFormat::XtreamPath { kind, .. } = &url.format {
        let kind = match kind {
            XtreamKind::Live => ContentKind::Live,
            XtreamKind::Movie => ContentKind::Movie,
            XtreamKind::Series => ContentKind::Episode,
        };
        return decided(kind, ClassificationReason::UrlPathFormat);
    }
    if title.has_episode_marker() {
        return decided(
            ContentKind::Episode,
            ClassificationReason::TitleEpisodeMarker,
        );
    }
    if let Some(kind) = group.and_then(kind_from_group) {
        return decided(kind, ClassificationReason::GroupKeyword);
    }
    if let Some(extension) = url.extension.as_deref() {
        if MOVIE_EXTENSIONS.contains(&extension) {
            return decided(ContentKind::Movie, ClassificationReason::ContainerExtension);
        }
        if LIVE_EXTENSIONS.contains(&extension) {
            return decided(ContentKind::Live, ClassificationReason::ContainerExtension);
        }
    }
    decided(ContentKind::Unknown, ClassificationReason::NoEvidence)
}

fn kind_from_group(group: &str) -> Option<ContentKind> {
    let words: Vec<String> = group
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect();
    GROUP_WORDS
        .iter()
        .find(|(keyword, _)| words.iter().any(|word| word == keyword))
        .map(|(_, kind)| *kind)
}
