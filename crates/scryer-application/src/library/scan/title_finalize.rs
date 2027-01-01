use super::scan_title_files::{TitleScanSourceReads, read_title_scan_source};
use super::*;
use crate::arr_file_snapshot::{ArrSnapshotFile, ArrSnapshotFileMatch};
use crate::library_scan_unmatched::{
    IgnoredLibraryScanItemArgs, LIBRARY_SCAN_SKIPPED_FILE_METADATA_UNREADABLE,
    LIBRARY_SCAN_SKIPPED_FILE_OF_ANOTHER_TITLE, persist_ignored_library_scan_item,
};
use crate::stored_paths::stored_path_to_path_buf;

struct ExistingScannedMediaFile<'a> {
    file_id: &'a str,
    should_skip_analysis: bool,
    should_refresh_source_signature: bool,
    /// FR-046: the sampled quick proof changed, so the persisted full hashes
    /// describe bytes that no longer exist.
    should_invalidate_full_hashes: bool,
}

/// What a movie walk's reads of its files found, for the cleanup after it.
#[derive(Default)]
pub(super) struct MovieScanReads {
    pub(super) source_reads: TitleScanSourceReads,
    /// The volume each file read was on.
    pub(super) volumes: HashMap<String, crate::disk::VolumeToken>,
    /// Files with nothing at their name.
    pub(super) gone: HashSet<String>,
    /// The title's records, read once and kept up with the walk's inserts.
    records: Option<Vec<TitleMediaFile>>,
    /// The first walk can still elect among its own new files. On later
    /// walks, do not turn a pending challenger into a duplicate primary.
    had_main_primary: bool,
}

impl MovieScanReads {
    pub(super) fn with_source_reads(source_reads: TitleScanSourceReads) -> Self {
        Self {
            source_reads,
            ..Default::default()
        }
    }

    async fn records(
        &mut self,
        app: &AppUseCase,
        title_id: &str,
    ) -> AppResult<(&[TitleMediaFile], bool)> {
        let records = match self.records.take() {
            Some(records) => records,
            None => {
                let files = app
                    .services
                    .library
                    .media_files
                    .list_media_files_for_title(title_id)
                    .await?;
                self.had_main_primary = files
                    .iter()
                    .any(|file| file.profile_slot.is_main() && file.role.is_primary());
                files
            }
        };
        Ok((self.records.insert(records), self.had_main_primary))
    }

    /// Add the row the walk just inserted. One that cannot be read back
    /// makes the next file read the records again.
    async fn inserted(&mut self, app: &AppUseCase, file_id: &str) {
        match app
            .services
            .library
            .media_files
            .get_media_file_by_id(file_id)
            .await
        {
            Ok(Some(record)) => {
                if let Some(records) = self.records.as_mut() {
                    records.push(record);
                }
            }
            Ok(None) => self.records = None,
            Err(error) => {
                warn!(%error, file_id, "failed to read back a scanned movie file");
                self.records = None;
            }
        }
    }
}

/// Add verified Arr evidence to existing files in one write per title.
#[derive(Default)]
pub(super) struct ScannedArrAdoptions {
    rows: Vec<(String, crate::InsertMediaFileInput)>,
    from_history: HashSet<String>,
}

impl ScannedArrAdoptions {
    pub(super) fn consider(
        &mut self,
        title: &Title,
        existing: &TitleMediaFile,
        size_bytes: i64,
        matched: ArrSnapshotFileMatch,
        summary: &mut LibraryScanSummary,
    ) {
        if existing.grabbed_release_title.is_some()
            || existing.indexer_source.is_some()
            || existing.arr_file_evidence.is_some()
        {
            return;
        }
        let Ok(file) = matched.verified(title, size_bytes) else {
            summary.arr_files_conflicted += 1;
            return;
        };
        if file.history_enriched {
            self.from_history.insert(existing.id.clone());
        }
        let input = crate::InsertMediaFileInput {
            file_path: existing.file_path.clone(),
            size_bytes,
            ..Default::default()
        }
        .with_arr_file_evidence(file.facts);
        self.rows.push((existing.id.clone(), input));
    }

    pub(super) async fn apply(
        self,
        app: &AppUseCase,
        title: &Title,
        summary: &mut LibraryScanSummary,
    ) -> (Duration, bool) {
        if self.rows.is_empty() {
            return (Duration::ZERO, false);
        }
        let started = Instant::now();
        let result = app
            .services
            .library
            .media_files
            .attach_arr_evidence_to_scanned_media_files(&title.id, &self.rows)
            .await;
        let elapsed = started.elapsed();
        match result {
            Ok(ids) => {
                summary.arr_files_conflicted += self.rows.len().saturating_sub(ids.len());
                for id in &ids {
                    if self.from_history.contains(id) {
                        summary.arr_files_from_history += 1;
                    } else {
                        summary.arr_files_direct += 1;
                    }
                }
                (elapsed, !ids.is_empty())
            }
            Err(error) => {
                warn!(%error, title_id = %title.id, "could not attach Arr evidence to scanned media files");
                summary.arr_files_conflicted += self.rows.len();
                (elapsed, false)
            }
        }
    }
}

/// The episodes a title's scan found covered, per quality profile, in the
/// order the pass found them. They are marked completed together once the
/// pass has finalized its files, in one write per quality profile instead of
/// one per episode file. A file covers its episode only for the quality
/// profile it is filed under.
#[derive(Default)]
pub(crate) struct ScannedEpisodeCompletions {
    episode_ids: std::collections::BTreeMap<scryer_domain::ProfileSlot, Vec<String>>,
    seen: HashSet<(scryer_domain::ProfileSlot, String)>,
}

impl ScannedEpisodeCompletions {
    fn push(&mut self, episode_id: &str, profile_slot: &scryer_domain::ProfileSlot) {
        if self
            .seen
            .insert((profile_slot.clone(), episode_id.to_string()))
        {
            self.episode_ids
                .entry(profile_slot.clone())
                .or_default()
                .push(episode_id.to_string());
        }
    }

