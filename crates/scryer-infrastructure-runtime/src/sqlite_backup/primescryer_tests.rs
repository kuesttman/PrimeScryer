//! PrimeScryer: the real SQLite backup orderers and restore, driven with
//! fixture fork tables. Every database is a fresh file in a tempdir.

use std::collections::{BTreeMap, BTreeSet};

use scryer_application::{
    AppError, BACKUP_BUNDLE_FORK_TABLES_KEPT_FACT, BACKUP_TABLE_CATALOG, BackupBundleStaging,
    BackupCatalog, BackupTableCatalogEntry, BackupTableClassification, PRIMESCRYER_BACKUP_TABLES,
    PRIMESCRYER_OBJECT_PREFIX, PrimeScryerBackupTable,
};
use sqlx::Row;

use super::{
    export_table_part, ordered_export_tables, ordered_restore_tables,
    restore_bundle_parts_into_sqlite_pool, validate_backup_catalog,
};

/// Offers reference sources, so sources must be imported first.
const FORK: &[PrimeScryerBackupTable] = &[
    PrimeScryerBackupTable {
        table: "ps_test_sources",
        references: &[],
    },
    PrimeScryerBackupTable {
        table: "ps_test_offers",
        references: &["ps_test_sources"],
    },
];

const FIXTURE_DDL: &str = "
CREATE TABLE ps_test_sources (
    id TEXT PRIMARY KEY NOT NULL,
    label TEXT NOT NULL
);
CREATE TABLE ps_test_offers (
    id TEXT PRIMARY KEY NOT NULL,
    source_id TEXT NOT NULL REFERENCES ps_test_sources(id) ON DELETE CASCADE
);
";

async fn migrated_pool(temp: &tempfile::TempDir) -> sqlx::SqlitePool {
    let db_path = temp.path().join("primescryer-restore.db");
    scryer_infrastructure_datastore::SqliteServices::new_with_mode(
        format!("sqlite://{}", db_path.display()),
        crate::MigrationMode::Apply,
    )
    .await
    .expect("migrate sqlite schema to head")
    .pool()
    .clone()
}

fn fixture_entries(fork: &[PrimeScryerBackupTable]) -> Vec<BackupTableCatalogEntry> {
    let mut entries = BACKUP_TABLE_CATALOG.to_vec();
    entries.extend(fork.iter().map(|table| BackupTableCatalogEntry {
        table: table.table,
        classification: BackupTableClassification::Export,
    }));
    entries
}

async fn seed_fixture(pool: &sqlx::SqlitePool) {
    sqlx::raw_sql(FIXTURE_DDL).execute(pool).await.unwrap();
    sqlx::raw_sql(
        "INSERT INTO ps_test_sources (id, label) VALUES ('source-a', 'Fixture A');
         INSERT INTO ps_test_offers (id, source_id) VALUES ('offer-a', 'source-a');",
    )
    .execute(pool)
    .await
    .unwrap();
}

/// Writes one part per catalog export table, leaving out `skip`, and returns
/// the row counts a manifest would carry.
async fn export_parts(
    pool: &sqlx::SqlitePool,
    entries: &[BackupTableCatalogEntry],
    skip: &[&str],
    staging: &BackupBundleStaging,
) -> BTreeMap<String, u64> {
    let tables_dir = staging.shared_tables_dir();
    let tables = ordered_export_tables(pool, entries).await.unwrap();
    let mut conn = pool.acquire().await.unwrap();
    let mut counts = BTreeMap::new();
    for table in tables {
        if skip.contains(&table.as_str()) {
            continue;
        }
        let (rows, _) = export_table_part(&mut *conn, &table, &tables_dir)
            .await
            .unwrap();
        counts.insert(table, rows);
    }
    counts
}

async fn ids(pool: &sqlx::SqlitePool, table: &str) -> Vec<String> {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT id FROM {table} ORDER BY id"
    )))
    .fetch_all(pool)
    .await
    .unwrap()
}

async fn add_later_rows(pool: &sqlx::SqlitePool) {
    sqlx::raw_sql(
        "INSERT INTO ps_test_sources (id, label) VALUES ('source-b', 'Fixture B');
         INSERT INTO ps_test_offers (id, source_id) VALUES ('offer-b', 'source-b');",
    )
    .execute(pool)
    .await
    .unwrap();
}

fn position(tables: &[String], table: &str) -> usize {
    tables
        .iter()
        .position(|candidate| candidate == table)
        .unwrap_or_else(|| panic!("{table} is ordered: {tables:?}"))
}

