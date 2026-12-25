//! PrimeScryer: the storage tables of migration 0007 through the real
//! PostgreSQL backup, and through a bundle that crosses engines.

use std::collections::BTreeMap;

use scryer_application::{BACKUP_TABLE_CATALOG, BackupBundleStaging};
use sqlx::postgres::PgPool;

use super::{Scratch, export_parts, export_tables, restore_parts, sqlite_side};
use sqlite_side::storage::{
    LATER_STORAGE_ROWS, STORAGE_FACTS, STORAGE_ROWS, STORAGE_TABLES, storage_facts,
};

/// The sorted [`STORAGE_FACTS`] lines of a PostgreSQL schema.
async fn pg_storage_facts(pool: &PgPool) -> Vec<String> {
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
async fn storage_rows(pool: &PgPool) -> BTreeMap<String, Vec<String>> {
    let mut rows = BTreeMap::new();
    for table in STORAGE_TABLES {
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
async fn postgres_storage_tables_round_trip_through_a_backup() {
    let Some(scratch) =
        Scratch::create("postgres_storage_tables_round_trip_through_a_backup").await
    else {
        return;
    };
    let pool = scratch.pool();
    sqlx::raw_sql(STORAGE_ROWS).execute(pool).await.unwrap();
    let exported = storage_rows(pool).await;
    let staging = BackupBundleStaging::new().unwrap();
    let counts = export_parts(pool, BACKUP_TABLE_CATALOG, &[], &staging).await;
    for (table, rows) in &exported {
        assert_eq!(counts.get(table), Some(&(rows.len() as u64)), "{table}");
    }
    sqlx::raw_sql(LATER_STORAGE_ROWS)
        .execute(pool)
        .await
        .unwrap();
    assert_ne!(storage_rows(pool).await, exported);

    restore_parts(pool, &counts, &staging)
        .await
        .expect("a bundle with every storage table restores");

    assert_eq!(
        storage_rows(pool).await,
        exported,
        "the restore brings back exactly the exported rows, both generations included"
    );
    scratch.finish().await;
}

#[tokio::test]
async fn postgres_restore_of_a_bundle_without_storage_tables_keeps_their_rows() {
    let Some(scratch) =
        Scratch::create("postgres_restore_of_a_bundle_without_storage_tables_keeps_their_rows")
            .await
    else {
        return;
    };
    let pool = scratch.pool();
    sqlx::raw_sql(STORAGE_ROWS).execute(pool).await.unwrap();
    let staging = BackupBundleStaging::new().unwrap();
    let counts = export_parts(pool, BACKUP_TABLE_CATALOG, &STORAGE_TABLES, &staging).await;
    sqlx::raw_sql(LATER_STORAGE_ROWS)
        .execute(pool)
        .await
        .unwrap();
    let before = storage_rows(pool).await;

    restore_parts(pool, &counts, &staging)
        .await
        .expect("a bundle from a build without the storage tables restores");

    assert_eq!(
        storage_rows(pool).await,
        before,
        "storage rows the bundle does not carry are neither cleared nor replaced"
    );
    scratch.finish().await;
}

/// The storage tables come from PostgreSQL and the upstream tables from the
/// SQLite target itself, so the test exercises the storage columns across
/// engines and nothing of the upstream's.
#[tokio::test]
async fn postgres_storage_bundle_restores_into_sqlite() {
    let Some(scratch) = Scratch::create("postgres_storage_bundle_restores_into_sqlite").await
    else {
        return;
    };
    let pool = scratch.pool();
    sqlx::raw_sql(STORAGE_ROWS).execute(pool).await.unwrap();
    let expected = pg_storage_facts(pool).await;
    assert_eq!(expected.len(), 10);
    let temp = tempfile::tempdir().unwrap();
    let target = sqlite_side::migrated_pool(&temp).await;
    let staging = BackupBundleStaging::new().unwrap();
    let mut counts = export_tables(pool, &STORAGE_TABLES, &staging).await;
    counts.extend(
        sqlite_side::export_parts(&target, BACKUP_TABLE_CATALOG, &STORAGE_TABLES, &staging).await,
    );

    sqlite_side::restore_parts(&target, &counts, &staging)
        .await
        .expect("a PostgreSQL bundle with the storage tables restores into SQLite");

    assert_eq!(storage_facts(&target).await, expected);
    target.close().await;
    scratch.finish().await;
}

#[tokio::test]
async fn sqlite_storage_bundle_restores_into_postgres() {
    let Some(scratch) = Scratch::create("sqlite_storage_bundle_restores_into_postgres").await
    else {
        return;
    };
    let pool = scratch.pool();
    let temp = tempfile::tempdir().unwrap();
    let source = sqlite_side::migrated_pool(&temp).await;
    sqlx::raw_sql(STORAGE_ROWS).execute(&source).await.unwrap();
    let expected = storage_facts(&source).await;
    assert_eq!(expected.len(), 10);
    let staging = BackupBundleStaging::new().unwrap();
    let mut counts = sqlite_side::export_tables(&source, &STORAGE_TABLES, &staging).await;
    counts.extend(export_parts(pool, BACKUP_TABLE_CATALOG, &STORAGE_TABLES, &staging).await);

    restore_parts(pool, &counts, &staging)
        .await
        .expect("a SQLite bundle with the storage tables restores into PostgreSQL");

    assert_eq!(pg_storage_facts(pool).await, expected);
    source.close().await;
    scratch.finish().await;
}
