//! PrimeScryer: the real PostgreSQL backup orderers and restore, driven with
//! fixture fork tables and with the catalog tables of migration 0001. Each
//! test migrates its own schema in the database `SCRYER_TEST_POSTGRES_URL`
//! names and drops it at the end.

use std::collections::{BTreeMap, BTreeSet};

use scryer_application::{
    AppError, BACKUP_BUNDLE_FORK_TABLES_KEPT_FACT, BACKUP_TABLE_CATALOG, BackupBundleStaging,
    BackupCatalog, BackupTableCatalogEntry, BackupTableClassification, PRIMESCRYER_BACKUP_TABLES,
    PRIMESCRYER_OBJECT_PREFIX, PrimeScryerBackupTable,
};
use sqlx::Row;
use sqlx::postgres::PgPool;

use super::{
    export_table_part, ordered_export_tables, ordered_restore_tables,
    restore_bundle_parts_into_postgres_pool, validate_backup_catalog,
};
use crate::sqlite_backup::primescryer_tests as sqlite_side;

/// Offers reference sources, so sources must be imported first.
const FORK: &[PrimeScryerBackupTable] = &[
    PrimeScryerBackupTable {
        table: "ps_test_sources",
        references: &[],
        instants: &[],
    },
    PrimeScryerBackupTable {
        table: "ps_test_offers",
        references: &["ps_test_sources"],
        instants: &[],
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

/// One migrated schema of its own.
struct Scratch {
    admin: PgPool,
    schema: String,
    services: crate::postgres::PostgresServices,
}

impl Scratch {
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
        let admin = PgPool::connect(&raw_url)
            .await
            .expect("connect to the PostgreSQL test database");
        let schema = format!("ps_backup_{}", scryer_domain::Id::new().0.replace('-', "_"));
        sqlx::query(sqlx::AssertSqlSafe(format!("CREATE SCHEMA {schema}")))
            .execute(&admin)
            .await
            .expect("create the test schema");
        let mut url = url::Url::parse(&raw_url).expect("PostgreSQL test URL");
        url.query_pairs_mut()
            .append_pair("options", &format!("-csearch_path={schema}"));
        let services = crate::postgres::PostgresServices::new_with_mode(
            url.as_str(),
            crate::MigrationMode::Apply,
        )
        .await
        .expect("migrate the test schema to head");
        Some(Self {
            admin,
            schema,
            services,
        })
    }

    fn pool(&self) -> &PgPool {
        self.services.pool()
    }

    async fn finish(self) {
        self.services.pool().close().await;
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

fn fixture_entries(fork: &[PrimeScryerBackupTable]) -> Vec<BackupTableCatalogEntry> {
    let mut entries = BACKUP_TABLE_CATALOG.to_vec();
    entries.extend(fork.iter().map(|table| BackupTableCatalogEntry {
        table: table.table,
        classification: BackupTableClassification::Export,
    }));
    entries
}

async fn seed_fixture(pool: &PgPool) {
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
    pool: &PgPool,
    entries: &[BackupTableCatalogEntry],
    skip: &[&str],
    staging: &BackupBundleStaging,
) -> BTreeMap<String, u64> {
    let tables_dir = staging.shared_tables_dir();
    let tables = ordered_export_tables(pool, entries).await.unwrap();
    let mut tx = pool.begin().await.unwrap();
    let mut counts = BTreeMap::new();
    for table in tables {
        if skip.contains(&table.as_str()) {
            continue;
        }
        let (rows, _) = export_table_part(&mut tx, &table, &tables_dir)
            .await
            .unwrap();
        counts.insert(table, rows);
    }
    tx.rollback().await.unwrap();
    counts
}

async fn ids(pool: &PgPool, table: &str) -> Vec<String> {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT id FROM {table} ORDER BY id"
    )))
    .fetch_all(pool)
    .await
    .unwrap()
}

