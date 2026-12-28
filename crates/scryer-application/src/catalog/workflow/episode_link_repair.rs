//! Episode link repair: an operator puts the files of one title back on the
//! episodes their own names state.
//!
//! A metadata refresh used to match episode rows by season and number alone,
//! so a provider that renumbered a series could turn the row a file was linked
//! to into another episode. A scan does not move stored links, so the file
//! stayed on the wrong episode. This is the explicit way out: a preview, then
//! an apply that names the preview, per title.
//!
//! Only the links change. No file is moved, renamed, re-analysed or deleted,
//! no file is promoted to primary, and nothing is searched or grabbed. A file
//! moves only when its name states a season and episode, the catalog has
//! exactly those episodes, and a fresh read of the name lands on them without
//! any translation. Everything else is refused with a reason and left alone.
//! Each run is recorded in the title's history and can be reverted.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::Path;

use super::*;
use crate::episode_link_repair_refusal as refusal;
use crate::library_filename_parser::{
    LibraryFilenameFallbackPolicy, LibraryFilenameParseInput, LibraryFilenameParseMode,
    LibraryFilenameTitleIndex, parse_library_filename_with_index,
};
use crate::{
    EpisodeLinkMove, EpisodeLinkMoveOutcome, EpisodeLinkMoveRequest, EpisodeLinkRepairItem,
    EpisodeLinkRepairPreview, EpisodeLinkRepairRefusalCount, EpisodeLinkRepairRun, MediaFileRole,
    RefusalFact, TitleMediaFile,
};
use scryer_domain::{
    AnimeNumberingBridge, EpisodeLinkRepairFileChange, EpisodeLinkRepairLink,
    episode_link_repair_block_id, record_episode_link_repair,
};

type PrimaryScope = (String, String);
type BatchRefusal = (&'static str, Option<String>);

/// Preview items returned when the caller names no limit.
const DEFAULT_ITEM_LIMIT: usize = 200;
/// The most preview items one call returns.
const MAX_ITEM_LIMIT: usize = 1000;

/// The correlation id every history event of one repair run carries.
fn repair_correlation_id(repair_id: &str) -> String {
    format!("episode-link-repair:{repair_id}")
}

/// One file of a plan: what the operator is shown, and the write when the file
/// moves.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PlannedFile {
    pub(crate) item: EpisodeLinkRepairItem,
    pub(crate) link_move: Option<EpisodeLinkMove>,
}

/// What a repair of one title does, derived from one read of its catalog and
/// files.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct EpisodeLinkRepairPlan {
    pub(crate) files_examined: usize,
    pub(crate) files_consistent: usize,
    pub(crate) files_not_judged: usize,
    /// Files to move first, then refused files, each by path.
    pub(crate) files: Vec<PlannedFile>,
    pub(crate) episodes_left_without_primary: Vec<String>,
    coordinates: BTreeMap<String, (Option<String>, Option<String>)>,
}

impl EpisodeLinkRepairPlan {
    fn moves(&self) -> Vec<EpisodeLinkMove> {
        self.files
            .iter()
            .filter_map(|file| file.link_move.clone())
            .collect()
    }

    fn refusals(&self) -> Vec<EpisodeLinkRepairRefusalCount> {
        let mut counts = BTreeMap::<&'static str, usize>::new();
        for reason in self.files.iter().filter_map(|file| file.item.refusal) {
            *counts.entry(reason).or_default() += 1;
        }
        counts
            .into_iter()
            .map(|(reason, files)| EpisodeLinkRepairRefusalCount { reason, files })
            .collect()
    }

    /// Names the exact moves of this plan, so an apply writes what the
    /// operator was shown or nothing.
    fn fingerprint(&self, title_id: &str) -> String {
        let mut hasher = blake3::Hasher::new();
        hasher.update(title_id.as_bytes());
        let hash_field = |hasher: &mut blake3::Hasher, text: &str| {
            hasher.update(&(text.len() as u64).to_le_bytes());
            hasher.update(text.as_bytes());
        };
        let mut moves = self
            .files
            .iter()
            .filter_map(|file| Some((&file.item, file.link_move.as_ref()?)))
            .collect::<Vec<_>>();
        moves.sort_unstable_by(|(_, left), (_, right)| left.file_id.cmp(&right.file_id));
        for (item, link_move) in moves {
            hash_field(&mut hasher, &link_move.file_id);
            hash_field(&mut hasher, &item.file_path);
            if let Some(slot) = &link_move.expected_profile_slot {
                hash_field(&mut hasher, slot.as_str());
            }
            for links in [&link_move.expected_links, &link_move.links] {
                hasher.update(&(links.len() as u64).to_le_bytes());
                for (episode_id, role) in links {
                    hash_field(&mut hasher, episode_id);
                    hash_field(&mut hasher, role.as_str());
                    let coordinate = self.coordinates.get(episode_id);
                    for field in [
                        coordinate.and_then(|c| c.0.as_deref()),
                        coordinate.and_then(|c| c.1.as_deref()),
                    ] {
                        hasher.update(&[u8::from(field.is_some())]);
                        hash_field(&mut hasher, field.unwrap_or_default());
                    }
                }
            }
        }
        hasher.finalize().to_hex().to_string()
    }
}

