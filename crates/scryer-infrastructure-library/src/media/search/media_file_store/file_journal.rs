use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use chrono::{DateTime, SecondsFormat, Utc};
use scryer_application::file_journal::{FileJournalCloseError, FileMoveBatch, FileMoveOutcome};
use scryer_application::{AppError, AppResult, ReconciledMediaPath, TitleFolderWrite};

use super::{SqlArg, SqlExec, SqlRuntime, SqlTx, StoreDatastore};
use crate::media::catalog_sources::time_arg;
use crate::media::titles::store::{
    TitleFolderWriteScope, assign_title_folders_tx, lock_title_folder_writes_tx,
};

/// The text the history shows for an instant, the same from either engine.
fn timestamp(time: DateTime<Utc>) -> String {
    time.to_rfc3339_opts(SecondsFormat::Millis, true)
}

pub(super) async fn open(datastore: &StoreDatastore, batch: &FileMoveBatch) -> AppResult<()> {
    let created_at = time_arg(
        matches!(datastore, StoreDatastore::Postgres { .. }),
        batch.created_at,
    );
    SqlRuntime::run_in_transaction(datastore, "open_file_move_batch", |tx| {
        let created_at = created_at.clone();
        let batch = batch.clone();
        Box::pin(async move {
            // The title is held so that a deletion either sees this batch or
            // has already removed the title.
            let lock = match tx {
                SqlTx::Sqlite(_) => "",
                SqlTx::Postgres(_) => " FOR NO KEY UPDATE",
            };
            let title = SqlRuntime::fetch_optional(
                SqlExec::Tx(tx),
                &format!("SELECT id FROM titles WHERE id = {{}}{lock}"),
                &[SqlArg::Text(batch.title_id.clone())],
            )
            .await?;
            if title.is_none() {
                return Err(AppError::validation_refused(
                    scryer_application::file_journal::refusal::INTENT_REFUSED,
                    "The title of this file move no longer exists",
                ));
            }
            let inserted = tx
                .execute(
                    "INSERT INTO ps_file_batches
                     (id, kind, title_id, actor_user_id, destination_folder, created_at)
                     VALUES ({}, 'rename', {}, {}, {}, {})
                     ON CONFLICT (title_id) WHERE closed_at IS NULL DO NOTHING",
                    &[
                        SqlArg::Text(batch.id.clone()),
                        SqlArg::Text(batch.title_id.clone()),
                        SqlArg::OptText(batch.actor_user_id.clone()),
                        SqlArg::OptText(batch.destination_folder.clone()),
                        created_at.clone(),
                    ],
                )
                .await?;
            if inserted == 0 {
                return Err(AppError::validation_refused(
                    scryer_application::file_journal::refusal::TITLE_HAS_OPEN_MOVES,
                    "This title already has an unfinished file move",
                ));
            }
            let rows = batch
                .operations
                .iter()
                .map(|intent| {
                    vec![
                        SqlArg::Text(intent.id.clone()),
                        SqlArg::Text(batch.id.clone()),
                        SqlArg::I64(intent.sequence),
                        SqlArg::I64(intent.stage),
                        SqlArg::Text("move".into()),
                        SqlArg::Text("local".into()),
                        SqlArg::Text(batch.title_id.clone()),
                        SqlArg::OptText(intent.file_id.clone()),
                        SqlArg::OptText(intent.collection_id.clone()),
                        SqlArg::OptText(intent.primary_operation_id.clone()),
                        SqlArg::Text(intent.source_path.clone()),
                        SqlArg::Text(intent.destination_path.clone()),
                        SqlArg::OptText(intent.intermediate_path.clone()),
                        SqlArg::OptI64(intent.size_bytes),
                        SqlArg::Text("open".into()),
                        created_at.clone(),
                    ]
                })
                .collect();
            let inserted = SqlRuntime::execute_batch_insert(
                tx,
                "INSERT INTO ps_file_operations
                 (id, batch_id, sequence, stage, kind, medium, title_id, file_id,
                  collection_id, primary_operation_id, source_path, destination_path,
                  intermediate_path, size_bytes, state, created_at)",
                16,
                rows,
                "ON CONFLICT DO NOTHING",
            )
            .await?;
            if inserted != batch.operations.len() as u64 {
                return Err(AppError::validation_refused(
                    scryer_application::file_journal::refusal::INTENT_REFUSED,
                    "An unfinished file move already claims an item or path",
                ));
            }
            Ok(())
        })
    })
    .await
}

