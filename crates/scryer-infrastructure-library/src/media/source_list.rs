//! The list of sources: one narrow query per kind over the tables that already
//! register them, and the two small tables of the list itself. No address,
//! login or key is selected.

use async_trait::async_trait;
use chrono::{DateTime, SecondsFormat, Utc};
use scryer_application::AppResult;
use scryer_application::source_list::{
    MAX_PER_KIND, MAX_PROGRAMS, RegisteredSource, RegisteredSources, SourceHealth, SourceKey,
    SourceListKind, SourceListRepository, SourceProgram, arrange, moved, refusal,
};

use crate::queries::sql_runtime::{SqlArg, SqlExec, SqlRow, SqlRuntime, StoreDatastore};

/// Rows written by one statement, three values each.
const POSITION_ROWS: usize = 300;
/// The list has at most this many places.
const MAX_LISTED: usize = MAX_PER_KIND * SourceListKind::ALL.len();
const ORDER_SQL: &str =
    "SELECT kind, native_ref FROM ps_source_positions ORDER BY position, kind, native_ref LIMIT {}";

#[derive(Clone)]
pub struct SourceListStore {
    db: StoreDatastore,
}

impl SourceListStore {
    pub fn new(db: StoreDatastore) -> Self {
        Self { db }
    }

    fn program_args(&self, program: SourceProgram) -> AppResult<Vec<SqlArg>> {
        let valid_until = program
            .valid_until
            .map(|at| at.to_rfc3339_opts(SecondsFormat::Millis, true));
        Ok(vec![
            SqlArg::Text(program.name),
            SqlArg::I64(i64::from(program.enabled)),
            self.db.opt_timestamp_text_arg(valid_until.as_deref())?,
            SqlArg::OptText(program.server_id),
        ])
    }
}

/// Every query takes the row limit as its only argument and returns the kind
/// in the order of its own screen.
fn select(kind: SourceListKind) -> &'static str {
    match kind {
        // A parent that only manages other indexers searches nothing itself.
        // The metadata is compact JSON written by the sync. Only its mark is
        // wanted, and the document may hold a whole capability snapshot.
        SourceListKind::Indexer => {
            "SELECT i.id, i.name, i.is_enabled, i.last_error_at, i.disabled_until,
                    CASE WHEN i.managed_metadata_json LIKE '%\"is_public\":true%' THEN 1 ELSE 0 END AS is_public
             FROM indexers i
             LEFT JOIN ps_acquisition_sources s ON s.kind = i.provider_type AND s.native_ref = i.id
             WHERE NOT EXISTS (SELECT 1 FROM indexers child WHERE child.managed_parent_config_id = i.id)
             ORDER BY CASE WHEN s.position IS NULL THEN 1 ELSE 0 END, s.position, LOWER(i.name), i.id
             LIMIT {}"
        }
        SourceListKind::DownloadClient => {
            "SELECT c.id, c.name, c.is_enabled, c.status, b.disabled_until
             FROM download_clients c
             LEFT JOIN download_client_status b ON b.client_config_id = c.id
             ORDER BY c.client_priority, LOWER(c.name), c.id LIMIT {}"
        }
        SourceListKind::Playlist => {
            "SELECT s.id AS source_id, s.name, s.enabled AS source_enabled, s.last_sync_outcome,
                    a.id, a.label, a.enabled, a.expires_at, a.provider_status,
                    CASE WHEN a.url_encrypted IS NULL AND f.id IS NULL THEN 1 ELSE 0 END AS no_address
             FROM ps_catalog_sources s
             LEFT JOIN ps_catalog_source_accounts a ON a.source_id = s.id
             LEFT JOIN ps_catalog_source_files f ON f.active_account_id = a.id
             WHERE s.archived_at IS NULL
             ORDER BY LOWER(s.name), s.id, a.position, a.id LIMIT {}"
        }
        SourceListKind::Telegram => {
            "SELECT CAST(id AS TEXT) AS id, state, last_error FROM ps_telegram_account LIMIT {}"
        }
        SourceListKind::DownloadService => {
            "SELECT id, name, enabled, result_code FROM ps_download_services
             ORDER BY LOWER(name), id LIMIT {}"
        }
        // The primary account opens every chosen drive.
        SourceListKind::Drive => {
            "SELECT r.drive_id AS id, r.drive_name AS name, a.id AS account_id, a.last_test_reason
             FROM ps_drive_roots r LEFT JOIN ps_drive_accounts a ON a.is_primary = 1
             ORDER BY LOWER(r.drive_name), r.drive_id LIMIT {}"
        }
        SourceListKind::Program => {
            "SELECT id, name, enabled, valid_until, server_id FROM ps_source_programs
             ORDER BY LOWER(name), id LIMIT {}"
        }
    }
}

