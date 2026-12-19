//! Pruning (DOMAIN-MODEL section 8, "Podar"): offers of terminal snapshots in
//! batches, then the summaries beyond the 30 most recent snapshots of a
//! source. Only `superseded` and `failed` snapshots are ever touched; the
//! active and the `building` snapshot, and every decision, stay.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use scryer_application::catalog_sources::domain::{
    PURGE_BATCH_SIZE, SNAPSHOTS_RETAINED_PER_SOURCE,
};
use scryer_application::catalog_sources::ports::{
    CatalogSnapshotPruneRepository, PurgeOutcome, PurgeTarget, SUMMARY_PRUNE_BATCH,
};
use scryer_application::{AppError, AppResult};

use super::{CatalogSourceStore, is_postgres_tx, lock_source, time_arg};
use crate::queries::sql_runtime::{SqlArg, SqlExec, SqlRuntime};

/// The next terminal snapshot with offers left, round robin by source,
/// served by `ps_idx_catalog_snapshots_to_purge`. The predicate repeats the
/// index's literally.
pub(super) const NEXT_TO_PURGE_SQL: &str = "SELECT source_id, id FROM ps_catalog_source_snapshots
    WHERE offers_purged_at IS NULL AND status IN ('superseded', 'failed')
    ORDER BY source_id, generation LIMIT 1";

/// [`NEXT_TO_PURGE_SQL`] after the last source served.
pub(super) const NEXT_TO_PURGE_AFTER_SQL: &str = "SELECT source_id, id
    FROM ps_catalog_source_snapshots
    WHERE source_id > {} AND offers_purged_at IS NULL AND status IN ('superseded', 'failed')
    ORDER BY source_id, generation LIMIT 1";

/// One batch of a snapshot's offers, by ordinal, served by
/// `UNIQUE (snapshot_id, ordinal)`.
pub(super) const PURGE_BATCH_SQL: &str = "DELETE FROM ps_catalog_offers WHERE id IN (
    SELECT id FROM ps_catalog_offers WHERE snapshot_id = {} ORDER BY ordinal LIMIT {})";

/// Summaries of a source beyond its 30 most recent snapshots, oldest first,
/// served by `UNIQUE (source_id, generation)`. A summary goes only once its
/// offers are gone: the marker alone is not trusted, so a snapshot that still
/// has an offer (checked through an offer index on `snapshot_id`) stays, and
/// its offers with it.
pub(super) const PRUNABLE_SUMMARIES_SQL: &str = "SELECT s.id FROM ps_catalog_source_snapshots s
    WHERE s.source_id = {} AND s.status IN ('superseded', 'failed')
      AND s.offers_purged_at IS NOT NULL
      AND NOT EXISTS (SELECT 1 FROM ps_catalog_offers o WHERE o.snapshot_id = s.id)
      AND s.generation < (SELECT generation FROM ps_catalog_source_snapshots
                         WHERE source_id = {} ORDER BY generation DESC LIMIT 1 OFFSET {})
    ORDER BY s.generation LIMIT {}";

/// The next source after a floor (`''` for the first) with a summary
/// [`PRUNABLE_SUMMARIES_SQL`] would delete. Sources are found through their
/// primary key and are at most `MAX_SOURCES`; per source, the retention
/// floor and the summaries below it are read through
/// `UNIQUE (source_id, generation)`, and the offer check is an index probe.
pub(super) const NEXT_SOURCE_WITH_PRUNABLE_SUMMARIES_SQL: &str = "SELECT src.id
    FROM ps_catalog_sources src
    WHERE src.id > {}
      AND EXISTS (SELECT 1 FROM ps_catalog_source_snapshots s
          WHERE s.source_id = src.id AND s.status IN ('superseded', 'failed')
            AND s.offers_purged_at IS NOT NULL
            AND NOT EXISTS (SELECT 1 FROM ps_catalog_offers o WHERE o.snapshot_id = s.id)
            AND s.generation < (SELECT r.generation FROM ps_catalog_source_snapshots r
                                WHERE r.source_id = src.id
                                ORDER BY r.generation DESC LIMIT 1 OFFSET {}))
    ORDER BY src.id LIMIT 1";

fn summary_args(source_id: &str, limit: i64) -> Vec<SqlArg> {
    vec![
        SqlArg::Text(source_id.to_owned()),
        SqlArg::Text(source_id.to_owned()),
        SqlArg::I64(SNAPSHOTS_RETAINED_PER_SOURCE - 1),
        SqlArg::I64(limit),
    ]
}

