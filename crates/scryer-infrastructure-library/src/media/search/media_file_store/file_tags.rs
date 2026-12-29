use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use async_trait::async_trait;
use scryer_application::file_tags::{
    CODE_TAKEN, DEFINITION_NOT_FOUND, EPISODE_SEGMENTS_TAG_ID, FILE_NOT_FOUND, FileTagAssignment,
    FileTagChange, FileTagDefinition, FileTagRepository, FileTagRow, FileTagSource,
    RuleFileTagEvidence, RuleFileTagFile, RuleFileTagRetirement, SYSTEM_IMMUTABLE,
    TaggedFileEpisode, TaggedFileEpisodePreview, TaggedMediaFile, TaggedMediaFileFilter,
    TaggedMediaFileSelection, computed_tag_immutable, is_file_tag_read_only,
};
use scryer_application::{AppError, AppResult, MediaFileAnalysis};
use scryer_domain::{LifecycleRuleSet, MediaFacet};

use super::{MediaFileStore, live_media_file_predicate_for, release::lock_titles_of_files_tx};
use crate::media::catalog_sources::time_arg;
use crate::queries::sql_runtime::{SqlArg, SqlExec, SqlRow, SqlRuntime, SqlTx, StoreDatastore};

const DEFINITION_COLUMNS: &str = "id, code, name, color, symbol, created_by";
const TAG_WORK_CURSOR: &str =
    "SELECT cursor FROM ps_file_tag_rule_work WHERE rule_id = {} AND facet = {}";
const TAG_WORK_SAVE: &str = "INSERT INTO ps_file_tag_rule_work (rule_id, facet, cursor)
    VALUES ({}, {}, {}) ON CONFLICT (facet, rule_id) DO UPDATE SET cursor = excluded.cursor";
