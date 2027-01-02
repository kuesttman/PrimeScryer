//! Dual-dialect storage of `ps_drive_accounts` and `ps_drive_roots`. Both
//! tables are bounded by the application's limits, so their lists are read
//! whole. Errors never carry a column value.
//!
//! Every write takes one lock first: the writer gate on SQLite, a
//! transaction-scoped advisory lock on PostgreSQL. What a write reads is
//! therefore what it changes.

use async_trait::async_trait;
use chrono::{DateTime, SecondsFormat, Utc};
use scryer_application::drive_connections::domain::{MAX_ACCOUNTS, MAX_ROOTS};
use scryer_application::drive_connections::ports::{
    AccountWrite, DriveRepository, KeyReplacement, NewDriveAccount, WriteAccessChange,
};
use scryer_application::drive_connections::{
    DriveAccount, DriveAccountKind, DriveRoot, DriveWriteAccess, DriveWriteGrant, SealedSecret,
    refusal, write_access_event,
};
use scryer_application::intake::archive_scope::DiscardPath;
use scryer_application::{AppError, AppResult};
use scryer_domain::DomainEvent;

use crate::queries::sql_runtime::{SqlArg, SqlExec, SqlRow, SqlRuntime, SqlTx, StoreDatastore};
use crate::workflow::stores::append_domain_event_tx;

/// Without the credential.
const ACCOUNT_COLUMNS: &str =
    "a.id, a.kind, a.email, a.project_id, a.key_id, a.credential_revision,
    a.is_primary, a.last_tested_at, a.last_test_reason, a.created_at, a.updated_at,
    COALESCE(w.revision, 0) AS write_revision, w.credential_revision AS grant_credential_revision,
    w.enabled_by, w.enabled_at";

const ACCOUNTS_WITH_WRITE_ACCESS: &str = "ps_drive_accounts AS a
    LEFT JOIN ps_drive_write_access AS w ON w.account_id = a.id";

/// Arbitrary key of the lock that serializes every Drive connection write.
const DRIVE_LOCK_KEY: i64 = 0x6472_6976_6563_6f6e;

#[derive(Clone)]
pub struct DriveConnectionStore {
    datastore: StoreDatastore,
}

impl DriveConnectionStore {
    pub fn new(datastore: StoreDatastore) -> Self {
        Self { datastore }
    }

