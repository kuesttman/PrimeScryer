//! The duration check's two reads, on both engines: the same titles in the
//! catalog's order, without repeats across pages, and served by the indexes.

use scryer_application::identify::duration_page::{DurationCandidate, DurationCursor};

use super::catalog_order_tests::fixture_title;
use super::duration_reads::{candidates_sql, files_sql};
use super::*;

async fn exec(datastore: &StoreDatastore, sql: &str, args: Vec<SqlArg>) {
    SqlRuntime::execute_write(datastore, "duration_reads_fixture", sql, args)
        .await
        .unwrap_or_else(|error| panic!("fixture statement failed: {error}\n{sql}"));
}

struct Seed {
    datastore: StoreDatastore,
    store: TitleStore,
}

impl Seed {
    async fn title(&self, id: &str, name: &str, year: Option<i32>, runtime: Option<i32>) {
        self.title_of(MediaFacet::Movie, id, name, year, runtime)
            .await;
    }

    async fn title_of(
        &self,
        facet: MediaFacet,
        id: &str,
        name: &str,
        year: Option<i32>,
        runtime: Option<i32>,
    ) {
        let library = scryer_domain::default_library_id_for_facet(&facet);
        let mut title = fixture_title(id, name, year);
        title.root_folder_id = SqlRuntime::fetch_optional(
            self.datastore.read_exec(),
            "SELECT id FROM library_roots WHERE library_id = {} LIMIT 1",
            &[SqlArg::Text(library.clone())],
        )
        .await
        .unwrap()
        .unwrap()
        .text("id")
        .unwrap();
        title.library_id = library;
        title.facet = facet;
        title.runtime_minutes = runtime;
        title.aliases = vec![format!("{name} alias")];
        TitleRepository::create(&self.store, title).await.unwrap();
    }

    async fn file(&self, id: &str, title_id: &str, path: &str, seconds: Option<i64>) {
        exec(
            &self.datastore,
            "INSERT INTO media_files (id, title_id, file_path, size_bytes, scan_status, role,
                                      duration_seconds, edition, created_at)
             VALUES ({}, {}, {}, 1, 'scanned', 'primary', {}, 'Extended',
                     '2026-01-01T00:00:00Z')",
            vec![
                SqlArg::Text(id.into()),
                SqlArg::Text(title_id.into()),
                SqlArg::Text(path.into()),
                SqlArg::OptI64(seconds),
            ],
        )
        .await;
    }

    async fn page(&self, after: Option<&DurationCursor>, limit: usize) -> Vec<DurationCandidate> {
        let library = scryer_domain::default_library_id_for_facet(&MediaFacet::Movie);
        self.store
            .list_duration_candidates(&library, after, limit)
            .await
            .unwrap()
    }
}

fn ids(page: &[DurationCandidate]) -> Vec<&str> {
    page.iter()
        .map(|candidate| candidate.cursor.title_id.as_str())
        .collect()
}

async fn assert_duration_reads(datastore: StoreDatastore) {
    let seed = Seed {
        store: TitleStore::new(datastore.clone()),
        datastore,
    };
    // Ties on every part of the order: name, then year, a missing year, and
    // the id. Expected catalog order follows.
    let suspects = [
        ("t-a", "Amber", Some(1999)),
        ("t-b1", "Basalt", Some(1999)),
        ("t-b2", "Basalt", Some(1999)),
        ("t-b3", "Basalt", Some(2020)),
        ("t-b4", "Basalt", None),
        ("t-b5", "Basalt", None),
        ("t-c", "The Cobalt", Some(2001)),
    ];
    // One suspect carries a damaged, enormous measurement.
    let seconds = |id: &str| if id == "t-c" { i64::MAX } else { 140 * 60 };
    for (id, name, year) in suspects.iter().rev() {
        seed.title(id, name, *year, Some(100)).await;
        seed.file(
            &format!("f-{id}"),
            id,
            &format!("/library/{id}/movie.mkv"),
            Some(seconds(id)),
        )
        .await;
    }

    // At the limit, unmeasured, without a runtime, only a recycled file, and
    // a series: none of them is read.
    for (id, runtime, seconds, path) in [
        ("t-inside", Some(100), Some(112 * 60), "/library/x/a.mkv"),
        ("t-floor", Some(60), Some(70 * 60), "/library/x/b.mkv"),
        ("t-unmeasured", Some(100), None, "/library/x/c.mkv"),
        ("t-zero", Some(100), Some(0), "/library/x/d.mkv"),
        ("t-no-runtime", None, Some(140 * 60), "/library/x/e.mkv"),
        (
            "t-zero-runtime",
            Some(0),
            Some(140 * 60),
            "/library/x/f.mkv",
        ),
        (
            "t-recycled",
            Some(100),
            Some(140 * 60),
            "/library/.scryer-recycle/g.mkv",
        ),
    ] {
        seed.title(id, "Basalt", Some(1999), runtime).await;
        seed.file(&format!("f-{id}"), id, path, seconds).await;
    }
    seed.title_of(MediaFacet::Series, "t-series", "Basalt", None, Some(100))
        .await;
    seed.file("f-series", "t-series", "/series/s/e.mkv", Some(140 * 60))
        .await;

    let expected = suspects.map(|(id, _, _)| id);
    let all = seed.page(None, 100).await;
    assert_eq!(ids(&all), expected);
    assert_eq!(all[0].runtime_minutes, 100);
    assert!(all[0].aliases.iter().any(|alias| alias == "Amber alias"));

    for size in 1..=3 {
        let mut seen = Vec::new();
        let mut after = None;
        loop {
            let page = seed.page(after.as_ref(), size).await;
            let Some(last) = page.last() else {
                break;
            };
            after = Some(last.cursor.clone());
            seen.extend(page.into_iter().map(|candidate| candidate.cursor.title_id));
        }
        assert_eq!(seen, expected, "page size {size}");
    }

    seed.file(
        "f-t-a-old",
        "t-a",
        "/library/.scryer-recycle/old.mkv",
        Some(60),
    )
    .await;
    let library = scryer_domain::default_library_id_for_facet(&MediaFacet::Movie);
    let files = seed
        .store
        .list_duration_files(&library, &["t-a".to_string(), "t-b1".to_string()])
        .await
        .unwrap();
    assert_eq!(files.len(), 2);
    assert_eq!(files[0].title_id, "t-a");
    assert_eq!(files[0].file.file_id, "f-t-a");
    assert_eq!(files[0].file.file_name, "movie.mkv");
    assert_eq!(files[0].file.duration_seconds, Some(140 * 60));
    assert_eq!(files[0].file.edition.as_deref(), Some("Extended"));
    assert!(
        seed.store
            .list_duration_files(&library, &[])
            .await
            .unwrap()
            .is_empty()
    );
    // A title that left the library between the two reads shows nothing.
    assert!(
        seed.store
            .list_duration_files("another-library", &["t-a".to_string()])
            .await
            .unwrap()
            .is_empty()
    );
}

