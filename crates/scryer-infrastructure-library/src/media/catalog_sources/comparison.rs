//! The comparison round (DOMAIN-MODEL section 8, "Comparar" and "Recalcular
//! a pedido"): the due snapshots, starting or continuing a round, reading a
//! batch, writing it, closing the round and requesting a recompute.
//!
//! Every write of a round is a compare-and-set on the snapshot's
//! `(status, comparison_status, comparison_run, comparison_cursor)`, under
//! the source lock. A decision, a recompute, a new activation or the startup
//! recovery moves one of them, so the round's next write changes no row and
//! the round ends without writing anything.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use scryer_application::catalog_sources::comparison_ports::{
    BatchDecision, BatchWriteOutcome, COMPARISON_BATCH, CatalogComparisonRepository,
    ComparisonBatch, ComparisonBatchWrite, ComparisonOffer, ComparisonRound,
    MAX_PENDING_COMPARISONS, PendingComparison, RecomputeOutcome, RoundCompletion, RoundFailure,
    RoundStart, VerdictCounts,
};
use scryer_application::catalog_sources::domain::{
    MAX_ENTRIES_PER_SNAPSHOT, MAX_POLICY_VERSION_CHARS, check_id,
};
use scryer_application::catalog_sources::{
    CatalogMatch, ComparePolicy, ComparisonStatus, MatchCandidate, OfferKey, OfferKind,
    POLICY_VERSION, Resolution, ReviewDecision, refusal,
};
use scryer_application::{AppError, AppResult};

use super::{
    CatalogSourceStore, is_postgres_tx, lock_source, narrow_int, opt_narrow_int, time_arg,
    unreadable,
};
use crate::queries::sql_runtime::{SqlArg, SqlExec, SqlRow, SqlRuntime, SqlTx};

/// The active snapshots with a due comparison, by source, served by
/// `ps_idx_catalog_snapshots_one_active`: `pending`, `running`, or `complete`
/// under an older comparison policy version.
pub(super) const PENDING_SQL: &str = "SELECT source_id, id, comparison_status
      FROM ps_catalog_source_snapshots
     WHERE status = 'active'
       AND (
           comparison_status IN ('pending', 'running')
           OR (
               comparison_status = 'complete'
               AND (comparison_policy_version IS NULL OR comparison_policy_version <> {})
           )
       )
     ORDER BY source_id LIMIT {}";

/// The comparison of the snapshot, if it is the source's active one.
const ACTIVE_COMPARISON_SQL: &str = "SELECT comparison_status, comparison_run, comparison_cursor,
           comparison_policy_version
      FROM ps_catalog_source_snapshots
     WHERE id = {} AND source_id = {} AND status = 'active'";

/// Step 1, a new round from `pending`.
const START_ROUND_SQL: &str = "UPDATE ps_catalog_source_snapshots
       SET comparison_status = 'running', comparison_run = comparison_run + 1,
           comparison_cursor = 0, owned_count = 0, missing_count = 0,
           version_differs_count = 0, not_in_catalog_count = 0, uncertain_count = 0,
           comparison_failure_reason = NULL
     WHERE id = {} AND status = 'active' AND comparison_status = 'pending'";

/// Step 1, a new round from a `complete` snapshot computed under an older
/// comparison policy version.
const START_STALE_POLICY_ROUND_SQL: &str = "UPDATE ps_catalog_source_snapshots
       SET comparison_status = 'running', comparison_run = comparison_run + 1,
           comparison_cursor = 0, owned_count = 0, missing_count = 0,
           version_differs_count = 0, not_in_catalog_count = 0, uncertain_count = 0,
           comparison_failure_reason = NULL
     WHERE id = {} AND status = 'active' AND comparison_status = 'complete'
       AND (comparison_policy_version IS NULL OR comparison_policy_version <> {})";

/// Step 2, the offers after the cursor, served by
/// `UNIQUE (snapshot_id, ordinal)`. Only the columns the comparison and the
/// comparison row read.
pub(super) const BATCH_OFFERS_SQL: &str = "SELECT id, snapshot_id, ordinal, offer_key, kind,
           title_normalized, year, season_number, episode_number, tvg_id, resolution
      FROM ps_catalog_offers
     WHERE snapshot_id = {} AND ordinal > {}
     ORDER BY ordinal LIMIT {}";

