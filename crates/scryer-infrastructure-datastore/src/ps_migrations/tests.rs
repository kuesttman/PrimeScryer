//! Behaviour of the PrimeScryer migration track on both engines.
//!
//! Runner tests use `TEST_TRACK`, a registry that never ships, so they hold
//! whatever the production registry contains. Tests that open the database
//! through the services use the production registry, `PS_MIGRATIONS`.
//! PostgreSQL tests return early without `SCRYER_TEST_POSTGRES_URL` and give
//! each test its own schema.

use std::collections::BTreeSet;

use scryer_application::{AppError, RefusalFactValue};
use sqlx::SqlitePool;
use sqlx::sqlite::SqlitePoolOptions;

use super::{
    CHECKSUM_ALGO, LEDGER_TABLE, MIGRATION_TRACK, OBJECT_PREFIX, PS_MIGRATIONS, PsMigration,
    validate_registry,
};
use crate::MigrationMode;
use crate::error_reasons::{
    DATASTORE_DATABASE_MIGRATION_CHECK_FAILED, DATASTORE_MIGRATION_APPLY_FAILED,
    DATASTORE_MIGRATION_CHECKSUM_MISMATCH, DATASTORE_MIGRATION_LEDGER_GAP,
    DATASTORE_MIGRATION_VERSION_TOO_NEW, DATASTORE_MIGRATION_VERSION_UNKNOWN,
};
use crate::sqlite::SqliteServices;

// ---------------------------------------------------------------------------
// Test registry
// ---------------------------------------------------------------------------

const TEST_WIDGETS: PsMigration = PsMigration {
    version: 1,
    description: "test_widgets",
    sqlite: "CREATE TABLE ps_test_widgets (id TEXT PRIMARY KEY NOT NULL, name TEXT NOT NULL);\nCREATE INDEX ps_idx_test_widgets_name ON ps_test_widgets (name);",
    postgres: "CREATE TABLE ps_test_widgets (id text PRIMARY KEY NOT NULL, name text NOT NULL);\nCREATE INDEX ps_idx_test_widgets_name ON ps_test_widgets (name);",
};

const TEST_GADGETS: PsMigration = PsMigration {
    version: 2,
    description: "test_gadgets",
    sqlite: "CREATE TABLE ps_test_gadgets (id TEXT PRIMARY KEY NOT NULL, widget_id TEXT NOT NULL REFERENCES ps_test_widgets (id) ON DELETE CASCADE);\nCREATE INDEX ps_idx_test_gadgets_widget ON ps_test_gadgets (widget_id);",
    postgres: "CREATE TABLE ps_test_gadgets (id text PRIMARY KEY NOT NULL, widget_id text NOT NULL REFERENCES ps_test_widgets (id) ON DELETE CASCADE);\nCREATE INDEX ps_idx_test_gadgets_widget ON ps_test_gadgets (widget_id);",
};

/// Creates a table and then fails, so the test can prove the transaction
/// leaves neither the table nor a ledger row behind.
const TEST_BROKEN: PsMigration = PsMigration {
    version: 2,
    description: "test_broken",
    sqlite: "CREATE TABLE ps_test_broken (id TEXT PRIMARY KEY NOT NULL);\nINSERT INTO ps_test_missing (id) VALUES ('x');",
    postgres: "CREATE TABLE ps_test_broken (id text PRIMARY KEY NOT NULL);\nINSERT INTO ps_test_missing (id) VALUES ('x');",
};

const TEST_TRACK: &[PsMigration] = &[TEST_WIDGETS, TEST_GADGETS];

/// Checksums of released migrations, `(version, BLAKE3 hex)`. A released
/// migration is immutable: editing its SQL or description breaks every
/// installed ledger. Append the checksum when a migration ships.
const RELEASED_CHECKSUMS: &[(i64, &str)] = &[];

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn registry_rows(registry: &[PsMigration]) -> Vec<(i64, String)> {
    registry
        .iter()
        .map(|migration| (migration.version, migration.description.to_string()))
        .collect()
}

fn assert_track_fact(error: &AppError) {
    let track = error
        .refusal_facts()
        .iter()
        .find(|fact| fact.key == "migrationTrack")
        .unwrap_or_else(|| panic!("refusal must name its track: {error:?}"));
    assert_eq!(
        track.value,
        RefusalFactValue::Text(MIGRATION_TRACK.to_string())
    );
}

fn listed_fact(error: &AppError, key: &str) -> Vec<String> {
    match error
        .refusal_facts()
        .iter()
        .find(|fact| fact.key == key)
        .map(|fact| &fact.value)
    {
        Some(RefusalFactValue::List(values)) => values.clone(),
        other => panic!("expected list fact {key}, found {other:?} in {error:?}"),
    }
}

fn assert_ledger_refusal(error: &AppError, reason: &str, migrations: &[&str]) {
    assert_eq!(error.reason(), Some(reason), "{error:?}");
    assert_track_fact(error);
    assert_eq!(listed_fact(error, "migrations"), migrations, "{error:?}");
}

fn assert_apply_failure(error: &AppError, version: i64, key: &str) {
    assert_eq!(
        error.reason(),
        Some(DATASTORE_MIGRATION_APPLY_FAILED),
        "{error:?}"
    );
    assert_track_fact(error);
    let fact = error
        .refusal_facts()
        .iter()
        .find(|fact| fact.key == "migrationVersion")
        .unwrap_or_else(|| panic!("apply failure names its version: {error:?}"));
    assert_eq!(fact.value, RefusalFactValue::Text(version.to_string()));
    assert_eq!(listed_fact(error, "migrations"), [key], "{error:?}");
}

fn assert_gap_refusal(error: &AppError, missing: &[&str]) {
    assert_eq!(
        error.reason(),
        Some(DATASTORE_MIGRATION_LEDGER_GAP),
        "{error:?}"
    );
    assert_track_fact(error);
    assert_eq!(
        listed_fact(error, "missingMigrations"),
        missing,
        "{error:?}"
    );
}

fn assert_pending_refusal(error: &AppError, pending: &[&str]) {
    assert_eq!(
        error.validation_reason(),
        Some(DATASTORE_DATABASE_MIGRATION_CHECK_FAILED),
        "{error:?}"
    );
    assert_track_fact(error);
    assert_eq!(
        listed_fact(error, "pendingMigrations"),
        pending,
        "{error:?}"
    );
}

