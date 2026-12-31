//! Controlled-clock tests for the `CatalogSourceSync` background worker
//! (PSC-80): consecutive comparison rounds after a full budget, zero-write
//! idle ticks, non-looping persistent failures after partial progress,
//! per-source error isolation, mid-batch shutdown and the scheduled pass
//! falling due during a backlog.
//!
//! The clock is paused, so it advances by itself to the next timer once the
//! runtime is idle. Every wait is for an event of the worker; the timeouts are
//! failure bounds only.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, TimeZone, Utc};
use scryer_domain::MediaFacet;
use tokio::sync::{Notify, broadcast};
use tokio_util::sync::CancellationToken;

use super::{RecordingJobRunRepo, bootstrap};
use crate::acquisition::workflow::run_catalog_source_sync_worker;
use crate::catalog_sources::comparison_ports::{
    BatchWriteOutcome, COMPARISON_BATCH, CatalogComparisonReadRepository,
    CatalogComparisonRepository, CatalogDecisionRepository, ClearOutcome, ComparisonBatch,
    ComparisonBatchWrite, ComparisonOffer, ComparisonPage, ComparisonPageRequest, ComparisonRound,
    DecisionFields, DecisionOutcome, DecisionPage, DecisionPageCursor, DecisionRequest,
    PendingComparison, RecomputeOutcome, RoundCompletion, RoundFailure, RoundStart,
    SourceComparisonState, VerdictCounts,
};
use crate::catalog_sources::ports::{
    ActivationOutcome, CatalogSnapshotPruneRepository, CatalogSnapshotSyncRepository,
    CatalogSourceEdit, CatalogSourceReadRepository, CatalogSourceRepository, ClaimOutcome,
    EncryptedSourceUrl, FailureOutcome, NewCatalogSource, OfferBatchOutcome, OfferPage,
    OfferPageRequest, PurgeOutcome, PurgeTarget, RecoveryReport, SnapshotActivation, SnapshotClaim,
    SnapshotFailure, SourceWriteOutcome,
};
use crate::catalog_sources::{
    CatalogClock, CatalogComparisonPhase, CatalogListBody, CatalogListFetcher, CatalogOfferWrite,
    CatalogRefusal, CatalogSnapshot, CatalogSource, CatalogSourcesRuntime, ComparePolicy,
    ComparisonPhasePorts, ComparisonStatus, LocalFacts, LocalFactsCollectError,
    LocalFactsCollector, LocalFactsRequest, MatchVerdict, NullCatalogSourceEvents, OfferKey,
    OfferKind, SourceUrl, SourceUrlCipher,
};
use crate::{AppError, AppResult, AppUseCase, JobKey, JobRun, JobRunStatus};

const SOURCE_A: &str = "11111111-1111-4111-8111-111111111111";
const SNAPSHOT_A: &str = "22222222-2222-4222-8222-222222222222";
const SOURCE_B: &str = "33333333-3333-4333-8333-333333333333";
const SNAPSHOT_B: &str = "44444444-4444-4444-8444-444444444444";

/// Failure bound of every wait, in virtual time: far past any scheduled pass.
const WAIT_BOUND: Duration = Duration::from_secs(3_600);

struct FixedClock;

impl CatalogClock for FixedClock {
    fn now(&self) -> DateTime<Utc> {
        Utc.timestamp_opt(1_800_000_000, 0)
            .single()
            .expect("fixed instant")
    }
}

const CHECK_FIXTURE: &str = "enc:v1:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA==";

struct UnusedCipher;

impl SourceUrlCipher for UnusedCipher {
    fn encrypt(&self, _url: &SourceUrl) -> Result<EncryptedSourceUrl, CatalogRefusal> {
        unimplemented!("cipher is unused by comparison worker tests")
    }

    fn decrypt(&self, url: &EncryptedSourceUrl) -> Result<SourceUrl, CatalogRefusal> {
        assert_eq!(url.stored(), CHECK_FIXTURE);
        Err(CatalogRefusal::new(
            crate::catalog_sources::refusal::URL_UNREADABLE,
        ))
    }
}

struct UnusedFetcher;

#[async_trait]
impl CatalogListFetcher for UnusedFetcher {
    async fn open(&self, _url: &SourceUrl) -> Result<Box<dyn CatalogListBody>, CatalogRefusal> {
        unimplemented!("fetcher is unused by comparison worker tests")
    }
}

struct EmptyFactsCollector;

#[async_trait]
impl LocalFactsCollector for EmptyFactsCollector {
    async fn collect<'a>(
        &self,
        requests: &[LocalFactsRequest<'a>],
    ) -> Result<Vec<LocalFacts>, LocalFactsCollectError> {
        Ok(requests
            .iter()
            .map(|_| LocalFacts::new(Vec::new(), 0, 0).expect("empty facts"))
            .collect())
    }
}

/// Holds the `gate_on`th call (from zero) until released.
struct GatedFactsCollector {
    gate_on: usize,
    calls: AtomicUsize,
    entered: Notify,
    release: Notify,
}

impl GatedFactsCollector {
    fn new(gate_on: usize) -> Arc<Self> {
        Arc::new(Self {
            gate_on,
            calls: AtomicUsize::new(0),
            entered: Notify::new(),
            release: Notify::new(),
        })
    }
}

#[async_trait]
impl LocalFactsCollector for GatedFactsCollector {
    async fn collect<'a>(
        &self,
        requests: &[LocalFactsRequest<'a>],
    ) -> Result<Vec<LocalFacts>, LocalFactsCollectError> {
        if self.calls.fetch_add(1, Ordering::SeqCst) == self.gate_on {
            self.entered.notify_one();
            tokio::time::timeout(WAIT_BOUND, self.release.notified())
                .await
                .expect("collector gate should be released");
        }
        Ok(requests
            .iter()
            .map(|_| LocalFacts::new(Vec::new(), 0, 0).expect("empty facts"))
            .collect())
    }
}

