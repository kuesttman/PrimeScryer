use regex::Regex;
use serde::{Deserialize, Serialize};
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
}

#[derive(Clone, Serialize, Deserialize)]
pub struct FileRelease {
    pub title: String,
    pub year: Option<i32>,
    pub season: Option<u32>,
    pub episode: Option<u32>,
    pub resolution: Option<String>,
    pub language: Option<String>,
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
          | \.part(?<part>[0-9]{1,5})(?<ext>\.[a-z0-9-]+)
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
        if !(archive(&ext) || (video(&ext) && part.as_str().starts_with('0'))) {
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
    // A caption can contain 1024 multi-byte characters. Never truncate a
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

pub fn analyze_file(media: MessageFile) -> HistoryFile {
    let name = media.name.trim();
    let source = if GENERIC.is_match(name) && !media.caption.trim().is_empty() {
        media.caption.trim().lines().next().unwrap_or_default()
    } else {
        name
    };
    let (part, release) = split_part(source).unzip();
    let parsed = crate::parse_release_metadata(release.as_deref().unwrap_or(source));
    let episode = parsed.episode.as_ref();
    let parsed = FileRelease {
        title: parsed.normalized_title,
        year: parsed.year,
        season: episode.and_then(|e| e.season),
        episode: episode.and_then(|e| e.first_episode().or(e.absolute_episode)),
        resolution: parsed.quality,
        language: parsed.languages_audio.into_iter().next(),
    };
    HistoryFile {
        media,
        parsed,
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
    fn keeps_titles_episodes_and_codecs_intact() {
        for name in [
            "Show.S01E01.1080p.WEB-DL.AAC2.0.H.264.mkv",
            "Show.S01E01.1080p.WEB-DL.AAC2.0.H.265.mkv",
            "Naruto.Shippuuden.220.mkv",
            "One.Piece.001.mkv",
            "Dune.Part.2.mkv",
            "Dune.Part2.mkv",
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
            caption: "Orbita.S02E04.1080p.WEB-DL".into(),
            grouped_id: None,
        }
    }

    #[test]
    fn uses_caption_only_when_the_filename_has_no_identity() {
        let mut file = message("video.mp4");
        let release = analyze_file(file.clone()).parsed;
        assert_eq!((release.season, release.episode), (Some(2), Some(4)));
        assert!(release.resolution.is_some());
        file.name = "Nebula.2024.720p.mkv".into();
        assert_eq!(analyze_file(file).parsed.year, Some(2024));
    }
}