async fn memory_pool() -> SqlitePool {
    // One connection that never expires: the database lives in it.
    SqlitePoolOptions::new()
        .max_connections(1)
        .min_connections(1)
        .idle_timeout(None)
        .max_lifetime(None)
        .connect("sqlite::memory:")
        .await
        .expect("in-memory SQLite pool")
}

async fn file_pool(path: &std::path::Path) -> SqlitePool {
    SqlitePoolOptions::new()
        .max_connections(1)
        .connect(&crate::sqlite_url_with_create(&path.to_string_lossy()))
        .await
        .expect("file SQLite pool")
}

async fn sqlite_ledger(pool: &SqlitePool) -> Vec<(i64, String)> {
    sqlx::query_as("SELECT version, description FROM ps_schema_migrations ORDER BY version")
        .fetch_all(pool)
        .await
        .expect("read the PrimeScryer ledger")
}

async fn sqlite_table_exists(pool: &SqlitePool, table: &str) -> bool {
    let count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1")
            .bind(table)
            .fetch_one(pool)
            .await
            .expect("read sqlite_master");
    count == 1
}

async fn sqlite_upstream_max(pool: &SqlitePool) -> i64 {
    sqlx::query_scalar("SELECT MAX(version) FROM _sqlx_migrations")
        .fetch_one(pool)
        .await
        .expect("read the upstream ledger")
}

fn upstream_max_version() -> i64 {
    crate::migrations::embedded_catalog()
        .expect("embedded upstream catalog")
        .max_version()
}

// ---------------------------------------------------------------------------
// Static guards over the SQL of the track
// ---------------------------------------------------------------------------

/// Lowercased words and quoted identifiers of `sql`, without comments or
/// string literals. Enough to find object names; not a SQL parser.
fn sql_words(sql: &str) -> Vec<String> {
    let bytes = sql.as_bytes();
    let mut words = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'-' if bytes.get(i + 1) == Some(&b'-') => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i + 1 < bytes.len() && &bytes[i..i + 2] != b"*/" {
                    i += 1;
                }
                i += 2;
            }
            b'\'' => {
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == b'\'' {
                        if bytes.get(i + 1) == Some(&b'\'') {
                            i += 2;
                            continue;
                        }
                        break;
                    }
                    i += 1;
                }
                i += 1;
            }
            b'"' => {
                let start = i + 1;
                i = start;
                while i < bytes.len() && bytes[i] != b'"' {
                    i += 1;
                }
                words.push(sql[start..i.min(bytes.len())].to_ascii_lowercase());
                i += 1;
            }
            b'.' => {
                words.push(".".to_string());
                i += 1;
            }
            byte if byte.is_ascii_alphanumeric() || byte == b'_' => {
                let start = i;
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                words.push(sql[start..i].to_ascii_lowercase());
            }
            _ => i += 1,
        }
    }
    words
}

fn word_at(words: &[String], index: usize) -> &str {
    words.get(index).map(String::as_str).unwrap_or("")
}

/// The index after `phrase` when `phrase` starts at `index`, else `index`.
fn skip_phrase(words: &[String], index: usize, phrase: &[&str]) -> usize {
    let present = phrase
        .iter()
        .enumerate()
        .all(|(offset, expected)| word_at(words, index + offset) == *expected);
    if present { index + phrase.len() } else { index }
}

fn check_ps_name(words: &[String], index: usize, what: &str, violations: &mut Vec<String>) {
    let name = word_at(words, index);
    if word_at(words, index + 1) == "." {
        violations.push(format!(
            "{what} {name}.{} is schema-qualified",
            word_at(words, index + 2)
        ));
    } else if !name.starts_with(OBJECT_PREFIX) {
        violations.push(format!("{what} {name} does not start with {OBJECT_PREFIX}"));
    }
}

/// Every object `sql` creates, alters, drops, indexes, references or writes
/// must start with `ps_` and must not be schema-qualified. Returns the
/// violations and the tables the SQL creates.
fn ps_sql_check(sql: &str) -> (Vec<String>, Vec<String>) {
    let words = sql_words(sql);
    let words = words.as_slice();
    let mut violations = Vec::new();
    let mut created_tables = Vec::new();

    for i in 0..words.len() {
        let previous = if i == 0 { "" } else { word_at(words, i - 1) };
        match word_at(words, i) {
            "create" => {
                let mut j = i + 1;
                for modifier in ["unique", "temp", "temporary"] {
                    if word_at(words, j) == modifier {
                        j += 1;
                    }
                }
                let kind = word_at(words, j);
                let name = skip_phrase(words, j + 1, &["if", "not", "exists"]);
                match kind {
                    "table" => {
                        check_ps_name(words, name, "table", &mut violations);
                        created_tables.push(word_at(words, name).to_string());
                    }
                    "index" | "trigger" => {
                        check_ps_name(words, name, kind, &mut violations);
                        if let Some(on) = (name + 1..words.len()).find(|&k| words[k] == "on") {
                            check_ps_name(
                                words,
                                on + 1,
                                "indexed or triggering table",
                                &mut violations,
                            );
                        }
                    }
                    "view" => check_ps_name(words, name, "view", &mut violations),
                    other => violations.push(format!("CREATE {other} is not allowed in the track")),
                }
            }
            "alter" if word_at(words, i + 1) == "table" => {
                let name = skip_phrase(words, i + 2, &["if", "exists"]);
                check_ps_name(words, name, "altered table", &mut violations);
            }
            "drop"
                if matches!(
                    word_at(words, i + 1),
                    "table" | "index" | "trigger" | "view"
                ) =>
            {
                let name = skip_phrase(words, i + 2, &["if", "exists"]);
                check_ps_name(words, name, "dropped object", &mut violations);
            }
            "references" => check_ps_name(words, i + 1, "referenced table", &mut violations),
            "into" if previous == "insert" || word_at(words, i.saturating_sub(3)) == "insert" => {
                check_ps_name(words, i + 1, "insert target", &mut violations);
            }
            // `ON UPDATE` in a foreign key and `AFTER UPDATE` in a trigger
            // name an event, not a target.
            "update" if !matches!(previous, "on" | "after" | "before" | "or" | "of") => {
                check_ps_name(words, i + 1, "update target", &mut violations);
            }
            "delete" if word_at(words, i + 1) == "from" => {
                check_ps_name(words, i + 2, "delete target", &mut violations);
            }
            _ => {}
        }
    }
    (violations, created_tables)
}

