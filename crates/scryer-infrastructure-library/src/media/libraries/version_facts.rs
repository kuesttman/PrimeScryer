//! What the catalog stores about the versions a library's titles keep, read
//! in pages for the versions report.
//!
//! Only reads: nothing is written, and no file or folder is touched. Every
//! read of a page runs in one read transaction, so the page comes from one
//! view of the catalog: on PostgreSQL a `REPEATABLE READ READ ONLY`
//! transaction, on SQLite one deferred transaction.
//!
//! A title is listed when it keeps more than one file for a film or for one
//! episode, or when a scan found a second folder for it. A film linked to a
//! series is that link's file, not a version of the series, and is left out.
//!
//! A page costs a fixed number of statements, whatever the number of titles
//! and files in it (one more per slice of binds when an id list is longer
//! than one statement accepts):
//!
//! 1. the page's titles, by `idx_titles_library_name`, which serves the
//!    filter, the order and the cursor; each title is probed through
//!    `idx_episodes_title`, `idx_media_files_title_path_size`,
//!    `idx_file_episode_map_episode`, the key of
//!    `file_series_movie_link_map` and
//!    `idx_library_scan_unmatched_items_title_id`;
//! 2. the episodes that have more than one file, by `idx_episodes_title`,
//!    each probed through `idx_file_episode_map_episode`;
//! 3. the files of the titles that have no episode, by
//!    `idx_media_files_title_path_size`;
//! 4. the files of those episodes, by `idx_file_episode_map_episode`;
//! 5. what the catalog stores about those files, by the keys of `media_files`
//!    and `media_file_analyses`;
//! 6. the folders a scan found beside the title's own, by
//!    `idx_library_scan_unmatched_items_title_id`.
//!
//! The page is cut to its file budget after the third read, so the last
//! three read only what the page returns. A read whose list is empty is not
//! issued. The fifth is the only one that reads a wide value, the stored
//! analysis, and only the audio languages are decoded from it, off the async
//! runtime.
//!
//! The episodes' files are read by the episodes' ids, not joined to the
//! titles: PostgreSQL otherwise reads every link of the catalog to hash
//! them once a page covers enough episodes.

use std::collections::{BTreeSet, HashMap};

use scryer_application::{AppError, AppResult, ProfileSlot, VERSION_OUTSIDE_FOLDER_SCAN_REASON};
use scryer_domain::version_slot_plan::{
    PlanFileRole, PlanUnitKey, VersionFactsCursor, VersionFactsPage, VersionFactsRequest,
    VersionFactsTotals, VersionFileFacts, VersionOutsideFolder, VersionTitleFacts,
    VersionUnitFacts,
};
use scryer_infrastructure_sql::compressed_blob::{MEDIA_ANALYSIS_MAX_BYTES, decompress_text};
use serde::Deserialize;

use crate::media::id_list_statements::{id_list_statements, max_binds};
use crate::queries::sql_runtime::{
    SqlArg, SqlExec, SqlRow, SqlRuntime, SqlTx, StoreDatastore, repo_err,
};

/// Most ids one statement binds once a list is longer than one statement
/// accepts.
const IDS_PER_STATEMENT: usize = 5_000;

/// The transaction a PostgreSQL page reads in: one snapshot for every
/// statement, and no write.
const POSTGRES_READ_BEGIN: &str = "BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY";

/// Whether a scan found a second folder for the title held by alias `t`.
/// Binds the scan's reason for such a folder.
const OUTSIDE_FOLDER: &str = "(SELECT 1 FROM library_scan_unmatched_items u \
     WHERE u.title_id = t.id AND u.status = 'pending' AND u.reason_code = {} LIMIT 1) IS NOT NULL";

/// Whether the title held by alias `t` keeps more than one file for its film
/// or for one of its episodes. `LIMIT 1 OFFSET 1` asks for a second row and
/// stops there, and the scalar form keeps each probe an index seek for the
/// title at hand instead of a pass over the whole table.
const SEVERAL_FILES: &str = "(((SELECT 1 FROM episodes e WHERE e.title_id = t.id LIMIT 1) IS NULL \
     AND EXISTS (SELECT 1 FROM media_files a WHERE a.title_id = t.id \
     AND (SELECT 1 FROM file_series_movie_link_map l WHERE l.file_id = a.id LIMIT 1) IS NULL \
     LIMIT 1 OFFSET 1)) \
     OR (SELECT 1 FROM episodes v WHERE v.title_id = t.id \
     AND EXISTS (SELECT 1 FROM file_episode_map m WHERE m.episode_id = v.id LIMIT 1 OFFSET 1) \
     LIMIT 1) IS NOT NULL)";

