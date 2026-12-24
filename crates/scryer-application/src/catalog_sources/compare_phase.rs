//! The compare phase of the catalog source job (DOMAIN-MODEL section 8,
//! "Comparar" steps 1 to 5, and section 13).
//!
//! One tick reads the active snapshots with a due comparison once, then
//! serves them in source order until the budget of offers is spent. The next
//! tick resumes where this one left: at the first source the budget did not
//! reach, or after the source whose round used the budget up, so a large
//! source does not hold back the others and no source is skipped. For each
//! source:
//!
//! 1. the source's in-process comparison lock, without waiting (separate
//!    from the sync's); busy, the source is left for the next tick, with no
//!    write;
//! 2. start a new round from `pending`, or continue a `running` one from its
//!    stored cursor;
//! 3. batch after batch: read up to 1 000 offers after the cursor with the
//!    decisions on their keys, gather the local facts of the whole batch in
//!    one call, compare each offer with the pure function, and write the
//!    batch's rows under the round's compare-and-set. A lost compare-and-set
//!    (a decision, a recompute, a new activation or an archive moved the
//!    snapshot) ends the round for this tick with no further write;
//! 4. once no offer is left, close the round as `complete` under the same
//!    compare-and-set and emit `CatalogSourceComparisonCompleted`;
//! 5. a collector error, a stored decision the round cannot apply or a row
//!    outside its domain closes the round as `failed` with its code, chosen
//!    by the error's type, never its text.
//!
//! A store error in the middle of a round is counted and the tick moves to
//! the next source: the round stays `running` and the next tick continues
//! it. The budget is charged with every offer read and compared, whether
//! its batch was written or not; the report's `offers_compared` counts only
//! the rows written. A round larger than the budget stops between batches
//! and continues in the next tick; when no batch is left room for, the
//! phase first asks the store whether any offer remains, so a round that
//! fits the budget exactly closes in the same tick without reading another
//! batch. Comparing is a read of the local catalog with no effect
//! on it, so every offer is compared whatever facets are disabled; the plan
//! read filters disabled facets. Logs carry ids, rounds, counts and codes,
//! never a title.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, PoisonError};

use chrono::{DateTime, Utc};
use tokio_util::sync::CancellationToken;

use super::compare::{CATALOG_COMPARE_V2, LocalFacts, compare};
use super::comparison_ports::{
    BatchDecision, BatchWriteOutcome, COMPARISON_BATCH, CatalogComparisonRepository,
    ComparisonBatch, ComparisonBatchWrite, ComparisonRound, PendingComparison, RoundCompletion,
    RoundFailure, RoundStart,
};
use super::domain::CatalogMatch;
use super::job::CatalogSourceJobReport;
use super::local_facts::{LocalFactsCollectError, LocalFactsCollector, LocalFactsRequest};
use super::refusal;
use super::runtime_ports::{CatalogClock, CatalogSourceEvent, CatalogSourceEvents};
use super::sync_service::SourceLocks;
use crate::AppResult;

/// Offers one tick may read and compare.
pub const COMPARE_OFFER_BUDGET: u64 = 50_000;

/// The ports the compare phase needs.
#[derive(Clone)]
pub struct ComparisonPhasePorts {
    /// The comparison round.
    pub comparisons: Arc<dyn CatalogComparisonRepository>,
    /// The local catalog facts.
    pub collector: Arc<dyn LocalFactsCollector>,
    /// Events.
    pub events: Arc<dyn CatalogSourceEvents>,
    /// Clock.
    pub clock: Arc<dyn CatalogClock>,
}

/// The compare phase: its ports, the in-process comparison locks and the
/// budget of one tick.
pub struct CatalogComparisonPhase {
    ports: ComparisonPhasePorts,
    locks: SourceLocks,
    budget: u64,
    /// Where the next tick starts in the due list; in memory, so a restart
    /// only resets the rotation.
    cursor: Mutex<Option<Resume>>,
    /// Sources that hit a comparison error or failure since the last interval
    /// tick. Follow-up rounds skip them so only errored sources wait for the
    /// next interval while healthy sources keep draining.
    deferred_on_error: Mutex<HashSet<String>>,
}

