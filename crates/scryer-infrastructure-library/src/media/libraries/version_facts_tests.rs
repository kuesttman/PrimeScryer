//! The versions report's reads against real databases, on SQLite and on
//! PostgreSQL (`SCRYER_TEST_POSTGRES_URL`), with the full migration set
//! replayed. Each scenario runs on both engines with the same expectations,
//! so the two read the same facts. Titles are written through the title
//! repository; episodes, files, links and scan items are written with SQL.

use std::sync::Arc;

use chrono::{TimeZone, Utc};
use scryer_application::{MediaFileRepository, TitleRepository};
use scryer_domain::{MediaFacet, Title};
use scryer_infrastructure_sql::compressed_blob::compress_text;

use super::*;
use crate::media::id_list_statements::lower_max_binds_for_tests;
use crate::media::search::media_file_store::MediaFileStore;
use crate::media::titles::store::TitleStore;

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
    let schema = format!("version_facts_{}", uuid::Uuid::new_v4().simple());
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
    titles_with_several_versions_are_listed_by_name,
    episodes_with_several_files_are_listed_with_their_links,
    pages_follow_the_cursor_and_the_file_budget,
    statements_do_not_grow_with_the_page,
    facts_are_read_as_the_catalog_stores_them,
    audio_languages_match_the_full_decode_of_a_file,
    every_read_uses_its_index,
);

// --- fixtures -------------------------------------------------------------

async fn run(datastore: &StoreDatastore, sql: &str, args: Vec<SqlArg>) {
    SqlRuntime::execute_write(datastore, "version_facts_fixture", sql, args)
        .await
        .unwrap_or_else(|error| panic!("fixture statement failed: {error}\n{sql}"));
}

fn text(value: &str) -> SqlArg {
    SqlArg::Text(value.to_owned())
}

fn movies() -> String {
    scryer_domain::default_library_id_for_facet(&MediaFacet::Movie)
}

fn series() -> String {
    scryer_domain::default_library_id_for_facet(&MediaFacet::Series)
}

async fn root_for(datastore: &StoreDatastore, library_id: &str) -> String {
    SqlRuntime::fetch_optional(
        datastore.read_exec(),
        "SELECT id FROM library_roots WHERE library_id = {} LIMIT 1",
        &[text(library_id)],
    )
    .await
    .expect("library roots should read")
    .expect("a fresh install has a root for each default library")
    .text("id")
    .expect("root id")
}

fn fixture_title(id: &str, name: &str, facet: MediaFacet) -> Title {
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
        year: None,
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

/// A title written through the repository, in its facet's default library.
async fn add_title(datastore: &StoreDatastore, id: &str, name: &str, facet: MediaFacet) {
    let mut title = fixture_title(id, name, facet);
    title.root_folder_id = root_for(datastore, &title.library_id).await;
    TitleRepository::create(&TitleStore::new(datastore.clone()), title)
        .await
        .expect("fixture title should be created");
}

async fn add_episode(datastore: &StoreDatastore, id: &str, title_id: &str, number: &str) {
    run(
        datastore,
        "INSERT INTO episodes (id, title_id, episode_type, season_number, episode_number,
                               created_at)
         VALUES ({}, {}, 'standard', '1', {}, '2026-01-01T00:00:00Z')",
        vec![text(id), text(title_id), text(number)],
    )
    .await;
}

/// A stored file. Everything but its id and title has a default.
struct File<'a> {
    id: &'a str,
    title: &'a str,
    role: &'a str,
    slot: &'a str,
    quality: Option<&'a str>,
    resolution: Option<&'a str>,
    edition: Option<&'a str>,
    size: i64,
}

fn file<'a>(id: &'a str, title: &'a str) -> File<'a> {
    File {
        id,
        title,
        role: "primary",
        slot: "",
        quality: None,
        resolution: None,
        edition: None,
        size: 100,
    }
}

