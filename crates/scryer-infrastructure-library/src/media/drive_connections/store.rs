//! Dual-dialect storage of `ps_drive_accounts` and `ps_drive_roots`. Both
//! tables are bounded by the application's limits, so their lists are read
//! whole. Errors never carry a column value.

use async_trait::async_trait;
use chrono::{DateTime, SecondsFormat, Utc};
use scryer_application::drive_connections::domain::{MAX_ACCOUNTS, MAX_ROOTS};
use scryer_application::drive_connections::ports::{
    AccountWrite, DriveRepository, NewDriveAccount,
};
use scryer_application::drive_connections::{
    DriveAccount, DriveAccountKind, DriveRoot, SealedSecret,
};
use scryer_application::{AppError, AppResult};

use crate::queries::sql_runtime::{SqlArg, SqlExec, SqlRow, SqlRuntime, SqlTx, StoreDatastore};

const ACCOUNT_COLUMNS: &str = "id, kind, email, project_id, key_id, secret_encrypted, is_primary,
    last_tested_at, last_test_reason, created_at, updated_at";

#[derive(Clone)]
pub struct DriveConnectionStore {
    datastore: StoreDatastore,
}

impl DriveConnectionStore {
    pub fn new(datastore: StoreDatastore) -> Self {
        Self { datastore }
    }

    async fn accounts_where(
        &self,
        filter: &str,
        args: &[SqlArg],
    ) -> AppResult<Vec<(DriveAccount, SealedSecret)>> {
        let sql = format!(
            "SELECT {ACCOUNT_COLUMNS} FROM ps_drive_accounts {filter}
             ORDER BY created_at, id LIMIT {MAX_ACCOUNTS}"
        );
        SqlRuntime::fetch_all(self.datastore.read_exec(), &sql, args)
            .await?
            .iter()
            .map(account_from_row)
            .collect()
    }
}

/// Fixed-width text on SQLite and `timestamptz` on PostgreSQL.
fn time_arg(postgres: bool, value: DateTime<Utc>) -> SqlArg {
    if postgres {
        SqlArg::Timestamp(value)
    } else {
        SqlArg::Text(value.to_rfc3339_opts(SecondsFormat::Millis, true))
    }
}

fn is_postgres_tx(tx: &SqlTx<'_>) -> bool {
    matches!(tx, SqlTx::Postgres(_))
}

fn account_from_row(row: &SqlRow) -> AppResult<(DriveAccount, SealedSecret)> {
    let kind = DriveAccountKind::parse(&row.text("kind")?)
        .ok_or_else(|| AppError::Repository("drive connections: unknown kind".to_owned()))?;
    let account = DriveAccount {
        id: row.text("id")?,
        kind,
        email: row.text("email")?,
        project_id: row.opt_text("project_id")?,
        key_id: row.text("key_id")?,
        is_primary: row.i64("is_primary")? != 0,
        last_tested_at: row.opt_timestamp("last_tested_at")?,
        last_test_reason: row.opt_text("last_test_reason")?,
        created_at: row.timestamp("created_at")?,
        updated_at: row.timestamp("updated_at")?,
    };
    Ok((account, SealedSecret::new(row.text("secret_encrypted")?)))
}

async fn count(tx: &mut SqlTx<'_>, sql: &str) -> AppResult<i64> {
    SqlRuntime::fetch_optional(SqlExec::Tx(tx), sql, &[])
        .await?
        .ok_or_else(|| AppError::Repository("drive connections: no count".to_owned()))?
        .i64("held")
}

async fn exists(tx: &mut SqlTx<'_>, sql: &str, args: &[SqlArg]) -> AppResult<bool> {
    Ok(SqlRuntime::fetch_optional(SqlExec::Tx(tx), sql, args)
        .await?
        .is_some())
}

