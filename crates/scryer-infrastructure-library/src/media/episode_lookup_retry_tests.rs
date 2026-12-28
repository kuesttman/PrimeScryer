//! Which writes give a parked episode another scan, through the real title and
//! episode stores on both engines: a title loses its folder signature when its
//! numbering changes and it has an episode lookup pending, and never otherwise.

use std::collections::HashMap;
use std::sync::Arc;

use chrono::{TimeZone, Utc};
use scryer_application::{
    AppResult, EpisodeLayoutWrite, EpisodeMerge, EpisodeUpdate, EpisodeWrite,
    LibraryProbeRepository, LibraryProbeSignature, LibraryScanUnmatchedItem,
    LibraryScanUnmatchedItemRepository, PendingImportStatus, ShowRepository, TitleMetadataUpdate,
    TitleRepository,
};
use scryer_domain::{
    AnimeCommunitySeason, AnimeCommunitySeasonRange, AnimeNumberingBridge, Episode, EpisodeLayout,
    EpisodeType, ImportErrorCode, MediaFacet, NumberingBridgeSource,
};
use sqlx::sqlite::SqlitePoolOptions;

use super::{forget_probes_sql, numbering_before_write_sql, parked_reason};
use crate::media::id_list_statements::lower_max_binds_for_tests;
use crate::media::libraries::scan_unmatched_store::LibraryScanUnmatchedStore;
use crate::media::libraries::state_store::LibraryProbeStore;
use crate::media::shows::store::ShowStore;
use crate::media::titles::store::TitleStore;
use crate::queries::sql_runtime::{SqlArg, SqlRuntime, StoreDatastore};

/// Has an episode lookup pending.
const WAITING: &str = "retry-waiting";
/// Has nothing parked.
const QUIET: &str = "retry-quiet";
/// Its episode lookup was ignored by the operator.
const IGNORED: &str = "retry-ignored";
/// Is parked for a reason no episode can settle.
const OTHER_REASON: &str = "retry-other-reason";
const TITLES: [&str; 4] = [WAITING, QUIET, IGNORED, OTHER_REASON];

async fn sqlite_datastore() -> StoreDatastore {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .expect("in-memory sqlite should open");
    scryer_infrastructure_datastore::migrations::replay_source_catalog_for_fresh_install(
        &pool, None, true,
    )
    .await
    .expect("fresh migrations should apply");
    scryer_infrastructure_datastore::ps_migrations::sqlite::run_ps_migrations(
        &pool,
        scryer_infrastructure_datastore::MigrationMode::Apply,
    )
    .await
    .expect("the fork's migration track applies");
    StoreDatastore::Sqlite {
        pool,
        writer_gate: Arc::new(tokio::sync::Mutex::new(())),
    }
}

struct Catalog {
    datastore: StoreDatastore,
    shows: ShowStore,
    titles: TitleStore,
    probes: LibraryProbeStore,
    unmatched: LibraryScanUnmatchedStore,
}

impl Catalog {
    async fn new(datastore: StoreDatastore) -> Self {
        let shows = ShowStore::new(datastore.clone());
        let catalog = Self {
            titles: TitleStore::new(datastore.clone())
                .with_anime_numbering_bridge_cache(shows.anime_numbering_bridge_cache()),
            shows,
            probes: LibraryProbeStore::new(datastore.clone()),
            unmatched: LibraryScanUnmatchedStore::new(datastore.clone()),
            datastore,
        };
        for id in TITLES {
            catalog.insert_title(id).await;
        }
        let lookup_failed = ImportErrorCode::EpisodeLookupFailed.as_str();
        for (id, status, reason) in [
            (WAITING, PendingImportStatus::Pending, lookup_failed),
            (IGNORED, PendingImportStatus::Ignored, lookup_failed),
            (
                OTHER_REASON,
                PendingImportStatus::Pending,
                "title_already_owns_another_folder",
            ),
        ] {
            catalog.park(id, status, reason).await;
        }
        catalog
    }

