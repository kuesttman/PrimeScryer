use chrono::{SecondsFormat, Utc};
use scryer_application::location::merge::map::MergeIdentityMap;
use scryer_application::missing_inventory::{
    MAX_PRIORITY_TARGETS, MovieFileReview, MovieFileReviewKey, MovieFileReviewReason,
    PriorityTarget, Window, refusal, scope_not_found,
};
use scryer_application::{AppError, AppResult};
use scryer_domain::{
    DomainEventActorKind, DomainEventPayload, DomainEventStream, Id, MediaFacet,
    MovieFileReviewChangedEventData, NewDomainEvent, User,
};

use super::{
    ACTIVE, InventorySql, MOVIE_REVIEW_SIZE_MATCHES, id_scope, live_media_file_predicate_for,
};
use crate::media::shows::store::{EpisodeLock, lock_episodes_tx};
use crate::queries::sql_runtime::{SqlArg, SqlExec, SqlRuntime, SqlTx, StoreDatastore};
use crate::workflow::stores::append_domain_event_tx;

/// Purge marks and listed offers when the existing catalog workflow permanently removes their titles.
pub(crate) async fn remove_title_editorial(
    tx: &mut SqlTx<'_>,
    title_ids: &[String],
) -> AppResult<()> {
    if title_ids.is_empty() {
        return Ok(());
    }
    let placeholders = vec!["{}"; title_ids.len()].join(", ");
    let args: Vec<_> = title_ids.iter().cloned().map(SqlArg::Text).collect();
    for table in [
        "ps_missing_priorities",
        "ps_missing_movie_file_reviews",
        "ps_missing_offers",
    ] {
        tx.execute(
            &format!("DELETE FROM {table} WHERE title_id IN ({placeholders})"),
            &args,
        )
        .await?;
    }
    Ok(())
}

pub(crate) async fn copy_title_editorial_for_merge(
    tx: &mut SqlTx<'_>,
    map: &MergeIdentityMap,
) -> AppResult<()> {
    let source = &map.source_title_id;
    let destination = &map.destination_title_id;
    tx.execute(
        "INSERT INTO ps_missing_movie_file_reviews
             (title_id, file_id, size_bytes, reason, recorded_by, recorded_at)
         SELECT {}, file_id, size_bytes, reason, recorded_by, recorded_at
           FROM ps_missing_movie_file_reviews WHERE title_id = {}
         ON CONFLICT (title_id, file_id) DO NOTHING",
        &[
            SqlArg::Text(destination.clone()),
            SqlArg::Text(source.clone()),
        ],
    )
    .await?;
    tx.execute(
        "INSERT INTO ps_missing_priorities (scope_key, title_id, episode_id, updated_by, updated_at)
         SELECT 'movie:' || t.id, t.id, NULL, p.updated_by, p.updated_at
           FROM ps_missing_priorities p CROSS JOIN titles t
          WHERE p.scope_key = {} AND t.id = {} AND t.facet = 'movie'
         ON CONFLICT (scope_key) DO NOTHING",
        &[
            SqlArg::Text(format!("movie:{source}")),
            SqlArg::Text(destination.clone()),
        ],
    )
    .await?;

    if !map.episodes.is_empty() {
        // One bind for the entire map, with a primary-key probe per mapped episode.
        let mapping = match tx {
            SqlTx::Sqlite(_) => "json_each({}) m",
            SqlTx::Postgres(_) => "jsonb_each_text({}) m",
        };
        tx.execute(
            &format!(
                "INSERT INTO ps_missing_priorities (scope_key, title_id, episode_id, updated_by, updated_at)
                 SELECT 'episode:' || e.id, e.title_id, e.id, p.updated_by, p.updated_at
                   FROM {mapping} CROSS JOIN ps_missing_priorities p CROSS JOIN episodes e
                  WHERE p.scope_key = 'episode:' || m.key AND p.title_id = {{}}
                    AND e.id = m.value AND e.title_id = {{}}
                  ORDER BY p.scope_key ON CONFLICT (scope_key) DO NOTHING"
            ),
            &[
                SqlArg::Json(serde_json::json!(&map.episodes)),
                SqlArg::Text(source.clone()),
                SqlArg::Text(destination.clone()),
            ],
        )
        .await?;
    }
    Ok(())
}