/// One insert of every account, then the primary mark if none holds it.
async fn insert_in_tx(
    tx: &mut SqlTx<'_>,
    accounts: &[NewDriveAccount],
) -> AppResult<Vec<AccountWrite>> {
    let postgres = is_postgres_tx(tx);
    let held = count(tx, "SELECT COUNT(*) AS held FROM ps_drive_accounts").await?;
    let free = MAX_ACCOUNTS.saturating_sub(usize::try_from(held).unwrap_or(MAX_ACCOUNTS));
    let fitting = &accounts[..accounts.len().min(free)];
    let mut inserted = std::collections::HashSet::new();
    if !fitting.is_empty() {
        let rows = vec!["({}, {}, {}, {}, {}, {}, 0, {}, {}, {})"; fitting.len()].join(", ");
        let sql = format!(
            "INSERT INTO ps_drive_accounts (id, kind, email, project_id, key_id,
                secret_encrypted, is_primary, created_by_user_id, created_at, updated_at)
             VALUES {rows}
             ON CONFLICT (kind, email, key_id) DO NOTHING RETURNING id"
        );
        let mut args = Vec::with_capacity(fitting.len() * 9);
        for new in fitting {
            let account = &new.account;
            args.extend([
                SqlArg::Text(account.id.clone()),
                SqlArg::Text(account.kind.as_str().to_owned()),
                SqlArg::Text(account.email.clone()),
                SqlArg::OptText(account.project_id.clone()),
                SqlArg::Text(account.key_id.clone()),
                SqlArg::Text(new.secret.stored().to_owned()),
                SqlArg::OptText(new.created_by_user_id.clone()),
                time_arg(postgres, account.created_at),
                time_arg(postgres, account.updated_at),
            ]);
        }
        for row in SqlRuntime::fetch_all(SqlExec::Tx(tx), &sql, &args).await? {
            inserted.insert(row.text("id")?);
        }
    }
    if let Some(first) = fitting.iter().find(|n| inserted.contains(&n.account.id)) {
        tx.execute(
            "UPDATE ps_drive_accounts SET is_primary = 1 WHERE id = {}
             AND NOT EXISTS (SELECT 1 FROM ps_drive_accounts WHERE is_primary = 1)",
            &[SqlArg::Text(first.account.id.clone())],
        )
        .await?;
    }
    Ok(accounts
        .iter()
        .enumerate()
        .map(|(position, new)| {
            if position >= free {
                AccountWrite::LimitReached
            } else if inserted.contains(&new.account.id) {
                AccountWrite::Done
            } else {
                AccountWrite::Duplicate
            }
        })
        .collect())
}

#[async_trait]
impl DriveRepository for DriveConnectionStore {
    async fn list_accounts(&self) -> AppResult<Vec<DriveAccount>> {
        Ok(self
            .accounts_where("", &[])
            .await?
            .into_iter()
            .map(|(account, _)| account)
            .collect())
    }

    async fn account_secret(&self, id: &str) -> AppResult<Option<(DriveAccount, SealedSecret)>> {
        Ok(self
            .accounts_where("WHERE id = {}", &[SqlArg::Text(id.to_owned())])
            .await?
            .pop())
    }

    async fn primary_secret(&self) -> AppResult<Option<(DriveAccount, SealedSecret)>> {
        Ok(self
            .accounts_where("WHERE is_primary = 1", &[])
            .await?
            .pop())
    }

    async fn insert_accounts(
        &self,
        accounts: Vec<NewDriveAccount>,
    ) -> AppResult<Vec<AccountWrite>> {
        SqlRuntime::run_in_transaction(&self.datastore, "insert_drive_accounts", move |tx| {
            let accounts = accounts.clone();
            Box::pin(async move { insert_in_tx(tx, &accounts).await })
        })
        .await
    }

    async fn replace_key(
        &self,
        id: &str,
        key_id: &str,
        project_id: Option<&str>,
        secret: &SealedSecret,
        now: DateTime<Utc>,
    ) -> AppResult<AccountWrite> {
        let (id, key_id) = (id.to_owned(), key_id.to_owned());
        let project_id = project_id.map(str::to_owned);
        let secret = secret.clone();
        SqlRuntime::run_in_transaction(&self.datastore, "replace_drive_key", move |tx| {
            let (id, key_id) = (id.clone(), key_id.clone());
            let (project_id, secret) = (project_id.clone(), secret.clone());
            Box::pin(async move {
                let held = exists(
                    tx,
                    "SELECT other.id FROM ps_drive_accounts AS mine
                     JOIN ps_drive_accounts AS other
                       ON other.kind = mine.kind AND other.email = mine.email
                     WHERE mine.id = {} AND other.key_id = {} AND other.id <> mine.id",
                    &[SqlArg::Text(id.clone()), SqlArg::Text(key_id.clone())],
                )
                .await?;
                if held {
                    return Ok(AccountWrite::Duplicate);
                }
                let changed = tx
                    .execute(
                        "UPDATE ps_drive_accounts SET key_id = {}, project_id = {},
                            secret_encrypted = {}, last_tested_at = NULL,
                            last_test_reason = NULL, updated_at = {}
                         WHERE id = {}",
                        &[
                            SqlArg::Text(key_id),
                            SqlArg::OptText(project_id),
                            SqlArg::Text(secret.stored().to_owned()),
                            time_arg(is_postgres_tx(tx), now),
                            SqlArg::Text(id),
                        ],
                    )
                    .await?;
                Ok(if changed == 0 {
                    AccountWrite::NotFound
                } else {
                    AccountWrite::Done
                })
            })
        })
        .await
    }

    async fn set_primary(&self, id: &str, now: DateTime<Utc>) -> AppResult<AccountWrite> {
        let id = id.to_owned();
        SqlRuntime::run_in_transaction(&self.datastore, "set_primary_drive_account", move |tx| {
            let id = id.clone();
            Box::pin(async move {
                let args = [SqlArg::Text(id.clone())];
                if !exists(tx, "SELECT id FROM ps_drive_accounts WHERE id = {}", &args).await? {
                    return Ok(AccountWrite::NotFound);
                }
                // Cleared first: only one row may hold the mark.
                tx.execute(
                    "UPDATE ps_drive_accounts SET is_primary = 0 WHERE is_primary = 1",
                    &[],
                )
                .await?;
                tx.execute(
                    "UPDATE ps_drive_accounts SET is_primary = 1, updated_at = {} WHERE id = {}",
                    &[time_arg(is_postgres_tx(tx), now), SqlArg::Text(id)],
                )
                .await?;
                Ok(AccountWrite::Done)
            })
        })
        .await
    }