    async fn insert_title(&self, id: &str) {
        SqlRuntime::execute_write(
            &self.datastore,
            "episode_lookup_retry_fixture",
            "INSERT INTO titles (id, name, name_normalized, facet, monitored, status, tags,
                                 external_ids, created_at, library_id, root_folder_id)
             VALUES ({}, {}, {}, 'anime', TRUE, 'active', '[]', '[]', '2026-01-01T00:00:00Z',
                     'library-synthetic', 'root-synthetic')",
            vec![
                SqlArg::Text(id.to_string()),
                SqlArg::Text(format!("Synthetic Show {id}")),
                SqlArg::Text(id.to_string()),
            ],
        )
        .await
        .expect("insert title");
    }

    async fn park(&self, title_id: &str, status: PendingImportStatus, reason: &str) {
        let at = "2026-01-02T00:00:00+00:00".to_string();
        self.unmatched
            .upsert_library_scan_unmatched_item(&LibraryScanUnmatchedItem {
                id: format!("parked-{title_id}"),
                library_id: "library-synthetic".to_string(),
                facet: MediaFacet::Anime,
                status,
                title_id: Some(title_id.to_string()),
                scan_session_id: "session-synthetic".to_string(),
                scan_root: "/library".to_string(),
                item_path: format!("/library/{title_id}/episode.mkv"),
                display_name: "episode.mkv".to_string(),
                query: "episode".to_string(),
                year_hint: None,
                reason_code: reason.to_string(),
                error_message: None,
                search_attempts: Vec::new(),
                size_bytes: None,
                linked_target: None,
                created_at: at.clone(),
                updated_at: at,
            })
            .await
            .expect("park item");
    }

    async fn sign(&self, title_id: &str) {
        self.probes
            .replace_probe_signature(None, &signature(title_id))
            .await
            .expect("store signature");
    }

    async fn signed(&self, title_id: &str) -> bool {
        let stored = self
            .probes
            .get_probe_signature(title_id)
            .await
            .expect("read signature");
        if let Some(stored) = &stored {
            assert_eq!(stored.probe_signature_value.as_deref(), Some("value"));
        }
        stored.is_some()
    }

    async fn sign_all(&self) {
        for id in TITLES {
            self.sign(id).await;
        }
    }

    /// Only the title waiting for an episode is read from disk again.
    async fn expect_retry(&self, step: &str) {
        for id in TITLES {
            assert_eq!(self.signed(id).await, id != WAITING, "{step}: {id}");
        }
        self.sign_all().await;
    }

    async fn expect_nothing(&self, step: &str) {
        for id in TITLES {
            assert!(self.signed(id).await, "{step}: {id}");
        }
    }

    async fn apply(&self, writes: Vec<EpisodeWrite>) {
        for result in self.shows.apply_episode_writes(writes).await {
            result.expect("episode write");
        }
    }

    async fn update_every(&self, number: u32, update: EpisodeUpdate) {
        self.apply(
            TITLES
                .iter()
                .map(|title| EpisodeWrite::Update {
                    episode_id: episode_id(title, number),
                    update: update.clone(),
                })
                .collect(),
        )
        .await;
    }

    /// Serve `bridge` to every title; each store must say whether it `rewrote`
    /// the row.
    async fn bridge_every(&self, bridge: Option<&AnimeNumberingBridge>, rewrote: bool) {
        for id in TITLES {
            assert_eq!(
                self.shows
                    .replace_numbering_bridge_unless(id, bridge, &[])
                    .await
                    .expect("replace bridge"),
                rewrote,
                "{id}: {bridge:?}"
            );
            assert_eq!(
                self.shows
                    .get_anime_numbering_bridge(id)
                    .await
                    .expect("read bridge")
                    .as_ref(),
                bridge
            );
        }
    }

    /// Merge episode 2 of every title into episode 1; each merge must say
    /// whether the row `went`.
    async fn merge_every(&self, went: bool) {
        for id in TITLES {
            let retired = self
                .shows
                .merge_episodes(id, &[merge_of_second(id)])
                .await
                .expect("merge episodes");
            let expected = went.then(|| episode_id(id, 2));
            assert_eq!(retired, Vec::from_iter(expected), "{id}");
        }
    }

    async fn hydrate_every(&self, content_status: &str) {
        for id in TITLES {
            self.titles
                .update_title_hydrated_metadata(
                    id,
                    TitleMetadataUpdate {
                        overview: Some(format!("Synthetic overview, {content_status}")),
                        content_status: Some(content_status.to_string()),
                        metadata_fetched_at: Some("2026-01-03T00:00:00Z".to_string()),
                        ..Default::default()
                    },
                )
                .await
                .expect("hydrate title");
        }
    }

    async fn tag_every(&self, tags: &[&str]) {
        for id in TITLES {
            self.titles
                .update_metadata(
                    id,
                    None,
                    None,
                    Some(tags.iter().map(ToString::to_string).collect()),
                    None,
                )
                .await
                .expect("tag title");
        }
    }

    async fn lay_out_every(&self, episode_number: i32, season_name: &str) {
        for id in TITLES {
            self.shows
                .apply_episode_layouts(
                    id,
                    "community",
                    &[],
                    &[],
                    &[EpisodeLayoutWrite {
                        episode_id: episode_id(id, 1),
                        layout: Some(EpisodeLayout {
                            season_number: 2,
                            episode_number,
                            season_name: Some(season_name.to_string()),
                        }),
                        entry_key: None,
                    }],
                )
                .await
                .expect("lay out episode");
        }
    }
}

