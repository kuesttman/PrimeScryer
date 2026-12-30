//! Migration 0001, `catalog_sources`: the five catalog tables on both engines.
//!
//! The schema is compared by introspection, and every CHECK, unique index and
//! foreign key that guards a value is driven once with a row it accepts and
//! once with a row it refuses. Outcomes are read from the driver's typed
//! error kind, never from the message.

use std::collections::{BTreeMap, BTreeSet};

use sqlx::Row;
use sqlx::error::ErrorKind;

use super::{PgScratch, memory_pool, ps_sql_check};
use crate::MigrationMode;
use crate::ps_migrations::PS_MIGRATIONS;

const CATALOG_TABLES: [&str; 7] = [
    "ps_catalog_sources",
    "ps_catalog_source_snapshots",
    "ps_catalog_offers",
    "ps_catalog_matches",
    "ps_catalog_review_decisions",
    "ps_catalog_offer_downloads",
    "ps_catalog_numbering_changes",
];

/// The indexes the migration creates by name, with the predicate of each
/// partial one exactly as the migration writes it (whitespace collapsed).
const NAMED_INDEXES: [(&str, Option<&str>); 16] = [
    ("ps_idx_catalog_sources_name", None),
    (
        "ps_idx_catalog_sources_due",
        Some("enabled = 1 AND next_sync_at IS NOT NULL"),
    ),
    (
        "ps_idx_catalog_snapshots_one_active",
        Some("status = 'active'"),
    ),
    (
        "ps_idx_catalog_snapshots_one_building",
        Some("status = 'building'"),
    ),
    (
        "ps_idx_catalog_snapshots_to_purge",
        Some("offers_purged_at IS NULL AND status IN ('superseded', 'failed')"),
    ),
    ("ps_idx_catalog_offers_title", None),
    ("ps_idx_catalog_matches_verdict", None),
    ("ps_idx_catalog_matches_plan", Some("in_plan = 1")),
    ("ps_idx_catalog_matches_review", Some("in_review = 1")),
    ("ps_idx_catalog_decisions_recent", None),
    (
        "ps_idx_catalog_decision_episodes",
        Some("target_episode_id IS NOT NULL"),
    ),
    (
        "ps_idx_offer_downloads_open_title",
        Some("closed_at IS NULL"),
    ),
    (
        "ps_idx_catalog_decisions_target",
        Some("decision = 'accept' AND target_episode_id IS NULL"),
    ),
    (
        "ps_idx_offer_downloads_open_target",
        Some("closed_at IS NULL"),
    ),
    (
        "ps_idx_offer_downloads_closed_history",
        Some("closed_at IS NOT NULL"),
    ),
    (
        "ps_idx_offer_downloads_open_source",
        Some("closed_at IS NULL"),
    ),
];

#[test]
fn migration_0001_creates_the_five_catalog_tables() {
    let first = PS_MIGRATIONS.first().expect("migration 0001 is registered");
    assert_eq!(first.key(), "ps_0001_catalog_sources");
    let expected = CATALOG_TABLES
        .into_iter()
        .filter(|table| {
            !["ps_catalog_offer_downloads", "ps_catalog_numbering_changes"].contains(table)
        })
        .map(str::to_owned)
        .collect::<BTreeSet<_>>();
    for ddl in [first.sqlite, first.postgres] {
        let (_, tables) = ps_sql_check(ddl);
        assert_eq!(tables.into_iter().collect::<BTreeSet<_>>(), expected);
    }
}

// ---------------------------------------------------------------------------
// Structure
// ---------------------------------------------------------------------------

/// One named index: unique, its columns in order, and the predicate of a
/// partial index.
type IndexShape = (bool, Vec<String>, Option<String>);
/// One foreign key: columns, referenced table, referenced columns, ON DELETE.
type ForeignKeyShape = (Vec<String>, String, Vec<String>, String);

/// The engine-neutral shape of one table.
#[derive(Debug, Default, PartialEq, Eq)]
struct TableShape {
    /// Columns in declaration order, with NOT NULL.
    columns: Vec<(String, bool)>,
    primary_key: Vec<String>,
    /// UNIQUE constraints other than the primary key.
    unique: BTreeSet<Vec<String>>,
    indexes: BTreeMap<String, IndexShape>,
    foreign_keys: BTreeSet<ForeignKeyShape>,
}

async fn sqlite_shape(pool: &sqlx::SqlitePool, table: &str) -> TableShape {
    let mut shape = TableShape::default();
    let mut primary_key = Vec::new();
    for row in sqlx::query("SELECT name, \"notnull\", pk FROM pragma_table_info(?1) ORDER BY cid")
        .bind(table)
        .fetch_all(pool)
        .await
        .expect("read SQLite columns")
    {
        let name: String = row.get("name");
        let not_null: i64 = row.get("notnull");
        let pk: i64 = row.get("pk");
        if pk > 0 {
            primary_key.push((pk, name.clone()));
        }
        shape.columns.push((name, not_null == 1));
    }
    primary_key.sort();
    shape.primary_key = primary_key.into_iter().map(|(_, name)| name).collect();

    for row in sqlx::query("SELECT name, \"unique\", origin, partial FROM pragma_index_list(?1)")
        .bind(table)
        .fetch_all(pool)
        .await
        .expect("read SQLite indexes")
    {
        let name: String = row.get("name");
        let unique: i64 = row.get("unique");
        let origin: String = row.get("origin");
        let partial: i64 = row.get("partial");
        let columns: Vec<String> =
            sqlx::query_scalar("SELECT name FROM pragma_index_info(?1) ORDER BY seqno")
                .bind(&name)
                .fetch_all(pool)
                .await
                .expect("read SQLite index columns");
        match origin.as_str() {
            "pk" => {}
            "u" => {
                shape.unique.insert(columns);
            }
            _ => {
                let sql: String = sqlx::query_scalar(
                    "SELECT sql FROM sqlite_master WHERE type = 'index' AND name = ?1",
                )
                .bind(&name)
                .fetch_one(pool)
                .await
                .expect("read SQLite index definition");
                let predicate = sqlite_index_predicate(&sql);
                assert_eq!(
                    partial == 1,
                    predicate.is_some(),
                    "{name}: SQLite's partial flag and the WHERE clause of {sql:?} disagree"
                );
                shape
                    .indexes
                    .insert(name, (unique == 1, columns, predicate));
            }
        }
    }

    let mut keys: BTreeMap<i64, ForeignKeyShape> = BTreeMap::new();
    for row in sqlx::query(
        "SELECT id, \"table\", \"from\", \"to\", on_delete
           FROM pragma_foreign_key_list(?1)
          ORDER BY id, seq",
    )
    .bind(table)
    .fetch_all(pool)
    .await
    .expect("read SQLite foreign keys")
    {
        let id: i64 = row.get("id");
        let entry = keys.entry(id).or_insert_with(|| {
            (
                Vec::new(),
                row.get::<String, _>("table"),
                Vec::new(),
                row.get::<String, _>("on_delete"),
            )
        });
        entry.0.push(row.get("from"));
        entry.2.push(row.get("to"));
    }
    shape.foreign_keys = keys.into_values().collect();
    shape
}

