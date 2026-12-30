use std::collections::HashMap;

use async_graphql::{Enum, ID, Lookahead, SimpleObject};
use scryer_application::intake::InventoryList;
use scryer_application::intake::execution::undo::{UndoItem, UndoPreview};
use scryer_application::intake::execution::{
    Effect, EffectState, Execution, Locations, Mode, Progress, Run, RunState,
};
use scryer_application::intake::execution_review::Proof;

use super::Long;

/// Which eligible groups in the exact review to approve.
#[derive(Enum, Clone, Copy, Eq, PartialEq)]
#[graphql(remote = "Mode")]
pub enum IntakeExecutionApprovalMode {
    /// Include all eligible groups regardless of their selection.
    AllEligible,
    /// Include only eligible groups selected in the specified version.
    Selected,
}

/// State of an intake execution approval.
#[derive(Enum, Clone, Copy, Eq, PartialEq)]
#[graphql(remote = "RunState")]
pub enum IntakeExecutionRunState {
    /// The approved intent is being copied into the journal.
    Copying,
    /// All approved effects are recorded and await explicit execution.
    Approved,
    /// The source review is unavailable and copying cannot resume.
    Interrupted,
    /// Explicitly started and waiting for the dispatcher.
    Queued,
    /// Dispatching approved archival effects.
    Running,
    /// Waiting for operator action.
    Paused,
    /// Checking a possible Drive effect using reads.
    Reconciling,
    /// All effects finished with proof.
    Done,
    /// Closed after confirming some effects.
    Partial,
    /// Closed without a confirmed effect after a permanent failure.
    Failed,
    /// Closed without a confirmed effect or unresolved dispatch.
    Cancelled,
}

/// Durable protocol for an intake execution approval.
#[derive(SimpleObject)]
pub struct IntakeExecutionPayload {
    /// The execution ID.
    id: ID,
    /// The batch that produced the review.
    batch_id: ID,
    /// The sealed review, when this execution was based on a review.
    review_id: Option<ID>,
    /// The original execution, when this execution is an undo.
    original_execution_id: Option<ID>,
    /// Current execution state.
    state: IntakeExecutionRunState,
    /// Version required to change the execution.
    version: Long,
    /// Number of effects durably recorded so far.
    effect_count: Long,
    /// Stable reason code, if any.
    reason: Option<String>,
    /// When the approval was first recorded, as an RFC 3339 instant.
    created_at: String,
    /// Counts and sizes for the whole journal, once recorded and while retained.
    progress: Option<IntakeExecutionProgressPayload>,
    /// Name of the shared Drive referenced by the intake batch, if still available.
    source_drive_name: Option<String>,
    /// Name of the intake folder recorded on the batch, if still available.
    source_folder_name: Option<String>,
    /// Drive-relative display path of the intake folder, empty at the Drive root and null when unknown.
    source_folder_path: Option<String>,
    /// Drive-relative path to the discard folder frozen in the archival approval.
    discard_path: Option<String>,
}

impl From<Run> for IntakeExecutionPayload {
    fn from(run: Run) -> Self {
        Self {
            id: ID(run.id),
            batch_id: ID(run.batch_id),
            review_id: run.review_id.map(ID),
            original_execution_id: run.parent_run_id.map(ID),
            state: run.state.into(),
            version: Long(run.version),
            effect_count: Long(run.effect_count),
            reason: run.reason,
            created_at: run.created_at.to_rfc3339(),
            progress: None,
            source_drive_name: None,
            source_folder_name: None,
            source_folder_path: None,
            discard_path: None,
        }
    }
}

/// Number of journaled effects in one state.
#[derive(SimpleObject)]
pub struct IntakeExecutionEffectCountPayload {
    /// The journal state counted.
    state: IntakeExecutionEffectState,
    /// Number of effects in this state across the execution.
    count: Long,
}

/// Progress over the entire journal of an execution.
#[derive(SimpleObject)]
pub struct IntakeExecutionProgressPayload {
    /// Counts for the states present in the entire journal, including folder actions.
    counts: Vec<IntakeExecutionEffectCountPayload>,
    /// Number of journaled files, excluding folder creation.
    total_file_count: Long,
    /// Number of files whose moves Drive confirmed, excluding folder creation.
    confirmed_file_count: Long,
    /// Bytes of all journaled files, excluding folders, or null if any size is unavailable.
    total_bytes: Option<Long>,
    /// Bytes of all confirmed files, excluding folders, or null if any confirmed size is unavailable.
    confirmed_bytes: Option<Long>,
}

impl From<Progress> for IntakeExecutionProgressPayload {
    fn from(progress: Progress) -> Self {
        Self {
            counts: progress
                .counts
                .into_iter()
                .map(|(state, count)| IntakeExecutionEffectCountPayload {
                    state: state.into(),
                    count: Long(count),
                })
                .collect(),
            total_file_count: Long(progress.total_file_count.unwrap_or_default()),
            confirmed_file_count: Long(progress.confirmed_file_count.unwrap_or_default()),
            total_bytes: progress.total_bytes.map(Long),
            confirmed_bytes: progress.confirmed_bytes.map(Long),
        }
    }
}