#[async_trait]
impl CatalogSnapshotPruneRepository for CatalogSourceStore {
    async fn next_snapshot_to_purge(
        &self,
        after_source_id: Option<String>,
    ) -> AppResult<Option<PurgeTarget>> {
        let row = match after_source_id {
            Some(after) => {
                SqlRuntime::fetch_optional(
                    self.datastore.read_exec(),
                    NEXT_TO_PURGE_AFTER_SQL,
                    &[SqlArg::Text(after)],
                )
                .await?
            }
            None => {
                SqlRuntime::fetch_optional(self.datastore.read_exec(), NEXT_TO_PURGE_SQL, &[])
                    .await?
            }
        };
        row.map(|row| {
            Ok(PurgeTarget {
                source_id: row.text("source_id")?,
                snapshot_id: row.text("id")?,
            })
        })
        .transpose()
    }

    async fn purge_offer_batch(
        &self,
        target: &PurgeTarget,
        now: DateTime<Utc>,
    ) -> AppResult<PurgeOutcome> {
        let target = target.clone();
        let size_error = || AppError::Repository("catalog sources: purge batch size".to_owned());
        let batch = i64::try_from(PURGE_BATCH_SIZE).map_err(|_| size_error())?;
        let full_batch = u64::try_from(PURGE_BATCH_SIZE).map_err(|_| size_error())?;
        SqlRuntime::run_in_transaction(&self.datastore, "purge_catalog_offers", move |tx| {
            let target = target.clone();
            Box::pin(async move {
                let postgres = is_postgres_tx(tx);
                if lock_source(tx, &target.source_id, "id").await?.is_none() {
                    return Ok(PurgeOutcome::Skipped);
                }
                let snapshot = SqlRuntime::fetch_optional(
                    SqlExec::Tx(tx),
                    "SELECT status, offers_purged_at FROM ps_catalog_source_snapshots
                      WHERE id = {} AND source_id = {}",
                    &[
                        SqlArg::Text(target.snapshot_id.clone()),
                        SqlArg::Text(target.source_id.clone()),
                    ],
                )
                .await?;
                let Some(snapshot) = snapshot else {
                    return Ok(PurgeOutcome::Skipped);
                };
                let status = snapshot.text("status")?;
                let terminal = status == "superseded" || status == "failed";
                if !terminal || snapshot.opt_timestamp("offers_purged_at")?.is_some() {
                    return Ok(PurgeOutcome::Skipped);
                }
                // Comparison rows go with their offers (ON DELETE CASCADE).
                let offers = SqlRuntime::execute(
                    SqlExec::Tx(tx),
                    PURGE_BATCH_SQL,
                    &[SqlArg::Text(target.snapshot_id.clone()), SqlArg::I64(batch)],
                )
                .await?;
                // Less than a full batch means none is left, including a
                // snapshot that never had an offer.
                let finished = offers < full_batch;
                if finished {
                    SqlRuntime::execute(
                        SqlExec::Tx(tx),
                        "UPDATE ps_catalog_source_snapshots SET offers_purged_at = {}
                          WHERE id = {} AND offers_purged_at IS NULL
                            AND status IN ('superseded', 'failed')",
                        &[
                            time_arg(postgres, now),
                            SqlArg::Text(target.snapshot_id.clone()),
                        ],
                    )
                    .await?;
                }
                Ok(PurgeOutcome::Deleted { offers, finished })
            })
        })
        .await
    }

    async fn prune_snapshot_summaries(&self, source_id: &str) -> AppResult<u64> {
        // Read first: a pass with nothing to prune writes nothing.
        let any = SqlRuntime::fetch_optional(
            self.datastore.read_exec(),
            PRUNABLE_SUMMARIES_SQL,
            &summary_args(source_id, 1),
        )
        .await?;
        if any.is_none() {
            return Ok(0);
        }
        let source_id = source_id.to_owned();
        SqlRuntime::run_in_transaction(&self.datastore, "prune_catalog_summaries", move |tx| {
            let source_id = source_id.clone();
            Box::pin(async move {
                if lock_source(tx, &source_id, "id").await?.is_none() {
                    return Ok(0);
                }
                SqlRuntime::execute(
                    SqlExec::Tx(tx),
                    &format!(
                        "DELETE FROM ps_catalog_source_snapshots WHERE id IN ({PRUNABLE_SUMMARIES_SQL})"
                    ),
                    &summary_args(&source_id, SUMMARY_PRUNE_BATCH),
                )
                .await
            })
        })
        .await
    }

    async fn next_source_with_prunable_summaries(
        &self,
        after_source_id: Option<String>,
    ) -> AppResult<Option<String>> {
        let row = SqlRuntime::fetch_optional(
            self.datastore.read_exec(),
            NEXT_SOURCE_WITH_PRUNABLE_SUMMARIES_SQL,
            &[
                SqlArg::Text(after_source_id.unwrap_or_default()),
                SqlArg::I64(SNAPSHOTS_RETAINED_PER_SOURCE - 1),
            ],
        )
        .await?;
        row.map(|row| row.text("id")).transpose()
    }
}
