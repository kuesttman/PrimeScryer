//! The local catalog facts of a batch of catalog offers, read from the
//! upstream tables in batches (`docs/primescryer/DOMAIN-MODEL.md`, section 6,
//! "Leituras do upstream", and section 12).
//!
//! Only reads: no table of the fork is read or written, and nothing touches a
//! file or the disk. Every read of a batch runs in one read transaction, so
//! the facts of the batch come from one view of the catalog: on PostgreSQL a
//! `REPEATABLE READ READ ONLY` transaction, on SQLite one deferred
//! transaction, whose snapshot is taken by its first read. A title or an
//! episode removed while the batch is read is still read whole, with the
//! files it had, instead of an episode whose links are already gone.
//!
//! A batch costs a fixed number of statements, whatever the number of offers
//! in it (one more per slice of binds when a base read's list is longer than
//! one statement accepts):
//!
//! 1. the lookup keys, once per facet, by `idx_title_search_terms_facet_match_term`;
//! 2. the IMDb id of film offers, by `idx_title_external_ids_source_value_nocase`
//!    and, for the legacy `titles.imdb_id` column, by `idx_titles_imdb_id_nocase`;
//! 3. the titles found, by the primary key of `titles`;
//! 4. the IMDb ids those titles hold, by `idx_title_external_ids_title_id`;
//! 5. the episodes of the offers' season and episode, by `idx_episodes_title`
//!    on both its columns, and the episodes an `accept` names, by the primary
//!    key of `episodes`. For listed series with missing literal pairs, up
//!    to two additional reads: TMDB release bridges by title primary key,
//!    then translated episodes using the same indexed number lookup, only
//!    when an indexed probe finds no standard episode in the literal season;
//! 6. the files of film titles, by `idx_media_files_title_path_size`;
//! 7. the files of those episodes, by `idx_file_episode_map_episode`.
//!
//! A read that is empty for the batch is not issued, so a batch may cost
//! fewer statements. Up to 12 base statements include the bridge fallback,
//! with the existing saturated-key reads and bind slicing counted separately.
//!
//! The lookup keys of an offer are the keys the upstream's own projection
//! stores for a name (`title_spelling::title_match_form`): the offer's lookup
//! form whole, under any year, and, when the form ends in a year, the form
//! without it under that year. A local `Tide Chart 2023` of 2023 is stored as
//! `tide chart` of 2023, and both `Tide Chart 2023` and `Tide Chart (2023)`
//! find it; a name whose number is part of it keeps the number and is found
//! whole.
//!
//! Counts are cut at [`TITLES_PER_KEY_CAP`] without depending on which rows
//! were read: each key first detects saturation up to that cap across facets
//! in SQL; when a key reaches the cap, a second batched SQL read selects the
//! top eligible candidates for each offer's kind and year (ordered by evidence
//! tier then title id) so homonymous titles of the wrong kind or a worse year
//! never crowd out better candidates.
//!
//! Which IMDb ids belong to a title follows the upstream
//! (`media/titles/store.rs`, `external_ids_support_title_hydration`): a film
//! holds every IMDb id it carries, and a series or anime title only the ids
//! that are not kinded as something else, because it also carries the ids of
//! the films mapped to it. The legacy `titles.imdb_id` column is the title's
//! own id whatever its facet. The lookup and the classification of the
//! titles' ids apply the same rule, so a title counted by its IMDb id is
//! always the one that [`ImdbKeys::relation`] calls [`ImdbRelation::Same`].
//!
//! A film title is a film and a series title a series. The upstream keeps no
//! field that says what an anime title is, so an anime title is read from what
//! it holds: with episodes, or with a TMDB, IMDb or TVDB id kinded as a
//! series, it is a series; otherwise, with such an id kinded as a film, it is
//! a film, with the possession of a film and every IMDb id it carries; with
//! neither, it is a film whose possession is [`Possession::Unknown`], so it is
//! never `missing`.

use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use scryer_application::catalog_sources::{
    AcceptedTarget, CATALOG_COMPARE_V3, CompareOffer, ImdbKeys, ImdbRelation,
    LOCAL_FACTS_BATCH_MAX, LocalEpisode, LocalFacts, LocalFactsCollectError, LocalFactsCollector,
    LocalFactsRequest, LocalTitle, LocalTitleKind, OfferKind, Possession, Resolution,
    TITLES_PER_KEY_CAP, UNNUMBERED_EPISODE, resolution_class,
};
use scryer_application::{AppError, AppResult, telegram::Edition};
use scryer_domain::title_spelling::{strip_trailing_year, title_match_form};
use scryer_domain::{
    EpisodeType, MediaFacet, NumberingBridge, NumberingBridgeSource, ReleaseNumbering,
};

use crate::media::id_list_statements::max_binds;
use crate::queries::sql_runtime::{
    SqlArg, SqlExec, SqlRow, SqlRuntime, SqlTx, StoreDatastore, repo_err,
};

/// Most rows of a list one statement binds once the list is longer than one
/// statement accepts.
const ROW_CHUNK: usize = 5_000;

/// The facets whose lookup keys are read, one statement each.
const FACETS: [MediaFacet; 3] = [MediaFacet::Movie, MediaFacet::Series, MediaFacet::Anime];

/// The kinds of external id a series or anime title holds as its own.
const OWN_SERIES_KINDS: [&str; 2] = ["", "series"];

/// How an anime title reads, from [`anime_shape_sql`].
const SHAPE_SERIES: &str = "series";
const SHAPE_MOVIE: &str = "movie";
const SHAPE_UNKNOWN: &str = "unknown";

/// The transaction a PostgreSQL batch reads in: one snapshot for every
/// statement, and no write.
const POSTGRES_READ_BEGIN: &str = "BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY";

/// Reads the local catalog facts of offer batches from the upstream tables.
#[derive(Clone)]
pub struct CatalogLocalFactsStore {
    datastore: StoreDatastore,
}

impl CatalogLocalFactsStore {
    /// A collector over `datastore`.
    pub fn new(datastore: StoreDatastore) -> Self {
        Self { datastore }
    }

