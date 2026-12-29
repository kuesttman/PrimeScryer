mod execution_review;
mod identification;

use std::collections::HashSet;

use async_trait::async_trait;
use chrono::{DateTime, SecondsFormat, Utc};
use scryer_application::intake::{
    CurrentInventoryBatch, FilterTarget, INVENTORY_LIMIT, INVENTORY_PAGE, InventoryBatch,
    InventoryDecision, InventoryFolder, InventoryFolderRecovery, InventoryItem, InventoryList,
    InventoryObservation, InventoryPage, InventoryProfile, InventoryRepository, InventorySnapshot,
    InventoryState, InventorySummary, InventoryWork, MAX_FOLDER_RESTARTS, PREVIEW_TTL,
    PROFILE_LIMIT, refusal,
};
use scryer_application::{AppError, AppResult};

use crate::queries::sql_runtime::{SqlArg, SqlExec, SqlRow, SqlRuntime, SqlTx, StoreDatastore};

const BATCH: &str = "id, state, revision, observed, summary, reason, expires_at";
const SCANNING: &str = "state = 'SCANNING'";
const PRUNE_LIMIT: i64 = 200;

pub struct IntakeStore {
    datastore: StoreDatastore,
}

impl IntakeStore {
    pub fn new(datastore: StoreDatastore) -> Self {
        Self { datastore }
    }

    fn time(&self, now: DateTime<Utc>) -> SqlArg {
        time(
            matches!(self.datastore, StoreDatastore::Postgres { .. }),
            now,
        )
    }
}

fn time(postgres: bool, now: DateTime<Utc>) -> SqlArg {
    if postgres {
        SqlArg::Timestamp(now)
    } else {
        text(now.to_rfc3339_opts(SecondsFormat::Millis, true))
    }
}

fn tx_time(tx: &SqlTx<'_>, now: DateTime<Utc>) -> SqlArg {
    time(matches!(tx, SqlTx::Postgres(_)), now)
}

fn text(value: impl Into<String>) -> SqlArg {
    SqlArg::Text(value.into())
}

fn refusal(code: &'static str) -> AppError {
    refusal::refused(code, None, None)
}

fn serialize(value: &impl serde::Serialize) -> AppResult<SqlArg> {
    serde_json::to_string(value)
        .map(text)
        .map_err(|_| AppError::Repository("could not encode intake data".into()))
}

fn deserialize<T: serde::de::DeserializeOwned>(row: &SqlRow, column: &str) -> AppResult<T> {
    serde_json::from_str(&row.text(column)?)
        .map_err(|_| AppError::Repository(format!("invalid intake {column}")))
}

fn batch(row: &SqlRow) -> AppResult<InventoryBatch> {
    Ok(InventoryBatch {
        id: row.text("id")?,
        state: InventoryState::parse(&row.text("state")?)?,
        revision: row.i64("revision")?,
        observed: row.i64("observed")?,
        summary: deserialize(row, "summary")?,
        reason: row.opt_text("reason")?,
        expires_at: row.timestamp("expires_at")?,
    })
}

fn profile(row: &SqlRow) -> AppResult<InventoryProfile> {
    Ok(InventoryProfile {
        id: row.text("id")?,
        name: row.text("name")?,
        source: deserialize(row, "source")?,
        rules: deserialize(row, "rules")?,
    })
}

/// SQLite holds its writer gate. PostgreSQL serializes the slot check, page
/// acceptance, lifecycle transitions and pruning with one transaction lock.
async fn lock(tx: &mut SqlTx<'_>) -> AppResult<()> {
    if matches!(tx, SqlTx::Postgres(_)) {
        SqlRuntime::execute(
            SqlExec::Tx(tx),
            "SELECT pg_advisory_xact_lock({})",
            &[SqlArg::I64(0x696e_7461_6b65)],
        )
        .await?;
    }
    Ok(())
}

async fn reserve_scan(tx: &mut SqlTx<'_>, now: DateTime<Utc>) -> AppResult<()> {
    let sql = format!("SELECT id, expires_at FROM ps_intake_batches WHERE {SCANNING} LIMIT 1");
    let Some(active) = SqlRuntime::fetch_optional(SqlExec::Tx(tx), &sql, &[]).await? else {
        return Ok(());
    };
    if active.timestamp("expires_at")? > now {
        return Err(refusal(refusal::INVENTORY_BUSY));
    }
    // Release an expired slot even if the housekeeper has not reached it yet.
    SqlRuntime::execute(
        SqlExec::Tx(tx),
        "UPDATE ps_intake_batches SET state = 'CANCELLED' WHERE id = {}",
        &[text(active.text("id")?)],
    )
    .await?;
    Ok(())
}

