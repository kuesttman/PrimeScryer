use std::collections::HashSet;

use scryer_application::intake::execution_review::*;
use scryer_application::intake::identification::{PlanDecision, PlanGroup};

use super::*;

const REVIEW: &str = "r.id, r.batch_id, r.inventory_revision, r.plan_version,
    r.selection_version, r.state, r.reason_code, r.expires_at, r.cursor, r.context,
    CASE WHEN b.revision = r.inventory_revision AND b.state = 'READY' AND b.expires_at > {}
        AND p.version = r.plan_version AND p.state = 'READY' THEN CAST(1 AS BIGINT) ELSE CAST(0 AS BIGINT) END AS is_current";
const SOURCES: &str = "FROM ps_intake_exec_reviews r
    LEFT JOIN ps_intake_batches b ON b.id = r.batch_id
    LEFT JOIN ps_intake_plans p ON p.batch_id = r.batch_id";
const BLOCKED: &str = "blocked = 0 AND has_action = 1";

fn work(row: &SqlRow) -> AppResult<Work> {
    let state = match row.text("state")?.as_str() {
        "BUILDING" if row.i64("is_current")? == 1 => State::Building,
        "READY" if row.i64("is_current")? == 1 => State::Ready,
        "BUILDING" | "READY" | "STALE" => State::Stale,
        "FAILED" => State::Failed,
        _ => {
            return Err(AppError::Repository(
                "invalid intake execution review state".into(),
            ));
        }
    };
    Ok(Work {
        review: Review {
            id: row.text("id")?,
            batch: row.text("batch_id")?,
            inventory_revision: row.i64("inventory_revision")?,
            plan_version: row.i64("plan_version")?,
            state,
            selection_version: row.i64("selection_version")?,
            reason: if state == State::Stale {
                Some(refusal::EXEC_REVIEW_STALE.into())
            } else {
                row.opt_text("reason_code")?
            },
            expires_at: row.timestamp("expires_at")?,
        },
        cursor: row.i64("cursor")?,
        context: deserialize(row, "context")?,
    })
}

async fn get(exec: SqlExec<'_, '_>, id: &str, owner: &str, at: SqlArg) -> AppResult<Work> {
    let row = SqlRuntime::fetch_optional(exec,
        &format!("SELECT {REVIEW} {SOURCES} WHERE r.id = {{}} AND r.owner_id = {{}} AND r.expires_at > {{}}"),
        &[at.clone(), text(id), text(owner), at],
    ).await?.ok_or_else(|| refusal(refusal::EXEC_REVIEW_NOT_FOUND))?;
    work(&row)
}

fn placeholders(len: usize) -> String {
    vec!["{}"; len].join(", ")
}