    /// Restrict possession to the requested cut and exclude disabled facets
    /// before applying the ordinary catalog candidate caps.
    pub(super) async fn collect_telegram(
        &self,
        requests: &[LocalFactsRequest<'_>],
        editions: &[Edition],
        disabled: &[MediaFacet],
    ) -> Result<Vec<LocalFacts>, LocalFactsCollectError> {
        if requests.len() > LOCAL_FACTS_BATCH_MAX {
            return Err(LocalFactsCollectError::BatchTooLarge {
                offers: requests.len(),
            });
        }
        if requests.is_empty() {
            return Ok(Vec::new());
        }
        if editions.len() != requests.len() {
            return Err(scryer_application::telegram::refusal::refused(
                scryer_application::telegram::refusal::STORE,
            )
            .into());
        }
        let mut reader = Reader::begin(&self.datastore).await?;
        let facts = gather(&mut reader, requests, disabled, Some(editions)).await?;
        reader.finish().await?;
        Ok(facts)
    }

    /// The facts of `requests` and the number of statements read for them.
    async fn collect_counted(
        &self,
        requests: &[LocalFactsRequest<'_>],
    ) -> Result<(Vec<LocalFacts>, usize), LocalFactsCollectError> {
        if requests.len() > LOCAL_FACTS_BATCH_MAX {
            return Err(LocalFactsCollectError::BatchTooLarge {
                offers: requests.len(),
            });
        }
        if requests.is_empty() {
            return Ok((Vec::new(), 0));
        }
        read_batch(Reader::begin(&self.datastore).await?, requests).await
    }

    /// [`Self::collect_counted`] with `pause` run once the statement it names
    /// has been read, inside the batch.
    #[cfg(test)]
    async fn collect_paused(
        &self,
        requests: &[LocalFactsRequest<'_>],
        pause: tests::Pause,
    ) -> Result<(Vec<LocalFacts>, usize), LocalFactsCollectError> {
        let mut reader = Reader::begin(&self.datastore).await?;
        reader.pause = Some(pause);
        read_batch(reader, requests).await
    }
}

#[async_trait]
impl LocalFactsCollector for CatalogLocalFactsStore {
    async fn collect<'a>(
        &self,
        requests: &[LocalFactsRequest<'a>],
    ) -> Result<Vec<LocalFacts>, LocalFactsCollectError> {
        self.collect_counted(requests).await.map(|(facts, _)| facts)
    }
}

async fn read_batch(
    mut reader: Reader,
    requests: &[LocalFactsRequest<'_>],
) -> Result<(Vec<LocalFacts>, usize), LocalFactsCollectError> {
    let facts = gather(&mut reader, requests, &[], None).await?;
    let statements = reader.statements;
    reader.finish().await?;
    Ok((facts, statements))
}

/// Issues the reads of one batch, in one read transaction, and counts them.
struct Reader {
    tx: SqlTx<'static>,
    max_binds: usize,
    statements: usize,
    #[cfg(test)]
    pause: Option<tests::Pause>,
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
            #[cfg(test)]
            pause: None,
        })
    }

    /// Whether the batch reads a PostgreSQL database.
    fn is_postgres(&self) -> bool {
        matches!(self.tx, SqlTx::Postgres(_))
    }

    async fn fetch(&mut self, sql: &str, args: &[SqlArg]) -> AppResult<Vec<SqlRow>> {
        self.statements += 1;
        let rows = SqlRuntime::fetch_all(SqlExec::Tx(&mut self.tx), sql, args).await?;
        #[cfg(test)]
        {
            let read = self.statements;
            if let Some(pause) = self.pause.take_if(|pause| pause.after == read) {
                pause.run.await;
            }
        }
        Ok(rows)
    }

    /// Reads `sql(n)` with `n` rows of `rows` bound, then `after`, then, for
    /// each entry of `listed`, that value of every row of the slice once
    /// more, once per slice of `rows` that fits one statement. Every row binds
    /// the same number of values. No statement when `rows` is empty. The
    /// listed values feed an `IN` beside the statement's join, which keeps the
    /// index condition on the probed table whichever side of the join the
    /// planner reads first.
    async fn fetch_listed(
        &mut self,
        rows: &[Vec<SqlArg>],
        after: &[SqlArg],
        listed: &[usize],
        sql: impl Fn(usize) -> String,
    ) -> AppResult<Vec<SqlRow>> {
        let Some(first) = rows.first() else {
            return Ok(Vec::new());
        };
        let width = first.len().max(1) + listed.len();
        let binds = rows.len().saturating_mul(width).saturating_add(after.len());
        // A list that fits is one statement; a longer one is read in slices
        // that each fit.
        let per_statement = if binds <= self.max_binds {
            rows.len()
        } else {
            (self.max_binds.saturating_sub(after.len()) / width).clamp(1, ROW_CHUNK)
        };
        let mut read = Vec::new();
        for slice in rows.chunks(per_statement) {
            let mut args = Vec::with_capacity(slice.len() * width + after.len());
            for row in slice {
                args.extend_from_slice(row);
            }
            args.extend_from_slice(after);
            for &column in listed {
                args.extend(slice.iter().filter_map(|row| row.get(column).cloned()));
            }
            read.extend(self.fetch(&sql(slice.len()), &args).await?);
        }
        Ok(read)
    }

    /// Reads `sql(n)` with `n` ids bound, as [`Self::fetch_listed`] does.
    async fn fetch_by_ids(
        &mut self,
        ids: &[String],
        sql: impl Fn(usize) -> String,
    ) -> AppResult<Vec<SqlRow>> {
        self.fetch_ids_listed(ids, &[], sql).await
    }

    /// As [`Self::fetch_by_ids`], with the ids listed again as
    /// [`Self::fetch_listed`] does.
    async fn fetch_ids_listed(
        &mut self,
        ids: &[String],
        listed: &[usize],
        sql: impl Fn(usize) -> String,
    ) -> AppResult<Vec<SqlRow>> {
        let rows = ids
            .iter()
            .map(|id| vec![SqlArg::Text(id.clone())])
            .collect::<Vec<_>>();
        self.fetch_listed(&rows, &[], listed, sql).await
    }

    /// Ends the read transaction.
    async fn finish(self) -> AppResult<()> {
        self.tx.commit().await
    }
}

fn placeholders(count: usize) -> String {
    vec!["{}"; count].join(", ")
}

/// `count` rows of a `VALUES` list, each with `row` as its placeholders.
fn values_rows(count: usize, row: &str) -> String {
    vec![row; count].join(", ")
}

/// What an anime title held by alias `alias` reads as: [`SHAPE_SERIES`],
/// [`SHAPE_MOVIE`] or [`SHAPE_UNKNOWN`]; empty for any other facet. Episodes
/// first, then a TMDB, IMDb or TVDB id kinded as a series, then one kinded as
/// a film. `(source || '')` keeps the source out of the index choice, so the
/// ids are sought by `idx_title_external_ids_title_id`.
fn anime_shape_sql(alias: &str) -> String {
    format!(
        "CASE WHEN LOWER({alias}.facet) <> 'anime' THEN '' \
         WHEN EXISTS (SELECT 1 FROM episodes ev WHERE ev.title_id = {alias}.id) \
         THEN '{SHAPE_SERIES}' \
         WHEN EXISTS (SELECT 1 FROM title_external_ids xs WHERE xs.title_id = {alias}.id \
         AND (xs.source || '') IN ('tmdb', 'imdb', 'tvdb') \
         AND xs.external_kind IN ('series', 'tv')) THEN '{SHAPE_SERIES}' \
         WHEN EXISTS (SELECT 1 FROM title_external_ids xm WHERE xm.title_id = {alias}.id \
         AND (xm.source || '') IN ('tmdb', 'imdb', 'tvdb') \
         AND xm.external_kind = 'movie') THEN '{SHAPE_MOVIE}' \
         ELSE '{SHAPE_UNKNOWN}' END"
    )
}

/// Read 1: titles under the lookup keys in one facet, at most
/// [`TITLES_PER_KEY_CAP`] distinct titles per key. Binds each key's term,
/// year and spelling, then the facet, then each key's term again. A key
/// without a year matches every stored year. A key with one is the form
/// without its final year: it matches only a row stored with that year whose
/// own spelling (`literal_term`, the name's lookup form before the year is
/// cut) is the whole form, so the projection cut that very year from the
/// local name; a title whose name never carried the year is not found by it.
/// Token rows are words of a name, not a name, so only names and aliases
/// count, as in the upstream's own exact lanes. Of those, only the title's
/// own: the names the projection derives for it (scene names, apostrophe-free
/// and `and` spellings, the name without its trailing aside) are left out,
/// as the upstream leaves them out when it asks whether a title holds a
/// name, so a derived name never makes an offer name a title. The filter is
/// residual on the rows the index finds. The terms are listed beside the
/// join so that `idx_title_search_terms_facet_match_term` is sought by
/// `(facet, match_term)` whichever side of the join the planner reads first
/// (see [`Reader::fetch_listed`]).
fn form_sql(keys: usize, postgres: bool) -> String {
    let own_name = if postgres {
        "NOT s.derived"
    } else {
        "s.derived = 0"
    };
    format!(
        "WITH wanted(term, wanted_year, spelling) AS (VALUES {}), \
         found AS (SELECT DISTINCT w.term AS term, w.wanted_year AS wanted_year, \
         w.spelling AS spelling, s.title_id AS title_id \
         FROM wanted w CROSS JOIN title_search_terms s \
         WHERE s.facet = {{}} AND s.match_term IN ({}) AND s.match_term = w.term \
         AND s.term_kind IN ('name', 'alias', 'tagged_alias') AND {own_name} \
         AND (w.wanted_year IS NULL \
         OR (s.match_year = w.wanted_year AND s.literal_term = w.spelling))), \
         ranked AS (SELECT term, wanted_year, spelling, title_id, \
         ROW_NUMBER() OVER (PARTITION BY term, wanted_year, spelling ORDER BY title_id) \
         AS key_rank FROM found) \
         SELECT term, wanted_year, spelling, title_id FROM ranked \
         WHERE key_rank <= {TITLES_PER_KEY_CAP}",
        values_rows(keys, "({}, CAST({} AS BIGINT), CAST({} AS TEXT))"),
        placeholders(keys)
    )
}

/// Read 1b: eligible candidate selection for saturated lookup keys in one
/// facet, scored with the same weights as [`CATALOG_COMPARE_V3`] (IMDb match
/// first, then non-conflicting candidates by exact year > missing year >
/// adjacent year, then conflicting IMDb last, tie-broken by title id), cut at
/// [`TITLES_PER_KEY_CAP`] per `(key, scope, offer_year, imdb)`.
///
/// Binds each wanted row's `(term, wanted_year, spelling, candidate_scope,
/// offer_year, imdb_prefixed, imdb_bare)`, then `facet`, then each row's
/// `term` again for `s.match_term IN (...)` so
/// `idx_title_search_terms_facet_match_term` is sought whichever side of the
/// join the planner reads first.
fn form_candidates_sql(keys: usize, facet: &MediaFacet, postgres: bool) -> String {
    let own_name = if postgres {
        "NOT s.derived"
    } else {
        "s.derived = 0"
    };
    let anime_filter = if *facet == MediaFacet::Anime {
        format!(
            " AND (w.candidate_scope = 'any' \
             OR {} <> CASE w.candidate_scope \
             WHEN 'movie' THEN '{SHAPE_SERIES}' \
             WHEN 'episode' THEN '{SHAPE_MOVIE}' \
             ELSE '' END)",
            anime_shape_sql("t")
        )
    } else {
        String::new()
    };
    let imdb_score = CATALOG_COMPARE_V3.imdb_score();
    let exact_year_score = CATALOG_COMPARE_V3.title_year_score();
    let missing_year_score = CATALOG_COMPARE_V3.title_year_missing_score();
    let adjacent_year_score = CATALOG_COMPARE_V3.title_year_adjacent_score();
    let episode_score = CATALOG_COMPARE_V3.series_episode_score();
    let year_score_sql = format!(
        "CASE WHEN w.candidate_scope = 'episode' THEN {episode_score} \
         WHEN w.offer_year IS NOT NULL AND t.year = w.offer_year THEN {exact_year_score} \
         WHEN w.offer_year IS NULL OR t.year IS NULL THEN {missing_year_score} \
         ELSE {adjacent_year_score} END"
    );
    let evidence_score_sql = if *facet == MediaFacet::Series {
        year_score_sql
    } else {
        let owns_every = if *facet == MediaFacet::Movie {
            "1 = 1".to_owned()
        } else {
            format!("{} = '{SHAPE_MOVIE}'", anime_shape_sql("t"))
        };
        let same_imdb = format!(
            "((t.imdb_id IS NOT NULL AND LOWER(t.imdb_id) IN (w.imdb_prefixed, w.imdb_bare)) \
             OR EXISTS (SELECT 1 FROM title_external_ids xi \
             WHERE xi.title_id = t.id AND (xi.source || '') = 'imdb' \
             AND LOWER(xi.external_id) IN (w.imdb_prefixed, w.imdb_bare) \
             AND ({owns_every} OR xi.external_kind IN ('', 'series'))))"
        );
        let other_imdb = format!(
            "((t.imdb_id IS NOT NULL AND TRIM(t.imdb_id) <> '' \
             AND LOWER(t.imdb_id) NOT IN (w.imdb_prefixed, w.imdb_bare)) \
             OR EXISTS (SELECT 1 FROM title_external_ids xd \
             WHERE xd.title_id = t.id AND (xd.source || '') = 'imdb' \
             AND TRIM(xd.external_id) <> '' \
             AND LOWER(xd.external_id) NOT IN (w.imdb_prefixed, w.imdb_bare) \
             AND ({owns_every} OR xd.external_kind IN ('', 'series'))))"
        );
        format!(
            "CASE WHEN w.imdb_prefixed IS NOT NULL AND {same_imdb} THEN {imdb_score} \
             WHEN w.imdb_prefixed IS NOT NULL AND {other_imdb} THEN -1 \
             ELSE {year_score_sql} END"
        )
    };
    format!(
        "WITH wanted(term, wanted_year, spelling, candidate_scope, offer_year, \
         imdb_prefixed, imdb_bare) AS (VALUES {}), \
         found AS (SELECT DISTINCT w.term AS term, w.wanted_year AS wanted_year, \
         w.spelling AS spelling, w.candidate_scope AS candidate_scope, \
         w.offer_year AS offer_year, w.imdb_prefixed AS imdb_prefixed, \
         w.imdb_bare AS imdb_bare, s.title_id AS title_id, \
         {evidence_score_sql} AS evidence_score \
         FROM wanted w CROSS JOIN title_search_terms s JOIN titles t ON t.id = s.title_id \
         WHERE s.facet = {{}} AND s.match_term IN ({}) AND s.match_term = w.term \
         AND s.term_kind IN ('name', 'alias', 'tagged_alias') AND {own_name} \
         AND (w.wanted_year IS NULL \
         OR (s.match_year = w.wanted_year AND s.literal_term = w.spelling)) \
         AND (w.offer_year IS NULL OR t.year IS NULL \
         OR t.year BETWEEN w.offer_year - 1 AND w.offer_year + 1){anime_filter}), \
         ranked AS (SELECT term, wanted_year, spelling, candidate_scope, offer_year, \
         imdb_prefixed, imdb_bare, title_id, evidence_score, \
         ROW_NUMBER() OVER (PARTITION BY term, wanted_year, spelling, candidate_scope, \
         offer_year, imdb_prefixed, imdb_bare \
         ORDER BY evidence_score DESC, title_id ASC) AS key_rank FROM found) \
         SELECT term, wanted_year, spelling, candidate_scope, offer_year, \
         imdb_prefixed, imdb_bare, title_id, evidence_score FROM ranked \
         WHERE key_rank <= {TITLES_PER_KEY_CAP}",
        values_rows(
            keys,
            "({}, CAST({} AS BIGINT), CAST({} AS TEXT), CAST({} AS TEXT), CAST({} AS BIGINT), CAST({} AS TEXT), CAST({} AS TEXT))"
        ),
        placeholders(keys)
    )
}

/// Read 2: titles holding one of the IMDb keys as their own id, at most
/// [`TITLES_PER_KEY_CAP`] distinct titles per key. Binds the keys, then the
/// keys again for each branch's `IN` (see [`Reader::fetch_listed`]). The
/// projection is sought by `idx_title_external_ids_source_value_nocase`
/// (`source`, `LOWER(external_id)`); the legacy column by
/// `idx_titles_imdb_id_nocase` (`LOWER(TRIM(imdb_id))`), then compared
/// without trimming, as the projection is.
fn imdb_sql(keys: usize) -> String {
    format!(
        "WITH wanted(imdb_key) AS (VALUES {}), \
         found AS (SELECT w.imdb_key AS imdb_key, e.title_id AS title_id \
         FROM wanted w CROSS JOIN title_external_ids e JOIN titles t ON t.id = e.title_id \
         WHERE e.source = 'imdb' AND LOWER(e.external_id) IN ({}) \
         AND LOWER(e.external_id) = w.imdb_key \
         AND (LOWER(t.facet) = 'movie' OR e.external_kind IN ('', 'series') \
         OR {} = '{SHAPE_MOVIE}') \
         UNION \
         SELECT w.imdb_key AS imdb_key, l.id AS title_id \
         FROM wanted w CROSS JOIN titles l \
         WHERE l.imdb_id IS NOT NULL AND LOWER(TRIM(l.imdb_id)) IN ({}) \
         AND LOWER(TRIM(l.imdb_id)) = w.imdb_key \
         AND LOWER(l.imdb_id) = w.imdb_key), \
         ranked AS (SELECT imdb_key, title_id, \
         ROW_NUMBER() OVER (PARTITION BY imdb_key ORDER BY title_id) AS key_rank \
         FROM found) \
         SELECT imdb_key, title_id FROM ranked WHERE key_rank <= {TITLES_PER_KEY_CAP}",
        values_rows(keys, "({})"),
        placeholders(keys),
        anime_shape_sql("t"),
        placeholders(keys)
    )
}

/// Read 3: the titles found, with their legacy IMDb id and, for anime, what
/// they read as. Binds the title ids.
fn titles_sql(ids: usize) -> String {
    format!(
        "SELECT t.id, t.facet, t.year, t.imdb_id, {} AS anime_shape \
         FROM titles t WHERE t.id IN ({})",
        anime_shape_sql("t"),
        placeholders(ids)
    )
}

/// Read 4: the IMDb ids of the titles found in the projection. Binds the
/// title ids. `(source || '')` keeps the source out of the index choice: the
/// rows are sought by title, not by every IMDb id of the catalog.
fn title_imdb_sql(ids: usize) -> String {
    format!(
        "SELECT x.title_id, x.external_kind, x.external_id FROM title_external_ids x \
         WHERE (x.source || '') = 'imdb' AND x.title_id IN ({})",
        placeholders(ids)
    )
}

/// Read 5a: episodes of series titles by season and episode, each title with
/// its own numbers. The upstream writes the decimal of the number when it
/// hydrates a series, and keeps a number as given when an episode is created
/// by hand, so each number is sought in its [`number_spellings`]: the
/// decimal and the decimal with one or two leading zeros. Binds each wanted
/// episode's title id, then its season's spellings and its episode's, then
/// the title ids and every season spelling again for the `IN` lists (see
/// [`Reader::fetch_listed`]).
fn numbered_episodes_sql(wanted: usize) -> String {
    let rows = values_rows(wanted, "({}, {}, {}, {}, {}, {}, {})");
    numbered_episode_lookup_sql(
        &format!(
            "wanted(title_id, season_0, season_1, season_2, episode_0, episode_1, episode_2)
                 AS (VALUES {rows})"
        ),
        wanted,
        wanted * NUMBER_SPELLINGS,
        "",
        "",
    )
}

// The persisted decoder treats unknown values as Standard.
const NON_STANDARD_EPISODE_TYPES: [EpisodeType; 5] = [
    EpisodeType::Special,
    EpisodeType::Official,
    EpisodeType::Ova,
    EpisodeType::Ona,
    EpisodeType::Alternate,
];

/// The episode types that do not make a season a regular one, as a SQL list.
pub(super) fn non_standard_episode_types() -> String {
    NON_STANDARD_EPISODE_TYPES
        .iter()
        .map(|kind| format!("'{}'", kind.as_str()))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Read 5d: seek the translated pair while ruling out a regular literal season.
/// Both sets of spellings travel in the same JSON bind. PostgreSQL keeps the
/// existence test as an indexed probe instead of planning a catalog-wide
/// anti-join. The literal-season predicate uses both episode index columns.
fn translated_episodes_sql(titles: usize, seasons: usize, postgres: bool) -> String {
    let non_standard = non_standard_episode_types();
    let (expand, literal_season, subquery_end) = if postgres {
        (
            "jsonb_array_elements",
            "= ANY(ARRAY[w.literal_0, w.literal_1, w.literal_2])",
            " OFFSET 0",
        )
    } else {
        (
            "json_each",
            "IN (w.literal_0, w.literal_1, w.literal_2)",
            "",
        )
    };
    numbered_episode_lookup_sql(
        &format!(
            "wanted AS (SELECT value ->> 0 AS title_id,
             value ->> 1 AS season_0, value ->> 2 AS season_1, value ->> 3 AS season_2,
             value ->> 4 AS episode_0, value ->> 5 AS episode_1, value ->> 6 AS episode_2,
             value ->> 7 AS literal_0, value ->> 8 AS literal_1, value ->> 9 AS literal_2
             FROM {expand}({{}}))"
        ),
        titles,
        seasons,
        ", CAST(w.literal_0 AS BIGINT) AS literal_season",
        &format!(
            " AND NOT EXISTS (SELECT 1 FROM episodes literal
             WHERE literal.title_id = w.title_id
             AND literal.season_number {literal_season}
             AND literal.episode_type NOT IN ({non_standard}){subquery_end})"
        ),
    )
}