async fn owned_batch(
    exec: SqlExec<'_, '_>,
    owner: &str,
    id: &str,
    now: SqlArg,
    columns: &str,
) -> AppResult<SqlRow> {
    let sql = format!(
        "SELECT {columns} FROM ps_intake_batches WHERE id = {{}} AND owner_id = {{}} AND expires_at > {{}}"
    );
    SqlRuntime::fetch_optional(exec, &sql, &[text(id), text(owner), now])
        .await?
        .ok_or_else(|| refusal(refusal::BATCH_NOT_FOUND))
}

#[async_trait]
impl InventoryRepository for IntakeStore {
    async fn start(
        &self,
        owner: &str,
        request: &str,
        snapshot: InventorySnapshot,
        now: DateTime<Utc>,
    ) -> AppResult<InventoryBatch> {
        let args = [text(owner), text(request)];
        let id = uuid::Uuid::new_v4().to_string();
        SqlRuntime::run_in_transaction(&self.datastore, "start_intake", move |tx| {
            let (args, id, snapshot) = (args.clone(), id.clone(), snapshot.clone());
            Box::pin(async move {
                lock(tx).await?;
                let sql = format!(
                    "SELECT {BATCH}, snapshot FROM ps_intake_batches WHERE owner_id = {{}} AND request_id = {{}}"
                );
                if let Some(prior) = SqlRuntime::fetch_optional(SqlExec::Tx(tx), &sql, &args).await? {
                    if prior.timestamp("expires_at")? > now {
                        let prior_snapshot = deserialize::<InventorySnapshot>(&prior, "snapshot")?;
                        if !prior_snapshot.same_scan(&snapshot) {
                            return Err(refusal(refusal::REQUEST_REUSED));
                        }
                        return batch(&prior);
                    }
                    // An expired batch gives its request ID back; the
                    // housekeeper still removes its rows in bounded chunks.
                    // Request IDs cannot hold a control character, so no
                    // later request can meet the replacement.
                    let expired = prior.text("id")?;
                    SqlRuntime::execute(
                        SqlExec::Tx(tx),
                        "UPDATE ps_intake_batches SET request_id = {} WHERE id = {}",
                        &[text(format!("expired\n{expired}")), text(expired)],
                    )
                    .await?;
                }
                reserve_scan(tx, now).await?;
                let summary = InventorySummary {
                    rule_matches: vec![0; snapshot.rules.len()],
                    ..Default::default()
                };
                let expires_at = now + PREVIEW_TTL;
                let expires = tx_time(tx, expires_at);
                let created = tx_time(tx, now);
                let [owner, request] = args;
                SqlRuntime::execute(
                    SqlExec::Tx(tx),
                    "INSERT INTO ps_intake_batches
                     (id, owner_id, request_id, snapshot, state, revision, summary, observed, created_at, expires_at)
                     VALUES ({}, {}, {}, {}, 'SCANNING', 1, {}, 0, {}, {})",
                    &[text(&id), owner, request, serialize(&snapshot)?, serialize(&summary)?, created, expires],
                ).await?;
                SqlRuntime::execute(
                    SqlExec::Tx(tx),
                    "INSERT INTO ps_intake_folders (batch_id, folder_id, path, sequence)
                     VALUES ({}, {}, '', 0)",
                    &[text(&id), text(snapshot.source.folder_id)],
                ).await?;
                Ok(InventoryBatch {
                    id, state: InventoryState::Scanning, revision: 1, observed: 0, summary,
                    reason: None, expires_at,
                })
            })
        }).await
    }

    async fn batch(&self, owner: &str, id: &str, now: DateTime<Utc>) -> AppResult<InventoryBatch> {
        batch(&owned_batch(self.datastore.read_exec(), owner, id, self.time(now), BATCH).await?)
    }