/// Foreign keys of `table` in the live schema, by referenced table.
async fn foreign_keys(pool: &sqlx::SqlitePool, table: &str) -> BTreeSet<String> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "PRAGMA foreign_key_list(\"{table}\")"
    )))
    .fetch_all(pool)
    .await
    .unwrap();
    rows.iter()
        .map(|row| row.try_get::<String, _>("table").unwrap())
        .collect()
}

/// Declared references that differ from the live schema, as
/// `(table, declared, live)`.
async fn reference_mismatches(
    pool: &sqlx::SqlitePool,
    fork: &[PrimeScryerBackupTable],
) -> Vec<(String, BTreeSet<String>, BTreeSet<String>)> {
    let mut mismatches = Vec::new();
    for table in fork {
        let declared = table
            .references
            .iter()
            .map(|referenced| referenced.to_string())
            .collect::<BTreeSet<_>>();
        let live = foreign_keys(pool, table.table).await;
        if declared != live {
            mismatches.push((table.table.to_string(), declared, live));
        }
    }
    mismatches
}

/// The fork tables a migrated database has are exactly the declared ones,
/// and the ledger is declared and ignored by name.
fn assert_migrated_fork_tables_are_declared(application_tables: Vec<String>) {
    let migrated = application_tables
        .into_iter()
        .filter(|table| table.starts_with(PRIMESCRYER_OBJECT_PREFIX))
        .collect::<BTreeSet<_>>();
    let declared = PRIMESCRYER_BACKUP_TABLES
        .iter()
        .map(|table| table.table.to_string())
        .collect::<BTreeSet<_>>();
    assert_eq!(
        migrated, declared,
        "every fork table is declared in PRIMESCRYER_BACKUP_TABLES"
    );
    let ledger = scryer_infrastructure_datastore::ps_migrations::LEDGER_TABLE;
    assert!(
        migrated.contains(ledger),
        "the ledger exists after migrating"
    );
    assert!(
        BACKUP_TABLE_CATALOG
            .iter()
            .any(|entry| entry.table == ledger
                && entry.classification == BackupTableClassification::Ignore),
        "the catalog ignores the ledger"
    );
}

#[tokio::test]
async fn sqlite_backup_catalog_covers_the_migrated_fork_tables() {
    let temp = tempfile::tempdir().unwrap();
    let pool = migrated_pool(&temp).await;
    validate_backup_catalog(&pool, BACKUP_TABLE_CATALOG)
        .await
        .expect("every table the fork's track creates is classified");
    ordered_restore_tables(&pool, BACKUP_TABLE_CATALOG)
        .await
        .expect("the production catalog orders without a cycle");
    assert_eq!(
        reference_mismatches(&pool, PRIMESCRYER_BACKUP_TABLES).await,
        Vec::new(),
        "PRIMESCRYER_BACKUP_TABLES declares the foreign keys the schema has"
    );
    assert_migrated_fork_tables_are_declared(super::application_tables(&pool).await.unwrap());
    pool.close().await;
}

#[tokio::test]
async fn sqlite_declared_fork_references_are_checked_against_the_schema() {
    let temp = tempfile::tempdir().unwrap();
    let pool = migrated_pool(&temp).await;
    seed_fixture(&pool).await;
    assert_eq!(reference_mismatches(&pool, FORK).await, Vec::new());
    let undeclared = [
        FORK[0],
        PrimeScryerBackupTable {
            table: "ps_test_offers",
            references: &[],
        },
    ];
    assert_eq!(
        reference_mismatches(&pool, &undeclared).await,
        vec![(
            "ps_test_offers".to_string(),
            BTreeSet::new(),
            BTreeSet::from(["ps_test_sources".to_string()])
        )],
        "a missing declaration is caught"
    );
    pool.close().await;
}

#[tokio::test]
async fn sqlite_real_orderers_put_a_fork_parent_before_its_child() {
    let temp = tempfile::tempdir().unwrap();
    let pool = migrated_pool(&temp).await;
    seed_fixture(&pool).await;
    let entries = fixture_entries(FORK);
    for ordered in [
        ordered_export_tables(&pool, &entries).await.unwrap(),
        ordered_restore_tables(&pool, &entries).await.unwrap(),
    ] {
        assert!(
            position(&ordered, "ps_test_sources") < position(&ordered, "ps_test_offers"),
            "parent before child: {ordered:?}"
        );
    }
    pool.close().await;
}

