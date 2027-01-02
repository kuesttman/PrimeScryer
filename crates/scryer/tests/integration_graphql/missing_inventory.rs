use super::*;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use scryer_application::drive_connections::{
    DriveConnections,
    domain::{
        DriveAccountKind, DriveCredential, DriveFolder, DriveFolders, DriveRoot, ParsedKey,
        SecretText, SharedDrives,
    },
    ports::{DriveGateway, DriveResult, PendingAuthorization, SystemDriveClock},
};
use scryer_application::missing_inventory::{ExportFormat, Filter, Gap};
use scryer_application::{AppUseCase, LibraryFile, LibraryFileBatchReceiver, LibraryScanner};
use scryer_infrastructure_library::drive_connections::{
    DriveConnectionStore, KeyedDriveSecretCipher,
};
use scryer_infrastructure_library::media::libraries::profile_slot_store::QualityProfileSlotStore;
use scryer_infrastructure_sql::runtime::{SqlRuntime, StoreDatastore};
use std::{
    future::{Future, poll_fn},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    task::Poll,
    time::Duration,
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
            ('extra', 'anime', 'specials', 'special', '1', '2020-01-01', FALSE, '2020-01-01'),
            ('orphan', 'show', NULL, 'standard', '9', '2020-01-01', FALSE, '2020-01-01');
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
                 '/synthetic/segment.mkv', 'primary', '2020-01-01');
         UPDATE titles SET name = '=Film\r\n#EXTM3U\t', imdb_id = 'tt1234567', first_aired = '2020-01-01'
             WHERE id = 'film';
         UPDATE episodes SET title = '@Episode\r\nTitle', tmdb_id = '42' WHERE id = 'e2';
         INSERT INTO episode_external_ids (id, episode_id, title_id, source, external_id,
                                          provenance, created_at, updated_at)
         VALUES ('e2-ext', 'e2', 'show', 'tvdb', '123', 'metadata', '2020-01-01', '2020-01-01');";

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
        _: scryer_application::drive_connections::ports::OAuthScope,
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

    fn build_writer(
        &self,
        _: scryer_application::drive_connections::ports::AuthorizedDriveWrite,
    ) -> DriveResult<scryer_application::drive_connections::ports::DriveWriter> {
        self.drive()
    }

    async fn diagnose_root(
        &self,
        _: &DriveCredential,
        _: &DriveRoot,
        _: tokio::time::Instant,
    ) -> DriveResult<scryer_application::drive_connections::DriveRootCapabilities> {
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

    async fn intake_page(
        &self,
        _: &DriveCredential,
        _: scryer_application::intake::IntakeScope<'_>,
        _: &str,
        _: u32,
        _: Option<&str>,
        _: tokio::time::Instant,
    ) -> DriveResult<scryer_application::intake::IntakeChildren> {
        self.drive()
    }

    async fn check_intake_anchor(
        &self,
        _: &DriveCredential,
        _: &DriveRoot,
        _: &str,
        _: &scryer_application::intake::DiscardPaths,
        _: tokio::time::Instant,
    ) -> DriveResult<()> {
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

async fn inventory_query(
    schema: &scryer_interface::ApiSchema,
    actor: &User,
    query: &str,
    variables: Value,
) -> Value {
    let request = async_graphql::Request::new(query)
        .variables(async_graphql::Variables::from_json(variables))
        .data(actor.clone());
    let response = tokio::time::timeout(Duration::from_secs(120), schema.execute(request))
        .await
        .expect("inventory query should finish");
    serde_json::to_value(response).unwrap()
}

const IMPROVEMENT_CATALOG: &str = "
    INSERT INTO library_quality_profile_slots
        (library_id, profile_slot, quality_profile_id, position, created_at, updated_at)
    VALUES
        ('movie_default_library', 'q0000000000000001', 'medium', 0, '2020-01-01', '2020-01-01'),
        ('series_default_library', 'q0000000000000002', 'medium', 0, '2020-01-01', '2020-01-01');
    INSERT INTO media_files (id, title_id, file_path, size_bytes, role, profile_slot, created_at)
    VALUES ('improve-film', 'present', '/synthetic/quality.mkv', 10, 'additional', '', '2020-01-01'),
           ('improve-medium', 'show', '/synthetic/medium.mkv', 10, 'additional', 'q0000000000000002', '2020-01-01'),
           ('improve-tv-low', 'show', '/synthetic/low.mkv', 10, 'additional', '', '2020-01-01'),
           ('improve-uncensored', 'show', '/synthetic/episode.Uncensored.mkv', 10, 'additional', '', '2020-01-01');
    INSERT INTO file_episode_map (file_id, episode_id, profile_slot)
    VALUES ('improve-medium', 'e1', 'q0000000000000002'), ('improve-tv-low', 'e1', ''),
           ('improve-uncensored', 'e2', '');
    INSERT INTO ps_file_tag_assignments (file_id, tag_id, rule_id, assigned_at)
    VALUES ('improve-film', 'system:low_quality', '', '2020-01-01T00:00:00.000Z'),
           ('improve-tv-low', 'system:low_quality', '', '2020-01-01T00:00:00.000Z'),
           ('segment', 'system:missing_medium', '', '2020-01-01T00:00:00.000Z'),
           ('improve-uncensored', 'system:low_quality', '', '2020-01-01T00:00:00.000Z'),
           ('trash', 'system:low_quality', '', '2020-01-01T00:00:00.000Z');
    INSERT INTO ps_missing_movie_file_reviews
        (title_id, file_id, size_bytes, reason, recorded_by, recorded_at)
    VALUES ('present', 'improve-film', 10, 'CUT_CONFIRMED', 'operator', '2020-01-01');";

async fn assert_improvement_pages(schema: &scryer_interface::ApiSchema, actor: &User) {
    let query = "
        query ($after: String) {
          missingLibraryImprovements(first: 1, after: $after) {
            items { id reasons { reason count } }
            pageInfo { endCursor hasNextPage }
          }
          missingLibraryImprovementTotal { count truncated }
        }";
    let first = inventory_query(schema, actor, query, json!({"after":null})).await;
    assert_no_errors(&first);
    let page = &first["data"]["missingLibraryImprovements"];
    assert_eq!(
        page["items"],
        json!([{"id":"present","reasons":[
            {"reason":"LOW_QUALITY","count":null},{"reason":"CUT_CONFIRMED","count":null}
        ]}])
    );
    assert_eq!(page["pageInfo"]["hasNextPage"], true);
    assert_eq!(
        first["data"]["missingLibraryImprovementTotal"],
        json!({"count":2,"truncated":false})
    );
    let second = inventory_query(
        schema,
        actor,
        query,
        json!({"after":page["pageInfo"]["endCursor"]}),
    )
    .await;
    assert_no_errors(&second);
    assert_eq!(
        second["data"]["missingLibraryImprovements"]["items"],
        json!([{"id":"show","reasons":[
            {"reason":"LOW_QUALITY","count":1},{"reason":"MISSING_MEDIUM","count":2}
        ]}])
    );
    assert_eq!(
        second["data"]["missingLibraryImprovements"]["pageInfo"]["hasNextPage"],
        false
    );
}

async fn seed_improvement_settings(ctx: &TestContext) {
    ctx.settings_store
        .batch_ensure_setting_definitions(vec![SettingDefinitionSeed {
            category: "media".into(),
            scope: "system".into(),
            key_name: scryer_application::missing_inventory::MEDIUM_PROFILE_KEY.into(),
            data_type: "string".into(),
            default_value_json: "null".into(),
            is_sensitive: false,
            validation_json: None,
        }])
        .await
        .unwrap();
}

const IMPROVEMENT_EPISODE_ORDER: &str = "
    INSERT INTO episodes (id, title_id, episode_type, season_number, episode_number, monitored, created_at)
    VALUES
        ('sort-1', 'show', 'standard', '2', '1', FALSE, '2020-01-01'),
        ('sort-2', 'show', 'standard', '2', '2', FALSE, '2020-01-01'),
        ('sort-3', 'show', 'standard', '2', '3', FALSE, '2020-01-01'),
        ('sort-4', 'show', 'standard', '2', '4', FALSE, '2020-01-01'),
        ('sort-5', 'show', 'standard', '2', '5', FALSE, '2020-01-01'),
        ('sort-6', 'show', 'standard', '2', '6', FALSE, '2020-01-01'),
        ('sort-7', 'show', 'standard', '2', '7', FALSE, '2020-01-01'),
        ('sort-8', 'show', 'standard', '2', '8', FALSE, '2020-01-01'),
        ('sort-9', 'show', 'standard', '2', '9', FALSE, '2020-01-01'),
        ('sort-10a', 'show', 'standard', '2', '10', FALSE, '2020-01-01'),
        ('sort-10b', 'show', 'standard', '2', '010', FALSE, '2020-01-01'),
        ('sort-label', 'show', 'standard', '2', 'OVA', FALSE, '2020-01-01'),
        ('sort-null', 'show', 'standard', '2', NULL, FALSE, '2020-01-01'),
        ('sort-0', 'show', 'standard', '10', '1', FALSE, '2020-01-01'),
        ('sort-special', 'show', 'standard', 'Specials', '1', FALSE, '2020-01-01'),
        ('sort-unknown', 'show', 'standard', NULL, '2', FALSE, '2020-01-01');
    INSERT INTO file_episode_map (file_id, episode_id, profile_slot)
    SELECT 'improve-tv-low', id, '' FROM episodes WHERE title_id = 'show' AND id LIKE 'sort-%';";

async fn assert_improvement_episode_order(schema: &scryer_interface::ApiSchema, actor: &User) {
    let query = "
        query ($after: String) {
          missingLibraryImprovementEpisodes(titleId: \"show\", reason: LOW_QUALITY, first: 1, after: $after) {
            items { id }
            pageInfo { endCursor hasNextPage }
          }
        }";
    let expected = [
        "sort-1",
        "sort-2",
        "sort-3",
        "sort-4",
        "sort-5",
        "sort-6",
        "sort-7",
        "sort-8",
        "sort-9",
        "sort-10a",
        "sort-10b",
        "sort-label",
        "sort-null",
        "sort-0",
        "e1",
        "sort-special",
        "sort-unknown",
    ];
    let mut after = Value::Null;
    for (index, id) in expected.iter().enumerate() {
        let body = inventory_query(schema, actor, query, json!({"after":after})).await;
        assert_no_errors(&body);
        let page = &body["data"]["missingLibraryImprovementEpisodes"];
        assert_eq!(page["items"], json!([{"id":id}]));
        assert_eq!(page["pageInfo"]["hasNextPage"], index + 1 < expected.len());
        after = page["pageInfo"]["endCursor"].clone();
        assert!(after.is_string());
    }
}

async fn assert_improvement_medium_profile(schema: &scryer_interface::ApiSchema, actor: &User) {
    let configured = inventory_query(schema, actor, r#"mutation {
      series: setMissingLibraryMediumProfile(libraryId: "series_default_library", profileSlot: "q0000000000000002")
      movies: setMissingLibraryMediumProfile(libraryId: "movie_default_library", profileSlot: "q0000000000000001")
    }"#, json!({})).await;
    assert_no_errors(&configured);
    assert_eq!(configured["data"], json!({"series": true, "movies": true}));
    let response = inventory_query(
        schema,
        actor,
        r#"{
            medium: missingLibraryMediumProfile(libraryId: "series_default_library")
            missing: missingLibraryImprovementEpisodes(titleId: "show", reason: MISSING_MEDIUM, first: 1) {
                items { id mediumPresent }
                pageInfo { endCursor hasNextPage }
            }
            low: missingLibraryImprovementEpisodes(titleId: "show", reason: LOW_QUALITY) {
                items { id reasons mediumPresent }
            }
            movies: missingLibraryImprovements(facets: [MOVIE], reason: MISSING_MEDIUM) {
                items { id reasons { reason count } }
            }
        }"#,
        json!({}),
    )
    .await;
    assert_no_errors(&response);
    let data = &response["data"];
    assert_eq!(data["medium"], "q0000000000000002");
    assert_eq!(
        data["missing"]["items"],
        json!([{"id":"e2","mediumPresent":false}])
    );
    assert_eq!(data["missing"]["pageInfo"]["hasNextPage"], true);
    let after = data["missing"]["pageInfo"]["endCursor"].clone();
    let next = inventory_query(schema, actor, r#"query($after: String) {
      missingLibraryImprovementEpisodes(titleId: "show", reason: MISSING_MEDIUM, first: 1, after: $after) {
        items { id mediumPresent } pageInfo { hasNextPage }
      }
    }"#, json!({"after": after})).await;
    assert_no_errors(&next);
    assert_eq!(
        next["data"]["missingLibraryImprovementEpisodes"],
        json!({
            "items":[{"id":"e3","mediumPresent":false}], "pageInfo":{"hasNextPage":false}
        })
    );
    assert_eq!(
        response["data"]["low"]["items"],
        json!([
            {"id":"e1","reasons":["LOW_QUALITY"],"mediumPresent":true}
        ])
    );
    assert_eq!(
        response["data"]["movies"]["items"],
        json!([{"id":"present","reasons":[
            {"reason":"LOW_QUALITY","count":null},{"reason":"MISSING_MEDIUM","count":null},
            {"reason":"CUT_CONFIRMED","count":null}
        ]}])
    );
    let invalid = inventory_query(
        schema,
        actor,
        r#"mutation {
          setMissingLibraryMediumProfile(libraryId: "movie_default_library", profileSlot: "q0000000000000002")
        }"#,
        json!({}),
    )
    .await;
    assert_eq!(
        invalid["errors"][0]["extensions"]["reason"],
        "PROFILE_SLOTS_UNKNOWN_KEY"
    );
    let cleared = inventory_query(
        schema,
        actor,
        r#"mutation { setMissingLibraryMediumProfile(libraryId: "series_default_library") }"#,
        json!({}),
    )
    .await;
    assert_no_errors(&cleared);
    let fallback = inventory_query(
        schema,
        actor,
        "{ missingLibraryImprovementEpisodes(titleId: \"show\", reason: MISSING_MEDIUM) {
            items { id mediumPresent }
        } }",
        json!({}),
    )
    .await;
    assert_no_errors(&fallback);
    assert_eq!(
        fallback["data"]["missingLibraryImprovementEpisodes"]["items"],
        json!([{"id": "e1", "mediumPresent": null}, {"id": "e3", "mediumPresent": null}])
    );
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
    let slots = Arc::new(QualityProfileSlotStore::new(ctx.db.datastore()));
    ctx.app = ctx.app.with_test_overrides(|builder| {
        builder
            .with_library_scanner(io.clone())
            .with_drive_connections(connections)
            .with_quality_profile_slot_store(slots)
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
    sqlx::raw_sql(
        "INSERT INTO ps_catalog_sources (id, name, adapter, origin, enabled, created_at, updated_at)
         VALUES ('export-test-source', 'Export test source', 'm3u', 'url', TRUE, '2020-01-01', '2020-01-01');
         CREATE TRIGGER reject_download_insert BEFORE INSERT ON download_submissions
         BEGIN SELECT RAISE(ABORT, 'export must not create download submissions'); END;
         CREATE TRIGGER reject_sync_insert BEFORE INSERT ON discovery_sync_runs
         BEGIN SELECT RAISE(ABORT, 'export must not create sync runs'); END;
         CREATE TRIGGER reject_source_snapshot BEFORE INSERT ON ps_catalog_source_snapshots
         BEGIN SELECT RAISE(ABORT, 'export must not sync catalog sources'); END;
         CREATE TRIGGER reject_source_schedule BEFORE UPDATE ON ps_catalog_sources
         BEGIN SELECT RAISE(ABORT, 'export must not schedule catalog sources'); END;",
    )
    .execute(db)
    .await
    .unwrap();
    assert_export_pagination(&ctx.app, &admin).await;

    let query = format!(
        "query($after: String, $filter: MissingLibraryFilter) {{
            missingLibraryTitles(first: 1, after: $after, filter: $filter) {{ {SELECT} }}
        }}"
    );
    let mut after = Value::Null;
    for expected in ["anime", "film", "show"] {
        let body = inventory_query(&ctx.schema, &admin, &query, json!({ "after": after })).await;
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
                &ctx.schema,
                &admin,
                &query,
                json!({"after": after, "filter": {"facets": ["SERIES"]}}),
            )
            .await;
            assert_eq!(
                invalid["errors"][0]["extensions"]["reason"],
                "MISSING_INVENTORY_CURSOR_INVALID"
            );
        }
    }

    let body = inventory_query(
        &ctx.schema,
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
    let mut unprivileged = restricted.clone();
    unprivileged.authorization.libraries.clear();
    let mut excluded = ctx
        .app
        .missing_inventory_export(
            &restricted,
            Filter {
                library_ids: vec!["series_default_library".into()],
                ..Filter::default()
            },
            ExportFormat::M3u,
        )
        .await
        .unwrap();
    assert!(excluded.next_page().await.unwrap().is_empty());
    let details = [
        "missingLibrarySeasons(titleId: $title) { items { id } }",
        r#"missingLibraryEpisodes(titleId: $title, collectionId: "s1") { items { id } }"#,
    ];
    for (actor, expected) in [
        (&restricted, "MISSING_INVENTORY_SCOPE_NOT_FOUND"),
        (&unprivileged, "AUTHORIZATION_LIBRARY_ACCESS_DENIED"),
    ] {
        for title in ["show", "absent-title"] {
            // Query each non-null root field independently to observe both errors.
            for field in details {
                let query = format!("query($title: ID!) {{ {field} }}");
                let body =
                    inventory_query(&ctx.schema, actor, &query, json!({"title": title})).await;
                assert_eq!(
                    body["errors"][0]["extensions"]["reason"], expected,
                    "{body}"
                );
            }
        }
    }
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
    let updated = inventory_query(&ctx.schema, &admin, &query, json!({})).await;
    assert_no_errors(&updated);
    assert_eq!(
        updated["data"]["missingLibraryTitles"]["totals"]["episodes"],
        4
    );
    let media_dir = tempfile::tempdir().unwrap();
    let movie_copy = media_dir.path().join("copy.mkv");
    let neighbor = media_dir.path().join("another-title.mkv");
    std::fs::write(&movie_copy, b"synthetic movie copy").unwrap();
    std::fs::write(&neighbor, b"synthetic neighbor").unwrap();
    sqlx::query("UPDATE media_files SET file_path = ? WHERE id = 'additional'")
        .bind(movie_copy.to_str().unwrap())
        .execute(db)
        .await
        .unwrap();
    sqlx::raw_sql(
        "CREATE TRIGGER reject_media_updates BEFORE UPDATE ON media_files
         BEGIN SELECT RAISE(ABORT, 'editorial decisions must not update media'); END;
         CREATE TRIGGER reject_media_deletes BEFORE DELETE ON media_files
         BEGIN SELECT RAISE(ABORT, 'editorial decisions must not delete media'); END;",
    )
    .execute(db)
    .await
    .unwrap();
    // Restore the episode gap for the editorial fixture.
    sqlx::query("DELETE FROM file_episode_map WHERE file_id = 'segment' AND episode_id = 'e2'")
        .execute(db)
        .await
        .unwrap();
    assert_missing_inventory_editorial_decisions(&ctx.schema, &ctx.app, &admin, async {
        sqlx::raw_sql("DROP TRIGGER reject_media_deletes")
            .execute(db)
            .await
            .unwrap();
        assert_eq!(
            sqlx::query("DELETE FROM media_files WHERE id = 'additional'")
                .execute(db)
                .await
                .unwrap()
                .rows_affected(),
            1
        );
    })
    .await;
    assert_eq!(std::fs::read(&movie_copy).unwrap(), b"synthetic movie copy");
    assert_eq!(std::fs::read(&neighbor).unwrap(), b"synthetic neighbor");
    assert_eq!(std::fs::read_dir(media_dir.path()).unwrap().count(), 2);
    let review_audit: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM domain_events
         WHERE title_id = 'present' AND event_type = 'movie_file_review_changed'",
    )
    .fetch_one(db)
    .await
    .unwrap();
    assert_eq!(review_audit, 5);
    sqlx::raw_sql(IMPROVEMENT_CATALOG)
        .execute(db)
        .await
        .unwrap();
    assert_improvement_pages(&ctx.schema, &admin).await;
    seed_improvement_settings(&ctx).await;
    assert_improvement_medium_profile(&ctx.schema, &admin).await;
    let scoped = inventory_query(
        &ctx.schema,
        &restricted,
        r#"{
        missingLibraryImprovements { items { id } }
        missingLibraryImprovementTotal { count truncated }
        excluded: missingLibraryImprovements(libraryIds: ["series_default_library"]) { items { id } }
        excludedTotal: missingLibraryImprovementTotal(libraryIds: ["series_default_library"]) { count truncated }
    }"#,
        json!({}),
    )
    .await;
    assert_no_errors(&scoped);
    assert_eq!(
        scoped["data"]["missingLibraryImprovements"]["items"],
        json!([{"id":"present"}])
    );
    assert_eq!(
        scoped["data"]["missingLibraryImprovementTotal"],
        json!({"count":1,"truncated":false})
    );
    assert_eq!(scoped["data"]["excluded"]["items"], json!([]));
    assert_eq!(
        scoped["data"]["excludedTotal"],
        json!({"count":0,"truncated":false})
    );
    let denied_detail = inventory_query(
        &ctx.schema,
        &restricted,
        r#"{
        missingLibraryImprovementEpisodes(titleId: "show") { items { id } }
    }"#,
        json!({}),
    )
    .await;
    assert_eq!(
        denied_detail["errors"][0]["extensions"]["reason"],
        "MISSING_INVENTORY_SCOPE_NOT_FOUND"
    );
    let denied = inventory_query(
        &ctx.schema,
        &restricted,
        r#"mutation { setMissingLibraryMediumProfile(libraryId: "movie_default_library") }"#,
        json!({}),
    )
    .await;
    assert_eq!(
        denied["errors"][0]["extensions"]["reason"],
        "AUTHORIZATION_ACTION_PERMISSION_DENIED"
    );
    let mut export = ctx
        .app
        .missing_inventory_export(
            &admin,
            Filter {
                facets: vec![MediaFacet::Movie],
                ..Filter::default()
            },
            ExportFormat::M3u,
        )
        .await
        .unwrap();
    let exported = export.next_page().await.unwrap();
    assert_eq!(
        exported
            .iter()
            .map(|item| item.id.as_str())
            .collect::<Vec<_>>(),
        ["film"]
    );
    // An open export keeps its snapshot, which holds the in-memory database's connection.
    drop(export);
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
    sqlx::raw_sql(IMPROVEMENT_EPISODE_ORDER)
        .execute(db)
        .await
        .unwrap();
    assert_improvement_episode_order(&ctx.schema, &admin).await;
    assert_eq!(io.0.load(Ordering::Relaxed), 0);
    assert!(!poll_fn(|cx| Poll::Ready(wake.as_mut().poll(cx).is_ready())).await);
    for (server, before) in watched.into_iter().zip(requests_before) {
        assert_eq!(server.received_requests().await.unwrap().len(), before);
    }
}

