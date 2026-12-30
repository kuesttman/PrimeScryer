use scryer_application::drive_connections::refusal as drive_refusal;
use scryer_application::intake::execution::{
    Command, FOLDER_KEY_PREFIX,
    worker::{Next, Receipt, ReceiptProgress, Wait, reservation_keys},
};

use super::*;

// Leave room to refill all 16 lanes behind a slow prefix, while bounding
// crash recovery, SQL bind counts and the number of durable waits.
const DISPATCH_PAGE: i64 = 64;

pub(super) async fn next(store: &IntakeStore, now: DateTime<Utc>) -> AppResult<Option<Work>> {
    // Read at most one head per state using the queue index, then pick the
    // oldest head. APPROVED never participates, including after an upgrade.
    let mut head: Option<(SqlRow, DateTime<Utc>, String)> = None;
    for state in [
        RunState::Copying,
        RunState::Queued,
        RunState::Running,
        RunState::Reconciling,
    ] {
        let row = SqlRuntime::fetch_optional(
            store.datastore.read_exec(),
            &format!(
                "SELECT id, owner_id, version, state, reason_code, library_ids, binding,
                    cursor, attempts, next_run_at FROM ps_intake_exec_runs WHERE {}
                    AND next_run_at IS NOT NULL ORDER BY next_run_at, id LIMIT 1",
                if state == RunState::Copying {
                    "state = 'COPYING' AND parent_run_id IS NOT NULL"
                } else {
                    "state = {}"
                }
            ),
            &if state == RunState::Copying {
                vec![]
            } else {
                vec![text(state.token())]
            },
        )
        .await?;
        if let Some(row) = row {
            let due = row.timestamp("next_run_at")?;
            let id = row.text("id")?;
            if head
                .as_ref()
                .is_none_or(|(_, first, first_id)| (due, &id) < (*first, first_id))
            {
                head = Some((row, due, id));
            }
        }
    }
    let Some((row, due, id)) = head else {
        return Ok(None);
    };
    let cursor = row.i64("cursor")?;
    let state = match row.text("state")?.as_str() {
        "COPYING" => RunState::Copying,
        "QUEUED" => RunState::Queued,
        "RUNNING" => RunState::Running,
        "RECONCILING" => RunState::Reconciling,
        _ => return Err(refusal(refusal::EXEC_STATE)),
    };
    let binding: Binding = deserialize(&row, "binding")?;
    let mut effects: Vec<Effect> = if due <= now && state != RunState::Copying {
        SqlRuntime::fetch_all(
            store.datastore.read_exec(),
            &format!(
                "SELECT {EFFECT} FROM ps_intake_exec_effects
                WHERE run_id = {{}} AND sequence > {{}} ORDER BY sequence LIMIT {{}}"
            ),
            &[text(&id), SqlArg::I64(cursor), SqlArg::I64(DISPATCH_PAGE)],
        )
        .await?
        .iter()
        .map(effect)
        .collect::<AppResult<_>>()?
    } else {
        vec![]
    };
    // Bound the window before filtering. A gap cannot admit an unbounded
    // suffix, and even a sparse journal needs at most one page to recover.
    effects.retain(|e| !advances(e.state, e.receipt.as_ref()));
    super::folders::resolve_page(store, &id, &binding.source.drive_id, cursor, &mut effects)
        .await?;
    Ok(Some(Work {
        id,
        owner: row.text("owner_id")?,
        version: row.i64("version")?,
        state,
        reason: row.opt_text("reason_code")?,
        libraries: deserialize(&row, "library_ids")?,
        binding,
        due,
        cursor,
        attempts: row.i64("attempts")?,
        effects,
    }))
}