    async fn current(
        &self,
        owner: &str,
        now: DateTime<Utc>,
    ) -> AppResult<Option<CurrentInventoryBatch>> {
        let sql = format!(
            "SELECT {BATCH}, snapshot FROM ps_intake_batches
             WHERE owner_id = {{}} AND expires_at > {{}}
             ORDER BY created_at DESC, id DESC LIMIT 1"
        );
        SqlRuntime::fetch_optional(
            self.datastore.read_exec(),
            &sql,
            &[text(owner), self.time(now)],
        )
        .await?
        .map(|row| {
            let snapshot: InventorySnapshot = deserialize(&row, "snapshot")?;
            Ok(CurrentInventoryBatch {
                batch: batch(&row)?,
                source: snapshot.source,
                rules: snapshot.rules,
            })
        })
        .transpose()
    }

    async fn change(
        &self,
        owner: &str,
        id: &str,
        state: InventoryState,
        now: DateTime<Utc>,
    ) -> AppResult<InventoryBatch> {
        let (owner, id) = (owner.to_owned(), id.to_owned());
        SqlRuntime::run_in_transaction(&self.datastore, "change_intake", move |tx| {
            let (owner, id) = (owner.clone(), id.clone());
            Box::pin(async move {
                lock(tx).await?;
                let at = tx_time(tx, now);
                let mut batch = batch(&owned_batch(SqlExec::Tx(tx), &owner, &id, at, BATCH).await?)?;
                if batch.state == state {
                    return Ok(batch);
                }
                if !batch.state.can_change_to(state) {
                    return Err(refusal(refusal::BATCH_STATE));
                }
                if state == InventoryState::Scanning {
                    reserve_scan(tx, now).await?;
                }
                batch.state = state;
                batch.revision += 1;
                batch.reason = None;
                batch.expires_at = now + PREVIEW_TTL;
                let expires = tx_time(tx, batch.expires_at);
                SqlRuntime::execute(
                    SqlExec::Tx(tx),
                    "UPDATE ps_intake_batches SET state = {}, revision = {}, reason = NULL, expires_at = {}
                     WHERE id = {}",
                    &[text(state.as_str()), SqlArg::I64(batch.revision), expires, text(&id)],
                ).await?;
                Ok(batch)
            })
        }).await
    }

    async fn work(&self, now: DateTime<Utc>) -> AppResult<Option<InventoryWork>> {
        let sql = format!(
            "SELECT id, revision, snapshot FROM ps_intake_batches
             WHERE {SCANNING} AND expires_at > {{}} LIMIT 1"
        );
        SqlRuntime::fetch_optional(self.datastore.read_exec(), &sql, &[self.time(now)])
            .await?
            .map(|row| {
                Ok(InventoryWork {
                    id: row.text("id")?,
                    revision: row.i64("revision")?,
                    snapshot: deserialize(&row, "snapshot")?,
                })
            })
            .transpose()
    }

    async fn next_folder(
        &self,
        work: &InventoryWork,
        now: DateTime<Utc>,
    ) -> AppResult<Option<InventoryFolder>> {
        let sql = format!(
            "SELECT f.folder_id, f.path, f.token, f.restarts, b.observed
             FROM ps_intake_batches b JOIN ps_intake_folders f ON f.batch_id = b.id
             WHERE b.id = {{}} AND {SCANNING} AND b.revision = {{}} AND b.expires_at > {{}}
             ORDER BY f.sequence LIMIT 1"
        );
        let args = [text(&work.id), SqlArg::I64(work.revision), self.time(now)];
        SqlRuntime::fetch_optional(self.datastore.read_exec(), &sql, &args)
            .await?
            .map(|row| {
                let remaining = INVENTORY_LIMIT - row.i64("observed")?;
                let page_size = remaining.clamp(1, i64::from(INVENTORY_PAGE)) as u32;
                Ok(InventoryFolder {
                    id: row.text("folder_id")?,
                    path: row.text("path")?,
                    token: row.opt_text("token")?,
                    page_size,
                    restarts: row.i64("restarts")?,
                })
            })
            .transpose()
    }

    async fn accept(
        &self,
        work: &InventoryWork,
        folder: &InventoryFolder,
        page: InventoryPage,
        now: DateTime<Utc>,
    ) -> AppResult<()> {
        let (id, revision, folder) = (work.id.clone(), work.revision, folder.clone());
        SqlRuntime::run_in_transaction(&self.datastore, "accept_intake_page", move |tx| {
            let (id, folder, page) = (id.clone(), folder.clone(), page.clone());
            Box::pin(async move {
                lock(tx).await?;
                accept(tx, &id, revision, &folder, page, now).await
            })
        })
        .await
    }