    /// One account and its sealed credential.
    async fn account_with_secret(
        &self,
        filter: &str,
        args: &[SqlArg],
    ) -> AppResult<Option<(DriveAccount, SealedSecret)>> {
        let sql = format!(
            "SELECT {ACCOUNT_COLUMNS}, secret_encrypted FROM {ACCOUNTS_WITH_WRITE_ACCESS} {filter} LIMIT 1"
        );
        SqlRuntime::fetch_optional(self.datastore.read_exec(), &sql, args)
            .await?
            .map(|row| {
                let secret = SealedSecret::new(row.text("secret_encrypted")?);
                Ok((account_from_row(&row)?, secret))
            })
            .transpose()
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

fn account_from_row(row: &SqlRow) -> AppResult<DriveAccount> {
    let kind = DriveAccountKind::parse(&row.text("kind")?)
        .ok_or_else(|| AppError::Repository("drive connections: unknown kind".to_owned()))?;
    let grant = row
        .opt_i64("grant_credential_revision")?
        .map(|credential_revision| -> AppResult<DriveWriteGrant> {
            Ok(DriveWriteGrant {
                credential_revision,
                enabled_by: row.text("enabled_by")?,
                enabled_at: row.timestamp("enabled_at")?,
            })
        })
        .transpose()?;
    Ok(DriveAccount {
        id: row.text("id")?,
        kind,
        email: row.text("email")?,
        project_id: row.opt_text("project_id")?,
        key_id: row.text("key_id")?,
        credential_revision: row.i64("credential_revision")?,
        write_access: DriveWriteAccess {
            revision: row.i64("write_revision")?,
            grant,
        },
        is_primary: row.i64("is_primary")? != 0,
        last_tested_at: row.opt_timestamp("last_tested_at")?,
        last_test_reason: row.opt_text("last_test_reason")?,
        created_at: row.timestamp("created_at")?,
        updated_at: row.timestamp("updated_at")?,
    })
}

/// Held until the transaction ends.
pub(super) async fn lock(tx: &mut SqlTx<'_>) -> AppResult<()> {
    if is_postgres_tx(tx) {
        SqlRuntime::execute(
            SqlExec::Tx(tx),
            "SELECT pg_advisory_xact_lock({})",
            &[SqlArg::I64(DRIVE_LOCK_KEY)],
        )
        .await?;
    }
    Ok(())
}

/// The primary account and its revision.
async fn primary_in_tx(tx: &mut SqlTx<'_>) -> AppResult<Option<(String, i64)>> {
    SqlRuntime::fetch_optional(
        SqlExec::Tx(tx),
        "SELECT id, credential_revision FROM ps_drive_accounts WHERE is_primary = 1",
        &[],
    )
    .await?
    .map(|row| Ok((row.text("id")?, row.i64("credential_revision")?)))
    .transpose()
}

/// The chosen folders, as (drive, folder).
async fn roots_in_tx(tx: &mut SqlTx<'_>) -> AppResult<Vec<(String, String)>> {
    SqlRuntime::fetch_all(
        SqlExec::Tx(tx),
        "SELECT drive_id, folder_id FROM ps_drive_roots",
        &[],
    )
    .await?
    .iter()
    .map(|row| Ok((row.text("drive_id")?, row.text("folder_id")?)))
    .collect()
}

async fn all_checked(tx: &mut SqlTx<'_>, checked: &[DriveRoot]) -> AppResult<bool> {
    Ok(roots_in_tx(tx).await?.iter().all(|(drive, folder)| {
        checked
            .iter()
            .any(|root| &root.drive_id == drive && &root.folder_id == folder)
    }))
}

async fn revision_of(tx: &mut SqlTx<'_>, id: &str) -> AppResult<Option<i64>> {
    SqlRuntime::fetch_optional(
        SqlExec::Tx(tx),
        "SELECT credential_revision FROM ps_drive_accounts WHERE id = {}",
        &[SqlArg::Text(id.to_owned())],
    )
    .await?
    .map(|row| row.i64("credential_revision"))
    .transpose()
}

async fn has_current_write_grant(tx: &mut SqlTx<'_>, id: &str) -> AppResult<bool> {
    let row = SqlRuntime::fetch_optional(
        SqlExec::Tx(tx),
        "SELECT EXISTS(
            SELECT 1 FROM ps_drive_write_access AS w
             JOIN ps_drive_accounts AS a ON a.id = w.account_id
             WHERE w.account_id = {} AND w.credential_revision = a.credential_revision
         ) AS granted",
        &[SqlArg::Text(id.to_owned())],
    )
    .await?;
    row.map_or(Ok(false), |row| row.bool("granted"))
}

/// One insert of every account that is new and fits. Repeated keys are set
/// apart before the limit, so they take no room.
async fn insert_in_tx(
    tx: &mut SqlTx<'_>,
    accounts: &[NewDriveAccount],
) -> AppResult<Vec<AccountWrite>> {
    lock(tx).await?;
    let postgres = is_postgres_tx(tx);
    let stored = SqlRuntime::fetch_all(
        SqlExec::Tx(tx),
        "SELECT kind, email, key_id, sort_order, is_primary FROM ps_drive_accounts",
        &[],
    )
    .await?;
    let mut identities = std::collections::HashSet::new();
    let (mut held, mut next_order, mut has_primary) = (stored.len(), 0, false);
    for row in &stored {
        identities.insert((row.text("kind")?, row.text("email")?, row.text("key_id")?));
        next_order = next_order.max(row.i64("sort_order")? + 1);
        has_primary |= row.i64("is_primary")? != 0;
    }
    let mut outcomes = Vec::with_capacity(accounts.len());
    let mut args = Vec::with_capacity(accounts.len() * 13);
    let mut rows = Vec::with_capacity(accounts.len());
    for new in accounts {
        let account = &new.account;
        let identity = (
            account.kind.as_str().to_owned(),
            account.email.clone(),
            account.key_id.clone(),
        );
        if identities.contains(&identity) {
            outcomes.push(AccountWrite::Duplicate);
            continue;
        }
        if held >= MAX_ACCOUNTS {
            outcomes.push(AccountWrite::LimitReached);
            continue;
        }
        identities.insert(identity);
        rows.push("({}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {})");
        args.extend([
            SqlArg::Text(account.id.clone()),
            SqlArg::Text(account.kind.as_str().to_owned()),
            SqlArg::Text(account.email.clone()),
            SqlArg::OptText(account.project_id.clone()),
            SqlArg::Text(account.key_id.clone()),
            SqlArg::Text(new.secret.stored().to_owned()),
            SqlArg::I64(account.credential_revision),
            SqlArg::I64(next_order),
            SqlArg::I64(i64::from(!has_primary)),
            SqlArg::OptText(new.created_by_user_id.clone()),
            time_arg(postgres, account.created_at),
            time_arg(postgres, account.updated_at),
        ]);
        has_primary = true;
        next_order += 1;
        held += 1;
        outcomes.push(AccountWrite::Done);
    }
    if !rows.is_empty() {
        let sql = format!(
            "INSERT INTO ps_drive_accounts (id, kind, email, project_id, key_id,
                secret_encrypted, credential_revision, sort_order, is_primary,
                created_by_user_id, created_at, updated_at)
             VALUES {}",
            rows.join(", ")
        );
        tx.execute(&sql, &args).await?;
    }
    Ok(outcomes)
}

