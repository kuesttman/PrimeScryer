fn parsed_release_season_pack_season(parsed: &crate::ParsedReleaseMetadata) -> Option<u32> {
    parsed.episode.as_ref().and_then(|episode| {
        (episode.release_type == crate::ParsedEpisodeReleaseType::SeasonPack
            && !episode.is_season_extra)
            .then_some(episode.season)
            .flatten()
    })
}
fn candidate_is_season_pack_for_season(candidate: &IndexerSearchResult, season_num: u32) -> bool {
    let Some(parsed) = candidate.parsed_release_metadata.as_ref() else {
        return false;
    };

    parsed_release_season_pack_season(parsed) == Some(season_num)
}
fn literal_season_pack_is_available(
    candidate: &IndexerSearchResult,
    season: u32,
    cooled_episode_ids: &HashSet<String>,
    season_has_cooled_episodes: bool,
) -> bool {
    candidate_is_season_pack_for_season(candidate, season)
        && !match &candidate.coverage_scope {
            Some(SubmissionScope::EpisodeSet { episode_ids }) => {
                episode_ids.iter().any(|id| cooled_episode_ids.contains(id))
            }
            Some(SubmissionScope::Episode { episode_id }) => cooled_episode_ids.contains(episode_id),
            Some(SubmissionScope::Title) => !cooled_episode_ids.is_empty(),
            _ => season_has_cooled_episodes,
        }
}
fn candidate_is_season_evidence(
    candidate: &IndexerSearchResult,
    season: u32,
    has_tmdb_bridge: bool,
) -> bool {
    !candidate_is_season_pack_for_season(candidate, season)
        && !(has_tmdb_bridge
            && parsed_release_season_pack_season(&crate::parse_release_metadata(&candidate.title))
                .is_some_and(|literal_season| literal_season != season))
}
fn release_pack_matches_exact_scope(
    candidate: &IndexerSearchResult,
    release_season: u32,
    episode_ids: &[String],
) -> bool {
    let Some(SubmissionScope::EpisodeSet { episode_ids: covered }) = &candidate.coverage_scope else {
        return false;
    };
    let mut covered = covered.iter().map(String::as_str).collect::<Vec<_>>();
    covered.sort_unstable();
    covered.iter().copied().eq(episode_ids.iter().map(String::as_str))
        && parsed_release_season_pack_season(&crate::parse_release_metadata(&candidate.title))
            == Some(release_season)
}

#[derive(Clone, Debug, Default)]
struct FailedReleaseAttribution {
    title: Option<Title>,
    episode_ids: Vec<String>,
    collection_id: Option<String>,
}
fn release_quality_hint(source_title: Option<&str>) -> Option<String> {
    source_title.and_then(|title| crate::parse_release_metadata(title).quality)
}
async fn resolve_failed_release_attribution(
    app: &AppUseCase,
    title_id: Option<&str>,
    failed_submission: Option<&DownloadSubmission>,
    wanted_item: Option<&AcquisitionScopeState>,
    failed_collection_items: Option<&[AcquisitionScopeState]>,
) -> FailedReleaseAttribution {
    let title = match title_id {
        Some(title_id) => app
            .services
            .catalog
            .titles
            .get_by_id(title_id)
            .await
            .ok()
            .flatten(),
        None => None,
    };

    let mut attribution = FailedReleaseAttribution {
        title,
        ..Default::default()
    };

    if let Some(submission) = failed_submission {
        if let Some(episode_ids) = submission.scope.episode_ids() {
            for episode_id in episode_ids {
                push_unique_episode_id(&mut attribution.episode_ids, Some(episode_id));
            }
        }
        attribution.collection_id = submission.scope.collection_id().map(str::to_string);
    }

    if let Some(item) = wanted_item {
        push_unique_episode_id(&mut attribution.episode_ids, item.episode_id.as_deref());
        if attribution.collection_id.is_none() {
            attribution.collection_id = item.collection_id.clone();
        }
    }

    if let Some(items) = failed_collection_items {
        for item in items {
            push_unique_episode_id(&mut attribution.episode_ids, item.episode_id.as_deref());
            if attribution.collection_id.is_none() {
                attribution.collection_id = item.collection_id.clone();
            }
        }
    }

    attribution
}
pub(crate) fn download_submission_scope_for_release_title(
    item: &AcquisitionScopeState,
    episode: Option<&Episode>,
    release_title: &str,
) -> SubmissionScope {
    if item.media_type == "episode" {
        let parsed = crate::parse_release_metadata(release_title);
        if parsed.episode.as_ref().is_some_and(|episode| {
            episode.release_type == crate::ParsedEpisodeReleaseType::SeasonPack
        }) {
            return collection_download_submission_scope_for_wanted_item(item, episode);
        }
    }

    direct_download_submission_scope_for_wanted_item(item, episode)
}
/// What a scope stands for once its catalog lookups are done.
///
/// Scope intersection is asked in two places — "does this submission block that
/// wanted row" and "is this submission in flight for the scope I am about to
/// grab into" (D18) — and they must not answer differently, which they would if
/// each pattern-matched the enum in its own direction. Resolving the target side
/// to members first makes one predicate serve both.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct ScopeMembership<'a> {
    /// Episodes the scope covers. Empty for title and series-movie-link scopes.
    pub episode_ids: &'a [String],
    /// Collections those episodes belong to; usually one, empty when unresolved.
    pub collection_ids: &'a [String],
    pub series_movie_link_id: Option<&'a str>,
}