/// Whether an open move still needs the catalog row of `file_id`.
pub(super) async fn reserves_row(exec: SqlExec<'_, '_>, file_id: &str) -> AppResult<bool> {
    Ok(SqlRuntime::fetch_optional(
        exec,
        "SELECT 1 FROM media_files AS f
         JOIN ps_file_operations AS op ON op.file_id = f.id AND op.closed_at IS NULL
         WHERE f.id = {}",
        &[SqlArg::Text(file_id.to_owned())],
    )
    .await?
    .is_some())
}

pub(super) async fn close(
    datastore: &StoreDatastore,
    batch: &FileMoveBatch,
    outcomes: &[FileMoveOutcome],
    folder: Option<TitleFolderWrite>,
    closed_at: DateTime<Utc>,
) -> Result<bool, FileJournalCloseError> {
    let batch_id = batch.id.clone();
    let title_id = batch.title_id.clone();
    let outcomes = outcomes.to_vec();
    let body_finished = Arc::new(AtomicBool::new(false));
    let scope = TitleFolderWriteScope::open();
    let proof = scope.proof();
    SqlRuntime::run_in_transaction(datastore, "close_file_move_level", |tx| {
        body_finished.store(false, Ordering::Relaxed);
        let body_finished = Arc::clone(&body_finished);
        let proof = proof.clone();
        let folder = folder.clone();
        let batch_id = batch_id.clone();
        let title_id = title_id.clone();
        let outcomes = outcomes.clone();
        Box::pin(async move {
            if matches!(tx, SqlTx::Postgres(_)) {
                if folder.is_some() {
                    lock_title_folder_writes_tx(tx, &title_id).await?;
                }
                SqlRuntime::fetch_optional(
                    SqlExec::Tx(tx),
                    "SELECT id FROM titles WHERE id = {} FOR NO KEY UPDATE",
                    &[SqlArg::Text(title_id)],
                )
                .await?;
            }
            write_outcomes(tx, &batch_id, &outcomes, closed_at).await?;

            let mut folder_refused = false;
            if let Some(folder) = folder {
                tx.execute("SAVEPOINT file_move_folder", &[]).await?;
                if let Err(error) = assign_title_folders_tx(tx, &proof, &[folder]).await {
                    tx.execute("ROLLBACK TO SAVEPOINT file_move_folder", &[])
                        .await?;
                    let Some(reason) = error.validation_reason() else {
                        return Err(AppError::RepositoryFailed {
                            message: error.to_string(),
                            reason: scryer_application::file_journal::refusal::FOLDER_RETRY,
                        });
                    };
                    let ids = outcomes
                        .iter()
                        .map(|op| op.intent.id.as_str())
                        .collect::<Vec<_>>();
                    let id_list = match tx {
                        SqlTx::Sqlite(_) => "SELECT value FROM json_each({})",
                        SqlTx::Postgres(_) => "SELECT jsonb_array_elements_text({})",
                    };
                    tx.execute(
                        &format!(
                            "UPDATE ps_file_operations SET reason_code = {{}}
                                  WHERE id IN ({id_list}) AND reason_code IS NULL"
                        ),
                        &[
                            SqlArg::Text(reason.into()),
                            SqlArg::Json(serde_json::json!(ids)),
                        ],
                    )
                    .await?;
                    folder_refused = true;
                }
                tx.execute("RELEASE SAVEPOINT file_move_folder", &[])
                    .await?;
            }
            use scryer_application::file_journal::FileMoveState;
            if outcomes
                .iter()
                .all(|outcome| outcome.state == FileMoveState::Open)
            {
                body_finished.store(true, Ordering::Relaxed);
                return Ok(folder_refused);
            }
            let moved = outcomes
                .iter()
                .any(|outcome| outcome.state == FileMoveState::Done);
            tx.execute(
                "UPDATE ps_file_batches AS b
                 SET had_moves = CASE WHEN b.had_moves = 1 OR {} = 1 THEN 1 ELSE 0 END,
                     closed_at = CASE WHEN NOT EXISTS (
                        SELECT 1 FROM ps_file_operations AS op
                        WHERE op.batch_id = b.id AND op.closed_at IS NULL
                     ) THEN {} ELSE NULL END
                 WHERE id = {} AND closed_at IS NULL",
                &[
                    SqlArg::I32(i32::from(moved)),
                    time_arg(matches!(tx, SqlTx::Postgres(_)), closed_at),
                    SqlArg::Text(batch_id),
                ],
            )
            .await?;
            body_finished.store(true, Ordering::Relaxed);
            Ok(folder_refused)
        })
    })
    .await
    .map_err(|error| {
        if body_finished.load(Ordering::Relaxed) {
            FileJournalCloseError::CommitUnknown(error)
        } else {
            FileJournalCloseError::BeforeCommit(error)
        }
    })
}

