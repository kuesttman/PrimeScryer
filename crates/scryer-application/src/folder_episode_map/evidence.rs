//! Turning one parsed file name into the evidence the engine reads.
//!
//! Pure, and deliberately blind to the catalog's episodes: it reports what
//! the name says, never what it probably means. The only catalog fact it uses
//! is the set of names the title is known by, to tell a file of this title
//! from an intruder.

use std::collections::BTreeSet;

use scryer_release_parser::{ParsedEpisodeReleaseType, ParsedReleaseMetadata, ParsedSpecialKind};
use unicode_normalization::UnicodeNormalization;

use super::engine::{BridgeReading, FolderFileEvidence, FolderFileKind};

/// The form two spellings of one title share: letters and digits only,
/// lowercased, with diacritics folded away. Punctuation, spacing, case and
/// accents are how release names differ from the catalog's, and the parser
/// folds accents out of the title it reads.
pub fn title_key(name: &str) -> String {
    name.nfkd()
        .filter(|ch| ch.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// The names a title is known by, as [`title_key`]s, with the key every known
/// spelling collapses to.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KnownTitleNames {
    canonical: String,
    keys: BTreeSet<String>,
}

impl KnownTitleNames {
    pub fn new<'a>(name: &str, other_names: impl IntoIterator<Item = &'a str>) -> Self {
        let canonical = title_key(name);
        let mut keys = other_names
            .into_iter()
            .map(title_key)
            .filter(|key| !key.is_empty())
            .collect::<BTreeSet<_>>();
        if !canonical.is_empty() {
            keys.insert(canonical.clone());
        }
        Self { canonical, keys }
    }

    /// Recognize explicit identity conflicts in a named directory. Generic
    /// organizational labels and numeric season folders carry no title.
    pub fn folder_contradicts(&self, folder: &str, title_year: Option<i32>) -> bool {
        let key = title_key(folder);
        if self.knows(&key) {
            return false;
        }
        let derivative = ["liveaction", "remake", "spinoff"];
        if derivative.iter().any(|marker| key.contains(marker)) {
            return true;
        }
        self.keys.iter().any(|known| {
            key.strip_prefix(known).is_some_and(|suffix| {
                suffix
                    .get(..4)
                    .and_then(|year| year.parse::<i32>().ok())
                    .zip(title_year)
                    .is_some_and(|(written, expected)| {
                        (1900..=2099).contains(&written) && written != expected
                    })
            })
        })
    }

    fn knows(&self, key: &str) -> bool {
        self.keys.contains(key)
    }
}

/// What the caller already knows about a file beyond its name.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileFacts {
    /// The season the enclosing folder names (`Season 2`), if any.
    pub folder_season: Option<u32>,
    pub folder_contradicts_title: bool,
    pub duration_seconds: Option<u32>,
    /// The day the release appeared, on the engine's day scale.
    pub dated: Option<i32>,
    pub bridge: BridgeReading,
}

fn writes_special_season(key: &str) -> bool {
    let name = key.rsplit(['/', '\\']).next().unwrap_or(key);
    let mut explicit = false;
    for token in name.split(|ch: char| !ch.is_alphanumeric()) {
        if token.eq_ignore_ascii_case("season") {
            explicit = true;
            continue;
        }
        if explicit && matches!(token, "0" | "00") {
            return true;
        }
        explicit = false;
        let token = token.to_ascii_lowercase();
        if token == "s00"
            || token == "s0"
            || token
                .strip_prefix("s00e")
                .or_else(|| token.strip_prefix("s0e"))
                .is_some_and(|rest| rest.as_bytes().first().is_some_and(u8::is_ascii_digit))
            || token
                .strip_prefix("00x")
                .or_else(|| token.strip_prefix("0x"))
                .is_some_and(|rest| rest.as_bytes().first().is_some_and(u8::is_ascii_digit))
        {
            return true;
        }
    }
    false
}