fn placeholders(count: usize) -> String {
    vec!["{}"; count].join(", ")
}

/// Read 1: a page of the library's listed titles by name then id, one more
/// than asked so the page knows whether another follows. Binds the library,
/// the cursor's name twice and its id when `after`, the scan's reason, and
/// the limit. The cursor is the row comparison; the name alone before it is
/// what SQLite seeks the index by, which it does not do for a row.
pub(super) fn page_sql(after: bool) -> String {
    let cursor = if after {
        " AND LOWER(t.name) >= {} AND (LOWER(t.name), t.id) > ({}, {})"
    } else {
        ""
    };
    format!(
        "SELECT t.id, t.name, LOWER(t.name) AS name_key FROM titles t \
          WHERE t.library_id = {{}}{cursor} AND ({SEVERAL_FILES} OR {OUTSIDE_FOLDER}) \
          ORDER BY LOWER(t.name), t.id LIMIT {{}}"
    )
}

/// The library's listed titles, counted. Binds the scan's reason, the
/// library, and the scan's reason again.
pub(super) fn totals_sql() -> String {
    format!(
        "SELECT COUNT(*) AS titles, \
                COALESCE(SUM(CASE WHEN {OUTSIDE_FOLDER} THEN 1 ELSE 0 END), 0) AS outside \
           FROM titles t \
          WHERE t.library_id = {{}} AND ({SEVERAL_FILES} OR {OUTSIDE_FOLDER})"
    )
}

/// Read 2: the episodes of `titles` titles that have more than one file.
pub(super) fn episodes_sql(titles: usize) -> String {
    format!(
        "SELECT v.title_id, v.id AS episode_id, v.season_number, v.episode_number \
           FROM episodes v \
          WHERE v.title_id IN ({}) \
            AND EXISTS (SELECT 1 FROM file_episode_map o WHERE o.episode_id = v.id \
                         LIMIT 1 OFFSET 1)",
        placeholders(titles)
    )
}

/// Read 3: the film's files of `titles` titles that have no episode.
pub(super) fn film_files_sql(titles: usize) -> String {
    format!(
        "SELECT f.title_id, f.id AS file_id \
           FROM media_files f \
          WHERE f.title_id IN ({}) \
            AND (SELECT 1 FROM episodes e WHERE e.title_id = f.title_id LIMIT 1) IS NULL \
            AND (SELECT 1 FROM file_series_movie_link_map l WHERE l.file_id = f.id LIMIT 1) IS NULL",
        placeholders(titles)
    )
}

/// Read 4: the files of `episodes` episodes. The role and the quality
/// profile are the link's: a file is primary or additional for each episode
/// it covers.
pub(super) fn episode_files_sql(episodes: usize) -> String {
    format!(
        "SELECT m.episode_id, m.file_id, m.role, m.profile_slot \
           FROM file_episode_map m \
          WHERE m.episode_id IN ({})",
        placeholders(episodes)
    )
}

/// Read 5: what the catalog stores about `files` files.
pub(super) fn file_facts_sql(files: usize) -> String {
    format!(
        "SELECT f.id, f.file_path, f.profile_slot, f.role, f.quality_id, f.resolution, \
                f.edition, f.size_bytes, a.analysis \
           FROM media_files f \
           LEFT JOIN media_file_analyses a ON a.media_file_id = f.id \
          WHERE f.id IN ({})",
        placeholders(files)
    )
}

/// Read 6: the folders a scan found for `titles` titles beside their own.
/// Binds the titles, then the scan's reason.
pub(super) fn outside_folders_sql(titles: usize) -> String {
    format!(
        "SELECT u.id, u.title_id, u.item_path, u.size_bytes \
           FROM library_scan_unmatched_items u \
          WHERE u.title_id IN ({}) AND u.status = 'pending' AND u.reason_code = {{}}",
        placeholders(titles)
    )
}

fn reason_arg() -> SqlArg {
    SqlArg::Text(VERSION_OUTSIDE_FOLDER_SCAN_REASON.to_string())
}

/// Issues the reads of one page, in one read transaction, and counts them.
struct Reader {
    tx: SqlTx<'static>,
    max_binds: usize,
    statements: usize,
}

