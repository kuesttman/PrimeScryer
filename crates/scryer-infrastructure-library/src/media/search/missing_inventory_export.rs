use std::collections::VecDeque;

use scryer_application::missing_inventory::{
    EpisodeKey, ExportEntry, ExportEpisode, ExportFormat, ExportReader, Paging, SeasonKey,
    TitleSelection, Window,
};
use scryer_domain::ExternalId;

use super::{
    AppResult, Filter, Gap, InventorySql, SqlArg, SqlRow, SqlRuntime, StoreDatastore, TitleKey,
    TitleQuery, numeric_order, ordered_title_page_sql, title_key, title_order,
};
use crate::queries::sql_runtime::{SqlExec, SqlTx, repo_err};

const PAGE_SIZE: i64 = 100;

pub(crate) async fn export(
    datastore: &StoreDatastore,
    library_ids: Vec<String>,
    filter: Filter,
    format: ExportFormat,
) -> AppResult<Box<dyn ExportReader>> {
    Ok(Box::new(
        Reader::begin(datastore, library_ids, filter, format).await?,
    ))
}

struct Reader {
    datastore: StoreDatastore,
    tx: Option<SqlTx<'static>>,
    predicates: InventorySql,
    library_ids: Vec<String>,
    filter: Filter,
    csv: bool,
    titles: Window<TitleKey>,
    titles_exhausted: bool,
    series: Vec<(usize, String)>,
    movies: VecDeque<(usize, ExportEntry)>,
    collections_after: Option<(usize, SeasonKey)>,
    collections: Vec<(usize, String)>,
    episodes_after: Option<(usize, EpisodeKey)>,
    entries: VecDeque<ExportEntry>,
}

impl Reader {
    async fn begin(
        datastore: &StoreDatastore,
        library_ids: Vec<String>,
        filter: Filter,
        format: ExportFormat,
    ) -> AppResult<Self> {
        let mut titles = Window::new("missing inventory export", Paging::default())?;
        titles.limit = PAGE_SIZE;
        let tx = if library_ids.is_empty() || filter.facets.is_empty() {
            None
        } else {
            Some(match datastore {
                StoreDatastore::Sqlite { pool, .. } => {
                    SqlTx::Sqlite(pool.begin().await.map_err(repo_err)?)
                }
                StoreDatastore::Postgres { pool } => SqlTx::Postgres(
                    pool.begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
                        .await
                        .map_err(repo_err)?,
                ),
            })
        };
        Ok(Self {
            datastore: datastore.clone(),
            tx,
            predicates: InventorySql::new(datastore),
            library_ids,
            filter,
            csv: matches!(format, ExportFormat::Csv),
            titles,
            titles_exhausted: false,
            series: Vec::new(),
            movies: VecDeque::new(),
            collections_after: None,
            collections: Vec::new(),
            episodes_after: None,
            entries: VecDeque::new(),
        })
    }

    async fn fetch(&mut self, sql: &str, args: &[SqlArg]) -> AppResult<Vec<SqlRow>> {
        let tx = self.tx.as_mut().expect("open inventory export snapshot");
        SqlRuntime::fetch_all(SqlExec::Tx(tx), sql, args).await
    }

    async fn next_titles(&mut self) -> AppResult<()> {
        let query = TitleQuery {
            library_ids: &self.library_ids,
            filter: &self.filter,
            window: &self.titles,
            selection: TitleSelection::default(),
        };
        let (sql, args) = titles_sql(&self.datastore, &query, &self.predicates, self.csv);
        let rows = self.fetch(&sql, &args).await?;
        self.titles_exhausted = (rows.len() as i64) < self.titles.limit;
        self.titles.after = rows.last().map(title_key).transpose()?;
        self.collections_after = None;

        for (position, row) in rows.iter().enumerate() {
            if row.text("facet")? == "movie" {
                let mut entry = ExportEntry {
                    id: row.text("id")?,
                    title: row.text("name")?,
                    year: row.opt_i32("year")?,
                    ..ExportEntry::default()
                };
                if self.csv {
                    csv_metadata(row, &mut entry)?;
                }
                self.movies.push_back((position, entry));
            } else {
                self.series.push((position, row.text("id")?));
            }
        }
        Ok(())
    }

    async fn next_collections(&mut self) -> AppResult<()> {
        let (sql, args) = collections_sql(
            &self.datastore,
            &self.predicates,
            &self.titles,
            self.filter.gap,
            &self.series,
            self.collections_after.as_ref(),
        );
        let rows = self.fetch(&sql, &args).await?;
        if (rows.len() as i64) < self.titles.limit {
            self.series.clear();
        } else if let Some(last) = rows.last() {
            self.collections_after = Some((
                last.i64("title_position")? as usize,
                SeasonKey {
                    collection_type: last.text("collection_type")?,
                    number: last.opt_f64("number_key")?,
                    id: last.text("id")?,
                },
            ));
        }
        self.collections = rows
            .iter()
            .map(|row| Ok((row.i64("title_position")? as usize, row.text("id")?)))
            .collect::<AppResult<_>>()?;
        Ok(())
    }

