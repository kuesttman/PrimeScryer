//! The local facts collector against real databases, on SQLite and on
//! PostgreSQL (`SCRYER_TEST_POSTGRES_URL`). Titles are written through the
//! title repository, so their lookup forms and external ids are the
//! upstream's own projection rows. Episodes, files, links and legacy external
//! id spellings the repository would normalize are written with SQL.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use chrono::{TimeZone, Utc};
use scryer_application::TitleRepository;
use scryer_application::catalog_sources::{
    AcceptedTarget, CATALOG_COMPARE_V2, CATALOG_COMPARE_V3, CompareOffer, ImdbRelation,
    LocalEpisode, LocalFacts, LocalFactsCollectError, LocalFactsCollector, LocalFactsError,
    LocalFactsRequest, LocalTitle, LocalTitleKind, MatchVerdict, OfferDecision, OfferKind,
    Possession, Resolution, UNNUMBERED_EPISODE, compare, refusal,
};
use scryer_domain::title_spelling::title_lookup_form;
use scryer_domain::{
    AnimeCommunitySeason, AnimeCommunitySeasonRange, ExternalId, MediaFacet, NumberingBridgeSource,
    Title,
};

use super::{
    CatalogLocalFactsStore, accepted_episodes_sql, episode_files_sql, form_candidates_sql,
    form_sql, imdb_sql, movie_files_sql, numbered_episodes_sql, release_bridges_sql,
    title_imdb_sql, titles_sql, translated_episodes_sql,
};
use crate::media::titles::store::TitleStore;
use crate::queries::sql_runtime::{SqlArg, SqlRuntime, StoreDatastore};

/// Work a test runs inside a batch, from another connection, once the
/// batch has read its `after`-th statement.
pub(super) struct Pause {
    pub(super) after: usize,
    pub(super) run: Pin<Box<dyn Future<Output = ()> + Send>>,
}

async fn sqlite() -> StoreDatastore {
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .expect("in-memory sqlite should open");
    scryer_infrastructure_datastore::migrations::replay_source_catalog_for_fresh_install(
        &pool, None, true,
    )
    .await
    .expect("fresh sqlite migrations should apply");
    StoreDatastore::sqlite(pool, Arc::new(tokio::sync::Mutex::new(())))
}

/// A SQLite database in a file in WAL mode with two connections, so one can
/// write while the other holds a read transaction, as in production.
async fn sqlite_file() -> (StoreDatastore, tempfile::TempDir) {
    let dir = tempfile::tempdir().expect("temporary directory");
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(dir.path().join("catalog.db"))
        .create_if_missing(true)
        .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal);
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(2)
        .connect_with(options)
        .await
        .expect("file sqlite should open");
    scryer_infrastructure_datastore::migrations::replay_source_catalog_for_fresh_install(
        &pool, None, true,
    )
    .await
    .expect("fresh sqlite migrations should apply");
    (
        StoreDatastore::sqlite(pool, Arc::new(tokio::sync::Mutex::new(()))),
        dir,
    )
}

/// An isolated schema of the test database, dropped at the end.
struct Postgres {
    admin: sqlx::PgPool,
    pool: sqlx::PgPool,
    schema: String,
}

async fn postgres() -> Option<Postgres> {
    let Ok(url) = std::env::var("SCRYER_TEST_POSTGRES_URL") else {
        eprintln!("skipped: SCRYER_TEST_POSTGRES_URL must name an isolated test database");
        return None;
    };
    let admin = sqlx::PgPool::connect(&url)
        .await
        .expect("postgres test database should open");
    let schema = format!("catalog_local_facts_{}", uuid::Uuid::new_v4().simple());
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!("CREATE SCHEMA {schema}")))
        .execute(&admin)
        .await
        .expect("test schema should be created");
    let options: sqlx::postgres::PgConnectOptions =
        url.parse().expect("postgres test url should parse");
    let pool = sqlx::postgres::PgPoolOptions::new()
        .connect_with(options.options([("search_path", schema.as_str())]))
        .await
        .expect("schema pool should open");
    scryer_infrastructure_datastore::postgres::replay_source_catalog_for_fresh_install(&pool, None)
        .await
        .expect("fresh postgres migrations should apply");
    Some(Postgres {
        admin,
        pool,
        schema,
    })
}

impl Postgres {
    fn datastore(&self) -> StoreDatastore {
        StoreDatastore::Postgres {
            pool: self.pool.clone(),
        }
    }

    async fn drop_schema(self) {
        self.pool.close().await;
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "DROP SCHEMA {} CASCADE",
            self.schema
        )))
        .execute(&self.admin)
        .await
        .expect("test schema should be dropped");
    }
}

/// One `sqlite` and one `postgres` test per scenario.
macro_rules! on_both_engines {
    ($($scenario:ident),* $(,)?) => {
        $(
            mod $scenario {
                #[tokio::test]
                async fn sqlite() {
                    super::$scenario(super::sqlite().await).await;
                }

                #[tokio::test]
                async fn postgres() {
                    let Some(database) = super::postgres().await else {
                        return;
                    };
                    super::$scenario(database.datastore()).await;
                    database.drop_schema().await;
                }
            }
        )*
    };
}

on_both_engines!(
    telegram_compares_editions_and_episode_spans,
    telegram_compares_absolute_anime_ranges,
    forms_are_counted_over_the_three_facets,
    forms_follow_the_upstream_year_rule,
    form_counts_stop_at_the_cap_whatever_was_read,
    saturated_selection_prefers_better_year_and_keeps_homonymous_series,
    saturated_selection_ranks_missing_year_above_adjacent_and_prefers_imdb,
    derived_names_do_not_name_a_title,
    imdb_keys_follow_the_shared_identity_rule,
    legacy_imdb_ids_are_found_and_related,
    imdb_counts_stop_at_the_cap,
    anime_titles_read_from_what_they_hold,
    accepted_targets_are_listed_when_they_exist,
    episodes_match_by_number,
    possession_is_asserted_from_complete_reads,
    a_failed_read_fails_the_whole_batch,
    a_title_gone_from_under_its_form_fails_the_batch,
    statements_do_not_grow_with_the_batch,
    id_lists_split_across_statements_read_the_same_facts,
    every_read_uses_its_index,
    psc77d_release_pairs_use_catalog_ids_and_literal_priority,
    psc77d_unusable_bridges_keep_the_previous_outcome,
    psc77d_bridge_reads_are_batched,
    psc77d_unreadable_bridge_fails_the_batch,
    psc77d_standard_literal_season_blocks_translation,
    psc77d_translated_lookup_uses_episode_indexes,
    psc77d_only_episodic_offers_collect_translations,
);

/// The batch reads in one transaction: a title removed by another connection
/// between two of its reads is still read whole, with its files.
mod a_batch_reads_one_view_of_the_catalog {
    #[tokio::test]
    async fn sqlite() {
        let (datastore, _dir) = super::sqlite_file().await;
        super::a_batch_reads_one_view_of_the_catalog(datastore).await;
    }

    #[tokio::test]
    async fn postgres() {
        let Some(database) = super::postgres().await else {
            return;
        };
        super::a_batch_reads_one_view_of_the_catalog(database.datastore()).await;
        database.drop_schema().await;
    }
}

// --- fixtures -------------------------------------------------------------

async fn run(datastore: &StoreDatastore, sql: &str, args: Vec<SqlArg>) {
    SqlRuntime::execute_write(datastore, "catalog_local_facts_fixture", sql, args)
        .await
        .unwrap_or_else(|error| panic!("fixture statement failed: {error}\n{sql}"));
}

async fn root_for(datastore: &StoreDatastore, library_id: &str) -> String {
    SqlRuntime::fetch_optional(
        datastore.read_exec(),
        "SELECT id FROM library_roots WHERE library_id = {} LIMIT 1",
        &[SqlArg::Text(library_id.to_owned())],
    )
    .await
    .expect("library roots should read")
    .expect("a fresh install has a root for each default library")
    .text("id")
    .expect("root id")
}

fn fixture_title(id: &str, name: &str, facet: MediaFacet, year: Option<i32>) -> Title {
    Title {
        id: id.into(),
        library_id: scryer_domain::default_library_id_for_facet(&facet),
        name: name.into(),
        facet,
        monitored: true,
        tags: vec![],
        external_ids: vec![],
        root_folder_id: String::new(),
        created_by: None,
        created_at: Utc
            .timestamp_opt(1_800_000_000, 0)
            .single()
            .expect("fixed instant"),
        year,
        overview: None,
        poster_url: None,
        poster_source_url: None,
        background_url: None,
        background_source_url: None,
        sort_title: None,
        catalog_sort_key: String::new(),
        slug: None,
        imdb_id: None,
        runtime_minutes: None,
        popularity: None,
        canonical_tags: vec![],
        content_status: None,
        language: None,
        first_aired: None,
        network: None,
        studio: None,
        country: None,
        aliases: vec![],
        tagged_aliases: vec![],
        metadata_language: Some("eng".into()),
        metadata_fetched_at: None,
        min_availability: None,
        digital_release_date: None,
        automatic_naming: None,
        movie_release_dates: None,
        folder_path: None,
    }
}

/// A title written through the repository, with the external ids given.
async fn add_title_with_ids(
    datastore: &StoreDatastore,
    id: &str,
    name: &str,
    facet: MediaFacet,
    year: Option<i32>,
    external_ids: Vec<ExternalId>,
) {
    let mut title = fixture_title(id, name, facet, year);
    title.root_folder_id = root_for(datastore, &title.library_id).await;
    title.external_ids = external_ids;
    TitleRepository::create(&TitleStore::new(datastore.clone()), title)
        .await
        .expect("fixture title should be created");
}

pub(in crate::media) async fn add_title(
    datastore: &StoreDatastore,
    id: &str,
    name: &str,
    facet: MediaFacet,
    year: Option<i32>,
) {
    add_title_with_ids(datastore, id, name, facet, year, Vec::new()).await;
}

/// A title written through the repository with its own aliases.
async fn add_title_with_aliases(
    datastore: &StoreDatastore,
    id: &str,
    name: &str,
    facet: MediaFacet,
    aliases: &[&str],
) {
    let mut title = fixture_title(id, name, facet, None);
    title.root_folder_id = root_for(datastore, &title.library_id).await;
    title.aliases = aliases.iter().map(|alias| (*alias).to_owned()).collect();
    TitleRepository::create(&TitleStore::new(datastore.clone()), title)
        .await
        .expect("fixture title should be created");
}

/// The titles whose projection holds `name` as a derived alias.
async fn derived_holders(datastore: &StoreDatastore, name: &str) -> Vec<String> {
    SqlRuntime::fetch_all(
        datastore.read_exec(),
        "SELECT title_id FROM title_search_terms \
         WHERE match_term = {} AND term_kind = 'alias' AND CAST(derived AS INTEGER) = 1 \
         ORDER BY title_id",
        &[SqlArg::Text(form(name))],
    )
    .await
    .expect("derived aliases should read")
    .iter()
    .map(|row| row.text("title_id").expect("title id"))
    .collect()
}

/// An external id row written as stored, without the repository's
/// normalization. Each title gets its own library id, so titles may share a
/// value.
async fn add_external(
    datastore: &StoreDatastore,
    row: &str,
    title_id: &str,
    source: &str,
    kind: &str,
    value: &str,
) {
    run(
        datastore,
        "INSERT INTO title_external_ids (id, title_id, library_id, source, external_kind,
                                         external_id, external_key, created_at, updated_at)
         VALUES ({}, {}, {}, {}, {}, {}, {}, '2026-01-01T00:00:00Z',
                 '2026-01-01T00:00:00Z')",
        vec![
            SqlArg::Text(row.to_owned()),
            SqlArg::Text(title_id.to_owned()),
            SqlArg::Text(format!("library-of-{title_id}")),
            SqlArg::Text(source.to_owned()),
            SqlArg::Text(kind.to_owned()),
            SqlArg::Text(value.to_owned()),
            SqlArg::Text(format!("{source}:{row}")),
        ],
    )
    .await;
}

async fn add_imdb(datastore: &StoreDatastore, row: &str, title_id: &str, kind: &str, value: &str) {
    add_external(datastore, row, title_id, "imdb", kind, value).await;
}

/// The legacy `titles.imdb_id` column, as an older install left it.
async fn set_legacy_imdb(datastore: &StoreDatastore, title_id: &str, value: &str) {
    run(
        datastore,
        "UPDATE titles SET imdb_id = {} WHERE id = {}",
        vec![
            SqlArg::Text(value.to_owned()),
            SqlArg::Text(title_id.to_owned()),
        ],
    )
    .await;
}