/// The stored episode links of one title: per file, per episode, and which
/// file is primary for an episode within a quality profile.
struct StoredLinks<'a> {
    by_file: BTreeMap<&'a str, FileLinks<'a>>,
    by_episode: HashMap<&'a str, Vec<(&'a str, MediaFileRole)>>,
    primaries: HashMap<PrimaryScope, String>,
    inactive_primaries: HashMap<PrimaryScope, String>,
}

struct FileLinks<'a> {
    row: &'a TitleMediaFile,
    links: BTreeMap<String, MediaFileRole>,
}

impl<'a> StoredLinks<'a> {
    /// `rows` is the title listing: one row per link, carrying that link's role.
    fn read(rows: &'a [TitleMediaFile], inactive: &[crate::FileEpisodeLinkRecord]) -> Self {
        let mut by_file = BTreeMap::<&str, FileLinks<'_>>::new();
        let mut by_episode = HashMap::<&str, Vec<(&str, MediaFileRole)>>::new();
        let mut primaries = HashMap::new();
        for row in rows {
            let Some(episode_id) = row.episode_id.as_deref() else {
                continue;
            };
            by_file
                .entry(row.id.as_str())
                .or_insert_with(|| FileLinks {
                    row,
                    links: BTreeMap::new(),
                })
                .links
                .insert(episode_id.to_string(), row.role);
            by_episode
                .entry(episode_id)
                .or_default()
                .push((row.id.as_str(), row.role));
            if row.role == MediaFileRole::Primary {
                primaries.insert(
                    (
                        episode_id.to_string(),
                        row.profile_slot.as_str().to_string(),
                    ),
                    row.id.clone(),
                );
            }
        }
        Self {
            by_file,
            by_episode,
            primaries,
            inactive_primaries: inactive
                .iter()
                .map(|link| {
                    (
                        (
                            link.episode_id.clone(),
                            link.profile_slot.as_str().to_string(),
                        ),
                        link.file_id.clone(),
                    )
                })
                .collect(),
        }
    }

    /// Retained links keep their roles. New links inherit primary only when
    /// the file gives up at least one primary and no additional links.
    fn settle(&self, file_id: &str, targets: &BTreeSet<String>) -> Vec<(String, MediaFileRole)> {
        let file = &self.by_file[file_id];
        let mut given_up = file
            .links
            .iter()
            .filter(|(episode_id, _)| !targets.contains(*episode_id))
            .map(|(_, role)| *role)
            .peekable();
        let arriving_role = if given_up.peek().is_some() && given_up.all(|role| role.is_primary()) {
            MediaFileRole::Primary
        } else {
            MediaFileRole::Additional
        };
        targets
            .iter()
            .map(|episode_id| {
                (
                    episode_id.clone(),
                    file.links.get(episode_id).copied().unwrap_or(arriving_role),
                )
            })
            .collect()
    }