fn failing(failed: bool) -> SourceHealth {
    if failed {
        SourceHealth::Failing
    } else {
        SourceHealth::Ready
    }
}

fn decode(kind: SourceListKind, row: &SqlRow, now: DateTime<Utc>) -> AppResult<RegisteredSource> {
    let paused = || -> AppResult<bool> {
        Ok(row
            .opt_timestamp("disabled_until")?
            .is_some_and(|until| until > now))
    };
    let mut source = RegisteredSource {
        key: SourceKey {
            kind,
            native_ref: row.opt_text("id")?.unwrap_or_default(),
        },
        name: None,
        account: None,
        enabled: true,
        valid_until: None,
        ended: false,
        health: SourceHealth::Ready,
        public_indexer: false,
        server_id: None,
    };
    if kind != SourceListKind::Telegram {
        source.name = Some(row.text("name")?);
    }
    match kind {
        SourceListKind::Indexer => {
            source.enabled = row.bool("is_enabled")?;
            source.public_indexer = row.i64("is_public")? != 0;
            // A later success clears the error.
            source.health = failing(row.opt_timestamp("last_error_at")?.is_some() || paused()?);
        }
        SourceListKind::DownloadClient => {
            source.enabled = row.bool("is_enabled")?;
            source.health =
                failing(matches!(&*row.text("status")?, "error" | "failed") || paused()?);
        }
        SourceListKind::Playlist => {
            source.enabled = row.i64("source_enabled")? != 0;
            let sync_failed = row.opt_text("last_sync_outcome")?.as_deref() == Some("failed");
            let mut failed = sync_failed;
            if let Some(label) = row.opt_text("label")? {
                let provider = row.opt_text("provider_status")?;
                source.enabled &= row.i64("enabled")? != 0;
                source.valid_until = row.opt_timestamp("expires_at")?;
                source.ended = provider.as_deref() == Some("expired");
                failed |= provider.as_deref() == Some("blocked") || row.i64("no_address")? != 0;
                source.account = Some(label).filter(|label| Some(label) != source.name.as_ref());
            } else {
                // A list sent before accounts existed stands for itself.
                source.key.native_ref = format!("source:{}", row.text("source_id")?);
            }
            source.health = failing(failed);
        }
        SourceListKind::Telegram => {
            let state = row.text("state")?;
            source.enabled = state == "CONNECTED";
            // Files are catalogued and compared, but nothing downloads them.
            source.health =
                if row.opt_text("last_error")?.is_some() || state == "REVOCATION_PENDING" {
                    SourceHealth::Failing
                } else {
                    SourceHealth::NoProgram
                };
        }
        SourceListKind::DownloadService => {
            source.enabled = row.i64("enabled")? != 0;
            // Codes of the last explicit test. Unfinished titles and retries
            // are ordinary work.
            source.health = failing(row.opt_text("result_code")?.is_some_and(|code| {
                !matches!(
                    &*code,
                    "SERVICE_OK" | "SERVICE_PENDING" | "SERVICE_RETRYING"
                )
            }));
        }
        SourceListKind::Drive => {
            source.health = failing(
                row.opt_text("account_id")?.is_none()
                    || row.opt_text("last_test_reason")?.is_some(),
            );
        }
        SourceListKind::Program => {
            source.enabled = row.i64("enabled")? != 0;
            source.valid_until = row.opt_timestamp("valid_until")?;
            source.server_id = row.opt_text("server_id")?;
            source.health = SourceHealth::NoProgram;
        }
    }
    Ok(source)
}

fn stored_order(rows: Vec<SqlRow>) -> AppResult<Vec<SourceKey>> {
    let mut order = Vec::with_capacity(rows.len());
    for row in rows {
        if let Some(kind) = SourceListKind::parse(&row.text("kind")?) {
            order.push(SourceKey {
                kind,
                native_ref: row.text("native_ref")?,
            });
        }
    }
    Ok(order)
}