/// Where the next tick starts in the due list, which is by source id.
#[derive(Clone, Debug)]
enum Resume {
    /// At this source: the budget ran out before it was served.
    At(String),
    /// After this source: its round used the rest of the budget.
    After(String),
}

impl Resume {
    /// Whether the next tick starts at `source_id`, or at a later one.
    fn starts_at(&self, source_id: &str) -> bool {
        match self {
            Self::At(at) => source_id >= at.as_str(),
            Self::After(after) => source_id > after.as_str(),
        }
    }
}

impl std::fmt::Debug for CatalogComparisonPhase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CatalogComparisonPhase")
            .field("budget", &self.budget)
            .finish_non_exhaustive()
    }
}

/// How the work on one source ended.
enum SourceEnd {
    /// The source is done for this tick (completed, failed, ended, skipped
    /// or stopped on a store error).
    Done,
    /// The budget ran out before the round finished.
    BudgetSpent,
    /// The caller cancelled the run between batches.
    Cancelled,
}

/// Why a batch stopped before its write.
enum BatchStop {
    /// The round closes as `failed` with this code.
    Fail(&'static str),
    /// A transient failure: the round stays as it is.
    Error,
}

/// The round failure for a collector error, by its type.
fn collect_failure(error: &LocalFactsCollectError) -> &'static str {
    match error {
        LocalFactsCollectError::BatchTooLarge { .. } => refusal::COMPARISON_BATCH_TOO_LARGE,
        LocalFactsCollectError::Read(_) => refusal::COMPARISON_LOCAL_READ_FAILED,
        LocalFactsCollectError::Inconsistent { .. } => refusal::COMPARISON_LOCAL_FACTS_INCONSISTENT,
    }
}

/// The rows of a batch: each offer compared with its facts and the stored
/// decision on its key. CPU work, run on the blocking pool.
fn compare_batch(
    batch: &ComparisonBatch,
    facts: &[LocalFacts],
    run: i64,
    computed_at: DateTime<Utc>,
) -> Result<Vec<CatalogMatch>, BatchStop> {
    let mut rows = Vec::with_capacity(batch.offers.len());
    for (offer, facts) in batch.offers.iter().zip(facts) {
        let decision = batch
            .decision(&offer.offer_key)
            .map(BatchDecision::offer_decision)
            .transpose()
            .map_err(|_| BatchStop::Fail(refusal::COMPARISON_DECISION_INVALID))?;
        let outcome = compare(&offer.compare_offer(), facts, decision, &CATALOG_COMPARE_V2);
        let row = offer
            .match_row(outcome, run, &CATALOG_COMPARE_V2, computed_at)
            .map_err(|_| BatchStop::Fail(refusal::COMPARISON_ROW_INVALID))?;
        rows.push(row);
    }
    Ok(rows)
}

impl CatalogComparisonPhase {
    /// The phase over its ports, with the budget of the model.
    pub fn new(ports: ComparisonPhasePorts) -> Self {
        Self {
            ports,
            locks: SourceLocks::default(),
            budget: COMPARE_OFFER_BUDGET,
            cursor: Mutex::new(None),
            deferred_on_error: Mutex::new(HashSet::new()),
        }
    }

    /// The same phase with another budget, at least one batch.
    pub fn with_budget(mut self, offers: u64) -> Self {
        let batch = u64::try_from(COMPARISON_BATCH).unwrap_or(u64::MAX);
        self.budget = offers.max(batch);
        self
    }

    /// Whether a comparison is due. Reads only. On a follow-up check, sources
    /// deferred on error since the last interval tick are excluded.
    pub(super) async fn has_work(&self, follow_up: bool) -> AppResult<bool> {
        let due = self.ports.comparisons.pending_comparisons().await?;
        if !follow_up {
            return Ok(!due.is_empty());
        }
        let deferred = self
            .deferred_on_error
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        Ok(due
            .iter()
            .any(|pending| !deferred.contains(&pending.source_id)))
    }