    async fn recover_folder(
        &self,
        work: &InventoryWork,
        folder: &InventoryFolder,
        recovery: InventoryFolderRecovery,
        now: DateTime<Utc>,
    ) -> AppResult<()> {
        let (id, revision, folder) = (work.id.clone(), work.revision, folder.clone());
        SqlRuntime::run_in_transaction(&self.datastore, "recover_intake_folder", move |tx| {
            let (id, folder) = (id.clone(), folder.clone());
            Box::pin(async move {
                lock(tx).await?;
                let Some(row) = accepting_folder(tx, &id, revision, &folder, now).await? else {
                    return Ok(());
                };
                let args = [text(&id), text(&folder.id)];
                match recovery {
                    InventoryFolderRecovery::Restart => {
                        if folder.restarts >= MAX_FOLDER_RESTARTS || folder.token.is_none() {
                            return Ok(());
                        }
                        SqlRuntime::execute(
                            SqlExec::Tx(tx),
                            "UPDATE ps_intake_folders SET token = NULL, restarts = restarts + 1
                             WHERE batch_id = {} AND folder_id = {}",
                            &args,
                        ).await?;
                    }
                    InventoryFolderRecovery::Unusable(reason) => {
                        let changed = SqlRuntime::execute(
                            SqlExec::Tx(tx),
                            "UPDATE ps_intake_items SET decision = 'UNUSABLE', path = NULL, reason = {}
                             WHERE batch_id = {} AND drive_file_id = {} AND decision = 'INCLUDED'",
                            &[text(reason), args[0].clone(), args[1].clone()],
                        ).await?;
                        if changed != 1 {
                            return Err(AppError::Repository("queued intake directory is missing its item".into()));
                        }
                        SqlRuntime::execute(
                            SqlExec::Tx(tx),
                            "DELETE FROM ps_intake_folders WHERE batch_id = {} AND folder_id = {}",
                            &args,
                        ).await?;
                        let mut summary: InventorySummary = deserialize(&row, "summary")?;
                        summary.unusable += 1;
                        let expires = tx_time(tx, now + PREVIEW_TTL);
                        SqlRuntime::execute(
                            SqlExec::Tx(tx),
                            "UPDATE ps_intake_batches SET summary = {}, expires_at = {} WHERE id = {}",
                            &[serialize(&summary)?, expires, text(id)],
                        ).await?;
                    }
                }
                Ok(())
            })
        }).await
    }

    async fn finish(
        &self,
        work: &InventoryWork,
        state: InventoryState,
        reason: Option<&str>,
        now: DateTime<Utc>,
    ) -> AppResult<()> {
        let (id, revision) = (work.id.clone(), work.revision);
        let reason = reason.map(str::to_owned);
        SqlRuntime::run_in_transaction(&self.datastore, "finish_intake", move |tx| {
            let (id, reason) = (id.clone(), reason.clone());
            Box::pin(async move {
                lock(tx).await?;
                let at = tx_time(tx, now);
                let sql = format!(
                    "SELECT id FROM ps_intake_batches
                     WHERE id = {{}} AND {SCANNING} AND revision = {{}} AND expires_at > {{}}"
                );
                if SqlRuntime::fetch_optional(
                    SqlExec::Tx(tx), &sql, &[text(&id), SqlArg::I64(revision), at],
                ).await?.is_none() {
                    return Ok(());
                }
                let expires = tx_time(tx, now + PREVIEW_TTL);
                SqlRuntime::execute(
                    SqlExec::Tx(tx),
                    "UPDATE ps_intake_batches SET state = {}, reason = {}, expires_at = {}, revision = revision + 1
                     WHERE id = {}",
                    &[text(state.as_str()), SqlArg::OptText(reason), expires, text(id)],
                ).await?;
                Ok(())
            })
        }).await
    }

