//! Persistence for identification evidence, with bounded reads and retention.

use std::sync::Arc;

use chrono::{DateTime, Days, Utc};
use scryer_application::identify::{Dossier, SCHEMA_VERSION, relative_path};
use scryer_application::{AppError, AppResult};
use serde::Serialize;

use crate::queries::sql_runtime::{SqlArg, SqlExec, SqlRow, SqlRuntime, SqlTx, StoreDatastore};

const PAYLOAD_RETENTION: Days = Days::new(90);
const PRUNE_BATCH: usize = 500;
const MAX_QUEUE_PAGE: u32 = 100;

#[derive(Clone)]
pub struct IdentifyStore {
    datastore: StoreDatastore,
}

#[derive(Serialize)]
pub struct ManifestFile {
    pub relative_path: String,
    pub size_bytes: u64,
    pub source_signature: SourceSignature,
}

#[derive(Serialize)]
pub struct SourceSignature {
    pub scheme: String,
    pub value: String,
}

/// The manifest is the complete frozen scan view of the item, including
/// entries absent from the model's sample and batch.
pub struct DossierSource {
    pub id: String,
    pub run_id: String,
    pub scan_session_id: Option<String>,
    pub relative_path: String,
    pub logical_item_key: String,
    pub pending_import_id: Option<String>,
    pub manifest: Vec<ManifestFile>,
    pub bytes_read_total: i64,
    pub created_at: DateTime<Utc>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SuggestionCursor {
    pub confidence_bp: i32,
    pub id: String,
}

#[derive(Debug, PartialEq, Eq)]
pub struct QueueSuggestion {
    pub cursor: SuggestionCursor,
    pub dossier_id: String,
    pub library_id: Option<String>,
    pub verifier_reason_code: Option<String>,
}

impl IdentifyStore {
    pub fn new(datastore: StoreDatastore) -> Self {
        Self { datastore }
    }

