use std::collections::{HashMap, HashSet};

use async_trait::async_trait;
use scryer_application::file_tags::{
    CODE_TAKEN, DEFINITION_NOT_FOUND, EPISODE_SEGMENTS_TAG_ID, FILE_NOT_FOUND, FileTagAssignment,
    FileTagChange, FileTagDefinition, FileTagRepository, FileTagRow, FileTagSource,
    SYSTEM_IMMUTABLE, TaggedFileEpisode, TaggedFileEpisodePreview, TaggedMediaFile,
    TaggedMediaFileFilter, TaggedMediaFileSelection, computed_tag_immutable, is_file_tag_read_only,
};
use scryer_application::{AppError, AppResult, MediaFileAnalysis};
use scryer_domain::MediaFacet;

use super::{MediaFileStore, live_media_file_predicate_for, release::lock_titles_of_files_tx};
use crate::media::catalog_sources::time_arg;
use crate::queries::sql_runtime::{SqlArg, SqlExec, SqlRow, SqlRuntime, SqlTx, StoreDatastore};

const DEFINITION_COLUMNS: &str = "id, code, name, color, symbol, created_by";
const LIBRARY_ID: &str = "COALESCE(t.library_id, t.facet || '_default_library')";

pub(super) fn json_values(postgres: bool) -> &'static str {
    if postgres {
        "SELECT value FROM jsonb_array_elements_text({})"
    } else {
        "SELECT value FROM json_each({})"
    }
}

fn definition(row: &SqlRow) -> AppResult<FileTagDefinition> {
    Ok(FileTagDefinition {
        id: row.text("id")?,
        code: row.text("code")?,
        name: row.opt_text("name")?,
        color: row.text("color")?,
        symbol: row.text("symbol")?,
        created_by: row.opt_text("created_by")?,
    })
}

fn assignment(row: &SqlRow) -> AppResult<FileTagRow> {
    let definition = definition(row)?;
    let source = if definition.id == EPISODE_SEGMENTS_TAG_ID {
        FileTagSource::Computed
    } else {
        let rule_id = row.text("rule_id")?;
        if rule_id.is_empty() {
            FileTagSource::Manual
        } else {
            FileTagSource::Rule {
                rule_id,
                measure: row.text("measure")?,
                measured_value: row.opt_text("measured_value")?,
                threshold: row.opt_text("threshold")?,
            }
        }
    };
    let assigned_at = row
        .opt_timestamp("assigned_at")?
        .ok_or_else(|| AppError::Repository("missing file tag assignment timestamp".into()))?;
    Ok(FileTagRow {
        file_id: row.text("file_id")?,
        library_id: row.text("library_id")?,
        assignment: FileTagAssignment {
            definition,
            source,
            assigned_at,
        },
    })
}