    /// Mark every collected episode completed, the way a passive scan marks
    /// one: no file landed, so a recorded grab is kept. A failed batch
    /// replays the episodes one by one.
    pub(crate) async fn complete(&mut self, app: &AppUseCase, title_id: &str) {
        if self.episode_ids.is_empty() {
            return;
        }
        let batches = std::mem::take(&mut self.episode_ids);
        self.seen.clear();
        for (profile_slot, episode_ids) in batches {
            let batched = app
                .services
                .workflow
                .acquisition_scope_states
                .complete_acquisition_scopes_for_episodes_in_slot(
                    title_id,
                    &episode_ids,
                    &profile_slot,
                    Some(&chrono::Utc::now().to_rfc3339()),
                    false,
                )
                .await
                .is_ok();
            if !batched {
                for episode_id in &episode_ids {
                    crate::import_workflow::mark_wanted_completed_in_slot(
                        app,
                        title_id,
                        Some(episode_id),
                        &profile_slot,
                        false,
                    )
                    .await;
                }
            }
        }
    }
}

struct PersistedScannedMediaFile {
    file_id: String,
    confirmed_episode_ids: Vec<String>,
    inserted_role: Option<crate::MediaFileRole>,
    should_analyze: bool,
    title_updated: bool,
    db_elapsed: Duration,
    /// The title's own record of the path, found by the guarded insert: it
    /// landed after the walk read the records, and nothing was written.
    recorded_meanwhile: Option<Box<TitleMediaFile>>,
}

#[derive(Default)]
pub(crate) struct ScannedEpisodeLinks {
    pub(super) links: HashSet<(String, String)>,
    pub(super) previously_linked_file_ids: HashSet<String>,
    initial_primary_candidates: HashMap<String, HashSet<String>>,
}

impl ScannedEpisodeLinks {
    pub(super) fn may_be_initial_primary(&self, file_id: &str, episode_id: &str) -> bool {
        self.initial_primary_candidates
            .get(episode_id)
            .is_some_and(|files| files.contains(file_id))
    }
}

/// Initial election only. Alternate cuts and new challengers to a stored
/// movie primary start as additional. Later comparisons follow the preview.
fn scanned_movie_file_role(edition: Option<&str>) -> crate::MediaFileRole {
    if edition.is_some_and(scryer_release_parser::is_alternate_cut_edition) {
        crate::MediaFileRole::Additional
    } else {
        crate::MediaFileRole::Primary
    }
}

/// Whether a scan that found a file for a series movie's linked episode may
/// mark the episode's wanted row completed: the episode already has a
/// Primary, or the role pass will elect one. It elects among title-Primary
/// files that had no episode link before this scan, so `unlinked_file_id`
/// (the scanned file, when it had none) counts while its title role is
/// Primary. A stored file keeps its title role Primary after losing an
/// election, so a linked file's title role is no evidence: once the winner is
/// gone, a re-found loser leaves the episode missing until the operator
/// picks. An alternate cut alone also leaves it missing, and a completed row
/// would hold back a release parked for it. A failed read keeps the old
/// behaviour and completes the row. Only files of `profile_slot`, the scanned
/// file's own quality profile, count.
async fn series_movie_episode_is_covered(
    app: &AppUseCase,
    title_id: &str,
    episode_id: &str,
    profile_slot: &scryer_domain::ProfileSlot,
    unlinked_file_id: Option<&str>,
) -> bool {
    match app
        .services
        .library
        .media_files
        .list_live_media_files_for_episode_ids(title_id, &[episode_id.to_string()])
        .await
    {
        Ok(files) => files
            .iter()
            .filter(|file| &file.media_file.profile_slot == profile_slot)
            .any(|file| {
                (Some(file.media_file.id.as_str()) == unlinked_file_id
                    && file.title_role.is_primary())
                    || file.primary_episode_ids.iter().any(|id| id == episode_id)
            }),
        Err(_) => true,
    }
}

/// Whether a movie scan that found a file with `file_role` may mark the
/// movie's wanted row completed: the file is Primary, or the movie already has
/// a Primary. An alternate cut alone leaves the movie missing, and a completed
/// row would hold back a release parked for it. Only the file's own quality
/// profile counts: another profile's Primary covers that profile alone.
fn movie_is_covered(
    file_role: crate::MediaFileRole,
    profile_slot: &scryer_domain::ProfileSlot,
    existing_files: &[TitleMediaFile],
) -> bool {
    file_role == crate::MediaFileRole::Primary
        || existing_files.iter().any(|file| {
            file.role == crate::MediaFileRole::Primary && &file.profile_slot == profile_slot
        })
}

