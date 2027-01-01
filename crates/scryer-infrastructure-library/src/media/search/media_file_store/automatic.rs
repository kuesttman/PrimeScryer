use super::*;
use crate::workflow::stores::{append_prepared_domain_events_tx, prepare_domain_events};
use SqlArg::Text;
use scryer_application::primary_files::{
    ManualPrimaries, PrimaryBatch, PrimaryChanges, PrimaryEdit, PrimarySelection,
};
use scryer_domain::MediaFacet;

pub(super) async fn scopes(
    store: &MediaFileStore,
    changes: PrimaryChanges,
) -> AppResult<Vec<(String, Option<String>)>> {
    let ids = file_tags::json_values(matches!(store.datastore, StoreDatastore::Postgres { .. }));
    let mut result = changes
        .movies
        .into_iter()
        .map(|id| (id, None))
        .collect::<Vec<_>>();
    if !changes.files.is_empty() {
        for row in SqlRuntime::fetch_all(
            store.datastore.read_exec(),
            &format!(
                "SELECT mf.title_id, m.episode_id FROM media_files mf
             LEFT JOIN file_episode_map m ON m.file_id = mf.id
             WHERE mf.id IN ({ids})"
            ),
            &[SqlArg::Json(serde_json::json!(changes.files))],
        )
        .await?
        {
            result.push((row.text("title_id")?, row.opt_text("episode_id")?));
        }
    }
    if !changes.episodes.is_empty() {
        for row in SqlRuntime::fetch_all(
            store.datastore.read_exec(),
            &format!("SELECT title_id, id FROM episodes WHERE id IN ({ids})"),
            &[SqlArg::Json(serde_json::json!(changes.episodes))],
        )
        .await?
        {
            result.push((row.text("title_id")?, Some(row.text("id")?)));
        }
    }
    Ok(result)
}

pub(super) async fn page(
    store: &MediaFileStore,
    titles: &[String],
    after: Option<&(String, String)>,
) -> AppResult<Vec<(String, String)>> {
    if titles.is_empty() {
        return Ok(Vec::new());
    }
    let mut args = titles.iter().cloned().map(Text).collect::<Vec<_>>();
    let ids = placeholders(titles.len());
    let mut sql = format!("SELECT title_id,id FROM episodes WHERE title_id IN ({ids})");
    if let Some((title, id)) = after {
        // A tuple inequality after IN restarts at the first episode in SQLite.
        // Split the remaining part of the current show from the later shows
        // so both arms seek into ps_idx_primary_preview_episodes.
        sql.push_str(
            " AND title_id = {} AND id > {}
            UNION ALL SELECT title_id,id FROM episodes WHERE title_id > {}",
        );
        args.extend([Text(title.clone()), Text(id.clone()), Text(title.clone())]);
        sql.push_str(&format!(" AND title_id IN ({ids})"));
        args.extend(titles.iter().cloned().map(Text));
    }
    sql.push_str(" ORDER BY title_id,id LIMIT 201");
    SqlRuntime::fetch_all(store.datastore.read_exec(), &sql, &args)
        .await?
        .iter()
        .map(|row| Ok((row.text("title_id")?, row.text("id")?)))
        .collect()
}

pub(super) async fn select(
    store: &MediaFileStore,
    batch: PrimaryBatch,
) -> AppResult<PrimarySelection> {
    let batch = Arc::new(batch);
    // Idle passes stay off SQLite's writer gate and never take row locks
    // on Postgres. A proposal is only a hint: compare again under the locks.
    let edits = compare(&store.datastore, None, batch.clone()).await?;
    if !batch.apply || edits.is_empty() {
        return Ok(PrimarySelection {
            changes: edits.into_iter().map(|e| e.change).collect(),
            events: vec![],
        });
    }
    drop(edits);
    let datastore = store.datastore.clone();
    SqlRuntime::run_in_transaction(&store.datastore, "automatic_primary", move |tx| {
        let batch = batch.clone();
        let datastore = datastore.clone();
        Box::pin(async move {
            let edits = compare(&datastore, Some(tx), batch.clone()).await?;
            if edits.is_empty() {
                return Ok(PrimarySelection::default());
            }
            // Release the unique primary links before assigning their successors.
            for promote in [false, true] {
                write_roles(tx, &edits, promote).await?;
            }
            let events = edits.iter().map(|edit| batch.event(edit)).collect();
            let changes = edits.into_iter().map(|edit| edit.change).collect();
            let prepared = prepare_domain_events(events).await?;
            let events = append_prepared_domain_events_tx(tx, &prepared).await?;
            Ok(PrimarySelection { changes, events })
        })
    })
    .await
}

