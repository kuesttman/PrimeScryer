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
        "ps_idx_primary_preview_episodes ON episodes (title_id, id)",
    ];
    let actual: Vec<_> = INDEXES.iter().map(|index| index.ddl()).collect();
    assert_eq!(
        actual,
        expected.map(|index| format!("CREATE INDEX IF NOT EXISTS {index}"))
    );
}

const PLAN_CASES: &[(&str, &str)] = &[
    (
        "SELECT id FROM episodes WHERE title_id = 'preview' AND id > 'episode' ORDER BY id LIMIT 201",
        "ps_idx_primary_preview_episodes",
    ),
    (
        "SELECT id FROM indexer_search_candidate_sources WHERE first_seen_at < '2026-01-01' ORDER BY first_seen_at LIMIT 500",
        "ps_idx_search_candidate_sources_seen_at",
    ),
    (
        "SELECT id FROM indexer_search_runs WHERE created_at < '2026-01-01' ORDER BY created_at LIMIT 500",
        "ps_idx_search_runs_created_at",
    ),
    (
        "DELETE FROM indexer_search_listing_runs WHERE created_at < '2026-01-01'",
        "ps_idx_search_listing_runs_created_at",
    ),
    (
        "DELETE FROM indexer_search_listing_readers WHERE observed_at < '2026-01-01'",
        "ps_idx_search_listing_readers_observed_at",
    ),
    (
        "DELETE FROM indexer_search_listings WHERE advanced_at < '2026-01-01'",
        "ps_idx_search_listings_advanced_at",
    ),
    (
        "SELECT 1 FROM lifecycle_claims WHERE state = 'active' AND expires_at <= '2026-01-01' ORDER BY expires_at LIMIT 1",
        "ps_idx_lifecycle_claims_active_expiry",
    ),
    (
        "SELECT title_id FROM lifecycle_claims WHERE state = 'dormant' ORDER BY created_at, id LIMIT 500",
        "ps_idx_lifecycle_claims_sweep",
    ),
    (
        "SELECT 1 FROM lifecycle_claims AS claim
         WHERE claim.state = 'dormant'
           AND (SELECT titles.id FROM titles WHERE titles.id = claim.title_id) IS NULL
         ORDER BY claim.created_at, claim.id LIMIT 1",
        "ps_idx_lifecycle_claims_sweep",
    ),
    (
        "SELECT 1 FROM lifecycle_claims AS claim
         WHERE claim.state = 'active'
           AND (SELECT titles.id FROM titles WHERE titles.id = claim.title_id) IS NULL
         ORDER BY claim.created_at, claim.id LIMIT 1",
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
        assert!(
            !rows.iter().any(|row| row.3.contains("TEMP B-TREE")),
            "{rows:?}"
        );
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

    sqlx::query(
        "INSERT INTO lifecycle_claims (id, title_id, producer, state, expires_at)
         SELECT 'synthetic-lease-' || n, 'synthetic-title', 'system',
                'active', CASE WHEN n = 1 THEN TIMESTAMPTZ '2025-01-01 00:00:00+00'
                               ELSE TIMESTAMPTZ '2027-01-01 00:00:00+00' END
         FROM generate_series(1, 3000) AS sample(n)",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("ANALYZE lifecycle_claims")
        .execute(&pool)
        .await
        .unwrap();

    let mut tx = pool.begin().await.unwrap();
    // Search tables are empty in this fixture. Check whether they have an index path.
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
        assert!(!rows.iter().any(|row| row.contains("Sort")), "{rows:?}");
    }
    tx.rollback().await.unwrap();
    pool.close().await;
    scratch.finish().await;
}