struct FakeSourceState {
    snapshot_id: String,
    total_offers: i64,
    status: ComparisonStatus,
    run: i64,
    cursor: i64,
    counts: VerdictCounts,
    /// When `Some(n)`, `read_comparison_batch` succeeds for the first `n`
    /// calls on this source and fails persistently afterward.
    fail_reads_after: Option<usize>,
    /// When `Some(n)`, `write_comparison_batch` fails persistently once `n`
    /// batches of this source are written.
    fail_writes_after: Option<usize>,
    read_batch_calls: usize,
    batches_written: usize,
}

impl FakeSourceState {
    fn new(snapshot_id: &str, total_offers: i64, fail_reads_after: Option<usize>) -> Self {
        let status = if total_offers > 0 {
            ComparisonStatus::Pending
        } else {
            ComparisonStatus::Complete
        };
        Self {
            snapshot_id: snapshot_id.to_owned(),
            total_offers,
            status,
            run: 0,
            cursor: 0,
            counts: VerdictCounts::default(),
            fail_reads_after,
            fail_writes_after: None,
            read_batch_calls: 0,
            batches_written: 0,
        }
    }

    fn failing_writes_after(mut self, batches: usize) -> Self {
        self.fail_writes_after = Some(batches);
        self
    }
}

pub(super) struct FakeCatalogStore {
    /// Recorded numbering changes wait to be settled.
    numbering_changed: AtomicBool,
    /// How many settlings fail before one succeeds.
    failing_settles: AtomicUsize,
    /// Settlings asked for, failed ones included.
    settle_calls: AtomicUsize,
    sources: StdMutex<BTreeMap<String, FakeSourceState>>,
    write_calls: AtomicUsize,
    /// Calls of the pruning read, which only a full pass makes while a
    /// comparison is pending.
    prune_reads: AtomicUsize,
    check_due: AtomicBool,
    check_reads: AtomicUsize,
    track_idle: AtomicBool,
    idle_tick_notify: Notify,
}

impl FakeCatalogStore {
    fn single(total_offers: i64, fail_reads_after: Option<usize>) -> Arc<Self> {
        Self::with_sources([(
            SOURCE_A,
            FakeSourceState::new(SNAPSHOT_A, total_offers, fail_reads_after),
        )])
    }

    fn with_sources<I>(entries: I) -> Arc<Self>
    where
        I: IntoIterator<Item = (&'static str, FakeSourceState)>,
    {
        let sources = entries
            .into_iter()
            .map(|(id, state)| (id.to_owned(), state))
            .collect();
        Arc::new(Self {
            numbering_changed: AtomicBool::new(false),
            failing_settles: AtomicUsize::new(0),
            settle_calls: AtomicUsize::new(0),
            sources: StdMutex::new(sources),
            write_calls: AtomicUsize::new(0),
            prune_reads: AtomicUsize::new(0),
            check_due: AtomicBool::new(false),
            check_reads: AtomicUsize::new(0),
            track_idle: AtomicBool::new(false),
            idle_tick_notify: Notify::new(),
        })
    }

    /// Two sources whose comparison is complete: every numbering change
    /// affects both.
    pub(super) fn two_compared() -> Arc<Self> {
        Self::with_sources([
            (SOURCE_A, FakeSourceState::new(SNAPSHOT_A, 0, None)),
            (SOURCE_B, FakeSourceState::new(SNAPSHOT_B, 0, None)),
        ])
    }

    /// The catalog recorded a numbering change.
    pub(super) fn change_numbering(&self) {
        self.numbering_changed.store(true, Ordering::SeqCst);
    }

    /// The settlings asked for since the last call.
    pub(super) fn take_settles(&self) -> usize {
        self.settle_calls.swap(0, Ordering::SeqCst)
    }

    /// `app` with a catalog source runtime over this store.
    pub(super) fn installed_in(self: &Arc<Self>, app: AppUseCase) -> AppUseCase {
        let runtime = self.runtime();
        app.with_test_overrides(|services| services.with_catalog_sources(Arc::new(runtime)))
    }

    fn runtime(self: &Arc<Self>) -> CatalogSourcesRuntime {
        CatalogSourcesRuntime::new(
            self.clone(),
            Arc::new(UnusedCipher),
            Arc::new(UnusedFetcher),
            Arc::new(NullCatalogSourceEvents),
            Arc::new(FixedClock),
            Arc::new(EmptyFactsCollector),
        )
    }

    fn write_calls(&self) -> usize {
        self.write_calls.load(Ordering::SeqCst)
    }

    fn read_batch_calls(&self, source_id: &str) -> usize {
        self.sources
            .lock()
            .expect("sources lock")
            .get(source_id)
            .expect("source exists")
            .read_batch_calls
    }

    fn batches_written(&self, source_id: &str) -> usize {
        self.sources
            .lock()
            .expect("sources lock")
            .get(source_id)
            .expect("source exists")
            .batches_written
    }

    fn cursor(&self, source_id: &str) -> i64 {
        self.sources
            .lock()
            .expect("sources lock")
            .get(source_id)
            .expect("source exists")
            .cursor
    }

    fn status(&self, source_id: &str) -> ComparisonStatus {
        self.sources
            .lock()
            .expect("sources lock")
            .get(source_id)
            .expect("source exists")
            .status
    }
}

#[async_trait]
impl CatalogSourceRepository for FakeCatalogStore {
    async fn create_source(
        &self,
        _source: NewCatalogSource,
        _now: DateTime<Utc>,
    ) -> AppResult<CatalogSource> {
        unimplemented!("unused by comparison worker tests")
    }

    async fn edit_source(
        &self,
        _edit: CatalogSourceEdit,
        _now: DateTime<Utc>,
    ) -> AppResult<SourceWriteOutcome> {
        unimplemented!("unused by comparison worker tests")
    }

    async fn source_accounts(
        &self,
        _source_ids: &[String],
    ) -> AppResult<Vec<crate::catalog_sources::accounts::CatalogSourceAccount>> {
        unimplemented!("unused by comparison worker tests")
    }

    async fn due_account_checks(
        &self,
        _now: DateTime<Utc>,
    ) -> AppResult<Vec<crate::catalog_sources::accounts::DueAccountCheck>> {
        self.check_reads.fetch_add(1, Ordering::SeqCst);
        if !self.check_due.load(Ordering::SeqCst) {
            return Ok(Vec::new());
        }
        Ok(vec![crate::catalog_sources::accounts::DueAccountCheck {
            id: "due-account".into(),
            url_revision: 1,
            url: EncryptedSourceUrl::parse(CHECK_FIXTURE.into()).unwrap(),
        }])
    }