#[async_trait]
impl ReviewRepository for IntakeStore {
    async fn start(&self, request: Request, now: DateTime<Utc>) -> AppResult<Review> {
        SqlRuntime::run_in_transaction(&self.datastore, "start_intake_execution_review", move |tx| {
            let request = request.clone();
            Box::pin(async move {
                lock(tx).await?;
                let at = tx_time(tx, now);
                if let Some(row) = SqlRuntime::fetch_optional(SqlExec::Tx(tx),
                    &format!("SELECT {REVIEW} {SOURCES} WHERE r.owner_id = {{}} AND r.request_id = {{}}"),
                    &[at.clone(), text(&request.owner), text(&request.request_id)],
                ).await? {
                    let review = work(&row)?.review;
                    if review.batch != request.batch || review.inventory_revision != request.inventory_revision
                        || review.plan_version != request.plan_version {
                        return Err(refusal(refusal::REQUEST_REUSED));
                    }
                    if review.expires_at <= now { return Err(refusal(refusal::EXEC_REVIEW_NOT_FOUND)); }
                    return Ok(review);
                }
                let batch = owned_batch(SqlExec::Tx(tx), &request.owner, &request.batch, at.clone(),
                    "snapshot, state, revision").await?;
                if batch.i64("revision")? != request.inventory_revision {
                    return Err(refusal(refusal::BATCH_REVISION));
                }
                if batch.text("state")? != "READY" { return Err(refusal(refusal::BATCH_STATE)); }
                let plan = SqlRuntime::fetch_optional(SqlExec::Tx(tx),
                    "SELECT version, state, routes FROM ps_intake_plans WHERE batch_id = {}",
                    &[text(&request.batch)],
                ).await?.ok_or_else(|| refusal(refusal::PLAN_STATE))?;
                if plan.i64("version")? != request.plan_version { return Err(refusal(refusal::PLAN_VERSION)); }
                if plan.text("state")? != "READY" { return Err(refusal(refusal::PLAN_STATE)); }
                let context = ReviewContext { format: 1, inventory: deserialize(&batch, "snapshot")?, routes: deserialize(&plan, "routes")? };
                let id = uuid::Uuid::new_v4().to_string();
                let expires_at = now + PREVIEW_TTL;
                let expiry = tx_time(tx, expires_at);
                SqlRuntime::execute(SqlExec::Tx(tx),
                    "INSERT INTO ps_intake_exec_reviews (id, batch_id, owner_id, request_id,
                        inventory_revision, plan_version, state, context, created_at, expires_at)
                     VALUES ({}, {}, {}, {}, {}, {}, 'BUILDING', {}, {}, {})",
                    &[text(&id), text(&request.batch), text(&request.owner), text(&request.request_id),
                        SqlArg::I64(request.inventory_revision), SqlArg::I64(request.plan_version),
                        serialize(&context)?, at, expiry],
                ).await?;
                Ok(Review { id, batch: request.batch, inventory_revision: request.inventory_revision,
                    plan_version: request.plan_version, state: State::Building, selection_version: 1,
                    reason: None, expires_at })
            })
        }).await
    }

    async fn get(&self, owner: &str, id: &str, now: DateTime<Utc>) -> AppResult<Work> {
        get(self.datastore.read_exec(), id, owner, self.time(now)).await
    }

    async fn next(&self, now: DateTime<Utc>) -> AppResult<Option<Work>> {
        let at = self.time(now);
        SqlRuntime::fetch_optional(self.datastore.read_exec(),
            &format!("SELECT {REVIEW} {SOURCES}
                WHERE r.state = 'BUILDING' AND r.expires_at > {{}} ORDER BY r.expires_at, r.id LIMIT 1"),
            &[at.clone(), at],
        ).await?.as_ref().map(work).transpose()
    }

    async fn candidates(&self, work: &Work) -> AppResult<Vec<Candidate>> {
        let mut candidates = SqlRuntime::fetch_all(
            self.datastore.read_exec(),
            "SELECT d.sequence, d.decision, d.reason, d.details, g.id AS group_id,
                g.sequence AS group_sequence, g.version, g.label, g.title_id, i.drive_file_id,
                i.name_json, i.path, i.drive_parent_id, i.drive_mime_type, i.drive_version,
                i.md5, i.size_bytes
             FROM ps_intake_plan_items d
             JOIN ps_intake_groups g ON g.batch_id = d.batch_id AND g.id = d.group_id
             JOIN ps_intake_items i ON i.batch_id = d.batch_id AND i.sequence = d.sequence
             WHERE d.batch_id = {} AND d.sequence > {}
             ORDER BY d.sequence LIMIT {}",
            &[
                text(&work.review.batch),
                SqlArg::I64(work.cursor),
                SqlArg::I64(INVENTORY_PAGE.into()),
            ],
        )
        .await?
        .iter()
        .map(|row| {
            Ok(Candidate {
                group: PlanGroup {
                    id: row.text("group_id")?,
                    sequence: row.i64("group_sequence")?,
                    label: row.text("label")?,
                    title_id: row.opt_text("title_id")?,
                    version: row.i64("version")?,
                },
                sequence: row.i64("sequence")?,
                decision: PlanDecision::parse(&row.text("decision")?)?,
                reason: row.text("reason")?,
                details: deserialize(row, "details")?,
                survivor_stays: false,
                before: Proof {
                    id: row.text("drive_file_id")?,
                    name: deserialize(row, "name_json")?,
                    path: row.text("path")?,
                    parent_id: row.opt_text("drive_parent_id")?,
                    mime_type: row.opt_text("drive_mime_type")?,
                    version: row.opt_text("drive_version")?,
                    md5: row.opt_text("md5")?,
                    size: row.opt_i64("size_bytes")?,
                },
            })
        })
        .collect::<AppResult<Vec<_>>>()?;
        let survivor_id = |row: &Candidate| {
            row.details
                .pair
                .as_ref()
                .and_then(|pair| pair.drive_file_id.clone())
        };
        let ids: HashSet<_> = candidates
            .iter()
            .filter(|row| row.decision == PlanDecision::Identical)
            .filter_map(survivor_id)
            .collect();
        if !ids.is_empty() {
            let mut args = vec![text(&work.review.batch)];
            args.extend(ids.iter().map(text));
            let stayed = SqlRuntime::fetch_all(
                self.datastore.read_exec(),
                &format!(
                    "SELECT i.drive_file_id FROM ps_intake_items i
                 JOIN ps_intake_plan_items p ON p.batch_id = i.batch_id AND p.sequence = i.sequence
                 WHERE i.batch_id = {{}} AND i.drive_file_id IN ({})
                   AND p.decision IN ('KEEP', 'ALREADY_PRESENT')",
                    placeholders(ids.len())
                ),
                &args,
            )
            .await?
            .iter()
            .map(|row| row.text("drive_file_id"))
            .collect::<AppResult<HashSet<_>>>()?;
            for candidate in &mut candidates {
                candidate.survivor_stays =
                    survivor_id(candidate).is_some_and(|id| stayed.contains(&id));
            }
        }
        Ok(candidates)
    }

    async fn save(
        &self,
        pending: Work,
        items: Vec<(PlanGroup, Item, Option<String>)>,
        now: DateTime<Utc>,
    ) -> AppResult<()> {
        SqlRuntime::run_in_transaction(
            &self.datastore,
            "save_intake_execution_review_page",
            move |tx| {
                let (pending, items) = (pending.clone(), items.clone());
                Box::pin(async move {
                    lock(tx).await?;
                    let id = &pending.review.id;
                    let at = tx_time(tx, now);
                    let Some(row) = SqlRuntime::fetch_optional(
                        SqlExec::Tx(tx),
                        &format!(
                            "SELECT {REVIEW} {SOURCES}
                        WHERE r.id = {{}} AND r.state = 'BUILDING' AND r.expires_at > {{}}"
                        ),
                        &[at.clone(), text(id), at],
                    )
                    .await?
                    else {
                        return Ok(());
                    };
                    let current = work(&row)?;
                    if current.cursor != pending.cursor {
                        return Ok(());
                    }
                    if current.review.state == State::Stale || pending.review.state == State::Stale
                    {
                        SqlRuntime::execute(
                            SqlExec::Tx(tx),
                            "UPDATE ps_intake_exec_reviews SET state = 'STALE' WHERE id = {}",
                            &[text(id)],
                        )
                        .await?;
                        return Ok(());
                    }
                    let Some((_, last, _)) = items.last() else {
                        SqlRuntime::execute(
                            SqlExec::Tx(tx),
                            "UPDATE ps_intake_exec_reviews SET state = 'READY' WHERE id = {}",
                            &[text(id)],
                        )
                        .await?;
                        return Ok(());
                    };
                    let cursor = last.sequence;
                    save_items(tx, id, items).await?;
                    SqlRuntime::execute(
                        SqlExec::Tx(tx),
                        "UPDATE ps_intake_exec_reviews SET cursor = {} WHERE id = {}",
                        &[SqlArg::I64(cursor), text(id)],
                    )
                    .await?;
                    Ok(())
                })
            },
        )
        .await
    }

    async fn groups(&self, id: &str, after: i64, first: u32) -> AppResult<Vec<Group>> {
        SqlRuntime::fetch_all(self.datastore.read_exec(),
            "SELECT group_id, sequence, label, source_version, CAST(selected AS BIGINT) AS selected,
                    CAST(has_action AS BIGINT) AS has_action, CAST(blocked AS BIGINT) AS blocked
             FROM ps_intake_exec_groups WHERE review_id = {} AND sequence > {} ORDER BY sequence LIMIT {}",
            &[text(id), SqlArg::I64(after), SqlArg::I64(first.into())],
        ).await?.iter().map(|row| Ok(Group {
            id: row.text("group_id")?, sequence: row.i64("sequence")?, label: row.text("label")?,
            source_version: row.i64("source_version")?, selected: row.i64("selected")? == 1,
            eligible: row.i64("has_action")? == 1 && row.i64("blocked")? == 0,
        })).collect()
    }

    async fn items(&self, id: &str, group: &str, after: i64, first: u32) -> AppResult<Vec<Item>> {
        SqlRuntime::fetch_all(
            self.datastore.read_exec(),
            "SELECT sequence, action, snapshot, reason_code FROM ps_intake_exec_items
             WHERE review_id = {} AND group_id = {} AND sequence > {} ORDER BY sequence LIMIT {}",
            &[
                text(id),
                text(group),
                SqlArg::I64(after),
                SqlArg::I64(first.into()),
            ],
        )
        .await?
        .iter()
        .map(|row| {
            Ok(Item {
                sequence: row.i64("sequence")?,
                action: Action::parse(&row.text("action")?)?,
                snapshot: deserialize(row, "snapshot")?,
                reason: row.opt_text("reason_code")?,
            })
        })
        .collect()
    }

    async fn counts(&self, id: &str) -> AppResult<Vec<(Action, i64)>> {
        let row = SqlRuntime::fetch_optional(self.datastore.read_exec(),
            "SELECT
               (SELECT COUNT(*) FROM ps_intake_exec_items WHERE review_id = {} AND action = 'KEEP') AS keep_total,
               (SELECT COUNT(*) FROM ps_intake_exec_items WHERE review_id = {} AND action = 'ARCHIVE_IDENTICAL') AS archive_total,
               (SELECT COUNT(*) FROM ps_intake_exec_items WHERE review_id = {} AND action = 'PUBLISH') AS publish_total",
            &[text(id), text(id), text(id)],
        ).await?.ok_or_else(|| AppError::Repository("intake review counts returned no row".into()))?;
        Ok(vec![
            (Action::Keep, row.i64("keep_total")?),
            (Action::ArchiveIdentical, row.i64("archive_total")?),
            (Action::Publish, row.i64("publish_total")?),
        ])
    }

    async fn select(
        &self,
        owner: &str,
        id: &str,
        version: i64,
        selection: Selection,
        selected: bool,
        now: DateTime<Utc>,
    ) -> AppResult<Review> {
        let (owner, id) = (owner.to_owned(), id.to_owned());
        SqlRuntime::run_in_transaction(&self.datastore, "select_intake_execution_groups", move |tx| {
            let (owner, id, selection) = (owner.clone(), id.clone(), selection.clone());
            Box::pin(async move {
                lock(tx).await?;
                let at = tx_time(tx, now);
                let mut review = get(SqlExec::Tx(tx), &id, &owner, at).await?.review;
                match review.state {
                    State::Ready => {}
                    State::Stale => return Err(refusal(refusal::EXEC_REVIEW_STALE)),
                    _ => return Err(refusal(refusal::EXEC_REVIEW_STATE)),
                }
                if review.selection_version != version { return Err(refusal(refusal::EXEC_SELECTION_STALE)); }
                let mut args = vec![text(&id)];
                let mut filter = format!("review_id = {{}} AND {BLOCKED}");
                if let Selection::Groups(groups) = selection {
                    let groups: HashSet<_> = groups.into_iter().collect();
                    filter.push_str(&format!(" AND group_id IN ({})", placeholders(groups.len())));
                    args.extend(groups.iter().map(text));
                    let row = SqlRuntime::fetch_optional(SqlExec::Tx(tx),
                        &format!("SELECT COUNT(*) AS total FROM ps_intake_exec_groups WHERE {filter}"), &args,
                    ).await?;
                    if row.map(|row| row.i64("total")).transpose()? != Some(groups.len() as i64) {
                        return Err(refusal(refusal::EXEC_SELECTION_INELIGIBLE));
                    }
                }
                args.insert(0, SqlArg::I64(i64::from(selected)));
                args.push(SqlArg::I64(i64::from(selected)));
                SqlRuntime::execute(SqlExec::Tx(tx),
                    &format!("UPDATE ps_intake_exec_groups SET selected = {{}} WHERE {filter} AND selected <> {{}}"), &args).await?;
                review.selection_version += 1;
                SqlRuntime::execute(SqlExec::Tx(tx),
                    "UPDATE ps_intake_exec_reviews SET selection_version = {} WHERE id = {}",
                    &[SqlArg::I64(review.selection_version), text(&id)],
                ).await?;
                Ok(review)
            })
        }).await
    }
}

