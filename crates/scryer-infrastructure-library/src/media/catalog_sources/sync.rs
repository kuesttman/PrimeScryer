//! The sync of a snapshot (DOMAIN-MODEL section 8): startup recovery, claim,
//! offer batches, activation and failure.

use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};
use scryer_application::catalog_sources::accounts::{
    PROVIDER_CHECK_SECONDS, PROVIDER_RECHECK_SECONDS,
};
use scryer_application::catalog_sources::domain::{
    MAX_ENTRIES_PER_SNAPSHOT, MAX_REJECTIONS_JSON_BYTES, check_id, known_reason,
};
use scryer_application::catalog_sources::ports::{
    ActivationOutcome, CatalogSnapshotSyncRepository, ClaimOutcome, ClaimedSnapshot,
    FAILURE_BACKOFF_WINDOW, FailureOutcome, MAX_OFFER_BATCH, OfferBatchOutcome, RecoveryReport,
    SnapshotActivation, SnapshotClaim, SnapshotCounts, SnapshotFailure, failure_backoff_seconds,
};
use scryer_application::catalog_sources::{
    CatalogOfferWrite, OfferKey, SyncInterval, SyncTrigger, refusal,
};
use scryer_application::{AppError, AppResult};

use super::accounts::accounts_in_tx;
use super::{CatalogSourceStore, is_postgres_tx, lock_source, narrow_int, time_arg};
use crate::media::id_list_statements::{id_list_statements, max_binds};
use crate::queries::sql_runtime::{SqlArg, SqlExec, SqlRuntime, SqlTx};

/// Columns of one offer row, in bind order.
const OFFER_INSERT_COLUMNS: &str = "id, snapshot_id, source_id, ordinal, offer_key, key_version,
    duplicate_ordinal, kind, title_raw, title_normalized, year, season_number, episode_number,
    group_title, tvg_id, tvg_name, resolution, video_codec, audio_hints_json";

/// Binds per offer row.
const OFFER_ROW_BINDS: usize = 19;

// A full batch is one statement under SQLite's 32 766 and PostgreSQL's
// 65 535 bind limits.
const _: () = assert!(MAX_OFFER_BATCH * OFFER_ROW_BINDS < 32_766);

/// Whether anything is left to recover: a `building` snapshot (served by
/// `ps_idx_catalog_snapshots_one_building`) or an active snapshot with a
/// `running` comparison (served by `ps_idx_catalog_snapshots_one_active`).
const RECOVERY_PENDING_SQL: &str = "SELECT
    EXISTS (SELECT 1 FROM ps_catalog_source_snapshots WHERE status = 'building') AS building,
    EXISTS (SELECT 1 FROM ps_catalog_source_snapshots
             WHERE status = 'active' AND comparison_status = 'running') AS running";

/// The sources with a `building` snapshot or a `running` comparison, in id
/// order. The recovery takes their source lock and recovers only them.
const RECOVERY_SOURCES_SQL: &str = "SELECT id FROM ps_catalog_sources WHERE id IN (
         SELECT source_id FROM ps_catalog_source_snapshots WHERE status = 'building'
         UNION
         SELECT source_id FROM ps_catalog_source_snapshots
          WHERE status = 'active' AND comparison_status = 'running')
      ORDER BY id";

/// Sources recovered per statement when the locked list outgrows one.
const RECOVERY_CHUNK: usize = 1_000;

/// The source's building snapshot, served by
/// `ps_idx_catalog_snapshots_one_building`.
const BUILDING_SNAPSHOT_SQL: &str = "SELECT id FROM ps_catalog_source_snapshots
    WHERE source_id = {} AND status = 'building'";

/// Fails an orphaned building snapshot, by compare-and-set on `building`.
const INTERRUPT_SNAPSHOT_SQL: &str = "UPDATE ps_catalog_source_snapshots SET status = 'failed',
    failure_reason = {}, completed_at = {}
    WHERE id = {} AND source_id = {} AND status = 'building'";

/// The six non-interrupted snapshots before a failed one, newest first, served
/// by `UNIQUE (source_id, generation)`. Interrupted snapshots
/// (`CATALOG_SOURCE_SYNC_INTERRUPTED`) are not source failures and do not
/// increment consecutive-failure backoff.
const PREVIOUS_STATUSES_SQL: &str = "SELECT status FROM ps_catalog_source_snapshots
    WHERE source_id = {} AND generation < {}
      AND (failure_reason IS NULL OR failure_reason <> 'CATALOG_SOURCE_SYNC_INTERRUPTED')
    ORDER BY generation DESC LIMIT {}";