    async fn next_episodes(&mut self) -> AppResult<()> {
        let (sql, args) = episodes_sql(
            &self.datastore,
            &self.predicates,
            &self.titles,
            &self.collections,
            self.episodes_after.as_ref(),
            self.csv,
        );
        let rows = self.fetch(&sql, &args).await?;
        for row in &rows {
            let title_position = self.collections[row.i64("collection_position")? as usize].0;
            // Both streams belong to the same bounded title page. Emit each
            // film before the next series in title order without querying
            // collections and episodes once per title.
            while self
                .movies
                .front()
                .is_some_and(|(position, _)| *position < title_position)
            {
                let (_, movie) = self.movies.pop_front().expect("preceding movie");
                self.entries.push_back(movie);
            }
            let mut entry = ExportEntry {
                id: row.text("id")?,
                title: row.text("name")?,
                year: row.opt_i32("year")?,
                episode: Some(ExportEpisode {
                    season: row.text("collection_index")?,
                    number: row.opt_text("episode_number")?,
                    title: row.opt_text("episode_title")?,
                }),
                ..ExportEntry::default()
            };
            if self.csv {
                csv_metadata(row, &mut entry)?;
            }
            self.entries.push_back(entry);
        }
        if (rows.len() as i64) < self.titles.limit {
            self.collections.clear();
            self.episodes_after = None;
        } else if let Some(last) = rows.last() {
            self.episodes_after = Some((
                last.i64("collection_position")? as usize,
                EpisodeKey {
                    high_priority: false,
                    number: last.opt_f64("number_key")?,
                    id: last.text("id")?,
                },
            ));
        }
        Ok(())
    }
}

#[async_trait::async_trait]
impl ExportReader for Reader {
    async fn next_page(&mut self) -> AppResult<Vec<ExportEntry>> {
        while self.entries.is_empty() && self.tx.is_some() {
            if !self.collections.is_empty() {
                self.next_episodes().await?;
            } else if !self.series.is_empty() {
                self.next_collections().await?;
            } else if !self.movies.is_empty() {
                self.entries
                    .extend(self.movies.drain(..).map(|(_, entry)| entry));
            } else if !self.titles_exhausted {
                self.next_titles().await?;
            } else {
                self.tx
                    .take()
                    .expect("open export snapshot")
                    .commit()
                    .await?;
            }
        }
        let count = self.entries.len().min(PAGE_SIZE as usize);
        Ok(self.entries.drain(..count).collect())
    }
}

fn titles_sql(
    datastore: &StoreDatastore,
    query: &TitleQuery<'_>,
    predicates: &InventorySql,
    csv: bool,
) -> (String, Vec<SqlArg>) {
    // A single library can use its more selective catalog index.
    let one_library = query.library_ids.len() == 1;
    // Only movies are written straight from this page, and only this gap has any.
    let metadata = csv && matches!(query.filter.gap, Gap::AnyGap);
    let columns = if metadata {
        ", t.external_ids, t.imdb_id, t.first_aired AS air_date"
    } else {
        ""
    };
    let (mut sql, args) =
        ordered_title_page_sql(datastore, query, predicates, one_library, columns, None);
    if metadata {
        let order = title_order(predicates, one_library);
        sql = format!(
            "WITH page AS MATERIALIZED ({sql})
             SELECT t.*, COALESCE(l.name, t.library_id) AS library_name
             FROM page t LEFT JOIN libraries l ON l.id = t.library_id ORDER BY {order}"
        );
    }
    (sql, args)
}

// The ordinal is the parent's full sort key within its bounded page. Keep
// it stable across child seeks and exclude parents already passed.
fn batch_values<'a>(ids: impl Iterator<Item = (usize, &'a str)>) -> (String, Vec<SqlArg>) {
    let mut values = Vec::new();
    let mut args = Vec::new();
    for (position, id) in ids {
        values.push(format!("({position}, CAST({{}} AS TEXT))"));
        args.push(SqlArg::Text(id.into()));
    }
    (values.join(", "), args)
}

