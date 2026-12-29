//! Read-only, keyset-paged queries over the persisted library catalog.

use scryer_application::missing_inventory::{
    Counts, DetailQuery, EpisodeKey, Filter, Gap, MissingEpisode, MissingSeason, MissingTitle,
    SeasonKey, TitleKey, TitleQuery, Totals,
};
use scryer_application::{AppError, AppResult};
use scryer_domain::{CollectionType, EpisodeType, MediaFacet};

use super::media_file_store::live_media_file_predicate_for;
use crate::media::episode_air::episode_aired_by_sql;
use crate::queries::sql_runtime::{SqlArg, SqlRow, SqlRuntime, StoreDatastore};

#[path = "missing_inventory_export.rs"]
mod export;
pub(crate) use export::export;

#[cfg(test)]
#[path = "missing_inventory_tests.rs"]
mod tests;

const ACTIVE: &str = "t.status = 'active' AND t.deleted_at IS NULL";
const YEAR_NULL: &str = "(CASE WHEN t.year IS NULL THEN 1 ELSE 0 END)";

struct InventorySql {
    movie_file: String,
    episode_missing: String,
    aired: String,
    collation: &'static str,
    episodes: &'static str,
    per_title: &'static str,
}

impl InventorySql {
    fn new(datastore: &StoreDatastore) -> Self {
        let live = live_media_file_predicate_for(datastore, "mf");
        Self {
            movie_file: format!("mf.title_id = t.id AND {live}"),
            episode_missing: format!(
                "NOT EXISTS (SELECT 1 FROM file_episode_map m JOIN media_files mf ON mf.id = m.file_id
                    WHERE m.episode_id = e.id AND {live})"
            ),
            aired: episode_aired_by_sql("e", "{}"),
            // SQLite can otherwise build an automatic index over all episodes
            // for a bounded title page or walk the PK to avoid the local sort.
            episodes: match datastore {
                StoreDatastore::Sqlite { .. } => "episodes e INDEXED BY idx_episodes_collection",
                StoreDatastore::Postgres { .. } => "episodes e",
            },
            // PostgreSQL can otherwise answer a page's existence check by
            // hashing every episode and file of the catalog, once per page.
            // An OFFSET keeps the check a probe of the title at hand.
            per_title: match datastore {
                StoreDatastore::Sqlite { .. } => "",
                StoreDatastore::Postgres { .. } => "OFFSET 0",
            },
            collation: match datastore {
                StoreDatastore::Sqlite { .. } => "BINARY",
                StoreDatastore::Postgres { .. } => "\"C\"",
            },
        }
    }

    fn season_matches(&self, gap: Gap) -> String {
        let missing = format!("COUNT(CASE WHEN {} THEN 1 END)", self.episode_missing);
        gap_matches(gap, &missing, "COUNT(*)")
    }

    fn title_matches(&self, gap: Gap) -> String {
        let Self {
            movie_file,
            episode_missing,
            aired,
            episodes,
            per_title,
            ..
        } = self;
        let episodic = match gap {
            Gap::AnyGap => format!("AND {episode_missing}"),
            _ => format!(
                "GROUP BY c.id, c.collection_type HAVING {}",
                self.season_matches(gap)
            ),
        };
        let series = format!(
            "t.facet IN ('series', 'anime') AND EXISTS (
                SELECT 1 FROM collections c
                CROSS JOIN {episodes}
                WHERE c.title_id = t.id AND e.collection_id = c.id AND e.title_id = c.title_id AND {aired} {episodic} {per_title})"
        );
        match gap {
            Gap::AnyGap => format!(
                "((t.facet = 'movie' AND NOT EXISTS (
                    SELECT 1 FROM media_files mf WHERE {movie_file} {per_title})) OR ({series}))"
            ),
            _ => series,
        }
    }

    /// Counts for a bounded title page, using the same indexed probes
    /// as the page's existence check.
    fn episode_counts(&self, gap: Gap) -> String {
        let Self {
            aired,
            episode_missing,
            episodes,
            ..
        } = self;
        let matches = self.season_matches(gap);
        format!(
            "SELECT seasons.title_id, SUM(seasons.missing) AS episodes,
                    SUM(CASE WHEN seasons.collection_type = 'season'
                              AND seasons.missing = seasons.eligible THEN 1 ELSE 0 END) AS whole_seasons
             FROM (
                 SELECT c.title_id, c.collection_type, COUNT(*) AS eligible,
                        COUNT(CASE WHEN {episode_missing} THEN 1 END) AS missing
                 FROM scope t
                 CROSS JOIN collections c CROSS JOIN {episodes}
                 WHERE c.title_id = t.id AND e.collection_id = c.id AND e.title_id = c.title_id
                   AND t.facet IN ('series', 'anime') AND {aired}
                 GROUP BY c.title_id, c.id, c.collection_type
                 HAVING {matches}
             ) seasons GROUP BY seasons.title_id"
        )
    }
}

