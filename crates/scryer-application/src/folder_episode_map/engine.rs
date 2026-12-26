//! The pure engine: evidence about a folder's files and the title's catalog
//! in, a proposed file-to-episode map out.
//!
//! Nothing here reads a disk, a database or a clock, and nothing depends on
//! the size of the library: the catalog is indexed once and every later step
//! is a lookup. The caller sorts nothing and owes no order; the engine orders
//! its input itself, so the same folder always yields the same proposal.
//!
//! The engine decides by the set. Files are grouped into blocks (the title a
//! name carries and the season it writes), and each block is offered named
//! readings of its numbers. A direct reading (the number exists as written, or
//! the stored bridge translated it) stands on its own. An inferred reading (an
//! absolute number under a season label, a cour offset, a special past the end
//! of a season) counts only when something named in the folder or the catalog
//! confirms it. A file is placed when everything that counts agrees, and is
//! refused otherwise: a wrong link is worse than no link.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use super::reasons::{evidence, refusal};

/// How long a pause in a season's air dates has to be before it reads as the
/// boundary between two cours. Weekly shows pause for a week or two over
/// holidays; consecutive cours are a season of the year apart.
pub const COUR_GAP_DAYS: i32 = 35;
/// The fewest episodes whose numbers, all written once, show which season they
/// count: one file numbered 1 fills any season of one.
const SHORTEST_WHOLE_SEASON: usize = 2;
/// How far past "today" (or past a file's date) an air date may sit before the
/// episode counts as not aired. Covers time zones and early web releases.
pub const AIR_TOLERANCE_DAYS: i32 = 2;
/// The cadence a catalog is assumed to fall behind at, per missing episode.
const WEEKLY_CADENCE_DAYS: i32 = 7;
/// Slack on top of the cadence before a finished season is trusted complete.
const CATALOG_LAG_SLACK_DAYS: i32 = 14;
/// Catalog runtimes below this are placeholders, not durations to compare.
const DURATION_FLOOR_SECONDS: u32 = 60;

/// Everything the engine reads.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FolderEpisodeMapInput {
    pub files: Vec<FolderFileEvidence>,
    pub catalog: Vec<CatalogEpisodeEntry>,
    /// Today, as a day number on the scale `air_day` and `dated` use. `None`
    /// turns the "has it aired" checks off and makes every reading that needs
    /// to know a season is finished refuse.
    pub today: Option<i32>,
}

/// What kind of thing a file name describes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum FolderFileKind {
    #[default]
    Episode,
    /// An OVA, OAD or special: an episode, but numbered outside the season.
    Special,
    /// A creditless opening or ending, a preview: never an episode.
    Extra,
    /// A name that describes a whole season or series.
    Pack,
}

/// What the stored numbering bridge said about one file.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum BridgeReading {
    /// No bridge, or the bridge left the written numbering alone.
    #[default]
    Silent,
    /// The bridge translated the file onto these catalog episode ids.
    Resolved(Vec<String>),
    /// The bridge found several readings, or a scope it cannot bound.
    Unplaceable,
}

/// One file of the folder, as its name and stored facts describe it.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct FolderFileEvidence {
    /// The file's path below the folder. Identity and order.
    pub key: String,
    /// The title the name carries, normalized. `None` for a bare number.
    pub title_key: Option<String>,
    /// Whether that title is a known name of the catalog title.
    pub names_catalog_title: bool,
    /// The named condition in the file's name or in a folder above it that
    /// keeps its number from being read at all, when there is one.
    pub names_doubt: Option<&'static str>,
    /// The season written in the file name.
    pub season: Option<u32>,
    /// The season the enclosing folder names, used when the file writes none.
    pub folder_season: Option<u32>,
    /// Episode numbers written under a season.
    pub episodes: Vec<u32>,
    /// Numbers written with no season.
    pub absolutes: Vec<u32>,
    pub kind: FolderFileKind,
    /// What tells one version of an episode from another: group, resolution,
    /// source, audio. Two files with the same signature are duplicates.
    pub variant: String,
    pub duration_seconds: Option<u32>,
    /// The day the release appeared, when the caller already knows it.
    pub dated: Option<i32>,
    pub bridge: BridgeReading,
}

/// One catalog episode. Season zero holds the specials.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct CatalogEpisodeEntry {
    pub season: u32,
    pub episode: u32,
    pub id: String,
    /// The absolute number, on the one scale the title is matched on.
    pub absolute: Option<u32>,
    pub air_day: Option<i32>,
    pub duration_seconds: Option<u32>,
}

/// A named way of reading a written number.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Reading {
    /// The stored bridge's translation.
    Bridge,
    /// Season and episode exactly as written.
    Literal,
    /// Season zero as written.
    SpecialLiteral,
    /// The number as the catalog's absolute number.
    Absolute,
    /// The folder's blocks laid end to end over one catalog season.
    Tiling,
    /// The written season as the nth stretch between air-date pauses.
    Cour,
    /// A number past the season's end as the special that aired after it.
    OverflowSpecial,
}

impl Reading {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Bridge => "bridge",
            Self::Literal => "literal",
            Self::SpecialLiteral => "special_literal",
            Self::Absolute => "absolute",
            Self::Tiling => "tiling",
            Self::Cour => "cour",
            Self::OverflowSpecial => "overflow_special",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct EpisodeRef {
    pub season: u32,
    pub episode: u32,
    pub id: String,
}

/// A reading that landed the file but did not decide it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Alternative {
    pub reading: Reading,
    pub episodes: Vec<EpisodeRef>,
    /// Why it did not count, or `None` when it counted and lost a disagreement.
    pub dismissed: Option<&'static str>,
}

/// The proposal for one file: either `episodes` with the reading and evidence
/// that placed it, or `refusal`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileProposal {
    pub key: String,
    pub episodes: Vec<EpisodeRef>,
    pub reading: Option<Reading>,
    pub evidence: Vec<&'static str>,
    pub alternatives: Vec<Alternative>,
    pub refusal: Option<&'static str>,
}

impl FileProposal {
    pub fn is_decided(&self) -> bool {
        self.refusal.is_none()
    }
}

/// How one block of the folder was read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockSummary {
    pub title_key: Option<String>,
    pub season: Option<u32>,
    pub files: u32,
    pub decided: u32,
    pub readings: Vec<BlockReading>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockReading {
    pub reading: Reading,
    pub files: u32,
    /// The catalog season the reading lands in, when it is a single one.
    pub target_season: Option<u32>,
    /// Catalog episode minus written number, when it is the same for every
    /// file the reading placed.
    pub offset: Option<i32>,
}

/// What the placed files cover of one catalog season.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SeasonCoverage {
    pub season: u32,
    pub listed: u32,
    pub aired: u32,
    pub covered: u32,
    /// Aired episodes with no file, below the highest covered one.
    pub holes: Vec<u32>,
    /// Aired episodes with no file, above the highest covered one.
    pub missing_after: u32,
}

