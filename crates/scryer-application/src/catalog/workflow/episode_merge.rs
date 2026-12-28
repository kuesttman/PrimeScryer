//! Doubled episode merge: what folding the rows a provider's renumbering
//! doubled would do to one title, and doing it on demand.
//!
//! The metadata refresh already does this, unannounced. This is the same union
//! made visible: the same planner, the same proof of what the old numbers mean,
//! the same filter and the same store merge. Only the row part of a refresh
//! happens: kept rows take the numbers the provider names and the doubled ones
//! go into them. No text, id or monitoring is rewritten, no episode is added
//! and no file is touched.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use super::*;
use crate::catalog::facets::handler::HydrationResult;
use crate::catalog::workflow::episode_identity::{self, EpisodeRowMatcher, EpisodeRowPlan};
use crate::episode_merge_refusal as refusal;
use crate::{
    EpisodeMergeFileChange, EpisodeMergePair, EpisodeMergePreview, EpisodeMergeRefusalCount,
    EpisodeMergeRenumbering, EpisodeMergeRun, EpisodeMergeSeason, EpisodeRowNumber, MediaFileRole,
};
use scryer_domain::{Episode, LibraryNumbering, ReleaseNumbering};

/// Items of each list returned when the caller names no limit.
const DEFAULT_ITEM_LIMIT: usize = 200;
/// The most items of each list one call returns.
const MAX_ITEM_LIMIT: usize = 1000;

/// A kept row that takes the number the provider names, and the write.
struct Renumber {
    shown: EpisodeMergeRenumbering,
    update: EpisodeUpdate,
}

/// What a merge of one title does, derived from one provider answer and one
/// read of the catalog.
struct MergePlan {
    numbering: ProvenReleaseNumbering,
    numbering_changed: bool,
    merges: Vec<EpisodeMerge>,
    renumber: Vec<Renumber>,
    pairs: Vec<EpisodeMergePair>,
    file_changes: Vec<EpisodeMergeFileChange>,
    emptied_seasons: Vec<EpisodeMergeSeason>,
    /// What this plan read; its paths are those of `file_changes`.
    approval: crate::EpisodeUnionApproval,
}

impl MergePlan {
    /// Names exactly what an apply would write, so it writes what the operator
    /// was shown or nothing.
    fn fingerprint(&self, title_id: &str) -> String {
        let mut hasher = blake3::Hasher::new();
        let mut field = |text: &str| {
            hasher.update(&(text.len() as u64).to_le_bytes());
            hasher.update(text.as_bytes());
        };
        field(title_id);
        field(&self.pairs.len().to_string());
        for pair in &self.pairs {
            for text in [
                pair.from_episode_id.as_str(),
                &pair.into_episode_id,
                &pair.from_season,
                &pair.from_episode,
                &pair.into_season,
                &pair.into_episode,
                pair.refusal.unwrap_or_default(),
            ] {
                field(text);
            }
        }
        field(&self.renumber.len().to_string());
        for row in &self.renumber {
            for text in [
                &row.shown.episode_id,
                &row.shown.from_season,
                &row.shown.from_episode,
                &row.shown.to_season,
                &row.shown.to_episode,
                row.update.collection_id.as_deref().unwrap_or_default(),
                row.update
                    .episode_type
                    .as_ref()
                    .map(|kind| kind.as_str())
                    .unwrap_or_default(),
            ] {
                field(text);
            }
        }
        field(&self.file_changes.len().to_string());
        for change in &self.file_changes {
            for text in [
                change.file_id.as_str(),
                &change.file_path,
                &change.from_episode_id,
                &change.into_episode_id,
                change.role_before.as_str(),
                change.role_after.as_str(),
            ] {
                field(text);
            }
        }
        for season in &self.emptied_seasons {
            field(&season.collection_id);
        }
        // What the stored release order becomes, when this writes it.
        if self.numbering_changed {
            field(&bridge_text(self.numbering.bridge.as_ref()));
        }
        hasher.finalize().to_hex().to_string()
    }
}