fn gap_matches(gap: Gap, missing: &str, eligible: &str) -> String {
    match gap {
        Gap::AnyGap => format!("{missing} > 0"),
        Gap::WholeSeasonMissing => {
            format!("c.collection_type = 'season' AND {missing} = {eligible}")
        }
        Gap::ExactlyOneEpisodeMissing => format!("{missing} = 1"),
    }
}

fn titles_scope(datastore: &StoreDatastore, query: &TitleQuery<'_>) -> (String, Vec<SqlArg>) {
    let (predicate, arg) = id_scope(datastore, "t.library_id", query.library_ids);
    let mut scope = format!("{ACTIVE} AND {predicate}");
    let mut args = vec![arg];
    add_facet(&mut scope, &mut args, query.filter, datastore);
    (scope, args)
}

fn id_scope(datastore: &StoreDatastore, column: &str, ids: &[String]) -> (String, SqlArg) {
    if let [id] = ids {
        return (format!("{column} = {{}}"), SqlArg::Text(id.clone()));
    }
    // The set occupies one bind on either engine.
    let predicate = match datastore {
        StoreDatastore::Sqlite { .. } => format!("{column} IN (SELECT value FROM json_each({{}}))"),
        StoreDatastore::Postgres { .. } => {
            format!("{column} = ANY (ARRAY(SELECT jsonb_array_elements_text({{}})))")
        }
    };
    (predicate, SqlArg::Json(serde_json::json!(ids)))
}

fn add_facet(
    sql: &mut String,
    args: &mut Vec<SqlArg>,
    filter: &Filter,
    datastore: &StoreDatastore,
) {
    match filter.facets.as_slice() {
        [] => sql.push_str(" AND FALSE"),
        // All known facets.
        [_, _, _] => {}
        facets => {
            // Keep SQLite on the library catalog index when it can serve the order.
            let column = match datastore {
                StoreDatastore::Sqlite { .. } => "+t.facet",
                StoreDatastore::Postgres { .. } => "t.facet",
            };
            let placeholders = vec!["{}"; facets.len()].join(", ");
            sql.push_str(&format!(" AND {column} IN ({placeholders})"));
            args.extend(
                facets
                    .iter()
                    .map(|facet| SqlArg::Text(facet.as_str().into())),
            );
        }
    }
}

fn title_page_sql(
    datastore: &StoreDatastore,
    query: &TitleQuery<'_>,
    predicates: &InventorySql,
) -> (String, Vec<SqlArg>) {
    ordered_title_page_sql(datastore, query, predicates, true, "")
}