/// Several files placed on the same episodes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VersionGroup {
    pub episodes: Vec<EpisodeRef>,
    pub files: Vec<String>,
    pub distinct_variants: u32,
    /// At least two of the files share a variant signature.
    pub has_duplicates: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReasonCount {
    pub reason: &'static str,
    pub files: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FolderSummary {
    pub files: u32,
    pub decided: u32,
    pub refused: u32,
    pub covered_episodes: u32,
    pub refusals: Vec<ReasonCount>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FolderEpisodeMap {
    /// One proposal per file, ordered by key.
    pub files: Vec<FileProposal>,
    pub blocks: Vec<BlockSummary>,
    pub seasons: Vec<SeasonCoverage>,
    pub versions: Vec<VersionGroup>,
    /// Episodes the catalog lists under more than one season and episode
    /// number, one group of rows per episode, for the files refused over it.
    pub listed_twice: Vec<Vec<EpisodeRef>>,
    pub summary: FolderSummary,
}

// ── catalog index ─────────────────────────────────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq)]
enum Slot {
    Unique(usize),
    Repeated,
}

struct Segment {
    season: u32,
    first_position: usize,
    entries: Vec<usize>,
    contiguous_from_season_start: bool,
    aired: usize,
}

/// An episode dated past today, with the tolerance air dates are given.
fn airs_later(entry: &CatalogEpisodeEntry, today: Option<i32>) -> bool {
    matches!(
        (entry.air_day, today),
        (Some(air), Some(today)) if air > today + AIR_TOLERANCE_DAYS
    )
}

/// Whether a season could be missing episodes the catalog does not list yet.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Freshness {
    /// It lists an episode still to air: ahead of the broadcast.
    Ahead,
    /// Its last episode aired on this day.
    Ended(i32),
    /// Some date is missing.
    Unknown,
}

#[cfg(test)]
thread_local! {
    /// Catalog rows read to tell how fresh the seasons are.
    pub(super) static FRESHNESS_ROWS: std::cell::Cell<usize> = const {
        std::cell::Cell::new(0)
    };
}

fn freshness(members: &[usize], entries: &[&CatalogEpisodeEntry], today: Option<i32>) -> Freshness {
    let Some(today) = today else {
        return Freshness::Unknown;
    };
    let mut last = None::<i32>;
    for index in members {
        #[cfg(test)]
        FRESHNESS_ROWS.set(FRESHNESS_ROWS.get() + 1);
        let Some(air) = entries[*index].air_day else {
            return Freshness::Unknown;
        };
        if air > today {
            return Freshness::Ahead;
        }
        last = last.max(Some(air));
    }
    last.map_or(Freshness::Unknown, Freshness::Ended)
}

/// The runtime half of a season's episodes reach, over the ones that have one.
fn typical_runtime(members: &[usize], entries: &[&CatalogEpisodeEntry]) -> Option<u32> {
    let mut known = members
        .iter()
        .filter_map(|index| entries[*index].duration_seconds)
        .filter(|seconds| *seconds >= DURATION_FLOOR_SECONDS)
        .collect::<Vec<_>>();
    known.sort_unstable();
    known.get(known.len() / 2).copied()
}

/// Within half to double: tells an episode from a short or a film, and
/// forgives a catalog runtime rounded to the slot.
fn is_episode_length(seconds: u64, expected: u64) -> bool {
    seconds * 2 >= expected && seconds <= expected * 2
}

/// Whether something of this runtime could be one of the episodes. An unknown
/// runtime could.
fn may_run_as_long(seconds: Option<u32>, typical: Option<u32>) -> bool {
    seconds
        .filter(|seconds| *seconds >= DURATION_FLOOR_SECONDS)
        .zip(typical)
        .is_none_or(|(seconds, typical)| is_episode_length(seconds.into(), typical.into()))
}

struct Catalog<'a> {
    entries: Vec<&'a CatalogEpisodeEntry>,
    by_id: HashMap<&'a str, Slot>,
    by_pair: HashMap<(u32, u32), Slot>,
    by_absolute: HashMap<u32, Slot>,
    /// Absolute numbers more than one standard row carries: one episode
    /// listed under several season and episode numbers.
    listed_twice: HashMap<u32, Vec<usize>>,
    /// Standard seasons, each ordered by episode number.
    seasons: BTreeMap<u32, Vec<usize>>,
    specials: Vec<usize>,
    /// Per season, the position of the first episode after a special that
    /// aired during it: from there on a release that numbered the special is
    /// one ahead.
    special_shift: HashMap<u32, usize>,
    /// The same, for the specials long enough to pass for an episode.
    episode_like_shift: HashMap<u32, usize>,
    /// The runtime typical of each season's episodes.
    typical_seconds: HashMap<u32, u32>,
    /// Longest possible restart through the end of a season.
    restart_capacity: usize,
    longest_season: u32,
    segments: Vec<Segment>,
    /// How far each season's dates show the catalog is complete.
    freshness: HashMap<u32, Freshness>,
    /// Absolute numbers that open a season or a stretch between pauses.
    run_starts: HashSet<u32>,
    /// Absolute numbers that close one, or that are the last a season has
    /// aired.
    run_ends: HashSet<u32>,
    today: Option<i32>,
}

impl<'a> Catalog<'a> {
    fn build(catalog: &'a [CatalogEpisodeEntry], today: Option<i32>) -> Self {
        let mut entries = catalog.iter().collect::<Vec<_>>();
        entries.sort();
        let mut by_id = HashMap::with_capacity(entries.len());
        let mut by_pair = HashMap::with_capacity(entries.len());
        let mut by_absolute = HashMap::new();
        let mut listed_twice = HashMap::<u32, Vec<usize>>::new();
        let mut seasons = BTreeMap::<u32, Vec<usize>>::new();
        let mut specials = Vec::new();
        for (index, entry) in entries.iter().enumerate() {
            by_id
                .entry(entry.id.as_str())
                .and_modify(|slot| *slot = Slot::Repeated)
                .or_insert(Slot::Unique(index));
            by_pair
                .entry((entry.season, entry.episode))
                .and_modify(|slot| *slot = Slot::Repeated)
                .or_insert(Slot::Unique(index));
            if entry.season == 0 {
                specials.push(index);
                continue;
            }
            seasons.entry(entry.season).or_default().push(index);
            if let Some(absolute) = entry.absolute.filter(|absolute| *absolute > 0) {
                by_absolute
                    .entry(absolute)
                    .and_modify(|slot| *slot = Slot::Repeated)
                    .or_insert(Slot::Unique(index));
                listed_twice.entry(absolute).or_default().push(index);
            }
        }
        listed_twice.retain(|_, rows| rows.len() > 1);
        let mut segments = Vec::new();
        for (season, members) in &seasons {
            let mut current = Segment {
                season: *season,
                first_position: 0,
                entries: Vec::new(),
                contiguous_from_season_start: true,
                aired: 0,
            };
            for (position, index) in members.iter().enumerate() {
                let pause = position
                    .checked_sub(1)
                    .and_then(|previous| entries[members[previous]].air_day)
                    .zip(entries[*index].air_day)
                    .is_some_and(|(previous, this)| this - previous >= COUR_GAP_DAYS);
                if pause {
                    let contiguous_prefix = current.contiguous_from_season_start;
                    segments.push(std::mem::replace(
                        &mut current,
                        Segment {
                            season: *season,
                            first_position: position,
                            entries: Vec::new(),
                            contiguous_from_season_start: contiguous_prefix,
                            aired: 0,
                        },
                    ));
                }
                current.contiguous_from_season_start &=
                    usize::try_from(entries[*index].episode).ok() == Some(position + 1);
                if current.aired == current.entries.len() && !airs_later(entries[*index], today) {
                    current.aired += 1;
                }
                current.entries.push(*index);
            }
            segments.push(current);
        }
        let absolute_of = |index: Option<&usize>| index.and_then(|index| entries[*index].absolute);
        let mut run_starts = HashSet::new();
        let mut run_ends = HashSet::new();
        for segment in &segments {
            run_starts.extend(absolute_of(segment.entries.first()));
            run_ends.extend(absolute_of(segment.entries.last()));
        }
        for members in seasons.values() {
            let aired = members
                .iter()
                .take_while(|index| !airs_later(entries[**index], today));
            run_ends.extend(absolute_of(aired.last()));
        }
        specials.sort_by_key(|index| (entries[*index].air_day, entries[*index].episode));
        let dated_specials = specials.partition_point(|index| entries[*index].air_day.is_none());
        let dated = &specials[dated_specials..];
        let mut special_shift = HashMap::new();
        let mut episode_like_shift = HashMap::new();
        let mut typical_seconds = HashMap::new();
        for (season, members) in &seasons {
            let typical = typical_runtime(members, &entries);
            typical_seconds.extend(typical.map(|seconds| (*season, seconds)));
            let dates = || members.iter().filter_map(|index| entries[*index].air_day);
            let Some((first, last)) = dates().min().zip(dates().max()) else {
                continue;
            };
            let first_after = |special: &usize| {
                let air = entries[*special].air_day;
                members
                    .iter()
                    .position(|index| entries[*index].air_day >= air)
            };
            let inside = &dated[dated
                .partition_point(|index| entries[*index].air_day <= Some(first))
                ..dated.partition_point(|index| entries[*index].air_day <= Some(last))];
            special_shift.extend(
                inside
                    .first()
                    .and_then(first_after)
                    .map(|position| (*season, position)),
            );
            episode_like_shift.extend(
                inside
                    .iter()
                    .find(|index| may_run_as_long(entries[**index].duration_seconds, typical))
                    .and_then(first_after)
                    .map(|position| (*season, position)),
            );
        }
        let freshness = seasons
            .iter()
            .map(|(season, members)| (*season, freshness(members, &entries, today)))
            .collect();
        let first_season = seasons.keys().next().copied();
        let restart_capacity = segments
            .iter()
            .filter(|segment| Some(segment.season) != first_season || segment.first_position > 0)
            .map(|segment| seasons[&segment.season].len() - segment.first_position)
            .max()
            .unwrap_or(0);
        let longest_season = seasons
            .values()
            .filter_map(|members| members.last())
            .map(|index| entries[*index].episode)
            .max()
            .unwrap_or(0);
        Self {
            entries,
            by_id,
            by_pair,
            by_absolute,
            listed_twice,
            seasons,
            specials,
            special_shift,
            episode_like_shift,
            typical_seconds,
            restart_capacity,
            longest_season,
            segments,
            freshness,
            run_starts,
            run_ends,
            today,
        }
    }

    fn pair(&self, season: u32, episode: u32) -> Option<Slot> {
        self.by_pair.get(&(season, episode)).copied()
    }

    fn may_shift_after_special(&self, index: usize) -> bool {
        self.follows_shift(&self.special_shift, index)
    }

    /// The same, for a run whose files are not known to hold anything but
    /// whole episodes: a short or a film that aired during the season is not
    /// numbered among them.
    fn may_shift_after_episode_like_special(&self, index: usize) -> bool {
        self.follows_shift(&self.episode_like_shift, index)
    }

    fn follows_shift(&self, shifts: &HashMap<u32, usize>, index: usize) -> bool {
        let row = self.entries[index];
        shifts.get(&row.season).is_some_and(|position| {
            self.seasons[&row.season]
                .get(*position)
                .is_some_and(|first_shifted| row.episode >= self.entries[*first_shifted].episode)
        })
    }