/// [`ScopeMembership`] with the lookups owned, for callers that resolve it once
/// and then borrow it per submission.
#[derive(Debug, Clone, Default)]
pub(crate) struct OwnedScopeMembership {
    pub episode_ids: Vec<String>,
    pub collection_ids: Vec<String>,
    pub series_movie_link_id: Option<String>,
}

impl OwnedScopeMembership {
    pub(crate) fn view(&self) -> ScopeMembership<'_> {
        ScopeMembership {
            episode_ids: &self.episode_ids,
            collection_ids: &self.collection_ids,
            series_movie_link_id: self.series_movie_link_id.as_deref(),
        }
    }
}

/// Does a submission's scope overlap the scope described by `target`?
pub(crate) fn submission_scope_intersects(
    submission: &SubmissionScope,
    target: &ScopeMembership<'_>,
) -> bool {
    let covers = |episode_id: &String| target.episode_ids.contains(episode_id);
    match submission {
        // An orphan grab occupies nothing.
        SubmissionScope::Orphan => false,
        // A title-scoped download is the whole title, so it covers everything
        // under it.
        SubmissionScope::Title => true,
        SubmissionScope::Episode { episode_id } => covers(episode_id),
        SubmissionScope::EpisodeSet { episode_ids } => episode_ids.iter().any(covers),
        SubmissionScope::SeriesMovie {
            series_movie_link_id,
        } => target.series_movie_link_id == Some(series_movie_link_id.as_str()),
        SubmissionScope::Collection { collection_id } => {
            target.collection_ids.iter().any(|id| id == collection_id)
        }
    }
}