fn ordered_title_page_sql(
    datastore: &StoreDatastore,
    query: &TitleQuery<'_>,
    predicates: &InventorySql,
    group_by_library: bool,
    extra_columns: &str,
) -> (String, Vec<SqlArg>) {
    let (mut scope, mut args) = titles_scope(datastore, query);
    let InventorySql { collation, .. } = predicates;
    let sort = format!("t.catalog_sort_key COLLATE {collation}");
    let tie = format!("t.catalog_name_tie_key COLLATE {collation}");
    let id = format!("t.id COLLATE {collation}");
    let order = title_order(predicates, group_by_library);
    if let Some(after) = &query.window.after {
        let seek = format!(
            "({sort}, {tie}, {YEAR_NULL}, COALESCE(t.year, 0), {id}) > ({{}}, {{}}, {{}}, {{}}, {{}})"
        );
        if group_by_library {
            scope.push_str(&format!(
                " AND (t.library_id, {sort}) >= ({{}}, {{}}) AND (
                      t.library_id > {{}} OR (t.library_id = {{}} AND {seek}))"
            ));
            args.extend([
                SqlArg::Text(after.library_id.clone()),
                SqlArg::Text(after.sort_key.clone()),
                SqlArg::Text(after.library_id.clone()),
                SqlArg::Text(after.library_id.clone()),
            ]);
        } else {
            // This leading range also serves engines that can't use the full
            // tuple as an index bound because of the nullable year.
            scope.push_str(&format!(" AND {sort} >= {{}} AND {seek}"));
            args.push(SqlArg::Text(after.sort_key.clone()));
        }
        args.extend([
            SqlArg::Text(after.sort_key.clone()),
            SqlArg::Text(after.tie_key.clone()),
            SqlArg::I32(i32::from(after.year.is_none())),
            SqlArg::I32(after.year.unwrap_or_default()),
            SqlArg::Text(after.id.clone()),
        ]);
    }
    let matches = predicates.title_matches(query.filter.gap);
    let day = SqlArg::Text(query.window.day.to_string());
    args.extend([day.clone(), SqlArg::I64(query.window.limit)]);
    let titles = match datastore {
        StoreDatastore::Sqlite { .. } if !group_by_library => {
            "titles t INDEXED BY idx_titles_catalog_order_asc"
        }
        _ => "titles t",
    };
    let page = format!(
        "SELECT t.id, t.library_id, t.catalog_sort_key, t.catalog_name_tie_key, t.year, t.facet, t.name{extra_columns}
         FROM {titles} WHERE {scope} AND ({matches}) ORDER BY {order} LIMIT {{}}"
    );
    if !query.selection.counts {
        return (page, args);
    }
    let counts = predicates.episode_counts(query.filter.gap);
    args.push(day);
    let sql = format!(
        "WITH scope AS MATERIALIZED ({page}), counts AS ({counts})
         SELECT t.*, CASE WHEN t.facet = 'movie' THEN 1 ELSE 0 END AS movies,
                CAST(COALESCE(counts.episodes, 0) AS BIGINT) AS episodes,
                CAST(COALESCE(counts.whole_seasons, 0) AS BIGINT) AS whole_seasons
         FROM scope t LEFT JOIN counts ON t.id = counts.title_id ORDER BY {order}"
    );
    (sql, args)
}

fn title_order(predicates: &InventorySql, group_by_library: bool) -> String {
    let collation = predicates.collation;
    let library = if group_by_library {
        "t.library_id, "
    } else {
        ""
    };
    format!(
        "{library}t.catalog_sort_key COLLATE {collation}, t.catalog_name_tie_key COLLATE {collation}, {YEAR_NULL}, t.year, t.id COLLATE {collation}"
    )
}

fn title_key(row: &SqlRow) -> AppResult<TitleKey> {
    Ok(TitleKey {
        id: row.text("id")?,
        library_id: row.text("library_id")?,
        sort_key: row.text("catalog_sort_key")?,
        tie_key: row.text("catalog_name_tie_key")?,
        year: row.opt_i32("year")?,
    })
}

fn decode_counts(row: &SqlRow) -> AppResult<Counts> {
    Ok(Counts {
        movies: row.i64("movies")?,
        episodes: row.i64("episodes")?,
        whole_seasons: row.i64("whole_seasons")?,
    })
}