async fn add_file(datastore: &StoreDatastore, file: File<'_>) {
    run(
        datastore,
        "INSERT INTO media_files (id, title_id, file_path, size_bytes, scan_status, created_at,
                                  role, profile_slot, quality_id, resolution, edition)
         VALUES ({}, {}, {}, {}, 'scanned', '2026-01-01T00:00:00Z', {}, {}, {}, {}, {})",
        vec![
            text(file.id),
            text(file.title),
            SqlArg::Text(format!("/synthetic/{}/{}.mkv", file.title, file.id)),
            SqlArg::I64(file.size),
            text(file.role),
            text(file.slot),
            SqlArg::OptText(file.quality.map(str::to_owned)),
            SqlArg::OptText(file.resolution.map(str::to_owned)),
            SqlArg::OptText(file.edition.map(str::to_owned)),
        ],
    )
    .await;
}

/// A plain file of `title`, primary unless `additional`.
async fn add_plain_file(datastore: &StoreDatastore, id: &str, title: &str, additional: bool) {
    let role = if additional { "additional" } else { "primary" };
    add_file(
        datastore,
        File {
            role,
            ..file(id, title)
        },
    )
    .await;
}

async fn link(datastore: &StoreDatastore, file_id: &str, episode_id: &str, role: &str, slot: &str) {
    run(
        datastore,
        "INSERT INTO file_episode_map (file_id, episode_id, role, profile_slot)
         VALUES ({}, {}, {}, {})",
        vec![text(file_id), text(episode_id), text(role), text(slot)],
    )
    .await;
}

async fn add_analysis(datastore: &StoreDatastore, file_id: &str, stored: Vec<u8>) {
    run(
        datastore,
        "INSERT INTO media_file_analyses (media_file_id, analysis) VALUES ({}, {})",
        vec![text(file_id), SqlArg::OptBytes(Some(stored))],
    )
    .await;
}

fn compressed(json: &str) -> Vec<u8> {
    compress_text(json, MEDIA_ANALYSIS_MAX_BYTES).expect("analysis should compress")
}

