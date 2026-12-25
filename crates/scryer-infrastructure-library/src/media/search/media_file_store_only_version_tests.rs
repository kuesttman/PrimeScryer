//! The swap of an automated replacement: while the library keeps replaced
//! files it takes only a file that is still the only version, decided in the
//! transaction that swaps the rows. Every rule runs on both databases.

use super::*;

use scryer_application::error_reasons::import::REPLACED_FILE_HAS_KEPT_VERSIONS;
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

async fn define_the_setting(datastore: &StoreDatastore) {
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
        run(
            &self.datastore,
            "INSERT INTO settings_values
                 (id, setting_definition_id, scope, scope_id, value_json, source,
                  created_at, updated_at)
             VALUES ({}, {}, {}, {}, {}, 'test',
                     '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
            vec![
                text(format!("setting-{}", self.name)),
                text(DEFINITION),
                text(SETTINGS_SCOPE_SYSTEM),
                text(format!("library-{}", self.name)),
                SqlArg::Json(serde_json::json!(keeps)),
            ],
        )
        .await;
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
            .keep_replaced_media_file_for_upgrade(&case.old, &upgrade, &[])
            .await
            .expect("the upgrade keeps the old file");
        case.assert_refused("no longer primary").await;

        let case = Case::new(&datastore, "accompanied", serves).await;
        case.library_keeps_replaced_files(true).await;
        case.add("version", MediaFileRole::Additional, &main, &[2])
            .await;
        case.assert_refused("primary with another version").await;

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
        .keep_replaced_media_file_for_upgrade(&case.old, &upgrade, &[])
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
        .bind(format!("setting-{}", case.name))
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
                    .replace_only_version_for_upgrade(&old, &replacement, &path, &[])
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
