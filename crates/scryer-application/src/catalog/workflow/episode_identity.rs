//! Which stored row stands for each episode a metadata refresh names.
//!
//! A provider may renumber a series: the episode that was S02E01 comes back
//! as S01E25, and S02E01 may even come back as another episode. Matching by
//! season and number alone then doubles the first episode and hands the files
//! of the old S02E01 to the new one. Rows are matched by the provider's own
//! episode id first, and by position only where the ids cannot tell. Where the
//! evidence disagrees nothing is reassigned: the row stays for review.
//!
//! This module only plans; it reads and writes nothing.

use std::collections::{HashMap, HashSet};

use crate::{EpisodeMerge, EpisodeMetadata, SeasonMetadata};
use scryer_domain::{Episode, LibraryNumbering, ReleaseNumbering, ReleasePairs};

/// Log reason of a position whose row belongs to an episode the provider now
/// numbers otherwise, or no longer names.
pub(super) const EPISODE_IDENTITY_CHANGED: &str = "EPISODE_IDENTITY_CHANGED";

/// Log reason of a title whose stored release order contradicts what its own
/// rows say the old numbers mean.
pub(super) const RELEASE_ORDER_CONFLICT: &str = "EPISODE_RELEASE_ORDER_CONFLICT";

/// Season and episode number, as the catalog stores them.
pub(super) type EpisodePosition = (String, String);

/// What a refresh does with the rows a series already has.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct EpisodeRowPlan {
    /// The row that stands for the episode the refresh names at a position.
    /// A row stored at another position is renumbered to it. A named position
    /// that is neither here nor in `held` has no row yet.
    pub rows: HashMap<EpisodePosition, String>,
    /// Named positions left exactly as they are this time.
    pub held: HashSet<EpisodePosition>,
    /// Doubled rows: what refers to `from` moves to `into`, then `from` goes.
    pub merges: Vec<EpisodeMerge>,
}

impl EpisodeRowPlan {
    /// What the release numbers a renumbering left behind mean: `known`, what
    /// earlier ones proved, brought up to date, and every row this plan moves
    /// or folds. Only release seasons the provider no longer names count. In
    /// the others a release number is also a catalog number.
    pub(super) fn proven_release_pairs(
        &self,
        stored: &[Episode],
        named: &[EpisodeMetadata],
        known: &ReleasePairs,
    ) -> ReleasePairs {
        let number = |position: &EpisodePosition| {
            Some((
                position.0.parse::<i32>().ok()?,
                position.1.parse::<i32>().ok()?,
            ))
        };
        let position_by_row = self
            .rows
            .iter()
            .map(|(position, id)| (id.as_str(), position))
            .collect::<HashMap<_, _>>();
        let kept_by_old = self
            .merges
            .iter()
            .map(|merge| (merge.from.as_str(), merge.into.as_str()))
            .collect::<HashMap<_, _>>();
        let mut folded = ReleasePairs::new();
        let mut moved = ReleasePairs::new();
        for row in stored {
            let id = row.id.as_str();
            let kept = kept_by_old.get(id).copied();
            let Some(new) = position_by_row
                .get(kept.unwrap_or(id))
                .and_then(|position| number(position))
            else {
                continue;
            };
            let old = row.season_number.clone().zip(row.episode_number.clone());
            if let Some(old) = old.as_ref().and_then(number)
                && old != new
            {
                let pairs = if kept.is_some() {
                    &mut folded
                } else {
                    &mut moved
                };
                pairs.insert(old, new);
            }
        }

        let named_seasons = named
            .iter()
            .map(|episode| episode.season_number)
            .collect::<HashSet<_>>();
        let mut proven = known
            .iter()
            .map(|(release, target)| {
                let now = moved.get(target).or_else(|| folded.get(target));
                (*release, *now.unwrap_or(target))
            })
            .collect::<ReleasePairs>();
        for (release, target) in moved.into_iter().chain(folded) {
            proven.entry(release).or_insert(target);
        }
        proven.retain(|(season, episode), (target_season, _)| {
            *season > 0 && *episode > 0 && *target_season > 0 && !named_seasons.contains(season)
        });
        proven
    }