/// The WHERE clause of a `CREATE INDEX` statement as SQLite stored it, with
/// whitespace collapsed, or `None` for an index without one.
fn sqlite_index_predicate(sql: &str) -> Option<String> {
    let sql = sql.split_whitespace().collect::<Vec<_>>().join(" ");
    let at = sql.to_ascii_uppercase().find(" WHERE ")?;
    Some(
        sql[at + " WHERE ".len()..]
            .trim_end_matches(';')
            .trim()
            .to_string(),
    )
}

const PG_SCHEMA_OID: &str = "(SELECT oid FROM pg_namespace WHERE nspname = current_schema())";

async fn postgres_shape(pool: &sqlx::PgPool, table: &str) -> TableShape {
    let mut shape = TableShape::default();
    for row in sqlx::query(
        "SELECT column_name::text AS name, is_nullable = 'NO' AS not_null
           FROM information_schema.columns
          WHERE table_schema = current_schema() AND table_name = $1
          ORDER BY ordinal_position",
    )
    .bind(table)
    .fetch_all(pool)
    .await
    .expect("read PostgreSQL columns")
    {
        shape.columns.push((row.get("name"), row.get("not_null")));
    }

    let constraints = format!(
        "SELECT c.contype::text AS kind,
                ARRAY(SELECT a.attname::text
                        FROM unnest(c.conkey) WITH ORDINALITY AS k(num, ord)
                        JOIN pg_attribute a ON a.attrelid = c.conrelid AND a.attnum = k.num
                       ORDER BY k.ord) AS columns,
                COALESCE(r.relname::text, '') AS ref_table,
                ARRAY(SELECT a.attname::text
                        FROM unnest(COALESCE(c.confkey, '{{}}'::int2[])) WITH ORDINALITY AS k(num, ord)
                        JOIN pg_attribute a ON a.attrelid = c.confrelid AND a.attnum = k.num
                       ORDER BY k.ord) AS ref_columns,
                c.confdeltype::text AS on_delete
           FROM pg_constraint c
           JOIN pg_class t ON t.oid = c.conrelid
           LEFT JOIN pg_class r ON r.oid = c.confrelid
          WHERE t.relname = $1 AND t.relnamespace = {PG_SCHEMA_OID}
            AND c.contype IN ('p', 'u', 'f')"
    );
    for row in sqlx::query(sqlx::AssertSqlSafe(constraints))
        .bind(table)
        .fetch_all(pool)
        .await
        .expect("read PostgreSQL constraints")
    {
        let kind: String = row.get("kind");
        let columns: Vec<String> = row.get("columns");
        match kind.as_str() {
            "p" => shape.primary_key = columns,
            "u" => {
                shape.unique.insert(columns);
            }
            _ => {
                let on_delete = match row.get::<String, _>("on_delete").as_str() {
                    "c" => "CASCADE",
                    "a" => "NO ACTION",
                    "r" => "RESTRICT",
                    "n" => "SET NULL",
                    "d" => "SET DEFAULT",
                    other => panic!("unknown ON DELETE action {other:?}"),
                };
                shape.foreign_keys.insert((
                    columns,
                    row.get("ref_table"),
                    row.get("ref_columns"),
                    on_delete.to_string(),
                ));
            }
        }
    }

    // Indexes that back no primary key or UNIQUE constraint of the table are
    // the ones the migration creates by name.
    let indexes = format!(
        "SELECT i.relname::text AS name, ix.indisunique AS is_unique,
                pg_get_expr(ix.indpred, ix.indrelid) AS predicate,
                ARRAY(SELECT a.attname::text
                        FROM unnest(ix.indkey::int2[]) WITH ORDINALITY AS k(num, ord)
                        JOIN pg_attribute a ON a.attrelid = ix.indrelid AND a.attnum = k.num
                       ORDER BY k.ord) AS columns
           FROM pg_index ix
           JOIN pg_class i ON i.oid = ix.indexrelid
           JOIN pg_class t ON t.oid = ix.indrelid
          WHERE t.relname = $1 AND t.relnamespace = {PG_SCHEMA_OID}
            AND NOT EXISTS (
                SELECT 1 FROM pg_constraint c
                 WHERE c.conindid = ix.indexrelid
                   AND c.conrelid = ix.indrelid
                   AND c.contype IN ('p', 'u'))"
    );
    for row in sqlx::query(sqlx::AssertSqlSafe(indexes))
        .bind(table)
        .fetch_all(pool)
        .await
        .expect("read PostgreSQL indexes")
    {
        shape.indexes.insert(
            row.get("name"),
            (
                row.get("is_unique"),
                row.get("columns"),
                row.get("predicate"),
            ),
        );
    }
    shape
}

