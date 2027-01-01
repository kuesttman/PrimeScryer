use super::caption::{self, Caption};
use regex::Regex;
use scryer_domain::title_spelling::title_lookup_form;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::LazyLock;

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct MessageFile {
    pub id: i32,
    pub date: i32,
    pub name: String,
    pub size: i64,
    pub mime: String,
    pub duration: Option<f64>,
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub caption: String,
    pub grouped_id: Option<i64>,
    /// Caption on a photo in the album or immediately before this message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub photo_caption: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum IdentificationSource {
    Filename,
    Caption,
    Both,
    Album,
    Poster,
    Conflict,
}

impl IdentificationSource {
    pub fn code(self) -> &'static str {
        match self {
            Self::Filename => "FILENAME",
            Self::Caption => "CAPTION",
            Self::Both => "BOTH",
            Self::Album => "ALBUM",
            Self::Poster => "POSTER",
            Self::Conflict => "CONFLICT",
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct FileRelease {
    pub title: String,
    /// Unlabeled headings awaiting a single exact catalog identity.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub title_candidates: Vec<String>,
    pub year: Option<i32>,
    pub season: Option<u32>,
    pub episode: Option<u32>,
    pub resolution: Option<String>,
    pub language: Option<String>,
    #[serde(default)]
    pub audio: Option<String>,
    #[serde(default)]
    pub identification_source: Option<IdentificationSource>,
    #[serde(default)]
    pub episodes: Vec<u32>,
    #[serde(default)]
    pub absolute_range: bool,
    #[serde(default)]
    pub edition: super::Edition,
    #[serde(default)]
    pub episodic: bool,
    #[serde(default)]
    pub accepted: bool,
}

impl FileRelease {
    /// Project the last comparison without overwriting the stored heading evidence.
    pub fn apply_heading_match(&mut self, reason: &str, form: Option<&str>) {
        if self.title_candidates.is_empty() {
            return;
        }
        if reason == super::comparison_reason::CONFLICT {
            self.identification_source = Some(IdentificationSource::Conflict);
        } else if let Some(form) = form
            && let Some(title) = self
                .title_candidates
                .iter()
                .find(|t| title_lookup_form(t) == form)
        {
            self.title.clone_from(title);
        }
    }
}

#[derive(Clone)]
pub struct FilePart {
    pub key: String,
    pub number: i64,
    pub total: Option<i64>,
}

#[derive(Clone)]
pub struct HistoryFile {
    pub media: MessageFile,
    pub parsed: FileRelease,
    pub part: Option<FilePart>,
}

pub struct FileItem {
    pub channel_id: i64,
    pub channel_name: String,
    pub total_size: i64,
    pub situation: String,
    pub kind: String,
    pub reason: String,
    pub matched_title: Option<String>,
    pub matched_title_id: Option<String>,
    pub episode_ids: Vec<String>,
    pub media: MessageFile,
    pub parsed: Option<FileRelease>,
    pub parts: i64,
    pub status: String,
}

pub const COMPLETE: &str = "COMPLETE";
pub const INCOMPLETE: &str = "INCOMPLETE";
pub const DELETED: &str = "DELETED";

static PART: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?ix)^(?<stem>.*?)(?:
            \.(?<split>[0-9]{3})
          | (?<separator>[._\s])part(?<part>[0-9]{1,5})(?<ext>\.[a-z0-9-]+)
          | [._\s-]*\(\s*(?<index>[0-9]{1,5})\s+(?:de|of)\s+(?<total>[0-9]{1,5})\s*\)(?<suffix>\.[a-z0-9]{2,8})?
        )$",
    ).unwrap()
});
static GENERIC: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"(?i)^(?:(?:video|vid|file|arquivo|document|movie|telegram)[-_ .]*)?[0-9_-]*(?:\.[a-z0-9]{2,8})?$"
).unwrap()
});

pub fn file_part(name: &str) -> Option<FilePart> {
    split_part(name.trim()).map(|(part, _)| part)
}

fn split_part(name: &str) -> Option<(FilePart, String)> {
    let groups = PART.captures(name)?;
    let stem = groups["stem"].trim_end_matches([' ', '.', '_', '-']);
    if stem.is_empty() {
        return None;
    }
    let archive = |ext: &str| matches!(ext, "rar" | "7z" | "zip");
    let video = |ext: &str| scryer_domain::VIDEO_EXTENSIONS.contains(&ext);
    let (style, digits, suffix) = if let Some(split) = groups.name("split") {
        let (_, ext) = groups["stem"].rsplit_once('.')?;
        let ext = ext.to_ascii_lowercase();
        if !archive(&ext) && !video(&ext) {
            return None;
        }
        ("split", split.as_str(), "")
    } else if let Some(part) = groups.name("part") {
        let ext = groups["ext"][1..].to_ascii_lowercase();
        if !(archive(&ext)
            || (&groups["separator"] == "." && video(&ext) && part.as_str().starts_with('0')))
        {
            return None;
        }
        ("part", part.as_str(), &groups["ext"])
    } else {
        (
            "de",
            &groups["index"],
            groups.name("suffix").map_or("", |m| m.as_str()),
        )
    };
    let number = digits.parse::<i64>().ok()?;
    let total = groups
        .name("total")
        .and_then(|m| m.as_str().parse::<i64>().ok());
    if number == 0 || total.is_some_and(|n| n < number) {
        return None;
    }
    // A caption can contain thousands of multi-byte characters. Never truncate a
    // group key into a collision or exceed the PostgreSQL index entry size.
    let release = format!("{stem}{suffix}");
    let key = format!("{style}:{release}").to_lowercase();
    if key.len() > 2048 {
        return None;
    }
    Some((FilePart { key, number, total }, release))
}