    /// One pass of the phase, stopping between batches once `stop` is
    /// cancelled. Nothing due: one read, no write. Sets
    /// [`CatalogSourceJobReport::comparisons_more_work`] when healthy
    /// comparison work remains and the pass advanced a healthy source or
    /// deferred one on error; only sources that hit an error wait for the next
    /// scheduled interval.
    pub(super) async fn run_until(
        &self,
        report: &mut CatalogSourceJobReport,
        stop: Option<&CancellationToken>,
        follow_up: bool,
    ) {
        if stop.is_some_and(CancellationToken::is_cancelled) {
            return;
        }
        if !follow_up {
            self.deferred_on_error
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clear();
        }
        let mut due = match self.ports.comparisons.pending_comparisons().await {
            Ok(due) => due,
            Err(_) => {
                report.errors += 1;
                tracing::warn!("catalog source comparison: the due comparisons could not be read");
                return;
            }
        };
        if follow_up {
            let deferred = self
                .deferred_on_error
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            due.retain(|pending| !deferred.contains(&pending.source_id));
        }
        if due.is_empty() {
            return;
        }
        let resume = self
            .cursor
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(resume) = resume {
            let first = due
                .iter()
                .position(|pending| resume.starts_at(&pending.source_id))
                .unwrap_or(due.len());
            due.rotate_left(first);
        }
        let batch = u64::try_from(COMPARISON_BATCH).unwrap_or(u64::MAX);
        // Offers read and compared in this tick, written or not.
        let mut spent: u64 = 0;
        let mut next = None;
        let mut remaining_index = None;
        let mut cancelled = false;
        let mut healthy_progress = false;
        let mut deferred_now = HashSet::<String>::new();
        for (index, pending) in due.iter().enumerate() {
            if stop.is_some_and(CancellationToken::is_cancelled) {
                cancelled = true;
                next = Some(Resume::At(pending.source_id.clone()));
                break;
            }
            if spent.saturating_add(batch) > self.budget {
                // Not served: the next tick starts with it.
                next = Some(Resume::At(pending.source_id.clone()));
                remaining_index = Some(index);
                break;
            }
            let errors_before = report.errors;
            let failed_before = report.comparisons_failed;
            let compared_before = report.offers_compared;
            let end = self.compare_source(pending, &mut spent, report, stop).await;
            let source_errored =
                report.errors > errors_before || report.comparisons_failed > failed_before;
            if source_errored {
                deferred_now.insert(pending.source_id.clone());
            } else if report.offers_compared > compared_before {
                healthy_progress = true;
            }
            match end {
                SourceEnd::Done => {}
                SourceEnd::BudgetSpent => {
                    next = Some(Resume::After(pending.source_id.clone()));
                    remaining_index = Some(index);
                    break;
                }
                SourceEnd::Cancelled => {
                    cancelled = true;
                    next = Some(Resume::At(pending.source_id.clone()));
                    break;
                }
            }
        }
        if !deferred_now.is_empty() {
            self.deferred_on_error
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .extend(deferred_now.iter().cloned());
        }
        let has_healthy_remaining = remaining_index.is_some_and(|start| {
            due[start..]
                .iter()
                .any(|pending| !deferred_now.contains(&pending.source_id))
        });
        let cancelled = cancelled || stop.is_some_and(CancellationToken::is_cancelled);
        *self.cursor.lock().unwrap_or_else(PoisonError::into_inner) = next;
        // Wake a follow-up round while healthy work remains and this pass got
        // somewhere: a healthy source made progress, or a source was newly
        // deferred on error, which may have spent the budget the others need.
        // Errored sources stay deferred until the next scheduled interval, so
        // the rounds end: each source is deferred at most once per interval,
        // and a pass with neither asks for nothing.
        let advanced = healthy_progress || !deferred_now.is_empty();
        if !cancelled && advanced && has_healthy_remaining {
            report.comparisons_more_work = true;
        }
    }