    async fn record_due_checks(
        &self,
        checks: Vec<crate::catalog_sources::accounts::AccountCheck>,
    ) -> AppResult<Vec<String>> {
        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].id, "due-account");
        assert!(self.check_due.swap(false, Ordering::SeqCst));
        self.write_calls.fetch_add(1, Ordering::SeqCst);
        Ok(Vec::new())
    }

    async fn record_account_checks(
        &self,
        source_id: &str,
        checks: Vec<crate::catalog_sources::accounts::AccountCheck>,
    ) -> AppResult<Vec<crate::catalog_sources::accounts::CatalogSourceAccount>> {
        let _ = (source_id, checks);
        unimplemented!("unused by comparison worker tests")
    }

    async fn write_source_accounts(
        &self,
        _source: &crate::catalog_sources::CatalogSource,
        _accounts: Vec<crate::catalog_sources::accounts::CatalogSourceAccount>,
        _now: DateTime<Utc>,
    ) -> AppResult<SourceWriteOutcome> {
        unimplemented!("unused by comparison worker tests")
    }

    async fn get_source(&self, _id: &str) -> AppResult<Option<CatalogSource>> {
        unimplemented!("unused by comparison worker tests")
    }

    async fn unarchived_source_revision(&self, _id: &str) -> AppResult<Option<i64>> {
        unimplemented!("unused by comparison worker tests")
    }

    async fn configure_source_acquisition(
        &self,
        _id: &str,
        _enabled: bool,
        _connections: i64,
        _now: DateTime<Utc>,
    ) -> AppResult<SourceWriteOutcome> {
        unimplemented!("unused by comparison worker tests")
    }

    async fn prune_closed_offer_downloads(&self, _cutoff: DateTime<Utc>) -> AppResult<u32> {
        unimplemented!("unused by comparison worker tests")
    }

    async fn list_sources(
        &self,
        _after_name: Option<String>,
        _limit: Option<i64>,
        _include_archived: bool,
    ) -> AppResult<Vec<CatalogSource>> {
        unimplemented!("unused by comparison worker tests")
    }

    async fn count_sources(&self) -> AppResult<i64> {
        unimplemented!("unused by comparison worker tests")
    }

    async fn archive_source(
        &self,
        _id: &str,
        _archived_by_user_id: Option<String>,
        _now: DateTime<Utc>,
    ) -> AppResult<SourceWriteOutcome> {
        unimplemented!("unused by comparison worker tests")
    }

    async fn unarchive_source(
        &self,
        _id: &str,
        _now: DateTime<Utc>,
    ) -> AppResult<SourceWriteOutcome> {
        unimplemented!("unused by comparison worker tests")
    }

    async fn sources_due_excluding(
        &self,
        _now: DateTime<Utc>,
        _limit: i64,
        _deferred: &[String],
    ) -> AppResult<Vec<String>> {
        Ok(Vec::new())
    }
}

#[async_trait]
impl CatalogSnapshotSyncRepository for FakeCatalogStore {
    async fn recover_interrupted(&self, _now: DateTime<Utc>) -> AppResult<RecoveryReport> {
        Ok(RecoveryReport::default())
    }

    async fn claim_snapshot(
        &self,
        _claim: SnapshotClaim,
        _now: DateTime<Utc>,
    ) -> AppResult<ClaimOutcome> {
        unimplemented!("unused by comparison worker tests")
    }

    async fn write_offer_batch(
        &self,
        _source_id: &str,
        _snapshot_id: &str,
        _offers: Vec<CatalogOfferWrite>,
    ) -> AppResult<OfferBatchOutcome> {
        unimplemented!("unused by comparison worker tests")
    }

    async fn reset_building_offers(
        &self,
        _source_id: &str,
        _snapshot_id: &str,
    ) -> AppResult<OfferBatchOutcome> {
        unimplemented!("unused by comparison worker tests")
    }

    async fn activate_snapshot(
        &self,
        _activation: SnapshotActivation,
        _now: DateTime<Utc>,
    ) -> AppResult<ActivationOutcome> {
        unimplemented!("unused by comparison worker tests")
    }

    async fn fail_snapshot(
        &self,
        _failure: SnapshotFailure,
        _now: DateTime<Utc>,
    ) -> AppResult<FailureOutcome> {
        unimplemented!("unused by comparison worker tests")
    }
}

#[async_trait]
impl CatalogSnapshotPruneRepository for FakeCatalogStore {
    async fn next_snapshot_to_purge(
        &self,
        _after_source_id: Option<String>,
    ) -> AppResult<Option<PurgeTarget>> {
        self.prune_reads.fetch_add(1, Ordering::SeqCst);
        Ok(None)
    }

    async fn purge_offer_batch(
        &self,
        _target: &PurgeTarget,
        _now: DateTime<Utc>,
    ) -> AppResult<PurgeOutcome> {
        self.write_calls.fetch_add(1, Ordering::SeqCst);
        Ok(PurgeOutcome::Skipped)
    }

    async fn prune_snapshot_summaries(&self, _source_id: &str) -> AppResult<u64> {
        self.write_calls.fetch_add(1, Ordering::SeqCst);
        Ok(0)
    }

    async fn next_source_with_prunable_summaries(
        &self,
        _after_source_id: Option<String>,
    ) -> AppResult<Option<String>> {
        if self.track_idle.swap(false, Ordering::SeqCst) {
            self.idle_tick_notify.notify_one();
        }
        Ok(None)
    }
}

#[async_trait]
impl CatalogSourceReadRepository for FakeCatalogStore {
    async fn active_entries_accepted(&self, _source_id: &str) -> AppResult<Option<i64>> {
        unimplemented!("unused by comparison worker tests")
    }

    async fn snapshot_history(
        &self,
        _source_id: &str,
        _before_generation: Option<i64>,
        _limit: Option<i64>,
    ) -> AppResult<Vec<CatalogSnapshot>> {
        unimplemented!("unused by comparison worker tests")
    }

    async fn active_offer_page(&self, _request: OfferPageRequest) -> AppResult<OfferPage> {
        unimplemented!("unused by comparison worker tests")
    }
}

