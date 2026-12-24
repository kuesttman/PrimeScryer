//! Title cleanup: year and season/episode markers.
//!
//! The original title is never modified (it stays in
//! [`M3uEntry::title`](crate::M3uEntry::title)); this module derives a second,
//! cleaned copy. It does not try to identify the work: that is for matching.

use std::fmt;

/// What could be read from a title.
///
/// `Debug` shows the year, season, episode and the length of the clean title,
/// never the text: titles come from the list and may repeat a URL.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct TitleInfo {
    /// The title without the year and the season/episode marker, with runs of
    /// whitespace collapsed and separators trimmed from both ends.
    pub clean: String,
    /// Year written as `(YYYY)` or `[YYYY]`, between 1900 and 2099. It counts
    /// only as the last bracketed year and only when what follows it is
    /// nothing, the season/episode marker or technical tags (`1080p`, `4K`,
    /// `HD`, `L`, `Dublado`, `Dual Áudio`, ...), with any brackets and
    /// punctuation around them: `Route (2001) North` keeps its text and has
    /// no year, while `Film (2023) [4K]` and `Film (2023) - 1080p` have one.
    pub year: Option<u16>,
    /// Season of the first marker: `S01E02`, `S01 E02`, `S01 - E02`, `1x02`,
    /// `T01E02` or `T1 - E1`.
    pub season: Option<u16>,
    /// Episode of the first marker.
    pub episode: Option<u16>,
}

impl TitleInfo {
    /// Whether the title carries a season/episode marker.
    pub fn has_episode_marker(&self) -> bool {
        self.season.is_some() && self.episode.is_some()
    }
}

impl fmt::Debug for TitleInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TitleInfo")
            .field("clean_len", &self.clean.len())
            .field("year", &self.year)
            .field("season", &self.season)
            .field("episode", &self.episode)
            .finish()
    }
}

/// Words that may follow the year without being part of the title, all in
/// lowercase. They include the usual marks of Brazilian lists: `l` for
/// "legendado", `dub`, `dual áudio` and `nacional`.
const TRAILING_TAGS: &[&str] = &[
    "4k",
    "8k",
    "hd",
    "fhd",
    "uhd",
    "sd",
    "hdr",
    "l",
    "dub",
    "dublado",
    "leg",
    "legendado",
    "dual",
    "audio",
    "áudio",
    "nacional",
];

/// `NxNNN` with one of these as the "episode" is a video size (`8x480`), not
/// an episode.
const RESOLUTION_HEIGHTS: [u16; 5] = [240, 360, 480, 576, 720];

/// Characters trimmed from the ends of the cleaned title, besides whitespace.
const EDGE_SEPARATORS: [char; 4] = ['-', '–', '—', '|'];

/// Reads the year and the season/episode marker out of `title`.
pub(crate) fn parse_title(title: &str) -> TitleInfo {
    let marker = find_episode_marker(title);
    let year = find_year(title).filter(|year| tail_is_tags(title, year.end, marker.as_ref()));

    let mut ranges: Vec<(usize, usize)> = Vec::with_capacity(2);
    if let Some(marker) = &marker {
        ranges.push((marker.start, marker.end));
    }
    if let Some(year) = &year {
        ranges.push((year.start, year.end));
    }
    ranges.sort_unstable();

    let mut kept = String::with_capacity(title.len());
    let mut cursor = 0usize;
    for (start, end) in ranges {
        if start < cursor {
            cursor = cursor.max(end);
            continue;
        }
        kept.push_str(title.get(cursor..start).unwrap_or(""));
        cursor = end;
    }
    kept.push_str(title.get(cursor..).unwrap_or(""));

    let collapsed = kept.split_whitespace().collect::<Vec<_>>().join(" ");
    let clean = collapsed
        .trim_matches(|c: char| c.is_whitespace() || c == ':' || EDGE_SEPARATORS.contains(&c))
        .to_owned();

    TitleInfo {
        clean,
        year: year.map(|found| found.value),
        season: marker.as_ref().map(|found| found.season),
        episode: marker.as_ref().map(|found| found.episode),
    }
}

struct YearMatch {
    start: usize,
    end: usize,
    value: u16,
}

struct EpisodeMatch {
    start: usize,
    end: usize,
    season: u16,
    episode: u16,
}

/// Last `(YYYY)` or `[YYYY]` with a year in 1900..=2099.
fn find_year(title: &str) -> Option<YearMatch> {
    let bytes = title.as_bytes();
    let mut found = None;
    for (index, &open) in bytes.iter().enumerate() {
        let close = match open {
            b'(' => b')',
            b'[' => b']',
            _ => continue,
        };
        let Some(digits) = bytes.get(index + 1..index + 5) else {
            continue;
        };
        if !digits.iter().all(|byte| byte.is_ascii_digit()) {
            continue;
        }
        if bytes.get(index + 5) != Some(&close) {
            continue;
        }
        let value = digits
            .iter()
            .fold(0u16, |acc, byte| acc * 10 + u16::from(byte - b'0'));
        if (1900..=2099).contains(&value) {
            found = Some(YearMatch {
                start: index,
                end: index + 6,
                value,
            });
        }
    }
    found
}

