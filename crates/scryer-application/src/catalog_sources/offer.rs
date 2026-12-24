//! The normalized offer: what one parser entry becomes before it is keyed,
//! sanitized and written.
//!
//! Only list text and values derived from it reach the offer: the title, the
//! cleaned and normalized title, year, season and episode, group, `tvg-id`,
//! `tvg-name`, and canonical resolution, codec and audio hints taken from
//! closed lists. **Nothing of the entry URL does**: no host, extension, path
//! id, logo, query or shape. The URL is read only in memory, through the
//! parser's classification, to reject live channels and segmented streams
//! and to tell a film from an episode; the stored kind is one of three
//! values and carries nothing of the URL itself.

use std::fmt;

use primescryer_m3u::{ContentKind, M3uEntry, M3uItem, RejectReason};
use scryer_domain::title_spelling::title_lookup_form;

use super::domain::{
    AudioHint, AudioHints, MAX_EPISODE_NUMBER, MAX_GROUP_TITLE_CHARS, MAX_SEASON_NUMBER,
    MAX_TITLE_CHARS, MAX_TVG_ID_CHARS, MAX_TVG_NAME_CHARS, MAX_YEAR, MIN_YEAR, OfferKind,
    Resolution, VideoCodec, has_forbidden_control,
};
use super::refusal::{self, CatalogRefusal};

/// Why one entry of the list was left out. The sync goes on; the code is
/// counted in the snapshot's `rejections_json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EntryRejection {
    /// A live channel, or an HLS or DASH stream.
    LiveChannel,
    /// No title, or none left after normalization.
    TitleMissing,
    /// The title is longer than 512 characters.
    FieldTooLong,
    /// The entry is malformed, or its title carries a control character.
    DirectiveMalformed,
    /// The title repeated a credential, so nothing was left to store.
    SecretInMetadata,
    /// More than 64 entries share the offer key.
    DuplicateLimit,
}

impl EntryRejection {
    /// Every rejection.
    pub const ALL: [EntryRejection; 6] = [
        Self::LiveChannel,
        Self::TitleMissing,
        Self::FieldTooLong,
        Self::DirectiveMalformed,
        Self::SecretInMetadata,
        Self::DuplicateLimit,
    ];

    /// The stable code counted in `rejections_json`.
    pub const fn code(self) -> &'static str {
        match self {
            Self::LiveChannel => refusal::ENTRY_LIVE_CHANNEL,
            Self::TitleMissing => refusal::ENTRY_TITLE_MISSING,
            Self::FieldTooLong => refusal::ENTRY_FIELD_TOO_LONG,
            Self::DirectiveMalformed => refusal::ENTRY_DIRECTIVE_MALFORMED,
            Self::SecretInMetadata => refusal::ENTRY_SECRET_IN_METADATA,
            Self::DuplicateLimit => refusal::ENTRY_DUPLICATE_LIMIT,
        }
    }
}

/// One accepted entry, normalized. Not yet sanitized nor keyed.
#[derive(Clone, PartialEq, Eq)]
pub struct NormalizedOffer {
    /// What it is.
    pub kind: OfferKind,
    /// Title as written in the list (trimmed).
    pub title_raw: String,
    /// Lookup form of the cleaned title, without year, episode marker and
    /// trailing technical tags.
    pub title_normalized: String,
    /// Year.
    pub year: Option<i64>,
    /// Season, for episodes.
    pub season_number: Option<i64>,
    /// Episode, for episodes.
    pub episode_number: Option<i64>,
    /// Group (`group-title`, else `#EXTGRP`).
    pub group_title: Option<String>,
    /// `tvg-id`.
    pub tvg_id: Option<String>,
    /// `tvg-name`.
    pub tvg_name: Option<String>,
    /// Canonical resolution.
    pub resolution: Option<Resolution>,
    /// Canonical video codec.
    pub video_codec: Option<VideoCodec>,
    /// Canonical audio hints.
    pub audio_hints: AudioHints,
}

