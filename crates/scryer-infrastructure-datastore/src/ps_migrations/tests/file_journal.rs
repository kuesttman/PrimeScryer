use super::{PS_MIGRATIONS, PgScratch, memory_pool};
use crate::MigrationMode;

macro_rules! assert_open_destination_claim {
    ($pool:expr) => {{
        let pool = $pool;
        sqlx::query(
            "INSERT INTO ps_file_batches (id, kind, title_id, created_at)
             VALUES ('batch', 'rename', 'title', '2026-01-01T00:00:00Z')",
        )
        .execute(pool)
        .await
        .expect("record a rename batch");
        let first = "INSERT INTO ps_file_operations
            (id, batch_id, sequence, stage, kind, medium, title_id, file_id,
             source_path, destination_path, size_bytes, state, created_at)
             VALUES ('first', 'batch', 0, 0, 'move', 'local', 'title', 'file-1',
                     '/synthetic/source-a', '/synthetic/destination', 3, 'open',
                     '2026-01-01T00:00:00Z')";
        sqlx::query(first)
            .execute(pool)
            .await
            .expect("record an open intent");
        let second = "INSERT INTO ps_file_operations
            (id, batch_id, sequence, stage, kind, medium, title_id, file_id,
             source_path, destination_path, size_bytes, state, created_at)
             VALUES ('second', 'batch', 1, 0, 'move', 'local', 'title', 'file-2',
                     '/synthetic/source-b', '/synthetic/destination', 4, 'open',
                     '2026-01-01T00:00:00Z')";
        let error = sqlx::query(second)
            .execute(pool)
            .await
            .expect_err("an open intent reserves its destination");
        assert!(error.as_database_error().unwrap().is_unique_violation());
        sqlx::query(
            "UPDATE ps_file_operations
             SET state = 'failed', closed_at = '2026-01-01T00:00:01Z'
             WHERE id = 'first'",
        )
        .execute(pool)
        .await
        .expect("close the failed intent");
        sqlx::query(second)
            .execute(pool)
            .await
            .expect("the closed operation releases the destination");
    }};
}

#[tokio::test]
async fn sqlite_file_journal_reserves_open_destinations() {
    let pool = memory_pool().await;
    super::super::sqlite::run_ps_migrations_with(&pool, MigrationMode::Apply, PS_MIGRATIONS)
        .await
        .unwrap();
    assert_open_destination_claim!(&pool);
}

#[tokio::test]
async fn postgres_file_journal_reserves_open_destinations() {
    let Some(scratch) = PgScratch::create("postgres_file_journal_reserves_open_destinations").await
    else {
        return;
    };
    let pool = scratch.pool().await;
    super::super::postgres::run_ps_migrations_with(&pool, MigrationMode::Apply, PS_MIGRATIONS)
        .await
        .unwrap();
    assert_open_destination_claim!(&pool);
    pool.close().await;
    scratch.finish().await;
}
