//! Migration 0007 on both engines: the storage inventory keeps the generation
//! being built apart from the active one, refuses what the domain refuses,
//! and serves every growing read from an index.
//!
//! Every row is synthetic. The statements are the ones a listing, a switch
//! and a purge would run; no service exists yet, so the tests run them as
//! SQL and prove what the schema alone guarantees.

use std::collections::BTreeSet;

use scryer_application::storage::{
    ConnectionStatus, DiscrepancyDecision, DiscrepancyKind, InventoryRunStatus, InventoryTrigger,
    RemoteObjectKind, StorageAccessScope, StorageAuthKind, StorageProvider,
};
use sqlx::error::ErrorKind;

use super::{MigrationMode, PS_MIGRATIONS, PgScratch, memory_pool};

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

const AT: &str = "'2026-01-01T00:00:00.000Z'";
const LATER: &str = "'2026-01-02T00:00:00.000Z'";

/// A quoted run of one character: a key or a checksum of the given length.
fn hex(fill: char, length: usize) -> String {
    format!("'{}'", fill.to_string().repeat(length))
}

fn quoted(value: impl std::fmt::Display) -> String {
    format!("'{value}'")
}

/// `INSERT INTO table` with `defaults`, each replaced or followed by the
/// column of the same name in `overrides`.
fn insert<'a>(
    table: &str,
    defaults: &[(&'a str, String)],
    overrides: &[(&'a str, String)],
) -> String {
    let mut columns = defaults.to_vec();
    for (name, value) in overrides {
        match columns.iter_mut().find(|column| column.0 == *name) {
            Some(column) => column.1.clone_from(value),
            None => columns.push((*name, value.clone())),
        }
    }
    let names = columns.iter().map(|(name, _)| *name).collect::<Vec<_>>();
    let values = columns
        .iter()
        .map(|(_, value)| value.as_str())
        .collect::<Vec<_>>();
    format!(
        "INSERT INTO {table} ({}) VALUES ({})",
        names.join(", "),
        values.join(", ")
    )
}

fn connection(id: &str, name: &str) -> String {
    insert(
        "ps_storage_connections",
        &[
            ("id", quoted(id)),
            ("name", quoted(name)),
            ("provider", quoted(StorageProvider::GoogleDrive)),
            ("auth_kind", quoted(StorageAuthKind::OauthUser)),
            ("access_scope", quoted(StorageAccessScope::MetadataRead)),
            ("credential_encrypted", quoted("synthetic-envelope")),
            ("status", quoted(ConnectionStatus::Ready)),
            ("created_at", AT.into()),
            ("updated_at", AT.into()),
        ],
        &[],
    )
}

fn binding(id: &str, connection_id: &str, library_root_id: &str) -> String {
    insert(
        "ps_storage_root_bindings",
        &[
            ("id", quoted(id)),
            ("connection_id", quoted(connection_id)),
            ("library_root_id", quoted(library_root_id)),
            ("remote_folder_id", quoted("folder-a")),
            ("created_at", AT.into()),
            ("updated_at", AT.into()),
        ],
        &[],
    )
}

fn run(
    id: &str,
    binding_id: &str,
    generation: i64,
    status: InventoryRunStatus,
    overrides: &[(&str, String)],
) -> String {
    insert(
        "ps_storage_inventory_runs",
        &[
            ("id", quoted(id)),
            ("binding_id", quoted(binding_id)),
            ("generation", generation.to_string()),
            ("trigger_source", quoted(InventoryTrigger::Manual)),
            ("status", quoted(status)),
            ("started_at", AT.into()),
        ],
        overrides,
    )
}

fn object(generation: i64, remote_id: &str, overrides: &[(&str, String)]) -> String {
    insert(
        "ps_storage_objects",
        &[
            ("binding_id", quoted("bind-a")),
            ("generation", generation.to_string()),
            ("remote_id", quoted(remote_id)),
            ("name", quoted("name")),
            ("relative_path", quoted("path")),
            ("path_key", hex('9', 64)),
            ("kind", quoted(RemoteObjectKind::Other)),
        ],
        overrides,
    )
}

/// A folder of the bound folder, as a listing writes it.
fn folder(generation: i64, remote_id: &str, path_fill: char, children_listed: bool) -> String {
    object(
        generation,
        remote_id,
        &[
            ("parent_remote_id", quoted("folder-a")),
            ("path_key", hex(path_fill, 64)),
            ("kind", quoted(RemoteObjectKind::Folder)),
            ("children_listed", i64::from(children_listed).to_string()),
        ],
    )
}

/// A video below `dir-1`, with the facts the provider reports for it.
fn video(
    generation: i64,
    remote_id: &str,
    path_fill: char,
    size_bytes: i64,
    revision: &str,
    remote_version: i64,
    checksum_fill: char,
) -> String {
    object(
        generation,
        remote_id,
        &[
            ("parent_remote_id", quoted("dir-1")),
            ("path_key", hex(path_fill, 64)),
            ("kind", quoted(RemoteObjectKind::Video)),
            ("mime_type", quoted("video/x-matroska")),
            ("size_bytes", size_bytes.to_string()),
            ("md5", hex(checksum_fill, 32)),
            ("sha256", hex(checksum_fill, 64)),
            ("head_revision_id", quoted(revision)),
            ("remote_version", remote_version.to_string()),
            ("remote_modified_at", AT.into()),
        ],
    )
}

/// The upsert of a listing: reading the same page again rewrites the row of
/// the generation being built and no other.
fn listed(row: String) -> String {
    format!(
        "{row} ON CONFLICT (binding_id, generation, remote_id) DO UPDATE SET \
         parent_remote_id = excluded.parent_remote_id, name = excluded.name, \
         relative_path = excluded.relative_path, path_key = excluded.path_key, \
         kind = excluded.kind, mime_type = excluded.mime_type, \
         size_bytes = excluded.size_bytes, md5 = excluded.md5, sha256 = excluded.sha256, \
         head_revision_id = excluded.head_revision_id, \
         remote_version = excluded.remote_version, \
         remote_modified_at = excluded.remote_modified_at, \
         shortcut_target_id = excluded.shortcut_target_id"
    )
}

fn link(media_file_id: &str, binding_id: &str, remote_id: &str) -> String {
    insert(
        "ps_storage_file_links",
        &[
            ("media_file_id", quoted(media_file_id)),
            ("binding_id", quoted(binding_id)),
            ("remote_id", quoted(remote_id)),
            ("head_revision_id", quoted("rev-1")),
            ("remote_version", "7".into()),
            ("size_bytes", "1000".into()),
            ("md5", hex('a', 32)),
            ("sha256", hex('a', 64)),
            ("generation", "1".into()),
            ("verified_at", AT.into()),
        ],
        &[],
    )
}

fn discrepancy(id: &str, overrides: &[(&str, String)]) -> String {
    insert(
        "ps_storage_discrepancies",
        &[
            ("id", quoted(id)),
            ("binding_id", quoted("bind-a")),
            ("kind", quoted(DiscrepancyKind::LocalOnly)),
            ("subject_key", hex('e', 64)),
            ("generation", "1".into()),
            ("created_at", AT.into()),
            ("updated_at", AT.into()),
        ],
        overrides,
    )
}

/// One connection, one bound root and its active inventory, generation 1: a
/// folder, a video a catalog file is linked to and a video nothing points at.
fn seed() -> Vec<String> {
    vec![
        connection("conn-a", "Conta A"),
        binding("bind-a", "conn-a", "root-a"),
        "UPDATE ps_storage_root_bindings SET last_generation = 1 WHERE id = 'bind-a'".into(),
        run(
            "run-1",
            "bind-a",
            1,
            InventoryRunStatus::Active,
            &[("completed_at", AT.into()), ("activated_at", AT.into())],
        ),
        folder(1, "dir-1", '1', true),
        video(1, "file-x", '2', 1000, "rev-1", 7, 'a'),
        video(1, "file-y", '3', 2000, "rev-1", 3, 'b'),
        link("media-x", "bind-a", "file-x"),
        discrepancy(
            "case-1",
            &[
                ("kind", quoted(DiscrepancyKind::RemoteOnly)),
                ("subject_key", hex('d', 64)),
                ("remote_id", quoted("file-y")),
                ("path_key", hex('3', 64)),
            ],
        ),
    ]
}

/// Opens generation `generation` of `bind-a` the way a start does: the
/// binding hands out the number and the run is created with it.
fn start_run(id: &str, generation: i64) -> Vec<String> {
    vec![
        format!(
            "UPDATE ps_storage_root_bindings SET last_generation = {generation} WHERE id = 'bind-a'"
        ),
        run(id, "bind-a", generation, InventoryRunStatus::Building, &[]),
    ]
}

fn close_run(id: &str, status: InventoryRunStatus, reason: &str) -> String {
    format!(
        "UPDATE ps_storage_inventory_runs SET status = '{status}', failure_reason = '{reason}', \
         completed_at = {LATER} WHERE id = '{id}' AND status = '{}'",
        InventoryRunStatus::Building
    )
}

fn supersede_active() -> String {
    format!(
        "UPDATE ps_storage_inventory_runs SET status = '{}', superseded_at = {LATER} \
         WHERE binding_id = 'bind-a' AND status = '{}'",
        InventoryRunStatus::Superseded,
        InventoryRunStatus::Active
    )
}

fn activate(id: &str) -> String {
    format!(
        "UPDATE ps_storage_inventory_runs SET status = '{}', completed_at = {LATER}, \
         activated_at = {LATER} WHERE id = '{id}' AND status = '{}'",
        InventoryRunStatus::Active,
        InventoryRunStatus::Building
    )
}

/// One purge batch of a closed generation, in key order.
fn purge_batch(generation: i64, batch: i64) -> String {
    format!(
        "DELETE FROM ps_storage_objects WHERE binding_id = 'bind-a' AND generation = {generation} \
         AND remote_id IN (SELECT remote_id FROM ps_storage_objects \
         WHERE binding_id = 'bind-a' AND generation = {generation} \
         ORDER BY remote_id LIMIT {batch})"
    )
}

fn mark_purged(generation: i64) -> String {
    format!(
        "UPDATE ps_storage_inventory_runs SET objects_purged_at = {LATER} \
         WHERE binding_id = 'bind-a' AND generation = {generation} AND objects_purged_at IS NULL"
    )
}

/// The inventory in use, one line per object with the facts a reader of it
/// relies on.
fn active_inventory() -> String {
    format!(
        "SELECT o.remote_id || '|' || o.kind || '|' || COALESCE(CAST(o.size_bytes AS TEXT), '-') \
         || '|' || COALESCE(o.head_revision_id, '-') \
         || '|' || COALESCE(CAST(o.remote_version AS TEXT), '-') \
         || '|' || COALESCE(o.sha256, '-') \
         FROM ps_storage_inventory_runs r \
         JOIN ps_storage_objects o ON o.binding_id = r.binding_id AND o.generation = r.generation \
         WHERE r.binding_id = 'bind-a' AND r.status = '{}' ORDER BY o.remote_id",
        InventoryRunStatus::Active
    )
}

/// The generations of the closed runs whose objects still wait for a purge,
/// in purge order.
fn runs_to_purge() -> String {
    let closed = InventoryRunStatus::ALL
        .iter()
        .filter(|status| status.is_closed())
        .map(quoted)
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "SELECT generation FROM ps_storage_inventory_runs \
         WHERE objects_purged_at IS NULL AND status IN ({closed}) \
         ORDER BY binding_id, generation LIMIT 10"
    )
}

fn objects_of(generation: i64) -> String {
    format!(
        "SELECT COUNT(*) FROM ps_storage_objects \
         WHERE binding_id = 'bind-a' AND generation = {generation}"
    )
}

/// How the database answered one statement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Outcome {
    Accepted,
    Check,
    Unique,
    ForeignKey,
}

/// What the schema answers to one statement after another, on top of
/// [`seed`] with generation 2 open. An accepted statement stays for the ones
/// after it.
fn constraint_cases() -> Vec<(&'static str, String, Outcome)> {
    use InventoryRunStatus::{Active, Building, Failed, Superseded};
    use Outcome::{Accepted, Check, ForeignKey, Unique};

    let reason = || {
        (
            "failure_reason",
            quoted(scryer_application::storage::refusal::INVENTORY_INCOMPLETE),
        )
    };
    let second_binding = |id: &str, connection_id: &str, root: &str| {
        binding(id, connection_id, root).replace("'folder-a'", "'folder-b'")
    };
    let detail = |filler: usize| {
        // Two bytes per character, so the limit is counted in bytes.
        (
            "detail_json",
            quoted(format!("{{\"n\":\"{}\"}}", "é".repeat(filler))),
        )
    };
    vec![
        (
            "second active run",
            run("run-x", "bind-a", 3, Active, &[]),
            Unique,
        ),
        (
            "second building run",
            run("run-x", "bind-a", 3, Building, &[]),
            Unique,
        ),
        (
            "repeated generation",
            run("run-x", "bind-a", 2, Failed, &[]),
            Unique,
        ),
        (
            "generation zero",
            run("run-x", "bind-a", 0, Failed, &[]),
            Check,
        ),
        (
            "failure reason on a run that did not fail",
            run("run-x", "bind-a", 3, Superseded, &[reason()]),
            Check,
        ),
        (
            "failure reason on a failed run",
            run("run-3", "bind-a", 3, Failed, &[reason()]),
            Accepted,
        ),
        (
            "run of an unknown binding",
            run("run-x", "bind-z", 1, Failed, &[]),
            ForeignKey,
        ),
        (
            "object of an unknown generation",
            object(9, "file-z", &[]),
            ForeignKey,
        ),
        (
            "object repeated in its generation",
            object(1, "file-x", &[]),
            Unique,
        ),
        (
            "same object in another generation",
            object(2, "file-x", &[]),
            Accepted,
        ),
        (
            "path key of the wrong length",
            object(2, "file-k", &[("path_key", hex('9', 63))]),
            Check,
        ),
        (
            "md5 of the wrong length",
            object(2, "file-k", &[("md5", hex('a', 31))]),
            Check,
        ),
        (
            "sha256 of the wrong length",
            object(2, "file-k", &[("sha256", hex('a', 65))]),
            Check,
        ),
        (
            "negative size",
            object(2, "file-k", &[("size_bytes", "-1".into())]),
            Check,
        ),
        (
            "children flag out of range",
            object(2, "file-k", &[("children_listed", "2".into())]),
            Check,
        ),
        ("empty remote id", object(2, "", &[]), Check),
        (
            "run that still has objects",
            "DELETE FROM ps_storage_inventory_runs WHERE id = 'run-1'".into(),
            ForeignKey,
        ),
        (
            "binding that still has runs",
            "DELETE FROM ps_storage_root_bindings WHERE id = 'bind-a'".into(),
            ForeignKey,
        ),
        (
            "connection that still has bindings",
            "DELETE FROM ps_storage_connections WHERE id = 'conn-a'".into(),
            ForeignKey,
        ),
        (
            "second binding of a root",
            second_binding("bind-b", "conn-a", "root-a"),
            Unique,
        ),
        (
            "binding of an unknown connection",
            second_binding("bind-b", "conn-z", "root-b"),
            ForeignKey,
        ),
        (
            "repeated connection name",
            connection("conn-b", "Conta A"),
            Unique,
        ),
        ("blank connection name", connection("conn-b", ""), Check),
        (
            "remote object linked twice",
            link("media-y", "bind-a", "file-x"),
            Unique,
        ),
        (
            "media file linked twice",
            link("media-x", "bind-a", "file-w"),
            Unique,
        ),
        (
            "link of an unknown binding",
            link("media-y", "bind-z", "file-w"),
            ForeignKey,
        ),
        (
            "repeated discrepancy subject",
            discrepancy(
                "case-2",
                &[
                    ("kind", quoted(DiscrepancyKind::RemoteOnly)),
                    ("subject_key", hex('d', 64)),
                ],
            ),
            Unique,
        ),
        (
            "same subject under another kind",
            discrepancy("case-2", &[("subject_key", hex('d', 64))]),
            Accepted,
        ),
        (
            "decision without its instant",
            discrepancy(
                "case-3",
                &[("decision", quoted(DiscrepancyDecision::Ignored))],
            ),
            Check,
        ),
        (
            "instant without its decision",
            discrepancy("case-3", &[("decided_at", AT.into())]),
            Check,
        ),
        (
            "decision with its instant",
            discrepancy(
                "case-3",
                &[
                    ("decision", quoted(DiscrepancyDecision::Ignored)),
                    ("decided_at", AT.into()),
                ],
            ),
            Accepted,
        ),
        (
            "detail at the byte limit",
            discrepancy("case-4", &[("subject_key", hex('f', 64)), detail(1020)]),
            Accepted,
        ),
        (
            "detail over the byte limit",
            discrepancy("case-5", &[("subject_key", hex('0', 64)), detail(1021)]),
            Check,
        ),
    ]
}

/// The key of `ps_storage_objects`, which each engine names its own way.
const OBJECTS_KEY: (&str, &str) = (
    "sqlite_autoindex_ps_storage_objects_1",
    "ps_storage_objects_pkey",
);

fn same(index: &'static str) -> (&'static str, &'static str) {
    (index, index)
}

/// Every read and batch write of a table that grows, with the index that
/// serves its filter and its order: `(SQLite, PostgreSQL)`.
fn plan_cases() -> Vec<(String, (&'static str, &'static str))> {
    let objects = "FROM ps_storage_objects WHERE binding_id = 'bind-a' AND generation = 1";
    let cases = "SELECT id FROM ps_storage_discrepancies \
                 WHERE binding_id = 'bind-a' AND kind = 'remote_only' AND resolved_at IS NULL";
    vec![
        (
            format!(
                "SELECT remote_id, size_bytes {objects} AND path_key = {} \
                 ORDER BY remote_id LIMIT 3",
                hex('2', 64)
            ),
            same("ps_idx_storage_objects_path"),
        ),
        (
            format!(
                "SELECT binding_id, generation, remote_id FROM ps_storage_objects \
                 WHERE sha256 = {} ORDER BY binding_id, generation, remote_id LIMIT 5",
                hex('a', 64)
            ),
            same("ps_idx_storage_objects_sha256"),
        ),
        (
            format!(
                "SELECT binding_id, generation, remote_id FROM ps_storage_objects \
                 WHERE md5 = {} AND size_bytes = 1000 \
                 ORDER BY binding_id, generation, remote_id LIMIT 5",
                hex('a', 32)
            ),
            same("ps_idx_storage_objects_md5"),
        ),
        (
            format!(
                "SELECT remote_id {objects} AND kind = 'folder' AND children_listed = 0 \
                 ORDER BY remote_id LIMIT 4"
            ),
            same("ps_idx_storage_objects_frontier"),
        ),
        (
            format!(
                "SELECT remote_id {objects} AND remote_id > 'file-a' ORDER BY remote_id LIMIT 500"
            ),
            OBJECTS_KEY,
        ),
        (purge_batch(1, 500), OBJECTS_KEY),
        (runs_to_purge(), same("ps_idx_storage_runs_to_purge")),
        (
            "SELECT generation FROM ps_storage_inventory_runs \
             WHERE binding_id = 'bind-a' AND status = 'active'"
                .into(),
            same("ps_idx_storage_runs_one_active"),
        ),
        (
            format!(
                "SELECT media_file_id FROM ps_storage_file_links WHERE sha256 = {} \
                 ORDER BY media_file_id LIMIT 5",
                hex('a', 64)
            ),
            same("ps_idx_storage_links_sha256"),
        ),
        (
            format!(
                "SELECT media_file_id FROM ps_storage_file_links \
                 WHERE md5 = {} AND size_bytes = 1000 ORDER BY media_file_id LIMIT 5",
                hex('a', 32)
            ),
            same("ps_idx_storage_links_md5"),
        ),
        (
            format!(
                "SELECT media_file_id FROM ps_storage_file_links \
                 WHERE binding_id = 'bind-a' AND verified_at < {AT} \
                 ORDER BY verified_at, media_file_id LIMIT 500"
            ),
            same("ps_idx_storage_links_verified"),
        ),
        (
            "SELECT media_file_id FROM ps_storage_file_links \
             WHERE binding_id = 'bind-a' AND remote_id = 'file-x'"
                .into(),
            same("ps_idx_storage_links_remote"),
        ),
        (
            format!("{cases} AND decision IS NULL AND id > 'case-0' ORDER BY id LIMIT 50"),
            same("ps_idx_storage_discrepancies_pending"),
        ),
        (
            format!("{cases} AND decision IS NOT NULL ORDER BY id LIMIT 50"),
            same("ps_idx_storage_discrepancies_decided"),
        ),
        (
            format!(
                "SELECT id FROM ps_storage_discrepancies WHERE resolved_at < {AT} \
                 ORDER BY resolved_at, id LIMIT 500"
            ),
            same("ps_idx_storage_discrepancies_resolved"),
        ),
        (
            format!(
                "SELECT id FROM ps_storage_discrepancies \
                 WHERE binding_id = 'bind-a' AND kind = 'remote_only' AND subject_key = {}",
                hex('d', 64)
            ),
            same("ps_idx_storage_discrepancies_subject"),
        ),
        (
            "SELECT id FROM ps_storage_root_bindings WHERE connection_id = 'conn-a' \
             ORDER BY id LIMIT 50"
                .into(),
            same("ps_idx_storage_bindings_connection"),
        ),
    ]
}

// ---------------------------------------------------------------------------
// Engines
// ---------------------------------------------------------------------------

enum Db {
    Sqlite(sqlx::SqlitePool),
    Postgres(sqlx::PgPool),
}

impl Db {
    /// Runs one statement and returns the rows it changed.
    async fn run(&self, sql: &str) -> Result<u64, sqlx::Error> {
        let sql = sqlx::AssertSqlSafe(sql);
        match self {
            Self::Sqlite(pool) => sqlx::query(sql)
                .execute(pool)
                .await
                .map(|done| done.rows_affected()),
            Self::Postgres(pool) => sqlx::query(sql)
                .execute(pool)
                .await
                .map(|done| done.rows_affected()),
        }
    }

    /// Runs the statements in one transaction: all of them or none.
    async fn atomically(&self, statements: &[String]) -> Result<(), sqlx::Error> {
        match self {
            Self::Sqlite(pool) => {
                let mut tx = pool.begin().await?;
                for statement in statements {
                    sqlx::query(sqlx::AssertSqlSafe(statement.as_str()))
                        .execute(&mut *tx)
                        .await?;
                }
                tx.commit().await
            }
            Self::Postgres(pool) => {
                let mut tx = pool.begin().await?;
                for statement in statements {
                    sqlx::query(sqlx::AssertSqlSafe(statement.as_str()))
                        .execute(&mut *tx)
                        .await?;
                }
                tx.commit().await
            }
        }
    }

    async fn apply(&self, statements: &[String]) {
        for statement in statements {
            self.run(statement)
                .await
                .unwrap_or_else(|error| panic!("{statement}: {error}"));
        }
    }

    async fn count(&self, sql: &str) -> i64 {
        let sql = sqlx::AssertSqlSafe(sql);
        match self {
            Self::Sqlite(pool) => sqlx::query_scalar(sql).fetch_one(pool).await,
            Self::Postgres(pool) => sqlx::query_scalar(sql).fetch_one(pool).await,
        }
        .unwrap()
    }

    async fn numbers(&self, sql: &str) -> Vec<i64> {
        let sql = sqlx::AssertSqlSafe(sql);
        match self {
            Self::Sqlite(pool) => sqlx::query_scalar(sql).fetch_all(pool).await,
            Self::Postgres(pool) => sqlx::query_scalar(sql).fetch_all(pool).await,
        }
        .unwrap()
    }

    async fn lines(&self, sql: &str) -> Vec<String> {
        let sql = sqlx::AssertSqlSafe(sql);
        match self {
            Self::Sqlite(pool) => sqlx::query_scalar(sql).fetch_all(pool).await,
            Self::Postgres(pool) => sqlx::query_scalar(sql).fetch_all(pool).await,
        }
        .unwrap()
    }

    /// `table.column:notnull` of every storage column.
    async fn columns(&self) -> BTreeSet<String> {
        let sql = match self {
            Self::Sqlite(_) => {
                "SELECT m.name || '.' || p.name || ':' || p.\"notnull\" \
                 FROM sqlite_master m JOIN pragma_table_info(m.name) p \
                 WHERE m.type = 'table' AND m.name LIKE 'ps_storage_%'"
            }
            Self::Postgres(_) => {
                "SELECT table_name || '.' || column_name || ':' \
                 || CASE is_nullable WHEN 'NO' THEN '1' ELSE '0' END \
                 FROM information_schema.columns \
                 WHERE table_schema = current_schema() AND table_name LIKE 'ps_storage_%'"
            }
        };
        self.lines(sql).await.into_iter().collect()
    }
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
        _ => panic!("not a constraint violation: {error}"),
    }
}