/// The compare-and-set every write of a round starts with: the snapshot is
/// still active and running this round at this cursor.
const ROUND_CAS: &str = "id = {} AND source_id = {} AND status = 'active'
       AND comparison_status = 'running' AND comparison_run = {} AND comparison_cursor = {}";

/// Step 4: the round closes as `complete` only while it is current and its
/// cursor has passed every offer of the snapshot. The offer probe is served
/// by `UNIQUE (snapshot_id, ordinal)`. Binds: completion time, policy
/// version, [`cas_args`], then the snapshot id and the cursor again.
pub(super) fn complete_round_sql() -> String {
    format!(
        "UPDATE ps_catalog_source_snapshots SET comparison_status = 'complete',
             comparison_completed_at = {{}}, comparison_policy_version = {{}}
          WHERE {ROUND_CAS}
            AND NOT EXISTS (SELECT 1 FROM ps_catalog_offers o
                             WHERE o.snapshot_id = {{}} AND o.ordinal > {{}})"
    )
}

/// Columns of one comparison row, in bind order.
const MATCH_COLUMNS: &str = "offer_id, snapshot_id, comparison_run, offer_key, sort_key, verdict,
    reason_code, confidence, target_title_id, target_episode_id, target_facet, candidates_json,
    decision, in_plan, in_review, policy_version, computed_at";

/// Binds per comparison row.
const MATCH_ROW_BINDS: usize = 17;

// A full batch is one statement under SQLite's 32 766 and PostgreSQL's
// 65 535 bind limits, and so is the read of its decisions.
const _: () = assert!(COMPARISON_BATCH * MATCH_ROW_BINDS < 32_766);
const _: () = assert!(COMPARISON_BATCH + 1 < 32_766);

/// A comparison row written again by a later round replaces the earlier one.
const MATCH_UPSERT: &str = " ON CONFLICT (offer_id) DO UPDATE SET
    snapshot_id = excluded.snapshot_id, comparison_run = excluded.comparison_run,
    offer_key = excluded.offer_key, sort_key = excluded.sort_key, verdict = excluded.verdict,
    reason_code = excluded.reason_code, confidence = excluded.confidence,
    target_title_id = excluded.target_title_id, target_episode_id = excluded.target_episode_id,
    target_facet = excluded.target_facet, candidates_json = excluded.candidates_json,
    decision = excluded.decision, in_plan = excluded.in_plan, in_review = excluded.in_review,
    policy_version = excluded.policy_version, computed_at = excluded.computed_at";

fn invalid(field: &str) -> AppError {
    AppError::Repository(format!("catalog sources: {field} is outside its domain"))
}

fn check_ids(source_id: &str, snapshot_id: &str) -> AppResult<()> {
    check_id("source_id", source_id).map_err(|_| invalid("source_id"))?;
    check_id("snapshot_id", snapshot_id).map_err(|_| invalid("snapshot_id"))
}

fn check_round(round: &ComparisonRound) -> AppResult<()> {
    check_ids(&round.source_id, &round.snapshot_id)?;
    if round.run < 1 {
        return Err(invalid("comparison_run"));
    }
    if !(0..=MAX_ENTRIES_PER_SNAPSHOT).contains(&round.cursor) {
        return Err(invalid("comparison_cursor"));
    }
    Ok(())
}

/// The arguments of [`ROUND_CAS`].
fn cas_args(round: &ComparisonRound) -> [SqlArg; 4] {
    [
        SqlArg::Text(round.snapshot_id.clone()),
        SqlArg::Text(round.source_id.clone()),
        SqlArg::I64(round.run),
        SqlArg::I64(round.cursor),
    ]
}

/// The decisions on `keys`, served by the primary key of
/// `ps_catalog_review_decisions`. `keys` holds at most one batch of distinct
/// keys, so the read is one statement.
pub(super) fn batch_decisions_statement(
    source_id: &str,
    keys: &BTreeSet<&OfferKey>,
) -> (String, Vec<SqlArg>) {
    let placeholders = vec!["{}"; keys.len()].join(", ");
    let mut args = Vec::with_capacity(keys.len() + 1);
    args.push(SqlArg::Text(source_id.to_owned()));
    args.extend(keys.iter().map(|key| SqlArg::Text(key.as_str().to_owned())));
    (
        format!(
            "SELECT offer_key, decision, target_title_id, target_episode_id
               FROM ps_catalog_review_decisions
              WHERE source_id = {{}} AND offer_key IN ({placeholders})"
        ),
        args,
    )
}