fn signature(title_id: &str) -> LibraryProbeSignature {
    let at = Utc.with_ymd_and_hms(2026, 1, 2, 0, 0, 0).unwrap();
    LibraryProbeSignature {
        title_id: title_id.to_string(),
        path: format!("/library/{title_id}"),
        probe_signature_scheme: Some("scheme".to_string()),
        probe_signature_value: Some("value".to_string()),
        last_probed_at: Some(at),
        last_changed_at: Some(at),
    }
}

fn expect_episode_not_found(result: AppResult<()>) {
    assert_eq!(
        result.expect_err("nothing was removed").reason(),
        Some(crate::error_reasons::MEDIA_EPISODE_NOT_FOUND)
    );
}

fn episode_id(title_id: &str, number: u32) -> String {
    format!("{title_id}-e{number}")
}

fn merge_of_second(title_id: &str) -> EpisodeMerge {
    EpisodeMerge {
        from: episode_id(title_id, 2),
        into: episode_id(title_id, 1),
    }
}

fn episode(title_id: &str, number: u32) -> Episode {
    Episode {
        id: episode_id(title_id, number),
        title_id: title_id.to_string(),
        collection_id: None,
        episode_type: EpisodeType::Standard,
        episode_number: Some(number.to_string()),
        season_number: Some("1".to_string()),
        episode_label: None,
        title: None,
        air_date: None,
        duration_seconds: None,
        has_multi_audio: false,
        has_subtitle: false,
        is_filler: false,
        is_recap: false,
        absolute_number: None,
        contiguous_absolute_number: None,
        overview: None,
        tvdb_id: None,
        tmdb_id: None,
        image_url: None,
        monitored: true,
        created_at: Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap(),
        layout: None,
    }
}

fn bridge(name: &str) -> AnimeNumberingBridge {
    AnimeNumberingBridge {
        generated_on: "2026-01-01".to_string(),
        seasons: vec![AnimeCommunitySeason {
            season_number: None,
            display_title: None,
            index: 1,
            anidb_id: None,
            anilist_id: None,
            mal_id: None,
            titles: vec![name.to_string()],
            ranges: Vec::new(),
            absolute_start: Some(1),
            contiguous_absolute_start: None,
            episode_count: Some(12),
        }],
        ..Default::default()
    }
}

