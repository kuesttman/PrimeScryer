use chrono::DateTime;
use scryer_application::acquisition_sources::{
    AcquisitionSource, AcquisitionSourceRepository, SourceAttachment, SourceChange, SourceKind,
    SourceLimits, SourceRevision, SourceTestProjection, SourceTestResult, SourceTestTarget,
    refusal,
};
use scryer_domain::Id;

use super::*;
use crate::queries::sql_runtime::SqlTx;

/// Called while the indexer's update lock is held. Target only stored tests
/// reached by the source's native ref or the managed-parent index.
pub(super) async fn reconcile_indexer_tests(
    tx: &mut SqlTx<'_>,
    id: &str,
    previous_version: SqlArg,
    updated_at: DateTime<Utc>,
    connection_changed: bool,
) -> AppResult<()> {
    let affected = "SELECT s.id, TRUE AS own FROM ps_acquisition_sources s
                    WHERE s.kind IN ('torznab', 'newznab') AND s.native_ref = {}
                    UNION ALL
                    SELECT s.id, FALSE FROM indexers i
                    JOIN ps_acquisition_sources s ON s.kind = i.provider_type AND s.native_ref = i.id
                    WHERE i.managed_parent_config_id = {}";
    let mut args = vec![SqlArg::Text(id.into()), SqlArg::Text(id.into())];
    let sql = if connection_changed {
        format!(
            "DELETE FROM ps_acquisition_source_tests WHERE source_id IN (SELECT id FROM ({affected}) affected)"
        )
    } else {
        args.extend([
            SqlArg::Timestamp(updated_at),
            SqlArg::Timestamp(updated_at),
            previous_version,
        ]);
        format!(
            "WITH affected AS ({affected})
             UPDATE ps_acquisition_source_tests AS t
             SET indexer_updated_at = CASE WHEN affected.own THEN {{}} ELSE t.indexer_updated_at END,
                 parent_updated_at = CASE WHEN affected.own THEN t.parent_updated_at ELSE {{}} END
             FROM affected
             WHERE t.source_id = affected.id
               AND (CASE WHEN affected.own THEN t.indexer_updated_at ELSE t.parent_updated_at END) = {{}}"
        )
    };
    tx.execute(&sql, &args).await?;
    Ok(())
}

fn source_select(tests: SourceTestProjection) -> String {
    let (summary, test_join) = match tests {
        SourceTestProjection::Omit => (
            "CAST(NULL AS TEXT) AS test_status, CAST(NULL AS INTEGER) AS duration_ms",
            "",
        ),
        SourceTestProjection::Summary | SourceTestProjection::Capabilities => (
            "t.test_status, t.duration_ms, t.tested_at AS last_test_at",
            "LEFT JOIN indexers parent ON parent.id = i.managed_parent_config_id
             LEFT JOIN ps_acquisition_source_tests t ON t.source_id = s.id
                 AND t.indexer_updated_at = i.updated_at
                 AND (t.parent_updated_at = parent.updated_at
                      OR (t.parent_updated_at IS NULL AND parent.updated_at IS NULL))",
        ),
    };
    let capabilities = match tests {
        SourceTestProjection::Capabilities => "t.capabilities",
        _ => "CAST(NULL AS TEXT) AS capabilities",
    };
    format!(
        "SELECT s.id, s.kind, s.native_ref, s.enabled, s.position, s.revision,
        s.request_limit, s.window_seconds, s.max_in_flight, s.tested_at, s.test_reason,
        i.name, i.download_client_id, i.rate_limit_seconds, i.rate_limit_burst,
        i.max_queries_per_minute, i.max_requests_per_month, i.max_grabs_per_month,
        {summary}, {capabilities}
        FROM ps_acquisition_sources s
        LEFT JOIN indexers i ON i.id = s.native_ref AND i.provider_type = s.kind
        {test_join}"
    )
}

