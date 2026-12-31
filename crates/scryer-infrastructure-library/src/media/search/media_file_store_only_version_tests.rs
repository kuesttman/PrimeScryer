//! The swap of an automated replacement: while the library keeps replaced
//! files it takes only a file that is still the only version, decided in the
//! transaction that swaps the rows. Every rule runs on both databases.

use super::*;

use scryer_application::error_reasons::import::REPLACED_FILE_HAS_KEPT_VERSIONS;
use scryer_application::file_tags::TaggedMediaFileSelection;
use scryer_infrastructure_datastore::{MigrationMode, SqliteServices, postgres::PostgresServices};

const DEFINITION: &str = "synthetic-keep-replaced-files";

/// What the file to replace serves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Serves {
    Film,
    Episodes,
    LinkedFilm,
}

const EVERY_TARGET: [Serves; 3] = [Serves::Film, Serves::Episodes, Serves::LinkedFilm];

/// One title in a library of its own, with a primary file and the row of the
/// transcode that is to replace it.
struct Case {
    datastore: StoreDatastore,
    store: MediaFileStore,
    name: String,
    serves: Serves,
    old: String,
    replacement: String,
}

async fn run(datastore: &StoreDatastore, sql: &str, args: Vec<SqlArg>) {
    SqlRuntime::execute_write(datastore, "only_version_fixture", sql, args)
        .await
        .unwrap_or_else(|error| panic!("fixture statement failed: {error}\n{sql}"));
}

fn text(value: impl Into<String>) -> SqlArg {
    SqlArg::Text(value.into())
}