// The destination review wins. Without one, the review with the lowest title ID is kept.
// Binds: destination title, file, destination title.
const COPY_REASSIGNED_REVIEW_SQL: &str = "INSERT INTO ps_missing_movie_file_reviews
         (title_id, file_id, size_bytes, reason, recorded_by, recorded_at)
     SELECT {}, file_id, size_bytes, reason, recorded_by, recorded_at
       FROM ps_missing_movie_file_reviews WHERE file_id = {} AND title_id <> {}
      ORDER BY title_id LIMIT 1
     ON CONFLICT (title_id, file_id) DO NOTHING";

// Binds: file, destination title.
pub(super) const DELETE_REASSIGNED_REVIEWS_SQL: &str =
    "DELETE FROM ps_missing_movie_file_reviews WHERE file_id = {} AND title_id <> {}";

/// Move the review of a catalogued file to the title that now owns it.
pub(crate) async fn move_movie_file_review(
    tx: &mut SqlTx<'_>,
    destination: &str,
    file_id: &str,
) -> AppResult<()> {
    let destination = SqlArg::Text(destination.into());
    let file = SqlArg::Text(file_id.into());
    tx.execute(
        COPY_REASSIGNED_REVIEW_SQL,
        &[destination.clone(), file.clone(), destination.clone()],
    )
    .await?;
    tx.execute(DELETE_REASSIGNED_REVIEWS_SQL, &[file, destination])
        .await?;
    Ok(())
}

pub(crate) async fn set_priority(
    datastore: &StoreDatastore,
    library_ids: &[String],
    targets: Vec<PriorityTarget>,
    high: bool,
    actor_id: &str,
) -> AppResult<u64> {
    if !(1..=MAX_PRIORITY_TARGETS).contains(&targets.len()) || library_ids.is_empty() {
        return Err(scope_not_found());
    }
    let (library_scope, library_arg) = id_scope(datastore, "t.library_id", library_ids);
    let values =
        vec!["(CAST({} AS TEXT), CAST({} AS TEXT), CAST({} AS TEXT))"; targets.len()].join(", ");
    let batch = format!("WITH requested(scope_key, title_id, episode_id) AS (VALUES {values})");
    let mut target_args = Vec::with_capacity(targets.len() * 3);
    for target in &targets {
        target_args.extend([
            SqlArg::Text(target.scope_key()),
            SqlArg::Text(target.title_id.clone()),
            SqlArg::OptText(target.episode_id.clone()),
        ]);
    }
    let actor_id = actor_id.to_string();
    let now = Utc::now();
    SqlRuntime::run_in_transaction(datastore, "set_missing_inventory_priority", move |tx| {
        let batch = batch.clone();
        let mut args = target_args.clone();
        let library_arg = library_arg.clone();
        let library_scope = library_scope.clone();
        let actor_id = actor_id.clone();
        let episode_ids = targets
            .iter()
            .filter_map(|target| target.episode_id.clone())
            .collect();
        Box::pin(async move {
            let requested_count = args.len() / 3;
            args.push(library_arg);
            // Merge, rematch and title deletion lock titles before episodes.
            if matches!(tx, SqlTx::Postgres(_)) {
                let locks = format!(
                    "{batch} SELECT t.id FROM titles t
                     WHERE t.id IN (SELECT title_id FROM requested) AND {library_scope}
                     ORDER BY t.id COLLATE \"C\" FOR SHARE"
                );
                SqlRuntime::fetch_all(SqlExec::Tx(tx), &locks, &args).await?;
                lock_episodes_tx(tx, episode_ids, EpisodeLock::Reference).await?;
            }
            let valid_sql = format!(
                "{batch} SELECT r.scope_key FROM requested r
                 JOIN titles t ON t.id = r.title_id
                 WHERE {ACTIVE} AND {library_scope} AND (
                     (r.episode_id IS NULL AND t.facet = 'movie') OR
                     (r.episode_id IS NOT NULL AND t.facet IN ('series', 'anime')
                         AND EXISTS (SELECT 1 FROM episodes e
                             WHERE e.id = r.episode_id AND e.title_id = t.id))
                 )"
            );
            let accepted = SqlRuntime::fetch_all(SqlExec::Tx(tx), &valid_sql, &args).await?;
            if accepted.len() != requested_count {
                return Err(scope_not_found());
            }
            args.pop();

            let changed = if high {
                let updated_at =
                    tx.timestamp_text_arg(&now.to_rfc3339_opts(SecondsFormat::Millis, true))?;
                args.extend([SqlArg::Text(actor_id), updated_at]);
                let insert = format!(
                    "{batch} INSERT INTO ps_missing_priorities
                         (scope_key, title_id, episode_id, updated_by, updated_at)
                     SELECT scope_key, title_id, episode_id, {{}}, {{}} FROM requested
                     WHERE TRUE ORDER BY scope_key ON CONFLICT (scope_key) DO NOTHING"
                );
                tx.execute(&insert, &args).await?
            } else {
                let delete = format!(
                    "{batch} DELETE FROM ps_missing_priorities
                     WHERE scope_key IN (SELECT scope_key FROM requested)"
                );
                tx.execute(&delete, &args).await?
            };
            Ok(changed)
        })
    })
    .await
}

