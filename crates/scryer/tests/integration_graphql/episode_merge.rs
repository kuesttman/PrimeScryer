//! Doubled episode merge through GraphQL, against the real stores of both
//! engines, with a synthetic provider answer.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use async_graphql::{Request, Variables};
use scryer_application::testing::AppUseCaseTestExt;
use scryer_application::{
    AppResult, EpisodeMerge, EpisodeRowNumber, EpisodeUnionApproval, InsertMediaFileInput, JobKey,
    JobTriggerSource, LibraryProbeRepository, LibraryProbeSignature, LibraryRepository,
    LifecycleExclusionRepository, MediaFileRepository, ShowRepository, TitleRepository,
};
use scryer_domain::{
    AppPermissionMask, Collection, CollectionType, Episode, ExternalId, Id, LifecycleRuleExclusion,
    LifecycleRuleSubjectKind, MediaFacet, Title, User,
};
use scryer_infrastructure_configuration::customization::lifecycle_evaluation_store::LifecycleEvaluationStore;
use scryer_infrastructure_library::media::libraries::scan_unmatched_store::LibraryScanUnmatchedStore;
use scryer_infrastructure_library::media::libraries::state_store::LibraryProbeStore;
use scryer_infrastructure_library::media::libraries::store::LibraryStore;
use scryer_infrastructure_library::media::search::media_file_store::MediaFileStore;
use scryer_infrastructure_library::media::shows::store::ShowStore;
use scryer_infrastructure_library::media::titles::store::TitleStore;
use scryer_infrastructure_sql::runtime::StoreDatastore;
use scryer_infrastructure_sql::types::SettingDefinitionSeed;
use sqlx::Row;

use super::*;

const PREVIEW: &str = r#"
    query Preview($input: EpisodeMergePreviewInput!) {
      episodeMergePreview(input: $input) {
        fingerprint totalPairs pairsToMerge pairsRefused refusals { reason pairs }
        totalFileChanges totalRenumbered totalEmptiedSeasons
        pairs { fromEpisodeId intoEpisodeId fromSeason fromEpisode intoSeason intoEpisode refusal }
        fileChanges { fileId fromEpisodeId intoEpisodeId roleBefore roleAfter }
        renumbered { episodeId fromSeason fromEpisode toSeason toEpisode }
        emptiedSeasons { collectionId seasonNumber }
      }
    }
"#;

const APPLY: &str = r#"
    mutation Apply($input: ApplyEpisodeMergeInput!) {
      applyEpisodeMerge(input: $input) {
        runId pairsMerged rowsRenumbered refusals { reason pairs }
      }
    }
"#;

const MERGES: &str = r#"
    query Merges($titleId: ID!, $limit: Int!, $offset: Int!) {
      episodeMerges(titleId: $titleId, limit: $limit, offset: $offset) {
        id runId titleId fromEpisodeId intoEpisodeId origin requestedBy createdAt undoneAt
        fromNumbering { seasonNumber episodeNumber absoluteNumber }
        intoNumbering { seasonNumber episodeNumber absoluteNumber }
      }
    }
"#;

const UNDO: &str = r#"
    mutation Undo($input: UndoEpisodeMergeInput!) {
      undoEpisodeMerge(input: $input) { pairsUndone }
    }
"#;

const EXCLUDE: &str = r#"
    mutation Exclude($input: ExcludeLifecycleSubjectInput!) {
      excludeLifecycleSubject(input: $input) { id subjectId }
    }
"#;

const REPAIR_PREVIEW: &str = r#"
    query Repair($input: EpisodeLinkRepairPreviewInput!) {
      episodeLinkRepairPreview(input: $input) {
        filesExamined filesConsistent filesToMove refusals { reason files }
      }
    }
"#;

#[derive(Clone)]
enum Database {
    Sqlite(sqlx::SqlitePool),
    Postgres {
        admin: sqlx::PgPool,
        pool: sqlx::PgPool,
        schema: String,
    },
}

/// The app over one engine's catalog stores.
struct World {
    ctx: TestContext,
    ctx_app: scryer_application::AppUseCase,
    schema: scryer_interface::context::ApiSchema,
    actor: User,
    database: Database,
    shows: ShowStore,
    media_files: MediaFileStore,
    title: Title,
}

/// One episode the synthetic provider names: season, number, TMDB id.
type Named = (i32, i32, i64);

impl World {
    fn exclusions(&self) -> LifecycleEvaluationStore {
        let datastore = match &self.database {
            Database::Sqlite(_) => self.ctx.db.datastore(),
            Database::Postgres { pool, .. } => StoreDatastore::Postgres { pool: pool.clone() },
        };
        LifecycleEvaluationStore::new(datastore)
    }

    async fn sqlite(facet: MediaFacet) -> Self {
        let ctx = TestContext::new().await;
        let title = prepare(&ctx, facet).await;
        let database = Database::Sqlite(ctx.db.pool().clone());
        let app = ctx.app.clone();
        let (shows, media_files) = (ctx.shows.clone(), ctx.media_files.clone());
        Self::build(ctx, app, database, shows, media_files, title).await
    }

