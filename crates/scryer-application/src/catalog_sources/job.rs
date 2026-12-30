//! The catalog source job (`JobKey::CatalogSourceSync`, every 15 minutes).
//!
//! One tick runs its phases in the order of DOMAIN-MODEL section 8:
//!
//! 1. **Recover**, while the startup recovery is still pending. Until it
//!    succeeds, the tick does not sync.
//! 2. Recheck overdue accounts independently, then **sync** up to five
//!    due sources through the single entry point
//!    [`CatalogSourceSyncService::run`] with the `schedule` trigger.
//! 3. **Settle** the numbering changes no pass settled
//!    ([`CatalogNumberingPasses`]), which makes the comparisons they affect
//!    due.
//! 4. **Compare** the active snapshots with a due comparison, up to 50 000
//!    offers per tick ([`CatalogComparisonPhase`]); a larger round goes on in
//!    the next tick. Like the sync, it runs only once the recovery is done.
//! 5. **Prune** offers of terminal snapshots, round robin by source, within
//!    a budget of 50 000 offers, and the summaries beyond the 30 most recent
//!    snapshots of each source served. Then the summaries on their own,
//!    round robin by source, whether or not offers were left to purge: a
//!    source with more than 30 summaries keeps its turn until it converges,
//!    even when an earlier pass marked its last snapshot and then failed.
//!
//! A tick with nothing to do only reads: due accounts and sources, numbering
//! changes, the due comparisons, the next snapshot to prune and the next
//! source with summaries to prune. The report carries ids' counts and reason codes,
//! never an error's text, a URL, a source name or a title.

use std::collections::HashSet;
use std::sync::Arc;

use tokio_util::sync::CancellationToken;

use super::accounts::DueAccountCheck;
use super::compare_phase::CatalogComparisonPhase;
use super::domain::PURGE_BATCH_SIZE;
use super::domain::SyncTrigger;
use super::numbering_passes::CatalogNumberingPasses;
use super::ports::{
    CatalogSnapshotPruneRepository, CatalogSourceRepository, MAX_DUE_SOURCES, PurgeOutcome,
    PurgeTarget,
};
use super::refusal;
use super::runtime_ports::CatalogClock;
use super::sync_service::{CatalogSourceSyncService, SyncInput, SyncRunOutcome};
use crate::AppResult;

/// Offers one tick may prune.
pub const PRUNE_OFFER_BUDGET: u64 = 50_000;

/// Most store calls of the pruning phase in one tick: a bound on the loop
/// whatever the store answers.
const MAX_PRUNE_STEPS: u32 = 64;

/// Most sources the summary pass serves in one tick, each with one batch.
const MAX_SUMMARY_STEPS: u32 = 16;

/// A scheduled run owns the batch that woke it. No shared cache can
/// survive cancellation or hand old addresses to another run.
pub(crate) enum CatalogSourcePass {
    Full,
    Prepared(Vec<DueAccountCheck>),
    FollowUp,
}

/// What one tick did.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct CatalogSourceJobReport {
    /// The startup recovery ran in this tick.
    pub recovery_ran: bool,
    /// The recovery failed; the tick did not sync.
    pub recovery_failed: bool,
    /// `building` snapshots the recovery failed.
    pub interrupted_snapshots: u64,
    /// Due sources the tick tried to sync.
    pub sources_due: u64,
    /// Syncs that activated a snapshot.
    pub activated: u64,
    /// `#EXTINF` lines tolerated with a comma before quoted attributes across
    /// the activated syncs of this tick.
    pub tolerated_extinf: u64,
    /// Syncs that failed their snapshot with a reason code.
    pub failed: u64,
    /// Due sources left alone (disabled since, or stopped under the sync).
    pub skipped: u64,
    /// Syncs refused before the claim (busy, archived since).
    pub refused: u64,
    /// Syncs, comparisons or reads that hit a store error.
    pub errors: u64,
    /// Comparison rounds closed as `complete`.
    pub comparisons_completed: u64,
    /// Comparison rounds closed as `failed` with a reason code.
    pub comparisons_failed: u64,
    /// Comparison rounds a decision, a recompute, a new activation or an
    /// archive ended under the tick.
    pub comparisons_interrupted: u64,
    /// Sources whose comparison was left alone because another comparison
    /// of the source was running.
    pub comparisons_busy: u64,
    /// Offers compared and written.
    pub offers_compared: u64,
    /// The comparison phase filled its offer budget cleanly with more work left,
    /// so the scheduler should wake a follow-up round promptly.
    pub comparisons_more_work: bool,
    /// Offers pruned.
    pub offers_pruned: u64,
    /// Snapshots whose offers are now all pruned.
    pub snapshots_purged: u64,
    /// Snapshot summaries deleted.
    pub summaries_pruned: u64,
}

