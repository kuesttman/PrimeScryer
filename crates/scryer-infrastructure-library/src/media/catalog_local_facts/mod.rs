//! The local catalog facts of a batch of catalog offers, read from the
//! upstream tables in batches (`docs/primescryer/DOMAIN-MODEL.md`, section 6,
//! "Leituras do upstream", and section 12).
//!
//! Only reads: no table of the fork is read or written, and nothing touches a
//! file or the disk. A batch costs a fixed number of statements, whatever the
//! number of offers in it (one more per slice of binds when an id list is
//! longer than one statement accepts):
//!
//! 1. the lookup form, once per facet, by `idx_title_search_terms_facet_match_term`;
//! 2. the IMDb id of film offers, by `idx_title_external_ids_source_value_nocase`;
//! 3. the titles found, by the primary key of `titles`;
//! 4. the IMDb ids those titles hold, by `idx_title_external_ids_title_id`;
//! 5. the episodes of the offers' season and episode, by `idx_episodes_title`,
//!    and the episodes an `accept` names, by the primary key of `episodes`;
//! 6. the files of film titles, by `idx_media_files_title_path_size`;
//! 7. the files of those episodes, by `idx_file_episode_map_episode`.
//!
//! A read that is empty for the batch is not issued, so a batch may cost
//! fewer statements, never more.
//!
//! Counts are cut at [`TITLES_PER_KEY_CAP`] without depending on which rows
//! were read: every distinct title under a form or with an IMDb id is read,
//! and only the count, never the choice, stops at the cap. At the cap the
//! offer is `uncertain` whatever the facts list, so the titles under that key
//! are not listed nor read further.
//!
//! Which IMDb ids belong to a title follows the upstream
//! (`media/titles/store.rs`, `external_ids_support_title_hydration`): a film
//! holds every IMDb id it carries, and a series or anime title only the ids
//! that are not kinded as something else, because it also carries the ids of
//! the films mapped to it. The lookup and the classification of the titles'
//! ids apply the same rule, so a title counted by its IMDb id is always the
//! one that [`ImdbKeys::relation`] calls [`ImdbRelation::Same`].
//!
//! A film title is a film; a series or anime title is a series. The upstream
//! has no field that marks an anime title as a film: it runs every anime
//! title through the series facet handler, with episodes
//! (`catalog/facets/handler.rs`, `catalog/facets/series.rs`).

use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use scryer_application::catalog_sources::{
    AcceptedTarget, CompareOffer, ImdbKeys, ImdbRelation, LOCAL_FACTS_BATCH_MAX, LocalEpisode,
    LocalFacts, LocalFactsCollectError, LocalFactsCollector, LocalFactsRequest, LocalTitle,
    LocalTitleKind, OfferKind, Possession, Resolution, TITLES_PER_KEY_CAP, resolution_class,
};
use scryer_application::{AppError, AppResult};
use scryer_domain::MediaFacet;

use crate::media::id_list_statements::{id_list_statements, max_binds};
use crate::queries::sql_runtime::{SqlArg, SqlRow, SqlRuntime, StoreDatastore};

/// Most ids one statement binds once a list is longer than one statement
/// accepts.
const ID_CHUNK: usize = 5_000;

/// The facets whose lookup forms are read, one statement each.
const FACETS: [MediaFacet; 3] = [MediaFacet::Movie, MediaFacet::Series, MediaFacet::Anime];

/// The `source` the upstream stores IMDb ids under (lowercased on write).
const IMDB_SOURCE: &str = "imdb";

/// The kinds of external id a series or anime title holds as its own.
const OWN_SERIES_KINDS: [&str; 2] = ["", "series"];

/// Season and episode numbers of an episode an `accept` names whose stored
/// number is not a canonical decimal. No offer carries a negative number, so
/// such an episode is never found by number.
const UNNUMBERED: i64 = -1;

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
        let mut reader = Reader {
            datastore: &self.datastore,
            statements: 0,
        };
        let facts = gather(&mut reader, requests).await?;
        Ok((facts, reader.statements))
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

/// Issues the reads of one batch and counts them.
struct Reader<'d> {
    datastore: &'d StoreDatastore,
    statements: usize,
}

