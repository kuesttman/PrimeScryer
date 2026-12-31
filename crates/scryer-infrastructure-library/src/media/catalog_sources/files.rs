//! Local file journal. The mutable FK follows deletion, while account_id
//! survives it to authenticate the exact bytes before unlinking them.
use async_trait::async_trait;
use chrono::{DateTime, Duration, Utc};
use scryer_application::AppResult;
use scryer_application::catalog_sources::accounts::CatalogSourceAccount;
use scryer_application::catalog_sources::stored_files::{
    FileIdentity, FileStore, MAX_PENDING_BYTES, MAX_PENDING_FILES, StoredFile,
};
use scryer_application::catalog_sources::{CatalogRefusal, refusal};

use super::{CatalogSourceStore, EncryptedSourceUrl, is_postgres_tx, time_arg};
use crate::queries::sql_runtime::{SqlArg, SqlExec, SqlRow, SqlRuntime, SqlTx};

pub(super) fn playlist(row: &SqlRow, account: &str) -> AppResult<Option<EncryptedSourceUrl>> {
    if let Some(id) = row.opt_text("file_id")? {
        return Ok(Some(EncryptedSourceUrl::local(StoredFile {
            identity: FileIdentity {
                account_id: account.to_owned(),
                id,
            },
            size: row.i64("size_bytes")?,
            uploaded_at: row.timestamp("uploaded_at")?,
            activation: None,
        })));
    }
    super::opt_source_url(row)
}

fn discard_delay(previous: i64) -> i64 {
    previous.saturating_mul(2).clamp(120, 86_400)
}

fn binds(n: usize) -> String {
    vec!["{}"; n].join(", ")
}

// The discard index covers the unexpired, detached rows. SQLite serializes
// writers. On Postgres serialize just these short admission transactions,
// including the final check of the decoded size of compressed uploads.
async fn check_pending(
    tx: &mut SqlTx<'_>,
    now: DateTime<Utc>,
    bytes: u64,
    registering: bool,
) -> AppResult<()> {
    let pg = is_postgres_tx(tx);
    if pg {
        SqlRuntime::execute(
            SqlExec::Tx(tx),
            "LOCK TABLE ps_catalog_source_files IN SHARE ROW EXCLUSIVE MODE",
            &[],
        )
        .await?;
    }
    let usage = SqlRuntime::fetch_optional(
        SqlExec::Tx(tx),
        "SELECT COUNT(*) AS n, CAST(COALESCE(SUM(size_bytes), 0) AS BIGINT) AS total
         FROM ps_catalog_source_files
         WHERE active_account_id IS NULL AND discard_at > {} AND pending = 1",
        &[time_arg(pg, now)],
    )
    .await?
    .ok_or_else(|| super::unreadable("total"))?;
    if (registering && usage.i64("n")? >= MAX_PENDING_FILES)
        || usage.i64("total")? > MAX_PENDING_BYTES as i64 - bytes as i64
    {
        return Err(CatalogRefusal::new(refusal::FILE_PENDING_LIMIT).into_app_error());
    }
    Ok(())
}

#[async_trait]
impl FileStore for CatalogSourceStore {
    async fn target(&self, account: &str) -> AppResult<(i64, Option<FileIdentity>)> {
        let row = SqlRuntime::fetch_optional(
            self.datastore.read_exec(),
            "SELECT a.url_revision, f.id AS file_id FROM ps_catalog_source_accounts a
             LEFT JOIN ps_catalog_source_files f ON f.active_account_id = a.id WHERE a.id = {}",
            &[SqlArg::Text(account.to_owned())],
        )
        .await?
        .ok_or_else(|| CatalogRefusal::new(refusal::ACCOUNT_NOT_FOUND).into_app_error())?;
        Ok((
            row.i64("url_revision")?,
            row.opt_text("file_id")?.map(|id| FileIdentity {
                account_id: account.to_owned(),
                id,
            }),
        ))
    }