fn numbered_episode_lookup_sql(
    wanted_cte: &str,
    titles: usize,
    seasons: usize,
    extra_columns: &str,
    extra_filter: &str,
) -> String {
    format!(
        "WITH {wanted_cte} \
         SELECT ep.id, ep.title_id, ep.season_number, ep.episode_number{extra_columns} \
         FROM wanted w CROSS JOIN episodes ep \
         WHERE ep.title_id IN ({}) AND ep.season_number IN ({}) \
         AND ep.title_id = w.title_id \
         AND ep.season_number IN (w.season_0, w.season_1, w.season_2) \
         AND ep.episode_number IN (w.episode_0, w.episode_1, w.episode_2){extra_filter}",
        placeholders(titles),
        placeholders(seasons)
    )
}

/// Read 5b: the episodes `accept` decisions name. Binds the episode ids.
fn accepted_episodes_sql(ids: usize) -> String {
    format!(
        "SELECT id, title_id, season_number, episode_number FROM episodes WHERE id IN ({})",
        placeholders(ids)
    )
}

/// Read 5c: bridges (and their title's release-numbering tags) for series
/// whose literal pairs are absent. Binds the title ids for both lookups.
fn release_bridges_sql(ids: usize) -> String {
    format!(
        "SELECT b.title_id, b.seasons_json, t.tags \
         FROM title_anime_numbering_bridges b JOIN titles t ON t.id = b.title_id \
         WHERE b.title_id IN ({}) AND t.id IN ({}) AND b.source = '{}'",
        placeholders(ids),
        placeholders(ids),
        NumberingBridgeSource::TmdbRelease.as_str(),
    )
}