    /// Atomically inserts the header and its redacted payload. The library
    /// comes from the owning run, so callers cannot write mismatched scope.
    pub async fn save_dossier(
        &self,
        dossier: &Dossier,
        mut source: DossierSource,
    ) -> AppResult<()> {
        source
            .manifest
            .sort_unstable_by(|a, b| a.relative_path.cmp(&b.relative_path));
        if source.manifest.is_empty()
            || source
                .manifest
                .windows(2)
                .any(|pair| pair[0].relative_path == pair[1].relative_path)
            || (!source.relative_path.is_empty() && !relative_path(&source.relative_path))
            || (dossier.scope() == "file" && source.relative_path.is_empty())
            || source
                .manifest
                .iter()
                .any(|file| !relative_path(&file.relative_path))
            || dossier.envelope().files.values().any(|path| {
                source
                    .manifest
                    .binary_search_by(|file| file.relative_path.cmp(path))
                    .is_err()
            })
        {
            return Err(AppError::Repository(
                "identification source manifest is invalid".into(),
            ));
        }
        let manifest = serde_json::to_string(&source.manifest).map_err(|_| {
            AppError::Repository("cannot encode identification source manifest".into())
        })?;
        let manifest_hash = blake3::hash(manifest.as_bytes()).to_hex().to_string();
        let envelope = serde_json::to_string(dossier.envelope())
            .map_err(|_| AppError::Repository("cannot encode identification envelope".into()))?;
        let expires_at = source
            .created_at
            .checked_add_days(PAYLOAD_RETENTION)
            .ok_or_else(|| AppError::Repository("identification expiry is out of range".into()))?;
        let created_at = self.instant(source.created_at)?;
        let expires_at = self.instant(expires_at)?;

        let source = Arc::new(source);
        let dossier_args = Arc::new([
            SqlArg::Text(dossier.scope().into()),
            SqlArg::Text(dossier.facet_hint().into()),
            SqlArg::I32(dossier.level() as i32),
            SqlArg::Text(SCHEMA_VERSION.into()),
            SqlArg::Text(dossier.dossier_hash().into()),
            SqlArg::Text(manifest_hash),
            SqlArg::Text(manifest),
            SqlArg::I64(source.bytes_read_total),
            created_at,
        ]);
        let payload_args = Arc::new([
            SqlArg::Text(source.id.clone()),
            SqlArg::Text(dossier.payload().into()),
            SqlArg::Text(envelope),
            expires_at,
        ]);

        SqlRuntime::run_in_transaction(&self.datastore, "save_identify_dossier", move |tx| {
            let source = Arc::clone(&source);
            let dossier_args = Arc::clone(&dossier_args);
            let payload_args = Arc::clone(&payload_args);
            Box::pin(async move {
                let run = SqlRuntime::fetch_optional(
                    SqlExec::Tx(tx),
                    "SELECT library_id, mode, facet FROM ps_identify_runs WHERE id = {}",
                    &[SqlArg::Text(source.run_id.clone())],
                ).await?.ok_or_else(|| AppError::Repository("identification run is missing".into()))?;
                let library_id = run.opt_text("library_id")?;
                if run.text("mode")? == "scan_assist" && source.scan_session_id.is_none() {
                    return Err(AppError::Repository("identification scan session is missing".into()));
                }
                let facet = run.text("facet")?;
                let item_key = blake3::hash(format!(
                    "{facet}:{}:{}", library_id.as_deref().unwrap_or(""), source.relative_path
                ).as_bytes()).to_hex().to_string();

                let mut args = vec![
                    SqlArg::Text(source.id.clone()),
                    SqlArg::Text(source.run_id.clone()),
                    SqlArg::OptText(library_id),
                    SqlArg::OptText(source.scan_session_id.clone()),
                    SqlArg::Text(item_key),
                    SqlArg::Text(source.logical_item_key.clone()),
                    SqlArg::OptText(source.pending_import_id.clone()),
                ];
                args.extend(dossier_args.iter().cloned());
                SqlRuntime::execute(
                    SqlExec::Tx(tx),
                    "INSERT INTO ps_identify_dossiers
                     (id, run_id, library_id, scan_session_id, item_key, logical_item_key,
                      pending_import_id, scope, facet_hint, dossier_level, schema_version,
                      dossier_hash, source_manifest_hash, source_manifest_json, bytes_read_total, created_at)
                     VALUES ({}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {})",
                    &args,
                ).await?;
                SqlRuntime::execute(
                    SqlExec::Tx(tx),
                    "INSERT INTO ps_identify_dossier_payloads (dossier_id, payload_json, server_envelope_json, expires_at)
                     VALUES ({}, {}, {}, {})",
                    payload_args.as_ref(),
                ).await?;
                Ok(())
            })
        }).await
    }

    pub async fn load_payload(&self, id: &str, now: DateTime<Utc>) -> AppResult<Option<String>> {
        SqlRuntime::fetch_optional(
            self.datastore.read_exec(),
            "SELECT payload_json FROM ps_identify_dossier_payloads WHERE dossier_id = {} AND expires_at > {}",
            &[SqlArg::Text(id.into()), self.instant(now)?],
        ).await?.map(|row| row.text("payload_json")).transpose()
    }

    /// Used when a final decision starts a fresh retention window. A payload
    /// already pruned remains expired.
    pub async fn extend_payload_retention(
        &self,
        id: &str,
        decided_at: DateTime<Utc>,
    ) -> AppResult<()> {
        let expires = decided_at
            .checked_add_days(PAYLOAD_RETENTION)
            .ok_or_else(|| AppError::Repository("identification expiry is out of range".into()))?;
        let expires = self.instant(expires)?;
        SqlRuntime::execute_write(
            &self.datastore, "extend_identify_payload_retention",
            "UPDATE ps_identify_dossier_payloads SET expires_at = {} WHERE dossier_id = {} AND expires_at < {}",
            vec![expires.clone(), SqlArg::Text(id.into()), expires],
        ).await?;
        Ok(())
    }

    pub async fn prune_payloads(&self, now: DateTime<Utc>) -> AppResult<u64> {
        self.prune(now, "ps_identify_dossier_payloads", "dossier_id")
            .await
    }

    pub async fn prune_cache(&self, now: DateTime<Utc>) -> AppResult<u64> {
        self.prune(now, "ps_identify_llm_cache", "cache_key").await
    }