fn invalid(field: &str) -> AppError {
    AppError::Repository(format!("catalog sources: {field} is outside its domain"))
}

fn check_ids(source_id: &str, snapshot_id: &str) -> AppResult<()> {
    check_id("source_id", source_id).map_err(|_| invalid("source_id"))?;
    check_id("snapshot_id", snapshot_id).map_err(|_| invalid("snapshot_id"))
}

/// The counts a snapshot stores, checked against their columns.
fn check_counts(counts: &SnapshotCounts) -> AppResult<()> {
    for (field, value) in [
        ("entries_read", counts.entries_read),
        ("entries_accepted", counts.entries_accepted),
        ("entries_rejected", counts.entries_rejected),
        ("duplicate_entries", counts.duplicate_entries),
        ("bytes_read", counts.bytes_read),
    ] {
        if value < 0 {
            return Err(invalid(field));
        }
    }
    if counts.entries_accepted > MAX_ENTRIES_PER_SNAPSHOT {
        return Err(invalid("entries_accepted"));
    }
    if counts.rejections.to_json().len() > MAX_REJECTIONS_JSON_BYTES {
        return Err(invalid("rejections_json"));
    }
    Ok(())
}

fn add_seconds(now: DateTime<Utc>, seconds: i64) -> AppResult<DateTime<Utc>> {
    now.checked_add_signed(TimeDelta::seconds(seconds))
        .ok_or_else(|| invalid("next_sync_at"))
}

/// The status and URL revision of a snapshot of the source, read after the
/// source lock.
struct SnapshotHead {
    status: String,
    generation: i64,
    url_revision: i64,
}

async fn snapshot_head(
    tx: &mut SqlTx<'_>,
    source_id: &str,
    snapshot_id: &str,
) -> AppResult<Option<SnapshotHead>> {
    let row = SqlRuntime::fetch_optional(
        SqlExec::Tx(tx),
        "SELECT status, generation, url_revision FROM ps_catalog_source_snapshots
          WHERE id = {} AND source_id = {}",
        &[
            SqlArg::Text(snapshot_id.to_owned()),
            SqlArg::Text(source_id.to_owned()),
        ],
    )
    .await?;
    row.map(|row| {
        Ok(SnapshotHead {
            status: row.text("status")?,
            generation: row.i64("generation")?,
            url_revision: row.i64("url_revision")?,
        })
    })
    .transpose()
}

/// The source columns the terminals of a sync read under the lock.
struct SourceHead {
    archived: bool,
    enabled: bool,
    url_revision: i64,
    interval_seconds: i64,
}

async fn lock_source_head(tx: &mut SqlTx<'_>, source_id: &str) -> AppResult<Option<SourceHead>> {
    let row = lock_source(
        tx,
        source_id,
        "archived_at, enabled, url_revision, sync_interval_seconds",
    )
    .await?;
    row.map(|row| {
        Ok(SourceHead {
            archived: row.opt_timestamp("archived_at")?.is_some(),
            enabled: narrow_int(&row, "enabled")? != 0,
            url_revision: row.i64("url_revision")?,
            interval_seconds: narrow_int(&row, "sync_interval_seconds")?,
        })
    })
    .transpose()
}

/// The `{}` tuples of a multi-row insert of `rows` offers.
fn offer_values(rows: usize) -> String {
    let tuple = format!("({})", vec!["{}"; OFFER_ROW_BINDS].join(", "));
    vec![tuple.as_str(); rows].join(", ")
}

fn offer_binds(
    offer: &CatalogOfferWrite,
    source_id: &str,
    snapshot_id: &str,
    args: &mut Vec<SqlArg>,
) {
    let text = |value: Option<&str>| SqlArg::OptText(value.map(str::to_owned));
    args.extend([
        SqlArg::Text(uuid::Uuid::new_v4().to_string()),
        SqlArg::Text(snapshot_id.to_owned()),
        SqlArg::Text(source_id.to_owned()),
        SqlArg::I64(offer.ordinal()),
        SqlArg::Text(offer.offer_key().as_str().to_owned()),
        SqlArg::I64(offer.key_version()),
        SqlArg::I64(offer.duplicate_ordinal()),
        SqlArg::Text(offer.kind().as_str().to_owned()),
        SqlArg::Text(offer.title_raw().to_owned()),
        SqlArg::Text(offer.title_normalized().to_owned()),
        SqlArg::OptI64(offer.year()),
        SqlArg::OptI64(offer.season_number()),
        SqlArg::OptI64(offer.episode_number()),
        text(offer.group_title()),
        text(offer.tvg_id()),
        text(offer.tvg_name()),
        text(offer.resolution().map(|value| value.as_str())),
        text(offer.video_codec().map(|value| value.as_str())),
        SqlArg::Text(offer.audio_hints_json().to_owned()),
    ]);
}