    /// Evaluate the final set, then propagate rejected moves through their
    /// primary dependencies. A rejection restores the file's old slots and
    /// withdraws its new claims. Each rejected move is processed once.
    fn batch_refusals<'b>(
        &self,
        moves: impl Iterator<Item = &'b EpisodeLinkMove>,
        protects: impl Fn(&PrimaryScope) -> bool,
    ) -> Vec<Option<BatchRefusal>> {
        let candidates = moves
            .map(|link_move| {
                let slot = self.by_file[link_move.file_id.as_str()]
                    .row
                    .profile_slot
                    .as_str();
                let primaries = |links: &[(String, MediaFileRole)]| {
                    links
                        .iter()
                        .filter(|(_, role)| role.is_primary())
                        .map(|(id, _)| (id.clone(), slot.to_string()))
                        .collect::<Vec<_>>()
                };
                (
                    link_move.file_id.as_str(),
                    primaries(&link_move.expected_links),
                    primaries(&link_move.links),
                )
            })
            .collect::<Vec<_>>();
        let by_file = candidates
            .iter()
            .enumerate()
            .map(|(index, (id, _, _))| (*id, index))
            .collect::<HashMap<_, _>>();
        let mut holders = self
            .primaries
            .iter()
            .filter(|(_, id)| !by_file.contains_key(id.as_str()))
            .chain(&self.inactive_primaries)
            .map(|(scope, id)| (scope, id.as_str()))
            .collect::<HashMap<_, _>>();
        // A candidate that retains a primary has priority over an arrival.
        for (id, _, after) in &candidates {
            for scope in after {
                if self
                    .primaries
                    .get(scope)
                    .is_some_and(|holder| holder == *id)
                {
                    holders.insert(scope, id);
                }
            }
        }
        let mut refused = vec![None; candidates.len()];
        let mut pending = VecDeque::new();
        let mut reject = |index: usize, reason, refused: &mut Vec<Option<BatchRefusal>>| {
            if refused[index].is_none() {
                refused[index] = Some(reason);
                pending.push_back(index);
            }
        };
        for (index, (id, _, after)) in candidates.iter().enumerate() {
            for scope in after {
                let holder = *holders.entry(scope).or_insert(id);
                if holder != *id {
                    reject(
                        index,
                        (refusal::PRIMARY_CONFLICT, Some(holder.into())),
                        &mut refused,
                    );
                }
            }
        }
        for (index, (_, before, _)) in candidates.iter().enumerate() {
            for scope in before {
                if protects(scope) && !holders.contains_key(scope) {
                    reject(index, (refusal::SOURCE_NEEDS_PRIMARY, None), &mut refused);
                }
            }
        }
        while let Some(index) = pending.pop_front() {
            let (id, before, after) = &candidates[index];
            for scope in before {
                if let Some(other) = holders.insert(scope, id)
                    && other != *id
                    && let Some(&other_index) = by_file.get(other)
                    && refused[other_index].is_none()
                {
                    refused[other_index] = Some((refusal::PRIMARY_CONFLICT, Some((*id).into())));
                    pending.push_back(other_index);
                }
            }
            for scope in after {
                if holders.get(scope).copied() != Some(*id)
                    || self
                        .primaries
                        .get(scope)
                        .is_some_and(|holder| holder == *id)
                {
                    continue;
                }
                holders.remove(scope);
                if protects(scope)
                    && let Some(old) = self.primaries.get(scope)
                    && let Some(&old_index) = by_file.get(old.as_str())
                    && refused[old_index].is_none()
                {
                    refused[old_index] = Some((refusal::SOURCE_NEEDS_PRIMARY, None));
                    pending.push_back(old_index);
                }
            }
        }
        refused
    }

    /// Episodes `moves` take a file from or bring one to that have files but
    /// no primary one afterwards.
    fn episodes_left_without_primary(&self, moves: &[EpisodeLinkMove]) -> Vec<String> {
        let mut after = self
            .by_episode
            .iter()
            .map(|(episode_id, links)| {
                let links = links
                    .iter()
                    .map(|(file_id, role)| (*file_id, *role))
                    .collect::<BTreeMap<_, _>>();
                (*episode_id, links)
            })
            .collect::<HashMap<&str, BTreeMap<&str, MediaFileRole>>>();
        let mut touched = BTreeSet::new();
        for link_move in moves {
            for (episode_id, _) in &link_move.expected_links {
                if let Some(links) = after.get_mut(episode_id.as_str()) {
                    links.remove(link_move.file_id.as_str());
                }
                touched.insert(episode_id.as_str());
            }
        }
        for link_move in moves {
            for (episode_id, role) in &link_move.links {
                after
                    .entry(episode_id.as_str())
                    .or_default()
                    .insert(link_move.file_id.as_str(), *role);
                touched.insert(episode_id.as_str());
            }
        }
        touched
            .into_iter()
            .filter(|episode_id| {
                after.get(episode_id).is_some_and(|links| {
                    !links.is_empty() && links.values().all(|role| *role != MediaFileRole::Primary)
                })
            })
            .map(str::to_string)
            .collect()
    }
}

/// The season and episode numbers a file's own name states, and that name.
/// `None` for a name that states neither, or that names a pack.
fn named_position(file_path: &str) -> Option<(u32, Vec<u32>, &str)> {
    let name = Path::new(file_path).file_name()?.to_str()?;
    let stem = Path::new(name).file_stem()?.to_str()?;
    let episode = crate::parse_release_metadata(stem).episode?;
    let season = episode.season?;
    if episode.episode_numbers.is_empty()
        || episode.full_season
        || episode.is_partial_season
        || episode.is_multi_season
        || episode.is_series_pack
        || episode.is_season_extra
    {
        return None;
    }
    let mut numbers = episode.episode_numbers;
    numbers.sort_unstable();
    numbers.dedup();
    Some((season, numbers, name))
}

fn episode_number(value: Option<&str>) -> Option<u32> {
    value.and_then(|value| value.trim().parse().ok())
}