fn write_lock(tx: &SqlTx<'_>) -> &'static str {
    match tx {
        SqlTx::Postgres(_) => " FOR UPDATE",
        SqlTx::Sqlite(_) => "",
    }
}

async fn lock_definition(tx: &mut SqlTx<'_>, id: &str) -> AppResult<SqlRow> {
    let lock = write_lock(tx);
    SqlRuntime::fetch_optional(
        SqlExec::Tx(tx),
        &format!("SELECT created_by FROM ps_file_tag_definitions WHERE id = {{}}{lock}"),
        &[SqlArg::Text(id.to_owned())],
    )
    .await?
    .ok_or_else(|| AppError::not_found_reason(DEFINITION_NOT_FOUND, "File tag definition"))
}

#[async_trait]
impl FileTagRepository for MediaFileStore {
    async fn list_definitions(&self, after: &str, limit: i64) -> AppResult<Vec<FileTagDefinition>> {
        SqlRuntime::fetch_all(
            self.datastore.read_exec(),
            &format!("SELECT {DEFINITION_COLUMNS} FROM ps_file_tag_definitions WHERE code > {{}} ORDER BY code LIMIT {{}}"),
            &[SqlArg::Text(after.to_owned()), SqlArg::I64(limit)],
        ).await?.iter().map(definition).collect()
    }

    async fn definitions_by_code(&self, codes: &[String]) -> AppResult<Vec<FileTagDefinition>> {
        if codes.is_empty() {
            return Ok(Vec::new());
        }
        let codes_sql = json_values(matches!(&self.datastore, StoreDatastore::Postgres { .. }));
        let sql = format!(
            "SELECT {DEFINITION_COLUMNS} FROM ps_file_tag_definitions WHERE code IN ({codes_sql})"
        );
        SqlRuntime::fetch_all(
            self.datastore.read_exec(),
            &sql,
            &[SqlArg::Json(serde_json::json!(codes))],
        )
        .await?
        .iter()
        .map(definition)
        .collect()
    }

    async fn create_definition(&self, tag: &FileTagDefinition) -> AppResult<FileTagDefinition> {
        let inserted = SqlRuntime::execute_write(
            &self.datastore,
            "create_file_tag",
            "INSERT INTO ps_file_tag_definitions (id, code, name, color, symbol, created_by)
             VALUES ({}, {}, {}, {}, {}, {}) ON CONFLICT DO NOTHING",
            vec![
                SqlArg::Text(tag.id.clone()),
                SqlArg::Text(tag.code.clone()),
                SqlArg::OptText(tag.name.clone()),
                SqlArg::Text(tag.color.clone()),
                SqlArg::Text(tag.symbol.clone()),
                SqlArg::OptText(tag.created_by.clone()),
            ],
        )
        .await?;
        if inserted == 0 {
            return Err(AppError::validation_refused(
                CODE_TAKEN,
                "This file tag code is already defined",
            ));
        }
        Ok(tag.clone())
    }

    async fn update_definition(
        &self,
        id: &str,
        name: Option<&str>,
        color: Option<&str>,
        symbol: Option<&str>,
    ) -> AppResult<FileTagDefinition> {
        if is_file_tag_read_only(id) {
            return Err(computed_tag_immutable());
        }
        let id = id.to_owned();
        let args = [name, color, symbol].map(|value| SqlArg::OptText(value.map(str::to_owned)));
        SqlRuntime::run_in_transaction(&self.datastore, "update_file_tag", move |tx| {
            let id = id.clone();
            let [name, color, symbol] = args.clone();
            Box::pin(async move {
                let locked = lock_definition(tx, &id).await?;
                if matches!(&name, SqlArg::OptText(Some(_)))
                    && locked.opt_text("created_by")?.is_none()
                {
                    return Err(AppError::validation_refused(
                        SYSTEM_IMMUTABLE,
                        "System file tag names come from their code",
                    ));
                }
                let row = SqlRuntime::fetch_optional(
                    SqlExec::Tx(tx),
                    &format!(
                        "UPDATE ps_file_tag_definitions SET name = COALESCE({{}}, name),
                              color = COALESCE({{}}, color), symbol = COALESCE({{}}, symbol)
                              WHERE id = {{}} RETURNING {DEFINITION_COLUMNS}"
                    ),
                    &[name, color, symbol, SqlArg::Text(id)],
                )
                .await?
                .ok_or_else(|| {
                    AppError::not_found_reason(DEFINITION_NOT_FOUND, "File tag definition")
                })?;
                definition(&row)
            })
        })
        .await
    }

    async fn delete_definition(&self, id: &str) -> AppResult<i64> {
        if is_file_tag_read_only(id) {
            return Err(computed_tag_immutable());
        }
        let id = id.to_owned();
        SqlRuntime::run_in_transaction(&self.datastore, "delete_file_tag", move |tx| {
            let id = id.clone();
            Box::pin(async move {
                if lock_definition(tx, &id)
                    .await?
                    .opt_text("created_by")?
                    .is_none()
                {
                    return Err(AppError::validation_refused(
                        SYSTEM_IMMUTABLE,
                        "System file tags cannot be deleted",
                    ));
                }
                let args = [SqlArg::Text(id)];
                // The cascade deletes orphaned assignments too. Lock all of them in
                // the catalog cleanup's order before counting the live files.
                if matches!(tx, SqlTx::Postgres(_)) {
                    SqlRuntime::execute(
                        SqlExec::Tx(tx),
                        "SELECT 1 FROM ps_file_tag_assignments WHERE tag_id = {}
                          ORDER BY file_id, tag_id, rule_id FOR UPDATE",
                        &args,
                    )
                    .await?;
                }
                let count = SqlRuntime::fetch_all(
                    SqlExec::Tx(tx),
                    "SELECT COUNT(DISTINCT a.file_id) AS count
                       FROM ps_file_tag_assignments a WHERE a.tag_id = {}
                        AND EXISTS (SELECT 1 FROM media_files mf WHERE mf.id = a.file_id)",
                    &args,
                )
                .await?[0]
                    .i64("count")?;
                SqlRuntime::execute(
                    SqlExec::Tx(tx),
                    "DELETE FROM ps_file_tag_definitions WHERE id = {}",
                    &args,
                )
                .await?;
                Ok(count)
            })
        })
        .await
    }

    async fn change_assignments(&self, change: &FileTagChange) -> AppResult<u64> {
        if is_file_tag_read_only(&change.tag_id) {
            return Err(computed_tag_immutable());
        }
        let mut change = change.clone();
        change.file_ids.sort_unstable();
        change.file_ids.dedup();
        let live = live_media_file_predicate_for(&self.datastore, "mf");
        SqlRuntime::run_in_transaction(&self.datastore, "change_file_tags", move |tx| {
            let change = change.clone();
            let live = live.clone();
            Box::pin(async move { change_assignments(tx, change, &live).await })
        })
        .await
    }

    async fn list_assignments(&self, file_ids: &[String]) -> AppResult<Vec<FileTagRow>> {
        let postgres = matches!(&self.datastore, StoreDatastore::Postgres { .. });
        let files = json_values(postgres);
        let live = live_media_file_predicate_for(&self.datastore, "mf");
        let sql = format!(
            "WITH requested_files AS ({files}),
                  assignments AS (
                    SELECT file_id, tag_id, rule_id, measure, measured_value, threshold, assigned_at,
                           NULL AS segment_title_id
                      FROM ps_file_tag_assignments
                     WHERE file_id IN (SELECT value FROM requested_files)
                    UNION ALL
                    SELECT file_id, {{}}, '', NULL, NULL, NULL, created_at, title_id
                      FROM ps_episode_file_segments
                     WHERE reverted_at IS NULL AND file_id IN (SELECT value FROM requested_files)
                  )
             SELECT a.file_id, a.rule_id, a.measure, a.measured_value, a.threshold, a.assigned_at,
                    d.id, d.code, d.name, d.color, d.symbol, d.created_by, {LIBRARY_ID} AS library_id
               FROM assignments a
               JOIN ps_file_tag_definitions d ON d.id = a.tag_id
               JOIN media_files mf ON mf.id = a.file_id
                AND (a.segment_title_id IS NULL OR a.segment_title_id = mf.title_id)
               JOIN titles t ON t.id = mf.title_id
              WHERE {live}
              ORDER BY a.file_id, d.id, a.rule_id"
        );
        SqlRuntime::fetch_all(
            self.datastore.read_exec(),
            &sql,
            &[
                SqlArg::Json(serde_json::json!(file_ids)),
                SqlArg::Text(EPISODE_SEGMENTS_TAG_ID.to_owned()),
            ],
        )
        .await?
        .iter()
        .map(assignment)
        .collect()
    }

    async fn count_tagged_files(&self, tag_id: &str, libraries: &[String]) -> AppResult<i64> {
        if libraries.is_empty() {
            return Ok(0);
        }
        let (scope, distinct, args) = tagged_file_scope(&self.datastore, tag_id, libraries);
        let sql = format!("SELECT COUNT({distinct}a.file_id) AS count {scope}");
        SqlRuntime::fetch_all(self.datastore.read_exec(), &sql, &args).await?[0].i64("count")
    }

    async fn tagged_file_ids(
        &self,
        tag_id: &str,
        libraries: &[String],
        after: &str,
        limit: i64,
    ) -> AppResult<Vec<String>> {
        if libraries.is_empty() {
            return Ok(Vec::new());
        }
        let (scope, distinct, mut args) = tagged_file_scope(&self.datastore, tag_id, libraries);
        let sql = format!(
            "SELECT {distinct}a.file_id {scope} AND a.file_id > {{}} ORDER BY a.file_id LIMIT {{}}"
        );
        args.extend([SqlArg::Text(after.to_owned()), SqlArg::I64(limit)]);
        SqlRuntime::fetch_all(self.datastore.read_exec(), &sql, &args)
            .await?
            .iter()
            .map(|row| row.text("file_id"))
            .collect()
    }

    async fn tagged_media_files(
        &self,
        filter: &TaggedMediaFileFilter,
        libraries: &[String],
        after: &str,
        limit: i64,
        selection: TaggedMediaFileSelection,
    ) -> AppResult<Vec<TaggedMediaFile>> {
        if libraries.is_empty() || filter.facets.as_ref().is_some_and(Vec::is_empty) {
            return Ok(Vec::new());
        }
        let (sql, args) =
            tagged_media_files_sql(&self.datastore, filter, libraries, after, limit, selection);
        SqlRuntime::fetch_all(self.datastore.read_exec(), &sql, &args)
            .await?
            .iter()
            .map(|row| tagged_media_file(row, selection))
            .collect()
    }

    async fn tagged_file_episode_previews(
        &self,
        files: &[(&str, &str)],
    ) -> AppResult<HashMap<String, TaggedFileEpisodePreview>> {
        let sql = tagged_file_episodes_sql(&self.datastore);
        let rows = SqlRuntime::fetch_all(
            self.datastore.read_exec(),
            &sql,
            &[SqlArg::Json(serde_json::json!(files))],
        )
        .await?;
        let mut previews = HashMap::<_, TaggedFileEpisodePreview>::new();
        for row in rows {
            let preview = previews.entry(row.text("file_id")?).or_default();
            if preview.episodes.len() == 3 {
                preview.has_more = true;
            } else {
                preview.episodes.push(TaggedFileEpisode {
                    id: row.text("id")?,
                    season_number: row.opt_text("season_number")?,
                    episode_number: row.opt_text("episode_number")?,
                    label: row.opt_text("episode_label")?,
                });
            }
        }
        Ok(previews)
    }
}

fn tagged_file_scope(
    datastore: &StoreDatastore,
    tag_id: &str,
    libraries: &[String],
) -> (String, &'static str, Vec<SqlArg>) {
    let mut args = Vec::new();
    let (table, predicate, distinct) = if tag_id == EPISODE_SEGMENTS_TAG_ID {
        // The partial unique index covers both the active predicate and the
        // file id cursor. Match the title to exclude orphaned decisions.
        (
            "ps_episode_file_segments",
            "a.reverted_at IS NULL AND a.title_id = mf.title_id",
            "",
        )
    } else {
        args.push(SqlArg::Text(tag_id.to_owned()));
        ("ps_file_tag_assignments", "a.tag_id = {}", "DISTINCT ")
    };
    let visibility = tagged_file_visibility(datastore, libraries, None, &mut args);
    let scope = format!(
        "FROM {table} a
             JOIN media_files mf ON mf.id = a.file_id JOIN titles t ON t.id = mf.title_id
             WHERE {predicate} AND {visibility}"
    );
    (scope, distinct, args)
}

fn tagged_file_visibility(
    datastore: &StoreDatastore,
    libraries: &[String],
    facets: Option<&[MediaFacet]>,
    args: &mut Vec<SqlArg>,
) -> String {
    let values = json_values(matches!(datastore, StoreDatastore::Postgres { .. }));
    let live = live_media_file_predicate_for(datastore, "mf");
    args.push(SqlArg::Json(serde_json::json!(libraries)));
    let mut visibility = format!("{LIBRARY_ID} IN ({values}) AND {live}");
    if let Some(facets) = facets {
        visibility.push_str(&format!(" AND t.facet IN ({values})"));
        args.push(SqlArg::Json(serde_json::json!(facets)));
    }
    visibility
}

pub(super) fn tagged_media_files_sql(
    datastore: &StoreDatastore,
    filter: &TaggedMediaFileFilter,
    libraries: &[String],
    after: &str,
    limit: i64,
    selection: TaggedMediaFileSelection,
) -> (String, Vec<SqlArg>) {
    let postgres = matches!(datastore, StoreDatastore::Postgres { .. });
    let mut args = Vec::new();
    let mut prefix = |segments: bool, tag_id: Option<&str>| {
        let (table, distinct) = if segments {
            ("ps_episode_file_segments", "")
        } else {
            ("ps_file_tag_assignments", "DISTINCT ")
        };
        args.push(SqlArg::Text(after.to_owned()));
        let branch = if segments {
            " AND a.reverted_at IS NULL"
        } else if let Some(tag_id) = tag_id {
            args.push(SqlArg::Text(tag_id.to_owned()));
            " AND a.tag_id = {}"
        } else {
            ""
        };
        let visibility =
            tagged_file_visibility(datastore, libraries, filter.facets.as_deref(), &mut args);
        let segment_title = if segments {
            " AND a.title_id = mf.title_id"
        } else {
            ""
        };
        // SQLite keeps the PK probes in this order with CROSS JOIN. On
        // Postgres OFFSET 0 keeps EXISTS correlated to the indexed candidate.
        // A library filter may probe many tagged files outside that library.
        let (join, fence) = if postgres {
            ("JOIN", "OFFSET 0")
        } else {
            ("CROSS JOIN", "")
        };
        let visible = format!(
            "EXISTS (
                SELECT 1 FROM media_files mf {join} titles t ON t.id = mf.title_id
                WHERE mf.id = a.file_id AND {visibility}{segment_title} {fence}
            )"
        );
        args.push(SqlArg::I64(limit));
        format!(
            "SELECT {distinct}a.file_id FROM {table} a
             WHERE a.file_id > {{}}{branch} AND {visible}
             ORDER BY a.file_id LIMIT {{}}"
        )
    };
    let candidates = match filter.tag_id.as_deref() {
        Some(EPISODE_SEGMENTS_TAG_ID) => prefix(true, None),
        Some(tag_id) => prefix(false, Some(tag_id)),
        None => {
            let persisted = prefix(false, None);
            let segments = prefix(true, None);
            args.push(SqlArg::I64(limit));
            // Any file in the first N of the union is in the first N of at
            // least one branch. The final sort sees at most 2N candidates.
            format!(
                "SELECT file_id FROM ({persisted}) persisted
                 UNION
                 SELECT file_id FROM ({segments}) segments
                 ORDER BY file_id LIMIT {{}}"
            )
        }
    };
    let mut columns = format!(
        "t.id AS title_id, t.name AS title_name, t.slug AS title_slug, t.facet,
         {LIBRARY_ID} AS library_id, mf.file_path"
    );
    if selection.library_slug {
        columns.push_str(&format!(
            ", (SELECT l.slug FROM libraries l WHERE l.id = {LIBRARY_ID}) AS library_slug"
        ));
    }
    if selection.video {
        columns.push_str(&format!(
            ", mf.resolution, mf.video_height, mf.video_bitrate_kbps, mf.video_codec,
             mf.video_codec_parsed, {}",
            tagged_file_arr_columns(postgres)
        ));
    }
    let sql = if postgres {
        format!(
            "WITH page AS MATERIALIZED ({candidates})
             SELECT page.file_id, details.*
             FROM page CROSS JOIN LATERAL (
                SELECT {columns} FROM media_files mf JOIN titles t ON t.id = mf.title_id
                WHERE mf.id = page.file_id OFFSET 0
             ) details ORDER BY page.file_id"
        )
    } else {
        format!(
            "WITH page AS MATERIALIZED ({candidates})
             SELECT page.file_id, {columns}
             FROM page CROSS JOIN media_files mf ON mf.id = page.file_id
                       CROSS JOIN titles t ON t.id = mf.title_id
             ORDER BY page.file_id"
        )
    };
    (sql, args)
}