    /// The stored rows by the position they have once the plan is carried out,
    /// and the rows to fold into another. Rows that hold a position for review
    /// are in neither: they are not the episode named there.
    pub(super) fn split_rows(
        &self,
        stored: Vec<Episode>,
    ) -> (HashMap<EpisodePosition, Episode>, HashMap<String, Episode>) {
        let position_by_row = self
            .rows
            .iter()
            .map(|(position, id)| (id.as_str(), position))
            .collect::<HashMap<_, _>>();
        let retired = self
            .merges
            .iter()
            .map(|merge| merge.from.as_str())
            .collect::<HashSet<_>>();
        let mut rows = HashMap::with_capacity(stored.len());
        let mut doubled = HashMap::new();
        for row in stored {
            if let Some(position) = position_by_row.get(row.id.as_str()) {
                rows.insert((*position).clone(), row);
                continue;
            }
            if retired.contains(row.id.as_str()) {
                doubled.insert(row.id.clone(), row);
                continue;
            }
            let (Some(season), Some(number)) = (&row.season_number, &row.episode_number) else {
                continue;
            };
            let position = (season.clone(), number.clone());
            if !self.rows.contains_key(&position) && !self.held.contains(&position) {
                rows.insert(position, row);
            }
        }
        (rows, doubled)
    }
}

/// Whether a refresh may renumber and retire rows of a title.
///
/// An answer that lists a season but none of the episodes the catalog has in
/// it, or that misses most of the episodes the catalog knows by id, was cut
/// short. A title whose operator chose how its releases are numbered, or a
/// community library layout, keeps the rows that choice is expressed in.
pub(super) fn may_reconcile_rows(
    title_tags: &[String],
    seasons: &[SeasonMetadata],
    named: &[EpisodeMetadata],
    stored: &[Episode],
) -> bool {
    ReleaseNumbering::from_title_tags(title_tags) == ReleaseNumbering::Auto
        && LibraryNumbering::from_title_tags(title_tags) == LibraryNumbering::Official
        && answer_is_complete(seasons, named, stored)
}

fn answer_is_complete(
    seasons: &[SeasonMetadata],
    named: &[EpisodeMetadata],
    stored: &[Episode],
) -> bool {
    if named.is_empty() {
        return false;
    }
    let index = NamedIndex::new(named);
    let named_seasons = named
        .iter()
        .map(|episode| episode.season_number)
        .collect::<HashSet<_>>();
    // A provider announces a coming season before it has episodes. That one is
    // only empty here when the catalog's own rows of it are named elsewhere.
    let listed_without_episodes = seasons
        .iter()
        .map(|season| season.number)
        .filter(|number| !named_seasons.contains(number))
        .map(|number| number.to_string())
        .collect::<HashSet<_>>();
    if stored.iter().any(|episode| {
        episode
            .season_number
            .as_ref()
            .is_some_and(|season| listed_without_episodes.contains(season))
            && !matches!(index.identify(episode), Identity::Named(_))
    }) {
        return false;
    }

    let mut known = HashSet::new();
    let mut missing = HashSet::new();
    for episode in stored
        .iter()
        .filter(|episode| episode.season_number.as_deref() != Some("0"))
    {
        // Only an id of a kind this answer carries says anything about it.
        let id = match (id_of(&episode.tmdb_id), id_of(&episode.tvdb_id)) {
            (Some(id), _) if !index.by_tmdb.is_empty() => ("tmdb", id),
            (_, Some(id)) if !index.by_tvdb.is_empty() => ("tvdb", id),
            _ => continue,
        };
        known.insert(id);
        if !index.names(id) {
            missing.insert(id);
        }
    }
    missing.len() * 2 <= known.len()
}

