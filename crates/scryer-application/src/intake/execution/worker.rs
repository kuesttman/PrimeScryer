//! One dispatcher. Every Drive mutation follows a committed ARMED checkpoint.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, TimeDelta, Utc};
use futures_util::{FutureExt, StreamExt, stream::FuturesUnordered};
use scryer_google_drive::{DriveMoveDispatch, DriveWriteOutcome, measure_proof_phase};
use serde::{Deserialize, Serialize};
use tokio::sync::OnceCell;
use tokio_util::sync::CancellationToken;
use unicode_normalization::UnicodeNormalization;

use super::{Effect, EffectState, Execution, Intent, RunState, check_access};
use crate::drive_connections::DriveConnections;
use crate::drive_connections::refusal as drive_refusal;
use crate::intake::archive_scope::CatalogPathMatch;
use crate::intake::execution_review::{
    Proof, Reads, ReviewContext, ReviewDrive, Snapshot, archive_collision, archive_preflight,
    folder_preflight, recheck_archive_survivor, retryable, single_parent,
};
use crate::intake::{InventorySource, refusal};
use crate::{AppError, AppResult, AppUseCase};
use scryer_domain::{AppPermission, LibraryPermission};

// One dispatcher owns one account page at a time. Both directions share
// the same lanes, including preflight, transport and independent proof.
const EFFECTS_PER_ACCOUNT: usize = 8;
pub(crate) const MAX_EFFECTS_PER_ACCOUNT: usize = 16;

const RETRY_WAIT: TimeDelta = TimeDelta::minutes(10);

/// Durable data frozen before execution. The original three fields are readable
/// from 5B approvals, but those approvals do not carry authority to dispatch.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Binding {
    /// Last accepted operator command. Sibling checkpoints do not invalidate
    /// preflight, but even a pause immediately followed by resume does.
    #[serde(default)]
    pub control_version: i64,
    #[serde(default)]
    pub schedule: Schedule,
    pub account_id: String,
    pub credential_revision: i64,
    pub source: InventorySource,
    #[serde(default)]
    pub context: Option<ReviewContext>,
    #[serde(default)]
    pub write_revision: Option<i64>,
    #[serde(default)]
    pub start: Option<(String, i64)>,
    #[serde(default)]
    pub restored: bool,
    /// Identity of the Google principal, independent of credential rotation.
    #[serde(default)]
    pub principal: Option<String>,
    /// Original discard path used to verify an inverse's archived source.
    #[serde(default)]
    pub undo_discard: Option<String>,
}

/// Only the open window can have waits or explicit retry authority.
/// These live in the existing journal binding, never in a synthetic receipt.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Schedule {
    pub waits: HashMap<i64, Wait>,
    pub retries: HashSet<i64>,
    pub quota_until: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Wait {
    pub due: DateTime<Utc>,
    pub attempts: i64,
}

#[derive(Debug, Clone)]
pub struct Work {
    pub id: String,
    pub owner: String,
    pub version: i64,
    pub state: RunState,
    pub reason: Option<String>,
    pub libraries: Vec<String>,
    pub binding: Binding,
    pub due: DateTime<Utc>,
    pub cursor: i64,
    pub attempts: i64,
    pub effects: Vec<Effect>,
}

/// A proof can still require a collision check. Old receipts beyond the
/// cursor must be inspected, even when they already contain an after image.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReceiptProgress {
    #[default]
    Inspect,
    Hold(i64),
    Advance,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Receipt {
    /// Monotonic within (run, sequence), including retries at the same instant.
    /// A receipt written by the original dispatcher is attempt zero.
    #[serde(default)]
    pub attempt: u64,
    #[serde(default)]
    pub progress: ReceiptProgress,
    pub armed_at: DateTime<Utc>,
    pub parent_id: String,
    pub parent_name: String,
    pub parent_parent_id: Option<String>,
    pub earlier_uncertain: bool,
    pub after: Option<Proof>,
    /// The Drive-generated ID journaled before a folder POST can be sent.
    #[serde(default)]
    pub folder_id: Option<String>,
}

#[derive(Debug, Clone)]
pub enum Change {
    Prepare,
    Defer {
        reason: &'static str,
        due: DateTime<Utc>,
    },
    Arm(Receipt),
    Record {
        state: EffectState,
        reason: Option<&'static str>,
        receipt: Option<Receipt>,
        next: Next,
    },
    Close(DateTime<Utc>),
}

#[derive(Debug, Clone, Copy)]
pub enum Next {
    Advance(DateTime<Utc>),
    /// A definitive rejection or a shutdown before transport handoff.
    Retry(DateTime<Utc>),
    Reconcile(DateTime<Utc>),
    Pause,
    Stop(DateTime<Utc>),
    Cancel(DateTime<Utc>),
}

pub fn reservation_keys(effect: &Effect, drive: &str) -> Vec<(String, String, String)> {
    intent_keys(&effect.intent, drive)
}

fn intent_keys(intent: &Intent, drive: &str) -> Vec<(String, String, String)> {
    let snapshot = &intent.snapshot;
    let mut keys = vec![("FILE".into(), drive.into(), snapshot.before.id.clone())];
    if let Some(survivor) = &snapshot.survivor
        && survivor.id != snapshot.before.id
    {
        keys.push(("FILE".into(), drive.into(), survivor.id.clone()));
    }
    let destination = match &intent.undo_destination {
        Some(origin) => origin
            .parent_id
            .as_ref()
            .map(|parent| (parent, &origin.name)),
        None => snapshot
            .folders
            .last()
            .and_then(|segment| segment.id.as_ref())
            .map(|parent| (parent, &snapshot.before.name)),
    };
    if let Some((parent, name)) = destination {
        keys.push((
            "NAME".into(),
            format!("{drive}/{parent}"),
            name.nfc().collect(),
        ));
    }
    if let Some(parent) = &snapshot.before.parent_id {
        let origin = (
            "NAME".into(),
            format!("{drive}/{parent}"),
            snapshot.before.name.nfc().collect(),
        );
        if !keys.contains(&origin) {
            keys.push(origin);
        }
    }
    keys
}

impl Work {
    fn draining(&self) -> bool {
        matches!(
            self.reason.as_deref(),
            Some(refusal::EXEC_PAUSE_REQUESTED | refusal::EXEC_CANCEL_REQUESTED)
        ) || (self.binding.restored && self.effects.iter().any(|effect| effect.state.unresolved()))
    }

    fn attempts_for(&self, sequence: i64) -> i64 {
        self.binding
            .schedule
            .waits
            .get(&sequence)
            .map_or(0, |w| w.attempts)
    }

    fn due_for(&self, sequence: i64, now: DateTime<Utc>) -> bool {
        self.binding
            .schedule
            .waits
            .get(&sequence)
            .is_none_or(|w| w.due <= now)
    }
}

// For each key link only consecutive users. Releasing a claim wakes its
// direct successors, even when a lower unrelated sequence is still in flight.
struct Admissions {
    ready: std::collections::BTreeSet<usize>,
    blockers: Vec<usize>,
    successors: Vec<Vec<usize>>,
}