async fn rows(
    store: &StoreDatastore,
    tx: &mut Option<&mut SqlTx<'_>>,
    sql: &str,
    args: &[SqlArg],
) -> AppResult<Vec<SqlRow>> {
    match tx {
        Some(tx) => SqlRuntime::fetch_all(SqlExec::Tx(tx), sql, args).await,
        None => SqlRuntime::fetch_all(store.read_exec(), sql, args).await,
    }
}

async fn compare(
    store: &StoreDatastore,
    mut tx: Option<&mut SqlTx<'_>>,
    batch: Arc<PrimaryBatch>,
) -> AppResult<Vec<PrimaryEdit>> {
    let dialect = dialect_for_datastore(store);
    let postgres = matches!(dialect, SqlDialect::Postgres);
    let values = file_tags::json_values(postgres);
    let lock = if postgres && tx.is_some() {
        " ORDER BY id COLLATE \"C\" FOR NO KEY UPDATE"
    } else {
        ""
    };
    let ids = batch.titles.keys().collect::<Vec<_>>();
    let current = rows(
        store,
        &mut tx,
        &format!(
            "SELECT id, COALESCE(library_id,facet || '_default_library') AS owner, folder_path
         FROM titles WHERE id IN ({values}){lock}"
        ),
        &[SqlArg::Json(serde_json::json!(ids))],
    )
    .await?;
    let mut movies = Vec::new();
    let mut episodes = HashSet::new();
    for row in current {
        let id = row.text("id")?;
        let title = &batch.titles[&id];
        if title.library_id != row.text("owner")?
            || title.folder_path != row.opt_text("folder_path")?
        {
            continue;
        }
        if title.facet == MediaFacet::Movie {
            movies.push(id);
        } else if let Some(page) = batch.episodes.get(&id) {
            episodes.extend(page.iter().cloned());
        }
    }
    let (filter, args) = if !movies.is_empty() {
        (
            format!(
                "mf.title_id IN ({values})
            AND NOT EXISTS (SELECT 1 FROM file_episode_map m WHERE m.file_id = mf.id)
            AND NOT EXISTS (SELECT 1 FROM file_series_movie_link_map m WHERE m.file_id = mf.id)"
            ),
            vec![SqlArg::Json(serde_json::json!(movies))],
        )
    } else if !episodes.is_empty() {
        (
            format!(
                "mf.id IN (
                    SELECT m.file_id FROM file_episode_map m
                    JOIN episodes ep ON ep.id = m.episode_id
                    JOIN media_files f ON f.id = m.file_id
                    WHERE m.episode_id IN ({values}) AND ep.title_id = f.title_id
                    AND m.profile_slot = f.profile_slot
                )"
            ),
            vec![SqlArg::Json(serde_json::json!(episodes))],
        )
    } else {
        return Ok(Vec::new());
    };
    let lock = if postgres && tx.is_some() {
        " FOR UPDATE OF mf"
    } else {
        ""
    };
    let sql = format!(
        "SELECT {}, mf.role AS title_role,
        (SELECT {} FROM file_episode_map fem_all WHERE fem_all.file_id = mf.id) AS episode_ids_json,
        (SELECT {} FROM file_episode_map fem_all WHERE fem_all.file_id = mf.id) AS primary_episode_ids_json,
        (mf.bad_file_blocklist_id IS NOT NULL OR
            EXISTS (SELECT 1 FROM ps_episode_file_segments s WHERE s.file_id = mf.id)) AS protected
        FROM media_files mf WHERE {filter} AND {} ORDER BY mf.created_at DESC{lock}",
        media_file_select_columns(dialect, "NULL", "mf.role"),
        episode_ids_aggregate(dialect),
        primary_episode_ids_aggregate(dialect),
        live_media_file_predicate(dialect, "mf")
    );
    let files = rows(store, &mut tx, &sql, &args).await?;
    if files.is_empty() {
        return Ok(Vec::new());
    }
    let mut decoder = MediaFileRowDecoder::default();
    let (files, protected) = tokio::task::spawn_blocking(move || -> AppResult<_> {
        let mut protected = HashSet::new();
        let mut decoded = Vec::with_capacity(files.len());
        for row in files {
            if row.bool("protected")? {
                protected.insert(row.text("id")?);
            }
            decoded.push(row_to_episode_scoped_media_file(&mut decoder, &row)?);
        }
        Ok((decoded, protected))
    })
    .await
    .map_err(repo_err)??;
    let file_ids = files.iter().map(|f| &f.media_file.id).collect::<Vec<_>>();
    let mut manual = ManualPrimaries::new();
    // preview() considers a preference only when the row still holds the
    // primary role for the exact scope. Discard stale slot/title matches.
    let choices = format!(
        "SELECT p.file_id, p.title_id, p.scope FROM ps_manual_primaries p
         JOIN media_files mf ON mf.id = p.file_id AND mf.title_id = p.title_id
             AND mf.profile_slot = p.profile_slot
         WHERE p.file_id IN ({values})"
    );
    let args = [SqlArg::Json(serde_json::json!(file_ids))];
    for row in rows(store, &mut tx, &choices, &args).await? {
        manual
            .entry(row.text("file_id")?)
            .or_insert((row.text("title_id")?, HashSet::new()))
            .1
            .insert(row.text("scope")?);
    }
    let mut runtimes = HashMap::new();
    let mut owners = HashMap::new();
    if !episodes.is_empty() {
        let span = files
            .iter()
            .flat_map(|f| &f.episode_ids)
            .collect::<HashSet<_>>();
        for row in rows(
            store,
            &mut tx,
            &format!("SELECT id,title_id,duration_seconds FROM episodes WHERE id IN ({values})"),
            &[SqlArg::Json(serde_json::json!(span))],
        )
        .await?
        {
            let id = row.text("id")?;
            owners.insert(id.clone(), row.text("title_id")?);
            if let Some(seconds) = row.opt_i64("duration_seconds")? {
                runtimes.insert(id, (seconds / 60) as i32);
            }
        }
    }
    tokio::task::spawn_blocking(move || {
        let mut edits = batch.evaluate(files, runtimes, manual, protected);
        // A moved or removed episode invalidates just that link. Keep the
        // full file span for scoring the other episodes of the same file.
        edits.retain(|edit| {
            edit.proposal
                .episode_id
                .as_ref()
                .is_none_or(|id| owners.get(id) == Some(&edit.proposal.title_id))
        });
        edits
    })
    .await
    .map_err(repo_err)
}