impl CatalogSourceJobReport {
    /// Whether anything in the tick failed.
    pub fn has_failures(&self) -> bool {
        self.recovery_failed || self.failed > 0 || self.errors > 0 || self.comparisons_failed > 0
    }

    /// One line for the jobs view.
    pub fn summary(&self) -> String {
        let tolerated = if self.tolerated_extinf > 0 {
            format!(" ({} tolerated #EXTINF)", self.tolerated_extinf)
        } else {
            String::new()
        };
        format!(
            "{} due source(s): {} activated{tolerated}, {} failed, {} skipped, {} refused, {} error(s); \
             {} comparison(s) completed, {} failed, {} offer(s) compared; \
             {} offer(s) and {} summary(ies) pruned",
            self.sources_due,
            self.activated,
            self.failed,
            self.skipped,
            self.refused,
            self.errors,
            self.comparisons_completed,
            self.comparisons_failed,
            self.offers_compared,
            self.offers_pruned,
            self.summaries_pruned
        )
    }
}

/// The job's phases over the area's services.
pub struct CatalogSourceJob {
    sync: Arc<CatalogSourceSyncService>,
    sources: Arc<dyn CatalogSourceRepository>,
    prune: Arc<dyn CatalogSnapshotPruneRepository>,
    clock: Arc<dyn CatalogClock>,
    /// The compare phase; without it, the job compares nothing.
    comparison: Option<CatalogComparisonPhase>,
    /// The recorded numbering changes; without it, the job settles none.
    numbering: Option<Arc<CatalogNumberingPasses>>,
    /// The last source the pruning served; in memory, as the model says.
    prune_cursor: tokio::sync::Mutex<Option<String>>,
    /// The last source the summary pass served; in memory too.
    summary_cursor: tokio::sync::Mutex<Option<String>>,
    prune_budget: u64,
}

impl std::fmt::Debug for CatalogSourceJob {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CatalogSourceJob")
            .field("prune_budget", &self.prune_budget)
            .field("comparison", &self.comparison)
            .finish_non_exhaustive()
    }
}

impl CatalogSourceJob {
    /// The job over its services.
    pub fn new(
        sync: Arc<CatalogSourceSyncService>,
        sources: Arc<dyn CatalogSourceRepository>,
        prune: Arc<dyn CatalogSnapshotPruneRepository>,
        clock: Arc<dyn CatalogClock>,
    ) -> Self {
        Self {
            sync,
            sources,
            prune,
            clock,
            comparison: None,
            numbering: None,
            prune_cursor: tokio::sync::Mutex::new(None),
            summary_cursor: tokio::sync::Mutex::new(None),
            prune_budget: PRUNE_OFFER_BUDGET,
        }
    }

    /// The same job with another pruning budget, at least one batch.
    pub fn with_prune_budget(mut self, offers: u64) -> Self {
        let batch = u64::try_from(PURGE_BATCH_SIZE).unwrap_or(u64::MAX);
        self.prune_budget = offers.max(batch);
        self
    }

    /// The same job with its compare phase.
    pub fn with_comparison(mut self, phase: CatalogComparisonPhase) -> Self {
        self.comparison = Some(phase);
        self
    }