#[expect(
    clippy::too_many_arguments,
    reason = "media-file persistence combines source metadata, cache state, and summary accounting"
)]
async fn persist_or_reuse_scanned_media_file(
    app: &AppUseCase,
    title: &Title,
    file: &LibraryFile,
    parsed: &crate::ParsedReleaseMetadata,
    snapshot: &FileSourceSnapshot,
    existing: Option<ExistingScannedMediaFile<'_>>,
    original_file_path: Option<String>,
    arr_file: Option<Result<ArrSnapshotFile, ()>>,
    verified_episode_ids: &[String],
    allow_initial_primary: bool,
    new_file_role: crate::MediaFileRole,
    summary: &mut LibraryScanSummary,
    update_error_message: &'static str,
    insert_error_message: &'static str,
) -> AppResult<Option<PersistedScannedMediaFile>> {
    let source_signature_scheme = snapshot
        .signature
        .as_ref()
        .map(|signature| signature.scheme.clone());
    let source_signature_value = snapshot
        .signature
        .as_ref()
        .map(|signature| signature.value.clone());

    if let Some(existing) = existing {
        let mut db_elapsed = Duration::default();

        // FR-046: the new sampled proof and stale full-hash invalidation form
        // one write. Failure must not make the old full hash appear current.
        if existing.should_refresh_source_signature || existing.should_invalidate_full_hashes {
            let db_started = Instant::now();
            let update_result = app
                .services
                .library
                .media_files
                .refresh_media_file_source_signature(
                    existing.file_id,
                    snapshot.size_bytes,
                    source_signature_scheme.clone(),
                    source_signature_value.clone(),
                    existing.should_invalidate_full_hashes,
                )
                .await;
            db_elapsed = db_elapsed.saturating_add(db_started.elapsed());
            if let Err(error) = update_result {
                warn!(
                    error = %error,
                    title_id = %title.id,
                    file_id = %existing.file_id,
                    "{update_error_message}"
                );
                summary.skipped += 1;
                return Ok(None);
            }
        }

        return Ok(Some(PersistedScannedMediaFile {
            file_id: existing.file_id.to_string(),
            confirmed_episode_ids: Vec::new(),
            inserted_role: None,
            should_analyze: !existing.should_skip_analysis,
            title_updated: false,
            db_elapsed,
            recorded_meanwhile: None,
        }));
    }

    let mut media_file_input = crate::InsertMediaFileInput {
        title_id: title.id.clone(),
        file_path: file.path.clone(),
        size_bytes: snapshot.size_bytes,
        role: new_file_role,
        source_signature_scheme,
        source_signature_value,
        quality_label: None,
        scene_name: Some(parsed.raw_title.clone()),
        release_group: parsed.release_group.clone(),
        source_type: crate::release_parser::parsed_release_source_type(parsed),
        resolution: None,
        video_codec_parsed: None,
        audio_codec_parsed: None,
        audio_channels_parsed: None,
        // A scanned file has no grab behind it, so no listing snapshot.
        release_listing_json: None,
        original_file_path,
        ..Default::default()
    };

    let db_started = Instant::now();
    let arr_history_enriched = arr_file
        .as_ref()
        .and_then(|file| file.as_ref().ok())
        .map(|file| file.history_enriched);
    // A movie scan never writes over a catalogued path: the upsert would move
    // another title's row, however late it was recorded.
    let guarded_insert = arr_file.is_some() || title.facet == MediaFacet::Movie;
    if let Some(Ok(file)) = arr_file {
        media_file_input = media_file_input.with_arr_file_evidence(file.facts);
        if title.facet == MediaFacet::Movie
            && new_file_role.is_primary()
            && let Some(edition) = media_file_input.edition.as_deref()
        {
            media_file_input.role = scanned_movie_file_role(Some(edition));
        }
    }
    let claims = app.scan_file_move_claims().await?;
    if crate::stored_paths::path_identity_key(&media_file_input.file_path)
        .is_some_and(|key| claims.destinations.contains(&key))
    {
        return Ok(None);
    }
    let media_files = &app.services.library.media_files;
    let insert_result = if guarded_insert {
        media_files
            .insert_scanned_media_file_with_episode_links(
                &media_file_input,
                verified_episode_ids,
                allow_initial_primary,
            )
            .await
    } else {
        media_files
            .insert_scanned_media_file(&media_file_input)
            .await
    };
    let db_elapsed = db_started.elapsed();

    match insert_result {
        Ok(Some(file)) => {
            summary.imported += 1;
            match arr_history_enriched {
                Some(true) => summary.arr_files_from_history += 1,
                Some(false) => summary.arr_files_direct += 1,
                None => {}
            }
            Ok(Some(PersistedScannedMediaFile {
                file_id: file.id,
                confirmed_episode_ids: file.confirmed_episode_ids,
                inserted_role: Some(media_file_input.role),
                should_analyze: true,
                title_updated: true,
                db_elapsed,
                recorded_meanwhile: None,
            }))
        }
        Ok(None) => {
            // A destination already catalogued under any title is outside
            // the scope of Arr evidence from this scan.
            if title.facet == MediaFacet::Movie && arr_history_enriched.is_none() {
                match media_files.get_media_file_by_path(&file.path).await {
                    // Recorded for this title while the walk ran.
                    Ok(Some(record))
                        if record.title_id == title.id && record.file_path == file.path =>
                    {
                        return Ok(Some(PersistedScannedMediaFile {
                            file_id: record.id.clone(),
                            confirmed_episode_ids: Vec::new(),
                            inserted_role: None,
                            should_analyze: false,
                            title_updated: false,
                            db_elapsed,
                            recorded_meanwhile: Some(Box::new(record)),
                        }));
                    }
                    Ok(record) => warn!(
                        reason = LIBRARY_SCAN_SKIPPED_FILE_OF_ANOTHER_TITLE,
                        title_id = %title.id,
                        owner_title_id = record.as_ref().map(|record| record.title_id.as_str()),
                        "movie scan left out a file another title catalogs"
                    ),
                    Err(error) => warn!(
                        %error,
                        title_id = %title.id,
                        "movie scan left out a catalogued file whose owner could not be read"
                    ),
                }
            }
            summary.skipped += 1;
            summary.arr_files_conflicted += usize::from(arr_history_enriched.is_some());
            Ok(None)
        }
        Err(error) => {
            warn!(
                error = %error,
                title_id = %title.id,
                file_path = %file.path,
                "{insert_error_message}"
            );
            summary.skipped += 1;
            summary.arr_files_conflicted += usize::from(arr_history_enriched.is_some());
            Ok(None)
        }
    }
}