#[tokio::test]
async fn sqlite_real_orderer_refuses_a_fork_cycle() {
    let temp = tempfile::tempdir().unwrap();
    let pool = migrated_pool(&temp).await;
    sqlx::raw_sql(
        "CREATE TABLE ps_test_cycle_a (id TEXT PRIMARY KEY NOT NULL, b_id TEXT REFERENCES ps_test_cycle_b(id));
         CREATE TABLE ps_test_cycle_b (id TEXT PRIMARY KEY NOT NULL, a_id TEXT REFERENCES ps_test_cycle_a(id));",
    )
    .execute(&pool)
    .await
    .unwrap();
    let cycle = [
        PrimeScryerBackupTable {
            table: "ps_test_cycle_a",
            references: &["ps_test_cycle_b"],
        },
        PrimeScryerBackupTable {
            table: "ps_test_cycle_b",
            references: &["ps_test_cycle_a"],
        },
    ];
    let entries = fixture_entries(&cycle);
    assert!(ordered_restore_tables(&pool, &entries).await.is_err());
    assert!(ordered_export_tables(&pool, &entries).await.is_err());
    pool.close().await;
}

#[tokio::test]
async fn sqlite_restore_of_a_bundle_without_fork_tables_keeps_their_rows() {
    let temp = tempfile::tempdir().unwrap();
    let pool = migrated_pool(&temp).await;
    seed_fixture(&pool).await;
    let entries = fixture_entries(FORK);
    let catalog = BackupCatalog {
        tables: &entries,
        primescryer_tables: FORK,
    };
    let staging = BackupBundleStaging::new().unwrap();
    let counts = export_parts(
        &pool,
        &entries,
        &["ps_test_sources", "ps_test_offers"],
        &staging,
    )
    .await;
    add_later_rows(&pool).await;

    restore_bundle_parts_into_sqlite_pool(
        &pool,
        &counts,
        None,
        &staging.shared_tables_dir().path(),
        catalog,
    )
    .await
    .expect("a bundle without fork tables restores");

    assert_eq!(
        ids(&pool, "ps_test_sources").await,
        ["source-a", "source-b"]
    );
    assert_eq!(ids(&pool, "ps_test_offers").await, ["offer-a", "offer-b"]);
    pool.close().await;
}

#[tokio::test]
async fn sqlite_restore_refuses_a_fork_child_without_its_parent() {
    let temp = tempfile::tempdir().unwrap();
    let pool = migrated_pool(&temp).await;
    seed_fixture(&pool).await;
    let entries = fixture_entries(FORK);
    let catalog = BackupCatalog {
        tables: &entries,
        primescryer_tables: FORK,
    };
    let staging = BackupBundleStaging::new().unwrap();
    let counts = export_parts(&pool, &entries, &["ps_test_sources"], &staging).await;
    add_later_rows(&pool).await;

    let error: AppError = restore_bundle_parts_into_sqlite_pool(
        &pool,
        &counts,
        None,
        &staging.shared_tables_dir().path(),
        catalog,
    )
    .await
    .expect_err("a child without its parent is refused");
    assert_eq!(
        error.validation_reason(),
        Some(
            scryer_application::error_reasons::security::BACKUP_BUNDLE_FORK_TABLES_SPLIT_FOREIGN_KEY
        )
    );
    assert!(
        error
            .refusal_facts()
            .iter()
            .any(|fact| fact.key == BACKUP_BUNDLE_FORK_TABLES_KEPT_FACT)
    );
    assert_eq!(
        ids(&pool, "ps_test_sources").await,
        ["source-a", "source-b"]
    );
    assert_eq!(ids(&pool, "ps_test_offers").await, ["offer-a", "offer-b"]);
    pool.close().await;
}

#[tokio::test]
async fn sqlite_restore_of_a_full_bundle_clears_and_reimports_fork_tables() {
    let temp = tempfile::tempdir().unwrap();
    let pool = migrated_pool(&temp).await;
    seed_fixture(&pool).await;
    let entries = fixture_entries(FORK);
    let catalog = BackupCatalog {
        tables: &entries,
        primescryer_tables: FORK,
    };
    let staging = BackupBundleStaging::new().unwrap();
    let counts = export_parts(&pool, &entries, &[], &staging).await;
    assert_eq!(counts.get("ps_test_offers"), Some(&1));
    add_later_rows(&pool).await;

    restore_bundle_parts_into_sqlite_pool(
        &pool,
        &counts,
        None,
        &staging.shared_tables_dir().path(),
        catalog,
    )
    .await
    .expect("a full bundle restores");

    assert_eq!(ids(&pool, "ps_test_sources").await, ["source-a"]);
    assert_eq!(ids(&pool, "ps_test_offers").await, ["offer-a"]);
    pool.close().await;
}