#[async_trait]
impl CatalogSnapshotSyncRepository for CatalogSourceStore {
    async fn recover_interrupted(&self, now: DateTime<Utc>) -> AppResult<RecoveryReport> {
        let pending =
            SqlRuntime::fetch_optional(self.datastore.read_exec(), RECOVERY_PENDING_SQL, &[])
                .await?;
        let Some(pending) = pending else {
            return Ok(RecoveryReport::default());
        };
        if !pending.bool("building")? && !pending.bool("running")? {
            return Ok(RecoveryReport::default());
        }
        SqlRuntime::run_in_transaction(&self.datastore, "recover_catalog_snapshots", move |tx| {
            Box::pin(async move {
                let postgres = is_postgres_tx(tx);
                // The sources the recovery touches, in id order. PostgreSQL
                // takes their source lock; SQLite already holds the writer.
                // Only these sources are recovered: a source whose lock the
                // recovery did not take keeps its snapshots as they are.
                let lock_sql = if postgres {
                    format!("{RECOVERY_SOURCES_SQL} FOR UPDATE")
                } else {
                    RECOVERY_SOURCES_SQL.to_owned()
                };
                let locked = SqlRuntime::fetch_all(SqlExec::Tx(tx), &lock_sql, &[])
                    .await?
                    .iter()
                    .map(|row| row.text("id"))
                    .collect::<AppResult<Vec<String>>>()?;
                if locked.is_empty() {
                    return Ok(RecoveryReport::default());
                }
                let limit = max_binds(&SqlExec::Tx(tx));
                let (locked, per_statement) =
                    id_list_statements(&locked, 1, 2, limit, RECOVERY_CHUNK);
                let mut interrupted_snapshots = 0;
                let mut reset_comparisons = 0;
                for chunk in locked.chunks(per_statement) {
                    let placeholders = std::iter::repeat_n("{}", chunk.len())
                        .collect::<Vec<_>>()
                        .join(", ");
                    let mut args = vec![
                        SqlArg::Text(refusal::SYNC_INTERRUPTED.to_owned()),
                        time_arg(postgres, now),
                    ];
                    args.extend(chunk.iter().map(|id| SqlArg::Text(id.clone())));
                    interrupted_snapshots += SqlRuntime::execute(
                        SqlExec::Tx(tx),
                        &format!(
                            "UPDATE ps_catalog_source_snapshots SET status = 'failed',
                                 failure_reason = {{}}, completed_at = {{}}
                              WHERE status = 'building' AND source_id IN ({placeholders})"
                        ),
                        &args,
                    )
                    .await?;
                    let ids: Vec<SqlArg> =
                        chunk.iter().map(|id| SqlArg::Text(id.clone())).collect();
                    reset_comparisons += SqlRuntime::execute(
                        SqlExec::Tx(tx),
                        &format!(
                            "UPDATE ps_catalog_source_snapshots SET comparison_status = 'pending'
                              WHERE status = 'active' AND comparison_status = 'running'
                                AND source_id IN ({placeholders})"
                        ),
                        &ids,
                    )
                    .await?;
                }
                Ok(RecoveryReport {
                    interrupted_snapshots,
                    reset_comparisons,
                })
            })
        })
        .await
    }