/// Prints structured fields and lengths, never list text.
impl fmt::Debug for NormalizedOffer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NormalizedOffer")
            .field("kind", &self.kind)
            .field("title_chars", &self.title_raw.chars().count())
            .field("year", &self.year)
            .field("season_number", &self.season_number)
            .field("episode_number", &self.episode_number)
            .field("has_group", &self.group_title.is_some())
            .field("has_tvg_id", &self.tvg_id.is_some())
            .field("has_tvg_name", &self.tvg_name.is_some())
            .field("resolution", &self.resolution)
            .field("video_codec", &self.video_codec)
            .field("audio_hints", &self.audio_hints)
            .finish()
    }
}

/// What one parser item means for the snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ItemOutcome {
    /// The `#EXTM3U` header: nothing to store.
    Header,
    /// An entry to key, sanitize and store.
    Offer(NormalizedOffer),
    /// An entry left out and counted.
    Rejected(EntryRejection),
    /// The whole sync fails with this code.
    Refused(CatalogRefusal),
}

/// Reads one parser item.
///
/// A line over the parser's line limit fails the sync with
/// `CATALOG_SOURCE_LINE_TOO_LONG`; the other parser rejections (an `#EXTINF`
/// without URL, an invalid URL, an unsupported scheme) are counted as
/// malformed entries.
pub fn normalize_item(item: &M3uItem) -> ItemOutcome {
    match item {
        M3uItem::Header(_) => ItemOutcome::Header,
        M3uItem::Entry(entry) => match normalize_entry(entry) {
            Ok(offer) => ItemOutcome::Offer(offer),
            Err(rejection) => ItemOutcome::Rejected(rejection),
        },
        M3uItem::Rejected(rejection) => match rejection.reason {
            RejectReason::LineTooLong => ItemOutcome::Refused(
                CatalogRefusal::new(refusal::LINE_TOO_LONG).at_line(rejection.line),
            ),
            _ => ItemOutcome::Rejected(EntryRejection::DirectiveMalformed),
        },
        _ => ItemOutcome::Rejected(EntryRejection::DirectiveMalformed),
    }
}

/// Normalizes one parser entry, or says why it is left out.
pub fn normalize_entry(entry: &M3uEntry) -> Result<NormalizedOffer, EntryRejection> {
    if entry.is_segmented_streaming() {
        return Err(EntryRejection::LiveChannel);
    }
    let classified = match entry.classification.kind {
        ContentKind::Live => return Err(EntryRejection::LiveChannel),
        ContentKind::Movie => OfferKind::Movie,
        ContentKind::Episode => OfferKind::Episode,
        _ => OfferKind::Unknown,
    };

    let title_raw = entry.title.trim();
    if title_raw.is_empty() {
        return Err(EntryRejection::TitleMissing);
    }
    if has_forbidden_control(title_raw) {
        return Err(EntryRejection::DirectiveMalformed);
    }
    if exceeds_chars(title_raw, MAX_TITLE_CHARS) {
        return Err(EntryRejection::FieldTooLong);
    }

    let info = &entry.title_info;
    let (cleaned, title_year) = clean_title(&info.clean, info.year);
    let title_normalized = title_lookup_form(cleaned);
    if title_normalized.is_empty() {
        return Err(EntryRejection::TitleMissing);
    }
    if exceeds_chars(&title_normalized, MAX_TITLE_CHARS) {
        return Err(EntryRejection::FieldTooLong);
    }

    let (kind, season_number, episode_number) = if has_episode_range(title_raw) {
        (OfferKind::Unknown, None, None)
    } else if classified == OfferKind::Episode {
        (
            OfferKind::Episode,
            info.season
                .map(i64::from)
                .filter(|season| (0..=MAX_SEASON_NUMBER).contains(season)),
            info.episode
                .map(i64::from)
                .filter(|episode| (0..=MAX_EPISODE_NUMBER).contains(episode)),
        )
    } else {
        (classified, None, None)
    };
    let year = title_year
        .map(i64::from)
        .filter(|year| (MIN_YEAR..=MAX_YEAR).contains(year));

    let group_title = optional_text(entry.group(), MAX_GROUP_TITLE_CHARS);
    let tvg_id = optional_text(entry.tvg_id.as_deref(), MAX_TVG_ID_CHARS);
    let tvg_name = optional_text(entry.tvg_name.as_deref(), MAX_TVG_NAME_CHARS);

    let mut offer = NormalizedOffer {
        kind,
        title_raw: title_raw.to_owned(),
        title_normalized,
        year,
        season_number,
        episode_number,
        group_title,
        tvg_id,
        tvg_name,
        resolution: None,
        video_codec: None,
        audio_hints: AudioHints::default(),
    };
    offer.read_technical_hints();
    Ok(offer)
}