impl Admissions {
    fn new(work: &Work, now: DateTime<Utc>, retries: &HashSet<usize>) -> Self {
        Self::build(
            &work.binding.source.drive_id,
            work.effects.iter().enumerate().map(|(i, effect)| {
                let eligible = work.due_for(effect.sequence, now)
                    && ((!effect.state.unresolved() && retries.is_empty()) || retries.contains(&i));
                (effect.state, &effect.intent, eligible)
            }),
        )
    }

    fn build<'a>(
        drive: &str,
        entries: impl ExactSizeIterator<Item = (EffectState, &'a Intent, bool)> + Clone,
    ) -> Self {
        let mut queue = Self {
            ready: Default::default(),
            blockers: vec![0; entries.len()],
            successors: vec![Vec::new(); entries.len()],
        };
        let mut tail = HashMap::new();
        // Outstanding claims take precedence over pending items after restart.
        for claimed in [true, false] {
            for (i, (state, intent, eligible)) in entries.clone().enumerate() {
                if (state.unresolved() || state == EffectState::Prepared) != claimed {
                    continue;
                }
                for key in intent_keys(intent, drive) {
                    if let Some(previous) = tail.insert(key, i) {
                        queue.successors[previous].push(i);
                        queue.blockers[i] += 1;
                    }
                }
                if state == EffectState::DriveConfirmed || !eligible {
                    queue.blockers[i] += 1;
                }
                if queue.blockers[i] == 0 {
                    queue.ready.insert(i);
                }
            }
        }
        queue
    }

    fn release(&mut self, index: usize) {
        for &next in &self.successors[index] {
            self.blockers[next] -= 1;
            if self.blockers[next] == 0 {
                self.ready.insert(next);
            }
        }
    }
}

impl Binding {
    /// Use the dispatcher's claim order when deciding whether to sleep.
    pub fn has_ready_effect(&self, window: &[(i64, EffectState, Intent)]) -> bool {
        let entries = window.iter().map(|(sequence, state, intent)| {
            let ready = !state.unresolved() && !self.schedule.waits.contains_key(sequence);
            (*state, intent, ready)
        });
        !Admissions::build(&self.source.drive_id, entries)
            .ready
            .is_empty()
    }
}

struct Page<'a> {
    app: &'a AppUseCase,
    drive: &'a DriveConnections,
    work: &'a Work,
    authority: OnceCell<PageAuthority>,
    shutdown: &'a CancellationToken,
}

