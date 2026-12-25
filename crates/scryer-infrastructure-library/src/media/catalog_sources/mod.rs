//! Dual-dialect storage for PrimeScryer catalog sources (`ps_catalog_*`).
//!
//! One store type implements the catalog source ports, one area per file:
//! sources, the sync of a snapshot, pruning, reads, the comparison round,
//! review decisions, and the review and plan reads. Every write runs in
//! `run_in_transaction` and starts with the source lock of DOMAIN-MODEL
//! section 2: on PostgreSQL a `SELECT ... FOR UPDATE` of the source row, on
//! SQLite the writer gate the wrapper holds. Locks are taken in one order:
//! source, then snapshot, then child rows. Every closure can run again on a
//! busy retry, so it changes state only through its transaction.
//!
//! Timestamps are fixed-width `YYYY-MM-DDTHH:MM:SS.sssZ` text on SQLite and
//! `timestamptz` truncated to milliseconds on PostgreSQL, so both engines
//! compare and return the same instants. State predicates are SQL literals:
//! SQLite uses a partial index only when the query repeats its predicate
//! literally. Errors never carry a URL, a source name, a title or a column
//! value.

mod cipher;
mod comparison;
mod decisions;
mod numbering_changes;
mod offer_downloads;
mod prune;
mod reads;
mod review_reads;
mod sources;
mod sync;
#[cfg(test)]
pub(crate) mod tests;

pub use cipher::KeyedSourceUrlCipher;
pub(in crate::media) use numbering_changes::{
    MovedNumbers, record_bridge_change_tx, record_created_episodes_tx, record_moved_numbers_tx,
};

use chrono::{DateTime, Timelike, Utc};
use scryer_application::catalog_sources::domain::{SyncInterval, known_reason};
use scryer_application::catalog_sources::ports::EncryptedSourceUrl;
use scryer_application::catalog_sources::{
    CatalogRefusal, CatalogSource, NetworkPolicy, SourceAdapter, SourceName, SourceOrigin,
    SyncOutcome, refusal,
};
use scryer_application::{AppError, AppResult};

use crate::queries::sql_runtime::{
    SqlArg, SqlExec, SqlRow, SqlRuntime, SqlTx, StoreDatastore, repo_err,
};

/// The store of every `ps_catalog_*` table.
#[derive(Clone)]
pub struct CatalogSourceStore {
    datastore: StoreDatastore,
}

impl CatalogSourceStore {
    pub fn new(datastore: StoreDatastore) -> Self {
        Self { datastore }
    }

    fn postgres(&self) -> bool {
        matches!(self.datastore, StoreDatastore::Postgres { .. })
    }
}

/// Every column of `ps_catalog_sources`, in the order `source_from_row` reads.
pub(super) const SOURCE_COLUMNS: &str = "id, name, adapter, origin, url_encrypted, url_revision,
    enabled, network_policy, sync_interval_seconds, next_sync_at, last_generation, last_sync_at,
    last_sync_outcome, last_sync_reason, last_sync_generation, last_sync_entries_accepted,
    last_sync_entries_rejected, archived_at, archived_by_user_id, created_by_user_id, created_at,
    updated_at, acquisition_enabled, acquisition_connections";

fn is_postgres_tx(tx: &SqlTx<'_>) -> bool {
    matches!(tx, SqlTx::Postgres(_))
}

/// An instant truncated to milliseconds, the precision both engines store.
fn to_millis(value: DateTime<Utc>) -> DateTime<Utc> {
    let nanos = value.nanosecond() % 1_000_000_000;
    value
        .with_nanosecond(nanos - nanos % 1_000_000)
        .unwrap_or(value)
}

/// A timestamp bound for one engine: fixed-width UTC text on SQLite,
/// `timestamptz` on PostgreSQL, both at millisecond precision.
fn time_arg(postgres: bool, value: DateTime<Utc>) -> SqlArg {
    let value = to_millis(value);
    if postgres {
        SqlArg::Timestamp(value)
    } else {
        SqlArg::Text(value.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string())
    }
}

/// [`time_arg`] for a timestamp that may be absent.
fn opt_time_arg(postgres: bool, value: Option<DateTime<Utc>>) -> SqlArg {
    match value {
        Some(value) => time_arg(postgres, value),
        None if postgres => SqlArg::OptTimestamp(None),
        None => SqlArg::OptText(None),
    }
}