async fn sqlite_db() -> Db {
    let pool = memory_pool().await;
    super::super::sqlite::run_ps_migrations(&pool, MigrationMode::Apply)
        .await
        .unwrap();
    Db::Sqlite(pool)
}

/// The migrated test schema, or `None` where no PostgreSQL is configured. CI
/// always configures one.
async fn postgres_db(test: &str) -> Option<(Db, sqlx::PgPool, PgScratch)> {
    let Some(scratch) = PgScratch::create(test).await else {
        assert!(
            std::env::var_os("GITHUB_ACTIONS").is_none(),
            "CI must supply an isolated PostgreSQL database"
        );
        return None;
    };
    let pool = scratch.pool().await;
    super::super::postgres::run_ps_migrations(&pool, MigrationMode::Apply)
        .await
        .unwrap();
    Some((Db::Postgres(pool.clone()), pool, scratch))
}

// ---------------------------------------------------------------------------
// The generation being built never touches the active one
// ---------------------------------------------------------------------------

async fn exercise_generations(db: &Db) {
    db.apply(&seed()).await;
    let first = db.lines(&active_inventory()).await;
    assert_eq!(
        first,
        [
            "dir-1|folder|-|-|-|-".to_string(),
            format!("file-x|video|1000|rev-1|7|{}", "a".repeat(64)),
            format!("file-y|video|2000|rev-1|3|{}", "b".repeat(64)),
        ]
    );

    // Generation 2 reads ids the active generation already holds, with other
    // facts, and reads one page twice.
    db.apply(&start_run("run-2", 2)).await;
    for _ in 0..2 {
        db.apply(&[
            listed(folder(2, "dir-1", '1', false)),
            listed(video(2, "file-x", '2', 1111, "rev-2", 8, 'c')),
        ])
        .await;
    }
    assert_eq!(
        db.count(&objects_of(2)).await,
        2,
        "a page read twice adds no row"
    );
    assert_eq!(
        db.lines(&active_inventory()).await,
        first,
        "what generation 2 read about the same ids stays out of the active inventory"
    );

    // The pass fails halfway. Nothing of the active inventory moved.
    let failed = close_run(
        "run-2",
        InventoryRunStatus::Failed,
        scryer_application::storage::refusal::INVENTORY_INCOMPLETE,
    );
    assert_eq!(db.run(&failed).await.unwrap(), 1);
    assert_eq!(db.lines(&active_inventory()).await, first);
    assert_eq!(db.count(&objects_of(1)).await, 3);
    assert_eq!(db.numbers(&runs_to_purge()).await, [2]);

    // The failed generation leaves in batches; the active one is not in reach
    // of the statement.
    let mut batches = 0;
    while db.run(&purge_batch(2, 1)).await.unwrap() > 0 {
        batches += 1;
        assert!(
            batches <= 2,
            "the purge deletes more than the generation holds"
        );
    }
    assert_eq!(batches, 2);
    assert_eq!(db.run(&mark_purged(2)).await.unwrap(), 1);
    assert_eq!(db.count(&objects_of(2)).await, 0);
    assert_eq!(db.lines(&active_inventory()).await, first);
    assert!(db.numbers(&runs_to_purge()).await.is_empty());

    // Generation 3 completes: `file-y` is gone at the provider, `file-z` is
    // new and `file-x` changed.
    db.apply(&start_run("run-3", 3)).await;
    db.apply(&[
        listed(folder(3, "dir-1", '1', true)),
        listed(video(3, "file-x", '2', 1111, "rev-2", 8, 'c')),
        listed(video(3, "file-z", '4', 3000, "rev-1", 1, 'd')),
    ])
    .await;
    assert_eq!(db.lines(&active_inventory()).await, first);

    // Activating before superseding would leave two active inventories: the
    // whole transaction is refused and nothing changes.
    assert_eq!(
        outcome(
            db.atomically(&[activate("run-3"), supersede_active()])
                .await
        ),
        Outcome::Unique
    );
    assert_eq!(db.lines(&active_inventory()).await, first);

    // The switch: one short transaction at the end of the pass.
    db.atomically(&[supersede_active(), activate("run-3")])
        .await
        .unwrap();
    let third = db.lines(&active_inventory()).await;
    assert_eq!(
        third,
        [
            "dir-1|folder|-|-|-|-".to_string(),
            format!("file-x|video|1111|rev-2|8|{}", "c".repeat(64)),
            format!("file-z|video|3000|rev-1|1|{}", "d".repeat(64)),
        ]
    );

    // Only now may generation 1 leave, and its run only after its objects.
    assert_eq!(
        db.count(&objects_of(1)).await,
        3,
        "the switch deletes nothing"
    );
    assert_eq!(db.numbers(&runs_to_purge()).await, [1]);
    let delete_run = "DELETE FROM ps_storage_inventory_runs WHERE id = 'run-1'";
    assert_eq!(outcome(db.run(delete_run).await), Outcome::ForeignKey);
    let mut batches = 0;
    while db.run(&purge_batch(1, 2)).await.unwrap() > 0 {
        batches += 1;
        assert!(
            batches <= 2,
            "the purge deletes more than the generation holds"
        );
    }
    assert_eq!(batches, 2);
    assert_eq!(db.run(&mark_purged(1)).await.unwrap(), 1);
    assert_eq!(db.count(&objects_of(1)).await, 0);
    assert_eq!(db.lines(&active_inventory()).await, third);
    assert_eq!(db.run(delete_run).await.unwrap(), 1);

    // A link and a discrepancy belong to the binding, not to a generation:
    // no switch or purge removes them.
    let kept = "SELECT (SELECT COUNT(*) FROM ps_storage_file_links) \
                + (SELECT COUNT(*) FROM ps_storage_discrepancies)";
    assert_eq!(db.count(kept).await, 2);
}