async fn persist_scanned_media_analysis_outcome(
    app: &AppUseCase,
    title: &Title,
    file_id: &str,
    inspected: crate::media::discs::CataloguedMediaAnalysis,
    prior: Option<&TitleMediaFile>,
) -> (Duration, bool) {
    let db_started = Instant::now();
    let files = &app.services.library.media_files;
    let Ok(Some(current)) = files.get_media_file_by_id(file_id).await else {
        return (db_started.elapsed(), false);
    };
    let same_catalogue =
        inspected
            .expected
            .as_ref()
            .map_or(current.analysis_details.revision == 0, |expected| {
                expected.file_path == current.file_path
                    && expected.analysis_details == current.analysis_details
            });
    let same_source =
        crate::media::discs::MediaSourceVersion::read(&stored_path_to_path_buf(&current.file_path))
            .await
            .is_ok_and(|source| source == inspected.source);
    if !same_catalogue || !same_source {
        warn!(
            file_id,
            "discarded media analysis after source or saved metadata changed"
        );
        return (db_started.elapsed(), false);
    }

    let persisted = match inspected.outcome {
        MediaAnalysisOutcome::Valid(mut analysis) => {
            if let Some(disc) = &mut analysis.details.disc {
                let mapping_result = app.validate_disc_episode_mappings(title, disc).await;
                // Mapping validation awaits catalogue reads; the image may have
                // been replaced while those reads were in flight.
                if !crate::media::discs::MediaSourceVersion::read(&stored_path_to_path_buf(
                    &current.file_path,
                ))
                .await
                .is_ok_and(|source| source == inspected.source)
                {
                    return (db_started.elapsed(), false);
                }
                if let Err(error) = mapping_result {
                    analysis.details.report.status = scryer_media_types::ProbeStatus::Incomplete;
                    analysis
                        .details
                        .report
                        .warnings
                        .push(scryer_media_types::ProbeWarning {
                            code: "disc_episode_mapping_review".into(),
                            message: error.to_string(),
                            ..Default::default()
                        });
                    let recorded = files
                        .record_media_analysis_attempt(&current, &analysis)
                        .await
                        .unwrap_or(false);
                    return (db_started.elapsed(), recorded);
                }
            }
            // A file replaced in place by an encode of what the row described
            // keeps the row as it was as its source, recorded with the new
            // analysis; a file that already has a source keeps that one.
            let encode_source = prior
                .filter(|prior| {
                    prior.id == current.id
                        && prior.file_path == current.file_path
                        && crate::media_file_source::is_external_encode(
                            prior,
                            current.size_bytes,
                            &analysis,
                        )
                })
                .map(|prior| crate::MediaFileSource::external_encode_of(prior, Utc::now()));
            let update_result = match encode_source {
                Some(source) => {
                    files
                        .update_media_file_analysis_recording_source(&current, *analysis, &source)
                        .await
                }
                None => {
                    files
                        .update_media_file_analysis_if_unchanged(&current, *analysis)
                        .await
                }
            };
            match update_result {
                Ok(updated) => updated,
                Err(error) => {
                    warn!(
                        error = %error,
                        title_id = %title.id,
                        file_id = %file_id,
                        "failed to persist scanned media analysis"
                    );
                    false
                }
            }
        }
        MediaAnalysisOutcome::Inconclusive(analysis) => files
            .record_media_analysis_attempt(&current, &analysis)
            .await
            .unwrap_or(false),
        failed @ (MediaAnalysisOutcome::NoVideo | MediaAnalysisOutcome::Invalid(_)) => {
            let error_message = match failed {
                MediaAnalysisOutcome::Invalid(message) => message,
                _ => MediaAnalysisOutcome::NO_VIDEO_MESSAGE.to_string(),
            };
            let mark_result = app
                .services
                .library
                .media_files
                .mark_scan_failed(file_id, &error_message)
                .await;
            match mark_result {
                Ok(()) => true,
                Err(error) => {
                    warn!(
                        error = %error,
                        title_id = %title.id,
                        file_id = %file_id,
                        "failed to mark scanned media analysis failure"
                    );
                    false
                }
            }
        }
    };

    (db_started.elapsed(), persisted)
}

fn scanned_media_analysis_status(outcome: &MediaAnalysisOutcome) -> &'static str {
    match outcome {
        MediaAnalysisOutcome::Valid(_) => "scanned",
        MediaAnalysisOutcome::NoVideo | MediaAnalysisOutcome::Invalid(_) => "failed",
        MediaAnalysisOutcome::Inconclusive(_) => "incomplete",
    }
}

async fn emit_scanned_media_file_analyzed_event(
    app: &AppUseCase,
    title: &Title,
    file_id: &str,
    file_path: &str,
    analysis_status: &str,
    episode_ids: Vec<String>,
) {
    let event = crate::domain_events::new_title_domain_event(
        None,
        title,
        scryer_domain::DomainEventPayload::MediaFileAnalyzed(
            scryer_domain::MediaFileAnalyzedEventData {
                title: crate::domain_events::title_context_snapshot(title),
                media_updates: vec![crate::domain_events::modified_media_update(file_path)],
                file_id: file_id.to_string(),
                analysis_status: analysis_status.to_string(),
                episode_ids,
            },
        ),
    );

    if let Err(error) = app.append_domain_event(event).await {
        warn!(
            error = %error,
            title_id = %title.id,
            file_id = %file_id,
            "failed to append scanned media file analyzed domain event"
        );
    }
}