/// PostgreSQL stores a predicate as an expression tree and prints it in its
/// own normal form (`(status = 'active'::text)`). Rewrite each predicate the
/// database holds as the declared text when, and only when, PostgreSQL prints
/// the declared text the same way on the same table. Any other predicate is
/// left as PostgreSQL printed it, so it cannot match the declaration.
async fn postgres_predicates_as_declared(
    pool: &sqlx::PgPool,
    shapes: &mut BTreeMap<String, TableShape>,
) {
    let declared = NAMED_INDEXES.into_iter().collect::<BTreeMap<_, _>>();
    for (table, shape) in shapes.iter_mut() {
        for (name, (_, columns, predicate)) in shape.indexes.iter_mut() {
            let (Some(stored), Some(Some(text))) =
                (predicate.as_ref(), declared.get(name.as_str()))
            else {
                continue;
            };
            let probe = "ps_probe_declared_predicate";
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "CREATE INDEX {probe} ON {table} ({}) WHERE {text}",
                columns[0]
            )))
            .execute(pool)
            .await
            .expect("index the declared predicate");
            let printed: String = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                "SELECT pg_get_expr(ix.indpred, ix.indrelid)
                   FROM pg_index ix
                   JOIN pg_class i ON i.oid = ix.indexrelid
                  WHERE i.relname = '{probe}' AND i.relnamespace = {PG_SCHEMA_OID}"
            )))
            .fetch_one(pool)
            .await
            .expect("print the declared predicate");
            sqlx::query(sqlx::AssertSqlSafe(format!("DROP INDEX {probe}")))
                .execute(pool)
                .await
                .expect("drop the predicate probe");
            if &printed == stored {
                *predicate = Some(text.to_string());
            }
        }
    }
}

/// Every named index whose predicate differs from the declaration, with what
/// the database holds and what the migration declares.
fn predicate_mismatches(shapes: &BTreeMap<String, TableShape>) -> Vec<String> {
    let stored = shapes
        .values()
        .flat_map(|shape| shape.indexes.iter())
        .map(|(name, (_, _, predicate))| (name.as_str(), predicate.as_deref()))
        .collect::<BTreeMap<_, _>>();
    let declared = NAMED_INDEXES.into_iter().collect::<BTreeMap<_, _>>();
    let names = stored
        .keys()
        .chain(declared.keys())
        .copied()
        .collect::<BTreeSet<_>>();
    names
        .into_iter()
        .filter_map(|name| {
            let held = stored.get(name).copied();
            let wanted = declared.get(name).copied();
            (held != wanted).then(|| format!("{name}: holds {held:?}, declared {wanted:?}"))
        })
        .collect()
}

/// The shape every engine must have: the declared tables, the named indexes
/// with the predicate of each partial one, and the internal foreign keys.
fn assert_declared_shape(shapes: &BTreeMap<String, TableShape>) {
    assert_eq!(shapes.keys().map(String::as_str).collect::<Vec<_>>(), {
        let mut tables = CATALOG_TABLES.to_vec();
        tables.sort();
        tables
    });
    assert_eq!(
        predicate_mismatches(shapes),
        Vec::<String>::new(),
        "named indexes and their predicates"
    );
    let references = shapes
        .iter()
        .flat_map(|(table, shape)| {
            shape
                .foreign_keys
                .iter()
                .map(move |key| (table.as_str(), key.1.as_str(), key.3.as_str()))
        })
        .collect::<BTreeSet<_>>();
    assert_eq!(
        references,
        BTreeSet::from([
            ("ps_catalog_matches", "ps_catalog_offers", "CASCADE"),
            (
                "ps_catalog_offer_downloads",
                "ps_catalog_sources",
                "NO ACTION"
            ),
            (
                "ps_catalog_offers",
                "ps_catalog_source_snapshots",
                "CASCADE"
            ),
            (
                "ps_catalog_review_decisions",
                "ps_catalog_sources",
                "CASCADE"
            ),
            (
                "ps_catalog_source_snapshots",
                "ps_catalog_sources",
                "CASCADE"
            ),
        ]),
        "internal foreign keys, none to an upstream table"
    );
    for shape in shapes.values() {
        for (column, not_null) in &shape.columns {
            if shape.primary_key.contains(column) {
                assert!(*not_null, "primary-key column {column} is NOT NULL");
            }
        }
    }
}

async fn sqlite_catalog_pool() -> sqlx::SqlitePool {
    let pool = memory_pool().await;
    super::super::sqlite::run_ps_migrations_with(&pool, MigrationMode::Apply, PS_MIGRATIONS)
        .await
        .expect("the production track applies");
    pool
}

async fn sqlite_shapes(pool: &sqlx::SqlitePool) -> BTreeMap<String, TableShape> {
    let mut shapes = BTreeMap::new();
    for table in CATALOG_TABLES {
        shapes.insert(table.to_string(), sqlite_shape(pool, table).await);
    }
    shapes
}

async fn postgres_shapes(pool: &sqlx::PgPool) -> BTreeMap<String, TableShape> {
    let mut shapes = BTreeMap::new();
    for table in CATALOG_TABLES {
        shapes.insert(table.to_string(), postgres_shape(pool, table).await);
    }
    shapes
}

/// The migration's SQL with one index predicate changed, so the structure
/// checks can be shown to fail on it.
fn with_predicate(sql: &str, from: &str, to: &str) -> String {
    assert_eq!(sql.matches(from).count(), 1, "{from:?} appears once");
    sql.replace(from, to)
}

/// A wrong or missing predicate on a partial index, unique or not.
const PREDICATE_DEFECTS: [(&str, &str, &str); 3] = [
    (
        "ps_idx_catalog_snapshots_one_active",
        "WHERE status = 'active';",
        "WHERE status = 'building';",
    ),
    (
        "ps_idx_catalog_snapshots_to_purge",
        "status IN ('superseded', 'failed');",
        "status IN ('superseded');",
    ),
    (
        "ps_idx_catalog_matches_review",
        " WHERE in_review = 1;",
        ";",
    ),
];

#[tokio::test]
async fn sqlite_shape_check_refuses_a_wrong_or_missing_index_predicate() {
    for (index, from, to) in PREDICATE_DEFECTS {
        let pool = memory_pool().await;
        let sql = with_predicate(PS_MIGRATIONS[0].sqlite, from, to);
        sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
            .execute(&pool)
            .await
            .expect("the altered catalog DDL applies");
        sqlx::raw_sql(PS_MIGRATIONS[2].sqlite)
            .execute(&pool)
            .await
            .expect("the acquisition DDL applies");
        for migration in &PS_MIGRATIONS[3..] {
            sqlx::raw_sql(migration.sqlite)
                .execute(&pool)
                .await
                .expect("the later catalog DDL applies");
        }
        let mismatches = predicate_mismatches(&sqlite_shapes(&pool).await);
        assert_eq!(mismatches.len(), 1, "{index}: {mismatches:?}");
        assert!(
            mismatches[0].starts_with(&format!("{index}:")),
            "{index}: {mismatches:?}"
        );
        pool.close().await;
    }
}