pub(crate) async fn set_review(
    datastore: &StoreDatastore,
    library_id: &str,
    title_id: &str,
    file_id: &str,
    reason: Option<MovieFileReviewReason>,
    actor: &User,
) -> AppResult<bool> {
    let title_id = title_id.to_string();
    let library_id = library_id.to_string();
    let file_id = file_id.to_string();
    let actor = actor.clone();
    let event_id = Id::new().0;
    let live = live_media_file_predicate_for(datastore, "mf");
    let now = Utc::now();
    SqlRuntime::run_in_transaction(datastore, "set_missing_movie_file_review", move |tx| {
        let title_id = title_id.clone();
        let library_id = library_id.clone();
        let file_id = file_id.clone();
        let actor = actor.clone();
        let live = live.clone();
        let event_id = event_id.clone();
        let title_lock = if matches!(tx, SqlTx::Postgres(_)) {
            "FOR NO KEY UPDATE OF t"
        } else {
            ""
        };
        Box::pin(async move {
            let title_sql = format!(
                "SELECT t.name FROM titles t WHERE t.id = {{}} AND t.library_id = {{}}
                   AND {ACTIVE} AND t.facet = 'movie' {title_lock}"
            );
            let title = SqlRuntime::fetch_optional(
                SqlExec::Tx(tx),
                &title_sql,
                &[SqlArg::Text(title_id.clone()), SqlArg::Text(library_id)],
            )
            .await?
            .ok_or_else(scope_not_found)?;
            let args = [SqlArg::Text(title_id.clone()), SqlArg::Text(file_id.clone())];
            let previous = SqlRuntime::fetch_optional(
                SqlExec::Tx(tx),
                "SELECT reason FROM ps_missing_movie_file_reviews WHERE title_id = {} AND file_id = {}",
                &args,
            ).await?.map(|row| row.text("reason")).transpose()?;
            let new_reason = reason.map(MovieFileReviewReason::as_str);

            if let Some(reason) = new_reason {
                let file_sql = format!(
                    "SELECT mf.size_bytes FROM media_files mf WHERE mf.title_id = {{}} AND mf.id = {{}}
                     AND {live}"
                );
                let Some(file) = SqlRuntime::fetch_optional(SqlExec::Tx(tx), &file_sql, &args).await?
                else {
                    if previous.as_deref() == new_reason {
                        return Ok(false);
                    }
                    return Err(AppError::validation_refused(
                        refusal::REVIEW_FILE_INVALID,
                        "The file is not a live copy of this movie",
                    ));
                };
                let recorded_at = tx.timestamp_text_arg(
                    &now.to_rfc3339_opts(SecondsFormat::Millis, true),
                )?;
                let args = [
                    args[0].clone(),
                    args[1].clone(),
                    SqlArg::I64(file.i64("size_bytes")?),
                    SqlArg::Text(reason.into()),
                    SqlArg::Text(actor.id.clone()),
                    recorded_at,
                ];
                let changed = tx.execute(
                    "INSERT INTO ps_missing_movie_file_reviews
                         (title_id, file_id, size_bytes, reason, recorded_by, recorded_at)
                     VALUES ({}, {}, {}, {}, {}, {})
                     ON CONFLICT (title_id, file_id) DO UPDATE SET size_bytes = excluded.size_bytes,
                         reason = excluded.reason,
                         recorded_by = excluded.recorded_by, recorded_at = excluded.recorded_at
                     WHERE ps_missing_movie_file_reviews.reason <> excluded.reason
                        OR ps_missing_movie_file_reviews.size_bytes <> excluded.size_bytes",
                    &args,
                ).await?;
                if changed == 0 {
                    return Ok(false);
                }
            } else {
                if previous.is_none() {
                    return Ok(false);
                }
                tx.execute(
                    "DELETE FROM ps_missing_movie_file_reviews WHERE title_id = {} AND file_id = {}",
                    &args,
                ).await?;
            }
            let event = NewDomainEvent {
                event_id,
                occurred_at: now,
                actor_kind: DomainEventActorKind::User,
                actor_user_id: Some(actor.id),
                actor_display_name: actor.username,
                title_id: Some(title_id.clone()),
                facet: Some(MediaFacet::Movie),
                correlation_id: None,
                causation_id: None,
                schema_version: 1,
                stream: DomainEventStream::Title { title_id },
                payload: DomainEventPayload::MovieFileReviewChanged(MovieFileReviewChangedEventData {
                    title_name: title.text("name")?,
                    file_id,
                    previous_reason: previous,
                    reason: new_reason.map(str::to_string),
                }),
            };
            append_domain_event_tx(tx, event).await?;
            Ok(true)
        })
    }).await
}