pub(in crate::media) async fn add_episode(
    datastore: &StoreDatastore,
    id: &str,
    title_id: &str,
    season: &str,
    episode: &str,
) {
    run(
        datastore,
        "INSERT INTO episodes (id, title_id, episode_type, season_number, episode_number,
                               created_at)
         VALUES ({}, {}, 'standard', {}, {}, '2026-01-01T00:00:00Z')",
        vec![
            SqlArg::Text(id.to_owned()),
            SqlArg::Text(title_id.to_owned()),
            SqlArg::Text(season.to_owned()),
            SqlArg::Text(episode.to_owned()),
        ],
    )
    .await;
}

pub(in crate::media) async fn add_file(
    datastore: &StoreDatastore,
    id: &str,
    title_id: &str,
    width: Option<i64>,
    height: Option<i64>,
) {
    run(
        datastore,
        "INSERT INTO media_files (id, title_id, file_path, size_bytes, scan_status, created_at,
                                  video_width, video_height)
         VALUES ({}, {}, {}, 100, 'scanned', '2026-01-01T00:00:00Z', {}, {})",
        vec![
            SqlArg::Text(id.to_owned()),
            SqlArg::Text(title_id.to_owned()),
            SqlArg::Text(format!("/synthetic/{id}.mkv")),
            SqlArg::OptI64(width),
            SqlArg::OptI64(height),
        ],
    )
    .await;
}

async fn link_file(datastore: &StoreDatastore, file_id: &str, episode_id: &str) {
    run(
        datastore,
        "INSERT INTO file_episode_map (file_id, episode_id) VALUES ({}, {})",
        vec![
            SqlArg::Text(file_id.to_owned()),
            SqlArg::Text(episode_id.to_owned()),
        ],
    )
    .await;
}

// --- requests and reading -------------------------------------------------

fn form(name: &str) -> String {
    title_lookup_form(name)
}

fn film<'a>(form: &'a str, year: Option<i64>, tvg_id: Option<&'a str>) -> CompareOffer<'a> {
    CompareOffer {
        kind: OfferKind::Movie,
        title_normalized: form,
        year,
        season_number: None,
        episode_number: None,
        tvg_id,
        resolution: None,
    }
}

fn episode<'a>(
    form: &'a str,
    season: i64,
    number: i64,
    tvg_id: Option<&'a str>,
) -> CompareOffer<'a> {
    CompareOffer {
        kind: OfferKind::Episode,
        title_normalized: form,
        year: None,
        season_number: Some(season),
        episode_number: Some(number),
        tvg_id,
        resolution: None,
    }
}

fn plain(offer: CompareOffer<'_>) -> LocalFactsRequest<'_> {
    LocalFactsRequest {
        offer,
        accepted: None,
    }
}

fn accepted<'a>(
    offer: CompareOffer<'a>,
    title_id: &'a str,
    episode_id: Option<&'a str>,
) -> LocalFactsRequest<'a> {
    LocalFactsRequest {
        offer,
        accepted: Some(AcceptedTarget {
            title_id,
            episode_id,
        }),
    }
}

async fn collect(
    datastore: &StoreDatastore,
    requests: &[LocalFactsRequest<'_>],
) -> Vec<LocalFacts> {
    let facts = CatalogLocalFactsStore::new(datastore.clone())
        .collect(requests)
        .await
        .expect("the local facts should read");
    assert_eq!(facts.len(), requests.len(), "one facts entry per offer");
    facts
}

fn ids(facts: &LocalFacts) -> Vec<&str> {
    facts
        .titles()
        .iter()
        .map(|title| title.title_id.as_str())
        .collect()
}

fn title<'f>(facts: &'f LocalFacts, id: &str) -> &'f LocalTitle {
    facts
        .titles()
        .iter()
        .find(|title| title.title_id == id)
        .unwrap_or_else(|| panic!("{id} should be listed in {facts:#?}"))
}

fn episode_ids(title: &LocalTitle) -> Vec<&str> {
    title
        .episodes
        .iter()
        .map(|episode| episode.episode_id.as_str())
        .collect()
}

// --- scenarios ------------------------------------------------------------

async fn telegram_compares_editions_and_episode_spans(db: StoreDatastore) {
    use scryer_application::telegram::{COMPLETE, ComparisonInput, Edition, FileRelease};

    tokio::time::timeout(std::time::Duration::from_secs(90), async {
        add_title(&db, "orbit", "Orbit", MediaFacet::Movie, Some(2024)).await;
        add_file(&db, "standard", "orbit", Some(1280), Some(720)).await;
        add_file(&db, "other", "orbit", Some(3840), Some(2160)).await;
        run(
            &db,
            "UPDATE media_files SET edition = 'Extended' WHERE id = 'other'",
            vec![],
        )
        .await;
        add_title(&db, "signal", "Signal Fire", MediaFacet::Series, None).await;
        add_episode(&db, "one", "signal", "1", "1").await;
        add_episode(&db, "two", "signal", "1", "2").await;
        add_file(&db, "episode", "signal", Some(1920), Some(1080)).await;
        link_file(&db, "episode", "one").await;

        let input = |name: &str, episodes: Vec<u32>| {
            let episodic = !episodes.is_empty();
            ComparisonInput::new(
                FileRelease {
                    title: if episodic { "Signal Fire" } else { "Orbit" }.into(),
                    title_candidates: vec![],
                    year: (!episodic).then_some(2024),
                    season: episodic.then_some(1),
                    episode: episodes.first().copied(),
                    resolution: Some("1080p".into()),
                    language: None,
                    audio: None,
                    identification_source: None,
                    episodes,
                    absolute_range: false,
                    episodic,
                    accepted: true,
                    edition: Edition::of(None, name),
                },
                COMPLETE.into(),
            )
        };
        let standard = input("Orbit.mkv", vec![]);
        let extended = input("Orbit.2024.Extended.mkv", vec![]);
        let uncut = input("Orbit.2024.Sem.Censura.mp4", vec![]);
        let span = input("Signal.Fire.S01E01E02.mkv", vec![1, 2]);
        let mut requests = vec![];
        let mut editions = vec![];
        for item in [&standard, &extended, &uncut, &span] {
            for offer in item.offers() {
                requests.push(plain(offer));
                editions.push(item.edition());
            }
        }
        let store = CatalogLocalFactsStore::new(db.clone());
        let facts = store
            .collect_telegram(&requests, &editions, &[])
            .await
            .unwrap();
        assert_eq!(standard.decide(&facts[..1]).unwrap().situation, "BETTER");
        let mut candidates = facts[0].titles().to_vec();
        let mut rival = candidates[0].clone();
        rival.title_id = "rival".into();
        candidates.push(rival);
        let ambiguous = LocalFacts::new(candidates, 2, 0).unwrap();
        let review = standard.decide(&[ambiguous]).unwrap();
        assert_eq!(review.situation, "AMBIGUOUS");
        assert_eq!(review.reason, refusal::COMPARE_AMBIGUOUS);
        assert!(review.title_id.is_none());
        assert_eq!(extended.decide(&facts[1..2]).unwrap().situation, "OWNED");
        assert_eq!(uncut.decide(&facts[2..3]).unwrap().situation, "MISSING");
        let result = span.decide(&facts[3..]).unwrap();
        assert_eq!(result.situation, "MISSING");
        assert_eq!(result.title_id.as_deref(), Some("signal"));
        assert_eq!(result.episode_ids, ["one", "two"]);

        let disabled = store
            .collect_telegram(&requests[..1], &[Edition::Standard], &[MediaFacet::Movie])
            .await
            .unwrap();
        assert_eq!(standard.decide(&disabled).unwrap().situation, "UNKNOWN");
        // Ordinary catalog offers still consider every edition.
        let ordinary = collect(&db, &requests[..1]).await;
        assert_eq!(standard.decide(&ordinary).unwrap().situation, "OWNED");
    })
    .await
    .unwrap();
}

async fn telegram_compares_absolute_anime_ranges(db: StoreDatastore) {
    use scryer_application::telegram::{COMPLETE, ComparisonInput, Edition, FileRelease};
    tokio::time::timeout(std::time::Duration::from_secs(90), async {
        add_title(&db, "anime", "Quiet Meridian", MediaFacet::Anime, None).await;
        add_episode(&db, "first", "anime", "1", "1").await;
        add_episode(&db, "second", "anime", "1", "2").await;
        add_episode(&db, "third", "anime", "2", "1").await;
        run(
            &db,
            "UPDATE episodes SET absolute_number = CASE id
             WHEN 'first' THEN '001' WHEN 'second' THEN '002' ELSE '003' END
             WHERE title_id = 'anime'",
            vec![],
        )
        .await;
        add_file(&db, "held", "anime", Some(1920), Some(1080)).await;
        link_file(&db, "held", "first").await;
        link_file(&db, "held", "second").await;
        let input = ComparisonInput::new(
            FileRelease {
                title: "Quiet Meridian".into(),
                title_candidates: vec![],
                year: None,
                season: None,
                episode: Some(1),
                resolution: None,
                language: None,
                audio: None,
                identification_source: None,
                episodes: vec![1, 2, 3],
                absolute_range: true,
                edition: Edition::Standard,
                episodic: true,
                accepted: true,
            },
            COMPLETE.into(),
        );
        let requests = input.offers().into_iter().map(plain).collect::<Vec<_>>();
        let store = CatalogLocalFactsStore::new(db.clone());
        let facts = store
            .collect_telegram(&requests, &[Edition::Standard; 3], &[])
            .await
            .unwrap();
        let result = input.decide(&facts).unwrap();
        assert_eq!(result.episode_ids, ["first", "second", "third"]);
        assert_eq!(result.situation, "MISSING");
        // Never fill a gap on the contiguous scale from a raw TVDB number.
        run(
            &db,
            "UPDATE episodes SET contiguous_absolute_number = 1 WHERE id = 'first'",
            vec![],
        )
        .await;
        let facts = store
            .collect_telegram(&requests, &[Edition::Standard; 3], &[])
            .await
            .unwrap();
        assert_eq!(input.decide(&facts).unwrap().situation, "UNKNOWN");
    })
    .await
    .unwrap();
}

async fn forms_are_counted_over_the_three_facets(datastore: StoreDatastore) {
    add_title(
        &datastore,
        "movie-quiet",
        "Quiet Harbor",
        MediaFacet::Movie,
        None,
    )
    .await;
    add_title(
        &datastore,
        "movie-amber",
        "Amber Road",
        MediaFacet::Movie,
        Some(2001),
    )
    .await;
    add_title(
        &datastore,
        "series-amber",
        "Amber Road",
        MediaFacet::Series,
        Some(2003),
    )
    .await;
    add_title(
        &datastore,
        "anime-amber",
        "Amber Road",
        MediaFacet::Anime,
        None,
    )
    .await;
    add_title(
        &datastore,
        "movie-north",
        "Amber Road North",
        MediaFacet::Movie,
        None,
    )
    .await;
    let quiet = form("Quiet Harbor");
    let amber = form("Amber Road");
    let word = form("Amber");

    let facts = collect(
        &datastore,
        &[
            plain(film(&quiet, None, None)),
            plain(film(&amber, Some(2001), None)),
            plain(film(&word, None, None)),
        ],
    )
    .await;

    // One title under the form.
    assert_eq!(facts[0].titles_under_form(), 1);
    assert_eq!(facts[0].titles_with_imdb(), 0);
    assert_eq!(
        facts[0].titles(),
        [LocalTitle {
            title_id: "movie-quiet".into(),
            facet: MediaFacet::Movie,
            kind: LocalTitleKind::Movie,
            under_form: true,
            imdb: ImdbRelation::Absent,
            year: None,
            possession: Possession::NoLinkedFile,
            episodes: Vec::new(),
        }]
    );

    // The same form in three facets sums.
    assert_eq!(facts[1].titles_under_form(), 3);
    assert_eq!(
        ids(&facts[1]),
        ["anime-amber", "movie-amber", "series-amber"]
    );
    let film_title = title(&facts[1], "movie-amber");
    assert_eq!(film_title.kind, LocalTitleKind::Movie);
    assert_eq!(film_title.year, Some(2001));
    let series = title(&facts[1], "series-amber");
    assert_eq!(series.facet, MediaFacet::Series);
    assert_eq!(series.kind, LocalTitleKind::Series);
    assert_eq!(series.year, Some(2003));
    assert_eq!(series.possession, Possession::Unknown);
    // An anime title with nothing saying what it is reads as a film whose
    // possession is not known.
    let anime = title(&facts[1], "anime-amber");
    assert_eq!(anime.facet, MediaFacet::Anime);
    assert_eq!(anime.kind, LocalTitleKind::Movie);
    assert_eq!(anime.possession, Possession::Unknown);
    assert!(facts[1].titles().iter().all(|title| title.under_form));

    // A word of a longer name is not a name.
    assert_eq!(facts[2].titles_under_form(), 0);
    assert!(facts[2].titles().is_empty());
}