fn comparison_offer_from_row(row: &SqlRow) -> AppResult<ComparisonOffer> {
    let offer_key =
        OfferKey::parse(&row.text("offer_key")?).map_err(|_| unreadable("offer_key"))?;
    let kind = OfferKind::parse(&row.text("kind")?).ok_or_else(|| unreadable("kind"))?;
    let resolution = row
        .opt_text("resolution")?
        .map(|value| Resolution::parse(&value).ok_or_else(|| unreadable("resolution")))
        .transpose()?;
    Ok(ComparisonOffer {
        id: row.text("id")?,
        snapshot_id: row.text("snapshot_id")?,
        ordinal: narrow_int(row, "ordinal")?,
        offer_key,
        kind,
        title_normalized: row.text("title_normalized")?,
        year: opt_narrow_int(row, "year")?,
        season_number: opt_narrow_int(row, "season_number")?,
        episode_number: opt_narrow_int(row, "episode_number")?,
        tvg_id: row.opt_text("tvg_id")?,
        resolution,
    })
}

fn batch_decision_from_row(row: &SqlRow) -> AppResult<BatchDecision> {
    let offer_key =
        OfferKey::parse(&row.text("offer_key")?).map_err(|_| unreadable("offer_key"))?;
    let decision =
        ReviewDecision::parse(&row.text("decision")?).ok_or_else(|| unreadable("decision"))?;
    Ok(BatchDecision {
        offer_key,
        decision,
        target_title_id: row.opt_text("target_title_id")?,
        target_episode_id: row.opt_text("target_episode_id")?,
    })
}

/// The `{}` tuples of a multi-row insert of `rows` comparison rows.
fn match_values(rows: usize) -> String {
    let tuple = format!("({})", vec!["{}"; MATCH_ROW_BINDS].join(", "));
    vec![tuple.as_str(); rows].join(", ")
}

fn match_binds(row: &CatalogMatch, postgres: bool, args: &mut Vec<SqlArg>) -> AppResult<()> {
    let candidates =
        MatchCandidate::encode_all(&row.candidates).map_err(|_| invalid("candidates_json"))?;
    args.extend([
        SqlArg::Text(row.offer_id.clone()),
        SqlArg::Text(row.snapshot_id.clone()),
        SqlArg::I64(row.comparison_run),
        SqlArg::Text(row.offer_key.as_str().to_owned()),
        SqlArg::Text(row.sort_key.clone()),
        SqlArg::Text(row.verdict.as_str().to_owned()),
        SqlArg::OptText(row.reason_code.map(str::to_owned)),
        SqlArg::I64(row.confidence),
        SqlArg::OptText(row.target_title_id.clone()),
        SqlArg::OptText(row.target_episode_id.clone()),
        SqlArg::OptText(row.target_facet.clone()),
        SqlArg::Text(candidates),
        SqlArg::OptText(row.decision.map(|decision| decision.as_str().to_owned())),
        SqlArg::I64(i64::from(row.in_plan)),
        SqlArg::I64(i64::from(row.in_review)),
        SqlArg::Text(row.policy_version.clone()),
        time_arg(postgres, row.computed_at),
    ]);
    Ok(())
}

/// The rows of a batch, checked against the round before any bind: each is
/// in the domain, of the round and its snapshot, and of a distinct offer.
fn check_batch(batch: &ComparisonBatchWrite) -> AppResult<()> {
    check_round(&batch.round)?;
    if batch.rows.is_empty() || batch.rows.len() > COMPARISON_BATCH {
        return Err(AppError::Repository(format!(
            "catalog sources: a comparison batch holds 1 to {COMPARISON_BATCH} rows"
        )));
    }
    if batch.last_ordinal <= batch.round.cursor || batch.last_ordinal > MAX_ENTRIES_PER_SNAPSHOT {
        return Err(invalid("comparison_cursor"));
    }
    let mut offers = BTreeSet::new();
    for row in &batch.rows {
        row.validate().map_err(|_| invalid("comparison row"))?;
        if row.snapshot_id != batch.round.snapshot_id {
            return Err(invalid("snapshot_id"));
        }
        if row.comparison_run != batch.round.run {
            return Err(invalid("comparison_run"));
        }
        if !offers.insert(row.offer_id.as_str()) {
            return Err(invalid("offer_id"));
        }
    }
    Ok(())
}

