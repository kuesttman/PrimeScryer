mod dispatch;
mod folders;
mod undo;
#[cfg(test)]
pub(super) use undo::eligible_count_sql;

use std::collections::HashMap;

use chrono::{SubsecRound, TimeDelta};
use scryer_application::intake::execution::worker::{Binding, Change, Work};
use scryer_application::intake::execution::{
    Approval, Control, Effect, EffectState, Intent, Locations, Mode, Progress, Repository, Run,
    RunState, approval_event, check_access,
};
use scryer_application::intake::execution_review::State;

use super::execution_review::{check_binding, get_row, retry_delay_seconds};
use super::*;
use crate::workflow::stores::append_domain_event_tx;

const RUN: &str = "r.id, r.batch_id, r.review_id, r.parent_run_id, r.library_ids, r.effect_count, r.reason_code, r.undo_expired,
    r.created_at, r.version, CASE WHEN r.state = 'COPYING' AND r.parent_run_id IS NULL AND NOT EXISTS (
        SELECT 1 FROM ps_intake_exec_reviews v WHERE v.id = r.review_id AND v.state = 'SEALED'
    ) THEN 'INTERRUPTED' ELSE r.state END AS status";
const FROM_RUN: &str = "FROM ps_intake_exec_runs r";
const COPY_ROW: &str = "r.owner_id, r.cursor, r.binding, r.request_body";
const EFFECT: &str =
    "sequence, group_id, state, intent, proof, reason_code, original_sequence, undone_by_run_id";
const ARCHIVE: &str = "i.action = 'ARCHIVE_IDENTICAL' AND i.reason_code IS NULL";
const PAGE: i64 = INVENTORY_PAGE as i64;
const REQUEST_GRACE: TimeDelta = TimeDelta::seconds(30);
const INTERRUPT_COPY: &str =
    "UPDATE ps_intake_exec_runs SET state = 'INTERRUPTED', reason_code = {},
    closed_at = {}, next_run_at = NULL, version = version + 1
    WHERE id = {} AND version = {} AND state = 'COPYING'";

pub(super) struct CopyWork {
    id: String,
    version: i64,
    attempts: i64,
    pub(super) due: DateTime<Utc>,
}

pub(super) fn progress_sql(
    postgres: bool,
    ids: usize,
    with_bytes: bool,
    with_file_counts: bool,
) -> String {
    let binds = vec!["{}"; ids].join(", ");
    let file = "substr(drive_file_id, 1, 8) <> ':folder:'";
    let files = if with_file_counts {
        format!("COUNT(CASE WHEN {file} THEN 1 END)")
    } else {
        "CAST(NULL AS BIGINT)".into()
    };
    let bytes = if with_bytes {
        let size = if postgres {
            "CAST(CAST(intent AS JSONB) -> 'snapshot' -> 'before' ->> 'size' AS BIGINT)"
        } else {
            "CAST(json_extract(intent, '$.snapshot.before.size') AS BIGINT)"
        };
        format!(
            "CASE WHEN COUNT(CASE WHEN {file} THEN 1 END)
            = COUNT(CASE WHEN {file} THEN {size} END)
            THEN CAST(COALESCE(SUM(CASE WHEN {file} THEN {size} END), 0) AS BIGINT) END"
        )
    } else {
        "CAST(NULL AS BIGINT)".into()
    };
    format!(
        "SELECT grouped.run_id, grouped.state, grouped.total, grouped.files, grouped.bytes
        FROM (
            SELECT run_id, state, COUNT(*) AS total, {files} AS files, {bytes} AS bytes
            FROM ps_intake_exec_effects
            WHERE run_id IN ({binds})
            GROUP BY run_id, state ORDER BY run_id, state
        ) AS grouped
        JOIN ps_intake_exec_runs r ON r.id = grouped.run_id AND r.undo_expired = 0"
    )
}