/// Plan the repair of one title from its catalog and the title listing of its
/// files (one row per link). Reads nothing and touches no disk.
#[expect(
    clippy::too_many_arguments,
    reason = "repair plans from catalog rows, numbering and file protection read in batches"
)]
pub(crate) fn plan_episode_link_repair(
    title: &Title,
    collections: &[Collection],
    series_movie_links: &[SeriesMovieLink],
    episodes: &[Episode],
    bridge: Option<&AnimeNumberingBridge>,
    rows: &[TitleMediaFile],
    inactive: &[crate::FileEpisodeLinkRecord],
    segmented: &HashSet<String>,
) -> EpisodeLinkRepairPlan {
    let stored = StoredLinks::read(rows, inactive);
    let mut by_position = HashMap::<(u32, u32), Vec<&Episode>>::new();
    let mut provider_ids = HashMap::<(&str, &str), usize>::new();
    let episodes_by_id = episodes
        .iter()
        .map(|episode| (episode.id.as_str(), episode))
        .collect::<HashMap<_, _>>();
    for episode in episodes {
        if let (Some(season), Some(number)) = (
            episode_number(episode.season_number.as_deref()),
            episode_number(episode.episode_number.as_deref()),
        ) {
            by_position
                .entry((season, number))
                .or_default()
                .push(episode);
        }
        for (source, id) in [
            ("tmdb", episode.tmdb_id.as_deref()),
            ("tvdb", episode.tvdb_id.as_deref()),
        ] {
            if let Some(id) = id.map(str::trim).filter(|id| !id.is_empty()) {
                *provider_ids.entry((source, id)).or_default() += 1;
            }
        }
    }
    let shares_provider_id = |episode: &Episode| {
        [
            ("tmdb", episode.tmdb_id.as_deref()),
            ("tvdb", episode.tvdb_id.as_deref()),
        ]
        .into_iter()
        .filter_map(|(source, id)| Some((source, id.map(str::trim).filter(|id| !id.is_empty())?)))
        .any(|key| provider_ids.get(&key).copied().unwrap_or(0) > 1)
    };

    let mut order = stored
        .by_file
        .iter()
        .map(|(file_id, file)| (file.row.file_path.as_str(), *file_id))
        .collect::<Vec<_>>();
    order.sort_unstable();

    let index = LibraryFilenameTitleIndex::default();
    let mut plan = EpisodeLinkRepairPlan::default();
    let mut moved = Vec::new();
    let mut refused = Vec::new();
    for (file_path, file_id) in order {
        let (row, stored_ids) = {
            let file = &stored.by_file[file_id];
            (
                file.row,
                file.links.keys().cloned().collect::<BTreeSet<_>>(),
            )
        };
        if segmented.contains(file_id) {
            let (season, numbers) = named_position(file_path)
                .map(|(season, numbers, _)| (season, numbers))
                .unwrap_or_default();
            plan.files_examined += 1;
            refused.push(PlannedFile {
                item: EpisodeLinkRepairItem {
                    file_id: file_id.to_owned(),
                    file_path: file_path.to_owned(),
                    named_season: season,
                    named_episodes: numbers,
                    linked_episode_ids: stored_ids.into_iter().collect(),
                    target_episode_ids: Vec::new(),
                    refusal: Some(crate::episode_segments_refusal::PROTECTED),
                    conflicting_file_id: None,
                },
                link_move: None,
            });
            continue;
        }
        if scryer_domain::is_disc_image(Path::new(file_path)) {
            continue;
        }
        let Some((season, numbers, name)) = named_position(file_path) else {
            plan.files_not_judged += 1;
            continue;
        };
        plan.files_examined += 1;
        // The bare name is read, never the path: what the folder says is not
        // the file's own statement, and reading a folder would touch the disk.
        let fresh = parse_library_filename_with_index(
            &LibraryFilenameParseInput {
                path: Path::new(name),
                display_name: None,
                library_root: None,
                title: Some(title),
                facet: Some(&title.facet),
                collections,
                series_movie_links,
                episodes,
                existing_record: None,
                mode: LibraryFilenameParseMode::TitleScan,
                fallback_policy: LibraryFilenameFallbackPolicy::WhenNeeded,
                anime_numbering_bridge: bridge,
            },
            Some(&index),
        );
        let fresh_ids = fresh
            .target_episodes()
            .into_iter()
            .map(|episode| episode.id)
            .collect::<BTreeSet<_>>();
        if fresh_ids == stored_ids {
            plan.files_consistent += 1;
            continue;
        }

        let mut literal_ids = BTreeSet::new();
        let mut literal_missing = false;
        let mut literal_shared = false;
        for number in &numbers {
            match by_position.get(&(season, *number)).map(Vec::as_slice) {
                Some([episode]) => {
                    literal_ids.insert(episode.id.clone());
                }
                Some(_) => literal_shared = true,
                None => literal_missing = true,
            }
        }
        let literal_known = !literal_missing && !literal_shared;
        let by_id = &episodes_by_id;
        let literal_episodes = || {
            literal_ids
                .iter()
                .filter_map(move |id| by_id.get(id.as_str()).copied())
        };
        let anime_first_season = title.facet == MediaFacet::Anime && season == 1;
        let reason = if row.original_file_path.is_some() {
            Some(refusal::IMPORTED_FILE)
        } else if !row.series_movie_link_ids.is_empty() {
            Some(refusal::UNSUPPORTED_FILE)
        } else if title.facet == MediaFacet::Series && season == 0 {
            Some(refusal::SERIES_SPECIAL)
        } else if literal_missing {
            Some(refusal::LITERAL_EPISODE_MISSING)
        } else if literal_shared || fresh.confident_episode_target().is_none() {
            Some(refusal::NAME_AMBIGUOUS)
        } else if title.facet == MediaFacet::Anime && bridge.is_none() && season != 1 {
            Some(refusal::SEASON_NUMBERING_UNPROVEN)
        } else if fresh_ids != literal_ids {
            Some(refusal::TRANSLATED_NUMBERING)
        } else if anime_first_season
            && literal_episodes().any(|episode| {
                episode_number(episode.absolute_number.as_deref()).is_some_and(|absolute| {
                    Some(absolute) != episode_number(episode.episode_number.as_deref())
                })
            })
        {
            Some(refusal::ABSOLUTE_NUMBER_DISAGREES)
        } else if literal_episodes().any(shares_provider_id) {
            Some(refusal::DUPLICATE_EPISODE_ROW)
        } else {
            None
        };
        let item = EpisodeLinkRepairItem {
            file_id: file_id.to_string(),
            file_path: file_path.to_string(),
            named_season: season,
            named_episodes: numbers,
            linked_episode_ids: stored_ids.iter().cloned().collect(),
            target_episode_ids: if literal_known {
                literal_ids.iter().cloned().collect()
            } else {
                Vec::new()
            },
            refusal: reason,
            conflicting_file_id: None,
        };
        if reason.is_some() {
            refused.push(PlannedFile {
                item,
                link_move: None,
            });
            continue;
        }
        let expected_links = stored.by_file[file_id]
            .links
            .iter()
            .map(|(episode_id, role)| (episode_id.clone(), *role))
            .collect();
        moved.push(PlannedFile {
            item,
            link_move: Some(EpisodeLinkMove {
                file_id: file_id.to_string(),
                expected_profile_slot: Some(row.profile_slot.clone()),
                expected_links,
                links: stored.settle(file_id, &literal_ids),
            }),
        });
    }
    let batch_refusals = stored.batch_refusals(
        moved.iter().filter_map(|file| file.link_move.as_ref()),
        |(episode_id, _)| {
            title.monitored
                && episodes_by_id
                    .get(episode_id.as_str())
                    .is_some_and(|episode| episode.monitored)
        },
    );
    let mut accepted = Vec::new();
    for (mut file, refusal) in moved.into_iter().zip(batch_refusals) {
        if let Some((reason, conflict)) = refusal {
            file.item.refusal = Some(reason);
            file.item.conflicting_file_id = conflict;
            file.link_move = None;
            refused.push(file);
        } else {
            accepted.push(file);
        }
    }
    refused.sort_unstable_by(|a, b| {
        (&a.item.file_path, &a.item.file_id).cmp(&(&b.item.file_path, &b.item.file_id))
    });
    let moved = accepted;
    for file in &moved {
        if let Some(link_move) = &file.link_move {
            for (episode_id, _) in link_move.expected_links.iter().chain(&link_move.links) {
                if let Some(episode) = episodes_by_id.get(episode_id.as_str()) {
                    plan.coordinates
                        .entry(episode_id.clone())
                        .or_insert_with(|| {
                            (
                                episode.season_number.clone(),
                                episode.episode_number.clone(),
                            )
                        });
                }
            }
        }
    }
    plan.files = moved;
    plan.files.append(&mut refused);
    plan.episodes_left_without_primary = stored.episodes_left_without_primary(&plan.moves());
    plan
}