async fn ensure_movie_collection_for_file(
    app: &AppUseCase,
    title: &Title,
    file: &LibraryFile,
    parsed: &crate::ParsedReleaseMetadata,
    collections: &[Collection],
) -> bool {
    let already_tracked = collections.iter().any(|collection| {
        collection.ordered_path.as_deref().is_some_and(|path| {
            path == file.path || crate::stored_paths::paths_match(path, &file.path)
        })
    });

    if already_tracked {
        return false;
    }

    let next_collection_index = collections
        .iter()
        .filter_map(|collection| collection.collection_index.parse::<u32>().ok())
        .max()
        .map_or(1, |max| max + 1);
    let quality_label = parsed.quality.as_ref().filter(|q| !q.is_empty()).cloned();

    let collection = Collection {
        id: Id::new().0,
        title_id: title.id.clone(),
        collection_type: CollectionType::Movie,
        collection_index: next_collection_index.to_string(),
        label: quality_label,
        ordered_path: Some(file.path.clone()),
        narrative_order: None,
        first_episode_number: None,
        last_episode_number: None,
        monitored: title.monitored,
        created_at: Utc::now(),
    };

    if let Err(err) = app
        .services
        .catalog
        .shows
        .create_collection(collection)
        .await
    {
        debug!(
            title_id = %title.id,
            path = %file.path,
            error = %err,
            "failed to create collection for library file"
        );
        false
    } else {
        true
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "title-scan finalization coordinates persistence, linking, and summary accounting together"
)]
pub(crate) async fn finalize_title_scan_file(
    app: &AppUseCase,
    title: &Title,
    plan: PlannedTitleScanFile,
    analysis_outcome: Option<crate::media::discs::CataloguedMediaAnalysis>,
    destination_reserved: bool,
    episode_links: &mut ScannedEpisodeLinks,
    summary: &mut LibraryScanSummary,
    db_elapsed: &mut Duration,
    external_subtitle_cache: &mut crate::subtitles::ExternalSubtitleDirectoryCache,
    episode_completions: &mut ScannedEpisodeCompletions,
) -> AppResult<TitleScanFinalizeOutcome> {
    let PlannedTitleScanFile {
        file,
        parsed,
        target_episodes,
        series_movie_link_id,
        snapshot,
        record,
        arr_file,
        original_file_path,
    } = plan;

    let existing = match &record {
        PlannedTitleScanRecord::Existing {
            file_id,
            should_skip_analysis,
            should_refresh_source_signature,
            should_invalidate_full_hashes,
            replaced_episode_ids: _,
            profile_slot: _,
            prior: _,
        } => Some(ExistingScannedMediaFile {
            file_id,
            should_skip_analysis: *should_skip_analysis,
            should_refresh_source_signature: *should_refresh_source_signature,
            should_invalidate_full_hashes: *should_invalidate_full_hashes,
        }),
        PlannedTitleScanRecord::New => None,
    };
    // A scan files new files under main; a catalogued file keeps its own
    // quality profile and covers its episodes only for that profile.
    let file_profile_slot = match &record {
        PlannedTitleScanRecord::Existing { profile_slot, .. } => profile_slot.clone(),
        PlannedTitleScanRecord::New => scryer_domain::ProfileSlot::main(),
    };
    let prior = match &record {
        PlannedTitleScanRecord::Existing { prior, .. } => prior.clone(),
        PlannedTitleScanRecord::New => None,
    };

    let destination_path = stored_path_to_path_buf(&file.path);
    let is_disc_image = scryer_domain::is_disc_image(&destination_path);
    let destination_permit = if destination_reserved {
        None
    } else {
        Some(
            app.runtime
                .imports
                .execution_coordinator
                .acquire_destination(&destination_path)
                .await,
        )
    };

    // Ordinary episode files always start Primary; only a series movie's
    // file is judged by its edition.
    let new_file_role = if series_movie_link_id.is_some() {
        scanned_movie_file_role(parsed.edition.as_deref())
    } else {
        crate::MediaFileRole::Primary
    };
    let verified_episode_ids = if matches!(arr_file, Some(Ok(_))) && !is_disc_image {
        target_episodes
            .iter()
            .map(|episode| episode.id.clone())
            .collect()
    } else {
        Vec::new()
    };
    let allow_initial_primary =
        original_file_path.is_none() && series_movie_link_id.is_none() && !is_disc_image;
    let Some(persisted_file) = persist_or_reuse_scanned_media_file(
        app,
        title,
        &file,
        &parsed,
        &snapshot,
        existing,
        original_file_path,
        arr_file,
        &verified_episode_ids,
        allow_initial_primary,
        new_file_role,
        summary,
        "failed to refresh media file source signature during title scan",
        "failed to insert media file during title scan",
    )
    .await?
    else {
        return Ok(TitleScanFinalizeOutcome {
            progress: TitleScanProgressDelta::failed(1),
            title_updated: false,
            file_id: None,
        });
    };
    *db_elapsed = db_elapsed.saturating_add(persisted_file.db_elapsed);

    let mut title_updated = persisted_file.title_updated;
    // Disc availability is published atomically from saved playback mappings, never a filename.
    let target_episodes = if is_disc_image {
        Vec::new()
    } else {
        target_episodes
    };
    let series_movie_link_id = if is_disc_image || !persisted_file.confirmed_episode_ids.is_empty()
    {
        None
    } else {
        series_movie_link_id
    };
    // Whether the series movie file had no episode link before this scan, read
    // before this file's links change. Until here `episode_links` holds only
    // stored links for this file.
    let series_movie_file_was_unlinked = series_movie_link_id.is_some()
        && !episode_links
            .links
            .iter()
            .any(|(file_id, _)| file_id == &persisted_file.file_id);
    let replaced_episode_ids = match record {
        PlannedTitleScanRecord::Existing {
            replaced_episode_ids,
            ..
        } if !is_disc_image => replaced_episode_ids,
        _ => None,
    };
    // When the replacement fails or is skipped the stored links stay as they
    // were, so the file keeps describing the episodes it is still linked to.
    let mut kept_episode_ids = None;
    if !persisted_file.confirmed_episode_ids.is_empty() {
        for id in &persisted_file.confirmed_episode_ids {
            episode_links
                .links
                .insert((persisted_file.file_id.clone(), id.clone()));
            episode_completions.push(id, &file_profile_slot);
        }
        episode_links
            .previously_linked_file_ids
            .insert(persisted_file.file_id.clone());
        kept_episode_ids = Some(persisted_file.confirmed_episode_ids.clone());
    }
    if let Some(old_episode_ids) = replaced_episode_ids
        && !target_episodes.is_empty()
    {
        let new_episode_ids = target_episodes
            .iter()
            .map(|episode| episode.id.clone())
            .collect::<Vec<_>>();
        let db_started = Instant::now();
        let replace_result = app
            .services
            .library
            .media_files
            .replace_file_episode_links(&persisted_file.file_id, &old_episode_ids, &new_episode_ids)
            .await;
        *db_elapsed = db_elapsed.saturating_add(db_started.elapsed());
        match replace_result {
            Ok(crate::EpisodeLinkReplacement::Replaced) => {
                tracing::info!(
                    title_id = %title.id,
                    file_id = %persisted_file.file_id,
                    file_path = %file.path,
                    old_episode_ids = ?old_episode_ids,
                    new_episode_ids = ?new_episode_ids,
                    "title scan replaced episode links that contradicted the filename"
                );
                summary.relinked += 1;
                title_updated = true;
                for episode_id in old_episode_ids {
                    episode_links
                        .links
                        .remove(&(persisted_file.file_id.clone(), episode_id));
                }
                for episode_id in new_episode_ids {
                    episode_links
                        .links
                        .insert((persisted_file.file_id.clone(), episode_id));
                }
            }
            Ok(crate::EpisodeLinkReplacement::Skipped) => {
                tracing::info!(
                    title_id = %title.id,
                    file_id = %persisted_file.file_id,
                    file_path = %file.path,
                    old_episode_ids = ?old_episode_ids,
                    new_episode_ids = ?new_episode_ids,
                    "title scan left episode links alone: the file changed since the scan read it"
                );
                kept_episode_ids = Some(old_episode_ids);
            }
            Err(error) => {
                warn!(
                    error = %error,
                    title_id = %title.id,
                    file_id = %persisted_file.file_id,
                    old_episode_ids = ?old_episode_ids,
                    new_episode_ids = ?new_episode_ids,
                    "failed to replace episode links of scanned file; keeping the stored links"
                );
                kept_episode_ids = Some(old_episode_ids);
            }
        }
    }
    let target_episodes = if kept_episode_ids.is_some() {
        Vec::new()
    } else {
        target_episodes
    };
    let external_subtitle_episode_id =
        match (kept_episode_ids.as_deref(), target_episodes.as_slice()) {
            (Some([episode_id]), _) => Some(episode_id.as_str()),
            (Some(_), _) => None,
            (None, [episode]) => Some(episode.id.as_str()),
            (None, _) => None,
        };

    let first_election = allow_initial_primary
        && !episode_links
            .previously_linked_file_ids
            .contains(&persisted_file.file_id);
    for episode in &target_episodes {
        let link = (persisted_file.file_id.clone(), episode.id.clone());
        if episode_links.links.insert(link.clone()) {
            let may_be_initial_primary = if !verified_episode_ids.is_empty() {
                // Verified links were written atomically with the new file.
                first_election && persisted_file.inserted_role.is_some()
            } else {
                title_updated = true;
                let db_started = Instant::now();
                let repo = &app.services.library.media_files;
                let link_result = if first_election {
                    repo.link_first_scan_file_to_episode(&link.0, &link.1).await
                } else {
                    repo.link_scanned_file_to_episode(&link.0, &link.1)
                        .await
                        .map(|()| false)
                };
                *db_elapsed = db_elapsed.saturating_add(db_started.elapsed());
                match link_result {
                    Ok(initial_primary) => initial_primary,
                    Err(error) => {
                        warn!(
                            error = %error,
                            title_id = %title.id,
                            episode_id = %episode.id,
                            file_id = %persisted_file.file_id,
                            "failed to link scanned file to episode"
                        );
                        false
                    }
                }
            };
            if may_be_initial_primary {
                episode_links
                    .initial_primary_candidates
                    .entry(link.1)
                    .or_default()
                    .insert(link.0);
            }
        }
        if series_movie_link_id.is_none()
            || series_movie_episode_is_covered(
                app,
                &title.id,
                &episode.id,
                &file_profile_slot,
                series_movie_file_was_unlinked.then_some(persisted_file.file_id.as_str()),
            )
            .await
        {
            episode_completions.push(&episode.id, &file_profile_slot);
        }
    }

    if let Some(series_movie_link_id) = series_movie_link_id.as_deref() {
        title_updated = true;
        let db_started = Instant::now();
        let link_result = app
            .services
            .library
            .media_files
            .link_file_to_series_movie(&persisted_file.file_id, series_movie_link_id)
            .await;
        *db_elapsed = db_elapsed.saturating_add(db_started.elapsed());
        if let Err(error) = link_result {
            warn!(
                error = %error,
                title_id = %title.id,
                series_movie_link_id,
                file_id = %persisted_file.file_id,
                "failed to link scanned file to series movie"
            );
        }
    }
    drop(destination_permit);

    let file_path = destination_path;
    match crate::subtitles::reconcile_external_subtitles_for_media_file_with_cache(
        app,
        &title.id,
        &persisted_file.file_id,
        external_subtitle_episode_id,
        file_path.as_path(),
        external_subtitle_cache,
    )
    .await
    {
        Ok(changed) => {
            if changed {
                title_updated = true;
            }
        }
        Err(error) => {
            warn!(
                error = %error,
                title_id = %title.id,
                file_id = %persisted_file.file_id,
                file_path = %file.path,
                "failed to reconcile external subtitles during title scan"
            );
        }
    }

    if let Some(outcome) = analysis_outcome {
        let analysis_status = scanned_media_analysis_status(&outcome.outcome);
        let (analysis_db_elapsed, analysis_persisted) = persist_scanned_media_analysis_outcome(
            app,
            title,
            &persisted_file.file_id,
            outcome,
            prior.as_deref(),
        )
        .await;
        *db_elapsed = db_elapsed.saturating_add(analysis_db_elapsed);
        if analysis_persisted {
            emit_scanned_media_file_analyzed_event(
                app,
                title,
                &persisted_file.file_id,
                &file.path,
                analysis_status,
                kept_episode_ids.clone().unwrap_or_else(|| {
                    target_episodes
                        .iter()
                        .map(|episode| episode.id.clone())
                        .collect()
                }),
            )
            .await;
        }
    }

    Ok(TitleScanFinalizeOutcome {
        progress: TitleScanProgressDelta::completed(1),
        title_updated,
        file_id: Some(persisted_file.file_id),
    })
}