pub(super) async fn define_the_setting(datastore: &StoreDatastore) {
    run(
        datastore,
        "INSERT INTO settings_definitions
             (id, category, scope, key_name, data_type, default_value_json, created_at, updated_at)
         VALUES ({}, 'media', {}, {}, 'boolean', {},
                 '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
        vec![
            text(DEFINITION),
            text(SETTINGS_SCOPE_SYSTEM),
            text(IMPORT_KEEP_REPLACED_FILES_KEY),
            SqlArg::Json(serde_json::json!(false)),
        ],
    )
    .await;
}

pub(super) async fn save_keep_setting(datastore: &StoreDatastore, library_id: &str, keeps: bool) {
    run(
        datastore,
        "INSERT INTO settings_values
             (id, setting_definition_id, scope, scope_id, value_json, source,
              created_at, updated_at)
         VALUES ({}, {}, {}, {}, {}, 'test',
                 '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
        vec![
            text(format!("setting-{library_id}")),
            text(DEFINITION),
            text(SETTINGS_SCOPE_SYSTEM),
            text(library_id),
            SqlArg::Json(serde_json::json!(keeps)),
        ],
    )
    .await;
}

impl Case {
    async fn new(datastore: &StoreDatastore, name: &str, serves: Serves) -> Self {
        let name = format!("{name}-{serves:?}").to_lowercase();
        run(
            datastore,
            "INSERT INTO titles (id, name, name_normalized, facet, monitored, status, tags,
                                 external_ids, created_at, library_id, root_folder_id)
             VALUES ({}, {}, {}, {}, TRUE, 'active', '[]', '[]', '2026-01-01T00:00:00Z', {},
                     'root-synthetic')",
            vec![
                text(&name),
                text(&name),
                text(&name),
                text(if serves == Serves::Film {
                    "movie"
                } else {
                    "series"
                }),
                text(format!("library-{name}")),
            ],
        )
        .await;
        match serves {
            Serves::Film => {}
            Serves::Episodes => {
                for number in 1..=3 {
                    run(
                        datastore,
                        "INSERT INTO episodes (id, title_id, episode_type, episode_number,
                                               season_number, created_at)
                         VALUES ({}, {}, 'standard', {}, '1', '2026-01-01T00:00:00Z')",
                        vec![
                            text(format!("{name}-{number}")),
                            text(&name),
                            text(number.to_string()),
                        ],
                    )
                    .await;
                }
            }
            Serves::LinkedFilm => {
                run(
                    datastore,
                    "INSERT INTO movie_entities (id, title, created_at, updated_at)
                     VALUES ({}, 'Synthetic Interlude', '2026-01-01T00:00:00Z',
                             '2026-01-01T00:00:00Z')",
                    vec![text(format!("{name}-film"))],
                )
                .await;
                run(
                    datastore,
                    "INSERT INTO series_movie_links
                         (id, series_title_id, movie_entity_id, created_at, updated_at)
                     VALUES ({}, {}, {}, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
                    vec![
                        text(format!("{name}-link")),
                        text(&name),
                        text(format!("{name}-film")),
                    ],
                )
                .await;
            }
        }
        let mut case = Self {
            datastore: datastore.clone(),
            store: MediaFileStore::new(datastore.clone()),
            name,
            serves,
            old: String::new(),
            replacement: String::new(),
        };
        let main = ProfileSlot::main();
        case.old = case
            .add("old", MediaFileRole::Primary, &main, &[1, 2])
            .await;
        if serves == Serves::Episodes {
            case.store
                .set_primary_media_file_for_episodes(
                    &case.name,
                    &[case.episode(1), case.episode(2)],
                    &case.old,
                )
                .await
                .expect("the old file is primary for its episodes");
        }
        case.replacement = case
            .add("staged", MediaFileRole::Additional, &main, &[1, 2])
            .await;
        case
    }

    fn episode(&self, number: u32) -> String {
        format!("{}-{number}", self.name)
    }

    fn path(&self, file: &str) -> String {
        format!("/synthetic/{}/{file}.mkv", self.name)
    }

    /// A file that serves what the case's title has: its film, its linked
    /// film, or `episodes`.
    async fn add(
        &self,
        file: &str,
        role: MediaFileRole,
        profile_slot: &ProfileSlot,
        episodes: &[u32],
    ) -> String {
        let id = self
            .store
            .insert_media_file(&InsertMediaFileInput {
                title_id: self.name.clone(),
                file_path: self.path(file),
                size_bytes: 1_000,
                role,
                profile_slot: profile_slot.clone(),
                ..Default::default()
            })
            .await
            .expect("media file should insert");
        match self.serves {
            Serves::Film => {}
            Serves::Episodes => {
                for number in episodes {
                    self.store
                        .link_file_to_episode(&id, &self.episode(*number))
                        .await
                        .expect("file should link");
                }
            }
            Serves::LinkedFilm => {
                run(
                    &self.datastore,
                    "INSERT INTO file_series_movie_link_map (file_id, series_movie_link_id)
                     VALUES ({}, {})",
                    vec![text(&id), text(format!("{}-link", self.name))],
                )
                .await;
            }
        }
        id
    }

    async fn library_keeps_replaced_files(&self, keeps: bool) {
        save_keep_setting(&self.datastore, &format!("library-{}", self.name), keeps).await;
    }

    async fn ensure(&self) -> AppResult<()> {
        self.store
            .ensure_only_version_for_upgrade(&self.old, &self.replacement)
            .await
    }

    async fn swap(&self) -> AppResult<()> {
        self.store
            .replace_only_version_for_upgrade(
                &self.old,
                &self.replacement,
                &self.path("placed"),
                &[],
                false,
            )
            .await
    }

    /// Every file of the title with its path, its role and its episodes'
    /// roles.
    async fn rows(&self) -> Vec<(String, String, String, String, String)> {
        SqlRuntime::fetch_all(
            self.datastore.read_exec(),
            "SELECT mf.id, mf.file_path, mf.role,
                    COALESCE(fem.episode_id, '') AS episode_id,
                    COALESCE(fem.role, '') AS episode_role
               FROM media_files mf
               LEFT JOIN file_episode_map fem ON fem.file_id = mf.id
              WHERE mf.title_id = {}
              ORDER BY mf.id, fem.episode_id",
            &[text(&self.name)],
        )
        .await
        .expect("rows should load")
        .iter()
        .map(|row| {
            (
                row.text("id").unwrap(),
                row.text("file_path").unwrap(),
                row.text("role").unwrap(),
                row.text("episode_id").unwrap(),
                row.text("episode_role").unwrap(),
            )
        })
        .collect()
    }

    /// Both the question and the swap are refused, and no row changed.
    async fn assert_refused(&self, situation: &str) {
        let case = format!("{situation}, {:?}", self.serves);
        let before = self.rows().await;
        for (step, answer) in [("ensure", self.ensure().await), ("swap", self.swap().await)] {
            assert_eq!(
                answer.expect_err(&case).validation_reason(),
                Some(REPLACED_FILE_HAS_KEPT_VERSIONS),
                "{case}, {step}"
            );
        }
        assert_eq!(self.rows().await, before, "{case}");
    }

    /// The replacement takes the old file's place and roles.
    async fn assert_swapped(&self, situation: &str) {
        let case = format!("{situation}, {:?}", self.serves);
        self.ensure()
            .await
            .unwrap_or_else(|error| panic!("{case}: {error}"));
        self.swap()
            .await
            .unwrap_or_else(|error| panic!("{case}: {error}"));
        let rows = self.rows().await;
        assert!(rows.iter().all(|row| row.0 != self.old), "{case}: {rows:?}");
        let placed: Vec<_> = rows
            .iter()
            .filter(|row| row.0 == self.replacement)
            .collect();
        assert!(!placed.is_empty(), "{case}: {rows:?}");
        for row in placed {
            assert_eq!(row.1, self.path("placed"), "{case}");
            assert_eq!(row.2, "primary", "{case}");
            if self.serves == Serves::Episodes {
                assert_eq!(row.4, "primary", "{case}");
            }
        }
    }
}

async fn an_automated_swap_takes_only_the_only_version(datastore: StoreDatastore) {
    define_the_setting(&datastore).await;
    let main = ProfileSlot::main();
    let added = ProfileSlot::parse_added("q00000000000000a1").expect("generated form");
    for serves in EVERY_TARGET {
        let case = Case::new(&datastore, "alone", serves).await;
        case.library_keeps_replaced_files(true).await;
        case.assert_swapped("the only version").await;

        // An upgrade that ended first kept the old file as an additional one.
        let case = Case::new(&datastore, "upgraded", serves).await;
        case.library_keeps_replaced_files(true).await;
        let upgrade = case
            .add("upgrade", MediaFileRole::Additional, &main, &[1, 2])
            .await;
        case.store
            .keep_replaced_media_file_for_upgrade(&case.old, &upgrade, &[], false)
            .await
            .expect("the upgrade keeps the old file");
        case.assert_refused("no longer primary").await;

        let case = Case::new(&datastore, "accompanied", serves).await;
        case.library_keeps_replaced_files(true).await;
        case.add("version", MediaFileRole::Additional, &main, &[2])
            .await;
        case.assert_refused("primary with another version").await;

        let case = Case::new(&datastore, "keep-disabled-before-swap", serves).await;
        case.library_keeps_replaced_files(true).await;
        run(
            &datastore,
            "UPDATE settings_values SET value_json = {} WHERE scope_id = {}",
            vec![
                SqlArg::Json(serde_json::json!(false)),
                text(format!("library-{}", case.name)),
            ],
        )
        .await;
        let before = case.rows().await;
        let refusal = case
            .store
            .keep_replaced_media_file_for_upgrade(&case.old, &case.replacement, &[], false)
            .await
            .expect_err("disabled retention refuses a kept upgrade");
        assert_eq!(
            refusal.validation_reason(),
            Some(scryer_application::error_reasons::import::UPGRADE_PREPARATION_FAILED)
        );
        assert_eq!(
            case.rows().await,
            before,
            "both roles and paths stay intact"
        );

        // A file of another quality profile is not a version of this one.
        let case = Case::new(&datastore, "other-profile", serves).await;
        case.library_keeps_replaced_files(true).await;
        case.add("other", MediaFileRole::Additional, &added, &[1, 2])
            .await;
        case.assert_swapped("another quality profile's file").await;

        // Without the setting, saved or not, nothing is asked.
        for (name, saved) in [("setting-off", true), ("setting-absent", false)] {
            let case = Case::new(&datastore, name, serves).await;
            if saved {
                case.library_keeps_replaced_files(false).await;
            }
            case.add("version", MediaFileRole::Additional, &main, &[1])
                .await;
            case.assert_swapped(name).await;
        }

        // What a person asks for goes through the swap with no condition.
        let case = Case::new(&datastore, "by-hand", serves).await;
        case.library_keeps_replaced_files(true).await;
        case.add("version", MediaFileRole::Additional, &main, &[1])
            .await;
        case.store
            .replace_media_file_for_upgrade(&case.old, &case.replacement, &case.path("placed"), &[])
            .await
            .expect("the unconditional swap is as it was");
    }

    // An upgrade of one of two episodes leaves the file primary for the
    // other and on its row; it is still an additional version of the first.
    let case = Case::new(&datastore, "half-upgraded", Serves::Episodes).await;
    case.library_keeps_replaced_files(true).await;
    let upgrade = case
        .add("upgrade", MediaFileRole::Additional, &main, &[1])
        .await;
    case.store
        .keep_replaced_media_file_for_upgrade(&case.old, &upgrade, &[], false)
        .await
        .expect("the upgrade takes one episode");
    case.assert_refused("primary for one episode of two").await;

    // An additional file of an episode the old file does not serve.
    let case = Case::new(&datastore, "other-episode", Serves::Episodes).await;
    case.library_keeps_replaced_files(true).await;
    case.add("other", MediaFileRole::Additional, &main, &[3])
        .await;
    case.assert_swapped("another episode's file").await;
}

#[tokio::test]
async fn an_automated_swap_takes_only_the_only_version_on_sqlite() {
    let services = SqliteServices::new(":memory:")
        .await
        .expect("db should initialize");
    an_automated_swap_takes_only_the_only_version(services.datastore()).await;
}

/// A database of its own on the test server, dropped by [`Self::finish`].
struct PostgresDatabase {
    admin: sqlx::PgPool,
    name: String,
    services: PostgresServices,
}

impl PostgresDatabase {
    /// `None`, and the test is skipped, without `SCRYER_TEST_POSTGRES_URL`.
    async fn create() -> Option<Self> {
        let Some(admin_url) = std::env::var("SCRYER_TEST_POSTGRES_URL")
            .ok()
            .filter(|url| !url.trim().is_empty())
        else {
            eprintln!("skipping PostgreSQL swap test without SCRYER_TEST_POSTGRES_URL");
            return None;
        };
        let name = format!("scryer_only_version_{}", uuid::Uuid::new_v4().simple());
        let admin = sqlx::PgPool::connect(&admin_url)
            .await
            .expect("postgres admin");
        sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}")))
            .execute(&admin)
            .await
            .expect("create test database");
        let mut url = url::Url::parse(&admin_url).expect("postgres url");
        url.set_path(&format!("/{name}"));
        let services = PostgresServices::new_with_mode(url.as_str(), MigrationMode::Apply)
            .await
            .expect("postgres services");
        Some(Self {
            admin,
            name,
            services,
        })
    }

    async fn finish(self) {
        drop(self.services);
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "DROP DATABASE {} WITH (FORCE)",
            self.name
        )))
        .execute(&self.admin)
        .await
        .expect("drop test database");
    }
}

