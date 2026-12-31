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
    r"(?ix)^(.*?)(?:\.([0-9]{3})|[._\s-]+part[._\s-]*([0-9]{1,5})|[._\s-]*\(\s*([0-9]{1,5})\s+de\s+([0-9]{1,5})\s*\))(\.[a-z0-9]{2,8})?$"
).unwrap()
});
static GENERIC: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"(?i)^(?:(?:video|vid|file|arquivo|document|movie|telegram)[-_ .]*)?[0-9_-]*(?:\.[a-z0-9]{2,8})?$"
).unwrap()
});

pub fn file_part(name: &str) -> Option<FilePart> {
    let groups = PART.captures(name.trim())?;
    let stem = groups[1].trim_end_matches([' ', '.', '_', '-']);
    if stem.is_empty() {
        return None;
    }
    let number = (2..=4)
        .find_map(|i| groups.get(i))?
        .as_str()
        .parse::<i64>()
        .ok()?;
    let total = groups.get(5).and_then(|m| m.as_str().parse::<i64>().ok());
    if number == 0 || total.is_some_and(|n| n < number) {
        return None;
    }
    let ext = groups.get(6).map_or("", |m| m.as_str());
    let style = if groups.get(2).is_some() {
        "split"
    } else if total.is_some() {
        "de"
    } else {
        "part"
    };
    // A caption can contain 1024 multi-byte characters. Never truncate a
    // group key into a collision or exceed the PostgreSQL index entry size.
    let key = format!("{style}:{stem}{ext}").to_lowercase();
    if key.len() > 2048 {
        return None;
    }
    Some(FilePart { key, number, total })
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
    let part = file_part(source);
    let release = PART.replace(source, "$1$6");
    let parsed = crate::parse_release_metadata(&release);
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
            ["Orbita.002", "Orbita.001"],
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
    fn uses_caption_only_when_the_filename_has_no_identity() {
        let mut file = MessageFile {
            id: 1,
            date: 1,
            name: "video.mp4".into(),
            size: 1,
            mime: "video/mp4".into(),
            duration: None,
            width: None,
            height: None,
            caption: "Orbita.S02E04.1080p.WEB-DL".into(),
            grouped_id: None,
        };
        let release = analyze_file(file.clone()).parsed;
        assert_eq!((release.season, release.episode), (Some(2), Some(4)));
        assert!(release.resolution.is_some());
        file.name = "Nebula.2024.720p.mkv".into();
        assert_eq!(analyze_file(file).parsed.year, Some(2024));
    }
}
