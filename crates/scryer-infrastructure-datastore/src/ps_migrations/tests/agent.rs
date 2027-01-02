use std::sync::{Arc, RwLock};
use std::time::Duration;

use chrono::{DateTime, Utc};
use scryer_application::HousekeepingRepository;
use scryer_infrastructure_library::media::libraries::state_store::HousekeepingStore;
use scryer_infrastructure_sql::runtime::{SqlArg, SqlRuntime as Sql, StoreDatastore};

use super::{PS_MIGRATIONS, PgScratch, memory_pool};
use crate::agent::{AgentStore, Engine, Limits, StoreError, Usage};
use crate::encryption::{EncryptionKey, is_encrypted};

const BOUND: Duration = Duration::from_secs(120);
const KEY: &str = "synthetic-credential";

fn fixture_engine() -> Engine {
    Engine {
        id: String::new(),
        name: "Fixture".into(),
        kind: "ANTHROPIC".into(),
        endpoint: None,
        model: "fixture".into(),
        key_set: false,
        enabled: true,
        is_default: true,
        fallback: false,
        input_price: 1.,
        cache_read_price: 2.,
        cache_write_price: 3.,
        output_price: 4.,
    }
}
fn fixed_time() -> DateTime<Utc> {
    "2026-05-10T00:00:00Z".parse().unwrap()
}

async fn scalar(db: &StoreDatastore, sql: &str) -> i64 {
    Sql::fetch_optional(db.read_exec(), sql, &[])
        .await
        .unwrap()
        .unwrap()
        .i64("n")
        .unwrap()
}