#[tokio::test]
async fn an_automated_swap_takes_only_the_only_version_on_postgres() {
    let Some(database) = PostgresDatabase::create().await else {
        return;
    };
    an_automated_swap_takes_only_the_only_version(database.services.datastore()).await;
    database.finish().await;
}

/// PostgreSQL has concurrent writers. An upgrade whose transaction has already
/// written the roles, in a library whose setting that same transaction turned
/// on, is waited for: the swap is refused by what it committed.
#[tokio::test]
async fn an_automated_swap_waits_for_an_upgrade_in_progress_on_postgres() {
    let Some(database) = PostgresDatabase::create().await else {
        return;
    };
    let datastore = database.services.datastore();
    define_the_setting(&datastore).await;
    let StoreDatastore::Postgres { pool } = datastore.clone() else {
        panic!("the PostgreSQL services hold a PostgreSQL pool");
    };
    for serves in EVERY_TARGET {
        let case = Case::new(&datastore, "in-progress", serves).await;
        let mut upgrade = pool.begin().await.expect("the upgrade begins");
        let upgrade_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *upgrade)
            .await
            .expect("the upgrade has a backend");
        for sql in [
            "UPDATE file_episode_map SET role = 'additional' WHERE file_id = $1",
            "UPDATE media_files SET role = 'additional' WHERE id = $1",
        ] {
            sqlx::query(sql)
                .bind(&case.old)
                .execute(&mut *upgrade)
                .await
                .expect("the old file steps down");
        }
        sqlx::query(
            "INSERT INTO settings_values
                 (id, setting_definition_id, scope, scope_id, value_json, source,
                  created_at, updated_at)
             VALUES ($1, $2, $3, $4, 'true'::jsonb, 'test', now(), now())",
        )
        .bind(format!("setting-library-{}", case.name))
        .bind(DEFINITION)
        .bind(SETTINGS_SCOPE_SYSTEM)
        .bind(format!("library-{}", case.name))
        .execute(&mut *upgrade)
        .await
        .expect("the setting turns on");

        let swap = {
            let store = case.store.clone();
            let (old, replacement) = (case.old.clone(), case.replacement.clone());
            let path = case.path("placed");
            tokio::spawn(async move {
                store
                    .replace_only_version_for_upgrade(&old, &replacement, &path, &[], false)
                    .await
            })
        };
        tokio::time::timeout(std::time::Duration::from_secs(120), async {
            loop {
                let blocked: bool = sqlx::query_scalar(
                    "SELECT EXISTS (SELECT 1 FROM pg_stat_activity
                                     WHERE $1 = ANY(pg_blocking_pids(pid)))",
                )
                .bind(upgrade_pid)
                .fetch_one(&pool)
                .await
                .expect("the activity reads");
                if blocked {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the swap waits for the upgrade");
        upgrade.commit().await.expect("the upgrade ends");

        let refused = swap
            .await
            .expect("the swap ends")
            .expect_err("the old file is a kept version now");
        assert_eq!(
            refused.validation_reason(),
            Some(REPLACED_FILE_HAS_KEPT_VERSIONS),
            "{serves:?}: {refused}"
        );
        case.assert_refused("after the upgrade").await;
    }
    drop(pool);
    drop(datastore);
    database.finish().await;
}

async fn waits_for_backend(pool: &sqlx::PgPool, blocker: i32) {
    tokio::time::timeout(std::time::Duration::from_secs(120), async {
        loop {
            let blocked: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM pg_stat_activity
                                 WHERE $1 = ANY(pg_blocking_pids(pid)))",
            )
            .bind(blocker)
            .fetch_one(pool)
            .await
            .expect("read waiting backends");
            if blocked {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the operation must wait for the title lock");
}

#[tokio::test]
async fn a_swap_observes_the_new_version_under_the_title_lock_on_postgres() {
    let Some(database) = PostgresDatabase::create().await else {
        return;
    };
    let datastore = database.services.datastore();
    define_the_setting(&datastore).await;
    let StoreDatastore::Postgres { pool } = datastore.clone() else {
        panic!("expected PostgreSQL");
    };
    let case = std::sync::Arc::new(Case::new(&datastore, "published", Serves::Film).await);
    case.library_keeps_replaced_files(true).await;
    case.ensure()
        .await
        .expect("the early check sees no additional version");

    let mut publication = pool.begin().await.expect("publication begins");
    let pid = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *publication)
        .await
        .expect("publication backend");
    sqlx::query("SELECT id FROM titles WHERE id = $1 FOR NO KEY UPDATE")
        .bind(&case.name)
        .execute(&mut *publication)
        .await
        .expect("publication takes the title first");
    sqlx::query(
        "INSERT INTO media_files (id, title_id, file_path, size_bytes, role, created_at)
         SELECT $1, title_id, $2, size_bytes, 'additional', created_at FROM media_files WHERE id = $3",
    )
    .bind("new-additional-version")
    .bind(case.path("new-additional-version"))
    .bind(&case.old)
    .execute(&mut *publication)
    .await
    .expect("publication writes a distinct version");

    let swap = tokio::spawn({
        let case = case.clone();
        async move { case.swap().await }
    });
    waits_for_backend(&pool, pid).await;
    publication.commit().await.expect("publication commits");
    let refusal = tokio::time::timeout(std::time::Duration::from_secs(120), swap)
        .await
        .expect("swap terminates")
        .expect("swap task")
        .expect_err("the published version prevents the swap");
    assert_eq!(
        refusal.validation_reason(),
        Some(REPLACED_FILE_HAS_KEPT_VERSIONS)
    );
    case.assert_refused("version published after the early check")
        .await;
    let pending =
        std::sync::Arc::new(Case::new(&datastore, "pending-publication", Serves::Film).await);
    pending.library_keeps_replaced_files(true).await;
    let mut decision = pool.begin().await.expect("decision begins");
    let pid = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *decision)
        .await
        .expect("decision backend");
    let mut decision = SqlTx::Postgres(decision);
    ensure_only_version_tx(
        &mut decision,
        SqlDialect::Postgres,
        &pending.old,
        &pending.replacement,
    )
    .await
    .expect("the condition sees only the original");
    let publish = tokio::spawn({
        let case = pending.clone();
        async move {
            case.store
                .insert_scanned_media_file_if_missing(
                    &InsertMediaFileInput {
                        title_id: case.name.clone(),
                        file_path: case.path("new-additional-version"),
                        size_bytes: 1_000,
                        role: MediaFileRole::Additional,
                        ..Default::default()
                    },
                    &[],
                )
                .await
                .expect("scan publishes after the decision")
                .expect("additional version is new")
        }
    });
    waits_for_backend(&pool, pid).await;
    decision
        .commit()
        .await
        .expect("decision releases the title");
    tokio::time::timeout(std::time::Duration::from_secs(120), publish)
        .await
        .expect("publication terminates")
        .expect("publication task");
    pending
        .assert_refused("the next swap sees the published version")
        .await;
    drop(pending);
    drop(case);
    drop(pool);
    drop(datastore);
    database.finish().await;
}

#[tokio::test]
async fn link_repair_and_swap_take_the_title_first_in_both_orders_on_postgres() {
    let Some(database) = PostgresDatabase::create().await else {
        return;
    };
    let datastore = database.services.datastore();
    define_the_setting(&datastore).await;
    let StoreDatastore::Postgres { pool } = datastore.clone() else {
        panic!("expected PostgreSQL");
    };
    for repair_first in [true, false] {
        let name = if repair_first {
            "repair-first"
        } else {
            "swap-first"
        };
        let case = std::sync::Arc::new(Case::new(&datastore, name, Serves::Episodes).await);
        case.library_keeps_replaced_files(true).await;
        let links = vec![
            (case.episode(1), MediaFileRole::Primary),
            (case.episode(2), MediaFileRole::Primary),
        ];
        let request = EpisodeLinkMoveRequest {
            title_id: case.name.clone(),
            revert_primary_scopes: None,
            events: Vec::new(),
            moves: vec![EpisodeLinkMove {
                file_id: case.old.clone(),
                expected_profile_slot: Some(ProfileSlot::main()),
                expected_links: links.clone(),
                links,
            }],
        };
        let mut first = pool.begin().await.expect("first operation begins");
        let pid = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *first)
            .await
            .expect("first backend");
        sqlx::query("SELECT id FROM titles WHERE id = $1 FOR NO KEY UPDATE")
            .bind(&case.name)
            .execute(&mut *first)
            .await
            .expect("the first operation takes the title");
        let second = tokio::spawn({
            let case = case.clone();
            let request = request.clone();
            async move {
                if repair_first {
                    case.swap().await.expect("swap after repair");
                } else {
                    assert_eq!(
                        case.store
                            .move_file_episode_links(&request)
                            .await
                            .expect("repair after swap"),
                        EpisodeLinkMoveOutcome::Stale {
                            file_id: case.old.clone()
                        },
                    );
                }
            }
        });
        waits_for_backend(&pool, pid).await;

        for sql in [
            "SELECT id FROM media_files WHERE id = $1 FOR UPDATE NOWAIT",
            "SELECT episode_id FROM file_episode_map WHERE file_id = $1 FOR UPDATE NOWAIT",
        ] {
            sqlx::query(sql)
                .bind(&case.old)
                .execute(&mut *first)
                .await
                .expect("while waiting for the title, the second operation holds no descendants");
        }

        let mut first = SqlTx::Postgres(first);
        if repair_first {
            assert!(matches!(
                move_file_episode_links_tx(&mut first, SqlDialect::Postgres, &request, &[])
                    .await
                    .expect("repair first"),
                EpisodeLinkMoveOutcome::Moved { .. }
            ));
        } else {
            ensure_only_version_tx(
                &mut first,
                SqlDialect::Postgres,
                &case.old,
                &case.replacement,
            )
            .await
            .expect("only version before swap");
            replace_media_file_for_upgrade_tx(
                &mut first,
                case.old.clone(),
                case.replacement.clone(),
                case.path("placed"),
                vec![case.old.clone()],
                false,
            )
            .await
            .expect("swap first");
        }
        first.commit().await.expect("the first operation commits");
        tokio::time::timeout(std::time::Duration::from_secs(120), second)
            .await
            .expect("second operation terminates")
            .expect("second task");
        assert!(
            case.store
                .get_media_file_by_id(&case.old)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            case.store
                .get_media_file_by_id(&case.replacement)
                .await
                .unwrap()
                .unwrap()
                .file_path,
            case.path("placed")
        );
    }
    drop(pool);
    drop(datastore);
    database.finish().await;
}

/// A scan's insert of a path another title catalogs changes nothing.
async fn a_scanned_file_of_another_title_stays_its(datastore: StoreDatastore) {
    define_the_setting(&datastore).await;
    let owner = Case::new(&datastore, "owns-the-file", Serves::Film).await;
    let scanner = Case::new(&datastore, "scans-the-folder", Serves::Film).await;
    let path = owner.path("old");

    let inserted = scanner
        .store
        .insert_scanned_media_file_if_missing(
            &InsertMediaFileInput {
                title_id: scanner.name.clone(),
                file_path: path.clone(),
                size_bytes: 2_000,
                ..Default::default()
            },
            &[],
        )
        .await
        .expect("a catalogued path is not an error");

    assert_eq!(inserted, None);
    let kept = scanner
        .store
        .get_media_file_by_path(&path)
        .await
        .expect("read the file")
        .expect("the file stays catalogued");
    assert_eq!(
        (kept.id, kept.title_id, kept.size_bytes),
        (owner.old.clone(), owner.name.clone(), 1_000)
    );
}

#[tokio::test]
async fn a_scan_insert_leaves_another_titles_file_on_sqlite() {
    let services = SqliteServices::new(":memory:")
        .await
        .expect("db should initialize");
    a_scanned_file_of_another_title_stays_its(services.datastore()).await;
}

#[tokio::test]
async fn a_scan_insert_leaves_another_titles_file_on_postgres() {
    let Some(database) = PostgresDatabase::create().await else {
        return;
    };
    a_scanned_file_of_another_title_stays_its(database.services.datastore()).await;
    database.finish().await;
}

/// Several files of one title take new paths together: each row takes its own
/// path, a file left out keeps its path, and a later pair may use the path an
/// earlier one freed.
async fn grouped_paths_reach_their_own_rows(datastore: StoreDatastore) {
    define_the_setting(&datastore).await;
    let case = Case::new(&datastore, "grouped-paths", Serves::Film).await;
    let untouched = case
        .add(
            "untouched",
            MediaFileRole::Additional,
            &ProfileSlot::main(),
            &[],
        )
        .await;
    let kept_path = path_of(&case, &untouched).await;

    let moves = [
        (case.old.clone(), case.path("moved-old")),
        (case.replacement.clone(), case.path("moved-replacement")),
    ];
    case.store
        .update_media_file_paths(&moves)
        .await
        .expect("both files take free paths");
    for (id, path) in &moves {
        assert_eq!(&path_of(&case, id).await, path);
    }
    assert_eq!(path_of(&case, &untouched).await, kept_path);

    let chained = [
        (case.old.clone(), case.path("final-old")),
        (case.replacement.clone(), case.path("moved-old")),
    ];
    case.store
        .update_media_file_paths(&chained)
        .await
        .expect("the second file takes the path the first one freed");
    for (id, path) in &chained {
        assert_eq!(&path_of(&case, id).await, path);
    }
}

async fn path_of(case: &Case, id: &str) -> String {
    case.store
        .get_media_file_by_id(id)
        .await
        .expect("the file reads")
        .expect("the file is recorded")
        .file_path
}

#[tokio::test]
async fn grouped_paths_reach_their_own_rows_on_sqlite() {
    let services = SqliteServices::new(":memory:")
        .await
        .expect("db should initialize");
    grouped_paths_reach_their_own_rows(services.datastore()).await;
}

#[tokio::test]
async fn grouped_paths_reach_their_own_rows_on_postgres() {
    let Some(database) = PostgresDatabase::create().await else {
        return;
    };
    grouped_paths_reach_their_own_rows(database.services.datastore()).await;
    database.finish().await;
}

async fn file_tag_query_plan(datastore: &StoreDatastore, sql: &str, args: &[SqlArg]) -> String {
    let (explain, column) = if matches!(datastore, StoreDatastore::Postgres { .. }) {
        ("EXPLAIN (ANALYZE, BUFFERS, TIMING OFF)", "QUERY PLAN")
    } else {
        ("EXPLAIN QUERY PLAN", "detail")
    };
    SqlRuntime::fetch_all(datastore.read_exec(), &format!("{explain} {sql}"), args)
        .await
        .unwrap()
        .iter()
        .map(|row| row.text(column).unwrap())
        .collect::<Vec<_>>()
        .join("\n")
}

async fn assert_file_tag_page_plans(datastore: &StoreDatastore, library: &str) {
    use scryer_application::file_tags::{EPISODE_SEGMENTS_TAG_ID, TaggedMediaFileFilter};
    use scryer_domain::MediaFacet;

    // Give the planner a growing catalog even when every tagged file is in
    // one small library, plus a large reverted segment history.
    run(
        datastore,
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 5000)
         INSERT INTO titles (id, name, facet, library_id, root_folder_id, created_at)
         SELECT 'tag-plan-title-' || i, 'Synthetic title ' || i, 'series',
                'series_default_library', 'root-synthetic', '2026-01-01'
         FROM n",
        vec![],
    )
    .await;
    for table in [
        "media_files",
        "titles",
        "ps_file_tag_assignments",
        "ps_episode_file_segments",
    ] {
        run(datastore, &format!("ANALYZE {table}"), vec![]).await;
    }
    let postgres = matches!(datastore, StoreDatastore::Postgres { .. });
    let assignment_pk = if postgres {
        "ps_file_tag_assignments_pkey"
    } else {
        "sqlite_autoindex_ps_file_tag_assignments_1"
    };
    let segment_index = "ps_idx_episode_file_segments_active";
    for (tag, indexes) in [
        (
            Some("synthetic-tag"),
            vec!["ps_idx_file_tag_assignments_tag_file"],
        ),
        (
            Some("system:low_quality"),
            vec!["ps_idx_file_tag_assignments_tag_file"],
        ),
        (Some(EPISODE_SEGMENTS_TAG_ID), vec![segment_index]),
        (None, vec![assignment_pk, segment_index]),
    ] {
        for after in ["", "file-tag-bulk-4998"] {
            let filter = TaggedMediaFileFilter {
                tag_id: tag.map(str::to_owned),
                facets: Some(vec![MediaFacet::Series]),
                ..Default::default()
            };
            let (sql, args) = super::file_tags::tagged_media_files_sql(
                datastore,
                &filter,
                &[library.into()],
                after,
                2,
                TaggedMediaFileSelection {
                    video: true,
                    library_slug: true,
                    ..Default::default()
                },
            );
            let plan = file_tag_query_plan(datastore, &sql, &args).await;
            for index in &indexes {
                assert!(plan.contains(index), "{tag:?}, {after:?}: {plan}");
            }
            if postgres {
                assert!(!plan.contains("Seq Scan on media_files"), "{plan}");
                assert!(!plan.contains("Seq Scan on titles"), "{plan}");
                // Both indexes lead with the file ID and probe one row, so the
                // planner may take either.
                assert!(
                    plan.contains("media_files_pkey")
                        || plan.contains("idx_media_files_id_role_path"),
                    "{plan}"
                );
                assert!(plan.contains("titles_pkey"), "{plan}");
            } else {
                assert!(
                    plan.contains("SEARCH mf USING") && plan.contains("SEARCH t USING"),
                    "{plan}"
                );
                assert!(
                    !plan.contains("SCAN mf") && !plan.contains("SCAN t"),
                    "{plan}"
                );
            }
        }
    }
}