/// The stored fields of a bridge, in one fixed order.
fn bridge_text(bridge: Option<&scryer_domain::AnimeNumberingBridge>) -> String {
    bridge.map_or_else(String::new, |bridge| {
        serde_json::json!([
            bridge.source.as_str(),
            bridge.corroborating_order,
            bridge.seasons,
        ])
        .to_string()
    })
}

fn refused(reason: &'static str, sentence: &str) -> AppError {
    AppError::validation_refused(reason, sentence)
}

fn position_text(row: &Episode) -> (String, String) {
    (
        row.season_number.clone().unwrap_or_default(),
        row.episode_number.clone().unwrap_or_default(),
    )
}

/// The rows that share a provider id with an episode the answer names at a
/// position another row holds, plus every planned merge: what the operator
/// would call a doubled episode. Each pair carries why it stays, or nothing.
fn doubled_pairs(
    plan: &EpisodeRowPlan,
    mergeable: &[EpisodeMerge],
    numbering: &ProvenReleaseNumbering,
    named: &[EpisodeMetadata],
    stored: &[Episode],
) -> Vec<EpisodeMergePair> {
    let by_id = stored
        .iter()
        .map(|row| (row.id.as_str(), row))
        .collect::<HashMap<_, _>>();
    let mut at_position = HashMap::<(String, String), &Episode>::new();
    for row in stored {
        at_position.entry(position_text(row)).or_insert(row);
    }
    let mut by_tmdb = HashMap::<String, (String, String)>::new();
    let mut by_tvdb = HashMap::<String, (String, String)>::new();
    let mut named_positions = HashSet::new();
    for episode in named {
        let position = (
            episode.season_number.to_string(),
            episode.episode_number.to_string(),
        );
        if let Some(id) = episode.tmdb_id.filter(|id| *id > 0) {
            by_tmdb.entry(id.to_string()).or_insert(position.clone());
        }
        if episode.tvdb_id > 0 {
            by_tvdb
                .entry(episode.tvdb_id.to_string())
                .or_insert(position.clone());
        }
        named_positions.insert(position);
    }
    let named_seasons = named
        .iter()
        .map(|episode| episode.season_number)
        .collect::<HashSet<_>>();
    let merge_into = plan
        .merges
        .iter()
        .map(|merge| (merge.from.as_str(), merge.into.as_str()))
        .collect::<HashMap<_, _>>();
    let goes = mergeable
        .iter()
        .map(|merge| merge.from.as_str())
        .collect::<HashSet<_>>();
    let kept_rows = plan
        .rows
        .values()
        .map(String::as_str)
        .collect::<HashSet<_>>();
    let position_by_row = plan
        .rows
        .iter()
        .map(|(position, id)| (id.as_str(), position))
        .collect::<HashMap<_, _>>();

    let mut pairs = Vec::new();
    for row in stored {
        let id = row.id.as_str();
        if kept_rows.contains(id) {
            continue;
        }
        let (into, reason) = if let Some(into) = merge_into.get(id) {
            let Some(into) = by_id.get(into) else {
                continue;
            };
            (*into, None)
        } else {
            let position = row
                .tmdb_id
                .as_ref()
                .and_then(|id| by_tmdb.get(id.trim()))
                .or_else(|| row.tvdb_id.as_ref().and_then(|id| by_tvdb.get(id.trim())));
            let Some(position) = position else {
                continue;
            };
            let into = plan
                .rows
                .get(position)
                .and_then(|kept| by_id.get(kept.as_str()))
                .or_else(|| at_position.get(position));
            let Some(into) = into.filter(|into| into.id != row.id) else {
                continue;
            };
            let own = position_text(row);
            let reason = if !plan.held.contains(position)
                && own != *position
                && named_positions.contains(&own)
            {
                refusal::NUMBER_REUSED
            } else {
                refusal::IDS_DISAGREE
            };
            (*into, Some(reason))
        };
        let (from_season, from_episode) = position_text(row);
        let (into_season, into_episode) = position_by_row
            .get(into.id.as_str())
            .map(|position| (*position).clone())
            .unwrap_or_else(|| position_text(into));
        let refusal = reason.or_else(|| {
            if goes.contains(id) {
                return None;
            }
            let number = |season: &str, episode: &str| {
                Some((season.parse::<i32>().ok()?, episode.parse::<i32>().ok()?))
            };
            let (Some(old), Some(kept)) = (
                number(&from_season, &from_episode),
                number(&into_season, &into_episode),
            ) else {
                return Some(refusal::NUMBER_UNRESOLVED);
            };
            Some(if old.0 == 0 || kept.0 == 0 {
                refusal::SPECIAL
            } else if named_seasons.contains(&old.0) {
                refusal::SEASON_STILL_NAMED
            } else if numbering.pairs.get(&old).is_some_and(|to| *to != kept) {
                refusal::NUMBER_REUSED
            } else {
                refusal::NUMBER_UNRESOLVED
            })
        });
        pairs.push(EpisodeMergePair {
            from_episode_id: row.id.clone(),
            into_episode_id: into.id.clone(),
            from_season,
            from_episode,
            into_season,
            into_episode,
            refusal,
        });
    }
    pairs.sort_by_cached_key(|pair| {
        let number = |text: &str| text.parse::<i64>().unwrap_or(i64::MAX);
        (
            number(&pair.from_season),
            number(&pair.from_episode),
            pair.from_episode_id.clone(),
        )
    });
    pairs
}