    fn unique_absolute(&self, number: u32) -> Option<usize> {
        match self.by_absolute.get(&number) {
            Some(Slot::Unique(index)) => Some(*index),
            _ => None,
        }
    }

    /// Every row of the episode `index` names, when the catalog lists that
    /// episode under more than one season and episode number.
    fn rows_listed_twice(&self, index: usize) -> Option<&[usize]> {
        let entry = self.entries[index];
        if entry.season == 0 {
            return None;
        }
        entry
            .absolute
            .and_then(|absolute| self.listed_twice.get(&absolute))
            .map(Vec::as_slice)
    }

    /// The air-date pauses split at least one season.
    fn has_cours(&self) -> bool {
        self.segments.len() != self.seasons.len()
    }

    fn last_episode_number(&self, season: u32) -> Option<u32> {
        self.seasons
            .get(&season)
            .and_then(|members| members.last())
            .map(|index| self.entries[*index].episode)
    }

    /// Whether `numbers`, read on the catalog's absolute scale, are whole
    /// stretches of it: no hole, the first one opening a season or cour, the
    /// last one closing one or being the last episode a season has aired.
    fn spans_whole_stretches(&self, numbers: &BTreeSet<u32>) -> bool {
        let (Some(first), Some(last)) = (numbers.first(), numbers.last()) else {
            return false;
        };
        usize::try_from(last - first).is_ok_and(|span| span + 1 == numbers.len())
            && self.run_starts.contains(first)
            && self.run_ends.contains(last)
    }

    fn unaired(&self, index: usize) -> bool {
        airs_later(self.entries[index], self.today)
    }

    /// Whether the catalog could simply not list `beyond` more episodes of a
    /// season yet. A season that lists an episode still to air is ahead of the
    /// broadcast, not behind it; one whose last episode aired long enough ago
    /// is finished. Anything the dates cannot prove counts as possibly behind.
    fn may_be_behind(&self, season: u32, beyond: u32) -> bool {
        let (Some(today), Some(freshness)) = (self.today, self.freshness.get(&season)) else {
            return true;
        };
        let last = match freshness {
            Freshness::Ahead => return false,
            Freshness::Unknown => return true,
            Freshness::Ended(last) => *last,
        };
        let lag = i32::try_from(beyond)
            .unwrap_or(i32::MAX)
            .saturating_mul(WEEKLY_CADENCE_DAYS)
            .saturating_add(CATALOG_LAG_SLACK_DAYS);
        today - last < lag
    }

    fn episode_ref(&self, index: usize) -> EpisodeRef {
        let entry = self.entries[index];
        EpisodeRef {
            season: entry.season,
            episode: entry.episode,
            id: entry.id.clone(),
        }
    }
}

// ── per-file working state ────────────────────────────────────────────────

/// The written coordinate one catalog episode is claimed under. Two files
/// claiming an episode under the same coordinate are versions of it; under
/// different coordinates, at most one of them is right.
type ClaimKey<'a> = (Option<&'a str>, Option<u32>, u32);

#[derive(Clone)]
struct Candidate {
    reading: Reading,
    /// (written number, catalog index).
    pairs: Vec<(u32, usize)>,
    evidence: Vec<&'static str>,
    /// Why the reading does not count. `None` when it does.
    dismissed: Option<&'static str>,
}

impl Candidate {
    fn landing(&self) -> Vec<usize> {
        let mut landing = self
            .pairs
            .iter()
            .map(|(_, index)| *index)
            .collect::<Vec<_>>();
        landing.sort_unstable();
        landing.dedup();
        landing
    }

    fn dismiss(&mut self, reason: &'static str) {
        if self.dismissed.is_none() {
            self.dismissed = Some(reason);
        }
    }
}

struct FileState<'a> {
    file: &'a FolderFileEvidence,
    token: Option<u32>,
    token_from_folder: bool,
    numbers: Vec<u32>,
    /// Refused before any reading was tried.
    screened: Option<&'static str>,
    bridge_unplaceable: bool,
    catalog_repeated: bool,
    direct: Option<Candidate>,
    inferred: Vec<Candidate>,
}

impl<'a> FileState<'a> {
    fn new(file: &'a FolderFileEvidence) -> Self {
        let mut numbers = if file.episodes.is_empty() {
            file.absolutes.clone()
        } else {
            file.episodes.clone()
        };
        numbers.sort_unstable();
        numbers.dedup();
        let token = file.season.or(file.folder_season);
        let screened = match file.kind {
            FolderFileKind::Extra => Some(refusal::EXTRA_NOT_EPISODE),
            FolderFileKind::Pack => Some(refusal::PACK_NOT_A_FILE),
            FolderFileKind::Episode | FolderFileKind::Special if numbers.is_empty() => {
                Some(refusal::NO_EPISODE_NUMBER)
            }
            FolderFileKind::Episode | FolderFileKind::Special => None,
        };
        Self {
            file,
            token,
            token_from_folder: file.season.is_none() && file.folder_season.is_some(),
            numbers,
            screened: screened.or_else(|| {
                if file.names_doubt.is_some() {
                    file.names_doubt
                } else if file
                    .season
                    .zip(file.folder_season)
                    .is_some_and(|(file, folder)| file != folder && file != 0)
                {
                    Some(refusal::READINGS_DISAGREE)
                } else {
                    None
                }
            }),
            bridge_unplaceable: false,
            catalog_repeated: false,
            direct: None,
            inferred: Vec::new(),
        }
    }

    fn title_key(&self) -> Option<&'a str> {
        self.file.title_key.as_deref()
    }

    fn claim_key(&self, number: u32) -> ClaimKey<'a> {
        (self.title_key(), self.token, number)
    }

    /// A special the name does not place in season zero: `OVA 2`, `Special 1`.
    fn is_loose_special(&self) -> bool {
        self.file.kind == FolderFileKind::Special && self.file.season != Some(0)
    }
}

type BlockKey<'a> = (Option<&'a str>, Option<u32>);

// ── entry point ───────────────────────────────────────────────────────────

/// Propose the whole file-to-episode map of one folder.
pub fn propose_folder_episode_map(input: &FolderEpisodeMapInput) -> FolderEpisodeMap {
    let catalog = Catalog::build(&input.catalog, input.today);
    let mut files = input.files.iter().collect::<Vec<_>>();
    files.sort();
    let mut states = files.into_iter().map(FileState::new).collect::<Vec<_>>();

    screen_titles(&mut states);
    for state in &mut states {
        if state.screened.is_none() {
            read_directly(&catalog, state);
        }
    }

    // Blocks: a title and the season its files write. Season zero is read
    // literally and never as a block; files that write no season form one.
    let mut blocks = BTreeMap::<BlockKey<'_>, Vec<usize>>::new();
    for (index, state) in states.iter().enumerate() {
        if state.screened.is_none() && !state.bridge_unplaceable && state.token != Some(0) {
            blocks
                .entry((state.title_key(), state.token))
                .or_default()
                .push(index);
        }
    }

    // Direct readings are weighed first: a reading dismissed here holds no
    // episode against the readings that follow. They are weighed one
    // directory at a time, because a release keeps its files together and the
    // run one release writes says nothing about the numbers of another.
    let beside_a_special = states
        .iter()
        .filter(|state| state.is_loose_special())
        .map(|state| directory(&state.file.key))
        .collect::<HashSet<_>>();
    for ((_, token), members) in &blocks {
        let mut directories = BTreeMap::<&str, Vec<usize>>::new();
        for member in members {
            let file = states[*member].file;
            directories
                .entry(directory(&file.key))
                .or_default()
                .push(*member);
        }
        for (directory, run) in &directories {
            let whole = if beside_a_special.contains(directory) {
                HashSet::new()
            } else {
                files_of_a_whole_season(&catalog, *token, run, &states)
            };
            weigh_shifted_numbers(&catalog, run, &whole, &mut states);
            if token.is_none() {
                let numbers = block_numbers(run, &states);
                weigh_seasonless_block(&catalog, run, &numbers, &mut states);
            }
        }
    }

    let held = held_claims(&states);
    let tilings = plan_tilings(&catalog, &blocks, &states);
    for ((title_key, token), members) in &blocks {
        let numbers = block_numbers(members, &states);
        if let Some(season) = *token {
            read_block_as_cour(&catalog, season, members, &numbers, &held, &mut states);
            if let Some(plan) = tilings.get(&(*title_key, *token)) {
                read_block_as_tiling(&catalog, *plan, members, &held, &mut states);
            }
        }
        read_block_past_season(&catalog, *token, members, &numbers, &held, &mut states);
        if let Some(season) = *token {
            read_block_as_absolute(&catalog, season, members, &numbers, &held, &mut states);
        }
    }

    let mut decisions = states
        .iter()
        .map(|state| decide(&catalog, state))
        .collect::<Vec<_>>();
    resolve_collisions(&states, &mut decisions);
    summarize(&catalog, &states, &blocks, decisions)
}

/// The directory part of a file's key.
fn directory(key: &str) -> &str {
    key.rfind(['/', '\\']).map_or("", |cut| &key[..cut])
}