async fn write_roles(tx: &mut SqlTx<'_>, edits: &[PrimaryEdit], promote: bool) -> AppResult<()> {
    let (from, to) = if promote {
        ("additional", "primary")
    } else {
        ("primary", "additional")
    };
    for chunk in edits.chunks(512) {
        let mut movie = Vec::new();
        let mut links = Vec::new();
        for edit in chunk {
            let p = &edit.proposal;
            let id = if promote {
                &p.proposed_file_id
            } else if let Some(id) = &p.current_file_id {
                id
            } else {
                continue;
            };
            let slot = Text(p.profile_slot.as_str().to_string());
            if let Some(ep) = &p.episode_id {
                links.extend([Text(id.clone()), Text(ep.clone()), slot]);
            } else {
                movie.extend([Text(id.clone()), Text(p.title_id.clone()), slot]);
            }
        }
        for (table, key, args) in [
            ("media_files", "id,title_id", movie),
            ("file_episode_map", "file_id,episode_id", links),
        ] {
            if args.is_empty() {
                continue;
            }
            let count = args.len() / 3;
            let binds = vec!["({}, {}, {})"; count].join(",");
            let sql = format!(
                "UPDATE {table} SET role = '{to}' WHERE role = '{from}' AND ({key},profile_slot) IN (VALUES {binds})"
            );
            if tx.execute(&sql, &args).await? != count as u64 {
                return Err(AppError::validation_refused(
                    scryer_application::error_reasons::jobs::PRIMARY_SELECTION_CHANGED,
                    "primary file selection changed during update",
                ));
            }
        }
    }
    Ok(())
}