async fn write_outcomes(
    tx: &mut SqlTx<'_>,
    batch_id: &str,
    outcomes: &[FileMoveOutcome],
    closed_at: DateTime<Utc>,
) -> AppResult<()> {
    let terminal = outcomes
        .iter()
        .filter(|outcome| outcome.state != scryer_application::file_journal::FileMoveState::Open)
        .collect::<Vec<_>>();
    let pending = outcomes
        .iter()
        .filter(|outcome| outcome.state == scryer_application::file_journal::FileMoveState::Open)
        .collect::<Vec<_>>();
    let data =
        serde_json::to_value(&terminal).map_err(|error| AppError::Repository(error.to_string()))?;
    let input = match tx {
        SqlTx::Sqlite(_) => {
            "SELECT value ->> 'id' AS id, value ->> 'state' AS state,
            value ->> 'reason_code' AS reason_code FROM json_each({})"
        }
        SqlTx::Postgres(_) => {
            "SELECT value ->> 'id' AS id, value ->> 'state' AS state,
            value ->> 'reason_code' AS reason_code FROM jsonb_array_elements({})"
        }
    };
    if !pending.is_empty() {
        let data = serde_json::to_value(pending)
            .map_err(|error| AppError::Repository(error.to_string()))?;
        tx.execute(
            &format!(
                "WITH outcomes AS ({input})
                UPDATE ps_file_operations AS op SET reason_code = o.reason_code
                FROM outcomes AS o WHERE op.id = o.id AND op.batch_id = {{}}
                AND op.closed_at IS NULL
                AND COALESCE(op.reason_code, '') <> COALESCE(o.reason_code, '')"
            ),
            &[SqlArg::Json(data), SqlArg::Text(batch_id.into())],
        )
        .await?;
    }
    if terminal.is_empty() {
        return Ok(());
    }
    // Claim this exact set of rows before applying any catalog changes.
    // A concurrent closer or a stale caller cannot apply them twice.
    let changed = tx
        .execute(
            &format!(
                "WITH outcomes AS ({input})
           UPDATE ps_file_operations AS op SET state = o.state,
           reason_code = o.reason_code, closed_at = {}
           FROM outcomes AS o WHERE op.id = o.id
           AND op.batch_id = {} AND op.closed_at IS NULL",
                "{}", "{}"
            ),
            &[
                SqlArg::Json(data.clone()),
                time_arg(matches!(tx, SqlTx::Postgres(_)), closed_at),
                SqlArg::Text(batch_id.into()),
            ],
        )
        .await?;
    if changed != terminal.len() as u64 {
        return Err(AppError::Repository(
            "file journal outcomes no longer match open intents".into(),
        ));
    }

    let mut expected_files = 0;
    let mut expected_collections = 0;
    for outcome in outcomes
        .iter()
        .filter(|outcome| outcome.state == scryer_application::file_journal::FileMoveState::Done)
    {
        expected_files += usize::from(outcome.intent.file_id.is_some());
        expected_collections += usize::from(outcome.intent.collection_id.is_some());
    }
    let args = [SqlArg::Json(data), SqlArg::Text(batch_id.into())];
    // Use the paths and identities of the persisted intent, never the
    // paths presented by the caller. Update only its original owner.
    let occupied = SqlRuntime::fetch_optional(
        SqlExec::Tx(tx),
        &format!(
            "WITH outcomes AS ({input})
            SELECT 1 FROM ps_file_operations AS op JOIN outcomes AS o ON o.id = op.id
            JOIN media_files AS incumbent ON incumbent.file_path = op.destination_path
            WHERE op.batch_id = {{}} AND op.state = 'done' AND op.file_id IS NOT NULL
              AND incumbent.id <> op.file_id LIMIT 1"
        ),
        &args,
    )
    .await?
    .is_some();
    if occupied {
        return Err(catalog_conflict());
    }
    // PrimeScryer: the catalog still has the names these files had.
    let renamed = outcomes
        .iter()
        .filter(|outcome| outcome.state == scryer_application::file_journal::FileMoveState::Done)
        .filter_map(|outcome| outcome.intent.file_id.clone())
        .collect::<Vec<_>>();
    let unkept = super::release::read_unkept_releases_tx(tx, &renamed).await?;
    let files = tx
        .execute(
            &format!(
                "WITH outcomes AS ({input})
         UPDATE media_files AS f SET file_path = op.destination_path
         FROM ps_file_operations AS op JOIN outcomes AS o ON o.id = op.id
         WHERE op.batch_id = {{}} AND op.state = 'done'
           AND f.id = op.file_id AND f.title_id = op.title_id
           AND f.file_path IN (op.source_path, op.destination_path)"
            ),
            &args,
        )
        .await?;
    let collections = tx
        .execute(
            &format!(
                "WITH outcomes AS ({input})
         UPDATE collections AS c SET ordered_path = op.destination_path
         FROM ps_file_operations AS op JOIN outcomes AS o ON o.id = op.id
         WHERE op.batch_id = {{}} AND op.state = 'done'
           AND c.id = op.collection_id AND c.title_id = op.title_id
           AND c.ordered_path IN (op.source_path, op.destination_path)"
            ),
            &args,
        )
        .await?;
    if files != expected_files as u64 || collections != expected_collections as u64 {
        return Err(catalog_conflict());
    }
    super::release::insert_unkept_releases_tx(tx, &unkept).await?;
    let companions = outcomes
        .iter()
        .filter(|outcome| {
            outcome.state == scryer_application::file_journal::FileMoveState::Done
                && outcome.intent.primary_operation_id.is_some()
                && !scryer_application::stored_paths::paths_match(
                    &outcome.intent.source_path,
                    &outcome.intent.destination_path,
                )
        })
        .collect::<Vec<_>>();
    if !companions.is_empty() {
        repoint_subtitles(tx, &companions).await?;
    }
    Ok(())
}

