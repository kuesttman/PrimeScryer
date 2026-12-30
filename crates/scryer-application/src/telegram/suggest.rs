//! Pure, bounded suggestion policy. Neither phase fetches or retains channel data.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;
use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

use super::reason;
use ContentKind::{Anime, Cartoons, Mixed, Movies, Novelas, Series};

const NAME_CHARS: usize = 256;
const USERNAME_CHARS: usize = 64;
const DESCRIPTION_CHARS: usize = 1024;
const FILE_BYTES: usize = 512;
pub const SAMPLE_LIMIT: usize = 30;

// One vote per family across all three fields, regardless of spelling or repetition.
const CONTENT_WORDS: &[(ContentKind, &[&str])] = &[
    (
        Movies,
        &[
            "filme",
            "filmes",
            "cinema",
            "cine",
            "movie",
            "movies",
            "film",
            "films",
            "pelicula",
            "peliculas",
            "peli",
            "pelis",
        ],
    ),
    (
        Series,
        &[
            "serie",
            "series",
            "temporada",
            "temporadas",
            "season",
            "seasons",
            "episodio",
            "episodios",
            "episode",
            "episodes",
            "dorama",
            "doramas",
            "kdrama",
            "kdramas",
        ],
    ),
    (Anime, &["anime", "animes"]),
    (Novelas, &["novela", "novelas", "telenovela", "telenovelas"]),
    (
        Cartoons,
        &[
            "desenho", "desenhos", "cartoon", "cartoons", "dibujo", "dibujos",
        ],
    ),
];
const FORMATS: &[&str] = &[
    "480p", "720p", "1080p", "2160p", "4k", "hd", "uhd", "webdl", "webrip", "bluray",
];
const LANGUAGES: &[&str] = &[
    "dublado",
    "dublada",
    "dublados",
    "dubladas",
    "legendado",
    "legendada",
    "legendados",
    "legendadas",
    "dubbed",
    "subbed",
    "subtitled",
    "subtitles",
    "doblado",
    "doblada",
    "doblados",
    "dobladas",
    "subtitulado",
    "subtitulada",
    "subtitulados",
    "subtituladas",
];
const CONTRARY: &[&str] = &[
    "promocao",
    "promocoes",
    "promocion",
    "promociones",
    "promotion",
    "promotions",
    "deals",
    "familia",
    "familias",
    "family",
    "families",
    "trabalho",
    "trabalhos",
    "trabajo",
    "trabajos",
    "work",
    "jobs",
    "condominio",
    "condominios",
    "condo",
    "condos",
    "aposta",
    "apostas",
    "apuesta",
    "apuestas",
    "bet",
    "bets",
    "betting",
    "concurso",
    "concursos",
    "contest",
    "contests",
];

const MAYBE: i32 = 3;
const SUGGESTED: i32 = 7;
const CONTENT_POINTS: i32 = 4;
const FORMAT_POINTS: i32 = 2;
const LANGUAGE_POINTS: i32 = 2;
const CONTRARY_POINTS: i32 = -5;
const GROUP_POINTS: i32 = -1;
const EMPTY_POINTS: i32 = -3;
// Minimum count, points. Documents alone cannot qualify a channel.
const VIDEOS: &[(u32, i32)] = &[(10, 3), (1, 1)];
const DOCUMENTS: &[(u32, i32)] = &[(10, 1), (1, 0)];
// Minimum hits, minimum percentage of all sampled files, points. Even the
// combined penalties for a group, contrary text and stale zero counts leave
// a strong sample at Suggested. No sample can subtract points.
const SAMPLE_POINTS: &[(u32, u32, i32)] = &[(3, 60, 16), (2, 33, 5), (1, 33, 3), (1, 0, 1)];

#[derive(Clone, Copy)]
pub struct ChannelText<'a> {
    pub name: &'a str,
    /// With or without @. Use an empty string for absent text fields.
    pub username: &'a str,
    pub description: &'a str,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ChannelKind {
    Channel,
    Group,
}

#[derive(Clone, Copy)]
pub struct MediaCounts {
    pub videos: u32,
    pub documents: u32,
}

#[derive(Clone, Copy)]
pub struct Channel<'a> {
    pub text: ChannelText<'a>,
    pub kind: ChannelKind,
    pub counts: Option<MediaCounts>,
    /// Recent file names, newest first. Empty when unavailable.
    pub sample: &'a [&'a str],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shortlist {
    Priority,
    CountFirst,
}

