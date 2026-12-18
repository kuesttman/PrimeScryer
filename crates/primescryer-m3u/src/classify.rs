//! Deterministic, explainable classification of an entry.
//!
//! The rules form an ordered table; the first one that matches decides, and its
//! [`ClassificationReason`] says which. There is no scoring and no hidden
//! heuristic. The order, strongest evidence first:
//!
//! 1. **Explicit URL path**: an account-style path with a `/live/`, `/movie/`
//!    or `/series/` segment names its family.
//! 2. **Explicit live group**: a group phrase from the live rows of
//!    `GROUP_RULES` (`live`, `canais`, `channels`, `24/7`, ...). Live evidence
//!    beats the episode heuristic and any movie or episode group word.
//! 3. **Title episode marker**: `S01E02`, `1x02` and friends mean an episode.
//! 4. **Group phrase**: movie or episode rows of `GROUP_RULES`.
//! 5. **Unprefixed account path**: `/<user>/<pass>/<id>` counts as live, but
//!    it is a guess from the path shape, so any explicit group or title marker
//!    outranks it.
//! 6. **Container extension**: a film container, or `.ts` for live.
//! 7. **No evidence**: unknown.
//!
//! Group phrases are whole-word sequences, so `Serie A` and `Talk Show` match
//! nothing (only the plural `series` and the compound `tv shows` mean episodes).
//! `.m3u8` and `.mpd` carry no kind (they are segmented streaming and say
//! nothing about the content), so they fall through to the next rule.

use crate::title::TitleInfo;
use crate::url::{MediaExtension, UrlFacts, UrlFormat, XtreamKind};

/// What an entry is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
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

impl ContentKind {
    /// Stable `SCREAMING_SNAKE` code. A released code is never renamed or reused.
    pub const fn as_code(self) -> &'static str {
        match self {
            Self::Live => "M3U_KIND_LIVE",
            Self::Movie => "M3U_KIND_MOVIE",
            Self::Episode => "M3U_KIND_EPISODE",
            Self::Unknown => "M3U_KIND_UNKNOWN",
        }
    }
}

/// The rule that decided the [`ContentKind`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ClassificationReason {
    /// Rules 1 and 5: account-style URL path.
    UrlPathFormat,
    /// Rule 3: season/episode marker in the title.
    TitleEpisodeMarker,
    /// Rules 2 and 4: phrase in the group name.
    GroupKeyword,
    /// Rule 6: container extension of the URL.
    ContainerExtension,
    /// Rule 7: no rule matched.
    NoEvidence,
}

impl ClassificationReason {
    /// Every reason, in rule order.
    #[cfg(test)]
    pub(crate) const ALL: [ClassificationReason; 5] = [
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

/// Result of classifying an entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Classification {
    /// What the entry is.
    pub kind: ContentKind,
    /// Which rule said so.
    pub reason: ClassificationReason,
}

/// Group-name phrases and the kind they mean. A phrase is a sequence of words
/// (the group split on anything that is not a letter or digit, lowercased) that
/// must appear consecutively. The first row, in table order, that matches wins,
/// which is why live rows come first.
pub(crate) const GROUP_RULES: &[(&[&str], ContentKind)] = &[
    (&["live"], ContentKind::Live),
    (&["vivo"], ContentKind::Live),
    (&["channel"], ContentKind::Live),
    (&["channels"], ContentKind::Live),
    (&["canal"], ContentKind::Live),
    (&["canais"], ContentKind::Live),
    (&["24", "7"], ContentKind::Live),
    (&["series"], ContentKind::Episode),
    (&["séries"], ContentKind::Episode),
    (&["tv", "shows"], ContentKind::Episode),
    (&["season"], ContentKind::Episode),
    (&["seasons"], ContentKind::Episode),
    (&["temporada"], ContentKind::Episode),
    (&["temporadas"], ContentKind::Episode),
    (&["episodes"], ContentKind::Episode),
    (&["movies"], ContentKind::Movie),
    (&["movie"], ContentKind::Movie),
    (&["films"], ContentKind::Movie),
    (&["film"], ContentKind::Movie),
    (&["filmes"], ContentKind::Movie),
    (&["filme"], ContentKind::Movie),
    (&["cinema"], ContentKind::Movie),
];

/// Classifies an entry from its parsed title, its group and its URL facts.
pub(crate) fn classify(title: &TitleInfo, group: Option<&str>, url: &UrlFacts) -> Classification {
    let decided = |kind, reason| Classification { kind, reason };

    let path_kind = |kind: &XtreamKind| match kind {
        XtreamKind::Live => ContentKind::Live,
        XtreamKind::Movie => ContentKind::Movie,
        XtreamKind::Series => ContentKind::Episode,
    };
    if let UrlFormat::XtreamPath {
        kind,
        prefixed: true,
        ..
    } = &url.format
    {
        return decided(path_kind(kind), ClassificationReason::UrlPathFormat);
    }
    let group_kind = group.and_then(kind_from_group);
    if group_kind == Some(ContentKind::Live) {
        return decided(ContentKind::Live, ClassificationReason::GroupKeyword);
    }
    if title.has_episode_marker() {
        return decided(
            ContentKind::Episode,
            ClassificationReason::TitleEpisodeMarker,
        );
    }
    if let Some(kind) = group_kind {
        return decided(kind, ClassificationReason::GroupKeyword);
    }
    if let UrlFormat::XtreamPath { kind, .. } = &url.format {
        return decided(path_kind(kind), ClassificationReason::UrlPathFormat);
    }
    match url.extension {
        Some(MediaExtension::Ts) => {
            decided(ContentKind::Live, ClassificationReason::ContainerExtension)
        }
        Some(extension) if extension.is_movie_container() => {
            decided(ContentKind::Movie, ClassificationReason::ContainerExtension)
        }
        _ => decided(ContentKind::Unknown, ClassificationReason::NoEvidence),
    }
}

fn kind_from_group(group: &str) -> Option<ContentKind> {
    let words: Vec<String> = group
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect();
    GROUP_RULES
        .iter()
        .find(|(phrase, _)| contains_phrase(&words, phrase))
        .map(|(_, kind)| *kind)
}

/// Whether `phrase` appears as consecutive words.
fn contains_phrase(words: &[String], phrase: &[&str]) -> bool {
    !phrase.is_empty()
        && words.windows(phrase.len()).any(|window| {
            window
                .iter()
                .zip(phrase)
                .all(|(word, expected)| word == expected)
        })
}