const TAG_WORK_DONE: &str = "DELETE FROM ps_file_tag_rule_work WHERE rule_id = {} AND facet = {}";
const TAG_WALK: &str = "evaluation";
pub(super) const TAG_RETIREMENT_PAGE: &str =
    "SELECT file_id FROM ps_file_tag_assignments WHERE rule_id = {} AND file_id > {}
     GROUP BY file_id ORDER BY file_id LIMIT {}";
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

    async fn reconcile_rule_file_tags(
        &self,
        rule: &LifecycleRuleSet,
        files: &[RuleFileTagFile],
        checkpoint: Option<&str>,
        assigned_at: chrono::DateTime<chrono::Utc>,
    ) -> AppResult<bool> {
        if rule.id.is_empty() {
            return Ok(false);
        }
        let reset = checkpoint == Some("");
        let stage_absences = checkpoint.is_some() && !reset;
        let postgres = matches!(&self.datastore, StoreDatastore::Postgres { .. });
        let live = live_media_file_predicate_for(&self.datastore, "mf");
        // Recompute after taking the locks only when this read found work.
        // An unchanged page never takes SQLite's writer gate.
        let has_changes = if reset {
            self.rule_file_tag_cursor(&rule.id).await?.is_some()
        } else {
            !plan_rule_tag_changes(
                self.datastore.read_exec(),
                postgres,
                "",
                rule,
                files,
                stage_absences,
                &live,
            )
            .await?
            .is_empty()
        };
        if !has_changes {
            return Ok(true);
        }
        let rule = rule.clone();
        let files = Arc::<[RuleFileTagFile]>::from(files);
        let checkpoint = checkpoint.map(str::to_owned);
        SqlRuntime::run_in_transaction(&self.datastore, "reconcile_rule_file_tags", move |tx| {
            let (rule, files, checkpoint, live) = (
                rule.clone(),
                files.clone(),
                checkpoint.clone(),
                live.clone(),
            );
            Box::pin(async move {
                if !tag_rule_still_applies(tx, &rule).await? {
                    return Ok(false);
                }
                let key = [SqlArg::Text(rule.id.clone()), SqlArg::Text(TAG_WALK.into())];
                if reset {
                    tx.execute(TAG_WORK_DONE, &key).await?;
                    return Ok(true);
                }
                let file_ids: Vec<_> = files.iter().map(|file| file.file_id.clone()).collect();
                lock_titles_of_files_tx(tx, &file_ids).await?;
                let lock = if postgres {
                    " FOR NO KEY UPDATE OF mf"
                } else {
                    ""
                };
                let changes = plan_rule_tag_changes(
                    SqlExec::Tx(tx),
                    postgres,
                    lock,
                    &rule,
                    &files,
                    stage_absences,
                    &live,
                )
                .await?;
                if changes.is_empty() {
                    return Ok(true);
                }
                if let Some(cursor) = checkpoint {
                    tx.execute(
                        TAG_WORK_SAVE,
                        &[key[0].clone(), key[1].clone(), SqlArg::Text(cursor)],
                    )
                    .await?;
                }
                write_rule_tag_changes(tx, &rule.id, changes, assigned_at).await?;
                Ok(true)
            })
        })
        .await
    }

    async fn rule_file_tag_cursor(&self, rule_id: &str) -> AppResult<Option<String>> {
        SqlRuntime::fetch_optional(
            self.datastore.read_exec(),
            TAG_WORK_CURSOR,
            &[
                SqlArg::Text(rule_id.to_owned()),
                SqlArg::Text(TAG_WALK.into()),
            ],
        )
        .await?
        .map(|row| row.text("cursor"))
        .transpose()
    }

    async fn sweep_unreached_rule_file_tags(
        &self,
        rule: &LifecycleRuleSet,
        disabled: &[MediaFacet],
        after: &str,
    ) -> AppResult<Option<String>> {
        let page = if rule.library_ids.is_empty() {
            "SELECT file_id FROM ps_file_tag_rule_unreached WHERE rule_id = {} AND file_id > {}
             ORDER BY file_id LIMIT {}"
        } else {
            TAG_RETIREMENT_PAGE
        };
        let files = file_tag_page(self.datastore.read_exec(), page, &rule.id, after, 1000).await?;
        let Some(last) = files.last().cloned() else {
            return Ok(None);
        };
        let postgres = matches!(&self.datastore, StoreDatastore::Postgres { .. });
        let live = live_media_file_predicate_for(&self.datastore, "mf");
        let candidates = unreached_file_ids(
            self.datastore.read_exec(),
            postgres,
            &live,
            rule,
            disabled,
            &files,
        )
        .await?;
        if candidates.is_empty() {
            return Ok(Some(last));
        }

        let rule = rule.clone();
        let disabled = disabled.to_vec();
        let applied = SqlRuntime::run_in_transaction(
            &self.datastore,
            "sweep_unreached_file_tags",
            move |tx| {
                let (rule, disabled, candidates, live) = (
                    rule.clone(),
                    disabled.clone(),
                    candidates.clone(),
                    live.clone(),
                );
                Box::pin(async move {
                    if !tag_rule_still_applies(tx, &rule).await? {
                        return Ok(false);
                    }
                    lock_titles_of_files_tx(tx, &candidates).await?;
                    let files = unreached_file_ids(
                        SqlExec::Tx(tx),
                        postgres,
                        &live,
                        &rule,
                        &disabled,
                        &candidates,
                    )
                    .await?;
                    if !files.is_empty() {
                        tx.execute(
                            &retirement_delete_sql(postgres, false, false),
                            &retirement_delete_args(&rule.id, &files),
                        )
                        .await?;
                        clear_unreached_files(tx, &rule.id, &files).await?;
                    }
                    Ok(true)
                })
            },
        )
        .await?;
        Ok(applied.then_some(last))
    }

    async fn list_rule_file_tag_retirements(
        &self,
        disabled: &[MediaFacet],
        limit: i64,
    ) -> AppResult<Vec<RuleFileTagRetirement>> {
        let disabled_sql = retirement_facets_sql(&self.datastore);
        SqlRuntime::fetch_all(
            self.datastore.read_exec(),
            &format!(
                "SELECT w.rule_id, w.facet, r.current_revision_number, r.state, v.rego_source
                 FROM ps_file_tag_rule_work w
                 LEFT JOIN lifecycle_rule_sets r ON r.id = w.rule_id
                 LEFT JOIN lifecycle_rule_revisions v
                   ON v.rule_set_id = r.id AND v.revision_number = r.current_revision_number
                      AND r.state <> 'disabled'
                 WHERE {disabled_sql}
                 ORDER BY w.facet, w.rule_id LIMIT {{}}"
            ),
            &[
                SqlArg::Json(serde_json::json!(disabled)),
                SqlArg::I64(limit),
            ],
        )
        .await?
        .iter()
        .map(|row| {
            Ok(RuleFileTagRetirement {
                rule_id: row.text("rule_id")?,
                facet: row.text("facet")?,
                revision: row.opt_i64("current_revision_number")?,
                state: row.opt_text("state")?,
                rego_source: row.opt_text("rego_source")?,
            })
        })
        .collect()
    }

    async fn has_rule_file_tag_retirement(&self, disabled: &[MediaFacet]) -> AppResult<bool> {
        let disabled_sql = retirement_facets_sql(&self.datastore);
        Ok(SqlRuntime::fetch_optional(
            self.datastore.read_exec(),
            &format!("SELECT 1 FROM ps_file_tag_rule_work w WHERE {disabled_sql} LIMIT 1"),
            &[SqlArg::Json(serde_json::json!(disabled))],
        )
        .await?
        .is_some())
    }

    async fn retire_rule_file_tags(
        &self,
        work: &RuleFileTagRetirement,
        retained_codes: Option<&[String]>,
        limit: i64,
    ) -> AppResult<bool> {
        let work = work.clone();
        let codes = retained_codes.map(|codes| SqlArg::Json(serde_json::json!(codes)));
        SqlRuntime::run_in_transaction(&self.datastore, "retire_rule_file_tags", move |tx| {
            let (work, codes) = (work.clone(), codes.clone());
            Box::pin(async move { retire_tag_page(tx, &work, codes, limit).await })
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

async fn lock_tag_rule(tx: &mut SqlTx<'_>, rule_id: &str) -> AppResult<Option<(i64, String)>> {
    let lock = write_lock(tx);
    SqlRuntime::fetch_optional(
        SqlExec::Tx(tx),
        &format!(
            "SELECT current_revision_number, state FROM lifecycle_rule_sets WHERE id = {{}}{lock}"
        ),
        &[SqlArg::Text(rule_id.to_owned())],
    )
    .await?
    .map(|row| Ok((row.i64("current_revision_number")?, row.text("state")?)))
    .transpose()
}

async fn current_scope(tx: &mut SqlTx<'_>, rule_id: &str) -> AppResult<Vec<String>> {
    SqlRuntime::fetch_all(
        SqlExec::Tx(tx),
        "SELECT library_id FROM lifecycle_rule_set_libraries WHERE rule_set_id = {} ORDER BY position",
        &[SqlArg::Text(rule_id.to_owned())],
    )
    .await?
    .iter()
    .map(|row| row.text("library_id"))
    .collect()
}

async fn tag_rule_still_applies(tx: &mut SqlTx<'_>, rule: &LifecycleRuleSet) -> AppResult<bool> {
    Ok(lock_tag_rule(tx, &rule.id).await?
        == Some((rule.current_revision_number, "enabled".to_owned()))
        && current_scope(tx, &rule.id).await? == rule.library_ids)
}

#[derive(Default)]
struct RuleTagChanges {
    remove: Vec<[String; 2]>,
    upsert: Vec<(String, String, RuleFileTagEvidence)>,
    stage: Vec<(String, String)>,
    unstage: Vec<String>,
}

impl RuleTagChanges {
    fn is_empty(&self) -> bool {
        self.remove.is_empty()
            && self.upsert.is_empty()
            && self.stage.is_empty()
            && self.unstage.is_empty()
    }
}

async fn plan_rule_tag_changes(
    exec: SqlExec<'_, '_>,
    postgres: bool,
    lock: &str,
    rule: &LifecycleRuleSet,
    files: &[RuleFileTagFile],
    stage_absences: bool,
    live: &str,
) -> AppResult<RuleTagChanges> {
    let mut changes = RuleTagChanges::default();
    let by_id: HashMap<_, _> = files
        .iter()
        .filter(|file| stage_absences || file.verdict.is_some())
        .map(|file| (file.file_id.as_str(), file))
        .collect();
    if by_id.is_empty() {
        return Ok(changes);
    }
    let ids = json_values(postgres);
    let rule_id = SqlArg::Text(rule.id.clone());
    let targets = SqlRuntime::fetch_all(
        exec,
        &format!(
            "SELECT mf.id, mf.title_id, {LIBRARY_ID} AS library_id, t.facet,
                    a.tag_id, a.measure, a.measured_value, a.threshold, u.title_id AS staged_title
             FROM media_files mf JOIN titles t ON t.id = mf.title_id
             LEFT JOIN ps_file_tag_assignments a ON a.file_id = mf.id AND a.rule_id = {{}}
             LEFT JOIN ps_file_tag_rule_unreached u ON u.file_id = mf.id AND u.rule_id = {{}}
             WHERE mf.id IN ({ids}) AND {live} ORDER BY mf.id{lock}"
        ),
        &[
            rule_id.clone(),
            rule_id,
            SqlArg::Json(serde_json::json!(by_id.keys().collect::<Vec<_>>())),
        ],
    )
    .await?;
    let libraries: HashSet<_> = rule.library_ids.iter().map(String::as_str).collect();
    let mut eligible = HashMap::new();
    let mut old = HashMap::new();
    let mut stage = HashMap::new();
    let mut unstage = HashSet::new();
    for row in targets {
        let id = row.text("id")?;
        let file = by_id[id.as_str()];
        if (!libraries.is_empty() && !libraries.contains(file.library_id.as_str()))
            || file.title_id != row.text("title_id")?
            || file.library_id != row.text("library_id")?
            || file.facet.as_str() != row.text("facet")?
        {
            continue;
        }
        let tag = row
            .opt_text("tag_id")?
            .filter(|tag| !is_file_tag_read_only(tag));
        let staged_title = row.opt_text("staged_title")?;
        let Some(verdict) = &file.verdict else {
            if tag.is_some() && staged_title.as_deref() != Some(file.title_id.as_str()) {
                stage.insert(id, file.title_id.clone());
            }
            continue;
        };
        if staged_title.is_some() {
            unstage.insert(id.clone());
        }
        if let Some(tag) = tag {
            if verdict.complete && !verdict.tags.contains_key(&tag) {
                changes.remove.push([id.clone(), tag]);
            } else {
                old.insert(
                    (id.clone(), tag),
                    (
                        row.text("measure")?,
                        row.opt_text("measured_value")?,
                        row.opt_text("threshold")?,
                    ),
                );
            }
        }
        eligible.insert(id, verdict);
    }
    changes.stage = stage.into_iter().collect();
    changes.unstage = unstage.into_iter().collect();
    for (id, verdict) in eligible {
        for (tag, mark) in &verdict.tags {
            let Some(mark) = mark else {
                continue;
            };
            if is_file_tag_read_only(tag) {
                continue;
            }
            let existing = old.get(&(id.clone(), tag.clone()));
            if existing.is_some_and(|(measure, value, threshold)| {
                measure == mark.measure
                    && value == &mark.measured_value
                    && threshold.as_ref() == Some(&mark.threshold)
            }) {
                continue;
            }
            changes.upsert.push((id.clone(), tag.clone(), mark.clone()));
        }
    }
    Ok(changes)
}

async fn write_rule_tag_changes(
    tx: &mut SqlTx<'_>,
    rule: &str,
    changes: RuleTagChanges,
    at: chrono::DateTime<chrono::Utc>,
) -> AppResult<()> {
    let postgres = matches!(tx, SqlTx::Postgres(_));
    let ids = json_values(postgres);
    let rule_id = SqlArg::Text(rule.to_owned());
    if !changes.remove.is_empty() {
        let pairs = if postgres {
            "jsonb_array_elements({})"
        } else {
            "json_each({})"
        };
        tx.execute(
            &format!(
                "DELETE FROM ps_file_tag_assignments WHERE rule_id = {{}}
                 AND (file_id, tag_id) IN (SELECT value->>0, value->>1 FROM {pairs})"
            ),
            &[
                rule_id.clone(),
                SqlArg::Json(serde_json::json!(changes.remove)),
            ],
        )
        .await?;
    }
    clear_unreached_files(tx, rule, &changes.unstage).await?;
    let stage = changes
        .stage
        .into_iter()
        .map(|(file, title)| vec![rule_id.clone(), SqlArg::Text(file), SqlArg::Text(title)])
        .collect();
    SqlRuntime::execute_batch_insert(
        tx,
        "INSERT INTO ps_file_tag_rule_unreached (rule_id, file_id, title_id)",
        3,
        stage,
        "ON CONFLICT (rule_id, file_id) DO UPDATE SET title_id = excluded.title_id",
    )
    .await?;
    if changes.upsert.is_empty() {
        return Ok(());
    }

    let definitions: HashSet<_> = changes.upsert.iter().map(|(_, tag, _)| tag).collect();
    let lock = if postgres { " FOR KEY SHARE" } else { "" };
    let valid = SqlRuntime::fetch_all(
        SqlExec::Tx(tx),
        &format!("SELECT id FROM ps_file_tag_definitions WHERE id IN ({ids}) ORDER BY id{lock}"),
        &[SqlArg::Json(serde_json::json!(definitions))],
    )
    .await?
    .iter()
    .map(|row| row.text("id"))
    .collect::<AppResult<HashSet<_>>>()?;
    let rows = changes
        .upsert
        .into_iter()
        .filter(|(_, tag, _)| valid.contains(tag))
        .map(|(id, tag, evidence)| {
            vec![
                SqlArg::Text(id),
                SqlArg::Text(tag),
                rule_id.clone(),
                SqlArg::Text(evidence.measure.to_owned()),
                SqlArg::OptText(evidence.measured_value),
                SqlArg::Text(evidence.threshold),
                time_arg(postgres, at),
            ]
        })
        .collect();
    SqlRuntime::execute_batch_insert(
        tx,
        "INSERT INTO ps_file_tag_assignments (file_id, tag_id, rule_id, measure, measured_value, threshold, assigned_at)",
        7, rows,
        "ON CONFLICT (file_id, tag_id, rule_id) DO UPDATE SET measure = excluded.measure,
         measured_value = excluded.measured_value, threshold = excluded.threshold, assigned_at = excluded.assigned_at",
    ).await?;
    Ok(())
}

async fn clear_unreached_files(
    tx: &mut SqlTx<'_>,
    rule_id: &str,
    files: &[String],
) -> AppResult<()> {
    if !files.is_empty() {
        let ids = json_values(matches!(tx, SqlTx::Postgres(_)));
        tx.execute(
            &format!(
                "DELETE FROM ps_file_tag_rule_unreached WHERE rule_id = {{}} AND file_id IN ({ids})"
            ),
            &[
                SqlArg::Text(rule_id.into()),
                SqlArg::Json(serde_json::json!(files)),
            ],
        )
        .await?;
    }
    Ok(())
}

async fn file_tag_page(
    exec: SqlExec<'_, '_>,
    sql: &str,
    rule_id: &str,
    after: &str,
    limit: i64,
) -> AppResult<Vec<String>> {
    SqlRuntime::fetch_all(
        exec,
        sql,
        &[
            SqlArg::Text(rule_id.into()),
            SqlArg::Text(after.into()),
            SqlArg::I64(limit),
        ],
    )
    .await?
    .iter()
    .map(|row| row.text("file_id"))
    .collect()
}

async fn unreached_file_ids(
    exec: SqlExec<'_, '_>,
    postgres: bool,
    live: &str,
    rule: &LifecycleRuleSet,
    disabled: &[MediaFacet],
    files: &[String],
) -> AppResult<Vec<String>> {
    let ids = json_values(postgres);
    let outside_scope = if rule.library_ids.is_empty() {
        String::new()
    } else {
        format!("OR {LIBRARY_ID} NOT IN ({ids})")
    };
    let mut args = vec![
        SqlArg::Text(rule.id.clone()),
        SqlArg::Text(EPISODE_SEGMENTS_TAG_ID.into()),
        SqlArg::Text(rule.id.clone()),
        SqlArg::Json(serde_json::json!(files)),
        SqlArg::Json(serde_json::json!(disabled)),
    ];
    if !rule.library_ids.is_empty() {
        args.push(SqlArg::Json(serde_json::json!(rule.library_ids)));
    }
    // For scoped walks this read also sees files whose title was skipped by
    // the library filter. A file on a frozen facet never enters the sweep.
    SqlRuntime::fetch_all(
        exec,
        &format!(
            "SELECT DISTINCT mf.id FROM media_files mf JOIN titles t ON t.id = mf.title_id
             JOIN ps_file_tag_assignments a ON a.file_id = mf.id AND a.rule_id = {{}} AND a.tag_id <> {{}}
             LEFT JOIN ps_file_tag_rule_unreached u
               ON u.rule_id = {{}} AND u.file_id = mf.id AND u.title_id = mf.title_id
             WHERE mf.id IN ({ids}) AND {live} AND t.facet NOT IN ({ids})
               AND (u.file_id IS NOT NULL {outside_scope})"
        ),
        &args,
    ).await?.iter().map(|row| row.text("id")).collect()
}

fn retirement_facets_sql(datastore: &StoreDatastore) -> String {
    let ids = json_values(matches!(datastore, StoreDatastore::Postgres { .. }));
    format!("w.facet IN ('anime', 'movie', 'series') AND w.facet NOT IN ({ids})")
}

fn retirement_delete_args(rule: &str, files: &[String]) -> Vec<SqlArg> {
    vec![
        SqlArg::Text(rule.into()),
        SqlArg::Text(EPISODE_SEGMENTS_TAG_ID.into()),
        SqlArg::Json(serde_json::json!(files)),
    ]
}

pub(super) fn retirement_delete_sql(postgres: bool, scoped: bool, edited: bool) -> String {
    let ids = json_values(postgres);
    // Keep the page on the DELETE so the rule/file index bounds the write
    // before the independent test of retained tag definitions.
    let mut sql = format!(
        "DELETE FROM ps_file_tag_assignments WHERE rule_id = {{}} AND tag_id <> {{}}
         AND file_id IN ({ids})"
    );
    if scoped && edited {
        sql.push_str(&format!(
            " AND (file_id IN ({ids}) OR tag_id NOT IN (
                SELECT id FROM ps_file_tag_definitions WHERE code IN ({ids})))"
        ));
    } else if edited {
        sql.push_str(&format!(
            " AND tag_id NOT IN (SELECT id FROM ps_file_tag_definitions WHERE code IN ({ids}))"
        ));
    }
    sql
}

async fn retire_tag_page(
    tx: &mut SqlTx<'_>,
    work: &RuleFileTagRetirement,
    codes: Option<SqlArg>,
    limit: i64,
) -> AppResult<bool> {
    let rule = lock_tag_rule(tx, &work.rule_id).await?;
    if rule.as_ref().map(|(revision, _)| *revision) != work.revision
        || rule.as_ref().map(|(_, state)| state.as_str()) != work.state.as_deref()
    {
        return Ok(false);
    }
    let lock = write_lock(tx);
    let key = [
        SqlArg::Text(work.rule_id.clone()),
        SqlArg::Text(work.facet.clone()),
    ];
    let Some(cursor) =
        SqlRuntime::fetch_optional(SqlExec::Tx(tx), &format!("{TAG_WORK_CURSOR}{lock}"), &key)
            .await?
    else {
        return Ok(false);
    };
    let files = file_tag_page(
        SqlExec::Tx(tx),
        TAG_RETIREMENT_PAGE,
        &work.rule_id,
        &cursor.text("cursor")?,
        limit,
    )
    .await?;
    let Some(last) = files.last() else {
        tx.execute(TAG_WORK_DONE, &key).await?;
        return Ok(false);
    };
    lock_titles_of_files_tx(tx, &files).await?;
    let postgres = matches!(tx, SqlTx::Postgres(_));
    let ids = json_values(postgres);
    let retire_all = rule.as_ref().is_none_or(|(_, state)| state == "disabled");
    let scope: HashSet<_> = if retire_all {
        HashSet::new()
    } else {
        current_scope(tx, &work.rule_id)
            .await?
            .into_iter()
            .collect()
    };
    let mut facet_files = Vec::new();
    let mut outside = Vec::new();
    for row in SqlRuntime::fetch_all(
        SqlExec::Tx(tx),
        &format!(
            "SELECT mf.id, {LIBRARY_ID} AS library_id FROM media_files mf JOIN titles t ON t.id = mf.title_id
             WHERE mf.id IN ({ids}) AND t.facet = {{}}"
        ),
        &[SqlArg::Json(serde_json::json!(files)), key[1].clone()],
    ).await? {
        let id = row.text("id")?;
        if !scope.is_empty() && !scope.contains(&row.text("library_id")?) {
            outside.push(id.clone());
        }
        facet_files.push(id);
    }
    let codes = codes.filter(|_| !retire_all);
    let targets = if retire_all || codes.is_some() {
        &facet_files
    } else {
        &outside
    };
    if !targets.is_empty() {
        let scoped = codes.is_some() && !outside.is_empty();
        let mut args = retirement_delete_args(&work.rule_id, targets);
        if scoped {
            args.push(SqlArg::Json(serde_json::json!(outside)));
        }
        let edited = codes.is_some();
        args.extend(codes);
        tx.execute(&retirement_delete_sql(postgres, scoped, edited), &args)
            .await?;
    }
    if files.len() < limit as usize {
        tx.execute(TAG_WORK_DONE, &key).await?;
        return Ok(false);
    }
    tx.execute(
        TAG_WORK_SAVE,
        &[key[0].clone(), key[1].clone(), SqlArg::Text(last.clone())],
    )
    .await?;
    Ok(true)
}
