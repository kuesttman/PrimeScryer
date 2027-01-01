//! The existing library is visited only on an explicit administrator request.
//! A preview holds one scoring batch and at most one page of suggestions.
use crate::domain_events::DomainEventActor;
use crate::error_reasons::jobs as reasons;
use crate::primary_files::PrimaryPageCursor;
use crate::{
    AppError, AppResult, AppUseCase, JobKey, JobProgressUnit, JobRun, JobRunHandle, JobRunOutcome,
    JobRunProgress, JobRunRegistration, JobTriggerSource,
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use scryer_domain::{AppPermission, LibraryPermission, Title, User};

#[derive(Clone, Debug)]
pub struct LibraryPrimaryFileChange {
    pub title_id: String,
    pub title_name: String,
    pub episode_id: Option<String>,
    pub previous_path: Option<String>,
    pub selected_path: String,
}

#[derive(Debug, Default)]
pub struct LibraryPrimaryFilesPreview {
    pub items: Vec<LibraryPrimaryFileChange>,
    pub next_cursor: Option<String>,
    pub total: usize,
}

fn invalid_cursor() -> AppError {
    AppError::validation_refused(
        reasons::PRIMARY_CURSOR_INVALID,
        "Invalid primary file preview cursor",
    )
}

#[derive(serde::Serialize, serde::Deserialize, Debug, Default, PartialEq, Eq)]
struct SampleCursor {
    library: String,
    batch: Option<PrimaryPageCursor>,
    skip: usize,
}

impl SampleCursor {
    fn decode(library: &str, value: &str) -> AppResult<Self> {
        if value.len() > 65536 {
            return Err(invalid_cursor());
        }
        let raw = URL_SAFE_NO_PAD
            .decode(value)
            .map_err(|_| invalid_cursor())?;
        let cursor: Self = serde_json::from_slice(&raw).map_err(|_| invalid_cursor())?;
        if cursor.library != library {
            return Err(invalid_cursor());
        }
        Ok(cursor)
    }

    fn encode(&self) -> AppResult<String> {
        let data = serde_json::to_vec(self).map_err(|e| AppError::Repository(e.to_string()))?;
        Ok(URL_SAFE_NO_PAD.encode(data))
    }
}

impl AppUseCase {
    pub(crate) async fn primary_library_titles(
        &self,
        library_id: &str,
        after: Option<&(String, String)>,
    ) -> AppResult<(Option<(String, String)>, Vec<Title>)> {
        const PAGE: usize = 50;
        let mut titles = self
            .services
            .catalog
            .titles
            .primary_titles_after(
                library_id,
                after.map(|(name, id)| (name.as_str(), id.as_str())),
                PAGE as u32 + 1,
            )
            .await?;
        let next = if titles.len() > PAGE {
            titles.truncate(PAGE);
            let last = &titles[PAGE - 1];
            Some((last.name.clone(), last.id.clone()))
        } else {
            None
        };
        Ok((next, titles))
    }

    async fn require_primary_library(&self, actor: &User, library_id: &str) -> AppResult<()> {
        self.require_app_permission(actor, AppPermission::ManageSystemSettings)
            .await?;
        self.require_library_permission(actor, library_id, LibraryPermission::ManageTitles)
            .await?;
        let library = self
            .services
            .catalog
            .libraries
            .get_by_id(library_id)
            .await?
            .ok_or_else(|| {
                AppError::not_found_reason(
                    crate::error_reasons::library::RESOURCE_NOT_FOUND,
                    "library",
                )
            })?;
        self.ensure_facet_enabled(&library.facet, "Primary file selection")
            .await?;
        self.require_automatic_primary().await
    }

    async fn require_automatic_primary(&self) -> AppResult<()> {
        if !self.automatic_primary_enabled().await? {
            return Err(AppError::validation_refused(
                reasons::AUTOMATIC_PRIMARY_DISABLED,
                "Automatic primary file selection is disabled",
            ));
        }
        Ok(())
    }

    /// A total requires scoring all batches. Reading just the next sample resumes
    /// at its own batch, including when a large show spans several batches.
    pub async fn preview_library_primary_files(
        &self,
        actor: &User,
        library_id: &str,
        after: Option<&str>,
        limit: usize,
        include_total: bool,
        include_sample: bool,
    ) -> AppResult<LibraryPrimaryFilesPreview> {
        self.require_primary_library(actor, library_id).await?;
        let mut sample = after
            .map(|value| SampleCursor::decode(library_id, value))
            .transpose()?
            .unwrap_or_default();
        let limit = limit.clamp(1, 100);
        let mut page = LibraryPrimaryFilesPreview::default();
        let mut batch = if include_total {
            None
        } else {
            sample.batch.clone()
        };
        let mut collecting = false;
        while include_total || (include_sample && page.next_cursor.is_none()) {
            let (next, changes) = self
                .library_primary_files_batch(library_id, batch.as_ref(), false)
                .await?;
            page.total = page.total.saturating_add(changes.len());
            collecting |= batch == sample.batch;
            if collecting && include_sample && page.next_cursor.is_none() {
                for (i, change) in changes.into_iter().enumerate().skip(sample.skip) {
                    if page.items.len() == limit {
                        page.next_cursor = Some(
                            SampleCursor {
                                library: library_id.to_owned(),
                                batch: batch.take(),
                                skip: i,
                            }
                            .encode()?,
                        );
                        break;
                    }
                    page.items.push(change);
                }
                sample.skip = 0;
            }
            if next.is_none() {
                break;
            }
            batch = next;
        }
        Ok(page)
    }

    pub async fn select_library_primary_files(
        &self,
        actor: &User,
        library_id: &str,
    ) -> AppResult<JobRun> {
        self.require_primary_library(actor, library_id).await?;
        let operation = format!("library_primary_files:{library_id}");
        let guard = self
            .runtime
            .jobs
            .interactive_operation_guards
            .try_acquire(&operation)
            .await
            .ok_or_else(|| {
                AppError::validation_refused(
                    reasons::ALREADY_RUNNING,
                    "Primary file selection is already running",
                )
            })?;
        let mut handle = self
            .register_job_run(
                JobRunRegistration::new(
                    JobKey::LibraryPrimaryFiles,
                    JobTriggerSource::Manual,
                    DomainEventActor::from(actor),
                )
                .operation_type(operation)
                .owner(Some(actor.id.clone()))
                .cancellable(),
            )
            .await?;
        let run = self.registered_run_payload(&handle).await;
        let app = self.clone();
        let library_id = library_id.to_owned();
        self.restore_coordinator().spawn_task(async move {
            let _guard = guard;
            let outcome = match app
                .run_library_primary_files(&library_id, &mut handle)
                .await
            {
                Ok(outcome) => outcome,
                Err(error) => {
                    handle
                        .update_activity(|activity| {
                            activity.outcome_reason = error.reason().map(str::to_owned)
                        })
                        .await;
                    JobRunOutcome::Failed {
                        error_text: error.to_string(),
                    }
                }
            };
            if let Err(error) = handle.finish(outcome).await {
                tracing::error!(%error, "Could not finish primary file selection");
            }
        });
        Ok(run)
    }

    pub(crate) async fn run_library_primary_files(
        &self,
        library_id: &str,
        handle: &mut JobRunHandle,
    ) -> AppResult<JobRunOutcome> {
        let mut batch = None;
        let mut batches = 0_i64;
        let mut changed = 0_usize;
        let token = handle.cancellation();
        // A batch commits atomically. Never drop the write halfway through it.
        while !token.is_cancelled() {
            self.require_automatic_primary().await?;
            if token.is_cancelled() {
                break;
            }
            let (next, changes) = self
                .library_primary_files_batch(library_id, batch.as_ref(), true)
                .await?;
            changed = changed.saturating_add(changes.len());
            batches += 1;
            handle
                .set_progress(JobRunProgress {
                    done: Some(batches),
                    unit: Some(JobProgressUnit::Items),
                    ..Default::default()
                })
                .await;
            if next.is_none() {
                break;
            }
            batch = next;
        }
        let summary_json = Some(
            serde_json::json!({"libraryId":library_id, "batches":batches, "changed":changed})
                .to_string(),
        );
        if token.is_cancelled() {
            Ok(JobRunOutcome::Cancelled {
                summary_text: None,
                summary_json,
            })
        } else {
            Ok(JobRunOutcome::Finished {
                summary_text: None,
                summary_json,
                library_scan_progress: None,
                status: None,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn primary_preview_cursor_preserves_the_position_inside_one_batch_and_the_library() {
        let cursor = SampleCursor {
            library: "one".into(),
            batch: Some(PrimaryPageCursor::default()),
            skip: 3,
        };
        let encoded = cursor.encode().unwrap();
        assert_eq!(SampleCursor::decode("one", &encoded).unwrap(), cursor);
        assert_eq!(
            SampleCursor::decode("two", &encoded).unwrap_err().reason(),
            Some(reasons::PRIMARY_CURSOR_INVALID)
        );
    }
}