    async fn claim_snapshot(
        &self,
        claim: SnapshotClaim,
        now: DateTime<Utc>,
    ) -> AppResult<ClaimOutcome> {
        check_ids(&claim.source_id, &claim.snapshot_id)?;
        SqlRuntime::run_in_transaction(&self.datastore, "claim_catalog_snapshot", move |tx| {
            let claim = claim.clone();
            Box::pin(async move {
                let postgres = is_postgres_tx(tx);
                let Some(row) = lock_source(
                    tx,
                    &claim.source_id,
                    "archived_at, enabled, url_revision, last_generation",
                )
                .await?
                else {
                    return Ok(ClaimOutcome::NotFound);
                };
                if row.opt_timestamp("archived_at")?.is_some() {
                    return Ok(ClaimOutcome::Archived);
                }
                if claim.trigger == SyncTrigger::Schedule && narrow_int(&row, "enabled")? == 0 {
                    return Ok(ClaimOutcome::Disabled);
                }
                // Under the source lock every claim is serialized, so this
                // read is exact. The caller holds the source's in-process
                // sync lock and one instance runs per database, so a
                // building snapshot here is an orphan its sync left behind:
                // it fails as interrupted, in this transaction.
                let building = SqlRuntime::fetch_optional(
                    SqlExec::Tx(tx),
                    BUILDING_SNAPSHOT_SQL,
                    &[SqlArg::Text(claim.source_id.clone())],
                )
                .await?;
                let interrupted_snapshot_id = match building {
                    Some(row) => {
                        let orphan = row.text("id")?;
                        SqlRuntime::execute(
                            SqlExec::Tx(tx),
                            INTERRUPT_SNAPSHOT_SQL,
                            &[
                                SqlArg::Text(refusal::SYNC_INTERRUPTED.to_owned()),
                                time_arg(postgres, now),
                                SqlArg::Text(orphan.clone()),
                                SqlArg::Text(claim.source_id.clone()),
                            ],
                        )
                        .await?;
                        Some(orphan)
                    }
                    None => None,
                };
                let url_revision = row.i64("url_revision")?;
                let accounts = if claim.trigger == SyncTrigger::Upload {
                    Vec::new()
                } else {
                    accounts_in_tx(tx, &claim.source_id).await?
                };
                let generation = row
                    .i64("last_generation")?
                    .checked_add(1)
                    .ok_or_else(|| invalid("last_generation"))?;
                SqlRuntime::execute(
                    SqlExec::Tx(tx),
                    "UPDATE ps_catalog_sources SET last_generation = {} WHERE id = {}",
                    &[
                        SqlArg::I64(generation),
                        SqlArg::Text(claim.source_id.clone()),
                    ],
                )
                .await?;
                // Any uniqueness conflict left here (a generation or an id
                // already used) is a repository error, never a sync in
                // progress.
                SqlRuntime::execute(
                    SqlExec::Tx(tx),
                    "INSERT INTO ps_catalog_source_snapshots (id, source_id, generation,
                             trigger_source, status, url_revision, started_at)
                         VALUES ({}, {}, {}, {}, 'building', {}, {})",
                    &[
                        SqlArg::Text(claim.snapshot_id.clone()),
                        SqlArg::Text(claim.source_id.clone()),
                        SqlArg::I64(generation),
                        SqlArg::Text(claim.trigger.as_str().to_owned()),
                        SqlArg::I64(url_revision),
                        time_arg(postgres, now),
                    ],
                )
                .await?;
                Ok(ClaimOutcome::Claimed(ClaimedSnapshot {
                    source_id: claim.source_id,
                    snapshot_id: claim.snapshot_id,
                    generation,
                    url_revision,
                    accounts,
                    interrupted_snapshot_id,
                }))
            })
        })
        .await
    }

    async fn write_offer_batch(
        &self,
        source_id: &str,
        snapshot_id: &str,
        offers: Vec<CatalogOfferWrite>,
    ) -> AppResult<OfferBatchOutcome> {
        check_ids(source_id, snapshot_id)?;
        if offers.len() > MAX_OFFER_BATCH {
            return Err(AppError::Repository(format!(
                "catalog sources: an offer batch holds at most {MAX_OFFER_BATCH} offers"
            )));
        }
        let mut args = Vec::with_capacity(offers.len() * OFFER_ROW_BINDS);
        for offer in &offers {
            offer_binds(offer, source_id, snapshot_id, &mut args);
        }
        let insert: Arc<str> = Arc::from(format!(
            "INSERT INTO ps_catalog_offers ({OFFER_INSERT_COLUMNS}) VALUES {}",
            offer_values(offers.len())
        ));
        let args: Arc<[SqlArg]> = Arc::from(args);
        let source_id = source_id.to_owned();
        let snapshot_id = snapshot_id.to_owned();
        SqlRuntime::run_in_transaction(&self.datastore, "write_catalog_offers", move |tx| {
            let insert = Arc::clone(&insert);
            let args = Arc::clone(&args);
            let source_id = source_id.clone();
            let snapshot_id = snapshot_id.clone();
            Box::pin(async move {
                if lock_source(tx, &source_id, "id").await?.is_none() {
                    return Ok(OfferBatchOutcome::NotBuilding);
                }
                let building = snapshot_head(tx, &source_id, &snapshot_id)
                    .await?
                    .is_some_and(|head| head.status == "building");
                if !building {
                    return Ok(OfferBatchOutcome::NotBuilding);
                }
                if args.is_empty() {
                    return Ok(OfferBatchOutcome::Written { rows: 0 });
                }
                let rows = SqlRuntime::execute(SqlExec::Tx(tx), &insert, &args).await?;
                Ok(OfferBatchOutcome::Written { rows })
            })
        })
        .await
    }

    async fn reset_building_offers(
        &self,
        source_id: &str,
        snapshot_id: &str,
    ) -> AppResult<OfferBatchOutcome> {
        check_ids(source_id, snapshot_id)?;
        let source_id = source_id.to_owned();
        let snapshot_id = snapshot_id.to_owned();
        SqlRuntime::run_in_transaction(&self.datastore, "reset_building_offers", move |tx| {
            let source_id = source_id.clone();
            let snapshot_id = snapshot_id.clone();
            Box::pin(async move {
                if lock_source(tx, &source_id, "id").await?.is_none()
                    || snapshot_head(tx, &source_id, &snapshot_id)
                        .await?
                        .is_none_or(|head| head.status != "building")
                {
                    return Ok(OfferBatchOutcome::NotBuilding);
                }
                let rows = SqlRuntime::execute(
                    SqlExec::Tx(tx),
                    "DELETE FROM ps_catalog_offers WHERE snapshot_id = {} AND source_id = {}",
                    &[SqlArg::Text(snapshot_id), SqlArg::Text(source_id)],
                )
                .await?;
                Ok(OfferBatchOutcome::Written { rows })
            })
        })
        .await
    }

    async fn activate_snapshot(
        &self,
        activation: SnapshotActivation,
        now: DateTime<Utc>,
    ) -> AppResult<ActivationOutcome> {
        check_ids(&activation.source_id, &activation.snapshot_id)?;
        check_counts(&activation.counts)?;
        OfferKey::parse(&activation.key_fingerprint).map_err(|_| invalid("key_fingerprint"))?;
        SqlRuntime::run_in_transaction(&self.datastore, "activate_catalog_snapshot", move |tx| {
            let activation = activation.clone();
            Box::pin(async move {
                let postgres = is_postgres_tx(tx);
                let source_id = SqlArg::Text(activation.source_id.clone());
                let Some(source) = lock_source_head(tx, &activation.source_id).await? else {
                    return Ok(ActivationOutcome::NotBuilding);
                };
                let Some(snapshot) =
                    snapshot_head(tx, &activation.source_id, &activation.snapshot_id).await?
                else {
                    return Ok(ActivationOutcome::NotBuilding);
                };
                if snapshot.status != "building" {
                    return Ok(ActivationOutcome::NotBuilding);
                }
                if source.archived {
                    return Ok(ActivationOutcome::Archived);
                }
                if snapshot.url_revision != source.url_revision {
                    return Ok(ActivationOutcome::Superseded);
                }
                SqlRuntime::execute(
                    SqlExec::Tx(tx),
                    "UPDATE ps_catalog_source_snapshots SET status = 'superseded',
                         superseded_at = {}
                      WHERE source_id = {} AND status = 'active'",
                    &[time_arg(postgres, now), source_id.clone()],
                )
                .await?;
                let counts = &activation.counts;
                let activated = SqlRuntime::execute(
                    SqlExec::Tx(tx),
                    "UPDATE ps_catalog_source_snapshots SET status = 'active',
                         entries_read = {}, entries_accepted = {}, entries_rejected = {},
                         rejections_json = {}, duplicate_entries = {}, bytes_read = {},
                         key_fingerprint = {}, completed_at = {}, activated_at = {},
                         comparison_status = 'pending'
                      WHERE id = {} AND status = 'building'",
                    &[
                        SqlArg::I64(counts.entries_read),
                        SqlArg::I64(counts.entries_accepted),
                        SqlArg::I64(counts.entries_rejected),
                        SqlArg::Text(counts.rejections.to_json()),
                        SqlArg::I64(counts.duplicate_entries),
                        SqlArg::I64(counts.bytes_read),
                        SqlArg::Text(activation.key_fingerprint.clone()),
                        time_arg(postgres, now),
                        time_arg(postgres, now),
                        SqlArg::Text(activation.snapshot_id.clone()),
                    ],
                )
                .await?;
                if activated != 1 {
                    // Rolls the supersede back with it.
                    return Err(AppError::Repository(
                        "catalog sources: the building snapshot changed under the source lock"
                            .to_owned(),
                    ));
                }
                let next_sync_at = if source.enabled {
                    Some(add_seconds(now, source.interval_seconds)?)
                } else {
                    None
                };
                let (schedule, mut args) = match next_sync_at {
                    Some(next) => (", next_sync_at = {}", vec![time_arg(postgres, next)]),
                    None => ("", Vec::new()),
                };
                let mut all = vec![
                    time_arg(postgres, now),
                    SqlArg::I64(snapshot.generation),
                    SqlArg::I64(counts.entries_accepted),
                    SqlArg::I64(counts.entries_rejected),
                ];
                all.append(&mut args);
                all.push(source_id);
                SqlRuntime::execute(
                    SqlExec::Tx(tx),
                    &format!(
                        "UPDATE ps_catalog_sources SET last_sync_at = {{}},
                             last_sync_outcome = 'activated', last_sync_reason = NULL,
                             last_sync_generation = {{}}, last_sync_entries_accepted = {{}},
                             last_sync_entries_rejected = {{}}{schedule}
                          WHERE id = {{}}"
                    ),
                    &all,
                )
                .await?;
                Ok(ActivationOutcome::Activated {
                    generation: snapshot.generation,
                    next_sync_at,
                })
            })
        })
        .await
    }

    async fn fail_snapshot(
        &self,
        failure: SnapshotFailure,
        now: DateTime<Utc>,
    ) -> AppResult<FailureOutcome> {
        check_ids(&failure.source_id, &failure.snapshot_id)?;
        check_counts(&failure.counts)?;
        let reason = known_reason(failure.reason).ok_or_else(|| invalid("failure_reason"))?;
        SqlRuntime::run_in_transaction(&self.datastore, "fail_catalog_snapshot", move |tx| {
            let failure = failure.clone();
            Box::pin(async move {
                let postgres = is_postgres_tx(tx);
                let source_id = SqlArg::Text(failure.source_id.clone());
                let Some(source) = lock_source_head(tx, &failure.source_id).await? else {
                    return Ok(FailureOutcome::NotBuilding);
                };
                let Some(snapshot) =
                    snapshot_head(tx, &failure.source_id, &failure.snapshot_id).await?
                else {
                    return Ok(FailureOutcome::NotBuilding);
                };
                let counts = &failure.counts;
                let failed = SqlRuntime::execute(
                    SqlExec::Tx(tx),
                    "UPDATE ps_catalog_source_snapshots SET status = 'failed',
                         failure_reason = {}, completed_at = {}, entries_read = {},
                         entries_accepted = {}, entries_rejected = {}, bytes_read = {}
                      WHERE id = {} AND status = 'building'",
                    &[
                        SqlArg::Text(reason.to_owned()),
                        time_arg(postgres, now),
                        SqlArg::I64(counts.entries_read),
                        SqlArg::I64(counts.entries_accepted),
                        SqlArg::I64(counts.entries_rejected),
                        SqlArg::I64(counts.bytes_read),
                        SqlArg::Text(failure.snapshot_id.clone()),
                    ],
                )
                .await?;
                if failed != 1 {
                    return Ok(FailureOutcome::NotBuilding);
                }
                // An orderly interruption (`CATALOG_SOURCE_SYNC_INTERRUPTED`)
                // is not a failure of the source: leave `ps_catalog_sources`
                // and `next_sync_at` untouched so the source stays due on the
                // next pass, while the incomplete snapshot enters existing
                // pruning as `failed`.
                if reason == refusal::SYNC_INTERRUPTED {
                    return Ok(FailureOutcome::Failed {
                        generation: snapshot.generation,
                        next_sync_at: None,
                    });
                }
                let schedule = !source.archived
                    && source.enabled
                    && source.url_revision == snapshot.url_revision;
                // A broken first file can mask a later, retryable refusal.
                // Keep the normal backoff if another account can still run.
                let wait_for_account_change = schedule && match reason {
                    refusal::NO_ELIGIBLE_ACCOUNT => true,
                    refusal::FILE_UPLOAD_REQUIRED => {
                        let other = SqlRuntime::fetch_optional(
                            SqlExec::Tx(tx),
                            "SELECT a.id FROM ps_catalog_source_accounts a
                             WHERE a.source_id = {} AND a.enabled = 1
                               AND a.url_encrypted IS NOT NULL
                               AND (a.provider_status IS NULL OR a.provider_status NOT IN ('blocked', 'expired'))
                               AND (COALESCE(a.expires_at, a.provider_expires_at) IS NULL
                                    OR COALESCE(a.expires_at, a.provider_expires_at) > {})
                             LIMIT 1",
                            &[source_id.clone(), time_arg(postgres, now)],
                        ).await?;
                        other.is_none()
                    }
                    _ => false,
                };
                let next_sync_at = if wait_for_account_change {
                    // A provider suspension or expiry can be lifted without an
                    // operator edit. Reuse the existing schedule for the next check.
                    let earliest = SqlRuntime::fetch_optional(
                        SqlExec::Tx(tx),
                        "SELECT MIN(checked_at) AS last_check,
                                MIN(CASE WHEN provider_status IN ('blocked', 'expired')
                                          OR provider_expires_at <= {} THEN checked_at END) AS urgent_check
                         FROM ps_catalog_source_accounts
                         WHERE source_id = {} AND enabled = 1 AND url_encrypted IS NOT NULL
                           AND provider_status IS NOT NULL
                           AND (expires_origin IS NULL OR expires_origin <> 'manual' OR expires_at > {})",
                        &[time_arg(postgres, now), source_id.clone(), time_arg(postgres, now)],
                    ).await?;
                    let row = earliest.ok_or_else(|| invalid("checked_at"))?;
                    let normal = row.opt_timestamp("last_check")?
                        .map(|at| add_seconds(at, PROVIDER_CHECK_SECONDS)).transpose()?;
                    let urgent = row.opt_timestamp("urgent_check")?
                        .map(|at| add_seconds(at, PROVIDER_RECHECK_SECONDS)).transpose()?;
                    normal.into_iter().chain(urgent).min()
                } else if schedule {
                    let previous = SqlRuntime::fetch_all(
                        SqlExec::Tx(tx),
                        PREVIOUS_STATUSES_SQL,
                        &[
                            source_id.clone(),
                            SqlArg::I64(snapshot.generation),
                            SqlArg::I64(FAILURE_BACKOFF_WINDOW),
                        ],
                    )
                    .await?;
                    let statuses = previous
                        .iter()
                        .map(|row| row.text("status"))
                        .collect::<AppResult<Vec<_>>>()?;
                    let consecutive = statuses
                        .iter()
                        .take_while(|status| status.as_str() == "failed")
                        .count();
                    let consecutive =
                        i64::try_from(consecutive).map_err(|_| invalid("consecutive_failures"))?;
                    let interval = SyncInterval::new(source.interval_seconds)
                        .map_err(|_| invalid("sync_interval_seconds"))?;
                    Some(add_seconds(
                        now,
                        failure_backoff_seconds(interval, consecutive),
                    )?)
                } else {
                    None
                };
                let (schedule_set, mut schedule_args) = match next_sync_at {
                    Some(next) => (", next_sync_at = {}", vec![time_arg(postgres, next)]),
                    None if wait_for_account_change => (", next_sync_at = NULL", Vec::new()),
                    None => ("", Vec::new()),
                };
                let mut args = vec![
                    time_arg(postgres, now),
                    SqlArg::Text(reason.to_owned()),
                    SqlArg::I64(snapshot.generation),
                    SqlArg::I64(counts.entries_accepted),
                    SqlArg::I64(counts.entries_rejected),
                ];
                args.append(&mut schedule_args);
                args.push(source_id);
                SqlRuntime::execute(
                    SqlExec::Tx(tx),
                    &format!(
                        "UPDATE ps_catalog_sources SET last_sync_at = {{}},
                             last_sync_outcome = 'failed', last_sync_reason = {{}},
                             last_sync_generation = {{}}, last_sync_entries_accepted = {{}},
                             last_sync_entries_rejected = {{}}{schedule_set}
                          WHERE id = {{}}"
                    ),
                    &args,
                )
                .await?;
                Ok(FailureOutcome::Failed {
                    generation: snapshot.generation,
                    next_sync_at,
                })
            })
        })
        .await
    }
}