    /// `None` without a PostgreSQL test database.
    async fn postgres(facet: MediaFacet) -> Option<Self> {
        let url = std::env::var("SCRYER_TEST_POSTGRES_URL").ok()?;
        let admin = sqlx::PgPool::connect(&url).await.unwrap();
        let schema = format!("ps_episode_merge_{}", uuid::Uuid::new_v4().simple());
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!("CREATE SCHEMA {schema}")))
            .execute(&admin)
            .await
            .unwrap();
        let options: sqlx::postgres::PgConnectOptions = url.parse().unwrap();
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(8)
            .connect_with(options.options([("search_path", schema.as_str())]))
            .await
            .unwrap();
        use scryer_infrastructure_datastore::{MigrationMode, postgres, ps_migrations};
        postgres::replay_source_catalog_for_fresh_install(&pool, None)
            .await
            .unwrap();
        ps_migrations::postgres::run_ps_migrations(&pool, MigrationMode::Apply)
            .await
            .unwrap();
        let datastore = StoreDatastore::Postgres { pool: pool.clone() };

        let ctx = TestContext::new().await;
        let mut title = prepare(&ctx, facet).await;
        let titles = TitleStore::new(datastore.clone());
        let libraries = LibraryStore::new(datastore.clone());
        // The fresh database seeds the default libraries with a root of its own.
        let library = libraries
            .get_by_id(&title.library_id)
            .await
            .unwrap()
            .unwrap();
        title.root_folder_id = library.roots[0].id.clone();
        titles.create(title.clone()).await.unwrap();

        let shows = ShowStore::new(datastore.clone());
        let media_files = MediaFileStore::new(datastore.clone());
        let probes = LibraryProbeStore::new(datastore.clone());
        let unmatched = LibraryScanUnmatchedStore::new(datastore.clone());
        let app = ctx.app.with_test_overrides(|builder| {
            builder
                .with_library_probe_signatures(Arc::new(probes))
                .with_library_scan_unmatched_items(Arc::new(unmatched))
                .with_test_titles(Arc::new(titles))
                .with_lifecycle_evaluation_store(Arc::new(LifecycleEvaluationStore::new(datastore)))
                .with_shows(Arc::new(shows.clone()))
                .with_libraries(Arc::new(libraries))
                .with_media_files(Arc::new(media_files.clone()))
        });
        let database = Database::Postgres {
            admin,
            pool,
            schema,
        };
        Some(Self::build(ctx, app, database, shows, media_files, title).await)
    }

    async fn build(
        ctx: TestContext,
        app: scryer_application::AppUseCase,
        database: Database,
        shows: ShowStore,
        media_files: MediaFileStore,
        title: Title,
    ) -> Self {
        let ctx_app = app.clone();
        let schema = scryer_interface::build_schema(app, ctx.auth_runtime.clone());
        let mut actor = User::new_admin("merge-operator");
        actor.authorization.app = AppPermissionMask::ALL;
        actor.authorization.loaded = true;
        ctx.users.create(actor.clone()).await.unwrap();
        Self {
            ctx,
            ctx_app,
            schema,
            actor,
            database,
            shows,
            media_files,
            title,
        }
    }

    async fn close(self) {
        if let Database::Postgres {
            admin,
            pool,
            schema,
        } = self.database
        {
            pool.close().await;
            sqlx::raw_sql(sqlx::AssertSqlSafe(format!("DROP SCHEMA {schema} CASCADE")))
                .execute(&admin)
                .await
                .unwrap();
        }
    }

    async fn run(&self, query: &str, input: Value) -> Value {
        let request = Request::new(query)
            .variables(Variables::from_json(json!({ "input": input })))
            .data(self.actor.clone());
        serde_json::to_value(self.schema.execute(request).await).unwrap()
    }

    async fn preview(&self) -> Value {
        let body = self
            .run(PREVIEW, json!({ "titleId": self.title.id, "limit": 1000 }))
            .await;
        assert!(body["errors"].is_null(), "{body}");
        body["data"]["episodeMergePreview"].clone()
    }

    async fn apply(&self, fingerprint: &Value) -> Value {
        self.run(
            APPLY,
            json!({ "titleId": self.title.id, "fingerprint": fingerprint }),
        )
        .await
    }

    async fn merges(&self, limit: i32, offset: i32) -> Vec<Value> {
        let request = Request::new(MERGES)
            .variables(Variables::from_json(json!({
                "titleId": self.title.id, "limit": limit, "offset": offset,
            })))
            .data(self.actor.clone());
        let body = serde_json::to_value(self.schema.execute(request).await).unwrap();
        assert!(body["errors"].is_null(), "{body}");
        body["data"]["episodeMerges"].as_array().unwrap().clone()
    }

    async fn undo_pair(&self, id: &Value) -> Value {
        self.run(UNDO, json!({ "titleId": self.title.id, "mergeId": id }))
            .await
    }

    async fn undo_run(&self, id: &Value) -> Value {
        self.run(UNDO, json!({ "titleId": self.title.id, "runId": id }))
            .await
    }

    async fn exec(&self, sql: String) {
        let sql = sqlx::AssertSqlSafe(sql);
        match &self.database {
            Database::Sqlite(pool) => {
                sqlx::raw_sql(sql).execute(pool).await.unwrap();
            }
            Database::Postgres { pool, .. } => {
                sqlx::raw_sql(sql).execute(pool).await.unwrap();
            }
        }
    }

    /// Make the last step of a union, the removal of a folded row, fail.
    async fn fail_episode_removal(&self, fail: bool) {
        let sql = match (&self.database, fail) {
            (Database::Sqlite(_), true) => {
                "CREATE TRIGGER injected_union_failure BEFORE DELETE ON episodes
                 BEGIN SELECT RAISE(ABORT, 'injected failure'); END"
            }
            (Database::Sqlite(_), false) => "DROP TRIGGER injected_union_failure",
            (Database::Postgres { .. }, true) => {
                "CREATE FUNCTION injected_union_failure() RETURNS trigger LANGUAGE plpgsql
                     AS $$ BEGIN RAISE EXCEPTION 'injected failure'; END $$;
                 CREATE TRIGGER injected_union_failure BEFORE DELETE ON episodes
                     FOR EACH ROW EXECUTE FUNCTION injected_union_failure()"
            }
            (Database::Postgres { .. }, false) => "DROP TRIGGER injected_union_failure ON episodes",
        };
        self.exec(sql.to_string()).await;
    }

    async fn rename(&self, file: &str, path: &str) {
        self.exec(format!(
            "UPDATE media_files SET file_path = '{path}' WHERE id = '{file}'"
        ))
        .await;
    }

    /// An open source download of one offer for `episodes`.
    async fn offer_download(&self, id: &str, episodes: &[&str]) {
        let ids = json!(episodes).to_string();
        self.exec(format!(
            "INSERT INTO ps_catalog_offer_downloads (download_id, source_id, snapshot_id,
                 offer_id, offer_key, offer_key_version, target_title_id, target_episode_ids,
                 target_scope_key, output_stem, requested_at)
             VALUES ('{id}', 'src', 'snap', 'offer-{id}', '{}', 1, '{}', '{ids}', '{id:0<64}', 'stem',
                     '2026-01-01T00:00:00Z')",
            "a".repeat(64),
            self.title.id,
        ))
        .await;
    }

    /// Every row of every table of the catalog database, as text.
    async fn dump(&self) -> BTreeMap<String, Vec<String>> {
        let mut dump = BTreeMap::new();
        match &self.database {
            Database::Sqlite(pool) => {
                let tables: Vec<String> = sqlx::query_scalar(
                    "SELECT name FROM sqlite_master WHERE type = 'table'
                       AND name NOT LIKE 'sqlite_%' AND sql NOT LIKE 'CREATE VIRTUAL%'",
                )
                .fetch_all(pool)
                .await
                .unwrap();
                for table in tables {
                    let columns: Vec<String> =
                        sqlx::query_scalar("SELECT name FROM pragma_table_info(?)")
                            .bind(&table)
                            .fetch_all(pool)
                            .await
                            .unwrap();
                    let row = columns
                        .iter()
                        .map(|column| format!("quote(\"{column}\")"))
                        .collect::<Vec<_>>()
                        .join(" || ',' || ");
                    let sql = format!("SELECT {row} AS v FROM \"{table}\" ORDER BY 1");
                    let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
                        .fetch_all(pool)
                        .await
                        .unwrap();
                    dump.insert(table, rows.iter().map(|row| row.get("v")).collect());
                }
            }
            Database::Postgres { pool, .. } => {
                let tables: Vec<String> = sqlx::query_scalar(
                    "SELECT tablename::text FROM pg_tables WHERE schemaname = current_schema()",
                )
                .fetch_all(pool)
                .await
                .unwrap();
                for table in tables {
                    let sql =
                        format!("SELECT row_to_json(t)::text AS v FROM \"{table}\" t ORDER BY 1");
                    let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
                        .fetch_all(pool)
                        .await
                        .unwrap();
                    dump.insert(table, rows.iter().map(|row| row.get("v")).collect());
                }
            }
        }
        dump
    }

    async fn season(&self, number: i32) -> String {
        let collection = Collection {
            id: Id::new().0,
            title_id: self.title.id.clone(),
            collection_type: if number == 0 {
                CollectionType::Specials
            } else {
                CollectionType::Season
            },
            collection_index: number.to_string(),
            label: Some(format!("Season {number}")),
            ordered_path: None,
            narrative_order: None,
            first_episode_number: None,
            last_episode_number: None,
            monitored: false,
            created_at: chrono::Utc::now(),
        };
        self.shows.create_collection(collection).await.unwrap().id
    }

    async fn episode(
        &self,
        collection: &str,
        season: i32,
        number: i32,
        tmdb: i64,
        tvdb: Option<i64>,
        absolute: i64,
    ) -> String {
        let episode = Episode {
            layout: None,
            id: Id::new().0,
            title_id: self.title.id.clone(),
            collection_id: Some(collection.to_string()),
            episode_type: scryer_domain::EpisodeType::Standard,
            episode_number: Some(number.to_string()),
            season_number: Some(season.to_string()),
            episode_label: None,
            title: Some(format!("Synthetic {tmdb}")),
            air_date: None,
            duration_seconds: None,
            has_multi_audio: false,
            has_subtitle: false,
            is_filler: false,
            is_recap: false,
            absolute_number: Some(absolute.to_string()),
            contiguous_absolute_number: None,
            overview: None,
            tvdb_id: tvdb.map(|id| id.to_string()),
            tmdb_id: Some(tmdb.to_string()),
            image_url: None,
            monitored: false,
            created_at: chrono::Utc::now(),
        };
        self.shows.create_episode(episode).await.unwrap().id
    }

    /// A file row, never on disk, linked to `episode`.
    async fn file(&self, name: &str, episode: &str) -> String {
        let id = self
            .media_files
            .insert_media_file(&InsertMediaFileInput {
                title_id: self.title.id.clone(),
                file_path: format!("/synthetic/{}/{name}", self.title.id),
                size_bytes: 100,
                quality_label: Some("1080p".to_string()),
                ..Default::default()
            })
            .await
            .unwrap();
        self.media_files
            .link_file_to_episode(&id, episode)
            .await
            .unwrap();
        id
    }

    /// A disc image whose saved choice maps one title to each of `episodes`.
    async fn disc(&self, name: &str, episodes: &[&str]) -> String {
        let id = self
            .media_files
            .insert_media_file(&InsertMediaFileInput {
                title_id: self.title.id.clone(),
                file_path: format!("/synthetic/{}/{name}", self.title.id),
                size_bytes: 100,
                ..Default::default()
            })
            .await
            .unwrap();
        let titles = (1..=episodes.len())
            .map(|at| {
                json!({ "id": format!("0000{at}"), "duration_seconds": 1440.0,
                        "report": { "status": "complete" } })
            })
            .collect::<Vec<_>>();
        let mappings = episodes
            .iter()
            .enumerate()
            .map(|(at, episode)| {
                json!({ "disc_title_id": format!("0000{}", at + 1), "episode_ids": [episode] })
            })
            .collect::<Vec<_>>();
        let mut analysis = scryer_application::MediaFileAnalysis::default();
        analysis.details.revision = 1;
        analysis.details.disc = Some(
            serde_json::from_value(json!({
                "disc_type": "bluray", "selected_title_id": "00001", "titles": titles,
                "selection": { "episode_mappings": mappings },
            }))
            .unwrap(),
        );
        let row = self
            .media_files
            .get_media_file_by_id(&id)
            .await
            .unwrap()
            .unwrap();
        assert!(
            self.media_files
                .update_media_file_analysis_if_unchanged(&row, analysis)
                .await
                .unwrap()
        );
        id
    }

    async fn disc_episodes(&self, file: &str) -> Vec<String> {
        self.media_files
            .get_media_file_by_id(file)
            .await
            .unwrap()
            .unwrap()
            .analysis_details
            .disc
            .unwrap()
            .selection
            .episode_mappings
            .into_iter()
            .flat_map(|mapping| mapping.episode_ids)
            .collect()
    }

    async fn primary(&self, file: &str, episode: &str) {
        self.media_files
            .set_media_file_roles_for_episode(&self.title.id, episode, file, &[])
            .await
            .unwrap();
    }

    /// `(file, episode) -> role` of every link of the title.
    async fn links(&self) -> BTreeMap<(String, String), String> {
        self.media_files
            .list_media_files_for_title(&self.title.id)
            .await
            .unwrap()
            .into_iter()
            .filter_map(|row| Some(((row.id, row.episode_id?), row.role.as_str().to_string())))
            .collect()
    }

    /// Answer the provider's title surface with `named`.
    async fn serve(&self, named: &[Named]) {
        let seasons = named.iter().map(|n| n.0).collect::<BTreeSet<_>>();
        let fixture = json!({ "data": { "metadataBulk": { "series": [{
            "tvdb_id": 97149, "name": "Synthetic Merge", "sort_name": "Synthetic Merge",
            "slug": "synthetic-merge", "status": "Ended", "year": 2004,
            "first_aired": "2004-10-05", "overview": "Synthetic.", "network": "Synthetic",
            "runtime_minutes": 24, "poster_url": "", "country": "jpn",
            "canonical_tags": [], "credits": [], "aliases": [], "tagged_aliases": [],
            "anime_mappings": [], "anime_movies": [],
            "seasons": seasons.iter().map(|number| json!({
                "tvdb_id": null, "number": number, "label": format!("Season {number}"),
                "episode_type": "default",
            })).collect::<Vec<_>>(),
            "episodes": named.iter().enumerate().map(|(at, (season, number, tmdb))| json!({
                "tmdb_id": tmdb, "season_number": season, "episode_number": number,
                "name": format!("Synthetic {tmdb}"), "aired": "2004-10-05",
                "runtime_minutes": 24, "is_filler": false, "is_recap": false,
                "overview": "", "absolute_number": (at + 1).to_string(), "image_url": "",
            })).collect::<Vec<_>>(),
        }] } } });
        mount_series_title_surface(&self.ctx, 9_149, &fixture.to_string()).await;
    }
}

async fn prepare(ctx: &TestContext, facet: MediaFacet) -> Title {
    seed_typed_settings_definitions(ctx).await;
    create_catalog_title(
        ctx,
        "Synthetic Merge",
        facet,
        vec![ExternalId::new("tvdb".to_string(), "97149".to_string())],
        vec![],
        false,
    )
    .await
}

fn reason(body: &Value) -> &str {
    body["errors"][0]["extensions"]["reason"]
        .as_str()
        .unwrap_or_else(|| panic!("no refusal: {body}"))
}

fn duplicate_refusals(repair: &Value) -> i64 {
    repair["refusals"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|count| count["reason"] == "EPISODE_LINK_REPAIR_DUPLICATE_EPISODE_ROW")
        .map(|count| count["files"].as_i64().unwrap())
        .sum()
}

/// Seasons 3 to 17 of an older numbering beside the 375 episodes the provider
/// names in seasons 1 and 2, with files on both sides.
async fn exercise_long_anime(world: World, statements: UndoStatements) {
    const OLD_PRIMARY: i64 = 354;
    const OLD_ADDITIONAL: i64 = 296;
    let position = |g: i64| {
        if g <= 366 {
            (1, g as i32)
        } else {
            (2, (g - 366) as i32)
        }
    };
    let named = (1..=375)
        .map(|g| (position(g).0, position(g).1, 1_000 + g))
        .collect::<Vec<Named>>();
    let mut seasons = BTreeMap::new();
    for number in 1..=17 {
        seasons.insert(number, world.season(number).await);
    }
    let file_name = |g: i64, version: &str| {
        let (season, number) = position(g);
        format!("Synthetic.Merge.S{season:02}E{number:02}.{version}.WEB-DL.mkv")
    };
    for g in 1..=375_i64 {
        let (season, number) = position(g);
        let kept = world
            .episode(&seasons[&season], season, number, 1_000 + g, None, g)
            .await;
        let (old_season, old_number) = (3 + ((g - 1) / 25) as i32, ((g - 1) % 25) as i32 + 1);
        let old = world
            .episode(
                &seasons[&old_season],
                old_season,
                old_number,
                1_000 + g,
                Some(500_000 + g),
                g,
            )
            .await;
        if g <= OLD_PRIMARY {
            let file = world.file(&file_name(g, "1080p"), &old).await;
            world.primary(&file, &old).await;
        } else {
            let file = world.file(&file_name(g, "1080p"), &kept).await;
            world.primary(&file, &kept).await;
        }
        if g <= OLD_ADDITIONAL {
            world.file(&file_name(g, "720p"), &old).await;
        }
    }
    world.serve(&named).await;
    // Ended, and refreshed just now: the refresh itself would wait 14 days.
    world
        .exec(format!(
            "UPDATE titles SET metadata_fetched_at = '{}' WHERE id = '{}'",
            chrono::Utc::now().to_rfc3339(),
            world.title.id
        ))
        .await;

    assert_eq!(world.links().await.len(), 671);
    let repair_input = json!({ "titleId": world.title.id });
    let repair = world.run(REPAIR_PREVIEW, repair_input.clone()).await;
    assert!(
        duplicate_refusals(&repair["data"]["episodeLinkRepairPreview"]) > 0,
        "{repair}"
    );

    let before = world.dump().await;
    let preview = world.preview().await;
    assert_eq!(world.dump().await, before, "a preview writes nothing");
    assert_eq!(preview["totalPairs"], 375);
    assert_eq!(preview["pairsToMerge"], 375, "{}", preview["refusals"]);
    assert_eq!(preview["pairsRefused"], 0);
    assert_eq!(preview["totalFileChanges"], 650);
    assert_eq!(preview["totalRenumbered"], 0);
    let emptied = preview["emptiedSeasons"]
        .as_array()
        .unwrap()
        .iter()
        .map(|season| season["seasonNumber"].as_str().unwrap().to_string())
        .collect::<Vec<_>>();
    assert_eq!(emptied, (3..=17).map(|n| n.to_string()).collect::<Vec<_>>());

    assert_eq!(preview["totalEmptiedSeasons"], 15);
    let page = world
        .run(PREVIEW, json!({ "titleId": world.title.id, "limit": 1 }))
        .await;
    let page = &page["data"]["episodeMergePreview"];
    assert_eq!(page["totalEmptiedSeasons"], 15);
    assert_eq!(page["emptiedSeasons"].as_array().unwrap().len(), 1);

    // A fingerprint the title no longer matches writes nothing: one that was
    // never previewed, and the real one after a file lands on an old row.
    let unchanged = world.dump().await;
    let stale = world.apply(&json!("another-preview")).await;
    assert_eq!(reason(&stale), "EPISODE_MERGE_PREVIEW_STALE");
    assert_eq!(world.dump().await, unchanged);
    let old = preview["pairs"][0]["fromEpisodeId"].as_str().unwrap();
    world.file(&file_name(1, "480p"), old).await;
    let changed = world.dump().await;
    let stale = world.apply(&preview["fingerprint"]).await;
    assert_eq!(reason(&stale), "EPISODE_MERGE_PREVIEW_STALE");
    assert_eq!(world.dump().await, changed, "a stale apply writes nothing");

    let links_before = world.links().await;
    let catalog_before = world.dump().await;
    let preview = world.preview().await;
    let body = world.apply(&preview["fingerprint"]).await;
    assert!(body["errors"].is_null(), "{body}");
    let run = &body["data"]["applyEpisodeMerge"];
    assert_eq!(run["pairsMerged"], 375, "{run}");
    assert_eq!(run["refusals"], json!([]));
    let page = world.merges(2, 373).await;
    assert_eq!(page.len(), 2);
    assert_ne!(page[0]["id"], page[1]["id"]);
    assert_eq!(page[0]["runId"], run["runId"]);
    assert_eq!(page[0]["origin"], "OPERATOR");
    assert_eq!(page[0]["requestedBy"], json!(world.actor.id));
    assert!(world.merges(2, 375).await.is_empty());

    // Every file keeps a link, moved exactly as the preview listed.
    let mut expected = links_before.clone();
    for change in preview["fileChanges"].as_array().unwrap() {
        let text = |key: &str| change[key].as_str().unwrap().to_string();
        expected.remove(&(text("fileId"), text("fromEpisodeId")));
        expected.insert((text("fileId"), text("intoEpisodeId")), text("roleAfter"));
    }
    let links_after = world.links().await;
    assert_eq!(links_after, expected);
    assert_eq!(links_after.len(), links_before.len());
    assert_eq!(
        world
            .shows
            .list_episodes_for_title(&world.title.id)
            .await
            .unwrap()
            .len(),
        375
    );

    let repair = world.run(REPAIR_PREVIEW, repair_input).await;
    let repair = &repair["data"]["episodeLinkRepairPreview"];
    assert_eq!(duplicate_refusals(repair), 0, "{repair}");
    assert_eq!(repair["filesToMove"], 0, "{repair}");

    let before = world.dump().await;
    let again = world.preview().await;
    assert_eq!(again["pairsToMerge"], 0);
    let body = world.apply(&again["fingerprint"]).await;
    assert_eq!(
        body["data"]["applyEpisodeMerge"]["pairsMerged"], 0,
        "{body}"
    );
    assert_eq!(world.dump().await, before, "a second apply writes nothing");
    let occupied = world.episode(&seasons[&3], 3, 1, 99, None, 1).await;
    let occupied_catalog = world.dump().await;
    let refused = world.undo_run(&run["runId"]).await;
    assert_eq!(reason(&refused), "EPISODE_MERGE_POSITION_TAKEN");
    assert_eq!(
        world.dump().await,
        occupied_catalog,
        "a refusal leaves the entire run intact"
    );
    world.shows.delete_episode(&occupied).await.unwrap();
    let statements_before = statements.get();
    let undone = world.undo_run(&run["runId"]).await;
    let statement_count = statements.get() - statements_before;
    assert!(
        (1..=60).contains(&statement_count),
        "undo ran {statement_count} statements"
    );
    assert_eq!(
        undone["data"]["undoEpisodeMerge"]["pairsUndone"], 375,
        "{undone}"
    );
    assert_eq!(world.links().await, links_before);
    let catalog_after = world.dump().await;
    for table in ["episodes", "file_episode_map"] {
        assert_eq!(catalog_after[table], catalog_before[table], "{table}");
    }
    let repeated = world.undo_run(&run["runId"]).await;
    assert_eq!(reason(&repeated), "EPISODE_MERGE_ALREADY_UNDONE");
    world.close().await;
}