async fn add_later_rows(pool: &PgPool) {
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
async fn foreign_keys(pool: &PgPool, table: &str) -> BTreeSet<String> {
    let rows = sqlx::query(
        "SELECT DISTINCT ccu.table_name AS referenced_table
           FROM information_schema.table_constraints tc
           JOIN information_schema.constraint_column_usage ccu
             ON ccu.constraint_name = tc.constraint_name
            AND ccu.table_schema = tc.table_schema
          WHERE tc.constraint_type = 'FOREIGN KEY'
            AND tc.table_schema = current_schema()
            AND tc.table_name = $1",
    )
    .bind(table)
    .fetch_all(pool)
    .await
    .unwrap();
    rows.iter()
        .map(|row| row.try_get::<String, _>("referenced_table").unwrap())
        .collect()
}

/// Declared references that differ from the live schema, as
/// `(table, declared, live)`.
async fn reference_mismatches(
    pool: &PgPool,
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
async fn postgres_backup_catalog_covers_the_migrated_fork_tables() {
    let Some(scratch) =
        Scratch::create("postgres_backup_catalog_covers_the_migrated_fork_tables").await
    else {
        return;
    };
    let pool = scratch.pool();
    validate_backup_catalog(pool, BACKUP_TABLE_CATALOG)
        .await
        .expect("every table the fork's track creates is classified");
    ordered_restore_tables(pool, BACKUP_TABLE_CATALOG)
        .await
        .expect("the production catalog orders without a cycle");
    assert_eq!(
        reference_mismatches(pool, PRIMESCRYER_BACKUP_TABLES).await,
        Vec::new(),
        "PRIMESCRYER_BACKUP_TABLES declares the foreign keys the schema has"
    );
    assert_migrated_fork_tables_are_declared(super::application_tables(pool).await.unwrap());
    scratch.finish().await;
}

#[tokio::test]
async fn postgres_declared_fork_references_are_checked_against_the_schema() {
    let Some(scratch) =
        Scratch::create("postgres_declared_fork_references_are_checked_against_the_schema").await
    else {
        return;
    };
    let pool = scratch.pool();
    seed_fixture(pool).await;
    assert_eq!(reference_mismatches(pool, FORK).await, Vec::new());
    let undeclared = [
        FORK[0],
        PrimeScryerBackupTable {
            table: "ps_test_offers",
            references: &[],
            instants: &[],
        },
    ];
    assert_eq!(
        reference_mismatches(pool, &undeclared).await,
        vec![(
            "ps_test_offers".to_string(),
            BTreeSet::new(),
            BTreeSet::from(["ps_test_sources".to_string()])
        )],
        "a missing declaration is caught"
    );
    scratch.finish().await;
}

#[tokio::test]
async fn postgres_real_orderers_put_a_fork_parent_before_its_child() {
    let Some(scratch) =
        Scratch::create("postgres_real_orderers_put_a_fork_parent_before_its_child").await
    else {
        return;
    };
    let pool = scratch.pool();
    seed_fixture(pool).await;
    let entries = fixture_entries(FORK);
    for ordered in [
        ordered_export_tables(pool, &entries).await.unwrap(),
        ordered_restore_tables(pool, &entries).await.unwrap(),
    ] {
        assert!(
            position(&ordered, "ps_test_sources") < position(&ordered, "ps_test_offers"),
            "parent before child: {ordered:?}"
        );
    }
    scratch.finish().await;
}

#[tokio::test]
async fn postgres_real_orderer_refuses_a_fork_cycle() {
    let Some(scratch) = Scratch::create("postgres_real_orderer_refuses_a_fork_cycle").await else {
        return;
    };
    let pool = scratch.pool();
    sqlx::raw_sql(
        "CREATE TABLE ps_test_cycle_a (id TEXT PRIMARY KEY NOT NULL, b_id TEXT);
         CREATE TABLE ps_test_cycle_b (id TEXT PRIMARY KEY NOT NULL, a_id TEXT REFERENCES ps_test_cycle_a(id));
         ALTER TABLE ps_test_cycle_a ADD FOREIGN KEY (b_id) REFERENCES ps_test_cycle_b(id);",
    )
    .execute(pool)
    .await
    .unwrap();
    let cycle = [
        PrimeScryerBackupTable {
            table: "ps_test_cycle_a",
            references: &["ps_test_cycle_b"],
            instants: &[],
        },
        PrimeScryerBackupTable {
            table: "ps_test_cycle_b",
            references: &["ps_test_cycle_a"],
            instants: &[],
        },
    ];
    let entries = fixture_entries(&cycle);
    assert!(ordered_restore_tables(pool, &entries).await.is_err());
    assert!(ordered_export_tables(pool, &entries).await.is_err());
    scratch.finish().await;
}

#[tokio::test]
async fn postgres_restore_of_a_bundle_without_fork_tables_keeps_their_rows() {
    let Some(scratch) =
        Scratch::create("postgres_restore_of_a_bundle_without_fork_tables_keeps_their_rows").await
    else {
        return;
    };
    let pool = scratch.pool();
    seed_fixture(pool).await;
    let entries = fixture_entries(FORK);
    let catalog = BackupCatalog {
        tables: &entries,
        primescryer_tables: FORK,
    };
    let staging = BackupBundleStaging::new().unwrap();
    let counts = export_parts(
        pool,
        &entries,
        &["ps_test_sources", "ps_test_offers"],
        &staging,
    )
    .await;
    add_later_rows(pool).await;

    restore_bundle_parts_into_postgres_pool(
        pool,
        &counts,
        None,
        &staging.shared_tables_dir().path(),
        catalog,
    )
    .await
    .expect("a bundle without fork tables restores");

    assert_eq!(ids(pool, "ps_test_sources").await, ["source-a", "source-b"]);
    assert_eq!(ids(pool, "ps_test_offers").await, ["offer-a", "offer-b"]);
    scratch.finish().await;
}

#[tokio::test]
async fn postgres_restore_prunes_orphaned_missing_inventory_editorial() {
    use crate::sqlite_backup::primescryer_tests::{
        EDITORIAL_KEYS, EDITORIAL_REVIEWS, EDITORIAL_ROWS, EDITORIAL_TABLES, EDITORIAL_TITLES,
        LOCAL_EDITORIAL_TITLES,
    };

    let Some(scratch) =
        Scratch::create("postgres_restore_prunes_orphaned_missing_inventory_editorial").await
    else {
        return;
    };
    let pool = scratch.pool();
    sqlx::raw_sql(EDITORIAL_TITLES).execute(pool).await.unwrap();
    for skip in [EDITORIAL_TABLES, &[]] {
        if skip.is_empty() {
            sqlx::raw_sql(EDITORIAL_ROWS).execute(pool).await.unwrap();
        }
        let staging = BackupBundleStaging::new().unwrap();
        let counts = export_parts(pool, BackupCatalog::CURRENT.tables, skip, &staging).await;
        if !skip.is_empty() {
            sqlx::raw_sql(LOCAL_EDITORIAL_TITLES)
                .execute(pool)
                .await
                .unwrap();
            sqlx::raw_sql(EDITORIAL_ROWS).execute(pool).await.unwrap();
        }
        restore_parts(pool, &counts, &staging).await.unwrap();
        let keys: Vec<String> = sqlx::query_scalar(EDITORIAL_KEYS)
            .fetch_all(pool)
            .await
            .unwrap();
        let reviews: Vec<(String, i64)> = sqlx::query_as(EDITORIAL_REVIEWS)
            .fetch_all(pool)
            .await
            .unwrap();
        assert_eq!(keys, ["episode:saved-episode", "movie:saved-movie"]);
        assert_eq!(reviews, [(String::from("gone-file"), 4_000_000_000)]);
        for table in EDITORIAL_TABLES {
            sqlx::query(sqlx::AssertSqlSafe(format!("DELETE FROM {table}")))
                .execute(pool)
                .await
                .unwrap();
        }
    }
    scratch.finish().await;
}

#[tokio::test]
async fn postgres_restore_refuses_a_fork_child_without_its_parent() {
    let Some(scratch) =
        Scratch::create("postgres_restore_refuses_a_fork_child_without_its_parent").await
    else {
        return;
    };
    let pool = scratch.pool();
    seed_fixture(pool).await;
    let entries = fixture_entries(FORK);
    let catalog = BackupCatalog {
        tables: &entries,
        primescryer_tables: FORK,
    };
    let staging = BackupBundleStaging::new().unwrap();
    let counts = export_parts(pool, &entries, &["ps_test_sources"], &staging).await;
    add_later_rows(pool).await;

    let error: AppError = restore_bundle_parts_into_postgres_pool(
        pool,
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
    assert_eq!(ids(pool, "ps_test_sources").await, ["source-a", "source-b"]);
    assert_eq!(ids(pool, "ps_test_offers").await, ["offer-a", "offer-b"]);
    scratch.finish().await;
}

#[tokio::test]
async fn postgres_restore_of_a_full_bundle_clears_and_reimports_fork_tables() {
    let Some(scratch) =
        Scratch::create("postgres_restore_of_a_full_bundle_clears_and_reimports_fork_tables").await
    else {
        return;
    };
    let pool = scratch.pool();
    seed_fixture(pool).await;
    let entries = fixture_entries(FORK);
    let catalog = BackupCatalog {
        tables: &entries,
        primescryer_tables: FORK,
    };
    let staging = BackupBundleStaging::new().unwrap();
    let counts = export_parts(pool, &entries, &[], &staging).await;
    assert_eq!(counts.get("ps_test_offers"), Some(&1));
    add_later_rows(pool).await;

    restore_bundle_parts_into_postgres_pool(
        pool,
        &counts,
        None,
        &staging.shared_tables_dir().path(),
        catalog,
    )
    .await
    .expect("a full bundle restores");

    assert_eq!(ids(pool, "ps_test_sources").await, ["source-a"]);
    assert_eq!(ids(pool, "ps_test_offers").await, ["offer-a"]);
    scratch.finish().await;
}

// ---------------------------------------------------------------------------
// Migration 0001: the catalog tables in a real backup
// ---------------------------------------------------------------------------

const CATALOG_TABLES: [&str; 8] = [
    "ps_catalog_sources",
    "ps_catalog_source_accounts",
    "ps_catalog_source_snapshots",
    "ps_catalog_offers",
    "ps_catalog_matches",
    "ps_catalog_review_decisions",
    "ps_catalog_offer_downloads",
    "ps_catalog_numbering_changes",
];

/// Synthetic rows in every catalog table; no real source, title or path.
const CATALOG_ROWS: &str = r#"
INSERT INTO ps_catalog_sources
    (id, name, adapter, origin, url_encrypted, url_revision, sync_interval_seconds,
     next_sync_at, last_generation, created_by_user_id, created_at, updated_at)
VALUES ('source-a', 'Fonte A', 'm3u', 'url', 'synthetic-ciphertext', 1, 86400,
        '2026-01-02T00:00:00.000Z', 1, 'user-a',
        '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z');
INSERT INTO ps_catalog_source_accounts
    (id, source_id, label, kind, url_encrypted, url_revision, expires_at,
     expires_origin, position, created_at, updated_at)
VALUES ('account-a', 'source-a', 'Main', 'xtream', 'synthetic-ciphertext', 1,
        '2026-02-01T00:00:00.000Z', 'manual', 0,
        '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z');
INSERT INTO ps_catalog_source_snapshots
    (id, source_id, generation, trigger_source, status, url_revision, entries_read,
     entries_accepted, entries_rejected, rejections_json, comparison_status,
     comparison_run, owned_count, missing_count, started_at, completed_at, activated_at)
VALUES ('snapshot-a', 'source-a', 1, 'manual', 'active', 1, 3, 2, 1, '{"bad_line":1}',
        'complete', 1, 1, 1, '2026-01-01T00:00:00.000Z', '2026-01-01T00:01:00.000Z',
        '2026-01-01T00:01:00.000Z');
INSERT INTO ps_catalog_offers
    (id, snapshot_id, source_id, ordinal, offer_key, key_version, duplicate_ordinal, kind,
     title_raw, title_normalized, year, season_number, episode_number, group_title,
     tvg_id, tvg_name, resolution, video_codec, audio_hints_json)
VALUES ('offer-a', 'snapshot-a', 'source-a', 1,
        'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', 1, 1, 'movie',
        'Filme A (2001)', 'filme a', 2001, NULL, NULL, 'Filmes', 'id-a', 'Filme A',
        '1080p', 'hevc', '["aac"]'),
       ('offer-b', 'snapshot-a', 'source-a', 2,
        'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb', 1, 1, 'episode',
        'Serie B S01E02', 'serie b', NULL, 1, 2, NULL, NULL, NULL, NULL, NULL, '[]');
INSERT INTO ps_catalog_matches
    (offer_id, snapshot_id, comparison_run, offer_key, sort_key, verdict, reason_code,
     confidence, target_title_id, target_episode_id, target_facet, candidates_json,
     decision, in_plan, in_review, policy_version, computed_at)
VALUES ('offer-a', 'snapshot-a', 1,
        'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', 'filme a',
        'owned', NULL, 95, 'title-a', NULL, 'movie',
        '[{"title_id":"title-a","score":95,"reason":"exact"}]', 'accept', 0, 0, 'v1',
        '2026-01-01T00:02:00.000Z'),
       ('offer-b', 'snapshot-a', 1,
        'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb', 'serie b',
        'missing', 'CATALOG_COMPARISON_NO_TITLE', 0, NULL, NULL, NULL, '[]', NULL, 1, 0,
        'v1', '2026-01-01T00:02:00.000Z');
INSERT INTO ps_catalog_review_decisions
    (source_id, offer_key, key_version, decision, target_title_id, target_episode_id,
     offer_title, decided_by_user_id, decided_at)
VALUES ('source-a', 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', 1,
        'accept', 'title-a', NULL, 'Filme A (2001)', 'user-a', '2026-01-01T00:03:00.000Z');
INSERT INTO ps_catalog_offer_downloads
    (download_id, source_id, snapshot_id, offer_id, offer_key, offer_key_version,
     target_title_id, target_episode_ids, target_scope_key, output_stem, requested_at, closed_at)
VALUES ('5d03c86e-e2c6-4fa9-a679-2f6a01085b53', 'source-a', 'snapshot-a', 'offer-a',
        'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', 1, 'title-a', '[]',
        'cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc', 'filme_a.2001',
        '2026-01-01T00:04:00.000Z', '2026-01-01T00:08:00.000Z');
INSERT INTO ps_catalog_numbering_changes (id, title_id, bridge_changed, created_episodes)
VALUES ('change-a', 'title-a', 1, '[[1,2]]');
"#;

/// Rows added after the export: a second source with its own snapshot,
/// offer, match and decision.
const LATER_CATALOG_ROWS: &str = r#"
INSERT INTO ps_catalog_sources (id, name, adapter, origin, created_at, updated_at)
VALUES ('source-b', 'Fonte B', 'm3u', 'upload',
        '2026-02-01T00:00:00.000Z', '2026-02-01T00:00:00.000Z');
INSERT INTO ps_catalog_source_snapshots
    (id, source_id, generation, trigger_source, status, url_revision, started_at)
VALUES ('snapshot-b', 'source-b', 1, 'upload', 'building', 0, '2026-02-01T00:00:00.000Z');
INSERT INTO ps_catalog_offers
    (id, snapshot_id, source_id, ordinal, offer_key, key_version, duplicate_ordinal, kind,
     title_raw, title_normalized)
VALUES ('offer-c', 'snapshot-b', 'source-b', 1,
        'cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc', 1, 1, 'unknown',
        'Item C', 'item c');
INSERT INTO ps_catalog_matches
    (offer_id, snapshot_id, comparison_run, offer_key, sort_key, verdict, confidence,
     in_plan, in_review, policy_version, computed_at)
VALUES ('offer-c', 'snapshot-b', 1,
        'cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc', 'item c',
        'uncertain', 40, 0, 1, 'v1', '2026-02-01T00:01:00.000Z');
INSERT INTO ps_catalog_review_decisions
    (source_id, offer_key, key_version, decision, offer_title, decided_by_user_id, decided_at)
VALUES ('source-b', 'cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc', 1,
        'ignore', 'Item C', 'user-a', '2026-02-01T00:02:00.000Z');
"#;

/// Every row of every catalog table, as sorted JSON per table.
async fn catalog_rows(pool: &PgPool) -> BTreeMap<String, Vec<String>> {
    table_rows(pool, CATALOG_TABLES).await
}

async fn table_rows(
    pool: &PgPool,
    tables: impl IntoIterator<Item = &'static str>,
) -> BTreeMap<String, Vec<String>> {
    let mut rows = BTreeMap::new();
    for table in tables {
        let mut values: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT row_to_json(t)::text FROM {table} t"
        )))
        .fetch_all(pool)
        .await
        .unwrap();
        values.sort();
        rows.insert(table.to_string(), values);
    }
    rows
}