/// Tables the production registry creates, from its SQLite files.
pub(super) fn registered_tables() -> BTreeSet<String> {
    PS_MIGRATIONS
        .iter()
        .flat_map(|migration| ps_sql_check(migration.sqlite).1)
        .collect()
}

fn assert_track_sql_is_confined(registry: &[PsMigration]) {
    for migration in registry {
        for (engine, sql) in [
            ("sqlite", migration.sqlite),
            ("postgres", migration.postgres),
        ] {
            assert!(
                !sql.trim().is_empty(),
                "{} has no {engine} SQL",
                migration.key()
            );
            let (violations, _) = ps_sql_check(sql);
            assert!(
                violations.is_empty(),
                "{} ({engine}) leaves the ps_ namespace: {violations:?}",
                migration.key()
            );
            // The upstream primary-key guard exempts versions up to 0211;
            // the track numbers from 1, so it is checked as a post-0211 file.
            super::key_constraints::validate(i64::MAX, &migration.key(), sql)
                .unwrap_or_else(|error| panic!("{error}"));
        }
        let (_, sqlite_tables) = ps_sql_check(migration.sqlite);
        let (_, postgres_tables) = ps_sql_check(migration.postgres);
        assert_eq!(
            sqlite_tables,
            postgres_tables,
            "{} must create the same tables on both engines",
            migration.key()
        );
    }
}

#[test]
fn production_registry_is_contiguous_and_confined_to_ps_objects() {
    validate_registry(PS_MIGRATIONS).expect("production registry shape");
    assert_track_sql_is_confined(PS_MIGRATIONS);
}

#[test]
fn test_registry_passes_the_same_guards() {
    validate_registry(TEST_TRACK).expect("test registry shape");
    assert_track_sql_is_confined(TEST_TRACK);
    assert!(
        PS_MIGRATIONS
            .iter()
            .all(|migration| !migration.description.starts_with("test_")),
        "test migrations never ship in the production registry"
    );
}

#[test]
fn sql_guard_rejects_objects_outside_the_ps_namespace() {
    for sql in [
        "CREATE TABLE widgets (id TEXT PRIMARY KEY NOT NULL);",
        "CREATE TABLE IF NOT EXISTS main.ps_widgets (id TEXT PRIMARY KEY NOT NULL);",
        "CREATE INDEX ps_idx_titles_name ON titles (name);",
        "CREATE UNIQUE INDEX idx_ps_widgets ON ps_widgets (id);",
        "CREATE TABLE ps_widgets (id TEXT PRIMARY KEY NOT NULL, title_id TEXT REFERENCES titles (id));",
        "ALTER TABLE titles ADD COLUMN ps_flag INTEGER;",
        "DROP TABLE IF EXISTS titles;",
        "DROP INDEX idx_titles_name;",
        "CREATE TRIGGER ps_trg AFTER DELETE ON titles BEGIN SELECT 1; END;",
        "INSERT INTO settings_values (id) VALUES ('x');",
        "INSERT OR IGNORE INTO settings_values (id) VALUES ('x');",
        "UPDATE titles SET name = 'x';",
        "DELETE FROM titles;",
        "CREATE VIEW titles_view AS SELECT 1;",
        "CREATE EXTENSION pg_trgm;",
    ] {
        let (violations, _) = ps_sql_check(sql);
        assert!(!violations.is_empty(), "guard accepted: {sql}");
    }
}

#[test]
fn sql_guard_accepts_ps_objects_and_ignores_comments_and_literals() {
    let sql = "-- titles are never touched here\n\
        /* DROP TABLE titles; */\n\
        CREATE TABLE ps_widgets (\n\
            id TEXT PRIMARY KEY NOT NULL,\n\
            parent_id TEXT REFERENCES ps_parents (id) ON DELETE CASCADE ON UPDATE CASCADE,\n\
            note TEXT NOT NULL DEFAULT 'UPDATE titles'\n\
        );\n\
        CREATE INDEX IF NOT EXISTS ps_idx_widgets_parent ON ps_widgets (parent_id);\n\
        INSERT INTO ps_widgets (id, note) VALUES ('x', 'DELETE FROM titles');";
    let (violations, tables) = ps_sql_check(sql);
    assert!(violations.is_empty(), "{violations:?}");
    assert_eq!(tables, ["ps_widgets"]);
}

#[test]
fn registry_validation_refuses_gaps_and_bad_descriptions() {
    let gap = [TEST_GADGETS];
    assert!(validate_registry(&gap).is_err());
    let unordered = [TEST_GADGETS, TEST_WIDGETS];
    assert!(validate_registry(&unordered).is_err());
    let bad_description = [PsMigration {
        description: "Test Widgets",
        ..TEST_WIDGETS
    }];
    assert!(validate_registry(&bad_description).is_err());
    validate_registry(&[]).expect("an empty registry is valid");
}

// ---------------------------------------------------------------------------
// Checksums
// ---------------------------------------------------------------------------

#[test]
fn checksum_encoding_is_stable() {
    // Fixed by an independent BLAKE3 implementation over the documented
    // encoding. If this changes, every installed ledger stops matching.
    assert_eq!(
        to_hex(&TEST_WIDGETS.checksum()),
        "fe2a80a367903be93a3aac9a78721f83ab4f9dd63fe313cda51a89ac3bcb237c"
    );
    assert_eq!(CHECKSUM_ALGO, "blake3");
}

#[test]
fn checksum_covers_version_description_and_both_engines() {
    let base = TEST_WIDGETS.checksum();
    for changed in [
        PsMigration {
            version: 2,
            ..TEST_WIDGETS
        },
        PsMigration {
            description: "test_widget",
            ..TEST_WIDGETS
        },
        PsMigration {
            sqlite: "CREATE TABLE ps_test_widgets (id TEXT PRIMARY KEY NOT NULL);",
            ..TEST_WIDGETS
        },
        PsMigration {
            postgres: "CREATE TABLE ps_test_widgets (id text PRIMARY KEY NOT NULL);",
            ..TEST_WIDGETS
        },
    ] {
        assert_ne!(changed.checksum(), base, "{changed:?}");
    }
}