/// A folder a scan recorded for `title_id`.
async fn add_scan_item(
    datastore: &StoreDatastore,
    id: &str,
    title_id: &str,
    library_id: &str,
    status: &str,
    reason: &str,
) {
    run(
        datastore,
        "INSERT INTO library_scan_unmatched_items
             (id, library_id, facet, title_id, scan_session_id, scan_root, item_path,
              display_name, query, reason_code, search_attempts_json, status, size_bytes,
              created_at, updated_at)
         VALUES ({}, {}, 'movie', {}, 'scan-session', '/synthetic', {}, {}, {}, {}, '[]', {}, 5,
                 '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
        vec![
            text(id),
            text(library_id),
            text(title_id),
            SqlArg::Text(format!("/synthetic/outside/{id}")),
            text(id),
            text(id),
            text(reason),
            text(status),
        ],
    )
    .await;
}

async fn add_outside_folder(datastore: &StoreDatastore, id: &str, title_id: &str, library: &str) {
    add_scan_item(
        datastore,
        id,
        title_id,
        library,
        "pending",
        VERSION_OUTSIDE_FOLDER_SCAN_REASON,
    )
    .await;
}

/// A fixed key in the generated form, one per name.
fn key(name: &str) -> ProfileSlot {
    let hex = name
        .bytes()
        .take(8)
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    ProfileSlot::parse_added(&format!("q{hex:0<16}")).expect("generated form")
}

/// The film library: `two`, `out`, `dup-a` and `dup-b` are listed, in that
/// order; `one`, `lnk` and `ign` are not.
async fn seed_films(datastore: &StoreDatastore) {
    let ds = datastore;
    let movies = movies();
    let uhd = key("uhd");

    // One file: not a title with several versions.
    add_title(ds, "one", "Amber", MediaFacet::Movie).await;
    add_plain_file(ds, "one-a", "one", false).await;

    // Two files, the second under an added quality profile.
    add_title(ds, "two", "beacon", MediaFacet::Movie).await;
    add_file(
        ds,
        File {
            resolution: Some("1080p"),
            size: 700,
            ..file("two-a", "two")
        },
    )
    .await;
    add_file(
        ds,
        File {
            role: "additional",
            slot: uhd.as_str(),
            quality: Some("2160P"),
            resolution: Some("2160p"),
            edition: Some("Extended"),
            size: 900,
            ..file("two-b", "two")
        },
    )
    .await;

    // Its own file and a film linked to a series: one version.
    add_title(ds, "lnk", "Cinder", MediaFacet::Movie).await;
    add_plain_file(ds, "lnk-a", "lnk", false).await;
    add_plain_file(ds, "lnk-b", "lnk", true).await;
    add_title(ds, "host", "Quartz", MediaFacet::Series).await;
    run(
        ds,
        "INSERT INTO movie_entities (id, title, created_at, updated_at)
         VALUES ('entity-1', 'Synthetic Interlude', '2026-01-01T00:00:00Z',
                 '2026-01-01T00:00:00Z')",
        vec![],
    )
    .await;
    run(
        ds,
        "INSERT INTO series_movie_links (id, series_title_id, movie_entity_id, created_at,
                                         updated_at)
         VALUES ('link-1', 'host', 'entity-1', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
        vec![],
    )
    .await;
    run(
        ds,
        "INSERT INTO file_series_movie_link_map (file_id, series_movie_link_id)
         VALUES ('lnk-b', 'link-1')",
        vec![],
    )
    .await;

    // One file and a second folder a scan found.
    add_title(ds, "out", "Dune", MediaFacet::Movie).await;
    add_plain_file(ds, "out-a", "out", false).await;
    add_outside_folder(ds, "outside-out", "out", &movies).await;

    // One file, a folder the operator dismissed and an item of another kind.
    add_title(ds, "ign", "Ember", MediaFacet::Movie).await;
    add_plain_file(ds, "ign-a", "ign", false).await;
    add_scan_item(
        ds,
        "ignored-ign",
        "ign",
        &movies,
        "ignored",
        VERSION_OUTSIDE_FOLDER_SCAN_REASON,
    )
    .await;
    add_scan_item(ds, "other-ign", "ign", &movies, "pending", "no_match").await;

    // Two titles whose names differ only by case: ordered by id.
    add_title(ds, "dup-b", "garnet", MediaFacet::Movie).await;
    add_title(ds, "dup-a", "Garnet", MediaFacet::Movie).await;
    for title in ["dup-a", "dup-b"] {
        add_plain_file(ds, &format!("{title}-1"), title, false).await;
        add_plain_file(ds, &format!("{title}-2"), title, true).await;
    }
}

/// The series library: `ser`, `dbl` and `sout` are listed, in that order;
/// `sng`, `mul` and `host` (when [`seed_films`] ran) are not.
async fn seed_series(datastore: &StoreDatastore) {
    let ds = datastore;
    let dub = key("dub");

    // Episodes 1 and 10 have two files, episode 2 has one.
    add_title(ds, "ser", "Harbor", MediaFacet::Series).await;
    for number in ["1", "2", "10"] {
        add_episode(ds, &format!("ser-e{number}"), "ser", number).await;
    }
    for id in ["ser-a", "ser-b", "ser-c", "ser-d", "ser-e"] {
        add_plain_file(ds, id, "ser", false).await;
    }
    link(ds, "ser-a", "ser-e1", "primary", "").await;
    link(ds, "ser-b", "ser-e1", "primary", dub.as_str()).await;
    link(ds, "ser-c", "ser-e2", "primary", "").await;
    link(ds, "ser-d", "ser-e10", "primary", "").await;
    link(ds, "ser-e", "ser-e10", "additional", "").await;

    // Two episodes with one file each.
    add_title(ds, "sng", "Iris", MediaFacet::Series).await;
    for number in ["1", "2"] {
        add_episode(ds, &format!("sng-e{number}"), "sng", number).await;
        add_plain_file(ds, &format!("sng-f{number}"), "sng", false).await;
        link(
            ds,
            &format!("sng-f{number}"),
            &format!("sng-e{number}"),
            "primary",
            "",
        )
        .await;
    }

    // One file that covers two episodes.
    add_title(ds, "mul", "Jade", MediaFacet::Series).await;
    add_plain_file(ds, "mul-a", "mul", false).await;
    for number in ["1", "2"] {
        add_episode(ds, &format!("mul-e{number}"), "mul", number).await;
        link(ds, "mul-a", &format!("mul-e{number}"), "primary", "").await;
    }

    // A file that covers two episodes and a second file for the first.
    add_title(ds, "dbl", "Kelp", MediaFacet::Series).await;
    add_plain_file(ds, "dbl-a", "dbl", false).await;
    add_plain_file(ds, "dbl-b", "dbl", false).await;
    for number in ["1", "2"] {
        add_episode(ds, &format!("dbl-e{number}"), "dbl", number).await;
        link(ds, "dbl-a", &format!("dbl-e{number}"), "primary", "").await;
    }
    link(ds, "dbl-b", "dbl-e1", "additional", "").await;

    // One file an episode and a second folder a scan found.
    add_title(ds, "sout", "Lumen", MediaFacet::Series).await;
    add_episode(ds, "sout-e1", "sout", "1").await;
    add_plain_file(ds, "sout-a", "sout", false).await;
    link(ds, "sout-a", "sout-e1", "primary", "").await;
    add_outside_folder(ds, "outside-sout", "sout", &series()).await;
}

// --- reading --------------------------------------------------------------

fn request(library_id: &str, titles: usize, files: usize) -> VersionFactsRequest {
    VersionFactsRequest {
        library_id: library_id.to_owned(),
        after: None,
        titles,
        files,
    }
}

async fn page(datastore: &StoreDatastore, request: &VersionFactsRequest) -> VersionFactsPage {
    read_page(datastore, request)
        .await
        .expect("a page of versions should read")
}

fn ids(page: &VersionFactsPage) -> Vec<&str> {
    page.titles
        .iter()
        .map(|title| title.title_id.as_str())
        .collect()
}

fn title<'p>(page: &'p VersionFactsPage, id: &str) -> &'p VersionTitleFacts {
    page.titles
        .iter()
        .find(|title| title.title_id == id)
        .unwrap_or_else(|| panic!("title {id} should be listed"))
}