    async fn prune(
        &self,
        now: DateTime<Utc>,
        table: &'static str,
        key: &'static str,
    ) -> AppResult<u64> {
        let now = self.instant(now)?;
        let due = format!("SELECT 1 FROM {table} WHERE expires_at <= {{}} LIMIT 1");
        if SqlRuntime::fetch_optional(self.datastore.read_exec(), &due, std::slice::from_ref(&now))
            .await?
            .is_none()
        {
            return Ok(0);
        }
        SqlRuntime::run_in_transaction(&self.datastore, "prune_identify_rows", move |tx| {
            let now = now.clone();
            Box::pin(async move {
                let lock = if matches!(tx, SqlTx::Postgres(_)) { " FOR UPDATE SKIP LOCKED" } else { "" };
                let sql = format!("SELECT {key} FROM {table} WHERE expires_at <= {{}}                      ORDER BY expires_at, {key} LIMIT {PRUNE_BATCH}{lock}");
                let rows = SqlRuntime::fetch_all(SqlExec::Tx(tx), &sql, std::slice::from_ref(&now)).await?;
                if rows.is_empty() {
                    return Ok(0);
                }
                let marks = vec!["{}"; rows.len()].join(", ");
                let sql = format!("DELETE FROM {table} WHERE expires_at <= {{}} AND {key} IN ({marks})");
                let mut args = Vec::with_capacity(rows.len() + 1);
                args.push(now);
                for row in rows {
                    args.push(SqlArg::Text(row.text(key)?));
                }
                SqlRuntime::execute(SqlExec::Tx(tx), &sql, &args).await
            })
        }).await
    }

    /// Cursor reads use two index ranges for mixed DESC/ASC order. Tied scores
    /// after the cursor are read by id, followed only if needed by lower scores.
    pub async fn suggestion_queue(
        &self,
        library_id: Option<&str>,
        status: &str,
        operator_decision: &str,
        after: Option<&SuggestionCursor>,
        limit: u32,
    ) -> AppResult<Vec<QueueSuggestion>> {
        let limit = limit.clamp(1, MAX_QUEUE_PAGE) as usize;
        let mut sql = String::from(
            "SELECT id, confidence_bp, dossier_id, library_id, verifier_reason_code
             FROM ps_identify_suggestions WHERE operator_decision = {} AND status = {}",
        );
        let mut args = vec![
            SqlArg::Text(operator_decision.into()),
            SqlArg::Text(status.into()),
        ];
        if let Some(library_id) = library_id {
            sql.push_str(" AND library_id = {}");
            args.push(SqlArg::Text(library_id.into()));
        }
        let order = " ORDER BY confidence_bp DESC, id ASC LIMIT {}";
        let mut result = Vec::new();
        if let Some(cursor) = after {
            let mut tied_args = args.clone();
            tied_args.extend([
                SqlArg::I32(cursor.confidence_bp),
                SqlArg::Text(cursor.id.clone()),
                SqlArg::I64(limit as i64),
            ]);
            let tied_sql = format!("{sql} AND confidence_bp = {{}} AND id > {{}}{order}");
            result = self.queue_rows(&tied_sql, &tied_args).await?;
            if result.len() == limit {
                return Ok(result);
            }
            sql.push_str(" AND confidence_bp < {}");
            args.push(SqlArg::I32(cursor.confidence_bp));
        }
        sql.push_str(order);
        args.push(SqlArg::I64((limit - result.len()) as i64));
        result.extend(self.queue_rows(&sql, &args).await?);
        Ok(result)
    }

    async fn queue_rows(&self, sql: &str, args: &[SqlArg]) -> AppResult<Vec<QueueSuggestion>> {
        SqlRuntime::fetch_all(self.datastore.read_exec(), sql, args)
            .await?
            .iter()
            .map(queue_row)
            .collect()
    }

    fn instant(&self, at: DateTime<Utc>) -> AppResult<SqlArg> {
        self.datastore
            .timestamp_text_arg(&at.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string())
    }
}

fn queue_row(row: &SqlRow) -> AppResult<QueueSuggestion> {
    Ok(QueueSuggestion {
        cursor: SuggestionCursor {
            confidence_bp: row.i32("confidence_bp")?,
            id: row.text("id")?,
        },
        dossier_id: row.text("dossier_id")?,
        library_id: row.opt_text("library_id")?,
        verifier_reason_code: row.opt_text("verifier_reason_code")?,
    })
}