async fn invalidate_execution_reviews(tx: &mut SqlTx<'_>, account: &str) -> AppResult<()> {
    tx.execute(
        "UPDATE ps_intake_exec_reviews SET state = 'STALE', reason_code = {}
         WHERE account_id = {} AND state IN ('BUILDING', 'READY')",
        &[
            SqlArg::Text(scryer_application::intake::refusal::EXEC_REVIEW_STALE.into()),
            SqlArg::Text(account.into()),
        ],
    )
    .await?;
    Ok(())
}

async fn replace_in_tx(
    tx: &mut SqlTx<'_>,
    new: &KeyReplacement,
) -> AppResult<(AccountWrite, Option<DomainEvent>)> {
    lock(tx).await?;
    let Some(revision) = revision_of(tx, &new.account_id).await? else {
        return Ok((AccountWrite::NotFound, None));
    };
    if let Some(change) = &new.write_access
        && change.expected_revision != write_revision(tx, &new.account_id).await?
    {
        return Ok((AccountWrite::WriteRevisionChanged, None));
    }
    let primary = primary_in_tx(tx).await?;
    let is_primary = primary.is_some_and(|(id, _)| id == new.account_id);
    if revision != new.expected_revision
        || (is_primary && !all_checked(tx, &new.checked_roots).await?)
    {
        return Ok((AccountWrite::Changed, None));
    }
    let held = SqlRuntime::fetch_optional(
        SqlExec::Tx(tx),
        "SELECT other.id FROM ps_drive_accounts AS mine
         JOIN ps_drive_accounts AS other
           ON other.kind = mine.kind
         WHERE mine.id = {} AND other.email = {} AND other.key_id = {} AND other.id <> mine.id",
        &[
            SqlArg::Text(new.account_id.clone()),
            SqlArg::Text(new.email.clone()),
            SqlArg::Text(new.key_id.clone()),
        ],
    )
    .await?;
    if held.is_some() {
        return Ok((AccountWrite::Duplicate, None));
    }
    let disables_write =
        new.write_access.is_none() && has_current_write_grant(tx, &new.account_id).await?;
    let at = time_arg(is_postgres_tx(tx), new.at);
    tx.execute(
        "UPDATE ps_drive_accounts SET email = {}, key_id = {}, project_id = {},
            secret_encrypted = {}, credential_revision = {}, last_tested_at = NULL,
            last_test_reason = NULL, updated_at = {}
         WHERE id = {}",
        &[
            SqlArg::Text(new.email.clone()),
            SqlArg::Text(new.key_id.clone()),
            SqlArg::OptText(new.project_id.clone()),
            SqlArg::Text(new.secret.stored().to_owned()),
            SqlArg::I64(revision + 1),
            at,
            SqlArg::Text(new.account_id.clone()),
        ],
    )
    .await?;
    invalidate_execution_reviews(tx, &new.account_id).await?;
    let mut event =
        save_write_access(tx, &new.account_id, revision + 1, new.write_access.as_ref()).await?;
    if disables_write {
        event = Some(
            append_domain_event_tx(
                tx,
                write_access_event(&new.actor_id, &new.account_id, false, new.at),
            )
            .await?,
        );
    }
    Ok((AccountWrite::Done, event))
}