/// The numbers a block writes. A special numbered in the run (`13 (OVA)`) is
/// no episode thirteen: it counts only as a number past the season's end.
fn block_numbers(members: &[usize], states: &[FileState<'_>]) -> BTreeSet<u32> {
    members
        .iter()
        .filter(|index| !states[**index].is_loose_special())
        .flat_map(|index| states[*index].numbers.iter().copied())
        .collect()
}

// ── screening ─────────────────────────────────────────────────────────────

/// A file is only ever placed under a name the catalog title is known by: a
/// sequel, a spin-off or another series numbers its own episodes from one
/// under its own name, and nothing in a number tells them apart. A folder
/// that carries several titles is not one series; when one of them is a
/// known name the others are intruders, and when none is, nothing says which
/// files belong. A name that carries no title at all is left to the folder.
fn screen_titles(states: &mut [FileState<'_>]) {
    let titles = states
        .iter()
        .filter(|state| state.screened.is_none())
        .filter_map(|state| state.title_key())
        .collect::<BTreeSet<_>>();
    let any_known = states
        .iter()
        .any(|state| state.screened.is_none() && state.file.names_catalog_title);
    for state in states.iter_mut() {
        if state.screened.is_some() || state.title_key().is_none() {
            continue;
        }
        if titles.len() > 1 && !any_known {
            state.screened = Some(refusal::MIXED_TITLES);
        } else if !state.file.names_catalog_title {
            state.screened = Some(if titles.len() > 1 {
                refusal::FOREIGN_TITLE
            } else {
                refusal::NAME_NOT_KNOWN
            });
        }
    }
}

// ── direct readings ───────────────────────────────────────────────────────

fn read_directly(catalog: &Catalog<'_>, state: &mut FileState<'_>) {
    let bridge = match &state.file.bridge {
        BridgeReading::Silent => None,
        BridgeReading::Unplaceable => {
            state.bridge_unplaceable = true;
            None
        }
        BridgeReading::Resolved(ids) => {
            let indexes = ids
                .iter()
                .map(|id| match catalog.by_id.get(id.as_str()) {
                    Some(Slot::Unique(index)) => Some(*index),
                    _ => None,
                })
                .collect::<Option<Vec<_>>>();
            match indexes {
                Some(indexes)
                    if indexes.len() == state.numbers.len()
                        && indexes.iter().copied().collect::<HashSet<_>>().len()
                            == indexes.len() =>
                {
                    if indexes.iter().any(|index| {
                        let row = catalog.entries[*index];
                        catalog.pair(row.season, row.episode) != Some(Slot::Unique(*index))
                    }) {
                        state.screened = Some(refusal::CATALOG_NUMBER_REPEATED);
                        return;
                    }
                    Some(Candidate {
                        reading: Reading::Bridge,
                        pairs: state.numbers.iter().copied().zip(indexes).collect(),
                        evidence: vec![evidence::BRIDGE_TRANSLATED],
                        dismissed: None,
                    })
                }
                _ => {
                    state.bridge_unplaceable = true;
                    None
                }
            }
        }
    };
    if state.is_loose_special() && bridge.is_some() {
        state.screened = Some(refusal::SPECIAL_UNPLACED);
        return;
    }

    let written = if state.is_loose_special() {
        // `OVA 2` names the second OVA, not the catalog's second special. The
        // season-zero entry with that number is offered, never decided on.
        let pairs = state
            .numbers
            .iter()
            .map(|number| match catalog.pair(0, *number) {
                Some(Slot::Unique(index)) => Some((*number, index)),
                _ => None,
            })
            .collect::<Option<Vec<_>>>();
        if let Some(pairs) = pairs {
            state.inferred.push(Candidate {
                reading: Reading::SpecialLiteral,
                pairs,
                evidence: Vec::new(),
                dismissed: Some(refusal::SPECIAL_UNPLACED),
            });
        }
        None
    } else {
        let mut repeated = false;
        let pairs = state
            .numbers
            .iter()
            .map(|number| {
                let slot = match state.token {
                    Some(season) => catalog.pair(season, *number),
                    None => catalog.by_absolute.get(number).copied(),
                };
                match slot {
                    Some(Slot::Unique(index)) => Some((*number, index)),
                    Some(Slot::Repeated) => {
                        repeated = true;
                        None
                    }
                    None => None,
                }
            })
            .collect::<Option<Vec<_>>>();
        state.catalog_repeated = repeated;
        pairs.map(|pairs| {
            let (reading, mut evidence) = match state.token {
                Some(0) => (
                    Reading::SpecialLiteral,
                    vec![evidence::SPECIAL_SEASON_WRITTEN],
                ),
                Some(_) => (Reading::Literal, vec![evidence::LITERAL_IN_CATALOG]),
                None => (Reading::Absolute, vec![evidence::ABSOLUTE_IN_CATALOG]),
            };
            if state.token_from_folder {
                evidence.push(evidence::SEASON_FROM_FOLDER);
            }
            Candidate {
                reading,
                pairs,
                evidence,
                dismissed: None,
            }
        })
    };

    if bridge.is_none()
        && state.token_from_folder
        && !state.is_loose_special()
        && let Some(written) = &written
    {
        let absolute = state
            .numbers
            .iter()
            .map(|number| {
                catalog
                    .unique_absolute(*number)
                    .map(|index| (*number, index))
            })
            .collect::<Option<Vec<_>>>();
        if let Some(pairs) = absolute
            && pairs != written.pairs
            && timing_contradiction(catalog, state.file, &pairs).is_none()
        {
            state.inferred.push(Candidate {
                reading: Reading::Absolute,
                pairs,
                evidence: vec![evidence::ABSOLUTE_IN_CATALOG],
                dismissed: None,
            });
        }
    }

    let mut direct = match (bridge, written) {
        (Some(bridge), Some(mut written)) => {
            if written.landing() != bridge.landing() {
                written.dismissed = Some(refusal::OVERRULED_BY_BRIDGE);
                state.inferred.push(written);
            }
            Some(bridge)
        }
        (bridge, written) => bridge.or(written),
    };
    if let Some(candidate) = direct.as_mut()
        && let Some(reason) = timing_contradiction(catalog, state.file, &candidate.pairs)
    {
        candidate.dismiss(reason);
    }
    state.direct = direct;
}

/// How many files write each number, when they show that they count the
/// catalog's season as it is written: together they hold every number the
/// season has and no other. A release that also numbered a special in its
/// sequence would hold one more; a loose special beside it is that one more,
/// and the caller asks nothing then. Empty when they show no such thing.
///
/// Only for a season that has finished airing. While it airs, a group one
/// episode behind that counted a special writes exactly the numbers aired.
fn whole_season_numbers(
    catalog: &Catalog<'_>,
    token: Option<u32>,
    files: &[usize],
    states: &[FileState<'_>],
) -> HashMap<u32, usize> {
    let only_season = (catalog.seasons.len() == 1)
        .then(|| catalog.seasons.keys().next().copied())
        .flatten();
    let mut written = HashMap::<u32, usize>::new();
    let Some(members) = token
        .or(only_season)
        .and_then(|season| catalog.seasons.get(&season))
    else {
        return written;
    };
    for member in files {
        for number in &states[*member].numbers {
            *written.entry(*number).or_default() += 1;
        }
    }
    // The size settles most directories without reading the season.
    let whole = members.len() >= SHORTEST_WHOLE_SEASON
        && written.len() == members.len()
        && members.iter().all(|index| {
            let entry = catalog.entries[*index];
            let number = match token {
                Some(_) => Some(entry.episode),
                None => entry.absolute,
            };
            let unique = match token {
                Some(season) => catalog.pair(season, entry.episode) == Some(Slot::Unique(*index)),
                None => {
                    number.is_some_and(|number| catalog.unique_absolute(number) == Some(*index))
                }
            };
            let aired = entry
                .air_day
                .zip(catalog.today)
                .is_some_and(|(air, today)| air <= today);
            unique && aired && number.is_some_and(|number| written.contains_key(&number))
        });
    if !whole {
        written.clear();
    }
    written
}

/// The files of a directory whose numbers its whole season vouches for.
///
/// A file that writes its season beside the number follows the directory. A
/// lone number is how a group writes its own count, so when a second file
/// carries it too either may come from a release that did count the special:
/// it is vouched for only when every number is written as often, or when the
/// file's own release is whole by itself.
fn files_of_a_whole_season(
    catalog: &Catalog<'_>,
    token: Option<u32>,
    run: &[usize],
    states: &[FileState<'_>],
) -> HashSet<usize> {
    let vouched = |files: &[usize]| {
        let written = whole_season_numbers(catalog, token, files, states);
        let mut counts = written.values();
        let first = counts.next();
        let even = counts.all(|count| Some(count) == first);
        files
            .iter()
            .copied()
            .filter(|member| {
                let state = &states[*member];
                let names_season = state.file.season.is_some();
                state.numbers.iter().all(|number| {
                    written
                        .get(number)
                        .is_some_and(|count| names_season || even || *count == 1)
                })
            })
            .collect::<Vec<_>>()
    };
    let mut proven = vouched(run).into_iter().collect::<HashSet<_>>();
    if proven.len() < run.len() {
        let mut releases = BTreeMap::<&str, Vec<usize>>::new();
        for member in run {
            releases
                .entry(&states[*member].file.variant)
                .or_default()
                .push(*member);
        }
        proven.extend(releases.values().flat_map(|files| vouched(files)));
    }
    proven
}

/// Two doubts a directory settles by holding its whole season: that a special
/// aired mid-season shifted the numbers after it, and that the numbers in a
/// season folder count from the start of the series.
fn weigh_shifted_numbers(
    catalog: &Catalog<'_>,
    run: &[usize],
    whole: &HashSet<usize>,
    states: &mut [FileState<'_>],
) {
    // A short or a film among the files may be the special, numbered, and so
    // may whatever pushed a number past the season.
    let only_episodes = run.iter().all(|member| {
        let state = &states[*member];
        state.direct.as_ref().is_some_and(|direct| {
            let landing = direct.pairs.iter().map(|(_, index)| *index);
            let landing = landing.collect::<Vec<_>>();
            duration_agrees(catalog, state.file, &landing).unwrap_or_else(|| {
                let each = u32::try_from(landing.len())
                    .ok()
                    .and_then(|count| state.file.duration_seconds?.checked_div(count));
                landing.iter().all(|index| {
                    let season = catalog.entries[*index].season;
                    may_run_as_long(each, catalog.typical_seconds.get(&season).copied())
                })
            })
        })
    });
    for member in run {
        let state = &mut states[*member];
        let Some(direct) = state
            .direct
            .as_mut()
            .filter(|direct| matches!(direct.reading, Reading::Literal | Reading::Absolute))
        else {
            continue;
        };
        let may_shift = direct.pairs.iter().any(|(_, index)| {
            if only_episodes {
                catalog.may_shift_after_episode_like_special(*index)
            } else {
                catalog.may_shift_after_special(*index)
            }
        });
        let counts_the_series = state
            .inferred
            .iter_mut()
            .filter(|candidate| candidate.reading == Reading::Absolute);
        if whole.contains(member) {
            let mut settled = may_shift;
            for candidate in counts_the_series {
                candidate.dismiss(refusal::READING_UNCORROBORATED);
                settled = true;
            }
            if settled {
                direct.evidence.push(evidence::BLOCK_FILLS_SEASON);
            }
        } else if may_shift {
            direct.dismiss(refusal::SPECIAL_MAY_SHIFT_NUMBERS);
        }
    }
}

/// Numbers written without a season count on the catalog's absolute scale
/// only when the directory's numbers show it, wherever the catalog has more
/// than one season or cour. A release of a later season or cour under a bare
/// number restarts at one, so numbers that all fit between the start of a
/// later season or cour and that season's end read both ways. And a sequel,
/// a remake or a spin-off filed under the same name counts its own episodes,
/// which nothing ties to this catalog unless the run is whole: no hole, from
/// where a season or cour begins to where one ends. One doubt dismisses the
/// absolute reading for the whole directory.
fn weigh_seasonless_block(
    catalog: &Catalog<'_>,
    members: &[usize],
    numbers: &BTreeSet<u32>,
    states: &mut [FileState<'_>],
) {
    let capacity = catalog.restart_capacity;
    if capacity == 0 {
        return;
    }
    let reaches_past = numbers
        .last()
        .and_then(|highest| usize::try_from(*highest).ok())
        .is_some_and(|highest| highest > capacity);
    let doubt = if !reaches_past {
        Some(refusal::BARE_NUMBER_MAY_RESTART)
    } else if !catalog.spans_whole_stretches(numbers) {
        Some(refusal::BARE_NUMBERS_NOT_WHOLE_RUN)
    } else {
        None
    };
    for member in members {
        let Some(direct) = states[*member]
            .direct
            .as_mut()
            .filter(|direct| direct.reading == Reading::Absolute)
        else {
            continue;
        };
        match doubt {
            Some(reason) => direct.dismiss(reason),
            None => direct.evidence.extend([
                evidence::BLOCK_TOO_LONG_TO_RESTART,
                evidence::BLOCK_SPANS_WHOLE_STRETCHES,
            ]),
        }
    }
}

/// A file cannot hold an episode that has not aired, nor one that aired after
/// the file was released.
fn timing_contradiction(
    catalog: &Catalog<'_>,
    file: &FolderFileEvidence,
    pairs: &[(u32, usize)],
) -> Option<&'static str> {
    if pairs.iter().any(|(_, index)| catalog.unaired(*index)) {
        return Some(refusal::EPISODE_NOT_AIRED);
    }
    let dated = file.dated?;
    pairs
        .iter()
        .any(|(_, index)| {
            catalog.entries[*index]
                .air_day
                .is_some_and(|air| air > dated + AIR_TOLERANCE_DAYS)
        })
        .then_some(refusal::DATED_BEFORE_AIRING)
}

/// Whether a file's known duration can be the episodes' own. `None` when
/// either side is unknown or the catalog only holds a placeholder.
fn duration_agrees(
    catalog: &Catalog<'_>,
    file: &FolderFileEvidence,
    landing: &[usize],
) -> Option<bool> {
    let file_seconds = u64::from(file.duration_seconds.filter(|seconds| *seconds > 0)?);
    let mut catalog_seconds = 0u64;
    for index in landing {
        let seconds = catalog.entries[*index]
            .duration_seconds
            .filter(|seconds| *seconds >= DURATION_FLOOR_SECONDS)?;
        catalog_seconds += u64::from(seconds);
    }
    if catalog_seconds == 0 {
        return None;
    }
    Some(is_episode_length(file_seconds, catalog_seconds))
}

/// Every episode a direct reading holds, and under which written coordinates.
fn held_claims<'a>(states: &[FileState<'a>]) -> HashMap<usize, BTreeSet<ClaimKey<'a>>> {
    let mut held = HashMap::<usize, BTreeSet<ClaimKey<'a>>>::new();
    for state in states {
        let Some(direct) = state.direct.as_ref().filter(|c| c.dismissed.is_none()) else {
            continue;
        };
        for (number, index) in &direct.pairs {
            held.entry(*index)
                .or_default()
                .insert(state.claim_key(*number));
        }
    }
    held
}

/// The first thing that contradicts an inferred reading of one file.
fn inferred_contradiction<'a>(
    catalog: &Catalog<'_>,
    state: &FileState<'a>,
    pairs: &[(u32, usize)],
    held: &HashMap<usize, BTreeSet<ClaimKey<'a>>>,
) -> Option<&'static str> {
    if state.is_loose_special()
        && pairs
            .iter()
            .any(|(_, index)| catalog.entries[*index].season != 0)
    {
        return Some(refusal::SPECIAL_UNPLACED);
    }
    let taken = pairs.iter().any(|(number, index)| {
        held.get(index)
            .is_some_and(|keys| keys.iter().any(|key| *key != state.claim_key(*number)))
    });
    if taken {
        return Some(refusal::EPISODE_ALREADY_HELD);
    }
    if let Some(reason) = timing_contradiction(catalog, state.file, pairs) {
        return Some(reason);
    }
    if pairs
        .iter()
        .any(|(_, index)| catalog.may_shift_after_special(*index))
    {
        return Some(refusal::SPECIAL_MAY_SHIFT_NUMBERS);
    }
    let landing = pairs.iter().map(|(_, index)| *index).collect::<Vec<_>>();
    (duration_agrees(catalog, state.file, &landing) == Some(false))
        .then_some(refusal::DURATION_MISMATCH)
}