    /// The same job settling the numbering changes `passes` left recorded.
    pub fn with_numbering(mut self, passes: Arc<CatalogNumberingPasses>) -> Self {
        self.numbering = Some(passes);
        self
    }

    /// Whether a tick has anything to do. Reads only.
    pub async fn has_work(&self) -> AppResult<bool> {
        Ok(self.prepare_tick().await?.is_some())
    }

    pub(crate) async fn prepare_tick(&self) -> AppResult<Option<CatalogSourcePass>> {
        if self.has_other_work().await? {
            return Ok(Some(CatalogSourcePass::Full));
        }
        let due = self.sources.due_account_checks(self.clock.now()).await?;
        Ok((!due.is_empty()).then_some(CatalogSourcePass::Prepared(due)))
    }

    async fn has_other_work(&self) -> AppResult<bool> {
        if self.sync.recovery_pending() {
            return Ok(true);
        }
        if !self
            .sources
            .sources_due_excluding(self.clock.now(), 1, &self.sync.deferred_playlists())
            .await?
            .is_empty()
        {
            return Ok(true);
        }
        if let Some(numbering) = &self.numbering
            && numbering.has_due().await?
        {
            return Ok(true);
        }
        if let Some(phase) = &self.comparison
            && phase.has_work(false).await?
        {
            return Ok(true);
        }
        if self.prune.next_snapshot_to_purge(None).await?.is_some() {
            return Ok(true);
        }
        Ok(self
            .prune
            .next_source_with_prunable_summaries(None)
            .await?
            .is_some())
    }

    /// Whether a comparison follow-up round has healthy comparison work left.
    /// Reads only.
    pub async fn has_follow_up_work(&self) -> AppResult<bool> {
        if self.sync.recovery_pending() {
            return Ok(false);
        }
        match &self.comparison {
            Some(phase) => phase.has_work(true).await,
            None => Ok(false),
        }
    }

    /// One tick: recover, recheck accounts, sync, settle, compare, prune.
    pub async fn tick(&self) -> AppResult<CatalogSourceJobReport> {
        self.tick_until(None).await
    }

    /// One tick, stopping cleanly between phases, chunks and batches once
    /// `stop` is cancelled.
    pub async fn tick_until(
        &self,
        stop: Option<&CancellationToken>,
    ) -> AppResult<CatalogSourceJobReport> {
        self.tick_with_checks(stop, None).await
    }

    pub(crate) async fn tick_with_checks(
        &self,
        stop: Option<&CancellationToken>,
        prepared: Option<Vec<DueAccountCheck>>,
    ) -> AppResult<CatalogSourceJobReport> {
        let mut report = CatalogSourceJobReport::default();
        if stop.is_some_and(CancellationToken::is_cancelled) {
            return Ok(report);
        }
        if self.recover_phase(&mut report).await {
            if !stop.is_some_and(CancellationToken::is_cancelled) {
                let due = match prepared {
                    Some(batch) => Ok(batch),
                    None => self.sources.due_account_checks(self.clock.now()).await,
                };
                let result = match due {
                    Ok(batch) => self.sync.recheck_due(batch, stop).await,
                    Err(error) => Err(error),
                };
                if result.is_err() {
                    report.errors += 1;
                    tracing::warn!("catalog source sync: account checks could not be completed");
                }
            }
            if !stop.is_some_and(CancellationToken::is_cancelled) {
                self.sync_phase(&mut report, stop).await;
            }
            if !stop.is_some_and(CancellationToken::is_cancelled) {
                self.numbering_phase(&mut report).await;
            }
            // The recovery sets running rounds back to pending; until it
            // succeeds, no round continues.
            if !stop.is_some_and(CancellationToken::is_cancelled)
                && let Some(phase) = &self.comparison
            {
                phase.run_until(&mut report, stop, false).await;
            }
        }
        if !stop.is_some_and(CancellationToken::is_cancelled) {
            self.prune_phase(&mut report).await;
        }
        if !stop.is_some_and(CancellationToken::is_cancelled) {
            self.summary_phase(&mut report).await;
        }
        Ok(report)
    }