pub(crate) async fn reviews(
    datastore: &StoreDatastore,
    library_id: &str,
    title_id: &str,
    window: &Window<MovieFileReviewKey>,
) -> AppResult<Option<Vec<MovieFileReview>>> {
    let (sql, args) = review_page_sql(datastore, library_id, title_id, window)?;
    let rows = SqlRuntime::fetch_all(datastore.read_exec(), &sql, &args).await?;
    if rows.is_empty() {
        return Ok(None);
    }
    let mut reviews = Vec::with_capacity(rows.len());
    for row in &rows {
        if let Some(file_id) = row.opt_text("file_id")? {
            let reason = MovieFileReviewReason::from_stored(&row.text("reason")?)?;
            reviews.push(MovieFileReview {
                key: MovieFileReviewKey {
                    file_id,
                    recorded_at: row.timestamp("recorded_at")?,
                },
                reason,
                replacement_priority: reason == MovieFileReviewReason::CutConfirmed,
            });
        }
    }
    Ok(Some(reviews))
}

pub(super) fn review_page_sql(
    datastore: &StoreDatastore,
    library_id: &str,
    title_id: &str,
    window: &Window<MovieFileReviewKey>,
) -> AppResult<(String, Vec<SqlArg>)> {
    let mut args = vec![
        SqlArg::Text(title_id.into()),
        SqlArg::Text(library_id.into()),
        SqlArg::Text(title_id.into()),
    ];
    let mut seek = String::new();
    if let Some(after) = &window.after {
        seek.push_str("AND (r.recorded_at, r.file_id) < ({}, {})");
        args.push(
            datastore.timestamp_text_arg(
                &after
                    .recorded_at
                    .to_rfc3339_opts(SecondsFormat::Millis, true),
            )?,
        );
        args.push(SqlArg::Text(after.file_id.clone()));
    }
    args.push(SqlArg::I64(window.limit));
    let InventorySql {
        movie_file,
        live_media_file: live,
        per_row,
        ..
    } = InventorySql::new(datastore);
    // The scalar lookup yields NULL when the copy is gone and false when it has changed.
    let sql = format!(
        "WITH scope AS MATERIALIZED (
             SELECT t.id FROM titles t WHERE t.id = {{}} AND t.library_id = {{}}
               AND {ACTIVE} AND t.facet = 'movie'
         ), movie_missing AS MATERIALIZED (
             SELECT 1 FROM scope t WHERE NOT EXISTS (
                 SELECT 1 FROM media_files mf WHERE {movie_file} {per_row}
             )
         ), page AS (
             SELECT r.title_id, r.file_id, r.reason, r.recorded_at
             FROM ps_missing_movie_file_reviews r
             WHERE r.title_id = {{}} AND EXISTS (SELECT 1 FROM scope) {seek}
               AND COALESCE(
                   (SELECT {MOVIE_REVIEW_SIZE_MATCHES} FROM media_files mf
                    WHERE mf.id = r.file_id AND mf.title_id = r.title_id AND {live} {per_row}),
                   r.reason = 'CAM_REJECTED' AND EXISTS (SELECT 1 FROM movie_missing)
               )
             ORDER BY r.recorded_at DESC, r.file_id DESC LIMIT {{}}
         )
         SELECT page.* FROM scope LEFT JOIN page ON TRUE
         ORDER BY page.recorded_at DESC, page.file_id DESC"
    );
    Ok((sql, args))
}