#[tokio::test]
async fn missing_inventory_editorial_validates_batch_access_and_keeps_another_copy_present() {
    let ctx = TestContext::new().await;
    let admin = ctx.app.find_or_create_default_user().await.unwrap();
    let db = ctx.db.pool();
    sqlx::raw_sql(CATALOG).execute(db).await.unwrap();
    sqlx::raw_sql(
        "INSERT INTO media_files (id, title_id, file_path, size_bytes, role, scan_status, created_at)
         VALUES ('second', 'present', '/synthetic/second.mkv', 1, 'primary', 'imported', '2020-01-01')",
    ).execute(db).await.unwrap();
    let mark = r#"mutation($id: ID!) {
        setMissingMovieFileReview(titleId: "present", fileId: $id, reason: CAM_REJECTED)
    }"#;
    let mut librarian = admin.clone();
    librarian.authorization = UserAuthorization {
        app: AppPermissionMask::NONE,
        libraries: HashMap::from([(
            "movie_default_library".into(),
            LibraryPermissionMask::from_permission(LibraryPermission::ManageLibrary),
        )]),
        loaded: true,
        ..Default::default()
    };
    let forbidden =
        inventory_query(&ctx.schema, &librarian, mark, json!({"id": "additional"})).await;
    assert_eq!(
        forbidden["errors"][0]["extensions"]["reason"],
        "AUTHORIZATION_LIBRARY_ACCESS_DENIED"
    );
    let invalid = inventory_query(&ctx.schema, &admin, mark, json!({"id": "trash"})).await;
    assert_eq!(
        invalid["errors"][0]["extensions"]["reason"],
        "MISSING_INVENTORY_REVIEW_FILE_INVALID"
    );

    let batch = r#"mutation($targets: [MissingInventoryPriorityTargetInput!]!) {
        setMissingInventoryPriority(targets: $targets, priority: HIGH)
    }"#;
    let denied = inventory_query(
        &ctx.schema,
        &librarian,
        batch,
        json!({"targets": [{"titleId": "film"}]}),
    )
    .await;
    assert_eq!(
        denied["errors"][0]["extensions"]["reason"],
        "AUTHORIZATION_LIBRARY_ACCESS_DENIED"
    );
    let oversized = vec![json!({"titleId": "film"}); 101];
    let body = inventory_query(&ctx.schema, &admin, batch, json!({"targets": oversized})).await;
    assert_eq!(
        body["errors"][0]["extensions"]["reason"],
        "MISSING_INVENTORY_PRIORITY_BATCH_SIZE"
    );
    let body = inventory_query(
        &ctx.schema,
        &admin,
        batch,
        json!({"targets": [
            {"titleId": "film"}, {"titleId": "show", "episodeId": "ae1"}
        ]}),
    )
    .await;
    assert_eq!(
        body["errors"][0]["extensions"]["reason"],
        "MISSING_INVENTORY_SCOPE_NOT_FOUND"
    );
    let marks: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM ps_missing_priorities")
        .fetch_one(db)
        .await
        .unwrap();
    assert_eq!(marks, 0);

    let query = r#"{
        missingLibraryTitles(filter: {facets: [MOVIE]}) { items { id } totals { movies } }
        missingLibraryMovieFileReviews(titleId: "present") { items { fileId } }
    }"#;
    for (file, count) in [("additional", 1), ("second", 2)] {
        let body = inventory_query(&ctx.schema, &admin, mark, json!({"id": file})).await;
        assert_no_errors(&body);
        let body = inventory_query(&ctx.schema, &librarian, query, json!({})).await;
        assert_no_errors(&body);
        assert_eq!(
            body["data"]["missingLibraryTitles"]["totals"]["movies"],
            count
        );
    }
    sqlx::raw_sql(
        "DELETE FROM media_files WHERE id = 'additional';
         INSERT INTO media_files (id, title_id, file_path, size_bytes, role, scan_status, created_at)
         VALUES ('replacement', 'present', '/synthetic/replacement.mkv', 1, 'additional', 'imported', '2020-01-01')",
    ).execute(db).await.unwrap();
    let resolved = inventory_query(&ctx.schema, &librarian, query, json!({})).await;
    assert_no_errors(&resolved);
    assert_eq!(
        resolved["data"]["missingLibraryTitles"]["totals"]["movies"],
        1
    );
    assert_eq!(
        resolved["data"]["missingLibraryMovieFileReviews"]["items"],
        json!([
            {"fileId": "second"}
        ])
    );
}