#[async_trait]
impl CatalogComparisonRepository for FakeCatalogStore {
    async fn pending_comparisons(&self) -> AppResult<Vec<PendingComparison>> {
        let sources = self.sources.lock().expect("sources lock");
        Ok(sources
            .iter()
            .filter(|(_, state)| {
                matches!(
                    state.status,
                    ComparisonStatus::Pending | ComparisonStatus::Running
                )
            })
            .map(|(source_id, state)| PendingComparison {
                source_id: source_id.clone(),
                snapshot_id: state.snapshot_id.clone(),
                status: state.status,
            })
            .collect())
    }

    async fn start_comparison_round(
        &self,
        source_id: &str,
        snapshot_id: &str,
    ) -> AppResult<RoundStart> {
        let mut sources = self.sources.lock().expect("sources lock");
        let Some(state) = sources.get_mut(source_id) else {
            return Ok(RoundStart::NotDue);
        };
        if state.snapshot_id != snapshot_id {
            return Ok(RoundStart::NotDue);
        }
        match state.status {
            ComparisonStatus::Pending => {
                self.write_calls.fetch_add(1, Ordering::SeqCst);
                state.status = ComparisonStatus::Running;
                state.run += 1;
                state.cursor = 0;
                state.counts = VerdictCounts::default();
                Ok(RoundStart::Started(ComparisonRound {
                    source_id: source_id.to_owned(),
                    snapshot_id: snapshot_id.to_owned(),
                    run: state.run,
                    cursor: 0,
                }))
            }
            ComparisonStatus::Running => Ok(RoundStart::Continued(ComparisonRound {
                source_id: source_id.to_owned(),
                snapshot_id: snapshot_id.to_owned(),
                run: state.run,
                cursor: state.cursor,
            })),
            ComparisonStatus::Complete | ComparisonStatus::Failed => Ok(RoundStart::NotDue),
        }
    }

    async fn read_comparison_batch(&self, round: &ComparisonRound) -> AppResult<ComparisonBatch> {
        let total = {
            let mut sources = self.sources.lock().expect("sources lock");
            let state = sources.get_mut(&round.source_id).expect("source exists");
            let call_index = state.read_batch_calls;
            state.read_batch_calls += 1;
            if state
                .fail_reads_after
                .is_some_and(|limit| call_index >= limit)
            {
                return Err(AppError::Repository(
                    "synthetic persistent comparison read failure".to_owned(),
                ));
            }
            state.total_offers
        };
        let start = round.cursor + 1;
        let end = (round.cursor + COMPARISON_BATCH as i64).min(total);
        let offers = if start > end {
            Vec::new()
        } else {
            (start..=end)
                .map(|ordinal| ComparisonOffer {
                    id: format!("{}-offer-{ordinal}", round.source_id),
                    snapshot_id: round.snapshot_id.clone(),
                    ordinal,
                    offer_key: OfferKey::parse(&format!("{ordinal:064x}")).expect("synthetic key"),
                    kind: OfferKind::Movie,
                    title_normalized: format!("synthetic title {ordinal}"),
                    year: Some(2024),
                    season_number: None,
                    episode_number: None,
                    tvg_id: None,
                    resolution: None,
                })
                .collect()
        };
        Ok(ComparisonBatch {
            offers,
            decisions: BTreeMap::new(),
        })
    }

    async fn write_comparison_batch(
        &self,
        batch: ComparisonBatchWrite,
    ) -> AppResult<BatchWriteOutcome> {
        self.write_calls.fetch_add(1, Ordering::SeqCst);
        let mut sources = self.sources.lock().expect("sources lock");
        let Some(state) = sources.get_mut(&batch.round.source_id) else {
            return Ok(BatchWriteOutcome::RoundEnded);
        };
        if state.status != ComparisonStatus::Running
            || state.run != batch.round.run
            || state.cursor != batch.round.cursor
        {
            return Ok(BatchWriteOutcome::RoundEnded);
        }
        if state
            .fail_writes_after
            .is_some_and(|limit| state.batches_written >= limit)
        {
            return Err(AppError::Repository(
                "synthetic persistent comparison write failure".to_owned(),
            ));
        }
        let delta = VerdictCounts::of_rows(&batch.rows);
        state.cursor = batch.last_ordinal;
        state.counts.owned += delta.owned;
        state.counts.missing += delta.missing;
        state.counts.version_differs += delta.version_differs;
        state.counts.not_in_catalog += delta.not_in_catalog;
        state.counts.uncertain += delta.uncertain;
        state.batches_written += 1;
        Ok(BatchWriteOutcome::Written(ComparisonRound {
            cursor: batch.last_ordinal,
            ..batch.round
        }))
    }

    async fn complete_comparison_round(
        &self,
        round: &ComparisonRound,
        _policy: &ComparePolicy,
        _now: DateTime<Utc>,
    ) -> AppResult<RoundCompletion> {
        let mut sources = self.sources.lock().expect("sources lock");
        let Some(state) = sources.get_mut(&round.source_id) else {
            return Ok(RoundCompletion::RoundEnded);
        };
        if state.status != ComparisonStatus::Running
            || state.run != round.run
            || state.cursor != round.cursor
        {
            return Ok(RoundCompletion::RoundEnded);
        }
        if state.cursor < state.total_offers {
            return Ok(RoundCompletion::OffersRemain);
        }
        self.write_calls.fetch_add(1, Ordering::SeqCst);
        state.status = ComparisonStatus::Complete;
        Ok(RoundCompletion::Completed(state.counts))
    }

    async fn fail_comparison_round(
        &self,
        round: &ComparisonRound,
        _reason: &'static str,
    ) -> AppResult<RoundFailure> {
        let mut sources = self.sources.lock().expect("sources lock");
        let Some(state) = sources.get_mut(&round.source_id) else {
            return Ok(RoundFailure::RoundEnded);
        };
        if state.status != ComparisonStatus::Running
            || state.run != round.run
            || state.cursor != round.cursor
        {
            return Ok(RoundFailure::RoundEnded);
        }
        self.write_calls.fetch_add(1, Ordering::SeqCst);
        state.status = ComparisonStatus::Failed;
        Ok(RoundFailure::Failed)
    }

