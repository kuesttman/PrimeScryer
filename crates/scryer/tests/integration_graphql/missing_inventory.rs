use super::*;
use scryer_application::drive_connections::{
    DriveConnections,
    domain::{
        DriveAccountKind, DriveCredential, DriveFolder, DriveFolders, DriveRoot, ParsedKey,
        SecretText, SharedDrives,
    },
    ports::{DriveGateway, DriveResult, PendingAuthorization, SystemDriveClock},
};
use scryer_application::{LibraryFile, LibraryFileBatchReceiver, LibraryScanner};
use scryer_infrastructure_library::drive_connections::{
    DriveConnectionStore, KeyedDriveSecretCipher,
};
use std::{
    future::{Future, poll_fn},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    task::Poll,
};

const SELECT: &str = "items { id libraryId counts { movies episodes wholeSeasons } }
    pageInfo { hasNextPage endCursor } totals { titles movies episodes wholeSeasons }";

const CATALOG: &str = "INSERT INTO titles (id, name, facet, library_id, monitored, status, created_at, root_folder_id) VALUES
            ('film', 'Film', 'movie', 'movie_default_library', FALSE, 'active', '2020-01-01', 'canonical_root_for_movie_default_library'),
            ('present', 'Present', 'movie', 'movie_default_library', FALSE, 'active', '2020-01-01', 'canonical_root_for_movie_default_library'),
            ('deleted', 'Deleted', 'movie', 'movie_default_library', FALSE, 'active', '2020-01-01', 'canonical_root_for_movie_default_library'),
            ('anime', 'Anime', 'anime', 'anime_default_library', FALSE, 'active', '2020-01-01', 'canonical_root_for_anime_default_library'),
            ('show', 'Show', 'series', 'series_default_library', FALSE, 'active', '2020-01-01', 'canonical_root_for_series_default_library'),
            ('empty', 'Empty', 'series', 'series_default_library', FALSE, 'active', '2020-01-01', 'canonical_root_for_series_default_library');
         UPDATE titles SET deleted_at = '2020-01-02' WHERE id = 'deleted';
         INSERT INTO collections
            (id, title_id, collection_type, collection_index, monitored, created_at) VALUES
            ('s1', 'show', 'season', '1', FALSE, '2020-01-01'),
            ('s2', 'show', 'season', '2', FALSE, '2020-01-01'),
            ('a1', 'anime', 'season', '1', FALSE, '2020-01-01'),
            ('specials', 'anime', 'specials', '0', FALSE, '2020-01-01');
         INSERT INTO episodes
            (id, title_id, collection_id, episode_type, episode_number, air_date, monitored, created_at)
         VALUES
            ('e1', 'show', 's1', 'standard', '1', '2020-01-01', FALSE, '2020-01-01'),
            ('e2', 'show', 's1', 'standard', '2', '2020-01-02', FALSE, '2020-01-01'),
            ('e3', 'show', 's1', 'standard', '3', '2020-01-03', FALSE, '2020-01-01'),
            ('e4', 'show', 's2', 'standard', '1', '2020-01-04', FALSE, '2020-01-01'),
            ('future', 'show', 's2', 'standard', '2', '2999-01-01', FALSE, '2020-01-01'),
            ('partial', 'show', 's2', 'standard', '3', '2020-03', FALSE, '2020-01-01'),
            ('ae1', 'anime', 'a1', 'standard', '1', '2020-01-01', FALSE, '2020-01-01'),
            ('ae2', 'anime', 'a1', 'standard', '2', '2020-01-02', FALSE, '2020-01-01'),
            ('extra', 'anime', 'specials', 'special', '1', '2020-01-01', FALSE, '2020-01-01');
         INSERT INTO media_files
            (id, title_id, file_path, size_bytes, role, scan_status, created_at) VALUES
            ('additional', 'present', '/synthetic/present.mkv', 1, 'additional', 'review_required', '2020-01-01'),
            ('trash', 'film', '/synthetic/.scryer-recycle/film.mkv', 1, 'primary', 'imported', '2020-01-01'),
            ('temporary', 'film', '/synthetic/.scry-ur-film.mkv', 1, 'primary', 'imported', '2020-01-01'),
            ('segment', 'show', '/synthetic/segment.mkv', 1, 'additional', 'imported', '2020-01-01');
         INSERT INTO file_episode_map (file_id, episode_id) VALUES ('segment', 'e1'), ('segment', 'e3');
         INSERT INTO ps_episode_file_segment_batches
            (id, requested_by, request_id, request_fingerprint, result_rows, created_at)
         VALUES ('batch', 'operator', 'request', 'fixture', '[]', '2020-01-01');
         INSERT INTO ps_episode_file_segments
            (id, batch_id, row_number, title_id, library_id, file_id, file_path, profile_slot, created_at)
         VALUES ('receipt', 'batch', 1, 'show', 'series_default_library', 'segment',
                 '/synthetic/segment.mkv', 'primary', '2020-01-01');";