/// The projection derives names a title does not hold: the name without its
/// trailing aside, and scene names from the reference bundle, some of them
/// naming one season. None of them names the title for an offer; the title's
/// own aliases still do.
async fn derived_names_do_not_name_a_title(datastore: StoreDatastore) {
    // One title derives "Quarry Office"; two derive "Foo", which neither holds.
    add_title(
        &datastore,
        "series-quarry",
        "Quarry Office (US)",
        MediaFacet::Series,
        None,
    )
    .await;
    add_title(
        &datastore,
        "series-foo-us",
        "Foo (US)",
        MediaFacet::Series,
        None,
    )
    .await;
    add_title(
        &datastore,
        "series-foo-uk",
        "Foo (UK)",
        MediaFacet::Series,
        None,
    )
    .await;
    // A scene name the series gives only for its second season.
    run(
        &datastore,
        "INSERT INTO scene_numbering_names (tvdb_id, ordinal, name, scene_season) \
         VALUES ({}, {}, {}, {})",
        vec![
            SqlArg::I64(990_001),
            SqlArg::I32(0),
            SqlArg::Text("Harbor Lights Reborn".to_owned()),
            SqlArg::OptI32(Some(2)),
        ],
    )
    .await;
    add_title_with_ids(
        &datastore,
        "series-harbor",
        "Harbor Lights",
        MediaFacet::Series,
        None,
        vec![ExternalId {
            source: "tvdb".into(),
            kind: None,
            value: "990001".into(),
        }],
    )
    .await;
    add_episode(&datastore, "harbor-s01e01", "series-harbor", "1", "1").await;
    add_title_with_aliases(
        &datastore,
        "series-cove",
        "Silver Cove",
        MediaFacet::Series,
        &["Cove of Silver"],
    )
    .await;
    // The projection did derive them.
    assert_eq!(
        derived_holders(&datastore, "Quarry Office").await,
        ["series-quarry"]
    );
    assert_eq!(
        derived_holders(&datastore, "Foo").await,
        ["series-foo-uk", "series-foo-us"]
    );
    assert_eq!(
        derived_holders(&datastore, "Harbor Lights Reborn").await,
        ["series-harbor"]
    );
    let quarry = form("Quarry Office");
    let foo = form("Foo");
    let reborn = form("Harbor Lights Reborn");
    let cove = form("Cove of Silver");

    let facts = collect(
        &datastore,
        &[
            plain(episode(&quarry, 1, 1, None)),
            plain(episode(&foo, 1, 1, None)),
            plain(episode(&reborn, 1, 1, None)),
            plain(episode(&cove, 1, 1, None)),
        ],
    )
    .await;

    for (index, derived) in ["Quarry Office", "Foo", "Harbor Lights Reborn"]
        .iter()
        .enumerate()
    {
        assert_eq!(
            facts[index].titles_under_form(),
            0,
            "the derived name {derived} names no title: {:#?}",
            facts[index]
        );
        assert!(facts[index].titles().is_empty(), "{derived}");
    }
    // The title's own alias still names it.
    assert_eq!(facts[3].titles_under_form(), 1);
    assert_eq!(ids(&facts[3]), ["series-cove"]);
}

async fn forms_follow_the_upstream_year_rule(datastore: StoreDatastore) {
    // Stored as `tide chart` of 2023: the name ends in the title's year.
    add_title(
        &datastore,
        "movie-tide-2023",
        "Tide Chart 2023",
        MediaFacet::Movie,
        Some(2023),
    )
    .await;
    // Stored as `tide chart` of 1990.
    add_title(
        &datastore,
        "movie-tide-1990",
        "Tide Chart",
        MediaFacet::Movie,
        Some(1990),
    )
    .await;
    // Stored as `tide chart` of 2023 too, but its name never carried the
    // year: the projection cut nothing from it.
    add_title(
        &datastore,
        "movie-tide-short",
        "Tide Chart",
        MediaFacet::Movie,
        Some(2023),
    )
    .await;
    // A series of 2001 whose name is only the shorter one.
    add_title(
        &datastore,
        "series-meridian",
        "Meridian",
        MediaFacet::Series,
        Some(2001),
    )
    .await;
    add_episode(&datastore, "ep-meridian", "series-meridian", "1", "1").await;
    // The number is part of the name: stored whole, of 2017.
    add_title(
        &datastore,
        "movie-tower-2049",
        "Signal Tower 2049",
        MediaFacet::Movie,
        Some(2017),
    )
    .await;
    add_title(
        &datastore,
        "movie-tower",
        "Signal Tower",
        MediaFacet::Movie,
        Some(1982),
    )
    .await;
    // As the offer writes them: the bare year stays in the form, the year in
    // parentheses is cut into the offer's year.
    let bare = form("Tide Chart 2023");
    let parenthesized = form("Tide Chart");
    let tower = form("Signal Tower 2049");
    let meridian = form("Meridian 2001");

    let facts = collect(
        &datastore,
        &[
            plain(film(&bare, None, None)),
            plain(film(&parenthesized, Some(2023), None)),
            plain(film(&tower, None, None)),
            plain(episode(&meridian, 1, 1, None)),
        ],
    )
    .await;

    // The form without its year, under that year, only for a name the year
    // was cut from: the shorter name of the same year is not found.
    assert_eq!(facts[0].titles_under_form(), 1);
    assert_eq!(ids(&facts[0]), ["movie-tide-2023"]);
    // The form whole, under any year: the year is the comparison's to weigh.
    assert_eq!(facts[1].titles_under_form(), 3);
    assert_eq!(
        ids(&facts[1]),
        ["movie-tide-1990", "movie-tide-2023", "movie-tide-short"]
    );
    // A number that is part of the name is found whole, and does not find
    // the title of the shorter name.
    assert_eq!(facts[2].titles_under_form(), 1);
    assert_eq!(ids(&facts[2]), ["movie-tower-2049"]);
    // A year in an episode offer's name does not find the series of that
    // year whose name never carried it.
    assert_eq!(facts[3].titles_under_form(), 0);
    assert!(facts[3].titles().is_empty());
}

async fn form_counts_stop_at_the_cap_whatever_was_read(datastore: StoreDatastore) {
    // Six titles over the three facets reach the cap by the sum.
    for (index, facet) in [
        MediaFacet::Movie,
        MediaFacet::Movie,
        MediaFacet::Series,
        MediaFacet::Series,
        MediaFacet::Anime,
        MediaFacet::Anime,
    ]
    .into_iter()
    .enumerate()
    {
        let id = format!("granite-{index}");
        add_title(&datastore, &id, "Granite Hollow", facet, None).await;
    }
    // Seven titles count as six.
    for index in 0..7 {
        let id = format!("silver-{index}");
        add_title(&datastore, &id, "Silver Gate", MediaFacet::Movie, None).await;
    }
    // Five titles are all brought.
    for index in 0..5 {
        let id = format!("copper-{index}");
        add_title(&datastore, &id, "Copper Lane", MediaFacet::Movie, None).await;
    }
    // Five titles under the whole form, and one of the year under the
    // shorter name, which the year was never cut from: not a sixth.
    for index in 0..5 {
        let id = format!("basalt-{index}");
        add_title(
            &datastore,
            &id,
            "Basalt Point 2004",
            MediaFacet::Movie,
            None,
        )
        .await;
    }
    add_title(
        &datastore,
        "basalt-short",
        "Basalt Point",
        MediaFacet::Movie,
        Some(2004),
    )
    .await;
    let granite = form("Granite Hollow");
    let silver = form("Silver Gate");
    let copper = form("Copper Lane");
    let basalt = form("Basalt Point 2004");

    let facts = collect(
        &datastore,
        &[
            plain(film(&granite, None, None)),
            plain(film(&silver, None, None)),
            plain(film(&copper, None, None)),
            plain(film(&basalt, None, None)),
        ],
    )
    .await;

    // At the cap the count stops at six and candidate selection keeps only the
    // eligible titles for the film offer (movies and unknown-shape anime, not
    // the two series).
    assert_eq!(facts[0].titles_under_form(), 6);
    assert_eq!(
        ids(&facts[0]),
        ["granite-0", "granite-1", "granite-4", "granite-5"]
    );
    assert_eq!(facts[1].titles_under_form(), 6);
    assert_eq!(
        ids(&facts[1]),
        [
            "silver-0", "silver-1", "silver-2", "silver-3", "silver-4", "silver-5"
        ]
    );
    assert_eq!(facts[2].titles_under_form(), 5);
    assert_eq!(
        ids(&facts[2]),
        ["copper-0", "copper-1", "copper-2", "copper-3", "copper-4"]
    );
    assert!(facts[2].titles().iter().all(|title| title.under_form));
    assert_eq!(facts[3].titles_under_form(), 5);
    assert_eq!(
        ids(&facts[3]),
        ["basalt-0", "basalt-1", "basalt-2", "basalt-3", "basalt-4"]
    );
}

async fn saturated_selection_prefers_better_year_and_keeps_homonymous_series(
    datastore: StoreDatastore,
) {
    // Seven homonymous films: first six by ID are 2020, seventh (`g`) is 2021.
    for id in [
        "cobalt-a", "cobalt-b", "cobalt-c", "cobalt-d", "cobalt-e", "cobalt-f",
    ] {
        add_title(&datastore, id, "Cobalt Sky", MediaFacet::Movie, Some(2020)).await;
    }
    add_title(
        &datastore,
        "cobalt-g",
        "Cobalt Sky",
        MediaFacet::Movie,
        Some(2021),
    )
    .await;

    // Six out-of-range films (2010) plus one 2021 film in 7th ID position.
    for id in [
        "ochre-a", "ochre-b", "ochre-c", "ochre-d", "ochre-e", "ochre-f",
    ] {
        add_title(&datastore, id, "Ochre Ridge", MediaFacet::Movie, Some(2010)).await;
    }
    add_title(
        &datastore,
        "ochre-g",
        "Ochre Ridge",
        MediaFacet::Movie,
        Some(2021),
    )
    .await;

    // Six homonymous films plus one homonymous series with S01E01.
    for index in 0..6 {
        let id = format!("quartz-{index}");
        add_title(&datastore, &id, "Quartz Bay", MediaFacet::Movie, Some(2015)).await;
    }
    add_title(
        &datastore,
        "quartz-series",
        "Quartz Bay",
        MediaFacet::Series,
        Some(2015),
    )
    .await;
    add_episode(&datastore, "quartz-ep-1", "quartz-series", "1", "1").await;

    let cobalt = form("Cobalt Sky");
    let ochre = form("Ochre Ridge");
    let quartz = form("Quartz Bay");

    let facts = collect(
        &datastore,
        &[
            plain(film(&cobalt, Some(2021), None)),
            plain(film(&ochre, Some(2021), None)),
            plain(episode(&quartz, 1, 1, None)),
            plain(film(&ochre, Some(2000), None)),
        ],
    )
    .await;

    // Exact-year 7th title beats the 6th adjacent-year title; tie-break by ID.
    assert_eq!(facts[0].titles_under_form(), 6);
    assert_eq!(
        ids(&facts[0]),
        [
            "cobalt-a", "cobalt-b", "cobalt-c", "cobalt-d", "cobalt-e", "cobalt-g"
        ]
    );
    // Out-of-range titles (2010) are excluded before the cap, leaving `ochre-g`.
    assert_eq!(facts[1].titles_under_form(), 6);
    assert_eq!(ids(&facts[1]), ["ochre-g"]);
    // Six homonymous films do not hide the homonymous series and its episode.
    assert_eq!(facts[2].titles_under_form(), 6);
    assert_eq!(ids(&facts[2]), ["quartz-series"]);
    assert_eq!(title(&facts[2], "quartz-series").episodes.len(), 1);
    assert_eq!(
        title(&facts[2], "quartz-series").episodes[0].episode_id,
        "quartz-ep-1"
    );
    // When every title is out of year range, no candidate survives.
    assert_eq!(facts[3].titles_under_form(), 6);
    assert!(facts[3].titles().is_empty());
}

