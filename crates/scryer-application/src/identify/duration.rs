//! Compares the measured duration of a movie's files with the official
//! runtime of the title. Pure: no database, no filesystem, no metadata call.

use std::collections::HashMap;
use std::sync::LazyLock;

use regex::Regex;
use scryer_release_parser::is_alternate_cut_edition;

use super::refusal;
use crate::{HashDomain, blake3_identity_hex};

/// A difference up to this many seconds is always accepted.
pub const DURATION_MIN_TOLERANCE_SECONDS: i64 = 600;
/// A difference up to this share of the official runtime is also accepted.
pub const DURATION_TOLERANCE_PERCENT: i64 = 12;
/// Longest accepted, or plausible, alternate cut, as a percentage of the
/// official runtime.
const LONGER_CUT_PERCENT: i64 = 135;
/// Highest part or disc number read from a name.
const MAX_PART_NUMBER: u32 = 20;
/// A bitrate in a name (`8.3 Mbps`): it differs between the parts of one
/// version.
static BITRATE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:\b|_)(?:\d{1,3}(?:[.,]\d{1,2})?[\s_]?mbps|\d{1,5}[\s_]?kbps)(?:\b|_)")
        .expect("the bitrate pattern is valid")
});

/// Why a title is suspect, from the least to the most serious.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum DurationSuspectReason {
    FileIncomplete,
    VersionMismatch,
    TitleMismatch,
}

impl DurationSuspectReason {
    pub const fn code(self) -> &'static str {
        match self {
            Self::FileIncomplete => refusal::DURATION_FILE_INCOMPLETE,
            Self::VersionMismatch => refusal::DURATION_VERSION_MISMATCH,
            Self::TitleMismatch => refusal::DURATION_TITLE_MISMATCH,
        }
    }
}

/// One live file of a title, as far as the rule reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DurationFile {
    pub file_id: String,
    pub file_name: String,
    pub duration_seconds: Option<i64>,
    /// The recorded edition. When empty, the verdict carries the one the file
    /// name states.
    pub edition: Option<String>,
}

/// What the rule found for one file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DurationFileVerdict {
    pub file: DurationFile,
    /// `None` when the file is accepted or cannot be compared.
    pub reason: Option<DurationSuspectReason>,
    /// A suspect file that is longer than the official runtime by no more than
    /// an extended cut would be, and names no edition.
    pub longer_cut_possible: bool,
}

/// A suspect title: its worst reason and every file that was read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DurationVerdict {
    pub reason: DurationSuspectReason,
    pub official_minutes: i32,
    pub files: Vec<DurationFileVerdict>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum PartKind {
    Part,
    Disc,
}

/// A part or disc marker in a name, and the name's other words.
struct PartMarker {
    kind: PartKind,
    number: u32,
    rest: String,
}

#[derive(Clone, Copy)]
enum FileState {
    NotComparable,
    Accepted,
    Incomplete,
    Differs,
}

fn within_tolerance(seconds: i64, official: i64) -> bool {
    let difference = seconds.saturating_sub(official).saturating_abs();
    difference <= DURATION_MIN_TOLERANCE_SECONDS
        || difference.saturating_mul(100) <= official.saturating_mul(DURATION_TOLERANCE_PERCENT)
}

fn is_longer_cut_length(seconds: i64, official: i64) -> bool {
    seconds > official && seconds.saturating_mul(100) <= official.saturating_mul(LONGER_CUT_PERCENT)
}

fn is_alternate_edition(edition: Option<&str>) -> bool {
    edition.is_some_and(is_alternate_cut_edition)
}

fn words(name: &str) -> Vec<String> {
    name.split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_uppercase)
        .collect()
}

fn part_kind(keyword: &str) -> Option<PartKind> {
    match keyword {
        "PART" | "PARTE" | "PT" => Some(PartKind::Part),
        "CD" | "DISC" | "DISK" | "DISCO" => Some(PartKind::Disc),
        _ => None,
    }
}