    async fn items(
        &self,
        owner: &str,
        id: &str,
        after: i64,
        first: u32,
        decision: Option<InventoryDecision>,
        now: DateTime<Utc>,
    ) -> AppResult<InventoryList<InventoryItem>> {
        owned_batch(self.datastore.read_exec(), owner, id, self.time(now), "id").await?;
        let mut args = vec![text(id), SqlArg::I64(after)];
        let mut sql = String::from(
            "SELECT sequence, decision, rule_index, path, target, size_bytes, drive_file_id, name_json, parent_path, reason
             FROM ps_intake_items WHERE batch_id = {} AND sequence > {}",
        );
        if let Some(decision) = decision {
            sql.push_str(" AND decision = {}");
            args.push(text(decision.as_str()));
        } else {
            sql.push_str(" AND decision IS NOT NULL");
        }
        sql.push_str(" ORDER BY sequence LIMIT {}");
        args.push(SqlArg::I64(i64::from(first) + 1));
        let rows = SqlRuntime::fetch_all(self.datastore.read_exec(), &sql, &args).await?;
        let mut items = rows
            .iter()
            .map(|row| {
                Ok(InventoryItem {
                    sequence: row.i64("sequence")?,
                    drive_file_id: row.text("drive_file_id")?,
                    name: row
                        .opt_text("name_json")?
                        .map(|name| {
                            serde_json::from_str(&name).map_err(|_| {
                                AppError::Repository("invalid intake item name".into())
                            })
                        })
                        .transpose()?,
                    parent_path: row.opt_text("parent_path")?,
                    reason: row.opt_text("reason")?,
                    decision: InventoryDecision::parse(&row.text("decision")?)?,
                    rule_index: row.opt_i64("rule_index")?,
                    path: row.opt_text("path")?,
                    target: match row.opt_text("target")?.as_deref() {
                        Some("FILE") => Some(FilterTarget::File),
                        Some("DIRECTORY") => Some(FilterTarget::Directory),
                        None => None,
                        _ => return Err(AppError::Repository("invalid intake item target".into())),
                    },
                    size_bytes: row.opt_i64("size_bytes")?,
                })
            })
            .collect::<AppResult<Vec<_>>>()?;
        let more = items.len() > first as usize;
        items.truncate(first as usize);
        let next_cursor = items
            .last()
            .filter(|_| more)
            .map(|item| item.sequence.to_string());
        Ok(InventoryList { items, next_cursor })
    }

    async fn save_profile(
        &self,
        owner: &str,
        id: &str,
        revision: i64,
        name: &str,
        now: DateTime<Utc>,
    ) -> AppResult<InventoryProfile> {
        let (owner, id, name) = (owner.to_owned(), id.to_owned(), name.to_owned());
        SqlRuntime::run_in_transaction(&self.datastore, "save_intake_profile", move |tx| {
            let (owner, id, name) = (owner.clone(), id.clone(), name.clone());
            Box::pin(async move {
                lock(tx).await?;
                let at = tx_time(tx, now);
                let row = owned_batch(
                    SqlExec::Tx(tx),
                    &owner,
                    &id,
                    at.clone(),
                    "state, revision, snapshot",
                )
                .await?;
                if row.i64("revision")? != revision {
                    return Err(refusal(refusal::BATCH_REVISION));
                }
                if InventoryState::parse(&row.text("state")?)? != InventoryState::Ready {
                    return Err(refusal(refusal::BATCH_STATE));
                }
                // Serialize quota checks with saves, and lock the owner against
                // deletion before writing a profile into their inventory.
                let owner_sql = if matches!(tx, SqlTx::Postgres(_)) {
                    "SELECT id FROM users WHERE id = {} FOR KEY SHARE"
                } else {
                    "SELECT id FROM users WHERE id = {}"
                };
                if SqlRuntime::fetch_optional(SqlExec::Tx(tx), owner_sql, &[text(&owner)])
                    .await?
                    .is_none()
                {
                    return Err(refusal(refusal::BATCH_NOT_FOUND));
                }
                let exists = SqlRuntime::fetch_optional(
                    SqlExec::Tx(tx),
                    "SELECT id FROM ps_intake_profiles WHERE owner_id = {} AND id = {}",
                    &[text(&owner), text(&id)],
                )
                .await?
                .is_some();
                if !exists {
                    let at_limit = SqlRuntime::fetch_optional(
                        SqlExec::Tx(tx),
                        "SELECT id FROM ps_intake_profiles WHERE owner_id = {}
                         ORDER BY updated_at DESC, id DESC LIMIT 1 OFFSET {}",
                        &[text(&owner), SqlArg::I64(PROFILE_LIMIT - 1)],
                    )
                    .await?
                    .is_some();
                    if at_limit {
                        return Err(refusal(refusal::PROFILE_LIMIT));
                    }
                }
                let snapshot: InventorySnapshot = deserialize(&row, "snapshot")?;
                SqlRuntime::execute(
                    SqlExec::Tx(tx),
                    "INSERT INTO ps_intake_profiles (id, owner_id, name, source, rules, updated_at)
                     VALUES ({}, {}, {}, {}, {}, {}) ON CONFLICT (id) DO UPDATE
                     SET name = excluded.name, updated_at = excluded.updated_at",
                    &[
                        text(&id),
                        text(owner),
                        text(&name),
                        serialize(&snapshot.source)?,
                        serialize(&snapshot.rules)?,
                        at,
                    ],
                )
                .await?;
                Ok(InventoryProfile {
                    id,
                    name,
                    source: snapshot.source,
                    rules: snapshot.rules,
                })
            })
        })
        .await
    }

