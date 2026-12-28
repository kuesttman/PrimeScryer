use std::collections::{BTreeSet, HashMap};

use scryer_domain::{DomainEvent, Id, LibraryPermission, NewDomainEvent, Title, User};
use serde::{Deserialize, Serialize};

use crate::authorization::effective_library_permission;
use crate::catalog::workflow::media_file_reassigned_payload;
use crate::episode_segments_refusal as refusal;
use crate::events::domain_events::new_title_domain_event;
use crate::{AppError, AppResult, AppUseCase, MediaFileRole};

pub const MAX_ROWS: usize = 500;
const MAX_SEGMENTS_PER_FILE: usize = crate::MANUAL_IMPORT_VERDICT_MAX_EPISODES_PER_ROW;

/// A catalog episode position, in the numbering used by the title.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SegmentPosition {
    pub season: i32,
    pub episode: i32,
}

#[derive(Clone, Copy, Debug)]
pub enum SegmentStatus {
    Active,
    Ended,
    Reverted,
    Orphaned,
}

#[derive(Debug)]
pub struct SegmentRecord {
    pub file_id: String,
    pub title_id: String,
    pub library_id: String,
    pub file_path: String,
    pub file_exists: bool,
    pub positions: Vec<SegmentPosition>,
    pub status: SegmentStatus,
}