/// A file of a unit as `(file, role, key)`.
type UnitFile<'t> = (&'t str, PlanFileRole, &'t str);

/// A title's units as `(episode id or "film", [(file, role, key)])`.
fn units(title: &VersionTitleFacts) -> Vec<(&str, Vec<UnitFile<'_>>)> {
    title
        .units
        .iter()
        .map(|unit| {
            (
                unit.key.episode_id.as_deref().unwrap_or("film"),
                unit.files
                    .iter()
                    .map(|file| (file.file_id.as_str(), file.role, file.profile_slot.as_str()))
                    .collect(),
            )
        })
        .collect()
}

/// Every page of `library_id` read one after the other.
async fn walk(
    datastore: &StoreDatastore,
    library_id: &str,
    titles: usize,
    files: usize,
) -> Vec<VersionFactsPage> {
    let mut pages = Vec::new();
    let mut request = request(library_id, titles, files);
    // More pages than the fixtures have titles is a cursor that does not
    // advance.
    for _ in 0..64 {
        let page = page(datastore, &request).await;
        request.after = page.next.clone();
        pages.push(page);
        if request.after.is_none() {
            return pages;
        }
    }
    panic!("the cursor does not reach the end of the library");
}

// --- scenarios ------------------------------------------------------------

async fn titles_with_several_versions_are_listed_by_name(datastore: StoreDatastore) {
    seed_films(&datastore).await;
    let uhd = key("uhd");

    let page = page(&datastore, &request(&movies(), 50, 500)).await;

    assert_eq!(ids(&page), ["two", "out", "dup-a", "dup-b"]);
    assert_eq!(page.next, None);
    assert_eq!(
        page.titles
            .iter()
            .map(|title| (title.title_name.as_str(), title.name_key.as_str()))
            .collect::<Vec<_>>(),
        [
            ("beacon", "beacon"),
            ("Dune", "dune"),
            ("Garnet", "garnet"),
            ("garnet", "garnet"),
        ]
    );
    assert_eq!(
        units(title(&page, "two")),
        [(
            "film",
            vec![
                ("two-a", PlanFileRole::Primary, ""),
                ("two-b", PlanFileRole::Additional, uhd.as_str()),
            ]
        )]
    );
    assert!(title(&page, "two").outside_folders.is_empty());
    // The file the title has in its own folder is listed beside the folder
    // the scan found.
    assert_eq!(
        units(title(&page, "out")),
        [("film", vec![("out-a", PlanFileRole::Primary, "")])]
    );
    assert_eq!(
        title(&page, "out").outside_folders,
        [VersionOutsideFolder {
            item_id: "outside-out".into(),
            item_path: "/synthetic/outside/outside-out".into(),
            size_bytes: Some(5),
        }]
    );

    assert_eq!(
        read_totals(&datastore, &movies()).await.expect("totals"),
        VersionFactsTotals {
            titles: 4,
            titles_with_outside_folder: 1,
        }
    );
    // Another library's titles are not counted, and an unknown one has none.
    assert_eq!(
        read_totals(&datastore, &series()).await.expect("totals"),
        VersionFactsTotals::default()
    );
    assert_eq!(
        page_of_unknown_library(&datastore).await,
        VersionFactsPage::default()
    );
}