impl Reader {
    async fn begin(datastore: &StoreDatastore) -> AppResult<Self> {
        let max_binds = max_binds(&datastore.read_exec());
        let tx = match datastore {
            StoreDatastore::Sqlite { pool, .. } => {
                SqlTx::Sqlite(pool.begin().await.map_err(repo_err)?)
            }
            StoreDatastore::Postgres { pool } => SqlTx::Postgres(
                pool.begin_with(POSTGRES_READ_BEGIN)
                    .await
                    .map_err(repo_err)?,
            ),
        };
        Ok(Self {
            tx,
            max_binds,
            statements: 0,
        })
    }

    async fn fetch(&mut self, sql: &str, args: &[SqlArg]) -> AppResult<Vec<SqlRow>> {
        self.statements += 1;
        SqlRuntime::fetch_all(SqlExec::Tx(&mut self.tx), sql, args).await
    }

    /// Reads `sql(n)` with `n` of `ids` bound, then `after`, once per slice
    /// of `ids` that fits one statement. No statement when `ids` is empty.
    async fn fetch_by_ids(
        &mut self,
        ids: &[String],
        after: &[SqlArg],
        sql: impl Fn(usize) -> String,
    ) -> AppResult<Vec<SqlRow>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let (statement_ids, per_statement) = id_list_statements(
            ids,
            1,
            after.len(),
            self.max_binds,
            IDS_PER_STATEMENT.min(self.max_binds.saturating_sub(after.len()).max(1)),
        );
        let mut rows = Vec::new();
        for slice in statement_ids.chunks(per_statement) {
            let mut args = slice.iter().cloned().map(SqlArg::Text).collect::<Vec<_>>();
            args.extend_from_slice(after);
            rows.extend(self.fetch(&sql(slice.len()), &args).await?);
        }
        Ok(rows)
    }

    /// Ends the read transaction.
    async fn finish(self) -> AppResult<()> {
        self.tx.commit().await
    }
}

fn role(stored: &str) -> PlanFileRole {
    if stored == "primary" {
        PlanFileRole::Primary
    } else {
        PlanFileRole::Additional
    }
}

/// Only the audio languages of a stored analysis.
#[derive(Deserialize)]
struct StoredAudioLanguages {
    #[serde(default)]
    audio_languages: Vec<String>,
}

/// The audio languages of a stored analysis, in its spelling, with the
/// fallbacks of the full decode of a media file row: a file without an
/// analysis, or with one that cannot be read, has none; a document with a
/// field that does not read still gives the languages when they do.
fn stored_audio_languages(stored: Option<&[u8]>) -> Vec<String> {
    let Some(stored) = stored else {
        return Vec::new();
    };
    let Ok(json) = decompress_text(stored, MEDIA_ANALYSIS_MAX_BYTES) else {
        return Vec::new();
    };
    if json.trim_start().starts_with('{')
        && let Ok(fields) = serde_json::from_str::<StoredAudioLanguages>(&json)
    {
        return fields.audio_languages;
    }
    serde_json::from_str::<serde_json::Value>(&json)
        .ok()
        .and_then(|analysis| {
            analysis
                .get("audio_languages")
                .and_then(|languages| Vec::<String>::deserialize(languages).ok())
        })
        .unwrap_or_default()
}

/// A file's own row, before its analysis is decoded.
struct StoredFile {
    file_id: String,
    file_path: String,
    profile_slot: String,
    role: String,
    quality_label: Option<String>,
    resolution: Option<String>,
    edition: Option<String>,
    size_bytes: i64,
    analysis: Option<Vec<u8>>,
}

/// An episode that has more than one file.
struct ListedEpisode {
    episode_id: String,
    season_number: Option<String>,
    episode_number: Option<String>,
}

/// What reads 2 and 3 found for one title.
#[derive(Default)]
struct TitleUnits {
    film: Vec<String>,
    episodes: Vec<ListedEpisode>,
}

impl TitleUnits {
    /// The title's files for the page's budget. An episode's are read after
    /// the page is cut, so it counts as the two it has at least.
    fn weight(&self) -> usize {
        self.film
            .len()
            .saturating_add(self.episodes.len().saturating_mul(2))
    }
}