impl Reader<'_> {
    async fn fetch(&mut self, sql: &str, args: &[SqlArg]) -> AppResult<Vec<SqlRow>> {
        self.statements += 1;
        SqlRuntime::fetch_all(self.datastore.read_exec(), sql, args).await
    }

    /// Reads `sql(n)` with `before`, then `n` ids, then `after` bound, once
    /// per slice of `ids` that fits one statement. No statement when `ids`
    /// is empty.
    async fn fetch_by_ids(
        &mut self,
        ids: &[String],
        before: &[SqlArg],
        after: &[SqlArg],
        sql: impl Fn(usize) -> String,
    ) -> AppResult<Vec<SqlRow>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let other_binds = before.len() + after.len();
        let limit = max_binds(&self.datastore.read_exec());
        let chunk = limit.saturating_sub(other_binds).clamp(1, ID_CHUNK);
        let (ids, per_statement) = id_list_statements(ids, 1, other_binds, limit, chunk);
        let mut rows = Vec::new();
        for slice in ids.chunks(per_statement) {
            let mut args = Vec::with_capacity(other_binds + slice.len());
            args.extend_from_slice(before);
            args.extend(slice.iter().cloned().map(SqlArg::Text));
            args.extend_from_slice(after);
            rows.extend(self.fetch(&sql(slice.len()), &args).await?);
        }
        Ok(rows)
    }
}

fn placeholders(count: usize) -> String {
    vec!["{}"; count].join(", ")
}

/// Read 1: titles under lookup forms in one facet. Binds the facet, then the
/// forms. Token rows are words of a name, not a name, so only names and
/// aliases count, as in the upstream's own exact lanes.
fn form_sql(forms: usize) -> String {
    format!(
        "SELECT DISTINCT match_term, title_id FROM title_search_terms \
         WHERE facet = {{}} AND match_term IN ({}) \
         AND term_kind IN ('name', 'alias', 'tagged_alias')",
        placeholders(forms)
    )
}

/// Read 2: titles holding one of the IMDb keys as their own id. Binds the
/// keys. `LOWER(e.external_id)` is the expression of
/// `idx_title_external_ids_source_value_nocase`.
fn imdb_sql(keys: usize) -> String {
    format!(
        "SELECT DISTINCT LOWER(e.external_id) AS imdb_key, e.title_id \
         FROM title_external_ids e JOIN titles t ON t.id = e.title_id \
         WHERE e.source = 'imdb' AND LOWER(e.external_id) IN ({}) \
         AND (LOWER(t.facet) = 'movie' OR e.external_kind IN ('', 'series'))",
        placeholders(keys)
    )
}

/// Read 3: the titles found. Binds the title ids.
fn titles_sql(ids: usize) -> String {
    format!(
        "SELECT id, facet, year FROM titles WHERE id IN ({})",
        placeholders(ids)
    )
}

/// Read 4: the external ids of the titles found, of which the IMDb ids are
/// kept. Binds the title ids.
fn title_imdb_sql(ids: usize) -> String {
    format!(
        "SELECT title_id, source, external_kind, external_id FROM title_external_ids \
         WHERE title_id IN ({})",
        placeholders(ids)
    )
}

/// Read 5a: episodes of series titles by season and episode, compared without
/// leading zeros. Binds the title ids, then the seasons and the episodes as
/// [`number_key`] writes them; the exact numbers are checked in memory.
fn numbered_episodes_sql(titles: usize, seasons: usize, episodes: usize) -> String {
    format!(
        "SELECT id, title_id, season_number, episode_number FROM episodes \
         WHERE title_id IN ({}) AND LTRIM(season_number, '0') IN ({}) \
         AND LTRIM(episode_number, '0') IN ({})",
        placeholders(titles),
        placeholders(seasons),
        placeholders(episodes)
    )
}

/// Read 5b: the episodes `accept` decisions name. Binds the episode ids.
fn accepted_episodes_sql(ids: usize) -> String {
    format!(
        "SELECT id, title_id, season_number, episode_number FROM episodes WHERE id IN ({})",
        placeholders(ids)
    )
}

/// Read 6: the files of film titles. Binds the title ids.
fn movie_files_sql(ids: usize) -> String {
    format!(
        "SELECT title_id, video_width, video_height FROM media_files WHERE title_id IN ({})",
        placeholders(ids)
    )
}