async fn page_of_unknown_library(datastore: &StoreDatastore) -> VersionFactsPage {
    page(datastore, &request("no-such-library", 50, 500)).await
}

async fn episodes_with_several_files_are_listed_with_their_links(datastore: StoreDatastore) {
    seed_series(&datastore).await;
    let dub = key("dub");

    let page = page(&datastore, &request(&series(), 50, 500)).await;

    assert_eq!(ids(&page), ["ser", "dbl", "sout"]);
    assert_eq!(page.next, None);
    // Only the episodes with more than one file, by number as text, with
    // the role and the quality profile of each link, not of the file's row.
    assert_eq!(
        units(title(&page, "ser")),
        [
            (
                "ser-e1",
                vec![
                    ("ser-a", PlanFileRole::Primary, ""),
                    ("ser-b", PlanFileRole::Primary, dub.as_str()),
                ]
            ),
            (
                "ser-e10",
                vec![
                    ("ser-d", PlanFileRole::Primary, ""),
                    ("ser-e", PlanFileRole::Additional, ""),
                ]
            ),
        ]
    );
    let first = &title(&page, "ser").units[0].key;
    assert_eq!(first.season_number.as_deref(), Some("1"));
    assert_eq!(first.episode_number.as_deref(), Some("1"));
    // The file of two episodes is a version only where another file is.
    assert_eq!(
        units(title(&page, "dbl")),
        [(
            "dbl-e1",
            vec![
                ("dbl-a", PlanFileRole::Primary, ""),
                ("dbl-b", PlanFileRole::Additional, ""),
            ]
        )]
    );
    // A series listed for a second folder has no episode to show.
    assert!(title(&page, "sout").units.is_empty());
    assert_eq!(title(&page, "sout").outside_folders.len(), 1);

    assert_eq!(
        read_totals(&datastore, &series()).await.expect("totals"),
        VersionFactsTotals {
            titles: 3,
            titles_with_outside_folder: 1,
        }
    );
}

async fn pages_follow_the_cursor_and_the_file_budget(datastore: StoreDatastore) {
    seed_films(&datastore).await;
    seed_series(&datastore).await;
    let whole = page(&datastore, &request(&movies(), 50, 500)).await;

    // One title a page: the cursor passes between the two titles of one
    // name, and the last page says it is the last.
    let single = walk(&datastore, &movies(), 1, 500).await;
    assert_eq!(
        single.iter().map(ids).collect::<Vec<_>>(),
        [["two"], ["out"], ["dup-a"], ["dup-b"]]
    );
    assert_eq!(
        single
            .into_iter()
            .flat_map(|page| page.titles)
            .collect::<Vec<_>>(),
        whole.titles
    );

    // The page ends at the title that fills the budget: `two` has two
    // files and `out` one.
    let budgeted = walk(&datastore, &movies(), 50, 3).await;
    assert_eq!(
        budgeted.iter().map(ids).collect::<Vec<_>>(),
        [["two", "out"], ["dup-a", "dup-b"]]
    );
    // A budget smaller than a title still returns that title whole.
    let tight = walk(&datastore, &movies(), 50, 1).await;
    assert_eq!(tight.len(), 4);
    assert_eq!(tight[0].titles, whole.titles[..1]);

    // An episode with several files counts as two: `ser` has two of them.
    let episodes = walk(&datastore, &series(), 50, 4).await;
    assert_eq!(
        episodes.iter().map(ids).collect::<Vec<_>>(),
        [vec!["ser"], vec!["dbl", "sout"]]
    );

    // A page of zero titles or zero files is a page of one.
    let zero = page(&datastore, &request(&movies(), 0, 0)).await;
    assert_eq!(ids(&zero), ["two"]);
    assert!(zero.next.is_some());
}