    async fn remove_account(&self, id: &str) -> AppResult<AccountWrite> {
        let id = id.to_owned();
        SqlRuntime::run_in_transaction(&self.datastore, "remove_drive_account", move |tx| {
            let id = id.clone();
            Box::pin(async move {
                let removed = tx
                    .execute(
                        "DELETE FROM ps_drive_accounts WHERE id = {}",
                        &[SqlArg::Text(id)],
                    )
                    .await?;
                if removed == 0 {
                    return Ok(AccountWrite::NotFound);
                }
                tx.execute(
                    "UPDATE ps_drive_accounts SET is_primary = 1
                     WHERE id = (SELECT id FROM ps_drive_accounts ORDER BY created_at, id LIMIT 1)
                     AND NOT EXISTS (SELECT 1 FROM ps_drive_accounts WHERE is_primary = 1)",
                    &[],
                )
                .await?;
                Ok(AccountWrite::Done)
            })
        })
        .await
    }

    async fn record_test(
        &self,
        id: &str,
        at: DateTime<Utc>,
        reason: Option<&str>,
    ) -> AppResult<()> {
        let id = id.to_owned();
        let reason = reason.map(str::to_owned);
        SqlRuntime::run_in_transaction(&self.datastore, "record_drive_test", move |tx| {
            let (id, reason) = (id.clone(), reason.clone());
            Box::pin(async move {
                tx.execute(
                    "UPDATE ps_drive_accounts SET last_tested_at = {}, last_test_reason = {}
                     WHERE id = {}",
                    &[
                        time_arg(is_postgres_tx(tx), at),
                        SqlArg::OptText(reason),
                        SqlArg::Text(id),
                    ],
                )
                .await?;
                Ok(())
            })
        })
        .await
    }

    async fn list_roots(&self) -> AppResult<Vec<DriveRoot>> {
        let sql = format!(
            "SELECT drive_id, drive_name, folder_id, folder_name FROM ps_drive_roots
             ORDER BY drive_name, drive_id LIMIT {MAX_ROOTS}"
        );
        SqlRuntime::fetch_all(self.datastore.read_exec(), &sql, &[])
            .await?
            .iter()
            .map(|row| {
                Ok(DriveRoot {
                    drive_id: row.text("drive_id")?,
                    drive_name: row.text("drive_name")?,
                    folder_id: row.text("folder_id")?,
                    folder_name: row.text("folder_name")?,
                })
            })
            .collect()
    }

    async fn save_root(&self, root: DriveRoot, now: DateTime<Utc>) -> AppResult<AccountWrite> {
        SqlRuntime::run_in_transaction(&self.datastore, "save_drive_root", move |tx| {
            let root = root.clone();
            Box::pin(async move {
                let args = [SqlArg::Text(root.drive_id.clone())];
                let known = exists(
                    tx,
                    "SELECT drive_id FROM ps_drive_roots WHERE drive_id = {}",
                    &args,
                )
                .await?;
                if !known {
                    let held = count(tx, "SELECT COUNT(*) AS held FROM ps_drive_roots").await?;
                    if usize::try_from(held).unwrap_or(MAX_ROOTS) >= MAX_ROOTS {
                        return Ok(AccountWrite::LimitReached);
                    }
                }
                let postgres = is_postgres_tx(tx);
                tx.execute(
                    "INSERT INTO ps_drive_roots (drive_id, drive_name, folder_id, folder_name,
                        created_at, updated_at)
                     VALUES ({}, {}, {}, {}, {}, {})
                     ON CONFLICT (drive_id) DO UPDATE SET drive_name = excluded.drive_name,
                        folder_id = excluded.folder_id, folder_name = excluded.folder_name,
                        updated_at = excluded.updated_at",
                    &[
                        SqlArg::Text(root.drive_id),
                        SqlArg::Text(root.drive_name),
                        SqlArg::Text(root.folder_id),
                        SqlArg::Text(root.folder_name),
                        time_arg(postgres, now),
                        time_arg(postgres, now),
                    ],
                )
                .await?;
                Ok(AccountWrite::Done)
            })
        })
        .await
    }

    async fn remove_root(&self, drive_id: &str) -> AppResult<()> {
        let drive_id = drive_id.to_owned();
        SqlRuntime::run_in_transaction(&self.datastore, "remove_drive_root", move |tx| {
            let drive_id = drive_id.clone();
            Box::pin(async move {
                tx.execute(
                    "DELETE FROM ps_drive_roots WHERE drive_id = {}",
                    &[SqlArg::Text(drive_id)],
                )
                .await?;
                Ok(())
            })
        })
        .await
    }
}