async fn saturated_selection_ranks_missing_year_above_adjacent_and_prefers_imdb(
    datastore: StoreDatastore,
) {
    // Point A: 6 adjacent-year homonyms (2020) and a 7th without a year (`g`).
    for id in ["peak-a", "peak-b", "peak-c", "peak-d", "peak-e", "peak-f"] {
        add_title(&datastore, id, "Amber Peak", MediaFacet::Movie, Some(2020)).await;
    }
    add_title(&datastore, "peak-g", "Amber Peak", MediaFacet::Movie, None).await;

    // Point E: 6 homonyms with different IMDb ids and a 7th without an IMDb id.
    for (index, id) in [
        "slate-a", "slate-b", "slate-c", "slate-d", "slate-e", "slate-f",
    ]
    .into_iter()
    .enumerate()
    {
        add_title_with_ids(
            &datastore,
            id,
            "Slate Harbor",
            MediaFacet::Movie,
            Some(2021),
            vec![ExternalId {
                source: "imdb".into(),
                kind: None,
                value: format!("tt999000{index}"),
            }],
        )
        .await;
    }
    add_title(
        &datastore,
        "slate-g",
        "Slate Harbor",
        MediaFacet::Movie,
        Some(2021),
    )
    .await;

    let peak = form("Amber Peak");
    let slate = form("Slate Harbor");
    let peak_offer = film(&peak, Some(2021), None);
    let slate_offer = film(&slate, Some(2021), Some("tt0000101"));

    let facts = collect(&datastore, &[plain(peak_offer), plain(slate_offer)]).await;

    // Point A: `peak-g` (missing year, score 85) ranks ahead of the adjacent-year
    // films (score 80) and appears first among the five candidates.
    assert_eq!(facts[0].titles_under_form(), 6);
    assert!(
        ids(&facts[0]).contains(&"peak-g"),
        "missing-year 7th title must be selected ahead of 6th adjacent-year title: {:?}",
        ids(&facts[0])
    );
    let peak_outcome = compare(&peak_offer, &facts[0], None, &CATALOG_COMPARE_V3);
    assert_eq!(peak_outcome.verdict, MatchVerdict::Uncertain);
    assert_eq!(
        peak_outcome.reason_code,
        Some(refusal::COMPARE_TOO_MANY_CANDIDATES)
    );
    let peak_candidate_ids: Vec<&str> = peak_outcome
        .candidates
        .iter()
        .map(|candidate| candidate.title_id.as_str())
        .collect();
    assert_eq!(
        peak_candidate_ids,
        ["peak-g", "peak-a", "peak-b", "peak-c", "peak-d"]
    );

    // Point E: `slate-g` (no IMDb) ranks ahead of the 6 conflicting-IMDb films,
    // so the offer does not collapse to NotInCatalog.
    assert_eq!(facts[1].titles_under_form(), 6);
    assert!(
        ids(&facts[1]).contains(&"slate-g"),
        "title without IMDb must be selected ahead of conflicting-IMDb homonyms: {:?}",
        ids(&facts[1])
    );
    let slate_outcome = compare(&slate_offer, &facts[1], None, &CATALOG_COMPARE_V3);
    assert_eq!(slate_outcome.verdict, MatchVerdict::Uncertain);
    assert_eq!(
        slate_outcome.reason_code,
        Some(refusal::COMPARE_TOO_MANY_CANDIDATES)
    );
    assert!(slate_outcome.in_review);
    assert_eq!(
        slate_outcome
            .candidates
            .iter()
            .map(|candidate| candidate.title_id.as_str())
            .collect::<Vec<_>>(),
        ["slate-g"]
    );

    // Point E (same IMDb beats absent IMDb): adding an 8th title with the offer's
    // IMDb puts it first ahead of `slate-g`.
    add_title_with_ids(
        &datastore,
        "slate-h",
        "Slate Harbor",
        MediaFacet::Movie,
        Some(2020),
        vec![ExternalId {
            source: "imdb".into(),
            kind: None,
            value: "tt0000101".into(),
        }],
    )
    .await;
    let with_same = collect(&datastore, &[plain(slate_offer)]).await;
    let same_outcome = compare(&slate_offer, &with_same[0], None, &CATALOG_COMPARE_V3);
    assert_eq!(
        same_outcome
            .candidates
            .iter()
            .map(|candidate| candidate.title_id.as_str())
            .collect::<Vec<_>>(),
        ["slate-h", "slate-g"]
    );
}

async fn imdb_keys_follow_the_shared_identity_rule(datastore: StoreDatastore) {
    // The id with its prefix in another case and the bare digits.
    add_title(
        &datastore,
        "movie-prefixed",
        "Lantern Field",
        MediaFacet::Movie,
        None,
    )
    .await;
    add_imdb(&datastore, "x-prefixed", "movie-prefixed", "", "TT0000101").await;
    add_title(
        &datastore,
        "movie-bare",
        "Lantern Meadow",
        MediaFacet::Movie,
        None,
    )
    .await;
    add_imdb(&datastore, "x-bare", "movie-bare", "", "0000101").await;
    // Written through the repository, which stores the source lowercased.
    add_title_with_ids(
        &datastore,
        "movie-api",
        "Cedar Point",
        MediaFacet::Movie,
        Some(1990),
        vec![ExternalId {
            source: "IMDb".into(),
            kind: None,
            value: "tt0000202".into(),
        }],
    )
    .await;
    // A trailing space is another value; only spaces is no value.
    add_title(
        &datastore,
        "movie-spaced",
        "Spaced Out",
        MediaFacet::Movie,
        None,
    )
    .await;
    add_imdb(&datastore, "x-spaced", "movie-spaced", "", "tt0000303 ").await;
    add_title(
        &datastore,
        "movie-blank",
        "Blank Slate",
        MediaFacet::Movie,
        None,
    )
    .await;
    add_imdb(&datastore, "x-blank", "movie-blank", "", "   ").await;
    // A series carries the id of a film mapped to it: not its own.
    add_title(
        &datastore,
        "series-mapped",
        "Mapped Show",
        MediaFacet::Series,
        None,
    )
    .await;
    add_imdb(
        &datastore,
        "x-mapped",
        "series-mapped",
        "movie",
        "tt0000404",
    )
    .await;
    // An anime title's own id.
    add_title(
        &datastore,
        "anime-own",
        "Own Anime",
        MediaFacet::Anime,
        None,
    )
    .await;
    add_imdb(&datastore, "x-own", "anime-own", "", "tt0000505").await;

    let nothing = form("Nothing Like It");
    let cedar = form("Cedar Point");
    let spaced = form("Spaced Out");
    let blank = form("Blank Slate");
    let mapped = form("Mapped Show");
    let facts = collect(
        &datastore,
        &[
            plain(film(&nothing, None, Some("tt0000101"))),
            plain(film(&cedar, Some(1990), Some("tt0000202"))),
            plain(film(&spaced, None, Some("tt0000303"))),
            plain(film(&blank, None, Some("tt0000909"))),
            plain(film(&mapped, None, Some("tt0000404"))),
            plain(film(&nothing, None, Some("tt0000505"))),
            plain(episode(&cedar, 1, 1, Some("tt0000202"))),
        ],
    )
    .await;

    // Both spellings are the offer's id.
    assert_eq!(facts[0].titles_with_imdb(), 2);
    assert_eq!(facts[0].titles_under_form(), 0);
    assert_eq!(ids(&facts[0]), ["movie-bare", "movie-prefixed"]);
    assert!(
        facts[0]
            .titles()
            .iter()
            .all(|title| title.imdb == ImdbRelation::Same && !title.under_form)
    );

    // Found by the form and by the id: one entry with both facts.
    assert_eq!(facts[1].titles_under_form(), 1);
    assert_eq!(facts[1].titles_with_imdb(), 1);
    assert_eq!(ids(&facts[1]), ["movie-api"]);
    let both = title(&facts[1], "movie-api");
    assert!(both.under_form);
    assert_eq!(both.imdb, ImdbRelation::Same);

    // A stored value with a space does not match.
    assert_eq!(facts[2].titles_with_imdb(), 0);
    assert_eq!(
        title(&facts[2], "movie-spaced").imdb,
        ImdbRelation::Different
    );

    // A value of only spaces is no id.
    assert_eq!(facts[3].titles_with_imdb(), 0);
    assert_eq!(title(&facts[3], "movie-blank").imdb, ImdbRelation::Absent);

    // The mapped film's id does not find the series nor relate to it.
    assert_eq!(facts[4].titles_with_imdb(), 0);
    assert_eq!(ids(&facts[4]), ["series-mapped"]);
    assert_eq!(title(&facts[4], "series-mapped").imdb, ImdbRelation::Absent);

    // An anime title holds its own id.
    assert_eq!(facts[5].titles_with_imdb(), 1);
    assert_eq!(ids(&facts[5]), ["anime-own"]);

    // An episode offer reads no IMDb id, even one a title holds.
    assert_eq!(facts[6].titles_with_imdb(), 0);
    assert_eq!(facts[6].titles_under_form(), 1);
    assert_eq!(title(&facts[6], "movie-api").imdb, ImdbRelation::Absent);
}

async fn legacy_imdb_ids_are_found_and_related(datastore: StoreDatastore) {
    // Only in the legacy column.
    add_title(
        &datastore,
        "movie-legacy",
        "Old Lantern",
        MediaFacet::Movie,
        None,
    )
    .await;
    set_legacy_imdb(&datastore, "movie-legacy", "TT0000111").await;
    // In both, with the same value: one title.
    add_title(
        &datastore,
        "movie-both",
        "Twin Lantern",
        MediaFacet::Movie,
        None,
    )
    .await;
    set_legacy_imdb(&datastore, "movie-both", "tt0000111").await;
    add_imdb(&datastore, "x-both", "movie-both", "", "tt0000111").await;
    // A series' own id in the legacy column.
    add_title(
        &datastore,
        "series-legacy",
        "Old Signal",
        MediaFacet::Series,
        None,
    )
    .await;
    set_legacy_imdb(&datastore, "series-legacy", "0000111").await;
    // A trailing space is another value.
    add_title(
        &datastore,
        "movie-legacy-spaced",
        "Spaced Lantern",
        MediaFacet::Movie,
        None,
    )
    .await;
    set_legacy_imdb(&datastore, "movie-legacy-spaced", "tt0000222 ").await;
    // Another id in the legacy column and the offer's in the projection.
    add_title(
        &datastore,
        "movie-mixed",
        "Mixed Lantern",
        MediaFacet::Movie,
        None,
    )
    .await;
    set_legacy_imdb(&datastore, "movie-mixed", "tt0000999").await;
    add_imdb(&datastore, "x-mixed", "movie-mixed", "", "tt0000333").await;
    let nothing = form("Nothing Like It");
    let spaced = form("Spaced Lantern");
    let mixed = form("Mixed Lantern");

    let facts = collect(
        &datastore,
        &[
            plain(film(&nothing, None, Some("tt0000111"))),
            plain(film(&spaced, None, Some("tt0000222"))),
            plain(film(&mixed, None, Some("tt0000333"))),
        ],
    )
    .await;

    // Found by either column, each title once.
    assert_eq!(facts[0].titles_with_imdb(), 3);
    assert_eq!(
        ids(&facts[0]),
        ["movie-both", "movie-legacy", "series-legacy"]
    );
    assert!(
        facts[0]
            .titles()
            .iter()
            .all(|title| title.imdb == ImdbRelation::Same)
    );
    // Not found, and related as another id.
    assert_eq!(facts[1].titles_with_imdb(), 0);
    assert_eq!(
        title(&facts[1], "movie-legacy-spaced").imdb,
        ImdbRelation::Different
    );
    // One of the title's ids is the offer's.
    assert_eq!(facts[2].titles_with_imdb(), 1);
    assert_eq!(title(&facts[2], "movie-mixed").imdb, ImdbRelation::Same);
}

async fn imdb_counts_stop_at_the_cap(datastore: StoreDatastore) {
    // Six titles hold one id, a film whatever the kind of the row.
    for (index, (facet, kind)) in [
        (MediaFacet::Movie, ""),
        (MediaFacet::Movie, "movie"),
        (MediaFacet::Movie, ""),
        (MediaFacet::Series, ""),
        (MediaFacet::Series, "series"),
        (MediaFacet::Anime, ""),
    ]
    .into_iter()
    .enumerate()
    {
        let id = format!("six-{index}");
        add_title(&datastore, &id, &format!("Six Title {index}"), facet, None).await;
        add_imdb(
            &datastore,
            &format!("x-six-{index}"),
            &id,
            kind,
            "tt0000606",
        )
        .await;
    }
    // Five titles hold another, and all of them are brought.
    for index in 0..5 {
        let id = format!("five-{index}");
        add_title(
            &datastore,
            &id,
            &format!("Five Title {index}"),
            MediaFacet::Movie,
            None,
        )
        .await;
        add_imdb(&datastore, &format!("x-five-{index}"), &id, "", "tt0000707").await;
    }
    let nothing = form("Nothing Like It");

    let facts = collect(
        &datastore,
        &[
            plain(film(&nothing, None, Some("tt0000606"))),
            plain(film(&nothing, None, Some("tt0000707"))),
        ],
    )
    .await;

    assert_eq!(facts[0].titles_with_imdb(), 6);
    assert_eq!(
        ids(&facts[0]),
        ["six-0", "six-1", "six-2", "six-3", "six-4", "six-5"]
    );
    assert_eq!(facts[1].titles_with_imdb(), 5);
    assert_eq!(
        ids(&facts[1]),
        ["five-0", "five-1", "five-2", "five-3", "five-4"]
    );
    assert!(
        facts[1]
            .titles()
            .iter()
            .all(|title| title.imdb == ImdbRelation::Same)
    );
}