impl IntakeExecutionPayload {
    /// Resolves progress only when requested on this authorized execution.
    pub async fn for_run(
        service: &Execution,
        run: Run,
        fields: Lookahead<'_>,
    ) -> scryer_application::AppResult<Self> {
        let (payload, error) = Self::for_saved_run(service, run, fields).await;
        error.map_or(Ok(payload), Err)
    }

    /// Keeps an execution that was already saved when only its progress cannot be read.
    pub async fn for_saved_run(
        service: &Execution,
        run: Run,
        fields: Lookahead<'_>,
    ) -> (Self, Option<scryer_application::AppError>) {
        let runs = std::slice::from_ref(&run);
        let progress = selected_progress(service, runs, &fields).await;
        let locations = selected_locations(service, runs, &fields).await;
        let mut payload = Self::from(run);
        let progress_error = match progress {
            Ok(mut values) => {
                payload.progress = values.remove(payload.id.as_str()).map(Into::into);
                None
            }
            Err(error) => Some(error),
        };
        let location_error = match locations {
            Ok(mut values) => {
                payload.set_locations(values.remove(payload.id.as_str()));
                None
            }
            Err(error) => Some(error),
        };
        (payload, progress_error.or(location_error))
    }

    fn set_locations(&mut self, locations: Option<Locations>) {
        if let Some(locations) = locations {
            self.source_drive_name = locations.source_drive_name;
            self.source_folder_name = locations.source_folder_name;
            self.source_folder_path = locations.source_folder_path;
            self.discard_path = locations.discard_path;
        }
    }
}

async fn selected_progress(
    service: &Execution,
    runs: &[Run],
    fields: &Lookahead<'_>,
) -> scryer_application::AppResult<HashMap<String, Progress>> {
    let progress = fields.field("progress");
    if !progress.exists() {
        return Ok(HashMap::new());
    }
    let with_bytes =
        progress.field("totalBytes").exists() || progress.field("confirmedBytes").exists();
    let with_file_counts =
        progress.field("totalFileCount").exists() || progress.field("confirmedFileCount").exists();
    service.progress(runs, with_bytes, with_file_counts).await
}

async fn selected_locations(
    service: &Execution,
    runs: &[Run],
    fields: &Lookahead<'_>,
) -> scryer_application::AppResult<HashMap<String, Locations>> {
    let with_source = fields.field("sourceDriveName").exists()
        || fields.field("sourceFolderName").exists()
        || fields.field("sourceFolderPath").exists();
    let with_discard = fields.field("discardPath").exists();
    if !with_source && !with_discard {
        return Ok(HashMap::new());
    }
    service.locations(runs, with_source, with_discard).await
}

/// The state of one journaled effect.
#[derive(Enum, Clone, Copy, Eq, PartialEq)]
#[graphql(remote = "EffectState")]
pub enum IntakeExecutionEffectState {
    /// Intent is recorded and has not been dispatched.
    Pending,
    /// The requested resources are reserved and the effect has never been sent.
    Prepared,
    /// A dispatch checkpoint committed and Drive may have received the request.
    Armed,
    /// A potential Drive effect still lacks proof.
    SentUnproved,
    /// Drive metadata proved the approved change.
    DriveConfirmed,
    /// The journal has no open dispatch for this effect.
    NotApplied,
    /// A definitive item refusal was recorded before the worker dispatched it.
    Skipped,
    /// The Drive file matches neither journaled state.
    Diverged,
}

/// Abbreviated file evidence recorded in the review.
#[derive(SimpleObject)]
pub struct IntakeExecutionEvidence {
    /// The stable Drive file ID.
    id: ID,
    /// The path shown in the execution review.
    path: String,
    /// The observed Drive version.
    version: Option<String>,
    /// The observed file size in bytes.
    size_bytes: Option<Long>,
    /// The observed MD5 checksum.
    md5: Option<String>,
}

impl From<Proof> for IntakeExecutionEvidence {
    fn from(proof: Proof) -> Self {
        Self {
            id: ID(proof.id),
            path: proof.path,
            version: proof.version,
            size_bytes: proof.size.map(Long),
            md5: proof.md5,
        }
    }
}