#[tokio::test]
async fn missing_inventory_review_expires_when_a_scan_changes_the_size_at_the_same_path() {
    let ctx = TestContext::new().await;
    let admin = ctx.app.find_or_create_default_user().await.unwrap();
    sqlx::raw_sql(CATALOG).execute(ctx.db.pool()).await.unwrap();
    assert_review_expires_on_size_change(&ctx.schema, &ctx.app, &admin, ctx.db.datastore()).await;
}

/// A send of one offer of every kind the list can hold for the catalog above.
fn offer_list() -> Vec<u8> {
    let film = json!({"kind": "movie", "tmdb": 7});
    let episode =
        |number: u32| json!({"kind": "episode", "tmdb": 8, "season": 1, "episode": number});
    let offer = |source: &str, reference: &str, target: Value, rank: u32| {
        json!({
            "type": "offer", "source": source, "offer": reference, "target": target,
            "intent": "MISSING", "certain": true, "rank": rank,
            "fileName": format!("{reference}.mkv")
        })
    };
    let mut doubtful = offer("list", "film-list", film.clone(), 0);
    doubtful["certain"] = json!(false);
    doubtful["doubt"] = json!("DURATION");
    doubtful["state"] = json!("QUEUED");
    let mut detailed = offer("drive", "film-drive", film, 3);
    for (key, value) in [
        ("height", json!(1080)),
        ("bitrateKbps", json!(8000)),
        ("videoCodec", json!("h264")),
        ("container", json!("mkv")),
        ("language", json!("DUAL")),
        ("sizeBytes", json!(6_000_000_000u64)),
    ] {
        detailed[key] = value;
    }
    let lines = [
        json!({
            "type": "header", "format": 1, "builtAt": "2020-01-02T03:04:05Z",
            "sources": [
                {"key": "drive", "kind": "DRIVE", "name": "Fonte A", "enabled": true},
                {"key": "list", "kind": "PLAYLIST", "name": "Fonte B", "enabled": true}
            ]
        }),
        doubtful,
        detailed,
        // `e1` is present, and the movie with this id is not in the catalog.
        offer("drive", "present", episode(1), 0),
        offer("drive", "missing", episode(2), 0),
        offer("drive", "elsewhere", json!({"kind": "movie", "tmdb": 8}), 0),
    ];
    let mut bytes = Vec::new();
    for line in &lines {
        bytes.extend(line.to_string().into_bytes());
        bytes.push(b'\n');
    }
    let digest = scryer_application::plugin_wasm_blake3_digest(&bytes);
    let end = json!({
        "type": "end", "count": lines.len() - 1, "blake3": digest.split_once(':').unwrap().1
    });
    bytes.extend(end.to_string().into_bytes());
    bytes
}