async fn anime_titles_read_from_what_they_hold(datastore: StoreDatastore) {
    // A film: its TMDB id is kinded as one, and it has a file.
    add_title(
        &datastore,
        "anime-film",
        "Paper Comet",
        MediaFacet::Anime,
        Some(2005),
    )
    .await;
    add_external(
        &datastore,
        "x-film-tmdb",
        "anime-film",
        "tmdb",
        "movie",
        "4401",
    )
    .await;
    add_imdb(
        &datastore,
        "x-film-imdb",
        "anime-film",
        "movie",
        "tt0000441",
    )
    .await;
    add_file(
        &datastore,
        "file-comet",
        "anime-film",
        Some(1920),
        Some(1080),
    )
    .await;
    // A series by its episodes, though it carries a mapped film's ids.
    add_title(
        &datastore,
        "anime-episodes",
        "Paper Kite",
        MediaFacet::Anime,
        None,
    )
    .await;
    add_external(
        &datastore,
        "x-kite-tmdb",
        "anime-episodes",
        "tmdb",
        "movie",
        "4402",
    )
    .await;
    add_imdb(
        &datastore,
        "x-kite-imdb",
        "anime-episodes",
        "movie",
        "tt0000442",
    )
    .await;
    add_episode(&datastore, "ep-kite", "anime-episodes", "1", "1").await;
    // A series by an id kinded as one, before any episode.
    add_title(
        &datastore,
        "anime-kinded",
        "Paper Boat",
        MediaFacet::Anime,
        None,
    )
    .await;
    add_external(
        &datastore,
        "x-boat-tvdb",
        "anime-kinded",
        "tvdb",
        "series",
        "4403",
    )
    .await;
    add_external(
        &datastore,
        "x-boat-tmdb",
        "anime-kinded",
        "tmdb",
        "movie",
        "4404",
    )
    .await;
    // Nothing says what it is: a film whose possession is not known, though
    // a file is linked to it.
    add_title(
        &datastore,
        "anime-unknown",
        "Paper Moon",
        MediaFacet::Anime,
        None,
    )
    .await;
    add_external(
        &datastore,
        "x-moon-mal",
        "anime-unknown",
        "mal",
        "anime",
        "4405",
    )
    .await;
    add_file(
        &datastore,
        "file-moon",
        "anime-unknown",
        Some(1280),
        Some(720),
    )
    .await;
    let comet = form("Paper Comet");
    let kite = form("Paper Kite");
    let boat = form("Paper Boat");
    let moon = form("Paper Moon");
    let nothing = form("Nothing Like It");

    let facts = collect(
        &datastore,
        &[
            plain(film(&comet, Some(2005), Some("tt0000441"))),
            plain(film(&nothing, None, Some("tt0000442"))),
            plain(episode(&kite, 1, 1, None)),
            plain(film(&boat, None, None)),
            plain(film(&moon, None, None)),
        ],
    )
    .await;

    // A film's own IMDb id is kinded as a film, and counts.
    assert_eq!(facts[0].titles_with_imdb(), 1);
    assert_eq!(
        facts[0].titles(),
        [LocalTitle {
            title_id: "anime-film".into(),
            facet: MediaFacet::Anime,
            kind: LocalTitleKind::Movie,
            under_form: true,
            imdb: ImdbRelation::Same,
            year: Some(2005),
            possession: Possession::Linked {
                max_resolution: Some(Resolution::P1080)
            },
            episodes: Vec::new(),
        }]
    );
    // The series' mapped film id is not its own.
    assert_eq!(facts[1].titles_with_imdb(), 0);
    assert!(facts[1].titles().is_empty());
    let kite_title = title(&facts[2], "anime-episodes");
    assert_eq!(kite_title.kind, LocalTitleKind::Series);
    assert_eq!(kite_title.possession, Possession::Unknown);
    assert_eq!(episode_ids(kite_title), ["ep-kite"]);
    assert_eq!(
        title(&facts[3], "anime-kinded").kind,
        LocalTitleKind::Series
    );
    let moon_title = title(&facts[4], "anime-unknown");
    assert_eq!(moon_title.kind, LocalTitleKind::Movie);
    assert_eq!(moon_title.possession, Possession::Unknown);
}

async fn accepted_targets_are_listed_when_they_exist(datastore: StoreDatastore) {
    add_title(
        &datastore,
        "movie-target",
        "Distant Shore",
        MediaFacet::Movie,
        Some(1999),
    )
    .await;
    let elsewhere = form("Nothing Like It");

    let facts = collect(
        &datastore,
        &[
            accepted(film(&elsewhere, None, None), "movie-target", None),
            accepted(film(&elsewhere, None, None), "title-gone", None),
        ],
    )
    .await;

    // The target is listed though nothing else finds it.
    assert_eq!(facts[0].titles_under_form(), 0);
    assert_eq!(facts[0].titles_with_imdb(), 0);
    assert_eq!(
        facts[0].titles(),
        [LocalTitle {
            title_id: "movie-target".into(),
            facet: MediaFacet::Movie,
            kind: LocalTitleKind::Movie,
            under_form: false,
            imdb: ImdbRelation::Absent,
            year: Some(1999),
            possession: Possession::NoLinkedFile,
            episodes: Vec::new(),
        }]
    );

    // A target that does not exist is not listed: the comparison decides.
    assert!(facts[1].titles().is_empty());
}

async fn episodes_match_by_number(datastore: StoreDatastore) {
    add_title(
        &datastore,
        "series-harbor",
        "Harbor Lights",
        MediaFacet::Series,
        None,
    )
    .await;
    add_episode(&datastore, "ep-1-2", "series-harbor", "1", "2").await;
    add_episode(&datastore, "ep-1-3", "series-harbor", "1", "3").await;
    add_episode(&datastore, "ep-odd", "series-harbor", "x", "4").await;
    add_episode(&datastore, "ep-spaced", "series-harbor", "1", " 5").await;
    // An episode created by hand keeps its number as given: one or two
    // leading zeros still read as the number, a third does not.
    add_episode(&datastore, "ep-padded", "series-harbor", "01", "06").await;
    add_episode(&datastore, "ep-padded-twice", "series-harbor", "001", "007").await;
    add_episode(&datastore, "ep-overpadded", "series-harbor", "1", "0008").await;
    add_title(
        &datastore,
        "series-other",
        "Other Lights",
        MediaFacet::Series,
        None,
    )
    .await;
    add_episode(&datastore, "ep-elsewhere", "series-other", "1", "2").await;
    add_title(
        &datastore,
        "anime-dawn",
        "Dawn Patrol",
        MediaFacet::Anime,
        None,
    )
    .await;
    add_episode(&datastore, "ep-dawn", "anime-dawn", "1", "1").await;
    let harbor = form("Harbor Lights");
    let dawn = form("Dawn Patrol");

    let facts = collect(
        &datastore,
        &[
            plain(episode(&harbor, 1, 3, None)),
            plain(episode(&harbor, 1, 9, None)),
            accepted(
                episode(&harbor, 1, 3, None),
                "series-harbor",
                Some("ep-1-2"),
            ),
            plain(episode(&harbor, 1, 5, None)),
            accepted(film(&harbor, None, None), "series-harbor", Some("ep-odd")),
            accepted(
                episode(&harbor, 1, 2, None),
                "series-harbor",
                Some("ep-elsewhere"),
            ),
            plain(episode(&dawn, 1, 1, None)),
            plain(episode(&harbor, 1, 6, None)),
            plain(episode(&harbor, 1, 7, None)),
            plain(episode(&harbor, 1, 8, None)),
            accepted(
                episode(&harbor, 1, 8, None),
                "series-harbor",
                Some("ep-overpadded"),
            ),
        ],
    )
    .await;

    // The canonical numbers are found.
    assert_eq!(
        title(&facts[0], "series-harbor").episodes,
        [LocalEpisode {
            episode_id: "ep-1-3".into(),
            season_number: 1,
            episode_number: 3,
            release_numbers: None,
            possession: Possession::NoLinkedFile,
        }]
    );
    // The series is listed without the episode it lacks.
    assert!(title(&facts[1], "series-harbor").episodes.is_empty());
    // The accepted episode joins the one of the offer's numbers.
    assert_eq!(
        episode_ids(title(&facts[2], "series-harbor")),
        ["ep-1-2", "ep-1-3"]
    );
    // A spaced number is not a number.
    assert!(title(&facts[3], "series-harbor").episodes.is_empty());
    // An accepted episode with a season that is not a number is still
    // listed; only that number reads as unnumbered.
    let odd = &title(&facts[4], "series-harbor").episodes;
    assert_eq!(episode_ids(title(&facts[4], "series-harbor")), ["ep-odd"]);
    assert_eq!(
        (odd[0].season_number, odd[0].episode_number),
        (UNNUMBERED_EPISODE, 4)
    );
    // An accepted episode of another title is not the target's.
    assert_eq!(episode_ids(title(&facts[5], "series-harbor")), ["ep-1-2"]);
    // An anime title is a series with episodes.
    let anime = title(&facts[6], "anime-dawn");
    assert_eq!(anime.kind, LocalTitleKind::Series);
    assert_eq!(episode_ids(anime), ["ep-dawn"]);
    // A number with one or two leading zeros is found by number, and reads
    // as the number.
    assert_eq!(
        title(&facts[7], "series-harbor").episodes,
        [LocalEpisode {
            episode_id: "ep-padded".into(),
            season_number: 1,
            episode_number: 6,
            release_numbers: None,
            possession: Possession::NoLinkedFile,
        }]
    );
    assert_eq!(
        title(&facts[8], "series-harbor").episodes,
        [LocalEpisode {
            episode_id: "ep-padded-twice".into(),
            season_number: 1,
            episode_number: 7,
            release_numbers: None,
            possession: Possession::NoLinkedFile,
        }]
    );
    // Three leading zeros are not a number: not found by number.
    assert!(title(&facts[9], "series-harbor").episodes.is_empty());
    // Accepted, it is listed without that number.
    let overpadded = &title(&facts[10], "series-harbor").episodes;
    assert_eq!(
        episode_ids(title(&facts[10], "series-harbor")),
        ["ep-overpadded"]
    );
    assert_eq!(
        (overpadded[0].season_number, overpadded[0].episode_number),
        (1, UNNUMBERED_EPISODE)
    );
}

fn psc77d_season() -> AnimeCommunitySeason {
    AnimeCommunitySeason {
        index: 2,
        episode_count: Some(15),
        ranges: vec![AnimeCommunitySeasonRange {
            community_episode_start: 1,
            community_episode_end: Some(15),
            tvdb_season: 1,
            tvdb_episode_start: 14,
            tvdb_episode_end: Some(28),
        }],
        ..Default::default()
    }
}

async fn psc77d_write_bridge(
    datastore: &StoreDatastore,
    id: &str,
    source: NumberingBridgeSource,
    seasons: String,
) {
    run(
        datastore,
        "INSERT INTO title_anime_numbering_bridges
         (title_id, generated_on, updated_at, source, seasons_json)
         VALUES ({}, 'fixture', '2026-01-01T00:00:00Z', {}, {})",
        vec![
            SqlArg::Text(id.into()),
            SqlArg::Text(source.as_str().into()),
            SqlArg::Text(seasons),
        ],
    )
    .await;
}

async fn psc77d_release_pairs_use_catalog_ids_and_literal_priority(datastore: StoreDatastore) {
    let id = "series-harbor";
    seed_every_read(&datastore).await;
    add_episode(&datastore, "ep-1-18", id, "1", "18").await;
    add_episode(&datastore, "ep-1-19", id, "1", "19").await;
    add_episode(&datastore, "ep-1-20", id, "1", "20").await;
    link_file(&datastore, "file-harbor", "ep-1-18").await;
    link_file(&datastore, "file-harbor", "ep-1-20").await;
    psc77d_write_bridge(
        &datastore,
        id,
        NumberingBridgeSource::TmdbRelease,
        serde_json::to_string(&[psc77d_season()]).unwrap(),
    )
    .await;

    let harbor = form("Harbor Lights");
    let requests = [
        plain(episode(&harbor, 2, 5, None)),
        plain(episode(&harbor, 2, 6, None)),
        accepted(episode(&harbor, 2, 5, None), id, Some("ep-1-3")),
    ];
    let facts = collect(&datastore, &requests).await;
    let decision = OfferDecision::Accept {
        title_id: id,
        episode_id: Some("ep-1-3"),
    };
    for ((request, facts), (verdict, target, decision)) in requests.iter().zip(&facts).zip([
        (MatchVerdict::Owned, "ep-1-18", None),
        (MatchVerdict::Missing, "ep-1-19", None),
        (MatchVerdict::Missing, "ep-1-3", Some(decision)),
    ]) {
        let outcome = compare(&request.offer, facts, decision, &CATALOG_COMPARE_V3);
        assert_eq!(outcome.verdict, verdict);
        assert_eq!(outcome.target_episode_id.as_deref(), Some(target));
    }
    let old_outcome = compare(&requests[0].offer, &facts[0], None, &CATALOG_COMPARE_V2);
    assert_eq!(old_outcome.verdict, MatchVerdict::Uncertain);
    assert_eq!(old_outcome.target_episode_id, None);
    let translated = &title(&facts[0], id).episodes[0];
    assert_eq!(
        (translated.season_number, translated.episode_number),
        (1, 18)
    );
    assert_eq!(translated.release_numbers, Some((2, 5)));

    add_episode(&datastore, "ep-2-7", id, "02", "007").await;
    let literal = plain(episode(&harbor, 2, 7, None));
    let facts = collect(&datastore, &[literal]).await;
    let outcome = compare(&literal.offer, &facts[0], None, &CATALOG_COMPARE_V3);
    assert_eq!(outcome.verdict, MatchVerdict::Missing);
    assert_eq!(outcome.target_episode_id.as_deref(), Some("ep-2-7"));
}

