//! PrimeScryer: the storage tables of migration 0007 through the real SQLite
//! backup. The PostgreSQL tests reuse the rows and the engine-neutral facts.

use std::collections::{BTreeMap, BTreeSet};

use scryer_application::{
    BACKUP_TABLE_CATALOG, BackupBundleStaging, BackupTableClassification, PRIMESCRYER_BACKUP_TABLES,
};

use super::{export_parts, migrated_pool, restore_parts};

pub(crate) const STORAGE_TABLES: [&str; 6] = [
    "ps_storage_connections",
    "ps_storage_root_bindings",
    "ps_storage_inventory_runs",
    "ps_storage_objects",
    "ps_storage_file_links",
    "ps_storage_discrepancies",
];

/// Synthetic rows in every storage table; no real account, folder, title or
/// path. Generation 2 is being built and holds an id the active generation
/// also holds, with other facts. The SQL is valid on both engines.
pub(crate) const STORAGE_ROWS: &str = r#"
INSERT INTO ps_storage_connections
    (id, name, provider, auth_kind, access_scope, credential_encrypted, credential_revision,
     enabled, status, last_verified_at, created_by_user_id, created_at, updated_at)
VALUES ('conn-a', 'Conta A', 'google_drive', 'oauth_user', 'metadata_read',
        'synthetic-envelope', 1, 1, 'ready', '2026-01-01T00:00:30.000Z', 'user-a',
        '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z');
INSERT INTO ps_storage_root_bindings
    (id, connection_id, library_root_id, remote_folder_id, last_generation,
     created_by_user_id, created_at, updated_at)
VALUES ('bind-a', 'conn-a', 'root-a', 'folder-a', 2, 'user-a',
        '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z');
INSERT INTO ps_storage_inventory_runs
    (id, binding_id, generation, trigger_source, status, folders_listed, objects_seen,
     quota_units, started_at, completed_at, activated_at)
VALUES ('run-1', 'bind-a', 1, 'manual', 'active', 1, 2, 105,
        '2026-01-01T00:01:00.000Z', '2026-01-01T00:02:00.000Z', '2026-01-01T00:02:00.000Z'),
       ('run-2', 'bind-a', 2, 'schedule', 'building', 0, 1, 100,
        '2026-01-02T00:01:00.000Z', NULL, NULL);
INSERT INTO ps_storage_objects
    (binding_id, generation, remote_id, parent_remote_id, name, relative_path, path_key, kind,
     mime_type, size_bytes, md5, sha256, head_revision_id, remote_version, remote_modified_at,
     children_listed)
VALUES ('bind-a', 1, 'dir-1', 'folder-a', 'Serie A', 'Serie A',
        '1111111111111111111111111111111111111111111111111111111111111111', 'folder',
        NULL, NULL, NULL, NULL, NULL, 4, '2025-12-01T10:00:00.000Z', 1),
       ('bind-a', 1, 'file-x', 'dir-1', 'Episodio 01.mkv', 'Serie A/Episodio 01.mkv',
        '2222222222222222222222222222222222222222222222222222222222222222', 'video',
        'video/x-matroska', 1000, 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',
        'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', 'rev-1', 7,
        '2025-12-01T10:00:00.000Z', 0),
       ('bind-a', 2, 'file-x', 'dir-1', 'Episodio 01.mkv', 'Serie A/Episodio 01.mkv',
        '2222222222222222222222222222222222222222222222222222222222222222', 'video',
        'video/x-matroska', 1111, 'cccccccccccccccccccccccccccccccc',
        'cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc', 'rev-2', 8,
        '2026-01-02T00:00:00.000Z', 0);
INSERT INTO ps_storage_file_links
    (media_file_id, binding_id, remote_id, head_revision_id, remote_version, size_bytes, md5,
     sha256, generation, verified_at)
VALUES ('media-x', 'bind-a', 'file-x', 'rev-1', 7, 1000, 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',
        'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', 1,
        '2026-01-01T00:05:00.000Z');
INSERT INTO ps_storage_discrepancies
    (id, binding_id, kind, subject_key, remote_id, media_file_id, path_key, detail_json,
     generation, decision, decided_by_user_id, decided_at, created_at, updated_at)
