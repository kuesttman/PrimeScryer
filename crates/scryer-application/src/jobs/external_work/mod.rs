//! External producers own the lifetime of the work. The usual JobRun tracker
//! owns the live view; its last checkpoint also serializes writes for that id.
use super::*;
use crate::domain_events::{DomainEventActor, new_job_run_domain_event};
use chrono::{DateTime, SubsecRound, TimeDelta, Utc};
use scryer_domain::{DomainEventPayload, JobRunFailedEventData};
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, sync::Arc};
use tokio::sync::{Mutex, OnceCell};

mod drive;
mod limits;
pub mod refusal;
mod servers;
mod validation;

pub use drive::{DriveCheckpoint, DriveUsage};
pub use limits::*;
pub use servers::{MAX_SERVERS, ServerHealth, ServerSnapshot, ServerView};

#[derive(Default)]
pub(super) struct Operations {
    servers: OnceCell<servers::Servers>,
    limits: OnceCell<Mutex<OperationsLimits>>,
    drive: Mutex<Option<drive::Ledger>>,
}

pub(super) const ID_PREFIX: &str = "external-work-";
pub(crate) const MAX_ACTIVE: usize = 256;
const ORPHAN_TIMEOUT: TimeDelta = TimeDelta::hours(24);
const WRITE_INTERVAL: TimeDelta = TimeDelta::seconds(15);

type Active = HashMap<String, Arc<Mutex<JobRunRecord>>>;
type Records = Arc<Mutex<Active>>;
pub(super) type Checkpoints = OnceCell<Records>;

#[derive(Clone, Copy, Debug)]
pub enum Unit {
    Items,
    Bytes,
}