/// The bridges of [`release_bridges_sql`] each title's release-numbering
/// setting admits, by title id.
fn admitted_bridges(rows: &[SqlRow]) -> AppResult<BTreeMap<String, NumberingBridge>> {
    let source = NumberingBridgeSource::TmdbRelease;
    let mut bridges = BTreeMap::new();
    for row in rows {
        let tags: Vec<String> = row
            .opt_json("tags")?
            .map(serde_json::from_value)
            .transpose()
            .map_err(repo_err)?
            .unwrap_or_default();
        if ReleaseNumbering::from_title_tags(&tags).admits_bridge_source(source) {
            let bridge = NumberingBridge {
                source,
                seasons: serde_json::from_str(&row.text("seasons_json")?).map_err(repo_err)?,
                ..NumberingBridge::default()
            };
            bridges.insert(row.text("title_id")?, bridge);
        }
    }
    Ok(bridges)
}

/// The bridges the comparison translates `title_ids` through, by title id, in
/// one statement. The caller bounds the list.
pub(super) async fn release_bridges(
    datastore: &StoreDatastore,
    title_ids: &[String],
) -> AppResult<BTreeMap<String, NumberingBridge>> {
    if title_ids.is_empty() {
        return Ok(BTreeMap::new());
    }
    let ids = title_ids.iter().cloned().map(SqlArg::Text);
    let args = ids.clone().chain(ids).collect::<Vec<_>>();
    let sql = release_bridges_sql(title_ids.len());
    admitted_bridges(&SqlRuntime::fetch_all(datastore.read_exec(), &sql, &args).await?)
}

/// Read 6: the files of film titles. Binds the title ids.
fn movie_files_by_edition(ids: usize) -> String {
    format!(
        "SELECT title_id, video_width, video_height, file_path, edition FROM media_files WHERE title_id IN ({})",
        placeholders(ids)
    )
}

fn movie_files_sql(ids: usize) -> String {
    format!(
        "SELECT title_id, video_width, video_height FROM media_files WHERE title_id IN ({})",
        placeholders(ids)
    )
}