async fn sqlite_datastore() -> StoreDatastore {
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    scryer_infrastructure_datastore::migrations::replay_source_catalog_for_fresh_install(
        &pool, None, true,
    )
    .await
    .unwrap();
    StoreDatastore::sqlite(pool, std::sync::Arc::new(tokio::sync::Mutex::new(())))
}

#[tokio::test]
async fn sqlite_duration_reads_page_in_catalog_order() {
    assert_duration_reads(sqlite_datastore().await).await;
}

#[tokio::test]
async fn postgres_duration_reads_page_in_catalog_order() {
    let Ok(url) = std::env::var("SCRYER_TEST_POSTGRES_URL") else {
        eprintln!("skipped: SCRYER_TEST_POSTGRES_URL must name an isolated test database");
        return;
    };
    let admin = sqlx::PgPool::connect(&url).await.unwrap();
    let schema = format!("duration_reads_{}", uuid::Uuid::new_v4().simple());
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!("CREATE SCHEMA {schema}")))
        .execute(&admin)
        .await
        .unwrap();
    let options: sqlx::postgres::PgConnectOptions = url.parse().unwrap();
    let pool = sqlx::postgres::PgPoolOptions::new()
        .connect_with(options.options([("search_path", schema.as_str())]))
        .await
        .unwrap();
    scryer_infrastructure_datastore::postgres::replay_source_catalog_for_fresh_install(&pool, None)
        .await
        .unwrap();
    assert_duration_reads(StoreDatastore::Postgres { pool: pool.clone() }).await;
    pool.close().await;
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!("DROP SCHEMA {schema} CASCADE")))
        .execute(&admin)
        .await
        .unwrap();
}

async fn sqlite_plan(datastore: &StoreDatastore, sql: &str, args: &[SqlArg]) -> Vec<String> {
    SqlRuntime::fetch_all(
        datastore.read_exec(),
        &format!("EXPLAIN QUERY PLAN {sql}"),
        args,
    )
    .await
    .unwrap()
    .iter()
    .map(|row| row.text("detail").unwrap())
    .collect()
}

#[tokio::test]
async fn sqlite_duration_reads_use_the_catalog_and_file_indexes() {
    let datastore = sqlite_datastore().await;
    let library = scryer_domain::default_library_id_for_facet(&MediaFacet::Movie);
    let cursor = DurationCursor {
        sort_key: "m".into(),
        tie_key: "m".into(),
        year: Some(2000),
        title_id: "t".into(),
    };
    for after in [None, Some(&cursor)] {
        let (sql, args) = candidates_sql(TitleCatalogSqlDialect::Sqlite, &library, after, 51);
        let plan = sqlite_plan(&datastore, &sql, &args).await;
        for index in [
            "idx_titles_library_catalog_order_asc",
            "idx_media_files_title",
        ] {
            assert!(
                plan.iter().any(|detail| detail.contains(index)),
                "{index}: {plan:?}"
            );
        }
        assert!(
            !plan.iter().any(|detail| detail.contains("TEMP B-TREE")),
            "{plan:?}"
        );
    }
    let (sql, args) = files_sql(TitleCatalogSqlDialect::Sqlite, &library, &["t".to_string()]);
    let plan = sqlite_plan(&datastore, &sql, &args).await;
    assert!(
        plan.iter()
            .any(|detail| detail.contains("idx_media_files_title")),
        "{plan:?}"
    );
}