    async fn request_recompute(&self, _source_id: &str) -> AppResult<RecomputeOutcome> {
        unimplemented!("unused by comparison worker tests")
    }

    async fn has_numbering_changes(&self) -> AppResult<bool> {
        Ok(self.numbering_changed.load(Ordering::SeqCst))
    }

    /// Every change affects every source.
    async fn settle_numbering_changes(&self) -> AppResult<Vec<String>> {
        self.settle_calls.fetch_add(1, Ordering::SeqCst);
        if self
            .failing_settles
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                left.checked_sub(1)
            })
            .is_ok()
        {
            return Err(AppError::Repository("synthetic settle failure".to_owned()));
        }
        if !self.numbering_changed.swap(false, Ordering::SeqCst) {
            return Ok(Vec::new());
        }
        self.write_calls.fetch_add(1, Ordering::SeqCst);
        let mut sources = self.sources.lock().expect("sources lock");
        for state in sources.values_mut() {
            state.status = ComparisonStatus::Pending;
        }
        Ok(sources.keys().cloned().collect())
    }
}

#[async_trait]
impl CatalogDecisionRepository for FakeCatalogStore {
    async fn decide_offer(
        &self,
        _request: DecisionRequest,
        _now: DateTime<Utc>,
    ) -> AppResult<DecisionOutcome> {
        unimplemented!("unused by comparison worker tests")
    }

    async fn clear_decision(
        &self,
        _source_id: &str,
        _offer_key: &OfferKey,
    ) -> AppResult<ClearOutcome> {
        unimplemented!("unused by comparison worker tests")
    }

    async fn decision_page(
        &self,
        _source_id: &str,
        _after: Option<DecisionPageCursor>,
        _limit: Option<i64>,
        _fields: DecisionFields,
    ) -> AppResult<DecisionPage> {
        unimplemented!("unused by comparison worker tests")
    }
}

#[async_trait]
impl CatalogComparisonReadRepository for FakeCatalogStore {
    async fn review_queue(&self, _request: ComparisonPageRequest) -> AppResult<ComparisonPage> {
        unimplemented!("unused by comparison worker tests")
    }

    async fn verdict_page(
        &self,
        _request: ComparisonPageRequest,
        _verdict: MatchVerdict,
    ) -> AppResult<ComparisonPage> {
        unimplemented!("unused by comparison worker tests")
    }

    async fn acquisition_plan(
        &self,
        _request: ComparisonPageRequest,
        _disabled_facets: &[MediaFacet],
    ) -> AppResult<ComparisonPage> {
        unimplemented!("unused by comparison worker tests")
    }

    async fn comparison_states(
        &self,
        _source_ids: &[String],
    ) -> AppResult<Vec<SourceComparisonState>> {
        unimplemented!("unused by comparison worker tests")
    }
}

async fn app_with_fake_catalog_store(
    store: Arc<FakeCatalogStore>,
    collector: Arc<dyn LocalFactsCollector>,
    budget: u64,
) -> (AppUseCase, Arc<RecordingJobRunRepo>) {
    let clock: Arc<dyn CatalogClock> = Arc::new(FixedClock);
    let mut runtime = CatalogSourcesRuntime::new(
        store.clone(),
        Arc::new(UnusedCipher),
        Arc::new(UnusedFetcher),
        Arc::new(NullCatalogSourceEvents),
        clock.clone(),
        collector.clone(),
    );
    runtime.sync.recover().await.expect("initial recovery");
    runtime.job = runtime.job.with_comparison(
        CatalogComparisonPhase::new(ComparisonPhasePorts {
            comparisons: store,
            collector,
            events: Arc::new(NullCatalogSourceEvents),
            clock,
        })
        .with_budget(budget),
    );
    let job_runs = Arc::new(RecordingJobRunRepo::default());
    let (app, _user) = bootstrap();
    let app = app.with_test_overrides(|services| {
        services
            .with_job_runs(job_runs.clone())
            .with_catalog_sources(Arc::new(runtime))
    });
    (app, job_runs)
}

/// Waits for the next terminal `CatalogSourceSync` run event on the tracker.
async fn wait_for_terminal_run(events: &mut broadcast::Receiver<JobRun>) -> JobRun {
    tokio::time::timeout(WAIT_BOUND, async {
        loop {
            let event = events.recv().await.expect("job run event stream open");
            if event.job_key == JobKey::CatalogSourceSync && event.status.is_terminal() {
                return event;
            }
        }
    })
    .await
    .expect("expected a terminal CatalogSourceSync job run")
}

/// Waits for the next scheduled check of a pass that may find nothing to do.
async fn wait_for_idle_tick(store: &FakeCatalogStore) {
    store.track_idle.store(true, Ordering::SeqCst);
    tokio::time::timeout(WAIT_BOUND, store.idle_tick_notify.notified())
        .await
        .expect("scheduled idle tick should check for work");
}

async fn stop_worker(token: CancellationToken, worker: tokio::task::JoinHandle<()>) {
    token.cancel();
    tokio::time::timeout(WAIT_BOUND, worker)
        .await
        .expect("worker exits on shutdown")
        .expect("worker task did not panic");
}

#[tokio::test(start_paused = true)]
async fn busy_catalog_job_preserves_the_file_request_without_waking_itself() {
    use crate::acquisition::workflow::run_catalog_source_sync_pass;
    use futures_util::FutureExt;

    tokio::time::timeout(WAIT_BOUND, async {
        let store = FakeCatalogStore::two_compared();
        let (app, _) =
            app_with_fake_catalog_store(store.clone(), Arc::new(EmptyFactsCollector), 1000).await;
        store.check_due.store(true, Ordering::SeqCst);
        let active = app
            .register_job_run(crate::JobRunRegistration::new(
                JobKey::CatalogSourceSync,
                crate::JobTriggerSource::Manual,
                crate::DomainEventActor::system(),
            ))
            .await
            .unwrap();
        let files = &app.catalog_sources().unwrap().files;
        let wake = &app.runtime.jobs.catalog_source_sync_wake;
        files.bind_sync_wake(wake.clone());
        files.signal_sync();
        assert!(wake.notified().now_or_never().is_some());
        let error = run_catalog_source_sync_pass(&app, true).await.unwrap_err();
        assert_eq!(
            error.reason(),
            Some(crate::error_reasons::jobs::ALREADY_RUNNING)
        );
        assert!(wake.notified().now_or_never().is_none());

        active
            .finish(crate::JobRunOutcome::Cancelled {
                summary_text: None,
                summary_json: None,
            })
            .await
            .unwrap();
        run_catalog_source_sync_pass(&app, true).await.unwrap();
        assert_eq!(store.check_reads.load(Ordering::SeqCst), 2);
        assert_eq!(store.write_calls(), 1);
        assert!(!files.take_sync_request());
    })
    .await
    .unwrap();
}