#[tokio::test]
async fn missing_inventory_shows_the_best_source_of_what_is_still_missing() {
    let ctx = TestContext::new().await;
    let admin = ctx.app.find_or_create_default_user().await.unwrap();
    let db = ctx.db.pool();
    sqlx::raw_sql(CATALOG).execute(db).await.unwrap();
    sqlx::raw_sql(
        "UPDATE episodes SET season_number = '1' WHERE collection_id = 's1';
         INSERT INTO title_external_ids (id, title_id, library_id, source, external_kind,
                                         external_id, external_key, created_at, updated_at)
         VALUES ('film-tmdb', 'film', 'movie_default_library', 'tmdb', '', '7', 'tmdb:7',
                 '2020-01-01', '2020-01-01'),
                ('show-tmdb', 'show', 'series_default_library', 'tmdb', '', '8', 'tmdb:8',
                 '2020-01-01', '2020-01-01');",
    )
    .execute(db)
    .await
    .unwrap();
    let query = "{
        missingOfferIndex { builtAt offers unmatched }
        missingLibraryTitles { items { id offer {
            sourceName sourceKind doubt state height bitrateKbps videoCodec container language
            sizeBytes fileName
        } } }
        missingLibraryEpisodes(titleId: \"show\", collectionId: \"s1\") {
            items { id offer { sourceName state doubt } }
        }
    }";
    let before = inventory_query(&ctx.schema, &admin, query, json!({})).await;
    assert_no_errors(&before);
    assert!(before["data"]["missingOfferIndex"].is_null());
    assert!(before["data"]["missingLibraryEpisodes"]["items"][0]["offer"].is_null());

    let mut send = ctx.app.begin_missing_offer_send(&admin).await.unwrap();
    send.push(&offer_list()).unwrap();
    let summary = send.finish(false).await.unwrap();
    assert_eq!((summary.accepted, summary.unmatched), (4, 1));

    let body = inventory_query(&ctx.schema, &admin, query, json!({})).await;
    assert_no_errors(&body);
    let data = &body["data"];
    assert_eq!(
        data["missingOfferIndex"],
        json!({"builtAt": "2020-01-02T03:04:05+00:00", "offers": 4, "unmatched": 1})
    );
    assert_eq!(
        data["missingLibraryTitles"]["items"],
        json!([
            {"id": "anime", "offer": null},
            {"id": "film", "offer": {
                "sourceName": "Fonte A", "sourceKind": "DRIVE", "doubt": null, "state": "QUEUED",
                "height": 1080, "bitrateKbps": 8000, "videoCodec": "h264", "container": "mkv",
                "language": "DUAL", "sizeBytes": 6_000_000_000u64, "fileName": "film-drive.mkv"
            }},
            {"id": "show", "offer": null}
        ])
    );
    assert_eq!(
        data["missingLibraryEpisodes"]["items"],
        json!([{"id": "e2", "offer": {"sourceName": "Fonte A", "state": "NONE", "doubt": null}}])
    );

    // The movie and the episode arrive, and no new list is sent.
    sqlx::raw_sql(
        "INSERT INTO media_files (id, title_id, file_path, size_bytes, role, scan_status, created_at)
         VALUES ('film-new', 'film', '/synthetic/film.mkv', 1, 'primary', 'imported', '2020-01-01'),
                ('e2-new', 'show', '/synthetic/e2.mkv', 1, 'primary', 'imported', '2020-01-01');
         INSERT INTO file_episode_map (file_id, episode_id) VALUES ('e2-new', 'e2');",
    )
    .execute(db)
    .await
    .unwrap();
    let arrived = inventory_query(&ctx.schema, &admin, query, json!({})).await;
    assert_no_errors(&arrived);
    assert_eq!(
        arrived["data"]["missingOfferIndex"],
        data["missingOfferIndex"]
    );
    assert_eq!(
        arrived["data"]["missingLibraryEpisodes"]["items"],
        json!([])
    );
    let titles = arrived["data"]["missingLibraryTitles"]["items"]
        .as_array()
        .unwrap();
    assert!(titles.iter().all(|title| title["id"] != "film"));

    // A page that does not ask for the source never reads the list.
    sqlx::raw_sql("DROP TABLE ps_missing_offers; DROP TABLE ps_missing_offer_index;")
        .execute(db)
        .await
        .unwrap();
    let plain = inventory_query(
        &ctx.schema,
        &admin,
        "{ missingLibraryTitles { items { id } } }",
        json!({}),
    )
    .await;
    assert_no_errors(&plain);
}

async fn assert_review_expires_on_size_change(
    schema: &scryer_interface::ApiSchema,
    app: &AppUseCase,
    actor: &User,
    datastore: StoreDatastore,
) {
    let media_files = MediaFileStore::new(datastore.clone());
    let mut scan = InsertMediaFileInput {
        title_id: "present".into(),
        file_path: "/synthetic/present.mkv".into(),
        size_bytes: 4_000_000_000,
        role: MediaFileRole::Additional,
        ..Default::default()
    };
    let mark = r#"mutation($reason: MissingMovieFileReviewReason) {
        setMissingMovieFileReview(titleId: "present", fileId: "additional", reason: $reason)
    }"#;
    let inventory = r#"{
        missingLibraryTitles(filter: {facets: [MOVIE]}) { items { id } totals { movies } }
        missingLibraryMovieFileReviews(titleId: "present") { items { fileId reason } }
    }"#;

    for (reason, rejected) in [("CAM_REJECTED", true), ("CUT_CONFIRMED", false)] {
        for review_visible in [true, false, true] {
            if review_visible {
                let body = inventory_query(schema, actor, mark, json!({"reason": reason})).await;
                assert_no_errors(&body);
                assert_eq!(body["data"]["setMissingMovieFileReview"], true);
            } else {
                assert_eq!(
                    media_files
                        .insert_scanned_media_file(&scan)
                        .await
                        .unwrap()
                        .unwrap()
                        .id,
                    "additional"
                );
                scan.size_bytes += 1;
                let retained = SqlRuntime::fetch_optional(
                    datastore.read_exec(),
                    "SELECT 1 AS present FROM ps_missing_movie_file_reviews
                     WHERE title_id = 'present' AND file_id = 'additional'",
                    &[],
                )
                .await
                .unwrap();
                assert!(retained.is_some());
            }

            let body = inventory_query(schema, actor, inventory, json!({})).await;
            assert_no_errors(&body);
            let page = &body["data"]["missingLibraryTitles"];
            let missing = rejected && review_visible;
            assert_eq!(page["totals"]["movies"], 1 + i64::from(missing));
            assert_eq!(
                page["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|row| row["id"] == "present"),
                missing
            );
            let reviews = if review_visible {
                json!([{"fileId": "additional", "reason": reason}])
            } else {
                json!([])
            };
            assert_eq!(
                body["data"]["missingLibraryMovieFileReviews"]["items"],
                reviews
            );
            let mut export = app
                .missing_inventory_export(
                    actor,
                    Filter {
                        facets: vec![MediaFacet::Movie],
                        ..Default::default()
                    },
                    ExportFormat::Csv,
                )
                .await
                .unwrap();
            let exported = export.next_page().await.unwrap();
            assert_eq!(exported.iter().any(|row| row.id == "present"), missing);
        }

        let unchanged = inventory_query(schema, actor, mark, json!({"reason": reason})).await;
        assert_no_errors(&unchanged);
        assert_eq!(unchanged["data"]["setMissingMovieFileReview"], false);
    }
    let cleared = inventory_query(schema, actor, mark, json!({"reason": null})).await;
    assert_no_errors(&cleared);
    assert_eq!(cleared["data"]["setMissingMovieFileReview"], true);
}