#[test]
fn released_migrations_are_immutable() {
    for migration in PS_MIGRATIONS {
        let actual = to_hex(&migration.checksum());
        let released = RELEASED_CHECKSUMS
            .iter()
            .find(|(version, _)| *version == migration.version)
            .map(|(_, checksum)| *checksum);
        assert_eq!(
            released,
            Some(actual.as_str()),
            "{} must be listed in RELEASED_CHECKSUMS as ({}, \"{actual}\"); a released migration never changes",
            migration.key(),
            migration.version
        );
    }
    for (version, _) in RELEASED_CHECKSUMS {
        assert!(
            PS_MIGRATIONS
                .iter()
                .any(|migration| migration.version == *version),
            "released migration {version} was removed from the registry"
        );
    }
}

// ---------------------------------------------------------------------------
// SQLite
// ---------------------------------------------------------------------------

#[tokio::test]
async fn sqlite_fresh_install_runs_the_track_after_upstream() {
    let dir = tempfile::tempdir().expect("scratch directory");
    let path = dir.path().join("fresh.db");
    let services = SqliteServices::new_with_mode(path.to_string_lossy(), MigrationMode::Apply)
        .await
        .expect("fresh install");
    let pool = services.pool();

    assert_eq!(sqlite_ledger(pool).await, registry_rows(PS_MIGRATIONS));
    for table in registered_tables() {
        assert!(sqlite_table_exists(pool, &table).await, "{table} missing");
    }
    assert_eq!(
        sqlite_upstream_max(pool).await,
        upstream_max_version(),
        "the upstream ledger is untouched by the track"
    );
    drop(services);

    SqliteServices::new_with_mode(path.to_string_lossy(), MigrationMode::ValidateOnly)
        .await
        .expect("a fresh install passes validation");
}

#[tokio::test]
async fn sqlite_upgrade_from_upstream_adds_the_track_and_keeps_rows() {
    let dir = tempfile::tempdir().expect("scratch directory");
    let path = dir.path().join("upstream.db");
    let pool = file_pool(&path).await;
    crate::migrations::run_migrations(&pool, MigrationMode::Apply)
        .await
        .expect("upstream-only database");
    sqlx::query(
        "INSERT INTO application_migrations (migration_id, description, applied_at, execution_time_ms)
         VALUES ('ps-track-synthetic', 'synthetic row', '2026-01-01T00:00:00Z', 7)",
    )
    .execute(&pool)
    .await
    .expect("synthetic upstream row");
    assert!(!sqlite_table_exists(&pool, LEDGER_TABLE).await);
    pool.close().await;

    let services = SqliteServices::new_with_mode(path.to_string_lossy(), MigrationMode::Apply)
        .await
        .expect("upgrade from upstream");
    let pool = services.pool();
    assert_eq!(sqlite_ledger(pool).await, registry_rows(PS_MIGRATIONS));
    for table in registered_tables() {
        assert!(sqlite_table_exists(pool, &table).await, "{table} missing");
    }
    let kept: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM application_migrations WHERE migration_id = 'ps-track-synthetic'",
    )
    .fetch_one(pool)
    .await
    .expect("read the synthetic row");
    assert_eq!(kept, 1);
    assert_eq!(sqlite_upstream_max(pool).await, upstream_max_version());
}

#[tokio::test]
async fn sqlite_track_upgrade_applies_each_version_once() {
    let pool = memory_pool().await;
    super::sqlite::run_ps_migrations_with(&pool, MigrationMode::Apply, &TEST_TRACK[..1])
        .await
        .expect("track through version 1");
    assert_eq!(sqlite_ledger(&pool).await, registry_rows(&TEST_TRACK[..1]));
    assert!(sqlite_table_exists(&pool, "ps_test_widgets").await);
    assert!(!sqlite_table_exists(&pool, "ps_test_gadgets").await);
    sqlx::query("INSERT INTO ps_test_widgets (id, name) VALUES ('w1', 'kept')")
        .execute(&pool)
        .await
        .expect("row in version 1 table");

    // Version 1 has no IF NOT EXISTS: running it twice would fail.
    super::sqlite::run_ps_migrations_with(&pool, MigrationMode::Apply, TEST_TRACK)
        .await
        .expect("track through version 2");
    super::sqlite::run_ps_migrations_with(&pool, MigrationMode::Apply, TEST_TRACK)
        .await
        .expect("nothing pending");
    assert_eq!(sqlite_ledger(&pool).await, registry_rows(TEST_TRACK));
    assert!(sqlite_table_exists(&pool, "ps_test_gadgets").await);
    let kept: String = sqlx::query_scalar("SELECT name FROM ps_test_widgets WHERE id = 'w1'")
        .fetch_one(&pool)
        .await
        .expect("row survives the upgrade");
    assert_eq!(kept, "kept");
    super::sqlite::run_ps_migrations_with(&pool, MigrationMode::ValidateOnly, TEST_TRACK)
        .await
        .expect("an up-to-date ledger validates");
}

#[tokio::test]
async fn sqlite_track_survives_a_later_upstream_migration() {
    let dir = tempfile::tempdir().expect("scratch directory");
    let path = dir.path().join("coexist.db");
    let pool = file_pool(&path).await;
    let bundle = crate::migrations::load_source_migration_catalog().expect("source catalog");
    let max = bundle.catalog.max_version();
    crate::migrations::replay_catalog_into_fresh_db(
        &pool,
        &bundle.catalog,
        &bundle.payload_bytes,
        Some(max - 1),
        true,
    )
    .await
    .expect("upstream through its previous release");
    super::sqlite::run_ps_migrations(&pool, MigrationMode::Apply)
        .await
        .expect("track before the newest upstream migration");
    sqlx::raw_sql(
        "CREATE TABLE ps_test_probe (id TEXT PRIMARY KEY NOT NULL);
         INSERT INTO ps_test_probe (id) VALUES ('kept');",
    )
    .execute(&pool)
    .await
    .expect("ps_ data present before the upstream migration");
    assert_eq!(sqlite_upstream_max(&pool).await, max - 1);
    pool.close().await;

    let services = SqliteServices::new_with_mode(path.to_string_lossy(), MigrationMode::Apply)
        .await
        .expect("upstream applies its newest migration over ps_ objects");
    let pool = services.pool();
    assert_eq!(sqlite_upstream_max(pool).await, max);
    assert_eq!(sqlite_ledger(pool).await, registry_rows(PS_MIGRATIONS));
    let kept: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM ps_test_probe WHERE id = 'kept'")
        .fetch_one(pool)
        .await
        .expect("read the probe");
    assert_eq!(kept, 1);
    drop(services);

    SqliteServices::new_with_mode(path.to_string_lossy(), MigrationMode::ValidateOnly)
        .await
        .expect("both tracks validate");
}

