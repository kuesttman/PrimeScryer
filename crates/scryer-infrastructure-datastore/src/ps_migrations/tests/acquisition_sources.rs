use super::*;

const PAGE: &str = "SELECT s.id, s.position, i.name FROM ps_acquisition_sources s
    LEFT JOIN indexers i ON i.id = s.native_ref AND i.provider_type = s.kind
    ORDER BY s.position, s.id LIMIT 51 OFFSET 0";
const POSITION_INDEX: &str = "ps_acquisition_sources_position_idx";

#[tokio::test]
async fn sqlite_acquisition_sources_list_uses_position_index() {
    let pool = memory_pool().await;
    sqlx::query(
        "CREATE TABLE indexers (id TEXT PRIMARY KEY NOT NULL, name TEXT, provider_type TEXT)",
    )
    .execute(&pool)
    .await
    .unwrap();
    super::super::sqlite::run_ps_migrations(&pool, MigrationMode::Apply)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO ps_acquisition_sources (id, kind, native_ref, position)
         SELECT 'source-' || n, 'torznab', 'native-' || n, n
         FROM (WITH RECURSIVE fixture(n) AS (
             VALUES (1) UNION ALL SELECT n + 1 FROM fixture WHERE n < 2000
         ) SELECT n FROM fixture)",
    )
    .execute(&pool)
    .await
    .unwrap();
    let plan: Vec<(i64, i64, i64, String)> =
        sqlx::query_as(sqlx::AssertSqlSafe(format!("EXPLAIN QUERY PLAN {PAGE}")))
            .fetch_all(&pool)
            .await
            .unwrap();
    assert!(
        plan.iter().any(|row| row.3.contains(POSITION_INDEX)),
        "{plan:?}"
    );
    assert!(
        !plan.iter().any(|row| row.3.contains("TEMP B-TREE")),
        "{plan:?}"
    );
    let page: Vec<(String, i64, Option<String>)> =
        sqlx::query_as(PAGE).fetch_all(&pool).await.unwrap();
    assert_eq!(page.len(), 51);
    assert_eq!(page[0], ("source-1".to_owned(), 1, None));
}

#[tokio::test]
#[ignore = "requires the isolated PostgreSQL harness"]
async fn postgres_acquisition_sources_list_uses_position_index() {
    let scratch = PgScratch::create("postgres_acquisition_sources_plan")
        .await
        .expect("configure SCRYER_TEST_POSTGRES_URL");
    let pool = scratch.pool().await;
    sqlx::query(
        "CREATE TABLE indexers (id TEXT PRIMARY KEY NOT NULL, name TEXT, provider_type TEXT)",
    )
    .execute(&pool)
    .await
    .unwrap();
    super::super::postgres::run_ps_migrations(&pool, MigrationMode::Apply)
        .await
        .unwrap();
    sqlx::raw_sql(
        "INSERT INTO ps_acquisition_sources (id, kind, native_ref, position)
         SELECT 'source-' || n, 'newznab', 'native-' || n, n FROM generate_series(1, 2000) n;
         INSERT INTO indexers (id, name, provider_type)
         SELECT 'native-' || n, 'Indexer ' || n, 'newznab' FROM generate_series(2, 2000) n;
         ANALYZE ps_acquisition_sources;
         ANALYZE indexers;",
    )
    .execute(&pool)
    .await
    .unwrap();
    let plan: Vec<String> =
        sqlx::query_scalar(sqlx::AssertSqlSafe(format!("EXPLAIN (COSTS OFF) {PAGE}")))
            .fetch_all(&pool)
            .await
            .unwrap();
    assert!(
        plan.iter().any(|row| row.contains(POSITION_INDEX)),
        "{plan:?}"
    );
    assert!(!plan.iter().any(|row| row.contains("Sort")), "{plan:?}");
    let page: Vec<(String, i64, Option<String>)> =
        sqlx::query_as(PAGE).fetch_all(&pool).await.unwrap();
    assert_eq!(page.len(), 51);
    assert_eq!(page[0], ("source-1".to_owned(), 1, None));
    pool.close().await;
    scratch.finish().await;
}