async fn assert_missing_inventory_editorial_decisions(
    schema: &scryer_interface::ApiSchema,
    app: &AppUseCase,
    actor: &User,
    remove_copy: impl Future<Output = ()>,
) {
    let mark = r#"mutation($reason: MissingMovieFileReviewReason) {
        setMissingMovieFileReview(titleId: "present", fileId: "additional", reason: $reason)
    }"#;
    let inventory = r#"{
        missingLibraryTitles(filter: {facets: [MOVIE]}) {
            items { id priority }
            totals { titles movies }
        }
    }"#;
    let prioritize = r#"mutation($priority: MissingInventoryPriority!) {
        setMissingInventoryPriority(targets: [
            {titleId: "present"}, {titleId: "show", episodeId: "e2"},
            {titleId: "anime", episodeId: "ae2"}
        ], priority: $priority)
    }"#;
    for (reason, missing) in [("CUT_CONFIRMED", false), ("CAM_REJECTED", true)] {
        let body = inventory_query(schema, actor, mark, json!({"reason": reason})).await;
        assert_no_errors(&body);
        let reviews = inventory_query(
            schema,
            actor,
            r#"{ missingLibraryMovieFileReviews(titleId: "present") {
                items { fileId reason replacementPriority }
            } }"#,
            json!({}),
        )
        .await;
        assert_no_errors(&reviews);
        assert_eq!(
            reviews["data"]["missingLibraryMovieFileReviews"]["items"],
            json!([
                {"fileId": "additional", "reason": reason, "replacementPriority": !missing}
            ])
        );
        let page = inventory_query(schema, actor, inventory, json!({})).await;
        assert_no_errors(&page);
        assert_eq!(
            page["data"]["missingLibraryTitles"]["totals"]["movies"],
            1 + i64::from(missing)
        );
        for format in [ExportFormat::M3u, ExportFormat::Csv] {
            let mut reader = app
                .missing_inventory_export(
                    actor,
                    Filter {
                        facets: vec![MediaFacet::Movie],
                        ..Default::default()
                    },
                    format,
                )
                .await
                .unwrap();
            let exported = reader.next_page().await.unwrap();
            assert_eq!(exported.iter().any(|row| row.id == "present"), missing);
        }
    }

    let body = inventory_query(schema, actor, prioritize, json!({"priority": "HIGH"})).await;
    assert_no_errors(&body);
    assert_eq!(body["data"]["setMissingInventoryPriority"], 3);
    let page_query = r#"query($cursor: String) {
        missingLibraryTitles(filter: {facets: [MOVIE]}, first: 1, after: $cursor) {
            items { id priority }
            pageInfo { endCursor hasNextPage }
        }
    }"#;
    let first = inventory_query(schema, actor, page_query, json!({})).await;
    assert_no_errors(&first);
    let first = &first["data"]["missingLibraryTitles"];
    assert_eq!(
        first["items"],
        json!([{"id": "present", "priority": "HIGH"}])
    );
    assert_eq!(first["pageInfo"]["hasNextPage"], true);
    let second = inventory_query(
        schema,
        actor,
        page_query,
        json!({
            "cursor": first["pageInfo"]["endCursor"]
        }),
    )
    .await;
    assert_no_errors(&second);
    assert_eq!(
        second["data"]["missingLibraryTitles"]["items"],
        json!([
            {"id": "film", "priority": "NORMAL"}
        ])
    );

    let episode = inventory_query(
        schema,
        actor,
        r#"{ missingLibraryEpisodes(titleId: "show", collectionId: "s1") {
            items { id priority }
        } }"#,
        json!({}),
    )
    .await;
    assert_no_errors(&episode);
    assert_eq!(
        episode["data"]["missingLibraryEpisodes"]["items"],
        json!([
            {"id": "e2", "priority": "HIGH"}
        ])
    );
    let anime_page = r#"query($after: String) {
        missingLibraryEpisodes(titleId: "anime", collectionId: "a1", first: 1, after: $after) {
            items { id priority }
            pageInfo { endCursor hasNextPage }
        }
    }"#;
    let high = inventory_query(schema, actor, anime_page, json!({})).await;
    assert_no_errors(&high);
    let high = &high["data"]["missingLibraryEpisodes"];
    assert_eq!(high["items"], json!([{"id": "ae2", "priority": "HIGH"}]));
    assert_eq!(high["pageInfo"]["hasNextPage"], true);
    let next = inventory_query(
        schema,
        actor,
        anime_page,
        json!({
            "after": high["pageInfo"]["endCursor"]
        }),
    )
    .await;
    assert_no_errors(&next);
    assert_eq!(
        next["data"]["missingLibraryEpisodes"]["items"],
        json!([
            {"id": "ae1", "priority": "NORMAL"}
        ])
    );

    let body = inventory_query(schema, actor, prioritize, json!({"priority": "NORMAL"})).await;
    assert_no_errors(&body);
    assert_eq!(body["data"]["setMissingInventoryPriority"], 3);
    let body = inventory_query(schema, actor, mark, json!({})).await;
    assert_no_errors(&body);
    assert_eq!(
        inventory_query(schema, actor, inventory, json!({})).await["data"]["missingLibraryTitles"]
            ["totals"]["movies"],
        1
    );
    let body = inventory_query(schema, actor, mark, json!({"reason": "CAM_REJECTED"})).await;
    assert_no_errors(&body);

    remove_copy.await;
    assert_eq!(
        inventory_query(schema, actor, inventory, json!({})).await["data"]["missingLibraryTitles"]
            ["totals"]["movies"],
        2
    );
    let outstanding = inventory_query(
        schema,
        actor,
        r#"{ missingLibraryMovieFileReviews(titleId: "present") {
            items { fileId reason }
        } }"#,
        json!({}),
    )
    .await;
    assert_no_errors(&outstanding);
    assert_eq!(
        outstanding["data"]["missingLibraryMovieFileReviews"]["items"],
        json!([{"fileId": "additional", "reason": "CAM_REJECTED"}])
    );
    let body = inventory_query(schema, actor, mark, json!({})).await;
    assert_no_errors(&body);
    assert_eq!(body["data"]["setMissingMovieFileReview"], true);
}

async fn assert_export_pagination(app: &AppUseCase, actor: &scryer_domain::User) {
    let mut viewer = actor.clone();
    viewer.authorization = UserAuthorization {
        app: AppPermissionMask::NONE,
        libraries: HashMap::from([(
            "movie_default_library".to_string(),
            LibraryPermissionMask::from_permission(LibraryPermission::View),
        )]),
        loaded: true,
        ..Default::default()
    };
    assert!(matches!(
        app.missing_inventory_export(&viewer, Filter::default(), ExportFormat::M3u)
            .await,
        Err(AppError::UnauthorizedReason {
            reason: "AUTHORIZATION_LIBRARY_ACCESS_DENIED",
            ..
        })
    ));
    let cases = [
        (Gap::AnyGap, vec!["ae1", "ae2", "e2", "e4", "extra", "film"]),
        (Gap::WholeSeasonMissing, vec!["ae1", "ae2", "e4"]),
        (Gap::ExactlyOneEpisodeMissing, vec!["e2", "e4", "extra"]),
    ];
    for (gap, expected) in cases {
        let mut reader = app
            .missing_inventory_export(
                actor,
                Filter {
                    gap,
                    ..Filter::default()
                },
                ExportFormat::Csv,
            )
            .await
            .unwrap();
        let mut ids = Vec::new();
        let mut ended = false;
        for _ in 0..10 {
            let page = tokio::time::timeout(Duration::from_secs(30), reader.next_page())
                .await
                .unwrap()
                .unwrap();
            if page.is_empty() {
                ended = true;
                break;
            }
            for item in page {
                if item.id == "film" {
                    assert_eq!(item.title, "=Film\r\n#EXTM3U\t");
                    assert_eq!(item.date.as_deref(), Some("2020-01-01"));
                    assert_eq!(item.external_ids.unwrap()["title"][0]["value"], "tt1234567");
                } else if item.id == "e2" {
                    assert_eq!(
                        item.episode.unwrap().title.as_deref(),
                        Some("@Episode\r\nTitle")
                    );
                    assert_eq!(item.date.as_deref(), Some("2020-01-02"));
                    let external_ids = item.external_ids.unwrap();
                    assert_eq!(external_ids["episode"][0]["value"], "42");
                    assert_eq!(external_ids["episode"][1]["value"], "123");
                }
                ids.push(item.id);
            }
        }
        assert!(ended, "export did not finish");
        ids.sort_unstable();
        assert_eq!(ids, expected);
    }
}