    /// Steps 1 to 5 for one source, within what is left of the budget;
    /// `spent` grows with every batch read.
    async fn compare_source(
        &self,
        pending: &PendingComparison,
        spent: &mut u64,
        report: &mut CatalogSourceJobReport,
        stop: Option<&CancellationToken>,
    ) -> SourceEnd {
        let source_id = pending.source_id.as_str();
        let Some(_lock) = self.locks.try_lock(source_id) else {
            report.comparisons_busy += 1;
            tracing::info!(
                source_id,
                "catalog source comparison skipped: the source is busy"
            );
            return SourceEnd::Done;
        };
        if stop.is_some_and(CancellationToken::is_cancelled) {
            return SourceEnd::Cancelled;
        }
        let started = self
            .ports
            .comparisons
            .start_comparison_round(source_id, &pending.snapshot_id)
            .await;
        let mut round = match started {
            Ok(RoundStart::Started(round) | RoundStart::Continued(round)) => round,
            Ok(RoundStart::NotDue) => return SourceEnd::Done,
            Err(_) => {
                report.errors += 1;
                tracing::warn!(source_id, "catalog source comparison could not start");
                return SourceEnd::Done;
            }
        };
        let batch_size = u64::try_from(COMPARISON_BATCH).unwrap_or(u64::MAX);
        // The caller checked there is room for the first batch; after each
        // write, the loop goes on only while there is room for another.
        loop {
            if stop.is_some_and(CancellationToken::is_cancelled) {
                return SourceEnd::Cancelled;
            }
            let batch = match self.ports.comparisons.read_comparison_batch(&round).await {
                Ok(batch) => batch,
                Err(_) => {
                    report.errors += 1;
                    tracing::warn!(
                        source_id,
                        run = round.run,
                        "catalog source comparison: a batch could not be read"
                    );
                    return SourceEnd::Done;
                }
            };
            let Some(last_ordinal) = batch.last_ordinal() else {
                self.complete(&round, report).await;
                return SourceEnd::Done;
            };
            if stop.is_some_and(CancellationToken::is_cancelled) {
                return SourceEnd::Cancelled;
            }
            let read = u64::try_from(batch.offers.len()).unwrap_or(u64::MAX);
            *spent = spent.saturating_add(read);
            let short = batch.offers.len() < COMPARISON_BATCH;
            let rows = match self.batch_rows(&round, batch).await {
                Ok(rows) => rows,
                Err(BatchStop::Fail(reason)) => {
                    self.fail(&round, reason, report).await;
                    return SourceEnd::Done;
                }
                Err(BatchStop::Error) => {
                    report.errors += 1;
                    tracing::warn!(
                        source_id,
                        run = round.run,
                        "catalog source comparison: a batch stopped on an internal failure"
                    );
                    return SourceEnd::Done;
                }
            };
            let written = u64::try_from(rows.len()).unwrap_or(u64::MAX);
            let outcome = self
                .ports
                .comparisons
                .write_comparison_batch(ComparisonBatchWrite {
                    round: round.clone(),
                    last_ordinal,
                    rows,
                })
                .await;
            match outcome {
                Ok(BatchWriteOutcome::Written(next)) => {
                    round = next;
                    report.offers_compared = report.offers_compared.saturating_add(written);
                }
                Ok(BatchWriteOutcome::RoundEnded) => {
                    report.comparisons_interrupted += 1;
                    tracing::info!(
                        source_id,
                        run = round.run,
                        "catalog source comparison round ended by a newer change"
                    );
                    return SourceEnd::Done;
                }
                Err(_) => {
                    report.errors += 1;
                    tracing::warn!(
                        source_id,
                        run = round.run,
                        "catalog source comparison: a batch could not be written"
                    );
                    return SourceEnd::Done;
                }
            }
            // A short batch was the last one: no offer is left after it.
            if short {
                self.complete(&round, report).await;
                return SourceEnd::Done;
            }
            if stop.is_some_and(CancellationToken::is_cancelled) {
                return SourceEnd::Cancelled;
            }
            if spent.saturating_add(batch_size) > self.budget {
                // No room for another batch: the store says whether an offer
                // is left, so a round that ends on the budget closes now.
                return if self.complete(&round, report).await {
                    SourceEnd::BudgetSpent
                } else {
                    SourceEnd::Done
                };
            }
        }
    }