async fn psc77d_standard_literal_season_blocks_translation(datastore: StoreDatastore) {
    let id = "series-harbor";
    seed_every_read(&datastore).await;
    add_episode(&datastore, "ep-1-24", id, "1", "24").await;
    psc77d_write_bridge(
        &datastore,
        id,
        NumberingBridgeSource::TmdbRelease,
        serde_json::to_string(&[psc77d_season()]).unwrap(),
    )
    .await;
    let harbor = form("Harbor Lights");
    let release = plain(episode(&harbor, 2, 11, None));
    let catalog = plain(episode(&harbor, 1, 24, None));
    let store = CatalogLocalFactsStore::new(datastore.clone());

    for (kind, expected_verdict, expected_target) in [
        (None, MatchVerdict::Missing, Some("ep-1-24")),
        (Some("special"), MatchVerdict::Missing, Some("ep-1-24")),
        (Some("standard"), MatchVerdict::Uncertain, None),
        (Some(""), MatchVerdict::Uncertain, None),
        (Some("Standard"), MatchVerdict::Uncertain, None),
        (Some("aired"), MatchVerdict::Uncertain, None),
    ] {
        if let Some(kind) = kind {
            run(
                &datastore,
                "INSERT INTO episodes (id, title_id, episode_type, season_number, episode_number, created_at)
                 VALUES ({}, {}, {}, '002', '1', '2026-01-01T00:00:00Z')
                 ON CONFLICT (id) DO UPDATE SET episode_type = excluded.episode_type",
                vec![SqlArg::Text("ep-2-1".into()), SqlArg::Text(id.into()), SqlArg::Text(kind.into())],
            )
            .await;
        }
        let single = collect(&datastore, &[release]).await;
        let (batch, count) = store.collect_counted(&[release, catalog]).await.unwrap();
        assert_eq!(single[0], batch[0], "literal season with {kind:?}");
        // Three form reads, titles, literal pairs, file links, and both
        // bridge reads even when another offer loads the target.
        assert_eq!(count, 8, "literal season with {kind:?}");
        let outcome = compare(&release.offer, &batch[0], None, &CATALOG_COMPARE_V3);
        assert_eq!(
            outcome.verdict, expected_verdict,
            "literal season with {kind:?}"
        );
        assert_eq!(outcome.target_episode_id.as_deref(), expected_target);
        let literal = compare(&catalog.offer, &batch[1], None, &CATALOG_COMPARE_V3);
        assert_eq!(literal.target_episode_id.as_deref(), Some("ep-1-24"));
    }
}

async fn psc77d_unusable_bridges_keep_the_previous_outcome(datastore: StoreDatastore) {
    let harbor = form("Harbor Lights");
    let requests = [
        plain(episode(&harbor, 2, 5, None)), // Mapped to ambiguous or absent.
        plain(episode(&harbor, 2, 6, None)), // Mapped to absent.
        plain(episode(&harbor, 2, 16, None)), // Outside the bridge.
    ];
    seed_every_read(&datastore).await;
    add_episode(&datastore, "ep-1-18", "series-harbor", "1", "18").await;
    let baseline = collect(&datastore, &requests).await;
    assert!(
        baseline
            .iter()
            .all(|facts| title(facts, "series-harbor").episodes.is_empty())
    );

    let mut conflicting = psc77d_season();
    conflicting.ranges.push(AnimeCommunitySeasonRange {
        community_episode_start: 5,
        community_episode_end: Some(5),
        tvdb_season: 1,
        tvdb_episode_start: 25,
        tvdb_episode_end: Some(25),
    });
    psc77d_write_bridge(
        &datastore,
        "series-harbor",
        NumberingBridgeSource::TmdbRelease,
        serde_json::to_string(&[conflicting]).unwrap(),
    )
    .await;
    assert_eq!(collect(&datastore, &requests).await, baseline);

    run(
        &datastore,
        "UPDATE title_anime_numbering_bridges SET source = 'tvdb_alternate', seasons_json = {}
         WHERE title_id = 'series-harbor'",
        vec![SqlArg::Text(
            serde_json::to_string(&[psc77d_season()]).unwrap(),
        )],
    )
    .await;
    assert_eq!(collect(&datastore, &requests).await, baseline);

    run(
        &datastore,
        "UPDATE title_anime_numbering_bridges SET source = 'tmdb_release'
         WHERE title_id = 'series-harbor'",
        Vec::new(),
    )
    .await;
    run(
        &datastore,
        r#"UPDATE titles SET tags = '["scryer:release-numbering:official"]'
           WHERE id = 'series-harbor'"#,
        Vec::new(),
    )
    .await;
    assert_eq!(collect(&datastore, &requests).await, baseline);
}

async fn psc77d_bridge_reads_are_batched(datastore: StoreDatastore) {
    seed_every_read(&datastore).await;
    add_title(
        &datastore,
        "series-beacon",
        "Beacon Signal",
        MediaFacet::Series,
        None,
    )
    .await;
    for (id, episode_id) in [
        ("series-harbor", "ep-1-18"),
        ("series-beacon", "ep-beacon-18"),
    ] {
        add_episode(&datastore, episode_id, id, "1", "18").await;
        psc77d_write_bridge(
            &datastore,
            id,
            NumberingBridgeSource::TmdbRelease,
            serde_json::to_string(&[psc77d_season()]).unwrap(),
        )
        .await;
    }
    let amber = form("Amber Road");
    let harbor = form("Harbor Lights");
    let beacon = form("Beacon Signal");
    let nothing = form("Nothing Like It");
    let baseline = every_read(&amber, &harbor, &nothing);
    let store = CatalogLocalFactsStore::new(datastore);
    let (_, count) = store.collect_counted(&baseline).await.unwrap();
    assert_eq!(count, STATEMENTS_PER_BATCH);

    let mut small = baseline;
    small.extend([
        plain(episode(&harbor, 2, 5, None)),
        plain(episode(&beacon, 2, 5, None)),
    ]);
    let (small_facts, small_count) = store.collect_counted(&small).await.unwrap();
    let mut full = small;
    full.extend((full.len()..1_000).map(|index| {
        let name = if index % 2 == 0 { &harbor } else { &beacon };
        plain(episode(name, 2, 5 + (index % 10) as i64, None))
    }));
    let (full_facts, full_count) = store.collect_counted(&full).await.unwrap();
    assert_eq!(small_count, STATEMENTS_PER_BATCH + 2);
    assert_eq!(full_count, small_count);
    assert_eq!(full_facts[..small_facts.len()], small_facts);
    assert_eq!(
        episode_ids(title(&full_facts[5], "series-harbor")),
        ["ep-1-18"]
    );
    assert_eq!(
        episode_ids(title(&full_facts[6], "series-beacon")),
        ["ep-beacon-18"]
    );
}

async fn psc77d_only_episodic_offers_collect_translations(datastore: StoreDatastore) {
    let id = "series-harbor";
    seed_every_read(&datastore).await;
    add_episode(&datastore, "ep-1-18", id, "1", "18").await;
    psc77d_write_bridge(
        &datastore,
        id,
        NumberingBridgeSource::TmdbRelease,
        serde_json::to_string(&[psc77d_season()]).unwrap(),
    )
    .await;
    let harbor = form("Harbor Lights");
    let release = episode(&harbor, 2, 5, None);
    let facts = collect(
        &datastore,
        &[
            plain(CompareOffer {
                kind: OfferKind::Movie,
                ..release
            }),
            plain(CompareOffer {
                kind: OfferKind::Unknown,
                ..release
            }),
            plain(release),
        ],
    )
    .await;
    for non_episode in &facts[..2] {
        assert!(title(non_episode, id).episodes.is_empty());
    }
    assert_eq!(episode_ids(title(&facts[2], id)), ["ep-1-18"]);
}

async fn psc77d_unreadable_bridge_fails_the_batch(datastore: StoreDatastore) {
    seed_every_read(&datastore).await;
    psc77d_write_bridge(
        &datastore,
        "series-harbor",
        NumberingBridgeSource::TmdbRelease,
        "invalid json".into(),
    )
    .await;
    let harbor = form("Harbor Lights");
    let store = CatalogLocalFactsStore::new(datastore);
    let literal = plain(episode(&harbor, 1, 2, None));
    assert!(store.collect(&[literal]).await.is_ok());
    let outcome = store
        .collect(&[literal, plain(episode(&harbor, 2, 5, None))])
        .await;
    assert!(
        matches!(outcome, Err(LocalFactsCollectError::Read(_))),
        "{outcome:?}"
    );
}

async fn possession_is_asserted_from_complete_reads(datastore: StoreDatastore) {
    add_title(
        &datastore,
        "movie-empty",
        "Empty Room",
        MediaFacet::Movie,
        None,
    )
    .await;
    add_title(&datastore, "movie-two", "Two Cuts", MediaFacet::Movie, None).await;
    add_file(&datastore, "file-720", "movie-two", Some(1280), Some(720)).await;
    add_file(&datastore, "file-wide", "movie-two", Some(1920), Some(800)).await;
    add_title(&datastore, "movie-raw", "Raw Reel", MediaFacet::Movie, None).await;
    add_file(&datastore, "file-raw", "movie-raw", None, None).await;
    add_title(
        &datastore,
        "series-signal",
        "Signal Fire",
        MediaFacet::Series,
        None,
    )
    .await;
    add_episode(&datastore, "ep-linked", "series-signal", "1", "1").await;
    add_episode(&datastore, "ep-bare", "series-signal", "1", "2").await;
    add_file(
        &datastore,
        "file-episode",
        "series-signal",
        Some(1280),
        Some(720),
    )
    .await;
    link_file(&datastore, "file-episode", "ep-linked").await;
    let empty = form("Empty Room");
    let two = form("Two Cuts");
    let raw = form("Raw Reel");
    let signal = form("Signal Fire");

    let facts = collect(
        &datastore,
        &[
            plain(film(&empty, None, None)),
            plain(film(&two, None, None)),
            plain(film(&raw, None, None)),
            plain(episode(&signal, 1, 1, None)),
            plain(episode(&signal, 1, 2, None)),
        ],
    )
    .await;

    assert_eq!(
        title(&facts[0], "movie-empty").possession,
        Possession::NoLinkedFile
    );
    // 1280x720 and 1920x800: the highest class is 1080p, by width.
    assert_eq!(
        title(&facts[1], "movie-two").possession,
        Possession::Linked {
            max_resolution: Some(Resolution::P1080)
        }
    );
    assert_eq!(
        title(&facts[2], "movie-raw").possession,
        Possession::Linked {
            max_resolution: None
        }
    );
    assert_eq!(
        title(&facts[3], "series-signal").episodes[0].possession,
        Possession::Linked {
            max_resolution: Some(Resolution::P720)
        }
    );
    assert_eq!(
        title(&facts[4], "series-signal").episodes[0].possession,
        Possession::NoLinkedFile
    );
}

async fn a_failed_read_fails_the_whole_batch(datastore: StoreDatastore) {
    add_title(
        &datastore,
        "series-signal",
        "Signal Fire",
        MediaFacet::Series,
        None,
    )
    .await;
    add_episode(&datastore, "ep-linked", "series-signal", "1", "1").await;
    add_title(
        &datastore,
        "movie-empty",
        "Empty Room",
        MediaFacet::Movie,
        None,
    )
    .await;
    // The last read of the batch, the episodes' files, fails.
    run(
        &datastore,
        "ALTER TABLE file_episode_map RENAME TO file_episode_map_gone",
        Vec::new(),
    )
    .await;
    let signal = form("Signal Fire");
    let empty = form("Empty Room");

    let outcome = CatalogLocalFactsStore::new(datastore.clone())
        .collect(&[
            plain(film(&empty, None, None)),
            plain(episode(&signal, 1, 1, None)),
        ])
        .await;

    assert!(
        matches!(outcome, Err(LocalFactsCollectError::Read(_))),
        "{outcome:?}"
    );
}