#[tokio::test(start_paused = true)]
async fn only_due_accounts_wake_one_run_with_one_check_query_per_tick() {
    tokio::time::timeout(WAIT_BOUND, async {
        let store = FakeCatalogStore::two_compared();
        let (app, runs) =
            app_with_fake_catalog_store(store.clone(), Arc::new(EmptyFactsCollector), 1000).await;
        store.check_due.store(true, Ordering::SeqCst);
        for tick in 1..=2 {
            app.run_scheduled_job_now(
                JobKey::CatalogSourceSync,
                crate::JobTriggerSource::ScheduledInterval,
            )
            .await
            .unwrap();
            assert_eq!(store.check_reads.load(Ordering::SeqCst), tick);
            assert_eq!(store.write_calls(), 1);
            assert_eq!(runs.recorded_runs().await.len(), 1);
        }
    })
    .await
    .unwrap();
}

#[tokio::test(start_paused = true)]
async fn three_consecutive_batches_finish_without_waiting_interval_and_idle_round_writes_nothing() {
    let store = FakeCatalogStore::single(2_500, None);
    let (app, job_runs) =
        app_with_fake_catalog_store(store.clone(), Arc::new(EmptyFactsCollector), 1_000).await;
    let mut run_events = app.runtime.jobs.job_run_tracker.subscribe();
    let token = CancellationToken::new();
    let started = tokio::time::Instant::now();
    let worker = tokio::spawn(run_catalog_source_sync_worker(app.clone(), token.clone()));

    // Initial 5-minute startup offset triggers batch 1.
    let first = wait_for_terminal_run(&mut run_events).await;
    assert_eq!(first.status, JobRunStatus::Completed);
    assert_eq!(store.batches_written(SOURCE_A), 1);
    assert_eq!(store.cursor(SOURCE_A), 1_000);

    // The follow-up triggers batch 2 without waiting 15 minutes.
    let second = wait_for_terminal_run(&mut run_events).await;
    assert_eq!(second.status, JobRunStatus::Completed);
    assert_eq!(store.batches_written(SOURCE_A), 2);
    assert_eq!(store.cursor(SOURCE_A), 2_000);

    // The second follow-up completes batch 3.
    let third = wait_for_terminal_run(&mut run_events).await;
    assert_eq!(third.status, JobRunStatus::Completed);
    assert_eq!(store.batches_written(SOURCE_A), 3);
    assert_eq!(store.cursor(SOURCE_A), 2_500);
    assert_eq!(store.status(SOURCE_A), ComparisonStatus::Complete);

    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(330),
        "three batches ran back-to-back right after the 5-minute startup offset, got {elapsed:?}"
    );

    let runs = job_runs.recorded_runs().await;
    let sync_runs: Vec<_> = runs
        .iter()
        .filter(|run| run.job_key == JobKey::CatalogSourceSync)
        .collect();
    assert_eq!(sync_runs.len(), 3, "one bounded job run per batch");
    assert!(
        sync_runs
            .iter()
            .all(|run| run.status == JobRunStatus::Completed)
    );

    // Two scheduled ticks: the second one starting proves the first one ran to
    // its end, idle check included.
    let writes_before_idle = store.write_calls();
    wait_for_idle_tick(&store).await;
    wait_for_idle_tick(&store).await;
    assert!(
        app.runtime
            .jobs
            .job_run_tracker
            .all_idle_checks()
            .await
            .contains_key(&JobKey::CatalogSourceSync)
    );
    assert_eq!(
        store.write_calls(),
        writes_before_idle,
        "an idle round performs zero writes against the catalog store"
    );
    assert_eq!(
        job_runs.recorded_runs().await.len(),
        runs.len(),
        "an idle round records no job run"
    );

    stop_worker(token, worker).await;
}

#[tokio::test(start_paused = true)]
async fn persistent_comparison_failure_after_partial_progress_does_not_loop() {
    // Source A writes 1 000 offers, then fails persistently on read with 1 500
    // left. Source B takes the rest of the budget, so a follow-up round runs.
    let store = FakeCatalogStore::with_sources([
        (SOURCE_A, FakeSourceState::new(SNAPSHOT_A, 2_500, Some(1))),
        (SOURCE_B, FakeSourceState::new(SNAPSHOT_B, 2_500, None)),
    ]);
    let (app, _job_runs) =
        app_with_fake_catalog_store(store.clone(), Arc::new(EmptyFactsCollector), 2_000).await;
    let mut run_events = app.runtime.jobs.job_run_tracker.subscribe();
    let token = CancellationToken::new();
    let started = tokio::time::Instant::now();
    let worker = tokio::spawn(run_catalog_source_sync_worker(app.clone(), token.clone()));

    let first = wait_for_terminal_run(&mut run_events).await;
    assert_eq!(first.status, JobRunStatus::Warning);
    assert_eq!(store.cursor(SOURCE_A), 1_000);
    assert_eq!(store.status(SOURCE_A), ComparisonStatus::Running);
    assert_eq!(store.read_batch_calls(SOURCE_A), 2);
    assert_eq!(store.batches_written(SOURCE_B), 1);

    // The follow-up round finishes source B and leaves source A alone.
    let second = wait_for_terminal_run(&mut run_events).await;
    assert_eq!(second.status, JobRunStatus::Completed);
    assert_eq!(store.status(SOURCE_B), ComparisonStatus::Complete);
    assert_eq!(
        store.read_batch_calls(SOURCE_A),
        2,
        "a follow-up round must not retry a source that failed after partial progress"
    );

    // The next run is the scheduled one: nothing looped in between.
    let third = wait_for_terminal_run(&mut run_events).await;
    assert_eq!(third.status, JobRunStatus::Warning);
    assert!(started.elapsed() >= Duration::from_secs(300 + 900));
    assert_eq!(store.read_batch_calls(SOURCE_A), 3);
    assert_eq!(store.batches_written(SOURCE_A), 1);

    stop_worker(token, worker).await;
}