#[tokio::test]
async fn postgres_catalog_tables_round_trip_through_a_backup() {
    let Some(scratch) =
        Scratch::create("postgres_catalog_tables_round_trip_through_a_backup").await
    else {
        return;
    };
    let pool = scratch.pool();
    sqlx::raw_sql(CATALOG_ROWS).execute(pool).await.unwrap();
    sqlx::raw_sql(sqlite_side::MERGE_HISTORY_ROWS)
        .execute(pool)
        .await
        .unwrap();
    let tables = CATALOG_TABLES
        .into_iter()
        .chain(sqlite_side::MERGE_HISTORY_TABLES);
    let exported = table_rows(pool, tables.clone()).await;
    let staging = BackupBundleStaging::new().unwrap();
    let counts = export_parts(pool, BACKUP_TABLE_CATALOG, &[], &staging).await;
    for (table, rows) in &exported {
        assert_eq!(counts.get(table), Some(&(rows.len() as u64)), "{table}");
    }
    sqlx::raw_sql(LATER_CATALOG_ROWS)
        .execute(pool)
        .await
        .unwrap();

    sqlx::raw_sql("DELETE FROM ps_episode_merges; DELETE FROM ps_episode_merge_kept_apart")
        .execute(pool)
        .await
        .unwrap();

    restore_bundle_parts_into_postgres_pool(
        pool,
        &counts,
        None,
        &staging.shared_tables_dir().path(),
        BackupCatalog::CURRENT,
    )
    .await
    .expect("a bundle with every catalog table restores");

    assert_eq!(
        table_rows(pool, tables).await,
        exported,
        "the restore brings back exactly the exported rows"
    );
    scratch.finish().await;
}