fn tagged_file_arr_columns(postgres: bool) -> String {
    // Import evidence supplies display facts until local analysis is published.
    // Read its four video scalars without transferring or decoding the report in Rust.
    let arr_pending = "mf.arr_file_evidence IS NOT NULL AND
                       COALESCE(mf.analysis_revision, 0) = 0 AND mf.scan_status <> 'scanned'";
    let mut columns = vec![format!("({arr_pending}) AS arr_pending")];
    for (key, sql_type) in [
        ("video_width", "INTEGER"),
        ("video_height", "INTEGER"),
        ("video_bitrate_kbps", "INTEGER"),
        ("video_codec", "TEXT"),
    ] {
        let value = if postgres {
            format!("mf.arr_file_evidence::jsonb -> 'media' ->> '{key}'")
        } else {
            format!("json_extract(mf.arr_file_evidence, '$.media.{key}')")
        };
        columns.push(format!(
            "CASE WHEN {arr_pending} THEN CAST({value} AS {sql_type}) END AS arr_{key}"
        ));
    }
    columns.join(", ")
}

fn tagged_file_video(row: &SqlRow) -> AppResult<(Option<String>, Option<i32>, Option<String>)> {
    let mut resolution = row
        .opt_text("resolution")?
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
    let mut height = row.opt_i32("video_height")?;
    let mut bitrate = row.opt_i32("video_bitrate_kbps")?;
    let mut codec = super::parse_stored_video_codec(row.opt_text("video_codec")?)?;
    let mut parsed_codec = super::parse_stored_video_codec(row.opt_text("video_codec_parsed")?)?;
    if row.opt_bool("arr_pending")?.unwrap_or(false) {
        let analysis = MediaFileAnalysis {
            video_width: row.opt_i32("arr_video_width")?,
            video_height: row.opt_i32("arr_video_height")?,
            video_codec: super::parse_stored_video_codec(row.opt_text("arr_video_codec")?)?,
            ..Default::default()
        };
        resolution = analysis.derived_labels().resolution.or(resolution);
        height = analysis.video_height;
        bitrate = row.opt_i32("arr_video_bitrate_kbps")?;
        codec = analysis.video_codec;
        parsed_codec = codec.or(parsed_codec);
    }
    let resolution = resolution.or_else(|| height.filter(|h| *h > 0).map(|h| format!("{h}p")));
    Ok((
        resolution,
        bitrate,
        parsed_codec.or(codec).map(|value| value.to_string()),
    ))
}