    async fn register(
        &self,
        file: FileIdentity,
        now: DateTime<Utc>,
        in_flight: u64,
    ) -> AppResult<()> {
        SqlRuntime::run_in_transaction(&self.datastore, "register_catalog_file", move |tx| {
            let file = file.clone();
            Box::pin(async move {
                check_pending(tx, now, in_flight, true).await?;
                let pg = is_postgres_tx(tx);
                SqlRuntime::execute(SqlExec::Tx(tx),
                    "INSERT INTO ps_catalog_source_files (id, account_id, uploaded_at, discard_at, pending)
                     VALUES ({}, {}, {}, {}, 1)",
                    &[SqlArg::Text(file.id), SqlArg::Text(file.account_id), time_arg(pg, now),
                      time_arg(pg, now + Duration::hours(1))]).await?;
                Ok(())
            })
        }).await
    }

    async fn uploaded(&self, id: String, size: i64, now: DateTime<Utc>) -> AppResult<()> {
        SqlRuntime::run_in_transaction(&self.datastore, "catalog_file_uploaded", move |tx| {
            let id = id.clone();
            Box::pin(async move {
                check_pending(tx, now, size as u64, false).await?;
                let pg = is_postgres_tx(tx);
                let written = SqlRuntime::execute(
                    SqlExec::Tx(tx),
                    "UPDATE ps_catalog_source_files SET size_bytes = {}, uploaded_at = {}, discard_at = {}
                     WHERE id = {} AND pending = 1 AND size_bytes = 0",
                    &[
                        SqlArg::I64(size),
                        time_arg(pg, now),
                        time_arg(pg, now + Duration::hours(1)),
                        SqlArg::Text(id),
                    ],
                )
                .await?;
                if written != 1 {
                    return Err(CatalogRefusal::new(refusal::FILE_ANALYSIS_INVALID).into_app_error());
                }
                Ok(())
            })
        })
        .await
    }

    async fn record_partial(&self, id: String, size: i64) -> AppResult<()> {
        // Already on disk, even if this takes the pending total over quota.
        SqlRuntime::execute_write(
            &self.datastore,
            "catalog_file_partial",
            "UPDATE ps_catalog_source_files SET size_bytes = {}
             WHERE id = {} AND pending = 1 AND size_bytes = 0",
            vec![SqlArg::I64(size), SqlArg::Text(id)],
        )
        .await?;
        Ok(())
    }

    async fn claim_discard(&self, now: DateTime<Utc>) -> AppResult<Vec<(FileIdentity, bool)>> {
        // Idle passes never take a writer. Recheck inside the claim in case
        // confirmation won. A crashed or failed unlink becomes due again.
        let ids = SqlRuntime::fetch_all(
            self.datastore.read_exec(),
            "SELECT id, retry_seconds FROM ps_catalog_source_files WHERE active_account_id IS NULL
             AND discard_at <= {} ORDER BY discard_at, id LIMIT 64",
            &[time_arg(self.postgres(), now)],
        )
        .await?;
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        // The last delay is stored so the spacing survives a restart.
        let pg = self.postgres();
        let mut args = Vec::new();
        let mut cases = String::new();
        for row in &ids {
            let delay = discard_delay(row.i64("retry_seconds")?);
            cases.push_str(" WHEN {} THEN {}");
            args.push(SqlArg::Text(row.text("id")?));
            args.push(time_arg(pg, now + Duration::seconds(delay)));
        }
        args.push(time_arg(pg, now));
        for row in &ids {
            args.push(SqlArg::Text(row.text("id")?));
        }
        let sql = format!(
            "UPDATE ps_catalog_source_files SET pending = 0,
                discard_at = CASE id {cases} ELSE discard_at END,
                retry_seconds = CASE WHEN retry_seconds = 0 THEN 120
                                     WHEN retry_seconds >= 43200 THEN 86400
                                     ELSE retry_seconds * 2 END
             WHERE active_account_id IS NULL AND discard_at <= {{}} AND id IN ({})
             RETURNING id, account_id, retry_seconds",
            binds(ids.len())
        );
        SqlRuntime::run_in_transaction(&self.datastore, "claim_catalog_files", move |tx| {
            let args = args.clone();
            let sql = sql.clone();
            Box::pin(async move {
                SqlRuntime::fetch_all(SqlExec::Tx(tx), &sql, &args)
                    .await?
                    .iter()
                    .map(|row| {
                        let file = FileIdentity {
                            id: row.text("id")?,
                            account_id: row.text("account_id")?,
                        };
                        Ok((file, row.i64("retry_seconds")? == 120))
                    })
                    .collect()
            })
        })
        .await
    }