async fn exercise(db: StoreDatastore) {
    let vault = Arc::new(RwLock::new(Some(EncryptionKey::generate())));
    let store = AgentStore::new(db.clone(), vault.clone());
    assert_eq!(store.library_targets().await.unwrap().len(), 2);
    let titles = store
        .title_targets(&["one".into(), "missing".into()])
        .await
        .unwrap();
    assert_eq!(
        titles,
        [(
            "one".to_string(),
            "first".to_string(),
            "Fixture".to_string()
        )]
    );
    assert_eq!(store.destructive_tag_rules().await, Ok(false));
    Sql::execute_write(
        &db,
        "fixture_rule",
        "INSERT INTO lifecycle_rule_sets VALUES ('fixture_rule','dry_run',1)",
        vec![],
    )
    .await
    .unwrap();
    let tags = "package scryer.lifecycle.user.fixture_rule\nimport rego.v1\ndelete_files if count(input.facts.tags) > 0";
    let declared = r#"{"schema_version":3,"heads":["delete_files"],"destructive":true,"quality_profiles":[],"add_tags":[],"remove_tags":[]}"#;
    Sql::execute_write(
        &db,
        "fixture_revision",
        "INSERT INTO lifecycle_rule_revisions VALUES ('fixture_rule',1,{},{}), ('fixture_rule',2,{},{})",
        vec![
            SqlArg::Text(declared.into()),
            SqlArg::Text(tags.into()),
            SqlArg::Text(declared.into()),
            SqlArg::Text(tags.replace("count(input.facts.tags) > 0", "input.facts.has_file")),
        ],
    ).await.unwrap();
    assert_eq!(store.destructive_tag_rules().await, Ok(false));
    for (revision, expected) in [
        (1, Ok(true)),
        (2, Ok(false)),
        (3, Err(StoreError::Unavailable)),
    ] {
        Sql::execute_write(
            &db,
            "fixture_activate",
            "UPDATE lifecycle_rule_sets SET state='enabled',current_revision_number={}",
            vec![SqlArg::I64(revision)],
        )
        .await
        .unwrap();
        assert_eq!(store.destructive_tag_rules().await, expected);
    }
    // A reversible tag reader alone deletes nothing; beside a deleting rule
    // that reads no tags it still needs approval.
    Sql::execute_write(
        &db,
        "fixture_chain",
        "INSERT INTO lifecycle_rule_sets VALUES ('fixture_chain','enabled',1)",
        vec![],
    )
    .await
    .unwrap();
    Sql::execute_write(
        &db,
        "fixture_chain_revision",
        "INSERT INTO lifecycle_rule_revisions VALUES ('fixture_chain',1,{},{})",
        vec![
            SqlArg::Text(
                declared
                    .replace("delete_files", "unmonitor")
                    .replace("\"destructive\":true", "\"destructive\":false"),
            ),
            SqlArg::Text(
                tags.replace("fixture_rule", "fixture_chain")
                    .replace("delete_files if", "unmonitor if"),
            ),
        ],
    )
    .await
    .unwrap();
    for (state, expected) in [("disabled", false), ("enabled", true)] {
        Sql::execute_write(
            &db,
            "fixture_deleter",
            "UPDATE lifecycle_rule_sets SET state={},current_revision_number=2 WHERE id='fixture_rule'",
            vec![SqlArg::Text(state.into())],
        )
        .await
        .unwrap();
        assert_eq!(store.destructive_tag_rules().await, Ok(expected));
    }
    assert_eq!(
        store.request_target("request").await,
        Ok(Some(("request".into(), "first".into(), "Requested".into())))
    );
    assert_eq!(store.request_target("missing").await, Ok(None));
    assert_eq!(
        store.season_label("one", "season").await,
        Ok(Some("Season 2".into()))
    );
    assert_eq!(store.season_label("two", "season").await, Ok(None));
    assert_eq!(
        store.episode_label("one", "episode").await,
        Ok(Some("S2E3 · Pilot".into()))
    );
    assert_eq!(store.episode_label("two", "episode").await, Ok(None));
    store.recover().await.unwrap();
    assert_eq!(
        scalar(
            &db,
            "SELECT permission_mask AS n FROM user_app_permission_masks WHERE user_id='first'"
        )
        .await,
        63
    );
    assert_eq!(
        scalar(
            &db,
            "SELECT permission_mask AS n FROM user_app_permission_masks WHERE user_id='second'"
        )
        .await,
        15
    );
    Sql::execute_write(
        &db,
        "fixture_revoke",
        "UPDATE user_app_permission_masks SET permission_mask=31 WHERE user_id='first'",
        vec![],
    )
    .await
    .unwrap();

    assert!(store.engines().await.unwrap().is_empty());
    let engine = store
        .save_engine(fixture_engine(), Some(KEY.into()))
        .await
        .unwrap();
    let sealed = Sql::fetch_optional(
        db.read_exec(),
        "SELECT key_encrypted FROM ps_agent_engines",
        &[],
    )
    .await
    .unwrap()
    .unwrap()
    .text("key_encrypted")
    .unwrap();
    assert!(is_encrypted(&sealed));
    assert!(!sealed.contains(KEY));
    assert!(engine.key_set);
    assert!(!format!("{:?}", store.engines().await.unwrap()).contains(KEY));
    assert_eq!(
        store.save_engine(engine.clone(), None).await.unwrap(),
        engine
    );
    assert_eq!(store.credentials(&engine.id).await.unwrap().1, KEY);
    let mut changed = engine.clone();
    changed.kind = "OPENAI_COMPATIBLE".into();
    changed.endpoint = Some("https://fixture.invalid".into());
    let refused = store.save_engine(changed, None).await.unwrap_err();
    assert_eq!(refused, StoreError::Invalid);
    assert!(!format!("{refused:?} {refused}").contains(KEY));
    let other = AgentStore::new(
        db.clone(),
        Arc::new(RwLock::new(Some(EncryptionKey::generate()))),
    );
    assert_eq!(
        other.credentials(&engine.id).await.err(),
        Some(StoreError::Unavailable)
    );

    let id = store.start("first", None, "hello", "one").await.unwrap();
    assert_eq!(
        store.start("first", Some(&id), "race", "race").await,
        Err(StoreError::Busy)
    );
    assert_eq!(
        store.start("second", Some(&id), "race", "race").await,
        Err(StoreError::Missing)
    );
    assert!(
        store
            .messages("second", &id, 0, 10)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        store
            .conversations("second", 0, 10)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(store.history("second", &id).await, Err(StoreError::Missing));
    store
        .append("first", &id, "assistant", "world", "two")
        .await
        .unwrap();
    assert_eq!(store.history("first", &id).await.unwrap(), ["one", "two"]);
    assert_eq!(
        store.messages("first", &id, 0, 1).await.unwrap()[0].text,
        "world"
    );
    let action = store.begin_action("first", &id, "Fixture").await.unwrap();
    assert!(
        store
            .actions("second", &id, 0, 10)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        store.end_action("second", &id, &action, "DONE").await,
        Err(StoreError::Missing)
    );
    assert_eq!(
        store.finish("second", &id, "STOPPED").await,
        Err(StoreError::Missing)
    );
    assert_eq!(
        scalar(&db, "SELECT COUNT(*) AS n FROM history_events WHERE source='agent' AND actor_user_id='first'").await,
        1
    );

    let restarted = AgentStore::new(db.clone(), vault);
    restarted.recover().await.unwrap();
    assert_eq!(
        scalar(
            &db,
            "SELECT permission_mask AS n FROM user_app_permission_masks WHERE user_id='first'"
        )
        .await,
        31
    );
    assert_eq!(
        restarted.conversations("first", 0, 1).await.unwrap()[0].state,
        "INTERRUPTED"
    );
    assert_eq!(
        restarted.actions("first", &id, 0, 1).await.unwrap()[0].state,
        "INTERRUPTED"
    );
    restarted
        .start("first", Some(&id), "continue", "three")
        .await
        .unwrap();
    assert_eq!(
        restarted.actions("first", &id, 0, 10).await.unwrap().len(),
        1
    );
    assert_eq!(store.limits().await.unwrap().monthly_usd, 10.0);
    // 1M input at the highest cache price + 1M output reserves exactly $7.
    let (a, b) = tokio::join!(
        store.reserve_at(
            "first",
            Some(&id),
            &engine,
            1_000_000,
            1_000_000,
            fixed_time
        ),
        store.reserve_at(
            "first",
            Some(&id),
            &engine,
            1_000_000,
            1_000_000,
            fixed_time
        )
    );
    let reservation = match (a, b) {
        (Ok(r), Err(StoreError::Budget)) | (Err(StoreError::Budget), Ok(r)) => r,
        pair => panic!("unexpected reservation results {pair:?}"),
    };
    let usage = Usage {
        known: true,
        input: 100_000,
        cache_read: 100_000,
        cache_write: 100_000,
        output: 100_000,
    };
    assert_eq!(store.settle(reservation, usage).await.unwrap(), Some(1.));
    assert_eq!(store.usage("2026-05").await.unwrap()[0].cost_usd, Some(1.));
    let another = store.start("first", None, "next", "four").await.unwrap();
    let second = store.start("second", None, "other", "five").await.unwrap();
    let defaults = store.limits().await.unwrap();
    store
        .save_limits(Limits {
            conversation_usd: 7.,
            ..defaults
        })
        .await
        .unwrap();
    assert_eq!(
        store
            .reserve_at(
                "first",
                Some(&id),
                &engine,
                1_000_000,
                1_000_000,
                fixed_time
            )
            .await
            .err(),
        Some(StoreError::Budget)
    );
    store
        .save_limits(Limits {
            user_usd: 7.,
            ..defaults
        })
        .await
        .unwrap();
    assert_eq!(
        store
            .reserve_at(
                "first",
                Some(&another),
                &engine,
                1_000_000,
                1_000_000,
                fixed_time
            )
            .await
            .err(),
        Some(StoreError::Budget)
    );
    let pending = store
        .reserve_at(
            "second",
            Some(&second),
            &engine,
            1_000_000,
            1_000_000,
            fixed_time,
        )
        .await
        .unwrap();
    assert_eq!(
        store
            .settle(
                pending,
                Usage {
                    input: 2,
                    output: 1,
                    ..Usage::default()
                }
            )
            .await
            .unwrap(),
        None
    );
    let monthly = store.usage("2026-05").await.unwrap();
    assert_eq!(monthly[0].usage.input, 100_002);
    assert_eq!(monthly[0].cost_usd, None);
    assert_eq!(
        store
            .reserve_at("first", Some(&another), &engine, 0, 600_000, fixed_time)
            .await
            .err(),
        Some(StoreError::Budget)
    );

    // A refund crossing the month boundary belongs to the original
    // month. It must not give the user extra credit in the new one.
    let old = store
        .reserve_at("first", Some(&another), &engine, 0, 250_000, fixed_time)
        .await
        .unwrap();
    let june = || "2026-06-01T00:00:00Z".parse::<DateTime<Utc>>().unwrap();
    let current = store
        .reserve_at("first", Some(&another), &engine, 1_000_000, 1_000_000, june)
        .await
        .unwrap();
    store
        .settle(
            old,
            Usage {
                known: true,
                ..Usage::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(
        store
            .reserve_at("first", Some(&id), &engine, 0, 1, june)
            .await
            .err(),
        Some(StoreError::Budget)
    );
    store.settle(current, usage).await.unwrap();
    assert_eq!(store.usage("2026-06").await.unwrap()[0].cost_usd, Some(1.));

    store.finish("first", &id, "STOPPED").await.unwrap();
    assert_eq!(
        store
            .start("first", Some(&id), "too large", &"a".repeat(1_048_576))
            .await
            .err(),
        Some(StoreError::Invalid)
    );
    assert_eq!(store.history("first", &id).await.unwrap().len(), 3);
    Sql::execute_write(
        &db,
        "fixture_age",
        "UPDATE ps_agent_conversations SET updated_at={}",
        vec![SqlArg::Timestamp(Utc::now() - chrono::Duration::days(10))],
    )
    .await
    .unwrap();
    HousekeepingStore::new(db.clone())
        .delete_history_events_older_than(1)
        .await
        .unwrap();
    assert_eq!(
        store.history("first", &id).await.err(),
        Some(StoreError::Missing)
    );
    assert_eq!(
        scalar(&db, "SELECT COUNT(*) AS n FROM ps_agent_actions").await,
        0
    );
    assert_eq!(
        scalar(&db, "SELECT COUNT(*) AS n FROM ps_agent_messages").await,
        2
    );
    assert_eq!(store.history("first", &another).await.unwrap(), ["four"]);
}

#[tokio::test]
async fn sqlite_agent_store() {
    tokio::time::timeout(BOUND, async {
        let pool = memory_pool().await;
        sqlx::raw_sql(
            "CREATE TABLE user_app_permission_masks(user_id TEXT,permission_mask INTEGER,updated_at TEXT);
             INSERT INTO user_app_permission_masks VALUES ('first',31,NULL), ('second',15,NULL);
             CREATE TABLE lifecycle_rule_sets(id TEXT PRIMARY KEY,state TEXT,current_revision_number INTEGER);
             CREATE TABLE lifecycle_rule_revisions(rule_set_id TEXT,revision_number INTEGER,declared_actions_json TEXT,rego_source TEXT);
             CREATE TABLE titles(id TEXT PRIMARY KEY,library_id TEXT,name TEXT);
             INSERT INTO titles VALUES ('one','first','Fixture'), ('two','second','Fixture');
             CREATE TABLE libraries(id TEXT PRIMARY KEY,name TEXT);
             INSERT INTO libraries VALUES ('first','First'), ('second','Second');
             CREATE TABLE media_requests(id TEXT PRIMARY KEY,library_id TEXT,title TEXT);
             INSERT INTO media_requests VALUES ('request','first','Requested');
             CREATE TABLE collections(id TEXT PRIMARY KEY,title_id TEXT,collection_index TEXT);
             INSERT INTO collections VALUES ('season','one','2');
             CREATE TABLE episodes(id TEXT PRIMARY KEY,title_id TEXT,season_number TEXT,episode_number TEXT,title TEXT);
             INSERT INTO episodes VALUES ('episode','one','2','3','Pilot');
             CREATE TABLE history_events(id TEXT PRIMARY KEY, actor_user_id TEXT, source TEXT, event_type TEXT,
                 message TEXT, occurred_at TEXT, created_at TEXT, metadata_json TEXT);",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::raw_sql(PS_MIGRATIONS.iter().find(|m| m.version == 40).unwrap().sqlite).execute(&pool).await.unwrap();
        exercise(StoreDatastore::sqlite(pool, Arc::new(tokio::sync::Mutex::new(())))).await;
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires SCRYER_TEST_POSTGRES_URL pointing to an isolated PostgreSQL test database"]
async fn postgres_agent_store() {
    tokio::time::timeout(BOUND, async {
        let scratch = PgScratch::create("postgres_agent_store").await.unwrap();
        let pool = scratch.pool().await;
        sqlx::raw_sql(
            "CREATE TABLE user_app_permission_masks(user_id TEXT,permission_mask BIGINT,updated_at TIMESTAMPTZ);
             INSERT INTO user_app_permission_masks VALUES ('first',31,NULL), ('second',15,NULL);
             CREATE TABLE lifecycle_rule_sets(id TEXT PRIMARY KEY,state TEXT,current_revision_number INTEGER);
             CREATE TABLE lifecycle_rule_revisions(rule_set_id TEXT,revision_number INTEGER,declared_actions_json TEXT,rego_source TEXT);
             CREATE TABLE titles(id TEXT PRIMARY KEY,library_id TEXT,name TEXT);
             INSERT INTO titles VALUES ('one','first','Fixture'), ('two','second','Fixture');
             CREATE TABLE libraries(id TEXT PRIMARY KEY,name TEXT);
             INSERT INTO libraries VALUES ('first','First'), ('second','Second');
             CREATE TABLE media_requests(id TEXT PRIMARY KEY,library_id TEXT,title TEXT);
             INSERT INTO media_requests VALUES ('request','first','Requested');
             CREATE TABLE collections(id TEXT PRIMARY KEY,title_id TEXT,collection_index TEXT);
             INSERT INTO collections VALUES ('season','one','2');
             CREATE TABLE episodes(id TEXT PRIMARY KEY,title_id TEXT,season_number TEXT,episode_number TEXT,title TEXT);
             INSERT INTO episodes VALUES ('episode','one','2','3','Pilot');
             CREATE TABLE history_events(id TEXT PRIMARY KEY, actor_user_id TEXT, source TEXT, event_type TEXT,
                 message TEXT, occurred_at TIMESTAMPTZ, created_at TIMESTAMPTZ, metadata_json JSONB);",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::raw_sql(PS_MIGRATIONS.iter().find(|m| m.version == 40).unwrap().postgres)
            .execute(&pool)
            .await
            .unwrap();
        exercise(StoreDatastore::Postgres { pool: pool.clone() }).await;
        pool.close().await;
        scratch.finish().await;
    })
    .await
    .unwrap();
}