pub(crate) async fn titles(
    datastore: &StoreDatastore,
    query: &TitleQuery<'_>,
) -> AppResult<(Vec<MissingTitle>, Option<Totals>)> {
    if query.library_ids.is_empty() || query.filter.facets.is_empty() {
        return Ok((Vec::new(), query.selection.totals.then(Totals::default)));
    }
    let predicates = InventorySql::new(datastore);
    let items = if query.selection.page {
        let (sql, args) = title_page_sql(datastore, query, &predicates);
        SqlRuntime::fetch_all(datastore.read_exec(), &sql, &args)
            .await?
            .iter()
            .map(|row| {
                Ok(MissingTitle {
                    key: title_key(row)?,
                    name: row.text("name")?,
                    facet: MediaFacet::parse(&row.text("facet")?)
                        .ok_or_else(|| AppError::Repository("invalid inventory facet".into()))?,
                    counts: if query.selection.counts {
                        decode_counts(row)?
                    } else {
                        Counts::default()
                    },
                })
            })
            .collect::<AppResult<Vec<_>>>()?
    } else {
        Vec::new()
    };
    let totals = if query.selection.totals {
        let (sql, args) = totals_sql(datastore, query, &predicates);
        let row = SqlRuntime::fetch_optional(datastore.read_exec(), &sql, &args)
            .await?
            .ok_or_else(|| AppError::Repository("missing inventory aggregate row".into()))?;
        Some(Totals {
            titles: row.i64("titles")?,
            counts: decode_counts(&row)?,
        })
    } else {
        None
    };
    Ok((items, totals))
}

fn totals_sql(
    datastore: &StoreDatastore,
    query: &TitleQuery<'_>,
    predicates: &InventorySql,
) -> (String, Vec<SqlArg>) {
    let (scope, scope_args) = titles_scope(datastore, query);
    let mut args = vec![SqlArg::Text(query.window.day.to_string())];
    args.extend(scope_args);
    let aired = &predicates.aired;
    let live = live_media_file_predicate_for(datastore, "mf");
    let matches = gap_matches(query.filter.gap, "s.missing", "s.eligible");
    let movie_filter = match query.filter.gap {
        Gap::AnyGap => format!(
            "t.facet = 'movie' AND NOT EXISTS (SELECT 1 FROM media_files mf WHERE {})",
            predicates.movie_file
        ),
        _ => "FALSE".into(),
    };
    // Aggregate the episodes before joining the catalog. A title/collection
    // join inside this step makes PostgreSQL underestimate episode fanout.
    let sql = format!(
        "WITH covered AS (
                  SELECT DISTINCT m.episode_id FROM file_episode_map m
                  JOIN media_files mf ON mf.id = m.file_id WHERE {live}
              ), season_counts AS MATERIALIZED (
                  SELECT e.collection_id, e.title_id, COUNT(*) AS eligible,
                         COUNT(*) - COUNT(covered.episode_id) AS missing
                  FROM episodes e LEFT JOIN covered ON covered.episode_id = e.id
                  WHERE e.collection_id IS NOT NULL AND {aired}
                  GROUP BY e.collection_id, e.title_id
              ), scope AS MATERIALIZED (SELECT t.id, t.facet FROM titles t WHERE {scope}),
              counts AS (
                  SELECT s.title_id, SUM(s.missing) AS episodes,
                         SUM(CASE WHEN c.collection_type = 'season'
                                  AND s.missing = s.eligible THEN 1 ELSE 0 END) AS whole_seasons
                  FROM season_counts s JOIN collections c
                    ON c.id = s.collection_id AND c.title_id = s.title_id
                  JOIN scope t ON t.id = s.title_id
                  WHERE t.facet IN ('series', 'anime') AND {matches}
                  GROUP BY s.title_id
              ),
              missing_movies AS (SELECT COUNT(*) AS movies FROM scope t WHERE {movie_filter}),
              episodic AS (
                  SELECT COUNT(*) AS titles,
                         CAST(COALESCE(SUM(episodes), 0) AS BIGINT) AS episodes,
                         CAST(COALESCE(SUM(whole_seasons), 0) AS BIGINT) AS whole_seasons
                  FROM counts)
         SELECT titles + movies AS titles, movies, episodes, whole_seasons
         FROM episodic CROSS JOIN missing_movies"
    );
    (sql, args)
}

