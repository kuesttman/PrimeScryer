//! The two reads behind the movie duration check.

use scryer_application::identify::duration::{
    DURATION_MIN_TOLERANCE_SECONDS, DURATION_TOLERANCE_PERCENT, DurationFile,
};
use scryer_application::identify::duration_page::{
    DurationCandidate, DurationCursor, DurationTitleFile,
};

use super::*;

/// Candidates walk `idx_titles_library_catalog_order_asc`, so a page stops at
/// its limit without sorting the library. The tolerance test uses whole
/// numbers only, so both engines keep the same rows, and does no arithmetic on
/// the measured value, which a damaged file can make enormous. It is the rule's first
/// acceptance test: every suspect file passes it.
pub(super) fn candidates_sql(
    dialect: TitleCatalogSqlDialect,
    library_id: &str,
    after: Option<&DurationCursor>,
    limit: usize,
) -> (String, Vec<SqlArg>) {
    let (collation, facet) = match dialect {
        // The unary plus keeps SQLite on the catalog order index instead of
        // an index on the facet, which would sort the whole library.
        TitleCatalogSqlDialect::Sqlite => ("BINARY", "+titles.facet"),
        TitleCatalogSqlDialect::Postgres => ("\"C\"", "titles.facet"),
    };
    let sort_key = format!("titles.catalog_sort_key COLLATE {collation}");
    let tie_key = format!("titles.catalog_name_tie_key COLLATE {collation}");
    let id = format!("titles.id COLLATE {collation}");
    let year_missing = "(CASE WHEN titles.year IS NULL THEN 1 ELSE 0 END)";

    let mut args = vec![SqlArg::Text(library_id.to_string())];
    let mut after_sql = String::new();
    if let Some(after) = after {
        // The first comparison repeats part of the second so the index seeks
        // to the cursor instead of reading up to it.
        after_sql = format!(
            "AND {sort_key} >= {{}}
             AND ({sort_key} > {{}} OR ({tie_key} > {{}} OR ({tie_key} = {{}}
               AND ({year_missing} > {{}} OR ({year_missing} = {{}}
                 AND (COALESCE(titles.year, 0) > {{}} OR (COALESCE(titles.year, 0) = {{}}
                   AND {id} > {{}}))))))) "
        );
        let sort = SqlArg::Text(after.sort_key.clone());
        let tie = SqlArg::Text(after.tie_key.clone());
        let missing = SqlArg::I64(i64::from(after.year.is_none()));
        let year = SqlArg::I64(i64::from(after.year.unwrap_or(0)));
        args.extend([
            sort.clone(),
            sort,
            tie.clone(),
            tie,
            missing.clone(),
            missing,
            year.clone(),
            year,
            SqlArg::Text(after.title_id.clone()),
        ]);
    }
    args.push(SqlArg::I64(i64::try_from(limit).unwrap_or(i64::MAX)));

    let live = title_catalog_live_media_file_predicate_estimable(dialect, "mf");
    let official = "CAST(titles.runtime_minutes AS BIGINT) * 60";
    let share = format!("{official} * {DURATION_TOLERANCE_PERCENT} / 100");
    let sql = format!(
        "SELECT titles.id, titles.name, titles.year, titles.runtime_minutes,
                titles.aliases, titles.tagged_aliases_json,
                titles.catalog_sort_key, titles.catalog_name_tie_key
           FROM titles
          WHERE titles.library_id = {{}}
            AND {facet} = 'movie'
            AND titles.runtime_minutes > 0
            {after_sql}
            AND EXISTS (
                SELECT 1 FROM media_files mf
                 WHERE mf.title_id = titles.id
                   AND mf.duration_seconds > 0
                   AND ((mf.duration_seconds > {official} + {DURATION_MIN_TOLERANCE_SECONDS}
                         AND mf.duration_seconds > {official} + {share})
                     OR (mf.duration_seconds < {official} - {DURATION_MIN_TOLERANCE_SECONDS}
                         AND mf.duration_seconds < {official} - {share}))
                   AND {live})
          ORDER BY {sort_key} ASC, {tie_key} ASC, {year_missing} ASC, titles.year ASC, {id} ASC
          LIMIT {{}}"
    );
    (sql, args)
}

