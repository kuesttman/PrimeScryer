//! The local facts collector against real databases, on SQLite and on
//! PostgreSQL (`SCRYER_TEST_POSTGRES_URL`). Titles are written through the
//! title repository, so their lookup forms and external ids are the
//! upstream's own projection rows. Episodes, files, links and legacy external
//! id spellings the repository would normalize are written with SQL.

use std::sync::Arc;

use chrono::{TimeZone, Utc};
use scryer_application::TitleRepository;
use scryer_application::catalog_sources::{
    AcceptedTarget, CompareOffer, ImdbRelation, LocalEpisode, LocalFacts, LocalFactsCollectError,
    LocalFactsCollector, LocalFactsRequest, LocalTitle, LocalTitleKind, OfferKind, Possession,
    Resolution,
};
use scryer_domain::title_spelling::title_lookup_form;
use scryer_domain::{ExternalId, MediaFacet, Title};

use super::{
    CatalogLocalFactsStore, accepted_episodes_sql, episode_files_sql, form_sql, imdb_sql,
    movie_files_sql, numbered_episodes_sql, title_imdb_sql, titles_sql,
};
use crate::media::titles::store::TitleStore;
use crate::queries::sql_runtime::{SqlArg, SqlRuntime, StoreDatastore};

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
    forms_are_counted_over_the_three_facets,
    form_counts_stop_at_the_cap_whatever_was_read,
    imdb_keys_follow_the_shared_identity_rule,
    imdb_counts_stop_at_the_cap,
    accepted_targets_are_listed_when_they_exist,
    episodes_match_canonical_numbers,
    possession_is_asserted_from_complete_reads,
    a_failed_read_fails_the_whole_batch,
    statements_do_not_grow_with_the_batch,
    id_lists_split_across_statements_read_the_same_facts,
    every_read_uses_its_index,
);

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

async fn add_title(
    datastore: &StoreDatastore,
    id: &str,
    name: &str,
    facet: MediaFacet,
    year: Option<i32>,
) {
    add_title_with_ids(datastore, id, name, facet, year, Vec::new()).await;
}

/// An IMDb row written as stored, without the repository's normalization.
/// Each title gets its own library id, so titles may share a value.
async fn add_imdb(datastore: &StoreDatastore, row: &str, title_id: &str, kind: &str, value: &str) {
    run(
        datastore,
        "INSERT INTO title_external_ids (id, title_id, library_id, source, external_kind,
                                         external_id, external_key, created_at, updated_at)
         VALUES ({}, {}, {}, 'imdb', {}, {}, {}, '2026-01-01T00:00:00Z',
                 '2026-01-01T00:00:00Z')",
        vec![
            SqlArg::Text(row.to_owned()),
            SqlArg::Text(title_id.to_owned()),
            SqlArg::Text(format!("library-of-{title_id}")),
            SqlArg::Text(kind.to_owned()),
            SqlArg::Text(value.to_owned()),
            SqlArg::Text(format!("imdb:{row}")),
        ],
    )
    .await;
}