fn tagged_media_file(
    row: &SqlRow,
    selection: TaggedMediaFileSelection,
) -> AppResult<TaggedMediaFile> {
    let (resolution, video_bitrate_kbps, video_codec) = if selection.video {
        tagged_file_video(row)?
    } else {
        (None, None, None)
    };
    let library_slug = if selection.library_slug {
        row.opt_text("library_slug")?
    } else {
        None
    };
    let facet = MediaFacet::parse(&row.text("facet")?)
        .ok_or_else(|| AppError::Repository("Invalid tagged file facet".into()))?;
    Ok(TaggedMediaFile {
        file_id: row.text("file_id")?,
        title_id: row.text("title_id")?,
        title_name: row.text("title_name")?,
        title_slug: row.opt_text("title_slug")?,
        library_id: row.text("library_id")?,
        library_slug,
        facet,
        file_path: row.text("file_path")?,
        resolution,
        video_bitrate_kbps,
        video_codec,
        tags: Vec::new(),
        episode_preview: TaggedFileEpisodePreview::default(),
    })
}

pub(super) fn tagged_file_episodes_sql(datastore: &StoreDatastore) -> String {
    let postgres = matches!(datastore, StoreDatastore::Postgres { .. });
    let files = if postgres {
        "SELECT value ->> 0 AS file_id, value ->> 1 AS title_id FROM jsonb_array_elements({})"
    } else {
        "SELECT json_extract(value, '$[0]') AS file_id,
                json_extract(value, '$[1]') AS title_id FROM json_each({})"
    };
    let episode_order = |alias: &str| {
        // Number columns are text and older records can lack a numeric value.
        let number = |column| {
            let column = format!("{alias}.{column}");
            let numeric = if postgres {
                format!("trim({column}) ~ '^[0-9]+$'")
            } else {
                format!("trim({column}) NOT GLOB '*[^0-9]*'")
            };
            format!(
                "CASE WHEN length(trim({column})) BETWEEN 1 AND 18 AND {numeric}
                      THEN CAST(trim({column}) AS BIGINT) END NULLS LAST"
            )
        };
        format!(
            "{}, {}, {alias}.id",
            number("season_number"),
            number("episode_number")
        )
    };
    let (columns, episode_join) = if postgres {
        (
            "linked.id, linked.season_number, linked.episode_number, linked.episode_label",
            "CROSS JOIN LATERAL (
                SELECT e.id, e.title_id, e.season_number, e.episode_number, e.episode_label
                FROM episodes e WHERE e.id = m.episode_id OFFSET 0
             ) linked",
        )
    } else {
        (
            "linked.id",
            "CROSS JOIN episodes linked ON linked.id = m.episode_id",
        )
    };
    let link_order = episode_order("linked");
    // Probe by file ID and episode ID. Stale links to other titles must be
    // excluded before the per-file top four.
    let candidates = format!(
        "SELECT {columns}
         FROM file_episode_map m {episode_join}
         WHERE m.file_id = f.file_id AND linked.title_id = f.title_id
         ORDER BY {link_order} LIMIT 4"
    );
    let episodes = if postgres {
        format!("CROSS JOIN LATERAL ({candidates}) e")
    } else {
        format!("CROSS JOIN episodes e ON e.id IN ({candidates})")
    };
    let preview_order = episode_order("e");
    format!(
        "SELECT f.file_id, e.id, e.season_number, e.episode_number, e.episode_label
         FROM ({files}) f {episodes}
         ORDER BY f.file_id, {preview_order}"
    )
}