#[derive(Clone, Debug)]
pub struct Start {
    pub key: Option<String>,
    pub name: String,
    pub kind: String,
    pub server: Option<String>,
    pub total: Option<i64>,
    pub unit: Unit,
    pub timeout_minutes: Option<i32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ItemResult {
    Ok,
    Failed,
    Skipped,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Item {
    pub name: String,
    pub result: ItemResult,
    pub before: Option<String>,
    pub after: Option<String>,
    pub error_code: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Report {
    pub drive_bytes: Option<i64>,
    pub done: i64,
    pub total: Option<i64>,
    pub failed: i64,
    pub rate: Option<f64>,
    pub estimated_finish_at: Option<DateTime<Utc>>,
    pub message: Option<String>,
    pub items: Vec<Item>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Pause,
    Resume,
    Stop,
}

#[derive(Clone, Copy, Debug)]
pub enum Outcome {
    Completed,
    Warning,
    Failed,
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Details {
    pub name: String,
    pub kind: String,
    pub timeout_minutes: i32,
    pub last_report_at: DateTime<Utc>,
    pub failed: i64,
    pub message: Option<String>,
    pub items: Vec<Item>,
    /// Reason in the latest reply to the producer. Live only, never checkpointed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pause_reason: Option<PauseReason>,
}

fn orphaned(progress: Option<&str>, now: DateTime<Utc>) -> bool {
    decode(progress).is_some_and(|details| now - details.last_report_at > ORPHAN_TIMEOUT)
}

fn decode(json: Option<&str>) -> Option<Details> {
    serde_json::from_str(json?).ok()
}

/// The live details without the reason of a past reply, as they may be saved.
fn without_pause_reason(json: Option<String>) -> Option<String> {
    match decode(json.as_deref()) {
        Some(mut details) if details.pause_reason.is_some() => {
            details.pause_reason = None;
            Some(serde_json::json!(details).to_string())
        }
        _ => json,
    }
}

pub(super) fn display_name(record: &JobRunRecord) -> String {
    if record.job_key == JobKey::ExternalWork
        && let Some(details) = decode(record.progress_json.as_deref())
    {
        return details.name;
    }
    record.job_key.display_name().to_owned()
}

impl JobRun {
    pub fn external_work(&self) -> Option<Details> {
        if self.job_key != JobKey::ExternalWork {
            return None;
        }
        decode(self.progress_json.as_deref())
    }
}

fn not_active() -> AppError {
    AppError::validation_refused(refusal::NOT_ACTIVE, "External work is not active")
}

fn invalid_record() -> AppError {
    AppError::validation_refused(refusal::INVALID_RECORD, "Invalid stored external work")
}

fn write_task_failed(_: tokio::task::JoinError) -> AppError {
    AppError::Repository("External work write task failed".into())
}

fn run_id(actor: &User, key: Option<&str>) -> String {
    // Scope replay to the initiating account. No caller-supplied id or raw
    // key can collide with another kind of run or appear in its events.
    match key {
        Some(key) => {
            let mut digest = blake3::Hasher::new();
            digest
                .update(actor.id.as_bytes())
                .update(&[0])
                .update(key.as_bytes());
            format!("{ID_PREFIX}{}", digest.finalize().to_hex())
        }
        None => format!("{ID_PREFIX}{}", uuid::Uuid::new_v4()),
    }
}

impl AppUseCase {
    #[cfg(test)]
    pub(crate) async fn has_external_slot(&self, id: &str) -> bool {
        self.external_checkpoints()
            .await
            .unwrap()
            .lock()
            .await
            .contains_key(id)
    }

    pub fn external_work_no_signal(
        &self,
        last_report_at: DateTime<Utc>,
        timeout_minutes: i32,
    ) -> bool {
        self.runtime.environment.now() - last_report_at
            >= TimeDelta::minutes(i64::from(timeout_minutes))
    }

    pub(super) async fn external_checkpoints(&self) -> AppResult<&Records> {
        let tracker = &self.runtime.jobs.job_run_tracker;
        tracker
            .external
            .get_or_try_init(|| async {
                let records = self
                    .services
                    .events
                    .job_runs
                    .list_job_run_history(
                        &JobRunHistoryFilter {
                            job_key: Some(JobKey::ExternalWork),
                            statuses: JobRunStatus::ACTIVE.to_vec(),
                            ..Default::default()
                        },
                        None,
                        MAX_ACTIVE,
                    )
                    .await?;
                let now = self.runtime.environment.now();
                let (mut stale, records): (Vec<_>, Vec<_>) = records
                    .into_iter()
                    .partition(|record| orphaned(record.progress_json.as_deref(), now));
                self.fail_orphans(&mut stale, now).await?;
                self.publish_orphans(stale).await;
                let mut active = HashMap::new();
                for record in records {
                    tracker
                        .upsert_active_run(JobRun::from_record(&record, None))
                        .await;
                    active.insert(record.id.clone(), Arc::new(Mutex::new(record)));
                }
                Ok(Arc::new(Mutex::new(active)))
            })
            .await
    }

    async fn fail_orphans(&self, runs: &mut [JobRunRecord], now: DateTime<Utc>) -> AppResult<()> {
        if runs.is_empty() {
            return Ok(());
        }
        for run in runs.iter_mut() {
            run.status = JobRunStatus::Failed;
            run.completed_at = Some(now);
            run.updated_at = now;
            run.activity.outcome_reason = Some(refusal::ORPHANED.into());
            run.summary_json = None;
        }
        self.services
            .events
            .job_runs
            .fail_orphaned_external_work(runs)
            .await
    }

    async fn publish_orphans(&self, runs: Vec<JobRunRecord>) {
        if runs.is_empty() {
            return;
        }
        let mut events = Vec::with_capacity(runs.len());
        for run in runs {
            self.runtime
                .jobs
                .job_run_tracker
                .upsert_active_run(JobRun::from_record(&run, None))
                .await;
            events.push(new_job_run_domain_event(
                DomainEventActor::system(),
                run.id.clone(),
                DomainEventPayload::JobRunFailed(JobRunFailedEventData {
                    run_id: run.id,
                    job_key: run.job_key.as_str().to_owned(),
                    error_text: None,
                }),
            ));
        }
        let _ = self.append_domain_events(events).await;
    }

    async fn reclaim_external_slots(&self, active: &mut Active) -> AppResult<()> {
        let now = self.runtime.environment.now();
        let mut guards = Vec::new();
        let mut stale = Vec::new();
        let mut retired = Vec::new();
        for (id, slot) in active.iter() {
            // Never wait for a finish holding the per-run lock while it waits
            // to remove its slot. A concurrent report also gets precedence.
            let Ok(saved) = slot.clone().try_lock_owned() else {
                continue;
            };
            let Some(live) = self.runtime.jobs.job_run_tracker.active_run(id).await else {
                // A previous finish may have retired the run but left its slot.
                retired.push(id.clone());
                continue;
            };
            // Idle heartbeats advance only the live clock.
            if orphaned(live.progress_json.as_deref(), now) {
                let mut record = saved.clone();
                record.progress_json = without_pause_reason(live.progress_json);
                record.activity.progress = live.activity.progress;
                stale.push(record);
                guards.push(saved);
            }
        }
        for id in retired {
            active.remove(&id);
        }
        if !stale.is_empty() {
            self.flush_drive_usage().await?;
        }
        self.fail_orphans(&mut stale, now).await?;
        // Retire the slots before any further await, even if the request
        // is cancelled while publishing the terminal events.
        for mut saved in guards {
            saved.status = JobRunStatus::Failed;
            active.remove(&saved.id);
        }
        self.publish_orphans(stale).await;
        Ok(())
    }

    pub async fn start_external_work(&self, actor: &User, start: Start) -> AppResult<JobRun> {
        self.require_app_permission(actor, AppPermission::RunExternalWork)
            .await?;
        start.validate()?;
        let id = run_id(actor, start.key.as_deref());
        // One admission at a time on this single node. The primary key is
        // also the durable replay receipt for as long as history is retained.
        let mut active = self
            .external_checkpoints()
            .await?
            .clone()
            .lock_owned()
            .await;
        let tracker = &self.runtime.jobs.job_run_tracker;
        if active.contains_key(&id)
            && let Some(run) = tracker.active_run(&id).await
        {
            return Ok(run);
        }
        if start.key.is_some()
            && let Some(record) = self.services.events.job_runs.get_job_run(&id).await?
        {
            if record.job_key != JobKey::ExternalWork
                || record.actor_user_id.as_deref() != Some(actor.id.as_str())
            {
                return Err(invalid_record());
            }
            let run = JobRun::from_record(&record, None);
            if !record.status.is_terminal() {
                tracker.upsert_active_run(run.clone()).await;
                active.insert(id, Arc::new(Mutex::new(record)));
            }
            return Ok(run);
        }
        if active.len() >= MAX_ACTIVE {
            self.reclaim_external_slots(&mut active).await?;
        }
        if active.len() >= MAX_ACTIVE {
            return Err(AppError::validation_refused(
                refusal::CAPACITY,
                "Too many active external runs",
            ));
        }
        let details = Details {
            name: start.name,
            kind: start.kind,
            timeout_minutes: start.timeout_minutes.unwrap_or(5),
            last_report_at: self.runtime.environment.now(),
            failed: 0,
            message: None,
            items: Vec::new(),
            pause_reason: None,
        };
        let activity = JobRunActivity {
            runs_on: JobRunsOn::from_worker(start.server),
            progress: JobRunProgress {
                done: Some(0),
                total: start.total,
                unit: Some(match start.unit {
                    Unit::Items => JobProgressUnit::Items,
                    Unit::Bytes => JobProgressUnit::Bytes,
                }),
                ..Default::default()
            },
            ..Default::default()
        };
        let registration = JobRunRegistration::new(
            JobKey::ExternalWork,
            JobTriggerSource::Manual,
            DomainEventActor::user(actor),
        )
        .run_id(id.clone())
        .owner(Some(actor.id.clone()))
        .activity(activity)
        .progress_json(Some(serde_json::json!(details).to_string()));
        // Keep admission locked through publication and slot installation,
        // even if the request stops waiting after the insert.
        let app = self.clone();
        tokio::spawn(async move {
            let handle = app.register_job_run(registration).await?;
            let record = handle.record().clone();
            handle.release();
            let run = JobRun::from_record(&record, None);
            active.insert(id, Arc::new(Mutex::new(record)));
            Ok(run)
        })
        .await
        .map_err(write_task_failed)?
    }

    /// The active run a producer reports on. A program acts on the runs its
    /// own account started. A system settings manager acts on any run, and is
    /// the only one who can act on a run stored without an owner.
    async fn producer_record(
        &self,
        actor: &User,
        id: &str,
    ) -> AppResult<tokio::sync::OwnedMutexGuard<JobRunRecord>> {
        self.require_app_permission(actor, AppPermission::RunExternalWork)
            .await?;
        let record = self.external_record(id).await?;
        if record.actor_user_id.as_deref() != Some(actor.id.as_str())
            && !self
                .has_app_permission(actor, AppPermission::ManageSystemSettings)
                .await?
        {
            return Err(AppError::unauthorized_reason(
                refusal::NOT_OWNER,
                "External work belongs to another account",
            ));
        }
        Ok(record)
    }

    /// Lock an active external run. Callers check permissions first.
    async fn external_record(
        &self,
        id: &str,
    ) -> AppResult<tokio::sync::OwnedMutexGuard<JobRunRecord>> {
        validation::text(id, 128)?;
        let slot = self
            .external_checkpoints()
            .await?
            .lock()
            .await
            .get(id)
            .cloned()
            .ok_or_else(not_active)?;
        let record = slot.lock_owned().await;
        if record.status.is_terminal() {
            return Err(not_active());
        }
        Ok(record)
    }

    pub async fn report_external_work(
        &self,
        actor: &User,
        id: &str,
        report: Report,
    ) -> AppResult<Decision> {
        let mut saved = self.producer_record(actor, id).await?;
        let tracker = &self.runtime.jobs.job_run_tracker;
        let mut run = tracker.active_run(id).await.ok_or_else(not_active)?;
        let mut details = run.external_work().ok_or_else(invalid_record)?;
        let total = report.total.or(run.activity.progress.total);
        report.validate(total)?;
        let limits = self.current_limits().await?;
        let now = self.runtime.environment.now();
        let progress = JobRunProgress {
            done: Some(report.done),
            total,
            unit: run.activity.progress.unit,
            rate: report.rate,
            // Compare at PostgreSQL's timestamp precision on both stores.
            estimated_finish_at: report.estimated_finish_at.map(|eta| eta.trunc_subsecs(6)),
            phase: None,
        };
        details.failed = report.failed;
        details.message = report.message;
        details.items = report.items;
        // The checkpoint below must not change because of a past reply.
        details.pause_reason = None;
        let mut previous = decode(saved.progress_json.as_deref()).ok_or_else(invalid_record)?;
        let due = now - previous.last_report_at >= WRITE_INTERVAL;
        // A heartbeat updates liveness in memory, never dirties a checkpoint.
        previous.last_report_at = details.last_report_at;
        let dirty = previous != details || saved.activity.progress != progress;
        details.last_report_at = now;
        run.activity.progress = progress;
        run.progress_json = Some(serde_json::json!(details).to_string());
        let used = self
            .record_drive_bytes(id, &details.kind, report.drive_bytes, now)
            .await?;
        if due && dirty {
            let mut next = saved.clone();
            next.progress_json = run.progress_json.clone();
            next.activity.progress = run.activity.progress.clone();
            next.summary_json = None;
            *saved = self.services.events.job_runs.update_job_run(&next).await?;
        }
        run.status = saved.status;
        let decision = limits.lock().await.decide(&run, &details.kind, now, used);
        if decision.reason.is_some() {
            details.pause_reason = decision.reason;
            run.progress_json = Some(serde_json::json!(details).to_string());
        }
        tracker.upsert_active_run(run).await;
        Ok(decision)
    }

    /// Set the state the producer is told to reach. This is the operator's
    /// side of the run, so a program may not use it, not even on its own runs:
    /// it could undo the pause it was given.
    pub async fn control_external_work(
        &self,
        actor: &User,
        id: &str,
        command: Command,
    ) -> AppResult<JobRun> {
        self.require_app_permission(actor, AppPermission::ManageSystemSettings)
            .await?;
        let mut saved = self.external_record(id).await?;
        let tracker = &self.runtime.jobs.job_run_tracker;
        let mut run = tracker.active_run(id).await.ok_or_else(not_active)?;
        let status = match command {
            Command::Pause => JobRunStatus::Paused,
            Command::Resume => JobRunStatus::Running,
            Command::Stop => JobRunStatus::Cancelling,
        };
        if saved.status == status {
            return Ok(run);
        }
        if saved.status == JobRunStatus::Cancelling {
            return Err(AppError::validation_refused(
                refusal::STOPPING,
                "External work is stopping",
            ));
        }
        if !self
            .services
            .events
            .job_runs
            .update_job_run_control_status(id, status)
            .await?
        {
            return Err(not_active());
        }
        saved.status = status;
        run.status = status;
        // The next report decides again whether an automatic pause applies.
        run.progress_json = without_pause_reason(run.progress_json);
        tracker.upsert_active_run(run.clone()).await;
        Ok(run)
    }

    pub async fn finish_external_work(
        &self,
        actor: &User,
        id: &str,
        outcome: Outcome,
    ) -> AppResult<JobRun> {
        let mut saved = self.producer_record(actor, id).await?;
        let run = self
            .runtime
            .jobs
            .job_run_tracker
            .active_run(id)
            .await
            .ok_or_else(not_active)?;
        let status = match outcome {
            Outcome::Completed => JobRunStatus::Completed,
            Outcome::Warning => JobRunStatus::Warning,
            Outcome::Failed => JobRunStatus::Failed,
            Outcome::Cancelled => JobRunStatus::Cancelled,
        };
        let mut final_record = saved.clone();
        final_record.progress_json = without_pause_reason(run.progress_json);
        final_record.activity.progress = run.activity.progress;
        if status == JobRunStatus::Cancelled {
            final_record.activity.outcome_reason =
                Some(crate::error_reasons::jobs::RUN_CANCELLED.into());
        }
        // The task owns the per-run lock until the terminal write and slot
        // removal both complete. A failed write leaves the slot retryable.
        let app = self.clone();
        let actor = DomainEventActor::user(actor);
        tokio::spawn(async move {
            app.flush_drive_usage().await?;
            let ended = app
                .finish_job_run_record(final_record, actor, None, None, None, Some(status))
                .await?;
            saved.status = status;
            app.external_checkpoints()
                .await?
                .lock()
                .await
                .remove(&saved.id);
            Ok(JobRun::from_record(&ended, None))
        })
        .await
        .map_err(write_task_failed)?
    }
}