fn part_number(word: &str) -> Option<u32> {
    const ROMAN: [&str; MAX_PART_NUMBER as usize] = [
        "I", "II", "III", "IV", "V", "VI", "VII", "VIII", "IX", "X", "XI", "XII", "XIII", "XIV",
        "XV", "XVI", "XVII", "XVIII", "XIX", "XX",
    ];
    word.parse::<u32>()
        .ok()
        .or_else(|| {
            ROMAN
                .iter()
                .position(|numeral| *numeral == word)
                .and_then(|index| u32::try_from(index + 1).ok())
        })
        .filter(|number| (1..=MAX_PART_NUMBER).contains(number))
}

/// Every `Part 2`, `Parte II`, `pt2`, `CD1` or `Disc 1` of a name.
fn part_markers(name: &str) -> Vec<PartMarker> {
    let words = words(&BITRATE.replace_all(name, " "));
    let mut markers = Vec::new();
    for (index, word) in words.iter().enumerate() {
        let (marker, length) = if let Some(kind) = part_kind(word) {
            let number = words.get(index + 1).and_then(|next| part_number(next));
            (number.map(|number| (kind, number)), 2)
        } else {
            let marker = word.find(|c: char| c.is_ascii_digit()).and_then(|split| {
                let (keyword, digits) = word.split_at(split);
                part_kind(keyword).zip(part_number(digits))
            });
            (marker, 1)
        };
        let Some((kind, number)) = marker else {
            continue;
        };
        let rest = words[..index]
            .iter()
            .chain(&words[index + length..])
            .cloned()
            .collect::<Vec<_>>()
            .join(" ");
        markers.push(PartMarker { kind, number, rest });
    }
    markers
}

fn stem(file_name: &str) -> &str {
    file_name
        .rsplit_once('.')
        .map_or(file_name, |(stem, _)| stem)
}

fn measured(file: &DurationFile) -> Option<i64> {
    file.duration_seconds.filter(|seconds| *seconds > 0)
}

/// The file with the edition its name states, when none is recorded.
fn with_edition(file: &DurationFile) -> DurationFile {
    let recorded = file
        .edition
        .as_ref()
        .filter(|edition| !edition.trim().is_empty());
    DurationFile {
        edition: recorded
            .cloned()
            .or_else(|| crate::parse_release_metadata(stem(&file.file_name)).edition),
        ..file.clone()
    }
}