/// The source lock: reads `columns` of the source row, and on PostgreSQL
/// locks it until the transaction ends. `None` when there is no such source.
async fn lock_source(
    tx: &mut SqlTx<'_>,
    source_id: &str,
    columns: &str,
) -> AppResult<Option<SqlRow>> {
    let lock = if is_postgres_tx(tx) {
        " FOR UPDATE"
    } else {
        ""
    };
    SqlRuntime::fetch_optional(
        SqlExec::Tx(tx),
        &format!("SELECT {columns} FROM ps_catalog_sources WHERE id = {{}}{lock}"),
        &[SqlArg::Text(source_id.to_owned())],
    )
    .await
}

/// A stored value this build cannot read, named by its column only.
fn unreadable(column: &str) -> AppError {
    AppError::Repository(format!("catalog sources: unreadable value in {column}"))
}

/// A stored reason code, which must be one of the area's codes.
fn opt_reason(row: &SqlRow, column: &str) -> AppResult<Option<&'static str>> {
    match row.opt_text(column)? {
        Some(value) => known_reason(&value)
            .map(Some)
            .ok_or_else(|| unreadable(column)),
        None => Ok(None),
    }
}

/// An `integer` or `smallint` column, read with its own width on PostgreSQL.
fn narrow_int(row: &SqlRow, column: &str) -> AppResult<i64> {
    row.i32(column).map(i64::from)
}

/// A nullable [`narrow_int`].
fn opt_narrow_int(row: &SqlRow, column: &str) -> AppResult<Option<i64>> {
    row.opt_i32(column).map(|value| value.map(i64::from))
}

/// The stored source URL, which must be the encryption envelope; anything
/// else is an unreadable row, reported without the value.
fn opt_source_url(row: &SqlRow) -> AppResult<Option<EncryptedSourceUrl>> {
    row.opt_text("url_encrypted")?
        .map(|stored| EncryptedSourceUrl::parse(stored).map_err(|_| unreadable("url_encrypted")))
        .transpose()
}

/// Reads a row of `ps_catalog_sources` selected with [`SOURCE_COLUMNS`].
fn source_from_row(row: &SqlRow) -> AppResult<CatalogSource> {
    let name = SourceName::parse(&row.text("name")?).map_err(|_| unreadable("name"))?;
    let adapter =
        SourceAdapter::parse(&row.text("adapter")?).ok_or_else(|| unreadable("adapter"))?;
    let origin = SourceOrigin::parse(&row.text("origin")?).ok_or_else(|| unreadable("origin"))?;
    let network_policy = NetworkPolicy::parse(&row.text("network_policy")?)
        .ok_or_else(|| unreadable("network_policy"))?;
    let sync_interval = SyncInterval::new(narrow_int(row, "sync_interval_seconds")?)
        .map_err(|_| unreadable("sync_interval_seconds"))?;
    let last_sync_outcome = match row.opt_text("last_sync_outcome")? {
        Some(value) => {
            Some(SyncOutcome::parse(&value).ok_or_else(|| unreadable("last_sync_outcome"))?)
        }
        None => None,
    };
    Ok(CatalogSource {
        id: row.text("id")?,
        name,
        adapter,
        origin,
        url_encrypted: opt_source_url(row)?.map(|url| url.stored().to_owned()),
        url_revision: row.i64("url_revision")?,
        enabled: narrow_int(row, "enabled")? != 0,
        acquisition_enabled: narrow_int(row, "acquisition_enabled")? != 0,
        acquisition_connections: narrow_int(row, "acquisition_connections")?,
        network_policy,
        sync_interval,
        next_sync_at: row.opt_timestamp("next_sync_at")?,
        last_generation: row.i64("last_generation")?,
        last_sync_at: row.opt_timestamp("last_sync_at")?,
        last_sync_outcome,
        last_sync_reason: opt_reason(row, "last_sync_reason")?,
        last_sync_generation: row.opt_i64("last_sync_generation")?,
        last_sync_entries_accepted: row.opt_i64("last_sync_entries_accepted")?,
        last_sync_entries_rejected: row.opt_i64("last_sync_entries_rejected")?,
        archived_at: row.opt_timestamp("archived_at")?,
        archived_by_user_id: row.opt_text("archived_by_user_id")?,
        created_by_user_id: row.opt_text("created_by_user_id")?,
        created_at: row.timestamp("created_at")?,
        updated_at: row.timestamp("updated_at")?,
    })
}

/// Reads one source inside a transaction.
async fn source_in_tx(tx: &mut SqlTx<'_>, source_id: &str) -> AppResult<Option<CatalogSource>> {
    let row = SqlRuntime::fetch_optional(
        SqlExec::Tx(tx),
        &format!("SELECT {SOURCE_COLUMNS} FROM ps_catalog_sources WHERE id = {{}}"),
        &[SqlArg::Text(source_id.to_owned())],
    )
    .await?;
    row.as_ref().map(source_from_row).transpose()
}