impl Execution {
    pub async fn run(
        &self,
        app: &AppUseCase,
        drive: &DriveConnections,
        shutdown: CancellationToken,
    ) {
        loop {
            if shutdown.is_cancelled() {
                return;
            }
            // Do not drop armed sends when shutdown interrupts admissions.
            let result = self
                .run_page(app, drive, &shutdown, EFFECTS_PER_ACCOUNT)
                .await;
            let delay = match result {
                Ok(Some(seconds)) if seconds.is_zero() => {
                    tokio::task::yield_now().await;
                    continue;
                }
                Ok(delay) => delay,
                Err(error) => {
                    tracing::warn!(%error, "intake execution checkpoint unavailable");
                    Some(std::time::Duration::from_secs(5))
                }
            };
            tokio::select! {
                _ = shutdown.cancelled() => return,
                _ = self.wake.notified() => {},
                _ = async {
                    if let Some(delay) = delay {
                        tokio::time::sleep(delay).await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                } => {},
            }
        }
    }

    // A lost race needs a fresh page. A second refusal on the same snapshot
    // needs the dispatcher's failure delay, even if the run is still due.
    fn checkpoint_result(&self, work: &Work, accepted: bool) -> AppResult<bool> {
        let mut last = self
            .refused_checkpoint
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if accepted {
            *last = None;
        } else if last
            .as_ref()
            .is_some_and(|(id, version)| id == &work.id && *version == work.version)
        {
            return Err(refused(refusal::EXEC_STATE));
        } else {
            *last = Some((work.id.clone(), work.version));
        }
        Ok(accepted)
    }

    /// Processes one due page for deterministic dispatcher integration tests.
    #[cfg(feature = "test-support")]
    pub async fn dispatch_page_for_test(
        &self,
        app: &AppUseCase,
        drive: &DriveConnections,
    ) -> AppResult<Option<std::time::Duration>> {
        self.run_page(app, drive, &CancellationToken::new(), EFFECTS_PER_ACCOUNT)
            .await
    }

    #[cfg(feature = "test-support")]
    pub async fn dispatch_with_limit_for_test(
        &self,
        app: &AppUseCase,
        drive: &DriveConnections,
        shutdown: &CancellationToken,
        limit: usize,
    ) -> AppResult<Option<std::time::Duration>> {
        self.run_page(app, drive, shutdown, limit).await
    }

    async fn run_page(
        &self,
        app: &AppUseCase,
        drive: &DriveConnections,
        shutdown: &CancellationToken,
        limit: usize,
    ) -> AppResult<Option<std::time::Duration>> {
        let now = drive.intake_now();
        let Some(work) = self.store.next_dispatch(now).await? else {
            return Ok(None);
        };
        if work.due > now {
            return Ok(Some((work.due - now).to_std().unwrap_or_default()));
        }
        if work.state == RunState::Copying {
            self.store.copy_page(&work.owner, &work.id, now).await?;
            return Ok(Some(std::time::Duration::ZERO));
        }
        if work.effects.is_empty() {
            let accepted = self
                .store
                .checkpoint(&work, None, Change::Close(now))
                .await?;
            self.checkpoint_result(&work, accepted)?;
            return Ok(Some(std::time::Duration::ZERO));
        }

        let limit = limit.clamp(1, MAX_EFFECTS_PER_ACCOUNT);
        let retries = match self.recover(drive, &work, shutdown, limit).await? {
            Some(retries) => retries,
            None => return Ok(Some(std::time::Duration::ZERO)),
        };
        if let Some(at) = work.binding.schedule.quota_until.filter(|at| *at > now) {
            let wake = work
                .effects
                .iter()
                .filter(|e| e.state.unresolved() || e.state == EffectState::DriveConfirmed)
                .filter_map(|e| work.binding.schedule.waits.get(&e.sequence))
                .map(|wait| wait.due)
                .filter(|due| *due > now)
                .fold(at, std::cmp::min);
            return Ok(Some((wake - now).to_std().unwrap_or_default()));
        }
        if work.draining() {
            return Err(refused(refusal::EXEC_STATE));
        }
        let mut queue = Admissions::new(&work, now, &retries);
        if queue.ready.is_empty() {
            // A resumed page may contain only deferred effects.
            let wait = work
                .binding
                .schedule
                .waits
                .values()
                .map(|wait| wait.due)
                .filter(|due| *due > now)
                .min();
            if wait.is_none() {
                self.checkpoint_result(&work, false)?;
            }
            return Ok(Some(
                wait.and_then(|at| (at - now).to_std().ok())
                    .unwrap_or_default(),
            ));
        }
        tokio::select! {
            _ = shutdown.cancelled() => return Ok(None),
            remaining = drive.dispatch_cooldown(&work.binding.account_id) => {
                if let Some(delay) = remaining { return Ok(Some(delay)); }
            }
        }
        let mut snapshot = work.clone();
        let page = Page {
            app,
            drive,
            work: &work,
            authority: OnceCell::new(),
            shutdown,
        };
        let mut active = FuturesUnordered::new();
        let mut ready = Vec::new();
        let mut stop = false;
        let mut error = None;
        let mut refused = false;
        loop {
            if page.authority.get().is_some_and(|access| {
                access.writer.quota_remaining().is_some() || access.writer.is_retired()
            }) {
                stop = true;
            }
            while !stop && !shutdown.is_cancelled() && ready.is_empty() && active.len() < limit {
                let Some(index) = queue.ready.pop_first() else {
                    break;
                };
                active.push(self.run_effect(&page, index));
            }
            if ready.is_empty() {
                let Some(first) = active.next().await else {
                    break;
                };
                ready.push(first);
            }
            while let Some(Some(result)) = active.next().now_or_never() {
                ready.push(result);
            }
            let mut records = Vec::new();
            let mut release = Vec::new();
            for (index, effect, result) in ready.drain(..) {
                let change = match result {
                    Ok(Some(change)) => change,
                    Ok(None) => {
                        refused = true;
                        stop = true;
                        continue;
                    }
                    Err(failure) => {
                        stop = true;
                        error = Some(failure);
                        continue;
                    }
                };
                match &change {
                    Change::Record {
                        next: Next::Advance(_),
                        ..
                    } => release.push(index),
                    Change::Defer {
                        reason: drive_refusal::RATE_LIMITED,
                        ..
                    }
                    | Change::Record {
                        next: Next::Pause | Next::Retry(_),
                        ..
                    } => stop = true,
                    _ if limit == 1 => stop = true,
                    _ => {}
                }
                records.push((effect.sequence, change));
                snapshot.effects[index] = effect;
            }
            if records.is_empty() {
                continue;
            }
            // Keep polling siblings while committing. A pending Prepare or
            // Arm can itself own the database writer needed by record_page.
            let result = {
                let commit = measure_proof_phase(
                    "record_journal",
                    self.store.record_page(&snapshot, records),
                );
                tokio::pin!(commit);
                loop {
                    tokio::select! {
                        result = &mut commit => break result.and_then(|ok| self.checkpoint_result(&work, ok)),
                        Some(result) = active.next(), if !active.is_empty() => ready.push(result),
                    }
                }
            };
            match result {
                Ok(true) => {
                    for index in release {
                        queue.release(index);
                    }
                }
                Ok(false) => stop = true,
                Err(failure) => {
                    stop = true;
                    error = Some(failure);
                }
            }
        }
        if let Some(error) = error {
            return Err(error);
        }
        if refused && !shutdown.is_cancelled() {
            self.checkpoint_result(&work, false)?;
        }
        Ok(Some(std::time::Duration::ZERO))
    }

    /// Expose the first retry for legacy tests, without acquiring a writer.
    #[cfg(feature = "test-support")]
    pub async fn recover_for_test(&self, drive: &DriveConnections) -> AppResult<Option<i64>> {
        let now = drive.intake_now();
        let Some(work) = self.store.next_dispatch(now).await? else {
            return Ok(None);
        };
        Ok(self
            .recover(drive, &work, &CancellationToken::new(), EFFECTS_PER_ACCOUNT)
            .await?
            .and_then(|indices| {
                indices
                    .into_iter()
                    .map(|index| work.effects[index].sequence)
                    .min()
            }))
    }

    // Recovery is a read barrier, including after a crash immediately after
    // Resume. Inspect the entire outstanding window before any possible
    // resend. A later effect can be armed behind a pending gap.
    async fn recover(
        &self,
        drive: &DriveConnections,
        work: &Work,
        shutdown: &CancellationToken,
        limit: usize,
    ) -> AppResult<Option<HashSet<usize>>> {
        let now = drive.intake_now();
        let mut reads = Vec::new();
        let mut checked_name = false;
        for (index, effect) in work.effects.iter().enumerate() {
            if (effect.state.unresolved() || effect.state == EffectState::DriveConfirmed)
                && work.due_for(effect.sequence, now)
                && !effect.receipt.as_ref().is_some_and(|r| {
                    r.progress == ReceiptProgress::Hold(work.binding.control_version)
                })
            {
                checked_name |= effect.state == EffectState::DriveConfirmed;
                reads.push(async move {
                    let change = if effect.state == EffectState::DriveConfirmed {
                        confirm_name(drive, work, effect).await
                    } else {
                        reconcile(drive, work, effect).await
                    };
                    (index, change)
                });
            }
        }
        let observations = futures_util::stream::iter(reads)
            .buffer_unordered(limit)
            .collect::<Vec<_>>()
            .await;
        let mut retries = HashSet::new();
        let mut records = Vec::new();
        for (index, change) in observations {
            let effect = &work.effects[index];
            // Only Arm consumes an authorized retry. Recording this observation
            // as another pause during shutdown would require a second Resume.
            if work.binding.schedule.retries.contains(&effect.sequence)
                && effect.state == EffectState::SentUnproved
                && effect.reason.as_deref() == Some(refusal::EXEC_RETRY_READY)
                && matches!(
                    change,
                    Change::Record {
                        reason: Some(refusal::EXEC_RETRY_READY),
                        next: Next::Pause,
                        ..
                    }
                )
            {
                retries.insert(index);
            } else {
                records.push((effect.sequence, change));
            }
        }
        if !records.is_empty() {
            // A crash can leave pending independent work behind an uncertain
            // head. Preserve the read barrier and its claims, but fill free
            // lanes now instead of waiting for the next probe.
            let refill = !checked_name
                && limit > 1
                && retries.is_empty()
                && !work.draining()
                // Otherwise reload the committed deadlines before sleeping.
                && work.binding.schedule.quota_until.is_none_or(|at| at <= now)
                && !Admissions::new(work, now, &retries).ready.is_empty()
                && records.iter().all(|(_, change)| {
                    matches!(change,
                    Change::Record { next: Next::Reconcile(_), reason, .. }
                    if *reason != Some(drive_refusal::RATE_LIMITED))
                });
            let accepted =
                measure_proof_phase("record_journal", self.store.record_page(work, records))
                    .await?;
            if !self.checkpoint_result(work, accepted)? || !refill {
                return Ok(None);
            }
        }
        Ok((!shutdown.is_cancelled()).then_some(retries))
    }

    async fn run_effect(
        &self,
        page: &Page<'_>,
        index: usize,
    ) -> (usize, Effect, AppResult<Option<Change>>) {
        let mut effect = page.work.effects[index].clone();
        let result = self.process(page, &mut effect).await;
        (index, effect, result)
    }

    async fn process(&self, page: &Page<'_>, effect: &mut Effect) -> AppResult<Option<Change>> {
        let (app, drive, work) = (page.app, page.drive, page.work);
        let page_authority = &page.authority;
        let shutdown = page.shutdown;
        // A queued future may be polled for the first time while draining.
        if shutdown.is_cancelled()
            || page_authority.get().is_some_and(|access| {
                access.writer.is_retired() || access.writer.quota_remaining().is_some()
            })
        {
            return Ok(None);
        }
        let attempts = work.attempts_for(effect.sequence);
        let Some(context) = &work.binding.context else {
            return Ok(Some(paused(effect, refusal::EXEC_REVIEW_STALE)));
        };
        if work.binding.restored {
            return Ok(Some(paused(effect, refusal::EXEC_RESTORED)));
        }
        if matches!(effect.state, EffectState::Pending | EffectState::NotApplied) {
            let accepted = measure_proof_phase(
                "prepare_journal",
                self.store.checkpoint(work, Some(effect), Change::Prepare),
            )
            .await?;
            if !accepted {
                return Ok(None);
            }
            effect.state = EffectState::Prepared;
        }
        let allow_retry = effect.state == EffectState::SentUnproved;
        let snapshot = &effect.intent.snapshot;
        let now = drive.intake_now();
        let result = async {
            if snapshot.folders.iter().any(|segment| segment.id.is_none()) {
                return Err(refused(refusal::EXEC_DESTINATION_MISSING));
            }
            let write_revision = work
                .binding
                .write_revision
                .ok_or_else(|| refused(refusal::EXEC_WRITE_GRANT_CHANGED))?;
            let access = page_authority
                .get_or_try_init(|| async {
                    let generation = self.dispatch_guard().await;
                    let protected = authority(app, drive, work, context).await?;
                    let inputs: Vec<_> = work
                        .effects
                        .iter()
                        .filter(|effect| {
                            !effect.intent.create_folder && effect.intent.undo_destination.is_none()
                        })
                        .map(|effect| (effect.sequence, &effect.intent.snapshot.before))
                        .collect();
                    let catalog = drive
                        .intake_execution_review()?
                        .store
                        .catalog_path_matches(&context.inventory.source.drive_id, &inputs)
                        .await?;
                    let access = PageAuthority {
                        generation: *generation,
                        protected,
                        catalog,
                        writer: drive
                            .write_client_with_revision(
                                &work.binding.account_id,
                                work.binding.credential_revision,
                                write_revision,
                            )
                            .await?,
                    };
                    drop(generation);
                    if access.writer.quota_remaining().is_some() {
                        return Err(refused(drive_refusal::RATE_LIMITED));
                    }
                    let reader = drive.dispatch_reader(&context.inventory).await?;
                    let scope = context
                        .archive_scope
                        .as_ref()
                        .ok_or_else(|| refused(refusal::EXEC_REVIEW_STALE))?;
                    measure_proof_phase(
                        "protected_folders",
                        crate::intake::archive_scope::verify_live_folders(
                            &reader,
                            &context.inventory.source.drive_id,
                            scope,
                        ),
                    )
                    .await?;
                    Ok::<_, AppError>(access)
                })
                .await?;
            if access.writer.quota_remaining().is_some() {
                return Err(refused(drive_refusal::RATE_LIMITED));
            }
            let mut reader = drive.dispatch_reader(&context.inventory).await?;
            let (prepared, destination, folder_id) = if effect.intent.create_folder {
                let destination = measure_proof_phase(
                    "folder_preflight",
                    folder_preflight(
                        &reader,
                        context,
                        snapshot,
                        &access.protected,
                        &effect.created_parents,
                    ),
                )
                .await
                .map_err(refused)?;
                let id = match effect
                    .receipt
                    .as_ref()
                    .and_then(|receipt| receipt.folder_id.clone())
                {
                    Some(id) => id,
                    None => measure_proof_phase(
                        "generate_folder_id",
                        access.writer.generate_folder_id(),
                    )
                    .await
                    .map_err(|error| refused(error.code()))?,
                };
                let prepared = measure_proof_phase(
                    "writer_prepare",
                    access.writer.prepare_create_folder(&id, &destination),
                )
                .await
                .map_err(before_dispatch)?;
                (prepared, destination, Some(id))
            } else if let Some(origin) = &effect.intent.undo_destination {
                let mut reads = Reads::new(&reader, &context.inventory.source.drive_id);
                let (source, destination) = measure_proof_phase(
                    "undo_preflight",
                    super::undo::preflight(
                        &mut reads,
                        context,
                        &snapshot.before,
                        origin,
                        work.binding.undo_discard_path()?,
                        &access.protected,
                        false,
                    ),
                )
                .await
                .map_err(refused)?;
                let prepared = measure_proof_phase(
                    "writer_prepare",
                    access.writer.prepare_move(&source, &destination),
                )
                .await
                .map_err(before_undo_dispatch)?;
                (prepared, destination, None)
            } else {
                let (source, destination) = measure_proof_phase(
                    "archive_preflight",
                    archive_preflight(
                        &reader,
                        context,
                        snapshot,
                        &access.protected,
                        &effect.created_parents,
                        access
                            .catalog
                            .get(&effect.sequence)
                            .map(Vec::as_slice)
                            .unwrap_or_default(),
                    ),
                )
                .await
                .map_err(refused)?;
                let prepared = measure_proof_phase(
                    "writer_prepare",
                    access.writer.prepare_move(&source, &destination),
                )
                .await
                .map_err(before_dispatch)?;
                (prepared, destination, None)
            };
            let recheck = !effect.intent.create_folder && effect.intent.undo_destination.is_none();
            let survivor = if recheck {
                // Let the client report quota before its next backoff would run
                // past the receipt. Also bound token renewal and queueing.
                let deadline = prepared.recheck_deadline();
                reader.limit_deadline(deadline);
                measure_proof_phase(
                    "survivor_recheck",
                    tokio::time::timeout_at(
                        deadline,
                        recheck_archive_survivor(&reader, context, snapshot),
                    ),
                )
                .await
                .unwrap_or(Err(drive_refusal::UNAVAILABLE))
            } else {
                Ok(())
            };

            // A permission change retires this page before the next dispatch.
            // Root and account changes retire receipt holders at the transport.
            let generation = self.dispatch_guard().await;
            if *generation != access.generation {
                if !drive
                    .intake_execution_review()?
                    .binding_current(context)
                    .await?
                {
                    return Err(refused(refusal::EXEC_REVIEW_STALE));
                }
                return Err(refused(refusal::EXEC_PERMISSION_CHANGED));
            }
            if shutdown.is_cancelled() {
                return Ok(None);
            }
            survivor.map_err(refused)?;
            if access.writer.quota_remaining().is_some() {
                return Err(refused(drive_refusal::RATE_LIMITED));
            }
            // A late success or a delayed permission guard can also use up the margin.
            if recheck && tokio::time::Instant::now() >= prepared.recheck_deadline() {
                return Err(refused(drive_refusal::UNAVAILABLE));
            }
            let armed_at = drive.intake_now();
            if armed_at - now > TimeDelta::seconds(60) {
                return Err(refused(refusal::EXEC_DRIVE_READ));
            }
            let receipt = Receipt {
                attempt: effect
                    .receipt
                    .as_ref()
                    .map_or(0, |prior| prior.attempt)
                    .checked_add(1)
                    .ok_or_else(|| refused(refusal::EXEC_STATE))?,
                progress: ReceiptProgress::Inspect,
                armed_at,
                parent_id: destination.parent.id,
                parent_name: destination.parent.name,
                parent_parent_id: destination.parent.parent_id,
                earlier_uncertain: allow_retry,
                after: None,
                folder_id,
            };
            if !measure_proof_phase(
                "arm_journal",
                self.store
                    .checkpoint(work, Some(effect), Change::Arm(receipt.clone())),
            )
            .await?
            {
                return Ok(None);
            }
            let disposition = if shutdown.is_cancelled() {
                DriveMoveDispatch::NotSent
            } else {
                measure_proof_phase("dispatch", prepared.dispatch_guarded(generation)).await
            };
            Ok(Some((receipt, disposition)))
        }
        .await;

        // Keep a refused Arm outside pre-dispatch failure handling: it must
        // reload the journal, never record a failure against stale work.
        let (receipt, disposition) = match result {
            Ok(Some(result)) => result,
            Ok(None) => return Ok(None),
            Err(error) => {
                let reason = if error.reason() == Some(drive_refusal::ACCOUNT_NOT_FOUND) {
                    refusal::EXEC_WRITE_GRANT_CHANGED
                } else if let Some(reason) = error.validation_reason() {
                    reason
                } else {
                    return Err(error);
                };
                let now = drive.intake_now();
                let mut change = pre_dispatch_failure(effect, reason, attempts, now);
                if let Change::Defer {
                    due,
                    reason: drive_refusal::RATE_LIMITED,
                } = &mut change
                    && let Some(delay) = page_authority
                        .get()
                        .and_then(|access| access.writer.quota_remaining())
                {
                    *due = (*due).max(quota_due(now, delay));
                }
                return Ok(Some(change));
            }
        };
        self.checkpoint_result(work, true)?;
        effect.state = EffectState::Armed;
        effect.receipt = Some(receipt.clone());
        let change = match disposition {
            DriveMoveDispatch::Expired if !receipt.earlier_uncertain => {
                paused_as_not_applied(refusal::EXEC_RECEIPT_EXPIRED, receipt)
            }
            DriveMoveDispatch::NotSent if shutdown.is_cancelled() && !receipt.earlier_uncertain => {
                Change::Record {
                    state: EffectState::NotApplied,
                    reason: None,
                    receipt: Some(receipt),
                    next: Next::Retry(drive.intake_now()),
                }
            }
            DriveMoveDispatch::NotSent if !receipt.earlier_uncertain => {
                paused_as_not_applied(refusal::EXEC_WRITE_GRANT_CHANGED, receipt)
            }
            DriveMoveDispatch::Rejected(DriveWriteOutcome::Refused {
                code: drive_refusal::RATE_LIMITED,
                retry_after: Some(delay),
            }) => {
                let due = quota_due(drive.intake_now(), delay);
                let (state, next) = if receipt.earlier_uncertain {
                    (EffectState::SentUnproved, Next::Reconcile(due))
                } else {
                    (EffectState::NotApplied, Next::Retry(due))
                };
                Change::Record {
                    state,
                    reason: Some(drive_refusal::RATE_LIMITED),
                    receipt: Some(receipt),
                    next,
                }
            }
            DriveMoveDispatch::Rejected(DriveWriteOutcome::Refused { code, .. })
                if !receipt.earlier_uncertain =>
            {
                paused_as_not_applied(code, receipt)
            }
            DriveMoveDispatch::Accepted => reconcile(drive, work, effect).await,
            _ if shutdown.is_cancelled()
                || page_authority.get().is_some_and(|a| a.writer.is_retired()) =>
            {
                reconcile(drive, work, effect).await
            }
            _ => Change::Record {
                state: EffectState::SentUnproved,
                reason: Some(refusal::EXEC_EFFECT_UNCERTAIN),
                receipt: Some(receipt),
                next: Next::Reconcile(drive.intake_now() + TimeDelta::seconds(5)),
            },
        };
        Ok(Some(change))
    }
}

fn quota_due(now: DateTime<Utc>, delay: std::time::Duration) -> DateTime<Utc> {
    TimeDelta::from_std(delay)
        .ok()
        .and_then(|delta| now.checked_add_signed(delta))
        .unwrap_or(DateTime::<Utc>::MAX_UTC)
}

fn read_retry_due(attempts: i64, now: DateTime<Utc>) -> DateTime<Utc> {
    let delay = (5_i64 << attempts.clamp(0, 6)).min(300);
    now + TimeDelta::seconds(delay)
}

fn after_proof(work: &Work, collision: Option<&str>, now: DateTime<Utc>, attempts: i64) -> Next {
    match (work.reason.as_deref(), collision) {
        (Some(refusal::EXEC_CANCEL_REQUESTED), _) => Next::Stop(now),
        (Some(refusal::EXEC_PAUSE_REQUESTED), _) => Next::Pause,
        _ if work.binding.restored => Next::Pause,
        (_, Some(code)) if retryable(code) => Next::Reconcile(read_retry_due(attempts, now)),
        (_, Some(_)) => Next::Pause,
        (_, None) => Next::Advance(now),
    }
}

fn pre_dispatch_failure(
    effect: &Effect,
    reason: &'static str,
    attempts: i64,
    now: DateTime<Utc>,
) -> Change {
    if effect.state != EffectState::Prepared {
        return paused(effect, reason);
    }
    if retryable(reason) {
        return Change::Defer {
            reason,
            due: read_retry_due(attempts, now),
        };
    }
    if !effect.intent.create_folder
        && matches!(
            reason,
            refusal::EXEC_SOURCE_CHANGED
                | refusal::EXEC_SOURCE_CATALOG_MATCH
                | refusal::EXEC_SURVIVOR_UNPROVED
                | refusal::UNDO_EFFECT_CHANGED
                | refusal::UNDO_ORIGIN_MISSING
                | refusal::UNDO_ORIGIN_OCCUPIED
                | refusal::PLAN_DESTINATION_CONFLICT
                | scryer_google_drive::write_codes::DRIVE_WRITE_NAME_OCCUPIED
        )
    {
        return Change::Record {
            state: EffectState::Skipped,
            reason: Some(reason),
            receipt: effect.receipt.clone(),
            next: Next::Advance(now),
        };
    }
    paused(effect, reason)
}

fn paused(effect: &Effect, reason: &'static str) -> Change {
    Change::Record {
        state: if effect.state.unresolved() || effect.state == EffectState::DriveConfirmed {
            effect.state
        } else {
            EffectState::NotApplied
        },
        reason: Some(reason),
        receipt: effect.receipt.clone(),
        next: Next::Pause,
    }
}

fn paused_as_not_applied(reason: &'static str, receipt: Receipt) -> Change {
    Change::Record {
        state: EffectState::NotApplied,
        reason: Some(reason),
        receipt: Some(receipt),
        next: Next::Pause,
    }
}

fn refused(code: &'static str) -> AppError {
    refusal::execution_boundary(code)
}

fn before_dispatch(outcome: DriveWriteOutcome) -> AppError {
    let code = match outcome {
        DriveWriteOutcome::Refused { code, .. } => code,
        _ => refusal::EXEC_SOURCE_CHANGED,
    };
    refused(code)
}

fn before_undo_dispatch(outcome: DriveWriteOutcome) -> AppError {
    match outcome {
        DriveWriteOutcome::Refused {
            code: scryer_google_drive::write_codes::DRIVE_WRITE_NAME_OCCUPIED,
            ..
        } => refused(refusal::UNDO_ORIGIN_OCCUPIED),
        DriveWriteOutcome::Diverged { .. } => refused(refusal::UNDO_EFFECT_CHANGED),
        other => before_dispatch(other),
    }
}

struct PageAuthority {
    catalog: HashMap<i64, Vec<CatalogPathMatch>>,
    generation: u64,
    protected: Vec<String>,
    writer: std::sync::Arc<scryer_google_drive::DriveWriter>,
}

async fn authority(
    app: &AppUseCase,
    drive: &DriveConnections,
    work: &Work,
    context: &ReviewContext,
) -> AppResult<Vec<String>> {
    let denied = || refused(refusal::EXEC_PERMISSION_CHANGED);
    let inverse = work.binding.undo_discard.is_some();
    if (!inverse && context.routes.is_empty()) || work.libraries.is_empty() {
        return Err(denied());
    }
    let actor = app
        .services
        .identity
        .users
        .get_by_id(&work.owner)
        .await?
        .filter(|actor| actor.login_status().is_enabled())
        .ok_or_else(denied)?;
    let actor = app.attach_user_authorization(actor).await?;
    if !app
        .has_app_permission(&actor, AppPermission::ManageSystemSettings)
        .await?
    {
        return Err(denied());
    }
    let access = app.library_permission_context(&actor, None).await?;
    check_access(
        &access.library_ids(LibraryPermission::ManageLibrary),
        &work.libraries,
    )
    .map_err(|_| denied())?;
    let scope = context
        .archive_scope
        .as_ref()
        .ok_or_else(|| refused(refusal::EXEC_REVIEW_STALE))?;
    if !drive
        .intake_execution_review()?
        .binding_current(context)
        .await?
    {
        return Err(refused(refusal::EXEC_REVIEW_STALE));
    }
    if !scope.complete {
        return Err(refused(refusal::EXEC_ROOT_BINDING_REQUIRED));
    }
    let disabled = app.disabled_facets().await?;
    if inverse {
        let required: HashSet<_> = work.libraries.iter().collect();
        if access
            .libraries
            .iter()
            .any(|library| required.contains(&library.id) && disabled.contains(&library.facet))
        {
            return Err(denied());
        }
    }
    for route in &context.routes {
        if disabled.contains(&route.selection.kind.facet())
            || !access.libraries.iter().any(|library| {
                library.id == route.selection.library_id
                    && library.facet == route.selection.kind.facet()
                    && library.roots.iter().any(|root| {
                        root.id == route.selection.root_id && root.path == route.root_path
                    })
            })
        {
            return Err(denied());
        }
    }
    app.ensure_intake_recycle_disjoint().await?;
    Ok(scope.protected_folders.keys().cloned().collect())
}

async fn confirm_name(drive: &DriveConnections, work: &Work, effect: &Effect) -> Change {
    let Some(context) = &work.binding.context else {
        return paused(effect, refusal::EXEC_REVIEW_STALE);
    };
    if work.binding.restored {
        return paused(effect, refusal::EXEC_RESTORED);
    }
    let attempts = work.attempts_for(effect.sequence);
    let Some(receipt) = &effect.receipt else {
        return paused(effect, refusal::EXEC_EFFECT_UNCERTAIN);
    };
    let collision = measure_proof_phase("confirm_name", async {
        match (
            drive.dispatch_reader(&context.inventory).await,
            receipt.after.as_ref(),
        ) {
            (Ok(reader), Some(after)) => archive_collision(
                &reader,
                context,
                after,
                &receipt.parent_name,
                receipt.parent_parent_id.as_deref(),
            )
            .await
            .err(),
            (Err(error), _) => Some(error.reason().unwrap_or(refusal::EXEC_DRIVE_READ)),
            _ => Some(refusal::EXEC_DRIVE_READ),
        }
    })
    .await;
    Change::Record {
        state: EffectState::DriveConfirmed,
        reason: collision,
        receipt: Some(receipt.clone()),
        next: after_proof(work, collision, drive.intake_now(), attempts),
    }
}

async fn reconcile(drive: &DriveConnections, work: &Work, effect: &Effect) -> Change {
    let Some(receipt) = &effect.receipt else {
        return paused(effect, refusal::EXEC_EFFECT_UNCERTAIN);
    };
    let Some(context) = &work.binding.context else {
        return paused(effect, refusal::EXEC_REVIEW_STALE);
    };
    let outcome = measure_proof_phase("confirmation", async {
        match drive.dispatch_reader(&context.inventory).await {
            Ok(reader) if effect.intent.create_folder => {
                inspect_folder(&reader, context, &effect.intent.snapshot, receipt).await
            }
            Ok(reader) => {
                inspect(
                    &reader,
                    context,
                    &effect.intent.snapshot,
                    receipt,
                    effect
                        .intent
                        .undo_destination
                        .as_ref()
                        .map(|origin| origin.name.as_str()),
                )
                .await
            }
            Err(error) => Err(error
                .validation_reason()
                .unwrap_or(refusal::EXEC_DRIVE_READ)),
        }
    })
    .await;
    reconciled(
        work,
        work.attempts_for(effect.sequence),
        effect.state,
        receipt,
        outcome,
        drive.intake_now(),
    )
}

fn reconciled(
    work: &Work,
    attempts: i64,
    previous: EffectState,
    receipt: &Receipt,
    outcome: Result<Inspection, &'static str>,
    now: DateTime<Utc>,
) -> Change {
    let cancelling = work.reason.as_deref() == Some(refusal::EXEC_CANCEL_REQUESTED);
    let (state, reason, receipt, next) = match outcome {
        Ok(Inspection::After(after, collision)) => {
            let mut receipt = receipt.clone();
            receipt.after = Some(after);
            let next = after_proof(work, collision, now, attempts);
            (EffectState::DriveConfirmed, collision, receipt, next)
        }
        Ok(Inspection::Diverged) => (
            EffectState::Diverged,
            Some(refusal::EXEC_EFFECT_DIVERGED),
            receipt.clone(),
            Next::Pause,
        ),
        Ok(Inspection::Before) | Err(_) if previous == EffectState::Diverged => (
            EffectState::Diverged,
            Some(refusal::EXEC_EFFECT_DIVERGED),
            receipt.clone(),
            Next::Pause,
        ),
        Ok(Inspection::Before) if cancelling && now >= receipt.armed_at + RETRY_WAIT => (
            EffectState::NotApplied,
            None,
            receipt.clone(),
            Next::Cancel(now),
        ),
        Ok(Inspection::Before) if now >= receipt.armed_at + RETRY_WAIT => {
            let reason = if work.binding.restored {
                refusal::EXEC_EFFECT_UNCERTAIN
            } else {
                refusal::EXEC_RETRY_READY
            };
            (
                EffectState::SentUnproved,
                Some(reason),
                receipt.clone(),
                Next::Pause,
            )
        }
        result => {
            let reason = result.err().unwrap_or(refusal::EXEC_EFFECT_UNCERTAIN);
            let next = if attempts >= 10 && now >= receipt.armed_at + RETRY_WAIT {
                Next::Pause
            } else {
                let delay = TimeDelta::seconds((5_i64 << attempts.clamp(0, 6)).min(120));
                Next::Reconcile(now + delay)
            };
            (
                EffectState::SentUnproved,
                Some(reason),
                receipt.clone(),
                next,
            )
        }
    };
    Change::Record {
        state,
        reason,
        receipt: Some(receipt),
        next,
    }
}

enum Inspection {
    Before,
    After(Proof, Option<&'static str>),
    Diverged,
}

async fn inspect_folder(
    reader: &dyn ReviewDrive,
    context: &ReviewContext,
    snapshot: &Snapshot,
    receipt: &Receipt,
) -> Result<Inspection, &'static str> {
    let id = receipt
        .folder_id
        .as_deref()
        .ok_or(refusal::EXEC_EFFECT_UNCERTAIN)?;
    let live = match reader.item(id).await {
        Err(drive_refusal::ITEM_NOT_FOUND) => return Ok(Inspection::Before),
        result => result?,
    };
    if live.id != id
        || live.drive_id.as_ref() != Some(&context.inventory.source.drive_id)
        || live.trashed
        || live.kind() != scryer_google_drive::DriveItemKind::Folder
        || live.name != snapshot.before.name
        || single_parent(&live) != Some(receipt.parent_id.as_str())
        || live.size.is_some()
        || live.md5.is_some()
        || !live.version.is_some_and(|version| version > 0)
    {
        return Ok(Inspection::Diverged);
    }
    let after = Proof::from_item(&live, snapshot.before.path.clone());
    let collision = archive_collision(
        reader,
        context,
        &after,
        &receipt.parent_name,
        receipt.parent_parent_id.as_deref(),
    )
    .await
    .err();
    Ok(Inspection::After(after, collision))
}

async fn inspect(
    reader: &dyn ReviewDrive,
    context: &ReviewContext,
    snapshot: &Snapshot,
    receipt: &Receipt,
    destination_name: Option<&str>,
) -> Result<Inspection, &'static str> {
    let live = reader.item(&snapshot.before.id).await?;
    let drive_id = &context.inventory.source.drive_id;
    if live.drive_id.as_ref() != Some(drive_id) || live.trashed || live.parents.len() != 1 {
        return Ok(Inspection::Diverged);
    }
    // An inverse starts from an archived proof that Drive may have aged since.
    let unmoved = if destination_name.is_some() {
        snapshot.before.matches_since(&live)
    } else {
        snapshot.before.matches(&live)
    };
    if unmoved {
        return Ok(Inspection::Before);
    }
    let mut after = snapshot.before.clone();
    if let Some(name) = destination_name {
        after.name = name.to_owned();
    }
    after.parent_id = Some(receipt.parent_id.clone());
    after.path = snapshot
        .destination_path
        .clone()
        .ok_or(refusal::EXEC_DESTINATION_MISSING)?;
    after.version = snapshot
        .before
        .version
        .as_deref()
        .and_then(|v| v.parse::<u64>().ok())
        .and_then(|v| v.checked_add(1))
        .map(|v| v.to_string());
    if !after.matches_since(&live) {
        return Ok(Inspection::Diverged);
    }
    // Keep the version that was proved: a later undo starts from it.
    after.version = live.version.map(|version| version.to_string());
    let collision = archive_collision(
        reader,
        context,
        &after,
        &receipt.parent_name,
        receipt.parent_parent_id.as_deref(),
    )
    .await
    .err();
    Ok(Inspection::After(after, collision))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::drive_connections::{ports::DriveResult, refusal as drive_refusal};
    use crate::intake::InventorySnapshot;
    use scryer_google_drive::{DriveItem, FolderPage};