fn is_run_from_one(numbers: &BTreeSet<u32>, length: usize) -> bool {
    length > 0
        && numbers.len() == length
        && numbers.first() == Some(&1)
        && numbers.last().copied() == u32::try_from(length).ok()
}

// ── inferred readings ─────────────────────────────────────────────────────

/// The written season as the nth stretch of the catalog between air-date
/// pauses. Counts only when the block holds exactly the aired episodes of
/// that stretch; one contradiction anywhere dismisses it for the whole block.
fn read_block_as_cour<'a>(
    catalog: &Catalog<'_>,
    season: u32,
    members: &[usize],
    numbers: &BTreeSet<u32>,
    held: &HashMap<usize, BTreeSet<ClaimKey<'a>>>,
    states: &mut [FileState<'a>],
) {
    if !catalog.has_cours() {
        return;
    }
    let Some(segment) = usize::try_from(season)
        .ok()
        .and_then(|season| season.checked_sub(1))
        .and_then(|position| catalog.segments.get(position))
    else {
        return;
    };
    if segment.season == season && segment.first_position == 0 {
        // The opening stretch of the season the block already names: the
        // literal reading, on a shorter range.
        return;
    }
    let fills = segment.contiguous_from_season_start && is_run_from_one(numbers, segment.aired);
    let season_absent = !catalog.seasons.contains_key(&season);

    let mut candidates = Vec::with_capacity(members.len());
    for member in members {
        let state = &states[*member];
        if state.is_loose_special() {
            candidates.push(None);
            continue;
        }
        let pairs = state
            .numbers
            .iter()
            .map(|number| {
                usize::try_from(*number)
                    .ok()
                    .and_then(|number| number.checked_sub(1))
                    .and_then(|position| segment.entries.get(position))
                    .map(|index| (*number, *index))
            })
            .collect::<Option<Vec<_>>>();
        candidates.push(pairs);
    }
    let contradiction = if fills {
        members.iter().zip(&candidates).find_map(|(member, pairs)| {
            inferred_contradiction(catalog, &states[*member], pairs.as_deref()?, held)
        })
    } else {
        Some(refusal::READING_UNCORROBORATED)
    };
    for (member, pairs) in members.iter().zip(candidates) {
        let Some(pairs) = pairs else {
            continue;
        };
        let mut evidence = vec![evidence::AIR_GAP_SEGMENT];
        if fills {
            evidence.push(evidence::BLOCK_FILLS_SEGMENT);
        }
        if season_absent {
            evidence.push(evidence::SEASON_ABSENT_FROM_CATALOG);
        }
        states[*member].inferred.push(Candidate {
            reading: Reading::Cour,
            pairs,
            evidence,
            dismissed: contradiction,
        });
    }
}