#[tokio::test]
async fn sqlite_tampered_ledger_stops_the_run_without_repair() {
    let pool = memory_pool().await;
    super::sqlite::run_ps_migrations_with(&pool, MigrationMode::Apply, TEST_TRACK)
        .await
        .expect("track applied");
    let original = TEST_WIDGETS.checksum();

    let cases: [(&str, &str, &str); 3] = [
        (
            "UPDATE ps_schema_migrations SET checksum = X'00' WHERE version = 1",
            DATASTORE_MIGRATION_CHECKSUM_MISMATCH,
            "ps_0001_test_widgets",
        ),
        (
            "UPDATE ps_schema_migrations SET checksum_algo = 'sha384' WHERE version = 1",
            DATASTORE_MIGRATION_CHECKSUM_MISMATCH,
            "ps_0001_test_widgets",
        ),
        (
            "UPDATE ps_schema_migrations SET description = 'test_gizmos' WHERE version = 1",
            DATASTORE_MIGRATION_CHECKSUM_MISMATCH,
            "ps_0001_test_gizmos",
        ),
    ];
    for (tamper, reason, key) in cases {
        sqlx::query(tamper).execute(&pool).await.expect(tamper);
        for mode in [MigrationMode::Apply, MigrationMode::ValidateOnly] {
            let error = super::sqlite::run_ps_migrations_with(&pool, mode, TEST_TRACK)
                .await
                .expect_err(tamper);
            assert_ledger_refusal(&error, reason, &[key]);
        }
        assert!(sqlite_table_exists(&pool, "ps_test_widgets").await);
        assert!(sqlite_table_exists(&pool, "ps_test_gadgets").await);
        assert_eq!(
            sqlite_ledger(&pool).await.len(),
            2,
            "no ledger row is removed"
        );
        sqlx::query(
            "UPDATE ps_schema_migrations
                SET checksum = ?1, checksum_algo = 'blake3', description = 'test_widgets'
              WHERE version = 1",
        )
        .bind(&original)
        .execute(&pool)
        .await
        .expect("restore the ledger row");
        super::sqlite::run_ps_migrations_with(&pool, MigrationMode::ValidateOnly, TEST_TRACK)
            .await
            .expect("restored ledger validates");
    }

    for (version, description, reason, key) in [
        (
            0,
            "test_ghost",
            DATASTORE_MIGRATION_VERSION_UNKNOWN,
            "ps_0000_test_ghost",
        ),
        (
            3,
            "test_future",
            DATASTORE_MIGRATION_VERSION_TOO_NEW,
            "ps_0003_test_future",
        ),
    ] {
        sqlx::query(
            "INSERT INTO ps_schema_migrations (version, description, checksum, checksum_algo, execution_time)
             VALUES (?1, ?2, X'00', 'blake3', 0)",
        )
        .bind(version)
        .bind(description)
        .execute(&pool)
        .await
        .expect("foreign ledger row");
        let error = super::sqlite::run_ps_migrations_with(&pool, MigrationMode::Apply, TEST_TRACK)
            .await
            .expect_err(description);
        assert_ledger_refusal(&error, reason, &[key]);
        let still_there: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM ps_schema_migrations WHERE version = ?1")
                .bind(version)
                .fetch_one(&pool)
                .await
                .expect("read the foreign row");
        assert_eq!(still_there, 1, "the runner never repairs the ledger");
        sqlx::query("DELETE FROM ps_schema_migrations WHERE version = ?1")
            .bind(version)
            .execute(&pool)
            .await
            .expect("remove the foreign row");
    }
}

#[tokio::test]
async fn sqlite_ledger_gap_stops_the_run_before_any_write() {
    let pool = memory_pool().await;
    super::sqlite::run_ps_migrations_with(&pool, MigrationMode::Apply, TEST_TRACK)
        .await
        .expect("track applied");
    sqlx::query("DELETE FROM ps_schema_migrations WHERE version = 1")
        .execute(&pool)
        .await
        .expect("open a gap below version 2");
    for mode in [MigrationMode::Apply, MigrationMode::ValidateOnly] {
        let error = super::sqlite::run_ps_migrations_with(&pool, mode, TEST_TRACK)
            .await
            .expect_err("a gap is refused");
        assert_gap_refusal(&error, &["ps_0001_test_widgets"]);
    }
    assert_eq!(
        sqlite_ledger(&pool).await,
        vec![(2, "test_gadgets".to_string())],
        "the runner neither reapplies nor repairs version 1"
    );
    assert!(sqlite_table_exists(&pool, "ps_test_widgets").await);
}

#[tokio::test]
async fn sqlite_validate_only_refuses_pending_migrations_without_writing() {
    let pool = memory_pool().await;
    let error =
        super::sqlite::run_ps_migrations_with(&pool, MigrationMode::ValidateOnly, TEST_TRACK)
            .await
            .expect_err("pending track");
    assert_pending_refusal(&error, &["ps_0001_test_widgets", "ps_0002_test_gadgets"]);
    assert!(
        !sqlite_table_exists(&pool, LEDGER_TABLE).await,
        "validation never creates the ledger"
    );

    super::sqlite::run_ps_migrations_with(&pool, MigrationMode::Apply, &TEST_TRACK[..1])
        .await
        .expect("track through version 1");
    let error =
        super::sqlite::run_ps_migrations_with(&pool, MigrationMode::ValidateOnly, TEST_TRACK)
            .await
            .expect_err("version 2 pending");
    assert_pending_refusal(&error, &["ps_0002_test_gadgets"]);
    assert!(!sqlite_table_exists(&pool, "ps_test_gadgets").await);

    super::sqlite::run_ps_migrations_with(&pool, MigrationMode::ValidateOnly, &[])
        .await
        .expect_err("a ledger row the empty registry does not know");
}

