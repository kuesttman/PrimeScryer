use chrono::{DateTime, Utc};
use scryer_application::catalog_sources::accounts::{
    AccountCheck, AccountExpiration, AccountKind, CatalogSourceAccount, ExpirationOrigin,
    MAX_SOURCE_ACCOUNTS, ProviderInfo, ProviderStatus,
};
use scryer_application::catalog_sources::domain::MAX_SOURCES;
use scryer_application::catalog_sources::ports::EncryptedSourceUrl;
use scryer_application::catalog_sources::{CatalogRefusal, SourceOrigin, refusal};
use scryer_application::{AppError, AppResult};

use super::{is_postgres_tx, opt_reason, opt_time_arg, time_arg, unreadable};
use crate::queries::sql_runtime::{SqlArg, SqlExec, SqlRow, SqlRuntime, SqlTx};

const ACCOUNT_COLUMNS: &str = "id, source_id, label, kind, url_encrypted, url_revision,
    expires_at, expires_origin, connections, enabled, position, checked_at, check_reason,
    created_at, updated_at";

const PROVIDER_COLUMNS: &str =
    "provider_status, provider_expires_at, provider_connections, provider_active";

fn account_from_row(row: &SqlRow) -> AppResult<CatalogSourceAccount> {
    let kind = AccountKind::parse(&row.text("kind")?).ok_or_else(|| unreadable("kind"))?;
    let expiration = match (
        row.opt_timestamp("expires_at")?,
        row.opt_text("expires_origin")?,
    ) {
        (Some(at), Some(origin)) => Some(AccountExpiration {
            at,
            origin: ExpirationOrigin::parse(&origin).ok_or_else(|| unreadable("expires_origin"))?,
        }),
        (None, None) => None,
        _ => return Err(unreadable("expires_origin")),
    };
    let provider = match row.opt_text("provider_status")? {
        Some(value) => Some(ProviderInfo {
            status: ProviderStatus::parse(&value).ok_or_else(|| unreadable("provider_status"))?,
            expires_at: row.opt_timestamp("provider_expires_at")?,
            connections: row.opt_i32("provider_connections")?,
            active: row.opt_i32("provider_active")?,
        }),
        None => None,
    };
    let expiration = expiration.or_else(|| {
        provider?.expires_at.map(|at| AccountExpiration {
            at,
            origin: ExpirationOrigin::Provider,
        })
    });
    Ok(CatalogSourceAccount {
        id: row.text("id")?,
        source_id: row.text("source_id")?,
        label: row.text("label")?,
        kind,
        url: super::files::playlist(row, &row.text("id")?)?,
        url_revision: row.i64("url_revision")?,
        expiration,
        connections: row.i32("connections")?,
        enabled: row.i32("enabled")? != 0,
        position: row.i32("position")?,
        provider,
        checked_at: row.opt_timestamp("checked_at")?,
        check_reason: opt_reason(row, "check_reason")?,
        created_at: row.timestamp("created_at")?,
        updated_at: row.timestamp("updated_at")?,
    })
}

pub(super) async fn read_accounts(
    exec: SqlExec<'_, '_>,
    source_ids: &[String],
) -> AppResult<Vec<CatalogSourceAccount>> {
    if source_ids.is_empty() {
        return Ok(Vec::new());
    }
    if source_ids.len() > MAX_SOURCES as usize {
        return Err(unreadable("source page size"));
    }
    let binds = vec!["{}"; source_ids.len()].join(", ");
    let mut args = source_ids
        .iter()
        .cloned()
        .map(SqlArg::Text)
        .collect::<Vec<_>>();
    args.push(SqlArg::I64((source_ids.len() * MAX_SOURCE_ACCOUNTS) as i64));
    SqlRuntime::fetch_all(
        exec,
        &format!(
            "SELECT a.id, source_id, label, kind, url_encrypted, url_revision, expires_at,
                    expires_origin, connections, enabled, position, checked_at, check_reason,
                    created_at, updated_at, {PROVIDER_COLUMNS}, f.id AS file_id, f.size_bytes, f.uploaded_at
             FROM ps_catalog_source_accounts a
             LEFT JOIN ps_catalog_source_files f ON f.active_account_id = a.id
            WHERE source_id IN ({binds}) ORDER BY source_id, position, a.id LIMIT {{}}"
        ),
        &args,
    )
    .await?
    .iter()
    .map(account_from_row)
    .collect()
}