fn id_of(stored: &Option<String>) -> Option<i64> {
    stored
        .as_deref()?
        .trim()
        .parse::<i64>()
        .ok()
        .filter(|id| *id > 0)
}

fn tmdb_id(named: &EpisodeMetadata) -> Option<i64> {
    named.tmdb_id.filter(|id| *id > 0)
}

fn tvdb_id(named: &EpisodeMetadata) -> Option<i64> {
    (named.tvdb_id > 0).then_some(named.tvdb_id)
}

fn position_of(named: &EpisodeMetadata) -> EpisodePosition {
    (
        named.season_number.to_string(),
        named.episode_number.to_string(),
    )
}

/// What a stored row's ids say about the episodes an answer names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Identity {
    /// The row is this episode.
    Named(usize),
    /// Its ids name different episodes, or its id names one whose other id is
    /// not the row's while the row stands elsewhere. No episode takes it.
    Contradictory,
    /// The ids name no episode, or do not tell several apart.
    Unknown,
}

/// The named episodes by provider id. An answer may give one id to several.
struct NamedIndex<'a> {
    named: &'a [EpisodeMetadata],
    by_tmdb: HashMap<i64, Vec<usize>>,
    by_tvdb: HashMap<i64, Vec<usize>>,
}

impl<'a> NamedIndex<'a> {
    fn new(named: &'a [EpisodeMetadata]) -> Self {
        let mut index = Self {
            named,
            by_tmdb: HashMap::new(),
            by_tvdb: HashMap::new(),
        };
        for (at, episode) in named.iter().enumerate() {
            for (map, id) in [
                (&mut index.by_tmdb, tmdb_id(episode)),
                (&mut index.by_tvdb, tvdb_id(episode)),
            ] {
                if let Some(id) = id {
                    map.entry(id).or_default().push(at);
                }
            }
        }
        index
    }

    fn names(&self, (kind, id): (&str, i64)) -> bool {
        match kind {
            "tmdb" => self.by_tmdb.contains_key(&id),
            _ => self.by_tvdb.contains_key(&id),
        }
    }

    fn identify(&self, row: &Episode) -> Identity {
        let tmdb = id_of(&row.tmdb_id).and_then(|id| self.by_tmdb.get(&id));
        let tvdb = id_of(&row.tvdb_id).and_then(|id| self.by_tvdb.get(&id));
        let candidates = match (tmdb, tvdb) {
            (Some(by_tmdb), Some(by_tvdb)) => {
                let both = by_tmdb
                    .iter()
                    .filter(|at| by_tvdb.contains(at))
                    .copied()
                    .collect::<Vec<_>>();
                if both.is_empty() {
                    return Identity::Contradictory;
                }
                both
            }
            (Some(one), None) | (None, Some(one)) => one.clone(),
            (None, None) => return Identity::Unknown,
        };
        let [at] = candidates[..] else {
            return Identity::Unknown;
        };
        // One id agrees and the other does not. In place, the position settles
        // it; that alone does not move a row or fold it into another.
        let named = &self.named[at];
        let in_place = row.season_number == Some(named.season_number.to_string())
            && row.episode_number == Some(named.episode_number.to_string());
        if !in_place && differing_id(row, named) {
            return Identity::Contradictory;
        }
        Identity::Named(at)
    }
}

fn id_pairs(row: &Episode, named: &EpisodeMetadata) -> [(Option<i64>, Option<i64>); 2] {
    [
        (id_of(&row.tmdb_id), tmdb_id(named)),
        (id_of(&row.tvdb_id), tvdb_id(named)),
    ]
}

/// Both sides carry an id of the same kind, and one such pair differs.
fn differing_id(row: &Episode, named: &EpisodeMetadata) -> bool {
    id_pairs(row, named)
        .iter()
        .any(|(stored, incoming)| stored.is_some() && incoming.is_some() && stored != incoming)
}

