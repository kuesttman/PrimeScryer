//! Turning one parsed file name into the evidence the engine reads.
//!
//! Pure, and deliberately blind to the catalog's episodes: it reports what
//! the name says, never what it probably means. The only catalog fact it uses
//! is the set of names the title is known by, to tell a file of this title
//! from an intruder.

use scryer_release_parser::{ParsedEpisodeReleaseType, ParsedReleaseMetadata, ParsedSpecialKind};

use super::engine::{BridgeReading, FolderFileEvidence, FolderFileKind};
use super::names::{
    FolderFacts, Holds, KnownTitleNames, NameReading, Named, bracketed_holds,
    file_name_has_later_part, read_file_titles, title_key,
};
use super::reasons::refusal;

/// What the caller already knows about a file beyond its name.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileFacts {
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

/// What the title a file name carries says beyond the names it is known by.
pub fn file_title(parsed: &ParsedReleaseMetadata, known_names: &KnownTitleNames) -> NameReading {
    let mut title = read_file_titles(
        std::iter::once(parsed.normalized_title.as_str())
            .chain(parsed.normalized_title_variants.iter().map(String::as_str)),
        known_names,
    );
    title.later_part = title.later_part || file_name_has_later_part(&parsed.raw_title, known_names);
    title
}

/// What kind of file the parser, the words it set aside and the folders
/// describe together. Season zero written in the name outranks a folder: it
/// says which special the file is.
fn file_kind(
    parsed: &ParsedReleaseMetadata,
    words: Option<Holds>,
    folders: Option<Holds>,
    writes_season_zero: bool,
) -> FolderFileKind {
    let episode = parsed.episode.as_ref();
    let is_pack = episode.is_some_and(|episode| {
        episode.full_season
            || episode.is_multi_season
            || episode.is_series_pack
            || episode.is_partial_season
            || episode.release_type == ParsedEpisodeReleaseType::SeasonPack
    });
    let kind = match episode.and_then(|episode| episode.special_kind) {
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
    match words.max(folders.filter(|_| !writes_season_zero)) {
        Some(Holds::Extra) if kind != FolderFileKind::Pack => FolderFileKind::Extra,
        Some(Holds::Outside) if kind == FolderFileKind::Episode => FolderFileKind::Special,
        _ => kind,
    }
}

/// What the names around a file say against reading its number at all.
fn names_doubt(
    parsed: &ParsedReleaseMetadata,
    title: &NameReading,
    folders: &FolderFacts,
    bridge: &BridgeReading,
    numbers: &[u32],
) -> Option<&'static str> {
    let episode = parsed.episode.as_ref();
    let writes_season =
        title.season.is_some() || episode.is_some_and(|episode| episode.season.is_some());
    if folders.other_work
        || folders
            .numbers
            .iter()
            .any(|number| !numbers.contains(number))
    {
        return Some(refusal::FOLDER_NAMES_OTHER_WORK);
    }
    if folders.seasons_disagree {
        return Some(refusal::READINGS_DISAGREE);
    }
    // A cour the file itself names, translated by the bridge, says where its
    // numbers start; nothing else does.
    let cour_placed = title.named == Named::Cour && matches!(bridge, BridgeReading::Resolved(_));
    let later_part = episode
        .and_then(|episode| episode.season_part)
        .is_some_and(|part| part > 1)
        || folders.later_part
        || title.later_part
        || (!writes_season && title.named == Named::Cour);
    if later_part && !cour_placed && !matches!(bridge, BridgeReading::Unplaceable) {
        return Some(refusal::PART_MAY_RESTART);
    }
    let group = parsed.release_group.as_deref().map(title_key);
    let unfamiliar = folders
        .unfamiliar
        .iter()
        .any(|folder| Some(folder) != group.as_ref());
    if unfamiliar && (!writes_season || title.named == Named::Nothing) {
        return Some(refusal::FOLDER_NAME_NOT_KNOWN);
    }
    None
}

/// Evidence for one file from its parsed name and the folders above it.
pub fn file_evidence_from_parse(
    key: &str,
    parsed: &ParsedReleaseMetadata,
    known_names: &KnownTitleNames,
    title: &NameReading,
    folders: &FolderFacts,
    facts: FileFacts,
    title_year: Option<i32>,
) -> FolderFileEvidence {
    let another_year = title.season.is_none()
        && parsed
            .episode
            .as_ref()
            .is_none_or(|episode| episode.season.is_none())
        && parsed
            .year
            .zip(title_year)
            .is_some_and(|(written, expected)| written != expected);
    let names_catalog_title = title.named != Named::Nothing
        && title.unknown.is_empty()
        && title.number.is_none()
        && !title.derived
        && !another_year;
    let title_key = if names_catalog_title {
        Some(known_names.canonical().to_string())
    } else {
        // The longest form says what the title is not.
        parsed
            .normalized_title_variants
            .iter()
            .chain([&parsed.normalized_title])
            .map(|variant| title_key(variant))
            .max_by_key(String::len)
            .map(|key| match parsed.year {
                Some(year) if another_year => format!("{key}{year}"),
                _ => key,
            })
    }
    .filter(|key| !key.is_empty());

    let episode = parsed.episode.as_ref();
    let numbered_as_special = episode.is_some_and(|episode| episode.special_kind.is_some());
    let writes_season_zero = episode.is_some_and(|episode| episode.season == Some(0))
        && (!numbered_as_special || writes_special_season(key));
    let name = key.rsplit(['/', '\\']).next().unwrap_or(key);
    let kind = file_kind(
        parsed,
        title.holds.max(bracketed_holds(name)),
        folders.holds,
        writes_season_zero,
    );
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
    let numbers = if episodes.is_empty() {
        &absolutes
    } else {
        &episodes
    };

    FolderFileEvidence {
        key: key.to_string(),
        title_key,
        names_catalog_title,
        names_doubt: names_doubt(parsed, title, folders, &facts.bridge, numbers),
        season: episode
            .and_then(|episode| episode.season)
            .or(title.season)
            .filter(|season| *season != 0 || writes_season_zero),
        folder_season: folders.season,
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
