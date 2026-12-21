use super::{PgScratch, memory_pool};
use crate::MigrationMode;
use crate::maintenance_indexes::{INDEXES, index_exists, reconcile};
use crate::queries::sql_runtime::StoreDatastore;

#[test]
fn maintenance_ddl_only_creates_the_approved_indexes() {
    let expected = [
        "ps_idx_search_candidate_sources_seen_at ON indexer_search_candidate_sources (first_seen_at)",
        "ps_idx_search_runs_created_at ON indexer_search_runs (created_at)",
        "ps_idx_search_listing_runs_created_at ON indexer_search_listing_runs (created_at)",
        "ps_idx_search_listing_readers_observed_at ON indexer_search_listing_readers (observed_at)",
        "ps_idx_search_listings_advanced_at ON indexer_search_listings (advanced_at)",
        "ps_idx_lifecycle_claims_active_expiry ON lifecycle_claims (state, expires_at)",
        "ps_idx_lifecycle_claims_sweep ON lifecycle_claims (state, created_at, id)",
    ];
    let actual: Vec<_> = INDEXES.iter().map(|index| index.ddl()).collect();
    assert_eq!(
        actual,
        expected.map(|index| format!("CREATE INDEX IF NOT EXISTS {index}"))
    );
}

const PLAN_CASES: &[(&str, &str)] = &[
    (
        "SELECT id FROM indexer_search_candidate_sources WHERE first_seen_at < '2026-01-01' ORDER BY first_seen_at LIMIT 500",
        "ps_idx_search_candidate_sources_seen_at",
    ),
    (
        "SELECT id FROM indexer_search_runs WHERE created_at < '2026-01-01' ORDER BY created_at LIMIT 500",
        "ps_idx_search_runs_created_at",
    ),
    (
        "SELECT 1 FROM lifecycle_claims WHERE state = 'active' AND expires_at <= '2026-01-01' LIMIT 1",
        "ps_idx_lifecycle_claims_active_expiry",
    ),
    (
        "SELECT title_id FROM lifecycle_claims WHERE state = 'dormant' ORDER BY created_at, id LIMIT 500",
        "ps_idx_lifecycle_claims_sweep",
    ),
];

#[tokio::test]
async fn sqlite_maintenance_index_reconciliation_and_query_plans() {
    let pool = memory_pool().await;
    crate::migrations::replay_source_catalog_for_fresh_install(&pool, None, true)
        .await
        .unwrap();
    let db = StoreDatastore::sqlite(pool.clone(), Default::default());
    reconcile(&db, MigrationMode::Apply).await.unwrap();
    sqlx::query("DROP INDEX ps_idx_search_candidate_sources_seen_at")
        .execute(&pool)
        .await
        .unwrap();
    reconcile(&db, MigrationMode::ValidateOnly).await.unwrap();
    assert!(!index_exists(&db, &INDEXES[0]).await.unwrap());
    reconcile(&db, MigrationMode::Apply).await.unwrap();
    assert!(index_exists(&db, &INDEXES[0]).await.unwrap());

    for (query, index) in PLAN_CASES {
        let sql = format!("EXPLAIN QUERY PLAN {query}");
        let rows: Vec<(i64, i64, i64, String)> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .fetch_all(&pool)
            .await
            .unwrap();
        assert!(rows.iter().any(|row| row.3.contains(index)), "{rows:?}");
    }
}

#[tokio::test]
async fn postgres_maintenance_index_reconciliation_and_query_plans() {
    let Some(scratch) = PgScratch::create("postgres_maintenance_indexes").await else {
        assert!(
            std::env::var_os("GITHUB_ACTIONS").is_none(),
            "CI requires PostgreSQL"
        );
        return;
    };
    let pool = scratch.pool().await;
    crate::postgres::replay_source_catalog_for_fresh_install(&pool, None)
        .await
        .unwrap();
    let db = StoreDatastore::Postgres { pool: pool.clone() };
    reconcile(&db, MigrationMode::Apply).await.unwrap();
    sqlx::query("DROP INDEX ps_idx_search_candidate_sources_seen_at")
        .execute(&pool)
        .await
        .unwrap();
    reconcile(&db, MigrationMode::ValidateOnly).await.unwrap();
    assert!(!index_exists(&db, &INDEXES[0]).await.unwrap());
    reconcile(&db, MigrationMode::Apply).await.unwrap();
    assert!(index_exists(&db, &INDEXES[0]).await.unwrap());

    let mut tx = pool.begin().await.unwrap();
    // On empty fixtures, ask whether each query has the intended index path.
    sqlx::query("SET LOCAL enable_seqscan = off")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("SET LOCAL enable_bitmapscan = off")
        .execute(&mut *tx)
        .await
        .unwrap();
    for (query, index) in PLAN_CASES {
        let sql = format!("EXPLAIN (COSTS OFF) {query}");
        let rows: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .fetch_all(&mut *tx)
            .await
            .unwrap();
        assert!(rows.iter().any(|row| row.contains(index)), "{rows:?}");
    }
    tx.rollback().await.unwrap();
    pool.close().await;
    scratch.finish().await;
}