pub(super) async fn control(
    store: &IntakeStore,
    owner: &str,
    libraries: &[String],
    request: &Control,
    now: DateTime<Utc>,
) -> AppResult<Run> {
    let (owner, libraries, request) = (owner.to_owned(), libraries.to_vec(), request.clone());
    SqlRuntime::run_in_transaction(&store.datastore, "control_intake_execution", move |tx| {
        let (owner, libraries, request) = (owner.clone(), libraries.clone(), request.clone());
        Box::pin(async move {
            lock(tx).await?;
            let row = SqlRuntime::fetch_optional(
                SqlExec::Tx(tx),
                &format!("SELECT {RUN}, r.binding, r.cursor {FROM_RUN} WHERE r.id = {{}} AND r.owner_id = {{}}"),
                &[text(&request.id), text(owner)],
            ).await?.ok_or_else(|| refusal(refusal::EXEC_NOT_FOUND))?;
            let mut run = run(&row)?;
            check_access(&libraries, &run.library_ids)?;
            let mut binding: Binding = deserialize(&row, "binding")?;
            if let Command::Start { request_id } = &request.command
                && let Some((prior_id, version)) = &binding.start
                && prior_id == request_id
            {
                return if *version == request.expected_version {
                    Ok(run)
                } else {
                    Err(refusal(refusal::REQUEST_REUSED))
                };
            }
            if run.version != request.expected_version {
                return Err(refusal(refusal::EXEC_VERSION_CHANGED));
            }
            let cursor = row.i64("cursor")?;
            let parent = row.opt_text("parent_run_id")?;
            if parent.is_none()
                && matches!(request.command, Command::Resume | Command::Cancel)
                && super::undo::active(SqlExec::Tx(tx), &run.id).await?
            {
                return Err(refusal(refusal::UNDO_ALREADY_PENDING));
            }
            let mut page = if matches!(run.state, RunState::Copying | RunState::Approved) {
                Vec::new()
            } else {
                window(tx, &run.id, cursor).await?
            };
            let outstanding = page.iter().any(|e| e.state.unresolved());
            let mut reason = None;
            let new_state = match (&request.command, run.state) {
                (Command::Start { request_id }, RunState::Approved) if !binding.restored => {
                    binding.start = Some((request_id.clone(), request.expected_version));
                    RunState::Queued
                }
                (Command::Pause, RunState::Queued | RunState::Running | RunState::Reconciling) => {
                    if outstanding {
                        reason = Some(if run.reason.as_deref() == Some(refusal::EXEC_CANCEL_REQUESTED) {
                            refusal::EXEC_CANCEL_REQUESTED
                        } else {
                            refusal::EXEC_PAUSE_REQUESTED
                        });
                        RunState::Reconciling
                    } else {
                        RunState::Paused
                    }
                }
                (Command::Resume, RunState::Paused) if !binding.restored => {
                    // A pre-arm refusal has no receipt to scope its hold to
                    // this control version. Expire it even on a read-only resume.
                    let mut released = Vec::new();
                    for (index, slot) in page.iter_mut().enumerate() {
                        if slot.state == EffectState::NotApplied
                            && slot.receipt.is_none()
                            && slot.reason.is_some()
                        {
                            slot.reason = None;
                            released.push(index);
                        }
                    }
                    if !released.is_empty() {
                        write_records(tx, &run.id, &page, &released).await?;
                    }
                    if run.reason.as_deref() == Some(refusal::EXEC_CANCEL_REQUESTED) {
                        reason = Some(refusal::EXEC_CANCEL_REQUESTED);
                        RunState::Reconciling
                    } else if outstanding && (run.reason.as_deref() != Some(refusal::EXEC_RETRY_READY)
                        || !page.iter().filter(|e| e.state.unresolved()).all(Slot::retry_ready))
                    {
                        RunState::Reconciling
                    } else {
                        RunState::Queued
                    }
                }
                (Command::CloseDiverged, RunState::Paused)
                    if outstanding && page.iter().filter(|e| e.state.unresolved())
                        .all(|e| e.state == EffectState::Diverged) =>
                {
                    release_closed_claims(tx, &run.id, &page).await?;
                    reason = Some(refusal::EXEC_EFFECT_DIVERGED);
                    closed_state(tx, &run.id, RunState::Cancelled).await?
                }
                (Command::Cancel, RunState::Copying) if parent.is_some() => RunState::Cancelled,
                (Command::Cancel, RunState::Approved | RunState::Queued | RunState::Running
                    | RunState::Paused | RunState::Reconciling) =>
                {
                    if outstanding {
                        reason = Some(refusal::EXEC_CANCEL_REQUESTED);
                        RunState::Reconciling
                    } else {
                        release_closed_claims(tx, &run.id, &page).await?;
                        closed_state(tx, &run.id, RunState::Cancelled).await?
                    }
                }
                (Command::Start { .. } | Command::Resume, _) if binding.restored => {
                    return Err(refusal(refusal::EXEC_RESTORED));
                }
                _ => return Err(refusal(refusal::EXEC_STATE)),
            };
            binding.schedule.retries.clear();
            if matches!(request.command, Command::Resume) && new_state == RunState::Queued {
                binding.schedule.retries.extend(page.iter().filter(|e| e.retry_ready()).map(|e| e.sequence));
            }
            if matches!(request.command, Command::Cancel | Command::Pause) {
                // Control requests inspect every possible send immediately.
                for slot in page.iter().filter(|e| e.state.unresolved()) {
                    binding.schedule.waits.remove(&slot.sequence);
                }
            }
            binding.control_version = run.version + 1;
            // Approval's cursor belongs to copying the review. Dispatch must
            // start at the first copied effect, even if the review was sparse.
            let cursor = if matches!(request.command, Command::Start { .. }) { 0 } else { cursor };
            let next = matches!(new_state, RunState::Queued | RunState::Reconciling).then_some(now);
            let closed = new_state.is_closed().then_some(now);
            let next = optional_time(tx, next);
            let closed = optional_time(tx, closed);
            SqlRuntime::execute(SqlExec::Tx(tx),
                "UPDATE ps_intake_exec_runs SET state = {}, binding = {}, version = version + 1,
                    next_run_at = {}, closed_at = {}, reason_code = {}, cursor = {}, attempts = 0
                    WHERE id = {}",
                &[text(new_state.token()), serialize(&binding)?, next, closed,
                  optional_text(reason), SqlArg::I64(cursor), text(&run.id)],
            ).await?;
            run.version += 1;
            run.state = new_state;
            run.reason = reason.map(str::to_owned);
            if let Some(parent) = parent.filter(|_| new_state.is_closed()) {
                super::undo::bump_original(tx, &parent).await?;
            }
            Ok(run)
        })
    }).await
}

fn advances(state: EffectState, receipt: Option<&Receipt>) -> bool {
    state == EffectState::Skipped
        || (state == EffectState::DriveConfirmed
            && receipt.is_some_and(|r| r.progress == ReceiptProgress::Advance && r.after.is_some()))
}

struct Slot {
    sequence: i64,
    state: EffectState,
    reason: Option<String>,
    receipt: Option<Receipt>,
    original_sequence: Option<i64>,
    file: String,
}

impl Slot {
    fn retry_ready(&self) -> bool {
        self.state == EffectState::SentUnproved
            && self.reason.as_deref() == Some(refusal::EXEC_RETRY_READY)
    }

    fn advances(&self) -> bool {
        advances(self.state, self.receipt.as_ref())
    }

    fn held(&self, control: i64) -> bool {
        match &self.receipt {
            Some(r) => r.progress == ReceiptProgress::Hold(control),
            // Before the first Arm there is no receipt to carry Hold.
            // Resume clears pre-arm refusals in the same transaction.
            None => {
                (self.state.unresolved() || self.state == EffectState::NotApplied)
                    && self.reason.is_some()
            }
        }
    }
}