async fn write_revision(tx: &mut SqlTx<'_>, id: &str) -> AppResult<i64> {
    let row = SqlRuntime::fetch_optional(
        SqlExec::Tx(tx),
        "SELECT revision FROM ps_drive_write_access WHERE account_id = {}",
        &[SqlArg::Text(id.to_owned())],
    )
    .await?;
    row.map_or(Ok(0), |row| row.i64("revision"))
}

/// A rotation increments the approval revision even if the account was
/// already read-only. A request based on the old credential must conflict.
async fn save_write_access(
    tx: &mut SqlTx<'_>,
    id: &str,
    credential_revision: i64,
    change: Option<&WriteAccessChange>,
) -> AppResult<Option<DomainEvent>> {
    let grant = change.filter(|change| change.enabled);
    let enabled_at = match (is_postgres_tx(tx), grant) {
        (true, grant) => SqlArg::OptTimestamp(grant.map(|change| change.event.occurred_at)),
        (false, grant) => SqlArg::OptText(grant.map(|change| {
            change
                .event
                .occurred_at
                .to_rfc3339_opts(SecondsFormat::Millis, true)
        })),
    };
    tx.execute(
        "INSERT INTO ps_drive_write_access (account_id, revision, credential_revision, enabled_by, enabled_at)
         VALUES ({}, 1, {}, {}, {})
         ON CONFLICT (account_id) DO UPDATE SET revision = ps_drive_write_access.revision + 1,
           credential_revision = excluded.credential_revision, enabled_by = excluded.enabled_by,
           enabled_at = excluded.enabled_at",
        &[
            SqlArg::Text(id.to_owned()),
            SqlArg::OptI64(grant.map(|_| credential_revision)),
            SqlArg::OptText(grant.map(|change| change.actor_id.clone())),
            enabled_at,
        ],
    )
    .await?;
    match change {
        Some(change) => append_domain_event_tx(tx, change.event.clone())
            .await
            .map(Some),
        None => Ok(None),
    }
}

async fn set_write_access_in_tx(
    tx: &mut SqlTx<'_>,
    id: &str,
    change: &WriteAccessChange,
) -> AppResult<(AccountWrite, Option<DomainEvent>)> {
    lock(tx).await?;
    let account = SqlRuntime::fetch_optional(
        SqlExec::Tx(tx),
        "SELECT kind, credential_revision FROM ps_drive_accounts WHERE id = {}",
        &[SqlArg::Text(id.to_owned())],
    )
    .await?;
    let Some(account) = account else {
        return Ok((AccountWrite::NotFound, None));
    };
    if change.expected_revision != write_revision(tx, id).await? {
        return Ok((AccountWrite::WriteRevisionChanged, None));
    }
    if change.enabled && account.text("kind")? == DriveAccountKind::OauthUser.as_str() {
        return Ok((AccountWrite::WriteConsentRequired, None));
    }
    let event =
        save_write_access(tx, id, account.i64("credential_revision")?, Some(change)).await?;
    Ok((AccountWrite::Done, event))
}

#[async_trait]
impl DriveRepository for DriveConnectionStore {
    async fn list_accounts(&self) -> AppResult<Vec<DriveAccount>> {
        let sql = format!(
            "SELECT {ACCOUNT_COLUMNS} FROM {ACCOUNTS_WITH_WRITE_ACCESS}
             ORDER BY a.sort_order, a.id LIMIT {MAX_ACCOUNTS}"
        );
        SqlRuntime::fetch_all(self.datastore.read_exec(), &sql, &[])
            .await?
            .iter()
            .map(account_from_row)
            .collect()
    }

    async fn account_secret(&self, id: &str) -> AppResult<Option<(DriveAccount, SealedSecret)>> {
        self.account_with_secret("WHERE a.id = {}", &[SqlArg::Text(id.to_owned())])
            .await
    }

    async fn primary_secret(&self) -> AppResult<Option<(DriveAccount, SealedSecret)>> {
        self.account_with_secret("WHERE a.is_primary = 1", &[])
            .await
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
        replacement: KeyReplacement,
    ) -> AppResult<(AccountWrite, Option<DomainEvent>)> {
        SqlRuntime::run_in_transaction(&self.datastore, "replace_drive_key", move |tx| {
            let replacement = replacement.clone();
            Box::pin(async move { replace_in_tx(tx, &replacement).await })
        })
        .await
    }