pub(crate) fn submission_blocks_wanted_item(
    submission: &DownloadSubmission,
    item: &AcquisitionScopeState,
    episode_collection_id: Option<&str>,
) -> bool {
    let episode_ids: Vec<String> = if item.media_type == "episode" {
        item.episode_id.clone().into_iter().collect()
    } else {
        Vec::new()
    };
    let collection_ids: Vec<String> = if item.media_type == "episode" {
        episode_collection_id
            .map(str::to_string)
            .into_iter()
            .collect()
    } else {
        Vec::new()
    };
    submission_scope_intersects(
        &submission.scope,
        &ScopeMembership {
            episode_ids: &episode_ids,
            collection_ids: &collection_ids,
            series_movie_link_id: (item.media_type == "series_movie")
                .then_some(item.series_movie_link_id.as_deref())
                .flatten(),
        },
    )
}
fn resolved_failed_release_hint(failed_submission: Option<&DownloadSubmission>) -> Option<String> {
    failed_submission
        .and_then(|submission| normalize_release_attempt_hint(submission.source_hint.as_deref()))
}
async fn mark_wanted_item_failed_without_reacquire(
    app: &AppUseCase,
    item: &AcquisitionScopeState,
) -> AppResult<()> {
    app.services
        .workflow
        .acquisition_scope_states
        .update_acquisition_scope_status(
            &item.id,
            AcquisitionScopeStatus::Wanted.as_str(),
            item.last_search_at.as_deref(),
            None,
        )
        .await
        .map_err(|err| {
            warn!(
                wanted_item_id = item.id.as_str(),
                title_id = item.title_id.as_str(),
                error = %err,
                "failed to mark wanted item failed without scheduling reacquisition"
            );
            err
        })
}
#[derive(Default)]
struct FailedSeasonPackCoverage {
    literal_seasons: HashSet<u32>,
    translated_episode_ids: HashSet<String>,
}

impl FailedSeasonPackCoverage {
    fn record(
        &mut self,
        title: &Title,
        bridge: Option<&scryer_domain::AnimeNumberingBridge>,
        episodes: &[Episode],
        release_name: &str,
    ) {
        use crate::anime_numbering::{NumberingCandidateKind, NumberingResolution};
        let mut parsed = crate::parse_release_metadata(release_name);
        let Some(literal_season) = parsed_release_season_pack_season(&parsed) else {
            return;
        };
        match crate::anime_numbering::translate_release_numbering(bridge, title, episodes, &mut parsed, None) {
            NumberingResolution::Resolved(candidate) if candidate.kind == NumberingCandidateKind::TmdbRelease => {
                self.translated_episode_ids.extend(candidate.episode_ids);
            }
            NumberingResolution::Unchanged => {
                self.literal_seasons.insert(literal_season);
            }
            _ => {}
        }
    }
}

async fn load_recent_failed_season_pack_seasons_for_title(
    app: &AppUseCase,
    title: &Title,
    reads: &crate::acquisition::title_reads::TitleCatalogReads,
    now: &DateTime<Utc>,
) -> AppResult<FailedSeasonPackCoverage> {
    let title_id = &title.id;
    let cutoff = *now - Duration::minutes(FAILED_GRAB_RESEARCH_COOLDOWN_MINUTES);

    // Every hard failure writes a per-title blocklist entry, so the cooldown
    // reads recent entries (newest first) rather than the failed-attempt log,
    // which is history/audit only and never gates.
    let entries = match app
        .services
        .workflow
        .blocklist_repo
        .list_for_title(title_id, 200)
        .await
    {
        Ok(entries) => entries,
        Err(err) => {
            warn!(
                title_id,
                error = %err,
                "failed to load recent failed season pack blocklist entries"
            );
            return Ok(FailedSeasonPackCoverage::default());
        }
    };
    // The wanted subject has already loaded this bridge with error propagation.
    let bridge = reads.cached_anime_numbering_bridge()
        .filter(|bridge| bridge.source == scryer_domain::NumberingBridgeSource::TmdbRelease);
    let catalog = if bridge.is_some() {
        reads.episodes(app).await?
    } else {
        Arc::default()
    };
    let mut coverage = FailedSeasonPackCoverage::default();
    for entry in entries {
        if crate::quality_profile::parse_published_at(&entry.created_at)
            .is_some_and(|created_at| created_at >= cutoff)
        {
            coverage.record(title, bridge, &catalog, &entry.release_name);
        }
    }
    Ok(coverage)
}

/// Scopes read per page while collecting a title's mismatch-recovery scopes.
const MISMATCH_RECOVERY_PAGE_SIZE: i64 = 200;