async fn exercise_file_tag_episode_previews(
    datastore: &StoreDatastore,
    store: &MediaFileStore,
    title_id: &str,
) {
    use scryer_application::file_tags::FileTagRepository;

    run(
        datastore,
        "INSERT INTO episodes (id, title_id, episode_type, episode_number, created_at)
         SELECT 'ep-' || id, title_id, 'standard', '1', '2026-01-01'
         FROM media_files WHERE id LIKE 'file-tag-bulk-%'",
        vec![],
    )
    .await;
    run(
        datastore,
        "INSERT INTO file_episode_map (file_id, episode_id)
         SELECT id, 'ep-' || id FROM media_files WHERE id LIKE 'file-tag-bulk-%'",
        vec![],
    )
    .await;
    run(
        datastore,
        "INSERT INTO file_episode_map (file_id, episode_id)
         SELECT 'file-tag-bulk-0', id FROM episodes
         WHERE id IN ('ep-file-tag-bulk-1', 'ep-file-tag-bulk-2',
                      'ep-file-tag-bulk-3', 'ep-file-tag-bulk-4')",
        vec![],
    )
    .await;
    run(
        datastore,
        "UPDATE episodes
         SET season_number = CASE WHEN id = 'ep-file-tag-bulk-4' THEN '2' ELSE '1' END,
             episode_number = CASE id
                 WHEN 'ep-file-tag-bulk-0' THEN '10'
                 WHEN 'ep-file-tag-bulk-1' THEN '2'
                 WHEN 'ep-file-tag-bulk-2' THEN '3'
                 WHEN 'ep-file-tag-bulk-3' THEN '11'
                 ELSE '1'
             END
         WHERE id IN ('ep-file-tag-bulk-0', 'ep-file-tag-bulk-1', 'ep-file-tag-bulk-2',
                      'ep-file-tag-bulk-3', 'ep-file-tag-bulk-4')",
        vec![],
    )
    .await;
    run(
        datastore,
        "INSERT INTO episodes (id, title_id, episode_type, season_number, episode_number, created_at)
         SELECT 'ep-foreign-' || n, 'tag-plan-title-1', 'standard', '1', '1', '2026-01-01'
         FROM (SELECT 1 AS n UNION ALL SELECT 2 UNION ALL SELECT 3 UNION ALL SELECT 4) stale",
        vec![],
    )
    .await;
    run(
        datastore,
        "INSERT INTO file_episode_map (file_id, episode_id)
         SELECT 'file-tag-bulk-0', id FROM episodes WHERE id LIKE 'ep-foreign-%'",
        vec![],
    )
    .await;
    for table in ["file_episode_map", "episodes"] {
        run(datastore, &format!("ANALYZE {table}"), vec![]).await;
    }

    let files = [("file-tag-bulk-0", title_id), ("file-tag-bulk-1", title_id)];
    let plan = file_tag_query_plan(
        datastore,
        &super::file_tags::tagged_file_episodes_sql(datastore),
        &[SqlArg::Json(serde_json::json!(&files))],
    )
    .await;
    if matches!(datastore, StoreDatastore::Postgres { .. }) {
        assert!(
            plan.contains("file_episode_map_pkey") && plan.contains("episodes_pkey"),
            "{plan}"
        );
        assert!(!plan.contains("Seq Scan on file_episode_map"), "{plan}");
        assert!(!plan.contains("Seq Scan on episodes"), "{plan}");
    } else {
        assert!(
            plan.contains("SEARCH m USING")
                && plan.contains("SEARCH linked USING")
                && plan.contains("SEARCH e USING"),
            "{plan}"
        );
        assert!(
            !plan.contains("SCAN m") && !plan.contains("SCAN e"),
            "{plan}"
        );
    }
    let previews = store.tagged_file_episode_previews(&files).await.unwrap();
    let first = &previews["file-tag-bulk-0"];
    let second = &previews["file-tag-bulk-1"];
    assert_eq!(
        first
            .episodes
            .iter()
            .map(|episode| episode.id.as_str())
            .collect::<Vec<_>>(),
        [
            "ep-file-tag-bulk-1",
            "ep-file-tag-bulk-2",
            "ep-file-tag-bulk-0"
        ]
    );
    assert!(first.has_more);
    assert_eq!(second.episodes.len(), 1);
    assert!(!second.has_more);
    assert!(
        store
            .tagged_file_episode_previews(&[("file-tag-bulk-0", "different-title")])
            .await
            .unwrap()
            .is_empty()
    );
}