    async fn set_write_access(
        &self,
        id: &str,
        change: WriteAccessChange,
    ) -> AppResult<(AccountWrite, Option<DomainEvent>)> {
        let id = id.to_owned();
        SqlRuntime::run_in_transaction(&self.datastore, "set_drive_write_access", move |tx| {
            let id = id.clone();
            let change = change.clone();
            Box::pin(async move { set_write_access_in_tx(tx, &id, &change).await })
        })
        .await
    }

    async fn set_primary(
        &self,
        id: &str,
        expected_revision: i64,
        checked_roots: Vec<DriveRoot>,
        now: DateTime<Utc>,
    ) -> AppResult<AccountWrite> {
        let id = id.to_owned();
        SqlRuntime::run_in_transaction(&self.datastore, "set_primary_drive_account", move |tx| {
            let (id, checked_roots) = (id.clone(), checked_roots.clone());
            Box::pin(async move {
                lock(tx).await?;
                let Some(revision) = revision_of(tx, &id).await? else {
                    return Ok(AccountWrite::NotFound);
                };
                let previous = primary_in_tx(tx).await?;
                if previous.as_ref().is_some_and(|(held, _)| held == &id) {
                    return Ok(AccountWrite::Done);
                }
                if revision != expected_revision || !all_checked(tx, &checked_roots).await? {
                    return Ok(AccountWrite::Changed);
                }
                if let Some((previous, _)) = previous {
                    invalidate_execution_reviews(tx, &previous).await?;
                }
                // Cleared first: only one row may hold the mark.
                tx.execute(
                    "UPDATE ps_drive_accounts SET is_primary = 0 WHERE is_primary = 1",
                    &[],
                )
                .await?;
                let at = time_arg(is_postgres_tx(tx), now);
                let marked = tx
                    .execute(
                        "UPDATE ps_drive_accounts SET is_primary = 1, updated_at = {}
                         WHERE id = {}",
                        &[at, SqlArg::Text(id)],
                    )
                    .await?;
                if marked == 0 {
                    // An error, so that clearing the old mark is rolled back.
                    return Err(refusal::refused(refusal::ACCOUNT_NOT_FOUND));
                }
                tx.execute(
                    "UPDATE ps_drive_roots SET archive_scope_id = {}",
                    &[SqlArg::Text(uuid::Uuid::new_v4().to_string())],
                )
                .await?;
                Ok(AccountWrite::Done)
            })
        })
        .await
    }

    async fn remove_account(
        &self,
        id: &str,
        actor_id: &str,
        now: DateTime<Utc>,
    ) -> AppResult<(AccountWrite, Option<DomainEvent>)> {
        let id = id.to_owned();
        let actor_id = actor_id.to_owned();
        SqlRuntime::run_in_transaction(&self.datastore, "remove_drive_account", move |tx| {
            let (id, actor_id) = (id.clone(), actor_id.clone());
            Box::pin(async move {
                lock(tx).await?;
                if primary_in_tx(tx).await?.is_some_and(|(held, _)| held == id)
                    && !roots_in_tx(tx).await?.is_empty()
                {
                    return Ok((AccountWrite::InUse, None));
                }
                let disables_write = has_current_write_grant(tx, &id).await?;
                let removed = tx
                    .execute(
                        "DELETE FROM ps_drive_accounts WHERE id = {}",
                        &[SqlArg::Text(id.clone())],
                    )
                    .await?;
                if removed == 0 {
                    return Ok((AccountWrite::NotFound, None));
                }
                invalidate_execution_reviews(tx, &id).await?;
                tx.execute(
                    "UPDATE ps_drive_accounts SET is_primary = 1
                     WHERE id = (SELECT id FROM ps_drive_accounts ORDER BY sort_order, id LIMIT 1)
                     AND NOT EXISTS (SELECT 1 FROM ps_drive_accounts WHERE is_primary = 1)",
                    &[],
                )
                .await?;
                let event = if disables_write {
                    Some(
                        append_domain_event_tx(tx, write_access_event(&actor_id, &id, false, now))
                            .await?,
                    )
                } else {
                    None
                };
                Ok((AccountWrite::Done, event))
            })
        })
        .await
    }

