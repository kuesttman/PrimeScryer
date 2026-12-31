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
    "apostar",
    "apuesta",
    "apuestas",
    "bet",
    "bets",
    "betting",
    "gambling",
    "cassino",
    "casino",
    "investimento",
    "investimentos",
    "investir",
    "invest",
    "investment",
    "investments",
    "investing",
    "trader",
    "traders",
    "trading",
    "forex",
    "cripto",
    "criptomoeda",
    "criptomoedas",
    "crypto",
    "cryptocurrency",
    "cryptocurrencies",
    "bitcoin",
    "concurso",
    "concursos",
    "contest",
    "contests",
];
const COURSE_WORDS: &[&str] = &[
    "curso",
    "cursos",
    "course",
    "courses",
    "aula",
    "aulas",
    "class",
    "classes",
    "treinamento",
    "treinamentos",
    "training",
    "lesson",
    "lessons",
    "modulo",
    "modulos",
    "module",
    "modules",
    "mentoria",
    "mentorias",
    "mentoring",
    "mentorship",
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
// A small sample must be unanimous to overcome contrary text. Even then
// reserve the full weight for at least five hits.
const STRONG_POINTS: i32 = 13;

fn sample_points(hits: u32, total: u32) -> i32 {
    match hits {
        5.. if hits * 100 >= total * 60 => 16,
        3.. if hits == total => STRONG_POINTS,
        2.. if hits * 100 >= total * 33 => 5,
        1 if hits * 100 >= total * 33 => 3,
        0 => 0,
        _ => 1,
    }
}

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

pub struct Sample {
    pub name: String,
    pub caption: String,
    pub video: bool,
}

#[derive(Clone, Copy)]
pub struct Channel<'a> {
    pub text: ChannelText<'a>,
    pub kind: ChannelKind,
    pub counts: Option<MediaCounts>,
    /// Recent media messages, newest first. Empty when unavailable.
    pub sample: &'a [Sample],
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
        contrary: has(CONTRARY) || has(COURSE_WORDS),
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
        // Actual files supersede stale zero counters.
        if c.videos == 0 && c.documents == 0 && channel.sample.is_empty() {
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
    let (content, strong) = sample_content(channel.sample, hint, &mut reasons);
    let contrary = reasons.iter().any(|r| r.code == reason::CONTRARY);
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
    let level = if score >= SUGGESTED && has_files && (!contrary || strong) {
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

fn sample_content(
    files: &[Sample],
    hint: ContentKind,
    reasons: &mut Vec<Reason>,
) -> (ContentKind, bool) {
    let sample = &files[..files.len().min(SAMPLE_LIMIT)];
    let total = sample.len() as u32;
    let mut votes = HashMap::<ContentKind, u32>::new();
    let mut hits = 0;
    let mut strong_hits = 0;
    let mut contrary = 0;
    for file in sample {
        if !file.caption.is_empty()
            && (blocked(&field(&file.caption, 4096)) || blocked(&field(&file.name, FILE_BYTES)))
        {
            contrary += 1;
            continue;
        }
        if let Some((kind, strong)) = message_content(file, hint) {
            *votes.entry(kind).or_default() += 1;
            hits += 1;
            strong_hits += u32::from(strong);
        }
    }
    if total == 0 {
        return (hint, false);
    }

    if contrary > 0 && !reasons.iter().any(|r| r.code == reason::CONTRARY) {
        reasons.push(Reason {
            code: reason::CONTRARY,
            count: contrary,
            total: Some(total),
            points: CONTRARY_POINTS,
        });
    }
    let points = sample_points(hits, total);
    let strong = sample_points(strong_hits, total) >= STRONG_POINTS;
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
            return (hint, false);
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
        return (hint, false);
    }
    let kind = votes
        .into_iter()
        .find_map(|(kind, n)| (n * 2 > hits).then_some(kind))
        .unwrap_or(Mixed);
    (kind, strong)
}

// A neutral release parse can infer an episode from a date or counter.
// Require a written marker here. A standalone EP label also occurs in
// lessons and podcasts, so it cannot by itself override contrary text.
static EPISODE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?x)
        (?:^|[^\p{L}\p{N}])
        (?:
            (?<season>
                [st][0-9]{1,3}[\s._-]*ep?[\s._-]*[0-9]{1,4}(?:e[0-9]{1,4})*
              | [0-9]{1,2}x[0-9]{2,3}
            )
          | (?<chapter>cap(?:itulo)?[\s._-]*[0-9]{1,4})
          | ep(?:isode|isodio)?[\s._-]*[0-9]{1,4}
          | e[0-9]{2,4}
        )
        (?:v[0-9]+)?(?:$|[^\p{L}\p{N}])",
    )
    .expect("constant episode labels")
});

