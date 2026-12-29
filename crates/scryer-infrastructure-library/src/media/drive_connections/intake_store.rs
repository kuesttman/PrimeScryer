use std::collections::HashSet;

use async_trait::async_trait;
use chrono::{DateTime, SecondsFormat, Utc};
use scryer_application::intake::{
    FilterTarget, INVENTORY_LIMIT, INVENTORY_PAGE, InventoryBatch, InventoryDecision,
    InventoryFolder, InventoryItem, InventoryList, InventoryPage, InventoryProfile,
    InventoryRepository, InventorySnapshot, InventoryState, InventorySummary, InventoryWork,
    PREVIEW_TTL, refusal,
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
                    if prior.timestamp("expires_at")? <= now {
                        return Err(refusal(refusal::BATCH_NOT_FOUND));
                    }
                    if deserialize::<InventorySnapshot>(&prior, "snapshot")? != snapshot {
                        return Err(refusal(refusal::REQUEST_REUSED));
                    }
                    return batch(&prior);
                }
                reserve_scan(tx, now).await?;
                let summary = InventorySummary {
                    rule_matches: vec![0; snapshot.rules.len()],
                    ..Default::default()
                };
                let expires_at = now + PREVIEW_TTL;
                let expires = tx_time(tx, expires_at);
                let [owner, request] = args;
                SqlRuntime::execute(
                    SqlExec::Tx(tx),
                    "INSERT INTO ps_intake_batches
                     (id, owner_id, request_id, snapshot, state, revision, summary, observed, expires_at)
                     VALUES ({}, {}, {}, {}, 'SCANNING', 1, {}, 0, {})",
                    &[text(&id), owner, request, serialize(&snapshot)?, serialize(&summary)?, expires],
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
            "SELECT f.folder_id, f.path, f.token, b.observed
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
            "SELECT sequence, decision, rule_index, path, target, size_bytes
             FROM ps_intake_items WHERE batch_id = {} AND sequence > {}",
        );
        if let Some(decision) = decision {
            sql.push_str(" AND decision = {}");
            args.push(text(decision.as_str()));
        }
        sql.push_str(" ORDER BY sequence LIMIT {}");
        args.push(SqlArg::I64(i64::from(first) + 1));
        let rows = SqlRuntime::fetch_all(self.datastore.read_exec(), &sql, &args).await?;
        let mut items = rows
            .iter()
            .map(|row| {
                Ok(InventoryItem {
                    sequence: row.i64("sequence")?,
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
                for table in ["ps_intake_items", "ps_intake_folders"] {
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
                SqlRuntime::execute(
                    SqlExec::Tx(tx), "DELETE FROM ps_intake_batches WHERE id = {}", &[text(&id)],
                ).await?;
                Ok(true)
            })
        }).await
    }
}

async fn accept(
    tx: &mut SqlTx<'_>,
    id: &str,
    revision: i64,
    folder: &InventoryFolder,
    page: InventoryPage,
    now: DateTime<Utc>,
) -> AppResult<()> {
    let sql = format!(
        "SELECT observed, summary FROM ps_intake_batches
         WHERE id = {{}} AND {SCANNING} AND revision = {{}} AND expires_at > {{}}"
    );
    let at = tx_time(tx, now);
    let Some(row) = SqlRuntime::fetch_optional(
        SqlExec::Tx(tx),
        &sql,
        &[text(id), SqlArg::I64(revision), at],
    )
    .await?
    else {
        return Ok(());
    };
    let current = SqlRuntime::fetch_optional(
        SqlExec::Tx(tx),
        "SELECT token FROM ps_intake_folders WHERE batch_id = {} AND folder_id = {}",
        &[text(id), text(&folder.id)],
    )
    .await?;
    let Some(current) = current else {
        return Ok(());
    };
    if current.opt_text("token")? != folder.token {
        return Ok(());
    }
    let mut summary: InventorySummary = deserialize(&row, "summary")?;
    let observed = row.i64("observed")?;
    let next_observed = (observed + page.observed as i64).min(INVENTORY_LIMIT);
    let capped = next_observed >= INVENTORY_LIMIT;
    let candidate_count = page.items.len().min((next_observed - observed) as usize);
    let mut known = HashSet::with_capacity(candidate_count);
    if candidate_count > 0 {
        let binds = vec!["{}"; candidate_count].join(", ");
        let mut args = vec![text(id)];
        args.extend(
            page.items
                .iter()
                .take(candidate_count)
                .map(|item| text(&item.id)),
        );
        let rows = SqlRuntime::fetch_all(
            SqlExec::Tx(tx),
            &format!("SELECT drive_file_id FROM ps_intake_items WHERE batch_id = {{}} AND drive_file_id IN ({binds})"),
            &args,
        ).await?;
        for row in rows {
            known.insert(row.text("drive_file_id")?);
        }
    }
    let mut items = Vec::with_capacity(candidate_count);
    let mut folders = Vec::new();
    for (index, item) in page.items.into_iter().take(candidate_count).enumerate() {
        if !known.insert(item.id.clone()) {
            continue;
        }
        let sequence = observed + index as i64 + 1;
        if let Some(rule) = item.rule_index {
            summary.rule_matches[rule] += 1;
        } else if item.decision == InventoryDecision::Included && item.target == FilterTarget::File
        {
            summary.default_matches += 1;
        }
        if item.target == FilterTarget::Directory {
            match item.decision {
                InventoryDecision::Excluded => summary.pruned_directories += 1,
                InventoryDecision::Included if !capped => folders.push(vec![
                    text(id),
                    text(&item.id),
                    SqlArg::OptText(item.path.clone()),
                    SqlArg::I64(sequence),
                ]),
                _ => {}
            }
        }
        if let Some(size) = item.size_bytes {
            summary.admitted_bytes = summary
                .admitted_bytes
                .checked_add(size)
                .ok_or_else(|| refusal(refusal::SCAN_FAILED))?;
        }
        let target = item.path.as_ref().map(|_| match item.target {
            FilterTarget::File => "FILE".to_owned(),
            FilterTarget::Directory => "DIRECTORY".to_owned(),
        });
        items.push(vec![
            text(id),
            text(item.id),
            SqlArg::I64(sequence),
            text(item.decision.as_str()),
            SqlArg::OptI64(item.rule_index.map(|index| index as i64)),
            SqlArg::OptText(item.path),
            SqlArg::OptText(target),
            SqlArg::OptI64(item.size_bytes),
        ]);
    }
    SqlRuntime::execute_batch_insert(
        tx,
        "INSERT INTO ps_intake_items
             (batch_id, drive_file_id, sequence, decision, rule_index, path, target, size_bytes)",
        8,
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
    if let Some(next) = page.next_token.filter(|_| !capped) {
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
        &[SqlArg::I64(next_observed), serialize(&summary)?, text(state.as_str()),
          SqlArg::OptText(reason), expires, text(id)],
    ).await?;
    Ok(())
}