#[tokio::test]
async fn postgres_shape_check_refuses_a_wrong_or_missing_index_predicate() {
    let Some(scratch) =
        PgScratch::create("postgres_shape_check_refuses_a_wrong_or_missing_index_predicate").await
    else {
        return;
    };
    let pg = scratch.pool().await;
    let mut sql = PS_MIGRATIONS[0].postgres.to_string();
    for (_, from, to) in PREDICATE_DEFECTS {
        sql = with_predicate(&sql, from, to);
    }
    sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
        .execute(&pg)
        .await
        .expect("the altered catalog DDL applies");
    sqlx::raw_sql(PS_MIGRATIONS[2].postgres)
        .execute(&pg)
        .await
        .expect("the acquisition DDL applies");
    for migration in &PS_MIGRATIONS[3..] {
        sqlx::raw_sql(migration.postgres)
            .execute(&pg)
            .await
            .expect("the later catalog DDL applies");
    }
    let mut shapes = postgres_shapes(&pg).await;
    postgres_predicates_as_declared(&pg, &mut shapes).await;
    let mismatches = predicate_mismatches(&shapes);
    let named = mismatches
        .iter()
        .map(|line| line.split(':').next().unwrap_or_default())
        .collect::<Vec<_>>();
    assert_eq!(
        named,
        {
            let mut indexes = PREDICATE_DEFECTS.map(|(index, _, _)| index).to_vec();
            indexes.sort();
            indexes
        },
        "{mismatches:?}"
    );
    pg.close().await;
    scratch.finish().await;
}

#[tokio::test]
async fn sqlite_catalog_schema_has_the_declared_shape() {
    let pool = sqlite_catalog_pool().await;
    assert_declared_shape(&sqlite_shapes(&pool).await);
}

#[tokio::test]
async fn postgres_catalog_schema_matches_sqlite_by_introspection() {
    let Some(scratch) =
        PgScratch::create("postgres_catalog_schema_matches_sqlite_by_introspection").await
    else {
        return;
    };
    let pg = scratch.pool().await;
    super::super::postgres::run_ps_migrations_with(&pg, MigrationMode::Apply, PS_MIGRATIONS)
        .await
        .expect("the production track applies");
    let mut postgres = postgres_shapes(&pg).await;
    postgres_predicates_as_declared(&pg, &mut postgres).await;
    assert_declared_shape(&postgres);

    let sqlite = sqlite_shapes(&sqlite_catalog_pool().await).await;
    for table in CATALOG_TABLES {
        assert_eq!(
            sqlite[table], postgres[table],
            "{table}: SQLite and PostgreSQL differ"
        );
    }
    pg.close().await;
    scratch.finish().await;
}

// ---------------------------------------------------------------------------
// Constraints
// ---------------------------------------------------------------------------

/// How the database answered one insert.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Outcome {
    Accepted,
    Check,
    Unique,
    ForeignKey,
    /// A database error that is not a constraint violation.
    Refused,
}