    async fn profiles(
        &self,
        owner: &str,
        after: Option<(DateTime<Utc>, &str)>,
        first: u32,
    ) -> AppResult<InventoryList<InventoryProfile>> {
        let mut args = vec![text(owner)];
        let mut sql = String::from(
            "SELECT id, name, source, rules, updated_at FROM ps_intake_profiles WHERE owner_id = {}",
        );
        if let Some((at, id)) = after {
            sql.push_str(" AND (updated_at, id) < ({}, {})");
            args.extend([self.time(at), text(id)]);
        }
        sql.push_str(" ORDER BY updated_at DESC, id DESC LIMIT {}");
        args.push(SqlArg::I64(i64::from(first) + 1));
        let rows = SqlRuntime::fetch_all(self.datastore.read_exec(), &sql, &args).await?;
        let items = rows
            .iter()
            .take(first as usize)
            .map(profile)
            .collect::<AppResult<Vec<_>>>()?;
        let next_cursor = if rows.len() > first as usize {
            let last = &rows[first as usize - 1];
            Some(format!(
                "{}|{}",
                last.timestamp("updated_at")?.to_rfc3339(),
                last.text("id")?
            ))
        } else {
            None
        };
        Ok(InventoryList { items, next_cursor })
    }

    async fn delete_profile(&self, owner: &str, id: &str) -> AppResult<()> {
        let deleted = SqlRuntime::execute_write(
            &self.datastore,
            "delete_intake_profile",
            "DELETE FROM ps_intake_profiles WHERE owner_id = {} AND id = {}",
            vec![text(owner), text(id)],
        )
        .await?;
        if deleted == 0 {
            return Err(refusal(refusal::PROFILE_NOT_FOUND));
        }
        Ok(())
    }

    async fn prune_chunk(&self, now: DateTime<Utc>) -> AppResult<bool> {
        if execution_review::prune(self, now).await? {
            return Ok(true);
        }
        let Some(row) = SqlRuntime::fetch_optional(
            self.datastore.read_exec(),
            "SELECT id FROM ps_intake_batches WHERE expires_at <= {} ORDER BY expires_at, id LIMIT 1",
            &[self.time(now)],
        ).await? else {
            return Ok(false);
        };
        let id = row.text("id")?;
        SqlRuntime::run_in_transaction(&self.datastore, "prune_intake", move |tx| {
            let id = id.clone();
            Box::pin(async move {
                lock(tx).await?;
                let at = tx_time(tx, now);
                if SqlRuntime::fetch_optional(
                    SqlExec::Tx(tx), "SELECT id FROM ps_intake_batches WHERE id = {} AND expires_at <= {}",
                    &[text(&id), at],
                ).await?.is_none() {
                    return Ok(true);
                }
                for table in ["ps_intake_items", "ps_intake_folders", "ps_intake_groups"] {
                    let sql = format!("SELECT sequence FROM {table} WHERE batch_id = {{}} ORDER BY sequence LIMIT 1");
                    if SqlRuntime::fetch_optional(SqlExec::Tx(tx), &sql, &[text(&id)]).await?.is_some() {
                        let sql = format!(
                            "DELETE FROM {table} WHERE batch_id = {{}} AND sequence IN (
                                 SELECT sequence FROM {table} WHERE batch_id = {{}} ORDER BY sequence LIMIT {{}}
                             )"
                        );
                        SqlRuntime::execute(SqlExec::Tx(tx), &sql, &[text(&id), text(&id), SqlArg::I64(PRUNE_LIMIT)]).await?;
                        return Ok(true);
                    }
                }
                if identification::prune_replay_keys(tx, &id, PRUNE_LIMIT).await? {
                    return Ok(true);
                }
                SqlRuntime::execute(
                    SqlExec::Tx(tx), "DELETE FROM ps_intake_batches WHERE id = {}", &[text(&id)],
                ).await?;
                Ok(true)
            })
        }).await
    }
}