// All admissions and cursor changes are serialized by the intake lock.
// Only these slots can have outstanding work, including on an old journal
// (whose only possible outstanding effect was the first one).
async fn window(tx: &mut SqlTx<'_>, id: &str, cursor: i64) -> AppResult<Vec<Slot>> {
    SqlRuntime::fetch_all(
        SqlExec::Tx(tx),
        "SELECT sequence, state, proof, reason_code, original_sequence, drive_file_id
         FROM ps_intake_exec_effects WHERE run_id = {} AND sequence > {}
         ORDER BY sequence LIMIT {}",
        &[text(id), SqlArg::I64(cursor), SqlArg::I64(DISPATCH_PAGE)],
    )
    .await?
    .iter()
    .map(|row| {
        Ok(Slot {
            sequence: row.i64("sequence")?,
            state: EffectState::parse(&row.text("state")?)?,
            reason: row.opt_text("reason_code")?,
            receipt: row
                .opt_text("proof")?
                .map(|raw| serde_json::from_str(&raw))
                .transpose()
                .map_err(|_| refusal(refusal::EXEC_STATE))?,
            original_sequence: row.opt_i64("original_sequence")?,
            file: row.text("drive_file_id")?,
        })
    })
    .collect()
}

async fn release_closed_claims(tx: &mut SqlTx<'_>, id: &str, page: &[Slot]) -> AppResult<()> {
    let sequences = page
        .iter()
        .filter(|e| matches!(e.state, EffectState::Prepared | EffectState::Diverged))
        .map(|e| e.sequence)
        .collect();
    release_claims(tx, id, sequences).await
}

async fn release_claims(tx: &mut SqlTx<'_>, id: &str, sequences: Vec<i64>) -> AppResult<()> {
    let mut args = vec![text(id)];
    args.extend(sequences.into_iter().map(SqlArg::I64));
    if args.len() > 1 {
        let binds = vec!["{}"; args.len() - 1].join(", ");
        SqlRuntime::execute(
            SqlExec::Tx(tx),
            &format!(
                "DELETE FROM ps_intake_exec_claims WHERE run_id = {{}} AND sequence IN ({binds})"
            ),
            &args,
        )
        .await?;
    }
    Ok(())
}

async fn closed_state(tx: &mut SqlTx<'_>, id: &str, empty: RunState) -> AppResult<RunState> {
    let proof = SqlRuntime::fetch_optional(SqlExec::Tx(tx),
        "SELECT sequence FROM ps_intake_exec_effects WHERE run_id = {} AND state = 'DRIVE_CONFIRMED' LIMIT 1",
        &[text(id)],
    ).await?;
    Ok(if proof.is_some() {
        RunState::Partial
    } else {
        empty
    })
}

#[derive(Clone)]
struct Expected {
    sequence: i64,
    state: EffectState,
    receipt: Option<Receipt>,
    file: String,
}

impl From<&Effect> for Expected {
    fn from(effect: &Effect) -> Self {
        Self {
            sequence: effect.sequence,
            state: effect.state,
            receipt: effect.receipt.clone(),
            file: effect.intent.snapshot.before.id.clone(),
        }
    }
}

impl Expected {
    fn matches(&self, slot: &Slot) -> bool {
        self.sequence == slot.sequence
            && self.state == slot.state
            && !slot.advances()
            && self.file == slot.file
            && same_attempt(self.receipt.as_ref(), slot.receipt.as_ref())
            && self.receipt.as_ref().map(|r| r.progress)
                == slot.receipt.as_ref().map(|r| r.progress)
    }
}

#[derive(Clone)]
struct Step {
    id: String,
    version: i64,
    cursor: i64,
    control: i64,
    due: DateTime<Utc>,
    binding_update: Option<SqlArg>,
    attempts: i64,
    reservations: Vec<(String, String, String)>,
    drive: String,
    survivor: Option<String>,
    changes: Vec<(Option<Expected>, Change)>,
}

pub(super) async fn checkpoint(
    store: &IntakeStore,
    work: &Work,
    changes: Vec<(Option<&Effect>, Change)>,
) -> AppResult<bool> {
    if changes.is_empty() || changes.len() > DISPATCH_PAGE as usize {
        return Ok(false);
    }
    let preparing = match changes.as_slice() {
        [(Some(effect), Change::Prepare)] => Some(*effect),
        _ => None,
    };
    let drive = &work.binding.source.drive_id;
    let step = Step {
        id: work.id.clone(),
        version: work.version,
        cursor: work.cursor,
        control: work.binding.control_version,
        due: work.due,
        binding_update: None,
        attempts: 0,
        reservations: preparing.map_or_else(Vec::new, |effect| reservation_keys(effect, drive)),
        drive: drive.clone(),
        survivor: preparing
            .and_then(|e| e.intent.snapshot.survivor.as_ref())
            .map(|file| file.id.clone()),
        changes: changes
            .into_iter()
            .map(|(effect, change)| (effect.map(Expected::from), change))
            .collect(),
    };
    SqlRuntime::run_in_transaction(&store.datastore, "checkpoint_intake_dispatch", move |tx| {
        let mut step = step.clone();
        Box::pin(async move { apply_checkpoint(tx, &mut step).await })
    })
    .await
}

fn same_attempt(left: Option<&Receipt>, right: Option<&Receipt>) -> bool {
    match (left, right) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            a.attempt == b.attempt
                && a.armed_at == b.armed_at
                && a.earlier_uncertain == b.earlier_uncertain
                && a.folder_id == b.folder_id
                && a.parent_id == b.parent_id
                && a.parent_name == b.parent_name
                && a.parent_parent_id == b.parent_parent_id
        }
        _ => false,
    }
}

