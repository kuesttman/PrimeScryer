use scryer_application::intake::execution::undo::UndoItem;
pub(super) use scryer_application::intake::execution::undo::{UndoPage, UndoRequest, UndoScope};

use super::*;

const OPEN: &str = "state IN ('COPYING', 'QUEUED', 'RUNNING', 'PAUSED', 'RECONCILING')";
const CANDIDATE: &str =
    "e.original_sequence IS NULL AND substr(e.drive_file_id, 1, 8) <> ':folder:'
    AND e.state IN ('DRIVE_CONFIRMED', 'ARMED', 'SENT_UNPROVED', 'DIVERGED')";
const UNCERTAIN: &str = "EXISTS (SELECT 1 FROM ps_intake_exec_effects u
    WHERE u.run_id = e.run_id AND u.group_id = e.group_id
      AND u.state IN ('ARMED', 'SENT_UNPROVED', 'DIVERGED'))";

const ELIGIBLE: &str =
    "e.state = 'DRIVE_CONFIRMED' AND e.undone_by_run_id IS NULL AND e.proof IS NOT NULL";

fn can_undo(state: RunState) -> bool {
    matches!(
        state,
        RunState::Paused | RunState::Done | RunState::Partial | RunState::Cancelled
    )
}

pub(super) async fn active(exec: SqlExec<'_, '_>, original: &str) -> AppResult<bool> {
    Ok(SqlRuntime::fetch_optional(
        exec,
        &format!("SELECT 1 FROM ps_intake_exec_runs WHERE parent_run_id = {{}} AND {OPEN} LIMIT 1"),
        &[text(original)],
    )
    .await?
    .is_some())
}

pub(super) async fn preview(
    store: &IntakeStore,
    owner: &str,
    scope: &UndoScope,
    before: i64,
    limit: u32,
    count_files: bool,
) -> AppResult<UndoPage> {
    let row = original(store.datastore.read_exec(), owner, &scope.run_id).await?;
    let run = run(&row)?;
    let binding: Binding = deserialize(&row, "binding")?;
    let pending = active(store.datastore.read_exec(), &run.id).await?;
    let available = can_undo(run.state) && !binding.restored;
    let file_count = if !count_files {
        None
    } else if available && !pending {
        Some(eligible_count(&store.datastore, scope).await?)
    } else {
        Some(0)
    };
    let rows = candidates(
        store.datastore.read_exec(),
        scope,
        before,
        i64::from(limit),
        false,
    )
    .await?;
    let mut items = Vec::with_capacity(rows.len());
    for row in rows {
        let original = effect(&row)?;
        let archived = original.receipt.and_then(|receipt| receipt.after);
        let reason = if original.undone_by_run_id.is_some() {
            Some(refusal::UNDO_ALREADY_DONE)
        } else if row.i64("uncertain")? != 0 {
            Some(refusal::UNDO_GROUP_UNCERTAIN)
        } else if pending {
            Some(refusal::UNDO_ALREADY_PENDING)
        } else if !available || archived.is_none() {
            Some(refusal::UNDO_NOT_AVAILABLE)
        } else {
            None
        };
        items.push(UndoItem {
            sequence: original.sequence,
            group_id: original.group_id,
            origin: original.intent.snapshot.before,
            archived,
            reason: reason.map(str::to_owned),
            undone_by_run_id: original.undone_by_run_id,
        });
    }
    Ok(UndoPage {
        run,
        binding,
        items,
        file_count,
    })
}

async fn original(exec: SqlExec<'_, '_>, owner: &str, id: &str) -> AppResult<SqlRow> {
    let row = SqlRuntime::fetch_optional(
        exec,
        &format!("SELECT {RUN}, r.binding {FROM_RUN} WHERE r.id = {{}} AND r.owner_id = {{}}"),
        &[text(id), text(owner)],
    )
    .await?
    .ok_or_else(|| refusal(refusal::EXEC_NOT_FOUND))?;
    if row.i64("undo_expired")? != 0 {
        return Err(refusal(refusal::UNDO_EXPIRED));
    }
    if row.opt_text("parent_run_id")?.is_some() {
        return Err(refusal(refusal::UNDO_NOT_AVAILABLE));
    }
    Ok(row)
}

pub(in super::super) fn eligible_count_sql(postgres: bool, grouped: bool) -> String {
    // For a group, SQLite can otherwise pick the inverse index and read the
    // entire run before filtering by group.
    let index = match (postgres, grouped) {
        (false, true) => "INDEXED BY ps_intake_exec_undo_group_page",
        (false, false) => "INDEXED BY ps_intake_exec_undo_page",
        (true, _) => "",
    };
    let mut sql = format!(
        "SELECT COUNT(*) AS total FROM ps_intake_exec_effects e {index}
         WHERE e.run_id = {{}} AND {CANDIDATE} AND {ELIGIBLE} AND NOT {UNCERTAIN}"
    );
    if grouped {
        sql.push_str(" AND e.group_id = {}");
    }
    sql
}