fn source_from_row(row: SqlRow) -> AppResult<AcquisitionSource> {
    let last_test = row
        .opt_text("test_status")?
        .map(|code| {
            let status = serde_json::from_value(serde_json::Value::String(code)).map_err(|_| {
                AppError::Repository("Invalid stored acquisition source test status".into())
            })?;
            let capabilities = row
                .opt_text("capabilities")?
                .map(|raw| serde_json::from_str(&raw))
                .transpose()
                .map_err(|_| {
                    AppError::Repository("Invalid stored acquisition source capabilities".into())
                })?
                .unwrap_or_default();
            Ok::<_, AppError>(SourceTestResult {
                status,
                capabilities,
                duration_ms: row.i32("duration_ms")?,
                tested_at: row.timestamp("last_test_at")?,
            })
        })
        .transpose()?;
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
        tested_at: match last_test.as_ref() {
            Some(result) => Some(result.tested_at),
            None => row.opt_timestamp("tested_at")?,
        },
        test_reason: match last_test.as_ref() {
            Some(result) => Some(result.status.code().to_owned()),
            None => row.opt_text("test_reason")?,
        },
        last_test,
    })
}

async fn source(exec: SqlExec<'_, '_>, id: &str) -> AppResult<AcquisitionSource> {
    let row = SqlRuntime::fetch_optional(
        exec,
        &format!(
            "{} WHERE s.id = {{}}",
            source_select(SourceTestProjection::Capabilities)
        ),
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
    async fn page(
        &self,
        limit: i64,
        offset: i64,
        tests: SourceTestProjection,
    ) -> AppResult<Vec<AcquisitionSource>> {
        SqlRuntime::fetch_all(
            self.datastore.read_exec(),
            &format!(
                "{} ORDER BY s.position, s.id LIMIT {{}} OFFSET {{}}",
                source_select(tests)
            ),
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

    async fn test_target(&self, id: &str) -> AppResult<SourceTestTarget> {
        let row = SqlRuntime::fetch_optional(
            self.datastore.read_exec(),
            "SELECT native_ref, kind FROM ps_acquisition_sources WHERE id = {}",
            &[SqlArg::Text(id.into())],
        )
        .await?
        .ok_or_else(refusal::not_found)?;
        Ok(SourceTestTarget {
            native_ref: row.text("native_ref")?,
            kind: SourceKind::from_provider(&row.text("kind")?)?,
        })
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
        let mut old_indexer_version = None;
        let mut connection_changed = false;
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
                    connection_changed = edit.connection_changed;
                    let indexer = edit.indexer;
                    let updated_at = Utc::now();
                    old_indexer_version =
                        Some((indexer.id.clone(), indexer.updated_at, updated_at));
                    let mut update = String::from("UPDATE indexers SET updated_at = {}, name = {}");
                    let mut args = vec![SqlArg::Timestamp(updated_at), SqlArg::Text(indexer.name)];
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
            let old_indexer_version = old_indexer_version.clone();
            Box::pin(async move {
                if tx.execute(&sql, &args).await? == 0 {
                    return Err(refusal::not_found());
                }
                if let Some((sql, args)) = native_update
                    && tx.execute(&sql, &args).await? == 0
                {
                    return Err(refusal::stale());
                }
                if let Some((native_ref, previous, updated)) = old_indexer_version {
                    if connection_changed {
                        // The backoff belongs to the replaced connection.
                        tx.execute(
                            "DELETE FROM indexer_system_backoffs WHERE indexer_id = {}",
                            &[SqlArg::Text(native_ref.clone())],
                        )
                        .await?;
                    }
                    reconcile_indexer_tests(
                        tx,
                        &native_ref,
                        SqlArg::Timestamp(previous),
                        updated,
                        connection_changed,
                    )
                    .await?;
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

    async fn record_test(
        &self,
        id: &str,
        config: &IndexerConfig,
        tested_parent: Option<&IndexerConfig>,
        result: &SourceTestResult,
    ) -> AppResult<()> {
        let capabilities = serde_json::to_string(&result.capabilities).map_err(|_| {
            AppError::Repository("Could not encode acquisition source capabilities".into())
        })?;
        let status = result.status.code();
        let tested_at = result.tested_at;
        let duration_ms = result.duration_ms;
        let encryption_key = self.encryption_key()?;
        let expected_connection = connection_identity(config);
        let expected_parent = tested_parent.map(connection_identity);
        SqlRuntime::run_in_transaction(&self.datastore, "record_acquisition_source_test", |tx| {
            let (id, capabilities) = (id.to_owned(), capabilities.clone());
            let (native_ref, kind) = (config.id.clone(), config.provider_type.clone());
            let parent_id = config.managed_parent_config_id.clone();
            let expected_connection = expected_connection.clone();
            let expected_parent = expected_parent.clone();
            let encryption_key = encryption_key.clone();
            Box::pin(async move {
                // Match the source edit's lock order. The network request took
                // place outside the transaction.
                let lock = if tx.postgres().is_some() { " FOR SHARE" } else { "" };
                let linked = SqlRuntime::fetch_optional(
                    SqlExec::Tx(tx),
                    &format!("SELECT native_ref, kind FROM ps_acquisition_sources WHERE id = {{}}{lock}"),
                    &[SqlArg::Text(id.clone())],
                ).await?.ok_or_else(refusal::not_found)?;
                if linked.text("native_ref")? != native_ref || linked.text("kind")? != kind {
                    return Err(refusal::stale());
                }
                if let Some(parent_id) = parent_id {
                    // Managed children use the parent's connection.
                    let parent = SqlRuntime::fetch_optional(
                        SqlExec::Tx(tx),
                        &format!("SELECT {INDEXER_CONNECTION_COLUMNS} FROM indexers WHERE id = {{}}{lock}"),
                        &[SqlArg::Text(parent_id)],
                    ).await?;
                    let parent = parent.as_ref()
                        .map(|row| row_to_connection_identity(row, encryption_key.as_ref()))
                        .transpose()?;
                    if parent != expected_parent {
                        return Err(refusal::stale());
                    }
                }
                let native = SqlRuntime::fetch_optional(
                    SqlExec::Tx(tx),
                    &format!("SELECT {INDEXER_CONNECTION_COLUMNS} FROM indexers WHERE id = {{}}{lock}"),
                    &[SqlArg::Text(native_ref.clone())],
                ).await?.ok_or_else(refusal::missing_indexer)?;
                if row_to_connection_identity(&native, encryption_key.as_ref())? != expected_connection {
                    return Err(refusal::stale());
                }
                // Copy the native timestamp as stored so legacy SQLite timestamp
                // spellings compare identically in the list's join.
                tx.execute(
                    "INSERT INTO ps_acquisition_source_tests
                         (source_id, indexer_updated_at, parent_updated_at, test_status, tested_at, duration_ms, capabilities)
                     SELECT {}, i.updated_at, parent.updated_at, {}, {}, {}, {}
                     FROM indexers i LEFT JOIN indexers parent ON parent.id = i.managed_parent_config_id
                     WHERE i.id = {}
                     ON CONFLICT (source_id) DO UPDATE SET
                         indexer_updated_at = excluded.indexer_updated_at,
                         parent_updated_at = excluded.parent_updated_at,
                         test_status = excluded.test_status,
                         tested_at = excluded.tested_at,
                         duration_ms = excluded.duration_ms,
                         capabilities = excluded.capabilities",
                    &[
                        SqlArg::Text(id),
                        SqlArg::Text(status.to_owned()),
                        SqlArg::Timestamp(tested_at),
                        SqlArg::I32(duration_ms),
                        SqlArg::Text(capabilities),
                        SqlArg::Text(native_ref),
                    ],
                ).await?;
                Ok(())
            })
        }).await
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