    struct FakeDrive {
        target: DriveItem,
        neighbor: DriveItem,
        reads: std::sync::Mutex<Vec<String>>,
    }

    #[async_trait::async_trait]
    impl ReviewDrive for FakeDrive {
        async fn item(&self, id: &str) -> DriveResult<DriveItem> {
            self.reads.lock().unwrap().push(format!("GET {id}"));
            if id == self.target.id {
                return Ok(self.target.clone());
            }
            if id == "archive" {
                return Ok(serde_json::from_value(serde_json::json!({
                    "id":"archive", "name":"Archive", "driveId":"d", "parents":["d"],
                    "mimeType":"application/vnd.google-apps.folder"
                }))
                .unwrap());
            }
            Err(drive_refusal::ITEM_NOT_FOUND)
        }

        async fn children(
            &self,
            parent: &DriveItem,
            _after: Option<&str>,
        ) -> DriveResult<FolderPage> {
            self.reads
                .lock()
                .unwrap()
                .push(format!("LIST {}", parent.id));
            Ok(serde_json::from_value(serde_json::json!({
                "files":[{
                    "id":self.neighbor.id, "name":self.neighbor.name, "parents":self.neighbor.parents,
                    "driveId":self.neighbor.drive_id, "mimeType":self.neighbor.mime_type
                }]
            })).unwrap())
        }
    }