#[tokio::test]
async fn postgres_restore_without_file_tags_queues_only_orphan_rules() {
    let Some(scratch) =
        Scratch::create("postgres_restore_without_file_tags_queues_only_orphan_rules").await
    else {
        return;
    };
    let pool = scratch.pool();
    sqlx::raw_sql(sqlite_side::RESTORE_FILE_TAGS_CATALOG)
        .execute(pool)
        .await
        .unwrap();
    let staging = BackupBundleStaging::new().unwrap();
    let counts = export_parts(
        pool,
        BACKUP_TABLE_CATALOG,
        sqlite_side::LEGACY_FILE_TAG_TABLES,
        &staging,
    )
    .await;
    sqlx::raw_sql(sqlite_side::RESTORE_LOCAL_FILE_TAGS)
        .execute(pool)
        .await
        .unwrap();

    restore_parts(pool, &counts, &staging).await.unwrap();
    let work: Vec<(String, String, String)> = sqlx::query_as(sqlite_side::RESTORED_FILE_TAG_WORK)
        .fetch_all(pool)
        .await
        .unwrap();
    assert_eq!(work, sqlite_side::orphan_file_tag_work());
    let marks: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM ps_file_tag_assignments")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(marks, 4, "restore leaves withdrawal to the queued worker");
    scratch.finish().await;
}