async fn repoint_subtitles(tx: &mut SqlTx<'_>, companions: &[&FileMoveOutcome]) -> AppResult<()> {
    use scryer_application::stored_paths::path_identity_key;
    use std::collections::HashMap;

    let ids = companions
        .iter()
        .filter_map(|outcome| outcome.intent.primary_operation_id.as_deref())
        .collect::<Vec<_>>();
    let id_list = match tx {
        SqlTx::Sqlite(_) => "SELECT value FROM json_each({})",
        SqlTx::Postgres(_) => "SELECT jsonb_array_elements_text({})",
    };
    let subtitles = SqlRuntime::fetch_all(
        SqlExec::Tx(tx),
        &format!(
            "SELECT s.id, s.file_path, primary_move.id AS primary_id
                  FROM ps_file_operations AS primary_move
                  JOIN subtitle_downloads AS s ON s.media_file_id = primary_move.file_id
                  WHERE primary_move.id IN ({id_list})"
        ),
        &[SqlArg::Json(serde_json::json!(ids))],
    )
    .await?;
    let targets = companions
        .iter()
        .filter_map(|outcome| {
            let intent = &outcome.intent;
            Some((
                (
                    intent.primary_operation_id.as_deref()?,
                    path_identity_key(&intent.source_path)?,
                ),
                intent.destination_path.as_str(),
            ))
        })
        .collect::<HashMap<_, _>>();
    let mut writes = Vec::new();
    for subtitle in subtitles {
        let current = subtitle.text("file_path")?;
        if let Some(key) = path_identity_key(&current) {
            let primary_id = subtitle.text("primary_id")?;
            if let Some(new_path) = targets.get(&(primary_id.as_str(), key)) {
                writes.push(ReconciledMediaPath {
                    id: subtitle.text("id")?,
                    previous: current,
                    destination: (*new_path).to_string(),
                    previous_volume: None,
                    destination_volume: None,
                });
            }
        }
    }
    write_reconciled_paths(tx, "subtitle_downloads", "file_path", &writes, None).await?;
    Ok(())
}

pub(super) async fn write_reconciled_paths(
    tx: &mut SqlTx<'_>,
    table: &'static str,
    column: &'static str,
    writes: &[ReconciledMediaPath],
    title_id: Option<&str>,
) -> AppResult<u64> {
    if writes.is_empty() {
        return Ok(0);
    }
    let rows = match tx {
        SqlTx::Sqlite(_) => "json_each({})",
        SqlTx::Postgres(_) => "jsonb_array_elements({})",
    };
    let mut args = vec![SqlArg::Json(serde_json::json!(writes))];
    let scope = if let Some(title_id) = title_id {
        args.push(SqlArg::Text(title_id.to_string()));
        "AND target.title_id = {}"
    } else {
        ""
    };
    let volume = if table == "media_files" {
        ", link_volume = v.value ->> 'destination_volume'"
    } else {
        ""
    };
    tx.execute(
        &format!(
            "UPDATE {table} AS target SET {column} = v.value ->> 'destination'{volume}
                   FROM {rows} AS v
                   WHERE target.id = v.value ->> 'id' AND target.{column} = v.value ->> 'previous' {scope}"
        ),
        &args,
    )
    .await
}