/// No row stands at the named position, so the oldest takes its number; roles
/// follow the store's rules; a special stays with its reason.
async fn exercise_renumbering_and_roles(world: World) {
    let named: [Named; 3] = [(1, 1, 11), (1, 2, 12), (0, 1, 13)];
    let s0 = world.season(0).await;
    let s1 = world.season(1).await;
    let s2 = world.season(2).await;
    let s3 = world.season(3).await;
    let moved = world.episode(&s2, 2, 1, 11, None, 1).await;
    let folded = world.episode(&s3, 3, 1, 11, None, 1).await;
    let kept = world.episode(&s1, 1, 2, 12, None, 2).await;
    let old = world.episode(&s2, 2, 2, 12, None, 2).await;
    let special = world.episode(&s0, 0, 1, 13, None, 0).await;
    let special_old = world.episode(&s3, 3, 3, 13, None, 0).await;
    // The same file: primary of the old row, additional of the kept one.
    let shared = world.file("shared.mkv", &old).await;
    world.primary(&shared, &old).await;
    world
        .media_files
        .link_file_to_episode(&shared, &kept)
        .await
        .unwrap();
    // Two primaries: the kept row's stays.
    let leaving = world.file("leaving.mkv", &folded).await;
    world.primary(&leaving, &folded).await;
    let staying = world.file("staying.mkv", &moved).await;
    world.primary(&staying, &moved).await;
    world.serve(&named).await;

    let preview = world.preview().await;
    assert_eq!(preview["pairsToMerge"], 2, "{preview}");
    assert_eq!(preview["totalRenumbered"], 1, "{preview}");
    assert_eq!(preview["renumbered"][0]["episodeId"], json!(moved));
    assert_eq!(
        preview["refusals"],
        json!([{ "reason": "EPISODE_MERGE_SPECIAL", "pairs": 1 }])
    );
    // A rename that lands between the check and the transaction: the store
    // reads the approved path again under its locks.
    let unchanged = world.dump().await;
    let refused = world
        .shows
        .apply_episode_union(
            &world.title.id,
            None,
            Vec::new(),
            &[scryer_application::EpisodeMerge {
                from: folded.clone(),
                into: moved.clone(),
            }],
            &EpisodeUnionApproval {
                paths: vec![(
                    leaving.clone(),
                    "/synthetic/approved-before.mkv".to_string(),
                )],
                ..Default::default()
            },
            &world.actor.id,
        )
        .await
        .unwrap_err();
    assert_eq!(
        refused.validation_reason(),
        Some("EPISODE_MERGE_PREVIEW_STALE"),
        "{refused}"
    );
    assert_eq!(world.dump().await, unchanged);

    // The path the preview showed is part of what was approved.
    world.rename(&leaving, "/synthetic/renamed.mkv").await;
    let stale = world.apply(&preview["fingerprint"]).await;
    assert_eq!(reason(&stale), "EPISODE_MERGE_PREVIEW_STALE");
    let preview = world.preview().await;

    // A failure after the renumbering leaves nothing of it behind.
    world.fail_episode_removal(true).await;
    let before = world.dump().await;
    let failed = world.apply(&preview["fingerprint"]).await;
    assert!(!failed["errors"].is_null(), "{failed}");
    assert_eq!(world.dump().await, before, "all of the union or none of it");
    assert!(world.merges(10, 0).await.is_empty());
    world.fail_episode_removal(false).await;

    // A scan walking the title refuses the union.
    let scan = world.ctx_app.title_scan_lease(&world.title.id);
    let busy = world.apply(&preview["fingerprint"]).await;
    assert_eq!(reason(&busy), "EPISODE_MERGE_TITLE_BUSY");
    assert_eq!(world.dump().await, before);
    drop(scan);

    let body = world.apply(&preview["fingerprint"]).await;
    assert!(body["errors"].is_null(), "{body}");
    assert_eq!(
        body["data"]["applyEpisodeMerge"]["pairsMerged"], 2,
        "{body}"
    );
    assert_eq!(body["data"]["applyEpisodeMerge"]["rowsRenumbered"], 1);

    let links = world.links().await;
    let expected = BTreeMap::from([
        ((shared, kept.clone()), "primary".to_string()),
        ((leaving, moved.clone()), "additional".to_string()),
        ((staying, moved.clone()), "primary".to_string()),
    ]);
    assert_eq!(links, expected);
    let rows = world
        .shows
        .list_episodes_for_title(&world.title.id)
        .await
        .unwrap()
        .into_iter()
        .map(|row| {
            (
                row.id,
                (row.season_number.unwrap(), row.episode_number.unwrap()),
            )
        })
        .collect::<BTreeMap<_, _>>();
    let at = |s: &str, n: &str| (s.to_string(), n.to_string());
    assert_eq!(
        rows,
        BTreeMap::from([
            (moved, at("1", "1")),
            (kept, at("1", "2")),
            (special, at("0", "1")),
            (special_old, at("3", "3")),
        ])
    );
    let undo = world
        .undo_run(&body["data"]["applyEpisodeMerge"]["runId"])
        .await;
    assert_eq!(undo["data"]["undoEpisodeMerge"]["pairsUndone"], 2, "{undo}");
    assert_eq!(
        world.dump().await["file_episode_map"],
        before["file_episode_map"]
    );
    world.close().await;
}

/// Two old rows go into one kept row: the first brings a primary whose file is
/// not live, which takes the place before the second arrives.
async fn exercise_inactive_primary(world: World) {
    let s1 = world.season(1).await;
    let s2 = world.season(2).await;
    let s3 = world.season(3).await;
    let kept = world.episode(&s1, 1, 1, 11, None, 1).await;
    let one = world.episode(&s2, 2, 1, 11, None, 1).await;
    let other = world.episode(&s3, 3, 1, 11, None, 1).await;
    // Merges go in the order of the old rows' ids.
    let (first, second) = if one < other {
        (one, other)
    } else {
        (other, one)
    };
    let gone = world.file("gone.mkv", &first).await;
    world.primary(&gone, &first).await;
    world
        .rename(&gone, "/synthetic/.scryer-recycle/gone.mkv")
        .await;
    let live = world.file("live.mkv", &second).await;
    world.primary(&live, &second).await;
    world.serve(&[(1, 1, 11)]).await;

    let preview = world.preview().await;
    assert_eq!(preview["pairsToMerge"], 2, "{preview}");
    assert_eq!(preview["totalFileChanges"], 1, "{preview}");
    assert_eq!(preview["fileChanges"][0]["fileId"], json!(live));
    assert_eq!(preview["fileChanges"][0]["roleAfter"], "additional");
    let body = world.apply(&preview["fingerprint"]).await;
    assert!(body["errors"].is_null(), "{body}");
    assert_eq!(
        world.links().await,
        BTreeMap::from([((live, kept), "additional".to_string())])
    );
    world.close().await;
}

/// A reserved download that may still submit for an old row holds its pair: the
/// preview already refuses it, and moves nothing of it.
async fn exercise_held_by_submission(world: World) {
    let s1 = world.season(1).await;
    let s2 = world.season(2).await;
    let kept = world.episode(&s1, 1, 1, 11, None, 1).await;
    let old = world.episode(&s2, 2, 1, 11, None, 1).await;
    let other = world.episode(&s1, 1, 2, 12, None, 2).await;
    let other_old = world.episode(&s2, 2, 2, 12, None, 2).await;
    world.file("held.mkv", &old).await;
    let moving = world.file("moving.mkv", &other_old).await;
    world.serve(&[(1, 1, 11), (1, 2, 12)]).await;
    world
        .exec(
            "INSERT INTO ps_catalog_sources (id, name, adapter, origin, created_at, updated_at)
             VALUES ('src', 'Synthetic', 'm3u', 'url', '2026-01-01T00:00:00Z',
                     '2026-01-01T00:00:00Z')"
                .to_string(),
        )
        .await;
    // Once the old row is folded, both name the kept row alone.
    world.offer_download("d-old", &[&old]).await;
    world.offer_download("d-both", &[&kept, &old]).await;

    let preview = world.preview().await;
    assert_eq!(preview["pairsToMerge"], 1, "{preview}");
    assert_eq!(
        preview["refusals"],
        json!([{ "reason": "EPISODE_MERGE_OFFER_CONFLICT", "pairs": 1 }])
    );
    assert_eq!(preview["totalFileChanges"], 1, "{preview}");
    assert_eq!(preview["fileChanges"][0]["fileId"], json!(moving));
    assert_eq!(preview["fileChanges"][0]["intoEpisodeId"], json!(other));
    let body = world.apply(&preview["fingerprint"]).await;
    assert!(body["errors"].is_null(), "{body}");
    assert_eq!(
        body["data"]["applyEpisodeMerge"]["pairsMerged"], 1,
        "{body}"
    );

    // Asked for the held pair all the same, the store writes nothing.
    let merge = scryer_application::EpisodeMerge {
        from: old.clone(),
        into: kept.clone(),
    };
    let before = world.dump().await;
    let refused = world
        .shows
        .apply_episode_union(
            &world.title.id,
            Some(None),
            vec![row_number(&world, &kept, 1, 9).await],
            &[merge],
            &EpisodeUnionApproval::default(),
            "synthetic-operator",
        )
        .await
        .unwrap_err();
    assert_eq!(
        refused.validation_reason(),
        Some("EPISODE_MERGE_PREVIEW_STALE"),
        "{refused}"
    );
    assert_eq!(world.dump().await, before);
    world.close().await;
}