#[tokio::test]
async fn sqlite_failed_migration_rolls_back_its_table_and_ledger_row() {
    let pool = memory_pool().await;
    let error = super::sqlite::run_ps_migrations_with(
        &pool,
        MigrationMode::Apply,
        &[TEST_WIDGETS, TEST_BROKEN],
    )
    .await
    .expect_err("version 2 fails");
    assert_apply_failure(&error, 2, "ps_0002_test_broken");
    assert_eq!(sqlite_ledger(&pool).await, registry_rows(&[TEST_WIDGETS]));
    assert!(sqlite_table_exists(&pool, "ps_test_widgets").await);
    assert!(
        !sqlite_table_exists(&pool, "ps_test_broken").await,
        "the failed migration leaves nothing behind"
    );
}

// ---------------------------------------------------------------------------
// PostgreSQL
// ---------------------------------------------------------------------------

/// One isolated schema of the test database, dropped at the end of the test.
struct PgScratch {
    admin: sqlx::PgPool,
    schema: String,
    url: String,
}

impl PgScratch {
    async fn create(test: &str) -> Option<Self> {
        let Some(raw_url) = std::env::var("SCRYER_TEST_POSTGRES_URL")
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
        else {
            eprintln!(
                "skipped {test}: SCRYER_TEST_POSTGRES_URL must name an isolated test database"
            );
            return None;
        };
        let admin = sqlx::PgPool::connect(&raw_url)
            .await
            .expect("connect to the PostgreSQL test database");
        let schema = format!("ps_track_{}", uuid::Uuid::new_v4().simple());
        sqlx::query(sqlx::AssertSqlSafe(format!("CREATE SCHEMA {schema}")))
            .execute(&admin)
            .await
            .expect("create the test schema");
        let mut url = url::Url::parse(&raw_url).expect("PostgreSQL test URL");
        url.query_pairs_mut()
            .append_pair("options", &format!("-csearch_path={schema}"));
        Some(Self {
            admin,
            schema,
            url: url.to_string(),
        })
    }

    async fn pool(&self) -> sqlx::PgPool {
        sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect(&self.url)
            .await
            .expect("connect to the test schema")
    }

    /// A one-connection pool whose sessions carry `application_name`, so the
    /// test can find them in `pg_stat_activity`.
    async fn named_pool(&self, application_name: &str) -> sqlx::PgPool {
        let options = self
            .url
            .parse::<sqlx::postgres::PgConnectOptions>()
            .expect("PostgreSQL test URL")
            .application_name(application_name);
        sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .expect("connect to the test schema")
    }

    async fn finish(self) {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "DROP SCHEMA {} CASCADE",
            self.schema
        )))
        .execute(&self.admin)
        .await
        .expect("drop the test schema");
        self.admin.close().await;
    }
}

async fn pg_ledger(pool: &sqlx::PgPool) -> Vec<(i64, String)> {
    sqlx::query_as("SELECT version, description FROM ps_schema_migrations ORDER BY version")
        .fetch_all(pool)
        .await
        .expect("read the PrimeScryer ledger")
}

async fn pg_table_exists(pool: &sqlx::PgPool, table: &str) -> bool {
    sqlx::query_scalar(
        "SELECT EXISTS (
            SELECT 1 FROM information_schema.tables
             WHERE table_schema = current_schema() AND table_name = $1
        )",
    )
    .bind(table)
    .fetch_one(pool)
    .await
    .expect("read information_schema")
}

async fn pg_upstream_max(pool: &sqlx::PgPool) -> i64 {
    sqlx::query_scalar("SELECT MAX(version) FROM _sqlx_migrations")
        .fetch_one(pool)
        .await
        .expect("read the upstream ledger")
}

#[tokio::test]
async fn postgres_fresh_install_runs_the_track_after_upstream() {
    let Some(scratch) =
        PgScratch::create("postgres_fresh_install_runs_the_track_after_upstream").await
    else {
        return;
    };
    let services =
        crate::postgres::PostgresServices::new_with_mode(&scratch.url, MigrationMode::Apply)
            .await
            .expect("fresh install");
    let pool = services.pool();
    assert_eq!(pg_ledger(pool).await, registry_rows(PS_MIGRATIONS));
    for table in registered_tables() {
        assert!(pg_table_exists(pool, &table).await, "{table} missing");
    }
    assert_eq!(pg_upstream_max(pool).await, upstream_max_version());
    pool.close().await;

    let validated =
        crate::postgres::PostgresServices::new_with_mode(&scratch.url, MigrationMode::ValidateOnly)
            .await
            .expect("a fresh install passes validation");
    validated.pool().close().await;
    scratch.finish().await;
}

#[tokio::test]
async fn postgres_upgrade_from_upstream_adds_the_track_and_keeps_rows() {
    let Some(scratch) =
        PgScratch::create("postgres_upgrade_from_upstream_adds_the_track_and_keeps_rows").await
    else {
        return;
    };
    let pool = scratch.pool().await;
    crate::postgres::replay_source_catalog_for_fresh_install(&pool, None)
        .await
        .expect("upstream-only database");
    sqlx::query(
        "INSERT INTO application_migrations (migration_id, description, applied_at, execution_time_ms)
         VALUES ('ps-track-synthetic', 'synthetic row', NOW(), 7)",
    )
    .execute(&pool)
    .await
    .expect("synthetic upstream row");
    assert!(!pg_table_exists(&pool, LEDGER_TABLE).await);
    pool.close().await;

    let services =
        crate::postgres::PostgresServices::new_with_mode(&scratch.url, MigrationMode::Apply)
            .await
            .expect("upgrade from upstream");
    let pool = services.pool();
    assert_eq!(pg_ledger(pool).await, registry_rows(PS_MIGRATIONS));
    for table in registered_tables() {
        assert!(pg_table_exists(pool, &table).await, "{table} missing");
    }
    let kept: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM application_migrations WHERE migration_id = 'ps-track-synthetic'",
    )
    .fetch_one(pool)
    .await
    .expect("read the synthetic row");
    assert_eq!(kept, 1);
    assert_eq!(pg_upstream_max(pool).await, upstream_max_version());
    pool.close().await;
    scratch.finish().await;
}