#[tokio::test]
async fn postgres_restore_from_before_episode_segments_tag_seeds_definition() {
    let Some(scratch) =
        Scratch::create("postgres_restore_from_before_episode_segments_tag_seeds_definition").await
    else {
        return;
    };
    let pool = scratch.pool();
    for custom in [false, true] {
        sqlx::query(
            "DELETE FROM ps_file_tag_definitions
             WHERE id IN ('system:episode_segments', 'system:legacy_container',
                           'system:unsupported_video_codec', 'system:unsupported_audio_codec')",
        )
        .execute(pool)
        .await
        .unwrap();
        if custom {
            sqlx::raw_sql(sqlite_side::CUSTOM_SEGMENTS_TAG_ROWS)
                .execute(pool)
                .await
                .unwrap();
        }
        let staging = BackupBundleStaging::new().unwrap();
        let counts = export_parts(pool, BACKUP_TABLE_CATALOG, &[], &staging).await;
        let assignments = table_rows(pool, ["ps_file_tag_assignments"]).await;
        sqlx::query("DELETE FROM ps_file_tag_definitions WHERE id = 'tag-a'")
            .execute(pool)
            .await
            .unwrap();

        restore_parts(pool, &counts, &staging)
            .await
            .expect("a backup before the computed tag restores its definitions");

        let id: String = sqlx::query_scalar(
            "SELECT id FROM ps_file_tag_definitions WHERE code = 'EPISODE_SEGMENTS'",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(id, "system:episode_segments");
        let legacy: String = sqlx::query_scalar(
            "SELECT id FROM ps_file_tag_definitions WHERE code = 'LEGACY_CONTAINER'",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(legacy, "system:legacy_container");
        let codec_tags = sqlx::query_as(sqlite_side::CODEC_TAGS)
            .fetch_all(pool)
            .await
            .unwrap();
        sqlite_side::assert_codec_tags(codec_tags, custom);
        if custom {
            let (id, name): (String, String) = sqlx::query_as(
                "SELECT id, name FROM ps_file_tag_definitions WHERE code = 'EPISODE_SEGMENTS_TAG_A'",
            )
            .fetch_one(pool)
            .await
            .unwrap();
            assert_eq!(id, "tag-a");
            assert_eq!(name, "My segments");
        }
        assert_eq!(
            table_rows(pool, ["ps_file_tag_assignments"]).await,
            assignments
        );
    }
    scratch.finish().await;
}

#[tokio::test]
async fn postgres_episode_segments_round_trip_through_a_backup() {
    let Some(scratch) =
        Scratch::create("postgres_episode_segments_round_trip_through_a_backup").await
    else {
        return;
    };
    let pool = scratch.pool();
    sqlx::raw_sql(sqlite_side::ACTIVE_SEGMENT_ROWS)
        .execute(pool)
        .await
        .unwrap();
    let tables = ["ps_file_tag_definitions", "ps_episode_file_segments"];
    let expected = table_rows(pool, tables).await;
    assert!(
        ids(pool, "ps_file_tag_definitions")
            .await
            .iter()
            .any(|id| id == "system:episode_segments")
    );

    for skip in [&[][..], &sqlite_side::FILE_TAG_TABLES[..]] {
        let staging = BackupBundleStaging::new().unwrap();
        let counts = export_parts(pool, BACKUP_TABLE_CATALOG, skip, &staging).await;
        sqlx::query("DELETE FROM ps_episode_file_segments WHERE id = 'segment-a'")
            .execute(pool)
            .await
            .unwrap();
        if skip.is_empty() {
            sqlx::query("DELETE FROM ps_file_tag_definitions WHERE id = 'system:episode_segments'")
                .execute(pool)
                .await
                .unwrap();
        }

        restore_parts(pool, &counts, &staging).await.unwrap();

        assert_eq!(table_rows(pool, tables).await, expected, "omitted {skip:?}");
    }
    scratch.finish().await;
}

#[tokio::test]
async fn postgres_restore_from_before_offer_downloads_clears_local_links() {
    let Some(scratch) = Scratch::create("postgres_restore_from_before_offer_downloads").await
    else {
        return;
    };
    let pool = scratch.pool();
    sqlx::raw_sql(CATALOG_ROWS).execute(pool).await.unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM ps_catalog_offer_downloads")
            .fetch_one(pool)
            .await
            .unwrap(),
        1
    );
    sqlx::query(
        "UPDATE ps_catalog_sources SET acquisition_enabled = 1, acquisition_connections = 5",
    )
    .execute(pool)
    .await
    .unwrap();
    let staging = BackupBundleStaging::new().unwrap();
    let counts = export_parts(
        pool,
        BACKUP_TABLE_CATALOG,
        &["ps_catalog_offer_downloads", "ps_catalog_source_accounts"],
        &staging,
    )
    .await;
    sqlite_side::remove_offer_acquisition_columns(&staging);
    sqlx::raw_sql(LATER_CATALOG_ROWS)
        .execute(pool)
        .await
        .unwrap();

    restore_bundle_parts_into_postgres_pool(
        pool,
        &counts,
        None,
        &staging.shared_tables_dir().path(),
        BackupCatalog::CURRENT,
    )
    .await
    .expect("a backup from before offer downloads restores its sources");

    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM ps_catalog_offer_downloads")
            .fetch_one(pool)
            .await
            .unwrap(),
        0
    );
    assert_eq!(ids(pool, "ps_catalog_sources").await, ["source-a"]);
    let accounts: Vec<(String, String, i64)> =
        sqlx::query_as("SELECT id, url_encrypted, url_revision FROM ps_catalog_source_accounts")
            .fetch_all(pool)
            .await
            .unwrap();
    assert_eq!(
        accounts,
        [("legacy:source-a".into(), "synthetic-ciphertext".into(), 1)]
    );
    let acquisition: (i32, i32) = sqlx::query_as(
        "SELECT acquisition_enabled, acquisition_connections FROM ps_catalog_sources WHERE id = 'source-a'",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(acquisition, (0, 1));
    scratch.finish().await;
}

#[tokio::test]
async fn postgres_restore_of_a_bundle_without_catalog_tables_keeps_their_rows() {
    let Some(scratch) =
        Scratch::create("postgres_restore_of_a_bundle_without_catalog_tables_keeps_their_rows")
            .await
    else {
        return;
    };
    let pool = scratch.pool();
    sqlx::raw_sql(CATALOG_ROWS).execute(pool).await.unwrap();
    let staging = BackupBundleStaging::new().unwrap();
    let counts = export_parts(pool, BACKUP_TABLE_CATALOG, &CATALOG_TABLES, &staging).await;
    sqlx::raw_sql(LATER_CATALOG_ROWS)
        .execute(pool)
        .await
        .unwrap();
    let before = catalog_rows(pool).await;

    restore_bundle_parts_into_postgres_pool(
        pool,
        &counts,
        None,
        &staging.shared_tables_dir().path(),
        BackupCatalog::CURRENT,
    )
    .await
    .expect("a bundle from a build without the catalog tables restores");

    assert_eq!(
        catalog_rows(pool).await,
        before,
        "catalog rows the bundle does not carry are neither cleared nor replaced"
    );
    scratch.finish().await;
}

// ---------------------------------------------------------------------------
// Instant columns of the fork tables
// ---------------------------------------------------------------------------

/// `(column, udt_name)` of every column of `table`.
async fn pg_column_types(pool: &PgPool, table: &str) -> BTreeMap<String, String> {
    let rows = sqlx::query(
        "SELECT column_name::text AS column_name, udt_name::text AS udt_name
           FROM information_schema.columns
          WHERE table_schema = current_schema()
            AND table_name = $1",
    )
    .bind(table)
    .fetch_all(pool)
    .await
    .unwrap();
    rows.iter()
        .map(|row| {
            (
                row.try_get::<String, _>("column_name").unwrap(),
                row.try_get::<String, _>("udt_name").unwrap(),
            )
        })
        .collect()
}

/// Every `timestamptz` column of an exported fork table is declared, and
/// only those; no fork table uses another date or time type; a table the
/// backup ignores declares none.
#[tokio::test]
async fn postgres_declared_fork_instants_match_the_migrated_schema() {
    let Some(scratch) =
        Scratch::create("postgres_declared_fork_instants_match_the_migrated_schema").await
    else {
        return;
    };
    let pool = scratch.pool();
    for fork in PRIMESCRYER_BACKUP_TABLES {
        let exported = BACKUP_TABLE_CATALOG.iter().any(|entry| {
            entry.table == fork.table && entry.classification == BackupTableClassification::Export
        });
        if !exported {
            assert!(
                fork.instants.is_empty(),
                "{} is not restored, so it declares no instants",
                fork.table
            );
            continue;
        }
        let columns = pg_column_types(pool, fork.table).await;
        let declared = fork
            .instants
            .iter()
            .map(|column| column.to_string())
            .collect::<BTreeSet<_>>();
        assert_eq!(declared.len(), fork.instants.len(), "{}", fork.table);
        let live = columns
            .iter()
            .filter(|(_, udt)| udt.as_str() == "timestamptz")
            .map(|(column, _)| column.clone())
            .collect::<BTreeSet<_>>();
        assert_eq!(live, declared, "instant columns of {}", fork.table);
        for (column, udt) in &columns {
            assert!(
                !matches!(
                    udt.as_str(),
                    "timestamp" | "date" | "time" | "timetz" | "interval"
                ),
                "{}.{column} uses {udt}; the fork stores instants as timestamptz",
                fork.table
            );
        }
    }
    scratch.finish().await;
}

// ---------------------------------------------------------------------------
// Instants on restore: canonical form of the target engine, across engines
// ---------------------------------------------------------------------------
//
// A cross-engine bundle here takes the five catalog tables from the source
// engine and the upstream tables from the target engine itself, so these tests
// exercise the fork's instants across engines and nothing of the upstream's.

/// The canonical text of a `timestamptz` column, computed by PostgreSQL.
fn pg_canonical_text(column: &str) -> String {
    format!(
        "to_char(date_trunc('milliseconds', {column}) AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"')"
    )
}

/// The canonical text of a SQLite instant, computed by SQLite itself.
fn sqlite_canonical_text(column: &str) -> String {
    format!("strftime('%Y-%m-%dT%H:%M:%fZ', {column})")
}

/// Per table, the sorted rows of `(key, instant columns...)`, each instant
/// read through `read` (the column name in, an SQL expression out).
async fn pg_instant_rows(
    pool: &PgPool,
    read: impl Fn(&str) -> String,
) -> BTreeMap<String, Vec<Vec<Option<String>>>> {
    let mut tables = BTreeMap::new();
    for (table, key) in sqlite_side::INSTANT_KEYS {
        let instants = BackupCatalog::CURRENT.primescryer_instants(table);
        let columns = instants
            .iter()
            .map(|&column| read(column))
            .collect::<Vec<_>>()
            .join(", ");
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {key}, {columns} FROM {table}"
        )))
        .fetch_all(pool)
        .await
        .unwrap();
        let mut values = rows
            .iter()
            .map(|row| {
                (0..=instants.len())
                    .map(|index| row.try_get::<Option<String>, _>(index).unwrap())
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        values.sort();
        tables.insert(table.to_string(), values);
    }
    tables
}

/// How many stored instants of the catalog tables carry digits below the
/// millisecond.
async fn pg_sub_millisecond_instants(pool: &PgPool) -> i64 {
    let mut total = 0;
    for (table, _) in sqlite_side::INSTANT_KEYS {
        let predicate = BackupCatalog::CURRENT
            .primescryer_instants(table)
            .iter()
            .map(|column| format!("{column} <> date_trunc('milliseconds', {column})"))
            .collect::<Vec<_>>()
            .join(" OR ");
        let count: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM {table} WHERE {predicate}"
        )))
        .fetch_one(pool)
        .await
        .unwrap();
        total += count;
    }
    total
}