async fn a_title_gone_from_under_its_form_fails_the_batch(datastore: StoreDatastore) {
    add_title(
        &datastore,
        "movie-orphan",
        "Lost Atlas",
        MediaFacet::Movie,
        None,
    )
    .await;
    add_title(
        &datastore,
        "movie-kept",
        "Kept Atlas",
        MediaFacet::Movie,
        None,
    )
    .await;
    // The title row goes and its lookup rows stay, which the foreign key
    // forbids in a live catalog: the form finds a title the titles read does
    // not.
    match &datastore {
        StoreDatastore::Sqlite { pool, .. } => {
            sqlx::raw_sql(
                "PRAGMA foreign_keys = OFF; \
                 DELETE FROM titles WHERE id = 'movie-orphan'; \
                 PRAGMA foreign_keys = ON;",
            )
            .execute(pool)
            .await
            .expect("the title row should go");
        }
        StoreDatastore::Postgres { .. } => {
            let constraints = SqlRuntime::fetch_all(
                datastore.read_exec(),
                "SELECT conname FROM pg_constraint \
                 WHERE conrelid = 'title_search_terms'::regclass AND contype = 'f'",
                &[],
            )
            .await
            .expect("constraints should read");
            for constraint in &constraints {
                let name = constraint.text("conname").expect("constraint name");
                run(
                    &datastore,
                    &format!("ALTER TABLE title_search_terms DROP CONSTRAINT \"{name}\""),
                    Vec::new(),
                )
                .await;
            }
            run(
                &datastore,
                "DELETE FROM titles WHERE id = 'movie-orphan'",
                Vec::new(),
            )
            .await;
        }
    }
    let kept = form("Kept Atlas");
    let lost = form("Lost Atlas");

    let outcome = CatalogLocalFactsStore::new(datastore.clone())
        .collect(&[
            plain(film(&kept, None, None)),
            plain(film(&lost, None, None)),
        ])
        .await;

    assert!(
        matches!(
            &outcome,
            Err(LocalFactsCollectError::Inconsistent {
                offer: 1,
                error: LocalFactsError::UnderFormCountMismatch {
                    listed: 0,
                    counted: 1
                },
            })
        ),
        "{outcome:?}"
    );
}

async fn a_batch_reads_one_view_of_the_catalog(datastore: StoreDatastore) {
    add_title(
        &datastore,
        "series-signal",
        "Signal Fire",
        MediaFacet::Series,
        None,
    )
    .await;
    add_episode(&datastore, "ep-linked", "series-signal", "1", "1").await;
    add_file(
        &datastore,
        "file-episode",
        "series-signal",
        Some(1280),
        Some(720),
    )
    .await;
    link_file(&datastore, "file-episode", "ep-linked").await;
    let signal = form("Signal Fire");
    let requests = [plain(episode(&signal, 1, 1, None))];
    // Forms in three facets, the title, then the episode: the title goes,
    // with its episodes and their links, before the episode's files are read.
    let remover = datastore.clone();
    let pause = Pause {
        after: 5,
        run: Box::pin(async move {
            run(
                &remover,
                "DELETE FROM titles WHERE id = {}",
                vec![SqlArg::Text("series-signal".into())],
            )
            .await;
        }),
    };

    let (facts, statements) = CatalogLocalFactsStore::new(datastore.clone())
        .collect_paused(&requests, pause)
        .await
        .expect("the batch should read");

    assert_eq!(statements, 6);
    let gone = SqlRuntime::fetch_optional(
        datastore.read_exec(),
        "SELECT id FROM titles WHERE id = {}",
        &[SqlArg::Text("series-signal".into())],
    )
    .await
    .expect("titles should read");
    assert!(gone.is_none(), "the title was removed during the batch");
    // The batch still reads the episode with the file it had.
    assert_eq!(
        title(&facts[0], "series-signal").episodes,
        [LocalEpisode {
            episode_id: "ep-linked".into(),
            season_number: 1,
            episode_number: 1,
            release_numbers: None,
            possession: Possession::Linked {
                max_resolution: Some(Resolution::P720)
            },
        }]
    );
}

/// Five offers that make every read of the batch non-empty.
async fn seed_every_read(datastore: &StoreDatastore) {
    add_title(
        datastore,
        "movie-amber",
        "Amber Road",
        MediaFacet::Movie,
        Some(2001),
    )
    .await;
    add_imdb(datastore, "x-amber", "movie-amber", "", "tt0000101").await;
    add_file(
        datastore,
        "file-amber",
        "movie-amber",
        Some(1920),
        Some(1080),
    )
    .await;
    add_title(
        datastore,
        "series-harbor",
        "Harbor Lights",
        MediaFacet::Series,
        None,
    )
    .await;
    add_episode(datastore, "ep-1-2", "series-harbor", "1", "2").await;
    add_episode(datastore, "ep-1-3", "series-harbor", "1", "3").await;
    add_file(
        datastore,
        "file-harbor",
        "series-harbor",
        Some(1280),
        Some(720),
    )
    .await;
    link_file(datastore, "file-harbor", "ep-1-2").await;
}

fn every_read<'a>(amber: &'a str, harbor: &'a str, nothing: &'a str) -> Vec<LocalFactsRequest<'a>> {
    vec![
        plain(film(amber, Some(2001), Some("tt0000101"))),
        plain(episode(harbor, 1, 2, None)),
        accepted(film(nothing, None, None), "movie-amber", None),
        accepted(episode(harbor, 1, 3, None), "series-harbor", Some("ep-1-2")),
        plain(film(amber, None, None)),
    ]
}

/// Forms once per facet, IMDb keys, titles, the titles' IMDb ids, episodes by
/// number and by id, film files and episode files.
const STATEMENTS_PER_BATCH: usize = 10;

async fn statements_do_not_grow_with_the_batch(datastore: StoreDatastore) {
    seed_every_read(&datastore).await;
    let amber = form("Amber Road");
    let harbor = form("Harbor Lights");
    let nothing = form("Nothing Like It");
    let small = every_read(&amber, &harbor, &nothing);
    let store = CatalogLocalFactsStore::new(datastore.clone());
    let (small_facts, small_statements) = store
        .collect_counted(&small)
        .await
        .expect("a small batch should read");

    // Every filler finds its own title, so every list of the batch grows
    // with it: forms, IMDb keys, titles, their ids, episodes by number,
    // accepted episodes and the files of both.
    seed_fillers(&datastore).await;
    let reels = (0..FILLER_FILMS)
        .map(|index| (form(&format!("Reel Number {index}")), filler_imdb(index)))
        .collect::<Vec<_>>();
    let shows = (0..FILLER_SHOWS)
        .map(|index| form(&format!("Show Number {index}")))
        .collect::<Vec<_>>();
    let episode_ids = (0..FILLER_SHOWS)
        .flat_map(|show| (1..=FILLER_EPISODES).map(move |number| filler_episode_id(show, number)))
        .collect::<Vec<_>>();
    let mut full = every_read(&amber, &harbor, &nothing);
    for index in 0..995 {
        let pick = index / 2;
        if index % 2 == 0 {
            let (reel, tvg_id) = &reels[pick % FILLER_FILMS];
            full.push(plain(film(reel, None, Some(tvg_id.as_str()))));
        } else {
            let show = pick % FILLER_SHOWS;
            let number = (pick / FILLER_SHOWS) % FILLER_EPISODES + 1;
            let offer = episode(&shows[show], 1, number as i64, None);
            full.push(if index % 10 == 1 {
                let episode_id = &episode_ids[show * FILLER_EPISODES + number - 1];
                accepted(offer, FILLER_SHOW_IDS[show], Some(episode_id.as_str()))
            } else {
                plain(offer)
            });
        }
    }
    assert_eq!(full.len(), 1_000);
    let (full_facts, full_statements) = store
        .collect_counted(&full)
        .await
        .expect("a full batch should read");

    assert_eq!(small_statements, STATEMENTS_PER_BATCH);
    assert_eq!(full_statements, STATEMENTS_PER_BATCH);
    assert_eq!(full_facts[..small.len()], small_facts[..]);
    let mut listed_titles = std::collections::BTreeSet::new();
    let mut listed_episodes = std::collections::BTreeSet::new();
    for (facts, request) in full_facts[small.len()..].iter().zip(&full[small.len()..]) {
        assert_eq!(facts.titles().len(), 1, "{facts:#?}");
        assert_eq!(facts.titles_under_form(), 1);
        let found = &facts.titles()[0];
        listed_titles.insert(found.title_id.clone());
        match request.offer.kind {
            OfferKind::Movie => {
                assert_eq!(facts.titles_with_imdb(), 1);
                assert_eq!(found.imdb, ImdbRelation::Same);
                assert_eq!(
                    found.possession,
                    Possession::Linked {
                        max_resolution: Some(Resolution::P1080)
                    }
                );
            }
            OfferKind::Episode => {
                let [listed] = found.episodes.as_slice() else {
                    panic!("one episode: {facts:#?}");
                };
                listed_episodes.insert(listed.episode_id.clone());
                let linked = listed.episode_number % 2 == 1;
                assert_eq!(
                    matches!(listed.possession, Possession::Linked { .. }),
                    linked,
                    "{listed:?}"
                );
            }
            OfferKind::Unknown => panic!("no filler is of unknown kind"),
        }
    }
    assert_eq!(listed_titles.len(), FILLER_FILMS + FILLER_SHOWS);
    assert!(listed_episodes.len() >= 100, "{}", listed_episodes.len());
}

const FILLER_FILMS: usize = 40;
const FILLER_SHOWS: usize = 10;
const FILLER_EPISODES: usize = 20;
const FILLER_SHOW_IDS: [&str; FILLER_SHOWS] = [
    "show-0", "show-1", "show-2", "show-3", "show-4", "show-5", "show-6", "show-7", "show-8",
    "show-9",
];

fn filler_imdb(index: usize) -> String {
    format!("tt{:07}", 2_000_000 + index)
}

fn filler_episode_id(show: usize, number: usize) -> String {
    format!("show-{show}-ep-{number}")
}

/// Films with an IMDb id and a file, and series whose odd episodes have a
/// file.
async fn seed_fillers(datastore: &StoreDatastore) {
    for index in 0..FILLER_FILMS {
        let id = format!("reel-{index}");
        add_title(
            datastore,
            &id,
            &format!("Reel Number {index}"),
            MediaFacet::Movie,
            None,
        )
        .await;
        add_imdb(
            datastore,
            &format!("x-reel-{index}"),
            &id,
            "",
            &filler_imdb(index),
        )
        .await;
        add_file(
            datastore,
            &format!("file-reel-{index}"),
            &id,
            Some(1920),
            Some(1080),
        )
        .await;
    }
    for (show, id) in FILLER_SHOW_IDS.iter().enumerate() {
        add_title(
            datastore,
            id,
            &format!("Show Number {show}"),
            MediaFacet::Series,
            None,
        )
        .await;
        for number in 1..=FILLER_EPISODES {
            let episode_id = filler_episode_id(show, number);
            add_episode(datastore, &episode_id, id, "1", &number.to_string()).await;
            if number % 2 == 1 {
                let file_id = format!("file-{episode_id}");
                add_file(datastore, &file_id, id, Some(1280), Some(720)).await;
                link_file(datastore, &file_id, &episode_id).await;
            }
        }
    }
}

async fn id_lists_split_across_statements_read_the_same_facts(datastore: StoreDatastore) {
    seed_every_read(&datastore).await;
    let amber = form("Amber Road");
    let harbor = form("Harbor Lights");
    let nothing = form("Nothing Like It");
    let requests = every_read(&amber, &harbor, &nothing);
    let store = CatalogLocalFactsStore::new(datastore.clone());
    let (whole, whole_statements) = store
        .collect_counted(&requests)
        .await
        .expect("one statement per read");

    let _lowered = crate::media::id_list_statements::lower_max_binds_for_tests(3);
    let (split, split_statements) = store
        .collect_counted(&requests)
        .await
        .expect("several statements per read");

    assert_eq!(whole_statements, STATEMENTS_PER_BATCH);
    assert!(split_statements > whole_statements, "{split_statements}");
    assert_eq!(split, whole);
}

#[tokio::test]
async fn a_batch_over_the_maximum_is_refused_before_any_read() {
    let datastore = sqlite().await;
    let nothing = form("Nothing Like It");
    let requests = (0..1_001)
        .map(|_| plain(film(&nothing, None, None)))
        .collect::<Vec<_>>();

    let outcome = CatalogLocalFactsStore::new(datastore)
        .collect_counted(&requests)
        .await;

    assert!(
        matches!(
            outcome,
            Err(LocalFactsCollectError::BatchTooLarge { offers: 1_001 })
        ),
        "{outcome:?}"
    );
}

// --- plans ----------------------------------------------------------------

/// `sql` with each placeholder replaced by its value in order: quoted, or
/// `NULL` as is. The values are fixed test literals without quotes.
fn inline(sql: &str, values: &[&str]) -> String {
    let mut parts = sql.split("{}");
    let mut rendered = parts.next().unwrap_or_default().to_owned();
    let mut values = values.iter();
    for part in parts {
        let value = values.next().expect("a value for each placeholder");
        if *value == "NULL" {
            rendered.push_str("NULL");
        } else {
            rendered.push_str(&format!("'{value}'"));
        }
        rendered.push_str(part);
    }
    assert!(values.next().is_none(), "a placeholder for each value");
    rendered
}