async fn eligible_count(datastore: &StoreDatastore, scope: &UndoScope) -> AppResult<i64> {
    let sql = eligible_count_sql(
        matches!(datastore, StoreDatastore::Postgres { .. }),
        scope.group_id.is_some(),
    );
    let mut args = vec![text(&scope.run_id)];
    if let Some(group) = &scope.group_id {
        args.push(text(group));
    }
    SqlRuntime::fetch_optional(datastore.read_exec(), &sql, &args)
        .await?
        .map_or(Ok(0), |row| row.i64("total"))
}

async fn candidates(
    exec: SqlExec<'_, '_>,
    scope: &UndoScope,
    before: i64,
    limit: i64,
    eligible_only: bool,
) -> AppResult<Vec<SqlRow>> {
    let mut sql = format!(
        "SELECT {EFFECT}, CASE WHEN {UNCERTAIN} THEN 1 ELSE 0 END AS uncertain
        FROM ps_intake_exec_effects e WHERE e.run_id = {{}} AND e.sequence < {{}} AND {CANDIDATE}"
    );
    let mut args = vec![text(&scope.run_id), SqlArg::I64(before)];
    if let Some(group) = &scope.group_id {
        sql.push_str(" AND e.group_id = {}");
        args.push(text(group));
    }
    if eligible_only {
        sql.push_str(&format!(" AND {ELIGIBLE} AND NOT {UNCERTAIN}"));
    }
    sql.push_str(" ORDER BY e.sequence DESC LIMIT {}");
    args.push(SqlArg::I64(limit));
    SqlRuntime::fetch_all(exec, &sql, &args).await
}

pub(super) async fn confirm(
    store: &IntakeStore,
    owner: &str,
    libraries: &[String],
    request: &UndoRequest,
    now: DateTime<Utc>,
) -> AppResult<Run> {
    let (owner, libraries, request) = (owner.to_owned(), libraries.to_vec(), request.clone());
    SqlRuntime::run_in_transaction(&store.datastore, "confirm_intake_undo", move |tx| {
        let (owner, libraries, request) = (owner.clone(), libraries.clone(), request.clone());
        Box::pin(async move {
            lock(tx).await?;
            let prior = SqlRuntime::fetch_optional(SqlExec::Tx(tx), &format!(
                "SELECT {RUN}, r.request_body {FROM_RUN}
                 WHERE r.owner_id = {{}} AND r.request_id = {{}}"
            ), &[text(&owner), text(&request.request_id)]).await?;
            if let Some(row) = prior {
                let existing = run(&row)?;
                check_access(&libraries, &existing.library_ids)?;
                if row.opt_text("parent_run_id")?.as_deref() == Some(request.scope.run_id.as_str())
                    && decode_copy::<UndoRequest>(&row, "request_body")? == request
                {
                    return Ok(existing);
                }
                return Err(refusal(refusal::REQUEST_REUSED));
            }
            let row = original(SqlExec::Tx(tx), &owner, &request.scope.run_id).await?;
            let original = run(&row)?;
            check_access(&libraries, &original.library_ids)?;
            if original.version != request.expected_version {
                return Err(refusal(refusal::EXEC_VERSION_CHANGED));
            }
            if !can_undo(original.state) {
                return Err(refusal(refusal::UNDO_NOT_AVAILABLE));
            }
            if active(SqlExec::Tx(tx), &original.id).await? {
                return Err(refusal(refusal::UNDO_ALREADY_PENDING));
            }
            let original_binding: Binding = deserialize(&row, "binding")?;
            if original_binding.restored {
                return Err(refusal(refusal::EXEC_RESTORED));
            }
            if candidates(SqlExec::Tx(tx), &request.scope, i64::MAX, 1, true).await?.is_empty() {
                return Err(refusal(refusal::UNDO_NOT_AVAILABLE));
            }
            super::super::super::store::lock(tx).await?;
            let connected = super::super::archive_scope::connected_drive(
                SqlExec::Tx(tx), &original_binding.source.drive_id,
            ).await?.ok_or_else(|| refusal(refusal::EXEC_REVIEW_STALE))?;
            original_binding.check_undo_drive(&connected)?;
            let scope = super::super::archive_scope::snapshot(SqlExec::Tx(tx), &connected).await?;
            let principal = connected.principal.clone();
            let context = original_binding.current_undo_context(connected, scope)?;
            let inventory = &context.inventory;
            let grant = write_revision(tx, &inventory.account_id, inventory.credential_revision)
                .await?.ok_or_else(|| refusal(refusal::EXEC_WRITE_GRANT_CHANGED))?;
            let binding = Binding {
                schedule: Default::default(),
                control_version: 0,
                account_id: inventory.account_id.clone(),
                credential_revision: inventory.credential_revision,
                source: inventory.source.clone(),
                context: Some(context),
                start: None,
                write_revision: Some(grant),
                restored: false,
                principal: Some(principal),
                undo_discard: Some(original_binding.undo_discard_path()?.to_owned()),
            };
            let id = uuid::Uuid::new_v4().to_string();
            let created_at = now.trunc_subsecs(3);
            let created = tx_time(tx, created_at);
            SqlRuntime::execute(SqlExec::Tx(tx),
                "INSERT INTO ps_intake_exec_runs (id, owner_id, batch_id, parent_run_id, request_id,
                    request_body, library_ids, binding, state, created_at, next_run_at)
                 VALUES ({}, {}, {}, {}, {}, {}, {}, {}, 'COPYING', {}, {})",
                &[text(&id), text(owner), text(&original.batch_id), text(&original.id),
                  text(&request.request_id), serialize(&request)?, serialize(&original.library_ids)?,
                  serialize(&binding)?, created.clone(), created],
            ).await?;
            // Publishing a new inverse changes the preview even before it runs.
            bump_original(tx, &original.id).await?;
            Ok(Run { id, batch_id: original.batch_id, review_id: None, parent_run_id: Some(original.id), version: 1,
                state: RunState::Copying, effect_count: 0, undo_expired: false, reason: None, created_at,
                library_ids: original.library_ids })
        })
    }).await
}

