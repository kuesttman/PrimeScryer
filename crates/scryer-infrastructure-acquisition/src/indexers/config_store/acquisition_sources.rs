use scryer_application::acquisition_sources::{
    AcquisitionSource, AcquisitionSourceRepository, SourceAttachment, SourceChange, SourceKind,
    SourceLimits, SourceRevision, refusal,
};
use scryer_domain::Id;

use super::*;
use crate::queries::sql_runtime::SqlTx;

const SELECT: &str = "SELECT s.id, s.kind, s.native_ref, s.enabled, s.position, s.revision,
    s.request_limit, s.window_seconds, s.max_in_flight, s.tested_at, s.test_reason,
    i.name, i.download_client_id, i.rate_limit_seconds, i.rate_limit_burst,
    i.max_queries_per_minute, i.max_requests_per_month, i.max_grabs_per_month
    FROM ps_acquisition_sources s
    LEFT JOIN indexers i ON i.id = s.native_ref AND i.provider_type = s.kind";

fn source_from_row(row: SqlRow) -> AppResult<AcquisitionSource> {
    let name = row.opt_text("name")?;
    Ok(AcquisitionSource {
        id: row.text("id")?,
        kind: SourceKind::from_provider(&row.text("kind")?)?,
        reason: name.is_none().then_some(refusal::INDEXER_MISSING),
        native_ref: row.text("native_ref")?,
        name,
        enabled: row.bool("enabled")?,
        position: row.i64("position")?,
        limits: SourceLimits {
            request_limit: row.opt_i32("request_limit")?,
            window_seconds: row.opt_i32("window_seconds")?,
            max_in_flight: row.opt_i32("max_in_flight")?,
        },
        native_rate_limit_seconds: row.opt_i64("rate_limit_seconds")?,
        native_rate_limit_burst: row.opt_i64("rate_limit_burst")?,
        native_max_queries_per_minute: row.opt_i64("max_queries_per_minute")?,
        native_max_requests_per_month: row.opt_i64("max_requests_per_month")?,
        native_max_grabs_per_month: row.opt_i64("max_grabs_per_month")?,
        download_client_id: row.opt_text("download_client_id")?,
        revision: row.i64("revision")?,
        tested_at: row.opt_timestamp("tested_at")?,
        test_reason: row.opt_text("test_reason")?,
    })
}

async fn source(exec: SqlExec<'_, '_>, id: &str) -> AppResult<AcquisitionSource> {
    let row = SqlRuntime::fetch_optional(
        exec,
        &format!("{SELECT} WHERE s.id = {{}}"),
        &[SqlArg::Text(id.into())],
    )
    .await?
    .ok_or_else(refusal::not_found)?;
    source_from_row(row)
}

// Appending and reordering need an exclusive writer during position allocation.
// SQLite already holds the datastore's writer gate for the transaction.
async fn lock_order(tx: &mut SqlTx<'_>) -> AppResult<()> {
    if tx.postgres().is_some() {
        tx.execute(
            "LOCK TABLE ps_acquisition_sources IN SHARE ROW EXCLUSIVE MODE",
            &[],
        )
        .await?;
    }
    Ok(())
}

fn limit_args(limits: SourceLimits) -> [SqlArg; 3] {
    [
        SqlArg::OptI32(limits.request_limit),
        SqlArg::OptI32(limits.window_seconds),
        SqlArg::OptI32(limits.max_in_flight),
    ]
}

#[async_trait]
impl AcquisitionSourceRepository for IndexerConfigStore {
    async fn page(&self, limit: i64, offset: i64) -> AppResult<Vec<AcquisitionSource>> {
        SqlRuntime::fetch_all(
            self.datastore.read_exec(),
            &format!("{SELECT} ORDER BY s.position, s.id LIMIT {{}} OFFSET {{}}"),
            &[SqlArg::I64(limit), SqlArg::I64(offset)],
        )
        .await?
        .into_iter()
        .map(source_from_row)
        .collect()
    }