impl NormalizedOffer {
    /// Reads the canonical technical values from the text the offer keeps:
    /// the title, then `tvg-name`, then `group-title`. The sanitizer reads
    /// them again after it blanks a field, so no value comes from text it
    /// removed (a credential `1080p` in a `tvg-name` is not a resolution).
    pub(super) fn read_technical_hints(&mut self) {
        let mut hints = TechnicalHints::default();
        hints.read(&self.title_raw);
        for extra in [self.tvg_name.as_deref(), self.group_title.as_deref()]
            .into_iter()
            .flatten()
        {
            hints.read(extra);
        }
        self.resolution = hints.resolution;
        self.video_codec = hints.video_codec;
        self.audio_hints = hints.audio;
    }
}

/// Whether `value` has more than `max` characters, counting no further.
fn exceeds_chars(value: &str, max: usize) -> bool {
    value.chars().take(max.saturating_add(1)).count() > max
}

/// An optional list field: trimmed; blank, too long or with a control
/// character becomes absent. It is never truncated, so a credential cannot
/// survive cut in half.
fn optional_text(value: Option<&str>, max_chars: usize) -> Option<String> {
    let value = value?.trim();
    if value.is_empty() || exceeds_chars(value, max_chars) || has_forbidden_control(value) {
        return None;
    }
    Some(value.to_owned())
}

/// The lookup form of the parser's cleaned title without its trailing
/// technical tags (`Film [1080p] Dual Áudio` is `film`). Tags are only cut
/// from the end, so `4K Restoration Story` keeps its first word; a title that
/// is nothing but tags keeps them.
pub fn normalize_title(clean: &str) -> String {
    title_lookup_form(clean_title(clean, None).0)
}

/// The parser's cleaned title without trailing technical tags, and the year.
///
/// The parser takes a bracketed year only when what follows it is one of its
/// own tags, so `Film (2001) x265` reaches here with the year still in the
/// text. Once the tags are cut, a trailing `(YYYY)` or `[YYYY]` is the year,
/// so entries that differ only in their tags get the same title and year.
fn clean_title(clean: &str, parsed_year: Option<u16>) -> (&str, Option<u16>) {
    let text = strip_technical_tail(clean);
    if parsed_year.is_some() {
        return (text, parsed_year);
    }
    match take_trailing_year(text) {
        Some((before, year)) => (strip_technical_tail(before), Some(year)),
        None => (text, None),
    }
}

/// A trailing `(YYYY)` or `[YYYY]` with a year in 1900..=2099, and the text
/// before it.
fn take_trailing_year(text: &str) -> Option<(&str, u16)> {
    let trimmed = text.trim_end();
    let bytes = trimmed.as_bytes();
    let start = bytes.len().checked_sub(6)?;
    let open = match bytes.last()? {
        b')' => b'(',
        b']' => b'[',
        _ => return None,
    };
    if bytes.get(start) != Some(&open) {
        return None;
    }
    let digits = trimmed.get(start + 1..start + 5)?;
    if !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let year: u16 = digits.parse().ok()?;
    if !(1900..=2099).contains(&year) {
        return None;
    }
    Some((trimmed.get(..start)?, year))
}