fn count_refusals(reasons: &[&'static str]) -> Vec<EpisodeLinkRepairRefusalCount> {
    let mut counts = BTreeMap::<&'static str, usize>::new();
    for reason in reasons {
        *counts.entry(*reason).or_default() += 1;
    }
    counts
        .into_iter()
        .map(|(reason, files)| EpisodeLinkRepairRefusalCount { reason, files })
        .collect()
}

impl AppUseCase {
    /// What a repair of `title_id` would move and what it would refuse.
    /// Writes nothing and reads no disk.
    pub async fn preview_episode_link_repair(
        &self,
        actor: &User,
        title_id: &str,
        limit: Option<usize>,
        offset: usize,
    ) -> AppResult<EpisodeLinkRepairPreview> {
        let title = self.episode_link_repair_title(actor, title_id).await?;
        let plan = self.episode_link_repair_plan(&title).await?;
        let limit = limit.unwrap_or(DEFAULT_ITEM_LIMIT).clamp(1, MAX_ITEM_LIMIT);
        let files_to_move = plan.moves().len();
        Ok(EpisodeLinkRepairPreview {
            fingerprint: plan.fingerprint(&title.id),
            title_id: title.id,
            files_examined: plan.files_examined,
            files_consistent: plan.files_consistent,
            files_not_judged: plan.files_not_judged,
            files_to_move,
            files_refused: plan.files.len() - files_to_move,
            refusals: plan.refusals(),
            episodes_left_without_primary: plan.episodes_left_without_primary,
            total_items: plan.files.len(),
            items: plan
                .files
                .into_iter()
                .skip(offset)
                .take(limit)
                .map(|file| file.item)
                .collect(),
        })
    }

    /// Write the moves of the preview `fingerprint` names, and record them in
    /// the title's history. Only episode links change: nothing is renamed,
    /// moved, deleted, promoted to primary, searched or grabbed. With nothing
    /// to move, nothing is written.
    pub async fn apply_episode_link_repair(
        &self,
        actor: &User,
        title_id: &str,
        fingerprint: &str,
    ) -> AppResult<EpisodeLinkRepairRun> {
        let title = self.episode_link_repair_title(actor, title_id).await?;
        let _location_guard = self
            .acquire_location_title_mutation(
                &crate::location::ownership_guard::EPISODE_LINK_REPAIR_ENTRY,
                &title.id,
            )
            .await?;
        let _title_guard = self.episode_link_repair_guard(&title.id).await?;
        let plan = self.episode_link_repair_plan(&title).await?;
        if plan.fingerprint(&title.id) != fingerprint.trim() {
            return Err(AppError::validation_refused(
                refusal::PREVIEW_STALE,
                "the title changed since this repair was previewed; preview it again",
            ));
        }
        let moved = plan
            .files
            .iter()
            .filter(|file| file.link_move.is_some())
            .map(|file| {
                (
                    file.item.file_id.clone(),
                    file.item.file_path.clone(),
                    file.item.linked_episode_ids.clone(),
                    file.item.target_episode_ids.clone(),
                )
            })
            .collect::<Vec<_>>();
        let refusals = plan.refusals();
        let files_refused = plan.files.len() - moved.len();
        self.write_episode_link_moves(
            actor,
            &title,
            plan.moves(),
            None,
            moved,
            files_refused,
            refusals,
            plan.episodes_left_without_primary,
        )
        .await
    }

    /// Put back the links one repair run moved, file by file, wherever the
    /// file still has exactly the links that run left. The revert is a run of
    /// its own, recorded and revertible the same way.
    pub async fn revert_episode_link_repair(
        &self,
        actor: &User,
        title_id: &str,
        repair_id: &str,
    ) -> AppResult<EpisodeLinkRepairRun> {
        let title = self.episode_link_repair_title(actor, title_id).await?;
        let _location_guard = self
            .acquire_location_title_mutation(
                &crate::location::ownership_guard::EPISODE_LINK_REPAIR_ENTRY,
                &title.id,
            )
            .await?;
        let _title_guard = self.episode_link_repair_guard(&title.id).await?;
        let run = self
            .episode_link_repair_run_events(&title.id, repair_id.trim())
            .await?;
        if run.is_empty() {
            return Err(AppError::validation_refused(
                refusal::RUN_NOT_FOUND,
                "this title's history has no episode link repair with that id",
            ));
        }
        let episodes = self
            .services
            .catalog
            .shows
            .list_episodes_for_title(&title.id)
            .await?;
        let episodes_by_id = episodes
            .iter()
            .map(|episode| (episode.id.as_str(), episode))
            .collect::<HashMap<_, _>>();
        let rows = self
            .services
            .library
            .media_files
            .list_media_files_for_title(&title.id)
            .await?;
        let inactive = self
            .services
            .library
            .media_files
            .list_inactive_episode_primaries(&title.id)
            .await?;
        let ids = run
            .iter()
            .map(|change| change.file_id.clone())
            .collect::<Vec<_>>();
        let segmented = self
            .services
            .library
            .media_files
            .protected_episode_segment_files(&ids)
            .await?;
        let stored = StoredLinks::read(&rows, &inactive);
        let mut protected = HashSet::new();
        let mut candidates = Vec::new();
        let mut refused = Vec::new();
        for change in run {
            if segmented.contains(&change.file_id) {
                refused.push(crate::episode_segments_refusal::PROTECTED);
                continue;
            }
            let file = stored.by_file.get(change.file_id.as_str());
            let original_slot = change
                .profile_slot
                .as_deref()
                .or_else(|| file.map(|file| file.row.profile_slot.as_str()));
            let before_run = roles_from_history(change.before);
            if let Some(slot) = original_slot {
                protected.extend(
                    before_run
                        .iter()
                        .filter(|(_, role)| role.is_primary())
                        .map(|(id, _)| (id.clone(), slot.to_string())),
                );
            }
            let Some(file) = file else {
                refused.push(refusal::LINKS_CHANGED);
                continue;
            };
            let left_by_run = roles_from_history(change.after);
            let expected_links = file
                .links
                .iter()
                .map(|(episode_id, role)| (episode_id.clone(), *role))
                .collect::<Vec<_>>();
            if expected_links != left_by_run
                || file.row.original_file_path.is_some()
                || !file.row.series_movie_link_ids.is_empty()
                || original_slot != Some(file.row.profile_slot.as_str())
            {
                refused.push(refusal::LINKS_CHANGED);
                continue;
            }
            if !before_run
                .iter()
                .all(|(episode_id, _)| episodes_by_id.contains_key(episode_id.as_str()))
            {
                refused.push(refusal::EPISODE_GONE);
                continue;
            }
            candidates.push(EpisodeLinkMove {
                file_id: change.file_id,
                expected_profile_slot: Some(file.row.profile_slot.clone()),
                expected_links,
                links: before_run,
            });
        }
        let batch_refusals =
            stored.batch_refusals(candidates.iter(), |scope| protected.contains(scope));
        let mut moves = Vec::new();
        let mut moved = Vec::new();
        for (link_move, refusal) in candidates.into_iter().zip(batch_refusals) {
            if let Some((reason, _)) = refusal {
                refused.push(reason);
                continue;
            }
            moved.push((
                link_move.file_id.clone(),
                stored.by_file[link_move.file_id.as_str()]
                    .row
                    .file_path
                    .clone(),
                link_move
                    .expected_links
                    .iter()
                    .map(|(id, _)| id.clone())
                    .collect(),
                link_move.links.iter().map(|(id, _)| id.clone()).collect(),
            ));
            moves.push(link_move);
        }
        let left_without_primary = stored.episodes_left_without_primary(&moves);
        self.write_episode_link_moves(
            actor,
            &title,
            moves,
            Some(protected),
            moved,
            refused.len(),
            count_refusals(&refused),
            left_without_primary,
        )
        .await
    }

    /// The title a repair acts on, once the actor may manage it.
    async fn episode_link_repair_title(&self, actor: &User, title_id: &str) -> AppResult<Title> {
        let title = self
            .services
            .catalog
            .titles
            .get_by_id(title_id)
            .await?
            .ok_or_else(|| {
                AppError::not_found_reason(
                    crate::error_reasons::catalog::TITLE_NOT_FOUND,
                    format!("title {title_id}"),
                )
            })?;
        self.require_library_permission(
            actor,
            &title.library_id,
            scryer_domain::LibraryPermission::ManageTitles,
        )
        .await?;
        if !matches!(title.facet, MediaFacet::Series | MediaFacet::Anime) {
            return Err(AppError::validation_refused(
                refusal::NOT_EPISODIC_TITLE,
                "only series and anime titles have episode links to repair",
            ));
        }
        Ok(title)
    }

    /// Reassignments and repairs of one title's files run one at a time.
    pub(super) async fn episode_link_repair_guard(
        &self,
        title_id: &str,
    ) -> AppResult<tokio::sync::OwnedMutexGuard<()>> {
        self.runtime
            .jobs
            .interactive_operation_guards
            .try_acquire(&format!("episode-file-reassign:{title_id}"))
            .await
            .ok_or_else(|| {
                AppError::LocationOperationBusy(format!(
                    "another operation is already reassigning files for title {title_id}"
                ))
            })
    }

    /// Plan from one read of the title's catalog and files. Any failed read
    /// fails the plan: a repair trusts the name completely, so it never acts
    /// on a partial catalog.
    async fn episode_link_repair_plan(&self, title: &Title) -> AppResult<EpisodeLinkRepairPlan> {
        let shows = &self.services.catalog.shows;
        let collections = shows.list_collections_for_title(&title.id).await?;
        let series_movie_links = shows.list_series_movie_links_for_title(&title.id).await?;
        let episodes = shows.list_episodes_for_title(&title.id).await?;
        let bridge = shows.get_anime_numbering_bridge(&title.id).await?;
        let rows = self
            .services
            .library
            .media_files
            .list_media_files_for_title(&title.id)
            .await?;
        let inactive = self
            .services
            .library
            .media_files
            .list_inactive_episode_primaries(&title.id)
            .await?;
        let ids = rows.iter().map(|row| row.id.clone()).collect::<Vec<_>>();
        let segmented = self
            .services
            .library
            .media_files
            .protected_episode_segment_files(&ids)
            .await?;
        let title = title.clone();
        tokio::task::spawn_blocking(move || {
            plan_episode_link_repair(
                &title,
                &collections,
                &series_movie_links,
                &episodes,
                bridge.as_ref(),
                &rows,
                &inactive,
                &segmented,
            )
        })
        .await
        .map_err(|error| AppError::Repository(format!("episode link repair plan: {error}")))
    }

    /// Read the header and all of its blocks through the unique event ID.
    async fn episode_link_repair_run_events(
        &self,
        title_id: &str,
        repair_id: &str,
    ) -> AppResult<Vec<EpisodeLinkRepairFileChange>> {
        let correlation = repair_correlation_id(repair_id);
        let repo = &self.services.events.domain_events;
        let payload = |event: scryer_domain::DomainEvent| {
            if event.title_id.as_deref() == Some(title_id)
                && event.correlation_id.as_deref() == Some(correlation.as_str())
                && let DomainEventPayload::MediaFileReassigned(data) = event.payload
            {
                return Some(data);
            }
            None
        };
        let Some(header) = repo.get_by_event_id(&correlation).await?.and_then(payload) else {
            return Ok(Vec::new());
        };
        let mut changes = header.episode_link_repair.unwrap_or_default();
        let Some(count) = header.episode_link_repair_blocks else {
            return Ok(changes);
        };
        let incomplete = || {
            AppError::validation_refused(
                refusal::RUN_NOT_FOUND,
                "the episode link repair history is incomplete",
            )
        };
        if count == 0 || changes.len() != 1 || changes[0].file_id != header.file_id {
            return Err(incomplete());
        }
        // Read bounded pages by ID and restore their logical order.
        for start in (1..count).step_by(1000) {
            let ids = (start..count.min(start.saturating_add(1000)))
                .map(|index| episode_link_repair_block_id(&correlation, index))
                .collect::<Vec<_>>();
            let mut blocks = repo
                .get_by_event_ids(&ids)
                .await?
                .into_iter()
                .map(|event| (event.event_id.clone(), event))
                .collect::<HashMap<_, _>>();
            for id in ids {
                let block = blocks
                    .remove(&id)
                    .and_then(payload)
                    .ok_or_else(incomplete)?;
                let part = block.episode_link_repair.ok_or_else(incomplete)?;
                if part.len() != 1 || part[0].file_id != block.file_id {
                    return Err(incomplete());
                }
                changes.extend(part);
            }
        }
        Ok(changes)
    }

    /// Write `moves` and record one history event per moved file. Does not
    /// rename anything and does not ask acquisition to look at the title.
    #[allow(clippy::too_many_arguments)]
    async fn write_episode_link_moves(
        &self,
        actor: &User,
        title: &Title,
        moves: Vec<EpisodeLinkMove>,
        revert_primary_scopes: Option<HashSet<PrimaryScope>>,
        moved: Vec<(String, String, Vec<String>, Vec<String>)>,
        files_refused: usize,
        refusals: Vec<EpisodeLinkRepairRefusalCount>,
        episodes_left_without_primary: Vec<String>,
    ) -> AppResult<EpisodeLinkRepairRun> {
        if moves.is_empty() {
            return Ok(EpisodeLinkRepairRun {
                title_id: title.id.clone(),
                repair_id: None,
                files_moved: 0,
                files_refused,
                refusals,
                episodes_left_without_primary: Vec::new(),
            });
        }
        let repair_id = Id::new().0;
        let correlation = repair_correlation_id(&repair_id);
        let files_moved = moved.len();
        let mut events = moved
            .into_iter()
            .map(|(file_id, file_path, previous_episode_ids, episode_ids)| {
                new_title_domain_event(
                    actor,
                    title,
                    super::episode_file_reassign::media_file_reassigned_payload(
                        title,
                        &file_id,
                        &file_path,
                        &file_path,
                        previous_episode_ids,
                        episode_ids,
                        Vec::new(),
                    ),
                )
            })
            .collect::<Vec<_>>();
        record_episode_link_repair(
            &mut events,
            &correlation,
            moves.iter().map(|link_move| EpisodeLinkRepairFileChange {
                file_id: link_move.file_id.clone(),
                profile_slot: link_move
                    .expected_profile_slot
                    .as_ref()
                    .map(|slot| slot.as_str().to_string()),
                before: roles_for_history(&link_move.expected_links),
                after: roles_for_history(&link_move.links),
            }),
        );
        events
            .iter_mut()
            .for_each(crate::url_redaction::redact_new_domain_event);
        let outcome = self
            .services
            .library
            .media_files
            .move_file_episode_links(&EpisodeLinkMoveRequest {
                title_id: title.id.clone(),
                revert_primary_scopes,
                moves,
                events,
            })
            .await?;
        match outcome {
            EpisodeLinkMoveOutcome::Moved { events } => {
                self.publish_stored_domain_events(&events).await
            }
            EpisodeLinkMoveOutcome::Stale { file_id } => {
                return Err(AppError::validation_refused_with_facts(
                    refusal::PREVIEW_STALE,
                    "a file changed while the repair was being written; nothing was changed",
                    vec![RefusalFact::new(refusal::FILE_ID_FACT, file_id)],
                ));
            }
            EpisodeLinkMoveOutcome::SourceNeedsPrimary {
                episode_id,
                profile_slot,
            } => {
                return Err(AppError::validation_refused_with_facts(
                    refusal::SOURCE_NEEDS_PRIMARY,
                    "a monitored episode would lose its primary file in a quality profile",
                    vec![
                        RefusalFact::new("episodeId", episode_id),
                        RefusalFact::new("profileSlot", profile_slot),
                    ],
                ));
            }
        }
        self.emit_title_updated_activity(actor, title).await;
        info!(
            title_id = %title.id,
            repair_id = %repair_id,
            files_moved,
            files_refused,
            "episode links repaired"
        );
        Ok(EpisodeLinkRepairRun {
            title_id: title.id.clone(),
            repair_id: Some(repair_id),
            files_moved,
            files_refused,
            refusals,
            episodes_left_without_primary,
        })
    }
}

fn roles_for_history(links: &[(String, MediaFileRole)]) -> Vec<EpisodeLinkRepairLink> {
    links
        .iter()
        .map(|(id, role)| EpisodeLinkRepairLink {
            episode_id: id.clone(),
            primary: role.is_primary(),
        })
        .collect()
}

fn roles_from_history(links: Vec<EpisodeLinkRepairLink>) -> Vec<(String, MediaFileRole)> {
    links
        .into_iter()
        .map(|link| {
            let role = if link.primary {
                MediaFileRole::Primary
            } else {
                MediaFileRole::Additional
            };
            (link.episode_id, role)
        })
        .collect()
}