#[async_trait]
impl SourceListRepository for SourceListStore {
    async fn registered(
        &self,
        kinds: &[SourceListKind],
        now: DateTime<Utc>,
    ) -> AppResult<RegisteredSources> {
        let mut listed = RegisteredSources::default();
        for &kind in kinds {
            let rows = SqlRuntime::fetch_all(
                self.db.read_exec(),
                select(kind),
                &[SqlArg::I64(MAX_PER_KIND as i64 + 1)],
            )
            .await?;
            listed.truncated |= rows.len() > MAX_PER_KIND;
            for row in rows.iter().take(MAX_PER_KIND) {
                listed.sources.push(decode(kind, row, now)?);
            }
        }
        // Stable: sources that start together keep the order of their screen.
        listed.sources.sort_by_key(RegisteredSource::initial_place);
        Ok(listed)
    }

    async fn order(&self) -> AppResult<Vec<SourceKey>> {
        stored_order(
            SqlRuntime::fetch_all(
                self.db.read_exec(),
                ORDER_SQL,
                &[SqlArg::I64(MAX_LISTED as i64)],
            )
            .await?,
        )
    }

    async fn move_source(
        &self,
        listed: Vec<SourceKey>,
        source: SourceKey,
        target: SourceKey,
    ) -> AppResult<()> {
        SqlRuntime::run_in_transaction(&self.db, "move_listed_source", move |tx| {
            let (listed, source, target) = (listed.clone(), source.clone(), target.clone());
            Box::pin(async move {
                // Two moves at once must not overwrite each other. SQLite
                // already holds the datastore's writer gate.
                if tx.postgres().is_some() {
                    tx.execute(
                        "LOCK TABLE ps_source_positions IN SHARE ROW EXCLUSIVE MODE",
                        &[],
                    )
                    .await?;
                }
                let stored = stored_order(
                    SqlRuntime::fetch_all(
                        SqlExec::Tx(tx),
                        ORDER_SQL,
                        &[SqlArg::I64(MAX_LISTED as i64)],
                    )
                    .await?,
                )?;
                let current = arrange(listed, &stored, |key| key);
                let order =
                    moved(current.clone(), &source, &target).ok_or_else(refusal::not_found)?;
                if order == current {
                    return Ok(());
                }
                tx.execute("DELETE FROM ps_source_positions", &[]).await?;
                let places: Vec<_> = (0i64..).zip(order).collect();
                for chunk in places.chunks(POSITION_ROWS) {
                    let values = vec!["({}, {}, {})"; chunk.len()].join(", ");
                    let args: Vec<_> = chunk
                        .iter()
                        .flat_map(|(position, key)| {
                            [
                                SqlArg::Text(key.kind.as_str().into()),
                                SqlArg::Text(key.native_ref.clone()),
                                SqlArg::I64(*position),
                            ]
                        })
                        .collect();
                    tx.execute(
                        &format!(
                            "INSERT INTO ps_source_positions (kind, native_ref, position) VALUES {values}"
                        ),
                        &args,
                    )
                    .await?;
                }
                Ok(())
            })
        })
        .await
    }

    async fn create_program(&self, program: SourceProgram) -> AppResult<String> {
        let id = uuid::Uuid::new_v4().to_string();
        let mut args = self.program_args(program)?;
        args.insert(0, SqlArg::Text(id.clone()));
        args.push(SqlArg::I64(MAX_PROGRAMS));
        // The limit is a guard, not a quota: two creations at the same instant
        // may pass it by one.
        let rows = SqlRuntime::execute_write(
            &self.db,
            "create_source_program",
            "INSERT INTO ps_source_programs (id, name, enabled, valid_until, server_id)
             SELECT {}, {}, {}, {}, {} WHERE (SELECT COUNT(*) FROM ps_source_programs) < {}",
            args,
        )
        .await?;
        if rows == 0 {
            return Err(refusal::program_limit());
        }
        Ok(id)
    }

    async fn update_program(&self, id: &str, program: SourceProgram) -> AppResult<()> {
        let mut args = self.program_args(program)?;
        args.push(SqlArg::Text(id.into()));
        let rows = SqlRuntime::execute_write(
            &self.db,
            "update_source_program",
            "UPDATE ps_source_programs SET name = {}, enabled = {}, valid_until = {}, server_id = {}
             WHERE id = {}",
            args,
        )
        .await?;
        if rows == 0 {
            return Err(refusal::not_found());
        }
        Ok(())
    }

    async fn delete_program(&self, id: &str) -> AppResult<()> {
        // Its place is dropped with the next move, like that of any source
        // removed on its own screen.
        let rows = SqlRuntime::execute_write(
            &self.db,
            "delete_source_program",
            "DELETE FROM ps_source_programs WHERE id = {}",
            vec![SqlArg::Text(id.into())],
        )
        .await?;
        if rows == 0 {
            return Err(refusal::not_found());
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "source_list_tests.rs"]
mod tests;