#[derive(Default)]
struct UnexpectedIo(AtomicUsize);

impl UnexpectedIo {
    fn called(&self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

#[async_trait]
impl LibraryScanner for UnexpectedIo {
    async fn scan_library(&self, _: &str) -> AppResult<Vec<LibraryFile>> {
        self.called();
        Err(AppError::Repository(
            "inventory invoked a library scan".into(),
        ))
    }

    async fn scan_library_batched(&self, _: &str, _: usize) -> AppResult<LibraryFileBatchReceiver> {
        self.called();
        Err(AppError::Repository(
            "inventory invoked a library scan".into(),
        ))
    }

    async fn scan_directory_batched(
        &self,
        root: &str,
        size: usize,
    ) -> AppResult<LibraryFileBatchReceiver> {
        self.scan_library_batched(root, size).await
    }
}

impl UnexpectedIo {
    fn drive<T>(&self) -> DriveResult<T> {
        self.called();
        Err("UNEXPECTED_INVENTORY_DRIVE_CALL")
    }
}

#[async_trait]
impl DriveGateway for UnexpectedIo {
    fn parse_key(&self, _: &str) -> DriveResult<ParsedKey> {
        self.drive()
    }

    fn begin_oauth(
        &self,
        _: Option<&SecretText>,
        _: Option<&SecretText>,
        _: &str,
        _: Option<&str>,
    ) -> DriveResult<PendingAuthorization> {
        self.drive()
    }

    async fn finish_oauth(
        &self,
        _: &SecretText,
        _: &str,
        _: &SecretText,
    ) -> DriveResult<ParsedKey> {
        self.drive()
    }

    async fn check_account(&self, _: &DriveCredential) -> DriveResult<SharedDrives> {
        self.drive()
    }

    async fn shared_drives(
        &self,
        _: &DriveCredential,
        _: Option<&str>,
    ) -> DriveResult<SharedDrives> {
        self.drive()
    }

    async fn shared_drive_name(&self, _: &DriveCredential, _: &str) -> DriveResult<String> {
        self.drive()
    }

    async fn folder(&self, _: &DriveCredential, _: &str) -> DriveResult<DriveFolder> {
        self.drive()
    }

    async fn check_key(&self, _: &SecretText) -> DriveResult<()> {
        self.drive()
    }

    async fn open_folders(
        &self,
        _: DriveAccountKind,
        _: &SecretText,
        _: &[DriveRoot],
    ) -> DriveResult<()> {
        self.drive()
    }

    async fn open_stored_folders(&self, _: &DriveCredential, _: &[DriveRoot]) -> DriveResult<()> {
        self.drive()
    }

    fn retire(&self, _: &str, _: i64) {
        self.called();
    }

    async fn folders(
        &self,
        _: &DriveCredential,
        _: &str,
        _: Option<&str>,
    ) -> DriveResult<DriveFolders> {
        self.drive()
    }
}

async fn inventory_query(ctx: &TestContext, actor: &User, query: &str, variables: Value) -> Value {
    let request = async_graphql::Request::new(query)
        .variables(async_graphql::Variables::from_json(variables))
        .data(actor.clone());
    serde_json::to_value(ctx.schema.execute(request).await).unwrap()
}

#[tokio::test]
async fn missing_inventory_reads_unmonitored_catalog_with_acquisition_enabled() {
    let mut ctx = TestContext::new().await;
    let io = Arc::new(UnexpectedIo::default());
    let connections = Arc::new(DriveConnections::new(
        Arc::new(DriveConnectionStore::new(ctx.db.datastore())),
        Arc::new(KeyedDriveSecretCipher::new(ctx.db.encryption_key_state())),
        io.clone(),
        Arc::new(SystemDriveClock),
    ));
    ctx.app = ctx.app.with_test_overrides(|builder| {
        builder
            .with_library_scanner(io.clone())
            .with_drive_connections(connections)
    });
    ctx.schema = scryer_interface::build_schema(ctx.app.clone(), ctx.auth_runtime.clone());
    let admin = ctx.app.find_or_create_default_user().await.unwrap();
    assert!(
        ctx.app
            .get_acquisition_settings(&admin)
            .await
            .unwrap()
            .enabled
    );
    let mut wake = std::pin::pin!(ctx.app.acquisition_wake_for_test().notified());
    assert!(
        !wake.as_mut().enable(),
        "fixture acquisition wake must start quiescent"
    );
    let db = ctx.db.pool();
    sqlx::raw_sql(
        "CREATE TRIGGER reject_wanted_insert BEFORE INSERT ON wanted_items
         BEGIN SELECT RAISE(ABORT, 'inventory must not create wanted scopes'); END;",
    )
    .execute(db)
    .await
    .unwrap();
    sqlx::raw_sql(CATALOG).execute(db).await.unwrap();
    let watched = [&ctx.nzbget_server, &ctx.nzbgeek_server, &ctx.smg_server];
    let mut requests_before = Vec::new();
    for server in watched {
        requests_before.push(server.received_requests().await.unwrap().len());
    }

    let query = format!(
        "query($after: String, $filter: MissingLibraryFilter) {{
            missingLibraryTitles(first: 1, after: $after, filter: $filter) {{ {SELECT} }}
        }}"
    );
    let mut after = Value::Null;
    for expected in ["anime", "film", "show"] {
        let body = inventory_query(&ctx, &admin, &query, json!({ "after": after })).await;
        assert_no_errors(&body);
        let page = &body["data"]["missingLibraryTitles"];
        assert_eq!(page["items"][0]["id"], expected);
        assert_eq!(
            page["totals"],
            json!({"titles": 3, "movies": 1, "episodes": 5, "wholeSeasons": 2})
        );
        assert_eq!(page["pageInfo"]["hasNextPage"], expected != "show");
        after = page["pageInfo"]["endCursor"].clone();
        if expected == "anime" {
            let invalid = inventory_query(
                &ctx,
                &admin,
                &query,
                json!({"after": after, "filter": {"facet": "SERIES"}}),
            )
            .await;
            assert_eq!(
                invalid["errors"][0]["extensions"]["reason"],
                "MISSING_INVENTORY_CURSOR_INVALID"
            );
        }
    }

