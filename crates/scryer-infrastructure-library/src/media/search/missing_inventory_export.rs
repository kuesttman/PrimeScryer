use scryer_application::missing_inventory::{
    ExportEntry, ExportEpisode, ExportFormat, ExportReader, Paging, TitleSelection, Window,
};
use scryer_domain::ExternalId;

use super::{
    AppResult, Filter, Gap, InventorySql, SqlArg, SqlRow, SqlRuntime, StoreDatastore, TitleKey,
    TitleQuery, id_scope, title_key, title_order, title_page_sql,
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
    title_ids: Vec<String>,
    collections_after: Option<[String; 3]>,
    collection_ids: Vec<String>,
    episodes_after: Option<[String; 2]>,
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
            title_ids: Vec::new(),
            collections_after: None,
            collection_ids: Vec::new(),
            episodes_after: None,
        })
    }

    async fn fetch(&mut self, sql: &str, args: &[SqlArg]) -> AppResult<Vec<SqlRow>> {
        let tx = self.tx.as_mut().expect("open inventory export snapshot");
        SqlRuntime::fetch_all(SqlExec::Tx(tx), sql, args).await
    }

    async fn next_titles(&mut self) -> AppResult<Vec<ExportEntry>> {
        let query = TitleQuery {
            library_ids: &self.library_ids,
            filter: &self.filter,
            window: &self.titles,
            selection: TitleSelection::default(),
        };
        let (mut sql, args) = title_page_sql(&self.datastore, &query, &self.predicates);
        if self.csv && matches!(self.filter.gap, Gap::AnyGap) {
            let order = title_order(&self.predicates);
            sql = format!(
                "WITH page AS MATERIALIZED ({sql})
                 SELECT t.*, COALESCE(l.name, m.library_id) AS library_name,
                        m.external_ids, m.imdb_id, m.first_aired AS air_date
                 FROM page t LEFT JOIN titles m ON m.id = t.id AND t.facet = 'movie'
                 LEFT JOIN libraries l ON l.id = m.library_id ORDER BY {order}"
            );
        }
        let rows = self.fetch(&sql, &args).await?;
        self.titles_exhausted = (rows.len() as i64) < self.titles.limit;
        self.titles.after = rows.last().map(title_key).transpose()?;
        self.collections_after = None;

        let mut movies = Vec::new();
        for row in &rows {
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
                movies.push(entry);
            } else {
                self.title_ids.push(row.text("id")?);
            }
        }
        Ok(movies)
    }

    async fn next_collections(&mut self) -> AppResult<()> {
        let (mut scope, arg) = id_scope(&self.datastore, "c.title_id", &self.title_ids);
        let mut args = vec![arg];
        let order = "c.title_id, c.collection_type, c.id";
        if let Some(key) = &self.collections_after {
            scope.push_str(&format!(" AND ({order}) > ({{}}, {{}}, {{}})"));
            args.extend(key.iter().cloned().map(SqlArg::Text));
        }
        // For a gap restriction, evaluate the collection once here. Episode
        // pages can then seek without recounting the collection for each row.
        let qualified = if matches!(self.filter.gap, Gap::AnyGap) {
            String::new()
        } else {
            let InventorySql {
                episodes, aired, ..
            } = &self.predicates;
            let matches = self.predicates.season_matches(self.filter.gap);
            args.push(SqlArg::Text(self.titles.day.to_string()));
            format!(
                " AND EXISTS (SELECT 1 FROM {episodes}
                   WHERE e.collection_id = c.id AND e.title_id = c.title_id AND {aired}
                   GROUP BY e.collection_id HAVING {matches})"
            )
        };
        args.push(SqlArg::I64(self.titles.limit));
        let sql = format!(
            "SELECT c.id, c.title_id, c.collection_type FROM collections c
             WHERE {scope}{qualified} ORDER BY {order} LIMIT {{}}"
        );
        let rows = self.fetch(&sql, &args).await?;
        if (rows.len() as i64) < self.titles.limit {
            self.title_ids.clear();
        } else if let Some(last) = rows.last() {
            self.collections_after = Some([
                last.text("title_id")?,
                last.text("collection_type")?,
                last.text("id")?,
            ]);
        }
        self.collection_ids = rows
            .iter()
            .map(|row| row.text("id"))
            .collect::<AppResult<_>>()?;
        Ok(())
    }

    async fn next_episodes(&mut self) -> AppResult<Vec<ExportEntry>> {
        let InventorySql {
            episodes,
            aired,
            episode_missing,
            ..
        } = &self.predicates;
        let (scope, arg) = id_scope(&self.datastore, "c.id", &self.collection_ids);
        let mut args = vec![arg, SqlArg::Text(self.titles.day.to_string())];
        let seek = if let Some([collection_id, episode_id]) = &self.episodes_after {
            args.extend([
                SqlArg::Text(collection_id.clone()),
                SqlArg::Text(collection_id.clone()),
                SqlArg::Text(episode_id.clone()),
            ]);
            "AND c.id >= {} AND (c.id, e.id) > ({}, {})"
        } else {
            ""
        };
        args.push(SqlArg::I64(self.titles.limit));
        let mut sql = format!(
            "SELECT e.id, c.id AS collection_id, c.title_id, c.collection_index,
                    COALESCE(e.episode_number, e.absolute_number) AS episode_number,
                    e.title AS episode_title
             FROM collections c CROSS JOIN {episodes}
             WHERE {scope} AND e.collection_id = c.id AND e.title_id = c.title_id
               AND {aired} AND {episode_missing} {seek}
             ORDER BY c.id, e.id LIMIT {{}}"
        );
        let (extra_columns, extra_joins) = if self.csv {
            let aggregate = match &self.datastore {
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
        sql = format!(
            "WITH page AS MATERIALIZED ({sql})
             SELECT p.*, t.name, t.year{extra_columns}
             FROM page p JOIN titles t ON t.id = p.title_id {extra_joins}
             ORDER BY p.collection_id, p.id"
        );
        let rows = self.fetch(&sql, &args).await?;
        if (rows.len() as i64) < self.titles.limit {
            self.collection_ids.clear();
            self.episodes_after = None;
        } else if let Some(last) = rows.last() {
            self.episodes_after = Some([last.text("collection_id")?, last.text("id")?]);
        }
        rows.iter()
            .map(|row| {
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
                Ok(entry)
            })
            .collect()
    }
}

#[async_trait::async_trait]
impl ExportReader for Reader {
    async fn next_page(&mut self) -> AppResult<Vec<ExportEntry>> {
        while self.tx.is_some() {
            let entries = if !self.collection_ids.is_empty() {
                self.next_episodes().await?
            } else if !self.title_ids.is_empty() {
                self.next_collections().await?;
                continue;
            } else if !self.titles_exhausted {
                self.next_titles().await?
            } else {
                self.tx
                    .take()
                    .expect("open export snapshot")
                    .commit()
                    .await?;
                break;
            };
            if !entries.is_empty() {
                return Ok(entries);
            }
        }
        Ok(Vec::new())
    }
}

fn csv_metadata(row: &SqlRow, entry: &mut ExportEntry) -> AppResult<()> {
    entry.library = row.text("library_name")?;
    entry.date = row.opt_text("air_date")?;
    let mut title_ids = external_ids(row, "external_ids")?;
    if let Some(value) = row.opt_text("imdb_id")? {
        if !title_ids
            .iter()
            .any(|id| id.source == "imdb" && id.value == value)
        {
            title_ids.push(ExternalId::new("imdb", value));
        }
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