async fn numbering_writes_retry_only_the_waiting_title(datastore: StoreDatastore) {
    let catalog = Catalog::new(datastore).await;
    catalog.sign_all().await;

    for id in TITLES {
        catalog
            .shows
            .create_episode(episode(id, 1))
            .await
            .expect("create episode");
    }
    catalog.expect_retry("an episode is created").await;

    catalog
        .apply(
            TITLES
                .iter()
                .map(|id| EpisodeWrite::Create(episode(id, 2)))
                .collect(),
        )
        .await;
    catalog.expect_retry("a batch creates an episode").await;

    // A hydration that serves the same numbers rewrites every episode.
    let served = EpisodeUpdate {
        season_number: Some("1".to_string()),
        episode_number: Some("2".to_string()),
        absolute_number: Some(None),
        contiguous_absolute_number: Some(None),
        air_date: Some(None),
        title: Some(Some("Synthetic Title".to_string())),
        overview: Some(Some("Synthetic overview".to_string())),
        monitored: Some(false),
        ..Default::default()
    };
    catalog.update_every(2, served.clone()).await;
    catalog.expect_nothing("the same numbers are served").await;

    for (step, update) in [
        (
            "an absolute number arrives",
            EpisodeUpdate {
                absolute_number: Some(Some("14".to_string())),
                ..served.clone()
            },
        ),
        (
            "a contiguous absolute number arrives",
            EpisodeUpdate {
                contiguous_absolute_number: Some(Some(14)),
                ..EpisodeUpdate::default()
            },
        ),
        (
            "the season changes",
            EpisodeUpdate {
                season_number: Some("2".to_string()),
                ..EpisodeUpdate::default()
            },
        ),
        (
            "the episode number changes",
            EpisodeUpdate {
                episode_number: Some("3".to_string()),
                ..EpisodeUpdate::default()
            },
        ),
        (
            "the air date changes",
            EpisodeUpdate {
                air_date: Some(Some("2026-02-01".to_string())),
                ..EpisodeUpdate::default()
            },
        ),
    ] {
        catalog.update_every(2, update.clone()).await;
        catalog.expect_retry(step).await;
        catalog.update_every(2, update).await;
        catalog.expect_nothing(step).await;
    }
    for id in TITLES {
        catalog
            .shows
            .update_episode(
                &episode_id(id, 2),
                EpisodeUpdate {
                    episode_number: Some("4".to_string()),
                    ..EpisodeUpdate::default()
                },
            )
            .await
            .expect("edit episode");
    }
    catalog.expect_retry("an operator edits a number").await;

    let stored = bridge("Synthetic Cour");
    catalog.bridge_every(Some(&stored), true).await;
    catalog.expect_retry("a bridge arrives").await;
    catalog.bridge_every(Some(&stored), false).await;
    catalog.expect_nothing("the same bridge is served").await;
    for order in [Some("alternate".to_string()), None] {
        let corroborated = AnimeNumberingBridge {
            corroborating_order: order,
            ..stored.clone()
        };
        catalog.bridge_every(Some(&corroborated), true).await;
        catalog
            .expect_nothing("only the corroborating order changes")
            .await;
    }
    let mut described = stored.clone();
    described.seasons[0].anidb_id = Some(1);
    described.seasons[0].anilist_id = Some(2);
    described.seasons[0].mal_id = Some(3);
    described.seasons[0].display_title = Some("Synthetic Display Name".to_string());
    catalog.bridge_every(Some(&described), true).await;
    catalog
        .expect_nothing("only what describes the entry changes")
        .await;
    let mut moved = described.clone();
    moved.seasons[0].absolute_start = Some(13);
    catalog.bridge_every(Some(&moved), true).await;
    catalog.expect_retry("the bridge starts elsewhere").await;
    moved.seasons[0].ranges = vec![AnimeCommunitySeasonRange {
        community_episode_start: 1,
        community_episode_end: Some(12),
        tvdb_season: 1,
        tvdb_episode_start: 13,
        tvdb_episode_end: Some(24),
    }];
    catalog.bridge_every(Some(&moved), true).await;
    catalog.expect_retry("the bridge maps a range").await;
    moved.source = NumberingBridgeSource::TmdbRelease;
    catalog.bridge_every(Some(&moved), true).await;
    catalog
        .expect_retry("the bridge comes from another source")
        .await;
    catalog.bridge_every(None, true).await;
    catalog.expect_retry("the bridge is removed").await;
    catalog.bridge_every(None, false).await;
    catalog.expect_nothing("there is no bridge to remove").await;

    catalog.hydrate_every("Continuing").await;
    catalog
        .expect_nothing("a status that still expects episodes")
        .await;
    catalog.hydrate_every("Ended").await;
    catalog.expect_retry("the title ends").await;
    catalog.hydrate_every("Ended").await;
    catalog.expect_nothing("the title is served again").await;
    catalog.hydrate_every("finished").await;
    catalog
        .expect_nothing("another word for an ended title")
        .await;

    catalog.tag_every(&["scryer:release-numbering:dvd"]).await;
    catalog.expect_retry("the release numbering changes").await;
    catalog
        .tag_every(&["scryer:release-numbering:dvd", "scryer:filler-policy:skip"])
        .await;
    catalog.expect_nothing("another setting changes").await;
    catalog
        .tag_every(&[
            "scryer:release-numbering:dvd",
            "scryer:library-numbering:community",
        ])
        .await;
    catalog.expect_retry("the library numbering changes").await;

    catalog.lay_out_every(1, "Synthetic Cour").await;
    catalog.expect_retry("an episode is laid out").await;
    catalog.lay_out_every(1, "Synthetic Cour Two").await;
    catalog.expect_nothing("only the season name changes").await;

    for id in TITLES {
        catalog
            .shows
            .delete_episode(&episode_id(id, 2))
            .await
            .expect("delete episode");
    }
    catalog.expect_retry("an episode is removed").await;
    for id in TITLES {
        expect_episode_not_found(catalog.shows.delete_episode(&episode_id(id, 2)).await);
    }
    catalog
        .expect_nothing("there is no episode to remove")
        .await;
}

