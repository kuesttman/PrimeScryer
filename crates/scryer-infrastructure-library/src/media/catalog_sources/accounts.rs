use chrono::{DateTime, Utc};
use scryer_application::catalog_sources::accounts::{
    AccountExpiration, AccountKind, CatalogSourceAccount, ExpirationOrigin, MAX_SOURCE_ACCOUNTS,
};
use scryer_application::catalog_sources::domain::MAX_SOURCES;
use scryer_application::catalog_sources::ports::EncryptedSourceUrl;
use scryer_application::catalog_sources::{CatalogRefusal, SourceOrigin, refusal};
use scryer_application::{AppError, AppResult};

use super::{is_postgres_tx, opt_reason, opt_source_url, opt_time_arg, time_arg, unreadable};
use crate::queries::sql_runtime::{SqlArg, SqlExec, SqlRow, SqlRuntime, SqlTx};

const ACCOUNT_COLUMNS: &str = "id, source_id, label, kind, url_encrypted, url_revision,
    expires_at, expires_origin, connections, enabled, position, checked_at, check_reason,
    created_at, updated_at";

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
    Ok(CatalogSourceAccount {
        id: row.text("id")?,
        source_id: row.text("source_id")?,
        label: row.text("label")?,
        kind,
        url: opt_source_url(row)?,
        url_revision: row.i64("url_revision")?,
        expiration,
        connections: row.i32("connections")?,
        enabled: row.i32("enabled")? != 0,
        position: row.i32("position")?,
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
            "SELECT {ACCOUNT_COLUMNS} FROM ps_catalog_source_accounts
            WHERE source_id IN ({binds}) ORDER BY source_id, position, id LIMIT {{}}"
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
            "SELECT {ACCOUNT_COLUMNS} FROM ps_catalog_source_accounts
                  WHERE source_id = {{}} ORDER BY position, id LIMIT {{}}"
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
            vec![
                SqlArg::Text(account.id.clone()),
                SqlArg::Text(account.source_id.clone()),
                SqlArg::Text(account.label.clone()),
                SqlArg::Text(account.kind.as_str().to_owned()),
                SqlArg::OptText(account.url.as_ref().map(|url| url.stored().to_owned())),
                SqlArg::I64(account.url_revision),
                opt_time_arg(postgres, account.expiration.map(|expiry| expiry.at)),
                SqlArg::OptText(
                    account
                        .expiration
                        .map(|expiry| expiry.origin.as_str().to_owned()),
                ),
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
            checked_at = excluded.checked_at, check_reason = excluded.check_reason,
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