/// Blocks that, laid end to end in season order, add up to exactly one
/// catalog season: `S01E01-12` and `S02E01-12` over a season of twenty-four.
/// Returns, per block after the first, the season it lands in and the offset.
fn plan_tilings<'a>(
    catalog: &Catalog<'_>,
    blocks: &BTreeMap<BlockKey<'a>, Vec<usize>>,
    states: &[FileState<'a>],
) -> HashMap<BlockKey<'a>, (u32, usize)> {
    let mut by_title = BTreeMap::<Option<&str>, Vec<(u32, &Vec<usize>)>>::new();
    for ((title_key, token), members) in blocks {
        let Some(season) = token else {
            continue;
        };
        by_title
            .entry(*title_key)
            .or_default()
            .push((*season, members));
    }
    let mut plans = HashMap::new();
    for (title_key, title_blocks) in by_title {
        if title_blocks.len() < 2 {
            continue;
        }
        let base = title_blocks[0].0;
        let Some(season_members) = catalog.seasons.get(&base) else {
            continue;
        };
        let consecutive = title_blocks
            .iter()
            .zip(base..)
            .all(|((season, _), expected)| *season == expected);
        let numbered_from_one = season_members
            .iter()
            .zip(1u32..)
            .all(|(index, expected)| catalog.entries[*index].episode == expected);
        let aired = season_members
            .iter()
            .take_while(|index| !catalog.unaired(**index))
            .count();
        if !consecutive || !numbered_from_one {
            continue;
        }
        let mut offsets = Vec::with_capacity(title_blocks.len());
        let mut total = 0usize;
        let mut complete = true;
        for (_, members) in &title_blocks {
            let numbers = block_numbers(members, states);
            if !is_run_from_one(&numbers, numbers.len()) {
                complete = false;
                break;
            }
            offsets.push(total);
            total += numbers.len();
        }
        if !complete || total != aired {
            continue;
        }
        for ((season, _), offset) in title_blocks.iter().zip(offsets).skip(1) {
            plans.insert((title_key, Some(*season)), (base, offset));
        }
    }
    plans
}

fn read_block_as_tiling<'a>(
    catalog: &Catalog<'_>,
    (base, offset): (u32, usize),
    members: &[usize],
    held: &HashMap<usize, BTreeSet<ClaimKey<'a>>>,
    states: &mut [FileState<'a>],
) {
    let Some(season_members) = catalog.seasons.get(&base) else {
        return;
    };
    let mut candidates = Vec::with_capacity(members.len());
    for member in members {
        if states[*member].is_loose_special() {
            candidates.push(None);
            continue;
        }
        let pairs = states[*member]
            .numbers
            .iter()
            .map(|number| {
                usize::try_from(*number)
                    .ok()
                    .and_then(|number| number.checked_sub(1))
                    .and_then(|position| season_members.get(offset + position))
                    .map(|index| (*number, *index))
            })
            .collect::<Option<Vec<_>>>();
        candidates.push(pairs);
    }
    let contradiction = members.iter().zip(&candidates).find_map(|(member, pairs)| {
        inferred_contradiction(catalog, &states[*member], pairs.as_deref()?, held)
    });
    for (member, pairs) in members.iter().zip(candidates) {
        let Some(pairs) = pairs else {
            continue;
        };
        states[*member].inferred.push(Candidate {
            reading: Reading::Tiling,
            pairs,
            evidence: vec![evidence::BLOCKS_TILE_SEASON],
            dismissed: contradiction,
        });
    }
}

/// Files numbered past the end of the season they name. A block that writes
/// no season counts in absolute numbers, and its season is the catalog's last.
///
/// When the block holds the whole season and the files past it are exactly as
/// many as the specials that aired between that season and the next, they are
/// those specials, in air order. A special that aired mid-season is the other
/// way a folder ends up one file long: the group numbered it in sequence, and
/// every number after it is shifted. The names cannot tell the two apart, so
/// the numbers after such a special are not placed at all.
fn read_block_past_season<'a>(
    catalog: &Catalog<'_>,
    token: Option<u32>,
    members: &[usize],
    numbers: &BTreeSet<u32>,
    held: &HashMap<usize, BTreeSet<ClaimKey<'a>>>,
    states: &mut [FileState<'a>],
) {
    let Some(season) = token.or_else(|| catalog.seasons.keys().next_back().copied()) else {
        return;
    };
    let Some(season_members) = catalog.seasons.get(&season) else {
        return;
    };
    // The number a file of this block would write for a catalog episode.
    let written = |index: usize| match token {
        Some(_) => Some(catalog.entries[index].episode),
        None => catalog.entries[index].absolute,
    };
    let Some(season_numbers) = season_members
        .iter()
        .map(|index| written(*index))
        .collect::<Option<Vec<_>>>()
    else {
        return;
    };
    let Some(last_number) = season_numbers.iter().copied().max() else {
        return;
    };
    let overflow = members
        .iter()
        .flat_map(|member| states[*member].numbers.iter().copied())
        .filter(|number| *number > last_number)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    if overflow.is_empty() {
        return;
    }
    let last_air = season_members
        .iter()
        .filter_map(|index| catalog.entries[*index].air_day)
        .max();
    let dates_complete = season_members
        .iter()
        .all(|index| catalog.entries[*index].air_day.is_some());
    let shift_after = catalog.special_shift.get(&season);

    let next_first_air = catalog
        .seasons
        .range(season.saturating_add(1)..)
        .next()
        .map(|(_, next)| {
            next.iter()
                .filter_map(|index| catalog.entries[*index].air_day)
                .min()
        });
    let eligible = match (last_air, next_first_air) {
        // A later season with no air dates leaves the window unknown.
        (Some(_), Some(None)) | (None, _) => &[][..],
        (Some(last), next) => {
            let start = catalog
                .specials
                .partition_point(|index| catalog.entries[*index].air_day <= Some(last));
            let tail = &catalog.specials[start..];
            let count = next.flatten().map_or(tail.len(), |next_air| {
                tail.partition_point(|index| catalog.entries[*index].air_day < Some(next_air))
            });
            &tail[..count]
        }
    };

    let contiguous = overflow
        .iter()
        .zip(last_number.saturating_add(1)..)
        .all(|(number, expected)| *number == expected);
    let fills = season_numbers.iter().all(|number| numbers.contains(number));
    let beyond = u32::try_from(overflow.len()).unwrap_or(u32::MAX);
    let block_reason = if catalog.may_be_behind(season, beyond) {
        Some(refusal::CATALOG_MAY_BE_BEHIND)
    } else if shift_after.is_some() {
        Some(refusal::SPECIAL_MAY_SHIFT_NUMBERS)
    } else if !(dates_complete && contiguous && fills && eligible.len() == overflow.len()) {
        Some(refusal::EXTRA_EPISODE_UNPLACED)
    } else {
        None
    };

    let mut candidates = Vec::new();
    for member in members {
        let state = &states[*member];
        if state.numbers.iter().any(|number| *number <= last_number) {
            continue;
        }
        let pairs = state
            .numbers
            .iter()
            .map(|number| {
                overflow
                    .binary_search(number)
                    .ok()
                    .and_then(|position| eligible.get(position))
                    .map(|index| (*number, *index))
            })
            .collect::<Option<Vec<_>>>()
            .filter(|_| contiguous);
        candidates.push((*member, pairs));
    }
    let contradiction = block_reason.or_else(|| {
        candidates.iter().find_map(|(member, pairs)| {
            inferred_contradiction(catalog, &states[*member], pairs.as_deref()?, held)
        })
    });
    for (member, pairs) in candidates {
        let state = &mut states[member];
        let Some(pairs) = pairs else {
            // Nothing to offer as an alternative, but the refusal still has
            // to say what stood in the way.
            if block_reason.is_some() {
                state.inferred.push(Candidate {
                    reading: Reading::OverflowSpecial,
                    pairs: Vec::new(),
                    evidence: Vec::new(),
                    dismissed: block_reason,
                });
            }
            continue;
        };
        let landing = pairs.iter().map(|(_, index)| *index).collect::<Vec<_>>();
        let mut evidence = vec![
            evidence::NUMBER_BEYOND_SEASON,
            evidence::BLOCK_FILLS_SEASON,
            evidence::OVERFLOW_MATCHES_SPECIALS,
        ];
        if duration_agrees(catalog, state.file, &landing) == Some(true) {
            evidence.push(evidence::DURATION_COMPATIBLE);
        }
        state.inferred.push(Candidate {
            reading: Reading::OverflowSpecial,
            pairs,
            evidence: if contradiction.is_none() {
                evidence
            } else {
                Vec::new()
            },
            dismissed: contradiction,
        });
    }
}