/// The reads of a page whose every list has something in it.
const STATEMENTS_PER_PAGE: usize = 6;

async fn statements_do_not_grow_with_the_page(datastore: StoreDatastore) {
    seed_series(&datastore).await;
    let small_request = request(&series(), 100, 10_000);
    let (small, small_statements) = read_page_counted(&datastore, &small_request)
        .await
        .expect("a small page should read");
    assert_eq!(small.titles.len(), 3);
    assert_eq!(small_statements, STATEMENTS_PER_PAGE);

    for index in 0..30 {
        let title = format!("more-{index:02}");
        add_title(
            &datastore,
            &title,
            &format!("Mica{index:02}"),
            MediaFacet::Series,
        )
        .await;
        add_episode(&datastore, &format!("{title}-e1"), &title, "1").await;
        for (file, role) in [("a", "primary"), ("b", "additional")] {
            let file = format!("{title}-{file}");
            add_plain_file(&datastore, &file, &title, false).await;
            link(&datastore, &file, &format!("{title}-e1"), role, "").await;
        }
    }
    let (full, full_statements) = read_page_counted(&datastore, &small_request)
        .await
        .expect("a full page should read");
    assert_eq!(full.titles.len(), 33);
    assert_eq!(full_statements, STATEMENTS_PER_PAGE);

    // An id list longer than one statement accepts is read in slices, and
    // reads the same page.
    let _lowered = lower_max_binds_for_tests(3);
    let (split, split_statements) = read_page_counted(&datastore, &small_request)
        .await
        .expect("a split page should read");
    assert!(split_statements > full_statements, "{split_statements}");
    assert_eq!(split, full);
}