#[tokio::test(start_paused = true)]
async fn failure_that_spends_the_budget_still_continues_the_healthy_source() {
    // Source A spends the whole budget and fails on its last batch, so source B
    // is not served in that pass.
    let store = FakeCatalogStore::with_sources([
        (
            SOURCE_A,
            FakeSourceState::new(SNAPSHOT_A, 2_500, None).failing_writes_after(1),
        ),
        (SOURCE_B, FakeSourceState::new(SNAPSHOT_B, 1_500, None)),
    ]);
    let (app, _job_runs) =
        app_with_fake_catalog_store(store.clone(), Arc::new(EmptyFactsCollector), 2_000).await;
    let mut run_events = app.runtime.jobs.job_run_tracker.subscribe();
    let token = CancellationToken::new();
    let started = tokio::time::Instant::now();
    let worker = tokio::spawn(run_catalog_source_sync_worker(app.clone(), token.clone()));

    let first = wait_for_terminal_run(&mut run_events).await;
    assert_eq!(first.status, JobRunStatus::Warning);
    assert_eq!(store.read_batch_calls(SOURCE_A), 2);
    assert_eq!(store.read_batch_calls(SOURCE_B), 0);

    // The follow-up compares B without waiting for the interval, and not A.
    let second = wait_for_terminal_run(&mut run_events).await;
    assert_eq!(second.status, JobRunStatus::Completed);
    assert!(started.elapsed() < Duration::from_secs(300 + 900));
    assert_eq!(store.status(SOURCE_B), ComparisonStatus::Complete);
    assert_eq!(store.read_batch_calls(SOURCE_A), 2);

    stop_worker(token, worker).await;
}

#[tokio::test(start_paused = true)]
async fn follow_up_rounds_stop_when_every_source_fails() {
    let failing = |snapshot| FakeSourceState::new(snapshot, 2_500, None).failing_writes_after(0);
    let store = FakeCatalogStore::with_sources([
        (SOURCE_A, failing(SNAPSHOT_A)),
        (SOURCE_B, failing(SNAPSHOT_B)),
    ]);
    let (app, _job_runs) =
        app_with_fake_catalog_store(store.clone(), Arc::new(EmptyFactsCollector), 1_000).await;
    let mut run_events = app.runtime.jobs.job_run_tracker.subscribe();
    let token = CancellationToken::new();
    let started = tokio::time::Instant::now();
    let worker = tokio::spawn(run_catalog_source_sync_worker(app.clone(), token.clone()));

    // A fails and spends the budget; one follow-up reaches B, which fails too.
    let first = wait_for_terminal_run(&mut run_events).await;
    assert_eq!(first.status, JobRunStatus::Warning);
    let second = wait_for_terminal_run(&mut run_events).await;
    assert_eq!(second.status, JobRunStatus::Warning);
    assert_eq!(store.read_batch_calls(SOURCE_A), 1);
    assert_eq!(store.read_batch_calls(SOURCE_B), 1);

    // No healthy source is left: the next run is the scheduled one.
    wait_for_terminal_run(&mut run_events).await;
    assert!(started.elapsed() >= Duration::from_secs(300 + 900));
    assert_eq!(store.read_batch_calls(SOURCE_A), 2);
    assert_eq!(store.read_batch_calls(SOURCE_B), 1);

    stop_worker(token, worker).await;
}

#[tokio::test(start_paused = true)]
async fn error_on_one_source_does_not_block_healthy_sources_and_waits_for_interval() {
    let store = FakeCatalogStore::with_sources([
        (SOURCE_A, FakeSourceState::new(SNAPSHOT_A, 2_500, Some(0))),
        (SOURCE_B, FakeSourceState::new(SNAPSHOT_B, 2_500, None)),
    ]);
    let (app, _job_runs) =
        app_with_fake_catalog_store(store.clone(), Arc::new(EmptyFactsCollector), 1_000).await;
    let mut run_events = app.runtime.jobs.job_run_tracker.subscribe();
    let token = CancellationToken::new();
    let started = tokio::time::Instant::now();
    let worker = tokio::spawn(run_catalog_source_sync_worker(app.clone(), token.clone()));

    // Initial scheduled tick: SOURCE_A fails once, SOURCE_B writes batch 1 and wakes follow-up.
    let first = wait_for_terminal_run(&mut run_events).await;
    assert_eq!(first.status, JobRunStatus::Warning);
    assert_eq!(store.read_batch_calls(SOURCE_A), 1);
    assert_eq!(store.batches_written(SOURCE_B), 1);

    // Follow-up round 1: SOURCE_B continues; errored SOURCE_A is skipped.
    let second = wait_for_terminal_run(&mut run_events).await;
    assert_eq!(second.status, JobRunStatus::Completed);
    assert_eq!(store.read_batch_calls(SOURCE_A), 1);
    assert_eq!(store.batches_written(SOURCE_B), 2);

    // Follow-up round 2: SOURCE_B finishes; SOURCE_A still waits for interval.
    let third = wait_for_terminal_run(&mut run_events).await;
    assert_eq!(third.status, JobRunStatus::Completed);
    assert_eq!(store.read_batch_calls(SOURCE_A), 1);
    assert_eq!(store.batches_written(SOURCE_B), 3);
    assert_eq!(store.status(SOURCE_B), ComparisonStatus::Complete);

    // The next run is the one of the 15-minute interval, which retries SOURCE_A.
    let fourth = wait_for_terminal_run(&mut run_events).await;
    assert_eq!(fourth.status, JobRunStatus::Warning);
    assert!(started.elapsed() >= Duration::from_secs(300 + 900));
    assert_eq!(store.read_batch_calls(SOURCE_A), 2);

    stop_worker(token, worker).await;
}