    fn file(id: &str, parent: &str, version: u64) -> DriveItem {
        serde_json::from_value(serde_json::json!({
            "id":id, "name":"Copy.mkv", "parents":[parent], "driveId":"d",
            "mimeType":"video/x-matroska", "size":"10", "version":version.to_string(),
            "md5Checksum":"0123456789abcdef0123456789abcdef"
        }))
        .unwrap()
    }

    #[test]
    fn preparation_distinguishes_retryable_reads_safe_skips_and_possible_sends() {
        let now = DateTime::from_timestamp(0, 0).unwrap();
        let mut effect = Effect {
            sequence: 1,
            group_id: "group".into(),
            state: EffectState::Prepared,
            reason: None,
            receipt: None,
            created_parents: vec![],
            original_sequence: None,
            undone_by_run_id: None,
            intent: serde_json::from_value(serde_json::json!({
                "group_version": 1, "snapshot": {
                    "format": 1, "before": {"id": "file", "name": "Copy.mkv", "path": "Copy.mkv"},
                    "folders": [],
                }
            }))
            .unwrap(),
        };
        for reason in [drive_refusal::RATE_LIMITED, drive_refusal::UNAVAILABLE] {
            for (attempts, seconds) in [(0, 5), (1, 10), (50, 300)] {
                assert!(matches!(
                    pre_dispatch_failure(&effect, reason, attempts, now),
                    Change::Defer { reason: code, due } if code == reason
                        && due == now + TimeDelta::seconds(seconds)
                ));
            }
        }
        for reason in [
            refusal::EXEC_SOURCE_CHANGED,
            refusal::UNDO_ORIGIN_OCCUPIED,
            scryer_google_drive::write_codes::DRIVE_WRITE_NAME_OCCUPIED,
        ] {
            assert!(matches!(
                pre_dispatch_failure(&effect, reason, 0, now),
                Change::Record {
                    state: EffectState::Skipped,
                    next: Next::Advance(_),
                    ..
                }
            ));
        }
        effect.state = EffectState::SentUnproved;
        for reason in [refusal::EXEC_SOURCE_CHANGED, drive_refusal::RATE_LIMITED] {
            assert!(matches!(
                pre_dispatch_failure(&effect, reason, 0, now),
                Change::Record {
                    state: EffectState::SentUnproved,
                    next: Next::Pause,
                    ..
                }
            ));
        }
    }