async fn facts_are_read_as_the_catalog_stores_them(datastore: StoreDatastore) {
    seed_films(&datastore).await;
    add_analysis(
        &datastore,
        "two-b",
        compressed(r#"{"details":{"revision":1},"audio_languages":["ja","pt"]}"#),
    )
    .await;

    let page = page(&datastore, &request(&movies(), 50, 500)).await;

    assert_eq!(
        title(&page, "two").units[0].files,
        [
            VersionFileFacts {
                file_id: "two-a".into(),
                file_path: "/synthetic/two/two-a.mkv".into(),
                profile_slot: ProfileSlot::main(),
                role: PlanFileRole::Primary,
                quality_label: None,
                resolution: Some("1080p".into()),
                edition: None,
                audio_languages: vec![],
                size_bytes: 700,
            },
            VersionFileFacts {
                file_id: "two-b".into(),
                file_path: "/synthetic/two/two-b.mkv".into(),
                profile_slot: key("uhd"),
                role: PlanFileRole::Additional,
                quality_label: Some("2160P".into()),
                resolution: Some("2160p".into()),
                edition: Some("Extended".into()),
                audio_languages: vec!["ja".into(), "pt".into()],
                size_bytes: 900,
            },
        ]
    );
}

async fn audio_languages_match_the_full_decode_of_a_file(datastore: StoreDatastore) {
    add_title(&datastore, "ana", "Onyx", MediaFacet::Movie).await;
    // (stored analysis, the audio languages it reads as)
    let cases: Vec<(Option<Vec<u8>>, &[&str])> = vec![
        (
            Some(compressed(
                r#"{"details":{"revision":1},"audio_languages":["ja","pt"]}"#,
            )),
            &["ja", "pt"],
        ),
        // Another field does not read: the languages still do.
        (
            Some(compressed(
                r#"{"audio_streams":"not a list","audio_languages":["fr"],"dovi_profile":5}"#,
            )),
            &["fr"],
        ),
        // A field given twice reads as its last value.
        (
            Some(compressed(
                r#"{"audio_languages":["en"],"audio_languages":["de"]}"#,
            )),
            &["de"],
        ),
        // Not a document, a cut document and languages that are not a list.
        (Some(compressed(r#"[{"audio_languages":["en"]}]"#)), &[]),
        (Some(compressed("{\"audio_languages\":[\"en\"]")), &[]),
        (Some(compressed(r#"{"audio_languages":"en"}"#)), &[]),
        // A document stored before analyses were compressed.
        (
            Some(br#"{"audio_languages":["it"],"dovi_profile":7.0}"#.to_vec()),
            &["it"],
        ),
        // A damaged frame: the magic and then garbage.
        (
            Some([0x28, 0xB5, 0x2F, 0xFD, 0x00, 0x01, 0x02, 0x03].to_vec()),
            &[],
        ),
        (None, &[]),
    ];
    for (index, (stored, _)) in cases.iter().enumerate() {
        let id = format!("ana-{index}");
        add_plain_file(&datastore, &id, "ana", index > 0).await;
        if let Some(stored) = stored {
            add_analysis(&datastore, &id, stored.clone()).await;
        }
    }

    let page = page(&datastore, &request(&movies(), 50, 500)).await;
    let read = &title(&page, "ana").units[0].files;
    assert_eq!(read.len(), cases.len());
    for (index, (_, expected)) in cases.iter().enumerate() {
        assert_eq!(read[index].file_id, format!("ana-{index}"));
        assert_eq!(read[index].audio_languages, *expected, "case {index}");
    }

    // The narrow read gives what the full decode of a media file gives.
    let full = MediaFileStore::new(datastore.clone())
        .list_media_files_for_title("ana")
        .await
        .expect("the title's files should read");
    assert_eq!(full.len(), cases.len());
    for file in read {
        let decoded = full
            .iter()
            .find(|decoded| decoded.id == file.file_id)
            .expect("the same files");
        assert_eq!(
            scryer_application::normalize_detected_audio_languages(
                file.audio_languages.iter().map(String::as_str)
            ),
            decoded.audio_languages,
            "{}",
            file.file_id
        );
    }
}

// --- plans ----------------------------------------------------------------

/// `sql` with each placeholder replaced by its value in order: a number as
/// is, anything else quoted. The values are fixed test literals.
fn inline(sql: &str, values: &[&str]) -> String {
    let mut parts = sql.split("{}");
    let mut rendered = parts.next().unwrap_or_default().to_owned();
    let mut values = values.iter();
    for part in parts {
        let value = values.next().expect("a value for each placeholder");
        if value.parse::<i64>().is_ok() {
            rendered.push_str(value);
        } else {
            rendered.push_str(&format!("'{value}'"));
        }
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
            // With sequential scans priced out, one in the plan is a probe
            // no index serves.
            sqlx::raw_sql(sqlx::AssertSqlSafe(
                "SET LOCAL enable_seqscan = off".to_owned(),
            ))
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

/// The catalog tables the reads touch. None of them may be read whole.
const TABLES: [&str; 7] = [
    "titles",
    "episodes",
    "media_files",
    "media_file_analyses",
    "file_episode_map",
    "file_series_movie_link_map",
    "library_scan_unmatched_items",
];

/// Asserts how `sql` reads: on SQLite each `(alias, text)` is a `SEARCH` of
/// that alias whose line holds the text, and nothing is scanned or sorted;
/// on PostgreSQL no table is read sequentially and each of `postgres` is in
/// the plan.
async fn assert_plan(
    datastore: &StoreDatastore,
    read: &str,
    sql: &str,
    values: &[&str],
    sqlite: &[(&str, &str)],
    postgres: &[&str],
) {
    let plan = explain(datastore, &inline(sql, values)).await;
    match datastore {
        StoreDatastore::Sqlite { .. } => {
            for (alias, search) in sqlite {
                assert!(
                    plan.iter().any(|line| {
                        line.split_whitespace().take(2).eq(["SEARCH", alias])
                            && line.contains(search)
                    }),
                    "{read}: {alias} should be searched by {search}: {plan:#?}"
                );
            }
            assert!(
                !plan
                    .iter()
                    .any(|line| line.starts_with("SCAN") || line.contains("TEMP B-TREE")),
                "{read}: a table is scanned or the rows are sorted: {plan:#?}"
            );
        }
        StoreDatastore::Postgres { .. } => {
            for table in TABLES {
                let scan = format!("Seq Scan on {table}");
                assert!(
                    !plan.iter().any(|line| line.contains(&scan)),
                    "{read}: {scan}: {plan:#?}"
                );
            }
            for expected in postgres {
                assert!(
                    plan.iter().any(|line| line.contains(expected)),
                    "{read}: {expected} should be in the plan: {plan:#?}"
                );
            }
        }
    }
}

async fn every_read_uses_its_index(datastore: StoreDatastore) {
    seed_films(&datastore).await;
    seed_series(&datastore).await;
    let ds = &datastore;
    let reason = VERSION_OUTSIDE_FOLDER_SCAN_REASON;
    let movies = movies();
    let movies = movies.as_str();

    // The probes every listing statement makes for the title at hand.
    let probes = [
        ("e", "idx_episodes_title (title_id=?)"),
        ("a", "idx_media_files_title_path_size (title_id=?)"),
        ("l", "(file_id=?)"),
        ("v", "idx_episodes_title (title_id=?)"),
        ("m", "idx_file_episode_map_episode (episode_id=?)"),
        (
            "u",
            "idx_library_scan_unmatched_items_title_id (title_id=?)",
        ),
    ];

    let mut first_page = vec![("t", "idx_titles_library_name (library_id=?)")];
    first_page.extend(probes);
    assert_plan(
        ds,
        "first page",
        &page_sql(false),
        &[movies, reason, "26"],
        &first_page,
        &["idx_titles_library_name"],
    )
    .await;

    // The cursor is sought in the index, on both engines.
    let mut next_page = vec![("t", "idx_titles_library_name (library_id=? AND <expr>>?)")];
    next_page.extend(probes);
    assert_plan(
        ds,
        "next page",
        &page_sql(true),
        &[movies, "dune", "dune", "out", reason, "26"],
        &next_page,
        &["idx_titles_library_name", "ROW(lower(name), id) > ROW("],
    )
    .await;

    let mut totals = vec![("t", "(library_id=?)")];
    totals.extend(probes);
    assert_plan(
        ds,
        "totals",
        &totals_sql(),
        &[reason, movies, reason],
        &totals,
        &[],
    )
    .await;

    assert_plan(
        ds,
        "episodes with several files",
        &episodes_sql(2),
        &["ser", "dbl"],
        &[
            ("v", "idx_episodes_title (title_id=?)"),
            ("o", "idx_file_episode_map_episode (episode_id=?)"),
        ],
        &["idx_episodes_title"],
    )
    .await;
    assert_plan(
        ds,
        "files of titles without episodes",
        &film_files_sql(2),
        &["two", "out"],
        &[
            ("f", "idx_media_files_title_path_size (title_id=?)"),
            ("e", "idx_episodes_title (title_id=?)"),
            ("l", "(file_id=?)"),
        ],
        &["idx_media_files_title_path_size"],
    )
    .await;
    assert_plan(
        ds,
        "files of episodes",
        &episode_files_sql(2),
        &["ser-e1", "ser-e10"],
        &[("m", "idx_file_episode_map_episode (episode_id=?)")],
        &["idx_file_episode_map_episode"],
    )
    .await;
    assert_plan(
        ds,
        "file facts",
        &file_facts_sql(2),
        &["two-a", "two-b"],
        &[("f", "(id=?)"), ("a", "(media_file_id=?)")],
        &[],
    )
    .await;
    assert_plan(
        ds,
        "outside folders",
        &outside_folders_sql(2),
        &["out", "sout", reason],
        &[(
            "u",
            "idx_library_scan_unmatched_items_title_id (title_id=?)",
        )],
        &[],
    )
    .await;
}

#[test]
fn a_file_without_an_analysis_has_no_audio_language() {
    assert!(stored_audio_languages(None).is_empty());
    assert!(stored_audio_languages(Some(b"")).is_empty());
    assert_eq!(
        stored_audio_languages(Some(br#"{"audio_languages":["en"]}"#)),
        ["en"]
    );
}