async fn file_tags_have_independent_sources(datastore: StoreDatastore) {
    use scryer_application::file_tags::{
        FileTagChange, FileTagDefinition, FileTagRepository, FileTagSource,
    };

    let case = Case::new(&datastore, "file-tags", Serves::Film).await;
    let store = &case.store;
    let definitions = store.list_definitions("", 20).await.unwrap();
    let mut codes: Vec<_> = definitions
        .iter()
        .map(|definition| definition.code.as_str())
        .collect();
    codes.sort_unstable();
    assert_eq!(
        codes,
        [
            "EPISODE_SEGMENTS",
            "LEGACY_CONTAINER",
            "LOW_QUALITY",
            "MISSING_MEDIUM",
            "NONSTANDARD_CODEC",
            "SUBTITLED_ONLY",
            "UNKNOWN_LANGUAGE",
            "UNSUPPORTED_AUDIO_CODEC",
            "UNSUPPORTED_VIDEO_CODEC",
        ]
    );
    assert!(
        definitions
            .iter()
            .all(|tag| tag.name.is_none() && tag.created_by.is_none())
    );
    let system_tag = definitions
        .iter()
        .find(|tag| tag.code == "LOW_QUALITY")
        .unwrap();
    assert_eq!(
        store
            .delete_definition(&system_tag.id)
            .await
            .unwrap_err()
            .validation_reason(),
        Some(scryer_application::file_tags::SYSTEM_IMMUTABLE)
    );

    let mut tag = FileTagDefinition {
        id: "synthetic-tag".into(),
        code: "SYNTHETIC_TAG".into(),
        name: Some("Synthetic tag".into()),
        color: "green".into(),
        symbol: "tag".into(),
        created_by: Some("synthetic-operator".into()),
    };
    assert_eq!(store.create_definition(&tag).await.unwrap(), tag);
    assert_eq!(
        store
            .create_definition(&tag)
            .await
            .unwrap_err()
            .validation_reason(),
        Some(scryer_application::file_tags::CODE_TAKEN)
    );
    tag.name = Some("Edited tag".into());
    assert_eq!(
        store
            .update_definition(&tag.id, tag.name.as_deref(), Some("green"), None)
            .await
            .unwrap(),
        tag
    );
    let mut ids = vec![case.old.clone(), case.replacement.clone()];
    ids.extend((0..66_000).map(|i| format!("missing-{i}")));
    // A read larger than either backend's bind limit is still one statement.
    assert!(store.list_assignments(&ids).await.unwrap().is_empty());

    let allowed = vec![format!("library-{}", case.name)];
    let files = vec![case.old.clone(), case.replacement.clone()];
    let mut change = FileTagChange {
        tag_id: tag.id.clone(),
        file_ids: files.clone(),
        source: FileTagSource::Manual,
        apply: true,
        assigned_at: Utc::now(),
        allowed_libraries: vec![],
    };
    assert!(store.change_assignments(&change).await.is_err());
    assert!(store.list_assignments(&files).await.unwrap().is_empty());
    change.allowed_libraries = allowed.clone();
    assert_eq!(store.change_assignments(&change).await.unwrap(), 2);
    assert_eq!(store.change_assignments(&change).await.unwrap(), 0);

    // 5000 files require 35,000 unchunked insert binds, above SQLite's limit.
    let postgres = matches!(&datastore, StoreDatastore::Postgres { .. });
    let input = if postgres {
        "jsonb_array_elements_text({})"
    } else {
        "json_each({})"
    };
    let bulk: Vec<String> = (0..5000).map(|i| format!("file-tag-bulk-{i}")).collect();
    run(
        &datastore,
        &format!(
            "INSERT INTO media_files (id, title_id, file_path, size_bytes, created_at)
                  SELECT value, {{}}, '/synthetic/file-tag-bulk/' || value, 512,
                         '2026-01-01T00:00:00Z' FROM {input}"
        ),
        vec![text(&case.name), SqlArg::Json(serde_json::json!(&bulk))],
    )
    .await;
    change.file_ids = bulk;
    assert_eq!(store.change_assignments(&change).await.unwrap(), 5000);
    run(
        &datastore,
        "INSERT INTO ps_file_tag_assignments (file_id, tag_id, rule_id, assigned_at)
         VALUES ({}, 'system:low_quality', '', '2026-01-01T00:00:00.000Z')",
        vec![text(&change.file_ids[0])],
    )
    .await;
    run(
        &datastore,
        "INSERT INTO ps_episode_file_segment_batches
             (id, requested_by, request_id, request_fingerprint, result_rows, created_at)
         VALUES ('synthetic-batch', 'synthetic', 'synthetic', 'synthetic', '[]', '2026-01-01')",
        vec![],
    )
    .await;
    run(
        &datastore,
        "INSERT INTO ps_episode_file_segments
             (id, batch_id, row_number, title_id, library_id, file_id, file_path, profile_slot,
              created_at)
         SELECT 'segment-' || id, 'synthetic-batch', 1, title_id, {}, id, file_path, 'main',
                '2026-01-01'
         FROM media_files WHERE title_id = {}",
        vec![text(&allowed[0]), text(&case.name)],
    )
    .await;
    run(
        &datastore,
        "UPDATE ps_episode_file_segments SET reverted_at = '2026-01-02'
         WHERE file_id <> 'file-tag-bulk-0'",
        vec![],
    )
    .await;
    assert_file_tag_page_plans(&datastore, &allowed[0]).await;
    exercise_file_tag_episode_previews(&datastore, store, &case.name).await;
    run(
        &datastore,
        "UPDATE media_files SET file_path = '/synthetic/.scryer-recycle/tagged.mkv'
         WHERE id = 'file-tag-bulk-0'",
        vec![],
    )
    .await;
    let visible = store
        .tagged_media_files(
            &scryer_application::file_tags::TaggedMediaFileFilter::default(),
            &allowed,
            "file-tag-bulk-00",
            1,
            TaggedMediaFileSelection::default(),
        )
        .await
        .unwrap();
    assert_eq!(visible[0].file_id, "file-tag-bulk-1");
    let recycled = store
        .tagged_media_files(
            &scryer_application::file_tags::TaggedMediaFileFilter {
                tag_id: Some("system:low_quality".into()),
                ..Default::default()
            },
            &allowed,
            "",
            1,
            TaggedMediaFileSelection::default(),
        )
        .await
        .unwrap();
    assert!(recycled.is_empty());
    run(
        &datastore,
        "UPDATE media_files SET file_path = '/synthetic/file-tag-bulk/file-tag-bulk-0'
         WHERE id = 'file-tag-bulk-0'",
        vec![],
    )
    .await;
    change.apply = false;
    assert_eq!(store.change_assignments(&change).await.unwrap(), 5000);
    change.apply = true;
    change.file_ids.clone_from(&files);

    change.file_ids.truncate(1);
    change.source = FileTagSource::Rule {
        rule_id: "rule-1".into(),
        measure: "bitrate_kbps".into(),
        measured_value: Some("480".into()),
        threshold: Some("1000".into()),
    };
    assert_eq!(store.change_assignments(&change).await.unwrap(), 1);
    let assigned = store.list_assignments(&ids).await.unwrap();
    assert_eq!(assigned.len(), 3);
    assert!(
        assigned
            .iter()
            .any(|row| row.assignment.source == change.source)
    );
    assert_eq!(
        store.count_tagged_files(&tag.id, &allowed).await.unwrap(),
        2
    );
    let first = store
        .tagged_file_ids(&tag.id, &allowed, "", 1)
        .await
        .unwrap();
    let second = store
        .tagged_file_ids(&tag.id, &allowed, &first[0], 1)
        .await
        .unwrap();
    assert_eq!(
        HashSet::from([first[0].clone(), second[0].clone()]),
        files.iter().cloned().collect()
    );

    let mut manual = change.clone();
    manual.source = FileTagSource::Manual;
    manual.apply = false;
    assert_eq!(store.change_assignments(&manual).await.unwrap(), 1);
    let remaining = store.list_assignments(&change.file_ids).await.unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].assignment.source, change.source);
    manual.apply = true;
    assert_eq!(store.change_assignments(&manual).await.unwrap(), 1);

    change.apply = false;
    assert_eq!(store.change_assignments(&change).await.unwrap(), 1);
    assert!(
        store
            .list_assignments(&files)
            .await
            .unwrap()
            .iter()
            .all(|row| row.assignment.source == FileTagSource::Manual)
    );
    store.delete_media_file(&case.old).await.unwrap();
    let count = SqlRuntime::fetch_all(
        datastore.read_exec(),
        "SELECT COUNT(*) AS count FROM ps_file_tag_assignments WHERE file_id = {}",
        &[text(&case.old)],
    )
    .await
    .unwrap()[0]
        .i64("count")
        .unwrap();
    assert_eq!(count, 0);
    assert_eq!(store.delete_definition(&tag.id).await.unwrap(), 1);
    assert!(store.list_assignments(&files).await.unwrap().is_empty());
}