#[tokio::test]
async fn sqlite_storage_generation_being_built_never_touches_the_active_one() {
    exercise_generations(&sqlite_db().await).await;
}

#[tokio::test]
async fn postgres_storage_generation_being_built_never_touches_the_active_one() {
    let Some((db, pool, scratch)) = postgres_db("postgres_storage_generations").await else {
        return;
    };
    exercise_generations(&db).await;
    pool.close().await;
    scratch.finish().await;
}

// ---------------------------------------------------------------------------
// Constraints
// ---------------------------------------------------------------------------

async fn exercise_constraints(db: &Db) {
    db.apply(&seed()).await;
    db.apply(&start_run("run-2", 2)).await;
    for (case, statement, expected) in constraint_cases() {
        assert_eq!(outcome(db.run(&statement).await), expected, "{case}");
    }
}

#[tokio::test]
async fn sqlite_storage_schema_refuses_what_the_domain_refuses() {
    exercise_constraints(&sqlite_db().await).await;
}

#[tokio::test]
async fn postgres_storage_schema_refuses_what_the_domain_refuses() {
    let Some((db, pool, scratch)) = postgres_db("postgres_storage_constraints").await else {
        return;
    };
    exercise_constraints(&db).await;
    pool.close().await;
    scratch.finish().await;
}