/// The statement a uniqueness conflict came from, which names the index that
/// stands for a refusal there. A site is a statement whose only unique
/// index besides the primary key is the site's own, so SQLite, which names
/// no constraint, is read exactly.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UniqueSite {
    /// Updating a source's name: `ps_idx_catalog_sources_name`. The name is
    /// looked up under the lock first; this only covers a concurrent create.
    SourceName,
}

impl UniqueSite {
    const fn index(self) -> &'static str {
        match self {
            Self::SourceName => "ps_idx_catalog_sources_name",
        }
    }

    const fn reason(self) -> &'static str {
        match self {
            Self::SourceName => refusal::NAME_TAKEN,
        }
    }
}

/// SQLite's extended result code for a UNIQUE constraint or unique index;
/// a primary key has its own (`SQLITE_CONSTRAINT_PRIMARYKEY`, 1555).
const SQLITE_CONSTRAINT_UNIQUE: &str = "2067";

/// The one place a uniqueness conflict of the catalog tables is read. It
/// decides from the driver's typed facts only: the error kind, then the
/// constraint name PostgreSQL reports or, on SQLite, which names none, the
/// extended result code together with the statement `site`. Never from the
/// message.
fn unique_conflict(error: &sqlx::Error, site: UniqueSite) -> Option<&'static str> {
    let database = error.as_database_error()?;
    if database.kind() != sqlx::error::ErrorKind::UniqueViolation {
        return None;
    }
    let matches = match database.constraint() {
        Some(constraint) => constraint == site.index(),
        None => database.code().as_deref() == Some(SQLITE_CONSTRAINT_UNIQUE),
    };
    matches.then_some(site.reason())
}

/// Runs one write whose uniqueness conflict at `site` is a refusal, inside
/// an open transaction. Any other failure keeps its repository kind, so a
/// SQLite busy error is still retried.
async fn execute_unique(
    tx: &mut SqlTx<'_>,
    template: &str,
    args: &[SqlArg],
    site: UniqueSite,
) -> AppResult<u64> {
    let result = match tx {
        SqlTx::Sqlite(tx) => {
            let sql = render(template, false, args.len())?;
            let mut query = sqlx::query(sqlx::AssertSqlSafe(sql.as_str()));
            for arg in args {
                query = match arg {
                    SqlArg::Text(value) => query.bind(value.as_str()),
                    SqlArg::OptText(value) => query.bind(value.as_deref()),
                    SqlArg::I64(value) => query.bind(*value),
                    SqlArg::OptI64(value) => query.bind(*value),
                    _ => return Err(unsupported_bind()),
                };
            }
            query
                .execute(&mut **tx)
                .await
                .map(|done| done.rows_affected())
        }
        SqlTx::Postgres(tx) => {
            let sql = render(template, true, args.len())?;
            let mut query = sqlx::query(sqlx::AssertSqlSafe(sql.as_str()));
            for arg in args {
                query = match arg {
                    SqlArg::Text(value) => query.bind(value.as_str()),
                    SqlArg::OptText(value) => query.bind(value.as_deref()),
                    SqlArg::I64(value) => query.bind(*value),
                    SqlArg::OptI64(value) => query.bind(*value),
                    SqlArg::Timestamp(value) => query.bind(*value),
                    SqlArg::OptTimestamp(value) => query.bind(*value),
                    _ => return Err(unsupported_bind()),
                };
            }
            query
                .execute(&mut **tx)
                .await
                .map(|done| done.rows_affected())
        }
    };
    result.map_err(|error| match unique_conflict(&error, site) {
        Some(reason) => CatalogRefusal::new(reason).into_app_error(),
        None => repo_err(error),
    })
}

fn unsupported_bind() -> AppError {
    AppError::Repository("catalog sources: unsupported bind in a classified write".to_owned())
}

/// Lowers `{}` placeholders to `?` (SQLite) or `$n` (PostgreSQL).
fn render(template: &str, postgres: bool, bind_count: usize) -> AppResult<String> {
    use std::fmt::Write as _;
    let mut parts = template.split("{}");
    let mut rendered = String::with_capacity(template.len() + bind_count * 3);
    rendered.push_str(parts.next().unwrap_or_default());
    let mut index = 0usize;
    for part in parts {
        index += 1;
        if postgres {
            let _ = write!(rendered, "${index}");
        } else {
            rendered.push('?');
        }
        rendered.push_str(part);
    }
    if index != bind_count {
        return Err(AppError::Repository(format!(
            "catalog sources: {index} placeholder(s) for {bind_count} bind(s)"
        )));
    }
    Ok(rendered)
}
