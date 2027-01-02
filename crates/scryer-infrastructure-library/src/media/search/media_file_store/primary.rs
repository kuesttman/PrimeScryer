use super::*;
use SqlArg::Text;
use scryer_application::primary_files::{Coverage, ManualPrimaries, ManualPrimary};
use scryer_domain::DomainEvent;

pub(super) async fn change(
    tx: &mut SqlTx<'_>,
    request: ManualPrimary,
) -> AppResult<Option<DomainEvent>> {
    let title = &request.title.id;
    lock_title_numbering_tx(tx, title).await?;
    let postgres = matches!(tx, SqlTx::Postgres(_));
    let dialect = if postgres {
        SqlDialect::Postgres
    } else {
        SqlDialect::Sqlite
    };
    let live = live_media_file_predicate(dialect, "mf");
    let lock = if postgres { " FOR UPDATE OF mf" } else { "" };
    // Two rows distinguish a unique legacy match from an ambiguous one.
    // An explicit link uses the complete (file_id, series_movie_link_id) key.
    let mut args = vec![SqlArg::OptText(request.episode_id.clone())];
    let film_filter = if let Some(id) = &request.series_movie_link_id {
        args.push(Text(id.clone()));
        " AND f.series_movie_link_id = {}"
    } else {
        ""
    };
    args.extend([
        Text(request.file_id.clone()),
        Text(title.clone()),
        Text(request.title.library_id.clone()),
    ]);
    let sql = format!(
        "SELECT mf.file_path, mf.profile_slot, t.folder_path,
           (SELECT e.episode_id FROM file_episode_map e
             JOIN episodes ep ON ep.id = e.episode_id AND ep.title_id = mf.title_id
             WHERE e.file_id = mf.id AND e.profile_slot = mf.profile_slot
               AND e.episode_id = COALESCE({{}}, e.episode_id) ORDER BY e.episode_id LIMIT 1) AS episode_id,
           link.id AS film
         FROM media_files mf JOIN titles t ON t.id = mf.title_id
         LEFT JOIN file_series_movie_link_map f ON f.file_id = mf.id{film_filter}
         LEFT JOIN series_movie_links link ON link.id = f.series_movie_link_id
             AND link.series_title_id = mf.title_id
         WHERE mf.id = {{}} AND mf.title_id = {{}} AND {live}
           AND COALESCE(t.library_id, t.facet || '_default_library') = {{}} LIMIT 2{lock}");
    let matches = SqlRuntime::fetch_all(SqlExec::Tx(tx), &sql, &args).await?;
    let target = matches.first().ok_or_else(|| request.missing())?;
    if target.opt_text("folder_path")? != request.title.folder_path {
        return Err(request.missing());
    }
    let scope = request.coverage(
        target.opt_text("episode_id")?,
        target.opt_text("film")?,
        matches.len() > 1,
    )?;
    let profile = target.text("profile_slot")?;
    let key = [
        Text(title.clone()),
        Text(scope.key()),
        Text(profile.clone()),
    ];
    let pinned = SqlRuntime::fetch_optional(SqlExec::Tx(tx),
        "SELECT file_id FROM ps_manual_primaries WHERE title_id = {} AND scope = {} AND profile_slot = {}", &key)
        .await?.map(|r| r.text("file_id")).transpose()?;
    let already_pinned = pinned.as_ref() == Some(&request.file_id);
    if request.clear {
        if already_pinned {
            tx.execute("DELETE FROM ps_manual_primaries WHERE title_id = {} AND scope = {} AND profile_slot = {}", &key).await?;
        }
        return Ok(None);
    }
    let mut args = vec![Text(title.clone()), Text(profile.clone())];
    let condition = match &scope {
        Coverage::Episode(id) => {
            args.push(Text(id.clone()));
            args.push(Text(profile.clone()));
            let live_only = if request.expected_primary_file_id.is_some() {
                format!(" AND {live}")
            } else {
                String::new()
            };
            format!(
                "mf.id IN (SELECT e.file_id FROM file_episode_map e WHERE e.episode_id = {{}}
                AND e.role = 'primary' AND e.profile_slot = {{}}){live_only}"
            )
        }
        Coverage::SeriesMovie(id) => {
            args.push(Text(id.clone()));
            format!("mf.role = 'primary' AND {live} AND EXISTS (SELECT 1 FROM file_series_movie_link_map f
                WHERE f.file_id = mf.id AND f.series_movie_link_id = {{}})")
        }
        Coverage::Movie => format!("mf.role = 'primary' AND {live}"),
    };
    let previous = SqlRuntime::fetch_all(
        SqlExec::Tx(tx),
        &format!(
            "SELECT mf.id, mf.file_path FROM media_files mf
         WHERE mf.title_id = {{}} AND mf.profile_slot = {{}} AND {condition}{lock}"
        ),
        &args,
    )
    .await?
    .iter()
    .map(|r| Ok((r.text("id")?, r.text("file_path")?)))
    .collect::<AppResult<Vec<_>>>()?;
    let previous = request.previous_files(&target.text("file_path")?, previous)?;
    let selected = previous.contains(&request.file_id);
    let changed = !selected || previous.len() > 1;
    if !already_pinned {
        let [title, scope, slot] = key;
        tx.execute(
            "INSERT INTO ps_manual_primaries (title_id, scope, profile_slot, file_id)
            VALUES ({}, {}, {}, {}) ON CONFLICT (title_id, scope, profile_slot)
            DO UPDATE SET file_id = excluded.file_id",
            &[title, scope, slot, Text(request.file_id.clone())],
        )
        .await?;
    }
    if !changed {
        return Ok(None);
    }
    if let Coverage::Episode(id) = &scope {
        episode_segments::mark_role_edits(tx, std::slice::from_ref(id), &request.file_id).await?;
        if let Some(old) = previous.first() {
            let n = tx
                .execute(
                    "UPDATE file_episode_map SET role = 'additional'
                WHERE episode_id = {} AND profile_slot = {} AND role = 'primary' AND file_id = {}",
                    &[Text(id.clone()), Text(profile.clone()), Text(old.clone())],
                )
                .await?;
            if n != 1 {
                return Err(request.missing());
            }
        }
        let n = tx
            .execute(
                "UPDATE file_episode_map SET role = 'primary'
            WHERE episode_id = {} AND file_id = {} AND profile_slot = {}",
                &[
                    Text(id.clone()),
                    Text(request.file_id.clone()),
                    Text(profile),
                ],
            )
            .await?;
        if n != 1 {
            return Err(request.missing());
        }
    } else {
        let ids = file_tags::json_values(postgres);
        let n = tx
            .execute(
                &format!(
                    "UPDATE media_files
            SET role = CASE WHEN id = {{}} THEN 'primary' ELSE 'additional' END
            WHERE title_id = {{}} AND profile_slot = {{}} AND (id = {{}} OR id IN ({ids}))"
                ),
                &[
                    Text(request.file_id.clone()),
                    Text(title.clone()),
                    Text(profile),
                    Text(request.file_id.clone()),
                    SqlArg::Json(serde_json::json!(previous)),
                ],
            )
            .await?;
        if n != (previous.len() + usize::from(!selected)) as u64 {
            return Err(request.missing());
        }
    }
    let event = request.event(&scope, previous);
    crate::workflow::stores::append_domain_event_tx(tx, event)
        .await
        .map(Some)
}