    /// One follow-up comparison pass after a full batch, skipping any source
    /// deferred on error since the last scheduled interval.
    pub async fn tick_follow_up_until(
        &self,
        stop: Option<&CancellationToken>,
    ) -> AppResult<CatalogSourceJobReport> {
        let mut report = CatalogSourceJobReport::default();
        if stop.is_some_and(CancellationToken::is_cancelled) || self.sync.recovery_pending() {
            return Ok(report);
        }
        if let Some(phase) = &self.comparison {
            phase.run_until(&mut report, stop, true).await;
        }
        Ok(report)
    }

    /// Phase 1. Returns whether the tick may sync.
    async fn recover_phase(&self, report: &mut CatalogSourceJobReport) -> bool {
        if !self.sync.recovery_pending() {
            return true;
        }
        report.recovery_ran = true;
        match self.sync.recover().await {
            Ok(recovered) => {
                report.interrupted_snapshots = recovered.interrupted_snapshots;
                true
            }
            Err(_) => {
                report.recovery_failed = true;
                tracing::warn!("catalog source recovery failed; syncs stay refused");
                false
            }
        }
    }

    /// Phase 2.
    async fn sync_phase(
        &self,
        report: &mut CatalogSourceJobReport,
        stop: Option<&CancellationToken>,
    ) {
        let due = match self
            .sources
            .sources_due_excluding(
                self.clock.now(),
                MAX_DUE_SOURCES,
                &self.sync.deferred_playlists(),
            )
            .await
        {
            Ok(due) => due,
            Err(_) => {
                report.errors += 1;
                tracing::warn!("catalog source sync: the due sources could not be read");
                return;
            }
        };
        for source_id in due {
            if stop.is_some_and(CancellationToken::is_cancelled) {
                break;
            }
            report.sources_due += 1;
            match self
                .sync
                .run_until(
                    &source_id,
                    SyncTrigger::Schedule,
                    SyncInput::scheduled(),
                    stop.cloned(),
                )
                .await
            {
                Ok(SyncRunOutcome::Activated {
                    tolerated_extinf, ..
                }) => {
                    report.activated += 1;
                    report.tolerated_extinf =
                        report.tolerated_extinf.saturating_add(tolerated_extinf);
                }
                Ok(SyncRunOutcome::Failed { .. }) => report.failed += 1,
                Ok(SyncRunOutcome::Skipped | SyncRunOutcome::Stopped { .. }) => report.skipped += 1,
                Err(error) => match error.reason().filter(|code| refusal::ALL.contains(code)) {
                    Some(reason) => {
                        report.refused += 1;
                        tracing::info!(source_id = %source_id, reason, "catalog source sync refused");
                    }
                    None => {
                        report.errors += 1;
                        tracing::warn!(source_id = %source_id, "catalog source sync hit a store error");
                    }
                },
            }
        }
    }

    /// Phase 3. A failure leaves the changes for the next tick.
    async fn numbering_phase(&self, report: &mut CatalogSourceJobReport) {
        let Some(numbering) = &self.numbering else {
            return;
        };
        if let Err(error) = numbering.settle_due().await {
            report.errors += 1;
            tracing::warn!(%error, "catalog source job: numbering changes could not be settled");
        }
    }