/// The links a file of an episode has, and its quality profile.
type EpisodeFiles = HashMap<String, BTreeMap<String, (String, MediaFileRole)>>;

/// What the store's merge does to the file links, merge by merge: a file on
/// both rows keeps one link, and an episode keeps one primary per profile.
fn link_changes(
    merges: &[EpisodeMerge],
    links: &mut EpisodeFiles,
    mut primaries: HashSet<(String, String)>,
    paths: &HashMap<&str, &str>,
) -> Vec<EpisodeMergeFileChange> {
    let mut changes = Vec::new();
    for merge in merges {
        let Some(leaving) = links.remove(&merge.from) else {
            continue;
        };
        let staying = links.entry(merge.into.clone()).or_default();
        for (file_id, (slot, role)) in leaving {
            let kept_primary = (merge.into.clone(), slot.clone());
            let mut record = |from: &str, before: MediaFileRole, after: MediaFileRole| {
                changes.push(EpisodeMergeFileChange {
                    file_id: file_id.clone(),
                    file_path: paths
                        .get(file_id.as_str())
                        .map(|path| path.to_string())
                        .unwrap_or_default(),
                    from_episode_id: from.to_string(),
                    into_episode_id: merge.into.clone(),
                    role_before: before,
                    role_after: after,
                });
            };
            if let Some((_, staying_role)) = staying.get_mut(&file_id) {
                let before = *staying_role;
                if role.is_primary() && !before.is_primary() && !primaries.contains(&kept_primary) {
                    *staying_role = MediaFileRole::Primary;
                    primaries.insert(kept_primary);
                    record(&merge.into, before, MediaFileRole::Primary);
                }
                record(&merge.from, role, *staying_role);
                continue;
            }
            let after = if role.is_primary() && primaries.contains(&kept_primary) {
                MediaFileRole::Additional
            } else {
                role
            };
            if after.is_primary() {
                primaries.insert(kept_primary);
            }
            record(&merge.from, role, after);
            staying.insert(file_id, (slot, after));
        }
    }
    changes
}