/// Identify a refused principal and its companions after a level write
/// failed. The enclosing savepoint always rolls back, including accepted
/// probe writes. Only the subsequent close persists the surviving moves.
pub(super) async fn refused_groups(
    datastore: &StoreDatastore,
    batch_id: &str,
    groups: &[Vec<FileMoveOutcome>],
    now: DateTime<Utc>,
) -> AppResult<Vec<usize>> {
    SqlRuntime::run_in_transaction(datastore, "probe_file_move_groups", |tx| {
        let batch_id = batch_id.to_owned();
        let groups = groups.to_vec();
        Box::pin(async move {
            tx.execute("SAVEPOINT file_move_probe", &[]).await?;
            let mut refused = Vec::new();
            for (index, group) in groups.iter().enumerate() {
                tx.execute("SAVEPOINT file_move_group", &[]).await?;
                if write_outcomes(tx, &batch_id, group, now).await.is_err() {
                    tx.execute("ROLLBACK TO SAVEPOINT file_move_group", &[])
                        .await?;
                    refused.push(index);
                }
                tx.execute("RELEASE SAVEPOINT file_move_group", &[]).await?;
            }
            tx.execute("ROLLBACK TO SAVEPOINT file_move_probe", &[])
                .await?;
            tx.execute("RELEASE SAVEPOINT file_move_probe", &[]).await?;
            Ok(refused)
        })
    })
    .await
}

fn catalog_conflict() -> AppError {
    AppError::RepositoryFailed {
        message: "The rename's catalog row moved, disappeared, or its destination is occupied"
            .into(),
        reason: scryer_application::file_journal::refusal::CATALOG_CONFLICT,
    }
}

pub(super) enum OpenBatchFilter {
    After,
    Id,
    Title,
}