/// Evidence for one file from its parsed name.
pub fn file_evidence_from_parse(
    key: &str,
    parsed: &ParsedReleaseMetadata,
    known_names: &KnownTitleNames,
    facts: FileFacts,
) -> FolderFileEvidence {
    let own_key = title_key(&parsed.normalized_title);
    let names_catalog_title = known_names.knows(&own_key)
        || parsed
            .normalized_title_variants
            .iter()
            .any(|variant| known_names.knows(&title_key(variant)));
    let title_key = if names_catalog_title {
        Some(known_names.canonical.clone())
    } else {
        Some(own_key)
    }
    .filter(|key| !key.is_empty());

    let episode = parsed.episode.as_ref();
    let special = episode.and_then(|episode| episode.special_kind);
    let is_pack = episode.is_some_and(|episode| {
        episode.full_season
            || episode.is_multi_season
            || episode.is_series_pack
            || episode.is_partial_season
            || episode.release_type == ParsedEpisodeReleaseType::SeasonPack
    });
    let kind = match special {
        _ if episode.is_some_and(|episode| episode.is_season_extra) => FolderFileKind::Extra,
        Some(ParsedSpecialKind::Ncop | ParsedSpecialKind::Nced | ParsedSpecialKind::Extra) => {
            FolderFileKind::Extra
        }
        Some(ParsedSpecialKind::Special | ParsedSpecialKind::Ova | ParsedSpecialKind::Oad) => {
            FolderFileKind::Special
        }
        None if is_pack => FolderFileKind::Pack,
        None => FolderFileKind::Episode,
    };
    let episodes = episode
        .map(|episode| episode.episode_numbers.clone())
        .unwrap_or_default();
    let absolutes = episode
        .map(|episode| {
            if episode.absolute_episode_numbers.is_empty() {
                episode.special_absolute_episode_numbers.clone()
            } else {
                episode.absolute_episode_numbers.clone()
            }
        })
        .unwrap_or_default();

    FolderFileEvidence {
        key: key.to_string(),
        title_key,
        names_catalog_title,
        folder_contradicts_title: facts.folder_contradicts_title,
        season: episode.and_then(|episode| episode.season).filter(|season| {
            kind != FolderFileKind::Special || *season != 0 || writes_special_season(key)
        }),
        folder_season: facts.folder_season,
        episodes,
        absolutes,
        kind,
        variant: variant_signature(parsed),
        duration_seconds: facts.duration_seconds,
        dated: facts.dated,
        bridge: facts.bridge,
    }
}

/// What tells two files of one episode apart, read off the name alone.
fn variant_signature(parsed: &ParsedReleaseMetadata) -> String {
    let mut parts = Vec::<String>::new();
    let mut push = |label: &str, value: Option<String>| {
        if let Some(value) = value.filter(|value| !value.trim().is_empty()) {
            parts.push(format!("{label}={}", value.trim().to_lowercase()));
        }
    };
    push("group", parsed.release_group.clone());
    push("quality", parsed.quality.clone());
    push("source", parsed.source.as_ref().map(ToString::to_string));
    push(
        "video",
        parsed.video_codec.as_ref().map(ToString::to_string),
    );
    push("audio", parsed.audio.as_ref().map(ToString::to_string));
    push("channels", parsed.audio_channels.clone());
    push("edition", parsed.edition.clone());
    push(
        "version",
        parsed.anime_version.map(|version| version.to_string()),
    );
    let mut languages = parsed.languages_audio.clone();
    languages.sort();
    languages.dedup();
    push(
        "languages",
        (!languages.is_empty()).then(|| languages.join("+")),
    );
    for (flag, set) in [
        ("dual", parsed.is_dual_audio),
        ("multi", parsed.is_multi_audio),
        ("remux", parsed.is_remux),
        ("hdr", parsed.detected_hdr),
        ("dv", parsed.is_dolby_vision),
        ("10bit", parsed.is_10bit),
        ("proper", parsed.is_proper_upload),
        ("repack", parsed.is_repack),
        ("uncensored", parsed.is_uncensored),
    ] {
        if set {
            parts.push(flag.to_string());
        }
    }
    parts.join("|")
}