pub(super) async fn accounts_in_tx(
    tx: &mut SqlTx<'_>,
    source_id: &str,
) -> AppResult<Vec<CatalogSourceAccount>> {
    SqlRuntime::fetch_all(
        SqlExec::Tx(tx),
        &format!(
            "SELECT a.id, source_id, label, kind, url_encrypted, url_revision, expires_at,
                    expires_origin, connections, enabled, position, checked_at, check_reason,
                    created_at, updated_at, {PROVIDER_COLUMNS}, f.id AS file_id, f.size_bytes, f.uploaded_at
             FROM ps_catalog_source_accounts a
             LEFT JOIN ps_catalog_source_files f ON f.active_account_id = a.id
                  WHERE source_id = {{}} ORDER BY position, a.id LIMIT {{}}"
        ),
        &[
            SqlArg::Text(source_id.to_owned()),
            SqlArg::I64(MAX_SOURCE_ACCOUNTS as i64),
        ],
    )
    .await?
    .iter()
    .map(account_from_row)
    .collect()
}

/// One bounded update for a source or the independent rechecks of a tick.
/// Transport errors only advance the attempt timestamp and reason.
pub(super) async fn apply_checks(
    tx: &mut SqlTx<'_>,
    source_id: Option<&str>,
    checks: &[AccountCheck],
) -> AppResult<Vec<String>> {
    if checks.is_empty() || checks.len() > MAX_SOURCE_ACCOUNTS {
        return Err(unreadable("account check batch size"));
    }
    let postgres = is_postgres_tx(tx);
    let values = if postgres {
        "({}::text, {}::bigint, {}::timestamptz, {}::text, {}::text, {}::timestamptz, {}::integer, {}::integer)"
    } else {
        "({}, {}, {}, {}, {}, {}, {}, {})"
    };
    let values = vec![values; checks.len()].join(", ");
    let mut args = Vec::with_capacity(checks.len() * 8 + 1);
    for check in checks {
        let info = check.result.ok();
        args.extend([
            SqlArg::Text(check.id.clone()),
            SqlArg::I64(check.url_revision),
            time_arg(postgres, check.checked_at),
            SqlArg::OptText(check.result.err().map(str::to_owned)),
            SqlArg::OptText(info.map(|info| info.status.as_str().to_owned())),
            opt_time_arg(postgres, info.and_then(|info| info.expires_at)),
            SqlArg::OptI32(info.and_then(|info| info.connections)),
            SqlArg::OptI32(info.and_then(|info| info.active)),
        ]);
    }
    let guard = if let Some(id) = source_id {
        args.push(SqlArg::Text(id.to_owned()));
        "a.source_id = {}"
    } else if postgres {
        // Take source locks in a stable order before updating multiple
        // accounts, just as a single-source check locks its source first.
        "a.enabled = 1 AND a.source_id IN (
            SELECT s.id FROM ps_catalog_sources s
            WHERE s.enabled = 1 AND s.archived_at IS NULL AND s.id IN (
                SELECT x.source_id FROM ps_catalog_source_accounts x
                JOIN checks batch ON batch.account_id = x.id
            ) ORDER BY s.id FOR UPDATE OF s)"
    } else {
        // Account ids are globally unique. Recheck enablement after the
        // remote calls and ignore addresses replaced in the meantime.
        "a.enabled = 1 AND EXISTS (SELECT 1 FROM ps_catalog_sources s
            WHERE s.id = a.source_id AND s.enabled = 1 AND s.archived_at IS NULL)"
    };
    let sql = format!(
            "WITH checks(account_id, revision, stamp, reason, status, expiry, capacity, active)
               AS (VALUES {values})
             UPDATE ps_catalog_source_accounts AS a SET
                checked_at = c.stamp, check_reason = c.reason,
                provider_status = CASE WHEN c.status = 'unknown' AND a.provider_status IN ('expired', 'blocked')
                    THEN a.provider_status ELSE COALESCE(c.status, a.provider_status) END,
                provider_expires_at = CASE WHEN c.reason IS NULL THEN c.expiry ELSE a.provider_expires_at END,
                provider_connections = CASE WHEN c.reason IS NULL THEN c.capacity ELSE a.provider_connections END,
                provider_active = CASE WHEN c.reason IS NULL THEN c.active ELSE a.provider_active END,
                expires_at = CASE WHEN c.reason IS NOT NULL OR a.expires_origin = 'manual' THEN a.expires_at END,
                expires_origin = CASE WHEN c.reason IS NOT NULL OR a.expires_origin = 'manual' THEN a.expires_origin END
             FROM checks c WHERE {guard} AND a.id = c.account_id
               AND a.url_revision = c.revision AND (a.checked_at IS NULL OR a.checked_at <= c.stamp)"
        );
    if source_id.is_some() {
        SqlRuntime::execute(SqlExec::Tx(tx), &sql, &args).await?;
        return Ok(Vec::new());
    }
    let rows = SqlRuntime::fetch_all(
        SqlExec::Tx(tx),
        &format!("{sql} RETURNING source_id, check_reason"),
        &args,
    )
    .await?;
    let mut changed = std::collections::BTreeSet::new();
    for row in rows {
        if row.opt_text("check_reason")?.is_none() {
            changed.insert(row.text("source_id")?);
        }
    }
    Ok(changed.into_iter().collect())
}