/// Both sides carry an id of the same kind, and no such pair agrees.
pub(super) fn is_another_episode(row: &Episode, named: &EpisodeMetadata) -> bool {
    let mut compared = false;
    for (stored, incoming) in id_pairs(row, named) {
        if let (Some(stored), Some(incoming)) = (stored, incoming) {
            if stored == incoming {
                return false;
            }
            compared = true;
        }
    }
    compared
}

/// The refresh's view of the stored rows, before it is known which of the
/// doubtful ones have anything attached.
pub(super) struct EpisodeRowMatcher<'a> {
    named: &'a [EpisodeMetadata],
    /// First named episode at each position; a repeat follows the first.
    named_at: HashMap<EpisodePosition, usize>,
    /// Stored rows by the named episode their id identifies, oldest first.
    identified: HashMap<usize, Vec<&'a Episode>>,
    /// The row to consider at each named position.
    at_position: HashMap<usize, (&'a Episode, Identity)>,
}

impl<'a> EpisodeRowMatcher<'a> {
    pub(super) fn new(named: &'a [EpisodeMetadata], stored: &'a [Episode]) -> Self {
        let index = NamedIndex::new(named);
        let mut named_at = HashMap::with_capacity(named.len());
        for (at, episode) in named.iter().enumerate() {
            named_at.entry(position_of(episode)).or_insert(at);
        }

        let mut oldest_first = stored.iter().collect::<Vec<_>>();
        oldest_first.sort_by(|a, b| (a.created_at, &a.id).cmp(&(b.created_at, &b.id)));

        let mut identified: HashMap<usize, Vec<&Episode>> = HashMap::new();
        let mut at_position: HashMap<usize, (&Episode, Identity)> = HashMap::new();
        for row in oldest_first {
            // A second entry at a position is never written on its own, so a
            // row cannot move to it.
            let identity = match index.identify(row) {
                Identity::Named(at) if named_at.get(&position_of(&named[at])) != Some(&at) => {
                    Identity::Unknown
                }
                identity => identity,
            };
            if let Identity::Named(at) = identity {
                identified.entry(at).or_default().push(row);
            }
            let (Some(season), Some(number)) = (&row.season_number, &row.episode_number) else {
                continue;
            };
            let Some(&at) = named_at.get(&(season.clone(), number.clone())) else {
                continue;
            };
            // Two rows at one position: the one that is this episode by id
            // wins, then one whose ids do not contradict it.
            let rank = |row: &Episode, identity: Identity| match identity {
                Identity::Named(other) if other == at => 0,
                Identity::Unknown if !is_another_episode(row, &named[at]) => 1,
                Identity::Unknown | Identity::Contradictory => 2,
                Identity::Named(_) => 3,
            };
            at_position
                .entry(at)
                .and_modify(|held| {
                    if rank(row, identity) < rank(held.0, held.1) {
                        *held = (row, identity);
                    }
                })
                .or_insert((row, identity));
        }
        Self {
            named,
            named_at,
            identified,
            at_position,
        }
    }

    /// Rows whose position now names another episode while nothing in the
    /// answer says where their own went. Whether anything is attached to them
    /// decides what happens to them.
    pub(super) fn doubtful_rows(&self) -> Vec<String> {
        self.named_at
            .values()
            .filter_map(|at| {
                let (row, identity) = self.at_position.get(at)?;
                (*identity == Identity::Unknown && is_another_episode(row, &self.named[*at]))
                    .then(|| row.id.clone())
            })
            .collect()
    }