    async fn source(&self, id: &str) -> AppResult<AcquisitionSource> {
        source(self.datastore.read_exec(), id).await
    }

    async fn attach(
        &self,
        attachment: SourceAttachment,
        limits: SourceLimits,
    ) -> AppResult<AcquisitionSource> {
        let id = Id::new().0;
        let (native_ref, insert) = match &attachment {
            SourceAttachment::New(indexer) => {
                let key = self.encryption_key()?.ok_or_else(|| {
                    AppError::Repository(
                        "acquisition source configuration requires encryption".into(),
                    )
                })?;
                (
                    indexer.id.clone(),
                    Some(indexer_insert_args(indexer, Some(&key))?),
                )
            }
            SourceAttachment::Existing(id) => (id.clone(), None),
        };
        let result = SqlRuntime::run_in_transaction(&self.datastore, "attach_acquisition_source", |tx| {
            let (id, native_ref, insert) = (id.clone(), native_ref.clone(), insert.clone());
            Box::pin(async move {
                lock_order(tx).await?;
                if let Some(args) = insert {
                    tx.execute(INDEXER_INSERT_SQL, &args).await?;
                }
                let native = if tx.postgres().is_some() {
                    "SELECT provider_type FROM indexers WHERE id = {} FOR SHARE"
                } else {
                    "SELECT provider_type FROM indexers WHERE id = {}"
                };
                let indexer = SqlRuntime::fetch_optional(
                    SqlExec::Tx(tx), native,
                    &[SqlArg::Text(native_ref.clone())],
                ).await?.ok_or_else(refusal::missing_indexer)?;
                let kind = SourceKind::from_provider(&indexer.text("provider_type")?)?;
                let mut args = vec![SqlArg::Text(id.clone()), SqlArg::Text(kind.provider().into()), SqlArg::Text(native_ref)];
                args.extend(limit_args(limits));
                let rows = tx.execute(
                    "INSERT INTO ps_acquisition_sources
                     (id, kind, native_ref, position, request_limit, window_seconds, max_in_flight)
                     VALUES ({}, {}, {}, (SELECT COALESCE(MAX(position), -1) + 1 FROM ps_acquisition_sources),
                             {}, {}, {})
                     ON CONFLICT (kind, native_ref) DO NOTHING",
                    &args,
                ).await?;
                if rows == 0 {
                    return Err(AppError::validation_refused(refusal::ALREADY_LINKED, "The indexer is already linked"));
                }
                source(SqlExec::Tx(tx), &id).await
            })
        }).await?;
        if let SourceAttachment::New(indexer) = attachment {
            self.remember_monthly_limits(&indexer);
        }
        Ok(result)
    }