fn blocked(folded: &str) -> bool {
    folded
        .split(|c: char| !c.is_alphanumeric())
        .any(|w| COURSE_WORDS.contains(&w) || CONTRARY.contains(&w))
}

fn message_content(file: &Sample, hint: ContentKind) -> Option<(ContentKind, bool)> {
    if file.caption.trim().is_empty() {
        return file_content(&file.name, hint);
    }
    let from_name = file_content(&file.name, hint);
    if file.name.len() > FILE_BYTES
        || super::file_part(&file.name).is_some()
        || !(scryer_domain::is_standalone_video_file(Path::new(&file.name))
            || (file.video && !file.name.contains('.')))
    {
        return from_name;
    }
    let c = super::caption::Caption::parse(&file.caption);
    let titled = !c.title.is_empty();
    let evidence = if c.series {
        let kind = match hint {
            Anime | Cartoons | Novelas => hint,
            _ => Series,
        };
        (titled || c.episode.is_some()).then_some((kind, c.episode.is_some() && c.season.is_some()))
    } else {
        (titled
            && (c.labeled
                || c.year.is_some()
                || (c.quality.is_some() && (hint == Movies || c.audio.is_some()))))
        .then_some((Movies, c.quality.is_some() && c.year.is_some()))
    };
    match (from_name, evidence) {
        (Some((_, false)), Some(stronger @ (_, true))) => Some(stronger),
        (name, caption) => name.or(caption),
    }
}