/// Exports only `tables` into `staging` and returns their row counts.
async fn export_tables(
    pool: &PgPool,
    tables: &[&str],
    staging: &BackupBundleStaging,
) -> BTreeMap<String, u64> {
    let tables_dir = staging.shared_tables_dir();
    let mut tx = pool.begin().await.unwrap();
    let mut counts = BTreeMap::new();
    for table in tables {
        let (rows, _) = export_table_part(&mut tx, table, &tables_dir)
            .await
            .unwrap();
        counts.insert(table.to_string(), rows);
    }
    tx.rollback().await.unwrap();
    counts
}

async fn restore_parts(
    pool: &PgPool,
    counts: &BTreeMap<String, u64>,
    staging: &BackupBundleStaging,
) -> scryer_application::AppResult<()> {
    restore_bundle_parts_into_postgres_pool(
        pool,
        counts,
        None,
        &staging.shared_tables_dir().path(),
        BackupCatalog::CURRENT,
    )
    .await
}

async fn pg_user_ids(pool: &PgPool) -> Vec<String> {
    sqlx::query_scalar("SELECT id FROM users ORDER BY id")
        .fetch_all(pool)
        .await
        .unwrap()
}

/// Same engine, canonical data: the restore brings back exactly the rows it
/// exported, nulls included.
#[tokio::test]
async fn postgres_restore_keeps_canonical_instants_unchanged() {
    let Some(scratch) =
        Scratch::create("postgres_restore_keeps_canonical_instants_unchanged").await
    else {
        return;
    };
    let pool = scratch.pool();
    sqlx::raw_sql(sqlite_side::INSTANT_ROWS)
        .execute(pool)
        .await
        .unwrap();
    let exported = catalog_rows(pool).await;
    let staging = BackupBundleStaging::new().unwrap();
    let counts = export_parts(pool, BACKUP_TABLE_CATALOG, &[], &staging).await;
    sqlx::raw_sql(sqlite_side::LATER_INSTANT_CHANGES)
        .execute(pool)
        .await
        .unwrap();

    restore_parts(pool, &counts, &staging)
        .await
        .expect("a canonical bundle restores");

    assert_eq!(catalog_rows(pool).await, exported);
    assert_eq!(pg_sub_millisecond_instants(pool).await, 0);
    scratch.finish().await;
}

/// PostgreSQL exports `+00:00` with as many fraction digits as the value
/// needs; restored into SQLite, every instant is the fixed-width canonical
/// text of the same instant, truncated to the millisecond.
#[tokio::test]
async fn postgres_bundle_restores_into_sqlite_with_canonical_instants() {
    let Some(scratch) =
        Scratch::create("postgres_bundle_restores_into_sqlite_with_canonical_instants").await
    else {
        return;
    };
    let pool = scratch.pool();
    sqlx::raw_sql(sqlite_side::INSTANT_ROWS)
        .execute(pool)
        .await
        .unwrap();
    // A value written without truncation keeps its microseconds on PostgreSQL.
    sqlx::raw_sql(
        "UPDATE ps_catalog_matches SET computed_at = '2026-01-01T06:01:00.000999Z'
          WHERE offer_id = 'offer-a'",
    )
    .execute(pool)
    .await
    .unwrap();
    let expected = pg_instant_rows(pool, pg_canonical_text).await;
    let temp = tempfile::tempdir().unwrap();
    let target = sqlite_side::migrated_pool(&temp).await;
    let staging = BackupBundleStaging::new().unwrap();
    let mut counts = export_tables(pool, &sqlite_side::CATALOG_TABLES, &staging).await;
    counts.extend(
        sqlite_side::export_parts(
            &target,
            BACKUP_TABLE_CATALOG,
            &sqlite_side::CATALOG_TABLES,
            &staging,
        )
        .await,
    );

    sqlite_side::restore_parts(&target, &counts, &staging)
        .await
        .expect("a PostgreSQL bundle restores into SQLite");

    let restored = sqlite_side::sqlite_instant_rows(&target, str::to_string).await;
    sqlite_side::assert_canonical(&restored);
    assert_eq!(restored, expected);
    let truncated: String =
        sqlx::query_scalar("SELECT computed_at FROM ps_catalog_matches WHERE offer_id = 'offer-a'")
            .fetch_one(&target)
            .await
            .unwrap();
    assert_eq!(truncated, "2026-01-01T06:01:00.000Z");
    let offers: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM ps_catalog_offers")
        .fetch_one(&target)
        .await
        .unwrap();
    assert_eq!(offers, 2);
    target.close().await;
    scratch.finish().await;
}