async fn apply_checkpoint(tx: &mut SqlTx<'_>, step: &mut Step) -> AppResult<bool> {
    lock(tx).await?;
    let Some(row) = SqlRuntime::fetch_optional(
        SqlExec::Tx(tx),
        "SELECT state, parent_run_id, cursor, version, binding, reason_code, next_run_at
         FROM ps_intake_exec_runs WHERE id = {} AND state IN ('QUEUED', 'RUNNING', 'RECONCILING')",
        &[text(&step.id)],
    )
    .await?
    else {
        return Ok(false);
    };
    step.cursor = row.i64("cursor")?;
    let mut page = window(tx, &step.id, step.cursor).await?;
    if step
        .changes
        .iter()
        .all(|(_, change)| matches!(change, Change::Record { .. } | Change::Defer { .. }))
    {
        let mut binding = deserialize(&row, "binding")?;
        return apply_records(tx, step, &mut page, &row, &mut binding).await;
    }
    let run_state = row.text("state")?;
    let parent = row.opt_text("parent_run_id")?;
    let Some((expected, change)) = step.changes.pop() else {
        return Ok(false);
    };
    if !step.changes.is_empty() {
        return Ok(false);
    }
    let Some(expected) = expected else {
        if let Change::Close(now) = change
            && step.version == row.i64("version")?
            && run_state != "RECONCILING"
            && page.is_empty()
        {
            let skipped = SqlRuntime::fetch_optional(SqlExec::Tx(tx),
                "SELECT sequence FROM ps_intake_exec_effects WHERE run_id = {} AND state = 'SKIPPED' LIMIT 1",
                &[text(&step.id)],
            ).await?.is_some();
            let state = if skipped {
                closed_state(tx, &step.id, RunState::Failed).await?
            } else {
                RunState::Done
            };
            update_run(tx, step, state, None, None, Some(now)).await?;
            if let Some(parent) = parent {
                super::undo::bump_original(tx, &parent).await?;
            }
            return Ok(true);
        }
        return Ok(false);
    };
    // The same lock protects this compare and the write, including claims
    // and inverse links. A sibling can have moved the cursor in the meantime.
    let Some(target) = page.iter().find(|slot| expected.matches(slot)) else {
        return Ok(false);
    };
    let sequence = target.sequence;
    let previous = target.state;
    let prior = target.receipt.as_ref();
    let mut fence: Binding = deserialize(&row, "binding")?;
    let reason = row.opt_text("reason_code")?;
    let cancelling = reason.as_deref() == Some(refusal::EXEC_CANCEL_REQUESTED);
    let pausing = reason.as_deref() == Some(refusal::EXEC_PAUSE_REQUESTED);
    let current = step.control == fence.control_version;
    let admitting = current
        && !fence.restored
        && !pausing
        && !cancelling
        && (run_state != "RECONCILING" || !page.iter().any(|e| e.held(fence.control_version)))
        && !page.iter().any(|e| {
            e.sequence < sequence
                && !e.advances()
                && (e.file.starts_with(FOLDER_KEY_PREFIX)
                    || target.file.starts_with(FOLDER_KEY_PREFIX))
        });
    let key = [text(&step.id), SqlArg::I64(sequence)];
    match change {
        Change::Prepare
            if admitting && matches!(previous, EffectState::Pending | EffectState::NotApplied) =>
        {
            match reserve(tx, step, sequence).await? {
                Reservation::Sibling => return Ok(false),
                Reservation::Busy => {
                    if page.iter().any(|e| e.state.unresolved()) {
                        // Preserve the refusal while outstanding sends drain.
                        step.changes.push((
                            Some(expected),
                            Change::Record {
                                state: EffectState::NotApplied,
                                reason: Some(refusal::EXEC_ITEM_BUSY),
                                receipt: prior.cloned(),
                                next: Next::Pause,
                            },
                        ));
                        return apply_records(tx, step, &mut page, &row, &mut fence)
                            .await
                            .map(|_| false);
                    }
                    update_run(
                        tx,
                        step,
                        RunState::Paused,
                        Some(refusal::EXEC_ITEM_BUSY),
                        None,
                        None,
                    )
                    .await?;
                    return Ok(false);
                }
                Reservation::Acquired => {}
            }
            write_effect(tx, &key, previous, EffectState::Prepared, prior).await?;
            let state = if page.iter().any(|e| e.state.unresolved()) {
                RunState::Reconciling
            } else {
                RunState::Running
            };
            update_run(tx, step, state, None, Some(step.due), None).await?;
        }
        Change::Arm(receipt) if admitting => {
            let retry = previous == EffectState::SentUnproved;
            if receipt.after.is_some()
                || receipt.progress != ReceiptProgress::Inspect
                || prior.map_or(0, |r| r.attempt).checked_add(1) != Some(receipt.attempt)
                || receipt.earlier_uncertain != retry
                || (prior.is_some()
                    && prior.and_then(|r| r.folder_id.as_ref()) != receipt.folder_id.as_ref())
            {
                return Ok(false);
            }
            if fence
                .schedule
                .waits
                .get(&sequence)
                .is_some_and(|w| w.due > receipt.armed_at)
                || fence
                    .schedule
                    .quota_until
                    .is_some_and(|at| at > receipt.armed_at)
            {
                return Ok(false);
            }
            if retry {
                if !target.retry_ready()
                    || !fence.schedule.retries.remove(&sequence)
                    || !prior
                        .is_some_and(|r| receipt.armed_at >= r.armed_at + TimeDelta::minutes(10))
                {
                    return Ok(false);
                }
            } else if previous != EffectState::Prepared {
                return Ok(false);
            }
            if fence.schedule.waits.remove(&sequence).is_some() || retry {
                step.binding_update = Some(serialize(&fence)?);
            }
            if let (Some(parent), Some(original)) = (&parent, target.original_sequence) {
                let proven = SqlRuntime::fetch_optional(
                    SqlExec::Tx(tx),
                    "SELECT 1 FROM ps_intake_exec_effects WHERE run_id = {} AND sequence = {}
                     AND state = 'DRIVE_CONFIRMED' AND undone_by_run_id IS NULL",
                    &[text(parent), SqlArg::I64(original)],
                )
                .await?;
                if proven.is_none() {
                    return Err(refusal(refusal::UNDO_ALREADY_DONE));
                }
            }
            let claim = SqlRuntime::fetch_optional(SqlExec::Tx(tx),
                "SELECT resource_key FROM ps_intake_exec_claims WHERE run_id = {} AND sequence = {} LIMIT 1",
                &key,
            ).await?;
            if claim.is_none() {
                return Err(refusal(refusal::EXEC_ITEM_BUSY));
            }
            // Serialize the final grant check with account rotation/revocation.
            super::super::super::store::lock(tx).await?;
            if fence.write_revision.is_none()
                || write_revision(tx, &fence.account_id, fence.credential_revision).await?
                    != fence.write_revision
            {
                return Err(refusal(refusal::EXEC_WRITE_GRANT_CHANGED));
            }
            write_effect(tx, &key, previous, EffectState::Armed, Some(&receipt)).await?;
            update_run(
                tx,
                step,
                RunState::Reconciling,
                None,
                Some(receipt.armed_at),
                None,
            )
            .await?;
        }
        _ => return Ok(false),
    }
    Ok(true)
}