// The second value indicates evidence strong enough to counter unrelated text.
fn file_content(name: &str, hint: ContentKind) -> Option<(ContentKind, bool)> {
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

    // Course files can mimic chapter labels and fansub counters.
    let course = stem
        .split(|c: char| !c.is_alphanumeric())
        .any(|word| COURSE_WORDS.contains(&word));
    if let Some(label) = EPISODE.captures(stem) {
        let season = label.name("season").is_some();
        if course && !season {
            return None;
        }
        if label.name("chapter").is_some() {
            return Some((Novelas, true));
        }
        let kind = match hint {
            Anime | Cartoons | Novelas => hint,
            _ => Series,
        };
        return Some((kind, season));
    }
    if !stem.chars().any(char::is_alphabetic) {
        return None;
    }
    let parsed = crate::parse_release_metadata(stem);
    if let Some(episode) = &parsed.episode {
        // Preserve fansub releases like "[Group] Title - 07 [1080p]".
        // Neither a dash nor a bracket alone distinguishes a lesson from anime.
        return (parsed.parse_family == scryer_release_parser::ParseFamily::AnimeAbsolute
            && episode.absolute_episode.is_some()
            && stem.contains(" - ")
            && !course
            && (stem.starts_with('[') || hint == Anime)
            && parsed.quality.is_some())
        .then_some((Anime, true));
    }
    // Resolution alone supports an explicit movie hint, but is also common
    // on recordings. Require independent release details for a strong vote.
    let quality = parsed.quality.is_some();
    let sourced = quality && parsed.source.is_some();
    (parsed.parse_family == scryer_release_parser::ParseFamily::Movie
        && (parsed.year.is_some() || sourced || (hint == Movies && quality)))
        .then_some((Movies, sourced || (quality && parsed.year.is_some())))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assess(name: &str, sample: &[&str]) -> Suggestion {
        suggest(Channel {
            text: ChannelText {
                name,
                username: "",
                description: "",
            },
            kind: ChannelKind::Channel,
            counts: Some(MediaCounts {
                videos: 40,
                documents: 12,
            }),
            sample: &super::super::tests::samples(sample),
        })
    }

    #[test]
    fn counters_classes_and_recording_dates_are_not_releases() {
        let false_hits: Vec<_> = [
            "Aula - 01.mp4",
            "Módulo 03 - 12.mp4",
            "[Oficina] Lesson - 05.mp4",
            "[Oficina] Aula - 01 [1080p].mp4",
            "[Oficina] Class - 02 [1080p].mp4",
            "Módulo 2 - Capítulo 05.mp4",
            "Aula - EP03.mp4",
            "Apostas 1x2 - rodada 12.mp4",
            "ScreenRecord_2025-10-08-18-30-55.mp4",
            "Aula - 07 [1080p].mp4",
            "01.mp4",
            "Vídeo - 12.mkv",
            "[03] Revisão.mkv",
            "Aula 01.mp4",
            "Módulo 02.mp4",
            "007.mp4",
            "2025.mp4",
            "VID_20250123_123456.mp4",
            "VID-20250123-WA0001.mp4",
            "Screen Recording 2025-01-23 at 12.34.56.mov",
            "Gravação de tela 2025.01.23 12-34-56.mp4",
            "IMG_0123.MOV",
        ]
        .into_iter()
        .filter_map(|file| file_content(file, Mixed).map(|k| (file, k)))
        .collect();
        assert!(false_hits.is_empty(), "{false_hits:?}");
        assert!(file_content("Vídeo - 12.mkv", Anime).is_none());
    }

    #[test]
    fn explicit_episode_labels_in_doramas_count_without_a_season() {
        let files = [
            "Bruma Rubra EP01.mp4",
            "Bruma Rubra Ep. 02.mp4",
            "Bruma Rubra Episódio 03.mp4",
            "Bruma Rubra Episode 04.mp4",
            "Bruma Rubra 1x05.mkv",
        ];
        let result = assess("Doramas da Bruma", &files);
        assert_eq!((result.level, result.content), (Level::Suggested, Series));
        assert!(
            result
                .reasons
                .iter()
                .any(|r| r.code == reason::EPISODES && r.count == 5),
            "{result:?}"
        );
    }

    const SMALL_SAMPLE: &[&str] = &[
        "Bruma.S01E01.mkv",
        "Bruma.S01E02.mkv",
        "Bruma.S01E03.mkv",
        "notas.pdf",
    ];

    #[test]
    fn few_hits_never_get_full_points() {
        for len in [3, 4] {
            let result = assess("Séries", &SMALL_SAMPLE[..len]);
            assert_eq!(result.level, Level::Suggested);
            assert!(
                result
                    .reasons
                    .iter()
                    .any(|r| r.code == reason::EPISODES && r.count == 3 && r.points < 16)
            );
        }
    }

    #[test]
    fn contrary_text_requires_strong_library_evidence_even_with_positive_signals() {
        for term in [
            "apostas",
            "curso",
            "aulas",
            "módulos",
            "mentoria",
            "treinamento",
            "investimentos",
            "criptomoedas",
            "cripto",
            "trading",
            "courses",
            "classes",
            "training",
            "lessons",
            "mentoring",
            "betting",
            "gambling",
            "investing",
            "investments",
            "crypto",
            "cryptocurrency",
        ] {
            let result = assess(&format!("Séries HD legendadas • {term}"), SMALL_SAMPLE);
            assert!(
                result.reasons.iter().any(|r| r.code == reason::CONTRARY),
                "{term}"
            );
            assert_ne!(result.level, Level::Suggested, "{term}");
        }
        let lessons: Vec<_> = (1..=30).map(|i| format!("Oficina EP{i:02}.mp4")).collect();
        let result = assess(
            "Curso de investimentos",
            &lessons.iter().map(String::as_str).collect::<Vec<_>>(),
        );
        assert_ne!(result.level, Level::Suggested);
    }

    #[test]
    fn dense_recording_samples_do_not_suggest_a_channel() {
        let mut files = ["notas.pdf"; SAMPLE_LIMIT];
        for (hits, total) in [(30, 30), (26, 29), (22, 30), (3, 4)] {
            files[..hits].fill("VID_20250123_123456.mp4");
            files[hits..].fill("notas.pdf");
            let result = assess("Oficina da Bruma", &files[..total]);
            assert_ne!(result.level, Level::Suggested);
            assert!(result.reasons.iter().any(|r| r.code == reason::NO_MATCHES));
        }
    }

    #[test]
    fn whole_words_and_strong_releases_preserve_movie_suggestions() {
        for file in [
            "O.Discurso.Azul.2021.mkv",
            "Neblina.1080p.mkv",
            "O.Retorno.WEB-DL.720p.mp4",
        ] {
            let result = assess("Filmes do Discurso Alfabeto", &[file]);
            assert_eq!(result.level, Level::Suggested);
            assert!(!result.reasons.iter().any(|r| r.code == reason::CONTRARY));
            assert!(
                result.reasons.iter().any(|r| r.code == reason::MOVIES),
                "{file}"
            );
        }
        let files: Vec<_> = (1..=18)
            .map(|i| format!("Bruma.S01E{i:02}.1080p.mkv"))
            .collect();
        let result = assess(
            "Séries de investimentos",
            &files.iter().map(String::as_str).collect::<Vec<_>>(),
        );
        assert_eq!(result.level, Level::Suggested);
        assert!(result.reasons.iter().any(|r| r.code == reason::CONTRARY));
        assert!(
            result
                .reasons
                .iter()
                .any(|r| r.code == reason::EPISODES && r.points == 16)
        );
    }
}
