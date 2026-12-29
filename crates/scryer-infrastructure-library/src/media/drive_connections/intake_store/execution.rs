use chrono::SubsecRound;
use scryer_application::intake::execution::{
    Approval, Effect, EffectState, Intent, Mode, Repository, Run, RunState, approval_event,
    check_access,
};
use scryer_application::intake::execution_review::State;
use serde::{Deserialize, Serialize};

use super::execution_review::{check_binding, get_row};
use super::*;
use crate::workflow::stores::append_domain_event_tx;

const RUN: &str = "r.id, r.batch_id, r.review_id, r.library_ids, r.effect_count, r.reason_code,
    r.created_at, CASE WHEN r.state = 'COPYING' AND NOT EXISTS (
        SELECT 1 FROM ps_intake_exec_reviews v WHERE v.id = r.review_id AND v.state = 'SEALED'
    ) THEN 'INTERRUPTED' ELSE r.state END AS status";
const FROM_RUN: &str = "FROM ps_intake_exec_runs r";
const ARCHIVE: &str = "i.action = 'ARCHIVE_IDENTICAL' AND i.reason_code IS NULL";
const PAGE: i64 = INVENTORY_PAGE as i64;

#[derive(Serialize, Deserialize)]
struct Binding {
    account_id: String,
    credential_revision: i64,
    source: scryer_application::intake::InventorySource,
}

fn run(row: &SqlRow) -> AppResult<Run> {
    let state = match row.text("status")?.as_str() {
        "COPYING" => RunState::Copying,
        "APPROVED" => RunState::Approved,
        // Restores keep the journal, while the temporary review is reset.
        "INTERRUPTED" => RunState::Interrupted,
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
        state,
        effect_count: row.i64("effect_count")?,
        reason: if state == RunState::Interrupted {
            Some(refusal::EXEC_REVIEW_NOT_FOUND.into())
        } else {
            row.opt_text("reason_code")?
        },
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
    now: DateTime<Utc>,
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
    let mut values = Vec::with_capacity(rows.len());
    for item in &rows {
        cursor = item.i64("sequence")?;
        let Some(group) = item.opt_text("chosen_group")? else {
            continue;
        };
        let intent = Intent {
            group_version: item.i64("source_version")?,
            snapshot: deserialize(item, "snapshot")?,
            destination_key: item.opt_text("destination_key")?,
        };
        values.push(vec![
            text(&run.id),
            SqlArg::I64(cursor),
            text(group),
            text(&binding.source.drive_id),
            text(&intent.snapshot.before.id),
            text("PENDING"),
            serialize(&intent)?,
        ]);
    }
    run.effect_count += values.len() as i64;
    SqlRuntime::execute_batch_insert(
        tx,
        "INSERT INTO ps_intake_exec_effects (run_id, sequence, group_id, drive_id, drive_file_id, state, intent)",
        7, values, "",
    ).await?;
    let state = if rows.len() < PAGE as usize {
        run.state = RunState::Approved;
        append_domain_event_tx(tx, approval_event(owner, &run, now)?).await?;
        "APPROVED"
    } else {
        "COPYING"
    };
    SqlRuntime::execute(
        SqlExec::Tx(tx),
        "UPDATE ps_intake_exec_runs SET state = {}, cursor = {}, effect_count = {},
            version = version + 1 WHERE id = {}",
        &[
            text(state),
            SqlArg::I64(cursor),
            SqlArg::I64(run.effect_count),
            text(&run.id),
        ],
    )
    .await?;
    Ok(run)
}

#[async_trait]
impl Repository for IntakeStore {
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
                    if deserialize::<Approval>(&row, "request_body")? != approval {
                        return Err(refusal(refusal::REQUEST_REUSED));
                    }
                    return Ok(run);
                }
                if let Some(row) = SqlRuntime::fetch_optional(
                    SqlExec::Tx(tx),
                    "SELECT library_ids FROM ps_intake_exec_runs WHERE review_id = {} AND owner_id = {}",
                    &[text(&approval.preview_id), text(&owner)],
                ).await? {
                    check_access(&libraries, &deserialize::<Vec<String>>(&row, "library_ids")?)?;
                    return Err(refusal(refusal::EXEC_ALREADY_APPROVED));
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
                let mut library_ids: Vec<_> = context.routes.into_iter()
                    .map(|route| route.selection.library_id).collect();
                library_ids.sort_unstable();
                library_ids.dedup();
                check_access(&libraries, &library_ids)?;
                check_nonempty(tx, &approval).await?;

                let binding = Binding {
                    account_id: context.inventory.account_id,
                    credential_revision: context.inventory.credential_revision,
                    source: context.inventory.source,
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
                    state: RunState::Copying,
                    effect_count: 0,
                    reason: None,
                    created_at,
                    library_ids,
                };
                // A short approval seals, copies and audits in this transaction.
                materialize_page(tx, run, &binding, &approval, 0, &owner, now).await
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
                        "SELECT {RUN}, r.cursor, r.binding, r.request_body {FROM_RUN}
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
                let previous = row.i64("cursor")?;
                let binding: Binding = deserialize(&row, "binding")?;
                let approval: Approval = deserialize(&row, "request_body")?;
                materialize_page(tx, run, &binding, &approval, previous, &owner, now).await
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

    async fn effects(
        &self,
        id: &str,
        group: Option<&str>,
        after: i64,
        limit: u32,
    ) -> AppResult<Vec<Effect>> {
        let mut sql = String::from(
            "SELECT sequence, group_id, state, intent, reason_code FROM ps_intake_exec_effects
                                    WHERE run_id = {} AND sequence > {}",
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
            .map(|row| {
                Ok(Effect {
                    sequence: row.i64("sequence")?,
                    group_id: row.text("group_id")?,
                    state: match row.text("state")?.as_str() {
                        "PENDING" => EffectState::Pending,
                        _ => {
                            return Err(AppError::Repository("invalid intake effect state".into()));
                        }
                    },
                    intent: deserialize(row, "intent")?,
                    reason: row.opt_text("reason_code")?,
                })
            })
            .collect()
    }
}