    /// Settle every named position. `attached` holds the doubtful rows that
    /// something refers to; with `reconcile` off no row is renumbered or
    /// retired, and a position that would need it is held.
    pub(super) fn plan(&self, attached: &HashSet<String>, reconcile: bool) -> EpisodeRowPlan {
        // The row to keep for each named episode, and whether it is there
        // already. Without one the position gets a row of its own.
        let mut kept: HashMap<usize, (&Episode, bool)> = HashMap::new();
        let mut held: HashSet<usize> = HashSet::new();
        for &at in self.named_at.values() {
            let in_place = self.row_in_place(at, attached);
            if self.rows_disagree(at, in_place) {
                held.insert(at);
            } else if let Some(row) = in_place {
                kept.insert(at, (row, true));
            } else if let Some(row) = self.identified.get(&at).and_then(|rows| rows.first()) {
                if reconcile {
                    kept.insert(at, (*row, false));
                } else {
                    held.insert(at);
                }
            }
        }

        // A position is free for its episode only when the row standing there
        // leaves it. When that row is held back, the position it would have
        // left is taken too, and so on.
        let mut destination: HashMap<&str, usize> = HashMap::new();
        for (at, (row, in_place)) in &kept {
            if !in_place {
                destination.insert(row.id.as_str(), *at);
            }
        }
        let mut waiting = HashMap::<usize, Vec<usize>>::new();
        let mut blocked = held.iter().copied().collect::<Vec<_>>();
        for (&at, (occupant, _)) in &self.at_position {
            if kept.get(&at).is_some_and(|(_, in_place)| *in_place) {
                continue;
            }
            match destination.get(occupant.id.as_str()) {
                Some(&leaves_for) => waiting.entry(leaves_for).or_default().push(at),
                None => blocked.push(at),
            }
        }
        while let Some(at) = blocked.pop() {
            held.insert(at);
            blocked.extend(waiting.remove(&at).unwrap_or_default());
        }

        let mut plan = EpisodeRowPlan::default();
        for (position, at) in &self.named_at {
            if held.contains(at) {
                plan.held.insert(position.clone());
                continue;
            }
            let Some((row, _)) = kept.get(at) else {
                continue;
            };
            plan.rows.insert(position.clone(), row.id.clone());
            if reconcile {
                let doubled = self.identified.get(at).into_iter().flatten();
                plan.merges.extend(
                    doubled
                        .filter(|other| other.id != row.id && !self.stands_for_another(other, *at))
                        .map(|other| EpisodeMerge {
                            from: other.id.clone(),
                            into: row.id.clone(),
                        }),
                );
            }
        }
        plan.merges.sort_by(|a, b| a.from.cmp(&b.from));
        plan
    }

    /// Whether the rows that would become one episode are told apart by an id.
    /// Refreshing any of them would rewrite its ids and hide that from the
    /// next refresh, so the position stays as it is. The row in place counts
    /// even when only its position made it this episode.
    fn rows_disagree(&self, at: usize, in_place: Option<&'a Episode>) -> bool {
        let mut rows = self.identified.get(&at).cloned().unwrap_or_default();
        rows.extend(in_place.filter(|row| rows.iter().all(|other| other.id != row.id)));
        rows.len() > 1
            && (rows.iter().any(|row| differing_id(row, &self.named[at]))
                || [
                    |row: &Episode| id_of(&row.tmdb_id),
                    |row: &Episode| id_of(&row.tvdb_id),
                ]
                .iter()
                .any(|id| {
                    let mut known = rows.iter().filter_map(|row| id(row));
                    let first = known.next();
                    known.any(|other| Some(other) != first)
                }))
    }

    /// The row at a named position when it is that episode, or may become it.
    /// A row of another episode does not while the episode has its own.
    fn row_in_place(&self, at: usize, attached: &HashSet<String>) -> Option<&'a Episode> {
        let (row, identity) = self.at_position.get(&at)?;
        let usable = match identity {
            Identity::Named(other) => *other == at,
            Identity::Contradictory => false,
            Identity::Unknown => {
                !is_another_episode(row, &self.named[at])
                    || !(attached.contains(&row.id) || self.identified.contains_key(&at))
            }
        };
        usable.then_some(*row)
    }

    /// Whether the row's number now names an episode other than `at`. Nothing
    /// tells which of the two a release with that number means.
    fn stands_for_another(&self, row: &Episode, at: usize) -> bool {
        let position = row.season_number.clone().zip(row.episode_number.clone());
        position
            .and_then(|position| self.named_at.get(&position))
            .is_some_and(|named| *named != at)
    }
}

#[cfg(test)]
mod tests;