async fn snapshot_counts(tx: &mut SqlTx<'_>, snapshot_id: &str) -> AppResult<VerdictCounts> {
    let row = SqlRuntime::fetch_optional(
        SqlExec::Tx(tx),
        "SELECT owned_count, missing_count, version_differs_count, not_in_catalog_count,
                uncertain_count
           FROM ps_catalog_source_snapshots WHERE id = {}",
        &[SqlArg::Text(snapshot_id.to_owned())],
    )
    .await?
    .ok_or_else(|| {
        AppError::Repository("catalog sources: the completed snapshot vanished".to_owned())
    })?;
    Ok(VerdictCounts {
        owned: row.i64("owned_count")?,
        missing: row.i64("missing_count")?,
        version_differs: row.i64("version_differs_count")?,
        not_in_catalog: row.i64("not_in_catalog_count")?,
        uncertain: row.i64("uncertain_count")?,
    })
}

#[async_trait]
impl CatalogComparisonRepository for CatalogSourceStore {
    async fn pending_comparisons(&self) -> AppResult<Vec<PendingComparison>> {
        let rows = SqlRuntime::fetch_all(
            self.datastore.read_exec(),
            PENDING_SQL,
            &[
                SqlArg::Text(POLICY_VERSION.to_owned()),
                SqlArg::I64(MAX_PENDING_COMPARISONS),
            ],
        )
        .await?;
        rows.iter()
            .map(|row| {
                Ok(PendingComparison {
                    source_id: row.text("source_id")?,
                    snapshot_id: row.text("id")?,
                    status: ComparisonStatus::parse(&row.text("comparison_status")?)
                        .ok_or_else(|| unreadable("comparison_status"))?,
                })
            })
            .collect()
    }

    async fn start_comparison_round(
        &self,
        source_id: &str,
        snapshot_id: &str,
    ) -> AppResult<RoundStart> {
        check_ids(source_id, snapshot_id)?;
        let source_id = source_id.to_owned();
        let snapshot_id = snapshot_id.to_owned();
        SqlRuntime::run_in_transaction(&self.datastore, "start_catalog_comparison", move |tx| {
            let source_id = source_id.clone();
            let snapshot_id = snapshot_id.clone();
            Box::pin(async move {
                if lock_source(tx, &source_id, "id").await?.is_none() {
                    return Ok(RoundStart::NotDue);
                }
                let Some(row) = SqlRuntime::fetch_optional(
                    SqlExec::Tx(tx),
                    ACTIVE_COMPARISON_SQL,
                    &[
                        SqlArg::Text(snapshot_id.clone()),
                        SqlArg::Text(source_id.clone()),
                    ],
                )
                .await?
                else {
                    return Ok(RoundStart::NotDue);
                };
                let status = ComparisonStatus::parse(&row.text("comparison_status")?)
                    .ok_or_else(|| unreadable("comparison_status"))?;
                let run = row.i64("comparison_run")?;
                let policy_version = row.opt_text("comparison_policy_version")?;
                match status {
                    ComparisonStatus::Running => Ok(RoundStart::Continued(ComparisonRound {
                        source_id,
                        snapshot_id,
                        run,
                        cursor: row.i64("comparison_cursor")?,
                    })),
                    ComparisonStatus::Pending => {
                        let started = SqlRuntime::execute(
                            SqlExec::Tx(tx),
                            START_ROUND_SQL,
                            &[SqlArg::Text(snapshot_id.clone())],
                        )
                        .await?;
                        if started != 1 {
                            return Err(AppError::Repository(
                                "catalog sources: the pending comparison changed under the \
                                 source lock"
                                    .to_owned(),
                            ));
                        }
                        let run = run
                            .checked_add(1)
                            .ok_or_else(|| invalid("comparison_run"))?;
                        Ok(RoundStart::Started(ComparisonRound {
                            source_id,
                            snapshot_id,
                            run,
                            cursor: 0,
                        }))
                    }
                    ComparisonStatus::Complete
                        if policy_version.as_deref() != Some(POLICY_VERSION) =>
                    {
                        let started = SqlRuntime::execute(
                            SqlExec::Tx(tx),
                            START_STALE_POLICY_ROUND_SQL,
                            &[
                                SqlArg::Text(snapshot_id.clone()),
                                SqlArg::Text(POLICY_VERSION.to_owned()),
                            ],
                        )
                        .await?;
                        if started != 1 {
                            return Err(AppError::Repository(
                                "catalog sources: the stale comparison changed under the \
                                 source lock"
                                    .to_owned(),
                            ));
                        }
                        let run = run
                            .checked_add(1)
                            .ok_or_else(|| invalid("comparison_run"))?;
                        Ok(RoundStart::Started(ComparisonRound {
                            source_id,
                            snapshot_id,
                            run,
                            cursor: 0,
                        }))
                    }
                    ComparisonStatus::Complete | ComparisonStatus::Failed => Ok(RoundStart::NotDue),
                }
            })
        })
        .await
    }