// Reduce every observation under the same lock before writing any of them.
// A stale observation rejects the pass. The next pass reads fresh evidence.
async fn apply_records(
    tx: &mut SqlTx<'_>,
    step: &mut Step,
    page: &mut [Slot],
    row: &SqlRow,
    fence: &mut Binding,
) -> AppResult<bool> {
    let parent = row.opt_text("parent_run_id")?;
    let command = row.opt_text("reason_code")?;
    let cancelling = command.as_deref() == Some(refusal::EXEC_CANCEL_REQUESTED);
    let pausing = command.as_deref() == Some(refusal::EXEC_PAUSE_REQUESTED);
    let control = fence.control_version;
    let current = step.control == control;
    let mut now = row.timestamp("next_run_at")?;
    let original_schedule = fence.schedule.clone();
    let mut paused = false;
    let mut reason = None;
    let mut releases = Vec::new();
    let mut originals = Vec::new();
    let mut changed = Vec::new();
    let positions: HashMap<_, _> = page
        .iter()
        .enumerate()
        .map(|(i, e)| (e.sequence, i))
        .collect();
    let mut seen = HashSet::new();
    for (expected, change) in std::mem::take(&mut step.changes) {
        let Some(expected) = expected else {
            return Ok(false);
        };
        let Some(&index) = positions.get(&expected.sequence) else {
            return Ok(false);
        };
        let slot = &mut page[index];
        // A control command can invalidate unsent preflights in the same
        // batch as accepted sends. Discard only those preflight observations.
        if !current && !expected.state.unresolved() && (pausing || cancelling) {
            continue;
        }
        if !seen.insert(index) || !expected.matches(slot) {
            return Ok(false);
        }
        if let Change::Defer { reason: code, due } = change {
            if !current
                || cancelling
                || pausing
                || fence.restored
                || slot.state != EffectState::Prepared
            {
                return Ok(false);
            }
            defer(fence, slot.sequence, due, Some(code));
            reason = Some(code);
            continue;
        }
        let Change::Record {
            state,
            reason: code,
            mut receipt,
            next,
        } = change
        else {
            return Ok(false);
        };
        let previous = slot.state;
        let prior = slot.receipt.as_ref();
        if (!current && !previous.unresolved())
            || !same_attempt(prior, receipt.as_ref())
            || (state == EffectState::DriveConfirmed
                && matches!(next, Next::Advance(_))
                && code.is_some())
            || !valid_result(previous, prior, state, receipt.as_ref(), next, cancelling)
        {
            return Ok(false);
        }
        if state == EffectState::DriveConfirmed
            && receipt.as_ref().is_some_and(|r| {
                r.after.as_ref().is_some_and(|after| {
                    after.id != *r.folder_id.as_ref().unwrap_or(&slot.file)
                        || after.parent_id.as_ref() != Some(&r.parent_id)
                })
            })
        {
            return Ok(false);
        }
        if matches!(next, Next::Retry(_))
            && !matches!(code, None | Some(drive_refusal::RATE_LIMITED))
        {
            return Ok(false);
        }
        match next {
            Next::Reconcile(at) | Next::Retry(at) => defer(fence, slot.sequence, at, code),
            Next::Advance(at) | Next::Stop(at) | Next::Cancel(at) => {
                fence.schedule.waits.remove(&slot.sequence);
                now = now.max(at);
            }
            Next::Pause => {
                fence.schedule.waits.remove(&slot.sequence);
                paused = true;
            }
        }
        if state != EffectState::SentUnproved {
            fence.schedule.retries.remove(&slot.sequence);
        }
        if let Some(r) = &mut receipt {
            r.progress = match next {
                Next::Advance(_) => ReceiptProgress::Advance,
                Next::Pause if current => ReceiptProgress::Hold(control),
                _ => ReceiptProgress::Inspect,
            };
        }
        if state == EffectState::DriveConfirmed
            && previous != state
            && let Some(original) = slot.original_sequence
        {
            originals.push(original);
        }
        if !state.unresolved() && (previous.unresolved() || previous == EffectState::Prepared) {
            releases.push(slot.sequence);
        }
        reason = code.or(reason);
        slot.state = state;
        slot.reason = code.map(str::to_owned);
        slot.receipt = receipt;
        changed.push(index);
    }
    if seen.is_empty() {
        return Ok(false);
    }
    if !changed.is_empty() {
        write_records(tx, &step.id, page, &changed).await?;
    }
    if original_schedule != fence.schedule {
        step.binding_update = Some(serialize(fence)?);
    }
    if !originals.is_empty() {
        let original = parent
            .as_deref()
            .ok_or_else(|| refusal(refusal::UNDO_EFFECT_CHANGED))?;
        mark_undone(tx, original, &originals, &step.id).await?;
    }
    if let Some(last) = page.iter().take_while(|e| e.advances()).last() {
        step.cursor = last.sequence;
    }
    let outstanding = page.iter().any(|e| e.state.unresolved());
    let reading = page
        .iter()
        .any(|e| e.state.unresolved() && !e.held(control));
    let held = page.iter().find(|e| e.held(control) && !e.retry_ready());
    // Only unresolved probes can run while draining a control request.
    // An expired preflight wait must not keep waking a cancelled run.
    let draining = pausing || cancelling || fence.restored || held.is_some();
    let next_wait = page
        .iter()
        .filter(|slot| !draining || slot.state.unresolved())
        .filter_map(|slot| fence.schedule.waits.get(&slot.sequence))
        .min_by_key(|w| w.due);
    let retry_at = next_wait.map(|w| w.due);
    step.attempts = next_wait.map_or(0, |w| w.attempts);
    let (state, reason, mut due, closed) = if reading {
        let immediate = page.iter().any(|e| {
            e.state.unresolved()
                && !e.held(control)
                && !fence.schedule.waits.contains_key(&e.sequence)
        });
        let reason = if cancelling {
            Some(refusal::EXEC_CANCEL_REQUESTED)
        } else if pausing {
            Some(refusal::EXEC_PAUSE_REQUESTED)
        } else {
            reason
        };
        (
            RunState::Reconciling,
            reason,
            Some(if immediate {
                now
            } else {
                retry_at.unwrap_or(now)
            }),
            None,
        )
    } else if cancelling && !outstanding {
        releases.extend(
            page.iter()
                .filter(|e| e.state == EffectState::Prepared)
                .map(|e| e.sequence),
        );
        (
            closed_state(tx, &step.id, RunState::Cancelled).await?,
            reason,
            None,
            Some(now),
        )
    } else if outstanding || pausing || fence.restored || paused || held.is_some() {
        let reason = if cancelling {
            Some(refusal::EXEC_CANCEL_REQUESTED)
        } else if let Some(slot) = held {
            slot.reason.as_deref()
        } else if outstanding {
            Some(refusal::EXEC_RETRY_READY)
        } else {
            reason
        };
        (RunState::Paused, reason, None, None)
    } else if let Some(at) = retry_at {
        let state = if page
            .iter()
            .any(|e| e.state == EffectState::DriveConfirmed && !e.advances())
        {
            RunState::Reconciling
        } else {
            RunState::Running
        };
        (state, reason, Some(at), None)
    } else {
        (RunState::Running, None, Some(now), None)
    };
    if due.is_some_and(|at| at > now)
        && !draining
        && !page.iter().any(|e| e.held(control))
        && fence.schedule.quota_until.is_none_or(|at| at <= now)
        && can_refill(tx, step, page, fence).await?
    {
        due = Some(now);
    }
    release_claims(tx, &step.id, releases).await?;
    update_run(tx, step, state, reason, due, closed).await?;
    if let Some(parent) = parent.filter(|_| state.is_closed()) {
        super::undo::bump_original(tx, &parent).await?;
    }
    Ok(true)
}