VALUES ('case-1', 'bind-a', 'local_only',
        'dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd', NULL, 'media-y',
        '3333333333333333333333333333333333333333333333333333333333333333',
        '{"size_bytes":2000}', 1, 'explained', 'user-a', '2026-01-01T00:06:00.000Z',
        '2026-01-01T00:03:00.000Z', '2026-01-01T00:06:00.000Z'),
       ('case-2', 'bind-a', 'shortcut',
        'eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee', 'link-1', NULL,
        '4444444444444444444444444444444444444444444444444444444444444444', '{}', 1, NULL,
        NULL, NULL, '2026-01-01T00:03:00.000Z', '2026-01-01T00:03:00.000Z');
"#;

/// Changes made after the export: a second connection with its own binding,
/// run, object, link and discrepancy, an exported object rewritten and an
/// exported discrepancy gone.
pub(crate) const LATER_STORAGE_ROWS: &str = r#"
INSERT INTO ps_storage_connections
    (id, name, provider, auth_kind, access_scope, created_at, updated_at)
VALUES ('conn-b', 'Conta B', 'google_drive', 'service_account', 'metadata_read',
        '2026-02-01T00:00:00.000Z', '2026-02-01T00:00:00.000Z');
INSERT INTO ps_storage_root_bindings
    (id, connection_id, library_root_id, remote_folder_id, last_generation, created_at,
     updated_at)
VALUES ('bind-b', 'conn-b', 'root-b', 'folder-b', 1,
        '2026-02-01T00:00:00.000Z', '2026-02-01T00:00:00.000Z');
INSERT INTO ps_storage_inventory_runs
    (id, binding_id, generation, trigger_source, status, started_at)
VALUES ('run-b', 'bind-b', 1, 'manual', 'building', '2026-02-01T00:01:00.000Z');
INSERT INTO ps_storage_objects
    (binding_id, generation, remote_id, name, relative_path, path_key, kind)
VALUES ('bind-b', 1, 'file-z', 'Item Z.mkv', 'Item Z.mkv',
        '5555555555555555555555555555555555555555555555555555555555555555', 'video');
INSERT INTO ps_storage_file_links
    (media_file_id, binding_id, remote_id, size_bytes, generation, verified_at)
VALUES ('media-z', 'bind-b', 'file-z', 3000, 1, '2026-02-01T00:02:00.000Z');
INSERT INTO ps_storage_discrepancies
    (id, binding_id, kind, subject_key, generation, created_at, updated_at)
VALUES ('case-b', 'bind-b', 'remote_only',
        'ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff', 1,
        '2026-02-01T00:03:00.000Z', '2026-02-01T00:03:00.000Z');
UPDATE ps_storage_objects SET size_bytes = 9, head_revision_id = 'rev-9'
 WHERE binding_id = 'bind-a' AND generation = 1 AND remote_id = 'file-x';
DELETE FROM ps_storage_discrepancies WHERE id = 'case-2';
"#;

/// One line per row of every storage table, built from the columns that are
/// not instants, so the lines are the same text on both engines. Each query
/// is valid on both.
pub(crate) const STORAGE_FACTS: [&str; 6] = [
    "SELECT 'connection|' || id || '|' || name || '|' || auth_kind || '|' || status
            || '|' || CAST(enabled AS TEXT) || '|' || CAST(credential_revision AS TEXT)
            || '|' || COALESCE(credential_encrypted, '-')
       FROM ps_storage_connections",
    "SELECT 'binding|' || id || '|' || connection_id || '|' || library_root_id
            || '|' || COALESCE(remote_drive_id, '-') || '|' || remote_folder_id
            || '|' || name_encoding || '|' || CAST(last_generation AS TEXT)
       FROM ps_storage_root_bindings",
    "SELECT 'run|' || id || '|' || binding_id || '|' || CAST(generation AS TEXT)
            || '|' || trigger_source || '|' || status || '|' || COALESCE(failure_reason, '-')
            || '|' || CAST(quota_units AS TEXT)
       FROM ps_storage_inventory_runs",
    "SELECT 'object|' || binding_id || '|' || CAST(generation AS TEXT) || '|' || remote_id
            || '|' || relative_path || '|' || kind
            || '|' || COALESCE(CAST(size_bytes AS TEXT), '-') || '|' || COALESCE(sha256, '-')
            || '|' || COALESCE(CAST(remote_version AS TEXT), '-')
            || '|' || CAST(children_listed AS TEXT)
       FROM ps_storage_objects",
    "SELECT 'link|' || media_file_id || '|' || binding_id || '|' || remote_id
            || '|' || CAST(size_bytes AS TEXT) || '|' || COALESCE(md5, '-')
            || '|' || CAST(generation AS TEXT)
       FROM ps_storage_file_links",
    "SELECT 'discrepancy|' || id || '|' || binding_id || '|' || kind || '|' || subject_key
            || '|' || COALESCE(media_file_id, '-') || '|' || detail_json
            || '|' || COALESCE(decision, '-')
       FROM ps_storage_discrepancies",
];