async fn persist_ignored_movie_scan_file_metadata_error(
    app: &AppUseCase,
    title: &Title,
    file: &LibraryFile,
    session_id: Option<&str>,
    title_scan_root: &str,
    error_message: String,
) {
    let file_path = stored_path_to_path_buf(&file.path);
    let display_name = file.display_name.trim();
    let display_name = if display_name.is_empty() {
        file_path
            .file_name()
            .map(|value| value.to_string_lossy().into_owned())
            .unwrap_or_else(|| file.path.clone())
    } else {
        display_name.to_string()
    };
    let fallback_library_path;
    let library_path = if title_scan_root.trim().is_empty() {
        fallback_library_path = file_path
            .parent()
            .map_or_default(|path| path.to_string_lossy().into_owned());
        fallback_library_path.as_str()
    } else {
        title_scan_root
    };

    if let Err(error) = persist_ignored_library_scan_item(
        app,
        &title.facet,
        &title.library_id,
        IgnoredLibraryScanItemArgs {
            title_id: Some(&title.id),
            session_id,
            library_path,
            item_path: &file.path,
            display_name: &display_name,
            query: &display_name,
            year_hint: title.year.and_then(|year| u32::try_from(year).ok()),
            reason_code: LIBRARY_SCAN_SKIPPED_FILE_METADATA_UNREADABLE,
            error_message: Some(error_message),
            size_bytes: file.size_bytes,
        },
    )
    .await
    {
        warn!(
            path = %file.path,
            error = %error,
            "failed to persist ignored movie scan file"
        );
    }
}