pub(crate) async fn seasons(
    datastore: &StoreDatastore,
    query: &DetailQuery<'_, SeasonKey>,
) -> AppResult<Vec<MissingSeason>> {
    if !query.filter.library_ids.is_empty()
        && !query
            .filter
            .library_ids
            .iter()
            .any(|id| id == query.library_id)
    {
        return Ok(Vec::new());
    }
    let (sql, args) = seasons_sql(datastore, query);
    SqlRuntime::fetch_all(datastore.read_exec(), &sql, &args)
        .await?
        .iter()
        .map(|row| {
            let kind = row.text("collection_type")?;
            Ok(MissingSeason {
                collection_type: CollectionType::parse(&kind).ok_or_else(|| {
                    AppError::Repository("invalid inventory collection type".into())
                })?,
                key: SeasonKey {
                    id: row.text("id")?,
                    collection_type: kind,
                    number: row.opt_f64("number_key")?,
                },
                number: row.text("collection_index")?,
                label: row.opt_text("label")?,
                eligible_episodes: row.i64("eligible")?,
                missing_episodes: row.i64("missing")?,
            })
        })
        .collect()
}

fn seasons_sql(
    datastore: &StoreDatastore,
    query: &DetailQuery<'_, SeasonKey>,
) -> (String, Vec<SqlArg>) {
    let predicates = InventorySql::new(datastore);
    let mut scope = format!(
        "{ACTIVE} AND t.facet IN ('series', 'anime') AND t.id = {{}} AND t.library_id = {{}}"
    );
    let mut args = vec![
        SqlArg::Text(query.title_id.into()),
        SqlArg::Text(query.library_id.into()),
    ];
    add_facet(&mut scope, &mut args, query.filter, datastore);
    let collation = predicates.collation;
    let kind = format!("c.collection_type COLLATE {collation}");
    let id = format!("c.id COLLATE {collation}");
    let number = numeric_order(datastore, "c.collection_index");
    // The collection index bounds the scan to the title. Sort its numbers
    // locally, with an identical seek tuple on either database.
    if let Some(after) = &query.window.after {
        scope.push_str(&format!(
            " AND ({kind}, {number} IS NULL, COALESCE({number}, 0), {id}) > ({{}}, {{}}, {{}}, {{}})"
        ));
        args.extend([
            SqlArg::Text(after.collection_type.clone()),
            SqlArg::Bool(after.number.is_none()),
            SqlArg::F64(after.number.unwrap_or_default()),
            SqlArg::Text(after.id.clone()),
        ]);
    }
    let InventorySql {
        aired,
        episode_missing,
        episodes,
        ..
    } = &predicates;
    let matches = predicates.season_matches(query.filter.gap);
    args.extend([
        SqlArg::Text(query.window.day.to_string()),
        SqlArg::I64(query.window.limit),
    ]);
    let sql = format!(
        "SELECT c.id, c.collection_type, c.collection_index, c.label, {number} AS number_key,
                COUNT(*) AS eligible, COUNT(CASE WHEN {episode_missing} THEN 1 END) AS missing
         FROM titles t JOIN libraries l ON l.id = t.library_id
         JOIN collections c ON c.title_id = t.id
         JOIN {episodes} ON e.collection_id = c.id AND e.title_id = t.id
         WHERE {scope} AND {aired}
         GROUP BY c.id, c.collection_type, c.collection_index, c.label
         HAVING {matches} ORDER BY {kind}, {number} IS NULL, number_key, {id} LIMIT {{}}"
    );
    (sql, args)
}

pub(crate) async fn episodes(
    datastore: &StoreDatastore,
    query: &DetailQuery<'_, EpisodeKey>,
    collection_id: &str,
) -> AppResult<Option<Vec<MissingEpisode>>> {
    let (sql, args) = episodes_sql(datastore, query, collection_id);
    let rows = SqlRuntime::fetch_all(datastore.read_exec(), &sql, &args).await?;
    if rows.is_empty() {
        return Ok(None);
    }
    let mut items = Vec::with_capacity(rows.len());
    for row in &rows {
        // A valid empty collection page yields one row with null episode fields.
        if let Some(id) = row.opt_text("id")? {
            items.push(MissingEpisode {
                key: EpisodeKey {
                    id,
                    number: row.opt_f64("number_key")?,
                },
                number: row.opt_text("episode_number")?,
                absolute_number: row.opt_text("absolute_number")?,
                label: row.opt_text("episode_label")?,
                name: row.opt_text("title")?,
                episode_type: EpisodeType::parse(&row.text("episode_type")?)
                    .ok_or_else(|| AppError::Repository("invalid inventory episode type".into()))?,
            });
        }
    }
    Ok(Some(items))
}

