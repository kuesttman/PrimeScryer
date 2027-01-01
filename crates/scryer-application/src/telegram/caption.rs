//! Extract release fields only from the heading and metadata, never the synopsis.
use regex::Regex;
use scryer_domain::title_spelling::title_lookup_form;
use std::collections::HashSet;
use std::sync::LazyLock;

static TITLE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"(?i)^(?<label>t[ií]tulo(?: original)?|nome(?: original)?|filme|s[eé]rie|original)\s*[:\-–]\s*"
).unwrap()
});
static IGNORE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"(?i)^(?:sinopse|elenco|descri[cç][aã]o|resumo|dire[cç][aã]o|atores|g[eê]nero|dura[cç][aã]o|classifica[cç][aã]o|nota|imdb|canal|link|acesse|siga|entre|download|assista|trailer|cr[eé]ditos)\b"
).unwrap()
});
static SOCIAL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)https?://|www\.|t\.me/|[@#]").unwrap());
static FIELD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?ix)(?:^|[^\pL\pN])(?:
        [st](?P<season>[0-9]{1,3})[\s._-]*ep?[\s._-]*(?P<number>[0-9]{1,4})
        | temporada\s*:?\s*(?P<after>[0-9]{1,3})
        | (?P<before>[0-9]{1,3})[ªºa.]?\s*temporada
        | e(?:p(?:is[oó]dio|isode)?)?[\s.:_-]*(?P<episode>[0-9]{1,4})
        | (?:ano\s*:?\s*)?(?P<year>(?:19|20)[0-9]{2})
        | (?P<quality>(?:480|576|720|1080|1440|2160|4320)p|4k)
        | (?P<sound>dual|dublad[oa]|legendad[oa])
        | (?P<language>portugu[eê]s|pt[-_\s]?br|ingl[eê]s|espanhol|japon[eê]s)
        | (?P<tag>[aá]udio|idioma|qualidade|resolu[cç][aã]o|legendas?)
        | web[\s._-]?dl|blu[\s._-]?ray
    )(?:\b|$)",
    )
    .unwrap()
});

#[derive(Default, Clone)]
pub(super) struct Caption {
    pub title: String,
    pub alternatives: Vec<String>,
    pub original: String,
    pub season: Option<u32>,
    pub episode: Option<u32>,
    pub year: Option<i32>,
    pub quality: Option<String>,
    pub audio: Option<String>,
    pub language: Option<String>,
    pub series: bool,
    pub labeled: bool,
}

impl Caption {
    pub fn parse(text: &str) -> Self {
        let mut out = Self::default();
        let mut prose = false;
        let mut heading = true;
        let mut seen = HashSet::new();
        let text = text.chars().take(4096).collect::<String>();
        for raw in text.lines() {
            let line =
                raw.trim_start_matches(|c: char| !c.is_alphanumeric() && !matches!(c, '@' | '#'));
            let line = SOCIAL.split(line).next().unwrap_or_default().trim();
            if line.is_empty() {
                continue;
            }
            if IGNORE.is_match(line) {
                prose = true;
                heading = false;
                continue;
            }
            let label = TITLE.captures(line);
            let line = if let Some(label) = &label {
                prose = false;
                &line[label[0].len()..]
            } else {
                line
            };
            if prose && !FIELD.find(line).is_some_and(|m| m.start() == 0) {
                continue;
            }
            let mut end = line.len();
            for fields in FIELD.captures_iter(line) {
                let m = fields.get(0).unwrap();
                end = end.min(m.start());
                let get = |k| fields.name(k).map(|v| v.as_str());
                if let Some(n) = get("season").or(get("before")).or(get("after")) {
                    out.season = n.parse().ok();
                }
                if let Some(n) = get("number").or(get("episode")) {
                    out.episode = n.parse().ok();
                }
                if let Some(year) = get("year") {
                    out.year = year.parse().ok();
                }
                if let Some(q) = get("quality") {
                    out.quality = Some(if q.eq_ignore_ascii_case("4k") {
                        "2160p".into()
                    } else {
                        q.to_ascii_lowercase()
                    });
                }
                if let Some(sound) = get("sound") {
                    out.audio = audio(sound);
                }
                if let Some(lang) = get("language") {
                    out.language = Some(
                        match lang.to_lowercase().chars().next() {
                            Some('i') => "eng",
                            Some('e') => "spa",
                            Some('j') => "jpn",
                            _ => "por-BR",
                        }
                        .into(),
                    );
                }
            }
            let unlabeled = heading && label.is_none();
            heading &= end == line.len() && label.is_none();
            let title = line[..end]
                .trim_start_matches(|c: char| !c.is_alphanumeric())
                .trim_end_matches(|c: char| !c.is_alphanumeric())
                .trim();
            if title.is_empty() || title.len() > 256 || !title.chars().any(char::is_alphabetic) {
                continue;
            }
            let label = label.map(|l| l["label"].to_lowercase());
            if label.as_deref().is_some_and(|s| s.ends_with("original")) {
                out.original = title.to_owned();
            } else if label.is_some() {
                out.series = matches!(label.as_deref(), Some("série" | "serie"));
                out.labeled = true;
                out.alternatives.clear();
                out.title = title.replace(['.', '_'], " ");
            } else if unlabeled && !title.contains(':') {
                let title = title.replace(['.', '_'], " ");
                if seen.insert(title_lookup_form(&title)) {
                    if out.title.is_empty() {
                        out.title = title;
                    } else {
                        out.alternatives.push(title);
                    }
                }
            }
        }
        if out.title.is_empty() {
            out.title.clone_from(&out.original);
            out.labeled = !out.original.is_empty();
        }
        out.series |= out.episode.is_some() || out.season.is_some();
        out
    }
}

pub(super) fn audio(text: &str) -> Option<String> {
    text.split(|c: char| !c.is_alphanumeric()).find_map(|word| {
        match word.to_ascii_lowercase().as_str() {
            "dual" => Some("DUAL".into()),
            "dublado" | "dublada" => Some("DUBBED".into()),
            "legendado" | "legendada" => Some("SUBTITLED".into()),
            _ => None,
        }
    })
}
