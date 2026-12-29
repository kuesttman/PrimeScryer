use super::*;
use crate::media::search::{media_file_store::MediaFileStore, missing_inventory};
use crate::media::titles::store::TitleStore;
use scryer_application::missing_inventory::{Filter, Paging, TitleQuery, TitleSelection, Window};
use scryer_application::{InsertMediaFileInput, MediaFileRepository, TitleRepository};
use scryer_domain::MediaFacet;
use scryer_infrastructure_datastore::{MigrationMode, postgres, ps_migrations};

async fn seed_titles(datastore: &StoreDatastore, facet: &str) {
    run(
        datastore,
        "INSERT INTO titles (id, name, facet, library_id, root_folder_id, status, created_at)
         SELECT f.id, f.id, l.facet, l.id, 'canonical_root_for_' || l.id, 'active', '2020-01-01'
           FROM libraries l CROSS JOIN (SELECT 'title-source' AS id UNION ALL SELECT 'title-destination') f
          WHERE l.facet = {} AND l.is_default",
        vec![SqlArg::Text(facet.into())],
    )
    .await;
}

async fn movie_editorial_follows_the_merge(store: &TitleMergeStore, datastore: &StoreDatastore) {
    seed_titles(datastore, "movie").await;
    insert_media_file(datastore, "cam", SOURCE, "/synthetic/cam.mkv").await;
    run(
        datastore,
        "INSERT INTO ps_missing_priorities (scope_key, title_id, updated_by, updated_at)
         VALUES ('movie:title-source', 'title-source', 'source', '2020-01-01T00:00:00.000Z')",
        vec![],
    )
    .await;
    run(
        datastore,
        "INSERT INTO ps_missing_movie_file_reviews
             (title_id, file_id, size_bytes, reason, recorded_by, recorded_at)
         VALUES ('title-source', 'cam', 100, 'CAM_REJECTED', 'source', '2020-01-01T00:00:00.000Z'),
                ('title-source', 'gone', 200, 'CUT_CONFIRMED', 'source', '2020-01-01T00:00:00.000Z'),
                ('title-destination', 'gone', 300, 'CAM_REJECTED', 'destination', '2020-01-01T00:00:00.000Z')",
        vec![],
    )
    .await;

    store
        .execute_title_merge(&plan_for(store).await)
        .await
        .unwrap();
    assert_eq!(
        text(
            datastore,
            "SELECT title_id AS value FROM media_files WHERE id = 'cam'",
            vec![]
        )
        .await
        .as_deref(),
        Some(DESTINATION)
    );
    assert_eq!(
        rows_referencing_source(datastore, "ps_missing_movie_file_reviews", "title_id").await,
        0
    );
    assert_eq!(
        rows_referencing_source(datastore, "ps_missing_priorities", "title_id").await,
        0
    );
    assert_eq!(
        text(
            datastore,
            "SELECT recorded_by AS value FROM ps_missing_movie_file_reviews
         WHERE title_id = 'title-destination' AND file_id = 'gone' AND size_bytes = 300",
            vec![]
        )
        .await
        .as_deref(),
        Some("destination")
    );
    assert_eq!(
        text(
            datastore,
            "SELECT updated_by AS value FROM ps_missing_priorities
         WHERE scope_key = 'movie:title-destination' AND title_id = 'title-destination'",
            vec![]
        )
        .await
        .as_deref(),
        Some("source")
    );
    let (items, _) = missing_inventory::titles(
        datastore,
        &TitleQuery {
            library_ids: &["movie_default_library".into()],
            filter: &Filter {
                facets: vec![MediaFacet::Movie],
                ..Filter::default()
            },
            window: &Window::new(
                (),
                Paging {
                    first: Some(5),
                    after: None,
                },
            )
            .unwrap(),
            selection: TitleSelection {
                page: true,
                ..Default::default()
            },
        },
    )
    .await
    .unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].key.id, DESTINATION);
    assert!(items[0].key.high_priority);

    assert!(
        TitleStore::new(datastore.clone())
            .delete_titles_with_records(&[DESTINATION.into()], None)
            .await
            .unwrap()
    );
    for table in ["ps_missing_priorities", "ps_missing_movie_file_reviews"] {
        assert_eq!(
            scalar(
                datastore,
                &format!("SELECT COUNT(*) AS row_count FROM {table}"),
                vec![]
            )
            .await,
            0
        );
    }
}