    async fn read_comparison_batch(&self, round: &ComparisonRound) -> AppResult<ComparisonBatch> {
        check_round(round)?;
        let batch_size = i64::try_from(COMPARISON_BATCH).map_err(|_| invalid("batch size"))?;
        let offers = SqlRuntime::fetch_all(
            self.datastore.read_exec(),
            BATCH_OFFERS_SQL,
            &[
                SqlArg::Text(round.snapshot_id.clone()),
                SqlArg::I64(round.cursor),
                SqlArg::I64(batch_size),
            ],
        )
        .await?
        .iter()
        .map(comparison_offer_from_row)
        .collect::<AppResult<Vec<_>>>()?;
        if offers.is_empty() {
            return Ok(ComparisonBatch::default());
        }
        let keys: BTreeSet<&OfferKey> = offers.iter().map(|offer| &offer.offer_key).collect();
        let (sql, args) = batch_decisions_statement(&round.source_id, &keys);
        let decisions: BTreeMap<OfferKey, BatchDecision> =
            SqlRuntime::fetch_all(self.datastore.read_exec(), &sql, &args)
                .await?
                .iter()
                .map(|row| batch_decision_from_row(row).map(|row| (row.offer_key.clone(), row)))
                .collect::<AppResult<_>>()?;
        Ok(ComparisonBatch { offers, decisions })
    }

    async fn write_comparison_batch(
        &self,
        batch: ComparisonBatchWrite,
    ) -> AppResult<BatchWriteOutcome> {
        check_batch(&batch)?;
        let counts = VerdictCounts::of_rows(&batch.rows);
        let postgres = self.postgres();
        let mut rows = Vec::with_capacity(batch.rows.len() * MATCH_ROW_BINDS);
        for row in &batch.rows {
            match_binds(row, postgres, &mut rows)?;
        }
        let upsert: Arc<str> = Arc::from(format!(
            "INSERT INTO ps_catalog_matches ({MATCH_COLUMNS}) VALUES {}{MATCH_UPSERT}",
            match_values(batch.rows.len())
        ));
        let rows: Arc<[SqlArg]> = Arc::from(rows);
        let mut advance = vec![
            SqlArg::I64(batch.last_ordinal),
            SqlArg::I64(counts.owned),
            SqlArg::I64(counts.missing),
            SqlArg::I64(counts.version_differs),
            SqlArg::I64(counts.not_in_catalog),
            SqlArg::I64(counts.uncertain),
        ];
        advance.extend(cas_args(&batch.round));
        let advance: Arc<[SqlArg]> = Arc::from(advance);
        let round = batch.round;
        let last_ordinal = batch.last_ordinal;
        SqlRuntime::run_in_transaction(&self.datastore, "write_catalog_comparison", move |tx| {
            let upsert = Arc::clone(&upsert);
            let rows = Arc::clone(&rows);
            let advance = Arc::clone(&advance);
            let round = round.clone();
            Box::pin(async move {
                if lock_source(tx, &round.source_id, "id").await?.is_none() {
                    return Ok(BatchWriteOutcome::RoundEnded);
                }
                let moved = SqlRuntime::execute(
                    SqlExec::Tx(tx),
                    &format!(
                        "UPDATE ps_catalog_source_snapshots SET comparison_cursor = {{}},
                             owned_count = owned_count + {{}},
                             missing_count = missing_count + {{}},
                             version_differs_count = version_differs_count + {{}},
                             not_in_catalog_count = not_in_catalog_count + {{}},
                             uncertain_count = uncertain_count + {{}}
                          WHERE {ROUND_CAS}"
                    ),
                    &advance,
                )
                .await?;
                if moved != 1 {
                    return Ok(BatchWriteOutcome::RoundEnded);
                }
                SqlRuntime::execute(SqlExec::Tx(tx), &upsert, &rows).await?;
                Ok(BatchWriteOutcome::Written(ComparisonRound {
                    cursor: last_ordinal,
                    ..round
                }))
            })
        })
        .await
    }