#[tokio::test(start_paused = true)]
async fn shutdown_mid_batch_cancels_and_does_not_start_follow_up_rounds() {
    let store = FakeCatalogStore::single(2_500, None);
    let collector = GatedFactsCollector::new(0);
    let (app, _job_runs) =
        app_with_fake_catalog_store(store.clone(), collector.clone(), 1_000).await;
    let shutdown_token = app.runtime.jobs.catalog_source_sync_shutdown.clone();
    let token = CancellationToken::new();
    let worker = tokio::spawn(run_catalog_source_sync_worker(app.clone(), token.clone()));

    tokio::time::timeout(WAIT_BOUND, collector.entered.notified())
        .await
        .expect("first batch should reach the collector");

    token.cancel();
    tokio::time::timeout(Duration::from_secs(10), shutdown_token.cancelled())
        .await
        .expect("shutdown should propagate to catalog_source_sync_shutdown while running");
    collector.release.notify_one();

    tokio::time::timeout(Duration::from_secs(30), worker)
        .await
        .expect("worker should stop promptly after finishing the in-flight batch")
        .expect("worker task did not panic");

    assert_eq!(
        store.batches_written(SOURCE_A),
        1,
        "shutdown mid-batch must not start follow-up batches"
    );
    assert_eq!(store.status(SOURCE_A), ComparisonStatus::Running);
}

#[tokio::test(start_paused = true)]
async fn scheduled_pass_due_during_a_backlog_runs_before_the_backlog_ends() {
    let store = FakeCatalogStore::single(3_500, None);
    // Holds the batch of the first follow-up round.
    let collector = GatedFactsCollector::new(1);
    let (app, _job_runs) =
        app_with_fake_catalog_store(store.clone(), collector.clone(), 1_000).await;
    let mut run_events = app.runtime.jobs.job_run_tracker.subscribe();
    let token = CancellationToken::new();
    let worker = tokio::spawn(run_catalog_source_sync_worker(app.clone(), token.clone()));

    wait_for_terminal_run(&mut run_events).await;
    assert_eq!(store.prune_reads.load(Ordering::SeqCst), 1);

    tokio::time::timeout(WAIT_BOUND, collector.entered.notified())
        .await
        .expect("follow-up round should reach the collector");
    // The 15-minute interval falls due while the follow-up round runs.
    tokio::time::advance(Duration::from_secs(900)).await;
    collector.release.notify_one();
    wait_for_terminal_run(&mut run_events).await;
    assert_eq!(store.prune_reads.load(Ordering::SeqCst), 1);

    wait_for_terminal_run(&mut run_events).await;
    assert_eq!(
        store.prune_reads.load(Ordering::SeqCst),
        2,
        "the due scheduled pass must run ahead of the pending wake"
    );
    assert_eq!(store.cursor(SOURCE_A), 3_000);
    assert_eq!(store.status(SOURCE_A), ComparisonStatus::Running);

    stop_worker(token, worker).await;
}

// --- numbering passes (PSC-107) ----------------------------------------------

#[tokio::test]
async fn nested_and_overlapping_passes_settle_once_when_the_last_one_ends() {
    let store = FakeCatalogStore::two_compared();
    let runtime = store.runtime();
    let outer = runtime.numbering.begin();
    let other = runtime.numbering.begin();
    for _ in 0..3 {
        store.change_numbering();
        let inner = runtime.numbering.begin();
        assert!(inner.finish().await.expect("an inner pass").is_empty());
    }
    assert!(outer.finish().await.expect("the first pass").is_empty());
    assert_eq!(store.take_settles(), 0, "a pass is still open");

    let asked = other.finish().await.expect("the last pass");

    assert_eq!(asked, [SOURCE_A, SOURCE_B]);
    assert_eq!(store.take_settles(), 1);
}

#[tokio::test]
async fn the_job_settles_what_a_dropped_or_failed_pass_left() {
    let store = FakeCatalogStore::two_compared();
    let runtime = store.runtime();
    // The first tick of a process recovers.
    runtime.job.tick().await.expect("tick");
    store.take_settles();
    assert!(!runtime.job.has_work().await.expect("work"), "nothing yet");

    // A cancelled task drops its pass.
    let pass = runtime.numbering.begin();
    store.change_numbering();
    assert!(!runtime.job.has_work().await.expect("work"), "held");
    runtime.job.tick().await.expect("tick");
    assert_eq!(store.take_settles(), 0, "the tick waits for an open pass");
    drop(pass);
    assert_eq!(store.take_settles(), 0);
    assert!(runtime.job.has_work().await.expect("work"));
    runtime.job.tick().await.expect("tick");
    assert_eq!(store.take_settles(), 1);
    assert!(!store.numbering_changed.load(Ordering::SeqCst));

    // A failure at the end of a pass, and one in a tick, keep the change.
    store.change_numbering();
    store.failing_settles.store(2, Ordering::SeqCst);
    let pass = runtime.numbering.begin();
    assert!(pass.finish().await.is_err());
    let report = runtime.job.tick().await.expect("tick");
    assert_eq!(report.errors, 1);
    assert!(store.numbering_changed.load(Ordering::SeqCst));
    let report = runtime.job.tick().await.expect("tick");
    assert!(!report.has_failures(), "{report:?}");
    assert!(!store.numbering_changed.load(Ordering::SeqCst));
    assert_eq!(store.take_settles(), 3);
}

#[tokio::test(start_paused = true)]
async fn passes_that_never_end_do_not_hold_a_change_for_good() {
    let store = FakeCatalogStore::two_compared();
    let runtime = store.runtime();
    let _pass = runtime.numbering.begin();
    store.change_numbering();
    let almost = crate::catalog_sources::numbering_passes::MAX_HELD - Duration::from_secs(1);
    tokio::time::advance(almost).await;
    runtime.job.tick().await.expect("tick");
    assert_eq!(store.take_settles(), 0);

    tokio::time::advance(Duration::from_secs(1)).await;
    assert!(runtime.job.has_work().await.expect("work"));
    runtime.job.tick().await.expect("tick");
    assert_eq!(store.take_settles(), 1);

    // The next change waits for another full period.
    store.change_numbering();
    runtime.job.tick().await.expect("tick");
    assert_eq!(store.take_settles(), 0);
}