// A prefix may have advanced past the page the worker saw. Only when
// about to sleep, check the new bounded window for independent work.
async fn can_refill(
    tx: &mut SqlTx<'_>,
    step: &Step,
    page: &[Slot],
    binding: &Binding,
) -> AppResult<bool> {
    let mut candidates = page.len() == DISPATCH_PAGE as usize && page[0].advances();
    for slot in page {
        if binding.schedule.waits.contains_key(&slot.sequence) {
            continue;
        }
        match slot.state {
            // Already reserved, so no sibling can block it.
            EffectState::Prepared => return Ok(true),
            EffectState::Pending | EffectState::NotApplied => candidates = true,
            _ => {}
        }
    }
    if !candidates {
        return Ok(false);
    }
    let rows = SqlRuntime::fetch_all(
        SqlExec::Tx(tx),
        "SELECT sequence, intent FROM ps_intake_exec_effects
         WHERE run_id = {} AND sequence > {} ORDER BY sequence LIMIT {}",
        &[
            text(&step.id),
            SqlArg::I64(step.cursor),
            SqlArg::I64(DISPATCH_PAGE),
        ],
    )
    .await?;
    let mut open = Vec::new();
    let mut previous = page.iter().filter(|slot| slot.sequence > step.cursor);
    for row in rows {
        // Rows newly entering the window have never been admitted.
        let state = match previous.next() {
            Some(slot) if slot.advances() => continue,
            Some(slot) => slot.state,
            None => EffectState::Pending,
        };
        let intent: Intent = deserialize(&row, "intent")?;
        if intent.create_folder && !open.is_empty() {
            break;
        }
        let folder = intent.create_folder;
        open.push((row.i64("sequence")?, state, intent));
        if folder {
            break;
        }
    }
    Ok(binding.has_ready_effect(&open))
}

fn defer(binding: &mut Binding, sequence: i64, due: DateTime<Utc>, reason: Option<&str>) {
    // SQLite stores the run wake-up at millisecond resolution. A truncated
    // wake-up must never precede the exact deadline held in JSON.
    let due = due
        .checked_add_signed(TimeDelta::nanoseconds(999_999))
        .unwrap_or(due)
        .trunc_subsecs(3);
    let schedule = &mut binding.schedule;
    let attempts = schedule
        .waits
        .get(&sequence)
        .map_or(1, |wait| wait.attempts.saturating_add(1).min(11));
    schedule.waits.insert(sequence, Wait { attempts, due });
    if reason == Some(drive_refusal::RATE_LIMITED) {
        schedule.quota_until = Some(schedule.quota_until.map_or(due, |at| at.max(due)));
    }
}