// The caller groups by account, channel and key. With no declared total,
// require at least two distinct parts and an unbroken sequence starting at 1.
pub fn part_status(
    distinct: i64,
    highest: i64,
    min_total: Option<i64>,
    max_total: Option<i64>,
) -> &'static str {
    if min_total == max_total
        && distinct == highest
        && max_total.map_or(distinct >= 2, |n| distinct == n)
    {
        COMPLETE
    } else {
        INCOMPLETE
    }
}

/// Only a declared (n of m) group can represent numbered episodes.
pub fn episode_group(key: &str, members: i64, known: i64, shortest: f64, seconds: f64) -> bool {
    key.starts_with("de:")
        && members > 1
        && members == known
        && shortest >= 900.0
        && seconds > 14400.0
}

static NUMBER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?:[st](\d{1,3})[ ._-]*)?e(?:p(?:is[oó]dio)?)?[ ._-]*(\d{1,4})$").unwrap()
});

fn opaque(name: &str) -> bool {
    let name = name.trim();
    GENERIC.is_match(name)
        || NUMBER.is_match(name)
        || !name.chars().any(char::is_alphabetic)
        || (name.len() >= 8
            && name.bytes().all(|c| c.is_ascii_alphanumeric())
            && name.bytes().filter(u8::is_ascii_digit).count() >= 2
            && name
                .trim_end_matches(|c: char| c.is_ascii_digit())
                .bytes()
                .any(|c| c.is_ascii_digit()))
        || (name.len() >= 16 && name.bytes().all(|c| c.is_ascii_hexdigit() || c == b'-'))
}

fn different(a: &str, b: &str) -> bool {
    !a.is_empty() && !b.is_empty() && title_lookup_form(a) != title_lookup_form(b)
}

// Combine only compatible evidence. Equivalent spellings need a stable
// representative too, since the parsed release is persisted and compared.
fn merge_album(album: &mut Caption, incoming: Caption) -> bool {
    fn merge<T: Eq>(field: &mut Option<T>, incoming: Option<T>) -> bool {
        match (field.as_ref(), incoming) {
            (Some(a), Some(b)) => *a == b,
            (None, value) => {
                *field = value;
                true
            }
            (_, None) => true,
        }
    }
    if different(&album.title, &incoming.title)
        || different(&album.original, &incoming.original)
        || (!album.title.is_empty() && album.alternatives != incoming.alternatives)
    {
        return false;
    }
    if album.title.is_empty() || incoming.title < album.title {
        album.title = incoming.title;
        album.alternatives = incoming.alternatives;
    }
    if album.original.is_empty()
        || (!incoming.original.is_empty() && incoming.original < album.original)
    {
        album.original = incoming.original;
    }
    album.labeled |= incoming.labeled;
    album.series |= incoming.series;
    merge(&mut album.season, incoming.season)
        && merge(&mut album.year, incoming.year)
        && merge(&mut album.quality, incoming.quality)
        && merge(&mut album.audio, incoming.audio)
        && merge(&mut album.language, incoming.language)
}

// One pass per channel page. Only a shared title, season and release facts
// may cross message boundaries. An episode belongs to its own message.
pub fn analyze_files(files: Vec<MessageFile>) -> Vec<HistoryFile> {
    let mut albums = HashMap::new();
    let mut conflicts = std::collections::HashSet::new();
    let mut captions = Vec::with_capacity(files.len());
    for file in &files {
        let caption = Caption::parse(&file.caption);
        if let Some(id) = file.grouped_id {
            let shared = if caption.title.is_empty() {
                file.photo_caption
                    .as_deref()
                    .map(Caption::parse)
                    .unwrap_or_default()
            } else {
                caption.clone()
            };
            if !shared.title.is_empty() && !merge_album(albums.entry(id).or_default(), shared) {
                conflicts.insert(id);
            }
        }
        captions.push(caption);
    }
    files
        .into_iter()
        .zip(captions)
        .map(|(file, mut caption)| {
            let mut source = IdentificationSource::Caption;
            if let Some(id) = file.grouped_id {
                if conflicts.contains(&id) {
                    source = IdentificationSource::Conflict;
                } else if let Some(album) = albums.get(&id)
                    && caption.title.is_empty()
                {
                    caption.title.clone_from(&album.title);
                    caption.labeled = album.labeled;
                    caption.alternatives.clone_from(&album.alternatives);
                    caption.original.clone_from(&album.original);
                    caption.year = caption.year.or(album.year);
                    caption.season = caption.season.or(album.season);
                    caption.series |= album.series;
                    caption.quality = caption.quality.or_else(|| album.quality.clone());
                    caption.audio = caption.audio.or_else(|| album.audio.clone());
                    caption.language = caption.language.or_else(|| album.language.clone());
                    source = IdentificationSource::Album;
                }
            } else if file.caption.trim().is_empty()
                && let Some(photo) = &file.photo_caption
            {
                let poster = Caption::parse(photo);
                caption.title = poster.title;
                caption.alternatives = poster.alternatives;
                source = IdentificationSource::Poster;
            }
            analyze(file, caption, source)
        })
        .collect()
}