const EXPORT_CURSOR_CATALOG: &str = "
    UPDATE titles SET catalog_sort_key = 'show', catalog_name_tie_key = 'Show' WHERE id = 'show';
    WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 105)
    INSERT INTO titles (id, name, catalog_sort_key, catalog_name_tie_key, facet,
                        library_id, root_folder_id, monitored, status, created_at)
    SELECT 'export-film-' || CAST(i AS TEXT), 'Same name', 'same name', 'Same name',
           'movie', 'movie_default_library',
           'canonical_root_for_movie_default_library', FALSE, 'active', '2020-01-01' FROM n;
    WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 105)
    INSERT INTO collections (id, title_id, collection_type, collection_index, monitored, created_at)
    SELECT 'export-season-' || CAST(i AS TEXT), 'show', 'season', CAST(i + 10 AS TEXT),
           FALSE, '2020-01-01' FROM n;
    INSERT INTO collections (id, title_id, collection_type, collection_index, monitored, created_at)
    VALUES ('export-season-big', 'show', 'season', '999', FALSE, '2020-01-01');
    WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 105)
    INSERT INTO episodes (id, title_id, collection_id, episode_type, episode_number,
                          air_date, monitored, created_at)
    SELECT 'export-episode-' || CAST(i AS TEXT), 'show', 'export-season-' || CAST(i AS TEXT),
           'standard', '1', '2020-01-01', FALSE, '2020-01-01' FROM n;
    WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 105)
    INSERT INTO episodes (id, title_id, collection_id, episode_type, episode_number,
                          air_date, monitored, created_at)
    SELECT 'export-big-' || CAST(i AS TEXT), 'show', 'export-season-big', 'standard',
           CAST(i AS TEXT), '2020-01-02', FALSE, '2020-01-01' FROM n;";

const EXPORT_ORDER_CATALOG: &str = "
    INSERT INTO titles (id, name, catalog_sort_key, catalog_name_tie_key, facet, library_id,
                        root_folder_id, monitored, status, created_at)
    VALUES
        ('order-z', 'Alpha', 'alpha', 'Alpha', 'series', 'series_default_library',
         'canonical_root_for_series_default_library', FALSE, 'active', '2020-01-01'),
        ('order-movie', 'Beta', 'beta', 'Beta', 'movie', 'movie_default_library',
         'canonical_root_for_movie_default_library', FALSE, 'active', '2020-01-01'),
        ('order-a', 'Charlie', 'charlie', 'Charlie', 'series', 'series_default_library',
         'canonical_root_for_series_default_library', FALSE, 'active', '2020-01-01');
    INSERT INTO collections (id, title_id, collection_type, collection_index, monitored, created_at)
    VALUES
        ('order-a10', 'order-z', 'season', '10', FALSE, '2020-01-01'),
        ('order-b2', 'order-z', 'season', '2', FALSE, '2020-01-01'),
        ('order-x0', 'order-z', 'specials', '0', FALSE, '2020-01-01'),
        ('order-c1', 'order-a', 'season', '1', FALSE, '2020-01-01');
    INSERT INTO episodes (id, title_id, collection_id, episode_type, episode_number,
                          air_date, monitored, created_at)
    VALUES
        ('order-a-s10', 'order-z', 'order-a10', 'standard', '1', '2020-01-01', FALSE, '2020-01-01'),
        ('order-b-e10', 'order-z', 'order-b2', 'standard', '10', '2020-01-01', FALSE, '2020-01-01'),
        ('order-c-e9', 'order-z', 'order-b2', 'standard', '9', '2020-01-01', FALSE, '2020-01-01'),
        ('order-d-e9', 'order-z', 'order-b2', 'standard', '9', '2020-01-01', FALSE, '2020-01-01'),
        ('order-special', 'order-z', 'order-x0', 'special', '1', '2020-01-01', FALSE, '2020-01-01'),
        ('order-last', 'order-a', 'order-c1', 'standard', '1', '2020-01-01', FALSE, '2020-01-01');";

async fn assert_export_order(app: &AppUseCase, actor: &User) {
    let mut reader = app
        .missing_inventory_export(actor, Filter::default(), ExportFormat::Csv)
        .await
        .unwrap();
    let mut ids = Vec::new();
    for _ in 0..10 {
        let page = tokio::time::timeout(Duration::from_secs(30), reader.next_page())
            .await
            .unwrap()
            .unwrap();
        if page.is_empty() {
            assert_eq!(
                ids,
                [
                    "order-c-e9",
                    "order-d-e9",
                    "order-b-e10",
                    "order-a-s10",
                    "order-special",
                    "order-movie",
                    "order-last",
                ]
            );
            return;
        }
        ids.extend(
            page.into_iter()
                .map(|item| item.id)
                .filter(|id| id.starts_with("order-")),
        );
    }
    panic!("ordered export did not end");
}

const CHANGE_EXPORT_CATALOG: &str = "
    UPDATE titles SET deleted_at = '2020-01-02' WHERE id = 'export-film-99';
    INSERT INTO titles (id, name, catalog_sort_key, catalog_name_tie_key, facet, library_id,
                        root_folder_id, monitored, status, created_at)
    VALUES ('snapshot-new', 'ZZZ', 'zzz', 'ZZZ', 'movie', 'movie_default_library',
            'canonical_root_for_movie_default_library', FALSE, 'active', '2020-01-01');";

async fn assert_export_snapshot(app: &AppUseCase, actor: &User, change: impl Future<Output = ()>) {
    let open = || {
        app.missing_inventory_export(
            actor,
            Filter {
                library_ids: vec!["movie_default_library".into()],
                ..Filter::default()
            },
            ExportFormat::M3u,
        )
    };
    let mut reader = tokio::time::timeout(Duration::from_secs(30), open())
        .await
        .unwrap()
        .unwrap();
    let first = tokio::time::timeout(Duration::from_secs(30), reader.next_page())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first.len(), 100);
    assert!(!first.iter().any(|row| row.id == "export-film-99"));
    tokio::time::timeout(Duration::from_secs(30), change)
        .await
        .unwrap();
    let second = tokio::time::timeout(Duration::from_secs(30), reader.next_page())
        .await
        .unwrap()
        .unwrap();
    assert!(second.iter().any(|row| row.id == "export-film-99"));
    assert!(!second.iter().any(|row| row.id == "snapshot-new"));
    assert!(
        tokio::time::timeout(Duration::from_secs(30), reader.next_page())
            .await
            .unwrap()
            .unwrap()
            .is_empty()
    );

    let mut fresh = tokio::time::timeout(Duration::from_secs(30), open())
        .await
        .unwrap()
        .unwrap();
    let first = tokio::time::timeout(Duration::from_secs(30), fresh.next_page())
        .await
        .unwrap()
        .unwrap();
    let second = tokio::time::timeout(Duration::from_secs(30), fresh.next_page())
        .await
        .unwrap()
        .unwrap();
    assert!(
        !first
            .iter()
            .chain(&second)
            .any(|row| row.id == "export-film-99")
    );
    assert!(second.iter().any(|row| row.id == "snapshot-new"));
}

async fn assert_export_cursor(app: &AppUseCase, actor: &scryer_domain::User) {
    for (gap, prefixes) in [
        (
            Gap::AnyGap,
            vec!["export-film-", "export-episode-", "export-big-"],
        ),
        (
            Gap::WholeSeasonMissing,
            vec!["export-episode-", "export-big-"],
        ),
        (Gap::ExactlyOneEpisodeMissing, vec!["export-episode-"]),
    ] {
        let mut reader = app
            .missing_inventory_export(
                actor,
                Filter {
                    gap,
                    ..Filter::default()
                },
                ExportFormat::M3u,
            )
            .await
            .unwrap();
        let mut expected = Vec::new();
        for prefix in prefixes {
            let mut ids: Vec<_> = (1..=105)
                .map(|number| format!("{prefix}{number}"))
                .collect();
            if prefix == "export-film-" {
                ids.sort_unstable();
            }
            expected.extend(ids);
        }
        let mut actual = Vec::new();
        // The fixture has fewer than ten pages even with separate film and episode batches.
        let mut ended = false;
        for _ in 0..10 {
            let page = tokio::time::timeout(Duration::from_secs(30), reader.next_page())
                .await
                .unwrap()
                .unwrap();
            assert!(page.len() <= 100);
            if page.is_empty() {
                assert_eq!(actual, expected);
                ended = true;
                break;
            }
            for item in page
                .into_iter()
                .filter(|item| item.id.starts_with("export-"))
            {
                actual.push(item.id);
            }
        }
        assert!(ended, "export did not finish after all cursor pages");
    }
}

#[tokio::test]
async fn missing_inventory_export_sqlite_crosses_title_collection_and_episode_cursors() {
    let ctx = TestContext::new().await;
    let actor = ctx.app.find_or_create_default_user().await.unwrap();
    let pool = ctx.db.pool();
    sqlx::raw_sql(CATALOG).execute(pool).await.unwrap();
    sqlx::raw_sql(EXPORT_CURSOR_CATALOG)
        .execute(pool)
        .await
        .unwrap();
    assert_export_cursor(&ctx.app, &actor).await;
    sqlx::raw_sql(EXPORT_ORDER_CATALOG)
        .execute(pool)
        .await
        .unwrap();
    assert_export_order(&ctx.app, &actor).await;
}