async fn accepting_folder(
    tx: &mut SqlTx<'_>,
    id: &str,
    revision: i64,
    folder: &InventoryFolder,
    now: DateTime<Utc>,
) -> AppResult<Option<SqlRow>> {
    let sql = format!(
        "SELECT b.observed, b.summary, f.token, f.restarts
         FROM ps_intake_batches b JOIN ps_intake_folders f ON f.batch_id = b.id
         WHERE b.id = {{}} AND {SCANNING} AND b.revision = {{}} AND b.expires_at > {{}}
           AND f.folder_id = {{}}"
    );
    let at = tx_time(tx, now);
    let row = SqlRuntime::fetch_optional(
        SqlExec::Tx(tx),
        &sql,
        &[text(id), SqlArg::I64(revision), at, text(&folder.id)],
    )
    .await?;
    if let Some(row) = row
        && row.opt_text("token")? == folder.token
        && row.i64("restarts")? == folder.restarts
    {
        return Ok(Some(row));
    }
    Ok(None)
}

async fn accept(
    tx: &mut SqlTx<'_>,
    id: &str,
    revision: i64,
    folder: &InventoryFolder,
    page: InventoryPage,
    now: DateTime<Utc>,
) -> AppResult<()> {
    let Some(row) = accepting_folder(tx, id, revision, folder, now).await? else {
        return Ok(());
    };
    let mut summary: InventorySummary = deserialize(&row, "summary")?;
    let mut observed = row.i64("observed")?;
    let mut known = HashSet::with_capacity(page.observed);
    if page.observed > 0 {
        let ids = page
            .items
            .iter()
            .map(|item| &item.id)
            .chain(&page.skipped_ids);
        let binds = vec!["{}"; page.items.len() + page.skipped_ids.len()].join(", ");
        let mut args = vec![text(id)];
        args.extend(ids.map(text));
        let rows = SqlRuntime::fetch_all(
            SqlExec::Tx(tx),
            &format!("SELECT drive_file_id FROM ps_intake_items WHERE batch_id = {{}} AND drive_file_id IN ({binds})"),
            &args,
        ).await?;
        for row in rows {
            known.insert(row.text("drive_file_id")?);
        }
    }
    let mut items = Vec::with_capacity(page.observed);
    let mut folders = Vec::new();
    let mut overflow = false;
    let entries = page
        .items
        .into_iter()
        .map(|item| (item.id.clone(), Some(item)))
        .chain(page.skipped_ids.into_iter().map(|id| (id, None)));
    for (file_id, item) in entries {
        if !known.insert(file_id.clone()) {
            continue;
        }
        if observed == INVENTORY_LIMIT {
            overflow = true;
            break;
        }
        observed += 1;
        if let Some(item) = &item {
            if let Some(rule) = item.rule_index {
                summary.rule_matches[rule] += 1;
            } else if item.decision == InventoryDecision::Included
                && item.target == FilterTarget::File
            {
                summary.default_matches += 1;
            }
            if item.decision == InventoryDecision::Unusable {
                summary.unusable += 1;
            }
            if item.target == FilterTarget::Directory {
                match item.decision {
                    InventoryDecision::Excluded => summary.pruned_directories += 1,
                    InventoryDecision::Included => folders.push(vec![
                        text(id),
                        text(&file_id),
                        SqlArg::OptText(item.path.clone()),
                        SqlArg::I64(observed),
                    ]),
                    InventoryDecision::Unusable => {}
                }
            }
            if let Some(size) = item.size_bytes {
                summary.admitted_bytes = summary
                    .admitted_bytes
                    .checked_add(size)
                    .ok_or_else(|| refusal(refusal::SCAN_FAILED))?;
            }
        }
        items.push(item_values(id, file_id, observed, item, folder)?);
    }
    SqlRuntime::execute_batch_insert(
        tx,
        "INSERT INTO ps_intake_items
             (batch_id, drive_file_id, sequence, decision, rule_index, path, target, size_bytes,
              name_json, parent_path, reason, md5, drive_parent_id, drive_mime_type, drive_version)",
        15,
        items,
        "",
    )
    .await?;
    SqlRuntime::execute_batch_insert(
        tx,
        "INSERT INTO ps_intake_folders (batch_id, folder_id, path, sequence)",
        4,
        folders,
        "ON CONFLICT (batch_id, folder_id) DO NOTHING",
    )
    .await?;

    let folder_args = [text(id), text(&folder.id)];
    if let Some(next) = page.next_token {
        SqlRuntime::execute(
            SqlExec::Tx(tx),
            "UPDATE ps_intake_folders SET token = {} WHERE batch_id = {} AND folder_id = {}",
            &[text(next), folder_args[0].clone(), folder_args[1].clone()],
        )
        .await?;
    } else {
        SqlRuntime::execute(
            SqlExec::Tx(tx),
            "DELETE FROM ps_intake_folders WHERE batch_id = {} AND folder_id = {}",
            &folder_args,
        )
        .await?;
    }
    let capped = overflow
        || (observed == INVENTORY_LIMIT
            && SqlRuntime::fetch_optional(
                SqlExec::Tx(tx),
                "SELECT folder_id FROM ps_intake_folders WHERE batch_id = {} LIMIT 1",
                &[text(id)],
            )
            .await?
            .is_some());
    let state = if capped {
        InventoryState::Failed
    } else {
        InventoryState::Scanning
    };
    let reason = capped.then(|| refusal::ENTRY_LIMIT.to_owned());
    let expires = tx_time(tx, now + PREVIEW_TTL);
    SqlRuntime::execute(
        SqlExec::Tx(tx),
        "UPDATE ps_intake_batches SET observed = {}, summary = {}, state = {}, reason = {}, expires_at = {}
         WHERE id = {}",
        &[SqlArg::I64(observed), serialize(&summary)?, text(state.as_str()),
          SqlArg::OptText(reason), expires, text(id)],
    ).await?;
    Ok(())
}