pub(super) async fn next_open(
    datastore: &StoreDatastore,
    after: &str,
    filter: OpenBatchFilter,
) -> AppResult<Option<FileMoveBatch>> {
    let condition = match filter {
        OpenBatchFilter::After => "id > {}",
        OpenBatchFilter::Id => "id = {}",
        OpenBatchFilter::Title => "title_id = {}",
    };
    let rows = SqlRuntime::fetch_all(
        datastore.read_exec(),
        &format!("SELECT b.id AS batch_id, b.title_id, b.actor_user_id, b.destination_folder,
                b.created_at, b.had_moves, op.id, op.sequence, op.stage, op.file_id, op.collection_id,
                op.primary_operation_id, op.source_path, op.destination_path, op.intermediate_path, op.size_bytes, op.reason_code
         FROM (SELECT id, title_id, actor_user_id, destination_folder, created_at, had_moves
               FROM ps_file_batches WHERE closed_at IS NULL AND {condition}
               ORDER BY id LIMIT 1) AS b
         JOIN ps_file_operations AS op ON op.batch_id = b.id AND op.closed_at IS NULL
         ORDER BY op.stage, op.sequence"),
        &[SqlArg::Text(after.into())],
    ).await?;
    let Some(first) = rows.first() else {
        return Ok(None);
    };
    let created_at = first.timestamp("created_at")?;
    let operations = rows
        .iter()
        .map(|row| {
            Ok(scryer_application::file_journal::FileMoveIntent {
                id: row.text("id")?,
                sequence: row.i64("sequence")?,
                stage: row.i64("stage")?,
                file_id: row.opt_text("file_id")?,
                collection_id: row.opt_text("collection_id")?,
                primary_operation_id: row.opt_text("primary_operation_id")?,
                source_path: row.text("source_path")?,
                destination_path: row.text("destination_path")?,
                intermediate_path: row.opt_text("intermediate_path")?,
                size_bytes: row.opt_i64("size_bytes")?,
                previous_reason: row.opt_text("reason_code")?,
            })
        })
        .collect::<AppResult<Vec<_>>>()?;
    Ok(Some(FileMoveBatch {
        id: first.text("batch_id")?,
        title_id: first.text("title_id")?,
        actor_user_id: first.opt_text("actor_user_id")?,
        had_moves: first.i32("had_moves")? != 0,
        destination_folder: first.opt_text("destination_folder")?,
        created_at,
        operations,
    }))
}

pub(super) async fn prune(datastore: &StoreDatastore, before: DateTime<Utc>) -> AppResult<()> {
    let cutoff = time_arg(matches!(datastore, StoreDatastore::Postgres { .. }), before);
    let eligible = "SELECT id FROM ps_file_batches AS b
                    WHERE b.closed_at < {} AND NOT EXISTS (
                        SELECT 1 FROM ps_file_operations AS pending
                        WHERE pending.batch_id = b.id AND pending.closed_at IS NULL
                    )";
    if SqlRuntime::fetch_optional(
        datastore.read_exec(),
        &format!("{eligible} LIMIT 1"),
        std::slice::from_ref(&cutoff),
    )
    .await?
    .is_none()
    {
        return Ok(());
    }
    SqlRuntime::run_in_transaction(datastore, "prune_closed_file_move_batches", |tx| {
        let cutoff = cutoff.clone();
        Box::pin(async move {
            tx.execute(
                &format!(
                    "DELETE FROM ps_file_operations WHERE closed_at IS NOT NULL
                          AND batch_id IN ({eligible})"
                ),
                std::slice::from_ref(&cutoff),
            )
            .await?;
            tx.execute(
                &format!("DELETE FROM ps_file_batches WHERE id IN ({eligible})"),
                &[cutoff],
            )
            .await?;
            Ok(())
        })
    })
    .await
}

pub(super) async fn list(
    datastore: &StoreDatastore,
    libraries: &[String],
    filter: &scryer_application::file_journal::FileOperationFilter,
) -> AppResult<Vec<scryer_application::file_journal::FileOperationRecord>> {
    let library_ids = match datastore {
        StoreDatastore::Sqlite { .. } => "SELECT value FROM json_each({})",
        StoreDatastore::Postgres { .. } => "SELECT jsonb_array_elements_text({})",
    };
    let mut sql = format!(
        "SELECT op.id, op.batch_id, op.sequence, op.title_id, op.file_id,
               op.primary_operation_id, op.kind, op.state, op.source_path,
               op.destination_path, op.intermediate_path, op.reason_code, op.created_at, op.closed_at
         FROM ps_file_operations AS op JOIN titles AS t ON t.id = op.title_id
         WHERE t.library_id IN ({library_ids})"
    );
    let mut args = vec![SqlArg::Json(serde_json::json!(libraries))];
    let postgres = matches!(datastore, StoreDatastore::Postgres { .. });
    for (condition, value) in [
        (" AND op.created_at >= {}", filter.from),
        (" AND op.created_at < {}", filter.until),
    ] {
        if let Some(value) = value {
            sql.push_str(condition);
            args.push(time_arg(postgres, value));
        }
    }
    for (condition, value) in [
        (" AND op.title_id = {}", filter.title_id.clone()),
        (" AND op.batch_id = {}", filter.batch_id.clone()),
        (" AND op.kind = {}", filter.kind.clone()),
        (" AND op.state = {}", filter.state.clone()),
    ] {
        if let Some(value) = value {
            sql.push_str(condition);
            args.push(SqlArg::Text(value));
        }
    }
    sql.push_str(" ORDER BY op.created_at DESC, op.id DESC LIMIT {} OFFSET {}");
    args.push(SqlArg::I64(filter.limit.unwrap_or(51).min(201) as i64));
    args.push(SqlArg::I64(
        i64::try_from(filter.offset).unwrap_or(i64::MAX),
    ));
    SqlRuntime::fetch_all(datastore.read_exec(), &sql, &args)
        .await?
        .iter()
        .map(|row| {
            Ok(scryer_application::file_journal::FileOperationRecord {
                id: row.text("id")?,
                batch_id: row.text("batch_id")?,
                sequence: row.i32("sequence")?,
                title_id: row.text("title_id")?,
                file_id: row.opt_text("file_id")?,
                primary_operation_id: row.opt_text("primary_operation_id")?,
                kind: row.text("kind")?,
                state: row.text("state")?,
                source_path: row.text("source_path")?,
                destination_path: row.text("destination_path")?,
                intermediate_path: row.opt_text("intermediate_path")?,
                reason_code: row.opt_text("reason_code")?,
                created_at: timestamp(row.timestamp("created_at")?),
                closed_at: row.opt_timestamp("closed_at")?.map(timestamp),
            })
        })
        .collect()
}