impl AppUseCase {
    pub async fn trigger_title_mismatch_recovery_search(
        &self,
        actor: &User,
        title_id: &str,
    ) -> AppResult<usize> {
        let title = self
            .services
            .catalog
            .titles
            .get_by_id(title_id)
            .await?
            .ok_or_else(|| AppError::not_found_reason(crate::error_reasons::catalog::TITLE_NOT_FOUND, format!("title {title_id}")))?;
        self.require_library_permission(
            actor,
            &title.library_id,
            scryer_domain::LibraryPermission::ManageTitles,
        )
        .await?;
        // Every eligible scope is read, a page at a time in id order, before
        // any is re-opened. Each page starts after the last id of the one
        // before, so an update to a row between pages neither skips nor
        // repeats it.
        let mut items: Vec<AcquisitionScopeState> = Vec::new();
        loop {
            let page = self
                .services
                .workflow
                .acquisition_scope_states
                .list_mismatch_recovery_scopes_for_title(
                    title_id,
                    items.last().map(|item| item.id.as_str()),
                    MISMATCH_RECOVERY_PAGE_SIZE,
                )
                .await?;
            let last_page = (page.len() as i64) < MISMATCH_RECOVERY_PAGE_SIZE;
            items.extend(page);
            if last_page {
                break;
            }
        }

        for item in &items {
            // This operator-authorized recovery can change a title or alias
            // without changing the search fingerprint, so it must override
            // convergence and search every routed indexer again.
            self.reopen_wanted_scope_for_acquisition(item, CoverageReopen::All)
                .await;
        }

        Ok(items.len())
    }
}
impl AppUseCase {
    async fn queue_monitored_series_items_for_search(
        &self,
        title: &Title,
        _now: &DateTime<Utc>,
    ) -> AppResult<WantedSearchOutcome> {
        self.reopen_series_scopes_for_search(title, None).await
    }
}
impl AppUseCase {
    /// Re-open every fileless monitored episode scope of `title` (optionally
    /// restricted to one season) for acquisition: the derived target set already
    /// contains them; the re-open prunes all coverage so even converged scopes
    /// are searched again on the next cycle (§D5 — a trigger overrides
    /// convergence). Scopes with an in-flight grab are skipped.
    async fn reopen_series_scopes_for_search(
        &self,
        title: &Title,
        season_number: Option<&str>,
    ) -> AppResult<WantedSearchOutcome> {
        let collections = self
            .services
            .catalog
            .shows
            .list_collections_for_title(&title.id)
            .await?;

        let existing_files = self
            .services
            .library
            .media_files
            .list_media_files_for_title(&title.id)
            .await
            .unwrap_or_default()
            .into_iter()
            .filter(|file| file.role.is_primary())
            .collect::<Vec<_>>();
        let episodes_with_files: std::collections::HashSet<String> = existing_files
            .iter()
            .filter_map(|file| file.episode_id.clone())
            .collect();
        let mut outcome = WantedSearchOutcome::default();

        for collection in &collections {
            if !collection.monitored {
                continue;
            }

            let episodes = self
                .services
                .catalog
                .shows
                .list_episodes_for_collection(&collection.id)
                .await?;

            for episode in &episodes {
                if !episode.monitored || episodes_with_files.contains(&episode.id) {
                    continue;
                }
                if let Some(season) = season_number
                    && episode.season_number.as_deref() != Some(season)
                {
                    continue;
                }

                let item = match self
                    .services
                    .workflow
                    .acquisition_scope_states
                    .get_acquisition_scope_state_for_title(&title.id, Some(&episode.id))
                    .await?
                {
                    Some(item) => {
                        if item.status == AcquisitionScopeStatus::Grabbed {
                            continue;
                        }
                        item
                    }
                    None => self.new_wanted_state_view(
                        title,
                        "episode",
                        Some(episode.id.clone()),
                        None,
                        None,
                        episode.season_number.clone(),
                    ),
                };

                let scheduled = self
                    .reopen_wanted_scope_with_policy(title, &item, SubmissionConflictPolicy::Skip)
                    .await?;
                outcome.queued_count += scheduled.queued_count;
                outcome.skipped_in_progress_count += scheduled.skipped_in_progress_count;
                if outcome.conflict.is_none() {
                    outcome.conflict = scheduled.conflict;
                }
            }
        }

        Ok(outcome)
    }
}
