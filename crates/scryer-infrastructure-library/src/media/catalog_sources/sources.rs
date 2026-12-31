//! Sources: create, edit, read, list, count, archive, unarchive, and the due
//! sources of a job tick.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use scryer_application::catalog_sources::accounts::{
    AccountCheck, CatalogSourceAccount, DueAccountCheck, MAX_SOURCE_ACCOUNTS,
    PROVIDER_CHECK_SECONDS, PROVIDER_RECHECK_SECONDS,
};
use scryer_application::catalog_sources::domain::{MAX_SOURCES, check_id};
use scryer_application::catalog_sources::ports::{
    CatalogSourceEdit, CatalogSourceRepository, MAX_DUE_SOURCES, NewCatalogSource, SourceUrlChange,
    SourceWriteOutcome,
};
use scryer_application::catalog_sources::{CatalogRefusal, CatalogSource, SourceOrigin, refusal};
use scryer_application::{AppError, AppResult};

use super::accounts::{
    read_accounts, remove_other_accounts, replace_first_address, store_accounts,
    validate_account_set,
};
use super::{
    CatalogSourceStore, SOURCE_COLUMNS, UniqueSite, execute_unique, is_postgres_tx, lock_source,
    narrow_int, opt_time_arg, source_from_row, source_in_tx, time_arg,
};
use crate::queries::sql_runtime::{SqlArg, SqlExec, SqlRuntime};

/// Inserts a source unless its name is taken, which returns no row: a taken
/// name is an expected outcome, so it raises no database error (and leaves
/// no name in the database server's log). Served by
/// `ps_idx_catalog_sources_name`.
pub(super) const INSERT_SOURCE_SQL: &str = "INSERT INTO ps_catalog_sources (id, name, adapter,
    origin, url_encrypted, url_revision, enabled, network_policy, sync_interval_seconds,
    next_sync_at, last_generation, created_by_user_id, created_at, updated_at)
    VALUES ({}, {}, {}, {}, {}, 0, {}, {}, {}, {}, 0, {}, {}, {})
    ON CONFLICT (name) DO NOTHING RETURNING id";

/// Whether another source holds the name, served by
/// `ps_idx_catalog_sources_name`.
const NAME_HELD_ELSEWHERE_SQL: &str =
    "SELECT id FROM ps_catalog_sources WHERE name = {} AND id <> {}";

/// The first sync discovers whether an encrypted M3U address supports
/// checks. Only a previous attempt starts an independent recheck deadline.
pub(super) const DUE_CHECKS_SQL: &str = "SELECT a.id, a.url_revision, a.url_encrypted
    FROM ps_catalog_source_accounts a
    WHERE a.enabled = 1 AND a.url_encrypted IS NOT NULL AND a.checked_at <= {}
      AND (a.checked_at <= {} OR a.provider_status IN ('blocked', 'expired')
           OR a.provider_expires_at <= {})
      AND (a.check_reason IS NULL OR a.check_reason <> {})
      AND EXISTS (SELECT 1 FROM ps_catalog_sources s WHERE s.id = a.source_id
                  AND s.enabled = 1 AND s.archived_at IS NULL)
    ORDER BY a.checked_at, a.id LIMIT {}";

/// The due sources of a tick, served by `ps_idx_catalog_sources_due`.
pub(super) fn sources_due_sql(deferred: usize) -> String {
    let mut sql = "SELECT id FROM ps_catalog_sources
        WHERE enabled = 1 AND next_sync_at IS NOT NULL AND next_sync_at <= {}"
        .to_owned();
    if deferred > 0 {
        sql.push_str(" AND id NOT IN (");
        sql.push_str(&vec!["{}"; deferred].join(", "));
        sql.push(')');
    }
    sql.push_str(" ORDER BY next_sync_at, id LIMIT {}");
    sql
}

fn invalid_id(field: &str) -> AppError {
    AppError::Repository(format!("catalog sources: {field} is not a valid id"))
}