/// Read 7: the files linked to episodes. A link whose file row is gone still
/// links the episode. Binds the episode ids.
fn episode_files_sql(ids: usize) -> String {
    format!(
        "SELECT m.episode_id, f.video_width, f.video_height FROM file_episode_map m \
         LEFT JOIN media_files f ON f.id = m.file_id WHERE m.episode_id IN ({})",
        placeholders(ids)
    )
}

/// The canonical value of a stored season or episode number: only ASCII
/// digits, leading zeros allowed (`"01"` is 1). Anything else, blank, signed,
/// spaced or not a number, has no number and matches no offer.
fn canonical_number(text: &str) -> Option<i64> {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

/// A number as `LTRIM(column, '0')` reads its canonical spelling.
fn number_key(value: i64) -> String {
    value.to_string().trim_start_matches('0').to_owned()
}

/// Whether an external id of a title with `facet` and `kind` is the title's
/// own: the same rule as the `imdb_sql` predicate.
fn owns_external_id(facet: &MediaFacet, kind: &str) -> bool {
    *facet == MediaFacet::Movie || OWN_SERIES_KINDS.contains(&kind)
}

/// A title's IMDb ids against the offer's: the same id if any of them is,
/// otherwise a different one if any carries an id.
fn imdb_relation(keys: &ImdbKeys, stored: Option<&[String]>) -> ImdbRelation {
    let mut relation = ImdbRelation::Absent;
    for value in stored.into_iter().flatten() {
        match keys.relation(Some(value.as_str())) {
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

/// What one offer needs read.
struct OfferPlan<'r> {
    form: &'r str,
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
        Self {
            form: offer.title_normalized,
            imdb,
            numbers: offer.season_number.zip(offer.episode_number),
            accepted: request.accepted,
        }
    }
}

/// The titles one offer found by its keys, before the titles are read.
struct Found {
    /// Titles under the form; complete below the cap.
    under_form: BTreeSet<String>,
    form_count: usize,
    imdb_count: usize,
    /// Titles to list: the keys' titles below the cap and the accepted
    /// target.
    listed: BTreeSet<String>,
}

impl Found {
    fn new(
        plan: &OfferPlan<'_>,
        by_form: &BTreeMap<String, BTreeSet<String>>,
        by_imdb: &BTreeMap<String, BTreeSet<String>>,
    ) -> Self {
        let under_form = by_form.get(plan.form).cloned().unwrap_or_default();
        let form_count = under_form.len().min(TITLES_PER_KEY_CAP);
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
        if form_count < TITLES_PER_KEY_CAP {
            listed.extend(under_form.iter().cloned());
        }
        if imdb_count < TITLES_PER_KEY_CAP {
            listed.extend(with_imdb);
        }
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
    year: Option<i64>,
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
                .and_then(canonical_number),
            episode_number: row
                .opt_text("episode_number")?
                .as_deref()
                .and_then(canonical_number),
        })
    }
}

/// Adds `value` to the set of `key`, counting no further than the cap: past
/// it only the count matters, and the cap is already reached.
fn insert_capped(map: &mut BTreeMap<String, BTreeSet<String>>, key: String, value: String) {
    let titles = map.entry(key).or_default();
    if titles.len() < TITLES_PER_KEY_CAP {
        titles.insert(value);
    }
}

async fn read_forms(
    reader: &mut Reader<'_>,
    forms: &[String],
) -> AppResult<BTreeMap<String, BTreeSet<String>>> {
    let mut by_form = BTreeMap::new();
    for facet in &FACETS {
        let rows = reader
            .fetch_by_ids(
                forms,
                &[SqlArg::Text(facet.as_str().to_owned())],
                &[],
                form_sql,
            )
            .await?;
        for row in &rows {
            insert_capped(&mut by_form, row.text("match_term")?, row.text("title_id")?);
        }
    }
    Ok(by_form)
}

async fn read_imdb(
    reader: &mut Reader<'_>,
    keys: &[String],
) -> AppResult<BTreeMap<String, BTreeSet<String>>> {
    let mut by_key = BTreeMap::new();
    for row in &reader.fetch_by_ids(keys, &[], &[], imdb_sql).await? {
        insert_capped(&mut by_key, row.text("imdb_key")?, row.text("title_id")?);
    }
    Ok(by_key)
}