// ---------------------------------------------------------------------------
// Query plans
// ---------------------------------------------------------------------------

#[tokio::test]
async fn sqlite_storage_reads_are_served_by_their_indexes() {
    let Db::Sqlite(pool) = sqlite_db().await else {
        unreachable!("sqlite_db opens SQLite");
    };
    for (query, (index, _)) in plan_cases() {
        let rows: Vec<(i64, i64, i64, String)> =
            sqlx::query_as(sqlx::AssertSqlSafe(format!("EXPLAIN QUERY PLAN {query}")))
                .fetch_all(&pool)
                .await
                .unwrap();
        assert!(
            rows.iter().any(|row| row.3.contains(index)),
            "{query}: {rows:?}"
        );
        assert!(
            !rows
                .iter()
                .any(|row| row.3.contains("TEMP B-TREE")
                    || row.3.starts_with("SCAN ps_storage_objects")),
            "{query}: {rows:?}"
        );
    }
}

#[tokio::test]
async fn postgres_storage_reads_are_served_by_their_indexes() {
    let Some((_, pool, scratch)) = postgres_db("postgres_storage_plans").await else {
        return;
    };
    let mut tx = pool.begin().await.unwrap();
    // The tables are empty. Check whether each read has an index path.
    for setting in [
        "SET LOCAL enable_seqscan = off",
        "SET LOCAL enable_bitmapscan = off",
    ] {
        sqlx::query(setting).execute(&mut *tx).await.unwrap();
    }
    for (query, (_, index)) in plan_cases() {
        let rows: Vec<String> =
            sqlx::query_scalar(sqlx::AssertSqlSafe(format!("EXPLAIN (COSTS OFF) {query}")))
                .fetch_all(&mut *tx)
                .await
                .unwrap();
        assert!(
            rows.iter().any(|row| row.contains(index)),
            "{query}: {rows:?}"
        );
        assert!(
            !rows
                .iter()
                .any(|row| row.contains("Sort") || row.contains("Seq Scan")),
            "{query}: {rows:?}"
        );
    }
    tx.rollback().await.unwrap();
    pool.close().await;
    scratch.finish().await;
}