/// Scan and import decisions may predate an operator choice. Check under
/// the same title lock, before touching either segment metadata or roles.
pub(super) async fn guard_episode_choices(
    tx: &mut SqlTx<'_>,
    title_id: &str,
    episodes: &[String],
    chosen: &str,
) -> AppResult<()> {
    use scryer_application::{RefusalFact, episode_file_reassign_refusal as refusal};
    let postgres = matches!(tx, SqlTx::Postgres(_));
    let dialect = if postgres {
        SqlDialect::Postgres
    } else {
        SqlDialect::Sqlite
    };
    let values = file_tags::json_values(postgres);
    let live = live_media_file_predicate(dialect, "mf");
    let pinned = SqlRuntime::fetch_optional(
        SqlExec::Tx(tx),
        &format!(
            "SELECT e.episode_id, p.file_id FROM file_episode_map e
             JOIN ps_manual_primaries p ON p.file_id = e.file_id
                 AND e.episode_id = substr(p.scope, 9) AND p.profile_slot = e.profile_slot
             JOIN media_files mf ON mf.id = p.file_id AND mf.title_id = p.title_id
                 AND mf.profile_slot = p.profile_slot
             WHERE p.scope IN (SELECT 'episode:' || requested.value FROM ({values}) requested)
                 AND e.role = 'primary' AND p.title_id = {{}}
                 AND p.profile_slot = {PRIMARY_FILE_PROFILE_SLOT_SQL}
                 AND p.file_id <> {{}} AND {live} LIMIT 1"
        ),
        &[
            SqlArg::Json(serde_json::json!(episodes)),
            Text(title_id.to_owned()),
            Text(chosen.to_owned()),
            Text(chosen.to_owned()),
        ],
    )
    .await?;
    if let Some(row) = pinned {
        return Err(AppError::validation_refused_with_facts(
            refusal::PRIMARY_CONFLICT,
            "the episode already has a manually selected primary file",
            vec![
                RefusalFact::new(refusal::CONFLICTING_FILE_ID_FACT, row.text("file_id")?),
                RefusalFact::new(refusal::EPISODE_ID_FACT, row.text("episode_id")?),
            ],
        ));
    }
    Ok(())
}

pub(super) async fn choices(
    store: &MediaFileStore,
    file_ids: &[String],
) -> AppResult<ManualPrimaries> {
    let mut result = ManualPrimaries::new();
    let (files, size) = store.title_id_statements(file_ids);
    for chunk in files.chunks(size) {
        let sql = format!("SELECT p.file_id, p.title_id, p.scope FROM ps_manual_primaries p
            JOIN media_files mf ON mf.id = p.file_id AND mf.title_id = p.title_id AND mf.profile_slot = p.profile_slot
            WHERE p.file_id IN ({}) AND {} AND (
              (p.scope = '' AND mf.role = 'primary')
              OR (mf.role = 'primary' AND EXISTS (SELECT 1 FROM file_series_movie_link_map f
                WHERE f.file_id = mf.id AND p.scope = 'film:' || f.series_movie_link_id))
              OR EXISTS (SELECT 1 FROM file_episode_map e WHERE e.file_id = mf.id
                AND e.episode_id = substr(p.scope, 9) AND p.scope LIKE 'episode:%'
                AND e.profile_slot = mf.profile_slot AND e.role = 'primary'))",
            placeholders(chunk.len()), live_media_file_predicate_for(&store.datastore,"mf"));
        let args = chunk.iter().cloned().map(Text).collect::<Vec<_>>();
        for row in SqlRuntime::fetch_all(store.datastore.read_exec(), &sql, &args).await? {
            result
                .entry(row.text("file_id")?)
                .or_insert((row.text("title_id")?, HashSet::new()))
                .1
                .insert(row.text("scope")?);
        }
    }
    Ok(result)
}