async fn change_assignments(
    tx: &mut SqlTx<'_>,
    change: FileTagChange,
    live: &str,
) -> AppResult<u64> {
    lock_definition(tx, &change.tag_id).await?;
    lock_titles_of_files_tx(tx, &change.file_ids).await?;
    let postgres = matches!(tx, SqlTx::Postgres(_));
    let ids = json_values(postgres);
    let file_ids = SqlArg::Json(serde_json::json!(&change.file_ids));
    let order_and_lock = if postgres {
        r#"ORDER BY mf.id COLLATE "C" FOR NO KEY UPDATE OF mf"#
    } else {
        "ORDER BY mf.id"
    };
    let targets = SqlRuntime::fetch_all(
        SqlExec::Tx(tx),
        &format!("SELECT {LIBRARY_ID} AS library_id FROM media_files mf JOIN titles t ON t.id = mf.title_id
                  WHERE mf.id IN ({ids}) AND {live} {order_and_lock}"),
        std::slice::from_ref(&file_ids),
    ).await?;
    let allowed: HashSet<_> = change
        .allowed_libraries
        .iter()
        .map(String::as_str)
        .collect();
    for target in &targets {
        if !allowed.contains(target.text("library_id")?.as_str()) {
            return Err(AppError::unauthorized_reason(
                scryer_application::error_reasons::authorization::LIBRARY_ACCESS_DENIED,
                "You do not have access to this library",
            ));
        }
    }
    if targets.len() != change.file_ids.len() {
        return Err(AppError::not_found_reason(
            FILE_NOT_FOUND,
            "A file in the batch is no longer in the catalog",
        ));
    }
    let (rule_id, measure, value, threshold) = match change.source {
        FileTagSource::Manual => (String::new(), None, None, None),
        FileTagSource::Rule {
            rule_id,
            measure,
            measured_value,
            threshold,
        } => {
            if rule_id.is_empty() {
                return Err(AppError::Repository("rule file tags need a rule id".into()));
            }
            (rule_id, Some(measure), measured_value, threshold)
        }
        FileTagSource::Computed => return Err(computed_tag_immutable()),
    };
    if !change.apply {
        return SqlRuntime::execute(
            SqlExec::Tx(tx),
            &format!("DELETE FROM ps_file_tag_assignments WHERE tag_id = {{}} AND rule_id = {{}} AND file_id IN ({ids})"),
            &[SqlArg::Text(change.tag_id), SqlArg::Text(rule_id), file_ids],
        ).await;
    }
    let rows = change
        .file_ids
        .into_iter()
        .map(|file_id| {
            vec![
                SqlArg::Text(file_id),
                SqlArg::Text(change.tag_id.clone()),
                SqlArg::Text(rule_id.clone()),
                SqlArg::OptText(measure.clone()),
                SqlArg::OptText(value.clone()),
                SqlArg::OptText(threshold.clone()),
                time_arg(postgres, change.assigned_at),
            ]
        })
        .collect();
    SqlRuntime::execute_batch_insert(
        tx,
        "INSERT INTO ps_file_tag_assignments (file_id, tag_id, rule_id, measure, measured_value, threshold, assigned_at)",
        7, rows,
        "ON CONFLICT (file_id, tag_id, rule_id) DO UPDATE SET measure = excluded.measure,
            measured_value = excluded.measured_value, threshold = excluded.threshold, assigned_at = excluded.assigned_at
         WHERE ps_file_tag_assignments.measure IS DISTINCT FROM excluded.measure
            OR ps_file_tag_assignments.measured_value IS DISTINCT FROM excluded.measured_value
            OR ps_file_tag_assignments.threshold IS DISTINCT FROM excluded.threshold",
    ).await
}