pub(super) fn validate_account_set(
    source_id: &str,
    origin: SourceOrigin,
    accounts: &[CatalogSourceAccount],
) -> AppResult<()> {
    if accounts.len() > MAX_SOURCE_ACCOUNTS {
        return Err(CatalogRefusal::new(refusal::ACCOUNT_LIMIT_REACHED).into_app_error());
    }
    if origin == SourceOrigin::Upload && !accounts.is_empty() {
        return Err(CatalogRefusal::new(refusal::UPLOAD_HAS_NO_URL).into_app_error());
    }
    if accounts.iter().enumerate().any(|(position, account)| {
        account.source_id != source_id || account.position != position as i32
    }) {
        return Err(AppError::Repository(
            "catalog sources: inconsistent account set".into(),
        ));
    }
    Ok(())
}

pub(super) async fn store_accounts(
    tx: &mut SqlTx<'_>,
    accounts: &[CatalogSourceAccount],
    replace: bool,
) -> AppResult<()> {
    let postgres = is_postgres_tx(tx);
    let rows = accounts
        .iter()
        .map(|account| {
            // Never copy a derived expiry into the operator columns on a settings edit.
            let expiration = account.expiration.filter(|expiry| {
                expiry.origin == ExpirationOrigin::Manual || account.provider.is_none()
            });
            vec![
                SqlArg::Text(account.id.clone()),
                SqlArg::Text(account.source_id.clone()),
                SqlArg::Text(account.label.clone()),
                SqlArg::Text(account.kind.as_str().to_owned()),
                SqlArg::OptText(account.url.as_ref().and_then(EncryptedSourceUrl::envelope)),
                SqlArg::I64(account.url_revision),
                opt_time_arg(postgres, expiration.map(|expiry| expiry.at)),
                SqlArg::OptText(expiration.map(|expiry| expiry.origin.as_str().to_owned())),
                SqlArg::I32(account.connections),
                SqlArg::I32(i32::from(account.enabled)),
                SqlArg::I32(account.position),
                opt_time_arg(postgres, account.checked_at),
                SqlArg::OptText(account.check_reason.map(str::to_owned)),
                time_arg(postgres, account.created_at),
                time_arg(postgres, account.updated_at),
            ]
        })
        .collect();
    let suffix = if replace {
        " ON CONFLICT (id) DO UPDATE SET label = excluded.label, kind = excluded.kind,
            url_encrypted = excluded.url_encrypted, url_revision = excluded.url_revision,
            expires_at = excluded.expires_at, expires_origin = excluded.expires_origin,
            connections = excluded.connections, enabled = excluded.enabled, position = excluded.position,
            checked_at = CASE WHEN excluded.url_revision = ps_catalog_source_accounts.url_revision
                THEN ps_catalog_source_accounts.checked_at END,
            check_reason = CASE WHEN excluded.url_revision = ps_catalog_source_accounts.url_revision
                THEN ps_catalog_source_accounts.check_reason END,
            provider_status = CASE WHEN excluded.url_revision = ps_catalog_source_accounts.url_revision
                THEN ps_catalog_source_accounts.provider_status END,
            provider_expires_at = CASE WHEN excluded.url_revision = ps_catalog_source_accounts.url_revision
                THEN ps_catalog_source_accounts.provider_expires_at END,
            provider_connections = CASE WHEN excluded.url_revision = ps_catalog_source_accounts.url_revision
                THEN ps_catalog_source_accounts.provider_connections END,
            provider_active = CASE WHEN excluded.url_revision = ps_catalog_source_accounts.url_revision
                THEN ps_catalog_source_accounts.provider_active END,
            updated_at = excluded.updated_at
          WHERE ps_catalog_source_accounts.source_id = excluded.source_id"
    } else {
        ""
    };
    let affected = SqlRuntime::execute_batch_insert(
        tx,
        &format!("INSERT INTO ps_catalog_source_accounts ({ACCOUNT_COLUMNS})"),
        15,
        rows,
        suffix,
    )
    .await?;
    if affected != accounts.len() as u64 {
        return Err(AppError::Repository(
            "catalog sources: inconsistent account write".into(),
        ));
    }
    Ok(())
}