    async fn record_test(
        &self,
        id: &str,
        revision: i64,
        at: DateTime<Utc>,
        reason: Option<&str>,
    ) -> AppResult<AccountWrite> {
        let id = id.to_owned();
        let reason = reason.map(str::to_owned);
        SqlRuntime::run_in_transaction(&self.datastore, "record_drive_test", move |tx| {
            let (id, reason) = (id.clone(), reason.clone());
            Box::pin(async move {
                lock(tx).await?;
                let Some(held) = revision_of(tx, &id).await? else {
                    return Ok(AccountWrite::NotFound);
                };
                if held != revision {
                    return Ok(AccountWrite::Changed);
                }
                if reason.as_deref() == Some(refusal::OAUTH_REVOKED) {
                    invalidate_execution_reviews(tx, &id).await?;
                }
                let at = time_arg(is_postgres_tx(tx), at);
                tx.execute(
                    "UPDATE ps_drive_accounts SET last_tested_at = {}, last_test_reason = {}
                     WHERE id = {}",
                    &[at, SqlArg::OptText(reason), SqlArg::Text(id)],
                )
                .await?;
                Ok(AccountWrite::Done)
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

    async fn discard_path(&self, drive_id: &str) -> AppResult<Option<String>> {
        SqlRuntime::fetch_optional(
            self.datastore.read_exec(),
            "SELECT discard_path FROM ps_drive_roots WHERE drive_id = {}",
            &[SqlArg::Text(drive_id.to_owned())],
        )
        .await?
        .map(|row| row.text("discard_path"))
        .transpose()
    }

    async fn save_root(
        &self,
        root: DriveRoot,
        checked_with: (&str, i64),
        now: DateTime<Utc>,
    ) -> AppResult<AccountWrite> {
        let checked_with = (checked_with.0.to_owned(), checked_with.1);
        SqlRuntime::run_in_transaction(&self.datastore, "save_drive_root", move |tx| {
            let (root, checked_with) = (root.clone(), checked_with.clone());
            Box::pin(async move {
                lock(tx).await?;
                if primary_in_tx(tx).await? != Some(checked_with) {
                    return Ok(AccountWrite::Changed);
                }
                let roots = roots_in_tx(tx).await?;
                if roots.len() >= MAX_ROOTS
                    && !roots.iter().any(|(drive, _)| *drive == root.drive_id)
                {
                    return Ok(AccountWrite::LimitReached);
                }
                let postgres = is_postgres_tx(tx);
                tx.execute(
                    "INSERT INTO ps_drive_roots (drive_id, drive_name, folder_id, folder_name,
                        created_at, updated_at, archive_scope_id)
                     VALUES ({}, {}, {}, {}, {}, {}, {})
                     ON CONFLICT (drive_id) DO UPDATE SET drive_name = excluded.drive_name,
                        folder_id = excluded.folder_id, folder_name = excluded.folder_name,
                        updated_at = excluded.updated_at,
                        archive_scope_id = CASE WHEN ps_drive_roots.folder_id = excluded.folder_id
                            THEN ps_drive_roots.archive_scope_id ELSE excluded.archive_scope_id END",
                    &[
                        SqlArg::Text(root.drive_id),
                        SqlArg::Text(root.drive_name),
                        SqlArg::Text(root.folder_id),
                        SqlArg::Text(root.folder_name),
                        time_arg(postgres, now),
                        time_arg(postgres, now),
                        SqlArg::Text(uuid::Uuid::new_v4().to_string()),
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
                lock(tx).await?;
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

    async fn list_discard_paths(&self) -> AppResult<Vec<(String, DiscardPath)>> {
        let sql = format!(
            "SELECT drive_id, discard_path, discard_path_version FROM ps_drive_roots
             ORDER BY drive_id LIMIT {MAX_ROOTS}"
        );
        SqlRuntime::fetch_all(self.datastore.read_exec(), &sql, &[])
            .await?
            .iter()
            .map(|row| {
                Ok((
                    row.text("drive_id")?,
                    DiscardPath {
                        path: row.text("discard_path")?,
                        version: row.i64("discard_path_version")?,
                    },
                ))
            })
            .collect()
    }
}
