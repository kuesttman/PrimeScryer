//! Controlled-clock tests for the `CatalogSourceSync` background worker
//! (PSC-80): consecutive comparison rounds after a full budget, zero-write
//! idle ticks, non-looping persistent failures, and mid-batch shutdown.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, TimeZone, Utc};
use scryer_domain::MediaFacet;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

use super::{RecordingJobRunRepo, bootstrap};
use crate::acquisition::workflow::run_catalog_source_sync_worker;
use crate::catalog_sources::comparison_ports::{
    BatchWriteOutcome, COMPARISON_BATCH, CatalogComparisonReadRepository,
    CatalogComparisonRepository, CatalogDecisionRepository, ClearOutcome, ComparisonBatch,
    ComparisonBatchWrite, ComparisonOffer, ComparisonPage, ComparisonPageRequest, ComparisonRound,
    DecisionFields, DecisionOutcome, DecisionPage, DecisionPageCursor, DecisionRequest,
    PendingComparison, RecomputeOutcome, RoundCompletion, RoundFailure, RoundStart, VerdictCounts,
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
use crate::{AppError, AppResult, AppUseCase, JobKey, JobRunStatus};

const SOURCE_ID: &str = "11111111-1111-4111-8111-111111111111";
const SNAPSHOT_ID: &str = "22222222-2222-4222-8222-222222222222";

struct FixedClock;

impl CatalogClock for FixedClock {
    fn now(&self) -> DateTime<Utc> {
        Utc.timestamp_opt(1_800_000_000, 0)
            .single()
            .expect("fixed instant")
    }
}

struct UnusedCipher;

impl SourceUrlCipher for UnusedCipher {
    fn encrypt(&self, _url: &SourceUrl) -> Result<EncryptedSourceUrl, CatalogRefusal> {
        unimplemented!("cipher is unused by comparison worker tests")
    }

    fn decrypt(&self, _url: &EncryptedSourceUrl) -> Result<SourceUrl, CatalogRefusal> {
        unimplemented!("cipher is unused by comparison worker tests")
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

struct GatedFactsCollector {
    armed: AtomicBool,
    entered: Notify,
    release: Notify,
}

impl GatedFactsCollector {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            armed: AtomicBool::new(true),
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
        if self.armed.swap(false, Ordering::SeqCst) {
            self.entered.notify_one();
            tokio::time::timeout(Duration::from_secs(60), self.release.notified())
                .await
                .expect("collector gate should be released");
        }
        Ok(requests
            .iter()
            .map(|_| LocalFacts::new(Vec::new(), 0, 0).expect("empty facts"))
            .collect())
    }
}

struct FakeComparisonState {
    total_offers: i64,
    status: ComparisonStatus,
    run: i64,
    cursor: i64,
    counts: VerdictCounts,
}

struct FakeCatalogStore {
    state: StdMutex<FakeComparisonState>,
    fail_reads: AtomicBool,
    write_calls: AtomicUsize,
    read_batch_calls: AtomicUsize,
    batches_written: AtomicUsize,
    track_idle: AtomicBool,
    completed_notify: Notify,
    read_batch_notify: Notify,
    idle_tick_notify: Notify,
}

impl FakeCatalogStore {
    fn new(total_offers: i64) -> Arc<Self> {
        let status = if total_offers > 0 {
            ComparisonStatus::Pending
        } else {
            ComparisonStatus::Complete
        };
        Arc::new(Self {
            state: StdMutex::new(FakeComparisonState {
                total_offers,
                status,
                run: 0,
                cursor: 0,
                counts: VerdictCounts::default(),
            }),
            fail_reads: AtomicBool::new(false),
            write_calls: AtomicUsize::new(0),
            read_batch_calls: AtomicUsize::new(0),
            batches_written: AtomicUsize::new(0),
            track_idle: AtomicBool::new(false),
            completed_notify: Notify::new(),
            read_batch_notify: Notify::new(),
            idle_tick_notify: Notify::new(),
        })
    }

    fn write_calls(&self) -> usize {
        self.write_calls.load(Ordering::SeqCst)
    }

    fn read_batch_calls(&self) -> usize {
        self.read_batch_calls.load(Ordering::SeqCst)
    }

    fn batches_written(&self) -> usize {
        self.batches_written.load(Ordering::SeqCst)
    }

    fn cursor(&self) -> i64 {
        self.state.lock().expect("state lock").cursor
    }

    fn status(&self) -> ComparisonStatus {
        self.state.lock().expect("state lock").status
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

    async fn get_source(&self, _id: &str) -> AppResult<Option<CatalogSource>> {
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

    async fn sources_due(&self, _now: DateTime<Utc>, _limit: i64) -> AppResult<Vec<String>> {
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
        let state = self.state.lock().expect("state lock");
        match state.status {
            ComparisonStatus::Pending | ComparisonStatus::Running => Ok(vec![PendingComparison {
                source_id: SOURCE_ID.to_owned(),
                snapshot_id: SNAPSHOT_ID.to_owned(),
                status: state.status,
            }]),
            ComparisonStatus::Complete | ComparisonStatus::Failed => Ok(Vec::new()),
        }
    }

    async fn start_comparison_round(
        &self,
        source_id: &str,
        snapshot_id: &str,
    ) -> AppResult<RoundStart> {
        let mut state = self.state.lock().expect("state lock");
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
        self.read_batch_calls.fetch_add(1, Ordering::SeqCst);
        self.read_batch_notify.notify_one();
        if self.fail_reads.load(Ordering::SeqCst) {
            return Err(AppError::Repository(
                "synthetic persistent comparison read failure".to_owned(),
            ));
        }
        let total = self.state.lock().expect("state lock").total_offers;
        let start = round.cursor + 1;
        let end = (round.cursor + COMPARISON_BATCH as i64).min(total);
        let offers = if start > end {
            Vec::new()
        } else {
            (start..=end)
                .map(|ordinal| ComparisonOffer {
                    id: format!("offer-{ordinal}"),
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
        let mut state = self.state.lock().expect("state lock");
        if state.status != ComparisonStatus::Running
            || state.run != batch.round.run
            || state.cursor != batch.round.cursor
        {
            return Ok(BatchWriteOutcome::RoundEnded);
        }
        let delta = VerdictCounts::of_rows(&batch.rows);
        state.cursor = batch.last_ordinal;
        state.counts.owned += delta.owned;
        state.counts.missing += delta.missing;
        state.counts.version_differs += delta.version_differs;
        state.counts.not_in_catalog += delta.not_in_catalog;
        state.counts.uncertain += delta.uncertain;
        self.batches_written.fetch_add(1, Ordering::SeqCst);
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
        let mut state = self.state.lock().expect("state lock");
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
        let counts = state.counts;
        drop(state);
        self.completed_notify.notify_one();
        Ok(RoundCompletion::Completed(counts))
    }

    async fn fail_comparison_round(
        &self,
        round: &ComparisonRound,
        _reason: &'static str,
    ) -> AppResult<RoundFailure> {
        let mut state = self.state.lock().expect("state lock");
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

#[tokio::test(start_paused = true)]
async fn three_consecutive_batches_finish_without_waiting_interval_and_idle_round_writes_nothing() {
    let store = FakeCatalogStore::new(2_500);
    let (app, job_runs) =
        app_with_fake_catalog_store(store.clone(), Arc::new(EmptyFactsCollector), 1_000).await;
    let token = CancellationToken::new();
    let started = tokio::time::Instant::now();
    let worker = tokio::spawn(run_catalog_source_sync_worker(app, token.clone()));

    tokio::time::timeout(Duration::from_secs(600), store.completed_notify.notified())
        .await
        .expect("three consecutive batches should complete well before the 15-minute interval");
    // Let the third batch finish recording its job run and return to select!.
    tokio::time::sleep(Duration::from_secs(5)).await;

    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(400),
        "three batches ran back-to-back right after the 5-minute startup offset, got {elapsed:?}"
    );
    assert_eq!(store.batches_written(), 3);
    assert_eq!(store.cursor(), 2_500);
    assert_eq!(store.status(), ComparisonStatus::Complete);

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

    // Wait for the next scheduled 15-minute interval tick and verify zero writes.
    let writes_before_idle = store.write_calls();
    store.track_idle.store(true, Ordering::SeqCst);
    tokio::time::timeout(
        Duration::from_secs(1_100),
        store.idle_tick_notify.notified(),
    )
    .await
    .expect("scheduled idle tick should check for work");
    tokio::time::sleep(Duration::from_secs(5)).await;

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

    token.cancel();
    tokio::time::timeout(Duration::from_secs(10), worker)
        .await
        .expect("worker exits promptly on shutdown")
        .expect("worker task did not panic");
}

#[tokio::test(start_paused = true)]
async fn persistent_comparison_failure_does_not_loop_before_next_interval() {
    let store = FakeCatalogStore::new(2_500);
    store.fail_reads.store(true, Ordering::SeqCst);
    let (app, job_runs) =
        app_with_fake_catalog_store(store.clone(), Arc::new(EmptyFactsCollector), 1_000).await;
    let token = CancellationToken::new();
    let worker = tokio::spawn(run_catalog_source_sync_worker(app, token.clone()));

    tokio::time::timeout(Duration::from_secs(400), store.read_batch_notify.notified())
        .await
        .expect("initial scheduled tick should attempt a comparison read");
    // Advance well past the 1s follow-up pause while staying inside the 15-minute interval.
    tokio::time::sleep(Duration::from_secs(300)).await;

    assert_eq!(
        store.read_batch_calls(),
        1,
        "a persistent store failure must not trigger follow-up rounds"
    );
    assert_eq!(store.batches_written(), 0);
    let runs = job_runs.recorded_runs().await;
    let sync_runs: Vec<_> = runs
        .iter()
        .filter(|run| run.job_key == JobKey::CatalogSourceSync)
        .collect();
    assert_eq!(sync_runs.len(), 1);
    assert_eq!(sync_runs[0].status, JobRunStatus::Warning);

    token.cancel();
    tokio::time::timeout(Duration::from_secs(10), worker)
        .await
        .expect("worker exits promptly on shutdown")
        .expect("worker task did not panic");
}

#[tokio::test(start_paused = true)]
async fn shutdown_mid_batch_cancels_and_does_not_start_follow_up_rounds() {
    let store = FakeCatalogStore::new(2_500);
    let collector = GatedFactsCollector::new();
    let (app, _job_runs) =
        app_with_fake_catalog_store(store.clone(), collector.clone(), 1_000).await;
    let shutdown_token = app.runtime.jobs.catalog_source_sync_shutdown.clone();
    let token = CancellationToken::new();
    let worker = tokio::spawn(run_catalog_source_sync_worker(app, token.clone()));

    tokio::time::timeout(Duration::from_secs(400), collector.entered.notified())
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
        store.batches_written(),
        1,
        "shutdown mid-batch must not start follow-up batches"
    );
    assert_eq!(store.status(), ComparisonStatus::Running);
}
