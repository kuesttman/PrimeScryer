//! SQLite runner of the PrimeScryer migration track.

use std::time::Instant;

use scryer_application::{AppError, AppResult};
use sqlx::{Connection, Row, SqliteConnection, SqlitePool};

use super::{
    CHECKSUM_ALGO, LedgerRow, PS_MIGRATIONS, PsMigration, apply_error, elapsed_nanos,
    pending_migrations, pending_refusal, validate_ledger, validate_registry,
};
use crate::MigrationMode;

const LEDGER_DDL: &str = "CREATE TABLE IF NOT EXISTS ps_schema_migrations (
    version INTEGER PRIMARY KEY NOT NULL,
    description TEXT NOT NULL,
    checksum BLOB NOT NULL,
    checksum_algo TEXT NOT NULL,
    installed_on TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    execution_time INTEGER NOT NULL
)";

/// Applies the pending migrations of the track, or in `ValidateOnly` refuses
/// while any is pending. Runs after the upstream runner.
pub async fn run_ps_migrations(pool: &SqlitePool, mode: MigrationMode) -> AppResult<()> {
    run_ps_migrations_with(pool, mode, PS_MIGRATIONS).await
}

pub(crate) async fn run_ps_migrations_with(
    pool: &SqlitePool,
    mode: MigrationMode,
    registry: &[PsMigration],
) -> AppResult<()> {
    validate_registry(registry)?;
    // One connection from start to finish, like the upstream runner: every
    // migration sees exactly the schema the one before it left.
    let mut conn = pool
        .acquire()
        .await
        .map_err(|error| AppError::Repository(error.to_string()))?;
    let conn = &mut *conn;

    if matches!(mode, MigrationMode::ValidateOnly) {
        // Validation never writes, not even the ledger table, and takes no
        // write lock.
        let applied = load_ledger(conn).await?;
        validate_ledger(&applied, registry)?;
        let pending = pending_migrations(&applied, registry);
        return if pending.is_empty() {
            Ok(())
        } else {
            Err(pending_refusal(&pending))
        };
    }

    while apply_next(conn, registry).await? {}
    Ok(())
}

async fn ledger_exists(conn: &mut SqliteConnection) -> AppResult<bool> {
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'ps_schema_migrations'",
    )
    .fetch_one(&mut *conn)
    .await
    .map_err(|error| AppError::Repository(error.to_string()))?;
    Ok(count > 0)
}

async fn load_ledger(conn: &mut SqliteConnection) -> AppResult<Vec<LedgerRow>> {
    if !ledger_exists(conn).await? {
        return Ok(Vec::new());
    }
    load_ledger_rows(conn).await
}

async fn load_ledger_rows(conn: &mut SqliteConnection) -> AppResult<Vec<LedgerRow>> {
    let rows = sqlx::query(
        "SELECT version, description, checksum, checksum_algo
           FROM ps_schema_migrations
          ORDER BY version",
    )
    .fetch_all(&mut *conn)
    .await
    .map_err(|error| AppError::Repository(error.to_string()))?;

    rows.into_iter()
        .map(|row| {
            Ok(LedgerRow {
                version: row
                    .try_get("version")
                    .map_err(|error| AppError::Repository(error.to_string()))?,
                description: row
                    .try_get("description")
                    .map_err(|error| AppError::Repository(error.to_string()))?,
                checksum: row
                    .try_get("checksum")
                    .map_err(|error| AppError::Repository(error.to_string()))?,
                checksum_algo: row
                    .try_get("checksum_algo")
                    .map_err(|error| AppError::Repository(error.to_string()))?,
            })
        })
        .collect()
}

/// One step in one immediate transaction. `BEGIN IMMEDIATE` takes the write
/// lock first; the ledger is then read, validated in full and, if missing,
/// created, and the next pending migration runs with its ledger row, all
/// before the commit. Another process that opened the same file sees what
/// this one committed. Returns whether a migration was applied, so the caller
/// takes another step.
async fn apply_next(conn: &mut SqliteConnection, registry: &[PsMigration]) -> AppResult<bool> {
    scryer_application::check_restore_deadline()?;
    let mut tx = conn
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|error| AppError::Repository(error.to_string()))?;

    let work = async {
        let ledger_present = ledger_exists(&mut tx).await?;
        let applied = if ledger_present {
            load_ledger_rows(&mut tx).await?
        } else {
            Vec::new()
        };
        validate_ledger(&applied, registry)?;
        let next = pending_migrations(&applied, registry).into_iter().next();
        if !ledger_present {
            // The ledger exists on every migrated database, so a backup
            // always finds the table its catalog classifies.
            sqlx::raw_sql(LEDGER_DDL)
                .execute(&mut *tx)
                .await
                .map_err(|error| AppError::Repository(error.to_string()))?;
        }
        let Some(migration) = next else {
            return Ok(None);
        };
        let start = Instant::now();
        if !migration.sqlite.trim().is_empty() {
            sqlx::raw_sql(migration.sqlite)
                .execute(&mut *tx)
                .await
                .map_err(|error| apply_error(migration, error))?;
        }
        sqlx::query(
            "INSERT INTO ps_schema_migrations
                (version, description, checksum, checksum_algo, execution_time)
             VALUES (?1, ?2, ?3, ?4, ?5)",
        )
        .bind(migration.version)
        .bind(migration.description)
        .bind(migration.checksum())
        .bind(CHECKSUM_ALGO)
        .bind(elapsed_nanos(start))
        .execute(&mut *tx)
        .await
        .map_err(|error| apply_error(migration, error))?;
        scryer_application::check_restore_deadline()?;
        Ok::<Option<&PsMigration>, AppError>(Some(migration))
    };
    let result = match scryer_application::current_restore_deadline() {
        Some(deadline) => deadline.run(work).await,
        None => work.await,
    };
    let applied = match result {
        Ok(applied) => applied,
        Err(error) => {
            tx.rollback().await.map_err(|rollback| {
                AppError::Repository(format!(
                    "failed to roll back PrimeScryer migration: {rollback}"
                ))
            })?;
            return Err(error);
        }
    };
    tx.commit().await.map_err(|error| match applied {
        Some(migration) => apply_error(migration, error),
        None => AppError::Repository(error.to_string()),
    })?;
    if let Some(migration) = applied {
        tracing::info!(
            migration = %migration.key(),
            "applied PrimeScryer migration"
        );
    }
    Ok(applied.is_some())
}