/// A number under a season label read as the catalog's absolute number.
///
/// Only for files no direct reading landed. It counts in two cases. Either the
/// number is larger than every season, so it cannot be an index within one,
/// and it lands in the season the name writes (or in the last one, when the
/// name writes a season past the catalog's). Or the block is labelled season
/// one, counts from one without a gap, and ends exactly on a season's last
/// episode: a release that numbers straight through seasons the catalog
/// splits.
fn read_block_as_absolute<'a>(
    catalog: &Catalog<'_>,
    season: u32,
    members: &[usize],
    numbers: &BTreeSet<u32>,
    held: &HashMap<usize, BTreeSet<ClaimKey<'a>>>,
    states: &mut [FileState<'a>],
) {
    let longest = catalog.longest_season;
    let last_season = catalog.seasons.keys().next_back().copied();
    let season_last_number = catalog.last_episode_number(season);

    // The block runs 1..=K and K closes a later season, with every number on
    // the way an absolute the catalog holds and season one read the same way
    // by both numberings.
    let runs_through = season == 1
        && is_run_from_one(numbers, numbers.len())
        && numbers.last().is_some_and(|last| {
            catalog.unique_absolute(*last).is_some_and(|index| {
                let entry = catalog.entries[index];
                entry.season > 1 && catalog.last_episode_number(entry.season) == Some(entry.episode)
            })
        })
        && numbers.iter().all(|number| {
            catalog.unique_absolute(*number).is_some_and(|index| {
                let entry = catalog.entries[index];
                entry.season != 1 || entry.episode == *number
            })
        });

    for member in members {
        let state = &states[*member];
        if state.direct.is_some() || state.is_loose_special() {
            continue;
        }
        let Some(pairs) = state
            .numbers
            .iter()
            .map(|number| {
                catalog
                    .unique_absolute(*number)
                    .map(|index| (*number, index))
            })
            .collect::<Option<Vec<_>>>()
        else {
            continue;
        };
        let lands_in = |target: u32| {
            pairs
                .iter()
                .all(|(_, index)| catalog.entries[*index].season == target)
        };
        let beyond_every_season = state.numbers.iter().all(|number| *number > longest);
        let literal_missed = match season_last_number {
            None => evidence::SEASON_ABSENT_FROM_CATALOG,
            Some(_) => evidence::NUMBER_BEYOND_SEASON,
        };
        let mut evidence = vec![literal_missed];
        let mut dismissed = None;
        if runs_through {
            evidence.push(evidence::BLOCK_RUNS_THROUGH_SEASONS);
        } else if beyond_every_season && season_last_number.is_some() && lands_in(season) {
            evidence.push(evidence::ABSOLUTE_BEYOND_EVERY_SEASON);
            evidence.push(evidence::ABSOLUTE_IN_WRITTEN_SEASON);
            let beyond = state
                .numbers
                .last()
                .copied()
                .unwrap_or(0)
                .saturating_sub(season_last_number.unwrap_or(0));
            if catalog.may_be_behind(season, beyond) {
                dismissed = Some(refusal::CATALOG_MAY_BE_BEHIND);
            }
        } else if beyond_every_season
            && season_last_number.is_none()
            && last_season.is_some_and(|last| season > last && lands_in(last))
        {
            evidence.push(evidence::ABSOLUTE_BEYOND_EVERY_SEASON);
            evidence.push(evidence::ABSOLUTE_IN_LATEST_SEASON);
        } else {
            dismissed = Some(refusal::READING_UNCORROBORATED);
        }
        let dismissed = dismissed.or_else(|| inferred_contradiction(catalog, state, &pairs, held));
        states[*member].inferred.push(Candidate {
            reading: Reading::Absolute,
            pairs,
            evidence: if dismissed.is_none() {
                evidence
            } else {
                Vec::new()
            },
            dismissed,
        });
    }
}

// ── decision ──────────────────────────────────────────────────────────────

struct Decision {
    /// The placement, when there is one.
    placed: Option<Candidate>,
    evidence: Vec<&'static str>,
    alternatives: Vec<Candidate>,
    refusal: Option<&'static str>,
    /// Whether the placement rests on a direct reading.
    direct: bool,
}

/// Which dismissal names a refusal when several readings were dismissed: the
/// one that says most about what would have to change.
fn dismissal_rank(reason: &'static str) -> usize {
    [
        refusal::EPISODE_LISTED_TWICE,
        refusal::CATALOG_MAY_BE_BEHIND,
        refusal::SPECIAL_MAY_SHIFT_NUMBERS,
        refusal::EPISODE_ALREADY_HELD,
        refusal::EPISODE_NOT_AIRED,
        refusal::DATED_BEFORE_AIRING,
        refusal::DURATION_MISMATCH,
        refusal::SPECIAL_UNPLACED,
        refusal::BARE_NUMBER_MAY_RESTART,
        refusal::BARE_NUMBERS_NOT_WHOLE_RUN,
        refusal::READING_UNCORROBORATED,
        refusal::EXTRA_EPISODE_UNPLACED,
    ]
    .iter()
    .position(|known| *known == reason)
    .unwrap_or(usize::MAX)
}

fn decide(catalog: &Catalog<'_>, state: &FileState<'_>) -> Decision {
    let refused = |reason, alternatives| Decision {
        placed: None,
        evidence: Vec::new(),
        alternatives,
        refusal: Some(reason),
        direct: false,
    };
    if let Some(reason) = state.screened {
        return refused(reason, Vec::new());
    }
    let mut candidates = state
        .direct
        .iter()
        .chain(&state.inferred)
        .cloned()
        .collect::<Vec<_>>();
    candidates.sort_by_key(|candidate| (candidate.reading, candidate.landing()));
    let offered = |candidates: Vec<Candidate>| {
        candidates
            .into_iter()
            .filter(|candidate| !candidate.pairs.is_empty())
            .collect::<Vec<_>>()
    };
    if state.bridge_unplaceable {
        return refused(refusal::BRIDGE_AMBIGUOUS, offered(candidates));
    }

    let landings = candidates
        .iter()
        .filter(|candidate| candidate.dismissed.is_none())
        .map(Candidate::landing)
        .collect::<BTreeSet<_>>();
    if landings.len() > 1 {
        return refused(refusal::READINGS_DISAGREE, offered(candidates));
    }
    if let Some(landing) = landings.into_iter().next() {
        // The stored bridge names a catalog row itself. Every other reading
        // names a number, and a number of an episode the catalog lists twice
        // names two rows: nothing here says which one the library keeps.
        let bridged = state.direct.as_ref().is_some_and(|candidate| {
            candidate.reading == Reading::Bridge && candidate.dismissed.is_none()
        });
        if !bridged
            && landing
                .iter()
                .any(|index| catalog.rows_listed_twice(*index).is_some())
        {
            for candidate in &mut candidates {
                candidate.dismiss(refusal::EPISODE_LISTED_TWICE);
            }
            return refused(refusal::EPISODE_LISTED_TWICE, offered(candidates));
        }
        let mut evidence = Vec::new();
        let mut placed = None::<Candidate>;
        let mut alternatives = Vec::new();
        for candidate in candidates {
            if candidate.dismissed.is_none() {
                for name in &candidate.evidence {
                    if !evidence.contains(name) {
                        evidence.push(*name);
                    }
                }
                if placed.is_none() {
                    placed = Some(candidate);
                }
            } else if candidate.landing() != landing && !candidate.pairs.is_empty() {
                alternatives.push(candidate);
            }
        }
        let direct = state
            .direct
            .as_ref()
            .is_some_and(|candidate| candidate.dismissed.is_none());
        return Decision {
            placed,
            evidence,
            alternatives,
            refusal: None,
            direct,
        };
    }

    let dismissed = candidates
        .iter()
        .filter_map(|candidate| candidate.dismissed)
        .min_by_key(|reason| dismissal_rank(reason));
    let reason = dismissed.unwrap_or_else(|| unread_reason(catalog, state));
    refused(reason, offered(candidates))
}

/// Why a file that no reading landed anywhere was refused.
fn unread_reason(catalog: &Catalog<'_>, state: &FileState<'_>) -> &'static str {
    if state.catalog_repeated {
        return refusal::CATALOG_NUMBER_REPEATED;
    }
    if state.is_loose_special() {
        return refusal::SPECIAL_UNPLACED;
    }
    let past_season = state
        .token
        .filter(|season| *season > 0)
        .and_then(|season| catalog.last_episode_number(season))
        .filter(|last| state.numbers.iter().all(|number| number > last));
    if past_season.is_some() {
        return refusal::EXTRA_EPISODE_UNPLACED;
    }
    refusal::EPISODE_NOT_IN_CATALOG
}