async fn save_items(
    tx: &mut SqlTx<'_>,
    id: &str,
    items: Vec<(PlanGroup, Item, Option<String>)>,
) -> AppResult<()> {
    let mut groups = std::collections::HashMap::new();
    let mut values = Vec::with_capacity(items.len());
    let mut keys = HashSet::new();
    for (group, item, key) in items {
        let required = item.action != Action::Keep;
        let entry = groups
            .entry(group.id.clone())
            .or_insert((group, false, false));
        entry.1 |= required;
        entry.2 |= required && item.reason.is_some();
        keys.extend(key.iter().cloned());
        values.push(vec![
            text(id),
            SqlArg::I64(item.sequence),
            text(&entry.0.id),
            text(item.action.as_str()),
            serialize(&item.snapshot)?,
            SqlArg::OptText(item.reason),
            SqlArg::OptText(key),
        ]);
    }
    let groups = groups
        .into_values()
        .map(|(group, action, blocked)| {
            vec![
                text(id),
                text(group.id),
                SqlArg::I64(group.sequence),
                SqlArg::I64(group.version),
                text(group.label),
                SqlArg::I64(i64::from(action)),
                SqlArg::I64(i64::from(blocked)),
            ]
        })
        .collect();
    SqlRuntime::execute_batch_insert(tx,
        "INSERT INTO ps_intake_exec_groups (review_id, group_id, sequence, source_version, label, has_action, blocked)", 7, groups,
        "ON CONFLICT (review_id, group_id) DO UPDATE SET
            has_action = CASE WHEN excluded.has_action = 1 THEN 1 ELSE ps_intake_exec_groups.has_action END,
            blocked = CASE WHEN excluded.blocked = 1 THEN 1 ELSE ps_intake_exec_groups.blocked END",
    ).await?;
    SqlRuntime::execute_batch_insert(tx,
        "INSERT INTO ps_intake_exec_items (review_id, sequence, group_id, action, snapshot, reason_code, destination_key)", 7, values, "",
    ).await?;
    if !keys.is_empty() {
        let conflict = format!("review_id = {{}} AND destination_key IN (
                SELECT destination_key FROM ps_intake_exec_items WHERE review_id = {{}}
                  AND destination_key IN ({}) AND destination_key IS NOT NULL GROUP BY destination_key HAVING COUNT(*) > 1
            )", placeholders(keys.len()));
        let mut args = vec![text(id), text(id), text(id)];
        args.extend(keys.iter().map(text));
        SqlRuntime::execute(SqlExec::Tx(tx), &format!("UPDATE ps_intake_exec_groups SET blocked = 1
            WHERE review_id = {{}} AND group_id IN (SELECT group_id FROM ps_intake_exec_items WHERE {conflict})"), &args).await?;
        args[0] = text(refusal::PLAN_DESTINATION_CONFLICT);
        SqlRuntime::execute(
            SqlExec::Tx(tx),
            &format!("UPDATE ps_intake_exec_items SET reason_code = {{}} WHERE {conflict}"),
            &args,
        )
        .await?;
    }
    Ok(())
}

pub(super) async fn prune(store: &IntakeStore, now: DateTime<Utc>) -> AppResult<bool> {
    let Some(row) = SqlRuntime::fetch_optional(store.datastore.read_exec(),
        "SELECT id FROM ps_intake_exec_reviews WHERE expires_at <= {} ORDER BY expires_at, id LIMIT 1",
        &[store.time(now)],
    ).await? else { return Ok(false); };
    let id = row.text("id")?;
    SqlRuntime::run_in_transaction(
        &store.datastore,
        "prune_intake_execution_review",
        move |tx| {
            let id = id.clone();
            Box::pin(async move {
                lock(tx).await?;
                for table in ["ps_intake_exec_items", "ps_intake_exec_groups"] {
                    let sql = format!(
                        "DELETE FROM {table} WHERE review_id = {{}} AND sequence IN (
                    SELECT sequence FROM {table} WHERE review_id = {{}} ORDER BY sequence LIMIT {{}}
                )"
                    );
                    if SqlRuntime::execute(
                        SqlExec::Tx(tx),
                        &sql,
                        &[text(&id), text(&id), SqlArg::I64(PRUNE_LIMIT)],
                    )
                    .await?
                        > 0
                    {
                        return Ok(true);
                    }
                }
                SqlRuntime::execute(
                    SqlExec::Tx(tx),
                    "DELETE FROM ps_intake_exec_reviews WHERE id = {}",
                    &[text(&id)],
                )
                .await?;
                Ok(true)
            })
        },
    )
    .await
}