fn strip_technical_tail(clean: &str) -> &str {
    let words = word_spans(clean);
    let mut cut = clean.len();
    let mut index = words.len();
    while index > 0 {
        let Some(&(start, word)) = words.get(index - 1) else {
            break;
        };
        let lower = word.to_lowercase();
        let previous_is_h = index >= 2
            && words
                .get(index - 2)
                .is_some_and(|(_, previous)| previous.eq_ignore_ascii_case("h"));
        if (lower == "264" || lower == "265") && previous_is_h {
            cut = words.get(index - 2).map_or(start, |(start, _)| *start);
            index -= 2;
            continue;
        }
        if !is_technical_tag(&lower) {
            break;
        }
        cut = start;
        index -= 1;
    }
    let kept = clean
        .get(..cut)
        .unwrap_or(clean)
        .trim_end_matches(|c: char| {
            c.is_whitespace()
                || matches!(
                    c,
                    '-' | '–' | '—' | '|' | ':' | '[' | '(' | '{' | '/' | ',' | '.' | '_' | '+'
                )
        });
    if kept.is_empty() { clean } else { kept }
}

/// Runs of letters and digits with their byte offset.
fn word_spans(text: &str) -> Vec<(usize, &str)> {
    let mut spans = Vec::new();
    let mut start: Option<usize> = None;
    for (offset, c) in text.char_indices() {
        match (c.is_alphanumeric(), start) {
            (true, None) => start = Some(offset),
            (false, Some(begin)) => {
                spans.push((begin, text.get(begin..offset).unwrap_or("")));
                start = None;
            }
            _ => {}
        }
    }
    if let Some(begin) = start {
        spans.push((begin, text.get(begin..).unwrap_or("")));
    }
    spans
}

/// Words that describe the file rather than the work, all lowercase.
const EXTRA_TECHNICAL_TAGS: &[&str] = &[
    "8k",
    "sd",
    "hdr",
    "hdr10",
    "l",
    "audio",
    "áudio",
    "dublada",
    "dublados",
    "legendada",
    "legendados",
];

fn is_technical_tag(lower: &str) -> bool {
    resolution_of(lower).is_some()
        || codec_of(lower).is_some()
        || audio_of(lower).is_some()
        || EXTRA_TECHNICAL_TAGS.contains(&lower)
        || is_scan_tag(lower)
}

/// `NNNp` or `NNNNi` style scan tags, whatever the height.
fn is_scan_tag(lower: &str) -> bool {
    lower.strip_suffix(['p', 'i']).is_some_and(|digits| {
        (3..=4).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit())
    })
}

fn resolution_of(lower: &str) -> Option<Resolution> {
    Some(match lower {
        "480p" | "480i" => Resolution::P480,
        "576p" | "576i" => Resolution::P576,
        "720p" | "hd" => Resolution::P720,
        "1080p" | "1080i" | "fhd" | "fullhd" => Resolution::P1080,
        "2160p" | "4k" | "uhd" => Resolution::P2160,
        _ => return None,
    })
}

fn codec_of(lower: &str) -> Option<VideoCodec> {
    Some(match lower {
        "h264" | "x264" | "avc" => VideoCodec::H264,
        "h265" | "x265" | "hevc" => VideoCodec::Hevc,
        "av1" => VideoCodec::Av1,
        "vp9" => VideoCodec::Vp9,
        "xvid" => VideoCodec::Xvid,
        _ => return None,
    })
}

fn audio_of(lower: &str) -> Option<AudioHint> {
    Some(match lower {
        "dual" => AudioHint::Dual,
        "dub" | "dublado" | "dublada" | "dublados" => AudioHint::Dub,
        "leg" | "legendado" | "legendada" | "legendados" => AudioHint::Leg,
        "nacional" => AudioHint::Nacional,
        "aac" => AudioHint::Aac,
        "ac3" => AudioHint::Ac3,
        "eac3" | "ddp" => AudioHint::Eac3,
        "dts" => AudioHint::Dts,
        "truehd" => AudioHint::Truehd,
        "atmos" => AudioHint::Atmos,
        _ => return None,
    })
}