impl Shortlist {
    /// Count every channel and group, including opaque names. Sample either
    /// kind of media (Telegram videos can be documents). If counts are
    /// unavailable, only positive text warrants a speculative sample.
    pub fn should_sample(self, counts: Option<MediaCounts>) -> bool {
        match counts {
            Some(c) => c.videos > 0 || c.documents > 0,
            None => self == Self::Priority,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    None,
    Maybe,
    Suggested,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ContentKind {
    Movies,
    Series,
    Anime,
    Novelas,
    Cartoons,
    /// Several kinds, or no evidence for a particular kind.
    Mixed,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Reason {
    pub code: &'static str,
    pub count: u32,
    pub total: Option<u32>,
    pub points: i32,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Suggestion {
    pub level: Level,
    pub content: ContentKind,
    pub score: i32,
    pub reasons: Vec<Reason>,
}

fn fold(value: &str) -> String {
    value
        .nfkd()
        .filter(|c| !is_combining_mark(*c))
        .flat_map(char::to_lowercase)
        .collect()
}

// Drop the last word if the boundary would split it (e.g. "serie|dade").
fn field(value: &str, limit: usize) -> String {
    let Some((end, next)) = value.char_indices().nth(limit) else {
        return fold(value);
    };
    let prefix = &value[..end];
    let separator = |c: char| !c.is_alphanumeric() && !is_combining_mark(c);
    if separator(next) {
        fold(prefix)
    } else {
        fold(&prefix[..prefix.rfind(separator).unwrap_or(0)])
    }
}

struct TextSignals {
    kinds: Vec<ContentKind>,
    format: bool,
    language: bool,
    contrary: bool,
}

fn signals(text: ChannelText<'_>) -> TextSignals {
    let fields = [
        field(text.name, NAME_CHARS),
        field(text.username, USERNAME_CHARS),
        field(text.description, DESCRIPTION_CHARS),
    ];
    let mut words = HashSet::new();
    for field in &fields {
        let mut previous = "";
        for word in field
            .split(|c: char| !c.is_alphanumeric())
            .filter(|s| !s.is_empty())
        {
            match (previous, word) {
                ("web", "dl") => words.insert("webdl"),
                ("blu", "ray") => words.insert("bluray"),
                _ => words.insert(word),
            };
            previous = word;
        }
    }
    let has = |list: &[&str]| list.iter().any(|&word| words.contains(word));
    TextSignals {
        kinds: CONTENT_WORDS
            .iter()
            .filter_map(|&(kind, list)| has(list).then_some(kind))
            .collect(),
        format: has(FORMATS),
        language: has(LANGUAGES),
        contrary: has(CONTRARY),
    }
}

pub fn shortlist(text: ChannelText<'_>) -> Shortlist {
    let hints = signals(text);
    if !hints.kinds.is_empty() || hints.format || hints.language {
        Shortlist::Priority
    } else {
        Shortlist::CountFirst
    }
}

pub fn suggest(channel: Channel<'_>) -> Suggestion {
    let hints = signals(channel.text);
    let mut reasons = Vec::new();
    let mut add = |code, count, points| {
        reasons.push(Reason {
            code,
            count,
            points,
            total: None,
        });
    };
    if !hints.kinds.is_empty() {
        add(reason::CONTENT, hints.kinds.len() as u32, CONTENT_POINTS);
    }
    if hints.format {
        add(reason::FORMAT, 1, FORMAT_POINTS);
    }
    if hints.language {
        add(reason::LANGUAGE, 1, LANGUAGE_POINTS);
    }
    if hints.contrary {
        add(reason::CONTRARY, 1, CONTRARY_POINTS);
    }
    if channel.kind == ChannelKind::Group {
        add(reason::GROUP, 1, GROUP_POINTS);
    }
    if let Some(c) = channel.counts {
        if c.videos == 0 && c.documents == 0 {
            add(reason::EMPTY, 0, EMPTY_POINTS);
        }
        for (code, count, weights) in [
            (reason::VIDEOS, c.videos, VIDEOS),
            (reason::DOCUMENTS, c.documents, DOCUMENTS),
        ] {
            if let Some(&(_, points)) = weights.iter().find(|&&(min, _)| count >= min) {
                add(code, count, points);
            }
        }
    }

    let hint = match hints.kinds.as_slice() {
        [kind] => *kind,
        _ => Mixed,
    };
    let described = reasons.len();
    let content = sample_content(channel.sample, hint, &mut reasons);
    // Words alone are a promise. Only files seen in the channel suggest it.
    let has_files = channel
        .counts
        .is_some_and(|c| c.videos > 0 || c.documents > 0)
        || reasons[described..].iter().any(|r| r.points > 0);
    if reasons.is_empty() {
        reasons.push(Reason {
            code: reason::NO_EVIDENCE,
            count: 0,
            total: None,
            points: 0,
        });
    }
    let score = reasons.iter().map(|r| r.points).sum::<i32>();
    let level = if score >= SUGGESTED && has_files {
        Level::Suggested
    } else if score >= MAYBE {
        Level::Maybe
    } else {
        Level::None
    };
    Suggestion {
        level,
        content,
        score,
        reasons,
    }
}

fn sample_content(files: &[&str], hint: ContentKind, reasons: &mut Vec<Reason>) -> ContentKind {
    let sample = &files[..files.len().min(SAMPLE_LIMIT)];
    let total = sample.len() as u32;
    let mut votes = HashMap::<ContentKind, u32>::new();
    let mut hits = 0;
    for name in sample {
        if let Some(kind) = file_content(name, hint) {
            *votes.entry(kind).or_default() += 1;
            hits += 1;
        }
    }
    if total == 0 {
        return hint;
    }

    let points = SAMPLE_POINTS
        .iter()
        .find(|&&(min, percent, _)| hits >= min && hits * 100 >= total * percent)
        .map_or(0, |&(_, _, points)| points);
    let movies = votes.get(&Movies).copied().unwrap_or_default();
    let episodes = hits - movies;
    let mut add = |code, count, points| {
        reasons.push(Reason {
            code,
            count,
            total: Some(total),
            points,
        });
    };
    match (movies, episodes) {
        (0, 0) => {
            add(reason::NO_MATCHES, 0, 0);
            return hint;
        }
        (0, _) => add(reason::EPISODES, episodes, points),
        (_, 0) => add(reason::MOVIES, movies, points),
        _ => {
            add(reason::EPISODES, episodes, 0);
            add(reason::MOVIES, movies, 0);
            add(reason::MIXED_SAMPLE, hits, points);
        }
    }
    // A lone hit in a large sample shouldn't overwrite explicit text.
    if hits * 3 < total && hint != Mixed {
        return hint;
    }
    votes
        .into_iter()
        .find_map(|(kind, n)| (n * 2 > hits).then_some(kind))
        .unwrap_or(Mixed)
}

// Translate a local chapter label to the parser's episode notation. The
// synthetic season is never exposed. Only a parsed episode earns a vote.
static CHAPTER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:^|[^\p{L}\p{N}])cap(?:itulo)?[ ._-]+([0-9]{1,4})(?:$|[^\p{L}\p{N}])")
        .expect("constant chapter label")
});

fn file_content(name: &str, hint: ContentKind) -> Option<ContentKind> {
    if name.len() > FILE_BYTES {
        return None; // Truncating could turn a double extension into a video.
    }
    let name = fold(name);
    let path = Path::new(&name);
    if !scryer_domain::is_standalone_video_file(path) {
        return None;
    }
    let stem = path.file_stem()?.to_str()?;
    // A split suffix after the video extension already failed the registry
    // check. Also ignore parts before it: several pieces are not episodes.
    if let Some((_, suffix)) = stem.rsplit_once('.') {
        let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        if suffix.strip_prefix("part").is_some_and(digits) || (suffix.len() == 3 && digits(suffix))
        {
            return None;
        }
    }

    let release = CHAPTER.replace(stem, " S01E$1 ");
    let chapter = release != stem;
    // This is the application's neutral-context analyze_release_for_target.
    let parsed = crate::parse_release_metadata(&release);
    if let Some(episode) = &parsed.episode {
        if episode.first_episode().is_none()
            && episode.absolute_episode.is_none()
            && episode.air_date.is_none()
        {
            return None;
        }
        if chapter {
            return Some(Novelas);
        }
        if parsed.parse_family == scryer_release_parser::ParseFamily::AnimeAbsolute {
            // A bare camera counter (VID_871) is insufficient evidence.
            if hint != Anime && !stem.contains(" - ") && !stem.contains('[') {
                return None;
            }
            return Some(Anime);
        }
        return Some(match hint {
            Anime | Cartoons | Novelas => hint,
            _ => Series,
        });
    }
    // A generic video name alone is routinely projected as a movie.
    (parsed.parse_family == scryer_release_parser::ParseFamily::Movie
        && (parsed.year.is_some() || (parsed.quality.is_some() && parsed.source.is_some())))
    .then_some(Movies)
}