pub(super) struct PreparedMovieScanFile {
    file_path: PathBuf,
    parsed: crate::ParsedReleaseMetadata,
    persisted_file: PersistedScannedMediaFile,
    prior: Option<TitleMediaFile>,
    movie_covered: bool,
    file_profile_slot: scryer_domain::ProfileSlot,
    should_analyze: bool,
}

impl PreparedMovieScanFile {
    pub(super) async fn analyze(
        &self,
        app: &AppUseCase,
    ) -> Option<AppResult<crate::media::discs::CataloguedMediaAnalysis>> {
        if !self.should_analyze {
            return None;
        }
        // The scan drops this future on cancellation, including while it
        // waits for a permit or holds one during analysis.
        let _permit = match app
            .runtime
            .library
            .library_scan_analysis_limit
            .clone()
            .acquire_owned()
            .await
        {
            Ok(permit) => permit,
            Err(error) => return Some(Err(AppError::Repository(error.to_string()))),
        };
        Some(
            app.analyze_catalogued_media_file(
                Some(&self.persisted_file.file_id),
                self.file_path.clone(),
            )
            .await,
        )
    }
}

/// Register a movie file and reconcile its subtitles before probing it.
#[expect(
    clippy::too_many_arguments,
    reason = "movie-scan finalization coordinates persistence, analysis, and summary accounting together"
)]
pub(super) async fn prepare_movie_scan_file(
    app: &AppUseCase,
    title: &Title,
    file: &LibraryFile,
    summary: &mut LibraryScanSummary,
    session_id: Option<&str>,
    title_scan_root: &str,
    cancel_token: Option<&CancellationToken>,
    mode: LibraryScanTitleWalkMode,
    arr_match: Option<ArrSnapshotFileMatch>,
    arr_adoptions: &mut ScannedArrAdoptions,
    reads: &mut MovieScanReads,
) -> AppResult<Option<PreparedMovieScanFile>> {
    let file_path = stored_path_to_path_buf(&file.path);
    let file_stem = file_path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or_default();
    let parsed = parse_release_metadata(file_stem);

    let snapshot = if let Some(snapshot) = file_source_snapshot_from_library_file(file) {
        snapshot
    } else {
        match read_title_scan_source(file, &file_path, &mut reads.source_reads).await {
            Ok((snapshot, volume)) => {
                if let Some(volume) = volume {
                    reads.volumes.insert(file.path.clone(), volume);
                }
                snapshot
            }
            // Nothing at the name: a link that leads nowhere, which a listing
            // that hides links shows as a file. The cleanup judges it.
            Err(failed) if failed.kind == std::io::ErrorKind::NotFound => {
                reads.gone.insert(file.path.clone());
                return Ok(None);
            }
            Err(super::scan_title_files::FileSourceReadError { error, .. }) => {
                warn!(
                    error = %error,
                    title_id = %title.id,
                    file_path = %file.path,
                    "failed to read movie file source signature during library scan"
                );
                persist_ignored_movie_scan_file_metadata_error(
                    app,
                    title,
                    file,
                    session_id,
                    title_scan_root,
                    error.to_string(),
                )
                .await;
                summary.skipped += 1;
                return Ok(None);
            }
        }
    };

    let (existing_files, had_main_primary) = match reads.records(app, &title.id).await {
        Ok(files) => files,
        Err(error) => {
            warn!(
                error = %error,
                title_id = %title.id,
                file_path = %file.path,
                "failed to list media files during movie library scan"
            );
            return Ok(None);
        }
    };

    let desired_source_signature_scheme = snapshot
        .signature
        .as_ref()
        .map(|signature| signature.scheme.clone());
    let desired_source_signature_value = snapshot
        .signature
        .as_ref()
        .map(|signature| signature.value.clone());
    let existing_record = existing_files
        .iter()
        .find(|item| item.file_path == file.path);
    // The row as the scan found it, kept when the size changed in case
    // analysis finds an encode of what it described.
    let prior = existing_record
        .filter(|existing| existing.size_bytes != snapshot.size_bytes)
        .cloned();
    let existing = existing_record.map(|existing| ExistingScannedMediaFile {
        file_id: existing.id.as_str(),
        should_skip_analysis: title_media_file_matches_snapshot(existing, &snapshot),
        should_refresh_source_signature: existing.size_bytes != snapshot.size_bytes
            || existing.source_signature_scheme != desired_source_signature_scheme.clone()
            || existing.source_signature_value != desired_source_signature_value.clone()
            || existing.scan_status != "scanned",
        should_invalidate_full_hashes: title_media_file_quick_proof_changed(existing, &snapshot),
    });
    let arr_file = arr_match.and_then(|arr_match| {
        if let Some(existing) = existing_record {
            arr_adoptions.consider(title, existing, snapshot.size_bytes, arr_match, summary);
            return None;
        }
        match arr_match.verified(title, snapshot.size_bytes) {
            Ok(file) => Some(Ok(file)),
            Err(()) => {
                summary.arr_files_conflicted += 1;
                Some(Err(()))
            }
        }
    });
    let new_file_role = if had_main_primary {
        crate::MediaFileRole::Additional
    } else {
        scanned_movie_file_role(parsed.edition.as_deref())
    };

    let destination_permit = app
        .runtime
        .imports
        .execution_coordinator
        .acquire_destination(&file_path)
        .await;
    let Some(mut persisted_file) = persist_or_reuse_scanned_media_file(
        app,
        title,
        file,
        &parsed,
        &snapshot,
        existing,
        None,
        arr_file,
        &[],
        false,
        new_file_role,
        summary,
        "failed to refresh movie media file source signature during library scan",
        "failed to insert movie media file during library scan",
    )
    .await?
    else {
        return Ok(None);
    };
    if let Some(record) = persisted_file.recorded_meanwhile.take() {
        // Prepare the file again with its row among the records, so it is
        // updated and analyzed as any catalogued file. The row is at this
        // path, so the second pass inserts nothing and cannot come back here.
        drop(destination_permit);
        if let Some(records) = reads.records.as_mut() {
            records.push(*record);
        }
        return Box::pin(prepare_movie_scan_file(
            app,
            title,
            file,
            summary,
            session_id,
            title_scan_root,
            cancel_token,
            mode,
            None,
            arr_adoptions,
            reads,
        ))
        .await;
    }
    let file_role = persisted_file.inserted_role.unwrap_or_else(|| {
        existing_files
            .iter()
            .find(|item| item.file_path == file.path)
            .map_or(new_file_role, |existing| existing.role)
    });
    // A scan files new files under main; a catalogued file keeps its own
    // quality profile, and covers only that profile's movie.
    let file_profile_slot = existing_files
        .iter()
        .find(|item| item.file_path == file.path)
        .map_or_else(scryer_domain::ProfileSlot::main, |existing| {
            existing.profile_slot.clone()
        });
    let movie_covered = movie_is_covered(file_role, &file_profile_slot, existing_files);
    if persisted_file.inserted_role.is_some() {
        reads.inserted(app, &persisted_file.file_id).await;
    }
    if mode == LibraryScanTitleWalkMode::FolderReconciliation
        && persisted_file.should_analyze
        && let Err(error) = app
            .services
            .library
            .media_files
            .update_media_file_analysis(
                &persisted_file.file_id,
                crate::MediaFileAnalysis::default(),
            )
            .await
    {
        warn!(%error, "failed to clear stale movie analysis during folder reconciliation");
        summary.skipped += 1;
        return Ok(None);
    }
    drop(destination_permit);

    match crate::subtitles::reconcile_external_subtitles_for_media_file(
        app,
        &title.id,
        &persisted_file.file_id,
        None,
        file_path.as_path(),
    )
    .await
    {
        Ok(changed) => {
            if changed {
                persisted_file.title_updated = true;
            }
        }
        Err(error) => {
            warn!(
                error = %error,
                title_id = %title.id,
                file_id = %persisted_file.file_id,
                file_path = %file.path,
                "failed to reconcile external subtitles during movie scan"
            );
        }
    }

    if library_scan_cancel_requested(cancel_token) {
        return Ok(None);
    }

    Ok(Some(PreparedMovieScanFile {
        file_path,
        parsed,
        should_analyze: persisted_file.should_analyze
            && mode != LibraryScanTitleWalkMode::FolderReconciliation,
        persisted_file,
        prior,
        movie_covered,
        file_profile_slot,
    }))
}

