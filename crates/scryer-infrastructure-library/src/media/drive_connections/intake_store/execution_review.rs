use std::collections::{HashMap, HashSet};

use scryer_application::drive_connections::refusal as drive_refusal;

use scryer_application::intake::execution_review::*;
use scryer_application::intake::identification::{
    MAX_CATALOG_ARCHIVE_PAIRS, PlanDecision, PlanGroup,
};

use super::*;
use super::{archive_scope, identification::exact_episode_coverage};

const REVIEW: &str = "r.id, r.batch_id, r.inventory_revision, r.plan_version,
    r.selection_version, r.state, r.reason_code, r.expires_at, r.cursor, r.context, r.attempts,
    r.available_at,
    CASE WHEN b.revision = r.inventory_revision AND b.state = 'READY' AND b.expires_at > {}
        AND p.version = r.plan_version AND p.state = 'READY' THEN CAST(1 AS BIGINT) ELSE CAST(0 AS BIGINT) END AS is_current";
const SOURCES: &str = "FROM ps_intake_exec_reviews r
    LEFT JOIN ps_intake_batches b ON b.id = r.batch_id
    LEFT JOIN ps_intake_plans p ON p.batch_id = r.batch_id";
const COPYING: &str = "EXISTS (SELECT 1 FROM ps_intake_exec_runs x
    WHERE x.review_id = r.id AND x.state = 'COPYING')";
const BLOCKED: &str = "blocked = 0 AND has_action = 1";

fn catalog_recheck_sql(postgres: bool, count: usize) -> String {
    let values = vec!["(CAST({} AS BIGINT), CAST({} AS TEXT), CAST({} AS TEXT), CAST({} AS TEXT), CAST({} AS TEXT))"; count].join(", ");
    let coverage = exact_episode_coverage(postgres, "f.id", "w.episodes");
    // Keep the bounded input page on the outside of the file lookup.
    let files = if postgres {
        "JOIN LATERAL (
             SELECT id FROM media_files
             WHERE id = w.id AND title_id = w.title_id AND file_path = w.path OFFSET 0
         ) f ON TRUE"
    } else {
        "CROSS JOIN media_files f
           ON f.id = w.id AND f.title_id = w.title_id AND f.file_path = w.path"
    };
    format!(
        "WITH wanted(seq, id, title_id, path, episodes) AS (VALUES {values})
         SELECT w.seq, w.id
         FROM wanted w {files}
         WHERE CASE WHEN w.episodes IS NULL THEN TRUE ELSE ({coverage}) END"
    )
}

pub(super) fn retry_delay_seconds(attempts: i64) -> i64 {
    (5_i64 << (attempts.clamp(1, 7) - 1)).min(300)
}

fn work(row: &SqlRow) -> AppResult<Work> {
    let context: Option<ReviewContext> = deserialize(row, "context")
        .ok()
        .filter(|context: &ReviewContext| context.format == 1);
    let state = match row.text("state")?.as_str() {
        _ if context.is_none() => State::Failed,
        "BUILDING" if row.i64("is_current")? == 1 => State::Building,
        "READY" if row.i64("is_current")? == 1 => State::Ready,
        "SEALED" => State::Sealed,
        "BUILDING" | "READY" | "STALE" => State::Stale,
        "FAILED" => State::Failed,
        _ => return Err(refusal(refusal::EXEC_REVIEW_FAILED)),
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
            } else if context.is_none() {
                Some(refusal::EXEC_REVIEW_FAILED.into())
            } else {
                row.opt_text("reason_code")?
            },
            expires_at: row.timestamp("expires_at")?,
        },
        cursor: row.i64("cursor")?,
        context,
        attempts: row.i64("attempts")?,
        available_at: row.timestamp("available_at")?,
    })
}

async fn binding_current(mut exec: SqlExec<'_, '_>, context: &ReviewContext) -> AppResult<bool> {
    let snapshot = &context.inventory;
    let connection = match &mut exec {
        SqlExec::Target(target) => SqlExec::Target(*target),
        SqlExec::Tx(tx) => SqlExec::Tx(tx),
    };
    let Some(drive) = archive_scope::connected_drive(connection, &snapshot.source.drive_id).await?
    else {
        return Ok(false);
    };
    if !matches_drive(snapshot, &drive) {
        return Ok(false);
    }
    let Some(approved) = &context.archive_scope else {
        return Ok(false);
    };
    let mut current = archive_scope::snapshot(exec, &drive).await?;
    // Older approvals already froze an exact Drive survivor and destination.
    // Compare their original binding evidence without requiring the new lookup index.
    if approved.catalog_roots.is_none() {
        current.catalog_roots = None;
    }
    Ok(current == *approved)
}