#[tokio::test]
async fn postgres_track_upgrade_applies_each_version_once() {
    let Some(scratch) = PgScratch::create("postgres_track_upgrade_applies_each_version_once").await
    else {
        return;
    };
    let pool = scratch.pool().await;
    super::postgres::run_ps_migrations_with(&pool, MigrationMode::Apply, &TEST_TRACK[..1])
        .await
        .expect("track through version 1");
    assert_eq!(pg_ledger(&pool).await, registry_rows(&TEST_TRACK[..1]));
    assert!(pg_table_exists(&pool, "ps_test_widgets").await);
    assert!(!pg_table_exists(&pool, "ps_test_gadgets").await);
    sqlx::query("INSERT INTO ps_test_widgets (id, name) VALUES ('w1', 'kept')")
        .execute(&pool)
        .await
        .expect("row in version 1 table");

    super::postgres::run_ps_migrations_with(&pool, MigrationMode::Apply, TEST_TRACK)
        .await
        .expect("track through version 2");
    super::postgres::run_ps_migrations_with(&pool, MigrationMode::Apply, TEST_TRACK)
        .await
        .expect("nothing pending");
    assert_eq!(pg_ledger(&pool).await, registry_rows(TEST_TRACK));
    assert!(pg_table_exists(&pool, "ps_test_gadgets").await);
    let kept: String = sqlx::query_scalar("SELECT name FROM ps_test_widgets WHERE id = 'w1'")
        .fetch_one(&pool)
        .await
        .expect("row survives the upgrade");
    assert_eq!(kept, "kept");
    super::postgres::run_ps_migrations_with(&pool, MigrationMode::ValidateOnly, TEST_TRACK)
        .await
        .expect("an up-to-date ledger validates");
    pool.close().await;
    scratch.finish().await;
}