impl AppUseCase {
    /// What a merge of `title_id` would fold, move and leave as it is, from the
    /// provider's answer of now. Writes nothing and reads no disk.
    pub async fn preview_episode_merge(
        &self,
        actor: &User,
        title_id: &str,
        limit: Option<usize>,
        offset: usize,
    ) -> AppResult<EpisodeMergePreview> {
        let title = self.episode_merge_title(actor, title_id).await?;
        let answer = self.episode_merge_answer(&title).await?;
        let plan = self.episode_merge_plan(&title, &answer).await?;
        let limit = limit.unwrap_or(DEFAULT_ITEM_LIMIT).clamp(1, MAX_ITEM_LIMIT);
        let page = |total: usize| offset.min(total)..offset.saturating_add(limit).min(total);
        let fingerprint = plan.fingerprint(&title.id);
        let mut refusals = BTreeMap::<&'static str, usize>::new();
        for reason in plan.pairs.iter().filter_map(|pair| pair.refusal) {
            *refusals.entry(reason).or_default() += 1;
        }
        Ok(EpisodeMergePreview {
            title_id: title.id,
            fingerprint,
            total_pairs: plan.pairs.len(),
            pairs_to_merge: plan.merges.len(),
            pairs_refused: plan.pairs.len().saturating_sub(plan.merges.len()),
            refusals: refusals
                .into_iter()
                .map(|(reason, pairs)| EpisodeMergeRefusalCount { reason, pairs })
                .collect(),
            total_file_changes: plan.file_changes.len(),
            total_renumbered: plan.renumber.len(),
            pairs: plan.pairs[page(plan.pairs.len())].to_vec(),
            file_changes: plan.file_changes[page(plan.file_changes.len())].to_vec(),
            renumbered: plan.renumber[page(plan.renumber.len())]
                .iter()
                .map(|row| row.shown.clone())
                .collect(),
            total_emptied_seasons: plan.emptied_seasons.len(),
            emptied_seasons: plan.emptied_seasons[page(plan.emptied_seasons.len())].to_vec(),
        })
    }

    /// Carry out the merge the preview `fingerprint` names, whenever the title
    /// was last refreshed. With no pair to fold, nothing is written.
    pub async fn apply_episode_merge(
        &self,
        actor: &User,
        title_id: &str,
        fingerprint: &str,
    ) -> AppResult<EpisodeMergeRun> {
        let title = self.episode_merge_title(actor, title_id).await?;
        let answer = self.episode_merge_answer(&title).await?;
        // The order a refresh of the title takes them in.
        let _hydration_guard = self
            .runtime
            .catalog
            .title_hydration_locks
            .acquire(&title.id)
            .await;
        // Exclusive: a scan holds its title while it resolves and links files.
        // Nothing below waits, so no holder can be waiting on this caller.
        let _location_guard = self
            .acquire_location_title_exclusive(
                &crate::location::ownership_guard::EPISODE_MERGE_ENTRY,
                &title.id,
                || {
                    refused(
                        refusal::TITLE_BUSY,
                        "a scan or another change of this title's files is running; try again \
                         when it ends",
                    )
                },
            )
            .await?;
        let _title_guard = self.episode_link_repair_guard(&title.id).await?;
        // A client can settle the transfer or bind a job before the submitter
        // has finished persisting the scope it still holds.
        let guards = &self.runtime.acquisition.download_submission_guards;
        let busy = || {
            refused(
                refusal::DOWNLOAD_BUSY,
                "a download of this title is still being submitted; try again shortly",
            )
        };
        let _download_guard = guards.try_acquire_title(&title.id).await.ok_or_else(busy)?;
        if matches!(
            guards.uncertain_claim(&title.id),
            Some(crate::services::UncertainDownloadSubmissionClaim::Accepted { .. })
        ) {
            return Err(busy());
        }
        // Read again: the numbering choice may have changed while waiting.
        let title = self.episode_merge_title(actor, title_id).await?;
        let plan = self.episode_merge_plan(&title, &answer).await?;
        if plan.fingerprint(&title.id) != fingerprint.trim() {
            return Err(refused(
                refusal::PREVIEW_STALE,
                "the title changed since this merge was previewed; preview it again",
            ));
        }
        self.in_catalog_numbering_pass(self.write_episode_merge(&title, plan, &actor.id))
            .await
    }

    pub async fn episode_merges(
        &self,
        actor: &User,
        title_id: &str,
        limit: Option<i32>,
        offset: Option<i32>,
        numbering: crate::EpisodeMergeNumberingSelection,
    ) -> AppResult<Vec<crate::EpisodeMergeRecord>> {
        let title = self.episode_merge_history_title(actor, title_id).await?;
        self.services
            .catalog
            .shows
            .list_episode_merges(
                &title.id,
                i64::from(limit.unwrap_or(50).clamp(1, 400)),
                i64::from(offset.unwrap_or(0).max(0)),
                numbering,
            )
            .await
    }