fn matches_drive(
    snapshot: &InventorySnapshot,
    drive: &scryer_application::intake::archive_scope::ArchiveDrive,
) -> bool {
    drive.inventory.account_id == snapshot.account_id
        && drive.inventory.credential_revision == snapshot.credential_revision
        && drive.inventory.source.root_id == snapshot.source.root_id
}

pub(super) async fn check_binding(exec: SqlExec<'_, '_>, work: &mut Work) -> AppResult<()> {
    if matches!(work.review.state, State::Building | State::Ready)
        && let Some(context) = &work.context
        && !binding_current(exec, context).await?
    {
        work.review.state = State::Stale;
        work.review.reason = Some(refusal::EXEC_REVIEW_STALE.into());
    }
    Ok(())
}

pub(super) async fn get_row(
    exec: SqlExec<'_, '_>,
    id: &str,
    owner: &str,
    at: SqlArg,
) -> AppResult<Work> {
    let row = SqlRuntime::fetch_optional(exec,
        &format!("SELECT {REVIEW} {SOURCES} WHERE r.id = {{}} AND r.owner_id = {{}} AND (r.expires_at > {{}} OR (r.state = 'SEALED' AND {COPYING}))"),
        &[at.clone(), text(id), text(owner), at],
    ).await?.ok_or_else(|| refusal(refusal::EXEC_REVIEW_NOT_FOUND))?;
    work(&row)
}

fn placeholders(len: usize) -> String {
    vec!["{}"; len].join(", ")
}