#[tokio::test]
async fn postgres_two_instances_apply_a_first_run_once() {
    let Some(scratch) = PgScratch::create("postgres_two_instances_apply_a_first_run_once").await
    else {
        return;
    };
    // The test holds the migration lock, so both instances queue behind it
    // before either reads the ledger.
    let holder = scratch.pool().await;
    let mut lock = holder.begin().await.expect("begin the lock holder");
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(super::postgres::MIGRATION_LOCK_KEY)
        .execute(&mut *lock)
        .await
        .expect("take the migration lock");

    let names = vec![
        format!("{}_a", scratch.schema),
        format!("{}_b", scratch.schema),
    ];
    let mut runners = Vec::new();
    for name in &names {
        let pool = scratch.named_pool(name).await;
        runners.push(tokio::spawn(async move {
            let result =
                super::postgres::run_ps_migrations_with(&pool, MigrationMode::Apply, TEST_TRACK)
                    .await;
            pool.close().await;
            result
        }));
    }

    // Barrier: both instances wait on the advisory lock.
    tokio::time::timeout(std::time::Duration::from_secs(120), async {
        loop {
            let waiting: i64 = sqlx::query_scalar(
                "SELECT COUNT(*)
                   FROM pg_locks l
                   JOIN pg_stat_activity a ON a.pid = l.pid
                  WHERE l.locktype = 'advisory'
                    AND NOT l.granted
                    AND a.application_name = ANY($1)",
            )
            .bind(&names)
            .fetch_one(&holder)
            .await
            .expect("read pg_locks");
            if waiting == 2 {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("both instances queue on the migration lock");
    lock.rollback().await.expect("release the migration lock");

    for runner in runners {
        tokio::time::timeout(std::time::Duration::from_secs(120), runner)
            .await
            .expect("the instance finishes")
            .expect("the instance task completes")
            .expect("both instances succeed");
    }
    assert_eq!(pg_ledger(&holder).await, registry_rows(TEST_TRACK));
    assert!(pg_table_exists(&holder, "ps_test_widgets").await);
    assert!(pg_table_exists(&holder, "ps_test_gadgets").await);
    holder.close().await;
    scratch.finish().await;
}

#[tokio::test]
async fn postgres_track_survives_a_later_upstream_migration() {
    let Some(scratch) =
        PgScratch::create("postgres_track_survives_a_later_upstream_migration").await
    else {
        return;
    };
    let pool = scratch.pool().await;
    let bundle = crate::migrations::load_source_migration_catalog().expect("source catalog");
    let max = bundle.catalog.max_version();
    crate::postgres::replay_catalog_into_fresh_db(
        &pool,
        &bundle.catalog,
        &bundle.payload_bytes,
        Some(max - 1),
    )
    .await
    .expect("upstream through its previous release");
    super::postgres::run_ps_migrations(&pool, MigrationMode::Apply)
        .await
        .expect("track before the newest upstream migration");
    sqlx::raw_sql(
        "CREATE TABLE ps_test_probe (id text PRIMARY KEY NOT NULL);
         INSERT INTO ps_test_probe (id) VALUES ('kept');",
    )
    .execute(&pool)
    .await
    .expect("ps_ data present before the upstream migration");
    assert_eq!(pg_upstream_max(&pool).await, max - 1);
    pool.close().await;

    let services =
        crate::postgres::PostgresServices::new_with_mode(&scratch.url, MigrationMode::Apply)
            .await
            .expect("upstream applies its newest migration over ps_ objects");
    let pool = services.pool();
    assert_eq!(pg_upstream_max(pool).await, max);
    assert_eq!(pg_ledger(pool).await, registry_rows(PS_MIGRATIONS));
    let kept: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM ps_test_probe WHERE id = 'kept'")
        .fetch_one(pool)
        .await
        .expect("read the probe");
    assert_eq!(kept, 1);
    pool.close().await;

    let validated =
        crate::postgres::PostgresServices::new_with_mode(&scratch.url, MigrationMode::ValidateOnly)
            .await
            .expect("both tracks validate");
    validated.pool().close().await;
    scratch.finish().await;
}

#[tokio::test]
async fn postgres_tampered_ledger_stops_the_run_without_repair() {
    let Some(scratch) =
        PgScratch::create("postgres_tampered_ledger_stops_the_run_without_repair").await
    else {
        return;
    };
    let pool = scratch.pool().await;
    super::postgres::run_ps_migrations_with(&pool, MigrationMode::Apply, TEST_TRACK)
        .await
        .expect("track applied");
    let original = TEST_WIDGETS.checksum();

    let cases: [(&str, &str, &str); 3] = [
        (
            "UPDATE ps_schema_migrations SET checksum = '\\x00'::bytea WHERE version = 1",
            DATASTORE_MIGRATION_CHECKSUM_MISMATCH,
            "ps_0001_test_widgets",
        ),
        (
            "UPDATE ps_schema_migrations SET checksum_algo = 'sha384' WHERE version = 1",
            DATASTORE_MIGRATION_CHECKSUM_MISMATCH,
            "ps_0001_test_widgets",
        ),
        (
            "UPDATE ps_schema_migrations SET description = 'test_gizmos' WHERE version = 1",
            DATASTORE_MIGRATION_CHECKSUM_MISMATCH,
            "ps_0001_test_gizmos",
        ),
    ];
    for (tamper, reason, key) in cases {
        sqlx::query(tamper).execute(&pool).await.expect(tamper);
        for mode in [MigrationMode::Apply, MigrationMode::ValidateOnly] {
            let error = super::postgres::run_ps_migrations_with(&pool, mode, TEST_TRACK)
                .await
                .expect_err(tamper);
            assert_ledger_refusal(&error, reason, &[key]);
        }
        assert!(pg_table_exists(&pool, "ps_test_widgets").await);
        assert!(pg_table_exists(&pool, "ps_test_gadgets").await);
        assert_eq!(pg_ledger(&pool).await.len(), 2, "no ledger row is removed");
        sqlx::query(
            "UPDATE ps_schema_migrations
                SET checksum = $1, checksum_algo = 'blake3', description = 'test_widgets'
              WHERE version = 1",
        )
        .bind(&original)
        .execute(&pool)
        .await
        .expect("restore the ledger row");
        super::postgres::run_ps_migrations_with(&pool, MigrationMode::ValidateOnly, TEST_TRACK)
            .await
            .expect("restored ledger validates");
    }

    // The upstream PostgreSQL runner ignores unknown versions below its
    // maximum; this track refuses them like SQLite does.
    for (version, description, reason, key) in [
        (
            0_i64,
            "test_ghost",
            DATASTORE_MIGRATION_VERSION_UNKNOWN,
            "ps_0000_test_ghost",
        ),
        (
            3_i64,
            "test_future",
            DATASTORE_MIGRATION_VERSION_TOO_NEW,
            "ps_0003_test_future",
        ),
    ] {
        sqlx::query(
            "INSERT INTO ps_schema_migrations (version, description, checksum, checksum_algo, execution_time)
             VALUES ($1, $2, '\\x00'::bytea, 'blake3', 0)",
        )
        .bind(version)
        .bind(description)
        .execute(&pool)
        .await
        .expect("foreign ledger row");
        let error =
            super::postgres::run_ps_migrations_with(&pool, MigrationMode::Apply, TEST_TRACK)
                .await
                .expect_err(description);
        assert_ledger_refusal(&error, reason, &[key]);
        let still_there: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM ps_schema_migrations WHERE version = $1")
                .bind(version)
                .fetch_one(&pool)
                .await
                .expect("read the foreign row");
        assert_eq!(still_there, 1, "the runner never repairs the ledger");
        sqlx::query("DELETE FROM ps_schema_migrations WHERE version = $1")
            .bind(version)
            .execute(&pool)
            .await
            .expect("remove the foreign row");
    }
    pool.close().await;
    scratch.finish().await;
}

#[tokio::test]
async fn postgres_ledger_gap_stops_the_run_before_any_write() {
    let Some(scratch) =
        PgScratch::create("postgres_ledger_gap_stops_the_run_before_any_write").await
    else {
        return;
    };
    let pool = scratch.pool().await;
    super::postgres::run_ps_migrations_with(&pool, MigrationMode::Apply, TEST_TRACK)
        .await
        .expect("track applied");
    sqlx::query("DELETE FROM ps_schema_migrations WHERE version = 1")
        .execute(&pool)
        .await
        .expect("open a gap below version 2");
    for mode in [MigrationMode::Apply, MigrationMode::ValidateOnly] {
        let error = super::postgres::run_ps_migrations_with(&pool, mode, TEST_TRACK)
            .await
            .expect_err("a gap is refused");
        assert_gap_refusal(&error, &["ps_0001_test_widgets"]);
    }
    assert_eq!(
        pg_ledger(&pool).await,
        vec![(2, "test_gadgets".to_string())],
        "the runner neither reapplies nor repairs version 1"
    );
    assert!(pg_table_exists(&pool, "ps_test_widgets").await);
    pool.close().await;
    scratch.finish().await;
}

#[tokio::test]
async fn postgres_validate_only_refuses_pending_migrations_without_writing() {
    let Some(scratch) =
        PgScratch::create("postgres_validate_only_refuses_pending_migrations_without_writing")
            .await
    else {
        return;
    };
    let pool = scratch.pool().await;
    let error =
        super::postgres::run_ps_migrations_with(&pool, MigrationMode::ValidateOnly, TEST_TRACK)
            .await
            .expect_err("pending track");
    assert_pending_refusal(&error, &["ps_0001_test_widgets", "ps_0002_test_gadgets"]);
    assert!(
        !pg_table_exists(&pool, LEDGER_TABLE).await,
        "validation never creates the ledger"
    );

    super::postgres::run_ps_migrations_with(&pool, MigrationMode::Apply, &TEST_TRACK[..1])
        .await
        .expect("track through version 1");
    let error =
        super::postgres::run_ps_migrations_with(&pool, MigrationMode::ValidateOnly, TEST_TRACK)
            .await
            .expect_err("version 2 pending");
    assert_pending_refusal(&error, &["ps_0002_test_gadgets"]);
    assert!(!pg_table_exists(&pool, "ps_test_gadgets").await);
    pool.close().await;
    scratch.finish().await;
}

#[tokio::test]
async fn postgres_failed_migration_rolls_back_its_table_and_ledger_row() {
    let Some(scratch) =
        PgScratch::create("postgres_failed_migration_rolls_back_its_table_and_ledger_row").await
    else {
        return;
    };
    let pool = scratch.pool().await;
    let error = super::postgres::run_ps_migrations_with(
        &pool,
        MigrationMode::Apply,
        &[TEST_WIDGETS, TEST_BROKEN],
    )
    .await
    .expect_err("version 2 fails");
    assert_apply_failure(&error, 2, "ps_0002_test_broken");
    assert_eq!(pg_ledger(&pool).await, registry_rows(&[TEST_WIDGETS]));
    assert!(pg_table_exists(&pool, "ps_test_widgets").await);
    assert!(
        !pg_table_exists(&pool, "ps_test_broken").await,
        "the failed migration leaves nothing behind"
    );
    pool.close().await;
    scratch.finish().await;
}