/// Folding a doubled episode into the one that stays frees the number the old
/// row claimed. A merge that finds nothing left to fold changes nothing.
async fn a_merge_retries_only_the_waiting_title(datastore: StoreDatastore) {
    let catalog = Catalog::new(datastore).await;
    for id in TITLES {
        for number in [1, 2] {
            catalog
                .shows
                .create_episode(episode(id, number))
                .await
                .expect("create episode");
        }
    }
    catalog.sign_all().await;
    catalog.merge_every(true).await;
    catalog.expect_retry("merge").await;
    catalog.merge_every(false).await;
    catalog.expect_nothing("merge again").await;
}

#[tokio::test]
async fn sqlite_a_merge_retries_only_the_waiting_title() {
    a_merge_retries_only_the_waiting_title(sqlite_datastore().await).await;
}

#[tokio::test]
async fn postgres_a_merge_retries_only_the_waiting_title() {
    let Some(schema) = postgres_schema().await else {
        return;
    };
    a_merge_retries_only_the_waiting_title(schema.datastore()).await;
    schema.drop_schema().await;
}

#[tokio::test]
async fn sqlite_numbering_writes_retry_only_the_waiting_title() {
    numbering_writes_retry_only_the_waiting_title(sqlite_datastore().await).await;
}

#[tokio::test]
async fn a_batch_past_the_bind_limit_retries_every_waiting_title() {
    let catalog = Catalog::new(sqlite_datastore().await).await;
    let ids = (0..7)
        .map(|index| format!("retry-many-{index}"))
        .collect::<Vec<_>>();
    for id in &ids {
        catalog.insert_title(id).await;
        catalog
            .park(
                id,
                PendingImportStatus::Pending,
                ImportErrorCode::EpisodeLookupFailed.as_str(),
            )
            .await;
        catalog.sign(id).await;
    }
    catalog.sign(QUIET).await;

    let _limit = lower_max_binds_for_tests(3);
    let mut renumbered = ids
        .iter()
        .cloned()
        .collect::<std::collections::BTreeSet<_>>();
    renumbered.insert(QUIET.to_string());
    SqlRuntime::run_in_transaction(&catalog.datastore, "episode_lookup_retry_test", move |tx| {
        let renumbered = renumbered.clone();
        Box::pin(async move { super::retry_parked_episodes_tx(tx, renumbered).await })
    })
    .await
    .expect("forget signatures");

    let mut signed = HashMap::new();
    for id in &ids {
        signed.insert(id.clone(), catalog.signed(id).await);
    }
    assert!(signed.values().all(|signed| !signed), "{signed:?}");
    assert!(catalog.signed(QUIET).await);
}

const PARKED_BY_TITLE_INDEX: &str = "idx_library_scan_unmatched_items_title_id";

fn planned_statements(postgres: bool) -> [(String, Vec<SqlArg>); 2] {
    let title = || SqlArg::Text(WAITING.to_string());
    [
        (forget_probes_sql(1), vec![title(), parked_reason()]),
        (
            numbering_before_write_sql(postgres),
            vec![title(), parked_reason()],
        ),
    ]
}

#[tokio::test]
async fn sqlite_reads_parked_items_through_the_title_index() {
    let datastore = sqlite_datastore().await;
    for (sql, args) in planned_statements(false) {
        let plan = SqlRuntime::fetch_all(
            datastore.read_exec(),
            &format!("EXPLAIN QUERY PLAN {sql}"),
            &args,
        )
        .await
        .expect("explain")
        .iter()
        .map(|row| row.text("detail").expect("detail"))
        .collect::<Vec<_>>();
        assert!(
            plan.iter()
                .any(|line| line.contains(PARKED_BY_TITLE_INDEX) && line.contains("title_id=?")),
            "{plan:?}"
        );
        assert!(!plan.iter().any(|line| line.contains("SCAN")), "{plan:?}");
    }
}

/// A schema of its own in the test database, holding a fresh install.
struct PostgresSchema {
    admin: sqlx::PgPool,
    name: String,
    pool: sqlx::PgPool,
}

async fn postgres_schema() -> Option<PostgresSchema> {
    let Ok(url) = std::env::var("SCRYER_TEST_POSTGRES_URL") else {
        eprintln!("skipped: SCRYER_TEST_POSTGRES_URL must name an isolated test database");
        return None;
    };
    let admin = sqlx::PgPool::connect(&url).await.unwrap();
    let schema = format!("episode_lookup_retry_{}", uuid::Uuid::new_v4().simple());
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
    scryer_infrastructure_datastore::ps_migrations::postgres::run_ps_migrations(
        &pool,
        scryer_infrastructure_datastore::MigrationMode::Apply,
    )
    .await
    .unwrap();
    Some(PostgresSchema {
        admin,
        name: schema,
        pool,
    })
}

