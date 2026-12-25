use std::sync::Arc;

use chrono::{DateTime, Days, Utc};
use scryer_application::AppResult;
use scryer_application::identify::{Dossier, DossierDraft, Redactor, ServerEnvelope};
use scryer_infrastructure_library::identify_store::{
    DossierSource, IdentifyStore, ManifestFile, SourceSignature,
};
use scryer_infrastructure_sql::runtime::{SqlArg, SqlRuntime, StoreDatastore};
use serde_json::Value;

use super::{MigrationMode, PgScratch, memory_pool};

const HASH: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

// Exact multiple of the pairwise-coprime branch moduli (11 * 3 * 5 * 7 = 1,155),
// kept within PostgreSQL's default ANALYZE sample size (300 * 100 = 30,000) so
// statistics cover the whole table and every queried range holds > 10 pages of 19 rows.
const SEED_ROWS: usize = 27_720;

async fn exec(db: &StoreDatastore, sql: &str, args: Vec<SqlArg>) -> AppResult<u64> {
    SqlRuntime::execute_write(db, "identify_test_seed", sql, args).await
}

async fn count(db: &StoreDatastore, sql: &str) -> i64 {
    SqlRuntime::fetch_optional(db.read_exec(), sql, &[])
        .await
        .unwrap()
        .unwrap()
        .i64("n")
        .unwrap()
}

fn at(db: &StoreDatastore, value: &str) -> SqlArg {
    db.timestamp_text_arg(value).unwrap()
}