/// Canonical technical values read from list text. The first text that names
/// a resolution or codec wins; audio hints add up.
#[derive(Default)]
struct TechnicalHints {
    resolution: Option<Resolution>,
    video_codec: Option<VideoCodec>,
    audio: AudioHints,
}

impl TechnicalHints {
    fn read(&mut self, text: &str) {
        let words = word_spans(text);
        let mut previous_is_h = false;
        for (_, word) in words {
            let lower = word.to_lowercase();
            if self.resolution.is_none() {
                self.resolution = resolution_of(&lower);
            }
            if self.video_codec.is_none() {
                self.video_codec = codec_of(&lower).or(match lower.as_str() {
                    "264" if previous_is_h => Some(VideoCodec::H264),
                    "265" if previous_is_h => Some(VideoCodec::Hevc),
                    _ => None,
                });
            }
            if let Some(hint) = audio_of(&lower) {
                self.audio.insert(hint);
            }
            previous_is_h = lower == "h";
        }
    }
}

/// Whether the title names a range of episodes: `S01E01E02`, `S01E01-E02`,
/// `S01E01–E02` (en dash), `S01E01-02`, `1x01-02` or `1x01-1x02`.
pub fn has_episode_range(title: &str) -> bool {
    let bytes = title.as_bytes();
    let mut index = 0usize;
    while index < bytes.len() {
        let at_boundary = index == 0
            || bytes
                .get(index - 1)
                .is_some_and(|previous| !previous.is_ascii_alphanumeric());
        if at_boundary && let Some(end) = marker_end(bytes, index) {
            if range_follows(bytes, end) {
                return true;
            }
            index = end;
            continue;
        }
        index += 1;
    }
    false
}

/// The season and inclusive episode range on an offer, when the range can
/// be read within one season.
pub(super) fn offer_episode_span(title: &str) -> Option<(i64, i64, i64)> {
    let bytes = title.as_bytes();
    for start in 0..bytes.len() {
        if start != 0 && bytes[start - 1].is_ascii_alphanumeric() {
            continue;
        }
        let Some(end) = marker_end(bytes, start) else {
            continue;
        };
        if !range_follows(bytes, end) {
            continue;
        }
        let (_, season, first) = marker_numbers(bytes, start)?;
        let mut after = RANGE_DASHES
            .iter()
            .find_map(|dash| bytes[end..].starts_with(dash).then_some(end + dash.len()))
            .unwrap_or(end);
        if let Some((_, other_season, last)) = marker_numbers(bytes, after) {
            return (other_season == season && last >= first).then_some((season, first, last));
        }
        if matches!(bytes.get(after), Some(b'e' | b'E')) {
            after += 1;
        }
        let mut last = None;
        while let Some(last_end) = digits_end(bytes, after, 1, 4) {
            last = Some(ascii_number(bytes, after, last_end)?);
            if !matches!(bytes.get(last_end), Some(b'e' | b'E')) {
                break;
            }
            after = last_end + 1;
        }
        return last
            .filter(|last| *last >= first)
            .map(|last| (season, first, last));
    }
    None
}

fn marker_numbers(bytes: &[u8], start: usize) -> Option<(usize, i64, i64)> {
    let end = marker_end(bytes, start)?;
    let season_start = if bytes.get(start)?.is_ascii_digit() {
        start
    } else {
        start + 1
    };
    let season_end = digits_end(bytes, season_start, 1, 3)?;
    let episode_start = (season_end..end).find(|index| bytes[*index].is_ascii_digit())?;
    Some((
        end,
        ascii_number(bytes, season_start, season_end)?,
        ascii_number(bytes, episode_start, end)?,
    ))
}

fn ascii_number(bytes: &[u8], start: usize, end: usize) -> Option<i64> {
    std::str::from_utf8(bytes.get(start..end)?)
        .ok()?
        .parse()
        .ok()
}