impl PostgresSchema {
    fn datastore(&self) -> StoreDatastore {
        StoreDatastore::Postgres {
            pool: self.pool.clone(),
        }
    }

    async fn drop_schema(self) {
        self.pool.close().await;
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "DROP SCHEMA {} CASCADE",
            self.name
        )))
        .execute(&self.admin)
        .await
        .unwrap();
    }
}

/// Only a failure bound: a correct run never comes near it.
const RACE_BOUND: std::time::Duration = std::time::Duration::from_secs(120);

/// The transaction a race test holds open, and the backend it runs on.
async fn postgres_gate(pool: &sqlx::PgPool) -> (sqlx::Transaction<'static, sqlx::Postgres>, i32) {
    let mut gate = pool.begin().await.unwrap();
    let pid = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *gate)
        .await
        .unwrap();
    (gate, pid)
}

/// Wait until a backend outside `holders` waits for a lock one of them holds
/// or is queued for, and name it.
async fn postgres_waiter(pool: &sqlx::PgPool, holders: &[i32]) -> i32 {
    tokio::time::timeout(RACE_BOUND, async {
        loop {
            let waiter: Option<i32> = sqlx::query_scalar(
                "SELECT pid FROM pg_stat_activity
                  WHERE pg_blocking_pids(pid) && $1 AND pid <> ALL ($1) LIMIT 1",
            )
            .bind(holders)
            .fetch_optional(pool)
            .await
            .unwrap();
            if let Some(waiter) = waiter {
                return waiter;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("a write waits for the open transaction")
}

async fn settled<T>(write: tokio::task::JoinHandle<T>) -> T {
    tokio::time::timeout(RACE_BOUND, write)
        .await
        .expect("the write ends")
        .expect("the write does not panic")
}

/// Two removals of one episode: the one that waits for the other removes
/// nothing, so it reports the episode missing and leaves alone the signature
/// a refresh has recorded since.
#[tokio::test]
async fn postgres_a_removal_that_lost_the_race_retries_nothing() {
    let Some(schema) = postgres_schema().await else {
        return;
    };
    let catalog = Catalog::new(schema.datastore()).await;
    catalog
        .shows
        .create_episode(episode(WAITING, 1))
        .await
        .expect("create episode");
    catalog.sign(WAITING).await;

    let (mut winner, winner_pid) = postgres_gate(&schema.pool).await;
    let removed = sqlx::query("DELETE FROM episodes WHERE id = $1")
        .bind(episode_id(WAITING, 1))
        .execute(&mut *winner)
        .await
        .unwrap();
    assert_eq!(removed.rows_affected(), 1);

    let shows = catalog.shows.clone();
    let loser = tokio::spawn(async move { shows.delete_episode(&episode_id(WAITING, 1)).await });
    postgres_waiter(&schema.pool, &[winner_pid]).await;
    winner.commit().await.unwrap();

    expect_episode_not_found(settled(loser).await);
    assert!(catalog.signed(WAITING).await);
    schema.drop_schema().await;
}

/// Removing a bridge that is not there locks no bridge row, so another
/// transaction can store one before the removal reaches the table. The bridge
/// that was removed after all was translating, and its title is read again.
#[tokio::test]
async fn postgres_removing_a_bridge_stored_meanwhile_retries_its_title() {
    let Some(schema) = postgres_schema().await else {
        return;
    };
    let catalog = Catalog::new(schema.datastore()).await;
    catalog.sign(WAITING).await;

    // Holds the title as a bridge write does. The table lock lets the removal
    // read the bridge and stops it at the DELETE, should it get that far.
    let (mut gate, gate_pid) = postgres_gate(&schema.pool).await;
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "SELECT id FROM titles WHERE id = '{WAITING}' FOR NO KEY UPDATE;
         LOCK TABLE title_anime_numbering_bridges IN SHARE MODE"
    )))
    .execute(&mut *gate)
    .await
    .unwrap();

    let shows = catalog.shows.clone();
    let removal = tokio::spawn(async move {
        shows
            .replace_numbering_bridge_unless(WAITING, None, &[])
            .await
    });
    postgres_waiter(&schema.pool, &[gate_pid]).await;
    sqlx::query(
        "INSERT INTO title_anime_numbering_bridges
             (title_id, generated_on, seasons_json, updated_at, source)
         VALUES ($1, '2026-01-01', $2, now(), $3)",
    )
    .bind(WAITING)
    .bind(serde_json::to_string(&bridge("Synthetic Cour").seasons).unwrap())
    .bind(NumberingBridgeSource::default().as_str())
    .execute(&mut *gate)
    .await
    .unwrap();
    gate.commit().await.unwrap();

    assert!(settled(removal).await.expect("remove bridge"));
    assert_eq!(
        catalog
            .shows
            .get_anime_numbering_bridge(WAITING)
            .await
            .expect("read bridge"),
        None
    );
    assert!(!catalog.signed(WAITING).await);
    schema.drop_schema().await;
}

/// A title edit and a bridge write both restate the search projection and drop
/// the signature. Whichever comes second waits at the title, holding neither.
#[tokio::test]
async fn postgres_a_title_edit_and_a_bridge_write_do_not_deadlock() {
    let Some(schema) = postgres_schema().await else {
        return;
    };
    let catalog = Catalog::new(schema.datastore()).await;
    catalog
        .shows
        .replace_numbering_bridge_unless(WAITING, Some(&bridge("Synthetic Cour")), &[])
        .await
        .expect("store bridge");
    catalog.sign(WAITING).await;

    let (mut gate, gate_pid) = postgres_gate(&schema.pool).await;
    sqlx::query("SELECT id FROM titles WHERE id = $1 FOR NO KEY UPDATE")
        .bind(WAITING)
        .execute(&mut *gate)
        .await
        .unwrap();

    let titles = catalog.titles.clone();
    let edit = tokio::spawn(async move {
        titles
            .update_metadata(
                WAITING,
                Some("Synthetic Renamed Show".to_string()),
                None,
                Some(vec!["scryer:release-numbering:dvd".to_string()]),
                None,
            )
            .await
    });
    let edit_pid = postgres_waiter(&schema.pool, &[gate_pid]).await;

    let mut next = bridge("Synthetic Other Cour");
    next.seasons[0].absolute_start = Some(13);
    let (shows, stored) = (catalog.shows.clone(), next.clone());
    let write = tokio::spawn(async move {
        shows
            .replace_numbering_bridge_unless(WAITING, Some(&stored), &[])
            .await
    });
    postgres_waiter(&schema.pool, &[gate_pid, edit_pid]).await;
    gate.commit().await.unwrap();

    let (edited, rewrote) = (settled(edit).await, settled(write).await);
    assert_eq!(edited.expect("edit title").name, "Synthetic Renamed Show");
    assert!(rewrote.expect("write bridge"));
    assert_eq!(
        catalog
            .shows
            .get_anime_numbering_bridge(WAITING)
            .await
            .expect("read bridge"),
        Some(next)
    );
    assert!(!catalog.signed(WAITING).await);
    schema.drop_schema().await;
}

/// A layout and an episode edit both write the episode before they drop the
/// signature, so a layout waiting for one episode does not hold up the edit of
/// another it is still to write.
#[tokio::test]
async fn postgres_a_layout_and_an_episode_edit_do_not_deadlock() {
    let Some(schema) = postgres_schema().await else {
        return;
    };
    let catalog = Catalog::new(schema.datastore()).await;
    for number in [1, 2] {
        catalog
            .shows
            .create_episode(episode(WAITING, number))
            .await
            .expect("create episode");
    }
    catalog.sign(WAITING).await;

    let (mut gate, gate_pid) = postgres_gate(&schema.pool).await;
    sqlx::query("SELECT id FROM episodes WHERE id = $1 FOR UPDATE")
        .bind(episode_id(WAITING, 1))
        .execute(&mut *gate)
        .await
        .unwrap();

    let shows = catalog.shows.clone();
    let layout = tokio::spawn(async move {
        let layouts = [1, 2].map(|number| EpisodeLayoutWrite {
            episode_id: episode_id(WAITING, number),
            layout: Some(EpisodeLayout {
                season_number: 2,
                episode_number: i32::try_from(number).unwrap(),
                season_name: None,
            }),
            entry_key: None,
        });
        shows
            .apply_episode_layouts(WAITING, "community", &[], &[], &layouts)
            .await
    });
    let layout_pid = postgres_waiter(&schema.pool, &[gate_pid]).await;

    let shows = catalog.shows.clone();
    let mut edit = tokio::spawn(async move {
        // Not a batch: that one is replayed after a deadlock, which hides it.
        shows
            .update_episode(
                &episode_id(WAITING, 2),
                EpisodeUpdate {
                    absolute_number: Some(Some("14".to_string())),
                    ..Default::default()
                },
            )
            .await
    });
    let holders = [gate_pid, layout_pid];
    let ahead = tokio::select! {
        edited = &mut edit => Some(edited.expect("the edit does not panic")),
        _ = postgres_waiter(&schema.pool, &holders) => None,
    };
    gate.commit().await.unwrap();

    let edited = match ahead {
        Some(edited) => edited,
        None => settled(edit).await,
    };
    settled(layout).await.expect("lay out episodes");
    edited.expect("edit episode");
    assert!(!catalog.signed(WAITING).await);
    schema.drop_schema().await;
}

/// Leaving Community clears the episodes' layout and rewrites the title. It
/// takes the title first: while it waits for it, its episodes are free.
#[tokio::test]
async fn postgres_a_numbering_change_takes_the_title_before_its_episodes() {
    let Some(schema) = postgres_schema().await else {
        return;
    };
    let catalog = Catalog::new(schema.datastore()).await;
    for id in TITLES {
        catalog
            .shows
            .create_episode(episode(id, 1))
            .await
            .expect("create episode");
    }
    catalog
        .tag_every(&["scryer:library-numbering:community"])
        .await;
    catalog.lay_out_every(1, "Synthetic Cour").await;

    let (mut gate, gate_pid) = postgres_gate(&schema.pool).await;
    sqlx::query("SELECT id FROM titles WHERE id = $1 FOR NO KEY UPDATE")
        .bind(WAITING)
        .execute(&mut *gate)
        .await
        .unwrap();
    let titles = catalog.titles.clone();
    let change = tokio::spawn(async move {
        titles
            .update_metadata(WAITING, None, None, Some(Vec::new()), None)
            .await
    });
    postgres_waiter(&schema.pool, &[gate_pid]).await;
    sqlx::query("SELECT id FROM episodes WHERE id = $1 FOR UPDATE NOWAIT")
        .bind(episode_id(WAITING, 1))
        .execute(&mut *gate)
        .await
        .expect("the waiting change holds no episode");
    gate.commit().await.unwrap();

    settled(change).await.expect("change numbering");
    let laid_out: Option<i32> =
        sqlx::query_scalar("SELECT layout_season_number FROM episodes WHERE id = $1")
            .bind(episode_id(WAITING, 1))
            .fetch_one(&schema.pool)
            .await
            .unwrap();
    assert_eq!(laid_out, None);
    schema.drop_schema().await;
}

#[tokio::test]
async fn postgres_numbering_writes_retry_only_the_waiting_title() {
    let Some(schema) = postgres_schema().await else {
        return;
    };
    let pool = schema.pool.clone();
    let datastore = schema.datastore();
    numbering_writes_retry_only_the_waiting_title(datastore.clone()).await;

    // Enough parked rows for the planner to prefer an index over a scan.
    sqlx::raw_sql(
        "INSERT INTO library_scan_unmatched_items
             (id, library_id, facet, status, title_id, scan_session_id, scan_root, item_path,
              display_name, query, reason_code, created_at, updated_at)
         SELECT 'bulk-' || n, 'library-synthetic', (ARRAY['movie', 'series', 'anime'])[1 + n % 3],
                'pending', 'bulk-title-' || (n % 5000), 'session-synthetic', '/library',
                '/library/bulk/' || n, 'bulk', 'bulk',
                'episode_lookup_failed', now(), now()
           FROM generate_series(1, 20000) AS n;
         ANALYZE library_scan_unmatched_items;
         ANALYZE library_probe_signatures;
         ANALYZE titles;",
    )
    .execute(&pool)
    .await
    .unwrap();
    for (sql, args) in planned_statements(true) {
        let plan = SqlRuntime::fetch_all(datastore.read_exec(), &format!("EXPLAIN {sql}"), &args)
            .await
            .unwrap()
            .iter()
            .map(|row| row.text("QUERY PLAN").unwrap())
            .collect::<Vec<_>>();
        // Two indexes can seek the title; which one is cheaper is the
        // planner's to say.
        assert!(
            plan.windows(2).any(|lines| {
                lines[0].contains("idx_library_scan_unmatched_items_")
                    && lines[1].contains("Index Cond: ")
                    && lines[1].contains("title_id = ")
            }),
            "{plan:#?}"
        );
        assert!(
            !plan
                .iter()
                .any(|line| line.contains("Seq Scan on library_scan_unmatched_items")),
            "{plan:#?}"
        );
    }

    schema.drop_schema().await;
}

#[path = "episode_row_lock_tests.rs"]
mod episode_row_locks;