#[tokio::test]
async fn missing_inventory_export_sqlite_keeps_one_snapshot() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("inventory.sqlite");
    let ctx = TestContext::new_with_database_path(database.to_str().unwrap()).await;
    let actor = ctx.app.find_or_create_default_user().await.unwrap();
    let pool = ctx.db.pool();
    sqlx::raw_sql(CATALOG).execute(pool).await.unwrap();
    sqlx::raw_sql(EXPORT_CURSOR_CATALOG)
        .execute(pool)
        .await
        .unwrap();
    assert_export_snapshot(&ctx.app, &actor, async {
        sqlx::raw_sql(CHANGE_EXPORT_CATALOG)
            .execute(pool)
            .await
            .unwrap();
    })
    .await;
}

// Equal names and years, a null year, reverse-ordered IDs, decimal and null
// episode numbers. The same fixture and assertions run on both engines.
const PAGINATION_CATALOG: &str = "
    UPDATE titles SET year = 2000, catalog_sort_key = 'film', catalog_name_tie_key = 'Film'
     WHERE id = 'film';
    INSERT INTO titles
        (id, name, facet, library_id, monitored, status, created_at, root_folder_id,
         year, catalog_sort_key, catalog_name_tie_key)
    VALUES
        ('film-b', 'Film', 'movie', 'movie_default_library', FALSE, 'active', '2020-01-01',
         'canonical_root_for_movie_default_library', 2000, 'film', 'Film'),
        ('aaa-null-year', 'Film', 'movie', 'movie_default_library', FALSE, 'active', '2020-01-01',
         'canonical_root_for_movie_default_library', NULL, 'film', 'Film');
    INSERT INTO collections (id, title_id, collection_type, collection_index, monitored, created_at)
    VALUES ('s0-ten', 'show', 'season', '10', FALSE, '2020-01-01');
    INSERT INTO episodes
        (id, title_id, collection_id, episode_type, episode_number, air_date, monitored, created_at)
    VALUES
        ('s2-a-ten', 'show', 's2', 'standard', '10', '2020-01-01', FALSE, '2020-01-01'),
        ('s2-b-null', 'show', 's2', 'standard', NULL, '2020-01-01', FALSE, '2020-01-01'),
        ('s2-c-two', 'show', 's2', 'standard', '2', '2020-01-01', FALSE, '2020-01-01'),
        ('s2-d-decimal', 'show', 's2', 'standard', '2.5', '2020-01-01', FALSE, '2020-01-01'),
        ('s10-one', 'show', 's0-ten', 'standard', '1', '2020-01-01', FALSE, '2020-01-01');
    INSERT INTO media_files (id, title_id, file_path, size_bytes, role, scan_status, created_at)
    VALUES ('copy', 'show', '/synthetic/copy.mkv', 1, 'additional', 'imported', '2020-01-01');
    INSERT INTO file_episode_map (file_id, episode_id) VALUES ('copy', 'e1');";

fn yesterday_cursor(cursor: &Value) -> (Value, Value) {
    let bytes = URL_SAFE_NO_PAD.decode(cursor.as_str().unwrap()).unwrap();
    let mut decoded: Value = serde_json::from_slice(&bytes).unwrap();
    let day: chrono::NaiveDate = decoded["day"].as_str().unwrap().parse().unwrap();
    let yesterday = json!(day.pred_opt().unwrap().to_string());
    decoded["day"] = yesterday.clone();
    let cursor = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&decoded).unwrap());
    (json!(cursor), yesterday)
}

async fn assert_inventory_pagination(schema: &scryer_interface::ApiSchema, actor: &User) {
    let query = format!(
        "query($after: String, $filter: MissingLibraryFilter) {{
            missingLibraryTitles(first: 1, after: $after, filter: $filter) {{ {SELECT} }}
        }}"
    );
    for (gap, expected_ids, expected_totals) in [
        (
            "ANY_GAP",
            &["anime", "film", "film-b", "aaa-null-year", "show"][..],
            [5, 3, 10, 3],
        ),
        ("WHOLE_SEASON_MISSING", &["anime", "show"][..], [2, 0, 8, 3]),
        (
            "EXACTLY_ONE_EPISODE_MISSING",
            &["anime", "show"][..],
            [2, 0, 3, 1],
        ),
    ] {
        let mut after = Value::Null;
        let mut yesterday = Value::Null;
        let mut seen = [0_i64; 4];
        for (index, id) in expected_ids.iter().enumerate() {
            let body = inventory_query(
                schema,
                actor,
                &query,
                json!({"after": after, "filter": {"gap": gap, "facets": []}}),
            )
            .await;
            assert_no_errors(&body);
            let page = &body["data"]["missingLibraryTitles"];
            assert_eq!(page["items"].as_array().unwrap().len(), 1);
            assert_eq!(page["items"][0]["id"].as_str(), Some(*id));
            assert_eq!(
                page["pageInfo"]["hasNextPage"],
                index + 1 < expected_ids.len()
            );
            let totals = &page["totals"];
            seen[0] += 1;
            for (offset, key) in ["movies", "episodes", "wholeSeasons"].iter().enumerate() {
                seen[offset + 1] += page["items"][0]["counts"][*key].as_i64().unwrap();
            }
            for (key, expected) in ["titles", "movies", "episodes", "wholeSeasons"]
                .into_iter()
                .zip(expected_totals)
            {
                assert_eq!(totals[key], expected, "{gap} {key}");
            }
            after = page["pageInfo"]["endCursor"].clone();
            if index == 0 {
                (after, yesterday) = yesterday_cursor(&after);
            } else {
                let bytes = URL_SAFE_NO_PAD.decode(after.as_str().unwrap()).unwrap();
                assert_eq!(
                    serde_json::from_slice::<Value>(&bytes).unwrap()["day"],
                    yesterday
                );
            }
        }
        assert_eq!(seen, expected_totals, "{gap}");
    }

    for (selection, ids) in [
        (
            r#"missingLibrarySeasons(titleId: "show", first: 1, after: $after)"#,
            &["s1", "s2", "s0-ten"][..],
        ),
        (
            r#"missingLibrarySeasons(titleId: "anime", first: 1, after: $after)"#,
            &["a1", "specials"][..],
        ),
        (
            r#"missingLibraryEpisodes(titleId: "show", collectionId: "s2", first: 1, after: $after)"#,
            &["e4", "s2-c-two", "s2-d-decimal", "s2-a-ten", "s2-b-null"][..],
        ),
    ] {
        let query = format!(
            "query($after: String) {{
                page: {selection} {{ items {{ id }} pageInfo {{ endCursor hasNextPage }} }}
            }}"
        );
        let mut after = Value::Null;
        for (index, id) in ids.iter().enumerate() {
            let body = inventory_query(schema, actor, &query, json!({"after": after})).await;
            assert_no_errors(&body);
            let page = &body["data"]["page"];
            assert_eq!(page["items"], json!([{"id": id}]));
            assert_eq!(page["pageInfo"]["hasNextPage"], index + 1 < ids.len());
            after = page["pageInfo"]["endCursor"].clone();
        }
    }

    let body = inventory_query(
        schema,
        actor,
        r#"{
            missingLibraryTitles(filter: { facets: [SERIES, MOVIE] }) {
                items { id } totals { titles episodes }
            }
            missingLibrarySeasons(titleId: "anime", filter: { facets: [SERIES, MOVIE] }) {
                items { id }
            }
            missingLibraryEpisodes(titleId: "anime", collectionId: "a1", facets: [SERIES, MOVIE]) {
                items { id }
            }
        }"#,
        json!({}),
    )
    .await;
    assert_no_errors(&body);
    assert_eq!(
        body["data"]["missingLibraryTitles"],
        json!({
            "items": [{"id":"film"}, {"id":"film-b"}, {"id":"aaa-null-year"}, {"id":"show"}],
            "totals": {"titles":4, "episodes":7}
        })
    );
    assert_eq!(body["data"]["missingLibrarySeasons"]["items"], json!([]));
    assert_eq!(body["data"]["missingLibraryEpisodes"]["items"], json!([]));
}

const PRIORITY_CURSOR_CATALOG: &str = "
    INSERT INTO titles (id, name, facet, library_id, root_folder_id, status, created_at,
                        catalog_sort_key, catalog_name_tie_key)
    SELECT 'cursor-' || l.facet || n.i, 'Cursor ' || n.i, l.facet, l.id,
           'canonical_root_for_' || l.id, 'active', '2020-01-01', 'cursor ' || n.i, 'Cursor ' || n.i
      FROM libraries l CROSS JOIN (SELECT 1 AS i UNION ALL SELECT 2 UNION ALL SELECT 3) n
     WHERE l.is_default AND l.facet IN ('anime', 'series');
    INSERT INTO collections (id, title_id, collection_type, collection_index, created_at)
    SELECT 'season-' || id, id, 'season', '1', '2020-01-01' FROM titles WHERE id LIKE 'cursor-%';
    INSERT INTO episodes (id, title_id, collection_id, episode_type, episode_number, air_date, created_at)
    SELECT 'ep-' || c.title_id, c.title_id, c.id, 'standard', '1', '2020-01-01', '2020-01-01'
      FROM collections c WHERE c.title_id LIKE 'cursor-%';";