// ---------------------------------------------------------------------------
// The two SQL files say the same thing
// ---------------------------------------------------------------------------

fn storage_migration() -> &'static super::PsMigration {
    PS_MIGRATIONS
        .iter()
        .find(|migration| migration.description == "storage_inventory")
        .expect("the storage migration is registered")
}

/// The `CREATE INDEX` statements of `sql`, without comments and with single
/// spaces.
fn index_statements(sql: &str) -> Vec<String> {
    sql.lines()
        .map(|line| line.split("--").next().unwrap_or_default())
        .collect::<Vec<_>>()
        .join("\n")
        .split(';')
        .map(|statement| statement.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|statement| {
            statement.starts_with("CREATE INDEX") || statement.starts_with("CREATE UNIQUE INDEX")
        })
        .collect()
}

#[test]
fn storage_indexes_are_the_same_on_both_engines_and_spell_the_domain_values() {
    let migration = storage_migration();
    let indexes = index_statements(migration.sqlite);
    assert_eq!(indexes, index_statements(migration.postgres));
    assert_eq!(indexes.len(), 18);

    let closed = InventoryRunStatus::ALL
        .iter()
        .filter(|status| status.is_closed())
        .map(quoted)
        .collect::<Vec<_>>()
        .join(", ");
    for predicate in [
        format!("WHERE status = '{}'", InventoryRunStatus::Active),
        format!("WHERE status = '{}'", InventoryRunStatus::Building),
        format!("WHERE objects_purged_at IS NULL AND status IN ({closed})"),
        format!(
            "WHERE kind = '{}' AND children_listed = 0",
            RemoteObjectKind::Folder
        ),
    ] {
        assert_eq!(
            indexes
                .iter()
                .filter(|index| index.ends_with(&predicate))
                .count(),
            1,
            "{predicate}"
        );
    }
}

#[tokio::test]
async fn storage_tables_have_the_same_columns_on_both_engines() {
    let sqlite = sqlite_db().await.columns().await;
    assert!(sqlite.contains("ps_storage_objects.generation:1"));
    assert!(sqlite.contains("ps_storage_objects.sha256:0"));
    let Some((db, pool, scratch)) = postgres_db("postgres_storage_columns").await else {
        return;
    };
    assert_eq!(db.columns().await, sqlite);
    pool.close().await;
    scratch.finish().await;
}