pub(super) async fn copy_page(
    tx: &mut SqlTx<'_>,
    row: &SqlRow,
    mut run: Run,
    original_id: &str,
    now: DateTime<Utc>,
) -> AppResult<Run> {
    let request: UndoRequest = decode_copy(row, "request_body")?;
    let binding: Binding = decode_copy(row, "binding")?;
    if request.scope.run_id != original_id || binding.restored {
        return Err(refusal(refusal::EXEC_STATE));
    }
    let cursor = row.i64("cursor")?;
    let before = if cursor == 0 { i64::MAX } else { cursor };
    let rows = candidates(SqlExec::Tx(tx), &request.scope, before, PAGE, true).await?;
    let mut values = Vec::with_capacity(rows.len());
    let mut cursor = cursor;
    for row in &rows {
        let original = effect(row)?;
        cursor = original.sequence;
        let group = original.group_id.clone();
        let intent = inverse_intent(original)?;
        values.push(vec![
            text(&run.id),
            SqlArg::I64(run.effect_count + values.len() as i64 + 1),
            text(group),
            text(&binding.source.drive_id),
            text(&intent.snapshot.before.id),
            SqlArg::I64(cursor),
            text("PENDING"),
            serialize(&intent)?,
        ]);
    }
    run.effect_count += values.len() as i64;
    run.version += 1;
    SqlRuntime::execute_batch_insert(tx,
        "INSERT INTO ps_intake_exec_effects (run_id, sequence, group_id, drive_id, drive_file_id, original_sequence, state, intent)",
        8, values, "",
    ).await?;
    if rows.len() < PAGE as usize {
        run.state = RunState::Queued;
        cursor = 0;
    }
    let due = tx_time(tx, now);
    SqlRuntime::execute(SqlExec::Tx(tx),
        "UPDATE ps_intake_exec_runs SET state = {}, cursor = {}, effect_count = {}, next_run_at = {},
         attempts = 0, version = version + 1 WHERE id = {}",
        &[text(run.state.token()), SqlArg::I64(cursor), SqlArg::I64(run.effect_count), due, text(&run.id)],
    ).await?;
    Ok(run)
}

fn inverse_intent(original: Effect) -> AppResult<Intent> {
    let mut intent = original.intent;
    let after = original
        .receipt
        .and_then(|receipt| receipt.after)
        .ok_or_else(|| refusal(refusal::UNDO_EFFECT_CHANGED))?;
    let origin = std::mem::replace(&mut intent.snapshot.before, after);
    intent.snapshot.destination_path = Some(origin.path.clone());
    intent.snapshot.folders.clear();
    // The inverse returns the archived file by ID. It has no dependency on
    // the retained copy or on another group's reservations for that copy.
    intent.snapshot.survivor = None;
    intent.snapshot.proposed_survivor = None;
    intent.destination_key = None;
    intent.undo_destination = Some(origin);
    Ok(intent)
}

pub(super) async fn bump_original(tx: &mut SqlTx<'_>, original_id: &str) -> AppResult<()> {
    SqlRuntime::execute(
        SqlExec::Tx(tx),
        "UPDATE ps_intake_exec_runs SET version = version + 1 WHERE id = {}",
        &[text(original_id)],
    )
    .await?;
    Ok(())
}