/// SQLite exports its text as stored, which an older or edited bundle may
/// spell with an offset or without a fraction; restored into PostgreSQL,
/// every instant is the same one, truncated to the millisecond.
#[tokio::test]
async fn sqlite_bundle_restores_into_postgres_with_canonical_instants() {
    let Some(scratch) =
        Scratch::create("sqlite_bundle_restores_into_postgres_with_canonical_instants").await
    else {
        return;
    };
    let pool = scratch.pool();
    let temp = tempfile::tempdir().unwrap();
    let source = sqlite_side::migrated_pool(&temp).await;
    sqlx::raw_sql(sqlite_side::INSTANT_ROWS)
        .execute(&source)
        .await
        .unwrap();
    sqlx::raw_sql(
        "UPDATE ps_catalog_sources SET created_at = '2026-01-01T02:00:00+02:00'
          WHERE id = 'source-a';
         UPDATE ps_catalog_source_snapshots SET started_at = '2026-01-01T06:00:00Z'
          WHERE id = 'snapshot-b';
         UPDATE ps_catalog_review_decisions SET decided_at = '2025-12-14T21:00:00.000-03:00'
          WHERE source_id = 'source-b';",
    )
    .execute(&source)
    .await
    .unwrap();
    let expected = sqlite_side::sqlite_instant_rows(&source, sqlite_canonical_text).await;
    // Digits below the millisecond, after `expected` is read: SQLite's
    // strftime rounds them, the restore truncates them. Each value truncates
    // to the one INSTANT_ROWS wrote, so `expected` still holds.
    sqlx::raw_sql(
        "UPDATE ps_catalog_matches SET computed_at = '2026-01-01T06:01:00.000999Z'
          WHERE offer_id = 'offer-a';
         UPDATE ps_catalog_source_snapshots SET superseded_at = '2026-01-01T08:00:00.000999+02:00'
          WHERE id = 'snapshot-a';",
    )
    .execute(&source)
    .await
    .unwrap();
    let staging = BackupBundleStaging::new().unwrap();
    let mut counts =
        sqlite_side::export_tables(&source, &sqlite_side::CATALOG_TABLES, &staging).await;
    counts.extend(
        export_parts(
            pool,
            BACKUP_TABLE_CATALOG,
            &sqlite_side::CATALOG_TABLES,
            &staging,
        )
        .await,
    );

    restore_parts(pool, &counts, &staging)
        .await
        .expect("a SQLite bundle restores into PostgreSQL");

    let restored = pg_instant_rows(pool, pg_canonical_text).await;
    sqlite_side::assert_canonical(&restored);
    assert_eq!(restored, expected);
    assert_eq!(pg_sub_millisecond_instants(pool).await, 0);
    // The stored precision, read to the microsecond without truncating.
    let stored: (String, String) = sqlx::query_as(
        "SELECT
           (SELECT to_char(computed_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')
              FROM ps_catalog_matches WHERE offer_id = 'offer-a'),
           (SELECT to_char(superseded_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')
              FROM ps_catalog_source_snapshots WHERE id = 'snapshot-a')",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(
        stored,
        (
            "2026-01-01T06:01:00.000000Z".to_string(),
            "2026-01-01T06:00:00.000000Z".to_string()
        )
    );
    let offers: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM ps_catalog_offers")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(offers, 2);
    source.close().await;
    scratch.finish().await;
}

/// An instant that is not one refuses the restore into PostgreSQL with its
/// code and facts, and the rollback leaves every table as it was.
#[tokio::test]
async fn postgres_restore_refuses_an_invalid_instant_and_writes_nothing() {
    let Some(scratch) =
        Scratch::create("postgres_restore_refuses_an_invalid_instant_and_writes_nothing").await
    else {
        return;
    };
    let pool = scratch.pool();
    let temp = tempfile::tempdir().unwrap();
    let source = sqlite_side::migrated_pool(&temp).await;
    sqlx::raw_sql(sqlite_side::INSTANT_ROWS)
        .execute(&source)
        .await
        .unwrap();
    sqlx::raw_sql(sqlite_side::INVALID_INSTANT)
        .execute(&source)
        .await
        .unwrap();
    let staging = BackupBundleStaging::new().unwrap();
    let mut counts =
        sqlite_side::export_tables(&source, &sqlite_side::CATALOG_TABLES, &staging).await;
    counts.extend(
        export_parts(
            pool,
            BACKUP_TABLE_CATALOG,
            &sqlite_side::CATALOG_TABLES,
            &staging,
        )
        .await,
    );
    sqlx::raw_sql(LATER_CATALOG_ROWS)
        .execute(pool)
        .await
        .unwrap();
    sqlx::raw_sql(sqlite_side::LATER_USER)
        .execute(pool)
        .await
        .unwrap();
    let catalog_before = catalog_rows(pool).await;
    let users_before = pg_user_ids(pool).await;
    assert!(users_before.contains(&"user-later".to_string()));

    let error = restore_parts(pool, &counts, &staging)
        .await
        .expect_err("an invalid instant is refused");

    assert_eq!(
        error.validation_reason(),
        Some(scryer_application::error_reasons::security::BACKUP_BUNDLE_FORK_TABLE_INSTANT_INVALID)
    );
    let facts = sqlite_side::text_facts(&error);
    assert_eq!(
        facts
            .get(scryer_application::BACKUP_BUNDLE_FORK_INSTANT_TABLE_FACT)
            .map(String::as_str),
        Some("ps_catalog_matches")
    );
    assert_eq!(
        facts
            .get(scryer_application::BACKUP_BUNDLE_FORK_INSTANT_COLUMN_FACT)
            .map(String::as_str),
        Some("computed_at")
    );
    assert_eq!(
        facts
            .get(scryer_application::BACKUP_BUNDLE_FORK_INSTANT_LINE_FACT)
            .map(String::as_str),
        Some("2"),
        "offer-b is the second line of the part, counted from 1"
    );
    assert!(!error.to_string().contains("not-an-instant"));
    assert_eq!(catalog_rows(pool).await, catalog_before);
    assert_eq!(pg_user_ids(pool).await, users_before);
    source.close().await;
    scratch.finish().await;
}

#[tokio::test]
async fn postgres_restore_keeps_drive_credentials_but_resets_write_access() {
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        let Some(scratch) = Scratch::create("postgres_drive_write_restore").await else {
            return;
        };
        let pool = scratch.pool();
        sqlx::raw_sql(sqlite_side::DRIVE_ACCOUNT_FIXTURE)
            .execute(pool)
            .await
            .unwrap();
        let staging = BackupBundleStaging::new().unwrap();
        let counts = export_parts(pool, BACKUP_TABLE_CATALOG, &[], &staging).await;
        assert_eq!(counts.get("ps_drive_accounts"), Some(&1));
        assert!(!counts.contains_key("ps_drive_write_access"));

        restore_parts(pool, &counts, &staging).await.unwrap();
        let connection: (String, Option<i64>) = sqlx::query_as(
            "SELECT a.secret_encrypted, w.credential_revision
             FROM ps_drive_accounts a LEFT JOIN ps_drive_write_access w ON w.account_id = a.id
             WHERE a.id = 'backup-drive'",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(connection, ("synthetic-sealed-key".into(), None));
        scratch.finish().await;
    })
    .await
    .expect("PostgreSQL Drive backup and restore complete");
}

async fn assert_restored_intake_dispatch(
    store: &scryer_infrastructure_library::drive_connections::IntakeStore,
) {
    use scryer_application::intake::{
        execution::{Command, Control, EffectState, Repository, RunState},
        refusal,
    };

    let now = "2026-01-01T00:10:00Z".parse().unwrap();
    for (id, state) in [
        ("run-approved", RunState::Paused),
        ("run-queued", RunState::Paused),
        ("run-armed", RunState::Reconciling),
        ("run-copying", RunState::Interrupted),
        ("run-inverse", RunState::Interrupted),
    ] {
        let run = Repository::get(store, "owner", id).await.unwrap();
        assert_eq!(run.state, state, "{id}");
        assert_eq!(run.reason.as_deref(), Some(refusal::EXEC_RESTORED), "{id}");
        for command in [
            Command::Start {
                request_id: "start".into(),
            },
            Command::Resume,
        ] {
            let control = Control {
                id: id.into(),
                expected_version: run.version,
                command,
            };
            let error = store
                .control("owner", &[], &control, now)
                .await
                .unwrap_err();
            assert_eq!(
                error.validation_reason(),
                Some(refusal::EXEC_RESTORED),
                "{id}"
            );
        }
        assert_eq!(
            Repository::get(store, "owner", id).await.unwrap().version,
            run.version,
            "refused controls must leave the journal untouched",
        );
    }

    let work = store
        .next_dispatch(now)
        .await
        .unwrap()
        .expect("reconciliation work");
    assert_eq!(work.id, "run-armed");
    assert!(work.binding.restored);
    assert_eq!(work.state, RunState::Reconciling);
    let [effect] = work.effects.as_slice() else {
        panic!("only the armed effect can reach the dispatcher");
    };
    assert_eq!(effect.state, EffectState::Armed);
    assert_eq!(effect.intent.snapshot.before.id, "file");
    assert_eq!(effect.receipt.as_ref().unwrap().parent_id, "archive");
}

#[tokio::test]
async fn intake_drive_journal_round_trips_from_sqlite_through_postgres() {
    use scryer_infrastructure_library::drive_connections::IntakeStore;
    use scryer_infrastructure_sql::runtime::StoreDatastore;

    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        let temp = tempfile::tempdir().unwrap();
        let source = sqlite_side::migrated_pool(&temp).await;
        sqlx::raw_sql(
            r#"INSERT INTO ps_intake_exec_runs
                 (id, owner_id, batch_id, review_id, request_id, request_body, library_ids,
                  binding, state, effect_count, created_at, next_run_at)
             VALUES ('run-approved', 'owner', 'batch', 'review', 'approved', '{}', '[]',
                     '{}', 'APPROVED', 0, '2026-01-01T00:01:00.000Z', NULL),
                    ('run-queued', 'owner', 'batch', NULL, 'queued', '{}', '[]',
                     '{}', 'QUEUED', 0, '2026-01-01T00:02:00.000Z', '2026-01-01T00:02:00.000Z'),
                    ('run-armed', 'owner', 'batch', NULL, 'armed', '{}', '[]',
                     '{}', 'RUNNING', 1, '2026-01-01T00:03:00.000Z', '2026-01-01T00:03:00.000Z'),
                    ('run-copying', 'owner', 'batch', NULL, 'copying', '{}', '[]',
                     '{}', 'COPYING', 0, '2026-01-01T00:05:00.000Z', '2026-01-01T00:05:00.000Z'),
                    ('run-inverse', 'owner', 'batch', NULL, 'inverse', '{}', '[]',
                     '{}', 'COPYING', 0, '2026-01-01T00:04:00.000Z', '2026-01-01T00:04:00.000Z');
             UPDATE ps_intake_exec_runs SET binding = '{"account_id":"account","credential_revision":1,
                 "source":{"drive_id":"drive","root_id":"root","folder_id":"entry"}}';
             UPDATE ps_intake_exec_runs SET parent_run_id = 'run-armed' WHERE id = 'run-inverse';
             INSERT INTO ps_intake_exec_effects
                 (run_id, sequence, group_id, drive_id, drive_file_id, state, intent, proof)
             VALUES ('run-armed', 2, 'group', 'drive', 'file', 'ARMED',
                 '{"group_version":1,"snapshot":{"format":1,"before":{"id":"file",
                 "name":"copy.mkv","path":"copy.mkv","parent_id":"entry"},"folders":[]}}',
                 '{"armed_at":"2026-01-01T00:03:00Z","parent_id":"archive",
                 "parent_name":"group","earlier_uncertain":false}');
             INSERT INTO ps_intake_exec_claims (kind, scope_key, resource_key, run_id, sequence)
             VALUES ('FILE', 'drive', 'file', 'run-armed', 2);"#,
        )
        .execute(&source)
        .await
        .unwrap();

        let staging = BackupBundleStaging::new().unwrap();
        let counts = sqlite_side::export_parts(&source, BACKUP_TABLE_CATALOG, &[], &staging).await;
        for (table, rows) in [
            ("ps_intake_exec_runs", 5),
            ("ps_intake_exec_effects", 1),
            ("ps_intake_exec_claims", 1),
        ] {
            assert_eq!(counts[table], rows);
        }

        assert_sqlite_intake_restore(&counts, &staging).await;

        let scratch = Scratch::create("intake_drive_journal_round_trip").await;
        if let Some(scratch) = scratch {
            let postgres = scratch.pool();
            restore_parts(postgres, &counts, &staging).await.unwrap();
            let store = IntakeStore::new(StoreDatastore::Postgres { pool: postgres.clone() });
            assert_restored_intake_dispatch(&store).await;
            let schedule: Vec<(String, Option<chrono::DateTime<chrono::Utc>>)> =
                sqlx::query_as("SELECT id, next_run_at FROM ps_intake_exec_runs ORDER BY id")
                    .fetch_all(postgres).await.unwrap();
            assert_eq!(schedule, vec![
                ("run-approved".into(), None),
                ("run-armed".into(), Some("2026-01-01T00:03:00Z".parse().unwrap())),
                ("run-copying".into(), None),
                ("run-inverse".into(), None),
                ("run-queued".into(), None),
            ]);
            let reverse = BackupBundleStaging::new().unwrap();
            let counts = export_parts(postgres, BACKUP_TABLE_CATALOG, &[], &reverse).await;
            assert_sqlite_intake_restore(&counts, &reverse).await;
            scratch.finish().await;
        }
        source.close().await;
    })
    .await
    .expect("intake journal round trip completes");
}