pub(super) fn locations_sql(
    postgres: bool,
    ids: usize,
    with_source: bool,
    with_discard: bool,
) -> String {
    let binds = vec!["{}"; ids].join(", ");
    let (source, join) = if with_source {
        let (drive_id, folder_id, folder_name, folder_path) = if postgres {
            (
                "CAST(b.snapshot AS JSONB) -> 'source' ->> 'drive_id'",
                "CAST(b.snapshot AS JSONB) -> 'source' ->> 'folder_id'",
                "CAST(b.snapshot AS JSONB) -> 'source' ->> 'folder_name'",
                "CAST(b.snapshot AS JSONB) -> 'source' ->> 'folder_path'",
            )
        } else {
            (
                "json_extract(b.snapshot, '$.source.drive_id')",
                "json_extract(b.snapshot, '$.source.folder_id')",
                "json_extract(b.snapshot, '$.source.folder_name')",
                "json_extract(b.snapshot, '$.source.folder_path')",
            )
        };
        (
            format!(
                "d.drive_name, {folder_name} AS folder_name,
                 CASE WHEN ({folder_id}) = ({drive_id}) THEN '' ELSE {folder_path} END AS folder_path"
            ),
            format!(
                "LEFT JOIN ps_intake_batches b ON b.id = r.batch_id AND b.owner_id = r.owner_id
                     LEFT JOIN ps_drive_roots d ON d.drive_id = {drive_id}"
            ),
        )
    } else {
        (
            "CAST(NULL AS TEXT) AS drive_name, CAST(NULL AS TEXT) AS folder_name,
             CAST(NULL AS TEXT) AS folder_path"
                .into(),
            String::new(),
        )
    };
    let discard = match (with_discard, postgres) {
        (true, true) => {
            "CAST(NULLIF(r.binding, '') AS JSONB) -> 'context' -> 'archive_scope' -> 'discard' ->> 'path'"
        }
        (true, false) => {
            "json_extract(NULLIF(r.binding, ''), '$.context.archive_scope.discard.path')"
        }
        (false, _) => "CAST(NULL AS TEXT)",
    };
    format!(
        "SELECT r.id, {source}, {discard} AS discard_path
         {FROM_RUN} {join} WHERE r.id IN ({binds})"
    )
}

struct CopySchedule {
    now: DateTime<Utc>,
    next_run_at: DateTime<Utc>,
}

impl CopySchedule {
    fn for_request(now: DateTime<Utc>) -> Self {
        Self {
            now,
            next_run_at: now + REQUEST_GRACE,
        }
    }
}

fn decode_copy<T: serde::de::DeserializeOwned>(row: &SqlRow, column: &str) -> AppResult<T> {
    deserialize(row, column).map_err(|_| refusal(refusal::EXEC_REVIEW_FAILED))
}

async fn write_revision(
    tx: &mut SqlTx<'_>,
    account: &str,
    credential_revision: i64,
) -> AppResult<Option<i64>> {
    SqlRuntime::fetch_optional(
        SqlExec::Tx(tx),
        "SELECT revision FROM ps_drive_write_access
         WHERE account_id = {} AND credential_revision = {}",
        &[text(account), SqlArg::I64(credential_revision)],
    )
    .await?
    .map(|row| row.i64("revision"))
    .transpose()
}

fn run(row: &SqlRow) -> AppResult<Run> {
    let state = match row.text("status")?.as_str() {
        "COPYING" => RunState::Copying,
        "APPROVED" => RunState::Approved,
        // Restores keep the journal, while the temporary review is reset.
        "INTERRUPTED" => RunState::Interrupted,
        "QUEUED" => RunState::Queued,
        "RUNNING" => RunState::Running,
        "PAUSED" => RunState::Paused,
        "RECONCILING" => RunState::Reconciling,
        "DONE" => RunState::Done,
        "PARTIAL" => RunState::Partial,
        "FAILED" => RunState::Failed,
        "CANCELLED" => RunState::Cancelled,
        _ => {
            return Err(AppError::Repository(
                "invalid intake execution state".into(),
            ));
        }
    };
    Ok(Run {
        id: row.text("id")?,
        batch_id: row.text("batch_id")?,
        review_id: row.opt_text("review_id")?,
        parent_run_id: row.opt_text("parent_run_id")?,
        state,
        version: row.i64("version")?,
        effect_count: row.i64("effect_count")?,
        undo_expired: row.i64("undo_expired")? != 0,
        reason: row.opt_text("reason_code")?.or_else(|| {
            (state == RunState::Interrupted).then(|| refusal::EXEC_REVIEW_NOT_FOUND.into())
        }),
        created_at: row.timestamp("created_at")?,
        library_ids: deserialize(row, "library_ids")?,
    })
}