    async fn complete_comparison_round(
        &self,
        round: &ComparisonRound,
        policy: &ComparePolicy,
        now: DateTime<Utc>,
    ) -> AppResult<RoundCompletion> {
        check_round(round)?;
        let version = policy.version();
        if version.is_empty() || version.chars().count() > MAX_POLICY_VERSION_CHARS {
            return Err(invalid("comparison_policy_version"));
        }
        let round = round.clone();
        SqlRuntime::run_in_transaction(&self.datastore, "complete_catalog_comparison", move |tx| {
            let round = round.clone();
            Box::pin(async move {
                let postgres = is_postgres_tx(tx);
                if lock_source(tx, &round.source_id, "id").await?.is_none() {
                    return Ok(RoundCompletion::RoundEnded);
                }
                let mut args = vec![time_arg(postgres, now), SqlArg::Text(version.to_owned())];
                args.extend(cas_args(&round));
                args.push(SqlArg::Text(round.snapshot_id.clone()));
                args.push(SqlArg::I64(round.cursor));
                let closed =
                    SqlRuntime::execute(SqlExec::Tx(tx), &complete_round_sql(), &args).await?;
                if closed != 1 {
                    // Only on the refusal path: tell a round that is over
                    // from one whose cursor has not reached the last offer.
                    let current = SqlRuntime::fetch_optional(
                        SqlExec::Tx(tx),
                        &format!(
                            "SELECT 1 AS one FROM ps_catalog_source_snapshots WHERE {ROUND_CAS}"
                        ),
                        &cas_args(&round),
                    )
                    .await?;
                    return Ok(if current.is_some() {
                        RoundCompletion::OffersRemain
                    } else {
                        RoundCompletion::RoundEnded
                    });
                }
                let counts = snapshot_counts(tx, &round.snapshot_id).await?;
                Ok(RoundCompletion::Completed(counts))
            })
        })
        .await
    }

    async fn fail_comparison_round(
        &self,
        round: &ComparisonRound,
        reason: &'static str,
    ) -> AppResult<RoundFailure> {
        check_round(round)?;
        if !refusal::COMPARISON_FAILURES.contains(&reason) {
            return Err(invalid("comparison_failure_reason"));
        }
        let round = round.clone();
        SqlRuntime::run_in_transaction(&self.datastore, "fail_catalog_comparison", move |tx| {
            let round = round.clone();
            Box::pin(async move {
                if lock_source(tx, &round.source_id, "id").await?.is_none() {
                    return Ok(RoundFailure::RoundEnded);
                }
                let mut args = vec![SqlArg::Text(reason.to_owned())];
                args.extend(cas_args(&round));
                let closed = SqlRuntime::execute(
                    SqlExec::Tx(tx),
                    &format!(
                        "UPDATE ps_catalog_source_snapshots SET comparison_status = 'failed',
                             comparison_failure_reason = {{}}
                          WHERE {ROUND_CAS}"
                    ),
                    &args,
                )
                .await?;
                if closed != 1 {
                    return Ok(RoundFailure::RoundEnded);
                }
                Ok(RoundFailure::Failed)
            })
        })
        .await
    }

    async fn request_recompute(&self, source_id: &str) -> AppResult<RecomputeOutcome> {
        check_id("source_id", source_id).map_err(|_| invalid("source_id"))?;
        let source_id = source_id.to_owned();
        SqlRuntime::run_in_transaction(&self.datastore, "recompute_catalog_comparison", move |tx| {
            let source_id = source_id.clone();
            Box::pin(async move {
                let Some(source) = lock_source(tx, &source_id, "archived_at").await? else {
                    return Ok(RecomputeOutcome::NotFound);
                };
                if source.opt_timestamp("archived_at")?.is_some() {
                    return Ok(RecomputeOutcome::Archived);
                }
                let pending = SqlRuntime::execute(
                    SqlExec::Tx(tx),
                    "UPDATE ps_catalog_source_snapshots SET comparison_status = 'pending'
                      WHERE source_id = {} AND status = 'active'",
                    &[SqlArg::Text(source_id.clone())],
                )
                .await?;
                Ok(if pending == 0 {
                    RecomputeOutcome::NoActiveSnapshot
                } else {
                    RecomputeOutcome::Requested
                })
            })
        })
        .await
    }

    async fn has_numbering_changes(&self) -> AppResult<bool> {
        self.numbering_changes_recorded().await
    }

    async fn settle_numbering_changes(&self) -> AppResult<Vec<String>> {
        self.settle_recorded_changes().await
    }
}