async fn episode_priorities_follow_the_merge(store: &TitleMergeStore, datastore: &StoreDatastore) {
    seed_titles(datastore, "series").await;
    for (title, prefix) in [(SOURCE, "s"), (DESTINATION, "d")] {
        let collection = format!("{prefix}-c");
        insert_collection(datastore, &collection, title, "1").await;
        for number in ["1", "2"] {
            insert_episode(
                datastore,
                &format!("{prefix}-e{number}"),
                title,
                Some(&collection),
                "1",
                number,
            )
            .await;
        }
    }
    insert_episode(datastore, "s-e3", SOURCE, Some("s-c"), "1", "3").await;
    run(datastore,
        "INSERT INTO ps_missing_priorities (scope_key, title_id, episode_id, updated_by, updated_at)
         SELECT 'episode:' || id, title_id, id, title_id, '2020-01-01T00:00:00.000Z'
           FROM episodes WHERE id IN ('s-e1', 's-e2', 's-e3', 'd-e1')", vec![]).await;

    let plan = plan_for(store).await;
    assert!(
        !plan
            .require_identity_map()
            .unwrap()
            .episodes
            .contains_key("s-e3")
    );
    store.execute_title_merge(&plan).await.unwrap();
    let rows = SqlRuntime::fetch_all(datastore.read_exec(),
        "SELECT scope_key, title_id, episode_id, updated_by FROM ps_missing_priorities ORDER BY scope_key", &[]).await.unwrap();
    assert_eq!(rows.len(), 2);
    for (row, id, actor) in [(&rows[0], "d-e1", DESTINATION), (&rows[1], "d-e2", SOURCE)] {
        assert_eq!(row.text("scope_key").unwrap(), format!("episode:{id}"));
        assert_eq!(row.text("title_id").unwrap(), DESTINATION);
        assert_eq!(row.text("episode_id").unwrap(), id);
        assert_eq!(row.text("updated_by").unwrap(), actor);
    }
    TitleStore::new(datastore.clone())
        .delete(DESTINATION)
        .await
        .unwrap();
    assert_eq!(
        scalar(
            datastore,
            "SELECT COUNT(*) AS row_count FROM ps_missing_priorities",
            vec![]
        )
        .await,
        0
    );
}

async fn review_follows_a_reassigned_path(datastore: &StoreDatastore) {
    seed_titles(datastore, "movie").await;
    let store = MediaFileStore::new(datastore.clone());
    let mut input = InsertMediaFileInput {
        title_id: SOURCE.into(),
        file_path: "/synthetic/reassigned.mkv".into(),
        size_bytes: 100,
        ..Default::default()
    };
    let file_id = store.insert_media_file(&input).await.unwrap();
    // An older catalog write could have moved the file without moving its review.
    run(
        datastore,
        "INSERT INTO ps_missing_movie_file_reviews
             (title_id, file_id, size_bytes, reason, recorded_by, recorded_at)
         VALUES ('older-owner', {}, 100, 'CAM_REJECTED', 'operator', '2020-01-01T00:00:00.000Z'),
                ('older-owner', 'unrelated-file', 500, 'CUT_CONFIRMED', 'operator', '2020-01-01T00:00:00.000Z')",
        vec![SqlArg::Text(file_id.clone())],
    )
    .await;
    input.title_id = DESTINATION.into();
    input.size_bytes = 200;
    assert_eq!(
        store
            .insert_scanned_media_file(&input)
            .await
            .unwrap()
            .unwrap()
            .id,
        file_id
    );
    assert_file_review(
        datastore,
        &file_id,
        DESTINATION,
        100,
        "CAM_REJECTED",
        "operator",
        "2020-01-01T00:00:00.000Z",
    )
    .await;
    run(
        datastore,
        "INSERT INTO ps_missing_movie_file_reviews
             (title_id, file_id, size_bytes, reason, recorded_by, recorded_at)
         VALUES ('title-source', {}, 300, 'CUT_CONFIRMED', 'destination-operator', '2020-01-02T00:00:00.000Z'),
                ('older-owner', {}, 400, 'CAM_REJECTED', 'earlier-operator', '2020-01-03T00:00:00.000Z')",
        vec![SqlArg::Text(file_id.clone()), SqlArg::Text(file_id.clone())],
    )
    .await;
    input.title_id = SOURCE.into();
    assert_eq!(store.insert_media_file(&input).await.unwrap(), file_id);
    assert_file_review(
        datastore,
        &file_id,
        SOURCE,
        300,
        "CUT_CONFIRMED",
        "destination-operator",
        "2020-01-02T00:00:00.000Z",
    )
    .await;
    assert_file_review(
        datastore,
        "unrelated-file",
        "older-owner",
        500,
        "CUT_CONFIRMED",
        "operator",
        "2020-01-01T00:00:00.000Z",
    )
    .await;
}

async fn assert_file_review(
    datastore: &StoreDatastore,
    file_id: &str,
    title_id: &str,
    size_bytes: i64,
    reason: &str,
    operator: &str,
    recorded_at: &str,
) {
    let rows = SqlRuntime::fetch_all(
        datastore.read_exec(),
        "SELECT title_id, size_bytes, reason, recorded_by, recorded_at
           FROM ps_missing_movie_file_reviews WHERE file_id = {}",
        &[SqlArg::Text(file_id.into())],
    )
    .await
    .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].text("title_id").unwrap(), title_id);
    assert_eq!(rows[0].i64("size_bytes").unwrap(), size_bytes);
    assert_eq!(rows[0].text("reason").unwrap(), reason);
    assert_eq!(rows[0].text("recorded_by").unwrap(), operator);
    assert_eq!(
        rows[0].timestamp("recorded_at").unwrap(),
        recorded_at
            .parse::<chrono::DateTime<chrono::Utc>>()
            .unwrap()
    );
}

