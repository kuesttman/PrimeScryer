use scryer_application::intake::execution::{
    Command,
    worker::{Next, Receipt},
};
use unicode_normalization::UnicodeNormalization;

use super::*;

const DISPATCH_PAGE: i64 = 8;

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
    let mut effects = if due <= now && state != RunState::Copying {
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
            let mut reason = None;
            let new_state = match (&request.command, run.state) {
                (Command::Start { request_id }, RunState::Approved) if !binding.restored => {
                    binding.start = Some((request_id.clone(), request.expected_version));
                    RunState::Queued
                }
                (Command::Pause, RunState::Queued | RunState::Running | RunState::Reconciling) => {
                    if current_effect_state(tx, &run.id, cursor).await?.is_some_and(EffectState::unresolved) {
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
                    let head = current_effect_state(tx, &run.id, cursor).await?;
                    if run.reason.as_deref() == Some(refusal::EXEC_CANCEL_REQUESTED) {
                        reason = Some(refusal::EXEC_CANCEL_REQUESTED);
                        RunState::Reconciling
                    } else if head.is_some_and(EffectState::unresolved)
                        && run.reason.as_deref() != Some(refusal::EXEC_RETRY_READY)
                    {
                        RunState::Reconciling
                    } else {
                        RunState::Queued
                    }
                }
                (Command::CloseDiverged, RunState::Paused)
                    if current_effect_state(tx, &run.id, cursor).await? == Some(EffectState::Diverged) =>
                {
                    release_current_claims(tx, &run.id, cursor).await?;
                    reason = Some(refusal::EXEC_EFFECT_DIVERGED);
                    closed_state(tx, &run.id, RunState::Cancelled).await?
                }
                (Command::Cancel, RunState::Copying) if parent.is_some() => RunState::Cancelled,
                (Command::Cancel, RunState::Approved | RunState::Queued | RunState::Running
                    | RunState::Paused | RunState::Reconciling) =>
                {
                    if current_effect_state(tx, &run.id, cursor).await?.is_some_and(EffectState::unresolved) {
                        reason = Some(refusal::EXEC_CANCEL_REQUESTED);
                        RunState::Reconciling
                    } else {
                        release_current_claims(tx, &run.id, cursor).await?;
                        closed_state(tx, &run.id, RunState::Cancelled).await?
                    }
                }
                (Command::Start { .. } | Command::Resume, _) if binding.restored => {
                    return Err(refusal(refusal::EXEC_RESTORED));
                }
                _ => return Err(refusal(refusal::EXEC_STATE)),
            };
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

async fn current_effect_state(
    tx: &mut SqlTx<'_>,
    id: &str,
    cursor: i64,
) -> AppResult<Option<EffectState>> {
    SqlRuntime::fetch_optional(SqlExec::Tx(tx),
        "SELECT state FROM ps_intake_exec_effects WHERE run_id = {} AND sequence > {} ORDER BY sequence LIMIT 1",
        &[text(id), SqlArg::I64(cursor)],
    ).await?.map(|row| EffectState::parse(&row.text("state")?)).transpose()
}

async fn release_current_claims(tx: &mut SqlTx<'_>, id: &str, cursor: i64) -> AppResult<()> {
    let keys = [text(id), SqlArg::I64(cursor), text(id)];
    SqlRuntime::execute(
        SqlExec::Tx(tx),
        "DELETE FROM ps_intake_exec_claims WHERE sequence = (
            SELECT sequence FROM ps_intake_exec_effects WHERE run_id = {} AND sequence > {}
            ORDER BY sequence LIMIT 1
         ) AND run_id = {}",
        &keys,
    )
    .await?;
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
struct Step {
    id: String,
    version: i64,
    cursor: i64,
    reason: Option<String>,
    due: DateTime<Utc>,
    effect: Option<(i64, EffectState, Option<Receipt>)>,
    reservations: Vec<(String, String, String)>,
    drive: String,
    survivor: Option<String>,
    original_sequence: Option<i64>,
}

pub(super) async fn checkpoint(
    store: &IntakeStore,
    work: &Work,
    change: Change,
) -> AppResult<bool> {
    let effect = work.effects.first();
    let survivor = effect
        .and_then(|effect| effect.intent.snapshot.survivor.as_ref())
        .map(|file| file.id.clone());
    let drive = &work.binding.source.drive_id;
    let step = Step {
        id: work.id.clone(),
        version: work.version,
        cursor: work.cursor,
        reason: work.reason.clone(),
        due: work.due,
        effect: effect.map(|effect| (effect.sequence, effect.state, effect.receipt.clone())),
        reservations: if matches!(change, Change::Prepare) {
            effect.map_or_else(Vec::new, |effect| reservation_keys(effect, drive))
        } else {
            vec![]
        },
        drive: drive.clone(),
        survivor,
        original_sequence: effect.and_then(|effect| effect.original_sequence),
    };
    SqlRuntime::run_in_transaction(&store.datastore, "checkpoint_intake_dispatch", move |tx| {
        let (step, change) = (step.clone(), change.clone());
        Box::pin(async move { apply_checkpoint(tx, &step, change).await })
    })
    .await
}

fn reservation_keys(effect: &Effect, drive: &str) -> Vec<(String, String, String)> {
    let snapshot = &effect.intent.snapshot;
    let mut keys = vec![("FILE".into(), drive.into(), snapshot.before.id.clone())];
    if let Some(survivor) = &snapshot.survivor
        && survivor.id != snapshot.before.id
    {
        keys.push(("FILE".into(), drive.into(), survivor.id.clone()));
    }
    let destination = match &effect.intent.undo_destination {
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

async fn apply_checkpoint(tx: &mut SqlTx<'_>, step: &Step, change: Change) -> AppResult<bool> {
    lock(tx).await?;
    let Some(row) = SqlRuntime::fetch_optional(
        SqlExec::Tx(tx),
        "SELECT state, parent_run_id FROM ps_intake_exec_runs WHERE id = {} AND version = {}
            AND state IN ('QUEUED', 'RUNNING', 'RECONCILING')",
        &[text(&step.id), SqlArg::I64(step.version)],
    )
    .await?
    else {
        return Ok(false);
    };
    let run_state = row.text("state")?;
    let parent = row.opt_text("parent_run_id")?;
    let Some((sequence, previous, prior_receipt)) = &step.effect else {
        if let Change::Close(now) = change
            && run_state != "RECONCILING"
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
        return Err(refusal(refusal::EXEC_STATE));
    };
    let key = [text(&step.id), SqlArg::I64(*sequence)];
    // The version CAS is sufficient here: every effect and claim checkpoint
    // advances the version in the same transaction under the intake lock.
    match change {
        Change::Prepare if matches!(previous, EffectState::Pending | EffectState::NotApplied) => {
            if !reserve(tx, step, *sequence).await? {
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
            write_effect(
                tx,
                &key,
                EffectState::Prepared,
                None,
                prior_receipt.as_ref(),
            )
            .await?;
            update_run(tx, step, RunState::Running, None, Some(step.due), None).await?;
        }
        Change::Defer { reason, due }
            if *previous == EffectState::Prepared
                && matches!(run_state.as_str(), "RUNNING" | "QUEUED") =>
        {
            let next = tx_time(tx, due);
            SqlRuntime::execute(SqlExec::Tx(tx),
                "UPDATE ps_intake_exec_runs SET state = 'RUNNING', reason_code = {}, next_run_at = {},
                    attempts = CASE WHEN attempts < 7 THEN attempts + 1 ELSE attempts END,
                    version = version + 1 WHERE id = {}",
                &[text(reason), next, text(&step.id)],
            ).await?;
        }
        Change::Arm(receipt)
            if *previous == EffectState::Prepared
                || (*previous == EffectState::SentUnproved
                    && run_state == "QUEUED"
                    && prior_receipt.as_ref().is_some_and(|prior| {
                        receipt.armed_at >= prior.armed_at + TimeDelta::minutes(10)
                    })) =>
        {
            if let (Some(parent), Some(sequence)) = (&parent, step.original_sequence) {
                let proven = SqlRuntime::fetch_optional(
                    SqlExec::Tx(tx),
                    "SELECT 1 FROM ps_intake_exec_effects WHERE run_id = {} AND sequence = {}
                     AND state = 'DRIVE_CONFIRMED' AND undone_by_run_id IS NULL",
                    &[text(parent), SqlArg::I64(sequence)],
                )
                .await?;
                if proven.is_none() {
                    return Err(refusal(refusal::UNDO_ALREADY_DONE));
                }
            }
            let count = SqlRuntime::fetch_optional(SqlExec::Tx(tx),
                "SELECT resource_key FROM ps_intake_exec_claims WHERE run_id = {} AND sequence = {} LIMIT 1",
                &key,
            ).await?;
            if count.is_none() {
                return Err(refusal(refusal::EXEC_ITEM_BUSY));
            }
            write_effect(tx, &key, EffectState::Armed, None, Some(&receipt)).await?;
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
        Change::Record {
            state,
            reason,
            receipt,
            next,
        } => {
            if state == EffectState::Skipped
                && (*previous != EffectState::Prepared || !matches!(next, Next::Advance(_)))
            {
                return Ok(false);
            }
            let cancelling = step.reason.as_deref() == Some(refusal::EXEC_CANCEL_REQUESTED);
            if let Next::Cancel(now) = next
                && (!cancelling
                    || state != EffectState::NotApplied
                    || !matches!(previous, EffectState::Armed | EffectState::SentUnproved)
                    || !prior_receipt
                        .as_ref()
                        .is_some_and(|prior| now >= prior.armed_at + TimeDelta::minutes(10)))
            {
                return Ok(false);
            }
            write_effect(tx, &key, state, reason, receipt.as_ref()).await?;
            if state == EffectState::DriveConfirmed
                && let (Some(parent), Some(sequence)) = (&parent, step.original_sequence)
            {
                mark_undone(tx, parent, sequence, &step.id).await?;
            }
            if !state.unresolved() {
                SqlRuntime::execute(
                    SqlExec::Tx(tx),
                    "DELETE FROM ps_intake_exec_claims WHERE run_id = {} AND sequence = {}",
                    &key,
                )
                .await?;
            }
            let (state, reason, due, closed) = match next {
                Next::Advance(now) => (RunState::Running, None, Some(now), None),
                Next::Reconcile(now) => (RunState::Reconciling, reason, Some(now), None),
                Next::Pause => (RunState::Paused, reason, None, None),
                Next::Stop(now) => (RunState::Partial, reason, None, Some(now)),
                Next::Cancel(now) => (
                    closed_state(tx, &step.id, RunState::Cancelled).await?,
                    reason,
                    None,
                    Some(now),
                ),
            };
            let reason = if cancelling && !state.is_closed() {
                Some(refusal::EXEC_CANCEL_REQUESTED)
            } else if state == RunState::Reconciling
                && step.reason.as_deref() == Some(refusal::EXEC_PAUSE_REQUESTED)
            {
                Some(refusal::EXEC_PAUSE_REQUESTED)
            } else {
                reason
            };
            let mut updated = step.clone();
            if matches!(next, Next::Advance(_)) {
                updated.cursor = *sequence;
            }
            update_run(tx, &updated, state, reason, due, closed).await?;
            if let Some(parent) = parent.filter(|_| state.is_closed()) {
                super::undo::bump_original(tx, &parent).await?;
            }
        }
        _ => return Ok(false),
    }
    Ok(true)
}

async fn mark_undone(tx: &mut SqlTx<'_>, parent: &str, sequence: i64, undo: &str) -> AppResult<()> {
    let original = SqlRuntime::fetch_optional(
        SqlExec::Tx(tx),
        "SELECT undone_by_run_id FROM ps_intake_exec_effects WHERE run_id = {} AND sequence = {}
         AND state = 'DRIVE_CONFIRMED'",
        &[text(parent), SqlArg::I64(sequence)],
    )
    .await?
    .ok_or_else(|| refusal(refusal::UNDO_EFFECT_CHANGED))?;
    if let Some(previous) = original.opt_text("undone_by_run_id")? {
        return if previous == undo {
            Ok(())
        } else {
            Err(refusal(refusal::UNDO_ALREADY_DONE))
        };
    }
    SqlRuntime::execute(SqlExec::Tx(tx),
        "UPDATE ps_intake_exec_effects SET undone_by_run_id = {} WHERE run_id = {} AND sequence = {}",
        &[text(undo), text(parent), SqlArg::I64(sequence)],
    ).await?;
    super::undo::bump_original(tx, parent).await
}

async fn reserve(tx: &mut SqlTx<'_>, step: &Step, sequence: i64) -> AppResult<bool> {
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
            return Ok(false);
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
    let conflict = SqlRuntime::fetch_optional(
        SqlExec::Tx(tx),
        &format!(
            "SELECT resource_key FROM ps_intake_exec_claims
                  WHERE (kind, scope_key, resource_key) IN ({keys}) LIMIT 1"
        ),
        &parameters,
    )
    .await?;
    if conflict.is_some() {
        return Ok(false);
    }
    SqlRuntime::execute_batch_insert(
        tx,
        "INSERT INTO ps_intake_exec_claims (kind, scope_key, resource_key, run_id, sequence)",
        5,
        values,
        "",
    )
    .await?;
    Ok(true)
}

async fn write_effect(
    tx: &mut SqlTx<'_>,
    key: &[SqlArg; 2],
    state: EffectState,
    reason: Option<&str>,
    receipt: Option<&Receipt>,
) -> AppResult<()> {
    let proof = receipt
        .map(serialize)
        .transpose()?
        .unwrap_or(SqlArg::OptText(None));
    SqlRuntime::execute(
        SqlExec::Tx(tx),
        "UPDATE ps_intake_exec_effects SET state = {}, reason_code = {}, proof = {}
         WHERE run_id = {} AND sequence = {}",
        &[
            text(state.token()),
            optional_text(reason),
            proof,
            key[0].clone(),
            key[1].clone(),
        ],
    )
    .await?;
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
    SqlRuntime::execute(SqlExec::Tx(tx),
        "UPDATE ps_intake_exec_runs SET state = {}, reason_code = {}, next_run_at = {},
            closed_at = {}, cursor = {}, attempts = CASE WHEN {} = 'RECONCILING' THEN attempts + 1 ELSE 0 END,
            version = version + 1 WHERE id = {}",
        &[text(state.token()), optional_text(reason), due, closed, SqlArg::I64(step.cursor),
            text(state.token()), text(&step.id)],
    ).await?;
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