#[tokio::test]
async fn file_tags_sqlite() {
    let services = SqliteServices::new(":memory:").await.unwrap();
    file_tags_have_independent_sources(services.datastore()).await;
}

#[tokio::test]
async fn file_tags_postgres() {
    let Some(database) = PostgresDatabase::create().await else {
        return;
    };
    file_tags_have_independent_sources(database.services.datastore()).await;
    database.finish().await;
}

async fn file_tag_definitions_by_code(datastore: StoreDatastore) {
    use scryer_application::file_tags::FileTagRepository;

    let case = Case::new(&datastore, "file-tag-definitions", Serves::Film).await;
    let requested = [
        "LOW_QUALITY".into(),
        "ABSENT_TAG".into(),
        "LOW_QUALITY".into(),
    ];
    let tags = case.store.definitions_by_code(&requested).await.unwrap();
    assert_eq!(tags.len(), 1);
    assert_eq!(tags[0].code, "LOW_QUALITY");
}

#[tokio::test]
async fn file_tag_definitions_by_code_sqlite() {
    let services = SqliteServices::new(":memory:").await.unwrap();
    file_tag_definitions_by_code(services.datastore()).await;
}

#[tokio::test]
#[ignore = "requires a PostgreSQL test database"]
async fn file_tag_definitions_by_code_postgres() {
    let database = PostgresDatabase::create()
        .await
        .expect("PostgreSQL test database");
    file_tag_definitions_by_code(database.services.datastore()).await;
    database.finish().await;
}