    /// Phase 5: round robin by source; a batch runs only while it fits the
    /// remaining budget. A source whose pruning fails is counted and passed
    /// over, so it never holds back the sources after it.
    async fn prune_phase(&self, report: &mut CatalogSourceJobReport) {
        let batch = u64::try_from(PURGE_BATCH_SIZE).unwrap_or(u64::MAX);
        let mut cursor = self.prune_cursor.lock().await;
        let mut wrapped = cursor.is_none();
        let mut failed = HashSet::new();
        let mut steps = 0u32;
        while report.offers_pruned.saturating_add(batch) <= self.prune_budget
            && steps < MAX_PRUNE_STEPS
        {
            steps += 1;
            let target = match self.prune.next_snapshot_to_purge(cursor.clone()).await {
                Ok(Some(target)) => target,
                Ok(None) if !wrapped => {
                    wrapped = true;
                    *cursor = None;
                    continue;
                }
                Ok(None) => break,
                Err(_) => {
                    report.errors += 1;
                    tracing::warn!("catalog source pruning: the next snapshot could not be read");
                    break;
                }
            };
            // Back at a source that already failed in this pass: the pass
            // has gone round.
            if failed.contains(&target.source_id) {
                break;
            }
            if self
                .purge_snapshot(&target, batch, &mut steps, report)
                .await
                .is_err()
            {
                failed.insert(target.source_id.clone());
            }
            *cursor = Some(target.source_id);
        }
    }

    /// Phase 5, summaries: one batch per source with summaries to prune,
    /// round robin, independent of the offers. A source whose pruning fails
    /// is counted and passed over, like in the offers' round.
    async fn summary_phase(&self, report: &mut CatalogSourceJobReport) {
        let mut cursor = self.summary_cursor.lock().await;
        let mut wrapped = cursor.is_none();
        let mut failed = HashSet::new();
        let mut steps = 0u32;
        while steps < MAX_SUMMARY_STEPS {
            steps += 1;
            let source_id = match self
                .prune
                .next_source_with_prunable_summaries(cursor.clone())
                .await
            {
                Ok(Some(source_id)) => source_id,
                Ok(None) if !wrapped => {
                    wrapped = true;
                    *cursor = None;
                    continue;
                }
                Ok(None) => break,
                Err(_) => {
                    report.errors += 1;
                    tracing::warn!("catalog source pruning: the next summaries could not be read");
                    break;
                }
            };
            if failed.contains(&source_id) {
                break;
            }
            match self.prune.prune_snapshot_summaries(&source_id).await {
                Ok(deleted) => {
                    report.summaries_pruned = report.summaries_pruned.saturating_add(deleted);
                }
                Err(_) => {
                    report.errors += 1;
                    tracing::warn!(source_id = %source_id, "catalog source summary pruning failed");
                    failed.insert(source_id.clone());
                }
            }
            *cursor = Some(source_id);
        }
    }

    /// Prunes one snapshot's offers while the budget allows, then the
    /// source's summaries once the snapshot is done.
    async fn purge_snapshot(
        &self,
        target: &PurgeTarget,
        batch: u64,
        steps: &mut u32,
        report: &mut CatalogSourceJobReport,
    ) -> Result<(), ()> {
        loop {
            let outcome = self.prune.purge_offer_batch(target, self.clock.now()).await;
            let finished = match outcome {
                Ok(PurgeOutcome::Deleted { offers, finished }) => {
                    report.offers_pruned = report.offers_pruned.saturating_add(offers);
                    if finished {
                        report.snapshots_purged += 1;
                    }
                    finished || offers == 0
                }
                Ok(PurgeOutcome::Skipped) => true,
                Err(_) => {
                    report.errors += 1;
                    tracing::warn!(source_id = %target.source_id, "catalog source pruning failed");
                    return Err(());
                }
            };
            if finished {
                *steps += 1;
                match self.prune.prune_snapshot_summaries(&target.source_id).await {
                    Ok(deleted) => {
                        report.summaries_pruned = report.summaries_pruned.saturating_add(deleted)
                    }
                    Err(_) => {
                        report.errors += 1;
                        tracing::warn!(
                            source_id = %target.source_id,
                            "catalog source summary pruning failed"
                        );
                    }
                }
                return Ok(());
            }
            *steps += 1;
            if report.offers_pruned.saturating_add(batch) > self.prune_budget
                || *steps >= MAX_PRUNE_STEPS
            {
                return Ok(());
            }
        }
    }
}