/// PostgreSQL join strategies every plan is read under. With nested loops
/// off, no table can be probed with a value of another side of a join, so an
/// index condition that names a column there comes from the statement's own
/// constants and holds whichever side of a join the planner reads first.
const POSTGRES_PLANNERS: [(&str, &str); 2] = [
    ("planner's choice", "SET LOCAL enable_seqscan = off"),
    (
        "no nested loop",
        "SET LOCAL enable_seqscan = off; SET LOCAL enable_nestloop = off",
    ),
];

async fn explain(datastore: &StoreDatastore, sql: &str, settings: &str) -> Vec<String> {
    match datastore {
        StoreDatastore::Sqlite { .. } => SqlRuntime::fetch_all(
            datastore.read_exec(),
            &format!("EXPLAIN QUERY PLAN {sql}"),
            &[],
        )
        .await
        .expect("sqlite plan should read")
        .iter()
        .map(|row| row.text("detail").expect("plan detail"))
        .collect(),
        StoreDatastore::Postgres { pool } => {
            let mut tx = pool.begin().await.expect("plan transaction");
            sqlx::raw_sql(sqlx::AssertSqlSafe(settings.to_owned()))
                .execute(&mut *tx)
                .await
                .expect("planner settings");
            sqlx::query_scalar(sqlx::AssertSqlSafe(format!("EXPLAIN {sql}")))
                .fetch_all(&mut *tx)
                .await
                .expect("postgres plan should read")
        }
    }
}

/// The catalog tables the reads touch, and the aliases the reads give them.
/// None of them may be scanned whole.
const SQLITE_NEVER_SCANNED: [&str; 21] = [
    "titles",
    "title_search_terms",
    "title_external_ids",
    "episodes",
    "media_files",
    "file_episode_map",
    "s",
    "e",
    "t",
    "l",
    "b",
    "x",
    "ep",
    "literal",
    "ev",
    "xs",
    "xm",
    "xi",
    "xd",
    "m",
    "f",
];
const POSTGRES_NEVER_SCANNED: [&str; 7] = [
    "title_anime_numbering_bridges",
    "titles",
    "title_search_terms",
    "title_external_ids",
    "episodes",
    "media_files",
    "file_episode_map",
];

/// Where one read must seek.
struct Expected {
    /// SQLite: the table as the plan names it (its alias when it has one) and
    /// text of its SEARCH line: the index and the columns it seeks.
    sqlite: &'static [(&'static str, &'static str)],
    /// PostgreSQL: an index the plan must use and a column an index
    /// condition must name.
    postgres: &'static [(&'static str, &'static str)],
}

/// The index conditions of every scan of `index` in a PostgreSQL plan: for
/// each line that scans it, the `Index Cond` lines of that node.
fn index_conditions<'p>(plan: &'p [String], index: &str) -> Vec<Vec<&'p str>> {
    let using = format!("using {index} ");
    let bitmap = format!("Bitmap Index Scan on {index} ");
    let mut scans = Vec::new();
    for (at, line) in plan.iter().enumerate() {
        if !(line.contains(&using) || line.contains(&bitmap)) {
            continue;
        }
        let conditions = plan[at + 1..]
            .iter()
            // A node starts its line with the arrow; `->>` inside a condition
            // is the JSON operator.
            .take_while(|next| {
                let next = next.trim_start();
                !next.starts_with("->") && !next.starts_with("SubPlan")
            })
            .filter(|next| next.contains("Index Cond"))
            .map(String::as_str)
            .collect();
        scans.push(conditions);
    }
    scans
}

async fn assert_plan(
    datastore: &StoreDatastore,
    read: &str,
    sql: &str,
    values: &[&str],
    expected: &Expected,
) {
    let sql = inline(sql, values);
    match datastore {
        StoreDatastore::Sqlite { .. } => {
            let plan = explain(datastore, &sql, "").await;
            for (table, search) in expected.sqlite {
                assert!(
                    plan.iter().any(|line| {
                        line.split_whitespace().take(2).eq(["SEARCH", table])
                            && line.contains(search)
                    }),
                    "{read}: {table} should be searched by {search}: {plan:#?}"
                );
            }
            for table in SQLITE_NEVER_SCANNED {
                assert!(
                    !plan
                        .iter()
                        .any(|line| line.split_whitespace().take(2).eq(["SCAN", table])),
                    "{read}: {table} is scanned: {plan:#?}"
                );
            }
        }
        StoreDatastore::Postgres { .. } => {
            for (planner, settings) in POSTGRES_PLANNERS {
                let plan = explain(datastore, &sql, settings).await;
                for (index, column) in expected.postgres {
                    let scans = index_conditions(&plan, index);
                    assert!(
                        !scans.is_empty(),
                        "{read} ({planner}): {index} should be used: {plan:#?}"
                    );
                    for conditions in scans {
                        assert!(
                            conditions.iter().any(|line| line.contains(column)),
                            "{read} ({planner}): every scan of {index} should be \
                             sought by {column}: {plan:#?}"
                        );
                    }
                }
                for table in POSTGRES_NEVER_SCANNED {
                    let scan = format!("Seq Scan on {table}");
                    assert!(
                        !plan.iter().any(|line| line.contains(&scan)),
                        "{read} ({planner}): {scan}: {plan:#?}"
                    );
                }
            }
        }
    }
}

#[test]
fn psc77d_non_standard_types_match_the_episode_enum() {
    use scryer_domain::EpisodeType;

    let expected = EpisodeType::iter()
        .filter(|kind| *kind != EpisodeType::Standard)
        .collect::<Vec<_>>();
    assert_eq!(
        super::NON_STANDARD_EPISODE_TYPES.as_slice(),
        expected.as_slice()
    );
}

async fn psc77d_translated_lookup_uses_episode_indexes(datastore: StoreDatastore) {
    seed_every_read(&datastore).await;
    let postgres = matches!(datastore, StoreDatastore::Postgres { .. });
    let sql = translated_episodes_sql(2, 3, postgres);
    let values = [
        r#"[["series-harbor","1","01","001","18","018","0018","2","02","002"],["series-beacon","1","01","001","19","019","0019","2","02","002"]]"#,
        "series-harbor",
        "series-beacon",
        "001",
        "01",
        "1",
    ];
    assert_plan(
        &datastore,
        "translated episode and literal season probes",
        &sql,
        &values,
        &Expected {
            sqlite: &[
                ("ep", "idx_episodes_title (title_id=? AND season_number=?)"),
                (
                    "literal",
                    "idx_episodes_title (title_id=? AND season_number=?)",
                ),
            ],
            postgres: &[("idx_episodes_title", "season_number")],
        },
    )
    .await;
    if postgres {
        let sql = inline(&sql, &values);
        for (planner, settings) in POSTGRES_PLANNERS {
            let plan = explain(&datastore, &sql, settings).await;
            let scans = index_conditions(&plan, "idx_episodes_title");
            assert_eq!(scans.len(), 2, "{planner}: {plan:#?}");
            for conditions in scans {
                assert!(
                    conditions.iter().any(|line| line.contains("title_id")),
                    "{planner}: {plan:#?}"
                );
            }
        }
    }
}

async fn every_read_uses_its_index(datastore: StoreDatastore) {
    seed_every_read(&datastore).await;
    let ds = &datastore;

    assert_plan(
        ds,
        "lookup keys",
        &form_sql(2, matches!(datastore, StoreDatastore::Postgres { .. })),
        &[
            "amber road",
            "NULL",
            "NULL",
            "tide chart",
            "2023",
            "tide chart 2023",
            "movie",
            "amber road",
            "tide chart",
        ],
        &Expected {
            sqlite: &[(
                "s",
                "idx_title_search_terms_facet_match_term (facet=? AND match_term=?)",
            )],
            postgres: &[("idx_title_search_terms_facet_match_term", "match_term")],
        },
    )
    .await;
    assert_plan(
        ds,
        "saturated candidates (movie)",
        &form_candidates_sql(
            2,
            &MediaFacet::Movie,
            matches!(datastore, StoreDatastore::Postgres { .. }),
        ),
        &[
            "amber road",
            "NULL",
            "NULL",
            "movie",
            "2021",
            "tt0000101",
            "0000101",
            "tide chart",
            "2023",
            "tide chart 2023",
            "movie",
            "2023",
            "NULL",
            "NULL",
            "movie",
            "amber road",
            "tide chart",
        ],
        &Expected {
            sqlite: &[
                (
                    "s",
                    "idx_title_search_terms_facet_match_term (facet=? AND match_term=?)",
                ),
                ("t", "(id=?)"),
            ],
            postgres: &[("idx_title_search_terms_facet_match_term", "match_term")],
        },
    )
    .await;
    assert_plan(
        ds,
        "saturated candidates (anime)",
        &form_candidates_sql(
            2,
            &MediaFacet::Anime,
            matches!(datastore, StoreDatastore::Postgres { .. }),
        ),
        &[
            "amber road",
            "NULL",
            "NULL",
            "episode",
            "NULL",
            "NULL",
            "NULL",
            "tide chart",
            "2023",
            "tide chart 2023",
            "movie",
            "2023",
            "tt0000101",
            "0000101",
            "anime",
            "amber road",
            "tide chart",
        ],
        &Expected {
            sqlite: &[
                (
                    "s",
                    "idx_title_search_terms_facet_match_term (facet=? AND match_term=?)",
                ),
                ("t", "(id=?)"),
            ],
            postgres: &[("idx_title_search_terms_facet_match_term", "match_term")],
        },
    )
    .await;
    assert_plan(
        ds,
        "imdb",
        &imdb_sql(2),
        &[
            "tt0000101",
            "0000101",
            "tt0000101",
            "0000101",
            "tt0000101",
            "0000101",
        ],
        &Expected {
            sqlite: &[
                ("e", "idx_title_external_ids_source_value_nocase"),
                ("t", "(id=?)"),
                ("l", "idx_titles_imdb_id_nocase"),
            ],
            postgres: &[
                ("idx_title_external_ids_source_value_nocase", "external_id"),
                ("idx_titles_imdb_id_nocase", "imdb_id"),
            ],
        },
    )
    .await;
    assert_plan(
        ds,
        "titles",
        &titles_sql(2),
        &["movie-amber", "series-harbor"],
        &Expected {
            sqlite: &[("t", "(id=?)")],
            postgres: &[("titles_pkey", "id")],
        },
    )
    .await;
    assert_plan(
        ds,
        "titles' imdb ids",
        &title_imdb_sql(2),
        &["movie-amber", "series-harbor"],
        &Expected {
            sqlite: &[("x", "idx_title_external_ids_title_id (title_id=?)")],
            postgres: &[("idx_title_external_ids_title_id", "title_id")],
        },
    )
    .await;
    assert_plan(
        ds,
        "TMDB release bridges and title tags",
        &release_bridges_sql(2),
        &[
            "series-harbor",
            "series-beacon",
            "series-harbor",
            "series-beacon",
        ],
        &Expected {
            sqlite: &[("b", "(title_id=?)"), ("t", "(id=?)")],
            postgres: &[
                ("title_anime_numbering_bridges_pkey", "title_id"),
                ("titles_pkey", "id"),
            ],
        },
    )
    .await;
    assert_plan(
        ds,
        "episodes by number",
        &numbered_episodes_sql(2),
        &[
            "series-harbor",
            "1",
            "01",
            "001",
            "2",
            "02",
            "002",
            "series-harbor",
            "1",
            "01",
            "001",
            "3",
            "03",
            "003",
            "series-harbor",
            "series-harbor",
            "1",
            "1",
            "01",
            "01",
            "001",
            "001",
        ],
        &Expected {
            sqlite: &[("ep", "idx_episodes_title (title_id=? AND season_number=?)")],
            postgres: &[("idx_episodes_title", "season_number")],
        },
    )
    .await;
    assert_plan(
        ds,
        "accepted episodes",
        &accepted_episodes_sql(2),
        &["ep-1-2", "ep-1-3"],
        &Expected {
            sqlite: &[("episodes", "(id=?)")],
            postgres: &[("episodes_pkey", "id")],
        },
    )
    .await;
    assert_plan(
        ds,
        "film files",
        &movie_files_sql(1),
        &["movie-amber"],
        &Expected {
            sqlite: &[("media_files", "idx_media_files_title_path_size")],
            postgres: &[("idx_media_files_title_path_size", "title_id")],
        },
    )
    .await;
    assert_plan(
        ds,
        "episode files",
        &episode_files_sql(2),
        &["ep-1-2", "ep-1-3"],
        &Expected {
            sqlite: &[("m", "idx_file_episode_map_episode")],
            postgres: &[("idx_file_episode_map_episode", "episode_id")],
        },
    )
    .await;
}