/// Read 7: the files linked to episodes. A link whose file row is gone still
/// links the episode. Binds the episode ids.
fn episode_files_by_edition(ids: usize) -> String {
    format!("SELECT m.episode_id, f.video_width, f.video_height, f.file_path, f.edition FROM file_episode_map m
        LEFT JOIN media_files f ON f.id = m.file_id WHERE m.episode_id IN ({})", placeholders(ids))
}

fn episode_files_sql(ids: usize) -> String {
    format!(
        "SELECT m.episode_id, f.video_width, f.video_height FROM file_episode_map m \
         LEFT JOIN media_files f ON f.id = m.file_id WHERE m.episode_id IN ({})",
        placeholders(ids)
    )
}

/// The most leading zeros a stored season or episode number may carry and
/// still be read as its number.
const MAX_LEADING_ZEROS: usize = 2;

/// How many spellings [`number_spellings`] gives each number.
const NUMBER_SPELLINGS: usize = MAX_LEADING_ZEROS + 1;

/// The stored spellings of `number` that read as it: its decimal, then the
/// decimal after one and two leading zeros.
fn number_spellings(number: i64) -> [String; NUMBER_SPELLINGS] {
    let decimal = number.to_string();
    [
        decimal.clone(),
        format!("0{decimal}"),
        format!("00{decimal}"),
    ]
}

/// [`number_spellings`] of the SQL integer `number`, as a SQL list.
pub(super) fn number_spellings_sql(number: &str) -> String {
    (0..NUMBER_SPELLINGS)
        .map(|zeros| match "0".repeat(zeros).as_str() {
            "" => format!("CAST({number} AS TEXT)"),
            zeros => format!("'{zeros}' || CAST({number} AS TEXT)"),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// The number a stored season or episode number holds: the decimal of an
/// integer, without a sign or spaces, with at most [`MAX_LEADING_ZEROS`]
/// leading zeros. Anything else has no number.
pub(super) fn stored_number(text: &str) -> Option<i64> {
    let trimmed = text.trim_start_matches('0');
    // All zeros is the number zero: its last zero is the decimal.
    let decimal = if trimmed.is_empty() && !text.is_empty() {
        "0"
    } else {
        trimmed
    };
    let zeros = text.len().saturating_sub(decimal.len());
    if zeros > MAX_LEADING_ZEROS {
        return None;
    }
    let value = decimal.parse::<i64>().ok()?;
    (value >= 0 && value.to_string() == decimal).then_some(value)
}

/// A lookup key: a term and, for the term of a form without its final year,
/// the year a stored row must carry and the whole form its spelling must be.
type FormKey = (String, Option<i64>, Option<String>);

/// The lookup keys of an offer's lookup form, as the upstream projection
/// stores a name: the form whole, under any year, and, when it ends in a
/// year, the form without it under that year, for a name spelled as the
/// whole form.
fn form_keys(form: &str) -> Vec<FormKey> {
    let mut keys = vec![(form.to_owned(), None, None)];
    let stripped = strip_trailing_year(form);
    if stripped != form
        && let Some(year) = form
            .rsplit_once(' ')
            .and_then(|(_, year)| year.parse::<i32>().ok())
    {
        // The form read as the name of a title of that year, as the
        // projection reads `Tide Chart 2023` of 2023.
        let (term, year) = title_match_form(form, form, Some(year));
        if !term.is_empty() && term != form {
            keys.push((term, year.map(i64::from), Some(form.to_owned())));
        }
    }
    keys
}

/// Whether an external id kinded `kind` is the own id of a title.
fn owns_external_id(title: &TitleRow, kind: &str) -> bool {
    title.owns_every_kind || OWN_SERIES_KINDS.contains(&kind)
}

/// A title's IMDb ids against the offer's: the same id if any of them is,
/// otherwise a different one if any carries an id.
fn imdb_relation<'v>(keys: &ImdbKeys, stored: impl Iterator<Item = &'v str>) -> ImdbRelation {
    let mut relation = ImdbRelation::Absent;
    for value in stored {
        match keys.relation(Some(value)) {
            ImdbRelation::Same => return ImdbRelation::Same,
            ImdbRelation::Different => relation = ImdbRelation::Different,
            ImdbRelation::Absent => {}
        }
    }
    relation
}

/// The higher resolution class of two files.
fn higher_class(current: Option<Resolution>, next: Option<Resolution>) -> Option<Resolution> {
    match (current, next) {
        (Some(held), Some(other)) if other.height() > held.height() => Some(other),
        (Some(held), _) => Some(held),
        (None, other) => other,
    }
}

fn file_class(row: &SqlRow) -> AppResult<Option<Resolution>> {
    let width = row
        .opt_i64("video_width")?
        .and_then(|value| i32::try_from(value).ok());
    let height = row
        .opt_i64("video_height")?
        .and_then(|value| i32::try_from(value).ok());
    Ok(resolution_class(width, height))
}

/// Lookup key for saturated candidate selection: the form key plus the offer's
/// candidate scope (`"movie"`, `"episode"`, `"any"`), year, and optional IMDb
/// `(prefixed, bare)` pair.
type CandidateKey = (FormKey, &'static str, Option<i64>, Option<(String, String)>);

fn candidate_scope_for(offer: &CompareOffer<'_>) -> &'static str {
    match offer.kind {
        OfferKind::Movie => "movie",
        OfferKind::Episode => "episode",
        OfferKind::Unknown => {
            if offer.season_number.is_some() && offer.episode_number.is_some() {
                "any"
            } else {
                "movie"
            }
        }
    }
}

fn parse_candidate_scope(value: &str) -> AppResult<&'static str> {
    match value {
        "movie" => Ok("movie"),
        "episode" => Ok("episode"),
        "any" => Ok("any"),
        _ => Err(unknown_title("a candidate scope")),
    }
}

/// What one offer needs read.
struct OfferPlan<'r> {
    keys: Vec<FormKey>,
    candidate_scope: &'static str,
    year: Option<i64>,
    /// Film offers only.
    imdb: Option<ImdbKeys>,
    /// Season and episode, when the offer carries both.
    numbers: Option<(i64, i64)>,
    accepted: Option<AcceptedTarget<'r>>,
}

impl<'r> OfferPlan<'r> {
    fn new(request: &LocalFactsRequest<'r>) -> Self {
        let offer: &CompareOffer<'r> = &request.offer;
        let imdb = if offer.kind == OfferKind::Movie {
            ImdbKeys::from_tvg_id(offer.tvg_id)
        } else {
            None
        };
        let keys = if offer.title_normalized.is_empty() {
            Vec::new()
        } else {
            form_keys(offer.title_normalized)
        };
        Self {
            keys,
            candidate_scope: candidate_scope_for(offer),
            year: offer.year,
            imdb,
            numbers: offer.season_number.zip(offer.episode_number),
            accepted: request.accepted,
        }
    }

    fn candidate_keys(&self) -> impl Iterator<Item = CandidateKey> + '_ {
        let imdb_pair = self.imdb.as_ref().map(|keys| {
            let [prefixed, bare] = keys.lookup_keys();
            (prefixed.to_owned(), bare.to_owned())
        });
        self.keys
            .iter()
            .cloned()
            .map(move |key| (key, self.candidate_scope, self.year, imdb_pair.clone()))
    }
}

/// The titles one offer found by its keys, before the titles are read.
struct Found {
    /// Titles under the lookup keys; complete below the cap, or the top
    /// eligible candidates when saturated.
    under_form: BTreeSet<String>,
    form_count: usize,
    imdb_count: usize,
    /// Titles to list: the keys' titles (or selected candidates when
    /// saturated), IMDb matches and the accepted target.
    listed: BTreeSet<String>,
}

impl Found {
    fn new(
        plan: &OfferPlan<'_>,
        by_form: &BTreeMap<FormKey, BTreeSet<String>>,
        by_candidates: &BTreeMap<CandidateKey, BTreeMap<String, i64>>,
        by_imdb: &BTreeMap<String, BTreeSet<String>>,
    ) -> Self {
        let raw_under_form = plan
            .keys
            .iter()
            .filter_map(|key| by_form.get(key))
            .flatten()
            .cloned()
            .collect::<BTreeSet<_>>();
        let form_count = raw_under_form.len().min(TITLES_PER_KEY_CAP);
        let under_form = if form_count < TITLES_PER_KEY_CAP {
            raw_under_form
        } else {
            let mut best_score_by_id = BTreeMap::<String, i64>::new();
            for candidate_key in plan.candidate_keys() {
                if let Some(entries) = by_candidates.get(&candidate_key) {
                    for (title_id, &score) in entries {
                        best_score_by_id
                            .entry(title_id.clone())
                            .and_modify(|current| *current = (*current).max(score))
                            .or_insert(score);
                    }
                }
            }
            let mut ranked = best_score_by_id.into_iter().collect::<Vec<_>>();
            ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            ranked
                .into_iter()
                .take(TITLES_PER_KEY_CAP)
                .map(|(title_id, _)| title_id)
                .collect()
        };
        let with_imdb = plan
            .imdb
            .iter()
            .flat_map(ImdbKeys::lookup_keys)
            .filter_map(|key| by_imdb.get(key))
            .flatten()
            .cloned()
            .collect::<BTreeSet<_>>();
        let imdb_count = with_imdb.len().min(TITLES_PER_KEY_CAP);
        let mut listed = BTreeSet::new();
        listed.extend(under_form.iter().cloned());
        listed.extend(with_imdb.iter().take(TITLES_PER_KEY_CAP).cloned());
        if let Some(target) = plan.accepted {
            listed.insert(target.title_id.to_owned());
        }
        Self {
            under_form,
            form_count,
            imdb_count,
            listed,
        }
    }
}

/// A title as read.
struct TitleRow {
    facet: MediaFacet,
    kind: LocalTitleKind,
    /// A film whose files say whether the catalog holds it. False for an
    /// anime title that has nothing saying it is a film.
    possession_known: bool,
    /// Every IMDb id the title carries is its own: a film, or an anime title
    /// read as a film.
    owns_every_kind: bool,
    year: Option<i64>,
    /// The legacy `titles.imdb_id` column.
    legacy_imdb: Option<String>,
}

/// An episode as read.
#[derive(Clone)]
struct EpisodeRow {
    id: String,
    title_id: String,
    season_number: Option<i64>,
    episode_number: Option<i64>,
}

impl EpisodeRow {
    fn read(row: &SqlRow) -> AppResult<Self> {
        Ok(Self {
            id: row.text("id")?,
            title_id: row.text("title_id")?,
            season_number: row
                .opt_text("season_number")?
                .as_deref()
                .and_then(stored_number),
            episode_number: row
                .opt_text("episode_number")?
                .as_deref()
                .and_then(stored_number),
        })
    }
}

/// Adds `value` to the set of `key`, keeping no more than the cap: past it
/// only the count matters, and the cap is already reached.
fn insert_capped<K: Ord>(map: &mut BTreeMap<K, BTreeSet<String>>, key: K, value: String) {
    let titles = map.entry(key).or_default();
    if titles.len() < TITLES_PER_KEY_CAP {
        titles.insert(value);
    }
}

async fn read_forms(
    reader: &mut Reader,
    disabled: &[MediaFacet],
    keys: &[FormKey],
) -> AppResult<BTreeMap<FormKey, BTreeSet<String>>> {
    let rows = keys
        .iter()
        .map(|(term, year, spelling)| {
            vec![
                SqlArg::Text(term.clone()),
                SqlArg::OptI64(*year),
                SqlArg::OptText(spelling.clone()),
            ]
        })
        .collect::<Vec<_>>();
    let postgres = reader.is_postgres();
    let mut by_key = BTreeMap::new();
    for facet in &FACETS {
        if disabled.contains(facet) {
            continue;
        }
        let facet = [SqlArg::Text(facet.as_str().to_owned())];
        let sql = |keys| form_sql(keys, postgres);
        for row in &reader.fetch_listed(&rows, &facet, &[0], sql).await? {
            insert_capped(
                &mut by_key,
                (
                    row.text("term")?,
                    row.opt_i64("wanted_year")?,
                    row.opt_text("spelling")?,
                ),
                row.text("title_id")?,
            );
        }
    }
    Ok(by_key)
}

async fn read_form_candidates(
    reader: &mut Reader,
    disabled: &[MediaFacet],
    keys: &[CandidateKey],
) -> AppResult<BTreeMap<CandidateKey, BTreeMap<String, i64>>> {
    if keys.is_empty() {
        return Ok(BTreeMap::new());
    }
    let postgres = reader.is_postgres();
    let mut by_key = BTreeMap::<CandidateKey, BTreeMap<String, i64>>::new();
    for facet in &FACETS {
        if disabled.contains(facet) {
            continue;
        }
        let rows = keys
            .iter()
            .filter(|(_, scope, _, _)| match facet {
                MediaFacet::Movie => *scope == "movie" || *scope == "any",
                MediaFacet::Series => *scope == "episode" || *scope == "any",
                MediaFacet::Anime => true,
            })
            .map(
                |((term, wanted_year, spelling), scope, offer_year, imdb_pair)| {
                    let (imdb_prefixed, imdb_bare) = match imdb_pair {
                        Some((prefixed, bare)) => (Some(prefixed.clone()), Some(bare.clone())),
                        None => (None, None),
                    };
                    vec![
                        SqlArg::Text(term.clone()),
                        SqlArg::OptI64(*wanted_year),
                        SqlArg::OptText(spelling.clone()),
                        SqlArg::Text((*scope).to_owned()),
                        SqlArg::OptI64(*offer_year),
                        SqlArg::OptText(imdb_prefixed),
                        SqlArg::OptText(imdb_bare),
                    ]
                },
            )
            .collect::<Vec<_>>();
        if rows.is_empty() {
            continue;
        }
        let facet_arg = [SqlArg::Text(facet.as_str().to_owned())];
        let sql = |count| form_candidates_sql(count, facet, postgres);
        for row in &reader.fetch_listed(&rows, &facet_arg, &[0], sql).await? {
            let imdb_pair = row
                .opt_text("imdb_prefixed")?
                .zip(row.opt_text("imdb_bare")?);
            let key = (
                (
                    row.text("term")?,
                    row.opt_i64("wanted_year")?,
                    row.opt_text("spelling")?,
                ),
                parse_candidate_scope(&row.text("candidate_scope")?)?,
                row.opt_i64("offer_year")?,
                imdb_pair,
            );
            let title_id = row.text("title_id")?;
            let score = row.i64("evidence_score")?;
            by_key
                .entry(key)
                .or_default()
                .entry(title_id)
                .and_modify(|current| *current = (*current).max(score))
                .or_insert(score);
        }
    }
    Ok(by_key)
}

async fn read_imdb(
    reader: &mut Reader,
    keys: &[String],
) -> AppResult<BTreeMap<String, BTreeSet<String>>> {
    let mut by_key = BTreeMap::new();
    for row in &reader.fetch_ids_listed(keys, &[0, 0], imdb_sql).await? {
        insert_capped(&mut by_key, row.text("imdb_key")?, row.text("title_id")?);
    }
    Ok(by_key)
}

fn unknown_title(what: &str) -> AppError {
    AppError::Repository(format!(
        "a local title has {what} the collector does not know"
    ))
}

async fn read_titles(reader: &mut Reader, ids: &[String]) -> AppResult<BTreeMap<String, TitleRow>> {
    let mut titles = BTreeMap::new();
    for row in &reader.fetch_by_ids(ids, titles_sql).await? {
        let facet =
            MediaFacet::parse(&row.text("facet")?).ok_or_else(|| unknown_title("a facet"))?;
        let shape = row.text("anime_shape")?;
        // (kind, possession known, owns every kind)
        let (kind, possession_known, owns_every_kind) = match (&facet, shape.as_str()) {
            (MediaFacet::Movie, _) => (LocalTitleKind::Movie, true, true),
            (MediaFacet::Series, _) => (LocalTitleKind::Series, false, false),
            (MediaFacet::Anime, SHAPE_SERIES) => (LocalTitleKind::Series, false, false),
            (MediaFacet::Anime, SHAPE_MOVIE) => (LocalTitleKind::Movie, true, true),
            (MediaFacet::Anime, SHAPE_UNKNOWN) => (LocalTitleKind::Movie, false, false),
            (MediaFacet::Anime, _) => return Err(unknown_title("a shape")),
        };
        titles.insert(
            row.text("id")?,
            TitleRow {
                facet,
                kind,
                possession_known,
                owns_every_kind,
                year: row.opt_i64("year")?,
                legacy_imdb: row.opt_text("imdb_id")?,
            },
        );
    }
    Ok(titles)
}

/// The IMDb ids each title holds as its own in the projection.
async fn read_title_imdb(
    reader: &mut Reader,
    ids: &[String],
    titles: &BTreeMap<String, TitleRow>,
) -> AppResult<BTreeMap<String, Vec<String>>> {
    let mut by_title = BTreeMap::<String, Vec<String>>::new();
    for row in &reader.fetch_by_ids(ids, title_imdb_sql).await? {
        let title_id = row.text("title_id")?;
        let Some(title) = titles.get(&title_id) else {
            continue;
        };
        if owns_external_id(title, &row.text("external_kind")?) {
            by_title
                .entry(title_id)
                .or_default()
                .push(row.text("external_id")?);
        }
    }
    Ok(by_title)
}

/// Linked files by owner id, with the highest class among them. An id
/// absent from the map has no linked file.
fn linked_classes(rows: &[SqlRow], owner_column: &str, by_edition: bool) -> AppResult<LinkedFiles> {
    let mut linked = LinkedFiles::new();
    for row in rows {
        let class = file_class(row)?;
        let edition = if by_edition {
            Edition::of(
                row.opt_text("edition")?.as_deref(),
                &row.opt_text("file_path")?.unwrap_or_default(),
            )
        } else {
            Edition::Standard
        };
        let held = linked
            .entry((row.text(owner_column)?, edition))
            .or_default();
        *held = higher_class(*held, class);
    }
    Ok(linked)
}

type LinkedFiles = BTreeMap<(String, Edition), Option<Resolution>>;

fn possession_of(linked: &LinkedFiles, id: &str, edition: Edition) -> Possession {
    match linked.get(&(id.to_owned(), edition)) {
        Some(max_resolution) => Possession::Linked {
            max_resolution: *max_resolution,
        },
        None => Possession::NoLinkedFile,
    }
}

fn is_series(titles: &BTreeMap<String, TitleRow>, id: &str) -> bool {
    titles
        .get(id)
        .is_some_and(|title| title.kind == LocalTitleKind::Series)
}

fn sorted<T: Ord>(values: impl IntoIterator<Item = T>) -> Vec<T> {
    values
        .into_iter()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

type EpisodeKey = (String, i64, i64);
type TranslatedEpisodeKey = (EpisodeKey, i64);

// Telegram anime ranges have no season. Mirror AbsoluteScale::for_catalog
// across the whole title before filtering to the requested numbers. A shared
// number cannot identify an episode safely.
async fn telegram_absolute_episodes(
    reader: &mut Reader,
    wanted: BTreeSet<(String, i64)>,
) -> AppResult<BTreeMap<(String, i64), EpisodeRow>> {
    let pairs = wanted
        .into_iter()
        .map(|(id, number)| vec![SqlArg::Text(id), SqlArg::Text(number.to_string())])
        .collect::<Vec<_>>();
    let rows = reader
        .fetch_listed(&pairs, &[], &[0], |n| {
            format!(
                "WITH wanted(tid, num) AS (VALUES {}),
         numbered AS (
            SELECT title_id, id, season_number, episode_number,
              CASE WHEN MAX(contiguous_absolute_number) OVER (PARTITION BY title_id) > 0
                   THEN CAST(contiguous_absolute_number AS TEXT)
                   ELSE LTRIM(TRIM(absolute_number), '0') END AS abs_num
            FROM episodes WHERE title_id IN ({})
         )
         SELECT title_id, abs_num, MIN(id) AS id, MIN(season_number) AS season_number,
                MIN(episode_number) AS episode_number
         FROM numbered WHERE (title_id, abs_num) IN (SELECT tid, num FROM wanted)
         GROUP BY title_id, abs_num HAVING COUNT(*) = 1",
                values_rows(n, "(CAST({} AS TEXT), CAST({} AS TEXT))"),
                placeholders(n)
            )
        })
        .await?;
    let mut episodes = BTreeMap::new();
    for row in &rows {
        let episode = EpisodeRow::read(row)?;
        if let Some(number) = stored_number(&row.text("abs_num")?) {
            episodes.insert((episode.title_id.clone(), number), episode);
        }
    }
    Ok(episodes)
}

async fn read_numbered_episodes(
    reader: &mut Reader,
    wanted: &BTreeSet<EpisodeKey>,
) -> AppResult<BTreeMap<EpisodeKey, Vec<EpisodeRow>>> {
    let wanted_rows = wanted
        .iter()
        .map(|(title_id, season, episode)| {
            let mut row = vec![SqlArg::Text(title_id.clone())];
            row.extend(number_spellings(*season).map(SqlArg::Text));
            row.extend(number_spellings(*episode).map(SqlArg::Text));
            row
        })
        .collect::<Vec<_>>();
    let rows = reader
        .fetch_listed(&wanted_rows, &[], &[0, 1, 2, 3], numbered_episodes_sql)
        .await?;
    group_numbered_episodes(&rows)
}

// At most the listed form candidates plus one accepted title per episode
// offer. One JSON bind (including the literal season) plus the title and
// destination season spellings for the index.
const _: () =
    assert!(LOCAL_FACTS_BATCH_MAX * (TITLES_PER_KEY_CAP + 1) * (1 + NUMBER_SPELLINGS) < 32_766);

async fn read_translated_episode_rows(
    reader: &mut Reader,
    keys: &BTreeSet<TranslatedEpisodeKey>,
) -> AppResult<BTreeMap<TranslatedEpisodeKey, Vec<EpisodeRow>>> {
    if keys.is_empty() {
        return Ok(BTreeMap::new());
    }
    let spellings = keys
        .iter()
        .map(|((title_id, season, episode), literal_season)| {
            let [s0, s1, s2] = number_spellings(*season);
            let [e0, e1, e2] = number_spellings(*episode);
            let [l0, l1, l2] = number_spellings(*literal_season);
            [title_id.clone(), s0, s1, s2, e0, e1, e2, l0, l1, l2]
        })
        .collect::<Vec<_>>();
    let mut args = vec![SqlArg::Json(
        serde_json::to_value(&spellings).map_err(repo_err)?,
    )];
    let titles = sorted(spellings.iter().map(|row| &row[0]));
    let seasons = sorted(spellings.iter().flat_map(|row| &row[1..=NUMBER_SPELLINGS]));
    let sql = translated_episodes_sql(titles.len(), seasons.len(), reader.is_postgres());
    args.extend(
        titles
            .into_iter()
            .chain(seasons)
            .map(|value| SqlArg::Text(value.clone())),
    );
    let mut translated = BTreeMap::<TranslatedEpisodeKey, Vec<EpisodeRow>>::new();
    for row in &reader.fetch(&sql, &args).await? {
        let episode = EpisodeRow::read(row)?;
        if let (Some(season), Some(number)) = (episode.season_number, episode.episode_number) {
            let literal_season = row.i64("literal_season")?;
            translated
                .entry(((episode.title_id.clone(), season, number), literal_season))
                .or_default()
                .push(episode);
        }
    }
    Ok(translated)
}

fn group_numbered_episodes(rows: &[SqlRow]) -> AppResult<BTreeMap<EpisodeKey, Vec<EpisodeRow>>> {
    let mut numbered = BTreeMap::<EpisodeKey, Vec<EpisodeRow>>::new();
    for row in rows {
        let episode = EpisodeRow::read(row)?;
        if let (Some(season), Some(number)) = (episode.season_number, episode.episode_number) {
            numbered
                .entry((episode.title_id.clone(), season, number))
                .or_default()
                .push(episode);
        }
    }
    Ok(numbered)
}

async fn read_translated_episodes(
    reader: &mut Reader,
    wanted: &BTreeSet<EpisodeKey>,
    numbered: &BTreeMap<EpisodeKey, Vec<EpisodeRow>>,
) -> AppResult<BTreeMap<EpisodeKey, EpisodeRow>> {
    let missing = wanted
        .iter()
        .filter(|key| !numbered.contains_key(*key))
        .collect::<Vec<_>>();
    let bridge_ids = sorted(missing.iter().map(|(id, _, _)| id.clone()));
    let bridges = admitted_bridges(
        &reader
            .fetch_ids_listed(&bridge_ids, &[0], release_bridges_sql)
            .await?,
    )?;

    let pairs = missing
        .into_iter()
        .filter_map(|key @ (id, season, episode)| {
            let (catalog_season, catalog_episode) = bridges.get(id)?.tmdb_release_catalog_pair(
                i32::try_from(*season).ok()?,
                i32::try_from(*episode).ok()?,
            )?;
            Some((
                key,
                (
                    (
                        id.clone(),
                        i64::from(catalog_season),
                        i64::from(catalog_episode),
                    ),
                    *season,
                ),
            ))
        })
        .collect::<Vec<_>>();
    // The literal-season guard is required even if another offer loaded
    // the destination as its own literal episode.
    let translated_keys = pairs.iter().map(|(_, key)| key.clone()).collect();
    let translated_rows = read_translated_episode_rows(reader, &translated_keys).await?;
    Ok(pairs
        .into_iter()
        .filter_map(
            |(release, catalog)| match translated_rows.get(&catalog)?.as_slice() {
                [episode] => Some((release.clone(), episode.clone())),
                _ => None,
            },
        )
        .collect())
}

async fn gather(
    reader: &mut Reader,
    requests: &[LocalFactsRequest<'_>],
    disabled: &[MediaFacet],
    editions: Option<&[Edition]>,
) -> Result<Vec<LocalFacts>, LocalFactsCollectError> {
    if requests.is_empty() {
        return Ok(Vec::new());
    }
    let plans = requests.iter().map(OfferPlan::new).collect::<Vec<_>>();

    // 1 and 2: the titles under each lookup key and with each IMDb key.
    let form_keys = sorted(plans.iter().flat_map(|plan| plan.keys.iter().cloned()));
    let by_form = read_forms(reader, disabled, &form_keys).await?;
    let saturated_candidate_keys = sorted(plans.iter().flat_map(|plan| {
        let form_count = plan
            .keys
            .iter()
            .filter_map(|key| by_form.get(key))
            .flatten()
            .collect::<BTreeSet<_>>()
            .len();
        if form_count >= TITLES_PER_KEY_CAP {
            plan.candidate_keys().collect::<Vec<_>>()
        } else {
            Vec::new()
        }
    }));
    let by_candidates = read_form_candidates(reader, disabled, &saturated_candidate_keys).await?;
    let imdb_keys = sorted(
        plans
            .iter()
            .filter_map(|plan| plan.imdb.as_ref())
            .flat_map(ImdbKeys::lookup_keys)
            .map(str::to_owned),
    );
    let by_imdb = read_imdb(reader, &imdb_keys).await?;
    let found = plans
        .iter()
        .map(|plan| Found::new(plan, &by_form, &by_candidates, &by_imdb))
        .collect::<Vec<_>>();

    // 3: the titles to list.
    let title_ids = sorted(found.iter().flat_map(|found| found.listed.iter().cloned()));
    let titles = read_titles(reader, &title_ids).await?;

    // 4: the IMDb ids of the titles listed for a film offer with an IMDb id.
    let imdb_title_ids = sorted(
        plans
            .iter()
            .zip(&found)
            .filter(|(plan, _)| plan.imdb.is_some())
            .flat_map(|(_, found)| found.listed.iter())
            .filter(|id| titles.contains_key(*id))
            .cloned(),
    );
    let title_imdb = read_title_imdb(reader, &imdb_title_ids, &titles).await?;

    // 5: each listed series title with the offer's own numbers, and the
    // accepted episodes.
    let mut wanted = BTreeSet::new();
    let mut absolute = BTreeSet::new();
    let mut release_pairs = BTreeSet::new();
    for ((plan, found), request) in plans.iter().zip(&found).zip(requests) {
        let Some((season, episode)) = plan.numbers else {
            if editions.is_some()
                && request.offer.kind == OfferKind::Episode
                && let Some(number) = request.offer.episode_number.filter(|n| *n > 0)
            {
                for id in &found.listed {
                    if titles.get(id).is_some_and(|t| {
                        t.facet == MediaFacet::Anime && t.kind == LocalTitleKind::Series
                    }) {
                        absolute.insert((id.clone(), number));
                    }
                }
            }
            continue;
        };
        for id in found.listed.iter().filter(|id| is_series(&titles, id)) {
            let key = (id.clone(), season, episode);
            if request.offer.kind == OfferKind::Episode {
                release_pairs.insert(key.clone());
            }
            wanted.insert(key);
        }
    }
    let absolute = telegram_absolute_episodes(reader, absolute).await?;
    let numbered = read_numbered_episodes(reader, &wanted).await?;
    let translated = read_translated_episodes(reader, &release_pairs, &numbered).await?;
    let accepted_episode_ids = sorted(
        plans
            .iter()
            .filter_map(|plan| plan.accepted.and_then(|target| target.episode_id))
            .map(str::to_owned),
    );
    let mut accepted_episodes = BTreeMap::<String, EpisodeRow>::new();
    for row in &reader
        .fetch_by_ids(&accepted_episode_ids, accepted_episodes_sql)
        .await?
    {
        let episode = EpisodeRow::read(row)?;
        accepted_episodes.insert(episode.id.clone(), episode);
    }

    // The episodes each offer lists, by title, each once.
    let offer_episodes = plans
        .iter()
        .zip(&found)
        .zip(requests)
        .map(|((plan, found), request)| {
            let mut by_title = BTreeMap::<String, BTreeMap<String, EpisodeRow>>::new();
            for title_id in found.listed.iter().filter(|id| is_series(&titles, id)) {
                let mut episodes = BTreeMap::new();
                if let Some((season, number)) = plan.numbers
                    && let Some(rows) = numbered.get(&(title_id.clone(), season, number))
                {
                    for row in rows {
                        episodes.insert(row.id.clone(), row.clone());
                    }
                } else if request.offer.kind == OfferKind::Episode
                    && let Some((season, number)) = plan.numbers
                    && let Some(row) = translated.get(&(title_id.clone(), season, number))
                {
                    episodes.insert(row.id.clone(), row.clone());
                } else if plan.numbers.is_none()
                    && let Some(number) = request.offer.episode_number
                    && let Some(row) = absolute.get(&(title_id.clone(), number))
                {
                    episodes.insert(row.id.clone(), row.clone());
                }
                if let Some(target) = plan.accepted
                    && target.title_id == title_id.as_str()
                    && let Some(episode_id) = target.episode_id
                    && let Some(row) = accepted_episodes.get(episode_id)
                    && row.title_id == *title_id
                {
                    episodes.insert(row.id.clone(), row.clone());
                }
                by_title.insert(title_id.clone(), episodes);
            }
            by_title
        })
        .collect::<Vec<_>>();

    // 6 and 7: the files of the film titles and of the listed episodes.
    let movie_ids = titles
        .iter()
        .filter(|(_, title)| title.kind == LocalTitleKind::Movie && title.possession_known)
        .map(|(id, _)| id.clone())
        .collect::<Vec<_>>();
    let movie_files = linked_classes(
        &reader
            .fetch_by_ids(
                &movie_ids,
                if editions.is_some() {
                    movie_files_by_edition
                } else {
                    movie_files_sql
                },
            )
            .await?,
        "title_id",
        editions.is_some(),
    )?;
    let episode_ids = sorted(offer_episodes.iter().flat_map(|by_title| {
        by_title
            .values()
            .flat_map(|episodes| episodes.keys().cloned())
    }));
    let episode_files = linked_classes(
        &reader
            .fetch_by_ids(
                &episode_ids,
                if editions.is_some() {
                    episode_files_by_edition
                } else {
                    episode_files_sql
                },
            )
            .await?,
        "episode_id",
        editions.is_some(),
    )?;

    // The facts of each offer.
    let mut facts = Vec::with_capacity(plans.len());
    for (offer, ((plan, found), episodes)) in
        plans.iter().zip(&found).zip(&offer_episodes).enumerate()
    {
        let edition = editions.map_or(Edition::Standard, |e| e[offer]);
        let mut listed = Vec::with_capacity(found.listed.len());
        for title_id in &found.listed {
            let Some(title) = titles.get(title_id) else {
                continue;
            };
            let imdb = plan.imdb.as_ref().map_or(ImdbRelation::Absent, |keys| {
                let own = title_imdb.get(title_id).into_iter().flatten();
                imdb_relation(
                    keys,
                    own.map(String::as_str).chain(title.legacy_imdb.as_deref()),
                )
            });
            let translation = (requests[offer].offer.kind == OfferKind::Episode)
                .then_some(plan.numbers)
                .flatten()
                .and_then(|(season, number)| translated.get(&(title_id.clone(), season, number)));
            let (possession, title_episodes) = match title.kind {
                LocalTitleKind::Movie if title.possession_known => {
                    (possession_of(&movie_files, title_id, edition), Vec::new())
                }
                LocalTitleKind::Movie => (Possession::Unknown, Vec::new()),
                LocalTitleKind::Series => (
                    Possession::Unknown,
                    episodes
                        .get(title_id)
                        .into_iter()
                        .flat_map(BTreeMap::values)
                        .map(|episode| LocalEpisode {
                            episode_id: episode.id.clone(),
                            season_number: episode.season_number.unwrap_or(UNNUMBERED_EPISODE),
                            episode_number: episode.episode_number.unwrap_or(UNNUMBERED_EPISODE),
                            release_numbers: plan
                                .numbers
                                .filter(|_| translation.is_some_and(|row| row.id == episode.id)),
                            possession: possession_of(&episode_files, &episode.id, edition),
                        })
                        .collect(),
                ),
            };
            listed.push(LocalTitle {
                title_id: title_id.clone(),
                facet: title.facet.clone(),
                kind: title.kind,
                under_form: found.under_form.contains(title_id),
                imdb,
                year: title.year,
                possession,
                episodes: title_episodes,
            });
        }
        let titles_with_imdb = if plan.imdb.is_some() {
            found.imdb_count
        } else {
            0
        };
        let local = LocalFacts::new(listed, found.form_count, titles_with_imdb)
            .map_err(|error| LocalFactsCollectError::Inconsistent { offer, error })?;
        facts.push(local);
    }
    Ok(facts)
}

#[cfg(test)]
pub(super) mod tests;