pub(super) async fn finalize_movie_scan_file(
    app: &AppUseCase,
    title: &Title,
    file: &LibraryFile,
    prepared: PreparedMovieScanFile,
    analysis: Option<AppResult<crate::media::discs::CataloguedMediaAnalysis>>,
    cancel_token: Option<&CancellationToken>,
) -> AppResult<()> {
    let PreparedMovieScanFile {
        parsed,
        mut persisted_file,
        prior,
        movie_covered,
        file_profile_slot,
        ..
    } = prepared;
    if library_scan_cancel_requested(cancel_token) {
        return Ok(());
    }

    if let Some(analysis) = analysis {
        let analysis_outcome = match analysis {
            Ok(outcome) => outcome,
            Err(error) => {
                // The file stays catalogued; only its analysis failed. Flag
                // that record the way the episodic walk does so the failure
                // is visible instead of silently missing analysis details.
                warn!(
                    error = %error,
                    title_id = %title.id,
                    file_path = %file.path,
                    "movie media analysis task failed during library scan"
                );
                if let Err(mark_error) = app
                    .services
                    .library
                    .media_files
                    .mark_scan_failed(&persisted_file.file_id, &error.to_string())
                    .await
                {
                    warn!(
                        error = %mark_error,
                        title_id = %title.id,
                        file_path = %file.path,
                        "failed to mark movie media file as scan_failed after a failed analysis"
                    );
                }
                return Ok(());
            }
        };
        if library_scan_cancel_requested(cancel_token) {
            return Ok(());
        }
        let analysis_status = scanned_media_analysis_status(&analysis_outcome.outcome);
        let (_, analysis_persisted) = persist_scanned_media_analysis_outcome(
            app,
            title,
            &persisted_file.file_id,
            analysis_outcome,
            prior.as_ref(),
        )
        .await;
        if analysis_persisted {
            emit_scanned_media_file_analyzed_event(
                app,
                title,
                &persisted_file.file_id,
                &file.path,
                analysis_status,
                Vec::new(),
            )
            .await;
        }
    }

    if library_scan_cancel_requested(cancel_token) {
        return Ok(());
    }

    let collections = match app
        .services
        .catalog
        .shows
        .list_collections_for_title(&title.id)
        .await
    {
        Ok(c) => c,
        Err(err) => {
            warn!(
                title_id = %title.id,
                error = %err,
                "failed to list collections during movie scan"
            );
            if movie_covered {
                crate::import_workflow::mark_wanted_completed_in_slot(
                    app,
                    &title.id,
                    None,
                    &file_profile_slot,
                    false,
                )
                .await;
            }
            if persisted_file.title_updated {
                app.emit_title_updated_activity(None, title).await;
            }
            return Ok(());
        }
    };

    if library_scan_cancel_requested(cancel_token) {
        return Ok(());
    }

    if ensure_movie_collection_for_file(app, title, file, &parsed, &collections).await {
        persisted_file.title_updated = true;
    }

    if library_scan_cancel_requested(cancel_token) {
        return Ok(());
    }

    if movie_covered {
        crate::import_workflow::mark_wanted_completed_in_slot(
            app,
            &title.id,
            None,
            &file_profile_slot,
            false,
        )
        .await;
    }
    if persisted_file.title_updated {
        app.emit_title_updated_activity(None, title).await;
    }
    Ok(())
}