async fn rule_file_tag_reconciliation(datastore: StoreDatastore) {
    use scryer_application::file_tags::{
        FileTagRepository, RuleFileTagEvidence, RuleFileTagFile, RuleFileTagVerdict,
    };
    use scryer_domain::{LifecycleRuleSet, LifecycleRuleState, MediaFacet};

    let case = Case::new(&datastore, "rule-tags", Serves::Film).await;
    let now = Utc::now();
    let mut rule = LifecycleRuleSet {
        id: "tag-rule".into(),
        name: "Tag rule".into(),
        description: String::new(),
        state: LifecycleRuleState::Enabled,
        edited_since_enabled: false,
        destructive_confirmed_revision: None,
        library_ids: vec![],
        system_owned: false,
        current_revision_number: 1,
        schedule: scryer_domain::default_lifecycle_rule_schedule(),
        max_titles_per_run: None,
        created_at: now,
        updated_at: now,
    };
    run(
        &datastore,
        "INSERT INTO lifecycle_rule_sets (id, name, state, created_at, updated_at)
        VALUES ({}, 'Tag rule', 'enabled', '2026-01-01', '2026-01-01')",
        vec![text(&rule.id)],
    )
    .await;
    let mark = |id: &str| RuleFileTagFile {
        file_id: id.into(),
        title_id: case.name.clone(),
        library_id: format!("library-{}", case.name),
        facet: MediaFacet::Movie,
        verdict: Some(RuleFileTagVerdict {
            complete: true,
            tags: [(
                "system:low_quality".into(),
                Some(RuleFileTagEvidence {
                    measure: "video_height",
                    measured_value: Some("719".into()),
                    threshold: "720".into(),
                }),
            )]
            .into(),
        }),
    };
    let marks = [mark(&case.old), mark(&case.replacement)];
    let store = &case.store;
    assert!(
        store
            .reconcile_rule_file_tags(&rule, &marks, Some(&case.name), now)
            .await
            .unwrap()
    );
    assert_eq!(
        store
            .rule_file_tag_cursor(&rule.id)
            .await
            .unwrap()
            .as_deref(),
        Some(case.name.as_str())
    );
    store
        .reconcile_rule_file_tags(&rule, &[], Some(""), now)
        .await
        .unwrap();

    // Repeating the same decisions with another timestamp and clearing an
    // already empty checkpoint must leave the tables untouched.
    let assigned_at = || async {
        SqlRuntime::fetch_all(
            datastore.read_exec(),
            "SELECT assigned_at FROM ps_file_tag_assignments WHERE rule_id = {} ORDER BY file_id",
            &[text(&rule.id)],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| row.timestamp_text("assigned_at").unwrap())
        .collect::<Vec<_>>()
    };
    let timestamps = assigned_at().await;
    let sqlite = matches!(&datastore, StoreDatastore::Sqlite { .. });
    if sqlite {
        run(
            &datastore,
            "CREATE TABLE tag_write_count (writes INTEGER NOT NULL)",
            vec![],
        )
        .await;
        run(&datastore, "INSERT INTO tag_write_count VALUES (0)", vec![]).await;
        for event in ["INSERT", "UPDATE", "DELETE"] {
            for table in [
                "ps_file_tag_assignments",
                "ps_file_tag_rule_work",
                "ps_file_tag_rule_unreached",
            ] {
                run(
                    &datastore,
                    &format!(
                        "CREATE TRIGGER count_{table}_{event} AFTER {event} ON {table}
                     BEGIN UPDATE tag_write_count SET writes = writes + 1; END"
                    ),
                    vec![],
                )
                .await;
            }
        }
    }
    assert!(
        store
            .reconcile_rule_file_tags(
                &rule,
                &marks,
                Some(&case.name),
                now + chrono::Duration::hours(1),
            )
            .await
            .unwrap()
    );
    assert!(
        store
            .reconcile_rule_file_tags(&rule, &[], Some(""), now)
            .await
            .unwrap()
    );
    assert_eq!(store.rule_file_tag_cursor(&rule.id).await.unwrap(), None);
    assert_eq!(assigned_at().await, timestamps);
    if sqlite {
        let row = SqlRuntime::fetch_optional(
            datastore.read_exec(),
            "SELECT writes FROM tag_write_count",
            &[],
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(row.i64("writes").unwrap(), 0);
    }
    let mut hold = marks[0].clone();
    hold.verdict
        .as_mut()
        .unwrap()
        .tags
        .insert("system:low_quality".into(), None);
    store
        .reconcile_rule_file_tags(&rule, &[hold], None, now)
        .await
        .unwrap();

    for (rule_id, tag, measure) in [
        ("", "system:low_quality", None),
        ("other-rule", "system:low_quality", Some("video_height")),
        ("tag-rule", "system:episode_segments", Some("computed")),
    ] {
        run(
            &datastore,
            "INSERT INTO ps_file_tag_assignments
            (file_id, tag_id, rule_id, measure, assigned_at)
            VALUES ({}, {}, {}, {}, '2026-01-01T00:00:00.000Z')",
            vec![
                text(&case.old),
                text(tag),
                text(rule_id),
                SqlArg::OptText(measure.map(str::to_owned)),
            ],
        )
        .await;
    }

    // A revision commits between collecting the decisions and their write.
    run(
        &datastore,
        "UPDATE lifecycle_rule_sets SET current_revision_number = 2 WHERE id = {}",
        vec![text(&rule.id)],
    )
    .await;
    let mut clear = marks[0].clone();
    clear.verdict.as_mut().unwrap().tags.clear();
    assert!(
        !store
            .reconcile_rule_file_tags(&rule, &[clear.clone()], None, now)
            .await
            .unwrap()
    );
    rule.current_revision_number = 2;
    run(
        &datastore,
        "UPDATE media_files SET file_path = '/synthetic/.scryer-recycle/old.mkv' WHERE id = {}",
        vec![text(&case.old)],
    )
    .await;
    assert!(
        store
            .reconcile_rule_file_tags(&rule, &[clear], None, now)
            .await
            .unwrap()
    );
    let rows = SqlRuntime::fetch_all(datastore.read_exec(),
        "SELECT file_id FROM ps_file_tag_assignments WHERE rule_id = {} AND tag_id = 'system:low_quality' ORDER BY file_id",
        &[text(&rule.id)]).await.unwrap();
    assert_eq!(
        rows.len(),
        2,
        "unknown, stale and recycled decisions all preserved the row"
    );

    run(
        &datastore,
        "INSERT INTO lifecycle_rule_set_libraries (rule_set_id, library_id, position)
        VALUES ({}, 'series_default_library', 0)",
        vec![text(&rule.id)],
    )
    .await;
    run(
        &datastore,
        "INSERT INTO ps_file_tag_rule_work (rule_id, facet, cursor) VALUES ({}, 'movie', '')",
        vec![text(&rule.id)],
    )
    .await;
    assert!(
        store
            .list_rule_file_tag_retirements(&[MediaFacet::Movie], 1)
            .await
            .unwrap()
            .is_empty()
    );
    let work = store
        .list_rule_file_tag_retirements(&[], 1)
        .await
        .unwrap()
        .pop()
        .unwrap();
    let retain = ["LOW_QUALITY".into()];
    store
        .retire_rule_file_tags(&work, Some(&retain), 1)
        .await
        .unwrap();

    let reopened = MediaFileStore::new(datastore.clone());
    assert_eq!(
        reopened
            .list_rule_file_tag_retirements(&[], 1)
            .await
            .unwrap(),
        vec![work.clone()]
    );
    let rows = SqlRuntime::fetch_all(datastore.read_exec(),
        "SELECT file_id FROM ps_file_tag_assignments WHERE rule_id = {} AND tag_id = 'system:low_quality'",
        &[text(&rule.id)]).await.unwrap();
    assert_eq!(rows.len(), 1, "only the first file was retired");
    assert_eq!(
        &rows[0].text("file_id").unwrap(),
        std::cmp::max(&case.old, &case.replacement)
    );
    reopened
        .retire_rule_file_tags(&work, Some(&retain), 1)
        .await
        .unwrap();
    reopened
        .retire_rule_file_tags(&work, Some(&retain), 1)
        .await
        .unwrap();
    assert!(
        reopened
            .list_rule_file_tag_retirements(&[], 1)
            .await
            .unwrap()
            .is_empty()
    );
    let survivors = SqlRuntime::fetch_all(
        datastore.read_exec(),
        "SELECT rule_id, tag_id FROM ps_file_tag_assignments WHERE file_id = {} ORDER BY rule_id",
        &[text(&case.old)],
    )
    .await
    .unwrap();
    assert_eq!(
        survivors
            .iter()
            .map(|row| (row.text("rule_id").unwrap(), row.text("tag_id").unwrap()))
            .collect::<Vec<_>>(),
        [
            (String::new(), "system:low_quality".to_owned()),
            ("other-rule".to_owned(), "system:low_quality".to_owned()),
            ("tag-rule".to_owned(), "system:episode_segments".to_owned()),
        ]
    );

    let ids = super::file_tags::json_values(matches!(&datastore, StoreDatastore::Postgres { .. }));
    let filler: Vec<_> = (0..6000).map(|i| format!("fixture-{i:04}")).collect();
    run(
        &datastore,
        &format!(
            "INSERT INTO ps_file_tag_assignments
        (rule_id, file_id, tag_id, measure, assigned_at)
        SELECT {{}}, value, 'system:low_quality', 'video_height', '2026-01-01T00:00:00.000Z'
        FROM ({ids}) AS ids"
        ),
        vec![text(&rule.id), SqlArg::Json(serde_json::json!(filler))],
    )
    .await;
    run(&datastore, "ANALYZE ps_file_tag_assignments", vec![]).await;
    let plan = file_tag_query_plan(
        &datastore,
        super::file_tags::TAG_RETIREMENT_PAGE,
        &[text(&rule.id), text(""), SqlArg::I64(1000)],
    )
    .await;
    assert!(
        plan.contains("ps_idx_file_tag_assignments_rule_file_tag"),
        "{plan}"
    );
    assert!(
        !plan.contains("Sort") && !plan.contains("TEMP B-TREE"),
        "{plan}"
    );

    let sql = super::file_tags::retirement_delete_sql(!sqlite, true, true);
    let args = [
        text(&rule.id),
        text("system:episode_segments"),
        SqlArg::Json(serde_json::json!(["fixture-0000", "fixture-0001"])),
        SqlArg::Json(serde_json::json!(["fixture-0000"])),
        SqlArg::Json(serde_json::json!(["NONSTANDARD_CODEC"])),
    ];
    if sqlite {
        let plan = file_tag_query_plan(&datastore, &sql, &args).await;
        assert!(!plan.contains("CORRELATED"), "{plan}");
        assert!(
            plan.contains("ps_idx_file_tag_assignments_rule_file_tag"),
            "{plan}"
        );
    } else {
        // ANALYZE runs the real DELETE against this disposable fixture. A
        // correlated SubPlan would execute once per outer assignment.
        let row = SqlRuntime::fetch_optional(
            datastore.read_exec(),
            &format!("EXPLAIN (ANALYZE, FORMAT JSON) {sql}"),
            &args,
        )
        .await
        .unwrap()
        .unwrap();
        let plan = row.opt_json("QUERY PLAN").unwrap().unwrap();
        assert_single_execution_subplans(&plan[0]["Plan"]);
    }
}

fn assert_single_execution_subplans(plan: &serde_json::Value) {
    if plan["Parent Relationship"].as_str() == Some("SubPlan") {
        assert!(plan["Actual Loops"].as_u64().unwrap() <= 1, "{plan}");
    }
    for child in plan["Plans"].as_array().into_iter().flatten() {
        assert_single_execution_subplans(child);
    }
}

#[tokio::test]
async fn rule_file_tag_reconciliation_sqlite() {
    let services = SqliteServices::new(":memory:").await.unwrap();
    rule_file_tag_reconciliation(services.datastore()).await;
}

#[tokio::test]
#[ignore = "needs SCRYER_TEST_POSTGRES_URL"]
async fn rule_file_tag_reconciliation_postgres() {
    let database = PostgresDatabase::create()
        .await
        .expect("Postgres test database");
    rule_file_tag_reconciliation(database.services.datastore()).await;
    database.finish().await;
}