fn episodes_sql(
    datastore: &StoreDatastore,
    query: &DetailQuery<'_, EpisodeKey>,
    collection_id: &str,
) -> (String, Vec<SqlArg>) {
    let InventorySql {
        aired,
        episode_missing,
        collation,
        episodes,
        ..
    } = InventorySql::new(datastore);
    let mut args = vec![
        SqlArg::Text(query.title_id.into()),
        SqlArg::Text(query.library_id.into()),
        SqlArg::Text(collection_id.into()),
        SqlArg::Text(query.window.day.to_string()),
    ];
    let mut predicate = format!("{aired} AND {episode_missing}");
    add_facet(&mut predicate, &mut args, query.filter, datastore);
    let number = numeric_order(datastore, "e.episode_number");
    let id = format!("e.id COLLATE {collation}");
    if let Some(after) = &query.window.after {
        predicate.push_str(&format!(
            " AND ({number} IS NULL, COALESCE({number}, 0), {id}) > ({{}}, {{}}, {{}})"
        ));
        args.extend([
            SqlArg::Bool(after.number.is_none()),
            SqlArg::F64(after.number.unwrap_or_default()),
            SqlArg::Text(after.id.clone()),
        ]);
    }
    args.push(SqlArg::I64(query.window.limit));
    // Select the collection by its PK and order only its own episodes.
    let sql = format!(
        "WITH scope AS MATERIALIZED (
             SELECT c.id, c.title_id, t.facet FROM titles t JOIN libraries l ON l.id = t.library_id
             JOIN collections c ON c.title_id = t.id
             WHERE {ACTIVE} AND t.facet IN ('series', 'anime') AND t.id = {{}} AND t.library_id = {{}} AND c.id = {{}}
         ), page AS (
             SELECT e.id, e.episode_number, e.absolute_number, e.episode_label, e.title, e.episode_type,
                    {number} AS number_key
             FROM scope t CROSS JOIN {episodes}
             WHERE e.collection_id = t.id AND e.title_id = t.title_id AND {predicate}
             ORDER BY {number} IS NULL, number_key, {id} LIMIT {{}}
         )
         SELECT page.* FROM scope LEFT JOIN page ON TRUE
         ORDER BY page.number_key IS NULL, page.number_key, page.id COLLATE {collation}"
    );
    (sql, args)
}

/// Catalog numbers are text, including decimal episode numbers. Compare
/// signed decimals numerically and put missing or nonnumeric labels last.
/// The length bound keeps the cast finite and prevents overflow on both engines.
fn numeric_order(datastore: &StoreDatastore, column: &str) -> String {
    let trimmed = format!("trim({column})");
    let valid = match datastore {
        StoreDatastore::Sqlite { .. } => {
            let unsigned = format!(
                "(CASE WHEN substr({trimmed}, 1, 1) IN ('+', '-') THEN substr({trimmed}, 2) ELSE {trimmed} END)"
            );
            let digits = format!("replace({unsigned}, '.', '')");
            format!(
                "length({digits}) > 0 AND length({unsigned}) - length({digits}) <= 1
                 AND trim({digits}, '0123456789') = ''"
            )
        }
        StoreDatastore::Postgres { .. } => {
            format!("{trimmed} ~ '^[+-]?([0-9]+([.][0-9]*)?|[.][0-9]+)$'")
        }
    };
    format!(
        "(CASE WHEN length({trimmed}) <= 64 AND {valid} THEN CAST({trimmed} AS DOUBLE PRECISION) END)"
    )
}