/// The sorted [`STORAGE_FACTS`] lines of a SQLite database.
pub(crate) async fn storage_facts(pool: &sqlx::SqlitePool) -> Vec<String> {
    let mut facts = Vec::new();
    for query in STORAGE_FACTS {
        facts.extend(
            sqlx::query_scalar::<_, String>(query)
                .fetch_all(pool)
                .await
                .unwrap(),
        );
    }
    facts.sort();
    facts
}

/// Every row of every storage table, as sorted JSON per table.
async fn storage_rows(pool: &sqlx::SqlitePool) -> BTreeMap<String, Vec<String>> {
    let mut rows = BTreeMap::new();
    for table in STORAGE_TABLES {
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
fn storage_backup_exports_every_storage_table() {
    let classified = BACKUP_TABLE_CATALOG
        .iter()
        .filter(|entry| entry.table.starts_with("ps_storage_"))
        .map(|entry| (entry.table, entry.classification))
        .collect::<BTreeMap<_, _>>();
    assert_eq!(
        classified,
        STORAGE_TABLES
            .into_iter()
            .map(|table| (table, BackupTableClassification::Export))
            .collect::<BTreeMap<_, _>>()
    );
    let declared = PRIMESCRYER_BACKUP_TABLES
        .iter()
        .map(|table| table.table)
        .filter(|table| table.starts_with("ps_storage_"))
        .collect::<BTreeSet<_>>();
    assert_eq!(
        declared,
        STORAGE_TABLES.into_iter().collect::<BTreeSet<_>>()
    );
    // No storage table reaches an upstream table through a foreign key, so
    // a restore never has to choose between them.
    for table in PRIMESCRYER_BACKUP_TABLES {
        if table.table.starts_with("ps_storage_") {
            for referenced in table.references {
                assert!(STORAGE_TABLES.contains(referenced), "{}", table.table);
            }
        }
    }
}

#[tokio::test]
async fn sqlite_storage_tables_round_trip_through_a_backup() {
    let temp = tempfile::tempdir().unwrap();
    let pool = migrated_pool(&temp).await;
    sqlx::raw_sql(STORAGE_ROWS).execute(&pool).await.unwrap();
    let exported = storage_rows(&pool).await;
    assert_eq!(
        exported.values().map(Vec::len).collect::<Vec<_>>(),
        [1, 2, 1, 2, 3, 1],
        "rows per table, in table name order"
    );
    let staging = BackupBundleStaging::new().unwrap();
    let counts = export_parts(&pool, BACKUP_TABLE_CATALOG, &[], &staging).await;
    for (table, rows) in &exported {
        assert_eq!(counts.get(table), Some(&(rows.len() as u64)), "{table}");
    }
    sqlx::raw_sql(LATER_STORAGE_ROWS)
        .execute(&pool)
        .await
        .unwrap();
    assert_ne!(storage_rows(&pool).await, exported);

    restore_parts(&pool, &counts, &staging)
        .await
        .expect("a bundle with every storage table restores");

    assert_eq!(
        storage_rows(&pool).await,
        exported,
        "the restore brings back exactly the exported rows, both generations included"
    );
    pool.close().await;
}

#[tokio::test]
async fn sqlite_restore_of_a_bundle_without_storage_tables_keeps_their_rows() {
    let temp = tempfile::tempdir().unwrap();
    let pool = migrated_pool(&temp).await;
    sqlx::raw_sql(STORAGE_ROWS).execute(&pool).await.unwrap();
    let staging = BackupBundleStaging::new().unwrap();
    let counts = export_parts(&pool, BACKUP_TABLE_CATALOG, &STORAGE_TABLES, &staging).await;
    sqlx::raw_sql(LATER_STORAGE_ROWS)
        .execute(&pool)
        .await
        .unwrap();
    let before = storage_rows(&pool).await;

    restore_parts(&pool, &counts, &staging)
        .await
        .expect("a bundle from a build without the storage tables restores");

    assert_eq!(
        storage_rows(&pool).await,
        before,
        "storage rows the bundle does not carry are neither cleared nor replaced"
    );
    pool.close().await;
}