#[derive(Clone, Copy, Debug)]
pub struct SegmentPage {
    pub limit: i32,
    pub offset: i32,
    pub file_id: bool,
    pub positions: bool,
    pub status: bool,
    pub file_path: bool,
    pub file_exists: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct SegmentInput {
    pub title_id: String,
    pub file_path: String,
    pub positions: Vec<SegmentPosition>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SegmentLink {
    pub episode_id: String,
    pub role: MediaFileRole,
    pub is_filler: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SegmentRow {
    pub row_number: i32,
    pub title_id: String,
    pub file_path: String,
    pub file_id: Option<String>,
    pub refusal: Option<String>,
    pub before: Vec<SegmentLink>,
    pub after: Vec<SegmentLink>,
}

#[derive(Debug)]
pub struct SegmentPreview {
    pub fingerprint: String,
    pub rows: Vec<SegmentRow>,
}

#[derive(Debug)]
pub struct SegmentRun {
    pub batch_id: String,
    pub rows: Vec<SegmentRow>,
    pub events: Vec<DomainEvent>,
}

#[derive(Clone)]
pub struct SegmentApply {
    pub batch_id: String,
    pub actor: User,
    pub request_id: String,
    pub fingerprint: String,
    pub rows: Vec<SegmentInput>,
    pub titles: HashMap<String, Title>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SegmentRevertMode {
    RestoreLinks,
    EndProtection,
}

#[derive(Clone)]
pub struct SegmentRevert {
    pub batch_id: String,
    pub mode: SegmentRevertMode,
    pub actor: User,
    pub titles: HashMap<String, Title>,
}

pub fn fingerprint(payload: &impl Serialize) -> AppResult<String> {
    let bytes = serde_json::to_vec(payload)
        .map_err(|error| AppError::Repository(format!("encode episode segments: {error}")))?;
    Ok(blake3::hash(&bytes).to_hex().to_string())
}

pub fn protected_error() -> AppError {
    AppError::validation_refused(
        refusal::PROTECTED,
        "the file has confirmed episode segments",
    )
}

pub fn stale_error() -> AppError {
    AppError::validation_refused(
        refusal::PREVIEW_STALE,
        "the catalog has changed since the episode segment preview",
    )
}

pub fn batch_not_found() -> AppError {
    AppError::not_found_reason(
        refusal::BATCH_NOT_FOUND,
        "episode segment batch".to_string(),
    )
}

/// Segment confirmation and reversal are reassignment history without a rename.
pub fn history_event(
    actor: &User,
    title: &Title,
    batch_id: &str,
    row: &SegmentRow,
    file_id: &str,
) -> NewDomainEvent {
    let episodes =
        |links: &[SegmentLink]| links.iter().map(|link| link.episode_id.clone()).collect();
    let mut event = new_title_domain_event(
        actor,
        title,
        media_file_reassigned_payload(
            title,
            file_id,
            &row.file_path,
            &row.file_path,
            episodes(&row.before),
            episodes(&row.after),
            Vec::new(),
        ),
    );
    event.correlation_id = Some(batch_id.to_owned());
    crate::url_redaction::redact_new_domain_event(&mut event);
    event
}

fn validate_rows(rows: &[SegmentInput]) -> AppResult<()> {
    if rows.is_empty()
        || rows.len() > MAX_ROWS
        || rows.iter().any(|row| {
            row.title_id.is_empty()
                || row.title_id.len() > 256
                || row.file_path.is_empty()
                || row.file_path.len() > 16_384
                || row.title_id.contains('\0')
                || row.file_path.contains('\0')
                || row.positions.len() > MAX_SEGMENTS_PER_FILE
        })
    {
        return Err(AppError::validation_refused(
            refusal::INVALID_BATCH,
            format!(
                "provide 1 to {MAX_ROWS} rows, each with a title ID, a catalog path and at most {MAX_SEGMENTS_PER_FILE} positions"
            ),
        ));
    }
    Ok(())
}

impl AppUseCase {
    pub async fn list_episode_file_segments(
        &self,
        actor: &User,
        title_id: &str,
        mut page: SegmentPage,
    ) -> AppResult<Vec<SegmentRecord>> {
        page.limit = page.limit.clamp(1, 300);
        page.offset = page.offset.max(0);
        let records = self
            .services
            .library
            .media_files
            .list_episode_file_segments(title_id, page)
            .await?;
        let scope = records
            .iter()
            .map(|record| (record.title_id.clone(), record.library_id.clone()))
            .collect::<Vec<_>>();
        self.segment_titles(actor, [title_id.to_owned()], &scope)
            .await?;
        Ok(records)
    }

    pub async fn preview_episode_file_segments(
        &self,
        actor: &User,
        rows: Vec<SegmentInput>,
    ) -> AppResult<SegmentPreview> {
        validate_rows(&rows)?;
        let titles = self
            .segment_titles(actor, rows.iter().map(|row| row.title_id.clone()), &[])
            .await?;
        self.services
            .library
            .media_files
            .preview_episode_file_segments(&rows, &titles)
            .await
    }

    pub async fn apply_episode_file_segments(
        &self,
        actor: &User,
        rows: Vec<SegmentInput>,
        fingerprint: String,
        request_id: String,
    ) -> AppResult<SegmentRun> {
        validate_rows(&rows)?;
        if request_id.trim().is_empty() || request_id.len() > 256 || request_id.contains('\0') {
            return Err(AppError::validation_refused(
                refusal::INVALID_BATCH,
                "provide a request ID of at most 256 bytes",
            ));
        }
        if fingerprint.len() != 64 {
            return Err(stale_error());
        }
        let title_ids = rows
            .iter()
            .map(|row| row.title_id.clone())
            .collect::<BTreeSet<_>>();
        let titles = self
            .segment_titles(actor, title_ids.iter().cloned(), &[])
            .await?;
        let mut guards = Vec::with_capacity(titles.len());
        for title in &title_ids {
            if titles.contains_key(title) {
                guards.push(self.episode_segment_write_guard(title).await);
            }
        }
        let run = self
            .services
            .library
            .media_files
            .apply_episode_file_segments(&SegmentApply {
                batch_id: Id::new().0,
                request_id,
                fingerprint,
                actor: actor.clone(),
                rows,
                titles,
            })
            .await?;
        drop(guards);
        self.publish_stored_domain_events(&run.events).await;
        Ok(run)
    }

    pub async fn revert_episode_file_segments(
        &self,
        actor: &User,
        batch_id: String,
    ) -> AppResult<SegmentRun> {
        self.revert_episode_file_segments_with_mode(
            actor,
            batch_id,
            SegmentRevertMode::RestoreLinks,
        )
        .await
    }

    pub async fn revert_episode_file_segments_with_mode(
        &self,
        actor: &User,
        batch_id: String,
        mode: SegmentRevertMode,
    ) -> AppResult<SegmentRun> {
        if batch_id.is_empty() || batch_id.len() > 256 || batch_id.contains('\0') {
            return Err(batch_not_found());
        }
        let files = &self.services.library.media_files;
        let scope = files.episode_file_segment_batch_scope(&batch_id).await?;
        let titles = self
            .segment_titles(
                actor,
                scope.iter().map(|(title_id, _)| title_id.clone()),
                &scope,
            )
            .await?;
        let mut guards = Vec::with_capacity(titles.len());
        for id in titles.keys().collect::<BTreeSet<_>>() {
            guards.push(self.episode_segment_write_guard(id).await);
        }
        let run = files
            .revert_episode_file_segments(&SegmentRevert {
                batch_id,
                mode,
                actor: actor.clone(),
                titles,
            })
            .await?;
        drop(guards);
        self.publish_stored_domain_events(&run.events).await;
        Ok(run)
    }

    async fn segment_titles(
        &self,
        actor: &User,
        title_ids: impl IntoIterator<Item = String>,
        historical_scope: &[(String, String)],
    ) -> AppResult<HashMap<String, Title>> {
        let title_ids = title_ids
            .into_iter()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        let titles = self.services.catalog.titles.get_by_ids(&title_ids).await?;
        let authorization = self.authorization_for_actor(actor).await?;
        for library_id in titles
            .iter()
            .map(|title| &title.library_id)
            .chain(historical_scope.iter().map(|(_, library_id)| library_id))
        {
            if !effective_library_permission(
                &authorization,
                library_id,
                LibraryPermission::ManageTitles,
            ) {
                return Err(AppError::unauthorized_reason(
                    crate::error_reasons::authorization::LIBRARY_ACCESS_DENIED,
                    "You do not have access to this library".to_string(),
                ));
            }
        }
        Ok(titles
            .into_iter()
            .map(|title| (title.id.clone(), title))
            .collect())
    }

    pub(crate) async fn ensure_unprotected_episode_files(&self, ids: &[String]) -> AppResult<()> {
        if ids.is_empty() {
            return Ok(());
        }
        match self
            .services
            .library
            .media_files
            .protected_episode_segment_files(ids)
            .await
        {
            Ok(protected) if protected.is_empty() => Ok(()),
            Ok(_) => Err(protected_error()),
            Err(error) => {
                tracing::warn!(%error, "episode segment protection lookup failed");
                Err(AppError::validation_refused(
                    refusal::LOOKUP_FAILED,
                    "the file's episode segment protection could not be verified",
                ))
            }
        }
    }

    pub(crate) async fn ensure_unprotected_episode_upgrade(
        &self,
        profile_slot: &scryer_domain::ProfileSlot,
        episode_ids: &[String],
        replaced_files: &[String],
    ) -> AppResult<()> {
        let files = &self.services.library.media_files;
        if !files
            .protected_episode_segment_files(replaced_files)
            .await?
            .is_empty()
            || files
                .upgrade_touches_episode_file_segments(profile_slot, episode_ids)
                .await?
        {
            return Err(protected_error());
        }
        Ok(())
    }

    pub(crate) async fn try_episode_segment_write_guard(
        &self,
        title_id: &str,
    ) -> Option<tokio::sync::OwnedMutexGuard<()>> {
        self.runtime
            .jobs
            .interactive_operation_guards
            .try_acquire(&format!("episode-file-segments:{title_id}"))
            .await
    }

    /// Hold confirmation and physical replacement of a title apart. Callers
    /// check the catalog after taking the guard and retain it through the swap.
    pub(crate) async fn episode_segment_write_guard(
        &self,
        title_id: &str,
    ) -> tokio::sync::OwnedMutexGuard<()> {
        self.runtime
            .jobs
            .interactive_operation_guards
            .acquire(&format!("episode-file-segments:{title_id}"))
            .await
    }
}