/// Judges the live files of one movie against its official runtime.
///
/// `names` are the title's official name and aliases: a part number that one
/// of them carries belongs to the movie's name, not to the file. Returns
/// `None` when nothing is suspect, including when there is no official
/// runtime.
pub fn duration_verdict(
    official_minutes: Option<i32>,
    names: &[&str],
    files: &[DurationFile],
) -> Option<DurationVerdict> {
    let official_minutes = official_minutes.filter(|minutes| *minutes > 0)?;
    let official = i64::from(official_minutes) * 60;
    let named_parts = names
        .iter()
        .flat_map(|name| part_markers(name))
        .map(|marker| (marker.kind, marker.number))
        .collect::<Vec<_>>();

    let files = files.iter().map(with_edition).collect::<Vec<_>>();
    let mut states = files
        .iter()
        .map(|file| match measured(file) {
            None => FileState::NotComparable,
            Some(seconds) if within_tolerance(seconds, official) => FileState::Accepted,
            Some(seconds)
                if is_alternate_edition(file.edition.as_deref())
                    && is_longer_cut_length(seconds, official) =>
            {
                FileState::Accepted
            }
            Some(_) => FileState::Differs,
        })
        .collect::<Vec<_>>();

    // Files that are pieces of the movie: marked, and not as long as it.
    let parts = files
        .iter()
        .enumerate()
        .filter(|(_, file)| measured(file).is_none_or(|seconds| seconds < official))
        .filter_map(|(index, file)| {
            part_markers(stem(&file.file_name))
                .into_iter()
                .find(|marker| !named_parts.contains(&(marker.kind, marker.number)))
                .map(|marker| (index, marker))
        })
        .collect::<Vec<_>>();
    // Only files whose names differ in nothing but the number are parts of
    // one version. Two files with the same number prove no set.
    let mut sets: HashMap<(PartKind, &str), Vec<(u32, usize)>> = HashMap::new();
    for (index, marker) in &parts {
        sets.entry((marker.kind, marker.rest.as_str()))
            .or_default()
            .push((marker.number, *index));
    }
    for members in sets.values_mut() {
        members.sort_unstable();
        let distinct = members.windows(2).all(|pair| pair[0].0 != pair[1].0);
        let known = members
            .iter()
            .map(|(_, index)| measured(&files[*index]))
            .collect::<Vec<_>>();
        let total = known
            .iter()
            .flatten()
            .fold(0_i64, |total, seconds| total.saturating_add(*seconds));
        // What an unmeasured part adds is unknown, but it takes nothing away.
        let open = known.contains(&None) && total <= official;
        for (_, index) in members {
            if matches!(states[*index], FileState::Accepted) {
                continue;
            }
            states[*index] = if measured(&files[*index]).is_none() || (distinct && open) {
                FileState::NotComparable
            } else if distinct && within_tolerance(total, official) {
                FileState::Accepted
            } else {
                FileState::Incomplete
            };
        }
    }

    let any_accepted = states
        .iter()
        .any(|state| matches!(state, FileState::Accepted));
    let files = files
        .into_iter()
        .zip(states)
        .map(|(file, state)| {
            let seconds = measured(&file);
            let reason = match state {
                FileState::NotComparable | FileState::Accepted => None,
                FileState::Incomplete => Some(DurationSuspectReason::FileIncomplete),
                FileState::Differs
                    if seconds.is_some_and(|seconds| seconds.saturating_mul(2) < official) =>
                {
                    Some(DurationSuspectReason::FileIncomplete)
                }
                FileState::Differs if any_accepted => Some(DurationSuspectReason::VersionMismatch),
                FileState::Differs => Some(DurationSuspectReason::TitleMismatch),
            };
            DurationFileVerdict {
                longer_cut_possible: reason.is_some()
                    && !is_alternate_edition(file.edition.as_deref())
                    && seconds.is_some_and(|seconds| is_longer_cut_length(seconds, official)),
                reason,
                file,
            }
        })
        .collect::<Vec<_>>();
    let reason = files.iter().filter_map(|file| file.reason).max()?;
    Some(DurationVerdict {
        reason,
        official_minutes,
        files,
    })
}

/// Identifies what a person saw for one suspect title, so a later decision can
/// be refused when the title, its runtime or a suspect file changed.
pub fn duration_fingerprint(
    title_id: &str,
    title_name: &str,
    year: Option<i32>,
    verdict: &DurationVerdict,
) -> String {
    let mut suspects = verdict
        .files
        .iter()
        .filter(|file| file.reason.is_some())
        .collect::<Vec<_>>();
    suspects.sort_by(|a, b| a.file.file_id.cmp(&b.file.file_id));
    let mut facts = serde_json::json!([
        title_id,
        title_name,
        year,
        verdict.official_minutes,
        verdict.reason.code(),
    ]);
    if let Some(list) = facts.as_array_mut() {
        list.extend(suspects.into_iter().map(|file| {
            serde_json::json!([
                file.file.file_id,
                file.file.duration_seconds,
                file.file.edition,
            ])
        }));
    }
    let hex = blake3_identity_hex(HashDomain::DurationReview, facts.to_string());
    format!("v1:{hex}")
}

#[cfg(test)]
#[path = "duration_tests.rs"]
mod tests;