    let body = inventory_query(
        &ctx,
        &admin,
        r#"{
            missingLibrarySeasons(titleId: "show", filter: { gap: EXACTLY_ONE_EPISODE_MISSING }) {
                items { id eligibleEpisodes missingEpisodes wholeSeasonMissing }
            }
            missingLibraryEpisodes(titleId: "show", collectionId: "s1") { items { id number } }
        }"#,
        json!({}),
    )
    .await;
    assert_no_errors(&body);
    assert_eq!(
        body["data"]["missingLibrarySeasons"]["items"],
        json!([
            {"id": "s1", "eligibleEpisodes": 3, "missingEpisodes": 1, "wholeSeasonMissing": false},
            {"id": "s2", "eligibleEpisodes": 1, "missingEpisodes": 1, "wholeSeasonMissing": true}
        ])
    );
    assert_eq!(
        body["data"]["missingLibraryEpisodes"]["items"],
        json!([{"id": "e2", "number": "2"}])
    );

    let mut restricted = admin.clone();
    restricted.authorization = UserAuthorization {
        app: AppPermissionMask::NONE,
        libraries: HashMap::from([(
            "movie_default_library".to_string(),
            LibraryPermissionMask::from_permission(LibraryPermission::ManageTitles),
        )]),
        loaded: true,
        ..Default::default()
    };
    let body = schema_exec(
        &ctx,
        r#"{
            missingLibraryTitles { items { id } libraries { id } }
            otherLibrary: missingLibraryTitles(filter: {libraryIds: ["series_default_library"]}) {
                items { id }
                totals { titles }
            }
        }"#,
        Some(restricted.clone()),
    )
    .await;
    assert_no_errors(&body);
    assert_eq!(
        body["data"]["missingLibraryTitles"]["items"],
        json!([{"id": "film"}])
    );
    assert_eq!(
        body["data"]["missingLibraryTitles"]["libraries"],
        json!([{"id": "movie_default_library"}])
    );
    assert_eq!(
        body["data"]["otherLibrary"],
        json!({"items": [], "totals": {"titles": 0}})
    );
    let denied = schema_exec(
        &ctx,
        r#"{ missingLibrarySeasons(titleId: "show") { items { id } } }"#,
        Some(restricted),
    )
    .await;
    assert_eq!(
        denied["errors"][0]["extensions"]["reason"],
        "LIBRARY_ACCESS_DENIED"
    );
    let wrong_collection = schema_exec(
        &ctx,
        r#"{ missingLibraryEpisodes(titleId: "show", collectionId: "a1") { items { id } } }"#,
        Some(admin.clone()),
    )
    .await;
    assert_eq!(
        wrong_collection["errors"][0]["extensions"]["reason"],
        "MISSING_INVENTORY_SCOPE_NOT_FOUND"
    );

    sqlx::query("INSERT INTO file_episode_map (file_id, episode_id) VALUES ('segment', 'e2')")
        .execute(db)
        .await
        .unwrap();
    let updated = inventory_query(&ctx, &admin, &query, json!({})).await;
    assert_no_errors(&updated);
    assert_eq!(
        updated["data"]["missingLibraryTitles"]["totals"]["episodes"],
        4
    );
    let created: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM wanted_items")
        .fetch_one(db)
        .await
        .unwrap();
    assert_eq!(created, 0);
    let submissions: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM download_submissions")
        .fetch_one(db)
        .await
        .unwrap();
    assert_eq!(submissions, 0);
    assert_eq!(io.0.load(Ordering::Relaxed), 0);
    assert!(!poll_fn(|cx| Poll::Ready(wake.as_mut().poll(cx).is_ready())).await);
    for (server, before) in watched.into_iter().zip(requests_before) {
        assert_eq!(server.received_requests().await.unwrap().len(), before);
    }
}