    #[tokio::test]
    async fn inspecting_an_armed_move_uses_id_and_preserves_proof_with_a_homonym() {
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            let before = Proof {
                id: "source".into(), name: "Copy.mkv".into(), path: "Copy.mkv".into(),
                parent_id: Some("entry".into()), mime_type: Some("video/x-matroska".into()),
                version: Some("7".into()), size: Some(10),
                md5: Some("0123456789abcdef0123456789abcdef".into()),
            };
            let snapshot = Snapshot {
                format: 1, before, destination_path: Some("Archive/Copy.mkv".into()),
                proposed: None, destination_anchor_id: Some("d".into()), folders: vec![],
                survivor: None, proposed_survivor: None,
            };
            let context = ReviewContext {
                format: 1, routes: vec![], archive_scope: None,
                inventory: InventorySnapshot {
                    account_id: "account".into(), credential_revision: 1, rules: vec![],
                    source: InventorySource { drive_id: "d".into(), root_id: "d".into(),
                        folder_id: "entry".into(), folder_name: None, folder_path: None },
                },
            };
            let receipt = Receipt {
                attempt: 1, progress: ReceiptProgress::Inspect,
                armed_at: DateTime::from_timestamp(0, 0).unwrap(), parent_id: "archive".into(),
                parent_name: "Archive".into(), parent_parent_id: Some("d".into()),
                earlier_uncertain: false, after: None, folder_id: None,
            };
            let mut drive = FakeDrive {
                target: file("source", "entry", 7),
                neighbor: file("neighbor", "archive", 23),
                reads: Default::default(),
            };
            let neighbor = drive.neighbor.clone();
            let mut work = Work {
                id: "run".into(), owner: "actor".into(), version: 1,
                state: RunState::Reconciling, reason: None, libraries: vec![],
                binding: Binding {
                    schedule: Default::default(),
                control_version: 0, account_id: "account".into(), credential_revision: 1,
                    source: context.inventory.source.clone(), context: Some(context.clone()),
                    write_revision: Some(1), start: None, restored: false,
                    principal: None, undo_discard: None,
                },
                due: receipt.armed_at, cursor: 0, attempts: 1, effects: vec![],
            };
            let before = inspect(&drive, &context, &snapshot, &receipt, None).await;
            assert!(matches!(reconciled(&work, work.attempts, EffectState::Armed, &receipt, before,
                    receipt.armed_at + TimeDelta::seconds(599)),
                Change::Record { state: EffectState::SentUnproved, next: Next::Reconcile(_), .. }));
            assert!(matches!(reconciled(&work, work.attempts, EffectState::SentUnproved, &receipt, Ok(Inspection::Before),
                    receipt.armed_at + TimeDelta::minutes(10)),
                Change::Record { state: EffectState::SentUnproved, reason: Some(refusal::EXEC_RETRY_READY), next: Next::Pause, .. }));
            work.reason = Some(refusal::EXEC_CANCEL_REQUESTED.into());
            for (elapsed, expected) in [(599, false), (600, true)] {
                let change = reconciled(&work, work.attempts, EffectState::SentUnproved, &receipt,
                    inspect(&drive, &context, &snapshot, &receipt, None).await,
                    receipt.armed_at + TimeDelta::seconds(elapsed));
                assert_eq!(matches!(change, Change::Record {
                    state: EffectState::NotApplied, next: Next::Cancel(_), ..
                }), expected);
            }
            work.reason = None;
            drive.target = file("source", "archive", 8);
            let after = Proof::from_item(&drive.target, "Archive/Copy.mkv".into());
            assert!(matches!(reconciled(
                &work, work.attempts, EffectState::Armed, &receipt,
                Ok(Inspection::After(after, Some(drive_refusal::RATE_LIMITED))),
                receipt.armed_at,
            ), Change::Record { state: EffectState::DriveConfirmed,
                next: Next::Reconcile(due), receipt: Some(Receipt { after: Some(_), .. }), ..
            } if due == receipt.armed_at + TimeDelta::seconds(10)));
            assert!(matches!(
                reconciled(&work, work.attempts, EffectState::SentUnproved, &receipt,
                    inspect(&drive, &context, &snapshot, &receipt, None).await,
                    receipt.armed_at + TimeDelta::minutes(10)),
                Change::Record { state: EffectState::DriveConfirmed, next: Next::Pause,
                    receipt: Some(Receipt { after: Some(proof), .. }),
                    reason: Some(scryer_google_drive::write_codes::DRIVE_WRITE_APPLIED_NAME_DUPLICATE) }
                    if proof.version.as_deref() == Some("8") && proof.parent_id.as_deref() == Some("archive")
            ));
            assert_eq!(*drive.reads.lock().unwrap(), [
                "GET source", "GET source", "GET source", "GET source", "GET archive",
                "LIST archive",
            ]);
            // Drive advances a moved file again on its own, seconds later.
            drive.target = file("source", "archive", 10);
            assert!(matches!(
                inspect(&drive, &context, &snapshot, &receipt, None).await,
                Ok(Inspection::After(proof, Some(_))) if proof.version.as_deref() == Some("10")
            ));
            let mut edited = file("source", "archive", 10);
            edited.md5 = Some("ffffffffffffffffffffffffffffffff".into());
            for target in [
                edited,
                file("source", "archive", 7),
                file("source", "elsewhere", 10),
                file("source", "entry", 9),
            ] {
                drive.target = target;
                assert!(matches!(
                    inspect(&drive, &context, &snapshot, &receipt, None).await,
                    Ok(Inspection::Diverged)
                ));
            }
            // An inverse starts from a proof that Drive may already have aged.
            drive.target = file("source", "entry", 9);
            assert!(matches!(
                inspect(&drive, &context, &snapshot, &receipt, Some("Copy.mkv")).await,
                Ok(Inspection::Before)
            ));
            assert_eq!(drive.neighbor, neighbor);
        }).await.expect("move inspection fixture finishes");
    }

    #[tokio::test]
    async fn folder_proof_checks_the_journaled_id_and_pauses_on_a_late_homonym() {
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            let mut target = file("generated", "archive", 1);
            let mut drive = FakeDrive {
                target: target.clone(), neighbor: file("neighbor", "archive", 23),
                reads: Default::default(),
            };
            let neighbor = drive.neighbor.clone();
            let snapshot = Snapshot {
                format: 1, before: Proof::from_item(&target, "Archive/Copy.mkv".into()),
                destination_path: Some("Archive/Copy.mkv".into()), proposed: None,
                destination_anchor_id: Some("d".into()), folders: vec![],
                survivor: None, proposed_survivor: None,
            };
            let context = ReviewContext {
                format: 1, routes: vec![], archive_scope: None,
                inventory: InventorySnapshot {
                    account_id: "account".into(), credential_revision: 1, rules: vec![],
                    source: InventorySource { drive_id: "d".into(), root_id: "d".into(),
                        folder_id: "entry".into(), folder_name: None, folder_path: None },
                },
            };
            let receipt = Receipt {
                attempt: 1, progress: ReceiptProgress::Inspect,
                armed_at: DateTime::from_timestamp(0, 0).unwrap(), parent_id: "archive".into(),
                parent_name: "Archive".into(), parent_parent_id: Some("d".into()),
                earlier_uncertain: false, after: None, folder_id: Some("generated".into()),
            };
            assert!(matches!(inspect_folder(&drive, &context, &snapshot, &receipt).await,
                Ok(Inspection::Diverged)));
            target.mime_type = "application/vnd.google-apps.folder".into();
            target.md5 = None;
            target.size = None;
            drive.target = target;
            assert!(matches!(inspect_folder(&drive, &context, &snapshot, &receipt).await,
                Ok(Inspection::After(proof, Some(scryer_google_drive::write_codes::DRIVE_WRITE_APPLIED_NAME_DUPLICATE)))
                    if proof.id == "generated"));
            assert_eq!(drive.neighbor, neighbor);
            assert_eq!(*drive.reads.lock().unwrap(), ["GET generated", "GET generated", "GET archive", "LIST archive"]);
        }).await.expect("folder inspection fixture finishes");
    }
}