async fn write_records(
    tx: &mut SqlTx<'_>,
    id: &str,
    page: &[Slot],
    changed: &[usize],
) -> AppResult<()> {
    let mut args = Vec::with_capacity(4 * changed.len() + 1);
    for &index in changed {
        let slot = &page[index];
        args.extend([
            SqlArg::I64(slot.sequence),
            text(slot.state.token()),
            optional_text(slot.reason.as_deref()),
            slot.receipt
                .as_ref()
                .map(serialize)
                .transpose()?
                .unwrap_or(SqlArg::OptText(None)),
        ]);
    }
    args.push(text(id));
    let values = vec![
        "(CAST({} AS BIGINT), CAST({} AS TEXT), CAST({} AS TEXT), CAST({} AS TEXT))";
        changed.len()
    ]
    .join(", ");
    let written = SqlRuntime::execute(SqlExec::Tx(tx), &format!(
        "WITH results(seq, status, reason, receipt) AS (VALUES {values})
         UPDATE ps_intake_exec_effects AS e SET state = r.status, reason_code = r.reason, proof = r.receipt
         FROM results r WHERE e.run_id = {{}} AND e.sequence = r.seq"
    ), &args).await?;
    if written != changed.len() as u64 {
        return Err(refusal(refusal::EXEC_STATE));
    }
    Ok(())
}

fn valid_result(
    previous: EffectState,
    prior: Option<&Receipt>,
    state: EffectState,
    receipt: Option<&Receipt>,
    next: Next,
    cancelling: bool,
) -> bool {
    use EffectState::*;
    match (state, next) {
        (Skipped, Next::Advance(_)) => previous == Prepared,
        (DriveConfirmed, Next::Pause) if previous == DriveConfirmed => true,
        (DriveConfirmed, Next::Advance(_) | Next::Reconcile(_) | Next::Pause | Next::Stop(_)) => {
            (previous.unresolved() || previous == DriveConfirmed)
                && receipt.is_some_and(|r| r.after.is_some())
                && (!matches!(next, Next::Stop(_)) || cancelling)
        }
        (NotApplied, Next::Cancel(now)) => {
            cancelling
                && matches!(previous, Armed | SentUnproved)
                && prior.is_some_and(|r| now >= r.armed_at + TimeDelta::minutes(10))
        }
        (NotApplied, Next::Retry(_)) => {
            previous == Armed && prior.is_some_and(|r| !r.earlier_uncertain)
        }
        (NotApplied, Next::Pause) => {
            matches!(previous, Pending | Prepared | NotApplied)
                || (previous == Armed && prior.is_some_and(|r| !r.earlier_uncertain))
        }
        (SentUnproved, Next::Reconcile(_) | Next::Pause) => {
            matches!(previous, Armed | SentUnproved)
        }
        (Diverged, Next::Pause) => previous.unresolved(),
        (Armed, Next::Pause) => previous == Armed,
        _ => false,
    }
}

async fn mark_undone(
    tx: &mut SqlTx<'_>,
    parent: &str,
    sequences: &[i64],
    undo: &str,
) -> AppResult<()> {
    let binds = vec!["{}"; sequences.len()].join(", ");
    let mut args = vec![text(undo), text(parent)];
    args.extend(sequences.iter().copied().map(SqlArg::I64));
    let linked = SqlRuntime::execute(
        SqlExec::Tx(tx),
        &format!(
            "UPDATE ps_intake_exec_effects SET undone_by_run_id = {{}} WHERE run_id = {{}}
         AND sequence IN ({binds}) AND state = 'DRIVE_CONFIRMED' AND undone_by_run_id IS NULL"
        ),
        &args,
    )
    .await?;
    if linked != sequences.len() as u64 {
        // Preserve the distinction between an absent proof and another
        // inverse having claimed the original. The whole batch rolls back.
        let mut args = vec![text(parent), text(undo)];
        args.extend(sequences.iter().copied().map(SqlArg::I64));
        let conflict = SqlRuntime::fetch_optional(
            SqlExec::Tx(tx),
            &format!(
            "SELECT 1 FROM ps_intake_exec_effects WHERE run_id = {{}} AND undone_by_run_id <> {{}}
             AND sequence IN ({binds}) AND state = 'DRIVE_CONFIRMED' LIMIT 1"
        ),
            &args,
        )
        .await?;
        return Err(refusal(if conflict.is_some() {
            refusal::UNDO_ALREADY_DONE
        } else {
            refusal::UNDO_EFFECT_CHANGED
        }));
    }
    super::undo::bump_original(tx, parent).await
}

enum Reservation {
    Acquired,
    Sibling,
    Busy,
}

async fn reserve(tx: &mut SqlTx<'_>, step: &Step, sequence: i64) -> AppResult<Reservation> {
    if let Some(survivor) = &step.survivor {
        let pending = SqlRuntime::fetch_optional(SqlExec::Tx(tx),
            "SELECT e.run_id FROM ps_intake_exec_effects e JOIN ps_intake_exec_runs r ON r.id = e.run_id
             WHERE e.drive_id = {} AND e.drive_file_id = {}
               AND (e.state IN ('ARMED', 'SENT_UNPROVED', 'DIVERGED')
                    OR (r.state IN ('APPROVED', 'QUEUED', 'RUNNING', 'PAUSED', 'RECONCILING')
                        AND e.state IN ('PENDING', 'PREPARED')))
             LIMIT 1",
            &[text(&step.drive), text(survivor)],
        ).await?;
        if pending.is_some() {
            return Ok(Reservation::Busy);
        }
    }
    let mut parameters = Vec::new();
    let mut values = Vec::new();
    for (kind, scope, resource) in &step.reservations {
        let key = vec![text(kind), text(scope), text(resource)];
        parameters.extend(key.iter().cloned());
        let mut row = key;
        row.extend([text(&step.id), SqlArg::I64(sequence)]);
        values.push(row);
    }
    let keys = vec!["({}, {}, {})"; values.len()].join(", ");
    // All matches together are bounded by the four unique claims. A foreign
    // owner takes priority when both kinds of conflict occur.
    let conflicts = SqlRuntime::fetch_all(
        SqlExec::Tx(tx),
        &format!(
            "SELECT run_id FROM ps_intake_exec_claims
                  WHERE (kind, scope_key, resource_key) IN ({keys}) LIMIT 4"
        ),
        &parameters,
    )
    .await?;
    for conflict in &conflicts {
        if conflict.text("run_id")? != step.id {
            return Ok(Reservation::Busy);
        }
    }
    if !conflicts.is_empty() {
        return Ok(Reservation::Sibling);
    }
    SqlRuntime::execute_batch_insert(
        tx,
        "INSERT INTO ps_intake_exec_claims (kind, scope_key, resource_key, run_id, sequence)",
        5,
        values,
        "",
    )
    .await?;
    Ok(Reservation::Acquired)
}