pub(super) fn files_sql(
    dialect: TitleCatalogSqlDialect,
    library_id: &str,
    title_ids: &[String],
) -> (String, Vec<SqlArg>) {
    let placeholders = std::iter::repeat_n("{}", title_ids.len())
        .collect::<Vec<_>>()
        .join(", ");
    let live = title_catalog_live_media_file_predicate(dialect, "mf");
    let sql = format!(
        "SELECT mf.title_id, mf.id, mf.file_path, mf.duration_seconds, mf.edition
           FROM media_files mf
           JOIN titles ON titles.id = mf.title_id
          WHERE mf.title_id IN ({placeholders})
            AND titles.library_id = {{}}
            AND {live}
          ORDER BY mf.title_id, mf.file_path"
    );
    let args = title_ids
        .iter()
        .cloned()
        .chain([library_id.to_string()])
        .map(SqlArg::Text)
        .collect();
    (sql, args)
}

pub(super) async fn candidates(
    datastore: &StoreDatastore,
    library_id: &str,
    after: Option<&DurationCursor>,
    limit: usize,
) -> AppResult<Vec<DurationCandidate>> {
    let dialect = title_catalog_dialect_for_datastore(datastore);
    let (sql, args) = candidates_sql(dialect, library_id, after, limit);
    SqlRuntime::fetch_all(datastore.read_exec(), &sql, &args)
        .await?
        .iter()
        .map(|row| {
            // Aliases only tell whether a part marker belongs to the movie's
            // name; one that cannot be read is left out, as the full title
            // decode does.
            let json = |column: &str| row.opt_json(column).ok().flatten();
            let mut aliases = json("aliases")
                .and_then(|value| serde_json::from_value::<Vec<String>>(value).ok())
                .unwrap_or_default();
            if let Some(JsonValue::Array(tagged)) = json("tagged_aliases_json") {
                aliases.extend(
                    tagged
                        .iter()
                        .filter_map(|alias| alias.get("name")?.as_str().map(str::to_string)),
                );
            }
            Ok(DurationCandidate {
                cursor: DurationCursor {
                    sort_key: row.text("catalog_sort_key")?,
                    tie_key: row.text("catalog_name_tie_key")?,
                    year: row.opt_i32("year")?,
                    title_id: row.text("id")?,
                },
                title_name: row.text("name")?,
                aliases,
                runtime_minutes: row.opt_i32("runtime_minutes")?.unwrap_or_default(),
            })
        })
        .collect()
}

pub(super) async fn files(
    datastore: &StoreDatastore,
    library_id: &str,
    title_ids: &[String],
) -> AppResult<Vec<DurationTitleFile>> {
    if title_ids.is_empty() {
        return Ok(Vec::new());
    }
    // A page holds at most a hundred titles, far below every bind limit.
    let (sql, args) = files_sql(
        title_catalog_dialect_for_datastore(datastore),
        library_id,
        title_ids,
    );
    SqlRuntime::fetch_all(datastore.read_exec(), &sql, &args)
        .await?
        .iter()
        .map(|row| {
            let path = row.text("file_path")?;
            Ok(DurationTitleFile {
                title_id: row.text("title_id")?,
                file: DurationFile {
                    file_id: row.text("id")?,
                    file_name: path
                        .rsplit(['/', '\\'])
                        .next()
                        .unwrap_or_default()
                        .to_string(),
                    duration_seconds: row.opt_i64("duration_seconds")?,
                    edition: row.opt_text("edition")?,
                },
            })
        })
        .collect()
}