fn item_values(
    batch_id: &str,
    file_id: String,
    sequence: i64,
    item: Option<InventoryObservation>,
    folder: &InventoryFolder,
) -> AppResult<Vec<SqlArg>> {
    let parent_id = item.as_ref().map(|_| folder.id.clone());
    let mime = item.as_ref().and_then(|item| item.mime_type.clone());
    let version = item
        .as_ref()
        .and_then(|item| item.version)
        .map(|version| version.to_string());
    let (decision, rule, path, target, size, name, parent_path, reason, md5) =
        match item {
            Some(item) => (
                Some(item.decision.as_str().to_owned()),
                item.rule_index.map(|index| index as i64),
                item.path,
                Some(match item.target {
                    FilterTarget::File => "FILE".to_owned(),
                    FilterTarget::Directory => "DIRECTORY".to_owned(),
                }),
                item.size_bytes,
                // Drive names can include characters the path validator refuses.
                // JSON keeps a NUL in a name representable in PostgreSQL text.
                Some(serde_json::to_string(&item.name).map_err(|_| {
                    AppError::Repository("could not encode intake item name".into())
                })?),
                Some(folder.path.clone()),
                item.reason.map(str::to_owned),
                item.md5,
            ),
            // A shortcut counts as an observation but never appears in intakeItems.
            None => (None, None, None, None, None, None, None, None, None),
        };
    Ok(vec![
        text(batch_id),
        text(file_id),
        SqlArg::I64(sequence),
        SqlArg::OptText(decision),
        SqlArg::OptI64(rule),
        SqlArg::OptText(path),
        SqlArg::OptText(target),
        SqlArg::OptI64(size),
        SqlArg::OptText(name),
        SqlArg::OptText(parent_path),
        SqlArg::OptText(reason),
        SqlArg::OptText(md5),
        SqlArg::OptText(parent_id),
        SqlArg::OptText(mime),
        SqlArg::OptText(version),
    ])
}