#[tokio::test]
async fn missing_inventory_editorial_survives_catalog_reassignment_sqlite() {
    let (store, datastore) = test_store().await;
    movie_editorial_follows_the_merge(&store, &datastore).await;
    episode_priorities_follow_the_merge(&store, &datastore).await;
    review_follows_a_reassigned_path(&datastore).await;
}

#[tokio::test]
async fn missing_inventory_editorial_survives_catalog_reassignment_postgres() {
    let Ok(url) = std::env::var("SCRYER_TEST_POSTGRES_URL") else {
        eprintln!("skipped: SCRYER_TEST_POSTGRES_URL must name an isolated test database");
        return;
    };
    let admin = sqlx::PgPool::connect(&url).await.unwrap();
    let schema = format!("ps_editorial_merge_{}", uuid::Uuid::new_v4().simple());
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE SCHEMA {schema}")))
        .execute(&admin)
        .await
        .unwrap();
    let options: sqlx::postgres::PgConnectOptions = url.parse().unwrap();
    let pool = sqlx::postgres::PgPoolOptions::new()
        .connect_with(options.options([
            ("search_path", schema.as_str()),
            ("statement_timeout", "120000"),
        ]))
        .await
        .unwrap();
    postgres::replay_source_catalog_for_fresh_install(&pool, None)
        .await
        .unwrap();
    ps_migrations::postgres::run_ps_migrations(&pool, MigrationMode::Apply)
        .await
        .unwrap();
    let datastore = StoreDatastore::Postgres { pool: pool.clone() };
    let store = TitleMergeStore::new(datastore.clone());
    movie_editorial_follows_the_merge(&store, &datastore).await;
    episode_priorities_follow_the_merge(&store, &datastore).await;
    review_follows_a_reassigned_path(&datastore).await;
    pool.close().await;
    sqlx::query(sqlx::AssertSqlSafe(format!("DROP SCHEMA {schema} CASCADE")))
        .execute(&admin)
        .await
        .unwrap();
}