async fn assert_priority_cursor_crosses_bands(schema: &scryer_interface::ApiSchema, actor: &User) {
    let mark = inventory_query(
        schema,
        actor,
        r#"mutation {
        setMissingInventoryPriority(targets: [
            {titleId: "cursor-anime2", episodeId: "ep-cursor-anime2"},
            {titleId: "cursor-series2", episodeId: "ep-cursor-series2"},
            {titleId: "cursor-series3", episodeId: "ep-cursor-series3"},
            {titleId: "show", episodeId: "e1"}
        ], priority: HIGH)
    }"#,
        json!({}),
    )
    .await;
    assert_no_errors(&mark);
    assert_eq!(mark["data"]["setMissingInventoryPriority"], 4);
    let query = r#"query($filter: MissingLibraryFilter!, $first: Int!, $after: String) {
        missingLibraryTitles(filter: $filter, first: $first, after: $after) {
            items { id priority libraryId counts { episodes wholeSeasons } }
            pageInfo { endCursor hasNextPage }
        }
    }"#;
    for gap in ["WHOLE_SEASON_MISSING", "EXACTLY_ONE_EPISODE_MISSING"] {
        let filter =
            json!({"gap": gap, "libraryIds": ["series_default_library", "anime_default_library"]});
        let full = inventory_query(
            schema,
            actor,
            query,
            json!({"filter": filter, "first": 100}),
        )
        .await;
        assert_no_errors(&full);
        let expected = full["data"]["missingLibraryTitles"]["items"]
            .as_array()
            .unwrap();
        let high: Vec<_> = expected
            .iter()
            .filter(|item| item["priority"] == "HIGH")
            .map(|item| item["id"].as_str().unwrap())
            .collect();
        assert_eq!(high, ["cursor-anime2", "cursor-series2", "cursor-series3"]);

        let mut actual = Vec::new();
        let mut after = Value::Null;
        for _ in 0..expected.len().div_ceil(2) {
            let page = inventory_query(
                schema,
                actor,
                query,
                json!({"filter": filter, "first": 2, "after": after}),
            )
            .await;
            assert_no_errors(&page);
            let page = &page["data"]["missingLibraryTitles"];
            let items = page["items"].as_array().unwrap();
            if actual.len() == 2 {
                assert_eq!(items[0]["priority"], "HIGH");
                assert_eq!(items[1]["priority"], "NORMAL");
            }
            actual.extend(items.iter().cloned());
            assert_eq!(
                page["pageInfo"]["hasNextPage"],
                actual.len() < expected.len()
            );
            after = page["pageInfo"]["endCursor"].clone();
        }
        assert_eq!(&actual, expected);
    }
}

#[tokio::test]
async fn missing_inventory_sqlite_priority_cursor_crosses_bands() {
    let ctx = TestContext::new().await;
    let actor = ctx.app.find_or_create_default_user().await.unwrap();
    sqlx::raw_sql(CATALOG).execute(ctx.db.pool()).await.unwrap();
    sqlx::raw_sql(PRIORITY_CURSOR_CATALOG)
        .execute(ctx.db.pool())
        .await
        .unwrap();
    assert_priority_cursor_crosses_bands(&ctx.schema, &actor).await;
}

#[tokio::test]
async fn missing_inventory_sqlite_paginates_catalog() {
    let ctx = TestContext::new().await;
    seed_typed_settings_definitions(&ctx).await;
    let actor = ctx.app.find_or_create_default_user().await.unwrap();
    sqlx::raw_sql(CATALOG).execute(ctx.db.pool()).await.unwrap();
    sqlx::raw_sql(PAGINATION_CATALOG)
        .execute(ctx.db.pool())
        .await
        .unwrap();
    assert_inventory_pagination(&ctx.schema, &actor).await;

    let body = inventory_query(
        &ctx.schema,
        &actor,
        r#"mutation {
            updateGeneralSettings(input: { disabledFacets: [ANIME] }) { disabledFacets }
        }"#,
        json!({}),
    )
    .await;
    assert_no_errors(&body);
    assert_eq!(
        body["data"]["updateGeneralSettings"]["disabledFacets"],
        json!(["ANIME"])
    );
    sqlx::raw_sql(
        "INSERT INTO media_files (id, title_id, file_path, size_bytes, created_at)
         VALUES ('disabled-copy', 'anime', '/synthetic/disabled.mkv', 1, '2020-01-01');
         INSERT INTO file_episode_map (file_id, episode_id) VALUES ('disabled-copy', 'ae1');
         INSERT INTO ps_file_tag_assignments (file_id, tag_id, rule_id, assigned_at)
         VALUES ('disabled-copy', 'system:low_quality', '', '2020-01-01T00:00:00.000Z');",
    )
    .execute(ctx.db.pool())
    .await
    .unwrap();
    let body = inventory_query(
        &ctx.schema,
        &actor,
        r#"{
            missingLibraryTitles { items { id } totals { titles episodes } }
            disabledOnly: missingLibraryTitles(filter: { facets: [ANIME] }) {
                items { id } totals { titles }
            }
            missingLibrarySeasons(titleId: "anime") { items { id } }
            missingLibraryEpisodes(titleId: "anime", collectionId: "a1") { items { id } }
            missingLibraryImprovements(facets: [ANIME]) { items { id } }
        }"#,
        json!({}),
    )
    .await;
    assert_no_errors(&body);
    assert_eq!(
        body["data"]["missingLibraryTitles"],
        json!({
            "items": [{"id":"film"}, {"id":"film-b"}, {"id":"aaa-null-year"}, {"id":"show"}],
            "totals": {"titles":4, "episodes":7}
        })
    );
    assert_eq!(
        body["data"]["disabledOnly"],
        json!({"items": [], "totals": {"titles": 0}})
    );
    assert_eq!(body["data"]["missingLibrarySeasons"]["items"], json!([]));
    assert_eq!(body["data"]["missingLibraryEpisodes"]["items"], json!([]));
    assert_eq!(
        body["data"]["missingLibraryImprovements"],
        json!({"items": []})
    );
}

#[tokio::test]
async fn missing_inventory_postgres_matches_catalog_semantics() {
    use scryer_infrastructure_datastore::{MigrationMode, postgres, ps_migrations};
    use scryer_infrastructure_library::media::libraries::store::LibraryStore;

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
    // The account lives in the context's own database, so load its permissions there.
    let actor = ctx.app.attach_user_authorization(actor).await.unwrap();
    let datastore = StoreDatastore::Postgres { pool: pool.clone() };
    let libraries = Arc::new(LibraryStore::new(datastore.clone()));
    let app = ctx.app.with_test_overrides(|builder| {
        builder
            .with_libraries(libraries)
            .with_quality_profile_slot_store(Arc::new(QualityProfileSlotStore::new(
                datastore.clone(),
            )))
    });
    assert_export_pagination(&app, &actor).await;
    let schema = scryer_interface::build_schema(app.clone(), ctx.auth_runtime.clone());
    let query = format!(
        r#"{{
            missingLibraryTitles(filter: {{gap: WHOLE_SEASON_MISSING}}, first: 1) {{ {SELECT} }}
            missingLibrarySeasons(titleId: "show", first: 1) {{ items {{ id missingEpisodes }} }}
            missingLibraryEpisodes(titleId: "show", collectionId: "s1", first: 1) {{ items {{ id }} }}
        }}"#
    );
    let response = schema
        .execute(async_graphql::Request::new(query).data(actor.clone()))
        .await;
    assert_missing_inventory_editorial_decisions(&schema, &app, &actor, async {
        assert_eq!(
            sqlx::query("DELETE FROM media_files WHERE id = 'additional'")
                .execute(&pool)
                .await
                .unwrap()
                .rows_affected(),
            1
        );
    })
    .await;
    sqlx::query(
        "INSERT INTO media_files
        (id, title_id, file_path, size_bytes, role, scan_status, created_at)
        VALUES ('additional', 'present', '/synthetic/present.mkv', 1, 'additional',
                'review_required', '2020-01-01')",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert_review_expires_on_size_change(&schema, &app, &actor, datastore).await;
    sqlx::raw_sql(PAGINATION_CATALOG)
        .execute(&pool)
        .await
        .unwrap();
    assert_inventory_pagination(&schema, &actor).await;
    sqlx::raw_sql(EXPORT_CURSOR_CATALOG)
        .execute(&pool)
        .await
        .unwrap();
    assert_export_cursor(&app, &actor).await;
    assert_export_snapshot(&app, &actor, async {
        sqlx::raw_sql(CHANGE_EXPORT_CATALOG)
            .execute(&pool)
            .await
            .unwrap();
    })
    .await;
    sqlx::raw_sql(EXPORT_ORDER_CATALOG)
        .execute(&pool)
        .await
        .unwrap();
    assert_export_order(&app, &actor).await;
    sqlx::raw_sql(PRIORITY_CURSOR_CATALOG)
        .execute(&pool)
        .await
        .unwrap();
    assert_priority_cursor_crosses_bands(&schema, &actor).await;
    sqlx::raw_sql(IMPROVEMENT_CATALOG)
        .execute(&pool)
        .await
        .unwrap();
    assert_improvement_pages(&schema, &actor).await;
    seed_improvement_settings(&ctx).await;
    assert_improvement_medium_profile(&schema, &actor).await;
    sqlx::raw_sql(IMPROVEMENT_EPISODE_ORDER)
        .execute(&pool)
        .await
        .unwrap();
    assert_improvement_episode_order(&schema, &actor).await;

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
