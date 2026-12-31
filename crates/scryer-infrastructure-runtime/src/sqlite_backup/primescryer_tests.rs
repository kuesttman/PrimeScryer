//! PrimeScryer: the real SQLite backup orderers and restore, driven with
//! fixture fork tables and with the catalog tables of migration 0001. Every
//! database is a fresh file in a tempdir.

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

pub(crate) async fn migrated_pool(temp: &tempfile::TempDir) -> sqlx::SqlitePool {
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
pub(crate) async fn export_parts(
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
        let (rows, _) = export_table_part(&mut conn, &table, &tables_dir)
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
            instants: &[],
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
            instants: &[],
        },
        PrimeScryerBackupTable {
            table: "ps_test_cycle_b",
            references: &["ps_test_cycle_a"],
            instants: &[],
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

pub(crate) const EDITORIAL_TABLES: &[&str] =
    &["ps_missing_priorities", "ps_missing_movie_file_reviews"];
pub(crate) const EDITORIAL_TITLES: &str = "
    INSERT INTO titles (id, name, facet, library_id, root_folder_id, status, created_at)
    VALUES ('saved-movie', 'Saved Film', 'movie', 'movie_default_library',
            'canonical_root_for_movie_default_library', 'active', '2020-01-01'),
           ('saved-series', 'Saved Series', 'series', 'series_default_library',
            'canonical_root_for_series_default_library', 'active', '2020-01-01');
    INSERT INTO episodes (id, title_id, episode_type, created_at)
    VALUES ('saved-episode', 'saved-series', 'standard', '2020-01-01');";
pub(crate) const LOCAL_EDITORIAL_TITLES: &str = "
    INSERT INTO titles (id, name, facet, library_id, root_folder_id, status, created_at)
    VALUES ('gone-title', 'Local Film', 'movie', 'movie_default_library',
            'canonical_root_for_movie_default_library', 'active', '2020-01-01');
    INSERT INTO episodes (id, title_id, episode_type, created_at)
    VALUES ('gone-episode', 'saved-series', 'standard', '2020-01-01');";
pub(crate) const EDITORIAL_ROWS: &str = "
    INSERT INTO ps_missing_priorities (scope_key, title_id, episode_id, updated_by, updated_at)
    VALUES ('movie:saved-movie', 'saved-movie', NULL, 'operator', '2020-01-01T00:00:00.000Z'),
           ('movie:gone-title', 'gone-title', NULL, 'operator', '2020-01-01T00:00:00.000Z'),
           ('episode:gone-episode', 'saved-series', 'gone-episode', 'operator', '2020-01-01T00:00:00.000Z'),
           ('episode:saved-episode', 'saved-series', 'saved-episode', 'operator', '2020-01-01T00:00:00.000Z');
    INSERT INTO ps_missing_movie_file_reviews
        (title_id, file_id, size_bytes, reason, recorded_by, recorded_at)
    VALUES ('saved-movie', 'gone-file', 4000000000, 'CAM_REJECTED', 'operator', '2020-01-01T00:00:00.000Z'),
           ('gone-title', 'orphan-file', 100, 'CAM_REJECTED', 'operator', '2020-01-01T00:00:00.000Z');";
pub(crate) const EDITORIAL_KEYS: &str =
    "SELECT scope_key FROM ps_missing_priorities ORDER BY scope_key";
pub(crate) const EDITORIAL_REVIEWS: &str =
    "SELECT file_id, size_bytes FROM ps_missing_movie_file_reviews ORDER BY file_id";

#[tokio::test]
async fn sqlite_restore_prunes_orphaned_missing_inventory_editorial() {
    let temp = tempfile::tempdir().unwrap();
    let pool = migrated_pool(&temp).await;
    sqlx::raw_sql(EDITORIAL_TITLES)
        .execute(&pool)
        .await
        .unwrap();
    for skip in [EDITORIAL_TABLES, &[]] {
        if skip.is_empty() {
            sqlx::raw_sql(EDITORIAL_ROWS).execute(&pool).await.unwrap();
        }
        let staging = BackupBundleStaging::new().unwrap();
        let counts = export_parts(&pool, BackupCatalog::CURRENT.tables, skip, &staging).await;
        if !skip.is_empty() {
            sqlx::raw_sql(LOCAL_EDITORIAL_TITLES)
                .execute(&pool)
                .await
                .unwrap();
            sqlx::raw_sql(EDITORIAL_ROWS).execute(&pool).await.unwrap();
        }
        restore_parts(&pool, &counts, &staging).await.unwrap();
        let keys: Vec<String> = sqlx::query_scalar(EDITORIAL_KEYS)
            .fetch_all(&pool)
            .await
            .unwrap();
        let reviews: Vec<(String, i64)> = sqlx::query_as(EDITORIAL_REVIEWS)
            .fetch_all(&pool)
            .await
            .unwrap();
        assert_eq!(keys, ["episode:saved-episode", "movie:saved-movie"]);
        assert_eq!(reviews, [(String::from("gone-file"), 4_000_000_000)]);
        for table in EDITORIAL_TABLES {
            sqlx::query(sqlx::AssertSqlSafe(format!("DELETE FROM {table}")))
                .execute(&pool)
                .await
                .unwrap();
        }
    }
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

// ---------------------------------------------------------------------------
// Migration 0001: the catalog tables in a real backup
// ---------------------------------------------------------------------------

pub(crate) const CATALOG_TABLES: [&str; 8] = [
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

pub(crate) const MERGE_HISTORY_TABLES: [&str; 2] =
    ["ps_episode_merges", "ps_episode_merge_kept_apart"];

pub(crate) const FILE_TAG_TABLES: [&str; 2] =
    ["ps_file_tag_definitions", "ps_file_tag_assignments"];
pub(crate) const CODEC_TAGS: &str = "SELECT id, code, name FROM ps_file_tag_definitions
    WHERE id IN ('system:unsupported_video_codec', 'system:unsupported_audio_codec',
                 'custom-video', 'custom-audio') ORDER BY id";

pub(crate) fn assert_codec_tags(codec_tags: Vec<(String, String, Option<String>)>, custom: bool) {
    let mut expected = vec![];
    if custom {
        expected.push((
            "custom-audio".to_owned(),
            "UNSUPPORTED_AUDIO_CODEC_CUSTOM_AUDIO".to_owned(),
            Some("My audio".to_owned()),
        ));
        expected.push((
            "custom-video".to_owned(),
            "UNSUPPORTED_VIDEO_CODEC_CUSTOM_VIDEO".to_owned(),
            Some("My video".to_owned()),
        ));
    }
    expected.push((
        "system:unsupported_audio_codec".to_owned(),
        "UNSUPPORTED_AUDIO_CODEC".to_owned(),
        None,
    ));
    expected.push((
        "system:unsupported_video_codec".to_owned(),
        "UNSUPPORTED_VIDEO_CODEC".to_owned(),
        None,
    ));
    assert_eq!(codec_tags, expected);
}

pub(crate) const CUSTOM_SEGMENTS_TAG_ROWS: &str = "
INSERT INTO ps_file_tag_definitions (id, code, name, color, symbol, created_by)
VALUES ('tag-a', 'EPISODE_SEGMENTS', 'My segments', 'blue', 'tag', 'user-a'),
       ('custom-video','UNSUPPORTED_VIDEO_CODEC','My video','blue','tag','user-a'),
       ('custom-audio','UNSUPPORTED_AUDIO_CODEC','My audio','blue','tag','user-a');
INSERT INTO ps_file_tag_assignments (file_id, tag_id, rule_id, assigned_at)
VALUES ('file-a', 'tag-a', '', '2026-01-01T00:00:00.000Z'),
       ('file-a', 'custom-video', '', '2026-01-01T00:00:00.000Z'),
       ('file-a', 'custom-audio', '', '2026-01-01T00:00:00.000Z');";

pub(crate) const ACTIVE_SEGMENT_ROWS: &str = "
INSERT INTO ps_episode_file_segment_batches
    (id, requested_by, request_id, request_fingerprint, result_rows, created_at)
VALUES ('batch-a', 'user-a', 'request-a', 'fingerprint-a', '[]', '2026-01-01T00:00:00.000Z');
INSERT INTO ps_episode_file_segments
    (id, batch_id, row_number, title_id, library_id, file_id, file_path, profile_slot, created_at)
VALUES ('segment-a', 'batch-a', 0, 'title-a', 'library-a', 'file-a',
        '/synthetic/file-a.mkv', 'default', '2026-01-01T00:00:00.000Z');";

pub(crate) const MERGE_HISTORY_ROWS: &str = r#"
INSERT INTO ps_episode_merges (
    id, run_id, title_id, pair_order, run_size, group_size, from_episode_id,
    into_episode_id, removed_row, removed_links, kept_links_before, kept_links_after,
    file_links_after, disc_links, origin, requested_by, created_at, undone_at
) VALUES (
    'merge-a', 'run-a', 'title-a', 0, 1, 1, 'episode-old', 'episode-new',
    '{"id":"episode-old","title_id":"title-a"}', '{}', '{}', '{}', '{}', '[]', 'operator',
    'user-a', '2026-01-01T00:03:00.000Z', '2026-01-01T00:04:00.000Z'
);
INSERT INTO ps_episode_merge_kept_apart (title_id, first_episode_id, second_episode_id)
VALUES ('title-a', 'episode-new', 'episode-old');
"#;

/// Every row of every catalog table, as sorted JSON per table.
async fn catalog_rows(pool: &sqlx::SqlitePool) -> BTreeMap<String, Vec<String>> {
    table_rows(pool, CATALOG_TABLES).await
}

async fn table_rows(
    pool: &sqlx::SqlitePool,
    tables: impl IntoIterator<Item = &'static str>,
) -> BTreeMap<String, Vec<String>> {
    let mut rows = BTreeMap::new();
    for table in tables {
        let columns: Vec<String> =
            sqlx::query_scalar("SELECT name FROM pragma_table_info(?1) ORDER BY cid")
                .bind(table)
                .fetch_all(pool)
                .await
                .unwrap();
        let pairs = columns
            .iter()
            .map(|column| format!("'{column}', \"{column}\""))
            .collect::<Vec<_>>()
            .join(", ");
        let mut values: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT json_object({pairs}) FROM {table}"
        )))
        .fetch_all(pool)
        .await
        .unwrap();
        values.sort();
        rows.insert(table.to_string(), values);
    }
    rows
}

#[test]
fn catalog_tables_are_the_declared_catalog_exports() {
    let declared = PRIMESCRYER_BACKUP_TABLES
        .iter()
        .map(|table| table.table)
        .filter(|table| table.starts_with("ps_catalog_"))
        .collect::<BTreeSet<_>>();
    assert_eq!(
        declared,
        CATALOG_TABLES
            .into_iter()
            .chain(["ps_catalog_source_files"])
            .collect::<BTreeSet<_>>()
    );
    assert!(
        BACKUP_TABLE_CATALOG
            .iter()
            .any(|entry| entry.table == "ps_catalog_source_files"
                && entry.classification == BackupTableClassification::ResetOnRestore)
    );
    for table in CATALOG_TABLES {
        assert!(
            BACKUP_TABLE_CATALOG.iter().any(|entry| entry.table == table
                && entry.classification == BackupTableClassification::Export),
            "{table} is exported"
        );
    }
}

#[test]
fn identification_backup_classifies_every_identification_table() {
    use BackupTableClassification::{Export, Ignore, ResetOnRestore};

    let actual = BACKUP_TABLE_CATALOG
        .iter()
        .filter(|entry| entry.table.starts_with("ps_identify_"))
        .map(|entry| (entry.table, entry.classification))
        .collect::<BTreeMap<_, _>>();
    assert_eq!(
        actual,
        BTreeMap::from([
            ("ps_identify_artifact_refs", ResetOnRestore),
            ("ps_identify_budget_reservations", Ignore),
            ("ps_identify_budgets", Export),
            ("ps_identify_dossier_payloads", ResetOnRestore),
            ("ps_identify_dossiers", Export),
            ("ps_identify_llm_cache", ResetOnRestore),
            ("ps_identify_runs", Export),
            ("ps_identify_series_locks", ResetOnRestore),
            ("ps_identify_suggestions", Export),
            ("ps_identify_working_blobs", Ignore),
        ])
    );
}

#[tokio::test]
async fn sqlite_catalog_tables_round_trip_through_a_backup() {
    let temp = tempfile::tempdir().unwrap();
    let pool = migrated_pool(&temp).await;
    sqlx::raw_sql(CATALOG_ROWS).execute(&pool).await.unwrap();
    sqlx::raw_sql(
        "INSERT INTO ps_catalog_source_accounts
            (id, source_id, label, kind, position, created_at, updated_at)
         VALUES ('local-a', 'source-a', 'Local', 'file', 1,
             '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z');
         INSERT INTO ps_catalog_source_files
            (id, account_id, active_account_id, size_bytes, uploaded_at, discard_at, pending)
         VALUES ('local-version', 'local-a', 'local-a', 1024,
             '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z', 0)",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::raw_sql(MERGE_HISTORY_ROWS)
        .execute(&pool)
        .await
        .unwrap();
    let tables = CATALOG_TABLES.into_iter().chain(MERGE_HISTORY_TABLES);
    let exported = table_rows(&pool, tables.clone()).await;
    let staging = BackupBundleStaging::new().unwrap();
    let counts = export_parts(&pool, BACKUP_TABLE_CATALOG, &[], &staging).await;
    for (table, rows) in &exported {
        assert_eq!(counts.get(table), Some(&(rows.len() as u64)), "{table}");
    }
    sqlx::raw_sql(LATER_CATALOG_ROWS)
        .execute(&pool)
        .await
        .unwrap();

    sqlx::raw_sql("DELETE FROM ps_episode_merges; DELETE FROM ps_episode_merge_kept_apart")
        .execute(&pool)
        .await
        .unwrap();

    restore_bundle_parts_into_sqlite_pool(
        &pool,
        &counts,
        None,
        &staging.shared_tables_dir().path(),
        BackupCatalog::CURRENT,
    )
    .await
    .expect("a bundle with every catalog table restores");
    assert!(!counts.contains_key("ps_catalog_source_files"));
    assert!(ids(&pool, "ps_catalog_source_files").await.is_empty());

    assert_eq!(
        table_rows(&pool, tables).await,
        exported,
        "the restore brings back exactly the exported rows"
    );
    pool.close().await;
}

pub(crate) fn remove_offer_acquisition_columns(staging: &BackupBundleStaging) {
    let path = staging
        .tables_dir()
        .join(scryer_application::backup_table_part_filename(
            "ps_catalog_sources",
        ));
    let rows = std::fs::read_to_string(&path).unwrap();
    let mut legacy = String::new();
    for line in rows.lines() {
        let mut row: serde_json::Map<String, serde_json::Value> =
            serde_json::from_str(line).unwrap();
        assert!(row.remove("acquisition_enabled").is_some());
        assert!(row.remove("acquisition_connections").is_some());
        legacy.push_str(&serde_json::to_string(&row).unwrap());
        legacy.push('\n');
    }
    assert!(!legacy.is_empty());
    std::fs::write(path, legacy).unwrap();
}

#[tokio::test]
async fn sqlite_restore_without_file_tags_queues_only_orphan_rules() {
    let temp = tempfile::tempdir().unwrap();
    let pool = migrated_pool(&temp).await;
    sqlx::raw_sql(RESTORE_FILE_TAGS_CATALOG)
        .execute(&pool)
        .await
        .unwrap();
    let staging = BackupBundleStaging::new().unwrap();
    let counts = export_parts(
        &pool,
        BACKUP_TABLE_CATALOG,
        LEGACY_FILE_TAG_TABLES,
        &staging,
    )
    .await;
    sqlx::raw_sql(RESTORE_LOCAL_FILE_TAGS)
        .execute(&pool)
        .await
        .unwrap();

    restore_parts(&pool, &counts, &staging).await.unwrap();
    let work: Vec<(String, String, String)> = sqlx::query_as(RESTORED_FILE_TAG_WORK)
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(work, orphan_file_tag_work());
    let marks: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM ps_file_tag_assignments")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(marks, 4, "restore leaves withdrawal to the queued worker");
    pool.close().await;
}

pub(crate) const LEGACY_FILE_TAG_TABLES: &[&str] = &[
    "ps_file_tag_definitions",
    "ps_file_tag_assignments",
    "ps_file_tag_rule_work",
    "ps_file_tag_rule_unreached",
];
pub(crate) const RESTORE_FILE_TAGS_CATALOG: &str = "
    INSERT INTO lifecycle_rule_sets (id, name, state, created_at, updated_at)
    VALUES ('restored-rule', 'Restored rule', 'enabled',
            '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z');
    INSERT INTO titles (id, name, facet, library_id, root_folder_id, created_at)
    VALUES ('file-tag-title', 'Synthetic Movie', 'movie', 'library-movie', 'root-fixture',
            '2026-01-01T00:00:00.000Z');
    INSERT INTO media_files (id, title_id, file_path, size_bytes, created_at)
    VALUES ('f1', 'file-tag-title', '/synthetic/f1.mkv', 1, '2026-01-01T00:00:00.000Z'),
           ('f2', 'file-tag-title', '/synthetic/f2.mkv', 1, '2026-01-01T00:00:00.000Z');";
pub(crate) const RESTORE_LOCAL_FILE_TAGS: &str = "
    INSERT INTO lifecycle_rule_sets (id, name, state, created_at, updated_at)
    VALUES ('local-rule', 'Local rule', 'enabled', '2026-01-01', '2026-01-01');
    INSERT INTO ps_file_tag_assignments (file_id, tag_id, rule_id, measure, assigned_at)
    VALUES ('f1', 'system:low_quality', 'local-rule', 'video_height', '2026-01-01T00:00:00.000Z'),
           ('f2', 'system:low_quality', 'local-rule', 'video_height', '2026-01-01T00:00:00.000Z'),
           ('f1', 'system:low_quality', 'restored-rule', 'video_height', '2026-01-01T00:00:00.000Z'),
           ('f1', 'system:low_quality', '', NULL, '2026-01-01T00:00:00.000Z');
    INSERT INTO ps_file_tag_rule_work (rule_id, facet, cursor)
    VALUES ('local-rule', 'movie', 'old-cursor'), ('restored-rule', 'evaluation', 'old-cursor');";
pub(crate) const RESTORED_FILE_TAG_WORK: &str =
    "SELECT rule_id, facet, cursor FROM ps_file_tag_rule_work ORDER BY rule_id, facet";

pub(crate) fn orphan_file_tag_work() -> Vec<(String, String, String)> {
    ["anime", "movie", "series"]
        .map(|facet| ("local-rule".into(), facet.into(), String::new()))
        .into()
}

#[tokio::test]
async fn sqlite_restore_from_before_episode_segments_tag_seeds_definition() {
    let temp = tempfile::tempdir().unwrap();
    let pool = migrated_pool(&temp).await;
    for custom in [false, true] {
        sqlx::query(
            "DELETE FROM ps_file_tag_definitions
             WHERE id IN ('system:episode_segments', 'system:legacy_container',
                           'system:unsupported_video_codec', 'system:unsupported_audio_codec')",
        )
        .execute(&pool)
        .await
        .unwrap();
        if custom {
            sqlx::raw_sql(CUSTOM_SEGMENTS_TAG_ROWS)
                .execute(&pool)
                .await
                .unwrap();
        }
        let staging = BackupBundleStaging::new().unwrap();
        let counts = export_parts(&pool, BACKUP_TABLE_CATALOG, &[], &staging).await;
        let assignments = table_rows(&pool, ["ps_file_tag_assignments"]).await;
        sqlx::query("DELETE FROM ps_file_tag_definitions WHERE id = 'tag-a'")
            .execute(&pool)
            .await
            .unwrap();

        restore_parts(&pool, &counts, &staging)
            .await
            .expect("a backup before the computed tag restores its definitions");

        let id: String = sqlx::query_scalar(
            "SELECT id FROM ps_file_tag_definitions WHERE code = 'EPISODE_SEGMENTS'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(id, "system:episode_segments");
        let legacy: String = sqlx::query_scalar(
            "SELECT id FROM ps_file_tag_definitions WHERE code = 'LEGACY_CONTAINER'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(legacy, "system:legacy_container");
        let codec_tags = sqlx::query_as(CODEC_TAGS).fetch_all(&pool).await.unwrap();
        assert_codec_tags(codec_tags, custom);
        if custom {
            let (id, name): (String, String) = sqlx::query_as(
                "SELECT id, name FROM ps_file_tag_definitions WHERE code = 'EPISODE_SEGMENTS_TAG_A'",
            )
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(id, "tag-a");
            assert_eq!(name, "My segments");
        }
        assert_eq!(
            table_rows(&pool, ["ps_file_tag_assignments"]).await,
            assignments
        );
    }
    pool.close().await;
}

#[tokio::test]
async fn sqlite_episode_segments_round_trip_through_a_backup() {
    let temp = tempfile::tempdir().unwrap();
    let pool = migrated_pool(&temp).await;
    sqlx::raw_sql(ACTIVE_SEGMENT_ROWS)
        .execute(&pool)
        .await
        .unwrap();
    let tables = ["ps_file_tag_definitions", "ps_episode_file_segments"];
    let expected = table_rows(&pool, tables).await;
    assert!(
        ids(&pool, "ps_file_tag_definitions")
            .await
            .iter()
            .any(|id| id == "system:episode_segments")
    );

    for skip in [&[][..], &FILE_TAG_TABLES[..]] {
        let staging = BackupBundleStaging::new().unwrap();
        let counts = export_parts(&pool, BACKUP_TABLE_CATALOG, skip, &staging).await;
        sqlx::query("DELETE FROM ps_episode_file_segments WHERE id = 'segment-a'")
            .execute(&pool)
            .await
            .unwrap();
        if skip.is_empty() {
            sqlx::query("DELETE FROM ps_file_tag_definitions WHERE id = 'system:episode_segments'")
                .execute(&pool)
                .await
                .unwrap();
        }

        restore_parts(&pool, &counts, &staging).await.unwrap();

        assert_eq!(
            table_rows(&pool, tables).await,
            expected,
            "omitted {skip:?}"
        );
    }
    pool.close().await;
}

#[tokio::test]
async fn sqlite_restore_from_before_offer_downloads_clears_local_links() {
    let temp = tempfile::tempdir().unwrap();
    let pool = migrated_pool(&temp).await;
    sqlx::raw_sql(CATALOG_ROWS).execute(&pool).await.unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM ps_catalog_offer_downloads")
            .fetch_one(&pool)
            .await
            .unwrap(),
        1
    );
    sqlx::query(
        "UPDATE ps_catalog_sources SET acquisition_enabled = 1, acquisition_connections = 5",
    )
    .execute(&pool)
    .await
    .unwrap();
    let staging = BackupBundleStaging::new().unwrap();
    let counts = export_parts(
        &pool,
        BACKUP_TABLE_CATALOG,
        &["ps_catalog_offer_downloads", "ps_catalog_source_accounts"],
        &staging,
    )
    .await;
    remove_offer_acquisition_columns(&staging);
    sqlx::raw_sql(LATER_CATALOG_ROWS)
        .execute(&pool)
        .await
        .unwrap();

    restore_bundle_parts_into_sqlite_pool(
        &pool,
        &counts,
        None,
        &staging.shared_tables_dir().path(),
        BackupCatalog::CURRENT,
    )
    .await
    .expect("a backup from before offer downloads restores its sources");

    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM ps_catalog_offer_downloads")
            .fetch_one(&pool)
            .await
            .unwrap(),
        0
    );
    assert_eq!(ids(&pool, "ps_catalog_sources").await, ["source-a"]);
    let accounts: Vec<(String, String, i64)> =
        sqlx::query_as("SELECT id, url_encrypted, url_revision FROM ps_catalog_source_accounts")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(
        accounts,
        [("legacy:source-a".into(), "synthetic-ciphertext".into(), 1)]
    );
    let acquisition: (i32, i32) = sqlx::query_as(
        "SELECT acquisition_enabled, acquisition_connections FROM ps_catalog_sources WHERE id = 'source-a'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(acquisition, (0, 1));
    pool.close().await;
}

#[tokio::test]
async fn sqlite_restore_of_a_bundle_without_catalog_tables_keeps_their_rows() {
    let temp = tempfile::tempdir().unwrap();
    let pool = migrated_pool(&temp).await;
    sqlx::raw_sql(CATALOG_ROWS).execute(&pool).await.unwrap();
    let staging = BackupBundleStaging::new().unwrap();
    let counts = export_parts(&pool, BACKUP_TABLE_CATALOG, &CATALOG_TABLES, &staging).await;
    sqlx::raw_sql(LATER_CATALOG_ROWS)
        .execute(&pool)
        .await
        .unwrap();
    let before = catalog_rows(&pool).await;

    restore_bundle_parts_into_sqlite_pool(
        &pool,
        &counts,
        None,
        &staging.shared_tables_dir().path(),
        BackupCatalog::CURRENT,
    )
    .await
    .expect("a bundle from a build without the catalog tables restores");

    assert_eq!(
        catalog_rows(&pool).await,
        before,
        "catalog rows the bundle does not carry are neither cleared nor replaced"
    );
    pool.close().await;
}

// ---------------------------------------------------------------------------
// Instant columns of the fork tables
// ---------------------------------------------------------------------------

/// `(column, declared type)` of every column of `table`.
async fn sqlite_column_types(pool: &sqlx::SqlitePool, table: &str) -> BTreeMap<String, String> {
    let rows = sqlx::query("SELECT name, type FROM pragma_table_info(?1)")
        .bind(table)
        .fetch_all(pool)
        .await
        .unwrap();
    rows.iter()
        .map(|row| {
            (
                row.try_get::<String, _>("name").unwrap(),
                row.try_get::<String, _>("type").unwrap(),
            )
        })
        .collect()
}

/// SQLite has no instant type, so the schema names them: every column of an
/// exported fork table that ends in `_at` is declared, every declared one
/// exists as `TEXT`, and a table the backup ignores declares none. The
/// PostgreSQL test checks the same lists against `timestamptz`.
#[tokio::test]
async fn sqlite_declared_fork_instants_match_the_migrated_schema() {
    let temp = tempfile::tempdir().unwrap();
    let pool = migrated_pool(&temp).await;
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
        let columns = sqlite_column_types(&pool, fork.table).await;
        let declared = fork
            .instants
            .iter()
            .map(|column| column.to_string())
            .collect::<BTreeSet<_>>();
        assert_eq!(declared.len(), fork.instants.len(), "{}", fork.table);
        let named = columns
            .keys()
            .filter(|column| column.ends_with("_at"))
            .cloned()
            .collect::<BTreeSet<_>>();
        assert_eq!(named, declared, "instant columns of {}", fork.table);
        for column in &declared {
            assert_eq!(
                columns.get(column).map(String::as_str),
                Some("TEXT"),
                "{}.{column} is TEXT",
                fork.table
            );
        }
    }
    pool.close().await;
}

// ---------------------------------------------------------------------------
// Instants on restore: canonical form of the target engine
// ---------------------------------------------------------------------------

/// Synthetic rows in all five catalog tables with every instant column filled
/// in some row and left null in another, written in canonical form. The SQL
/// is valid on both engines.
pub(crate) const INSTANT_ROWS: &str = r#"
INSERT INTO ps_catalog_sources
    (id, name, adapter, origin, enabled, next_sync_at, last_sync_at, last_sync_outcome,
     archived_at, archived_by_user_id, created_by_user_id, created_at, updated_at)
VALUES ('source-a', 'Fonte A', 'm3u', 'url', 1, '2026-01-02T03:04:05.006Z',
        '2026-01-01T23:59:59.999Z', 'complete', NULL, NULL, 'user-a',
        '2026-01-01T00:00:00.000Z', '2026-01-01T12:00:00.500Z'),
       ('source-b', 'Fonte B', 'm3u', 'upload', 0, NULL, NULL, NULL,
        '2026-01-03T00:00:00.000Z', 'user-a', 'user-a',
        '2025-12-01T00:00:00.000Z', '2026-01-03T00:00:00.000Z');
INSERT INTO ps_catalog_source_snapshots
    (id, source_id, generation, trigger_source, status, url_revision, comparison_status,
     comparison_completed_at, offers_purged_at, started_at, completed_at, activated_at,
     superseded_at)
VALUES ('snapshot-a', 'source-a', 1, 'schedule', 'superseded', 0, 'complete',
        '2026-01-01T00:02:00.000Z', '2026-01-02T00:00:00.000Z', '2026-01-01T00:00:00.000Z',
        '2026-01-01T00:01:00.000Z', '2026-01-01T00:01:00.000Z', '2026-01-01T06:00:00.000Z'),
       ('snapshot-b', 'source-a', 2, 'manual', 'active', 0, 'pending',
        NULL, NULL, '2026-01-01T06:00:00.000Z', '2026-01-01T06:00:30.123Z',
        '2026-01-01T06:00:30.123Z', NULL);
INSERT INTO ps_catalog_offers
    (id, snapshot_id, source_id, ordinal, offer_key, key_version, duplicate_ordinal, kind,
     title_raw, title_normalized)
VALUES ('offer-a', 'snapshot-b', 'source-a', 1,
        'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', 1, 1, 'movie',
        'Filme A', 'filme a'),
       ('offer-b', 'snapshot-b', 'source-a', 2,
        'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb', 1, 1, 'movie',
        'Filme B', 'filme b');
INSERT INTO ps_catalog_matches
    (offer_id, snapshot_id, comparison_run, offer_key, sort_key, verdict, confidence,
     in_plan, in_review, policy_version, computed_at)
VALUES ('offer-a', 'snapshot-b', 1,
        'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', 'filme a',
        'missing', 0, 1, 0, 'v1', '2026-01-01T06:01:00.000Z'),
       ('offer-b', 'snapshot-b', 1,
        'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb', 'filme b',
        'uncertain', 40, 0, 1, 'v1', '2026-01-01T06:01:00.001Z');
INSERT INTO ps_catalog_review_decisions
    (source_id, offer_key, key_version, decision, offer_title, decided_by_user_id, decided_at)
VALUES ('source-a', 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', 1,
        'ignore', 'Filme A', 'user-a', '2026-01-01T07:00:00.000Z'),
       ('source-b', 'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb', 1,
        'reject', 'Filme B', 'user-a', '2025-12-15T00:00:00.000Z');
"#;

/// Turns the second match of [`INSTANT_ROWS`] into a row an edited bundle
/// could carry: its instant is no instant at all.
pub(crate) const INVALID_INSTANT: &str =
    "UPDATE ps_catalog_matches SET computed_at = 'not-an-instant' WHERE offer_id = 'offer-b'";

/// Changes made after the export of [`INSTANT_ROWS`] that a restore undoes,
/// or, when refused, leaves in place.
pub(crate) const LATER_INSTANT_CHANGES: &str = "
UPDATE ps_catalog_sources SET updated_at = '2027-01-01T00:00:00.000Z';
DELETE FROM ps_catalog_matches WHERE offer_id = 'offer-a';
";

/// A row of an upstream table that a refused restore must leave in place.
pub(crate) const LATER_USER: &str = "INSERT INTO users (id, username, created_at, updated_at)
VALUES ('user-later', 'later-user', '2026-02-01T00:00:00.000Z', '2026-02-01T00:00:00.000Z')";

/// The key expression of each catalog table with instants, valid on both
/// engines.
pub(crate) const INSTANT_KEYS: [(&str, &str); 4] = [
    ("ps_catalog_sources", "id"),
    ("ps_catalog_source_snapshots", "id"),
    ("ps_catalog_matches", "offer_id"),
    (
        "ps_catalog_review_decisions",
        "source_id || '/' || offer_key",
    ),
];

/// Per table, the sorted rows of `(key, instant columns...)`, each instant
/// read through `read` (the column name in, an SQL expression out).
pub(crate) async fn sqlite_instant_rows(
    pool: &sqlx::SqlitePool,
    read: impl Fn(&str) -> String,
) -> BTreeMap<String, Vec<Vec<Option<String>>>> {
    let mut tables = BTreeMap::new();
    for (table, key) in INSTANT_KEYS {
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

/// Whether `value` is the fixed-width `YYYY-MM-DDTHH:MM:SS.sssZ` form.
pub(crate) fn is_canonical_instant(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 24
        && bytes.iter().enumerate().all(|(index, byte)| match index {
            4 | 7 => *byte == b'-',
            10 => *byte == b'T',
            13 | 16 => *byte == b':',
            19 => *byte == b'.',
            23 => *byte == b'Z',
            _ => byte.is_ascii_digit(),
        })
}

/// Every table with instants has rows, and every non-null instant is
/// canonical.
pub(crate) fn assert_canonical(rows: &BTreeMap<String, Vec<Vec<Option<String>>>>) {
    for (table, rows) in rows {
        assert!(!rows.is_empty(), "{table} has rows");
        for row in rows {
            for value in row.iter().skip(1).flatten() {
                assert!(is_canonical_instant(value), "{table}: {value}");
            }
        }
    }
}

/// Exports only `tables` into `staging` and returns their row counts.
pub(crate) async fn export_tables(
    pool: &sqlx::SqlitePool,
    tables: &[&str],
    staging: &BackupBundleStaging,
) -> BTreeMap<String, u64> {
    let tables_dir = staging.shared_tables_dir();
    let mut conn = pool.acquire().await.unwrap();
    let mut counts = BTreeMap::new();
    for table in tables {
        let (rows, _) = export_table_part(&mut conn, table, &tables_dir)
            .await
            .unwrap();
        counts.insert(table.to_string(), rows);
    }
    counts
}

/// The real SQLite restore of the parts in `staging`, with this build's
/// catalog.
pub(crate) async fn restore_parts(
    pool: &sqlx::SqlitePool,
    counts: &BTreeMap<String, u64>,
    staging: &BackupBundleStaging,
) -> scryer_application::AppResult<()> {
    restore_bundle_parts_into_sqlite_pool(
        pool,
        counts,
        None,
        &staging.shared_tables_dir().path(),
        BackupCatalog::CURRENT,
    )
    .await
}

pub(crate) async fn user_ids(pool: &sqlx::SqlitePool) -> Vec<String> {
    sqlx::query_scalar("SELECT id FROM users ORDER BY id")
        .fetch_all(pool)
        .await
        .unwrap()
}

/// The facts of a refused restore, as `(key, text)`.
pub(crate) fn text_facts(error: &AppError) -> BTreeMap<&'static str, String> {
    error
        .refusal_facts()
        .iter()
        .filter_map(|fact| match &fact.value {
            scryer_application::RefusalFactValue::Text(text) => Some((fact.key, text.clone())),
            scryer_application::RefusalFactValue::List(_) => None,
        })
        .collect()
}

#[test]
fn the_canonical_shape_is_fixed_width_utc_milliseconds() {
    assert!(is_canonical_instant("2026-01-01T00:03:00.000Z"));
    for value in [
        "2026-01-01T00:03:00Z",
        "2026-01-01T00:03:00.000+00:00",
        "2026-01-01 00:03:00.000Z",
        "2026-01-01T00:03:00.0000Z",
    ] {
        assert!(!is_canonical_instant(value), "{value}");
    }
}

/// Same engine, canonical data: the restore writes back exactly the bytes
/// it exported, nulls included.
#[tokio::test]
async fn sqlite_restore_keeps_canonical_instants_byte_for_byte() {
    let temp = tempfile::tempdir().unwrap();
    let pool = migrated_pool(&temp).await;
    sqlx::raw_sql(INSTANT_ROWS).execute(&pool).await.unwrap();
    let exported = catalog_rows(&pool).await;
    let instants = sqlite_instant_rows(&pool, str::to_string).await;
    assert_canonical(&instants);
    let staging = BackupBundleStaging::new().unwrap();
    let counts = export_parts(&pool, BACKUP_TABLE_CATALOG, &[], &staging).await;
    sqlx::raw_sql(LATER_INSTANT_CHANGES)
        .execute(&pool)
        .await
        .unwrap();

    restore_parts(&pool, &counts, &staging)
        .await
        .expect("a canonical bundle restores");

    assert_eq!(catalog_rows(&pool).await, exported);
    assert_eq!(sqlite_instant_rows(&pool, str::to_string).await, instants);
    let archived: (Option<String>, Option<String>) = sqlx::query_as(
        "SELECT next_sync_at, archived_at FROM ps_catalog_sources WHERE id = 'source-b'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        archived,
        (None, Some("2026-01-03T00:00:00.000Z".to_string())),
        "a null instant stays null"
    );
    pool.close().await;
}

/// One instant spelled six ways in an edited or older bundle comes back as
/// one text, so it ties in every ordering by instant; one millisecond later
/// still sorts after it.
#[tokio::test]
async fn sqlite_restore_makes_equal_instants_identical_and_tied() {
    let temp = tempfile::tempdir().unwrap();
    let pool = migrated_pool(&temp).await;
    sqlx::raw_sql(
        "INSERT INTO ps_catalog_sources (id, name, adapter, origin, created_at, updated_at)
         VALUES ('source-s', 'Fonte S', 'm3u', 'upload',
                 '2026-01-01T00:00:00+00:00', '2026-01-01T00:00:00Z')",
    )
    .execute(&pool)
    .await
    .unwrap();
    let spellings = [
        ('1', "2026-01-01T00:03:00.000Z"),
        ('2', "2026-01-01T00:03:00Z"),
        ('3', "2026-01-01T00:03:00+00:00"),
        ('4', "2026-01-01T00:03:00.000000+00:00"),
        ('5', "2026-01-01T02:03:00+02:00"),
        ('6', "2025-12-31T21:03:00.000-03:00"),
        ('0', "2026-01-01T00:03:00.001Z"),
    ];
    for (key, decided_at) in spellings {
        sqlx::query(
            "INSERT INTO ps_catalog_review_decisions
                 (source_id, offer_key, key_version, decision, offer_title,
                  decided_by_user_id, decided_at)
             VALUES ('source-s', ?1, 1, 'ignore', 'Item', 'user-a', ?2)",
        )
        .bind(key.to_string().repeat(64))
        .bind(decided_at)
        .execute(&pool)
        .await
        .unwrap();
    }
    let ordered = |pool: sqlx::SqlitePool| async move {
        sqlx::query_scalar::<_, String>(
            "SELECT substr(offer_key, 1, 1) FROM ps_catalog_review_decisions
              WHERE source_id = 'source-s' ORDER BY decided_at, offer_key",
        )
        .fetch_all(&pool)
        .await
        .unwrap()
        .concat()
    };
    assert_ne!(
        ordered(pool.clone()).await,
        "1234560",
        "as spelled, equal instants do not tie"
    );
    let staging = BackupBundleStaging::new().unwrap();
    let counts = export_parts(&pool, BACKUP_TABLE_CATALOG, &[], &staging).await;

    restore_parts(&pool, &counts, &staging)
        .await
        .expect("a bundle with other spellings restores");

    let distinct: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT decided_at FROM ps_catalog_review_decisions
          WHERE source_id = 'source-s' ORDER BY decided_at",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        distinct,
        ["2026-01-01T00:03:00.000Z", "2026-01-01T00:03:00.001Z"]
    );
    assert_eq!(ordered(pool.clone()).await, "1234560");
    let source: (String, String) = sqlx::query_as(
        "SELECT created_at, updated_at FROM ps_catalog_sources WHERE id = 'source-s'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        source,
        (
            "2026-01-01T00:00:00.000Z".to_string(),
            "2026-01-01T00:00:00.000Z".to_string()
        )
    );
    pool.close().await;
}

/// An instant that is not one refuses the restore with its code and facts,
/// and the rollback leaves every table, fork and upstream, as it was.
#[tokio::test]
async fn sqlite_restore_refuses_an_invalid_instant_and_writes_nothing() {
    let temp = tempfile::tempdir().unwrap();
    let pool = migrated_pool(&temp).await;
    sqlx::raw_sql(INSTANT_ROWS).execute(&pool).await.unwrap();
    sqlx::raw_sql(INVALID_INSTANT).execute(&pool).await.unwrap();
    let staging = BackupBundleStaging::new().unwrap();
    let counts = export_parts(&pool, BACKUP_TABLE_CATALOG, &[], &staging).await;
    sqlx::raw_sql(LATER_INSTANT_CHANGES)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::raw_sql(LATER_USER).execute(&pool).await.unwrap();
    let catalog_before = catalog_rows(&pool).await;
    let users_before = user_ids(&pool).await;
    assert!(users_before.contains(&"user-later".to_string()));

    let error = restore_parts(&pool, &counts, &staging)
        .await
        .expect_err("an invalid instant is refused");

    assert_eq!(
        error.validation_reason(),
        Some(scryer_application::error_reasons::security::BACKUP_BUNDLE_FORK_TABLE_INSTANT_INVALID)
    );
    let facts = text_facts(&error);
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
    assert_eq!(catalog_rows(&pool).await, catalog_before);
    assert_eq!(user_ids(&pool).await, users_before);
    pool.close().await;
}

#[tokio::test]
async fn sqlite_restore_keeps_uncertain_cost_without_restoring_live_reservations() {
    let temp = tempfile::tempdir().unwrap();
    let pool = migrated_pool(&temp).await;
    sqlx::raw_sql(
        "INSERT INTO ps_identify_budgets
         (budget_id, cap_usd_micros, spent_usd_micros, reserved_usd_micros, uncertain_usd_micros, updated_at)
         VALUES ('budget', 100, 5, 15, 20, '2026-01-01T00:00:00.000Z');
         INSERT INTO ps_identify_budget_reservations
         (reservation_id, budget_id, run_id, dossier_hash, model_id, attempt_kind, max_cost_usd_micros, status, created_at)
         VALUES ('reservation', 'budget', 'run', '0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef',
                 'fixture', 'primary', 15, 'reserved', '2026-01-01T00:00:00.000Z');"
    ).execute(&pool).await.unwrap();
    let staging = BackupBundleStaging::new().unwrap();
    let counts = export_parts(&pool, BACKUP_TABLE_CATALOG, &[], &staging).await;
    assert_eq!(counts.get("ps_identify_budgets"), Some(&1));
    assert!(!counts.contains_key("ps_identify_budget_reservations"));

    restore_bundle_parts_into_sqlite_pool(
        &pool,
        &counts,
        None,
        &staging.shared_tables_dir().path(),
        BackupCatalog::CURRENT,
    )
    .await
    .unwrap();

    let accounting: (i64, i64, i64) = sqlx::query_as(
        "SELECT spent_usd_micros, reserved_usd_micros, uncertain_usd_micros
         FROM ps_identify_budgets WHERE budget_id = 'budget'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(accounting, (5, 0, 20));
    let reservations: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM ps_identify_budget_reservations")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(reservations, 0);
    pool.close().await;
}

pub(crate) const DRIVE_ACCOUNT_FIXTURE: &str = "
    INSERT INTO ps_drive_accounts
        (id, kind, email, key_id, secret_encrypted, sort_order, created_at, updated_at)
    VALUES
        ('backup-drive', 'service_account', 'fixture@example.invalid', 'fixture-key',
         'synthetic-sealed-key', 0, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');
    INSERT INTO ps_drive_write_access
        (account_id, revision, credential_revision, enabled_by, enabled_at)
    VALUES ('backup-drive', 2, 1, 'fixture-operator', '2026-01-01T00:00:00Z');
";

#[tokio::test]
async fn sqlite_restore_keeps_drive_credentials_but_resets_write_access() {
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        let temp = tempfile::tempdir().unwrap();
        let pool = migrated_pool(&temp).await;
        sqlx::raw_sql(DRIVE_ACCOUNT_FIXTURE)
            .execute(&pool)
            .await
            .unwrap();
        let staging = BackupBundleStaging::new().unwrap();
        let counts = export_parts(&pool, BACKUP_TABLE_CATALOG, &[], &staging).await;
        assert_eq!(counts.get("ps_drive_accounts"), Some(&1));
        assert!(!counts.contains_key("ps_drive_write_access"));

        restore_parts(&pool, &counts, &staging).await.unwrap();
        let connection: (String, Option<i64>) = sqlx::query_as(
            "SELECT a.secret_encrypted, w.credential_revision
             FROM ps_drive_accounts a LEFT JOIN ps_drive_write_access w ON w.account_id = a.id
             WHERE a.id = 'backup-drive'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(connection, ("synthetic-sealed-key".into(), None));
        pool.close().await;
    })
    .await
    .expect("SQLite Drive backup and restore complete");
}

pub(crate) const TELEGRAM_FIXTURE: &str = "
    INSERT INTO ps_telegram_account (id, revision, account_id, api_encrypted, session_encrypted, state, updated_at)
    VALUES (1, 1, 17, 'fixture-hash', 'fixture-session', 'CONNECTED', '2026-01-01T00:00:00Z');
    INSERT INTO ps_telegram_channels (account_id, id, kind, name, sort_name, level, content, reasons, generation, seen_at)
    VALUES (17, 42, 'CHANNEL', 'Example', 'example', 'NONE', 'MIXED', '[]', 'fixture', '2026-01-01T00:00:00Z');
";

#[tokio::test]
async fn sqlite_restore_clears_telegram_session_and_credentials() {
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        let temp = tempfile::tempdir().unwrap();
        let pool = migrated_pool(&temp).await;
        sqlx::raw_sql(TELEGRAM_FIXTURE)
            .execute(&pool)
            .await
            .unwrap();
        let staging = BackupBundleStaging::new().unwrap();
        let counts = export_parts(&pool, BACKUP_TABLE_CATALOG, &[], &staging).await;
        assert!(!counts.contains_key("ps_telegram_account"));
        assert_eq!(counts.get("ps_telegram_channels"), Some(&1));

        restore_parts(&pool, &counts, &staging).await.unwrap();
        let remaining: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM ps_telegram_account")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(remaining, 0);
        pool.close().await;
    })
    .await
    .expect("SQLite Telegram backup and restore complete");
}