/// The seasons named by a batch of keys, read key by key. PostgreSQL would
/// otherwise read every season of the catalog to join a full batch.
fn batched_collections(datastore: &StoreDatastore, column: &str) -> String {
    match datastore {
        StoreDatastore::Sqlite { .. } => {
            format!("batch b CROSS JOIN collections c ON c.{column} = b.id")
        }
        StoreDatastore::Postgres { .. } => format!(
            "batch b CROSS JOIN LATERAL (
                 SELECT s.id, s.title_id, s.collection_type, s.collection_index
                 FROM collections s WHERE s.{column} = b.id OFFSET 0) c"
        ),
    }
}

fn collections_sql(
    datastore: &StoreDatastore,
    predicates: &InventorySql,
    window: &Window<TitleKey>,
    gap: Gap,
    series: &[(usize, String)],
    after: Option<&(usize, SeasonKey)>,
) -> (String, Vec<SqlArg>) {
    let (values, mut args) = batch_values(
        series
            .iter()
            .skip_while(|(position, _)| after.is_some_and(|(start, _)| position < start))
            .map(|(position, id)| (*position, id.as_str())),
    );
    let collation = predicates.collation;
    let kind = format!("c.collection_type COLLATE {collation}");
    let number = numeric_order(datastore, "c.collection_index");
    let id = format!("c.id COLLATE {collation}");
    let seek = if let Some((position, key)) = after {
        args.extend([
            SqlArg::I32(*position as i32),
            SqlArg::Text(key.collection_type.clone()),
            SqlArg::Bool(key.number.is_none()),
            SqlArg::F64(key.number.unwrap_or_default()),
            SqlArg::Text(key.id.clone()),
        ]);
        format!(
            "AND (b.position, {kind}, {number} IS NULL, COALESCE({number}, 0), {id})
                 > ({{}}, {{}}, {{}}, {{}}, {{}})"
        )
    } else {
        String::new()
    };
    // A restricted gap applies to the whole collection before paging its
    // missing episodes. Reuse the same eligibility and coverage predicates.
    let qualified = if matches!(gap, Gap::AnyGap) {
        String::new()
    } else {
        let InventorySql {
            episodes, aired, ..
        } = predicates;
        let matches = predicates.season_matches(gap);
        args.push(SqlArg::Text(window.day.to_string()));
        format!(
            "AND EXISTS (SELECT 1 FROM {episodes}
               WHERE e.collection_id = c.id AND e.title_id = c.title_id AND {aired}
               GROUP BY e.collection_id HAVING {matches})"
        )
    };
    args.push(SqlArg::I64(window.limit));
    let source = batched_collections(datastore, "title_id");
    let sql = format!(
        "WITH batch(position, id) AS (VALUES {values})
         SELECT c.id, b.position AS title_position, c.collection_type, {number} AS number_key
         FROM {source}
         WHERE TRUE {seek} {qualified}
         ORDER BY b.position, {kind}, {number} IS NULL, number_key, {id} LIMIT {{}}"
    );
    (sql, args)
}

fn episodes_sql(
    datastore: &StoreDatastore,
    predicates: &InventorySql,
    window: &Window<TitleKey>,
    collections: &[(usize, String)],
    after: Option<&(usize, EpisodeKey)>,
    csv: bool,
) -> (String, Vec<SqlArg>) {
    let InventorySql {
        episodes,
        aired,
        episode_missing,
        collation,
        ..
    } = predicates;
    let start = after.map_or(0, |(position, _)| *position);
    let (values, mut args) = batch_values(
        collections
            .iter()
            .enumerate()
            .skip(start)
            .map(|(position, (_, id))| (position, id.as_str())),
    );
    args.push(SqlArg::Text(window.day.to_string()));
    let number = numeric_order(datastore, "e.episode_number");
    let id = format!("e.id COLLATE {collation}");
    let seek = if let Some((position, key)) = after {
        args.extend([
            SqlArg::I32(*position as i32),
            SqlArg::Bool(key.number.is_none()),
            SqlArg::F64(key.number.unwrap_or_default()),
            SqlArg::Text(key.id.clone()),
        ]);
        format!(
            "AND (b.position, {number} IS NULL, COALESCE({number}, 0), {id})
                 > ({{}}, {{}}, {{}}, {{}})"
        )
    } else {
        String::new()
    };
    args.push(SqlArg::I64(window.limit));
    let (extra_columns, extra_joins) = if csv {
        let aggregate = match datastore {
            StoreDatastore::Sqlite { .. } => {
                "json_group_array(json_object('source', x.source, 'value', x.external_id))"
            }
            StoreDatastore::Postgres { .. } => {
                "jsonb_agg(jsonb_build_object('source', x.source, 'value', x.external_id))"
            }
        };
        (
            format!(
                ", COALESCE(l.name, t.library_id) AS library_name,
                   t.external_ids, t.imdb_id, e.air_date, e.tvdb_id, e.tmdb_id,
                   (SELECT {aggregate} FROM episode_external_ids x WHERE x.episode_id = p.id) AS episode_external_ids"
            ),
            "LEFT JOIN libraries l ON l.id = t.library_id JOIN episodes e ON e.id = p.id",
        )
    } else {
        (String::new(), "")
    };
    let source = batched_collections(datastore, "id");
    let sql = format!(
        "WITH batch(position, id) AS (VALUES {values}), page AS MATERIALIZED (
             SELECT e.id, b.position AS collection_position, c.title_id, c.collection_index,
                    COALESCE(e.episode_number, e.absolute_number) AS episode_number,
                    e.title AS episode_title, {number} AS number_key
             FROM {source} CROSS JOIN {episodes}
             WHERE e.collection_id = c.id AND e.title_id = c.title_id
               AND {aired} AND {episode_missing} {seek}
             ORDER BY b.position, {number} IS NULL, number_key, {id} LIMIT {{}}
         )
         SELECT p.*, t.name, t.year{extra_columns}
         FROM page p JOIN titles t ON t.id = p.title_id {extra_joins}
         ORDER BY p.collection_position, p.number_key IS NULL, p.number_key, p.id COLLATE {collation}"
    );
    (sql, args)
}