    async fn change(&self, id: &str, change: SourceChange) -> AppResult<AcquisitionSource> {
        let mut assignments = vec!["revision = revision + 1"];
        let mut args = Vec::new();
        let enable = matches!(&change, SourceChange::SetEnabled(true));
        let mut native_update = None;
        match change {
            SourceChange::SetEnabled(enabled) => {
                assignments.push("enabled = {}");
                args.push(SqlArg::Bool(enabled));
            }
            SourceChange::Edit { limits, indexer } => {
                if let Some(limits) = limits {
                    assignments.extend([
                        "request_limit = {}",
                        "window_seconds = {}",
                        "max_in_flight = {}",
                    ]);
                    args.extend(limit_args(limits));
                }
                if let Some(edit) = indexer {
                    let indexer = edit.indexer;
                    let mut update = String::from("UPDATE indexers SET updated_at = {}, name = {}");
                    let mut args = vec![SqlArg::Timestamp(Utc::now()), SqlArg::Text(indexer.name)];
                    if edit.connection_changed {
                        assignments.extend(["tested_at = NULL", "test_reason = NULL"]);
                        update.push_str(", base_url = {}, config_json = {}, api_key_encrypted = NULL, caps_snapshot_json = NULL");
                        let key = self.encryption_key()?.ok_or_else(|| {
                            AppError::Repository(
                                "acquisition source configuration requires encryption".into(),
                            )
                        })?;
                        args.push(SqlArg::Text(indexer.base_url));
                        args.push(SqlArg::OptText(maybe_encrypt_optional(
                            Some(&key),
                            indexer.config_json.as_ref(),
                        )?));
                    }
                    update.push_str(" WHERE id = {} AND updated_at = {} AND NOT is_enabled AND managed_parent_config_id IS NULL");
                    args.extend([
                        SqlArg::Text(indexer.id),
                        SqlArg::Timestamp(indexer.updated_at),
                    ]);
                    native_update = Some((update, args));
                }
                if limits.is_none() && native_update.is_none() {
                    return self.source(id).await;
                }
            }
        }
        args.push(SqlArg::Text(id.into()));
        let sql = format!(
            "UPDATE ps_acquisition_sources SET {} WHERE id = {{}}",
            assignments.join(", ")
        );
        SqlRuntime::run_in_transaction(&self.datastore, "change_acquisition_source", |tx| {
            let (sql, args, native_update, id) = (
                sql.clone(),
                args.clone(),
                native_update.clone(),
                id.to_owned(),
            );
            Box::pin(async move {
                if tx.execute(&sql, &args).await? == 0 {
                    return Err(refusal::not_found());
                }
                if let Some((sql, args)) = native_update
                    && tx.execute(&sql, &args).await? == 0
                {
                    return Err(refusal::stale());
                }
                let result = source(SqlExec::Tx(tx), &id).await?;
                if enable && result.reason.is_some() {
                    return Err(refusal::missing_indexer());
                }
                Ok(result)
            })
        })
        .await
    }

    async fn reorder(&self, order: &[SourceRevision]) -> AppResult<()> {
        let expected: HashMap<_, _> = order
            .iter()
            .map(|entry| (entry.id.clone(), entry.revision))
            .collect();
        let ids: Vec<_> = order
            .iter()
            .map(|entry| SqlArg::Text(entry.id.clone()))
            .collect();
        let placeholders = vec!["{}"; ids.len()].join(", ");
        let select = format!(
            "SELECT id, position, revision FROM ps_acquisition_sources WHERE id IN ({placeholders}) ORDER BY position, id"
        );
        SqlRuntime::run_in_transaction(&self.datastore, "reorder_acquisition_sources", |tx| {
            let (select, ids, expected, order) = (
                select.clone(),
                ids.clone(),
                expected.clone(),
                order.to_vec(),
            );
            Box::pin(async move {
                lock_order(tx).await?;
                let rows = SqlRuntime::fetch_all(SqlExec::Tx(tx), &select, &ids).await?;
                if rows.len() != order.len() {
                    return Err(refusal::stale());
                }
                let mut args = Vec::new();
                for (row, entry) in rows.iter().zip(order) {
                    if expected.get(&row.text("id")?) != Some(&row.i64("revision")?) {
                        return Err(refusal::stale());
                    }
                    args.extend([SqlArg::Text(entry.id), SqlArg::I64(row.i64("position")?)]);
                }
                let cases = vec!["WHEN {} THEN {}"; rows.len()].join(" ");
                let update = format!(
                    "UPDATE ps_acquisition_sources SET position = CASE id {cases} ELSE position END,
                     revision = revision + 1 WHERE id IN ({})", vec!["{}"; rows.len()].join(", ")
                );
                args.extend(ids);
                tx.execute(&update, &args).await?;
                Ok(())
            })
        })
        .await
    }

    async fn unlink(&self, id: &str) -> AppResult<()> {
        let rows = SqlRuntime::execute_write(
            &self.datastore,
            "unlink_acquisition_source",
            "DELETE FROM ps_acquisition_sources WHERE id = {}",
            vec![SqlArg::Text(id.into())],
        )
        .await?;
        if rows == 0 {
            return Err(refusal::not_found());
        }
        Ok(())
    }
}