    pub async fn undo_episode_merge(
        &self,
        actor: &User,
        title_id: &str,
        target: crate::EpisodeMergeUndoTarget,
    ) -> AppResult<usize> {
        let title = self.episode_merge_history_title(actor, title_id).await?;
        let _hydration_guard = self
            .runtime
            .catalog
            .title_hydration_locks
            .acquire(&title.id)
            .await;
        let _location_guard = self
            .acquire_location_title_exclusive(
                &crate::location::ownership_guard::EPISODE_MERGE_UNDO_ENTRY,
                &title.id,
                || {
                    refused(
                        refusal::TITLE_BUSY,
                        "a scan or another change of this title's files is running; try again \
                         when it ends",
                    )
                },
            )
            .await?;
        let _title_guard = self.episode_link_repair_guard(&title.id).await?;
        let title = self.episode_merge_history_title(actor, title_id).await?;
        self.ensure_facet_enabled(&title.facet, "undoing an episode merge")
            .await?;
        let restored = self
            .in_catalog_numbering_pass(
                self.services
                    .catalog
                    .shows
                    .undo_episode_merge(&title.id, target),
            )
            .await?;
        self.runtime.acquisition.target_cache.mark_title(&title.id);
        self.invalidate_monitored_title_matcher().await;
        Ok(restored)
    }

    async fn write_episode_merge(
        &self,
        title: &Title,
        plan: MergePlan,
        requested_by: &str,
    ) -> AppResult<EpisodeMergeRun> {
        let mut run = EpisodeMergeRun {
            title_id: title.id.clone(),
            run_id: None,
            pairs_merged: 0,
            rows_renumbered: 0,
            refusals: Vec::new(),
        };
        let mut refusals = BTreeMap::<&'static str, usize>::new();
        for reason in plan.pairs.iter().filter_map(|pair| pair.refusal) {
            *refusals.entry(reason).or_default() += 1;
        }
        if !plan.merges.is_empty() {
            let renumber = plan
                .renumber
                .into_iter()
                .filter_map(|row| {
                    Some(EpisodeRowNumber {
                        episode_id: row.shown.episode_id,
                        season_number: row.shown.to_season,
                        episode_number: row.shown.to_episode,
                        collection_id: row.update.collection_id?,
                        episode_type: row.update.episode_type?,
                    })
                })
                .collect::<Vec<_>>();
            let mut approval = plan.approval;
            approval.paths = plan
                .file_changes
                .iter()
                .map(|change| (change.file_id.clone(), change.file_path.clone()))
                .collect();
            run.rows_renumbered = renumber.len();
            // One transaction: the rows are the only proof of the old numbers,
            // so what they mean never changes without them.
            let (retired, run_id) = self
                .services
                .catalog
                .shows
                .apply_episode_union(
                    &title.id,
                    plan.numbering_changed
                        .then_some(plan.numbering.bridge.as_ref()),
                    renumber,
                    &plan.merges,
                    &approval,
                    requested_by,
                )
                .await?;
            run.run_id = run_id;
            run.pairs_merged = retired.len();
            if plan.numbering_changed {
                self.invalidate_monitored_title_matcher().await;
            }
            self.after_episode_rows_merged(&title.id, retired.len());
        }
        run.refusals = refusals
            .into_iter()
            .map(|(reason, pairs)| EpisodeMergeRefusalCount { reason, pairs })
            .collect();
        Ok(run)
    }

    async fn episode_merge_title(&self, actor: &User, title_id: &str) -> AppResult<Title> {
        let title = self.episode_merge_history_title(actor, title_id).await?;
        self.ensure_facet_enabled(&title.facet, "merging episodes")
            .await?;
        Ok(title)
    }