async fn check_nonempty(tx: &mut SqlTx<'_>, approval: &Approval) -> AppResult<()> {
    let selection = if approval.mode == Mode::Selected {
        "AND g.selected = 1"
    } else {
        ""
    };
    let found = SqlRuntime::fetch_optional(
        SqlExec::Tx(tx),
        &format!(
            "SELECT 1 FROM ps_intake_exec_groups g
                  WHERE g.review_id = {{}} AND g.blocked = 0 AND g.has_action = 1 {selection}
                  AND EXISTS (SELECT 1 FROM ps_intake_exec_items i
                      WHERE i.review_id = g.review_id AND i.group_id = g.group_id AND {ARCHIVE})
                  LIMIT 1"
        ),
        &[text(&approval.preview_id)],
    )
    .await?;
    if found.is_none() {
        return Err(refusal(refusal::EXEC_EMPTY_SELECTION));
    }
    Ok(())
}

async fn materialize_page(
    tx: &mut SqlTx<'_>,
    mut run: Run,
    binding: &Binding,
    approval: &Approval,
    previous: i64,
    owner: &str,
    schedule: CopySchedule,
) -> AppResult<Run> {
    let rows = SqlRuntime::fetch_all(
        SqlExec::Tx(tx),
        &format!("SELECT i.sequence,
                  CASE WHEN g.blocked = 0 AND g.has_action = 1 AND ({{}} = 0 OR g.selected = 1)
                       THEN g.group_id ELSE NULL END AS chosen_group,
                  g.source_version, i.snapshot, i.destination_key
                  FROM (
                      SELECT review_id, sequence, group_id, snapshot, destination_key
                      FROM ps_intake_exec_items i WHERE review_id = {{}} AND sequence > {{}} AND {ARCHIVE}
                      ORDER BY sequence LIMIT {{}}
                  ) i JOIN ps_intake_exec_groups g
                    ON g.review_id = i.review_id AND g.group_id = i.group_id ORDER BY i.sequence"),
        &[SqlArg::I64(i64::from(approval.mode == Mode::Selected)), text(&approval.preview_id),
            SqlArg::I64(previous), SqlArg::I64(PAGE)],
    ).await?;
    let mut cursor = previous;
    let mut chosen = Vec::with_capacity(rows.len());
    for item in &rows {
        cursor = item.i64("sequence")?;
        let Some(group) = item.opt_text("chosen_group")? else {
            continue;
        };
        let intent = Intent {
            group_version: item.i64("source_version")?,
            snapshot: decode_copy(item, "snapshot")?,
            destination_key: item.opt_text("destination_key")?,
            create_folder: false,
            undo_destination: None,
        };
        chosen.push((group, intent));
    }
    let values = folders::prepare_page(tx, &run, &binding.source.drive_id, chosen).await?;
    run.effect_count += values.len() as i64;
    run.version += 1;
    SqlRuntime::execute_batch_insert(
        tx,
        "INSERT INTO ps_intake_exec_effects (run_id, sequence, group_id, drive_id, drive_file_id, state, intent)",
        7, values, "",
    ).await?;
    let (state, next_run_at) = if rows.len() < PAGE as usize {
        run.state = RunState::Approved;
        append_domain_event_tx(tx, approval_event(owner, &run, schedule.now)?).await?;
        ("APPROVED", SqlArg::OptTimestamp(None))
    } else {
        ("COPYING", tx_time(tx, schedule.next_run_at))
    };
    SqlRuntime::execute(
        SqlExec::Tx(tx),
        "UPDATE ps_intake_exec_runs SET state = {}, cursor = {}, effect_count = {}, next_run_at = {},
            attempts = 0, version = version + 1 WHERE id = {}",
        &[
            text(state),
            SqlArg::I64(cursor),
            SqlArg::I64(run.effect_count),
            next_run_at,
            text(&run.id),
        ],
    )
    .await?;
    Ok(run)
}

async fn copy_checkpoint(
    tx: &mut SqlTx<'_>,
    row: &SqlRow,
    run: Run,
    schedule: CopySchedule,
) -> AppResult<Run> {
    if let Some(original) = row.opt_text("parent_run_id")? {
        return undo::copy_page(tx, row, run, &original, schedule.now).await;
    }
    let binding: Binding = decode_copy(row, "binding")?;
    let approval: Approval = decode_copy(row, "request_body")?;
    let owner = row.text("owner_id")?;
    materialize_page(
        tx,
        run,
        &binding,
        &approval,
        row.i64("cursor")?,
        &owner,
        schedule,
    )
    .await
}

impl IntakeStore {
    pub(super) async fn next_copy(&self, now: DateTime<Utc>) -> AppResult<Option<CopyWork>> {
        let Some(mut row) = SqlRuntime::fetch_optional(
            self.datastore.read_exec(),
            "SELECT id, version, attempts, next_run_at FROM ps_intake_exec_runs WHERE state = 'COPYING' AND parent_run_id IS NULL
             ORDER BY next_run_at NULLS LAST, id LIMIT 1",
            &[],
        )
        .await?
        else {
            return Ok(None);
        };
        let mut due = row.opt_timestamp("next_run_at")?.unwrap_or(now);
        // Runs committed before scheduling was introduced have no deadline.
        if due > now
            && let Some(legacy) = SqlRuntime::fetch_optional(
                self.datastore.read_exec(),
                "SELECT id, version, attempts FROM ps_intake_exec_runs
                 WHERE state = 'COPYING' AND parent_run_id IS NULL AND next_run_at IS NULL
                 ORDER BY next_run_at NULLS LAST, id LIMIT 1",
                &[],
            )
            .await?
        {
            row = legacy;
            due = now;
        }
        Ok(Some(CopyWork {
            id: row.text("id")?,
            version: row.i64("version")?,
            attempts: row.i64("attempts")?,
            due,
        }))
    }

    pub(super) async fn resume_copy(&self, now: DateTime<Utc>) -> AppResult<bool> {
        let Some(work) = self.next_copy(now).await? else {
            return Ok(false);
        };
        if work.due > now {
            return Ok(false);
        }
        let args = [text(&work.id), SqlArg::I64(work.version)];
        let result =
            SqlRuntime::run_in_transaction(&self.datastore, "resume_intake_approval", |tx| {
                let args = args.clone();
                Box::pin(async move {
                    lock(tx).await?;
                    // The request may have advanced or finished the run since the due read.
                    let Some(row) = SqlRuntime::fetch_optional(
                        SqlExec::Tx(tx),
                        &format!(
                            "SELECT {RUN}, {COPY_ROW} {FROM_RUN}
                             WHERE r.id = {{}} AND r.version = {{}} AND r.state = 'COPYING'"
                        ),
                        &args,
                    )
                    .await?
                    else {
                        return Ok(false);
                    };
                    let run = run(&row)?;
                    if run.state == RunState::Interrupted {
                        let closed = tx_time(tx, now);
                        SqlRuntime::execute(
                            SqlExec::Tx(tx),
                            INTERRUPT_COPY,
                            &[
                                text(refusal::EXEC_REVIEW_NOT_FOUND),
                                closed,
                                args[0].clone(),
                                args[1].clone(),
                            ],
                        )
                        .await?;
                    } else {
                        let schedule = CopySchedule {
                            now,
                            next_run_at: now,
                        };
                        copy_checkpoint(tx, &row, run, schedule).await?;
                    }
                    Ok(true)
                })
            })
            .await;
        match result {
            Ok(progressed) => Ok(progressed),
            // The page rolled back. Close that version in a separate transaction.
            Err(AppError::ValidationRefused {
                reason: refusal::EXEC_REVIEW_FAILED,
                ..
            }) => {
                let updated = SqlRuntime::execute_write(
                    &self.datastore,
                    "interrupt_intake_approval",
                    INTERRUPT_COPY,
                    vec![
                        text(refusal::EXEC_REVIEW_FAILED),
                        self.time(now),
                        text(work.id),
                        SqlArg::I64(work.version),
                    ],
                )
                .await?;
                Ok(updated > 0)
            }
            Err(error) => {
                tracing::warn!(execution_id = %work.id, %error, "intake approval checkpoint deferred");
                // A failed page rolls back. Delay that version only, in case the
                // request advanced it or the commit succeeded despite the error.
                let attempts = work.attempts.saturating_add(1);
                let delay = TimeDelta::seconds(retry_delay_seconds(attempts));
                let updated = SqlRuntime::execute_write(
                    &self.datastore,
                    "defer_intake_approval",
                    "UPDATE ps_intake_exec_runs SET next_run_at = {}, attempts = {}, version = version + 1
                        WHERE id = {} AND version = {} AND state = 'COPYING'",
                    vec![
                        self.time(now + delay),
                        SqlArg::I64(attempts),
                        text(work.id),
                        SqlArg::I64(work.version),
                    ],
                )
                .await?;
                Ok(updated > 0)
            }
        }
    }
}

#[async_trait]
impl Repository for IntakeStore {
    async fn control(
        &self,
        owner: &str,
        libraries: &[String],
        request: &Control,
        now: DateTime<Utc>,
    ) -> AppResult<Run> {
        dispatch::control(self, owner, libraries, request, now).await
    }

    async fn next_dispatch(&self, now: DateTime<Utc>) -> AppResult<Option<Work>> {
        dispatch::next(self, now).await
    }

    async fn checkpoint(
        &self,
        work: &Work,
        effect: Option<&Effect>,
        change: Change,
    ) -> AppResult<bool> {
        dispatch::checkpoint(self, work, vec![(effect, change)]).await
    }

    async fn record_page(&self, work: &Work, observations: Vec<(i64, Change)>) -> AppResult<bool> {
        let effects: HashMap<_, _> = work.effects.iter().map(|e| (e.sequence, e)).collect();
        let mut records = Vec::with_capacity(observations.len());
        for (sequence, change) in observations {
            let Some(&effect) = effects.get(&sequence) else {
                return Ok(false);
            };
            if !matches!(change, Change::Record { .. } | Change::Defer { .. }) {
                return Ok(false);
            }
            records.push((Some(effect), change));
        }
        dispatch::checkpoint(self, work, records).await
    }

    async fn prune_journal_chunk(&self, older_than: DateTime<Utc>) -> AppResult<bool> {
        dispatch::prune(self, older_than).await
    }

    async fn seal(
        &self,
        owner: &str,
        approval: &Approval,
        allowed_libraries: &[String],
        now: DateTime<Utc>,
    ) -> AppResult<Run> {
        let (owner, approval, libraries) = (
            owner.to_owned(),
            approval.clone(),
            allowed_libraries.to_vec(),
        );
        SqlRuntime::run_in_transaction(&self.datastore, "seal_intake_execution", move |tx| {
            let (owner, approval, libraries) = (owner.clone(), approval.clone(), libraries.clone());
            Box::pin(async move {
                // The intake lock also serializes correction, selection, expiry and restart.
                lock(tx).await?;
                if let Some(row) = SqlRuntime::fetch_optional(
                    SqlExec::Tx(tx),
                    &format!("SELECT {RUN}, r.request_body {FROM_RUN} WHERE r.owner_id = {{}} AND r.request_id = {{}}"),
                    &[text(&owner), text(&approval.request_id)],
                ).await? {
                    let run = run(&row)?;
                    check_access(&libraries, &run.library_ids)?;
                    if row.opt_text("parent_run_id")?.is_some()
                        || decode_copy::<Approval>(&row, "request_body")? != approval {
                        return Err(refusal(refusal::REQUEST_REUSED));
                    }
                    if run.state == RunState::Copying {
                        let due = tx_time(tx, now + REQUEST_GRACE);
                        SqlRuntime::execute(
                            SqlExec::Tx(tx),
                            "UPDATE ps_intake_exec_runs SET next_run_at = {}, version = version + 1
                                WHERE id = {} AND (next_run_at IS NULL OR next_run_at < {})",
                            &[due.clone(), text(&run.id), due],
                        ).await?;
                    }
                    return Ok(run);
                }
                if let Some(row) = SqlRuntime::fetch_optional(
                    SqlExec::Tx(tx),
                    "SELECT id, library_ids, state, reason_code FROM ps_intake_exec_runs
                     WHERE review_id = {} AND owner_id = {}",
                    &[text(&approval.preview_id), text(&owner)],
                ).await? {
                    check_access(&libraries, &deserialize::<Vec<String>>(&row, "library_ids")?)?;
                    if row.text("state")? == "INTERRUPTED" {
                        let reason = match row.opt_text("reason_code")?.as_deref() {
                            Some(refusal::EXEC_REVIEW_FAILED) => refusal::EXEC_REVIEW_FAILED,
                            _ => refusal::EXEC_REVIEW_NOT_FOUND,
                        };
                        return Err(refusal(reason));
                    }
                    return Err(refusal::execution_already_approved(row.text("id")?));
                }

                super::super::store::lock(tx).await?;
                let at = tx_time(tx, now);
                let mut work = get_row(SqlExec::Tx(tx), &approval.preview_id, &owner, at).await?;
                check_binding(SqlExec::Tx(tx), &mut work).await?;
                let (review, context) = (work.review, work.context);
                match review.state {
                    State::Ready => {}
                    State::Stale => return Err(refusal(refusal::EXEC_REVIEW_STALE)),
                    _ => return Err(refusal(refusal::EXEC_REVIEW_STATE)),
                }
                if review.plan_version != approval.expected_plan_version {
                    return Err(refusal(refusal::PLAN_VERSION));
                }
                if review.selection_version != approval.expected_selection_version {
                    return Err(refusal(refusal::EXEC_SELECTION_STALE));
                }
                let context = context.ok_or_else(|| refusal(refusal::EXEC_REVIEW_FAILED))?;
                if context.archive_scope.as_ref().is_some_and(|scope| scope.sparse_reproof_required) {
                    return Err(refusal(refusal::EXEC_ROOT_BINDING_REQUIRED));
                }
                let mut library_ids: Vec<_> = context.routes.iter()
                    .map(|route| route.selection.library_id.clone()).collect();
                library_ids.sort_unstable();
                library_ids.dedup();
                check_access(&libraries, &library_ids)?;
                check_nonempty(tx, &approval).await?;

                let write_revision = write_revision(
                    tx, &context.inventory.account_id, context.inventory.credential_revision,
                ).await?;
                let principal = super::archive_scope::connected_drive(
                    SqlExec::Tx(tx), &context.inventory.source.drive_id,
                ).await?.ok_or_else(|| refusal(refusal::EXEC_REVIEW_STALE))?.principal;
                let binding = Binding {
                    schedule: Default::default(),
                    control_version: 0,
                    account_id: context.inventory.account_id.clone(),
                    credential_revision: context.inventory.credential_revision,
                    source: context.inventory.source.clone(),
                    context: Some(context),
                    write_revision,
                    start: None,
                    restored: false,
                    principal: Some(principal),
                    undo_discard: None,
                };
                let id = uuid::Uuid::new_v4().to_string();
                let created_at = now.trunc_subsecs(3);
                let created = tx_time(tx, created_at);
                SqlRuntime::execute(
                    SqlExec::Tx(tx),
                    "UPDATE ps_intake_exec_reviews SET state = 'SEALED' WHERE id = {}",
                    &[text(&review.id)],
                ).await?;
                SqlRuntime::execute(
                    SqlExec::Tx(tx),
                    "INSERT INTO ps_intake_exec_runs (id, owner_id, batch_id, review_id, request_id,
                        request_body, library_ids, binding, state, created_at)
                     VALUES ({}, {}, {}, {}, {}, {}, {}, {}, 'COPYING', {})",
                    &[text(&id), text(&owner), text(&review.batch), text(&review.id),
                        text(&approval.request_id), serialize(&approval)?, serialize(&library_ids)?,
                        serialize(&binding)?, created],
                ).await?;
                let run = Run {
                    id,
                    batch_id: review.batch,
                    review_id: Some(review.id),
                    parent_run_id: None,
                    state: RunState::Copying,
                    version: 1,
                    effect_count: 0,
                    undo_expired: false,
                    reason: None,
                    created_at,
                    library_ids,
                };
                // A short approval seals, copies and audits in this transaction.
                materialize_page(tx, run, &binding, &approval, 0, &owner, CopySchedule::for_request(now)).await
            })
        }).await
    }

    async fn copy_page(&self, owner: &str, id: &str, now: DateTime<Utc>) -> AppResult<Run> {
        let (owner, id) = (owner.to_owned(), id.to_owned());
        SqlRuntime::run_in_transaction(&self.datastore, "copy_intake_execution_page", move |tx| {
            let (owner, id) = (owner.clone(), id.clone());
            Box::pin(async move {
                lock(tx).await?;
                let row = SqlRuntime::fetch_optional(
                    SqlExec::Tx(tx),
                    &format!(
                        "SELECT {RUN}, {COPY_ROW} {FROM_RUN}
                              WHERE r.id = {{}} AND r.owner_id = {{}}"
                    ),
                    &[text(&id), text(&owner)],
                )
                .await?
                .ok_or_else(|| refusal(refusal::EXEC_NOT_FOUND))?;
                let run = run(&row)?;
                if run.state != RunState::Copying {
                    return Ok(run);
                }
                copy_checkpoint(tx, &row, run, CopySchedule::for_request(now)).await
            })
        })
        .await
    }

    async fn get(&self, owner: &str, id: &str) -> AppResult<Run> {
        let row = SqlRuntime::fetch_optional(
            self.datastore.read_exec(),
            &format!("SELECT {RUN} {FROM_RUN} WHERE r.id = {{}} AND r.owner_id = {{}}"),
            &[text(id), text(owner)],
        )
        .await?
        .ok_or_else(|| refusal(refusal::EXEC_NOT_FOUND))?;
        run(&row)
    }

    async fn history(
        &self,
        owner: &str,
        libraries: &[String],
        after: Option<&str>,
        limit: u32,
    ) -> AppResult<Vec<Run>> {
        let mut sql = format!("SELECT {RUN} {FROM_RUN} WHERE r.owner_id = {{}}");
        let mut args = vec![text(owner)];
        if let Some(id) = after {
            let anchor = SqlRuntime::fetch_optional(
                self.datastore.read_exec(),
                "SELECT created_at FROM ps_intake_exec_runs WHERE id = {} AND owner_id = {}",
                &[text(id), text(owner)],
            )
            .await?
            .ok_or_else(|| refusal(refusal::CURSOR_INVALID))?;
            sql.push_str(" AND (r.created_at, r.id) < ({}, {})");
            args.extend([self.time(anchor.timestamp("created_at")?), text(id)]);
        }
        let (required, allowed) = match self.datastore {
            StoreDatastore::Sqlite { .. } => ("json_each(r.library_ids)", "json_each({})"),
            StoreDatastore::Postgres { .. } => (
                "jsonb_array_elements_text(CAST(r.library_ids AS jsonb))",
                "jsonb_array_elements_text(CAST({} AS jsonb))",
            ),
        };
        sql.push_str(&format!(
            " AND NOT EXISTS (SELECT 1 FROM {required} need
            WHERE need.value NOT IN (SELECT value FROM {allowed}))
            ORDER BY r.created_at DESC, r.id DESC LIMIT {{}}"
        ));
        args.extend([serialize(&libraries)?, SqlArg::I64(i64::from(limit))]);
        SqlRuntime::fetch_all(self.datastore.read_exec(), &sql, &args)
            .await?
            .iter()
            .map(run)
            .collect()
    }

    async fn progress(
        &self,
        ids: &[&str],
        with_bytes: bool,
        with_file_counts: bool,
    ) -> AppResult<HashMap<String, Progress>> {
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        let sql = progress_sql(
            matches!(self.datastore, StoreDatastore::Postgres { .. }),
            ids.len(),
            with_bytes,
            with_file_counts,
        );
        let args = ids.iter().map(|id| text(*id)).collect::<Vec<_>>();
        let rows = SqlRuntime::fetch_all(self.datastore.read_exec(), &sql, &args).await?;
        let mut results = HashMap::new();
        for row in rows {
            let progress = results
                .entry(row.text("run_id")?)
                .or_insert_with(|| Progress {
                    counts: Vec::new(),
                    total_file_count: with_file_counts.then_some(0),
                    confirmed_file_count: with_file_counts.then_some(0),
                    total_bytes: with_bytes.then_some(0),
                    confirmed_bytes: with_bytes.then_some(0),
                });
            let state = EffectState::parse(&row.text("state")?)?;
            let bytes = row.opt_i64("bytes")?;
            let files = row.opt_i64("files")?;
            progress.total_file_count = progress
                .total_file_count
                .zip(files)
                .map(|(total, files)| total + files);
            progress.counts.push((state, row.i64("total")?));
            progress.total_bytes = progress
                .total_bytes
                .zip(bytes)
                .and_then(|(total, bytes)| total.checked_add(bytes));
            if state == EffectState::DriveConfirmed {
                progress.confirmed_file_count = files;
                progress.confirmed_bytes = bytes;
            }
        }
        for progress in results.values_mut() {
            progress
                .counts
                .sort_unstable_by_key(|(state, _)| state.token());
        }
        Ok(results)
    }

    async fn locations(
        &self,
        ids: &[&str],
        with_source: bool,
        with_discard: bool,
    ) -> AppResult<HashMap<String, Locations>> {
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        let sql = locations_sql(
            matches!(self.datastore, StoreDatastore::Postgres { .. }),
            ids.len(),
            with_source,
            with_discard,
        );
        let args = ids.iter().map(|id| text(*id)).collect::<Vec<_>>();
        SqlRuntime::fetch_all(self.datastore.read_exec(), &sql, &args)
            .await?
            .iter()
            .map(|row| {
                Ok((
                    row.text("id")?,
                    Locations {
                        source_drive_name: row.opt_text("drive_name")?,
                        source_folder_name: row.opt_text("folder_name")?,
                        source_folder_path: row.opt_text("folder_path")?,
                        discard_path: row.opt_text("discard_path")?,
                    },
                ))
            })
            .collect()
    }

    async fn effects(
        &self,
        id: &str,
        group: Option<&str>,
        after: i64,
        limit: u32,
    ) -> AppResult<Vec<Effect>> {
        let mut sql = format!(
            "SELECT {EFFECT} FROM ps_intake_exec_effects
                                    WHERE run_id = {{}} AND sequence > {{}}",
        );
        let mut args = vec![text(id), SqlArg::I64(after)];
        if let Some(group) = group {
            sql.push_str(" AND group_id = {}");
            args.push(text(group));
        }
        sql.push_str(" ORDER BY sequence LIMIT {}");
        args.push(SqlArg::I64(i64::from(limit)));
        SqlRuntime::fetch_all(self.datastore.read_exec(), &sql, &args)
            .await?
            .iter()
            .map(effect)
            .collect()
    }

    async fn undo_page(
        &self,
        owner: &str,
        scope: &undo::UndoScope,
        before: i64,
        limit: u32,
        count_files: bool,
    ) -> AppResult<undo::UndoPage> {
        undo::preview(self, owner, scope, before, limit, count_files).await
    }

    async fn confirm_undo(
        &self,
        owner: &str,
        libraries: &[String],
        request: &undo::UndoRequest,
        now: DateTime<Utc>,
    ) -> AppResult<Run> {
        undo::confirm(self, owner, libraries, request, now).await
    }
}

fn effect(row: &SqlRow) -> AppResult<Effect> {
    let receipt = row
        .opt_text("proof")?
        .map(|value| serde_json::from_str(&value))
        .transpose()
        .map_err(|_| AppError::Repository("invalid intake effect receipt".into()))?;
    Ok(Effect {
        sequence: row.i64("sequence")?,
        group_id: row.text("group_id")?,
        state: EffectState::parse(&row.text("state")?)?,
        intent: deserialize(row, "intent")?,
        reason: row.opt_text("reason_code")?,
        receipt,
        created_parents: vec![],
        original_sequence: row.opt_i64("original_sequence")?,
        undone_by_run_id: row.opt_text("undone_by_run_id")?,
    })
}