#[tokio::test]
async fn missing_inventory_postgres_matches_catalog_semantics() {
    use scryer_infrastructure_datastore::{MigrationMode, postgres, ps_migrations};
    use scryer_infrastructure_library::media::libraries::store::LibraryStore;
    use scryer_infrastructure_sql::runtime::StoreDatastore;

    let Ok(url) = std::env::var("SCRYER_TEST_POSTGRES_URL") else {
        eprintln!("skipped: SCRYER_TEST_POSTGRES_URL must name an isolated test database");
        return;
    };
    let admin_pool = sqlx::PgPool::connect(&url).await.unwrap();
    let namespace = format!("ps_missing_inventory_{}", uuid::Uuid::new_v4().simple());
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!("CREATE SCHEMA {namespace}")))
        .execute(&admin_pool)
        .await
        .unwrap();
    let options: sqlx::postgres::PgConnectOptions = url.parse().unwrap();
    let pool = sqlx::postgres::PgPoolOptions::new()
        .connect_with(options.options([("search_path", namespace.as_str())]))
        .await
        .unwrap();
    postgres::replay_source_catalog_for_fresh_install(&pool, None)
        .await
        .unwrap();
    ps_migrations::postgres::run_ps_migrations(&pool, MigrationMode::Apply)
        .await
        .unwrap();
    sqlx::raw_sql(CATALOG).execute(&pool).await.unwrap();

    let ctx = TestContext::new().await;
    let actor = ctx.app.find_or_create_default_user().await.unwrap();
    let libraries = Arc::new(LibraryStore::new(StoreDatastore::Postgres {
        pool: pool.clone(),
    }));
    let app = ctx
        .app
        .with_test_overrides(|builder| builder.with_libraries(libraries));
    let schema = scryer_interface::build_schema(app, ctx.auth_runtime.clone());
    let query = format!(
        r#"{{
            missingLibraryTitles(filter: {{gap: WHOLE_SEASON_MISSING}}, first: 1) {{ {SELECT} }}
            missingLibrarySeasons(titleId: "show", first: 1) {{ items {{ id missingEpisodes }} }}
            missingLibraryEpisodes(titleId: "show", collectionId: "s1", first: 1) {{ items {{ id }} }}
        }}"#
    );
    let response = schema
        .execute(async_graphql::Request::new(query).data(actor))
        .await;

    pool.close().await;
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "DROP SCHEMA {namespace} CASCADE"
    )))
    .execute(&admin_pool)
    .await
    .unwrap();

    let body = serde_json::to_value(response).unwrap();
    assert_no_errors(&body);
    let data = &body["data"];
    assert_eq!(data["missingLibraryTitles"]["items"][0]["id"], "anime");
    assert_eq!(
        data["missingLibraryTitles"]["pageInfo"]["hasNextPage"],
        true
    );
    assert_eq!(
        data["missingLibraryTitles"]["totals"],
        json!({"titles": 2, "movies": 0, "episodes": 3, "wholeSeasons": 2})
    );
    assert_eq!(
        data["missingLibrarySeasons"]["items"],
        json!([{"id": "s1", "missingEpisodes": 1}])
    );
    assert_eq!(
        data["missingLibraryEpisodes"]["items"],
        json!([{"id": "e2"}])
    );
}