async fn gather(reader: &mut Reader, request: &VersionFactsRequest) -> AppResult<VersionFactsPage> {
    let limit = request.titles.max(1);
    let mut args = vec![SqlArg::Text(request.library_id.clone())];
    if let Some(after) = &request.after {
        args.push(SqlArg::Text(after.name_key.clone()));
        args.push(SqlArg::Text(after.name_key.clone()));
        args.push(SqlArg::Text(after.title_id.clone()));
    }
    args.push(reason_arg());
    args.push(SqlArg::I64(
        i64::try_from(limit.saturating_add(1)).unwrap_or(i64::MAX),
    ));
    let mut listed = reader
        .fetch(&page_sql(request.after.is_some()), &args)
        .await?
        .iter()
        .map(|row| Ok((row.text("id")?, row.text("name")?, row.text("name_key")?)))
        .collect::<AppResult<Vec<_>>>()?;
    let mut more = listed.len() > limit;
    listed.truncate(limit);
    if listed.is_empty() {
        return Ok(VersionFactsPage::default());
    }
    let title_ids = listed
        .iter()
        .map(|(id, _, _)| id.clone())
        .collect::<Vec<_>>();

    let mut units_by_title: HashMap<String, TitleUnits> = HashMap::new();
    for row in reader.fetch_by_ids(&title_ids, &[], episodes_sql).await? {
        units_by_title
            .entry(row.text("title_id")?)
            .or_default()
            .episodes
            .push(ListedEpisode {
                episode_id: row.text("episode_id")?,
                season_number: row.opt_text("season_number")?,
                episode_number: row.opt_text("episode_number")?,
            });
    }
    for row in reader.fetch_by_ids(&title_ids, &[], film_files_sql).await? {
        units_by_title
            .entry(row.text("title_id")?)
            .or_default()
            .film
            .push(row.text("file_id")?);
    }

    // The page ends at a title once it holds the request's files.
    let budget = request.files.max(1);
    let mut weight = 0_usize;
    let mut kept = 0;
    for (title_id, _, _) in &listed {
        if weight >= budget {
            break;
        }
        weight = weight.saturating_add(units_by_title.get(title_id).map_or(0, TitleUnits::weight));
        kept += 1;
    }
    more |= kept < listed.len();
    listed.truncate(kept);
    let title_ids = &title_ids[..kept];

    let episode_ids = listed
        .iter()
        .filter_map(|(title_id, _, _)| units_by_title.get(title_id))
        .flat_map(|units| {
            units
                .episodes
                .iter()
                .map(|episode| episode.episode_id.clone())
        })
        .collect::<Vec<_>>();
    // By episode: the file, and the role and quality profile of its link.
    let mut links: HashMap<String, Vec<(String, PlanFileRole, ProfileSlot)>> = HashMap::new();
    for row in reader
        .fetch_by_ids(&episode_ids, &[], episode_files_sql)
        .await?
    {
        links.entry(row.text("episode_id")?).or_default().push((
            row.text("file_id")?,
            role(&row.text("role")?),
            ProfileSlot::from_stored(row.text("profile_slot")?),
        ));
    }

    let file_ids = listed
        .iter()
        .filter_map(|(title_id, _, _)| units_by_title.get(title_id))
        .flat_map(|units| units.film.iter())
        .chain(
            links
                .values()
                .flat_map(|files| files.iter().map(|(file_id, _, _)| file_id)),
        )
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let stored = reader
        .fetch_by_ids(&file_ids, &[], file_facts_sql)
        .await?
        .iter()
        .map(|row| {
            Ok(StoredFile {
                file_id: row.text("id")?,
                file_path: row.text("file_path")?,
                profile_slot: row.text("profile_slot")?,
                role: row.text("role")?,
                quality_label: row.opt_text("quality_id")?,
                resolution: row.opt_text("resolution")?,
                edition: row.opt_text("edition")?,
                size_bytes: row.i64("size_bytes")?,
                // An analysis column that does not read is an analysis that
                // does not read.
                analysis: row.opt_bytes("analysis").ok().flatten(),
            })
        })
        .collect::<AppResult<Vec<_>>>()?;
    let facts = tokio::task::spawn_blocking(move || {
        stored
            .into_iter()
            .map(|file| {
                let audio_languages = stored_audio_languages(file.analysis.as_deref());
                (
                    file.file_id.clone(),
                    VersionFileFacts {
                        file_id: file.file_id,
                        file_path: file.file_path,
                        profile_slot: ProfileSlot::from_stored(file.profile_slot),
                        role: role(&file.role),
                        quality_label: file.quality_label,
                        resolution: file.resolution,
                        edition: file.edition,
                        audio_languages,
                        size_bytes: file.size_bytes,
                    },
                )
            })
            .collect::<HashMap<_, _>>()
    })
    .await
    .map_err(|error| AppError::Repository(format!("decoding file analyses failed: {error}")))?;

    let mut outside_by_title: HashMap<String, Vec<VersionOutsideFolder>> = HashMap::new();
    for row in reader
        .fetch_by_ids(title_ids, &[reason_arg()], outside_folders_sql)
        .await?
    {
        outside_by_title
            .entry(row.text("title_id")?)
            .or_default()
            .push(VersionOutsideFolder {
                item_id: row.text("id")?,
                item_path: row.text("item_path")?,
                size_bytes: row.opt_i64("size_bytes")?,
            });
    }

    let next = more
        .then(|| listed.last())
        .flatten()
        .map(|(title_id, _, name_key)| VersionFactsCursor {
            name_key: name_key.clone(),
            title_id: title_id.clone(),
        });
    let titles = listed
        .into_iter()
        .map(|(title_id, title_name, name_key)| {
            let title_units = units_by_title.remove(&title_id).unwrap_or_default();
            let mut units = Vec::with_capacity(title_units.episodes.len() + 1);
            let mut film = title_units
                .film
                .iter()
                .filter_map(|file_id| facts.get(file_id).cloned())
                .collect::<Vec<_>>();
            if !film.is_empty() {
                film.sort_by(|left, right| left.file_id.cmp(&right.file_id));
                units.push(VersionUnitFacts {
                    key: PlanUnitKey::film(),
                    files: film,
                });
            }
            let mut episodes = title_units.episodes;
            episodes.sort_by(|left, right| {
                (&left.season_number, &left.episode_number, &left.episode_id).cmp(&(
                    &right.season_number,
                    &right.episode_number,
                    &right.episode_id,
                ))
            });
            for episode in episodes {
                let mut files = links
                    .remove(&episode.episode_id)
                    .unwrap_or_default()
                    .into_iter()
                    .filter_map(|(file_id, role, profile_slot)| {
                        let mut stored = facts.get(&file_id).cloned()?;
                        stored.role = role;
                        stored.profile_slot = profile_slot;
                        Some(stored)
                    })
                    .collect::<Vec<_>>();
                files.sort_by(|left, right| left.file_id.cmp(&right.file_id));
                units.push(VersionUnitFacts {
                    key: PlanUnitKey {
                        episode_id: Some(episode.episode_id),
                        season_number: episode.season_number,
                        episode_number: episode.episode_number,
                    },
                    files,
                });
            }
            let mut outside_folders = outside_by_title.remove(&title_id).unwrap_or_default();
            outside_folders.sort_by(|left, right| {
                (&left.item_path, &left.item_id).cmp(&(&right.item_path, &right.item_id))
            });
            VersionTitleFacts {
                title_id,
                title_name,
                name_key,
                units,
                outside_folders,
            }
        })
        .collect();
    Ok(VersionFactsPage { titles, next })
}