    async fn forget(&self, ids: Vec<String>) -> AppResult<()> {
        SqlRuntime::run_in_transaction(&self.datastore, "forget_catalog_files", move |tx| {
            let ids = ids.clone();
            Box::pin(async move {
                let sql = format!(
                    "DELETE FROM ps_catalog_source_files
                    WHERE active_account_id IS NULL AND pending = 0 AND id IN ({})",
                    binds(ids.len())
                );
                SqlRuntime::execute(
                    SqlExec::Tx(tx),
                    &sql,
                    &ids.into_iter().map(SqlArg::Text).collect::<Vec<_>>(),
                )
                .await?;
                Ok(())
            })
        })
        .await
    }

    async fn known_ids(&self, ids: Vec<String>) -> AppResult<std::collections::HashSet<String>> {
        let sql = format!(
            "SELECT id FROM ps_catalog_source_files WHERE id IN ({})",
            binds(ids.len())
        );
        let args = ids.into_iter().map(SqlArg::Text).collect::<Vec<_>>();
        SqlRuntime::fetch_all(self.datastore.read_exec(), &sql, &args)
            .await?
            .iter()
            .map(|row| row.text("id"))
            .collect()
    }
}

/// Called under the source lock after the account rows exist. Multiple
/// accounts in a creation share the same two statements.
pub(super) async fn activate(
    tx: &mut SqlTx<'_>,
    accounts: &[CatalogSourceAccount],
    now: DateTime<Utc>,
) -> AppResult<bool> {
    let files = accounts
        .iter()
        .filter_map(|account| {
            let file = account.url.as_ref()?.file()?;
            file.activation.as_ref().map(|_| (account, file))
        })
        .collect::<Vec<_>>();
    if files.is_empty() {
        return Ok(false);
    }
    let pg = is_postgres_tx(tx);
    let sql = format!(
        "UPDATE ps_catalog_source_files SET active_account_id = NULL,
        discard_at = {{}} WHERE active_account_id IN ({})",
        binds(files.len())
    );
    let mut args = vec![time_arg(pg, now)];
    args.extend(
        files
            .iter()
            .map(|(account, _)| SqlArg::Text(account.id.clone())),
    );
    SqlRuntime::execute(SqlExec::Tx(tx), &sql, &args).await?;

    let mut args = vec![time_arg(pg, now), time_arg(pg, now)];
    for (account, file) in &files {
        args.push(SqlArg::Text(file.identity.id.clone()));
        args.push(SqlArg::Text(account.id.clone()));
    }
    let pairs = vec!["(id = {} AND account_id = {})"; files.len()].join(" OR ");
    let sql = format!(
        "UPDATE ps_catalog_source_files SET active_account_id = account_id,
        pending = 0, discard_at = {{}}
        WHERE pending = 1 AND size_bytes > 0 AND discard_at > {{}} AND ({pairs})"
    );
    if SqlRuntime::execute(SqlExec::Tx(tx), &sql, &args).await? != files.len() as u64 {
        return Err(CatalogRefusal::new(refusal::FILE_ANALYSIS_INVALID).into_app_error());
    }
    Ok(true)
}
