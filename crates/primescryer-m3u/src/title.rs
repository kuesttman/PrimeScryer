//! Title cleanup: year and season/episode markers.
//!
//! The original title is never modified (it stays in
//! [`M3uEntry::title`](crate::M3uEntry::title)); this module derives a second,
//! cleaned copy. It does not try to identify the work: that is for matching.

/// What could be read from a title.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TitleInfo {
    /// The title without the year and the season/episode marker, with runs of
    /// whitespace collapsed and separators trimmed from both ends.
    pub clean: String,
    /// Year written as `(YYYY)` or `[YYYY]`, between 1900 and 2099. When the
    /// title has several, the last one.
    pub year: Option<u16>,
    /// Season of the first marker: `S01E02`, `S01 E02`, `1x02` or `T01E02`.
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

/// Characters trimmed from the ends of the cleaned title, besides whitespace.
const EDGE_SEPARATORS: [char; 4] = ['-', '–', '—', '|'];

/// Reads the year and the season/episode marker out of `title`.
pub fn parse_title(title: &str) -> TitleInfo {
    let marker = find_episode_marker(title);
    let year = find_year(title);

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
        if !boundary_before(bytes, start) {
            return None;
        }
        let (end, season, episode) = match_marker(bytes, start)?;
        boundary_after(bytes, end).then_some(EpisodeMatch {
            start,
            end,
            season,
            episode,
        })
    })
}

fn boundary_before(bytes: &[u8], index: usize) -> bool {
    match index
        .checked_sub(1)
        .and_then(|previous| bytes.get(previous))
    {
        Some(byte) => !byte.is_ascii_alphanumeric(),
        None => true,
    }
}

fn boundary_after(bytes: &[u8], index: usize) -> bool {
    match bytes.get(index) {
        Some(byte) => !byte.is_ascii_alphanumeric(),
        None => true,
    }
}

/// Matches a marker at `start`; returns the end offset, season and episode.
///
/// - `S`/`T` + 1-3 digits + optional one space + `E` + 1-4 digits, optionally
///   followed by more `E<digits>` groups (multi-episode files; the first
///   episode is reported);
/// - 1-2 digits + `x` + 2-3 digits.
fn match_marker(bytes: &[u8], start: usize) -> Option<(usize, u16, u16)> {
    let first = bytes.get(start)?.to_ascii_lowercase();
    if first == b's' || first == b't' {
        let (season, mut position) = read_digits(bytes, start + 1, 1, 3)?;
        if bytes.get(position) == Some(&b' ') {
            position += 1;
        }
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
        return Some((end, season, episode));
    }
    None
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