/// One page of the versions report's facts and the number of statements
/// read for it.
pub(super) async fn read_page_counted(
    datastore: &StoreDatastore,
    request: &VersionFactsRequest,
) -> AppResult<(VersionFactsPage, usize)> {
    let mut reader = Reader::begin(datastore).await?;
    let page = gather(&mut reader, request).await?;
    let statements = reader.statements;
    reader.finish().await?;
    Ok((page, statements))
}

/// One page of the versions report's facts.
pub(super) async fn read_page(
    datastore: &StoreDatastore,
    request: &VersionFactsRequest,
) -> AppResult<VersionFactsPage> {
    read_page_counted(datastore, request)
        .await
        .map(|(page, _)| page)
}

/// How many titles of a library the versions report lists, in one statement.
pub(super) async fn read_totals(
    datastore: &StoreDatastore,
    library_id: &str,
) -> AppResult<VersionFactsTotals> {
    let rows = SqlRuntime::fetch_all(
        datastore.read_exec(),
        &totals_sql(),
        &[
            reason_arg(),
            SqlArg::Text(library_id.to_string()),
            reason_arg(),
        ],
    )
    .await?;
    let Some(row) = rows.first() else {
        return Ok(VersionFactsTotals::default());
    };
    Ok(VersionFactsTotals {
        titles: u64::try_from(row.i64("titles")?).unwrap_or_default(),
        titles_with_outside_folder: u64::try_from(row.i64("outside")?).unwrap_or_default(),
    })
}

#[cfg(test)]
#[path = "version_facts_tests.rs"]
mod tests;