/// End of an `S01E01`, `S01 E01`, `S01 - E01`, `T01E01`, `T1 - E1` or `1x01`
/// marker starting at `start`.
fn marker_end(bytes: &[u8], start: usize) -> Option<usize> {
    let first = bytes.get(start)?.to_ascii_lowercase();
    if first == b's' || first == b't' {
        let position = digits_end(bytes, start + 1, 1, 3)?;
        let after_space = if bytes.get(position) == Some(&b' ') {
            position + 1
        } else {
            position
        };
        let position = match RANGE_DASHES.iter().find_map(|dash| {
            bytes
                .get(after_space..)
                .is_some_and(|rest| rest.starts_with(dash))
                .then_some(after_space + dash.len())
        }) {
            Some(after_dash) => {
                if bytes.get(after_dash) == Some(&b' ') {
                    after_dash + 1
                } else {
                    after_dash
                }
            }
            None => after_space,
        };
        if !bytes.get(position)?.eq_ignore_ascii_case(&b'e') {
            return None;
        }
        return digits_end(bytes, position + 1, 1, 4);
    }
    if first.is_ascii_digit() {
        let position = digits_end(bytes, start, 1, 2)?;
        if !bytes.get(position)?.eq_ignore_ascii_case(&b'x') {
            return None;
        }
        let end = digits_end(bytes, position + 1, 2, 3)?;
        // `8x480` is a video size, not an episode (as in the parser).
        let episode = bytes
            .get(position + 1..end)
            .and_then(|digits| std::str::from_utf8(digits).ok())
            .and_then(|digits| digits.parse::<u16>().ok());
        if end - (position + 1) == 3 && episode.is_some_and(|value| VIDEO_HEIGHTS.contains(&value))
        {
            return None;
        }
        return Some(end);
    }
    None
}

/// Heights that make `NxNNN` a video size rather than an episode.
const VIDEO_HEIGHTS: [u16; 5] = [240, 360, 480, 576, 720];

/// Dashes that join the two ends of an episode range: the hyphen, the en dash
/// (U+2013) and the em dash (U+2014), as UTF-8.
const RANGE_DASHES: [&[u8]; 3] = [b"-", "\u{2013}".as_bytes(), "\u{2014}".as_bytes()];

/// Whether a second episode follows a marker ending at `end`: `E02` glued to
/// it, or a dash and then `E02`, another marker (`1x02`, `S01E02`) or a bare
/// episode number that no letter or digit follows. A number followed by `p`
/// or `i` is a resolution (`S01E05-1080p`), not an episode.
fn range_follows(bytes: &[u8], end: usize) -> bool {
    let next_is_digit = |at: usize| bytes.get(at).is_some_and(u8::is_ascii_digit);
    if matches!(bytes.get(end), Some(b'e' | b'E')) {
        return next_is_digit(end + 1);
    }
    let Some(after) = RANGE_DASHES.iter().find_map(|dash| {
        bytes
            .get(end..)
            .is_some_and(|rest| rest.starts_with(dash))
            .then_some(end + dash.len())
    }) else {
        return false;
    };
    if matches!(bytes.get(after), Some(b'e' | b'E')) {
        return next_is_digit(after + 1);
    }
    if marker_end(bytes, after).is_some() {
        return true;
    }
    let Some(number_end) = digits_end(bytes, after, 1, 4) else {
        return false;
    };
    !bytes.get(number_end).is_some_and(u8::is_ascii_alphanumeric)
}

/// End of a run of `min..=max` ASCII digits at `start`; fails when longer.
fn digits_end(bytes: &[u8], start: usize, min: usize, max: usize) -> Option<usize> {
    let count = bytes
        .get(start..)?
        .iter()
        .take(max + 1)
        .take_while(|b| b.is_ascii_digit())
        .count();
    (min..=max).contains(&count).then_some(start + count)
}

#[cfg(test)]
#[path = "offer_tests.rs"]
mod tests;
