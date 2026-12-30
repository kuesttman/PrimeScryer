//! Exact approval, execution control and bounded journal reads.

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use scryer_domain::{
    DomainEventPayload, IntakeExecutionApprovedEventData, LibraryPermission, NewDomainEvent, User,
};
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, Notify};

use super::execution_review::{Proof, Snapshot};
use super::identification::{check_group_id, page};
use super::inventory::{check_first, check_id};
use super::{InventoryList, refusal};
use crate::{
    AppError, AppResult, AppUseCase, DomainEventActor, domain_events::new_user_domain_event,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Mode {
    AllEligible,
    Selected,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Approval {
    pub preview_id: String,
    pub expected_plan_version: i64,
    pub expected_selection_version: i64,
    pub mode: Mode,
    pub request_id: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunState {
    Copying,
    Approved,
    Interrupted,
    Queued,
    Running,
    Paused,
    Reconciling,
    Done,
    Partial,
    Failed,
    Cancelled,
}

impl RunState {
    pub fn token(self) -> &'static str {
        match self {
            Self::Copying => "COPYING",
            Self::Approved => "APPROVED",
            Self::Interrupted => "INTERRUPTED",
            Self::Queued => "QUEUED",
            Self::Running => "RUNNING",
            Self::Paused => "PAUSED",
            Self::Reconciling => "RECONCILING",
            Self::Done => "DONE",
            Self::Partial => "PARTIAL",
            Self::Failed => "FAILED",
            Self::Cancelled => "CANCELLED",
        }
    }

    pub fn is_closed(self) -> bool {
        matches!(
            self,
            Self::Interrupted | Self::Done | Self::Partial | Self::Failed | Self::Cancelled
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    Start { request_id: String },
    Pause,
    Resume,
    Cancel,
    CloseDiverged,
}

#[derive(Clone, Debug)]
pub struct Control {
    pub id: String,
    pub expected_version: i64,
    pub command: Command,
}

#[derive(Debug)]
pub struct Run {
    pub id: String,
    pub batch_id: String,
    pub review_id: Option<String>,
    pub parent_run_id: Option<String>,
    pub state: RunState,
    pub version: i64,
    pub effect_count: i64,
    pub undo_expired: bool,
    pub reason: Option<String>,
    pub created_at: DateTime<Utc>,
    pub library_ids: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Intent {
    pub group_version: i64,
    pub snapshot: Snapshot,
    pub destination_key: Option<String>,
    #[serde(default)]
    pub create_folder: bool,
    /// The original proof supplying the destination of an inverse move.
    #[serde(default)]
    pub undo_destination: Option<Proof>,
}

/// A journal key for an approved missing folder. It cannot be a Drive ID.
pub const FOLDER_KEY_PREFIX: &str = ":folder:";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EffectState {
    Pending,
    Prepared,
    Armed,
    SentUnproved,
    DriveConfirmed,
    NotApplied,
    Skipped,
    Diverged,
}

impl EffectState {
    pub fn token(self) -> &'static str {
        match self {
            Self::Pending => "PENDING",
            Self::Prepared => "PREPARED",
            Self::Armed => "ARMED",
            Self::SentUnproved => "SENT_UNPROVED",
            Self::DriveConfirmed => "DRIVE_CONFIRMED",
            Self::NotApplied => "NOT_APPLIED",
            Self::Skipped => "SKIPPED",
            Self::Diverged => "DIVERGED",
        }
    }

    pub fn parse(state: &str) -> AppResult<Self> {
        match state {
            "PENDING" => Ok(Self::Pending),
            "PREPARED" => Ok(Self::Prepared),
            "ARMED" => Ok(Self::Armed),
            "SENT_UNPROVED" => Ok(Self::SentUnproved),
            "DRIVE_CONFIRMED" => Ok(Self::DriveConfirmed),
            "NOT_APPLIED" => Ok(Self::NotApplied),
            "SKIPPED" => Ok(Self::Skipped),
            "DIVERGED" => Ok(Self::Diverged),
            _ => Err(AppError::Repository("invalid intake effect state".into())),
        }
    }

    pub fn unresolved(self) -> bool {
        matches!(self, Self::Armed | Self::SentUnproved | Self::Diverged)
    }
}

/// Sizes and state counts over the complete journal of an execution.
#[derive(Debug)]
pub struct Progress {
    /// Number of journaled effects in each state present in the execution.
    pub counts: Vec<(EffectState, i64)>,
    /// Number of journaled files, when requested.
    pub total_file_count: Option<i64>,
    /// Number of journaled files whose moves Drive has confirmed, when requested.
    pub confirmed_file_count: Option<i64>,
    /// Total bytes of journaled files, excluding folder creation.
    pub total_bytes: Option<i64>,
    /// Total bytes of files whose moves Drive has confirmed.
    pub confirmed_bytes: Option<i64>,
}

/// Display locations for one execution, loaded only when selected.
#[derive(Debug)]
pub struct Locations {
    /// Name of the shared Drive referenced by the retained intake batch.
    pub source_drive_name: Option<String>,
    /// Name of the intake folder recorded on the retained batch.
    pub source_folder_name: Option<String>,
    /// Drive-relative display path of the intake folder, when known.
    pub source_folder_path: Option<String>,
    /// Drive-relative discard path frozen in the approval.
    pub discard_path: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Effect {
    pub sequence: i64,
    pub group_id: String,
    pub state: EffectState,
    pub intent: Intent,
    pub reason: Option<String>,
    pub receipt: Option<worker::Receipt>,
    /// Confirmed folder dependencies, resolved for this dispatch page only.
    pub created_parents: Vec<String>,
    pub original_sequence: Option<i64>,
    pub undone_by_run_id: Option<String>,
}

pub mod undo;
pub mod worker;

#[async_trait]
pub trait Repository: Send + Sync {
    async fn control(
        &self,
        owner: &str,
        libraries: &[String],
        request: &Control,
        now: DateTime<Utc>,
    ) -> AppResult<Run>;

    async fn next_dispatch(&self, now: DateTime<Utc>) -> AppResult<Option<worker::Work>>;
    /// Only Close has no target. The effect supplies the expected state and attempt.
    async fn checkpoint(
        &self,
        work: &worker::Work,
        effect: Option<&Effect>,
        change: worker::Change,
    ) -> AppResult<bool>;
    /// Commit one bounded recovery pass and decide the run state only once.
    async fn record_page(
        &self,
        work: &worker::Work,
        observations: Vec<(i64, worker::Change)>,
    ) -> AppResult<bool>;
    async fn prune_journal_chunk(&self, older_than: DateTime<Utc>) -> AppResult<bool>;

    async fn seal(
        &self,
        owner: &str,
        approval: &Approval,
        allowed_libraries: &[String],
        now: DateTime<Utc>,
    ) -> AppResult<Run>;

    async fn copy_page(&self, owner: &str, id: &str, now: DateTime<Utc>) -> AppResult<Run>;
    async fn get(&self, owner: &str, id: &str) -> AppResult<Run>;
    async fn history(
        &self,
        owner: &str,
        libraries: &[String],
        after: Option<&str>,
        limit: u32,
    ) -> AppResult<Vec<Run>>;

    /// Reads whole-journal progress for one bounded page of authorized run IDs.
    async fn progress(
        &self,
        ids: &[&str],
        with_bytes: bool,
        with_file_counts: bool,
    ) -> AppResult<HashMap<String, Progress>>;

    /// Reads display locations for a bounded page of authorized runs.
    async fn locations(
        &self,
        ids: &[&str],
        with_source: bool,
        with_discard: bool,
    ) -> AppResult<HashMap<String, Locations>>;

    async fn effects(
        &self,
        id: &str,
        group: Option<&str>,
        after: i64,
        limit: u32,
    ) -> AppResult<Vec<Effect>>;

    async fn undo_page(
        &self,
        owner: &str,
        scope: &undo::UndoScope,
        before: i64,
        limit: u32,
        count_files: bool,
    ) -> AppResult<undo::UndoPage>;

    async fn confirm_undo(
        &self,
        owner: &str,
        libraries: &[String],
        request: &undo::UndoRequest,
        now: DateTime<Utc>,
    ) -> AppResult<Run>;
}

pub struct Execution {
    store: Arc<dyn Repository>,
    wake: Notify,
    dispatch: Mutex<u64>,
    refused_checkpoint: std::sync::Mutex<Option<(String, i64)>>,
}

impl Execution {
    pub fn new(store: Arc<dyn Repository>) -> Self {
        Self {
            store,
            wake: Notify::new(),
            dispatch: Mutex::new(0),
            refused_checkpoint: std::sync::Mutex::new(None),
        }
    }

    pub async fn control(
        &self,
        app: &AppUseCase,
        actor: &User,
        request: Control,
    ) -> AppResult<Run> {
        check_id(&request.id, refusal::EXEC_NOT_FOUND)?;
        if let Command::Start { request_id } = &request.command {
            check_request_id(request_id)?;
        }
        let drive = app.drive_connections()?;
        let _dispatch = self.dispatch.lock().await;
        let libraries = libraries(app, actor).await?;
        let result = self
            .store
            .control(&actor.id, &libraries, &request, drive.intake_now())
            .await;
        // A commit error can arrive after the transaction commits.
        self.wake.notify_one();
        result
    }

    pub(crate) async fn dispatch_guard(&self) -> tokio::sync::MutexGuard<'_, u64> {
        self.dispatch.lock().await
    }

    pub async fn prune(
        &self,
        older_than: DateTime<Utc>,
        stopped: impl Fn() -> bool,
    ) -> AppResult<()> {
        while !stopped() && self.store.prune_journal_chunk(older_than).await? {
            tokio::task::yield_now().await;
        }
        Ok(())
    }

    pub async fn approve(
        &self,
        app: &AppUseCase,
        actor: &User,
        approval: Approval,
    ) -> AppResult<Run> {
        check_id(&approval.preview_id, refusal::EXEC_REVIEW_NOT_FOUND)?;
        check_request_id(&approval.request_id)?;
        let libraries = libraries(app, actor).await?;
        let drive = app.drive_connections()?;
        let review = drive.intake_execution_review()?;
        let mut run = self
            .store
            .seal(&actor.id, &approval, &libraries, drive.intake_now())
            .await?;
        if run.state == RunState::Copying {
            review.wake();
        }
        while run.state == RunState::Copying {
            run = self
                .store
                .copy_page(&actor.id, &run.id, drive.intake_now())
                .await?;
        }
        Ok(run)
    }

    pub async fn get(&self, app: &AppUseCase, actor: &User, id: &str) -> AppResult<Run> {
        check_id(id, refusal::EXEC_NOT_FOUND)?;
        let run = self.store.get(&actor.id, id).await?;
        check_access(&libraries(app, actor).await?, &run.library_ids)?;
        Ok(run)
    }

    pub async fn history(
        &self,
        app: &AppUseCase,
        actor: &User,
        after: Option<&str>,
        first: u32,
    ) -> AppResult<InventoryList<Run>> {
        check_first(first)?;
        if let Some(id) = after {
            check_id(id, refusal::CURSOR_INVALID)?;
        }
        let libraries = libraries(app, actor).await?;
        let mut items = self
            .store
            .history(&actor.id, &libraries, after, first + 1)
            .await?;
        let more = items.len() > first as usize;
        items.truncate(first as usize);
        let next_cursor = items.last().filter(|_| more).map(|run| run.id.clone());
        Ok(InventoryList { items, next_cursor })
    }

    /// Reads progress for the authorized runs returned by a detail or history request.
    pub async fn progress(
        &self,
        runs: &[Run],
        with_bytes: bool,
        with_file_counts: bool,
    ) -> AppResult<HashMap<String, Progress>> {
        let ids = runs
            .iter()
            .filter(|run| {
                !run.undo_expired && !matches!(run.state, RunState::Copying | RunState::Interrupted)
            })
            .map(|run| run.id.as_str())
            .collect::<Vec<_>>();
        self.store
            .progress(&ids, with_bytes, with_file_counts)
            .await
    }

    /// Loads display locations using only runs already authorized for this request.
    pub async fn locations(
        &self,
        runs: &[Run],
        with_source: bool,
        with_discard: bool,
    ) -> AppResult<HashMap<String, Locations>> {
        let ids = runs.iter().map(|run| run.id.as_str()).collect::<Vec<_>>();
        self.store.locations(&ids, with_source, with_discard).await
    }

    pub async fn effects(
        &self,
        app: &AppUseCase,
        actor: &User,
        id: &str,
        group: Option<&str>,
        after: Option<&str>,
        first: u32,
    ) -> AppResult<InventoryList<Effect>> {
        if let Some(group) = group {
            check_group_id(group)?;
        }
        let scope = format!("{id}:effects:{}:", group.unwrap_or_default());
        let after = journal_cursor(&scope, after, first)?.unwrap_or_default();
        let run = self.get(app, actor, id).await?;
        let rows = if !matches!(run.state, RunState::Copying | RunState::Interrupted) {
            self.store.effects(id, group, after, first + 1).await?
        } else {
            Vec::new()
        };
        Ok(page(rows, first, &scope, |effect| effect.sequence))
    }
}

fn journal_cursor(scope: &str, cursor: Option<&str>, first: u32) -> AppResult<Option<i64>> {
    check_first(first)?;
    cursor
        .map(|cursor| {
            cursor
                .strip_prefix(scope)
                .and_then(|value| value.parse::<i64>().ok())
                .filter(|value| *value > 0)
                .ok_or_else(|| refusal::execution_boundary(refusal::CURSOR_INVALID))
        })
        .transpose()
}

fn check_request_id(request_id: &str) -> AppResult<()> {
    if request_id.is_empty() || request_id.len() > 128 || request_id.chars().any(char::is_control) {
        return Err(crate::drive_connections::refusal::refused(
            crate::drive_connections::refusal::REQUEST_INVALID,
        ));
    }
    Ok(())
}

async fn libraries(app: &AppUseCase, actor: &User) -> AppResult<Vec<String>> {
    app.authorized_library_ids(actor, None, LibraryPermission::ManageLibrary)
        .await
}

pub fn check_access(allowed: &[String], required: &[String]) -> AppResult<()> {
    if required.iter().all(|id| allowed.contains(id)) {
        Ok(())
    } else {
        Err(refusal::refused(refusal::PLAN_ROUTE, None, None))
    }
}

impl AppUseCase {
    pub(crate) async fn intake_dispatch_guard(&self) -> Option<tokio::sync::MutexGuard<'_, u64>> {
        let execution = self.drive_connections().ok()?.intake_execution().ok()?;
        let mut generation = execution.dispatch_guard().await;
        *generation = generation.wrapping_add(1);
        Some(generation)
    }
}

pub fn approval_event(owner: &str, run: &Run, now: DateTime<Utc>) -> AppResult<NewDomainEvent> {
    let review_id = run
        .review_id
        .clone()
        .ok_or_else(|| AppError::Repository("approved intake execution has no review ID".into()))?;
    let mut event = new_user_domain_event(
        DomainEventActor::user_id(owner.to_owned()),
        owner,
        DomainEventPayload::IntakeExecutionApproved(IntakeExecutionApprovedEventData {
            execution_id: run.id.clone(),
            batch_id: run.batch_id.clone(),
            review_id,
            effect_count: run.effect_count,
        }),
    );
    event.occurred_at = now;
    Ok(event)
}