pub(super) async fn remove_other_accounts(
    tx: &mut SqlTx<'_>,
    source_id: &str,
    retained: &[CatalogSourceAccount],
) -> AppResult<()> {
    let mut sql = "DELETE FROM ps_catalog_source_accounts WHERE source_id = {}".to_owned();
    let mut args = vec![SqlArg::Text(source_id.to_owned())];
    if !retained.is_empty() {
        let binds = vec!["{}"; retained.len()].join(", ");
        sql.push_str(&format!(" AND id NOT IN ({binds})"));
        args.extend(
            retained
                .iter()
                .map(|account| SqlArg::Text(account.id.clone())),
        );
    }
    SqlRuntime::execute(SqlExec::Tx(tx), &sql, &args).await?;
    Ok(())
}

/// The legacy URL input replaces the first account's address while keeping
/// its operator settings. The address supplied by this input is a direct M3U URL.
pub(super) async fn replace_first_address(
    tx: &mut SqlTx<'_>,
    source_id: &str,
    label: &str,
    url: &EncryptedSourceUrl,
    now: DateTime<Utc>,
) -> AppResult<()> {
    let postgres = is_postgres_tx(tx);
    let updated = SqlRuntime::execute(
        SqlExec::Tx(tx),
        "UPDATE ps_catalog_source_accounts SET url_encrypted = {}, kind = 'm3u_url',
            url_revision = url_revision + 1, updated_at = {}, checked_at = NULL, check_reason = NULL,
            provider_status = NULL, provider_expires_at = NULL,
            provider_connections = NULL, provider_active = NULL,
            expires_at = CASE WHEN expires_origin = 'manual' THEN expires_at END,
            expires_origin = CASE WHEN expires_origin = 'manual' THEN expires_origin END
         WHERE id = (SELECT id FROM ps_catalog_source_accounts WHERE source_id = {}
                     ORDER BY position, id LIMIT 1)",
        &[SqlArg::Text(url.stored().to_owned()), time_arg(postgres, now), SqlArg::Text(source_id.to_owned())],
    )
    .await?;
    if updated == 0 {
        store_accounts(
            tx,
            &[CatalogSourceAccount {
                id: uuid::Uuid::new_v4().to_string(),
                source_id: source_id.to_owned(),
                label: label.to_owned(),
                kind: AccountKind::M3uUrl,
                url: Some(url.clone()),
                url_revision: 0,
                expiration: None,
                connections: 1,
                enabled: true,
                position: 0,
                provider: None,
                checked_at: None,
                check_reason: None,
                created_at: now,
                updated_at: now,
            }],
            false,
        )
        .await?;
    }
    Ok(())
}