/// Files written as different episodes that still land on one catalog
/// episode. Direct readings never refute each other: a file named as written
/// and one the bridge moved there are two versions. An inferred reading gives
/// way to a direct one, and two inferred readings refute each other.
fn resolve_collisions(states: &[FileState<'_>], decisions: &mut [Decision]) {
    let mut claims = BTreeMap::<usize, Vec<(ClaimKey<'_>, usize, bool)>>::new();
    for (position, (state, decision)) in states.iter().zip(decisions.iter()).enumerate() {
        let Some(placed) = decision.placed.as_ref() else {
            continue;
        };
        for (number, index) in &placed.pairs {
            claims.entry(*index).or_default().push((
                state.claim_key(*number),
                position,
                decision.direct,
            ));
        }
    }
    let mut refused = BTreeMap::<usize, &'static str>::new();
    for claimants in claims.values() {
        let inferred_keys = claimants
            .iter()
            .filter(|(_, _, direct)| !*direct)
            .map(|(key, _, _)| *key)
            .collect::<BTreeSet<_>>();
        let Some(inferred_key) = inferred_keys.first() else {
            continue;
        };
        let held_directly = claimants
            .iter()
            .any(|(key, _, direct)| *direct && key != inferred_key);
        let reason = if held_directly {
            refusal::EPISODE_ALREADY_HELD
        } else if inferred_keys.len() > 1 {
            refusal::EPISODE_CLAIMED_TWICE
        } else {
            continue;
        };
        for (_, position, direct) in claimants {
            if !*direct {
                refused.entry(*position).or_insert(reason);
            }
        }
    }
    for (position, reason) in refused {
        let decision = &mut decisions[position];
        if let Some(mut placed) = decision.placed.take() {
            placed.dismissed = Some(reason);
            decision.alternatives.insert(0, placed);
        }
        decision.evidence.clear();
        decision.refusal = Some(reason);
        decision.direct = false;
    }
}

// ── output ────────────────────────────────────────────────────────────────

fn summarize<'a>(
    catalog: &Catalog<'_>,
    states: &[FileState<'a>],
    blocks: &BTreeMap<BlockKey<'a>, Vec<usize>>,
    decisions: Vec<Decision>,
) -> FolderEpisodeMap {
    let refs = |candidate: &Candidate| {
        candidate
            .landing()
            .into_iter()
            .map(|index| catalog.episode_ref(index))
            .collect::<Vec<_>>()
    };

    let mut covered = BTreeSet::<usize>::new();
    let mut by_landing = BTreeMap::<Vec<usize>, Vec<usize>>::new();
    let mut refusal_counts = BTreeMap::<&'static str, u32>::new();
    for (position, decision) in decisions.iter().enumerate() {
        match (&decision.placed, decision.refusal) {
            (Some(placed), None) => {
                let landing = placed.landing();
                covered.extend(landing.iter().copied());
                by_landing.entry(landing).or_default().push(position);
            }
            (_, Some(reason)) => *refusal_counts.entry(reason).or_default() += 1,
            (None, None) => {}
        }
    }

    let block_summaries = blocks
        .iter()
        .map(|((title_key, season), members)| {
            let mut readings = BTreeMap::<Reading, Vec<(u32, usize)>>::new();
            let mut decided = 0u32;
            for member in members {
                if let Some(placed) = decisions[*member]
                    .placed
                    .as_ref()
                    .filter(|_| decisions[*member].refusal.is_none())
                {
                    decided += 1;
                    readings
                        .entry(placed.reading)
                        .or_default()
                        .extend(placed.pairs.iter().copied());
                }
            }
            BlockSummary {
                title_key: title_key.map(str::to_string),
                season: *season,
                files: u32::try_from(members.len()).unwrap_or(u32::MAX),
                decided,
                readings: readings
                    .into_iter()
                    .map(|(reading, pairs)| {
                        let seasons = pairs
                            .iter()
                            .map(|(_, index)| catalog.entries[*index].season)
                            .collect::<BTreeSet<_>>();
                        let offsets = pairs
                            .iter()
                            .map(|(number, index)| {
                                i64::from(catalog.entries[*index].episode) - i64::from(*number)
                            })
                            .collect::<BTreeSet<_>>();
                        let files = members
                            .iter()
                            .filter(|member| {
                                decisions[**member].refusal.is_none()
                                    && decisions[**member]
                                        .placed
                                        .as_ref()
                                        .is_some_and(|placed| placed.reading == reading)
                            })
                            .count();
                        BlockReading {
                            reading,
                            files: u32::try_from(files).unwrap_or(u32::MAX),
                            target_season: (seasons.len() == 1)
                                .then(|| seasons.first().copied())
                                .flatten(),
                            offset: (offsets.len() == 1)
                                .then(|| offsets.first().copied())
                                .flatten()
                                .and_then(|offset| i32::try_from(offset).ok()),
                        }
                    })
                    .collect(),
            }
        })
        .collect::<Vec<_>>();

    let touched = covered
        .iter()
        .map(|index| catalog.entries[*index].season)
        .chain(blocks.keys().filter_map(|(_, season)| *season))
        .collect::<BTreeSet<_>>();
    let seasons = touched
        .into_iter()
        .filter_map(|season| {
            let members = if season == 0 {
                &catalog.specials
            } else {
                catalog.seasons.get(&season)?
            };
            let aired = members
                .iter()
                .filter(|index| !catalog.unaired(**index))
                .collect::<Vec<_>>();
            let highest = aired.iter().rposition(|index| covered.contains(index));
            let mut holes = Vec::new();
            let mut missing_after = 0u32;
            for (position, index) in aired.iter().enumerate() {
                if covered.contains(index) {
                    continue;
                }
                // Season zero is a bag of specials, not a run with holes.
                if season > 0 && highest.is_some_and(|highest| position < highest) {
                    holes.push(catalog.entries[**index].episode);
                } else {
                    missing_after += 1;
                }
            }
            Some(SeasonCoverage {
                season,
                listed: u32::try_from(members.len()).unwrap_or(u32::MAX),
                aired: u32::try_from(aired.len()).unwrap_or(u32::MAX),
                covered: u32::try_from(
                    aired.iter().filter(|index| covered.contains(index)).count(),
                )
                .unwrap_or(u32::MAX),
                holes,
                missing_after,
            })
        })
        .collect::<Vec<_>>();

    let versions = by_landing
        .iter()
        .filter(|(_, positions)| positions.len() > 1)
        .map(|(landing, positions)| {
            let variants = positions
                .iter()
                .map(|position| states[*position].file.variant.as_str())
                .collect::<BTreeSet<_>>();
            VersionGroup {
                episodes: landing
                    .iter()
                    .map(|index| catalog.episode_ref(*index))
                    .collect(),
                files: positions
                    .iter()
                    .map(|position| states[*position].file.key.clone())
                    .collect(),
                distinct_variants: u32::try_from(variants.len()).unwrap_or(u32::MAX),
                has_duplicates: variants.len() < positions.len(),
            }
        })
        .collect::<Vec<_>>();

    let mut twice = BTreeSet::<&[usize]>::new();
    for decision in &decisions {
        if decision.refusal != Some(refusal::EPISODE_LISTED_TWICE) {
            continue;
        }
        for candidate in &decision.alternatives {
            for (_, index) in &candidate.pairs {
                if let Some(rows) = catalog.rows_listed_twice(*index) {
                    twice.insert(rows);
                }
            }
        }
    }
    let listed_twice = twice
        .into_iter()
        .map(|rows| {
            rows.iter()
                .map(|index| catalog.episode_ref(*index))
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();

    let files = states
        .iter()
        .zip(&decisions)
        .map(|(state, decision)| {
            let placed = decision
                .placed
                .as_ref()
                .filter(|_| decision.refusal.is_none());
            FileProposal {
                key: state.file.key.clone(),
                episodes: placed.map(refs).unwrap_or_default(),
                reading: placed.map(|placed| placed.reading),
                evidence: decision.evidence.clone(),
                alternatives: decision
                    .alternatives
                    .iter()
                    .map(|candidate| Alternative {
                        reading: candidate.reading,
                        episodes: refs(candidate),
                        dismissed: candidate.dismissed,
                    })
                    .collect(),
                refusal: decision.refusal,
            }
        })
        .collect::<Vec<_>>();

    let decided = files.iter().filter(|file| file.is_decided()).count();
    let summary = FolderSummary {
        files: u32::try_from(files.len()).unwrap_or(u32::MAX),
        decided: u32::try_from(decided).unwrap_or(u32::MAX),
        refused: u32::try_from(files.len() - decided).unwrap_or(u32::MAX),
        covered_episodes: u32::try_from(covered.len()).unwrap_or(u32::MAX),
        refusals: refusal_counts
            .into_iter()
            .map(|(reason, files)| ReasonCount { reason, files })
            .collect(),
    };
    FolderEpisodeMap {
        files,
        blocks: block_summaries,
        seasons,
        versions,
        listed_twice,
        summary,
    }
}