fn outcome<T>(result: Result<T, sqlx::Error>) -> Outcome {
    let error = match result {
        Ok(_) => return Outcome::Accepted,
        Err(error) => error,
    };
    match error.as_database_error().map(|database| database.kind()) {
        Some(ErrorKind::CheckViolation) => Outcome::Check,
        Some(ErrorKind::UniqueViolation) => Outcome::Unique,
        Some(ErrorKind::ForeignKeyViolation) => Outcome::ForeignKey,
        Some(_) => Outcome::Refused,
        None => panic!("not a database error: {error}"),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Engine {
    Both,
    Sqlite,
    Postgres,
}

const AT: &str = "'2026-01-01T00:00:00.000Z'";

fn text(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

fn key(fill: char) -> String {
    text(&fill.to_string().repeat(64))
}

fn repeated(fill: &str, count: usize) -> String {
    text(&fill.repeat(count))
}

/// Parent rows every case can reference: two sources, the active snapshot of
/// the first one, and one offer in it.
fn seed() -> String {
    format!(
        "INSERT INTO ps_catalog_sources (id, name, adapter, origin, created_at, updated_at)
              VALUES ('source-a', 'Fonte A', 'm3u', 'url', {AT}, {AT}),
                     ('source-b', 'Fonte B', 'm3u', 'upload', {AT}, {AT});
         INSERT INTO ps_catalog_source_snapshots
                     (id, source_id, generation, trigger_source, status, url_revision, started_at)
              VALUES ('snapshot-a', 'source-a', 1, 'manual', 'active', 0, {AT});
         INSERT INTO ps_catalog_offers
                     (id, snapshot_id, source_id, ordinal, offer_key, key_version,
                      duplicate_ordinal, kind, title_raw, title_normalized)
              VALUES ('offer-a', 'snapshot-a', 'source-a', 1, {}, 1, 1, 'movie',
                      'Filme A', 'filme a');",
        key('a')
    )
}

/// A row of `table` the schema accepts, as `(column, SQL literal)`.
fn base_row(table: &str) -> Vec<(&'static str, String)> {
    match table {
        "ps_catalog_sources" => vec![
            ("id", text("case-source")),
            ("name", text("Fonte caso")),
            ("adapter", text("m3u")),
            ("origin", text("url")),
            ("created_at", AT.into()),
            ("updated_at", AT.into()),
        ],
        "ps_catalog_source_snapshots" => vec![
            ("id", text("case-snapshot")),
            ("source_id", text("source-a")),
            ("generation", "99".into()),
            ("trigger_source", text("manual")),
            ("status", text("failed")),
            ("url_revision", "0".into()),
            ("started_at", AT.into()),
        ],
        "ps_catalog_offers" => vec![
            ("id", text("case-offer")),
            ("snapshot_id", text("snapshot-a")),
            ("source_id", text("source-a")),
            ("ordinal", "2".into()),
            ("offer_key", key('b')),
            ("key_version", "1".into()),
            ("duplicate_ordinal", "1".into()),
            ("kind", text("movie")),
            ("title_raw", text("Filme Sintetico")),
            ("title_normalized", text("filme sintetico")),
        ],
        "ps_catalog_matches" => vec![
            ("offer_id", text("offer-a")),
            ("snapshot_id", text("snapshot-a")),
            ("comparison_run", "1".into()),
            ("offer_key", key('a')),
            ("sort_key", text("filme a")),
            ("verdict", text("missing")),
            ("confidence", "50".into()),
            ("in_plan", "0".into()),
            ("in_review", "0".into()),
            ("policy_version", text("v1")),
            ("computed_at", AT.into()),
        ],
        "ps_catalog_review_decisions" => vec![
            ("source_id", text("source-a")),
            ("offer_key", key('c')),
            ("key_version", "1".into()),
            ("decision", text("accept")),
            ("offer_title", text("Filme Sintetico")),
            ("decided_by_user_id", text("user-a")),
            ("decided_at", AT.into()),
        ],
        other => panic!("no base row for {other}"),
    }
}

/// The INSERT of `table`'s base row with `set` applied over it.
fn insert(table: &str, set: &[(&'static str, String)]) -> String {
    let mut row = base_row(table);
    for (column, value) in set {
        match row.iter_mut().find(|(name, _)| name == column) {
            Some(slot) => slot.1 = value.clone(),
            None => row.push((*column, value.clone())),
        }
    }
    let columns = row.iter().map(|(name, _)| *name).collect::<Vec<_>>();
    let values = row
        .iter()
        .map(|(_, value)| value.as_str())
        .collect::<Vec<_>>();
    format!(
        "INSERT INTO {table} ({}) VALUES ({})",
        columns.join(", "),
        values.join(", ")
    )
}

struct Case {
    name: String,
    engine: Engine,
    /// Statements that must succeed first, in the same transaction.
    before: Vec<String>,
    insert: String,
    expect: Outcome,
}

fn case(
    name: impl Into<String>,
    table: &str,
    set: Vec<(&'static str, String)>,
    expect: Outcome,
) -> Case {
    Case {
        name: name.into(),
        engine: Engine::Both,
        before: Vec::new(),
        insert: insert(table, &set),
        expect,
    }
}

fn only(engine: Engine, mut case: Case) -> Case {
    case.engine = engine;
    case
}

fn after(before: Vec<String>, mut case: Case) -> Case {
    case.before = before;
    case
}

/// A SQLite text value with a NUL in it.
fn with_nul() -> String {
    "'a' || char(0) || 'b'".into()
}

fn snapshot(id: &'static str, source: &str, generation: i64, status: &str) -> String {
    insert(
        "ps_catalog_source_snapshots",
        &[
            ("id", text(id)),
            ("source_id", text(source)),
            ("generation", generation.to_string()),
            ("status", text(status)),
        ],
    )
}

fn cases() -> Vec<Case> {
    use Outcome::{Accepted, Check, ForeignKey, Refused, Unique};
    const SOURCES: &str = "ps_catalog_sources";
    const SNAPSHOTS: &str = "ps_catalog_source_snapshots";
    const OFFERS: &str = "ps_catalog_offers";
    const MATCHES: &str = "ps_catalog_matches";
    const DECISIONS: &str = "ps_catalog_review_decisions";
    let n = |value: i64| value.to_string();
    let mut cases = vec![
        // ps_catalog_sources
        case("source: base row", SOURCES, vec![], Accepted),
        case(
            "source: empty name",
            SOURCES,
            vec![("name", text(""))],
            Check,
        ),
        case(
            "source: 120-character name",
            SOURCES,
            vec![("name", repeated("é", 120))],
            Accepted,
        ),
        case(
            "source: 121-character name",
            SOURCES,
            vec![("name", repeated("é", 121))],
            Check,
        ),
        only(
            Engine::Sqlite,
            case(
                "source: NUL in name",
                SOURCES,
                vec![("name", with_nul())],
                Check,
            ),
        ),
        only(
            Engine::Postgres,
            case(
                "source: NUL in name",
                SOURCES,
                vec![("name", "'a' || chr(0)".into())],
                Refused,
            ),
        ),
        case(
            "source: duplicate name",
            SOURCES,
            vec![("name", text("Fonte A"))],
            Unique,
        ),
        case(
            "source: negative url_revision",
            SOURCES,
            vec![("url_revision", n(-1))],
            Check,
        ),
        case("source: enabled 2", SOURCES, vec![("enabled", n(2))], Check),
        case(
            "source: interval below one hour",
            SOURCES,
            vec![("sync_interval_seconds", n(3599))],
            Check,
        ),
        case(
            "source: interval of one hour",
            SOURCES,
            vec![("sync_interval_seconds", n(3600))],
            Accepted,
        ),
        case(
            "source: interval of thirty days",
            SOURCES,
            vec![("sync_interval_seconds", n(2_592_000))],
            Accepted,
        ),
        case(
            "source: interval above thirty days",
            SOURCES,
            vec![("sync_interval_seconds", n(2_592_001))],
            Check,
        ),
        case(
            "source: negative last_generation",
            SOURCES,
            vec![("last_generation", n(-1))],
            Check,
        ),
        case(
            "source: negative accepted count",
            SOURCES,
            vec![("last_sync_entries_accepted", n(-1))],
            Check,
        ),
        case(
            "source: negative rejected count",
            SOURCES,
            vec![("last_sync_entries_rejected", n(-1))],
            Check,
        ),
        case(
            "source: archived, disabled and unscheduled",
            SOURCES,
            vec![("archived_at", AT.into()), ("enabled", n(0))],
            Accepted,
        ),
        case(
            "source: archived but enabled",
            SOURCES,
            vec![("archived_at", AT.into())],
            Check,
        ),
        case(
            "source: archived but scheduled",
            SOURCES,
            vec![
                ("archived_at", AT.into()),
                ("enabled", n(0)),
                ("next_sync_at", AT.into()),
            ],
            Check,
        ),
        // ps_catalog_source_snapshots
        case("snapshot: base row", SNAPSHOTS, vec![], Accepted),
        case(
            "snapshot: generation 0",
            SNAPSHOTS,
            vec![("generation", n(0))],
            Check,
        ),
        case(
            "snapshot: negative url_revision",
            SNAPSHOTS,
            vec![("url_revision", n(-1))],
            Check,
        ),
        case(
            "snapshot: 4096-byte rejections_json",
            SNAPSHOTS,
            vec![("rejections_json", repeated("é", 2048))],
            Accepted,
        ),
        case(
            "snapshot: 4098-byte rejections_json of 2049 characters",
            SNAPSHOTS,
            vec![("rejections_json", repeated("é", 2049))],
            Check,
        ),
        case(
            "snapshot: generation taken in the source",
            SNAPSHOTS,
            vec![("generation", n(1))],
            Unique,
        ),
        case(
            "snapshot: second active snapshot of a source",
            SNAPSHOTS,
            vec![("status", text("active"))],
            Unique,
        ),
        case(
            "snapshot: active snapshot of another source",
            SNAPSHOTS,
            vec![("status", text("active")), ("source_id", text("source-b"))],
            Accepted,
        ),
        case(
            "snapshot: building next to the active snapshot",
            SNAPSHOTS,
            vec![("status", text("building"))],
            Accepted,
        ),
        after(
            vec![snapshot("building-a", "source-a", 50, "building")],
            case(
                "snapshot: second building snapshot of a source",
                SNAPSHOTS,
                vec![("status", text("building"))],
                Unique,
            ),
        ),
        after(
            vec![snapshot("building-a", "source-a", 50, "building")],
            case(
                "snapshot: building snapshot of another source",
                SNAPSHOTS,
                vec![
                    ("status", text("building")),
                    ("source_id", text("source-b")),
                ],
                Accepted,
            ),
        ),
        after(
            vec![snapshot("superseded-a", "source-a", 50, "superseded")],
            case(
                "snapshot: second superseded snapshot",
                SNAPSHOTS,
                vec![("status", text("superseded"))],
                Accepted,
            ),
        ),
        case(
            "snapshot: unknown source",
            SNAPSHOTS,
            vec![("source_id", text("source-x"))],
            ForeignKey,
        ),
        // ps_catalog_offers
        case("offer: base row", OFFERS, vec![], Accepted),
        case("offer: ordinal 0", OFFERS, vec![("ordinal", n(0))], Check),
        case(
            "offer: ordinal 500000",
            OFFERS,
            vec![("ordinal", n(500_000))],
            Accepted,
        ),
        case(
            "offer: ordinal 500001",
            OFFERS,
            vec![("ordinal", n(500_001))],
            Check,
        ),
        case(
            "offer: ordinal taken in the snapshot",
            OFFERS,
            vec![("ordinal", n(1))],
            Unique,
        ),
        case(
            "offer: 63-character key",
            OFFERS,
            vec![("offer_key", repeated("b", 63))],
            Check,
        ),
        case(
            "offer: 65-character key",
            OFFERS,
            vec![("offer_key", repeated("b", 65))],
            Check,
        ),
        case(
            "offer: key_version 0",
            OFFERS,
            vec![("key_version", n(0))],
            Check,
        ),
        case(
            "offer: key_version 101",
            OFFERS,
            vec![("key_version", n(101))],
            Check,
        ),
        case(
            "offer: duplicate_ordinal 0",
            OFFERS,
            vec![("duplicate_ordinal", n(0))],
            Check,
        ),
        case(
            "offer: duplicate_ordinal 64",
            OFFERS,
            vec![("duplicate_ordinal", n(64))],
            Accepted,
        ),
        case(
            "offer: duplicate_ordinal 65",
            OFFERS,
            vec![("duplicate_ordinal", n(65))],
            Check,
        ),
        case(
            "offer: key and duplicate ordinal taken",
            OFFERS,
            vec![("offer_key", key('a'))],
            Unique,
        ),
        case(
            "offer: same key with the next duplicate ordinal",
            OFFERS,
            vec![("offer_key", key('a')), ("duplicate_ordinal", n(2))],
            Accepted,
        ),
        case(
            "offer: empty title_raw",
            OFFERS,
            vec![("title_raw", text(""))],
            Check,
        ),
        case(
            "offer: 512-character title_raw",
            OFFERS,
            vec![("title_raw", repeated("t", 512))],
            Accepted,
        ),
        case(
            "offer: 513-character title_raw",
            OFFERS,
            vec![("title_raw", repeated("t", 513))],
            Check,
        ),
        case(
            "offer: empty title_normalized",
            OFFERS,
            vec![("title_normalized", text(""))],
            Accepted,
        ),
        case(
            "offer: 513-character title_normalized",
            OFFERS,
            vec![("title_normalized", repeated("t", 513))],
            Check,
        ),
        case("offer: year 1869", OFFERS, vec![("year", n(1869))], Check),
        case(
            "offer: year 1870",
            OFFERS,
            vec![("year", n(1870))],
            Accepted,
        ),
        case(
            "offer: year 2200",
            OFFERS,
            vec![("year", n(2200))],
            Accepted,
        ),
        case("offer: year 2201", OFFERS, vec![("year", n(2201))], Check),
        case(
            "offer: season 0 episode 0",
            OFFERS,
            vec![("season_number", n(0)), ("episode_number", n(0))],
            Accepted,
        ),
        case(
            "offer: season -1",
            OFFERS,
            vec![("season_number", n(-1))],
            Check,
        ),
        case(
            "offer: season 10000",
            OFFERS,
            vec![("season_number", n(10_000))],
            Check,
        ),
        case(
            "offer: episode -1",
            OFFERS,
            vec![("episode_number", n(-1))],
            Check,
        ),
        case(
            "offer: episode 100000",
            OFFERS,
            vec![("episode_number", n(100_000))],
            Check,
        ),
        case(
            "offer: 256-character group_title",
            OFFERS,
            vec![("group_title", repeated("g", 256))],
            Accepted,
        ),
        case(
            "offer: 257-character group_title",
            OFFERS,
            vec![("group_title", repeated("g", 257))],
            Check,
        ),
        case(
            "offer: 129-character tvg_id",
            OFFERS,
            vec![("tvg_id", repeated("i", 129))],
            Check,
        ),
        case(
            "offer: 513-character tvg_name",
            OFFERS,
            vec![("tvg_name", repeated("n", 513))],
            Check,
        ),
        case(
            "offer: resolution 1080p",
            OFFERS,
            vec![("resolution", text("1080p"))],
            Accepted,
        ),
        case(
            "offer: 16-character resolution",
            OFFERS,
            vec![("resolution", repeated("r", 16))],
            Accepted,
        ),
        case(
            "offer: 17-character resolution",
            OFFERS,
            vec![("resolution", repeated("r", 17))],
            Check,
        ),
        case(
            "offer: empty resolution",
            OFFERS,
            vec![("resolution", text(""))],
            Check,
        ),
        case(
            "offer: uppercase resolution",
            OFFERS,
            vec![("resolution", text("1080P"))],
            Check,
        ),
        case(
            "offer: resolution with a space",
            OFFERS,
            vec![("resolution", text("4k uhd"))],
            Check,
        ),
        case(
            "offer: video_codec hevc",
            OFFERS,
            vec![("video_codec", text("hevc"))],
            Accepted,
        ),
        case(
            "offer: video_codec H264",
            OFFERS,
            vec![("video_codec", text("H264"))],
            Check,
        ),
        case(
            "offer: video_codec h.264",
            OFFERS,
            vec![("video_codec", text("h.264"))],
            Check,
        ),
        case(
            "offer: empty video_codec",
            OFFERS,
            vec![("video_codec", text(""))],
            Check,
        ),
        case(
            "offer: canonical audio hints",
            OFFERS,
            vec![("audio_hints_json", text(r#"["aac","eac3"]"#))],
            Accepted,
        ),
        case(
            "offer: uppercase audio hint",
            OFFERS,
            vec![("audio_hints_json", text(r#"["AAC"]"#))],
            Check,
        ),
        case(
            "offer: audio hint with a space",
            OFFERS,
            vec![("audio_hints_json", text(r#"["a a"]"#))],
            Check,
        ),
        case(
            "offer: audio hints as an object",
            OFFERS,
            vec![("audio_hints_json", text(r#"{"a":1}"#))],
            Check,
        ),
        case(
            "offer: 512-byte audio hints",
            OFFERS,
            vec![("audio_hints_json", text(&format!("[{}]", "a".repeat(510))))],
            Accepted,
        ),
        case(
            "offer: 513-byte audio hints",
            OFFERS,
            vec![("audio_hints_json", text(&format!("[{}]", "a".repeat(511))))],
            Check,
        ),
        case(
            "offer: snapshot of another source",
            OFFERS,
            vec![("source_id", text("source-b"))],
            ForeignKey,
        ),
        // ps_catalog_matches
        case("match: base row", MATCHES, vec![], Accepted),
        case(
            "match: comparison_run 0",
            MATCHES,
            vec![("comparison_run", n(0))],
            Check,
        ),
        case(
            "match: 63-character key",
            MATCHES,
            vec![("offer_key", repeated("a", 63))],
            Check,
        ),
        case(
            "match: confidence 0",
            MATCHES,
            vec![("confidence", n(0))],
            Accepted,
        ),
        case(
            "match: confidence 100",
            MATCHES,
            vec![("confidence", n(100))],
            Accepted,
        ),
        case(
            "match: confidence -1",
            MATCHES,
            vec![("confidence", n(-1))],
            Check,
        ),
        case(
            "match: confidence 101",
            MATCHES,
            vec![("confidence", n(101))],
            Check,
        ),
        case(
            "match: 768-byte candidates",
            MATCHES,
            vec![("candidates_json", text(&format!("[{}]", "c".repeat(766))))],
            Accepted,
        ),
        case(
            "match: 769-byte candidates",
            MATCHES,
            vec![("candidates_json", text(&format!("[{}]", "c".repeat(767))))],
            Check,
        ),
        case("match: in_plan 2", MATCHES, vec![("in_plan", n(2))], Check),
        case(
            "match: in_review 2",
            MATCHES,
            vec![("in_review", n(2))],
            Check,
        ),
        case(
            "match: in the plan",
            MATCHES,
            vec![("in_plan", n(1))],
            Accepted,
        ),
        case(
            "match: in the plan and in review",
            MATCHES,
            vec![("in_plan", n(1)), ("in_review", n(1))],
            Check,
        ),
        case(
            "match: episode without its title",
            MATCHES,
            vec![("target_episode_id", text("episode-a"))],
            Check,
        ),
        case(
            "match: episode with its title",
            MATCHES,
            vec![
                ("target_title_id", text("title-a")),
                ("target_episode_id", text("episode-a")),
            ],
            Accepted,
        ),
        case(
            "match: offer of another snapshot",
            MATCHES,
            vec![("snapshot_id", text("snapshot-x"))],
            ForeignKey,
        ),
        // ps_catalog_review_decisions
        case("decision: base row", DECISIONS, vec![], Accepted),
        case(
            "decision: 65-character key",
            DECISIONS,
            vec![("offer_key", repeated("c", 65))],
            Check,
        ),
        case(
            "decision: key_version 0",
            DECISIONS,
            vec![("key_version", n(0))],
            Check,
        ),
        case(
            "decision: key_version 101",
            DECISIONS,
            vec![("key_version", n(101))],
            Check,
        ),
        case(
            "decision: 513-character offer_title",
            DECISIONS,
            vec![("offer_title", repeated("o", 513))],
            Check,
        ),
        case(
            "decision: episode without its title",
            DECISIONS,
            vec![("target_episode_id", text("episode-a"))],
            Check,
        ),
        case(
            "decision: unknown source",
            DECISIONS,
            vec![("source_id", text("source-x"))],
            ForeignKey,
        ),
        after(
            vec![insert(DECISIONS, &[])],
            case("decision: key decided twice", DECISIONS, vec![], Unique),
        ),
    ];
    for column in [
        "entries_read",
        "entries_accepted",
        "entries_rejected",
        "duplicate_entries",
        "bytes_read",
        "comparison_run",
        "comparison_cursor",
        "owned_count",
        "missing_count",
        "version_differs_count",
        "not_in_catalog_count",
        "uncertain_count",
    ] {
        cases.push(case(
            format!("snapshot: negative {column}"),
            SNAPSHOTS,
            vec![(column, n(-1))],
            Check,
        ));
    }
    // NUL in the text columns that come from the list or the operator. Only
    // SQLite needs the CHECK; PostgreSQL refuses NUL in text by itself.
    for (name, table, column) in [
        ("offer: NUL in title_raw", OFFERS, "title_raw"),
        ("offer: NUL in title_normalized", OFFERS, "title_normalized"),
        ("offer: NUL in group_title", OFFERS, "group_title"),
        ("offer: NUL in tvg_id", OFFERS, "tvg_id"),
        ("offer: NUL in tvg_name", OFFERS, "tvg_name"),
        ("offer: NUL in resolution", OFFERS, "resolution"),
        ("offer: NUL in video_codec", OFFERS, "video_codec"),
        ("offer: NUL in audio_hints_json", OFFERS, "audio_hints_json"),
        ("decision: NUL in offer_title", DECISIONS, "offer_title"),
    ] {
        cases.push(only(
            Engine::Sqlite,
            case(name, table, vec![(column, with_nul())], Check),
        ));
    }
    cases
}

fn mismatches(results: Vec<(String, Outcome, Outcome)>) -> Vec<String> {
    results
        .into_iter()
        .filter(|(_, expected, actual)| expected != actual)
        .map(|(name, expected, actual)| format!("{name}: expected {expected:?}, got {actual:?}"))
        .collect()
}

#[tokio::test]
async fn sqlite_catalog_constraints_accept_and_refuse_each_case() {
    let pool = sqlite_catalog_pool().await;
    sqlx::raw_sql(sqlx::AssertSqlSafe(seed()))
        .execute(&pool)
        .await
        .expect("seed the parent rows");
    let mut results = Vec::new();
    for case in cases()
        .into_iter()
        .filter(|case| case.engine != Engine::Postgres)
    {
        let mut tx = pool.begin().await.expect("begin a case");
        for statement in &case.before {
            sqlx::query(sqlx::AssertSqlSafe(statement.clone()))
                .execute(&mut *tx)
                .await
                .unwrap_or_else(|error| panic!("{}: setup failed: {error}", case.name));
        }
        let actual = outcome(
            sqlx::query(sqlx::AssertSqlSafe(case.insert.clone()))
                .execute(&mut *tx)
                .await,
        );
        tx.rollback().await.expect("roll the case back");
        results.push((case.name, case.expect, actual));
    }
    assert_eq!(mismatches(results), Vec::<String>::new());
}

#[tokio::test]
async fn postgres_catalog_constraints_accept_and_refuse_each_case() {
    let Some(scratch) =
        PgScratch::create("postgres_catalog_constraints_accept_and_refuse_each_case").await
    else {
        return;
    };
    let pool = scratch.pool().await;
    super::super::postgres::run_ps_migrations_with(&pool, MigrationMode::Apply, PS_MIGRATIONS)
        .await
        .expect("the production track applies");
    sqlx::raw_sql(sqlx::AssertSqlSafe(seed()))
        .execute(&pool)
        .await
        .expect("seed the parent rows");
    let mut results = Vec::new();
    for case in cases()
        .into_iter()
        .filter(|case| case.engine != Engine::Sqlite)
    {
        let mut tx = pool.begin().await.expect("begin a case");
        for statement in &case.before {
            sqlx::query(sqlx::AssertSqlSafe(statement.clone()))
                .execute(&mut *tx)
                .await
                .unwrap_or_else(|error| panic!("{}: setup failed: {error}", case.name));
        }
        let actual = outcome(
            sqlx::query(sqlx::AssertSqlSafe(case.insert.clone()))
                .execute(&mut *tx)
                .await,
        );
        tx.rollback().await.expect("roll the case back");
        results.push((case.name, case.expect, actual));
    }
    assert_eq!(mismatches(results), Vec::<String>::new());
    pool.close().await;
    scratch.finish().await;
}

const LEGACY_ACCOUNT_FIXTURE: &str = "
    INSERT INTO ps_catalog_sources
        (id, name, adapter, origin, url_encrypted, url_revision, created_at, updated_at)
    VALUES
        ('old-url', 'Fixture URL', 'm3u', 'url', 'enc:v1:fixture-envelope', 7,
         '2026-01-01T00:00:00.000Z', '2026-01-02T00:00:00.000Z'),
        ('old-upload', 'Fixture Upload', 'm3u', 'upload', NULL, 0,
         '2026-01-01T00:00:00.000Z', '2026-01-02T00:00:00.000Z')";

const COPIED_ACCOUNTS: &str = "SELECT id, source_id, kind, url_encrypted, url_revision,
    position, enabled FROM ps_catalog_source_accounts ORDER BY source_id";

type CopiedAccount = (String, String, String, String, i64, i32, i32);

fn expected_copied_account() -> CopiedAccount {
    (
        "legacy:old-url".into(),
        "old-url".into(),
        "m3u_url".into(),
        "enc:v1:fixture-envelope".into(),
        7,
        0,
        1,
    )
}

#[tokio::test]
async fn sqlite_0026_copies_existing_source_credentials() {
    let pool = memory_pool().await;
    let legacy = &PS_MIGRATIONS[..25];
    super::super::sqlite::run_ps_migrations_with(&pool, MigrationMode::Apply, legacy)
        .await
        .unwrap();
    sqlx::raw_sql(LEGACY_ACCOUNT_FIXTURE)
        .execute(&pool)
        .await
        .unwrap();
    super::super::sqlite::run_ps_migrations_with(&pool, MigrationMode::Apply, PS_MIGRATIONS)
        .await
        .unwrap();
    let rows: Vec<CopiedAccount> = sqlx::query_as(COPIED_ACCOUNTS)
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(rows, [expected_copied_account()]);
}

#[tokio::test]
async fn postgres_0026_copies_existing_source_credentials() {
    let Some(scratch) = PgScratch::create("postgres_0026_copies_existing_source_credentials").await
    else {
        return;
    };
    let pool = scratch.pool().await;
    let legacy = &PS_MIGRATIONS[..25];
    super::super::postgres::run_ps_migrations_with(&pool, MigrationMode::Apply, legacy)
        .await
        .unwrap();
    sqlx::raw_sql(LEGACY_ACCOUNT_FIXTURE)
        .execute(&pool)
        .await
        .unwrap();
    super::super::postgres::run_ps_migrations_with(&pool, MigrationMode::Apply, PS_MIGRATIONS)
        .await
        .unwrap();
    let rows: Vec<CopiedAccount> = sqlx::query_as(COPIED_ACCOUNTS)
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(rows, [expected_copied_account()]);
    pool.close().await;
    scratch.finish().await;
}