#[tokio::test]
async fn graphql_episode_merge_counts_a_primary_that_is_not_live() {
    exercise_inactive_primary(World::sqlite(MediaFacet::Series).await).await;
}

#[tokio::test]
#[ignore = "requires SCRYER_TEST_POSTGRES_URL pointing to an isolated PostgreSQL test database"]
async fn postgres_graphql_episode_merge_counts_a_primary_that_is_not_live() {
    let Some(world) = World::postgres(MediaFacet::Series).await else {
        return;
    };
    exercise_inactive_primary(world).await;
}

#[tokio::test]
async fn graphql_episode_merge_refuses_a_pair_a_pending_submission_holds() {
    exercise_held_by_submission(World::sqlite(MediaFacet::Series).await).await;
}

#[tokio::test]
#[ignore = "requires SCRYER_TEST_POSTGRES_URL pointing to an isolated PostgreSQL test database"]
async fn postgres_graphql_episode_merge_refuses_a_pair_a_pending_submission_holds() {
    let Some(world) = World::postgres(MediaFacet::Series).await else {
        return;
    };
    exercise_held_by_submission(world).await;
}

async fn row_number(
    world: &World,
    episode: &str,
    season: i32,
    number: i32,
) -> scryer_application::EpisodeRowNumber {
    let row = world
        .shows
        .get_episode_by_id(episode)
        .await
        .unwrap()
        .unwrap();
    scryer_application::EpisodeRowNumber {
        episode_id: row.id,
        season_number: season.to_string(),
        episode_number: number.to_string(),
        collection_id: row.collection_id.unwrap(),
        episode_type: row.episode_type,
    }
}

/// Two accepted downloads of one offer, one per row of a pair: once folded they
/// would name the same target, which only the collision check catches.
async fn exercise_offer_collision(world: World) {
    let s1 = world.season(1).await;
    let s2 = world.season(2).await;
    let kept = world.episode(&s1, 1, 1, 11, None, 1).await;
    let old = world.episode(&s2, 2, 1, 11, None, 1).await;
    world.file("held.mkv", &old).await;
    world.serve(&[(1, 1, 11)]).await;
    let preview = world.preview().await;
    assert_eq!(preview["pairsToMerge"], 1, "{preview}");

    // Both appear after the approval.
    world
        .exec(
            "INSERT INTO ps_catalog_sources (id, name, adapter, origin, created_at, updated_at)
             VALUES ('src', 'Synthetic', 'm3u', 'url', '2026-01-01T00:00:00Z',
                     '2026-01-01T00:00:00Z')"
                .to_string(),
        )
        .await;
    // Once the old row is folded, both name the kept row alone.
    for (id, episodes) in [("d-old", vec![&old]), ("d-both", vec![&kept, &old])] {
        let episodes = episodes.iter().map(|id| id.as_str()).collect::<Vec<_>>();
        world.offer_download(id, &episodes).await;
        world
            .exec(format!(
                "INSERT INTO downloads (id, origin, created_at)
                 VALUES ('{id}', 'scryer_submission', '2026-01-01T00:00:00Z')"
            ))
            .await;
        world
            .exec(format!(
                "INSERT INTO download_submissions (id, title_id, facet, download_client_id,
                     download_client_type, download_client_item_id)
                 VALUES ('{id}', '{}', 'series', 'client', 'synthetic', 'job-{id}')",
                world.title.id
            ))
            .await;
    }

    let before = world.dump().await;
    let merge = scryer_application::EpisodeMerge {
        from: old.clone(),
        into: kept.clone(),
    };
    let refused = world
        .shows
        .apply_episode_union(
            &world.title.id,
            None,
            vec![row_number(&world, &kept, 1, 9).await],
            &[merge],
            &EpisodeUnionApproval::default(),
            "synthetic-operator",
        )
        .await
        .unwrap_err();
    assert_eq!(
        refused.validation_reason(),
        Some("EPISODE_MERGE_PREVIEW_STALE"),
        "{refused}"
    );
    let stale = world.apply(&preview["fingerprint"]).await;
    assert_eq!(reason(&stale), "EPISODE_MERGE_PREVIEW_STALE");
    assert_eq!(world.dump().await, before);
    let again = world.preview().await;
    assert_eq!(
        again["refusals"],
        json!([{ "reason": "EPISODE_MERGE_OFFER_CONFLICT", "pairs": 1 }])
    );
    world.close().await;
}

/// The batched renumbering leaves the episodes as writing them one by one does,
/// past one chunk.
async fn exercise_batched_renumbering(world: World) {
    let s1 = world.season(1).await;
    let s2 = world.season(2).await;
    let mut before = Vec::new();
    for number in 1..=130 {
        before.push(
            world
                .episode(&s1, 1, number, i64::from(number), None, i64::from(number))
                .await,
        );
    }
    let mut rows = Vec::new();
    for (at, id) in before.iter().enumerate() {
        rows.push(scryer_application::EpisodeRowNumber {
            episode_id: id.clone(),
            season_number: "2".to_string(),
            episode_number: (at + 1).to_string(),
            collection_id: s2.clone(),
            episode_type: scryer_domain::EpisodeType::Special,
        });
    }
    world
        .shows
        .apply_episode_union(
            &world.title.id,
            None,
            rows.clone(),
            &[],
            &EpisodeUnionApproval::default(),
            "synthetic-operator",
        )
        .await
        .unwrap();
    let batched = world.dump().await["episodes"].clone();

    let restore = |season: &str, collection: &str, kind: scryer_domain::EpisodeType| {
        before
            .iter()
            .enumerate()
            .map(|(at, id)| scryer_application::EpisodeWrite::Update {
                episode_id: id.clone(),
                update: scryer_application::EpisodeUpdate {
                    season_number: Some(season.to_string()),
                    episode_number: Some((at + 1).to_string()),
                    collection_id: Some(collection.to_string()),
                    episode_type: Some(kind),
                    ..Default::default()
                },
            })
            .collect::<Vec<_>>()
    };
    for writes in [
        restore("1", &s1, scryer_domain::EpisodeType::Standard),
        restore("2", &s2, scryer_domain::EpisodeType::Special),
    ] {
        for written in world.shows.apply_episode_writes(writes).await {
            written.unwrap();
        }
    }
    assert_eq!(world.dump().await["episodes"], batched);
    world.close().await;
}

#[tokio::test]
async fn graphql_episode_merge_refuses_accepted_offers_that_would_collide() {
    exercise_offer_collision(World::sqlite(MediaFacet::Series).await).await;
}

#[tokio::test]
#[ignore = "requires SCRYER_TEST_POSTGRES_URL pointing to an isolated PostgreSQL test database"]
async fn postgres_graphql_episode_merge_refuses_accepted_offers_that_would_collide() {
    let Some(world) = World::postgres(MediaFacet::Series).await else {
        return;
    };
    exercise_offer_collision(world).await;
}

#[tokio::test]
async fn graphql_episode_merge_batched_renumbering_writes_what_single_writes_do() {
    exercise_batched_renumbering(World::sqlite(MediaFacet::Series).await).await;
}

#[tokio::test]
#[ignore = "requires SCRYER_TEST_POSTGRES_URL pointing to an isolated PostgreSQL test database"]
async fn postgres_graphql_episode_merge_batched_renumbering_writes_what_single_writes_do() {
    let Some(world) = World::postgres(MediaFacet::Series).await else {
        return;
    };
    exercise_batched_renumbering(world).await;
}

#[tokio::test]
async fn graphql_episode_merge_folds_a_long_renumbering() {
    let statements = UndoStatements::install();
    exercise_long_anime(World::sqlite(MediaFacet::Anime).await, statements).await;
}

#[tokio::test]
#[ignore = "requires SCRYER_TEST_POSTGRES_URL pointing to an isolated PostgreSQL test database"]
async fn postgres_graphql_episode_merge_folds_a_long_renumbering() {
    let statements = UndoStatements::install();
    let Some(world) = World::postgres(MediaFacet::Anime).await else {
        return;
    };
    exercise_long_anime(world, statements).await;
}

#[derive(Clone, Default)]
struct UndoStatements(Arc<std::sync::atomic::AtomicUsize>);

impl UndoStatements {
    fn install() -> Self {
        use tracing_subscriber::layer::SubscriberExt;
        let counter = Self::default();
        tracing::subscriber::set_global_default(
            tracing_subscriber::registry().with(counter.clone()),
        )
        .expect("install SQL counter in this test's Nextest process");
        counter
    }