pub fn analyze_file(media: MessageFile) -> HistoryFile {
    analyze_files(vec![media]).pop().unwrap()
}

fn analyze(media: MessageFile, caption: Caption, mut source: IdentificationSource) -> HistoryFile {
    use IdentificationSource::*;
    let name = media.name.trim();
    let (part, release) = split_part(name)
        .or_else(|| {
            GENERIC
                .is_match(name)
                .then(|| split_part(media.caption.trim().lines().next()?))
                .flatten()
        })
        .unzip();
    let release = release.as_deref().unwrap_or(name);
    let filename = if GENERIC.is_match(name) {
        name
    } else {
        release
    };
    let accepted = filename
        .rsplit_once('.')
        .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("mkv") || ext.eq_ignore_ascii_case("mp4"))
        || (filename.is_empty() && matches!(media.mime.as_str(), "video/mp4" | "video/x-matroska"));
    let parsed = crate::parse_release_metadata(release);
    let stem = release.rsplit_once('.').map_or(release, |(stem, _)| stem);
    let numbers = NUMBER.captures(stem);
    let number = |i| numbers.as_ref()?.get(i)?.as_str().parse::<u32>().ok();
    let weak = opaque(stem) || opaque(&parsed.normalized_title);
    let episode = parsed
        .episode
        .as_ref()
        .filter(|_| !weak || numbers.is_some());
    let absolute_range = episode.is_some_and(|e| {
        e.season.is_none() && e.episode_numbers.is_empty() && e.absolute_episode_numbers.len() > 1
    });
    let mut result = FileRelease {
        title_candidates: Vec::new(),
        accepted,
        edition: super::Edition::of(None, release),
        episodic: episode.is_some() || numbers.is_some(),
        absolute_range,
        episodes: episode
            .map(|e| {
                if absolute_range {
                    e.absolute_episode_numbers.clone()
                } else {
                    e.episode_numbers.clone()
                }
            })
            .unwrap_or_default(),
        title: if weak {
            String::new()
        } else {
            parsed.normalized_title
        },
        year: parsed.year.filter(|_| !weak),
        // The general parser defaults E05 to S01E05. Only a season written
        // in the counter can contradict a season supplied by the album.
        season: if numbers.is_some() && caption.season.is_some() {
            number(1)
        } else {
            number(1).or_else(|| episode.and_then(|e| e.season))
        },
        episode: number(2)
            .or_else(|| episode.and_then(|e| e.first_episode().or(e.absolute_episode))),
        resolution: parsed.quality,
        language: parsed.languages_audio.into_iter().next(),
        audio: caption::audio(stem).or_else(|| parsed.is_dual_audio.then(|| "DUAL".into())),
        identification_source: (!weak).then_some(Filename),
    };
    if source == Poster && !weak {
        source = Filename;
    } else if different(&result.title, &caption.title)
        && (caption.original.is_empty() || different(&result.title, &caption.original))
        && caption
            .alternatives
            .iter()
            .all(|title| different(&result.title, title))
        || result.year.zip(caption.year).is_some_and(|(a, b)| a != b)
        || result
            .season
            .zip(caption.season)
            .is_some_and(|(a, b)| a != b)
        || result
            .episode
            .zip(caption.episode)
            .is_some_and(|(a, b)| a != b && !result.episodes.contains(&b))
    {
        source = Conflict;
    }
    if source == Conflict {
        result.identification_source = Some(Conflict);
    } else if source != Filename {
        let use_title = weak && !caption.title.is_empty();
        let supplemental = (result.year.is_none() && caption.year.is_some())
            || (result.season.is_none() && caption.season.is_some())
            || (result.episode.is_none() && caption.episode.is_some())
            || (result.resolution.is_none() && caption.quality.is_some())
            || (result.language.is_none() && caption.language.is_some())
            || (result.audio.is_none() && caption.audio.is_some())
            || (!result.episodic && caption.series);
        if use_title || supplemental {
            result.identification_source =
                Some(if (!weak || numbers.is_some()) && source == Caption {
                    Both
                } else {
                    source
                });
        }
        if use_title {
            if caption.alternatives.is_empty() && (caption.labeled || caption.season.is_none()) {
                result.title = caption.title;
            } else {
                result.title_candidates.push(caption.title);
                result.title_candidates.extend(caption.alternatives);
            }
        }
        result.year = result.year.or(caption.year);
        result.season = result.season.or(caption.season);
        result.episode = result.episode.or(caption.episode);
        result.episodic |= caption.series;
        result.resolution = result.resolution.or(caption.quality);
        result.audio = result.audio.or(caption.audio);
        result.language = result.language.or(caption.language);
    }
    result.resolution = result.resolution.or_else(|| {
        crate::catalog_sources::resolution_class(media.width, media.height)
            .map(|r| r.as_str().to_owned())
    });
    HistoryFile {
        media,
        parsed: result,
        part,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn groups_unordered_distinct_parts_and_respects_declared_totals() {
        for pair in [
            ["Orbita.mkv.002", "Orbita.mkv.001"],
            ["Orbita.mp4.002", "Orbita.mp4.001"],
            ["Orbita.7z.002", "Orbita.7z.001"],
            ["Orbita.zip.002", "Orbita.zip.001"],
            ["Orbita.rar.002", "Orbita.rar.001"],
            ["Orbita.part02.mkv", "Orbita.part01.mkv"],
            ["Orbita.part002.mp4", "Orbita.part001.mp4"],
            ["Orbita.part2.7z", "Orbita.part1.7z"],
            ["Orbita.part2.zip", "Orbita.part1.zip"],
            ["Orbita (2 of 3).mkv", "Orbita (1 of 3).mkv"],
            ["Orbita part2.rar", "Orbita.part1.rar"],
            ["Orbita_part2.rar", "Orbita.part1.rar"],
            ["Orbita.part2.rar", "Orbita.part1.rar"],
            ["Orbita (2 de 3).mkv", "Orbita (1 de 3).mkv"],
        ] {
            let [second, first] = pair.map(|s| file_part(s).unwrap());
            assert_eq!(first.key, second.key);
            assert_eq!((first.number, second.number), (1, 2));
            assert_eq!(part_status(1, 2, second.total, second.total), INCOMPLETE);
            let expected = if first.total.is_some() {
                INCOMPLETE
            } else {
                COMPLETE
            };
            assert_eq!(part_status(2, 2, first.total, second.total), expected);
        }
        assert_eq!(part_status(3, 3, Some(3), Some(3)), COMPLETE);
        assert_eq!(part_status(2, 3, None, None), INCOMPLETE);
        assert_eq!(part_status(3, 3, Some(2), Some(3)), INCOMPLETE);
        assert!(file_part("Orbita.S01E01.mkv").is_none());
    }

    #[test]
    fn long_numbered_videos_are_episodes_only_on_complete_duration_evidence() {
        assert!(episode_group("de:orbit.mkv", 12, 12, 900.0, 14401.0));
        assert!(!episode_group("de:orbit.mkv", 12, 11, 900.0, 16000.0));
        assert!(!episode_group("de:orbit.mkv", 12, 12, 899.0, 16000.0));
        assert!(!episode_group("de:orbit.mkv", 12, 12, 900.0, 14400.0));
        assert!(!episode_group("part:orbit.mkv", 12, 12, 900.0, 16000.0));
    }

    #[test]
    fn keeps_titles_episodes_and_codecs_intact() {
        for name in [
            "Show.S01E01.1080p.WEB-DL.AAC2.0.H.264.mkv",
            "Show.S01E01.1080p.WEB-DL.AAC2.0.H.265.mkv",
            "Naruto.Shippuuden.220.mkv",
            "One.Piece.001.mkv",
            "Dune.Part.2.mkv",
            "Dune.Part2.mkv",
            "Dune Part02.mkv",
            "Dune_Part02.mkv",
            "Filme.Parte.1.mkv",
            "Orbita.002",
            "Orbita.txt.001",
            "Orbita.mkv.001.rar",
            "Orbita.part01.txt",
            "Orbita.part00.mkv",
        ] {
            let result = analyze_file(message(name));
            assert!(result.part.is_none(), "{name}");
            let expected = crate::parse_release_metadata(name);
            let episode = expected.episode.as_ref();
            assert_eq!(result.parsed.title, expected.normalized_title, "{name}");
            assert_eq!(
                result.parsed.season,
                episode.and_then(|e| e.season),
                "{name}"
            );
            assert_eq!(
                result.parsed.episode,
                episode.and_then(|e| e.first_episode().or(e.absolute_episode)),
                "{name}"
            );
        }
    }

    fn message(name: &str) -> MessageFile {
        MessageFile {
            id: 1,
            date: 1,
            name: name.into(),
            size: 1,
            mime: "video/mp4".into(),
            duration: None,
            width: None,
            height: None,
            caption: String::new(),
            photo_caption: None,
            grouped_id: None,
        }
    }

    #[test]
    fn compares_only_complete_accepted_containers() {
        use crate::telegram::{ComparisonInput, Edition};
        for (name, status, eligible) in [
            ("Orbit.2024.1080p.MKV", COMPLETE, true),
            ("Orbit.2024.mp4", COMPLETE, true),
            ("Orbit.2024.mp4.001", COMPLETE, true),
            ("Orbit.2024.2160p.avi", COMPLETE, false),
            ("Orbit.2024.part01.rar", COMPLETE, false),
            ("Orbit.2024 (1 de 2).mkv", INCOMPLETE, false),
            ("Orbit.2024.mp4", DELETED, false),
        ] {
            let input = ComparisonInput::new(analyze_file(message(name)).parsed, status.into());
            assert_eq!(!input.offers().is_empty(), eligible, "{name}");
            if !eligible {
                assert_eq!(
                    input.decide(&[]).unwrap().situation,
                    if status == COMPLETE {
                        "UNKNOWN"
                    } else {
                        status
                    }
                );
            }
        }
        for (tag, edition) in [
            ("Uncut", Edition::Uncut),
            ("Sem censura", Edition::Uncut),
            ("Extended", Edition::Extended),
            ("Director's Cut", Edition::DirectorsCut),
            ("Remastered", Edition::Remaster),
        ] {
            assert_eq!(Edition::of(None, &format!("Orbit.2024.{tag}.mkv")), edition);
            assert_eq!(Edition::of(Some(tag), "Orbit.mp4"), edition);
        }
    }

    #[test]
    fn compares_every_absolute_episode_in_an_anime_range() {
        let file = analyze_file(message(
            "[GroupTag] Quiet Meridian 001-003 (1080p) [Batch].mkv",
        ));
        assert_eq!(file.parsed.season, None);
        assert!(file.parsed.absolute_range);
        assert_eq!(file.parsed.episodes, [1, 2, 3]);
        let input = super::super::ComparisonInput::new(file.parsed, COMPLETE.into());
        assert_eq!(
            input
                .offers()
                .iter()
                .map(|offer| offer.episode_number)
                .collect::<Vec<_>>(),
            [Some(1), Some(2), Some(3)]
        );
    }

    #[test]
    fn unresolved_anime_keeps_its_kind_without_claiming_a_title() {
        use crate::catalog_sources::{LocalFacts, LocalTitle, LocalTitleKind};
        use scryer_domain::MediaFacet;
        let file = analyze_file(message("Orbit.S01E03.1080p.mkv"));
        let input = super::super::ComparisonInput::new(file.parsed, COMPLETE.into());
        let title = |id: &str, facet| LocalTitle {
            title_id: id.into(),
            facet,
            kind: LocalTitleKind::Series,
            under_form: true,
            imdb: Default::default(),
            year: None,
            possession: Default::default(),
            episodes: vec![],
        };
        let anime = title("a", MediaFacet::Anime);
        for (titles, situation, kind) in [
            (vec![anime.clone()], "UNKNOWN", "ANIME"),
            (
                vec![anime.clone(), title("b", MediaFacet::Anime)],
                "AMBIGUOUS",
                "ANIME",
            ),
            (
                vec![anime, title("c", MediaFacet::Series)],
                "AMBIGUOUS",
                "SERIES",
            ),
        ] {
            let n = titles.len();
            let facts = LocalFacts::new(titles, n, 0).unwrap();
            let result = input.decide(&[facts]).unwrap();
            assert_eq!((result.situation, result.kind), (situation, kind));
            assert!(result.title_id.is_none());
        }
    }

    #[test]
    fn recognizes_special_editions_in_release_names() {
        use super::super::Edition::*;
        for (name, edition) in [
            ("Filme (2019) Versão Estendida 1080p.mkv", Extended),
            ("Filme.2019.VERSAO_ESTENDIDO.mkv", Extended),
            ("Filme.2019.Versao-Extendida.mkv", Extended),
            ("Filme.2019.Versao.do.Diretor.mkv", DirectorsCut),
            ("Filme.2019.VERSÃO_DO_DIRETOR.mkv", DirectorsCut),
            ("Filme.2019.Corte_do-diretor.mkv", DirectorsCut),
            ("Filme.2019.Remasterizado.mkv", Remaster),
            ("Filme.2019.Remasterizada.mkv", Remaster),
            ("Filme.2019.Sem.Cortes.mkv", Uncut),
            ("Filme.2019.Sem-Censura.mkv", Uncut),
            ("Filme.2019.SEM_CENSURAS.mkv", Uncut),
            ("Filme.2019.Unrated.mkv", Uncut),
        ] {
            assert_eq!(
                analyze_file(message(name)).parsed.edition,
                edition,
                "{name}"
            );
        }
    }

    #[test]
    fn edition_tags_must_be_outside_the_title() {
        use super::super::Edition::*;
        for (name, edition) in [
            ("[Grupo] Anime S2 - 05 [Uncensored][1080p].mkv", Uncut),
            ("[Grupo] Anime S2 - 05 [Sem Censura][1080p].mkv", Uncut),
            ("Anime S2 - 05 Uncensored 1080p.mkv", Uncut),
            ("Orbit (Extended) 1080p.mkv", Extended),
            ("Orbit (Sem Censura) 1080p.mkv", Uncut),
            ("Orbit [Versão Estendida] 1080p.mkv", Extended),
            ("Orbit (Extended Edition) (2019) 1080p.mkv", Extended),
            ("Orbit (Extended Cut) 1080p.mkv", Extended),
            ("Orbit (Versão Remasterizada) 1080p.mkv", Remaster),
            ("Orbit (Versão Sem Cortes) 1080p.mkv", Uncut),
            ("Orbit (Versão do Diretor) 1080p.mkv", DirectorsCut),
            ("Orbit (Uncut 1080p).mkv", Uncut),
            ("Orbit (Edition) 1080p.mkv", Standard),
            ("Uncut Gems 2019 1080p", Standard),
            ("Movie (Uncut Gems) 1080p", Standard),
            ("Uncut.Gems.2019.mkv", Standard),
            ("Uncensored.2019.mkv", Standard),
            ("Extended.Story.S01E01.mkv", Standard),
            ("Orbit.Extended.mkv", Standard),
            ("Orbit.Sem.Censura.mp4", Standard),
            ("Orbit (Extended).mkv", Extended),
            ("Orbit [Sem censura].mp4", Uncut),
            ("Orbit.S01E01.Extended.mkv", Extended),
            ("Orbit.1x03.Unrated.mkv", Uncut),
            ("Orbit.1080p.Uncut.mkv", Uncut),
            ("Orbit.1920x1080.Uncut.mkv", Uncut),
            ("Orbit.WEB-DL.Remastered.mkv", Remaster),
            ("Orbit.BluRay.Director's.Cut.mkv", DirectorsCut),
            ("Uncut.Gems.2019.Extended.mkv", Extended),
        ] {
            assert_eq!(
                analyze_file(message(name)).parsed.edition,
                edition,
                "{name}"
            );
        }
    }

    #[test]
    fn episode_filename_gets_title_and_season_from_the_caption() {
        let mut file = message("E05.mp4");
        file.caption = "🎬 Série: Órbita Azul, Temporada 2".into();
        let r = analyze_file(file.clone()).parsed;
        assert_eq!((r.season, r.episode), (Some(2), Some(5)));
        assert_eq!(r.title, "Órbita Azul");

        file.name = "S01E05.mp4".into();
        let r = analyze_file(file).parsed;
        assert_eq!(
            r.identification_source,
            Some(IdentificationSource::Conflict)
        );
    }

    #[test]
    fn single_unlabeled_season_heading_needs_an_identity() {
        use crate::catalog_sources::LocalFacts;
        use crate::telegram::{ComparisonInput, comparison_reason};

        let mut file = message("E05.mp4");
        file.caption = "🎬 Órbita Azul, Temporada 2".into();
        let r = analyze_file(file.clone()).parsed;
        assert_eq!((r.season, r.episode), (Some(2), Some(5)));
        assert!(r.title.is_empty());
        assert_eq!(r.title_candidates, ["Órbita Azul"]);
        let input = ComparisonInput::new(r, COMPLETE.into());
        let review = input
            .decide(&[LocalFacts::new(vec![], 0, 0).unwrap()])
            .unwrap();
        assert_eq!(
            (review.situation, review.reason),
            ("AMBIGUOUS", comparison_reason::CONFLICT)
        );
        assert!(review.title_id.is_none());

        file.name = "Órbita.Azul.S02E05.mp4".into();
        let r = analyze_file(file).parsed;
        assert!(r.title_candidates.is_empty());
        assert_eq!(
            title_lookup_form(&r.title),
            title_lookup_form("Órbita Azul")
        );
        assert_ne!(
            r.identification_source,
            Some(IdentificationSource::Conflict)
        );
    }

    #[test]
    fn unlabeled_headings_need_one_catalog_identity() {
        use crate::catalog_sources::{
            LocalEpisode, LocalFacts, LocalTitle, LocalTitleKind, Possession,
        };
        use crate::telegram::{ComparisonInput, comparison_reason};
        use scryer_domain::MediaFacet;

        let facts = |id: Option<&str>| {
            let Some(id) = id else {
                return LocalFacts::new(vec![], 0, 0).unwrap();
            };
            let title = LocalTitle {
                title_id: id.into(),
                facet: MediaFacet::Series,
                kind: LocalTitleKind::Series,
                under_form: true,
                imdb: Default::default(),
                year: None,
                possession: Default::default(),
                episodes: vec![LocalEpisode {
                    episode_id: "fifth".into(),
                    season_number: 1,
                    episode_number: 5,
                    release_numbers: None,
                    possession: Possession::NoLinkedFile,
                }],
            };
            LocalFacts::new(vec![title], 1, 0).unwrap()
        };
        for (first, ids, expected) in [
            ("Melhor série do ano", [None, None], None),
            (
                "Melhor série do ano",
                [None, Some("orbit")],
                Some("Órbita Azul"),
            ),
            (
                "Blue Circuit",
                [Some("orbit"), Some("orbit")],
                Some("Blue Circuit"),
            ),
            ("Bruma Rubra", [Some("mist"), Some("orbit")], None),
        ] {
            let mut file = message("video.mp4");
            file.caption = format!("{first}\nÓrbita Azul\nT01E05\nOutra frase\nSinopse: Bruma");
            let mut parsed = analyze_file(file).parsed;
            assert!(parsed.title.is_empty());
            assert_eq!(parsed.title_candidates, [first, "Órbita Azul"]);
            let input = ComparisonInput::new(parsed.clone(), COMPLETE.into());
            let offers = input.offers();
            assert_eq!(offers.len(), 2);
            for (offer, title) in offers.iter().zip(&parsed.title_candidates) {
                assert_eq!(offer.title_normalized, title_lookup_form(title));
                assert_eq!(
                    (offer.season_number, offer.episode_number),
                    (Some(1), Some(5))
                );
            }
            let result = input.decide(&ids.map(facts)).unwrap();
            parsed.apply_heading_match(result.reason, result.lookup_form.as_deref());
            if let Some(title) = expected {
                assert_eq!(parsed.title, title);
                assert_eq!(result.title_id.as_deref(), Some("orbit"));
                assert_eq!(result.episode_ids, ["fifth"]);
            } else {
                assert!(result.title_id.is_none());
                assert_eq!(
                    parsed.identification_source,
                    Some(IdentificationSource::Conflict)
                );
                assert_eq!(
                    (result.situation, result.reason),
                    ("AMBIGUOUS", comparison_reason::CONFLICT)
                );
            }
        }
    }

    #[test]
    fn filename_or_explicit_label_disambiguates_the_heading() {
        let mut file = message("Orbita.Azul.S01E05.mp4");
        file.caption = "Melhor série do ano\nOrbita Azul\nT01E05".into();
        let parsed = analyze_file(file.clone()).parsed;
        assert_ne!(
            parsed.identification_source,
            Some(IdentificationSource::Conflict)
        );
        let input = crate::telegram::ComparisonInput::new(parsed, COMPLETE.into());
        assert_eq!(input.offers().len(), 1);
        assert_eq!(input.form, title_lookup_form("Orbita Azul"));

        file.name = "video.mp4".into();
        file.caption.push_str("\nNome: Bruma Rubra");
        let parsed = analyze_file(file).parsed;
        assert_eq!(parsed.title, "Bruma Rubra");
        assert_eq!(
            crate::telegram::ComparisonInput::new(parsed, COMPLETE.into())
                .offers()
                .len(),
            1
        );
    }

    #[test]
    fn conflicting_titles_do_not_reach_catalog_matching() {
        let mut file = message("Bruma.Rubra.2024.mp4");
        file.caption = "Filme: Órbita Azul (2024)".into();
        let input = super::super::ComparisonInput::new(analyze_file(file).parsed, COMPLETE.into());
        assert!(input.offers().is_empty());
        assert_eq!(input.decide(&[]).unwrap().situation, "AMBIGUOUS");
    }

    #[test]
    fn structured_fields_survive_noise_and_long_captions() {
        for name in ["", "video.mp4", "312.mp4", "aX1nV4Jt98.mkv"] {
            let mut file = message(name);
            file.caption = format!(
                "📖 Sinopse: {}\nElenco: Inês Lua\nhttps://example.invalid\n@Bruma\n#PlanetaAzul\n🎬 Nome: Órbita Azul\nTítulo original: Blue Circuit\nAno: 2023\n1ª Temporada\nEpisódio 05\nÁudio: Dual\nIdioma: Português\nQualidade: 1080p",
                "a".repeat(1400)
            );
            let r = analyze_file(file).parsed;
            assert_eq!(r.title, "Órbita Azul", "{name}");
            assert_eq!(
                (r.year, r.season, r.episode),
                (Some(2023), Some(1), Some(5))
            );
            assert_eq!(r.audio.as_deref(), Some("DUAL"));
            assert_eq!(r.language.as_deref(), Some("por-BR"));
            assert_eq!(r.resolution.as_deref(), Some("1080p"));
            assert_eq!(r.identification_source, Some(IdentificationSource::Caption));
            assert!(r.accepted);
        }
        let mut file = message("video.mp4");
        file.caption = "#OrbitaAzul\n@Bruma\nSinopse: Órbita Azul\nOutra frase\nElenco: Ana".into();
        assert!(analyze_file(file).parsed.title.is_empty());
    }

    #[test]
    fn original_title_is_an_alias_and_quality_can_come_from_the_name() {
        let mut file = message("Blue.Circuit.2023.720p.mkv");
        file.caption =
            "Filme: Órbita Azul\nTítulo original: Blue Circuit\nDublado\nQualidade: 1080p".into();
        let r = analyze_file(file).parsed;
        assert_eq!(r.identification_source, Some(IdentificationSource::Both));
        assert_eq!(r.audio.as_deref(), Some("DUBBED"));
        assert_eq!(r.resolution.as_deref(), Some("720p"));
    }

    #[test]
    fn album_conflicts_block_even_members_with_their_own_title() {
        use super::super::{ComparisonInput, comparison_reason};
        for (left, right) in [
            ("Série: Órbita Azul T01E05", "Filme: Bruma Rubra"),
            ("Órbita Azul T01E05", "Órbita Azul T02E06"),
            ("Órbita Azul 2023", "Órbita Azul 2024"),
            ("Órbita Azul 720p", "Órbita Azul 1080p"),
            ("Órbita Azul Dual", "Órbita Azul Dublado"),
            ("Órbita Azul Português", "Órbita Azul Inglês"),
        ] {
            let mut files = vec![message("E05.mp4"), message("video.mp4"), message("E07.mp4")];
            for (i, file) in files.iter_mut().enumerate() {
                file.grouped_id = Some(51);
                file.id = 9 + i as i32;
                file.caption = [left, right, ""][i].into();
            }
            for order in [files.clone(), files.into_iter().rev().collect()] {
                for row in analyze_files(order) {
                    let input = ComparisonInput::new(row.parsed, COMPLETE.into());
                    assert!(input.offers().is_empty(), "{left} / {right}");
                    let result = input.decide(&[]).unwrap();
                    assert_eq!(result.situation, "AMBIGUOUS");
                    assert_eq!(result.reason, comparison_reason::CONFLICT);
                }
            }
        }
    }

    #[test]
    fn album_merges_complementary_facts_independently_of_message_order() {
        let mut files = vec![message("E07.mp4"), message("E05.mp4"), message("E06.mp4")];
        for (i, file) in files.iter_mut().enumerate() {
            file.grouped_id = Some(52);
            file.id = 9 + i as i32;
        }
        files[1].caption = "Série: Órbita Azul T02E05\nDual".into();
        files[2].caption = "Série: ÓRBITA AZUL T02E06\n720p".into();
        let first = analyze_files(files.clone());
        files.reverse();
        let second = analyze_files(files);
        for (a, b) in first.iter().zip(second.iter().rev()) {
            assert_eq!(a.media.id, b.media.id);
            assert_eq!(
                serde_json::to_string(&a.parsed).unwrap(),
                serde_json::to_string(&b.parsed).unwrap()
            );
        }
        let inherited = &first[0].parsed;
        assert_eq!(inherited.audio.as_deref(), Some("DUAL"));
        assert_eq!(inherited.resolution.as_deref(), Some("720p"));
        assert_eq!((inherited.season, inherited.episode), (Some(2), Some(7)));
    }

    #[test]
    fn albums_share_a_season_but_never_an_episode() {
        let mut files = vec![
            message("E06.mp4"),
            message("video.mp4"),
            message("E05.mp4"),
            message("E07.mp4"),
        ];
        for (i, file) in files.iter_mut().enumerate() {
            file.id = i as i32 + 1;
            file.grouped_id = Some(if i == 3 { 2 } else { 1 });
        }
        files[2].caption = "Série: Órbita Azul\nT01E05\nLegendado".into();
        let rows = analyze_files(files);
        assert_eq!(
            rows[0].parsed.identification_source,
            Some(IdentificationSource::Album)
        );
        assert_eq!(rows[0].parsed.title, "Órbita Azul");
        assert_eq!(rows[0].parsed.audio.as_deref(), Some("SUBTITLED"));
        assert_eq!(
            (rows[0].parsed.season, rows[0].parsed.episode),
            (Some(1), Some(6))
        );
        assert_eq!(rows[1].parsed.episode, None);
        assert!(rows[1].parsed.episodic);
        assert_eq!(rows[2].parsed.episode, Some(5));
        assert!(rows[3].parsed.title.is_empty());
    }

    #[test]
    fn adjacent_poster_is_review_only() {
        let mut file = message("video.mp4");
        file.photo_caption = Some("🎬 Filme: Bruma Rubra".into());
        let parsed = analyze_file(file).parsed;
        assert_eq!(parsed.title, "Bruma Rubra");
        let input = super::super::ComparisonInput::new(parsed, COMPLETE.into());
        assert!(input.offers().is_empty());
        assert_eq!(
            input.decide(&[]).unwrap().reason,
            super::super::comparison_reason::POSTER
        );
    }

    #[test]
    fn uses_caption_only_when_the_filename_has_no_identity() {
        let mut file = message("video.mp4");
        file.caption = "Orbita.S02E04.1080p.WEB-DL".into();
        let release = analyze_file(file.clone()).parsed;
        assert_eq!((release.season, release.episode), (Some(2), Some(4)));
        assert!(release.resolution.is_some());
        file.name = "Nebula.2024.720p.mkv".into();
        assert_eq!(analyze_file(file).parsed.year, Some(2024));
    }
}