#[cfg(test)]
pub(super) fn cursor_queries(datastore: &StoreDatastore) -> [(String, Vec<SqlArg>); 3] {
    let predicates = InventorySql::new(datastore);
    let mut window = Window::new((), Paging::default()).unwrap();
    window.limit = PAGE_SIZE;
    window.after = Some(TitleKey {
        high_priority: false,
        library_id: "series_default_library".into(),
        sort_key: "series 4000".into(),
        tie_key: "Series 4000".into(),
        year: None,
        id: "series-4000".into(),
    });
    // No facet at all is `AND FALSE`, which would plan an empty result.
    let filter = Filter {
        facets: vec![
            scryer_domain::MediaFacet::Movie,
            scryer_domain::MediaFacet::Series,
            scryer_domain::MediaFacet::Anime,
        ],
        ..Filter::default()
    };
    let query = TitleQuery {
        library_ids: &[
            "series_default_library".into(),
            "anime_default_library".into(),
        ],
        filter: &filter,
        window: &window,
        selection: TitleSelection::default(),
    };
    // Full batches, so the planner weighs the pages it really gets.
    let series: Vec<_> = (0..PAGE_SIZE as usize)
        .map(|index| (index, format!("series-{}", 4000 + index)))
        .collect();
    let season = (
        0,
        SeasonKey {
            id: "season-series-4000".into(),
            collection_type: "season".into(),
            number: Some(1.0),
        },
    );
    let collections: Vec<_> = (0..PAGE_SIZE as usize)
        .map(|index| (index, format!("season-series-{}", 4000 + index)))
        .collect();
    let episode = (
        0,
        EpisodeKey {
            high_priority: false,
            id: "season-series-4000-5".into(),
            number: Some(5.0),
        },
    );
    [
        titles_sql(datastore, &query, &predicates, true),
        collections_sql(
            datastore,
            &predicates,
            &window,
            Gap::ExactlyOneEpisodeMissing,
            &series,
            Some(&season),
        ),
        episodes_sql(
            datastore,
            &predicates,
            &window,
            &collections,
            Some(&episode),
            true,
        ),
    ]
}

fn csv_metadata(row: &SqlRow, entry: &mut ExportEntry) -> AppResult<()> {
    entry.library = row.text("library_name")?;
    entry.date = row.opt_text("air_date")?;
    let mut title_ids = external_ids(row, "external_ids")?;
    if let Some(value) = row.opt_text("imdb_id")?
        && !title_ids
            .iter()
            .any(|id| id.source == "imdb" && id.value == value)
    {
        title_ids.push(ExternalId::new("imdb", value));
    }
    let mut episode_ids = Vec::new();
    if entry.episode.is_some() {
        episode_ids = external_ids(row, "episode_external_ids")?;
        for (source, column) in [("tmdb", "tmdb_id"), ("tvdb", "tvdb_id")] {
            if let Some(value) = row.opt_text(column)? {
                episode_ids.push(ExternalId::new(source, value));
            }
        }
        episode_ids.sort_unstable_by(|a, b| (&a.source, &a.value).cmp(&(&b.source, &b.value)));
        episode_ids.dedup();
    }
    entry.external_ids = Some(serde_json::json!({"title": title_ids, "episode": episode_ids}));
    Ok(())
}

fn external_ids(row: &SqlRow, column: &str) -> AppResult<Vec<ExternalId>> {
    Ok(row
        .opt_json(column)?
        .map(serde_json::from_value)
        .transpose()
        .map_err(repo_err)?
        .unwrap_or_default())
}