/// One archival effect in the durable approval journal.
#[derive(SimpleObject)]
pub struct IntakeExecutionEffectPayload {
    /// The stable sequence within this execution.
    sequence: Long,
    /// The group ID from the sealed review.
    group_id: ID,
    /// Current effect state.
    state: IntakeExecutionEffectState,
    /// Whether this effect creates an approved missing folder.
    creates_folder: bool,
    /// The file's prior evidence or the folder's planned identity and path.
    before: IntakeExecutionEvidence,
    /// Drive metadata recorded after proving the exact effect.
    after: Option<IntakeExecutionEvidence>,
    /// The retained equal file's evidence.
    survivor: Option<IntakeExecutionEvidence>,
    /// The approved destination path for this effect.
    destination_path: Option<String>,
    /// Stable reason code, if any.
    reason: Option<String>,
    /// Original effect sequence for an inverse move.
    original_sequence: Option<Long>,
    /// The inverse execution that proved this effect was undone.
    undone_by_execution_id: Option<ID>,
}

impl From<Effect> for IntakeExecutionEffectPayload {
    fn from(effect: Effect) -> Self {
        let snapshot = effect.intent.snapshot;
        Self {
            sequence: Long(effect.sequence),
            group_id: ID(effect.group_id),
            state: effect.state.into(),
            creates_folder: effect.intent.create_folder,
            before: snapshot.before.into(),
            after: effect
                .receipt
                .and_then(|receipt| receipt.after)
                .map(Into::into),
            survivor: snapshot.survivor.map(Into::into),
            destination_path: snapshot.destination_path,
            reason: effect.reason,
            original_sequence: effect.original_sequence.map(Long),
            undone_by_execution_id: effect.undone_by_run_id.map(ID),
        }
    }
}

/// One move in a review of an inverse execution.
#[derive(SimpleObject)]
pub struct IntakeUndoEffectPayload {
    /// Sequence in the original execution.
    sequence: Long,
    /// The original review group ID.
    group_id: ID,
    /// The original evidence, including the path the file would return to.
    origin: IntakeExecutionEvidence,
    /// The proof recorded after archiving, if confirmed.
    archived: Option<IntakeExecutionEvidence>,
    /// Stable reason code for a conflict or unavailable move.
    reason: Option<String>,
    /// The inverse execution that already proved the file was returned.
    undone_by_execution_id: Option<ID>,
}

impl From<UndoItem> for IntakeUndoEffectPayload {
    fn from(item: UndoItem) -> Self {
        Self {
            sequence: Long(item.sequence),
            group_id: ID(item.group_id),
            origin: item.origin.into(),
            archived: item.archived.map(Into::into),
            reason: item.reason,
            undone_by_execution_id: item.undone_by_run_id.map(ID),
        }
    }
}

/// A page of the versioned review for an undo.
#[derive(SimpleObject)]
pub struct IntakeUndoPreviewPayload {
    /// The original execution version required to confirm this scope.
    version: Long,
    /// Files eligible to return across the requested scope before live Drive checks.
    file_count: Long,
    /// Original moves in reverse execution order.
    items: Vec<IntakeUndoEffectPayload>,
    /// Cursor for the next page of this version and scope.
    next_cursor: Option<String>,
}

impl From<UndoPreview> for IntakeUndoPreviewPayload {
    fn from(preview: UndoPreview) -> Self {
        Self {
            version: Long(preview.version),
            file_count: Long(preview.file_count.unwrap_or_default()),
            items: preview.effects.items.into_iter().map(Into::into).collect(),
            next_cursor: preview.effects.next_cursor,
        }
    }
}

/// One page of intake execution approvals.
#[derive(SimpleObject)]
pub struct IntakeExecutionHistoryPayload {
    /// Approvals from newest to oldest.
    items: Vec<IntakeExecutionPayload>,
    /// Cursor for the next page, if any.
    next_cursor: Option<String>,
}

/// One page of journaled effects.
#[derive(SimpleObject)]
pub struct IntakeExecutionEffectsPayload {
    /// Approved effects in their review order.
    items: Vec<IntakeExecutionEffectPayload>,
    /// Cursor for the next page, if any.
    next_cursor: Option<String>,
}

impl IntakeExecutionHistoryPayload {
    /// Resolves selected progress and locations in batches for the authorized page.
    pub async fn for_page(
        service: &Execution,
        page: InventoryList<Run>,
        fields: Lookahead<'_>,
    ) -> scryer_application::AppResult<Self> {
        let fields = fields.field("items");
        let mut progress = selected_progress(service, &page.items, &fields).await?;
        let mut locations = selected_locations(service, &page.items, &fields).await?;
        let items = page
            .items
            .into_iter()
            .map(|run| {
                let mut payload = IntakeExecutionPayload::from(run);
                payload.progress = progress.remove(payload.id.as_str()).map(Into::into);
                payload.set_locations(locations.remove(payload.id.as_str()));
                payload
            })
            .collect();
        Ok(Self {
            items,
            next_cursor: page.next_cursor,
        })
    }
}

impl From<InventoryList<Effect>> for IntakeExecutionEffectsPayload {
    fn from(page: InventoryList<Effect>) -> Self {
        Self {
            items: page.items.into_iter().map(Into::into).collect(),
            next_cursor: page.next_cursor,
        }
    }
}