    /// Step 2 for one batch: the decisions, the local facts of the whole
    /// batch in one call, then the comparison of each offer.
    async fn batch_rows(
        &self,
        round: &ComparisonRound,
        batch: ComparisonBatch,
    ) -> Result<Vec<CatalogMatch>, BatchStop> {
        let facts = {
            let mut requests = Vec::with_capacity(batch.offers.len());
            for offer in &batch.offers {
                let decision = batch
                    .decision(&offer.offer_key)
                    .map(BatchDecision::offer_decision)
                    .transpose()
                    .map_err(|_| BatchStop::Fail(refusal::COMPARISON_DECISION_INVALID))?;
                requests.push(LocalFactsRequest::new(offer.compare_offer(), decision));
            }
            self.ports
                .collector
                .collect(&requests)
                .await
                .map_err(|error| BatchStop::Fail(collect_failure(&error)))?
        };
        if facts.len() != batch.offers.len() {
            return Err(BatchStop::Fail(
                refusal::COMPARISON_LOCAL_FACTS_INCONSISTENT,
            ));
        }
        let run = round.run;
        let computed_at = self.ports.clock.now();
        // The blocking pool has no dispatcher or span of its own: carry the
        // caller's.
        let dispatch = tracing::dispatcher::get_default(tracing::Dispatch::clone);
        let span = tracing::Span::current();
        let task = tokio::task::spawn_blocking(move || {
            tracing::dispatcher::with_default(&dispatch, || {
                let _entered = span.enter();
                compare_batch(&batch, &facts, run, computed_at)
            })
        });
        match task.await {
            Ok(rows) => rows,
            Err(_) => Err(BatchStop::Error),
        }
    }

    /// Step 4. The event goes out only when the compare-and-set took.
    /// Answers whether offers remain after the round's cursor.
    async fn complete(&self, round: &ComparisonRound, report: &mut CatalogSourceJobReport) -> bool {
        let completion = self
            .ports
            .comparisons
            .complete_comparison_round(round, &CATALOG_COMPARE_V2, self.ports.clock.now())
            .await;
        match completion {
            Ok(RoundCompletion::Completed(counts)) => {
                report.comparisons_completed += 1;
                tracing::info!(
                    source_id = %round.source_id,
                    snapshot_id = %round.snapshot_id,
                    run = round.run,
                    offers = counts.total(),
                    "catalog source comparison completed"
                );
                self.ports
                    .events
                    .publish(CatalogSourceEvent::ComparisonCompleted {
                        source_id: round.source_id.clone(),
                        snapshot_id: round.snapshot_id.clone(),
                        run: round.run,
                        counts,
                    })
                    .await;
                false
            }
            // Offers remain after the cursor: the next tick continues.
            Ok(RoundCompletion::OffersRemain) => true,
            Ok(RoundCompletion::RoundEnded) => {
                report.comparisons_interrupted += 1;
                false
            }
            Err(_) => {
                report.errors += 1;
                tracing::warn!(
                    source_id = %round.source_id,
                    run = round.run,
                    "catalog source comparison could not be completed"
                );
                false
            }
        }
    }

    /// Step 5.
    async fn fail(
        &self,
        round: &ComparisonRound,
        reason: &'static str,
        report: &mut CatalogSourceJobReport,
    ) {
        match self
            .ports
            .comparisons
            .fail_comparison_round(round, reason)
            .await
        {
            Ok(RoundFailure::Failed) => {
                report.comparisons_failed += 1;
                tracing::warn!(
                    source_id = %round.source_id,
                    run = round.run,
                    reason,
                    "catalog source comparison failed"
                );
            }
            Ok(RoundFailure::RoundEnded) => report.comparisons_interrupted += 1,
            Err(_) => {
                report.errors += 1;
                tracing::warn!(
                    source_id = %round.source_id,
                    run = round.run,
                    reason,
                    "catalog source comparison failure could not be recorded"
                );
            }
        }
    }
}