    fn get(&self) -> usize {
        self.0.load(std::sync::atomic::Ordering::Relaxed)
    }
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for UndoStatements {
    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        if event.metadata().target() == "sqlx::query" {
            self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

#[tokio::test]
async fn graphql_episode_merge_renumbers_the_kept_row_and_keeps_roles() {
    exercise_renumbering_and_roles(World::sqlite(MediaFacet::Series).await).await;
}

#[tokio::test]
#[ignore = "requires SCRYER_TEST_POSTGRES_URL pointing to an isolated PostgreSQL test database"]
async fn postgres_graphql_episode_merge_renumbers_the_kept_row_and_keeps_roles() {
    let Some(world) = World::postgres(MediaFacet::Series).await else {
        return;
    };
    exercise_renumbering_and_roles(world).await;
}

async fn exercise_merge_undo_refusals(world: World) {
    let s1 = world.season(1).await;
    let s3 = world.season(3).await;
    let kept = world.episode(&s1, 1, 1, 11, None, 1).await;
    let old = world.episode(&s3, 3, 1, 11, Some(111), 1).await;
    let file = world.file("old.mkv", &old).await;
    world.primary(&file, &old).await;
    world.serve(&[(1, 1, 11)]).await;

    // The metadata path records the union with its own origin.
    assert_eq!(
        world
            .ctx_app
            .hydrate_all_titles_for_current_language()
            .await
            .unwrap(),
        1
    );
    assert!(world.shows.get_episode_by_id(&old).await.unwrap().is_none());
    let log = world.merges(10, 0).await;
    assert_eq!(log.len(), 1);
    assert_eq!(log[0]["origin"], "AUTOMATIC");
    assert!(log[0]["requestedBy"].is_null());
    let from_numbering = json!({
        "seasonNumber": "3", "episodeNumber": "1", "absoluteNumber": "1",
    });
    let into_numbering = json!({
        "seasonNumber": "1", "episodeNumber": "1", "absoluteNumber": "1",
    });
    assert_eq!(log[0]["fromNumbering"], from_numbering);
    assert_eq!(log[0]["intoNumbering"], into_numbering);
    let id = &log[0]["id"];

    world
        .exec(format!(
            "UPDATE file_episode_map SET role = 'additional' WHERE file_id = '{file}'"
        ))
        .await;
    assert_eq!(
        reason(&world.undo_pair(id).await),
        "EPISODE_MERGE_LINKS_CHANGED"
    );
    world.primary(&file, &kept).await;

    let occupant = world.episode(&s3, 3, 1, 99, None, 1).await;
    assert_eq!(
        reason(&world.undo_pair(id).await),
        "EPISODE_MERGE_POSITION_TAKEN"
    );
    world.shows.delete_episode(&occupant).await.unwrap();

    world
        .exec(
            "INSERT INTO lifecycle_rule_sets (id, name) VALUES ('synthetic-rule', 'synthetic')"
                .to_string(),
        )
        .await;
    lifecycle_candidate(&world, "waiting", "season", &s3, "due").await;
    assert_eq!(
        reason(&world.undo_pair(id).await),
        "EPISODE_MERGE_PENDING_DELETION"
    );
    world
        .exec("UPDATE lifecycle_candidates SET state = 'canceled' WHERE id = 'waiting'".to_string())
        .await;

    let scan = world.ctx_app.title_scan_lease(&world.title.id);
    assert_eq!(
        reason(&world.undo_pair(id).await),
        "EPISODE_MERGE_TITLE_BUSY"
    );
    drop(scan);
    let body = world.undo_pair(id).await;
    assert_eq!(body["data"]["undoEpisodeMerge"]["pairsUndone"], 1, "{body}");
    assert_eq!(
        world.links().await,
        BTreeMap::from([((file, old.clone()), "primary".to_string())])
    );
    let undone = world.merges(10, 0).await;
    assert!(!undone[0]["undoneAt"].is_null());
    assert_eq!(undone[0]["fromNumbering"], from_numbering);
    assert_eq!(undone[0]["intoNumbering"], into_numbering);
    assert_eq!(
        reason(&world.undo_pair(id).await),
        "EPISODE_MERGE_ALREADY_UNDONE"
    );

    world
        .exec(format!(
            "UPDATE episodes SET absolute_number = NULL WHERE id = '{kept}'"
        ))
        .await;
    let updated = world.merges(10, 0).await;
    assert_eq!(updated[0]["fromNumbering"], from_numbering);
    assert_eq!(
        updated[0]["intoNumbering"],
        json!({ "seasonNumber": "1", "episodeNumber": "1", "absoluteNumber": null })
    );

    let id_text = id.as_str().unwrap();
    world
        .exec(format!(
            "UPDATE ps_episode_merges SET into_episode_id = 'missing-episode' WHERE id = '{id_text}'"
        ))
        .await;
    let missing = world.merges(10, 0).await;
    assert_eq!(missing[0]["fromNumbering"], from_numbering);
    assert_eq!(missing[0]["intoNumbering"], Value::Null);

    world
        .exec(format!(
            "UPDATE ps_episode_merges SET removed_row = 'invalid JSON', into_episode_id = '{kept}'
             WHERE id = '{id_text}'"
        ))
        .await;
    let unreadable = world.merges(10, 0).await;
    assert_eq!(unreadable[0]["fromNumbering"], Value::Null);
    assert_eq!(unreadable[0]["intoNumbering"], updated[0]["intoNumbering"]);

    world
        .exec(format!(
            "UPDATE episodes SET absolute_number = '1' WHERE id = '{kept}'"
        ))
        .await;

    // The refused undo rolls back after its answer returns, and pruning skips
    // rows still locked. This update waits for that lock to be released.
    world
        .exec("UPDATE ps_episode_merges SET origin = origin".to_string())
        .await;
    world
        .shows
        .prune_episode_merges(chrono::Utc::now() + chrono::Duration::days(1))
        .await
        .unwrap();
    assert!(world.merges(10, 0).await.is_empty());
    assert_eq!(
        reason(&world.undo_pair(id).await),
        "EPISODE_MERGE_RUN_NOT_FOUND"
    );
    assert_eq!(
        world.preview().await["refusals"],
        json!([
            { "reason": "EPISODE_MERGE_KEPT_APART", "pairs": 1 }
        ])
    );
    assert_eq!(
        world
            .ctx_app
            .hydrate_all_titles_for_current_language()
            .await
            .unwrap(),
        1
    );
    assert!(world.shows.get_episode_by_id(&old).await.unwrap().is_some());
    assert!(
        world
            .shows
            .merge_episodes(
                &world.title.id,
                &[EpisodeMerge {
                    from: old,
                    into: kept,
                }]
            )
            .await
            .unwrap()
            .is_empty()
    );
    assert!(world.merges(10, 0).await.is_empty());
    world.close().await;
}

#[test]
fn graphql_episode_merge_undo_refuses_and_keeps_pairs_apart_after_pruning() {
    run_refresh_test("merge-undo-sqlite", || async {
        exercise_merge_undo_refusals(World::sqlite(MediaFacet::Series).await).await;
    });
}

#[test]
#[ignore = "requires SCRYER_TEST_POSTGRES_URL pointing to an isolated PostgreSQL test database"]
fn postgres_graphql_episode_merge_undo_refuses_and_keeps_pairs_apart_after_pruning() {
    run_refresh_test("merge-undo-postgres", || async {
        let Some(world) = World::postgres(MediaFacet::Series).await else {
            return;
        };
        exercise_merge_undo_refusals(world).await;
    });
}

async fn exercise_partial_merge_undo(world: World) {
    let s1 = world.season(1).await;
    let s3 = world.season(3).await;
    let s4 = world.season(4).await;
    let s5 = world.season(5).await;
    let kept = world.episode(&s1, 1, 1, 11, None, 1).await;
    let first = world.episode(&s3, 3, 1, 11, None, 1).await;
    let second = world.episode(&s4, 4, 1, 11, None, 1).await;
    let third = world.episode(&s5, 5, 1, 11, None, 1).await;
    let unrelated = world.episode(&s1, 1, 2, 12, None, 2).await;
    let a = world.file("a.mkv", &first).await;
    let b = world.file("b.mkv", &second).await;
    world.primary(&a, &first).await;
    world.primary(&b, &second).await;
    let original_links = world.links().await;

    world
        .shows
        .merge_episodes(
            &world.title.id,
            &[
                EpisodeMerge {
                    from: first.clone(),
                    into: kept.clone(),
                },
                EpisodeMerge {
                    from: second.clone(),
                    into: kept.clone(),
                },
                EpisodeMerge {
                    from: third.clone(),
                    into: kept.clone(),
                },
            ],
        )
        .await
        .unwrap();
    let rows = world.merges(10, 0).await;
    assert_eq!(rows.len(), 3);
    let first_row = rows
        .iter()
        .find(|row| row["fromEpisodeId"].as_str() == Some(first.as_str()))
        .unwrap();

    world
        .media_files
        .link_file_to_episode(&a, &unrelated)
        .await
        .unwrap();
    assert_eq!(
        reason(&world.undo_pair(&first_row["id"]).await),
        "EPISODE_MERGE_LINKS_CHANGED"
    );
    world
        .exec(format!(
            "DELETE FROM file_episode_map WHERE file_id = '{a}' AND episode_id = '{unrelated}'"
        ))
        .await;

    let first_undo = world.undo_pair(&first_row["id"]).await;
    assert_eq!(
        first_undo["data"]["undoEpisodeMerge"]["pairsUndone"], 1,
        "{first_undo}"
    );
    assert_eq!(
        world.links().await,
        BTreeMap::from([
            ((a, first.clone()), "primary".to_string()),
            ((b, kept), "primary".to_string()),
        ])
    );
    let run_id = &first_row["runId"];
    let missing_season = world.dump().await["collections"].clone();
    world
        .exec(format!("DELETE FROM collections WHERE id = '{s4}'"))
        .await;
    let refused = world.undo_run(run_id).await;
    assert_eq!(reason(&refused), "EPISODE_MERGE_SEASON_MISSING");
    assert_eq!(
        world.dump().await["collections"].len() + 1,
        missing_season.len()
    );
    world
        .exec(format!(
            "INSERT INTO collections (id, title_id, collection_type, collection_index, created_at)
        VALUES ('{s4}', '{}', 'season', '4', '2026-01-01T00:00:00Z')",
            world.title.id
        ))
        .await;
    let second_undo = world.undo_run(run_id).await;
    assert_eq!(
        second_undo["data"]["undoEpisodeMerge"]["pairsUndone"], 2,
        "{second_undo}"
    );
    assert_eq!(world.links().await, original_links);
    assert_eq!(
        reason(&world.undo_run(run_id).await),
        "EPISODE_MERGE_ALREADY_UNDONE"
    );
    let restored_pairs = [
        EpisodeMerge {
            from: first.clone(),
            into: third.clone(),
        },
        EpisodeMerge {
            from: second.clone(),
            into: first,
        },
        EpisodeMerge {
            from: third,
            into: second,
        },
    ];
    let blocked = world
        .shows
        .list_episode_merges_kept_apart(&world.title.id, &restored_pairs)
        .await
        .unwrap();
    assert_eq!(
        blocked.into_iter().collect::<BTreeSet<_>>(),
        restored_pairs.into_iter().map(|pair| pair.from).collect()
    );
    world.close().await;
}

#[tokio::test]
async fn graphql_episode_merge_undo_restores_one_pair_of_a_shared_kept_row() {
    exercise_partial_merge_undo(World::sqlite(MediaFacet::Series).await).await;
}

#[tokio::test]
#[ignore = "requires SCRYER_TEST_POSTGRES_URL pointing to an isolated PostgreSQL test database"]
async fn postgres_graphql_episode_merge_undo_restores_one_pair_of_a_shared_kept_row() {
    let Some(world) = World::postgres(MediaFacet::Series).await else {
        return;
    };
    exercise_partial_merge_undo(world).await;
}

async fn exercise_undo_lifecycle_exclusions(world: World) {
    let s1 = world.season(1).await;
    let s3 = world.season(3).await;
    let kept = world.episode(&s1, 1, 1, 11, None, 1).await;
    let old = world.episode(&s3, 3, 1, 11, None, 1).await;
    let file = world.file("protected.mkv", &old).await;
    world.primary(&file, &old).await;
    world
        .exec(format!(
            "INSERT INTO lifecycle_rule_sets (id, name) VALUES ('synthetic-rule', 'synthetic');
             INSERT INTO lifecycle_rule_exclusions
                 (id, title_id, subject_kind, subject_id, rule_set_id, reason, created_by)
             VALUES ('moved', '{title}', 'episode', '{old}', NULL, 'global protection', 'alice'),
                    ('duplicate', '{title}', 'episode', '{old}', 'synthetic-rule', 'old reason', 'bob'),
                    ('kept', '{title}', 'episode', '{kept}', 'synthetic-rule', 'kept reason', 'carol')",
            title = world.title.id,
        ))
        .await;
    assert_eq!(
        world
            .shows
            .merge_episodes(
                &world.title.id,
                &[EpisodeMerge {
                    from: old.clone(),
                    into: kept.clone()
                }],
            )
            .await
            .unwrap(),
        std::slice::from_ref(&old),
    );
    let history = world.merges(10, 0).await;
    assert_eq!(history.len(), 1);
    world
        .exec(
            "UPDATE lifecycle_rule_exclusions SET reason = 'updated reason' WHERE id = 'kept'"
                .to_string(),
        )
        .await;
    let body = world.undo_pair(&history[0]["id"]).await;
    assert_eq!(body["data"]["undoEpisodeMerge"]["pairsUndone"], 1, "{body}");

    let body = world
        .run(
            "query { lifecycleExclusions { id ruleSetId subjectId reason createdBy } }",
            Value::Null,
        )
        .await;
    assert!(body["errors"].is_null(), "{body}");
    let rows = body["data"]["lifecycleExclusions"].as_array().unwrap();
    assert_eq!(rows.len(), 4, "{body}");
    for (rule, original, reason, author) in [
        (Value::Null, "moved", "global protection", "alice"),
        (json!("synthetic-rule"), "kept", "updated reason", "carol"),
    ] {
        for subject in [&old, &kept] {
            let row = rows
                .iter()
                .find(|row| {
                    row["ruleSetId"] == rule && row["subjectId"].as_str() == Some(subject.as_str())
                })
                .expect("each episode is protected by both exclusions");
            assert_eq!(row["reason"], reason);
            assert_eq!(row["createdBy"], author);
            if subject == &kept {
                assert_eq!(row["id"], original);
            } else {
                assert_ne!(row["id"], original);
                assert_ne!(row["id"], "duplicate");
            }
        }
    }

    let preview = world.run(
        "mutation Preview($input: PreviewLifecycleRuleInput!) {
             previewLifecycleRule(input: $input) { titles { subjectId outcome excluded dueAt } }
         }",
        json!({
            "titleIds": [world.title.id],
            "subjectIds": [old],
            "regoSource": "package rules\nimport rego.v1\n\ndelete_episode_files if input.subject.kind == \"episode\"\n"
        }),
    ).await;
    assert!(preview["errors"].is_null(), "{preview}");
    let subjects = preview["data"]["previewLifecycleRule"]["titles"]
        .as_array()
        .unwrap();
    assert!(!subjects.is_empty(), "{preview}");
    for subject in subjects {
        assert_eq!(subject["subjectId"], old);
        assert_eq!(subject["outcome"], "MATCH");
        assert_eq!(subject["excluded"], true);
        assert!(subject["dueAt"].is_null(), "{subject}");
    }
    world.close().await;
}

#[tokio::test]
async fn graphql_episode_merge_undo_copies_current_lifecycle_exclusions() {
    exercise_undo_lifecycle_exclusions(World::sqlite(MediaFacet::Series).await).await;
}

#[tokio::test]
#[ignore = "requires SCRYER_TEST_POSTGRES_URL pointing to an isolated PostgreSQL test database"]
async fn postgres_graphql_episode_merge_undo_copies_current_lifecycle_exclusions() {
    let Some(world) = World::postgres(MediaFacet::Series).await else {
        return;
    };
    exercise_undo_lifecycle_exclusions(world).await;
}

const EXCLUSION_RACE_BOUND: std::time::Duration = std::time::Duration::from_secs(120);

fn race_exclusion(
    world: &World,
    kind: LifecycleRuleSubjectKind,
    id: &str,
) -> LifecycleRuleExclusion {
    LifecycleRuleExclusion {
        id: Id::new().0,
        rule_set_id: None,
        title_id: world.title.id.clone(),
        subject_kind: kind,
        subject_id: id.to_string(),
        reason: "synthetic protection".into(),
        created_by: None,
        created_at: chrono::Utc::now(),
    }
}

async fn exclusion_after_subject_resolution(world: World) {
    let s1 = world.season(1).await;
    let s2 = world.season(2).await;
    let kept = world.episode(&s1, 1, 1, 11, None, 1).await;
    let old = world.episode(&s2, 2, 1, 11, None, 1).await;
    let file = world.file("protected.mkv", &old).await;
    let store = world.exclusions();
    let (resolved, wait_resolved) = tokio::sync::oneshot::channel();
    let (removed, wait_removed) = tokio::sync::oneshot::channel();
    tokio::join!(
        async {
            // These are the coordinates the application hands to the store
            // after resolving a subject, before its write can start.
            assert!(world.shows.get_episode_by_id(&old).await.unwrap().is_some());
            assert!(
                world
                    .shows
                    .get_collection_by_id(&s2)
                    .await
                    .unwrap()
                    .is_some()
            );
            let episode = race_exclusion(&world, LifecycleRuleSubjectKind::Episode, &old);
            let season = race_exclusion(&world, LifecycleRuleSubjectKind::Season, &s2);
            resolved.send(()).unwrap();
            wait_removed.await.unwrap();
            for exclusion in [episode, season] {
                let refusal = store.create_exclusion(&exclusion).await.unwrap_err();
                assert_eq!(
                    refusal.reason(),
                    Some("LIFECYCLE_EXCLUSION_SUBJECT_CHANGED"),
                );
            }
        },
        async {
            wait_resolved.await.unwrap();
            let pair = EpisodeMerge {
                from: old.clone(),
                into: kept.clone(),
            };
            assert_eq!(
                world
                    .shows
                    .merge_episodes(&world.title.id, &[pair])
                    .await
                    .unwrap(),
                std::slice::from_ref(&old),
            );
            world.shows.delete_collection(&s2).await.unwrap();
            removed.send(()).unwrap();
        },
    );
    assert!(store.list_exclusions(None).await.unwrap().is_empty());
    assert_eq!(
        world.links().await,
        BTreeMap::from([((file, kept), "additional".to_string())]),
    );
    world.close().await;
}

#[tokio::test]
async fn sqlite_lifecycle_exclusion_refuses_a_subject_removed_after_resolution() {
    tokio::time::timeout(
        EXCLUSION_RACE_BOUND,
        exclusion_after_subject_resolution(World::sqlite(MediaFacet::Series).await),
    )
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires SCRYER_TEST_POSTGRES_URL pointing to an isolated PostgreSQL test database"]
async fn postgres_lifecycle_exclusion_refuses_a_subject_removed_after_resolution() {
    let Some(world) = World::postgres(MediaFacet::Series).await else {
        return;
    };
    tokio::time::timeout(
        EXCLUSION_RACE_BOUND,
        exclusion_after_subject_resolution(world),
    )
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires SCRYER_TEST_POSTGRES_URL pointing to an isolated PostgreSQL test database"]
async fn postgres_lifecycle_exclusion_waits_for_the_episode_the_merge_is_removing() {
    let Some(world) = World::postgres(MediaFacet::Series).await else {
        return;
    };
    tokio::time::timeout(EXCLUSION_RACE_BOUND, async {
        let s1 = world.season(1).await;
        let s2 = world.season(2).await;
        let kept = world.episode(&s1, 1, 1, 11, None, 1).await;
        let old = world.episode(&s2, 2, 1, 11, None, 1).await;
        let file = world.file("protected.mkv", &old).await;
        let pool = pool_of(&world);

        let mut gate = pool.begin().await.unwrap();
        let holder = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *gate)
            .await
            .unwrap();
        sqlx::query("SELECT 1 FROM file_episode_map WHERE file_id = $1 FOR UPDATE")
            .bind(&file)
            .execute(&mut *gate)
            .await
            .unwrap();

        let pair = EpisodeMerge {
            from: old.clone(),
            into: kept.clone(),
        };
        let (retired, body) = tokio::join!(
            world
                .shows
                .merge_episodes(&world.title.id, std::slice::from_ref(&pair)),
            async {
                // The merge waits on the link with both episode rows locked.
                let merge_pid = blocked_on(&pool, holder).await;
                let request = world.run(
                    EXCLUDE,
                    json!({
                        "titleId": world.title.id,
                        "subjectKind": "EPISODE",
                        "subjectId": old,
                    }),
                );
                tokio::pin!(request);
                tokio::select! {
                    body = &mut request => panic!("the request finished before the merge: {body}"),
                    _ = blocked_on(&pool, merge_pid) => {}
                }
                gate.commit().await.unwrap();
                request.await
            },
        );
        assert_eq!(retired.unwrap(), [old]);
        assert_eq!(
            body["errors"][0]["extensions"]["reason"], "LIFECYCLE_EXCLUSION_SUBJECT_CHANGED",
            "{body}",
        );
        assert!(
            world
                .exclusions()
                .list_exclusions(None)
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            world.links().await,
            BTreeMap::from([((file, kept), "additional".to_string())]),
        );
        world.close().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires SCRYER_TEST_POSTGRES_URL pointing to an isolated PostgreSQL test database"]
async fn postgres_lifecycle_exclusion_committed_while_a_merge_waits_follows_the_file() {
    let Some(world) = World::postgres(MediaFacet::Series).await else {
        return;
    };
    tokio::time::timeout(EXCLUSION_RACE_BOUND, async {
        let s1 = world.season(1).await;
        let s2 = world.season(2).await;
        let mut kept = world.episode(&s1, 1, 1, 11, None, 1).await;
        let mut old = world.episode(&s2, 2, 1, 11, None, 1).await;
        // The merge locks the lower id first. The old row must stay free
        // while the merge waits, so the exclusion can commit on it.
        if kept > old {
            std::mem::swap(&mut kept, &mut old);
        }
        let file = world.file("protected.mkv", &old).await;
        let store = world.exclusions();
        let exclusion = race_exclusion(&world, LifecycleRuleSubjectKind::Episode, &old);

        let pool = pool_of(&world);
        let mut gate = pool.begin().await.unwrap();
        let holder = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *gate)
            .await
            .unwrap();
        sqlx::query("SELECT id FROM episodes WHERE id = $1 FOR UPDATE")
            .bind(&kept)
            .execute(&mut *gate)
            .await
            .unwrap();
        let pair = EpisodeMerge {
            from: old.clone(),
            into: kept.clone(),
        };
        let (retired, ()) = tokio::join!(
            world
                .shows
                .merge_episodes(&world.title.id, std::slice::from_ref(&pair)),
            async {
                blocked_on(&pool, holder).await;
                store.create_exclusion(&exclusion).await.unwrap();
                gate.commit().await.unwrap();
            },
        );
        assert_eq!(retired.unwrap(), [old]);
        assert_eq!(
            store
                .get_exclusion(&exclusion.id)
                .await
                .unwrap()
                .unwrap()
                .subject_id,
            kept,
        );
        assert_eq!(
            world.links().await,
            BTreeMap::from([((file, kept), "additional".to_string())]),
        );
        world.close().await;
    })
    .await
    .unwrap();
}

async fn exercise_undo_keeps_a_blocked_deletion_ambiguous(world: World) {
    let s1 = world.season(1).await;
    let s3 = world.season(3).await;
    let kept = world.episode(&s1, 1, 1, 11, None, 1).await;
    let old = world.episode(&s3, 3, 1, 11, None, 1).await;
    let neighbour = world.episode(&s3, 3, 2, 12, None, 2).await;
    let file = world.file("double.mkv", &old).await;
    world
        .media_files
        .link_file_to_episode(&file, &neighbour)
        .await
        .unwrap();
    let before_merge = world.links().await;
    world
        .shows
        .merge_episodes(
            &world.title.id,
            &[EpisodeMerge {
                from: old.clone(),
                into: kept.clone(),
            }],
        )
        .await
        .unwrap();
    let merged = world.links().await;
    assert!(!merged.contains_key(&(file.clone(), old.clone())));
    assert!(merged.contains_key(&(file.clone(), kept)));
    assert!(merged.contains_key(&(file, neighbour)));
    let history = world.merges(10, 0).await;
    assert_eq!(history.len(), 1);
    let merge_id = &history[0]["id"];
    world
        .exec(
            "INSERT INTO lifecycle_rule_sets (id, name) VALUES ('synthetic-rule', 'synthetic')"
                .to_string(),
        )
        .await;
    // The shared file crosses two seasons. Undo would leave both links in
    // season 3 and make the blocked deletion eligible to remove the file.
    lifecycle_candidate(&world, "blocked-by-sharing", "season", &s3, "blocked").await;
    assert_eq!(
        reason(&world.undo_pair(merge_id).await),
        "EPISODE_MERGE_PENDING_DELETION"
    );
    assert_eq!(world.links().await, merged);
    assert!(world.shows.get_episode_by_id(&old).await.unwrap().is_none());
    assert!(world.merges(10, 0).await[0]["undoneAt"].is_null());
    world
        .exec(
            "UPDATE lifecycle_candidates SET state = 'canceled' WHERE id = 'blocked-by-sharing'"
                .to_string(),
        )
        .await;
    let body = world.undo_pair(merge_id).await;
    assert_eq!(body["data"]["undoEpisodeMerge"]["pairsUndone"], 1, "{body}");
    assert_eq!(world.links().await, before_merge);
    world.close().await;
}

#[tokio::test]
async fn graphql_episode_merge_undo_keeps_a_blocked_deletion_ambiguous() {
    exercise_undo_keeps_a_blocked_deletion_ambiguous(World::sqlite(MediaFacet::Series).await).await;
}

#[tokio::test]
#[ignore = "requires SCRYER_TEST_POSTGRES_URL pointing to an isolated PostgreSQL test database"]
async fn postgres_graphql_episode_merge_undo_keeps_a_blocked_deletion_ambiguous() {
    let Some(world) = World::postgres(MediaFacet::Series).await else {
        return;
    };
    exercise_undo_keeps_a_blocked_deletion_ambiguous(world).await;
}

#[tokio::test]
async fn graphql_episode_merge_refuses_with_a_code() {
    let world = World::sqlite(MediaFacet::Series).await;
    let input = json!({ "titleId": world.title.id });
    let season = world.season(1).await;
    for number in 1..=4 {
        world
            .episode(
                &season,
                1,
                number,
                i64::from(number),
                None,
                i64::from(number),
            )
            .await;
    }
    // Nothing answers for the title.
    let body = world.run(PREVIEW, input.clone()).await;
    assert_eq!(reason(&body), "EPISODE_MERGE_PROVIDER_UNAVAILABLE");
    // An answer that lacks most of what the catalog knows.
    world.serve(&[(1, 1, 1)]).await;
    let before = world.dump().await;
    for body in [
        world.run(PREVIEW, input.clone()).await,
        world.apply(&json!("any")).await,
    ] {
        assert_eq!(reason(&body), "EPISODE_MERGE_ANSWER_INCOMPLETE");
    }
    assert_eq!(world.dump().await, before);

    let movie = create_catalog_title(
        &world.ctx,
        "Synthetic Film",
        MediaFacet::Movie,
        vec![],
        vec![],
        false,
    )
    .await;
    let body = world.run(PREVIEW, json!({ "titleId": movie.id })).await;
    assert_eq!(reason(&body), "EPISODE_MERGE_NOT_EPISODIC_TITLE");

    // Viewing the library does not allow merging in it, nor previewing.
    let mut viewer = world.actor.clone();
    viewer.authorization = scryer_domain::UserAuthorization {
        app: AppPermissionMask::NONE,
        libraries: std::collections::HashMap::from([(
            world.title.library_id.clone(),
            scryer_domain::LibraryPermissionMask::from_permissions([
                scryer_domain::LibraryPermission::View,
            ]),
        )]),
        loaded: true,
        ..Default::default()
    };
    for (query, input) in [
        (PREVIEW, input),
        (
            APPLY,
            json!({ "titleId": world.title.id, "fingerprint": "any" }),
        ),
    ] {
        let request = Request::new(query)
            .variables(Variables::from_json(json!({ "input": input })))
            .data(viewer.clone());
        let denied = serde_json::to_value(world.schema.execute(request).await).unwrap();
        assert_eq!(
            denied["errors"][0]["extensions"]["reason"],
            scryer_application::error_reasons::authorization::LIBRARY_ACCESS_DENIED,
            "{denied}"
        );
    }
}

/// A title with an unlinked catalog file the last refresh parked: its number
/// has no row until the union moves one there.
struct Parked {
    media: tempfile::TempDir,
    path: std::path::PathBuf,
    file_id: String,
    season_one: String,
    moved: String,
    emptied: String,
}

async fn park_a_file(world: &World) -> Parked {
    let ctx = &world.ctx;
    ctx.settings_store
        .batch_ensure_setting_definitions(vec![SettingDefinitionSeed {
            category: "service".into(),
            scope: "system".into(),
            key_name: scryer_application::SETUP_COMPLETE_KEY.into(),
            data_type: "boolean".into(),
            default_value_json: "false".into(),
            is_sensitive: false,
            validation_json: None,
        }])
        .await
        .unwrap();
    let operator = world.ctx_app.find_or_create_default_user().await.unwrap();
    world.ctx_app.complete_setup(&operator).await.unwrap();

    let media = tempfile::tempdir().unwrap();
    let folder = media.path().join("Synthetic Merge");
    std::fs::create_dir_all(&folder).unwrap();
    let file = folder.join("Synthetic.Merge.S01E01.1080p.WEB-DL.mkv");
    std::fs::write(&file, b"synthetic").unwrap();
    world
        .exec(format!(
            "UPDATE library_roots SET path = '{}' WHERE id = '{}'",
            media.path().display(),
            world.title.root_folder_id
        ))
        .await;
    world
        .exec(format!(
            "UPDATE titles SET folder_path = '{}', metadata_language = 'eng',
                    metadata_fetched_at = '{}' WHERE id = '{}'",
            folder.display(),
            chrono::Utc::now().to_rfc3339(),
            world.title.id
        ))
        .await;
    let s1 = world.season(1).await;
    let s2 = world.season(2).await;
    let s3 = world.season(3).await;
    let moved = world.episode(&s2, 2, 1, 11, None, 1).await;
    let emptied = world.episode(&s3, 3, 1, 11, None, 1).await;
    world.episode(&s1, 1, 2, 12, None, 2).await;
    world.episode(&s2, 2, 2, 12, None, 2).await;

    // No row at S01E01 yet: the file is parked and the folder signed.
    refresh(&world.ctx_app).await;
    let parked = world.dump().await;
    assert_eq!(parked["library_scan_unmatched_items"].len(), 1);
    assert!(parked["library_scan_unmatched_items"][0].contains("episode_lookup_failed"));
    assert_eq!(parked["library_probe_signatures"].len(), 1);
    // The catalog holds the same file, with no episode.
    let file_id = world
        .media_files
        .insert_media_file(&InsertMediaFileInput {
            title_id: world.title.id.clone(),
            file_path: file.to_string_lossy().into_owned(),
            size_bytes: 9,
            quality_label: Some("1080p".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();

    Parked {
        media,
        path: file,
        file_id,
        season_one: s1,
        moved,
        emptied,
    }
}

async fn refresh(app: &scryer_application::AppUseCase) {
    app.run_scheduled_job_now(
        JobKey::BackgroundLibraryRefreshSeries,
        JobTriggerSource::ScheduledInterval,
    )
    .await
    .unwrap();
}

/// A file the catalog holds with no episode, parked because its number had no
/// row. The union gives the number a row and drops the folder signature, so the
/// next refresh reads the folder although no path moved, and only that one.
async fn exercise_parked_file_after_union(world: World) {
    let Parked {
        media: _media,
        file_id,
        moved,
        ..
    } = park_a_file(&world).await;

    world.serve(&[(1, 1, 11), (1, 2, 12)]).await;
    let preview = world.preview().await;
    let body = world.apply(&preview["fingerprint"]).await;
    assert!(body["errors"].is_null(), "{body}");
    assert_eq!(world.dump().await["library_probe_signatures"].len(), 0);
    assert!(world.links().await.is_empty());

    refresh(&world.ctx_app).await;
    assert_eq!(
        world.links().await.keys().cloned().collect::<Vec<_>>(),
        vec![(file_id, moved)]
    );
    let settled = world.dump().await;
    assert_eq!(settled["library_probe_signatures"].len(), 1);
    refresh(&world.ctx_app).await;
    assert_eq!(
        world.dump().await["library_probe_signatures"],
        settled["library_probe_signatures"]
    );
    world.close().await;
}

/// A scheduled refresh runs the whole walk, whose unoptimised frames need more
/// stack than a test thread has.
fn run_refresh_test<Fut>(name: &str, test: impl FnOnce() -> Fut + Send + 'static)
where
    Fut: std::future::Future<Output = ()> + 'static,
{
    let thread = std::thread::Builder::new()
        .name(name.to_string())
        .stack_size(64 * 1024 * 1024)
        .spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(Box::pin(test()));
        })
        .unwrap();
    if let Err(panic) = thread.join() {
        std::panic::resume_unwind(panic);
    }
}

#[test]
fn graphql_episode_merge_has_the_next_refresh_link_a_parked_file() {
    run_refresh_test("parked-file-sqlite", || async {
        exercise_parked_file_after_union(World::sqlite(MediaFacet::Series).await).await;
    });
}

#[test]
#[ignore = "requires SCRYER_TEST_POSTGRES_URL pointing to an isolated PostgreSQL test database"]
fn postgres_graphql_episode_merge_has_the_next_refresh_link_a_parked_file() {
    run_refresh_test("parked-file-postgres", || async {
        let Some(world) = World::postgres(MediaFacet::Series).await else {
            return;
        };
        exercise_parked_file_after_union(world).await;
    });
}

/// A disc image keeps its episode choice through the union, on the kept row;
/// where that would map two of its titles to one episode, the pair stays.
async fn exercise_disc_selection(world: World) {
    let s1 = world.season(1).await;
    let s3 = world.season(3).await;
    let kept = world.episode(&s1, 1, 1, 11, None, 1).await;
    let old = world.episode(&s3, 3, 1, 11, None, 1).await;
    let kept_two = world.episode(&s1, 1, 2, 12, None, 2).await;
    let old_two = world.episode(&s3, 3, 2, 12, None, 2).await;
    let moving = world.disc("moving.iso", &[&old]).await;
    let clashing = world.disc("clashing.iso", &[&kept_two, &old_two]).await;
    world.serve(&[(1, 1, 11), (1, 2, 12)]).await;

    let preview = world.preview().await;
    assert_eq!(preview["pairsToMerge"], 1, "{preview}");
    assert_eq!(
        preview["refusals"],
        json!([{ "reason": "EPISODE_MERGE_DISC_CONFLICT", "pairs": 1 }])
    );
    let unchanged = world.dump().await;
    // The store checks again inside its transaction.
    let refused = world
        .shows
        .apply_episode_union(
            &world.title.id,
            None,
            Vec::new(),
            &[scryer_application::EpisodeMerge {
                from: old_two.clone(),
                into: kept_two.clone(),
            }],
            &EpisodeUnionApproval::default(),
            "synthetic-operator",
        )
        .await
        .unwrap_err();
    assert_eq!(
        refused.validation_reason(),
        Some("EPISODE_MERGE_DISC_CONFLICT"),
        "{refused}"
    );
    assert_eq!(world.dump().await, unchanged);

    let clashing_before = world.disc_episodes(&clashing).await;
    let body = world.apply(&preview["fingerprint"]).await;
    assert!(body["errors"].is_null(), "{body}");
    assert_eq!(body["data"]["applyEpisodeMerge"]["pairsMerged"], 1);
    assert_eq!(world.disc_episodes(&moving).await, vec![kept.clone()]);
    assert_eq!(world.disc_episodes(&clashing).await, clashing_before);
    let links = world.links().await;
    assert!(links.contains_key(&(moving.clone(), kept)), "{links:?}");
    // The rewritten choice is one the store accepts again.
    let saved = world
        .media_files
        .get_media_file_by_id(&moving)
        .await
        .unwrap()
        .unwrap();
    let analysis = scryer_application::MediaFileAnalysis {
        details: saved.analysis_details.clone(),
        ..Default::default()
    };
    assert!(
        world
            .media_files
            .update_media_file_analysis_if_unchanged(&saved, analysis)
            .await
            .unwrap()
    );
    let undo = world
        .undo_run(&body["data"]["applyEpisodeMerge"]["runId"])
        .await;
    assert_eq!(undo["data"]["undoEpisodeMerge"]["pairsUndone"], 1, "{undo}");
    assert_eq!(world.disc_episodes(&moving).await, vec![old]);
    assert_eq!(world.disc_episodes(&clashing).await, clashing_before);
    world.close().await;
}

#[tokio::test]
async fn graphql_episode_merge_carries_a_disc_selection_to_the_kept_row() {
    exercise_disc_selection(World::sqlite(MediaFacet::Series).await).await;
}

#[tokio::test]
#[ignore = "requires SCRYER_TEST_POSTGRES_URL pointing to an isolated PostgreSQL test database"]
async fn postgres_graphql_episode_merge_carries_a_disc_selection_to_the_kept_row() {
    let Some(world) = World::postgres(MediaFacet::Series).await else {
        return;
    };
    exercise_disc_selection(world).await;
}

/// The real probe store, with a union committing right after the refresh read
/// the title's signature.
struct UnionAfterRead {
    probes: LibraryProbeStore,
    union: std::sync::Mutex<Option<PendingUnion>>,
}

struct PendingUnion {
    shows: ShowStore,
    title_id: String,
    renumber: Vec<EpisodeRowNumber>,
    merges: Vec<EpisodeMerge>,
}

#[async_trait::async_trait]
impl LibraryProbeRepository for UnionAfterRead {
    async fn get_probe_signature(
        &self,
        title_id: &str,
    ) -> AppResult<Option<LibraryProbeSignature>> {
        let read = self.probes.get_probe_signature(title_id).await?;
        let union = self.union.lock().unwrap().take();
        if let Some(union) = union {
            union
                .shows
                .apply_episode_union(
                    &union.title_id,
                    None,
                    union.renumber,
                    &union.merges,
                    &EpisodeUnionApproval::default(),
                    "synthetic-operator",
                )
                .await?;
        }
        Ok(read)
    }

    async fn replace_probe_signature(
        &self,
        observed: Option<&LibraryProbeSignature>,
        probe: &LibraryProbeSignature,
    ) -> AppResult<bool> {
        self.probes.replace_probe_signature(observed, probe).await
    }

    async fn delete_probe_signatures_for_title_ids(&self, title_ids: &[String]) -> AppResult<u32> {
        self.probes
            .delete_probe_signatures_for_title_ids(title_ids)
            .await
    }
}

/// The folder changed on disk without a path moving, and the union commits
/// while the refresh holds the signature it read. The refresh must not put a
/// signature back over the one the union dropped.
async fn exercise_union_during_refresh(world: World) {
    let parked = park_a_file(&world).await;
    let store = match &world.database {
        Database::Sqlite(_) => world.ctx.library_probe.clone(),
        Database::Postgres { pool, .. } => {
            LibraryProbeStore::new(StoreDatastore::Postgres { pool: pool.clone() })
        }
    };
    let probes = Arc::new(UnionAfterRead {
        probes: store,
        union: std::sync::Mutex::new(Some(PendingUnion {
            shows: world.shows.clone(),
            title_id: world.title.id.clone(),
            renumber: vec![EpisodeRowNumber {
                episode_id: parked.moved.clone(),
                season_number: "1".to_string(),
                episode_number: "1".to_string(),
                collection_id: parked.season_one.clone(),
                episode_type: scryer_domain::EpisodeType::Standard,
            }],
            merges: vec![EpisodeMerge {
                from: parked.emptied.clone(),
                into: parked.moved.clone(),
            }],
        })),
    });
    let app = world
        .ctx_app
        .with_test_overrides(|builder| builder.with_library_probe_signatures(probes.clone()));
    // Same paths, another signature.
    std::fs::write(&parked.path, b"synthetic, rewritten").unwrap();

    refresh(&app).await;
    assert!(probes.union.lock().unwrap().is_none(), "the union ran");
    assert!(world.links().await.is_empty());
    refresh(&app).await;
    assert_eq!(
        world.links().await.keys().cloned().collect::<Vec<_>>(),
        vec![(parked.file_id, parked.moved)]
    );
    world.close().await;
}

#[test]
fn graphql_episode_merge_outlasts_a_refresh_that_read_the_old_signature() {
    run_refresh_test("union-during-refresh-sqlite", || async {
        exercise_union_during_refresh(World::sqlite(MediaFacet::Series).await).await;
    });
}

#[test]
#[ignore = "requires SCRYER_TEST_POSTGRES_URL pointing to an isolated PostgreSQL test database"]
fn postgres_graphql_episode_merge_outlasts_a_refresh_that_read_the_old_signature() {
    run_refresh_test("union-during-refresh-postgres", || async {
        let Some(world) = World::postgres(MediaFacet::Series).await else {
            return;
        };
        exercise_union_during_refresh(world).await;
    });
}

async fn lifecycle_candidate(world: &World, id: &str, kind: &str, subject: &str, state: &str) {
    let now = chrono::Utc::now().to_rfc3339();
    world
        .exec(format!(
            "INSERT INTO lifecycle_candidates (id, rule_set_id, revision_number, title_id,
                    subject_kind, subject_id, state, action_kind, decided_actions_json,
                    first_matched_at, last_matched_at, due_at, last_evaluated_at,
                    created_at, updated_at)
             VALUES ('{id}', 'synthetic-rule', 1, '{}', '{kind}', '{subject}', '{state}',
                     'sequence', '{{\"delete_files\":true}}',
                     '{now}', '{now}', '{now}', '{now}', '{now}', '{now}')",
            world.title.id
        ))
        .await;
}

/// A file shared by two rows is kept out of an episode's or a season's
/// deletion while it covers both. A pair whose union would hand a waiting
/// deletion files it does not cover today stays as two rows.
async fn exercise_pending_deletion(world: World) {
    let s1 = world.season(1).await;
    let s3 = world.season(3).await;
    let kept = world.episode(&s1, 1, 1, 11, None, 1).await;
    let old = world.episode(&s3, 3, 1, 11, None, 1).await;
    let kept_two = world.episode(&s1, 1, 2, 12, None, 2).await;
    let old_two = world.episode(&s3, 3, 2, 12, None, 2).await;
    let shared = world.file("shared.mkv", &kept).await;
    world
        .exec(format!(
            "INSERT INTO file_episode_map (file_id, episode_id, role, profile_slot)
             SELECT file_id, '{old}', role, profile_slot
               FROM file_episode_map WHERE file_id = '{shared}'"
        ))
        .await;
    world.file("moving.mkv", &old_two).await;
    world
        .exec(
            "INSERT INTO lifecycle_rule_sets (id, name) VALUES ('synthetic-rule', 'synthetic')"
                .to_string(),
        )
        .await;
    lifecycle_candidate(&world, "one", "episode", &kept, "blocked").await;
    lifecycle_candidate(&world, "two", "season", &s1, "due").await;
    world.serve(&[(1, 1, 11), (1, 2, 12)]).await;

    let preview = world.preview().await;
    assert_eq!(preview["pairsToMerge"], 0, "{preview}");
    assert_eq!(
        preview["refusals"],
        json!([{ "reason": "EPISODE_MERGE_PENDING_DELETION", "pairs": 2 }])
    );
    let unchanged = world.dump().await;
    let merges = [
        EpisodeMerge {
            from: old.clone(),
            into: kept.clone(),
        },
        EpisodeMerge {
            from: old_two.clone(),
            into: kept_two.clone(),
        },
    ];
    let refused = world
        .shows
        .apply_episode_union(
            &world.title.id,
            None,
            Vec::new(),
            &merges,
            &EpisodeUnionApproval::default(),
            "synthetic-operator",
        )
        .await
        .unwrap_err();
    assert_eq!(
        refused.validation_reason(),
        Some("EPISODE_MERGE_PENDING_DELETION"),
        "{refused}"
    );
    // A metadata refresh folds through the same rows and holds them too.
    assert!(
        world
            .shows
            .merge_episodes(&world.title.id, &merges)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(world.dump().await, unchanged);

    // The blocked deletion holds its pair by itself: the executor puts it
    // back to due.
    world
        .exec("UPDATE lifecycle_candidates SET state = 'canceled' WHERE id = 'two'".to_string())
        .await;
    let preview = world.preview().await;
    assert_eq!(preview["pairsToMerge"], 1, "{preview}");

    // A deletion that is over holds nothing.
    world
        .exec("UPDATE lifecycle_candidates SET state = 'canceled'".to_string())
        .await;
    let preview = world.preview().await;
    assert_eq!(preview["pairsToMerge"], 2, "{preview}");
    world.close().await;
}

#[tokio::test]
async fn graphql_episode_merge_leaves_a_pair_a_pending_deletion_would_reach_further_through() {
    exercise_pending_deletion(World::sqlite(MediaFacet::Series).await).await;
}

#[tokio::test]
#[ignore = "requires SCRYER_TEST_POSTGRES_URL pointing to an isolated PostgreSQL test database"]
async fn postgres_graphql_episode_merge_leaves_a_pair_a_pending_deletion_would_reach_further_through()
 {
    let Some(world) = World::postgres(MediaFacet::Series).await else {
        return;
    };
    exercise_pending_deletion(world).await;
}

/// A file linked to a doubled row after the plan read the title, or a row
/// renumbered since, is not carried along unseen.
async fn exercise_stale_plan(world: World) {
    let s1 = world.season(1).await;
    let s3 = world.season(3).await;
    let kept = world.episode(&s1, 1, 1, 11, None, 1).await;
    let old = world.episode(&s3, 3, 1, 11, None, 1).await;
    let merges = [EpisodeMerge {
        from: old.clone(),
        into: kept.clone(),
    }];
    let apply = |approval: EpisodeUnionApproval| {
        let (world, merges) = (&world, &merges);
        async move {
            world
                .shows
                .apply_episode_union(
                    &world.title.id,
                    None,
                    Vec::new(),
                    merges,
                    &approval,
                    &world.actor.id,
                )
                .await
        }
    };
    let renumbered = EpisodeUnionApproval {
        positions: vec![(old.clone(), "3".to_string(), "9".to_string())],
        ..Default::default()
    };
    // The plan saw no link; a disc image was linked to the old row since.
    world.file("late.iso", &old).await;
    for approval in [EpisodeUnionApproval::default(), renumbered] {
        let unchanged = world.dump().await;
        let refused = apply(approval).await.unwrap_err();
        assert_eq!(
            refused.validation_reason(),
            Some("EPISODE_MERGE_PREVIEW_STALE"),
            "{refused}"
        );
        assert_eq!(world.dump().await, unchanged);
    }
    world.close().await;
}

#[tokio::test]
async fn graphql_episode_merge_refuses_a_link_the_plan_did_not_read() {
    exercise_stale_plan(World::sqlite(MediaFacet::Series).await).await;
}

#[tokio::test]
#[ignore = "requires SCRYER_TEST_POSTGRES_URL pointing to an isolated PostgreSQL test database"]
async fn postgres_graphql_episode_merge_refuses_a_link_the_plan_did_not_read() {
    let Some(world) = World::postgres(MediaFacet::Series).await else {
        return;
    };
    exercise_stale_plan(world).await;
}

/// Returns once some backend waits on a lock `holder` has. The bound only
/// fails the test.
async fn blocked_on(pool: &sqlx::PgPool, holder: i32) -> i32 {
    tokio::time::timeout(std::time::Duration::from_secs(120), async {
        loop {
            let waiting: Option<i32> = sqlx::query_scalar(
                "SELECT pid FROM pg_stat_activity WHERE $1 = ANY(pg_blocking_pids(pid)) LIMIT 1",
            )
            .bind(holder)
            .fetch_optional(pool)
            .await
            .unwrap();
            if let Some(waiter) = waiting {
                return waiter;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("a transaction waits on the held row")
}

fn pool_of(world: &World) -> sqlx::PgPool {
    match &world.database {
        Database::Postgres { pool, .. } => pool.clone(),
        Database::Sqlite(_) => panic!("a PostgreSQL world"),
    }
}

/// From the union's look for waiting deletions to its commit, none can be
/// recorded. The union is stopped inside that window by a row it has still to
/// write.
#[tokio::test]
#[ignore = "requires SCRYER_TEST_POSTGRES_URL pointing to an isolated PostgreSQL test database"]
async fn postgres_graphql_episode_merge_keeps_a_new_deletion_waiting_until_it_commits() {
    let Some(world) = World::postgres(MediaFacet::Series).await else {
        return;
    };
    let s1 = world.season(1).await;
    let s3 = world.season(3).await;
    world.episode(&s1, 1, 1, 11, None, 1).await;
    let old = world.episode(&s3, 3, 1, 11, None, 1).await;
    world.file("moving.mkv", &old).await;
    world.serve(&[(1, 1, 11)]).await;
    let preview = world.preview().await;
    assert_eq!(preview["pairsToMerge"], 1, "{preview}");

    let pool = pool_of(&world);
    let mut held = pool.begin().await.unwrap();
    let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *held)
        .await
        .unwrap();
    sqlx::query("SELECT 1 FROM file_episode_map WHERE episode_id = $1 FOR UPDATE")
        .bind(&old)
        .fetch_all(&mut *held)
        .await
        .unwrap();
    let (body, ()) = tokio::join!(world.apply(&preview["fingerprint"]), async {
        blocked_on(&pool, holder).await;
        // The lock an insert of a candidate takes.
        let mut writer = pool.begin().await.unwrap();
        let refused = sqlx::query("LOCK TABLE lifecycle_candidates IN ROW EXCLUSIVE MODE NOWAIT")
            .execute(&mut *writer)
            .await;
        writer.rollback().await.unwrap();
        held.rollback().await.unwrap();
        assert!(refused.is_err(), "a deletion could be recorded mid-union");
    });
    assert!(body["errors"].is_null(), "{body}");
    assert_eq!(body["data"]["applyEpisodeMerge"]["pairsMerged"], 1);
    world.close().await;
}

/// A season's deletion takes the season and then its episodes. The union has
/// to take them in the same order, or the two wait on each other.
#[tokio::test]
#[ignore = "requires SCRYER_TEST_POSTGRES_URL pointing to an isolated PostgreSQL test database"]
async fn postgres_graphql_episode_merge_takes_the_season_before_its_episodes() {
    let Some(world) = World::postgres(MediaFacet::Series).await else {
        return;
    };
    let s1 = world.season(1).await;
    let s2 = world.season(2).await;
    let s3 = world.season(3).await;
    world.episode(&s2, 2, 1, 11, None, 1).await;
    world.episode(&s3, 3, 1, 11, None, 1).await;
    world.episode(&s1, 1, 2, 12, None, 2).await;
    world.episode(&s2, 2, 2, 12, None, 2).await;
    world.serve(&[(1, 1, 11), (1, 2, 12)]).await;
    let preview = world.preview().await;
    assert_eq!(preview["totalRenumbered"], 1, "{preview}");

    let pool = pool_of(&world);
    let mut deletion = pool.begin().await.unwrap();
    let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *deletion)
        .await
        .unwrap();
    // The lock a deletion of the destination season takes first.
    sqlx::query("SELECT 1 FROM collections WHERE id = $1 FOR UPDATE")
        .bind(&s1)
        .fetch_all(&mut *deletion)
        .await
        .unwrap();
    let (body, ()) = tokio::join!(world.apply(&preview["fingerprint"]), async {
        blocked_on(&pool, holder).await;
        let episodes =
            sqlx::query("SELECT 1 FROM episodes WHERE collection_id = $1 FOR UPDATE NOWAIT")
                .bind(&s1)
                .fetch_all(&mut *deletion)
                .await;
        deletion.rollback().await.unwrap();
        episodes.expect("the union holds no episode of the season it waits for");
    });
    assert!(body["errors"].is_null(), "{body}");
    assert_eq!(body["data"]["applyEpisodeMerge"]["pairsMerged"], 2);
    world.close().await;
}

#[path = "episode_file_segments_store.rs"]
mod episode_file_segments_store;