fn check_ids(fields: &[(&'static str, Option<&str>)]) -> AppResult<()> {
    for &(field, value) in fields {
        if let Some(value) = value {
            check_id(field, value).map_err(|_| invalid_id(field))?;
        }
    }
    Ok(())
}

fn name_taken() -> AppError {
    CatalogRefusal::new(refusal::NAME_TAKEN).into_app_error()
}

fn source_missing() -> AppError {
    AppError::Repository("catalog sources: a source vanished inside its own transaction".into())
}

#[async_trait]
impl CatalogSourceRepository for CatalogSourceStore {
    async fn prune_closed_offer_downloads(&self, cutoff: DateTime<Utc>) -> AppResult<u32> {
        crate::media::libraries::state_store::execute_housekeeping_delete_batched(
            scryer_application::catalog_sources::domain::PURGE_BATCH_SIZE as i64,
            &self.datastore,
            "prune_closed_offer_downloads",
            "ps_catalog_offer_downloads",
            "download_id",
            "closed_at IS NOT NULL AND closed_at < {}",
            vec![time_arg(self.postgres(), cutoff)],
        )
        .await
    }

    async fn create_source(
        &self,
        source: NewCatalogSource,
        now: DateTime<Utc>,
    ) -> AppResult<CatalogSource> {
        check_ids(&[
            ("id", Some(source.id.as_str())),
            ("created_by_user_id", source.created_by_user_id.as_deref()),
        ])?;
        validate_account_set(&source.id, source.origin, &source.accounts)?;
        let first_url = source
            .accounts
            .first()
            .and_then(|account| account.url.as_ref());
        if source.origin == SourceOrigin::Url && first_url.is_none() {
            return Err(CatalogRefusal::new(refusal::URL_REQUIRED).into_app_error());
        }
        let postgres = self.postgres();
        // The rule of an edit: an enabled source with nothing scheduled
        // syncs now; a disabled one keeps no schedule.
        let next_sync_at = if source.enabled {
            source.next_sync_at.or(Some(now))
        } else {
            None
        };
        let args = vec![
            SqlArg::Text(source.id.clone()),
            SqlArg::Text(source.name.as_str().to_owned()),
            SqlArg::Text(source.adapter.as_str().to_owned()),
            SqlArg::Text(source.origin.as_str().to_owned()),
            SqlArg::OptText(first_url.and_then(|url| url.envelope())),
            SqlArg::I64(i64::from(source.enabled)),
            SqlArg::Text(source.network_policy.as_str().to_owned()),
            SqlArg::I64(source.sync_interval.seconds()),
            opt_time_arg(postgres, next_sync_at),
            SqlArg::OptText(source.created_by_user_id.clone()),
            time_arg(postgres, now),
            time_arg(postgres, now),
        ];
        let id = source.id;
        let accounts = source.accounts;
        SqlRuntime::run_in_transaction(&self.datastore, "create_catalog_source", move |tx| {
            let args = args.clone();
            let id = id.clone();
            let accounts = accounts.clone();
            Box::pin(async move {
                let inserted =
                    SqlRuntime::fetch_optional(SqlExec::Tx(tx), INSERT_SOURCE_SQL, &args).await?;
                if inserted.is_none() {
                    return Err(name_taken());
                }
                store_accounts(tx, &accounts, false).await?;
                super::files::activate(tx, &accounts, now).await?;
                source_in_tx(tx, &id).await?.ok_or_else(source_missing)
            })
        })
        .await
    }

    async fn edit_source(
        &self,
        edit: CatalogSourceEdit,
        now: DateTime<Utc>,
    ) -> AppResult<SourceWriteOutcome> {
        SqlRuntime::run_in_transaction(&self.datastore, "edit_catalog_source", move |tx| {
            let edit = edit.clone();
            Box::pin(async move {
                let postgres = is_postgres_tx(tx);
                let Some(row) = lock_source(
                    tx,
                    &edit.id,
                    "archived_at, enabled, network_policy, next_sync_at, url_revision, origin",
                )
                .await?
                else {
                    return Ok(SourceWriteOutcome::NotFound);
                };
                if row.opt_timestamp("archived_at")?.is_some() {
                    return Ok(SourceWriteOutcome::Archived);
                }
                // The name was checked against the URL of this revision;
                // another edit that moved the source on wins, and this one
                // writes nothing.
                if let Some(expected) = edit.expected_url_revision
                    && row.i64("url_revision")? != expected
                {
                    return Ok(SourceWriteOutcome::Stale);
                }
                // A taken name is told before the write, under the lock; the
                // classified write below only covers a concurrent create.
                let held = SqlRuntime::fetch_optional(
                    SqlExec::Tx(tx),
                    NAME_HELD_ELSEWHERE_SQL,
                    &[
                        SqlArg::Text(edit.name.as_str().to_owned()),
                        SqlArg::Text(edit.id.clone()),
                    ],
                )
                .await?;
                if held.is_some() {
                    return Err(name_taken());
                }
                let policy_changed = row.text("network_policy")? != edit.network_policy.as_str();
                let stored_next = row.opt_timestamp("next_sync_at")?;
                let was_enabled = narrow_int(&row, "enabled")? != 0;
                // Turning the schedule on syncs now, whatever schedule was
                // left behind; an enabled source keeps its schedule, or syncs
                // now without one; turning it off clears the schedule.
                // In-flight syncs go on.
                let next_sync_at = match (was_enabled, edit.enabled) {
                    (_, false) => None,
                    (false, true) => Some(now),
                    (true, true) => stored_next.or(Some(now)),
                };
                let (url_set, url_arg, url_changed) = match &edit.url {
                    SourceUrlChange::Keep => ("", None, false),
                    SourceUrlChange::Replace(url) => (
                        "url_encrypted = {}, ",
                        Some(SqlArg::Text(url.stored().to_owned())),
                        true,
                    ),
                };
                if let SourceUrlChange::Replace(url) = &edit.url {
                    if row.text("origin")? != SourceOrigin::Url.as_str() {
                        return Err(
                            CatalogRefusal::new(refusal::UPLOAD_HAS_NO_URL).into_app_error()
                        );
                    }
                    replace_first_address(tx, &edit.id, edit.name.as_str(), url, now).await?;
                }
                let bump = i64::from(url_changed || policy_changed);
                let mut args = vec![SqlArg::Text(edit.name.as_str().to_owned())];
                args.extend(url_arg);
                args.extend([
                    SqlArg::I64(bump),
                    SqlArg::Text(edit.network_policy.as_str().to_owned()),
                    SqlArg::I64(edit.sync_interval.seconds()),
                    SqlArg::I64(i64::from(edit.enabled)),
                    opt_time_arg(postgres, next_sync_at),
                    time_arg(postgres, now),
                    SqlArg::Text(edit.id.clone()),
                ]);
                let sql = format!(
                    "UPDATE ps_catalog_sources SET name = {{}}, {url_set}
                         url_revision = url_revision + {{}}, network_policy = {{}},
                         sync_interval_seconds = {{}}, enabled = {{}}, next_sync_at = {{}},
                         updated_at = {{}}
                      WHERE id = {{}}"
                );
                execute_unique(tx, &sql, &args, UniqueSite::SourceName).await?;
                let source = source_in_tx(tx, &edit.id)
                    .await?
                    .ok_or_else(source_missing)?;
                Ok(SourceWriteOutcome::Written(Box::new(source)))
            })
        })
        .await
    }

    async fn source_accounts(&self, source_ids: &[String]) -> AppResult<Vec<CatalogSourceAccount>> {
        read_accounts(self.datastore.read_exec(), source_ids).await
    }

    async fn due_account_checks(&self, now: DateTime<Utc>) -> AppResult<Vec<DueAccountCheck>> {
        let pg = self.postgres();
        SqlRuntime::fetch_all(
            self.datastore.read_exec(),
            DUE_CHECKS_SQL,
            &[
                time_arg(
                    pg,
                    now - chrono::Duration::seconds(PROVIDER_RECHECK_SECONDS),
                ),
                time_arg(pg, now - chrono::Duration::seconds(PROVIDER_CHECK_SECONDS)),
                time_arg(pg, now),
                SqlArg::Text(refusal::ACCOUNT_CHECK_UNSUPPORTED.to_owned()),
                SqlArg::I64(MAX_SOURCE_ACCOUNTS as i64),
            ],
        )
        .await?
        .iter()
        .map(|row| {
            Ok(DueAccountCheck {
                id: row.text("id")?,
                url_revision: row.i64("url_revision")?,
                url: super::opt_source_url(row)?
                    .ok_or_else(|| super::unreadable("url_encrypted"))?,
            })
        })
        .collect()
    }

    async fn record_due_checks(&self, checks: Vec<AccountCheck>) -> AppResult<Vec<String>> {
        SqlRuntime::run_in_transaction(&self.datastore, "catalog_due_checks", move |tx| {
            let checks = checks.clone();
            Box::pin(async move { super::accounts::apply_checks(tx, None, &checks).await })
        })
        .await
    }

    async fn record_account_checks(
        &self,
        source_id: &str,
        checks: Vec<AccountCheck>,
    ) -> AppResult<Vec<CatalogSourceAccount>> {
        let source_id = source_id.to_owned();
        SqlRuntime::run_in_transaction(&self.datastore, "catalog_account_checks", move |tx| {
            let source_id = source_id.clone();
            let checks = checks.clone();
            Box::pin(async move {
                let row = lock_source(
                    tx,
                    &source_id,
                    "archived_at, enabled, next_sync_at, last_sync_reason",
                )
                .await?
                .ok_or_else(source_missing)?;
                if row.opt_timestamp("archived_at")?.is_some() {
                    return Err(CatalogRefusal::new(refusal::ARCHIVED).into_app_error());
                }
                super::accounts::apply_checks(tx, Some(&source_id), &checks).await?;
                let accounts = super::accounts::accounts_in_tx(tx, &source_id).await?;
                // A successful manual check can resume a paused source.
                if narrow_int(&row, "enabled")? != 0
                    && let [check] = checks.as_slice()
                    && (row.opt_timestamp("next_sync_at")?.is_none()
                        || super::opt_reason(&row, "last_sync_reason")?
                            == Some(refusal::NO_ELIGIBLE_ACCOUNT))
                    && check.result.is_ok()
                    && accounts.iter().any(|account| {
                        account.id == check.id
                            && account.url_revision == check.url_revision
                            && account.checked_at == Some(super::to_millis(check.checked_at))
                            && account.eligible_at(check.checked_at)
                    })
                {
                    let stamp = time_arg(is_postgres_tx(tx), check.checked_at);
                    SqlRuntime::execute(
                        SqlExec::Tx(tx),
                        "UPDATE ps_catalog_sources SET next_sync_at = {} WHERE id = {}",
                        &[stamp, SqlArg::Text(source_id)],
                    )
                    .await?;
                }
                Ok(accounts)
            })
        })
        .await
    }

    async fn write_source_accounts(
        &self,
        source: &CatalogSource,
        accounts: Vec<CatalogSourceAccount>,
        now: DateTime<Utc>,
    ) -> AppResult<SourceWriteOutcome> {
        validate_account_set(&source.id, source.origin, &accounts)?;
        let source_id = source.id.clone();
        let expected_revision = source.url_revision;
        let expected_name = source.name.as_str().to_owned();
        SqlRuntime::run_in_transaction(&self.datastore, "write_catalog_source_accounts", move |tx| {
            let source_id = source_id.clone();
            let expected_name = expected_name.clone();
            let accounts = accounts.clone();
            Box::pin(async move {
                let Some(row) = lock_source(tx, &source_id, "archived_at, name, origin, url_revision").await?
                else {
                    return Ok(SourceWriteOutcome::NotFound);
                };
                if row.opt_timestamp("archived_at")?.is_some() {
                    return Ok(SourceWriteOutcome::Archived);
                }
                if row.text("origin")? != SourceOrigin::Url.as_str() {
                    return Err(CatalogRefusal::new(refusal::UPLOAD_HAS_NO_URL).into_app_error());
                }
                if row.i64("url_revision")? != expected_revision || row.text("name")? != expected_name {
                    return Ok(SourceWriteOutcome::Stale);
                }
                remove_other_accounts(tx, &source_id, &accounts).await?;
                store_accounts(tx, &accounts, true).await?;
                let activated = super::files::activate(tx, &accounts, now).await?;
                let first_url = accounts.first().and_then(|account| account.url.as_ref());
                let wake = accounts.iter().any(|account| account.eligible_at(now)).then_some(now);
                let postgres = is_postgres_tx(tx);
                SqlRuntime::execute(
                    SqlExec::Tx(tx),
                    "UPDATE ps_catalog_sources SET url_encrypted = {}, url_revision = url_revision + 1,
                        updated_at = {},
                        next_sync_at = CASE WHEN enabled = 1 THEN COALESCE({}, next_sync_at, {}) END
                     WHERE id = {}",
                    &[
                        SqlArg::OptText(first_url.and_then(|url| url.envelope())),
                        time_arg(postgres, now),
                        opt_time_arg(postgres, activated.then_some(now)),
                        opt_time_arg(postgres, wake),
                        SqlArg::Text(source_id.clone()),
                    ],
                ).await?;
                let source = source_in_tx(tx, &source_id).await?.ok_or_else(source_missing)?;
                Ok(SourceWriteOutcome::Written(Box::new(source)))
            })
        })
        .await
    }

    async fn get_source(&self, id: &str) -> AppResult<Option<CatalogSource>> {
        let row = SqlRuntime::fetch_optional(
            self.datastore.read_exec(),
            &format!("SELECT {SOURCE_COLUMNS} FROM ps_catalog_sources WHERE id = {{}}"),
            &[SqlArg::Text(id.to_owned())],
        )
        .await?;
        row.as_ref().map(source_from_row).transpose()
    }

    async fn unarchived_source_revision(&self, id: &str) -> AppResult<Option<i64>> {
        let row = SqlRuntime::fetch_optional(
            self.datastore.read_exec(),
            "SELECT url_revision FROM ps_catalog_sources WHERE id = {} AND archived_at IS NULL",
            &[SqlArg::Text(id.to_owned())],
        )
        .await?;
        row.as_ref().map(|row| row.i64("url_revision")).transpose()
    }

    async fn configure_source_acquisition(
        &self,
        id: &str,
        enabled: bool,
        connections: i64,
        now: DateTime<Utc>,
    ) -> AppResult<SourceWriteOutcome> {
        let id = id.to_owned();
        SqlRuntime::run_in_transaction(
            &self.datastore,
            "configure_catalog_source_acquisition",
            move |tx| {
                let id = id.clone();
                Box::pin(async move {
                    let Some(source) = lock_source(tx, &id, "archived_at, origin").await? else {
                        return Ok(SourceWriteOutcome::NotFound);
                    };
                    if source.opt_timestamp("archived_at")?.is_some() {
                        return Ok(SourceWriteOutcome::Archived);
                    }
                    if enabled && source.text("origin")? != SourceOrigin::Url.as_str() {
                        return Err(CatalogRefusal::new(refusal::ACQUISITION_UPLOAD_UNAVAILABLE)
                            .into_app_error());
                    }
                    let now = time_arg(is_postgres_tx(tx), now);
                    SqlRuntime::execute(
                        SqlExec::Tx(tx),
                        "UPDATE ps_catalog_sources SET acquisition_enabled = {},
                            acquisition_connections = {}, updated_at = {} WHERE id = {}",
                        &[
                            SqlArg::I64(i64::from(enabled)),
                            SqlArg::I64(connections),
                            now,
                            SqlArg::Text(id.clone()),
                        ],
                    )
                    .await?;
                    let source = source_in_tx(tx, &id).await?.ok_or_else(source_missing)?;
                    Ok(SourceWriteOutcome::Written(Box::new(source)))
                })
            },
        )
        .await
    }

    async fn list_sources(
        &self,
        after_name: Option<String>,
        limit: Option<i64>,
        include_archived: bool,
    ) -> AppResult<Vec<CatalogSource>> {
        let limit = limit.unwrap_or(MAX_SOURCES).clamp(1, MAX_SOURCES);
        let mut conditions = Vec::new();
        let mut args = Vec::new();
        if let Some(name) = after_name {
            conditions.push("name > {}");
            args.push(SqlArg::Text(name));
        }
        if !include_archived {
            conditions.push("archived_at IS NULL");
        }
        let filter = if conditions.is_empty() {
            String::new()
        } else {
            format!("WHERE {} ", conditions.join(" AND "))
        };
        args.push(SqlArg::I64(limit));
        let rows = SqlRuntime::fetch_all(
            self.datastore.read_exec(),
            &format!(
                "SELECT {SOURCE_COLUMNS} FROM ps_catalog_sources {filter}ORDER BY name LIMIT {{}}"
            ),
            &args,
        )
        .await?;
        rows.iter().map(source_from_row).collect()
    }

    async fn count_sources(&self) -> AppResult<i64> {
        let row = SqlRuntime::fetch_optional(
            self.datastore.read_exec(),
            "SELECT COUNT(*) AS total FROM ps_catalog_sources",
            &[],
        )
        .await?;
        match row {
            Some(row) => row.i64("total"),
            None => Ok(0),
        }
    }

    async fn archive_source(
        &self,
        id: &str,
        archived_by_user_id: Option<String>,
        now: DateTime<Utc>,
    ) -> AppResult<SourceWriteOutcome> {
        check_ids(&[("archived_by_user_id", archived_by_user_id.as_deref())])?;
        let id = id.to_owned();
        SqlRuntime::run_in_transaction(&self.datastore, "archive_catalog_source", move |tx| {
            let id = id.clone();
            let archived_by_user_id = archived_by_user_id.clone();
            Box::pin(async move {
                let postgres = is_postgres_tx(tx);
                let Some(row) = lock_source(tx, &id, "archived_at").await? else {
                    return Ok(SourceWriteOutcome::NotFound);
                };
                if row.opt_timestamp("archived_at")?.is_some() {
                    let source = source_in_tx(tx, &id).await?.ok_or_else(source_missing)?;
                    return Ok(SourceWriteOutcome::Unchanged(Box::new(source)));
                }
                SqlRuntime::execute(
                    SqlExec::Tx(tx),
                    "UPDATE ps_catalog_sources SET archived_at = {}, archived_by_user_id = {},
                         enabled = 0, next_sync_at = NULL, updated_at = {}
                      WHERE id = {}",
                    &[
                        time_arg(postgres, now),
                        SqlArg::OptText(archived_by_user_id),
                        time_arg(postgres, now),
                        SqlArg::Text(id.clone()),
                    ],
                )
                .await?;
                SqlRuntime::execute(
                    SqlExec::Tx(tx),
                    "UPDATE ps_catalog_source_snapshots SET status = 'failed',
                         failure_reason = {}, completed_at = {}
                      WHERE source_id = {} AND status = 'building'",
                    &[
                        SqlArg::Text(refusal::ARCHIVED.to_owned()),
                        time_arg(postgres, now),
                        SqlArg::Text(id.clone()),
                    ],
                )
                .await?;
                SqlRuntime::execute(
                    SqlExec::Tx(tx),
                    "UPDATE ps_catalog_source_snapshots SET status = 'superseded',
                         superseded_at = {}
                      WHERE source_id = {} AND status = 'active'",
                    &[time_arg(postgres, now), SqlArg::Text(id.clone())],
                )
                .await?;
                let source = source_in_tx(tx, &id).await?.ok_or_else(source_missing)?;
                Ok(SourceWriteOutcome::Written(Box::new(source)))
            })
        })
        .await
    }

    async fn unarchive_source(
        &self,
        id: &str,
        now: DateTime<Utc>,
    ) -> AppResult<SourceWriteOutcome> {
        let id = id.to_owned();
        SqlRuntime::run_in_transaction(&self.datastore, "unarchive_catalog_source", move |tx| {
            let id = id.clone();
            Box::pin(async move {
                let postgres = is_postgres_tx(tx);
                let Some(row) = lock_source(tx, &id, "archived_at, origin").await? else {
                    return Ok(SourceWriteOutcome::NotFound);
                };
                if row.opt_timestamp("archived_at")?.is_none() {
                    let source = source_in_tx(tx, &id).await?.ok_or_else(source_missing)?;
                    return Ok(SourceWriteOutcome::Unchanged(Box::new(source)));
                }
                // A URL source comes back enabled with a sync due now; an
                // uploaded source has no URL for a schedule to read, so it
                // comes back disabled with none.
                let from_url = row.text("origin")? == SourceOrigin::Url.as_str();
                let next_sync_at = from_url.then_some(now);
                SqlRuntime::execute(
                    SqlExec::Tx(tx),
                    "UPDATE ps_catalog_sources SET archived_at = NULL,
                         archived_by_user_id = NULL, enabled = {}, next_sync_at = {},
                         updated_at = {}
                      WHERE id = {}",
                    &[
                        SqlArg::I64(i64::from(from_url)),
                        opt_time_arg(postgres, next_sync_at),
                        time_arg(postgres, now),
                        SqlArg::Text(id.clone()),
                    ],
                )
                .await?;
                let source = source_in_tx(tx, &id).await?.ok_or_else(source_missing)?;
                Ok(SourceWriteOutcome::Written(Box::new(source)))
            })
        })
        .await
    }

    async fn sources_due_excluding(
        &self,
        now: DateTime<Utc>,
        limit: i64,
        deferred: &[String],
    ) -> AppResult<Vec<String>> {
        if deferred.len() > MAX_SOURCES as usize {
            return Err(super::unreadable("deferred source count"));
        }
        let mut args = Vec::with_capacity(deferred.len() + 2);
        args.push(time_arg(self.postgres(), now));
        args.extend(deferred.iter().cloned().map(SqlArg::Text));
        args.push(SqlArg::I64(limit.clamp(1, MAX_DUE_SOURCES)));
        let rows = SqlRuntime::fetch_all(
            self.datastore.read_exec(),
            &sources_due_sql(deferred.len()),
            &args,
        )
        .await?;
        rows.iter().map(|row| row.text("id")).collect()
    }
}