/// First season/episode marker, scanning left to right.
fn find_episode_marker(title: &str) -> Option<EpisodeMatch> {
    let bytes = title.as_bytes();
    (0..bytes.len()).find_map(|start| {
        if !boundary_before(title, start) {
            return None;
        }
        let (end, season, episode) = match_marker(bytes, start)?;
        boundary_after(title, end).then_some(EpisodeMatch {
            start,
            end,
            season,
            episode,
        })
    })
}

/// Whether the character before `index` is not a letter or digit (Unicode).
fn boundary_before(title: &str, index: usize) -> bool {
    if index == 0 {
        return true;
    }
    match title.get(..index) {
        Some(head) => head
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_alphanumeric()),
        None => false,
    }
}

/// Whether the character at `index` is not a letter or digit (Unicode).
fn boundary_after(title: &str, index: usize) -> bool {
    match title.get(index..) {
        Some(tail) => tail.chars().next().is_none_or(|c| !c.is_alphanumeric()),
        None => false,
    }
}

/// Whether everything after the year (ignoring the episode marker) is
/// technical tags.
fn tail_is_tags(title: &str, year_end: usize, marker: Option<&EpisodeMatch>) -> bool {
    let mut rest = String::new();
    match marker {
        Some(marker) if marker.start >= year_end => {
            rest.push_str(title.get(year_end..marker.start).unwrap_or(""));
            rest.push(' ');
            rest.push_str(title.get(marker.end..).unwrap_or(""));
        }
        _ => rest.push_str(title.get(year_end..).unwrap_or("")),
    }
    // Brackets, dashes and other punctuation around or between the tags are
    // not text: `(2023) [4K]`, `(2023) - 1080p`, `(2023) Dual-Áudio`.
    rest.split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .all(is_trailing_tag)
}

fn is_trailing_tag(token: &str) -> bool {
    let token = token.to_lowercase();
    if TRAILING_TAGS.contains(&token.as_str()) {
        return true;
    }
    // Resolutions such as `720p` or `1080i`.
    match token.strip_suffix(['p', 'i']) {
        Some(digits) => {
            (3..=4).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit())
        }
        None => false,
    }
}

/// Matches a marker at `start`; returns the end offset, season and episode.
///
/// - `S`/`T` + 1-3 digits + optional separator (space, or `-`/`–`/`—` with
///   optional single spaces around it) + `E` + 1-4 digits, optionally followed
///   by more `E<digits>` groups (multi-episode files; the first episode is
///   reported);
/// - 1-2 digits + `x` + 2-3 digits.
fn match_marker(bytes: &[u8], start: usize) -> Option<(usize, u16, u16)> {
    let first = bytes.get(start)?.to_ascii_lowercase();
    if first == b's' || first == b't' {
        let (season, position) = read_digits(bytes, start + 1, 1, 3)?;
        let position = skip_season_episode_separator(bytes, position);
        if !bytes.get(position)?.eq_ignore_ascii_case(&b'e') {
            return None;
        }
        let (episode, mut end) = read_digits(bytes, position + 1, 1, 4)?;
        while bytes
            .get(end)
            .is_some_and(|byte| byte.eq_ignore_ascii_case(&b'e'))
        {
            match read_digits(bytes, end + 1, 1, 4) {
                Some((_, next)) => end = next,
                None => break,
            }
        }
        return Some((end, season, episode));
    }
    if first.is_ascii_digit() {
        let (season, position) = read_digits(bytes, start, 1, 2)?;
        if !bytes.get(position)?.eq_ignore_ascii_case(&b'x') {
            return None;
        }
        let (episode, end) = read_digits(bytes, position + 1, 2, 3)?;
        if end - (position + 1) == 3 && RESOLUTION_HEIGHTS.contains(&episode) {
            return None;
        }
        return Some((end, season, episode));
    }
    None
}

/// Optional separator between season digits and `E`: a single space, or a
/// hyphen/en-dash/em-dash with an optional single space on each side.
fn skip_season_episode_separator(bytes: &[u8], position: usize) -> usize {
    let after_space = if bytes.get(position) == Some(&b' ') {
        position + 1
    } else {
        position
    };
    let dash_len = if bytes.get(after_space) == Some(&b'-') {
        Some(1)
    } else if bytes
        .get(after_space..)
        .is_some_and(|rest| rest.starts_with("\u{2013}".as_bytes()))
    {
        Some("\u{2013}".len())
    } else if bytes
        .get(after_space..)
        .is_some_and(|rest| rest.starts_with("\u{2014}".as_bytes()))
    {
        Some("\u{2014}".len())
    } else {
        None
    };
    match dash_len {
        Some(len) => {
            let after_dash = after_space + len;
            if bytes.get(after_dash) == Some(&b' ') {
                after_dash + 1
            } else {
                after_dash
            }
        }
        None => after_space,
    }
}

/// Reads `min..=max` ASCII digits at `start`; fails if more digits follow.
fn read_digits(bytes: &[u8], start: usize, min: usize, max: usize) -> Option<(u16, usize)> {
    let mut value = 0u32;
    let mut count = 0usize;
    while let Some(byte) = bytes.get(start + count) {
        if !byte.is_ascii_digit() {
            break;
        }
        count += 1;
        if count > max {
            return None;
        }
        value = value * 10 + u32::from(byte - b'0');
    }
    if count < min {
        return None;
    }
    Some((u16::try_from(value).ok()?, start + count))
}