async fn read_titles(
    reader: &mut Reader<'_>,
    ids: &[String],
) -> AppResult<BTreeMap<String, TitleRow>> {
    let mut titles = BTreeMap::new();
    for row in &reader.fetch_by_ids(ids, &[], &[], titles_sql).await? {
        let facet = MediaFacet::parse(&row.text("facet")?).ok_or_else(|| {
            AppError::Repository("a local title has a facet the collector does not know".into())
        })?;
        let kind = match facet {
            MediaFacet::Movie => LocalTitleKind::Movie,
            MediaFacet::Series | MediaFacet::Anime => LocalTitleKind::Series,
        };
        titles.insert(
            row.text("id")?,
            TitleRow {
                facet,
                kind,
                year: row.opt_i64("year")?,
            },
        );
    }
    Ok(titles)
}

/// The IMDb ids each title holds as its own.
async fn read_title_imdb(
    reader: &mut Reader<'_>,
    ids: &[String],
    titles: &BTreeMap<String, TitleRow>,
) -> AppResult<BTreeMap<String, Vec<String>>> {
    let mut by_title = BTreeMap::<String, Vec<String>>::new();
    for row in &reader.fetch_by_ids(ids, &[], &[], title_imdb_sql).await? {
        if row.text("source")? != IMDB_SOURCE {
            continue;
        }
        let title_id = row.text("title_id")?;
        let Some(title) = titles.get(&title_id) else {
            continue;
        };
        if owns_external_id(&title.facet, &row.text("external_kind")?) {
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
fn linked_classes(
    rows: &[SqlRow],
    owner_column: &str,
) -> AppResult<BTreeMap<String, Option<Resolution>>> {
    let mut linked = BTreeMap::<String, Option<Resolution>>::new();
    for row in rows {
        let class = file_class(row)?;
        let held = linked.entry(row.text(owner_column)?).or_default();
        *held = higher_class(*held, class);
    }
    Ok(linked)
}

fn possession_of(linked: &BTreeMap<String, Option<Resolution>>, id: &str) -> Possession {
    match linked.get(id) {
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

async fn gather(
    reader: &mut Reader<'_>,
    requests: &[LocalFactsRequest<'_>],
) -> Result<Vec<LocalFacts>, LocalFactsCollectError> {
    if requests.is_empty() {
        return Ok(Vec::new());
    }
    let plans = requests.iter().map(OfferPlan::new).collect::<Vec<_>>();

    // 1 and 2: the titles under each form and with each IMDb key.
    let forms = plans
        .iter()
        .map(|plan| plan.form.to_owned())
        .filter(|form| !form.is_empty())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let by_form = read_forms(reader, &forms).await?;
    let keys = plans
        .iter()
        .filter_map(|plan| plan.imdb.as_ref())
        .flat_map(ImdbKeys::lookup_keys)
        .map(str::to_owned)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let by_imdb = read_imdb(reader, &keys).await?;
    let found = plans
        .iter()
        .map(|plan| Found::new(plan, &by_form, &by_imdb))
        .collect::<Vec<_>>();

    // 3: the titles to list.
    let title_ids = found
        .iter()
        .flat_map(|found| found.listed.iter().cloned())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let titles = read_titles(reader, &title_ids).await?;

    // 4: the IMDb ids of the titles listed for a film offer with an IMDb id.
    let imdb_title_ids = plans
        .iter()
        .zip(&found)
        .filter(|(plan, _)| plan.imdb.is_some())
        .flat_map(|(_, found)| found.listed.iter())
        .filter(|id| titles.contains_key(*id))
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let title_imdb = read_title_imdb(reader, &imdb_title_ids, &titles).await?;

    // 5: the episodes of the offers' numbers and the accepted episodes.
    let mut series_ids = BTreeSet::new();
    let mut seasons = BTreeSet::new();
    let mut episode_numbers = BTreeSet::new();
    for (plan, found) in plans.iter().zip(&found) {
        let Some((season, episode)) = plan.numbers else {
            continue;
        };
        let mut any_series = false;
        for id in found.listed.iter().filter(|id| is_series(&titles, id)) {
            series_ids.insert(id.clone());
            any_series = true;
        }
        if any_series {
            seasons.insert(number_key(season));
            episode_numbers.insert(number_key(episode));
        }
    }
    let mut numbered = BTreeMap::<(String, i64, i64), Vec<EpisodeRow>>::new();
    if !seasons.is_empty() {
        let after = seasons
            .iter()
            .chain(&episode_numbers)
            .cloned()
            .map(SqlArg::Text)
            .collect::<Vec<_>>();
        let series_ids = series_ids.into_iter().collect::<Vec<_>>();
        let (season_count, episode_count) = (seasons.len(), episode_numbers.len());
        let rows = reader
            .fetch_by_ids(&series_ids, &[], &after, move |titles| {
                numbered_episodes_sql(titles, season_count, episode_count)
            })
            .await?;
        for row in &rows {
            let episode = EpisodeRow::read(row)?;
            if let (Some(season), Some(number)) = (episode.season_number, episode.episode_number) {
                numbered
                    .entry((episode.title_id.clone(), season, number))
                    .or_default()
                    .push(episode);
            }
        }
    }
    let accepted_episode_ids = plans
        .iter()
        .filter_map(|plan| plan.accepted.and_then(|target| target.episode_id))
        .map(str::to_owned)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let mut accepted_episodes = BTreeMap::<String, EpisodeRow>::new();
    for row in &reader
        .fetch_by_ids(&accepted_episode_ids, &[], &[], accepted_episodes_sql)
        .await?
    {
        let episode = EpisodeRow::read(row)?;
        accepted_episodes.insert(episode.id.clone(), episode);
    }

    // The episodes each offer lists, by title, each once.
    let offer_episodes = plans
        .iter()
        .zip(&found)
        .map(|(plan, found)| {
            let mut by_title = BTreeMap::<String, BTreeMap<String, EpisodeRow>>::new();
            for title_id in found.listed.iter().filter(|id| is_series(&titles, id)) {
                let mut episodes = BTreeMap::new();
                if let Some((season, number)) = plan.numbers
                    && let Some(rows) = numbered.get(&(title_id.clone(), season, number))
                {
                    for row in rows {
                        episodes.insert(row.id.clone(), row.clone());
                    }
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
        .filter(|(_, title)| title.kind == LocalTitleKind::Movie)
        .map(|(id, _)| id.clone())
        .collect::<Vec<_>>();
    let movie_files = linked_classes(
        &reader
            .fetch_by_ids(&movie_ids, &[], &[], movie_files_sql)
            .await?,
        "title_id",
    )?;
    let episode_ids = offer_episodes
        .iter()
        .flat_map(|by_title| {
            by_title
                .values()
                .flat_map(|episodes| episodes.keys().cloned())
        })
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let episode_files = linked_classes(
        &reader
            .fetch_by_ids(&episode_ids, &[], &[], episode_files_sql)
            .await?,
        "episode_id",
    )?;

    // The facts of each offer.
    let mut facts = Vec::with_capacity(plans.len());
    for (offer, ((plan, found), episodes)) in
        plans.iter().zip(&found).zip(&offer_episodes).enumerate()
    {
        let mut listed = Vec::with_capacity(found.listed.len());
        for title_id in &found.listed {
            let Some(title) = titles.get(title_id) else {
                continue;
            };
            let imdb = plan.imdb.as_ref().map_or(ImdbRelation::Absent, |keys| {
                imdb_relation(keys, title_imdb.get(title_id).map(Vec::as_slice))
            });
            let (possession, title_episodes) = match title.kind {
                LocalTitleKind::Movie => (possession_of(&movie_files, title_id), Vec::new()),
                LocalTitleKind::Series => (
                    Possession::Unknown,
                    episodes
                        .get(title_id)
                        .into_iter()
                        .flat_map(BTreeMap::values)
                        .map(|episode| LocalEpisode {
                            episode_id: episode.id.clone(),
                            season_number: episode.season_number.unwrap_or(UNNUMBERED),
                            episode_number: episode.episode_number.unwrap_or(UNNUMBERED),
                            possession: possession_of(&episode_files, &episode.id),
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
mod tests;