async fn assert_sqlite_intake_restore(
    counts: &BTreeMap<String, u64>,
    bundle: &BackupBundleStaging,
) {
    use scryer_infrastructure_library::drive_connections::IntakeStore;
    use scryer_infrastructure_sql::runtime::StoreDatastore;

    let temp = tempfile::tempdir().unwrap();
    let target = sqlite_side::migrated_pool(&temp).await;
    sqlite_side::restore_parts(&target, counts, bundle)
        .await
        .unwrap();
    let store = IntakeStore::new(StoreDatastore::sqlite(target.clone(), Default::default()));
    assert_restored_intake_dispatch(&store).await;
    let restored: (String, String, Option<String>, i64, String) = sqlx::query_as(
        "SELECT p.id, p.created_at, r.next_run_at, e.sequence, c.resource_key
             FROM ps_intake_exec_runs r JOIN ps_intake_exec_runs p ON p.id = r.parent_run_id
             JOIN ps_intake_exec_effects e ON e.run_id = p.id
             JOIN ps_intake_exec_claims c ON c.run_id = e.run_id AND c.sequence = e.sequence",
    )
    .fetch_one(&target)
    .await
    .unwrap();
    assert_eq!(
        restored,
        (
            "run-armed".into(),
            "2026-01-01T00:03:00.000Z".into(),
            None,
            2,
            "file".into()
        ),
    );
    let paused_due: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM ps_intake_exec_runs WHERE state = 'PAUSED' AND next_run_at IS NOT NULL",
        ).fetch_one(&target).await.unwrap();
    assert_eq!(paused_due, 0);
    target.close().await;
}

#[tokio::test]
#[ignore = "requires SCRYER_TEST_POSTGRES_URL pointing to an isolated PostgreSQL test database"]
async fn postgres_restore_clears_telegram_session_and_credentials() {
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        let scratch = Scratch::create("postgres_telegram_restore")
            .await
            .expect("SCRYER_TEST_POSTGRES_URL is required");
        let pool = scratch.pool();
        sqlx::raw_sql(sqlite_side::TELEGRAM_FIXTURE)
            .execute(pool)
            .await
            .unwrap();
        let staging = BackupBundleStaging::new().unwrap();
        let counts = export_parts(pool, BACKUP_TABLE_CATALOG, &[], &staging).await;
        assert!(!counts.contains_key("ps_telegram_account"));
        assert_eq!(counts.get("ps_telegram_channels"), Some(&1));

        restore_parts(pool, &counts, &staging).await.unwrap();
        let remaining: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM ps_telegram_account")
            .fetch_one(pool)
            .await
            .unwrap();
        assert_eq!(remaining, 0);
        scratch.finish().await;
    })
    .await
    .expect("PostgreSQL Telegram backup and restore complete");
}