async fn write_effect(
    tx: &mut SqlTx<'_>,
    key: &[SqlArg; 2],
    previous: EffectState,
    state: EffectState,
    receipt: Option<&Receipt>,
) -> AppResult<()> {
    let proof = receipt
        .map(serialize)
        .transpose()?
        .unwrap_or(SqlArg::OptText(None));
    let written = SqlRuntime::execute(
        SqlExec::Tx(tx),
        "UPDATE ps_intake_exec_effects SET state = {}, reason_code = NULL, proof = {}
         WHERE run_id = {} AND sequence = {} AND state = {}",
        &[
            text(state.token()),
            proof,
            key[0].clone(),
            key[1].clone(),
            text(previous.token()),
        ],
    )
    .await?;
    if written != 1 {
        return Err(refusal(refusal::EXEC_STATE));
    }
    Ok(())
}

async fn update_run(
    tx: &mut SqlTx<'_>,
    step: &Step,
    state: RunState,
    reason: Option<&str>,
    due: Option<DateTime<Utc>>,
    closed: Option<DateTime<Utc>>,
) -> AppResult<()> {
    let due = optional_time(tx, due);
    let closed = optional_time(tx, closed);
    SqlRuntime::execute(
        SqlExec::Tx(tx),
        "UPDATE ps_intake_exec_runs SET state = {}, reason_code = {}, next_run_at = {},
            closed_at = {}, cursor = {}, attempts = {},
            binding = COALESCE({}, binding),
            version = version + 1 WHERE id = {}",
        &[
            text(state.token()),
            optional_text(reason),
            due,
            closed,
            SqlArg::I64(step.cursor),
            SqlArg::I64(step.attempts),
            step.binding_update.clone().unwrap_or(SqlArg::OptText(None)),
            text(&step.id),
        ],
    )
    .await?;
    Ok(())
}

fn optional_time(tx: &SqlTx<'_>, value: Option<DateTime<Utc>>) -> SqlArg {
    value
        .map(|at| tx_time(tx, at))
        .unwrap_or(SqlArg::OptTimestamp(None))
}

fn optional_text(value: Option<&str>) -> SqlArg {
    SqlArg::OptText(value.map(str::to_owned))
}

pub(super) async fn prune(store: &IntakeStore, older_than: DateTime<Utc>) -> AppResult<bool> {
    // Apply the status check after the ordered range on closed_at. The queue
    // index provides neither the retention range nor its ordering.
    const EXPIRED: &str = "r.closed_at < {}
        AND CASE WHEN r.state IN ('DONE', 'PARTIAL', 'FAILED', 'CANCELLED', 'INTERRUPTED')
                 THEN 1 ELSE 0 END = 1
        AND NOT EXISTS (SELECT 1 FROM ps_intake_exec_runs child WHERE child.parent_run_id = r.id)
        AND NOT EXISTS (SELECT 1 FROM ps_intake_exec_claims c WHERE c.run_id = r.id)
        AND NOT EXISTS (SELECT 1 FROM ps_intake_exec_effects e WHERE e.run_id = r.id
            AND e.state IN ('ARMED', 'SENT_UNPROVED', 'DIVERGED'))";
    let row = SqlRuntime::fetch_optional(
        store.datastore.read_exec(),
        &format!("SELECT r.id FROM ps_intake_exec_runs r WHERE {EXPIRED} ORDER BY r.closed_at, r.id LIMIT 1"),
        &[store.time(older_than)],
    ).await?;
    let Some(row) = row else { return Ok(false) };
    let id = row.text("id")?;
    SqlRuntime::run_in_transaction(&store.datastore, "prune_intake_execution", move |tx| {
        let id = id.clone();
        Box::pin(async move {
            lock(tx).await?;
            let at = tx_time(tx, older_than);
            if SqlRuntime::fetch_optional(SqlExec::Tx(tx),
                &format!("SELECT r.id FROM ps_intake_exec_runs r WHERE {EXPIRED} AND r.id = {{}}"),
                &[at, text(&id)],
            ).await?.is_none() {
                return Ok(false);
            }
            SqlRuntime::execute(SqlExec::Tx(tx),
                "UPDATE ps_intake_exec_runs SET undo_expired = 1, version = version + 1
                 WHERE id = {} AND undo_expired = 0",
                &[text(&id)],
            ).await?;
            let deleted = SqlRuntime::execute(SqlExec::Tx(tx),
                "DELETE FROM ps_intake_exec_effects WHERE run_id = {} AND sequence IN (
                    SELECT sequence FROM ps_intake_exec_effects WHERE run_id = {} ORDER BY sequence LIMIT {}
                )",
                &[text(&id), text(&id), SqlArg::I64(PAGE)],
            ).await?;
            if deleted == 0 {
                SqlRuntime::execute(SqlExec::Tx(tx),
                    "DELETE FROM ps_intake_exec_runs WHERE id = {}", &[text(id)],
                ).await?;
            }
            Ok(true)
        })
    }).await
}