pub(super) fn selection_totals_sql(postgres: bool, with_bytes: bool, with_folders: bool) -> String {
    let size = match (with_bytes, postgres) {
        (true, true) => "CAST(CAST(i.snapshot AS JSONB) -> 'before' ->> 'size' AS BIGINT)",
        (true, false) => "CAST(json_extract(i.snapshot, '$.before.size') AS BIGINT)",
        (false, _) => "CAST(NULL AS BIGINT)",
    };
    let total_bytes = |file: &str, size: &str| {
        if with_bytes {
            format!(
                "CASE WHEN COUNT({file}) = COUNT({size})
                THEN CAST(COALESCE(SUM({size}), 0) AS BIGINT) END"
            )
        } else {
            "CAST(NULL AS BIGINT)".into()
        }
    };
    let selection = "FROM ps_intake_exec_reviews r
        LEFT JOIN ps_intake_exec_groups g ON g.review_id = r.id
            AND g.blocked = 0 AND g.has_action = 1 AND g.selected = 1
        LEFT JOIN ps_intake_exec_items i ON i.review_id = g.review_id AND i.group_id = g.group_id
            AND i.action = 'ARCHIVE_IDENTICAL' AND i.reason_code IS NULL
        WHERE r.id = {} AND r.selection_version = {} AND r.state IN ('READY', 'SEALED')";
    if !with_folders {
        let file = "i.review_id";
        let bytes = total_bytes(file, size);
        return format!(
            "SELECT COUNT({file}) AS file_count, {bytes} AS total_bytes,
                    CAST(NULL AS BIGINT) AS folder_count
             {selection}
             GROUP BY r.id"
        );
    }

    let (segments, length, name, id) = if postgres {
        (
            "CAST(i.snapshot AS JSONB) -> 'folders'",
            "jsonb_array_length(segments)",
            "segments -> depth ->> 'name'",
            "segments -> depth ->> 'id'",
        )
    } else {
        (
            "json_extract(i.snapshot, '$.folders')",
            "json_array_length(segments)",
            "json_extract(segments, '$[' || depth || '].name')",
            "json_extract(segments, '$[' || depth || '].id')",
        )
    };
    let file = "item_review_id";
    let bytes = total_bytes(file, "file_size");
    // Walk each distinct folder chain once. Like journal copy, deduplicate
    // missing folders by their full Drive-relative path.
    format!(
        "WITH RECURSIVE selected AS MATERIALIZED (
            SELECT r.id AS review_id, i.review_id AS item_review_id,
                   {size} AS file_size, {segments} AS segments
            {selection}
         ), chains AS (
            SELECT DISTINCT segments FROM selected WHERE segments IS NOT NULL
         ), paths(segments, depth, path, missing) AS (
            SELECT segments, 0, CAST('' AS TEXT), 0 FROM chains
            UNION ALL
            SELECT segments, depth + 1,
                   CASE WHEN path = '' THEN {name} ELSE path || '/' || ({name}) END,
                   CASE WHEN ({id}) IS NULL THEN 1 ELSE 0 END
            FROM paths WHERE depth < {length}
         )
         SELECT COUNT({file}) AS file_count, {bytes} AS total_bytes,
                (SELECT COUNT(DISTINCT path) FROM paths WHERE missing = 1) AS folder_count
         FROM selected GROUP BY review_id"
    )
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
                    let mut work = work(&row)?;
                    check_binding(SqlExec::Tx(tx), &mut work).await?;
                    let review = work.review;
                    if review.batch != request.batch || review.inventory_revision != request.inventory_revision
                        || review.plan_version != request.plan_version {
                        return Err(refusal(refusal::REQUEST_REUSED));
                    }
                    if review.expires_at <= now {
                        return Ok(get_row(SqlExec::Tx(tx), &review.id, &request.owner, at).await?.review);
                    }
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
                let inventory = deserialize::<InventorySnapshot>(&batch, "snapshot")?;
                let routes = deserialize(&plan, "routes")?;
                super::super::store::lock(tx).await?;
                let drive = archive_scope::connected_drive(SqlExec::Tx(tx), &inventory.source.drive_id).await?;
                let archive_scope = match drive {
                    Some(drive) if matches_drive(&inventory, &drive) =>
                        Some(archive_scope::snapshot(SqlExec::Tx(tx), &drive).await?),
                    _ => None,
                };
                let current = archive_scope.is_some();
                let context = ReviewContext { format: 1, inventory, routes, archive_scope };
                let id = uuid::Uuid::new_v4().to_string();
                let expires_at = now + PREVIEW_TTL;
                let expiry = tx_time(tx, expires_at);
                SqlRuntime::execute(
                    SqlExec::Tx(tx),
                    "UPDATE ps_intake_exec_reviews SET state = 'STALE', expires_at = {}
                     WHERE batch_id = {} AND owner_id = {} AND state IN ('BUILDING', 'READY')",
                    &[at.clone(), text(&request.batch), text(&request.owner)],
                ).await?;
                SqlRuntime::execute(
                    SqlExec::Tx(tx),
                    "UPDATE ps_intake_exec_reviews SET expires_at = {}
                     WHERE batch_id = {} AND owner_id = {} AND expires_at > {}
                       AND state IN ('STALE', 'FAILED')",
                    &[at.clone(), text(&request.batch), text(&request.owner), at.clone()],
                ).await?;
                let (state, status, reason) = if current {
                    (State::Building, "BUILDING", None)
                } else {
                    (State::Stale, "STALE", Some(refusal::EXEC_REVIEW_STALE.into()))
                };
                SqlRuntime::execute(SqlExec::Tx(tx),
                    "INSERT INTO ps_intake_exec_reviews (id, batch_id, owner_id, request_id, account_id,
                        inventory_revision, plan_version, state, context, created_at, expires_at, available_at)
                     VALUES ({}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {})",
                    &[text(&id), text(&request.batch), text(&request.owner), text(&request.request_id),
                        text(&context.inventory.account_id), SqlArg::I64(request.inventory_revision),
                        SqlArg::I64(request.plan_version), text(status), serialize(&context)?,
                        at.clone(), expiry, at],
                ).await?;
                Ok(Review { id, batch: request.batch, inventory_revision: request.inventory_revision,
                    plan_version: request.plan_version, state, selection_version: 1, reason, expires_at })
            })
        }).await
    }

    async fn get(&self, owner: &str, id: &str, now: DateTime<Utc>) -> AppResult<Work> {
        let mut work = get_row(self.datastore.read_exec(), id, owner, self.time(now)).await?;
        check_binding(self.datastore.read_exec(), &mut work).await?;
        Ok(work)
    }

    async fn next(&self, now: DateTime<Utc>) -> AppResult<Option<Work>> {
        let at = self.time(now);
        let Some(row) = SqlRuntime::fetch_optional(
            self.datastore.read_exec(),
            &format!(
                "SELECT {REVIEW} {SOURCES}
                WHERE r.state = 'BUILDING' AND r.available_at <= {{}} AND r.expires_at > {{}}
                ORDER BY r.available_at, r.id LIMIT 1"
            ),
            &[at.clone(), at.clone(), at],
        )
        .await?
        else {
            return Ok(None);
        };
        Ok(Some(work(&row)?))
    }

    async fn binding_current(&self, context: &ReviewContext) -> AppResult<bool> {
        binding_current(self.datastore.read_exec(), context).await
    }

    async fn resume_approval(&self, now: DateTime<Utc>) -> AppResult<bool> {
        self.resume_copy(now).await
    }

    async fn next_due(&self, now: DateTime<Utc>) -> AppResult<Option<DateTime<Utc>>> {
        let review = SqlRuntime::fetch_optional(
            self.datastore.read_exec(),
            "SELECT available_at FROM ps_intake_exec_reviews
             WHERE state = 'BUILDING' AND expires_at > {} AND available_at < expires_at
             ORDER BY available_at, id LIMIT 1",
            &[self.time(now)],
        )
        .await?
        .map(|row| row.timestamp("available_at"))
        .transpose()?;
        let approval = self.next_copy(now).await?.map(|work| work.due);
        Ok(review.into_iter().chain(approval).min())
    }

    async fn candidates(&self, work: &Work) -> AppResult<Vec<Candidate>> {
        let mut candidates = SqlRuntime::fetch_all(
            self.datastore.read_exec(),
            "SELECT d.sequence, d.decision, d.reason, d.details, g.id AS group_id,
                g.sequence AS group_sequence, g.version, g.label, g.title_id, i.drive_file_id,
                i.name_json, i.path, i.drive_parent_id, i.drive_mime_type, i.drive_version,
                i.md5, i.size_bytes, t.folder_path AS title_folder_path
             FROM ps_intake_plan_items d
             JOIN ps_intake_groups g ON g.batch_id = d.batch_id AND g.id = d.group_id
             JOIN ps_intake_items i ON i.batch_id = d.batch_id AND i.sequence = d.sequence
             LEFT JOIN titles t ON t.id = g.title_id
                AND (d.decision = 'IDENTICAL' OR (d.decision = 'KEEP' AND d.reason = {}))
             WHERE d.batch_id = {} AND d.sequence > {}
             ORDER BY d.sequence LIMIT {}",
            &[
                text(refusal::EVIDENCE_MISSING),
                text(&work.review.batch),
                SqlArg::I64(work.cursor),
                SqlArg::I64(INVENTORY_PAGE.into()),
            ],
        )
        .await?
        .iter()
        .map(|row| {
            let proof = proof(row)?;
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
                retained: None,
                before: proof,
                title_folder_path: row.opt_text("title_folder_path")?,
                current_catalog_pairs: Vec::new(),
            })
        })
        .collect::<AppResult<Vec<_>>>()
        .map_err(|_| refusal(refusal::EXEC_REVIEW_FAILED))?;

        // A plan can predate a catalog update. Recheck paths, ownership and
        // exact episode coverage together, using a point lookup for each file.
        let mut args = Vec::new();
        for candidate in candidates.iter().filter(|row| row.needs_catalog_survivor()) {
            let Some(title_id) = &candidate.group.title_id else {
                continue;
            };
            let (pairs, episodes) = match &candidate.details.archive_pairs {
                Some(archive) => (
                    archive.pairs.as_slice(),
                    Some(
                        serde_json::to_string(&archive.episode_ids)
                            .map_err(|_| refusal(refusal::EXEC_REVIEW_FAILED))?,
                    ),
                ),
                None => (candidate.details.pair.as_slice(), None),
            };
            for pair in pairs.iter().take(MAX_CATALOG_ARCHIVE_PAIRS) {
                if let Some(id) = &pair.media_file_id {
                    args.extend([
                        SqlArg::I64(candidate.sequence),
                        text(id),
                        text(title_id),
                        text(&pair.path),
                        SqlArg::OptText(episodes.clone()),
                    ]);
                }
            }
        }
        if !args.is_empty() {
            let postgres = matches!(self.datastore, StoreDatastore::Postgres { .. });
            let current = SqlRuntime::fetch_all(
                self.datastore.read_exec(),
                &catalog_recheck_sql(postgres, args.len() / 5),
                &args,
            )
            .await?
            .iter()
            .map(|row| Ok((row.i64("seq")?, row.text("id")?)))
            .collect::<AppResult<HashSet<_>>>()?;
            for candidate in candidates
                .iter_mut()
                .filter(|row| row.needs_catalog_survivor())
            {
                let pairs = candidate
                    .details
                    .archive_pairs
                    .as_ref()
                    .map_or(candidate.details.pair.as_slice(), |archive| {
                        archive.pairs.as_slice()
                    });
                candidate.current_catalog_pairs = pairs
                    .iter()
                    .take(MAX_CATALOG_ARCHIVE_PAIRS)
                    .filter(|pair| {
                        pair.media_file_id
                            .as_ref()
                            .is_some_and(|id| current.contains(&(candidate.sequence, id.clone())))
                    })
                    .cloned()
                    .collect();
            }

            if let Some(context) = &work.context {
                let source = &context.inventory.source.folder_id;
                let folder_ids: HashSet<_> = candidates
                    .iter()
                    .flat_map(|candidate| candidate.catalog_folder_ids(context))
                    .filter(|&id| id != source.as_str())
                    .collect();
                let mut folder_paths = HashMap::new();
                if !folder_ids.is_empty() {
                    let mut args = vec![text(&work.review.batch)];
                    args.extend(folder_ids.into_iter().map(text));
                    // Included directories keep their NFC path (ending in /)
                    // in the inventory even after the scan queue is drained.
                    for row in SqlRuntime::fetch_all(
                        self.datastore.read_exec(),
                        &format!(
                            "SELECT drive_file_id, path
                             FROM ps_intake_items
                             WHERE batch_id = {{}} AND drive_file_id IN ({})
                               AND decision = 'INCLUDED' AND target = 'DIRECTORY'",
                            placeholders(args.len() - 1)
                        ),
                        &args,
                    )
                    .await?
                    {
                        if let Some(path) = row.opt_text("path")?.filter(|path| path.ends_with('/'))
                        {
                            folder_paths.insert(row.text("drive_file_id")?, path);
                        }
                    }
                }
                for candidate in &mut candidates {
                    candidate.mark_catalog_source(context, &folder_paths);
                }
            }
        }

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
            // In 5A the publication actions cannot run. Every retained plan
            // decision stays in place, including a proposed publication.
            let retained = SqlRuntime::fetch_all(
                self.datastore.read_exec(),
                &format!(
                    "SELECT i.drive_file_id, i.name_json, i.path, i.drive_parent_id,
                            i.drive_mime_type, i.drive_version, i.md5, i.size_bytes
                     FROM ps_intake_items i JOIN ps_intake_plan_items p
                        ON p.batch_id = i.batch_id AND p.sequence = i.sequence
                     WHERE i.batch_id = {{}} AND i.drive_file_id IN ({})
                       AND p.decision IN ('KEEP', 'ALREADY_PRESENT', 'NEW_TITLE', 'NEW_SEASON',
                                         'NEW_EPISODE', 'ADDITIONAL_VERSION')",
                    placeholders(ids.len())
                ),
                &args,
            )
            .await?
            .iter()
            .map(|row| proof(row).map(|proof| (proof.id.clone(), proof)))
            .collect::<AppResult<HashMap<_, _>>>()
            .map_err(|_| refusal(refusal::EXEC_REVIEW_FAILED))?;
            for candidate in &mut candidates {
                candidate.retained =
                    survivor_id(candidate).and_then(|id| retained.get(&id).cloned());
            }
        }
        Ok(candidates)
    }

    async fn save(
        &self,
        pending: Work,
        checkpoint: Checkpoint,
        now: DateTime<Utc>,
    ) -> AppResult<()> {
        SqlRuntime::run_in_transaction(
            &self.datastore,
            "save_intake_execution_review_page",
            move |tx| {
                let (pending, checkpoint) = (pending.clone(), checkpoint.clone());
                Box::pin(async move {
                    lock(tx).await?;
                    super::super::store::lock(tx).await?;
                    let id = &pending.review.id;
                    let at = tx_time(tx, now);
                    let Some(row) = SqlRuntime::fetch_optional(
                        SqlExec::Tx(tx),
                        &format!("SELECT {REVIEW} {SOURCES}
                            WHERE r.id = {{}} AND r.state = 'BUILDING' AND r.expires_at > {{}}"),
                        &[at.clone(), text(id), at.clone()],
                    )
                    .await? else { return Ok(()); };
                    let mut current = work(&row)?;
                    if current.cursor != pending.cursor
                        || current.attempts != pending.attempts
                        || current.available_at != pending.available_at
                    {
                        return Ok(());
                    }
                    if matches!(
                        &checkpoint,
                        Checkpoint::Progress { .. } | Checkpoint::Failed(drive_refusal::AUTH_FAILED)
                    ) {
                        check_binding(SqlExec::Tx(tx), &mut current).await?;
                    }
                    let checkpoint = match current.review.state {
                        State::Stale => Checkpoint::Stale,
                        State::Failed => Checkpoint::Failed(refusal::EXEC_REVIEW_FAILED),
                        _ => checkpoint,
                    };
                    match checkpoint {
                        Checkpoint::Stale | Checkpoint::Failed(_) => {
                            let (state, reason) = if let Checkpoint::Failed(reason) = checkpoint {
                                ("FAILED", reason)
                            } else {
                                ("STALE", refusal::EXEC_REVIEW_STALE)
                            };
                            SqlRuntime::execute(
                                SqlExec::Tx(tx),
                                "UPDATE ps_intake_exec_reviews SET state = {}, reason_code = {} WHERE id = {}",
                                &[text(state), text(reason), text(id)],
                            ).await?;
                        }
                        Checkpoint::Progress { items, retry } => {
                            let last = items.last().map(|(_, item, _)| item.sequence);
                            let ready = last.is_none() && retry.is_none();
                            let mut expires_at = current.review.expires_at;
                            if ready || last.is_some() {
                                let deadline = now + PREVIEW_TTL;
                                expires_at = if ready {
                                    deadline
                                } else {
                                    expires_at.max(deadline)
                                };
                                let expiry = tx_time(tx, expires_at);
                                SqlRuntime::execute(
                                    SqlExec::Tx(tx),
                                    "UPDATE ps_intake_batches SET expires_at = {}
                                     WHERE id = {} AND expires_at < {}",
                                    &[expiry.clone(), text(&current.review.batch), expiry],
                                ).await?;
                            }
                            if last.is_some() {
                                save_items(tx, id, items).await?;
                            }
                            let expiry = tx_time(tx, expires_at);
                            if ready {
                                resolve_destination_conflicts(tx, id).await?;
                                SqlRuntime::execute(
                                    SqlExec::Tx(tx),
                                    "UPDATE ps_intake_exec_reviews
                                     SET state = 'READY', expires_at = {}, attempts = 0, reason_code = NULL WHERE id = {}",
                                    &[expiry, text(id)],
                                ).await?;
                            } else {
                                // Attempts belong to the first item after the cursor.
                                let (attempts, available_at) = if let Some(retry) = retry {
                                    let attempts = if last.is_some() { 0 } else { current.attempts };
                                    let attempts =
                                        attempts.saturating_add(i64::from(retry.item_attempt));
                                    let delay = match retry.reason {
                                        drive_refusal::DAILY_LIMIT_EXCEEDED => 300,
                                        // Failed storage repeats the page's Drive reads.
                                        refusal::EXEC_REVIEW_RETRY => 60,
                                        _ => retry_delay_seconds(attempts),
                                    };
                                    (attempts, now + chrono::Duration::seconds(delay))
                                } else {
                                    (0, now)
                                };
                                let due = tx_time(tx, available_at);
                                SqlRuntime::execute(
                                    SqlExec::Tx(tx),
                                    "UPDATE ps_intake_exec_reviews
                                     SET cursor = {}, attempts = {}, available_at = {}, reason_code = {}, expires_at = {}
                                     WHERE id = {}",
                                    &[
                                        SqlArg::I64(last.unwrap_or(current.cursor)),
                                        SqlArg::I64(attempts),
                                        due,
                                        SqlArg::OptText(retry.map(|retry| retry.reason.into())),
                                        expiry,
                                        text(id),
                                    ],
                                ).await?;
                            }
                        }
                    }
                    Ok(())
                })
            },
        ).await
    }

    async fn prune_chunk(&self, now: DateTime<Utc>) -> AppResult<bool> {
        Ok(prune(self, now).await? || self.prune_orphan_bindings().await?)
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

    async fn selection_totals(
        &self,
        id: &str,
        version: i64,
        with_bytes: bool,
        with_folders: bool,
    ) -> AppResult<Option<SelectionTotals>> {
        let sql = selection_totals_sql(
            matches!(self.datastore, StoreDatastore::Postgres { .. }),
            with_bytes,
            with_folders,
        );
        let row = SqlRuntime::fetch_optional(
            self.datastore.read_exec(),
            &sql,
            &[text(id), SqlArg::I64(version)],
        )
        .await?;
        row.map(|row| {
            Ok(SelectionTotals {
                file_count: row.i64("file_count")?,
                folder_count: row.opt_i64("folder_count")?,
                total_bytes: row.opt_i64("total_bytes")?,
            })
        })
        .transpose()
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
                super::super::store::lock(tx).await?;
                let mut work = get_row(SqlExec::Tx(tx), &id, &owner, at).await?;
                check_binding(SqlExec::Tx(tx), &mut work).await?;
                let mut review = work.review;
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

fn proof(row: &SqlRow) -> AppResult<Proof> {
    Ok(Proof {
        id: row.text("drive_file_id")?,
        name: deserialize(row, "name_json")?,
        path: row.text("path")?,
        parent_id: row.opt_text("drive_parent_id")?,
        mime_type: row.opt_text("drive_mime_type")?,
        version: row.opt_text("drive_version")?,
        md5: row.opt_text("md5")?.map(|md5| md5.to_ascii_lowercase()),
        size: row.opt_i64("size_bytes")?,
    })
}

async fn save_items(
    tx: &mut SqlTx<'_>,
    id: &str,
    items: Vec<(PlanGroup, Item, Option<String>)>,
) -> AppResult<()> {
    let mut groups = std::collections::HashMap::new();
    let mut values = Vec::with_capacity(items.len());
    for (group, item, key) in items {
        let required = item.action != Action::Keep
            && !(item.action == Action::Publish
                && matches!(
                    item.reason.as_deref(),
                    Some(refusal::EXEC_ROOT_BINDING_REQUIRED | refusal::EXEC_CROSS_DRIVE)
                ));
        let entry = groups
            .entry(group.id.clone())
            .or_insert((group, false, false));
        entry.1 |= required && item.reason.is_none();
        entry.2 |= required && item.reason.is_some();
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
    Ok(())
}

async fn resolve_destination_conflicts(tx: &mut SqlTx<'_>, id: &str) -> AppResult<()> {
    let (md5, size) = if matches!(tx, SqlTx::Postgres(_)) {
        (
            "CAST(i.snapshot AS JSONB) -> 'before' ->> 'md5'",
            "CAST(CAST(i.snapshot AS JSONB) -> 'before' ->> 'size' AS BIGINT)",
        )
    } else {
        (
            "json_extract(i.snapshot, '$.before.md5')",
            "json_extract(i.snapshot, '$.before.size')",
        )
    };
    // Resolve each destination once, across all pages, before the review can be selected.
    let reason = refusal::PLAN_DESTINATION_CONFLICT;
    SqlRuntime::execute(
        SqlExec::Tx(tx),
        &format!(
            "WITH duplicates AS MATERIALIZED (
                SELECT destination_key FROM ps_intake_exec_items
                WHERE review_id = {{}} AND destination_key IS NOT NULL
                GROUP BY destination_key HAVING COUNT(*) > 1
             ), collisions AS MATERIALIZED (
                SELECT i.destination_key, MIN(i.sequence) AS first_sequence,
                       COUNT(CASE WHEN i.action = 'ARCHIVE_IDENTICAL' AND i.reason_code IS NULL THEN 1 END) = COUNT(*)
                           AND COUNT({md5}) = COUNT(*) AND MIN({md5}) = MAX({md5})
                           AND COUNT({size}) = COUNT(*) AND MIN({size}) = MAX({size}) AS keep_first
                FROM duplicates d JOIN ps_intake_exec_items i ON i.destination_key = d.destination_key
                WHERE i.review_id = {{}} AND i.destination_key IS NOT NULL
                GROUP BY i.destination_key
             )
             UPDATE ps_intake_exec_items AS i
             SET action = CASE WHEN c.keep_first THEN 'KEEP' ELSE i.action END, reason_code = {{}}
             FROM collisions c
             WHERE i.review_id = {{}} AND i.destination_key = c.destination_key
               AND (NOT c.keep_first OR i.sequence <> c.first_sequence)"
        ),
        &[text(id), text(id), text(reason), text(id)],
    )
    .await?;
    SqlRuntime::execute(
        SqlExec::Tx(tx),
        "WITH affected AS MATERIALIZED (
             SELECT group_id, MAX(CASE WHEN action <> 'KEEP' THEN 1 ELSE 0 END) AS has_blocker
             FROM ps_intake_exec_items
             WHERE review_id = {} AND destination_key IS NOT NULL AND reason_code = {}
             GROUP BY group_id
         )
         UPDATE ps_intake_exec_groups AS g SET
             has_action = CASE WHEN EXISTS (
                 SELECT 1 FROM ps_intake_exec_items i
                 WHERE i.review_id = g.review_id AND i.group_id = g.group_id
                   AND i.action <> 'KEEP' AND i.reason_code IS NULL
             ) THEN 1 ELSE 0 END,
             blocked = CASE WHEN a.has_blocker = 1 THEN 1 ELSE g.blocked END
         FROM affected a
         WHERE g.review_id = {} AND g.group_id = a.group_id",
        &[text(id), text(reason), text(id)],
    )
    .await?;
    Ok(())
}

async fn prune(store: &IntakeStore, now: DateTime<Utc>) -> AppResult<bool> {
    let Some(row) = SqlRuntime::fetch_optional(
        store.datastore.read_exec(),
        &format!(
            "SELECT r.id FROM ps_intake_exec_reviews r WHERE r.expires_at <= {{}}
            AND NOT {COPYING} ORDER BY r.expires_at, r.id LIMIT 1"
        ),
        &[store.time(now)],
    )
    .await?
    else {
        return Ok(false);
    };
    let id = row.text("id")?;
    SqlRuntime::run_in_transaction(
        &store.datastore,
        "prune_intake_execution_review",
        move |tx| {
            let id = id.clone();
            Box::pin(async move {
                lock(tx).await?;
                let at = tx_time(tx, now);
                if SqlRuntime::fetch_optional(
                    SqlExec::Tx(tx),
                    &format!(
                        "SELECT r.id FROM ps_intake_exec_reviews r WHERE r.id = {{}}
                        AND r.expires_at <= {{}} AND NOT {COPYING}"
                    ),
                    &[text(&id), at],
                )
                .await?
                .is_none()
                {
                    return Ok(true);
                }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::catalog_sources::tests::{Harness, on_both_engines_with_catalog};

    on_both_engines_with_catalog!(catalog_recheck_probes_file_keys_on_a_full_page);

    async fn catalog_recheck_probes_file_keys_on_a_full_page(harness: &Harness) {
        tokio::time::timeout(std::time::Duration::from_secs(60), async {
            for statement in [
                "INSERT INTO titles (id, library_id, root_folder_id, name, facet, created_at)
                 SELECT 'plan-show', library_id, id, 'Plan Show', 'series', '2026-01-01T00:00:00Z'
                 FROM library_roots WHERE library_id = 'series_default_library' ORDER BY id LIMIT 1",
                "INSERT INTO episodes (id, title_id, episode_type, season_number, episode_number, created_at)
                 VALUES ('plan-episode', 'plan-show', 'standard', '1', '1', '2026-01-01T00:00:00Z')",
                "WITH RECURSIVE numbers(n) AS (
                     VALUES (1) UNION ALL SELECT n + 1 FROM numbers WHERE n < 200000
                 )
                 INSERT INTO media_files (id, title_id, file_path, size_bytes, created_at)
                 SELECT 'file-' || n, 'plan-show', '/fixture/' || n || '.mkv', 10, '2026-01-01T00:00:00Z'
                 FROM numbers",
                "INSERT INTO file_episode_map (file_id, episode_id)
                 SELECT id, 'plan-episode' FROM media_files WHERE title_id = 'plan-show'",
                "ANALYZE media_files",
                "ANALYZE file_episode_map",
            ] {
                harness.exec(statement, vec![]).await;
            }

            let args: Vec<_> = (1..=200)
                .flat_map(|seq| {
                    let id = seq * 1000;
                    let title = if seq == 197 { "other-show" } else { "plan-show" };
                    let path = if seq == 198 {
                        "/fixture/stale.mkv".to_owned()
                    } else {
                        format!("/fixture/{id}.mkv")
                    };
                    let episodes = match seq {
                        199 => Some(r#"["other-episode"]"#.into()),
                        200 => None,
                        _ => Some(r#"["plan-episode"]"#.into()),
                    };
                    [
                        SqlArg::I64(seq),
                        text(format!("file-{id}")),
                        text(title),
                        text(path),
                        SqlArg::OptText(episodes),
                    ]
                })
                .collect();
            let postgres = harness.postgres_engine();
            let sql = catalog_recheck_sql(postgres, 200);
            let (explain, column) = if postgres {
                ("EXPLAIN", "QUERY PLAN")
            } else {
                ("EXPLAIN QUERY PLAN", "detail")
            };
            let plan = harness
                .rows(&format!("{explain} {sql}"), &args)
                .await
                .iter()
                .map(|row| row.text(column).unwrap())
                .collect::<Vec<_>>()
                .join("\n");
            if postgres {
                assert!(!plan.contains("Seq Scan on media_files"), "{plan}");
                assert!(!plan.contains("Seq Scan on file_episode_map"), "{plan}");
                assert!(
                    plan.lines().any(|line| {
                        line.contains("Index Cond:")
                            && (line.contains("id =") || line.contains("file_path ="))
                            && line.contains("\"*VALUES*\"")
                    }),
                    "{plan}"
                );
                assert!(plan.contains("file_episode_map_pkey"), "{plan}");
            } else {
                assert!(!plan.contains("SCAN f"), "{plan}");
                assert!(!plan.contains("SCAN l"), "{plan}");
                assert!(
                    plan.lines().any(|line| {
                        line.contains("SEARCH f USING")
                            && (line.contains("(id=?)") || line.contains("file_path=?"))
                    }),
                    "{plan}"
                );
                assert!(plan.contains("(file_id=? AND episode_id=?)"), "{plan}");
            }

            let actual: HashSet<_> = harness
                .rows(&sql, &args)
                .await
                .iter()
                .map(|row| (row.i64("seq").unwrap(), row.text("id").unwrap()))
                .collect();
            let expected = (1..=196)
                .chain([200])
                .map(|seq| (seq, format!("file-{}", seq * 1000)))
                .collect();
            assert_eq!(actual, expected);
        })
        .await
        .expect("catalog recheck plan fixture finishes");
    }
}