    async fn episode_merge_history_title(&self, actor: &User, title_id: &str) -> AppResult<Title> {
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
            return Err(refused(
                refusal::NOT_EPISODIC_TITLE,
                "only series and anime titles have episode rows to merge",
            ));
        }
        Ok(title)
    }

    /// The provider's answer for one title, asked as a refresh asks it.
    async fn episode_merge_answer(&self, title: &Title) -> AppResult<HydrationResult> {
        let unavailable = || {
            refused(
                refusal::PROVIDER_UNAVAILABLE,
                "the metadata provider did not answer for this title",
            )
        };
        let series_ref = series_hydration_ref(&HydrationTarget {
            title: title.clone(),
            requested_tvdb_id: None,
            requested_movie_ref: None,
            sync_wanted_after_completion: false,
            source: HydrationSource::Interactive,
        })
        .ok_or_else(unavailable)?;
        let language = self
            .resolve_metadata_languages_for_titles(std::slice::from_ref(title))
            .await
            .remove(&title.id)
            .unwrap_or_else(|| "eng".to_string());
        let (series, _) = fetch_series_by_ref(
            self.services.library.metadata_gateway.as_ref(),
            &series_ref,
            &language,
            true,
            true,
        )
        .await
        .map_err(|error| {
            tracing::warn!(title_id = %title.id, error = %error, "episode merge: provider unavailable");
            unavailable()
        })?;
        Ok(crate::catalog::facets::handler::series_to_hydration_result(
            series, &language,
        ))
    }

    /// Plan from the answer and one read of the catalog. Any failed read fails
    /// the plan.
    async fn episode_merge_plan(
        &self,
        title: &Title,
        answer: &HydrationResult,
    ) -> AppResult<MergePlan> {
        if ReleaseNumbering::from_title_tags(&title.tags) != ReleaseNumbering::Auto
            || LibraryNumbering::from_title_tags(&title.tags) != LibraryNumbering::Official
        {
            return Err(refused(
                refusal::NUMBERING_PINNED,
                "this title's numbering was chosen by hand; its episode rows stay as they are",
            ));
        }
        let shows = &self.services.catalog.shows;
        let stored = shows.list_episodes_for_title(&title.id).await?;
        let named = &answer.episodes;
        if !episode_identity::may_reconcile_rows(&title.tags, &answer.seasons, named, &stored) {
            return Err(refused(
                refusal::ANSWER_INCOMPLETE,
                "the provider's answer lacks episodes of this title; nothing is merged from it",
            ));
        }
        let matcher = EpisodeRowMatcher::new(named, &stored);
        let doubtful = matcher.doubtful_rows();
        let in_use = if doubtful.is_empty() {
            HashSet::new()
        } else {
            shows
                .list_episode_ids_in_use(&title.id, &doubtful)
                .await?
                .into_iter()
                .collect()
        };
        let row_plan = matcher.plan(&in_use, true);
        // Read before the numbering is proven from it, so that a change in
        // between reads as a change.
        let bridge_before = shows.get_anime_numbering_bridge(&title.id).await?;
        let (numbering, numbering_changed) = self
            .proven_release_numbering(title, &row_plan, &stored, named)
            .await?
            .ok_or_else(|| {
                refused(
                    refusal::RELEASE_ORDER_CONFLICT,
                    "the stored release order reads the old numbers otherwise",
                )
            })?;

        // The plan is per title, so it reads the title's episodes and seasons
        // whole; of its files only the links of the rows to merge, and paths.
        let collections = shows.list_collections_for_title(&title.id).await?;
        let merge_rows = row_plan
            .merges
            .iter()
            .flat_map(|merge| [merge.from.clone(), merge.into.clone()])
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        let file_links = self
            .services
            .library
            .media_files
            .list_title_episode_file_links(&title.id, &merge_rows)
            .await?;

        // The catalog as it stands once the kept rows took their numbers.
        let (lookup, doubled) = row_plan.split_rows(stored.clone());
        let catalog = lookup
            .iter()
            .map(|((season, number), row)| {
                let mut row = row.clone();
                row.season_number = Some(season.clone());
                row.episode_number = Some(number.clone());
                row
            })
            .collect::<Vec<_>>();
        let mut merges =
            merges_release_numbers_reach(title, &row_plan.merges, &doubled, &catalog, &numbering);
        let mut pairs = doubled_pairs(&row_plan, &merges, &numbering, named, &stored);
        let kept_apart = shows
            .list_episode_merges_kept_apart(&title.id, &row_plan.merges)
            .await?
            .into_iter()
            .collect::<HashSet<_>>();
        merges.retain(|merge| !kept_apart.contains(&merge.from));
        for pair in &mut pairs {
            if kept_apart.contains(&pair.from_episode_id) {
                pair.refusal = Some(refusal::KEPT_APART);
            }
        }
        // The same filter the store applies inside its transaction.
        let held = shows
            .list_episode_merges_held_by_downloads(&title.id, &merges)
            .await?
            .into_iter()
            .collect::<HashSet<_>>();
        merges.retain(|merge| !held.contains(&merge.from));
        for pair in &mut pairs {
            if held.contains(&pair.from_episode_id) {
                pair.refusal = Some(refusal::OFFER_CONFLICT);
            }
        }

        let held = shows
            .list_episode_merges_held_by_disc_choices(&title.id, &merges)
            .await?
            .into_iter()
            .collect::<HashSet<_>>();
        merges.retain(|merge| !held.contains(&merge.from));
        for pair in &mut pairs {
            if held.contains(&pair.from_episode_id) {
                pair.refusal = Some(refusal::DISC_CONFLICT);
            }
        }

        let collection_of_season = collections
            .iter()
            .filter(|collection| {
                matches!(
                    collection.collection_type,
                    CollectionType::Season | CollectionType::Specials
                )
            })
            .map(|collection| (collection.collection_index.as_str(), collection.id.as_str()))
            .collect::<HashMap<_, _>>();
        let destinations = row_plan
            .rows
            .iter()
            .filter_map(|((season, _), id)| {
                let collection = collection_of_season.get(season.as_str())?;
                Some((id.clone(), collection.to_string()))
            })
            .collect::<Vec<_>>();
        let held = shows
            .list_episode_merges_held_by_pending_deletions(&title.id, &destinations, &merges)
            .await?
            .into_iter()
            .collect::<HashSet<_>>();
        merges.retain(|merge| !held.contains(&merge.from));
        for pair in &mut pairs {
            if held.contains(&pair.from_episode_id) {
                pair.refusal = Some(refusal::PENDING_DELETION);
            }
        }

        let held = self
            .services
            .library
            .media_files
            .episode_merges_conflicting_with_segments(&title.id, &merges)
            .await?;
        merges.retain(|merge| !held.contains(&merge.from));
        for pair in &mut pairs {
            if held.contains(&pair.from_episode_id) {
                pair.refusal = Some(crate::episode_segments_refusal::PROTECTED);
            }
        }

        // With nothing to fold, nothing is renumbered either.
        let mut renumber = Vec::new();
        if !merges.is_empty() {
            let by_id = stored
                .iter()
                .map(|row| (row.id.as_str(), row))
                .collect::<HashMap<_, _>>();
            let collection_by_season = collections
                .iter()
                .filter_map(|collection| {
                    let season = match collection.collection_type {
                        CollectionType::Season | CollectionType::Specials => {
                            collection.collection_index.as_str()
                        }
                        _ => return None,
                    };
                    Some((season, collection.id.as_str()))
                })
                .collect::<HashMap<_, _>>();
            let season_types = answer
                .seasons
                .iter()
                .map(|season| (season.number, season.episode_type.as_str()))
                .collect::<HashMap<_, _>>();
            for ((season, number), id) in &row_plan.rows {
                let Some(row) = by_id.get(id.as_str()) else {
                    continue;
                };
                let (from_season, from_episode) = position_text(row);
                if from_season == *season && from_episode == *number {
                    continue;
                }
                let season_number = season.parse::<i32>().unwrap_or_default();
                let collection_id = collection_by_season.get(season.as_str()).ok_or_else(|| {
                    refused(
                        refusal::SEASON_MISSING,
                        "a row has to move to a season this title does not have yet; \
                         refresh its metadata first",
                    )
                })?;
                let media_type = (title.facet == MediaFacet::Anime)
                    .then(|| {
                        answer
                            .anime_mappings
                            .iter()
                            .find(|mapping| mapping.thetvdb_season == Some(season_number))
                            .map(|mapping| mapping.anime_media_type.as_str())
                    })
                    .flatten();
                renumber.push(Renumber {
                    shown: EpisodeMergeRenumbering {
                        episode_id: id.clone(),
                        from_season,
                        from_episode,
                        to_season: season.clone(),
                        to_episode: number.clone(),
                    },
                    update: EpisodeUpdate {
                        season_number: Some(season.clone()),
                        episode_number: Some(number.clone()),
                        collection_id: Some(collection_id.to_string()),
                        episode_type: Some(derive_episode_type(
                            season_number,
                            season_types.get(&season_number).copied(),
                            media_type,
                        )),
                        ..Default::default()
                    },
                });
            }
            renumber.sort_by_cached_key(|row| {
                (
                    row.shown.to_season.parse::<i64>().unwrap_or(i64::MAX),
                    row.shown.to_episode.parse::<i64>().unwrap_or(i64::MAX),
                )
            });
        }

        let mut links = EpisodeFiles::new();
        let mut primaries = HashSet::new();
        let mut paths = HashMap::new();
        // A primary whose file is not live moves like any other and takes the
        // place; only its change is left out of the answer.
        for file in &file_links {
            let link = &file.link;
            let slot = link.profile_slot.as_str().to_string();
            if link.role.is_primary() {
                primaries.insert((link.episode_id.clone(), slot.clone()));
            } else if !file.live {
                continue;
            }
            if file.live {
                paths.insert(link.file_id.as_str(), file.file_path.as_str());
            }
            links
                .entry(link.episode_id.clone())
                .or_default()
                .insert(link.file_id.clone(), (slot, link.role));
        }
        let mut file_changes = link_changes(&merges, &mut links, primaries, &paths);
        file_changes.retain(|change| paths.contains_key(change.file_id.as_str()));
        // By file, keeping the order of one file's own changes, so the answer
        // and its fingerprint do not follow the order the pairs were read in.
        file_changes.sort_by(|a, b| a.file_id.cmp(&b.file_id));

        let retired = merges
            .iter()
            .map(|merge| merge.from.as_str())
            .collect::<HashSet<_>>();
        let moved_to = renumber
            .iter()
            .map(|row| {
                (
                    row.shown.episode_id.as_str(),
                    row.update.collection_id.as_deref(),
                )
            })
            .collect::<HashMap<_, _>>();
        let mut had = BTreeSet::new();
        let mut has = HashSet::new();
        for row in &stored {
            let Some(collection_id) = row.collection_id.as_deref() else {
                continue;
            };
            had.insert(collection_id);
            if !retired.contains(row.id.as_str()) {
                has.insert(
                    moved_to
                        .get(row.id.as_str())
                        .copied()
                        .flatten()
                        .unwrap_or(collection_id),
                );
            }
        }
        let mut emptied_seasons = collections
            .iter()
            .filter(|collection| {
                matches!(
                    collection.collection_type,
                    CollectionType::Season | CollectionType::Specials
                ) && had.contains(collection.id.as_str())
                    && !has.contains(collection.id.as_str())
            })
            .map(|collection| EpisodeMergeSeason {
                collection_id: collection.id.clone(),
                season_number: collection.collection_index.clone(),
            })
            .collect::<Vec<_>>();
        emptied_seasons
            .sort_by_cached_key(|season| season.season_number.parse::<i64>().unwrap_or(i64::MAX));
        let merged_rows = merges
            .iter()
            .flat_map(|merge| [merge.from.as_str(), merge.into.as_str()])
            .collect::<HashSet<_>>();
        let written_rows = renumber
            .iter()
            .map(|row| row.shown.episode_id.as_str())
            .chain(merged_rows.iter().copied())
            .collect::<HashSet<_>>();
        let approval = crate::EpisodeUnionApproval {
            paths: Vec::new(),
            links: file_links
                .iter()
                .filter(|file| merged_rows.contains(file.link.episode_id.as_str()))
                .map(|file| file.link.clone())
                .collect(),
            positions: stored
                .iter()
                .filter(|row| written_rows.contains(row.id.as_str()))
                .map(|row| {
                    let (season, number) = position_text(row);
                    (row.id.clone(), season, number)
                })
                .collect(),
            bridge: bridge_before,
        };
        Ok(MergePlan {
            approval,
            numbering,
            numbering_changed,
            merges,
            renumber,
            pairs,
            file_changes,
            emptied_seasons,
        })
    }
}