async fn add_episode(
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

async fn add_file(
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

    // The same form in three facets sums; an anime title is a series.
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
    let anime = title(&facts[1], "anime-amber");
    assert_eq!(anime.facet, MediaFacet::Anime);
    assert_eq!(anime.kind, LocalTitleKind::Series);
    assert!(facts[1].titles().iter().all(|title| title.under_form));

    // A word of a longer name is not a name.
    assert_eq!(facts[2].titles_under_form(), 0);
    assert!(facts[2].titles().is_empty());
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
    let granite = form("Granite Hollow");
    let silver = form("Silver Gate");
    let copper = form("Copper Lane");

    let facts = collect(
        &datastore,
        &[
            plain(film(&granite, None, None)),
            plain(film(&silver, None, None)),
            plain(film(&copper, None, None)),
        ],
    )
    .await;

    // At the cap only the count is asserted: which titles were read does not
    // decide anything.
    assert_eq!(facts[0].titles_under_form(), 6);
    assert_eq!(facts[1].titles_under_form(), 6);
    assert_eq!(facts[2].titles_under_form(), 5);
    assert_eq!(
        ids(&facts[2]),
        ["copper-0", "copper-1", "copper-2", "copper-3", "copper-4"]
    );
    assert!(facts[2].titles().iter().all(|title| title.under_form));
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

async fn episodes_match_canonical_numbers(datastore: StoreDatastore) {
    add_title(
        &datastore,
        "series-harbor",
        "Harbor Lights",
        MediaFacet::Series,
        None,
    )
    .await;
    add_episode(&datastore, "ep-1-2", "series-harbor", "1", "2").await;
    add_episode(&datastore, "ep-1-3", "series-harbor", "01", "03").await;
    add_episode(&datastore, "ep-odd", "series-harbor", "x", "4").await;
    add_episode(&datastore, "ep-spaced", "series-harbor", "1", " 5").await;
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
        ],
    )
    .await;

    // "01" and "03" are 1 and 3.
    assert_eq!(
        title(&facts[0], "series-harbor").episodes,
        [LocalEpisode {
            episode_id: "ep-1-3".into(),
            season_number: 1,
            episode_number: 3,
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
    assert_eq!((odd[0].season_number, odd[0].episode_number), (-1, 4));
    // An accepted episode of another title is not the target's.
    assert_eq!(episode_ids(title(&facts[5], "series-harbor")), ["ep-1-2"]);
    // An anime title is a series with episodes.
    let anime = title(&facts[6], "anime-dawn");
    assert_eq!(anime.kind, LocalTitleKind::Series);
    assert_eq!(episode_ids(anime), ["ep-dawn"]);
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

    let fillers = (0..995)
        .map(|index| {
            (
                format!("filler offer {index}"),
                format!("tt{:07}", 1_000_000 + index),
            )
        })
        .collect::<Vec<_>>();
    let mut full = every_read(&amber, &harbor, &nothing);
    for (index, (filler_form, tvg_id)) in fillers.iter().enumerate() {
        full.push(plain(if index % 2 == 0 {
            film(filler_form, Some(2000), Some(tvg_id.as_str()))
        } else {
            episode(filler_form, 1, 1, None)
        }));
    }
    assert_eq!(full.len(), 1_000);
    let (full_facts, full_statements) = store
        .collect_counted(&full)
        .await
        .expect("a full batch should read");

    assert_eq!(small_statements, STATEMENTS_PER_BATCH);
    assert_eq!(full_statements, STATEMENTS_PER_BATCH);
    assert_eq!(full_facts[..small.len()], small_facts[..]);
    assert!(full_facts[small.len()..].iter().all(|facts| {
        facts.titles().is_empty() && facts.titles_under_form() == 0 && facts.titles_with_imdb() == 0
    }));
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

/// `sql` with each placeholder replaced by the quoted value in order. The
/// values are fixed test literals without quotes.
fn inline(sql: &str, values: &[&str]) -> String {
    let mut parts = sql.split("{}");
    let mut rendered = parts.next().unwrap_or_default().to_owned();
    let mut values = values.iter();
    for part in parts {
        let value = values.next().expect("a value for each placeholder");
        rendered.push_str(&format!("'{value}'"));
        rendered.push_str(part);
    }
    assert!(values.next().is_none(), "a placeholder for each value");
    rendered
}

async fn explain(datastore: &StoreDatastore, sql: &str) -> Vec<String> {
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
            sqlx::raw_sql("SET LOCAL enable_seqscan = off")
                .execute(&mut *tx)
                .await
                .expect("sequential scans off");
            sqlx::query_scalar(sqlx::AssertSqlSafe(format!("EXPLAIN {sql}")))
                .fetch_all(&mut *tx)
                .await
                .expect("postgres plan should read")
        }
    }
}

/// Where one read must search.
struct Expected {
    /// The table as SQLite names it in the plan (its alias when it has one).
    sqlite_table: &'static str,
    /// Text of the SQLite search line: the index, or the key it seeks.
    sqlite_search: &'static str,
    /// The table name PostgreSQL scans.
    postgres_table: &'static str,
    /// The index PostgreSQL must use.
    postgres_index: &'static str,
}

async fn assert_plan(
    datastore: &StoreDatastore,
    read: &str,
    sql: &str,
    values: &[&str],
    expected: &Expected,
) {
    let plan = explain(datastore, &inline(sql, values)).await;
    match datastore {
        StoreDatastore::Sqlite { .. } => {
            let table = expected.sqlite_table;
            assert!(
                plan.iter().any(|line| {
                    line.split_whitespace().take(2).eq(["SEARCH", table])
                        && line.contains(expected.sqlite_search)
                }),
                "{read}: {table} should be searched by {}: {plan:#?}",
                expected.sqlite_search
            );
            assert!(
                !plan
                    .iter()
                    .any(|line| line.split_whitespace().take(2).eq(["SCAN", table])),
                "{read}: {table} is scanned: {plan:#?}"
            );
        }
        StoreDatastore::Postgres { .. } => {
            assert!(
                plan.iter()
                    .any(|line| line.contains(expected.postgres_index)),
                "{read}: {} should be used: {plan:#?}",
                expected.postgres_index
            );
            let scan = format!("Seq Scan on {}", expected.postgres_table);
            assert!(
                !plan.iter().any(|line| line.contains(&scan)),
                "{read}: {scan}: {plan:#?}"
            );
        }
    }
}

async fn every_read_uses_its_index(datastore: StoreDatastore) {
    seed_every_read(&datastore).await;
    let ds = &datastore;

    assert_plan(
        ds,
        "lookup form",
        &form_sql(2),
        &["movie", "amber road", "harbor lights"],
        &Expected {
            sqlite_table: "title_search_terms",
            sqlite_search: "idx_title_search_terms_facet_match_term",
            postgres_table: "title_search_terms",
            postgres_index: "idx_title_search_terms_facet_match_term",
        },
    )
    .await;
    assert_plan(
        ds,
        "imdb",
        &imdb_sql(2),
        &["tt0000101", "0000101"],
        &Expected {
            sqlite_table: "e",
            sqlite_search: "idx_title_external_ids_source_value_nocase",
            postgres_table: "title_external_ids",
            postgres_index: "idx_title_external_ids_source_value_nocase",
        },
    )
    .await;
    assert_plan(
        ds,
        "titles",
        &titles_sql(2),
        &["movie-amber", "series-harbor"],
        &Expected {
            sqlite_table: "titles",
            sqlite_search: "(id=?)",
            postgres_table: "titles",
            postgres_index: "titles_pkey",
        },
    )
    .await;
    assert_plan(
        ds,
        "titles' imdb ids",
        &title_imdb_sql(2),
        &["movie-amber", "series-harbor"],
        &Expected {
            sqlite_table: "title_external_ids",
            sqlite_search: "idx_title_external_ids_title_id",
            postgres_table: "title_external_ids",
            postgres_index: "idx_title_external_ids_title_id",
        },
    )
    .await;
    assert_plan(
        ds,
        "episodes by number",
        &numbered_episodes_sql(1, 1, 2),
        &["series-harbor", "1", "2", "3"],
        &Expected {
            sqlite_table: "episodes",
            sqlite_search: "idx_episodes_title",
            postgres_table: "episodes",
            postgres_index: "idx_episodes_title",
        },
    )
    .await;
    assert_plan(
        ds,
        "accepted episodes",
        &accepted_episodes_sql(2),
        &["ep-1-2", "ep-1-3"],
        &Expected {
            sqlite_table: "episodes",
            sqlite_search: "(id=?)",
            postgres_table: "episodes",
            postgres_index: "episodes_pkey",
        },
    )
    .await;
    assert_plan(
        ds,
        "film files",
        &movie_files_sql(1),
        &["movie-amber"],
        &Expected {
            sqlite_table: "media_files",
            sqlite_search: "idx_media_files_title_path_size",
            postgres_table: "media_files",
            postgres_index: "idx_media_files_title_path_size",
        },
    )
    .await;
    assert_plan(
        ds,
        "episode files",
        &episode_files_sql(2),
        &["ep-1-2", "ep-1-3"],
        &Expected {
            sqlite_table: "m",
            sqlite_search: "idx_file_episode_map_episode",
            postgres_table: "file_episode_map",
            postgres_index: "idx_file_episode_map_episode",
        },
    )
    .await;
}