async fn exercise(db: &StoreDatastore) {
    let now = "2026-01-01T00:00:00.000Z".parse::<DateTime<Utc>>().unwrap();
    let time = || at(db, "2026-01-01T00:00:00.000Z");
    let hash = || SqlArg::Text(HASH.into());

    exec(db, "INSERT INTO ps_identify_budgets (budget_id, cap_usd_micros, updated_at) VALUES ('budget', 100000, {})", vec![time()]).await.unwrap();
    exec(db, "INSERT INTO ps_identify_runs (id, mode, budget_id, library_id, facet, scope_root_hash, status, started_at)
        VALUES ('run', 'scan_assist', 'budget', 'lib0', 'movie', {}, 'completed', {})", vec![hash(), time()]).await.unwrap();
    let mut fixture: Value = serde_json::from_str(include_str!(
        "../../../../scryer-application/src/identify/vector-v0.json"
    ))
    .unwrap();
    fixture.as_object_mut().unwrap().remove("schema_version");
    let draft: DossierDraft = serde_json::from_value(fixture).unwrap();
    let dossier =
        Dossier::build(draft, ServerEnvelope::default(), &Redactor::default(), None).unwrap();
    let store = IdentifyStore::new(db.clone());
    store
        .save_dossier(
            &dossier,
            DossierSource {
                id: "dossier".into(),
                run_id: "run".into(),
                scan_session_id: Some("scan".into()),
                relative_path: "Filmes/A/A.mkv".into(),
                logical_item_key: "movie-a".into(),
                pending_import_id: None,
                created_at: now,
                bytes_read_total: 0,
                manifest: vec![ManifestFile {
                    relative_path: "Filmes/A/A.mkv".into(),
                    size_bytes: 1000,
                    source_signature: SourceSignature {
                        scheme: "unix_mtime_nsec_v1".into(),
                        value: "100:0".into(),
                    },
                }],
            },
        )
        .await
        .unwrap();

    assert_eq!(
        store.load_payload("dossier", now).await.unwrap().as_deref(),
        Some(dossier.payload())
    );
    let at_cap = "é".repeat(24_576);
    for (payload, succeeds) in [(at_cap.clone(), true), (format!("{at_cap}a"), false)] {
        let result = exec(db, "UPDATE ps_identify_dossier_payloads SET payload_json = {} WHERE dossier_id = 'dossier'",
            vec![SqlArg::Text(payload)]).await;
        assert_eq!(result.is_ok(), succeeds);
    }
    exec(db, "INSERT INTO ps_identify_working_blobs
        (blob_id, producer, sha256, relative_working_path, state, byte_size, width, height, created_at)
        VALUES ('blob', 'psc', {}, {}, 'active', 100, 30, 20, {})",
        vec![hash(), SqlArg::Text(format!("01/{HASH}.jpg")), time()]).await.unwrap();
    exec(db, "INSERT INTO ps_identify_artifact_refs (id, blob_id, dossier_id, frame_id, position_pct, expires_at)
        VALUES ('ref', 'blob', 'dossier', 'f0', 12, {})", vec![time()]).await.unwrap();
    assert!(
        exec(
            db,
            "DELETE FROM ps_identify_dossiers WHERE id = 'dossier'",
            vec![]
        )
        .await
        .is_err()
    );

    let postgres = matches!(db, StoreDatastore::Postgres { .. });
    // Bulk-insert across all score, decision and library branches so every
    // queried range is much larger than one page (19 rows).
    let seed_sql = if postgres {
        format!(
            "INSERT INTO ps_identify_suggestions (
                id, dossier_id, library_id, item_key, logical_item_key, dossier_hash, source_manifest_hash,
                status, operator_decision, agent_tier, confidence_bp, verifier_status, created_at, updated_at
            ) SELECT 'suggestion-' || CAST(n AS TEXT), 'dossier', 'lib' || CAST(n % 11 AS TEXT),
                {{}}, 'movie-a', {{}}, {{}},
                CASE WHEN n % 3 = 0 THEN 'suggested_review' ELSE 'suggested_high' END,
                CASE WHEN n % 5 = 0 THEN 'accepted' ELSE 'pending' END,
                'deterministic', n % 7, 'passed', {{}}, {{}}
            FROM generate_series(1, {SEED_ROWS}) AS n"
        )
    } else {
        format!(
            "WITH RECURSIVE seed(n) AS (
                SELECT 1 UNION ALL SELECT n + 1 FROM seed WHERE n < {SEED_ROWS}
            ) INSERT INTO ps_identify_suggestions (
                id, dossier_id, library_id, item_key, logical_item_key, dossier_hash, source_manifest_hash,
                status, operator_decision, agent_tier, confidence_bp, verifier_status, created_at, updated_at
            ) SELECT 'suggestion-' || CAST(n AS TEXT), 'dossier', 'lib' || CAST(n % 11 AS TEXT),
                {{}}, 'movie-a', {{}}, {{}},
                CASE WHEN n % 3 = 0 THEN 'suggested_review' ELSE 'suggested_high' END,
                CASE WHEN n % 5 = 0 THEN 'accepted' ELSE 'pending' END,
                'deterministic', n % 7, 'passed', {{}}, {{}} FROM seed"
        )
    };
    exec(db, &seed_sql, vec![hash(), hash(), hash(), time(), time()])
        .await
        .unwrap();

    assert!(
        exec(
            db,
            "DELETE FROM ps_identify_working_blobs WHERE blob_id = 'blob'",
            vec![]
        )
        .await
        .is_err()
    );
    let accepted = count(
        db,
        "SELECT COUNT(*) AS n FROM ps_identify_suggestions WHERE operator_decision = 'accepted'",
    )
    .await;
    assert!(accepted > 0);
    exec(
        db,
        "DELETE FROM ps_identify_artifact_refs WHERE id = 'ref'",
        vec![],
    )
    .await
    .unwrap();
    assert!(
        exec(
            db,
            "DELETE FROM ps_identify_dossiers WHERE id = 'dossier'",
            vec![]
        )
        .await
        .is_err()
    );
    exec(db, "INSERT INTO ps_identify_artifact_refs (id, blob_id, dossier_id, frame_id, position_pct, expires_at)
        VALUES ('ref', 'blob', 'dossier', 'f0', 12, {})", vec![time()]).await.unwrap();

    if let StoreDatastore::Sqlite { writer_gate, .. } = db {
        let _writer = writer_gate.lock().await;
        // With the writer gate held, an idle prune must complete using reads only.
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            assert_eq!(store.prune_payloads(now).await.unwrap(), 0);
            assert_eq!(store.prune_cache(now).await.unwrap(), 0);
        })
        .await
        .expect("idle prune does not acquire the writer gate");
    }

    let due = now.checked_add_days(Days::new(90)).unwrap();
    assert_eq!(store.prune_payloads(now).await.unwrap(), 0);
    assert_eq!(store.prune_payloads(due).await.unwrap(), 1);
    assert_eq!(store.prune_payloads(due).await.unwrap(), 0);
    assert_eq!(
        count(
            db,
            "SELECT COUNT(*) AS n FROM ps_identify_suggestions WHERE operator_decision = 'accepted'"
        )
        .await,
        accepted
    );
    for table in ["dossiers", "working_blobs", "artifact_refs"] {
        assert_eq!(
            count(
                db,
                &format!("SELECT COUNT(*) AS n FROM ps_identify_{table}")
            )
            .await,
            1
        );
    }

    if let StoreDatastore::Postgres { pool } = db {
        // Model a maintained queue: the covering indexes can answer from the
        // visibility map once the fixture's freshly inserted rows are visible.
        sqlx::query("VACUUM ANALYZE ps_identify_suggestions")
            .execute(pool)
            .await
            .unwrap();
    } else {
        exec(db, "ANALYZE ps_identify_suggestions", vec![])
            .await
            .unwrap();
    }
    let library_filter =
        "library_id = 'lib0' AND operator_decision = 'pending' AND status = 'suggested_high'";
    for (filter, idx) in [
        (library_filter, "ps_idx_identify_suggestions_lib_queue"),
        (
            "operator_decision = 'accepted' AND status = 'suggested_review'",
            "ps_idx_identify_suggestions_queue",
        ),
    ] {
        for range in [
            "",
            " AND confidence_bp = 5 AND id > 'suggestion-1000'",
            " AND confidence_bp < 5",
        ] {
            let explain = if postgres {
                "EXPLAIN"
            } else {
                "EXPLAIN QUERY PLAN"
            };
            let sql = format!("{explain} SELECT id, confidence_bp, dossier_id, library_id, verifier_reason_code
                FROM ps_identify_suggestions WHERE {filter}{range} ORDER BY confidence_bp DESC, id ASC LIMIT 19");
            let plan = SqlRuntime::fetch_all(db.read_exec(), &sql, &[])
                .await
                .unwrap()
                .iter()
                .map(|row| {
                    row.text(if postgres { "QUERY PLAN" } else { "detail" })
                        .unwrap()
                })
                .collect::<Vec<_>>()
                .join("\n");
            assert!(plan.contains(idx), "{plan}");
            assert!(
                !plan.contains("Sort") && !plan.contains("TEMP B-TREE"),
                "{plan}"
            );
        }
    }

    let mut cursor = None;
    let mut seen = Vec::new();
    loop {
        let page = store
            .suggestion_queue(
                Some("lib0"),
                "suggested_high",
                "pending",
                cursor.as_ref(),
                19,
            )
            .await
            .unwrap();
        if page.is_empty() {
            break;
        }
        cursor = page.last().map(|row| row.cursor.clone());
        seen.extend(page.into_iter().map(|row| row.cursor.id));
        assert!(seen.len() <= SEED_ROWS, "queue pagination repeats rows");
    }
    let sql = format!(
        "SELECT id FROM ps_identify_suggestions WHERE {library_filter} ORDER BY confidence_bp DESC, id LIMIT {SEED_ROWS}"
    );
    let expected = SqlRuntime::fetch_all(db.read_exec(), &sql, &[])
        .await
        .unwrap()
        .iter()
        .map(|row| row.text("id").unwrap())
        .collect::<Vec<_>>();
    assert_eq!(seen, expected);
}

#[tokio::test]
async fn sqlite_identification_schema_store_and_retention() {
    let pool = memory_pool().await;
    super::super::sqlite::run_ps_migrations(&pool, MigrationMode::Apply)
        .await
        .unwrap();
    exercise(&StoreDatastore::sqlite(
        pool,
        Arc::new(tokio::sync::Mutex::new(())),
    ))
    .await;
}

#[tokio::test]
async fn postgres_identification_schema_store_and_retention() {
    let Some(scratch) =
        PgScratch::create("postgres_identification_schema_store_and_retention").await
    else {
        assert!(
            std::env::var_os("GITHUB_ACTIONS").is_none(),
            "CI must supply an isolated PostgreSQL database"
        );
        return;
    };
    let pool = scratch.pool().await;
    super::super::postgres::run_ps_migrations(&pool, MigrationMode::Apply)
        .await
        .unwrap();
    exercise(&StoreDatastore::Postgres { pool: pool.clone() }).await;
    pool.close().await;
    scratch.finish().await;
}
