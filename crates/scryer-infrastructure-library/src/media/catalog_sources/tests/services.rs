//! The catalog source services over the real store, on both engines: the
//! source service, the sync from claim to activation or failure, the secrets
//! that must never leave, and the job's phases. The comparison scenarios
//! live in `comparison_services`, over the same harness.
//!
//! The URL cipher is the production one over a generated key. The list
//! fetcher is scripted in memory, but for one scenario that runs the HTTP
//! adapter against a local fixture server (the adapter has its own tests
//! too); the clock is fixed and every value is synthetic.

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use scryer_application::catalog_sources::accounts::{
    AccountAddress, AccountEdit, AccountExpiration, AccountInput, AccountKind, ExpirationOrigin,
};
use scryer_application::catalog_sources::comparison_ports::{
    BatchWriteOutcome, CatalogComparisonReadRepository, CatalogComparisonRepository,
    CatalogDecisionRepository, ClearOutcome, ComparisonBatch, ComparisonBatchWrite, ComparisonPage,
    ComparisonPageRequest, ComparisonRound, DecisionFields, DecisionOutcome, DecisionPage,
    DecisionPageCursor, DecisionRequest, PendingComparison, RecomputeOutcome, RoundCompletion,
    RoundFailure, RoundStart, SourceComparisonState,
};
use scryer_application::catalog_sources::domain::PURGE_BATCH_SIZE;
use scryer_application::catalog_sources::offer_downloads::{
    CatalogOfferDownloadRepository, CatalogPlaylistAdmission, CatalogPlaylistSlot,
    CatalogTransferAccount, OfferDownloadAdmission, OfferDownloadReservation, OfferDownloadTarget,
};
use scryer_application::catalog_sources::offer_resolution::{OfferUrlRequest, OfferUrlResolver};
use scryer_application::catalog_sources::ports::{
    ActivationOutcome, CatalogSnapshotPruneRepository, CatalogSnapshotSyncRepository,
    CatalogSourceEdit, CatalogSourceReadRepository, CatalogSourceRepository, ClaimOutcome,
    EncryptedSourceUrl, FailureOutcome, NewCatalogSource, OfferBatchOutcome, OfferPage,
    OfferPageRequest, PurgeOutcome, PurgeTarget, RecoveryReport, SnapshotActivation, SnapshotClaim,
    SnapshotFailure, SourceUrlChange, SourceWriteOutcome,
};
use scryer_application::catalog_sources::refusal::{self, CatalogRefusal};
use scryer_application::catalog_sources::{
    CancellationToken, CatalogClock, CatalogListBody, CatalogListFetcher, CatalogOfferWrite,
    CatalogSnapshot, CatalogSource, CatalogSourceEvent, CatalogSourceEvents, CatalogSourceJob,
    CatalogSourcesRuntime, ComparePolicy, EditSourceInput, FetchLimits, HttpCatalogListFetcher,
    LocalFacts, LocalFactsCollectError, LocalFactsCollector, LocalFactsRequest, MatchVerdict,
    NewSourceInput, NewSourceOrigin, OfferKey, SourceChange, SourceUrl, SourceUrlInput, SyncInput,
    SyncLimits, SyncRunOutcome, SyncStart, SyncTrigger,
};
use scryer_application::{AppError, AppResult};
use scryer_domain::MediaFacet;
use tracing::instrument::WithSubscriber;

use super::{Harness, later};
use crate::encryption::EncryptionKey;
use crate::media::catalog_sources::{CatalogSourceStore, KeyedSourceUrlCipher};
use crate::queries::sql_runtime::SqlArg;

const USER: &str = "synthuser";
const PASS: &str = "synthpass";

/// Failure bound of every wait on a condition. A correct run never comes
/// near it.
const BOUND: Duration = Duration::from_secs(60);

/// `future`, or a failure once [`BOUND`] passes.
pub(super) async fn bounded<F: std::future::Future>(what: &str, future: F) -> F::Output {
    tokio::time::timeout(BOUND, future)
        .await
        .unwrap_or_else(|_| panic!("{what} did not happen in time"))
}

/// The synthetic source URL, credentials in the query.
fn source_url() -> String {
    format!("https://example.invalid/get.php?username={USER}&password={PASS}&type=m3u_plus")
}

/// A list of `count` films named `{prefix} Film n`, each stream URL carrying
/// the source's credentials in its path.
pub(super) fn films(prefix: &str, count: usize) -> Vec<u8> {
    let mut list = String::from("#EXTM3U\n");
    for n in 1..=count {
        let _ = write!(
            list,
            "#EXTINF:-1 group-title=\"Movies\",{prefix} Film {n} (2001)\n\
             https://example.invalid/movie/{USER}/{PASS}/{n}.mkv\n"
        );
    }
    list.into_bytes()
}

/// The list in chunks of `size` bytes, so lines cross chunk boundaries.
fn chunked(bytes: &[u8], size: usize) -> VecDeque<Vec<u8>> {
    bytes.chunks(size).map(<[u8]>::to_vec).collect()
}

/// What one open of the fetcher gives.
enum Reply {
    /// These chunks, then the end of the body.
    Body(VecDeque<Vec<u8>>),
    /// These chunks, then this refusal.
    Cut(VecDeque<Vec<u8>>, CatalogRefusal),
    /// The open itself is refused.
    Refuse(CatalogRefusal),
    /// The body waits for `release` before its chunks.
    Held(VecDeque<Vec<u8>>, Arc<tokio::sync::Notify>),
    /// Delivers the first chunk, notifies `blocked`, then waits indefinitely
    /// until cancelled.
    BlockedAfterFirst(Vec<u8>, Arc<tokio::sync::Notify>),
}

/// A fetcher that replays scripted replies; with none left, `default`.
#[derive(Default)]
struct ScriptedFetcher {
    checks: Mutex<VecDeque<Reply>>,
    replies: Mutex<VecDeque<Reply>>,
    default: Mutex<Option<Vec<u8>>>,
    opened_urls: Mutex<Vec<String>>,
    opened: tokio::sync::Notify,
}

impl ScriptedFetcher {
    fn push(&self, reply: Reply) {
        self.replies.lock().expect("lock").push_back(reply);
    }

    fn opened_urls(&self) -> Vec<String> {
        self.opened_urls.lock().expect("lock").clone()
    }
}

struct ScriptedBody {
    chunks: VecDeque<Vec<u8>>,
    end: Option<CatalogRefusal>,
    hold: Option<Arc<tokio::sync::Notify>>,
    block_after_empty: Option<Arc<tokio::sync::Notify>>,
}

#[async_trait]
impl CatalogListBody for ScriptedBody {
    async fn next_chunk(&mut self) -> Result<Option<Vec<u8>>, CatalogRefusal> {
        if let Some(hold) = self.hold.take() {
            bounded("the release of a held body", hold.notified()).await;
        }
        match self.chunks.pop_front() {
            Some(chunk) => Ok(Some(chunk)),
            None => {
                if let Some(blocked) = self.block_after_empty.take() {
                    blocked.notify_one();
                    std::future::pending().await
                }
                match self.end.take() {
                    Some(refusal) => Err(refusal),
                    None => Ok(None),
                }
            }
        }
    }
}

#[async_trait]
impl CatalogListFetcher for ScriptedFetcher {
    async fn open_check(
        &self,
        url: &SourceUrl,
    ) -> Result<Box<dyn CatalogListBody>, CatalogRefusal> {
        let reply = self
            .checks
            .lock()
            .unwrap()
            .pop_front()
            .ok_or_else(|| CatalogRefusal::new(refusal::FETCH_FAILED))?;
        self.replies.lock().unwrap().push_front(reply);
        self.open(url).await
    }

    async fn open(&self, url: &SourceUrl) -> Result<Box<dyn CatalogListBody>, CatalogRefusal> {
        self.opened_urls
            .lock()
            .expect("lock")
            .push(url.expose_raw().to_owned());
        let reply = self.replies.lock().expect("lock").pop_front();
        let reply = match reply {
            Some(reply) => reply,
            None => match self.default.lock().expect("lock").clone() {
                Some(list) => Reply::Body(chunked(&list, 4_096)),
                None => Reply::Refuse(CatalogRefusal::new(refusal::FETCH_FAILED)),
            },
        };
        let body = match reply {
            Reply::Body(chunks) => ScriptedBody {
                chunks,
                end: None,
                hold: None,
                block_after_empty: None,
            },
            Reply::Cut(chunks, refusal) => ScriptedBody {
                chunks,
                end: Some(refusal),
                hold: None,
                block_after_empty: None,
            },
            Reply::Refuse(refusal) => return Err(refusal),
            Reply::Held(chunks, release) => ScriptedBody {
                chunks,
                end: None,
                hold: Some(release),
                block_after_empty: None,
            },
            Reply::BlockedAfterFirst(chunk, blocked) => ScriptedBody {
                chunks: VecDeque::from([chunk]),
                end: None,
                hold: None,
                block_after_empty: Some(blocked),
            },
        };
        self.opened.notify_one();
        Ok(Box::new(body))
    }
}

/// Events as published.
#[derive(Default)]
pub(super) struct RecordedEvents {
    events: Mutex<Vec<CatalogSourceEvent>>,
    published: tokio::sync::Notify,
}

impl RecordedEvents {
    pub(super) fn all(&self) -> Vec<CatalogSourceEvent> {
        self.events.lock().expect("lock").clone()
    }

    /// Waits, bounded, until an event matches; one waiter at a time.
    async fn wait_for(&self, what: &str, matches: impl Fn(&CatalogSourceEvent) -> bool) {
        bounded(what, async {
            loop {
                if self.all().iter().any(&matches) {
                    return;
                }
                self.published.notified().await;
            }
        })
        .await;
    }
}

#[async_trait]
impl CatalogSourceEvents for RecordedEvents {
    async fn publish(&self, event: CatalogSourceEvent) {
        self.events.lock().expect("lock").push(event);
        self.published.notify_one();
    }
}

/// A clock the test moves.
pub(super) struct FixedClock(pub(super) Mutex<DateTime<Utc>>);

impl CatalogClock for FixedClock {
    fn now(&self) -> DateTime<Utc> {
        *self.0.lock().expect("lock")
    }
}

/// The real store, recording every call in order and able to fail the
/// recovery. Writes are the calls that may change a row.
pub(super) struct RecordingStore {
    pub(super) inner: CatalogSourceStore,
    calls: Mutex<Vec<&'static str>>,
    fail_recovery: AtomicBool,
    /// An edit another operator makes just before the next `edit_source`.
    edit_first: Mutex<Option<CatalogSourceEdit>>,
    /// Activations fail with a store error, before reaching the store.
    fail_activation: AtomicBool,
    /// Snapshot failures fail with a store error, before reaching the store.
    fail_failure: AtomicBool,
    /// Activations panic, before reaching the store.
    panic_activation: AtomicBool,
    /// Offer and summary pruning of this source fail with a store error.
    fail_prune_of: Mutex<Option<String>>,
    /// The next comparison batch reads fail with a store error, before
    /// reaching the store.
    pub(super) fail_batch_reads: std::sync::atomic::AtomicU32,
    /// The next comparison batch writes fail with a store error, before
    /// reaching the store.
    pub(super) fail_batch_writes: std::sync::atomic::AtomicU32,
}

const WRITES: &[&str] = &[
    "record_account_checks",
    "record_due_checks",
    "create_source",
    "edit_source",
    "archive_source",
    "unarchive_source",
    "recover_interrupted",
    "claim_snapshot",
    "write_offer_batch",
    "activate_snapshot",
    "fail_snapshot",
    "purge_offer_batch",
    "prune_snapshot_summaries",
    "start_comparison_round",
    "write_comparison_batch",
    "complete_comparison_round",
    "fail_comparison_round",
    "request_recompute",
    "decide_offer",
    "clear_decision",
];

impl RecordingStore {
    fn new(inner: CatalogSourceStore) -> Self {
        Self {
            inner,
            calls: Mutex::new(Vec::new()),
            fail_recovery: AtomicBool::new(false),
            edit_first: Mutex::new(None),
            fail_activation: AtomicBool::new(false),
            fail_failure: AtomicBool::new(false),
            panic_activation: AtomicBool::new(false),
            fail_prune_of: Mutex::new(None),
            fail_batch_reads: std::sync::atomic::AtomicU32::new(0),
            fail_batch_writes: std::sync::atomic::AtomicU32::new(0),
        }
    }

    fn note(&self, call: &'static str) {
        self.calls.lock().expect("lock").push(call);
    }

    fn fail_prune(&self, source_id: &str) -> AppResult<()> {
        if self.fail_prune_of.lock().expect("lock").as_deref() == Some(source_id) {
            return Err(AppError::Repository("synthetic pruning failure".to_owned()));
        }
        Ok(())
    }

    pub(super) fn calls(&self) -> Vec<&'static str> {
        self.calls.lock().expect("lock").clone()
    }

    pub(super) fn clear(&self) {
        self.calls.lock().expect("lock").clear();
    }

    pub(super) fn writes(&self) -> Vec<&'static str> {
        self.calls()
            .into_iter()
            .filter(|call| WRITES.contains(call))
            .collect()
    }

    /// Position of the first `call`.
    fn first(&self, call: &str) -> usize {
        self.calls()
            .iter()
            .position(|recorded| *recorded == call)
            .unwrap_or_else(|| panic!("{call} was called"))
    }
}

#[async_trait]
impl CatalogSourceRepository for RecordingStore {
    async fn prune_closed_offer_downloads(&self, cutoff: DateTime<Utc>) -> AppResult<u32> {
        self.inner.prune_closed_offer_downloads(cutoff).await
    }

    async fn create_source(
        &self,
        source: NewCatalogSource,
        now: DateTime<Utc>,
    ) -> AppResult<CatalogSource> {
        self.note("create_source");
        self.inner.create_source(source, now).await
    }

    async fn edit_source(
        &self,
        edit: CatalogSourceEdit,
        now: DateTime<Utc>,
    ) -> AppResult<SourceWriteOutcome> {
        self.note("edit_source");
        let concurrent = self.edit_first.lock().expect("lock").take();
        if let Some(concurrent) = concurrent {
            self.inner.edit_source(concurrent, now).await?;
        }
        self.inner.edit_source(edit, now).await
    }

    async fn source_accounts(
        &self,
        source_ids: &[String],
    ) -> AppResult<Vec<scryer_application::catalog_sources::accounts::CatalogSourceAccount>> {
        self.inner.source_accounts(source_ids).await
    }

    async fn due_account_checks(
        &self,
        now: DateTime<Utc>,
    ) -> AppResult<Vec<scryer_application::catalog_sources::accounts::DueAccountCheck>> {
        self.note("due_account_checks");
        self.inner.due_account_checks(now).await
    }

    async fn record_due_checks(
        &self,
        checks: Vec<scryer_application::catalog_sources::accounts::AccountCheck>,
    ) -> AppResult<Vec<String>> {
        self.note("record_due_checks");
        self.inner.record_due_checks(checks).await
    }

    async fn record_account_checks(
        &self,
        source_id: &str,
        checks: Vec<scryer_application::catalog_sources::accounts::AccountCheck>,
    ) -> AppResult<Vec<scryer_application::catalog_sources::accounts::CatalogSourceAccount>> {
        self.note("record_account_checks");
        self.inner.record_account_checks(source_id, checks).await
    }

    async fn write_source_accounts(
        &self,
        source: &CatalogSource,
        accounts: Vec<scryer_application::catalog_sources::accounts::CatalogSourceAccount>,
        now: DateTime<Utc>,
    ) -> AppResult<SourceWriteOutcome> {
        self.inner
            .write_source_accounts(source, accounts, now)
            .await
    }

    async fn get_source(&self, id: &str) -> AppResult<Option<CatalogSource>> {
        self.note("get_source");
        self.inner.get_source(id).await
    }

    async fn unarchived_source_revision(&self, id: &str) -> AppResult<Option<i64>> {
        self.note("unarchived_source_revision");
        self.inner.unarchived_source_revision(id).await
    }

    async fn configure_source_acquisition(
        &self,
        id: &str,
        enabled: bool,
        connections: i64,
        now: DateTime<Utc>,
    ) -> AppResult<SourceWriteOutcome> {
        self.note("configure_source_acquisition");
        self.inner
            .configure_source_acquisition(id, enabled, connections, now)
            .await
    }

    async fn list_sources(
        &self,
        after_name: Option<String>,
        limit: Option<i64>,
        include_archived: bool,
    ) -> AppResult<Vec<CatalogSource>> {
        self.note("list_sources");
        self.inner
            .list_sources(after_name, limit, include_archived)
            .await
    }

    async fn count_sources(&self) -> AppResult<i64> {
        self.note("count_sources");
        self.inner.count_sources().await
    }

    async fn archive_source(
        &self,
        id: &str,
        archived_by_user_id: Option<String>,
        now: DateTime<Utc>,
    ) -> AppResult<SourceWriteOutcome> {
        self.note("archive_source");
        self.inner
            .archive_source(id, archived_by_user_id, now)
            .await
    }

    async fn unarchive_source(
        &self,
        id: &str,
        now: DateTime<Utc>,
    ) -> AppResult<SourceWriteOutcome> {
        self.note("unarchive_source");
        self.inner.unarchive_source(id, now).await
    }

    async fn sources_due_excluding(
        &self,
        now: DateTime<Utc>,
        limit: i64,
        deferred: &[String],
    ) -> AppResult<Vec<String>> {
        self.note("sources_due");
        self.inner.sources_due_excluding(now, limit, deferred).await
    }
}

#[async_trait]
impl CatalogSnapshotSyncRepository for RecordingStore {
    async fn recover_interrupted(&self, now: DateTime<Utc>) -> AppResult<RecoveryReport> {
        if self.fail_recovery.load(Ordering::SeqCst) {
            self.note("recover_failed");
            return Err(AppError::Repository(
                "synthetic recovery failure".to_owned(),
            ));
        }
        self.note("recover_interrupted");
        self.inner.recover_interrupted(now).await
    }

    async fn claim_snapshot(
        &self,
        claim: SnapshotClaim,
        now: DateTime<Utc>,
    ) -> AppResult<ClaimOutcome> {
        self.note("claim_snapshot");
        self.inner.claim_snapshot(claim, now).await
    }

    async fn write_offer_batch(
        &self,
        source_id: &str,
        snapshot_id: &str,
        offers: Vec<CatalogOfferWrite>,
    ) -> AppResult<OfferBatchOutcome> {
        self.note("write_offer_batch");
        self.inner
            .write_offer_batch(source_id, snapshot_id, offers)
            .await
    }

    async fn reset_building_offers(
        &self,
        source_id: &str,
        snapshot_id: &str,
    ) -> AppResult<OfferBatchOutcome> {
        self.inner
            .reset_building_offers(source_id, snapshot_id)
            .await
    }

    async fn activate_snapshot(
        &self,
        activation: SnapshotActivation,
        now: DateTime<Utc>,
    ) -> AppResult<ActivationOutcome> {
        self.note("activate_snapshot");
        assert!(
            !self.panic_activation.load(Ordering::SeqCst),
            "synthetic activation panic"
        );
        if self.fail_activation.load(Ordering::SeqCst) {
            return Err(AppError::Repository(
                "synthetic activation failure".to_owned(),
            ));
        }
        self.inner.activate_snapshot(activation, now).await
    }

    async fn fail_snapshot(
        &self,
        failure: SnapshotFailure,
        now: DateTime<Utc>,
    ) -> AppResult<FailureOutcome> {
        self.note("fail_snapshot");
        if self.fail_failure.load(Ordering::SeqCst) {
            return Err(AppError::Repository("synthetic failure write".to_owned()));
        }
        self.inner.fail_snapshot(failure, now).await
    }
}

#[async_trait]
impl CatalogSnapshotPruneRepository for RecordingStore {
    async fn next_snapshot_to_purge(
        &self,
        after_source_id: Option<String>,
    ) -> AppResult<Option<PurgeTarget>> {
        self.note("next_snapshot_to_purge");
        self.inner.next_snapshot_to_purge(after_source_id).await
    }

    async fn purge_offer_batch(
        &self,
        target: &PurgeTarget,
        now: DateTime<Utc>,
    ) -> AppResult<PurgeOutcome> {
        self.note("purge_offer_batch");
        self.fail_prune(&target.source_id)?;
        self.inner.purge_offer_batch(target, now).await
    }

    async fn prune_snapshot_summaries(&self, source_id: &str) -> AppResult<u64> {
        self.note("prune_snapshot_summaries");
        self.fail_prune(source_id)?;
        self.inner.prune_snapshot_summaries(source_id).await
    }

    async fn next_source_with_prunable_summaries(
        &self,
        after_source_id: Option<String>,
    ) -> AppResult<Option<String>> {
        self.note("next_source_with_prunable_summaries");
        self.inner
            .next_source_with_prunable_summaries(after_source_id)
            .await
    }
}

#[async_trait]
impl CatalogSourceReadRepository for RecordingStore {
    async fn active_entries_accepted(&self, source_id: &str) -> AppResult<Option<i64>> {
        self.note("active_entries_accepted");
        self.inner.active_entries_accepted(source_id).await
    }

    async fn snapshot_history(
        &self,
        source_id: &str,
        before_generation: Option<i64>,
        limit: Option<i64>,
    ) -> AppResult<Vec<CatalogSnapshot>> {
        self.inner
            .snapshot_history(source_id, before_generation, limit)
            .await
    }

    async fn active_offer_page(&self, request: OfferPageRequest) -> AppResult<OfferPage> {
        self.inner.active_offer_page(request).await
    }
}

#[async_trait]
impl CatalogComparisonRepository for RecordingStore {
    async fn pending_comparisons(&self) -> AppResult<Vec<PendingComparison>> {
        self.note("pending_comparisons");
        self.inner.pending_comparisons().await
    }

    async fn start_comparison_round(
        &self,
        source_id: &str,
        snapshot_id: &str,
    ) -> AppResult<RoundStart> {
        self.note("start_comparison_round");
        self.inner
            .start_comparison_round(source_id, snapshot_id)
            .await
    }

    async fn read_comparison_batch(&self, round: &ComparisonRound) -> AppResult<ComparisonBatch> {
        self.note("read_comparison_batch");
        let failing = self
            .fail_batch_reads
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                left.checked_sub(1)
            })
            .is_ok();
        if failing {
            return Err(AppError::Repository(
                "synthetic batch read failure".to_owned(),
            ));
        }
        self.inner.read_comparison_batch(round).await
    }

    async fn write_comparison_batch(
        &self,
        batch: ComparisonBatchWrite,
    ) -> AppResult<BatchWriteOutcome> {
        self.note("write_comparison_batch");
        let failing = self
            .fail_batch_writes
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                left.checked_sub(1)
            })
            .is_ok();
        if failing {
            return Err(AppError::Repository(
                "synthetic batch write failure".to_owned(),
            ));
        }
        self.inner.write_comparison_batch(batch).await
    }

    async fn complete_comparison_round(
        &self,
        round: &ComparisonRound,
        policy: &ComparePolicy,
        now: DateTime<Utc>,
    ) -> AppResult<RoundCompletion> {
        self.note("complete_comparison_round");
        self.inner
            .complete_comparison_round(round, policy, now)
            .await
    }

    async fn fail_comparison_round(
        &self,
        round: &ComparisonRound,
        reason: &'static str,
    ) -> AppResult<RoundFailure> {
        self.note("fail_comparison_round");
        self.inner.fail_comparison_round(round, reason).await
    }

    async fn request_recompute(&self, source_id: &str) -> AppResult<RecomputeOutcome> {
        self.note("request_recompute");
        self.inner.request_recompute(source_id).await
    }

    async fn has_numbering_changes(&self) -> AppResult<bool> {
        self.note("has_numbering_changes");
        self.inner.has_numbering_changes().await
    }

    async fn settle_numbering_changes(&self) -> AppResult<Vec<String>> {
        self.note("settle_numbering_changes");
        self.inner.settle_numbering_changes().await
    }
}

#[async_trait]
impl CatalogDecisionRepository for RecordingStore {
    async fn decide_offer(
        &self,
        request: DecisionRequest,
        now: DateTime<Utc>,
    ) -> AppResult<DecisionOutcome> {
        self.note("decide_offer");
        self.inner.decide_offer(request, now).await
    }

    async fn clear_decision(
        &self,
        source_id: &str,
        offer_key: &OfferKey,
    ) -> AppResult<ClearOutcome> {
        self.note("clear_decision");
        self.inner.clear_decision(source_id, offer_key).await
    }

    async fn decision_page(
        &self,
        source_id: &str,
        after: Option<DecisionPageCursor>,
        limit: Option<i64>,
        fields: DecisionFields,
    ) -> AppResult<DecisionPage> {
        self.note("decision_page");
        self.inner
            .decision_page(source_id, after, limit, fields)
            .await
    }
}

#[async_trait]
impl CatalogComparisonReadRepository for RecordingStore {
    async fn review_queue(&self, request: ComparisonPageRequest) -> AppResult<ComparisonPage> {
        self.note("review_queue");
        self.inner.review_queue(request).await
    }

    async fn verdict_page(
        &self,
        request: ComparisonPageRequest,
        verdict: MatchVerdict,
    ) -> AppResult<ComparisonPage> {
        self.note("verdict_page");
        self.inner.verdict_page(request, verdict).await
    }

    async fn acquisition_plan(
        &self,
        request: ComparisonPageRequest,
        disabled_facets: &[MediaFacet],
    ) -> AppResult<ComparisonPage> {
        self.note("acquisition_plan");
        self.inner.acquisition_plan(request, disabled_facets).await
    }

    async fn comparison_states(
        &self,
        source_ids: &[String],
    ) -> AppResult<Vec<SourceComparisonState>> {
        self.note("comparison_states");
        self.inner.comparison_states(source_ids).await
    }
}

/// A local catalog with nothing in it: every offer is `not_in_catalog`. The
/// scenarios that need real facts use the SQL collector over the upstream
/// catalog.
pub(super) struct EmptyCatalog;

#[async_trait]
impl LocalFactsCollector for EmptyCatalog {
    async fn collect<'a>(
        &self,
        requests: &[LocalFactsRequest<'a>],
    ) -> Result<Vec<LocalFacts>, LocalFactsCollectError> {
        requests
            .iter()
            .map(|_| {
                LocalFacts::new(Vec::new(), 0, 0)
                    .map_err(|error| LocalFactsCollectError::Inconsistent { offer: 0, error })
            })
            .collect()
    }
}

/// The area over one harness: a runtime, its scripted ports and the
/// recording store.
pub(super) struct Area {
    pub(super) runtime: Arc<CatalogSourcesRuntime>,
    pub(super) store: Arc<RecordingStore>,
    fetcher: Arc<ScriptedFetcher>,
    pub(super) events: Arc<RecordedEvents>,
    pub(super) clock: Arc<FixedClock>,
    collector: Arc<dyn LocalFactsCollector>,
}

impl Area {
    /// A fresh runtime, recovery pending, the key generated, over an empty
    /// local catalog.
    pub(super) fn new(harness: &Harness) -> Self {
        Self::with_key(harness, Some(EncryptionKey::generate()))
    }

    fn with_key(harness: &Harness, key: Option<EncryptionKey>) -> Self {
        Self::with_ports(harness, key, Arc::new(EmptyCatalog))
    }

    /// A fresh runtime, recovery pending, reading local facts from
    /// `collector`.
    pub(super) fn with_collector(
        harness: &Harness,
        collector: Arc<dyn LocalFactsCollector>,
    ) -> Self {
        Self::with_ports(harness, Some(EncryptionKey::generate()), collector)
    }

    fn with_ports(
        harness: &Harness,
        key: Option<EncryptionKey>,
        collector: Arc<dyn LocalFactsCollector>,
    ) -> Self {
        let store = Arc::new(RecordingStore::new(harness.store.clone()));
        let fetcher = Arc::new(ScriptedFetcher::default());
        let events = Arc::new(RecordedEvents::default());
        let clock = Arc::new(FixedClock(Mutex::new(later(60))));
        let runtime = Arc::new(CatalogSourcesRuntime::new(
            store.clone(),
            Arc::new(KeyedSourceUrlCipher::new(Arc::new(RwLock::new(key)))),
            fetcher.clone(),
            events.clone(),
            clock.clone(),
            collector.clone(),
        ));
        Self {
            runtime,
            store,
            fetcher,
            events,
            clock,
            collector,
        }
    }

    /// A fresh runtime over the same ports and store calls, recovery pending.
    fn restarted(&self, harness: &Harness, key: EncryptionKey) -> Self {
        let store = Arc::new(RecordingStore::new(harness.store.clone()));
        let runtime = Arc::new(CatalogSourcesRuntime::new(
            store.clone(),
            Arc::new(KeyedSourceUrlCipher::new(Arc::new(RwLock::new(Some(key))))),
            self.fetcher.clone(),
            self.events.clone(),
            self.clock.clone(),
            self.collector.clone(),
        ));
        Self {
            runtime,
            store,
            fetcher: self.fetcher.clone(),
            events: self.events.clone(),
            clock: self.clock.clone(),
            collector: self.collector.clone(),
        }
    }

    pub(super) async fn recovered(self) -> Self {
        self.runtime.sync.recover().await.expect("recovery runs");
        self
    }

    /// Creates an enabled URL source.
    pub(super) async fn source(&self, name: &str) -> CatalogSource {
        self.runtime
            .sources
            .create(
                NewSourceInput {
                    name: name.to_owned(),
                    origin: NewSourceOrigin::Url(source_url()),
                    sync_interval_seconds: None,
                    enabled: true,
                },
                Some("user".to_owned()),
            )
            .await
            .expect("the source is created")
    }

    pub(super) async fn sync(&self, source_id: &str, list: Vec<u8>, allow: bool) -> SyncRunOutcome {
        self.fetcher.push(Reply::Body(chunked(&list, 4_096)));
        self.runtime
            .sync
            .run(source_id, SyncTrigger::Manual, SyncInput::fetch(allow))
            .await
            .expect("the sync runs")
    }
}

fn reason(error: &AppError) -> Option<&'static str> {
    error.reason()
}

async fn snapshot_rows(harness: &Harness) -> i64 {
    harness
        .count("SELECT COUNT(*) AS n FROM ps_catalog_source_snapshots", &[])
        .await
}

async fn active_offers(harness: &Harness, source_id: &str) -> i64 {
    harness
        .count(
            "SELECT COUNT(*) AS n FROM ps_catalog_offers o
               JOIN ps_catalog_source_snapshots s ON s.id = o.snapshot_id
              WHERE s.source_id = {} AND s.status = 'active'",
            &[SqlArg::Text(source_id.to_owned())],
        )
        .await
}

fn activated(outcome: &SyncRunOutcome) -> (i64, i64) {
    match outcome {
        SyncRunOutcome::Activated {
            generation,
            entries_accepted,
            ..
        } => (*generation, *entries_accepted),
        other => panic!("expected an activation, got {other:?}"),
    }
}

fn failed(outcome: &SyncRunOutcome) -> &'static str {
    match outcome {
        SyncRunOutcome::Failed { reason, .. } => reason,
        other => panic!("expected a failure, got {other:?}"),
    }
}

fn failed_status(outcome: &SyncRunOutcome) -> Option<u16> {
    match outcome {
        SyncRunOutcome::Failed { http_status, .. } => *http_status,
        other => panic!("expected a failure, got {other:?}"),
    }
}

async fn failure_reason(harness: &Harness, snapshot_id: &str) -> Option<String> {
    harness
        .rows(
            "SELECT failure_reason FROM ps_catalog_source_snapshots WHERE id = {}",
            &[SqlArg::Text(snapshot_id.to_owned())],
        )
        .await
        .first()
        .expect("the snapshot exists")
        .opt_text("failure_reason")
        .expect("text")
}

fn snapshot_of(outcome: &SyncRunOutcome) -> String {
    match outcome {
        SyncRunOutcome::Activated { snapshot_id, .. }
        | SyncRunOutcome::Failed { snapshot_id, .. }
        | SyncRunOutcome::Stopped { snapshot_id } => snapshot_id.clone(),
        SyncRunOutcome::Skipped => panic!("a skipped sync has no snapshot"),
    }
}

on_both_engines!(
    local_playlist_lifecycle,
    local_playlist_recovery,
    local_playlist_capacity,
    local_playlist_failed_upload_size,
    local_playlist_retry_schedule,
    local_playlist_protects_neighbors,
    sources_validate_seal_and_announce,
    sources_archive_and_unarchive,
    sources_list_and_history_check_their_pages,
    sources_refuse_an_edit_checked_against_an_old_url,
    sources_refuse_without_a_key_and_past_the_limit,
    sources_tell_an_unreadable_url_from_a_missing_key,
    sync_activates_then_replaces,
    migrated_account_still_fetches_with_the_original_ciphertext,
    sync_skips_expired_accounts_and_tries_the_next_after_auth_refusal,
    sync_tries_the_next_account_after_an_unreadable_or_useless_playlist,
    sync_does_not_contact_an_account_disabled_during_the_first_read,
    account_edits_preserve_provider_expiration_and_refuse_a_stale_write,
    replacing_an_account_address_clears_only_provider_expiration,
    legacy_url_replaces_only_the_first_account_and_the_last_account_can_be_removed,
    overdue_account_is_checked_without_syncing_its_healthy_source,
    refused_playlist_requests_only_the_remaining_busy_account,
    busy_after_check_interrupts_without_backoff,
    renewed_account_is_retried_only_once_while_waiting,
    busy_source_does_not_block_the_job_or_claim_a_snapshot,
    waiting_playlist_reloads_after_a_provider_check,
    provider_checks_respect_manual_settings_revision_and_deadline,
    provider_expiration_retries_hourly_and_manual_renewal_resumes_sync,
    unlimited_provider_capacity_clears_only_on_a_good_reply,
    sync_pauses_when_all_accounts_are_expired,
    source_accounts_accept_fifty_and_refuse_a_fifty_first,
    transfer_uses_the_next_account_at_the_expiration_boundary,
    sync_failures_carry_their_code,
    sync_of_an_upload_runs_end_to_end,
    uploads_are_refused_by_origin_and_size_before_a_claim,
    sync_aborts_on_a_store_failure,
    sync_is_superseded_by_a_concurrent_url_change,
    sync_leaves_an_orphan_the_next_claim_fails,
    sync_finishes_when_its_caller_is_dropped,
    sync_start_answers_once_the_snapshot_is_claimed,
    sync_fails_its_snapshot_on_a_panic_after_its_caller_left,
    http_sync_keeps_secrets_out_of_logs,
    mass_withdrawal_needs_permission,
    too_many_credentials_leave_no_active_offers,
    refusals_come_in_order_without_writes,
    secrets_never_leave,
    idle_tick_writes_nothing,
    tick_runs_its_phases_in_order,
    pruning_respects_its_budget,
    pruning_passes_over_a_failing_source,
    summary_retention_converges_without_offers_to_purge,
    summary_retention_passes_over_a_failing_source,
    pending_recovery_blocks_the_sync,
    cancellation_interrupts_due_sync_without_failing_or_postponing_source,
);

async fn sources_validate_seal_and_announce(harness: &Harness) {
    let area = Area::new(harness).recovered().await;
    let source = area.source("Fixture list").await;
    let sealed = source
        .url_encrypted
        .clone()
        .expect("a URL source keeps its URL");
    assert!(sealed.starts_with("enc:"), "the URL is sealed at rest");
    assert!(!sealed.contains(PASS) && !sealed.contains(USER));
    assert!(source.enabled);
    assert_eq!(
        area.events.all(),
        vec![CatalogSourceEvent::Changed {
            source_id: source.id.clone(),
            change: SourceChange::Created,
        }]
    );

    let named_after_secret = area
        .runtime
        .sources
        .create(
            NewSourceInput {
                name: format!("List of {USER}"),
                origin: NewSourceOrigin::Url(source_url()),
                sync_interval_seconds: None,
                enabled: true,
            },
            None,
        )
        .await
        .expect_err("a name that repeats a credential is refused");
    assert_eq!(
        reason(&named_after_secret),
        Some(refusal::NAME_CONTAINS_SECRET)
    );
    let short_interval = area
        .runtime
        .sources
        .create(
            NewSourceInput {
                name: "Other list".to_owned(),
                origin: NewSourceOrigin::Url(source_url()),
                sync_interval_seconds: Some(60),
                enabled: true,
            },
            None,
        )
        .await
        .expect_err("an interval under an hour is refused");
    assert_eq!(reason(&short_interval), Some(refusal::INTERVAL_INVALID));
    assert_eq!(area.events.all().len(), 1, "a refusal announces nothing");

    let upload = area
        .runtime
        .sources
        .create(
            NewSourceInput {
                name: "Uploaded list".to_owned(),
                origin: NewSourceOrigin::Upload,
                sync_interval_seconds: None,
                enabled: true,
            },
            None,
        )
        .await
        .expect("an upload source is created");
    assert!(!upload.enabled, "an uploaded source has no schedule");
    assert!(upload.url_encrypted.is_none());
    let replaced = area
        .runtime
        .sources
        .edit(EditSourceInput {
            id: upload.id.clone(),
            name: "Uploaded list".to_owned(),
            url: SourceUrlInput::Replace(source_url()),
            sync_interval_seconds: 86_400,
            enabled: true,
        })
        .await
        .expect_err("an uploaded source takes no URL");
    assert_eq!(reason(&replaced), Some(refusal::UPLOAD_HAS_NO_URL));

    let renamed = area
        .runtime
        .sources
        .edit(EditSourceInput {
            id: source.id.clone(),
            name: "Renamed list".to_owned(),
            url: SourceUrlInput::Keep,
            sync_interval_seconds: 7_200,
            enabled: false,
        })
        .await
        .expect("the edit keeps the URL");
    assert_eq!(renamed.name.as_str(), "Renamed list");
    assert!(!renamed.enabled);
    assert_eq!(
        renamed.url_encrypted, source.url_encrypted,
        "the sealed URL is kept"
    );
    assert_eq!(
        area.events.all().last(),
        Some(&CatalogSourceEvent::Changed {
            source_id: source.id.clone(),
            change: SourceChange::Edited,
        })
    );

    let missing = area
        .runtime
        .sources
        .get("no-such-source")
        .await
        .expect_err("a missing source is not found");
    assert_eq!(reason(&missing), Some(refusal::NOT_FOUND));
}

async fn sources_list_and_history_check_their_pages(harness: &Harness) {
    let area = Area::new(harness).recovered().await;
    let sources = &area.runtime.sources;
    let alpha = area.source("Alpha").await;
    let beta = area.source("Beta").await;
    sources.archive(&beta.id, None).await.expect("archived");
    let names = |listed: Vec<CatalogSource>| {
        listed
            .into_iter()
            .map(|source| source.name.as_str().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        names(sources.list(None, None, false).await.expect("list")),
        ["Alpha"]
    );
    assert_eq!(
        names(sources.list(None, None, true).await.expect("list")),
        ["Alpha", "Beta"]
    );
    assert_eq!(
        names(
            sources
                .list(Some("Alpha".to_owned()), Some(1), true)
                .await
                .expect("list")
        ),
        ["Beta"]
    );
    for size in [0, 101] {
        let error = sources
            .list(None, Some(size), true)
            .await
            .expect_err("a page size out of range");
        assert_eq!(reason(&error), Some(refusal::PAGE_LIMIT_INVALID));
    }
    let error = sources
        .list(Some(String::new()), None, true)
        .await
        .expect_err("an empty name cursor");
    assert_eq!(reason(&error), Some(refusal::PAGE_CURSOR_INVALID));

    for prefix in ["One", "Two", "Three"] {
        let outcome = area.sync(&alpha.id, films(prefix, 5), false).await;
        assert_eq!(activated(&outcome).1, 5);
    }
    let generations = |snapshots: Vec<CatalogSnapshot>| {
        snapshots
            .into_iter()
            .map(|snapshot| snapshot.generation)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        generations(
            sources
                .snapshots(&alpha.id, None, None)
                .await
                .expect("history")
        ),
        [3, 2, 1]
    );
    assert_eq!(
        generations(
            sources
                .snapshots(&alpha.id, Some(3), Some(1))
                .await
                .expect("history")
        ),
        [2]
    );
    assert!(
        sources
            .snapshots(&beta.id, None, None)
            .await
            .expect("an archived source keeps its history")
            .is_empty()
    );
    for size in [0, 101] {
        let error = sources
            .snapshots(&alpha.id, None, Some(size))
            .await
            .expect_err("a page size out of range");
        assert_eq!(reason(&error), Some(refusal::PAGE_LIMIT_INVALID));
    }
    let error = sources
        .snapshots(&alpha.id, Some(0), None)
        .await
        .expect_err("a generation below one");
    assert_eq!(reason(&error), Some(refusal::PAGE_CURSOR_INVALID));
    let error = sources
        .snapshots("no-such-source", None, None)
        .await
        .expect_err("an unknown source");
    assert_eq!(reason(&error), Some(refusal::NOT_FOUND));
    let error = sources
        .snapshots("not an id", None, None)
        .await
        .expect_err("an id outside the domain");
    assert_eq!(reason(&error), Some(refusal::ID_INVALID));
}

async fn sources_archive_and_unarchive(harness: &Harness) {
    let area = Area::new(harness).recovered().await;
    let source = area.source("Fixture list").await;
    let archived = area
        .runtime
        .sources
        .archive(&source.id, Some("user".to_owned()))
        .await
        .expect("the source is archived");
    assert!(archived.archived_at.is_some());
    let events = area.events.all().len();
    area.runtime
        .sources
        .archive(&source.id, Some("user".to_owned()))
        .await
        .expect("archiving again is a no-op");
    assert_eq!(area.events.all().len(), events, "a no-op announces nothing");
    let edit = area
        .runtime
        .sources
        .edit(EditSourceInput {
            id: source.id.clone(),
            name: "Fixture list".to_owned(),
            url: SourceUrlInput::Keep,
            sync_interval_seconds: 86_400,
            enabled: true,
        })
        .await
        .expect_err("an archived source is not edited");
    assert_eq!(reason(&edit), Some(refusal::ARCHIVED));
    let back = area
        .runtime
        .sources
        .unarchive(&source.id)
        .await
        .expect("the source comes back");
    assert!(back.archived_at.is_none());

    let upload = area
        .runtime
        .sources
        .create(
            NewSourceInput {
                name: "Uploaded list".to_owned(),
                origin: NewSourceOrigin::Upload,
                sync_interval_seconds: None,
                enabled: false,
            },
            None,
        )
        .await
        .expect("an upload source is created");
    area.runtime
        .sources
        .archive(&upload.id, None)
        .await
        .expect("archived");
    area.store.clear();
    let upload_back = area
        .runtime
        .sources
        .unarchive(&upload.id)
        .await
        .expect("unarchived");
    assert!(!upload_back.enabled, "an uploaded source stays unscheduled");
    assert_eq!(upload_back.next_sync_at, None);
    assert_eq!(area.store.writes(), ["unarchive_source"], "one write");
    let events = area.events.all().len();
    let again = area
        .runtime
        .sources
        .unarchive(&upload.id)
        .await
        .expect("unarchiving again is a no-op");
    assert_eq!(again, upload_back);
    assert_eq!(area.events.all().len(), events, "a no-op announces nothing");
    assert_eq!(
        area.events
            .all()
            .iter()
            .filter(|event| matches!(
                event,
                CatalogSourceEvent::Changed {
                    change: SourceChange::Unarchived,
                    ..
                }
            ))
            .count(),
        2
    );
}

async fn sources_refuse_an_edit_checked_against_an_old_url(harness: &Harness) {
    let area = Area::new(harness).recovered().await;
    let source = area.source("Fixture list").await;
    let sealed = EncryptedSourceUrl::parse(
        source
            .url_encrypted
            .clone()
            .expect("a URL source keeps its URL"),
    )
    .expect("sealed");
    // Another operator replaces the URL after this edit read and checked
    // the source, before it writes.
    *area.store.edit_first.lock().expect("lock") = Some(CatalogSourceEdit {
        id: source.id.clone(),
        name: source.name.clone(),
        url: SourceUrlChange::Replace(sealed),
        network_policy: source.network_policy,
        sync_interval: source.sync_interval,
        enabled: source.enabled,
        expected_url_revision: None,
    });
    let events = area.events.all().len();
    let error = area
        .runtime
        .sources
        .edit(EditSourceInput {
            id: source.id.clone(),
            name: "Renamed against the old URL".to_owned(),
            url: SourceUrlInput::Keep,
            sync_interval_seconds: 86_400,
            enabled: true,
        })
        .await
        .expect_err("the edit lost the race");
    assert_eq!(reason(&error), Some(refusal::EDIT_CONFLICT));
    let stored = area.runtime.sources.get(&source.id).await.expect("read");
    assert_eq!(stored.name, source.name, "the late name was not written");
    assert_eq!(stored.url_revision, source.url_revision + 1);
    assert_eq!(
        area.events.all().len(),
        events,
        "a refused edit announces nothing"
    );

    // Read again, the same edit goes through.
    let renamed = area
        .runtime
        .sources
        .edit(EditSourceInput {
            id: source.id.clone(),
            name: "Renamed against the old URL".to_owned(),
            url: SourceUrlInput::Keep,
            sync_interval_seconds: 86_400,
            enabled: true,
        })
        .await
        .expect("the edit runs on the revision in force");
    assert_eq!(renamed.name.as_str(), "Renamed against the old URL");
}

async fn sources_tell_an_unreadable_url_from_a_missing_key(harness: &Harness) {
    let area = Area::new(harness).recovered().await;
    let source = area.source("Fixture list").await;
    // Another key does not open the stored URL: the key is there, the URL is
    // unreadable.
    let rekeyed = area
        .restarted(harness, EncryptionKey::generate())
        .recovered()
        .await;
    let edit = rekeyed
        .runtime
        .sources
        .edit(EditSourceInput {
            id: source.id.clone(),
            name: "Fixture list".to_owned(),
            url: SourceUrlInput::Keep,
            sync_interval_seconds: 86_400,
            enabled: true,
        })
        .await
        .expect_err("the stored URL does not open");
    assert_eq!(reason(&edit), Some(refusal::URL_UNREADABLE));
    let outcome = rekeyed
        .runtime
        .sync
        .run(&source.id, SyncTrigger::Manual, SyncInput::fetch(false))
        .await
        .expect("the sync runs");
    assert_eq!(failed(&outcome), refusal::URL_UNREADABLE);
    assert!(
        rekeyed.fetcher.opened_urls().is_empty(),
        "nothing is fetched"
    );

    // Without a key at all, the key is what is missing.
    let keyless = Area::with_key(harness, None).recovered().await;
    let edit = keyless
        .runtime
        .sources
        .edit(EditSourceInput {
            id: source.id.clone(),
            name: "Fixture list".to_owned(),
            url: SourceUrlInput::Keep,
            sync_interval_seconds: 86_400,
            enabled: true,
        })
        .await
        .expect_err("no key");
    assert_eq!(reason(&edit), Some(refusal::ENCRYPTION_KEY_UNAVAILABLE));
}

async fn sources_refuse_without_a_key_and_past_the_limit(harness: &Harness) {
    let keyless = Area::with_key(harness, None);
    let error = keyless
        .runtime
        .sources
        .create(
            NewSourceInput {
                name: "Fixture list".to_owned(),
                origin: NewSourceOrigin::Url(source_url()),
                sync_interval_seconds: None,
                enabled: true,
            },
            None,
        )
        .await
        .expect_err("nothing is stored without a key");
    assert_eq!(reason(&error), Some(refusal::ENCRYPTION_KEY_UNAVAILABLE));
    assert_eq!(
        harness
            .count("SELECT COUNT(*) AS n FROM ps_catalog_sources", &[])
            .await,
        0
    );

    for n in 0..100 {
        harness
            .source(&format!("seed-{n}"), &format!("Seed {n}"))
            .await;
    }
    let area = Area::new(harness);
    let error = area
        .runtime
        .sources
        .create(
            NewSourceInput {
                name: "One too many".to_owned(),
                origin: NewSourceOrigin::Upload,
                sync_interval_seconds: None,
                enabled: false,
            },
            None,
        )
        .await
        .expect_err("the instance holds 100 sources");
    assert_eq!(reason(&error), Some(refusal::LIMIT_REACHED));
}

async fn sync_activates_then_replaces(harness: &Harness) {
    let area = Area::new(harness).recovered().await;
    let source = area.source("Fixture list").await;
    let first = area.sync(&source.id, films("Alpha", 300), false).await;
    assert_eq!(activated(&first), (1, 300));
    assert_eq!(
        area.fetcher.opened_urls(),
        vec![source_url()],
        "the fetcher gets the URL the source sealed"
    );
    assert_eq!(active_offers(harness, &source.id).await, 300);
    let row = harness
        .rows(
            "SELECT entries_accepted, entries_rejected, bytes_read, key_fingerprint
               FROM ps_catalog_source_snapshots WHERE source_id = {} AND status = 'active'",
            &[SqlArg::Text(source.id.clone())],
        )
        .await;
    let row = row.first().expect("one active snapshot");
    assert_eq!(row.i64("entries_accepted").expect("count"), 300);
    assert_eq!(row.i64("entries_rejected").expect("count"), 0);
    assert_eq!(
        row.i64("bytes_read").expect("bytes"),
        i64::try_from(films("Alpha", 300).len()).expect("small")
    );
    let fingerprint = row.text("key_fingerprint").expect("a fingerprint");
    assert!(!fingerprint.is_empty());
    assert!(matches!(
        area.events.all().last(),
        Some(CatalogSourceEvent::SnapshotActivated {
            generation: 1,
            entries_accepted: 300,
            ..
        })
    ));

    let second = area.sync(&source.id, films("Beta", 310), false).await;
    assert_eq!(activated(&second), (2, 310));
    assert_eq!(
        harness.statuses(&source.id).await,
        vec![(1, "superseded".to_owned()), (2, "active".to_owned())]
    );
    assert_eq!(active_offers(harness, &source.id).await, 310);
    let source = area.runtime.sources.get(&source.id).await.expect("read");
    assert_eq!(source.last_sync_generation, Some(2));
    assert_eq!(source.last_sync_entries_accepted, Some(310));
}

async fn sync_failures_carry_their_code(harness: &Harness) {
    let area = Area::new(harness).recovered().await;
    let source = area.source("Fixture list").await;

    let empty = area.sync(&source.id, b"#EXTM3U\n".to_vec(), false).await;
    assert_eq!(failed(&empty), refusal::EMPTY);
    let read = area.runtime.sources.get(&source.id).await.expect("read");
    assert_eq!(read.last_sync_reason, Some(refusal::EMPTY));
    assert!(matches!(
        area.events.all().last(),
        Some(CatalogSourceEvent::SyncFailed {
            reason: refusal::EMPTY,
            ..
        })
    ));

    let list = films("Alpha", 300);
    let half = list.len() / 2;
    area.fetcher.push(Reply::Cut(
        chunked(list.get(..half).expect("half"), 4_096),
        CatalogRefusal::new(refusal::TRUNCATED),
    ));
    let truncated = area
        .runtime
        .sync
        .run(&source.id, SyncTrigger::Manual, SyncInput::fetch(false))
        .await
        .expect("the sync runs");
    assert_eq!(failed(&truncated), refusal::TRUNCATED);

    area.fetcher.push(Reply::Refuse(
        CatalogRefusal::new(refusal::FETCH_FAILED).with_status(500),
    ));
    let refused = area
        .runtime
        .sync
        .run(&source.id, SyncTrigger::Manual, SyncInput::fetch(false))
        .await
        .expect("the sync runs");
    assert_eq!(failed(&refused), refusal::FETCH_FAILED);
    assert_eq!(failed_status(&refused), Some(500), "the status comes back");
    assert_eq!(
        failure_reason(harness, &snapshot_of(&refused))
            .await
            .as_deref(),
        Some(refusal::FETCH_FAILED),
        "the snapshot keeps the code only"
    );

    let foreign = area
        .sync(
            &source.id,
            b"<html><body>not a list</body></html>\n".to_vec(),
            false,
        )
        .await;
    assert_eq!(failed(&foreign), refusal::NOT_M3U);

    let hls = area
        .sync(
            &source.id,
            b"#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:10\n".to_vec(),
            false,
        )
        .await;
    assert_eq!(failed(&hls), refusal::HLS_MANIFEST);

    assert_eq!(active_offers(harness, &source.id).await, 0);
    assert!(
        harness
            .statuses(&source.id)
            .await
            .iter()
            .all(|(_, status)| status == "failed")
    );
}

async fn uploads_are_refused_by_origin_and_size_before_a_claim(harness: &Harness) {
    let area = Area::new(harness).recovered().await;
    // A URL source syncs only from its URL.
    let url_source = area.source("Fixture list").await;
    let refused = area
        .runtime
        .sync
        .start(
            &url_source.id,
            SyncTrigger::Upload,
            SyncInput::upload(films("Alpha", 2), false),
        )
        .await
        .expect_err("an upload to a URL source is refused");
    assert_eq!(reason(&refused), Some(refusal::UPLOAD_ORIGIN_URL));
    assert!(harness.statuses(&url_source.id).await.is_empty());
    assert!(area.fetcher.opened_urls().is_empty(), "nothing is fetched");

    // An upload above the cap is refused before its snapshot is claimed.
    let upload_source = area
        .runtime
        .sources
        .create(
            NewSourceInput {
                name: "Uploaded list".to_owned(),
                origin: NewSourceOrigin::Upload,
                sync_interval_seconds: None,
                enabled: false,
            },
            None,
        )
        .await
        .expect("created");
    let capped = CatalogSourcesRuntime::with_sync_limits(
        area.store.clone(),
        Arc::new(KeyedSourceUrlCipher::new(Arc::new(RwLock::new(None)))),
        area.fetcher.clone(),
        area.events.clone(),
        area.clock.clone(),
        area.collector.clone(),
        SyncLimits {
            max_upload_bytes: 16,
            ..SyncLimits::default()
        },
    );
    capped.sync.recover().await.expect("recovery runs");
    let too_large = capped
        .sync
        .start(
            &upload_source.id,
            SyncTrigger::Upload,
            SyncInput::upload(vec![b'#'; 17], false),
        )
        .await
        .expect_err("an upload above the cap is refused");
    assert_eq!(reason(&too_large), Some(refusal::BODY_TOO_LARGE));
    assert!(harness.statuses(&upload_source.id).await.is_empty());
}

async fn sync_of_an_upload_runs_end_to_end(harness: &Harness) {
    let area = Area::new(harness).recovered().await;
    let source = area
        .runtime
        .sources
        .create(
            NewSourceInput {
                name: "Uploaded list".to_owned(),
                origin: NewSourceOrigin::Upload,
                sync_interval_seconds: None,
                enabled: false,
            },
            None,
        )
        .await
        .expect("created");
    // Without the list, an uploaded source has nothing to read.
    let nothing = area
        .runtime
        .sync
        .run(&source.id, SyncTrigger::Manual, SyncInput::fetch(false))
        .await
        .expect_err("no URL to fetch");
    assert_eq!(reason(&nothing), Some(refusal::URL_REQUIRED));

    let outcome = area
        .runtime
        .sync
        .run(
            &source.id,
            SyncTrigger::Upload,
            SyncInput::upload(films("Alpha", 12), false),
        )
        .await
        .expect("the upload syncs");
    assert_eq!(activated(&outcome), (1, 12));
    assert_eq!(active_offers(harness, &source.id).await, 12);
    assert!(area.fetcher.opened_urls().is_empty(), "nothing is fetched");
    let read = area.runtime.sources.get(&source.id).await.expect("read");
    assert_eq!(read.last_generation, 1);
    assert!(!read.enabled, "an upload never schedules itself");
    assert_eq!(read.next_sync_at, None);
    assert!(matches!(
        area.events.all().last(),
        Some(CatalogSourceEvent::SnapshotActivated {
            generation: 1,
            entries_accepted: 12,
            ..
        })
    ));

    // A second upload replaces the first.
    let second = area
        .runtime
        .sync
        .run(
            &source.id,
            SyncTrigger::Upload,
            SyncInput::upload(films("Beta", 8), true),
        )
        .await
        .expect("the upload syncs");
    assert_eq!(activated(&second), (2, 8));
    assert_eq!(
        harness.statuses(&source.id).await,
        [(1, "superseded".to_owned()), (2, "active".to_owned())]
    );
}

async fn sync_aborts_on_a_store_failure(harness: &Harness) {
    let area = Area::new(harness).recovered().await;
    let source = area.source("Fixture list").await;
    area.store.fail_activation.store(true, Ordering::SeqCst);
    let outcome = area.sync(&source.id, films("Alpha", 10), false).await;
    assert_eq!(failed(&outcome), refusal::SYNC_ABORTED);
    assert_eq!(failed_status(&outcome), None);
    assert_eq!(
        failure_reason(harness, &snapshot_of(&outcome))
            .await
            .as_deref(),
        Some(refusal::SYNC_ABORTED)
    );
    assert!(matches!(
        area.events.all().last(),
        Some(CatalogSourceEvent::SyncFailed {
            reason: refusal::SYNC_ABORTED,
            ..
        })
    ));
    assert_eq!(active_offers(harness, &source.id).await, 0);
}

async fn sync_is_superseded_by_a_concurrent_url_change(harness: &Harness) {
    let area = Area::new(harness).recovered().await;
    let source = area.source("Fixture list").await;
    let release = Arc::new(tokio::sync::Notify::new());
    area.fetcher.push(Reply::Held(
        chunked(&films("Alpha", 10), 4_096),
        release.clone(),
    ));
    let opened = area.fetcher.opened.notified();
    let runtime = area.runtime.clone();
    let source_id = source.id.clone();
    let in_flight = tokio::spawn(async move {
        runtime
            .sync
            .run(&source_id, SyncTrigger::Manual, SyncInput::fetch(false))
            .await
    });
    bounded("the fetch opening", opened).await;
    // The operator moves the URL while the list is read.
    area.runtime
        .sources
        .edit(EditSourceInput {
            id: source.id.clone(),
            name: "Fixture list".to_owned(),
            url: SourceUrlInput::Replace(format!("{}&moved=1", source_url())),
            sync_interval_seconds: 86_400,
            enabled: true,
        })
        .await
        .expect("an edit does not wait for the sync");
    release.notify_one();
    let outcome = bounded("the held sync ending", in_flight)
        .await
        .expect("joined")
        .expect("the sync ends");
    assert_eq!(failed(&outcome), refusal::SYNC_SUPERSEDED);
    assert_eq!(
        failure_reason(harness, &snapshot_of(&outcome))
            .await
            .as_deref(),
        Some(refusal::SYNC_SUPERSEDED)
    );
    assert_eq!(active_offers(harness, &source.id).await, 0);
}

async fn sync_leaves_an_orphan_the_next_claim_fails(harness: &Harness) {
    let area = Area::new(harness).recovered().await;
    let source = area.source("Fixture list").await;
    // The activation and the compare-and-set of the failure both fail: the
    // snapshot is left building.
    area.store.fail_activation.store(true, Ordering::SeqCst);
    area.store.fail_failure.store(true, Ordering::SeqCst);
    area.fetcher
        .push(Reply::Body(chunked(&films("Alpha", 10), 4_096)));
    let error = area
        .runtime
        .sync
        .run(&source.id, SyncTrigger::Manual, SyncInput::fetch(false))
        .await
        .expect_err("the store failed twice");
    assert_eq!(reason(&error), None, "a store error, not a refusal");
    assert_eq!(
        harness.statuses(&source.id).await,
        [(1, "building".to_owned())]
    );

    // The next sync takes the lock, finds the orphan, fails it as
    // interrupted in its claim and goes on.
    area.store.fail_activation.store(false, Ordering::SeqCst);
    area.store.fail_failure.store(false, Ordering::SeqCst);
    let outcome = area.sync(&source.id, films("Beta", 10), false).await;
    assert_eq!(activated(&outcome), (2, 10));
    assert_eq!(
        harness.statuses(&source.id).await,
        [(1, "failed".to_owned()), (2, "active".to_owned())]
    );
    let orphan = harness
        .rows(
            "SELECT failure_reason FROM ps_catalog_source_snapshots
              WHERE source_id = {} AND generation = 1",
            &[SqlArg::Text(source.id.clone())],
        )
        .await;
    assert_eq!(
        orphan
            .first()
            .expect("the orphan")
            .opt_text("failure_reason")
            .expect("text")
            .as_deref(),
        Some(refusal::SYNC_INTERRUPTED)
    );
}

async fn sync_finishes_when_its_caller_is_dropped(harness: &Harness) {
    let area = Area::new(harness).recovered().await;
    let source = area.source("Fixture list").await;
    let release = Arc::new(tokio::sync::Notify::new());
    area.fetcher.push(Reply::Held(
        chunked(&films("Alpha", 10), 4_096),
        release.clone(),
    ));
    let opened = area.fetcher.opened.notified();
    let runtime = area.runtime.clone();
    let source_id = source.id.clone();
    let caller = tokio::spawn(async move {
        runtime
            .sync
            .run(&source_id, SyncTrigger::Manual, SyncInput::fetch(false))
            .await
    });
    bounded("the fetch opening", opened).await;
    // The claim is done and the list is being read: drop the caller.
    caller.abort();
    let dropped = bounded("the caller stopping", caller).await;
    assert!(
        dropped.is_err_and(|error| error.is_cancelled()),
        "the caller was dropped"
    );

    // The sync's own task still holds the source's lock.
    let busy = area
        .runtime
        .sync
        .run(&source.id, SyncTrigger::Manual, SyncInput::fetch(false))
        .await
        .expect_err("the sync goes on without its caller");
    assert_eq!(reason(&busy), Some(refusal::SYNC_IN_PROGRESS));

    // Released, it takes its snapshot to a terminal on its own.
    release.notify_one();
    area.events
        .wait_for("the activation of the dropped sync", |event| {
            matches!(
                event,
                CatalogSourceEvent::SnapshotActivated { generation: 1, .. }
            )
        })
        .await;
    assert_eq!(
        harness.statuses(&source.id).await,
        [(1, "active".to_owned())]
    );

    // The next sync claims normally, nothing left behind.
    let next = area.sync(&source.id, films("Beta", 10), false).await;
    assert_eq!(activated(&next), (2, 10));
    assert_eq!(
        harness.statuses(&source.id).await,
        [(1, "superseded".to_owned()), (2, "active".to_owned())]
    );
}

async fn sync_start_answers_once_the_snapshot_is_claimed(harness: &Harness) {
    let area = Area::new(harness).recovered().await;
    let source = area.source("Fixture list").await;
    let release = Arc::new(tokio::sync::Notify::new());
    area.fetcher.push(Reply::Held(
        chunked(&films("Alpha", 10), 4_096),
        release.clone(),
    ));
    let start = area
        .runtime
        .sync
        .start(&source.id, SyncTrigger::Manual, SyncInput::fetch(false))
        .await
        .expect("the sync starts");
    let SyncStart::Started(started) = start else {
        panic!("expected a started sync");
    };
    assert_eq!(started.source_id, source.id);
    assert_eq!(started.generation, 1);
    // The list is held, so nothing past the claim can have happened.
    assert_eq!(
        harness.statuses(&source.id).await,
        [(1, "building".to_owned())]
    );
    let busy = area
        .runtime
        .sync
        .start(&source.id, SyncTrigger::Manual, SyncInput::fetch(false))
        .await
        .expect_err("the started sync holds the source");
    assert_eq!(reason(&busy), Some(refusal::SYNC_IN_PROGRESS));

    let snapshot_id = started.snapshot_id.clone();
    release.notify_one();
    let outcome = bounded("the end of the started sync", (*started).outcome())
        .await
        .expect("the sync ends");
    assert_eq!(activated(&outcome), (1, 10));
    assert_eq!(snapshot_of(&outcome), snapshot_id);
    assert_eq!(
        harness.statuses(&source.id).await,
        [(1, "active".to_owned())]
    );
}

async fn sync_fails_its_snapshot_on_a_panic_after_its_caller_left(harness: &Harness) {
    let area = Area::new(harness).recovered().await;
    let source = area.source("Fixture list").await;
    let release = Arc::new(tokio::sync::Notify::new());
    area.fetcher.push(Reply::Held(
        chunked(&films("Alpha", 10), 4_096),
        release.clone(),
    ));
    area.store.panic_activation.store(true, Ordering::SeqCst);
    area.store.clear();
    let opened = area.fetcher.opened.notified();
    let runtime = area.runtime.clone();
    let source_id = source.id.clone();
    let caller = tokio::spawn(async move {
        runtime
            .sync
            .run(&source_id, SyncTrigger::Manual, SyncInput::fetch(false))
            .await
    });
    bounded("the fetch opening", opened).await;
    caller.abort();
    let dropped = bounded("the caller stopping", caller).await;
    assert!(
        dropped.is_err_and(|error| error.is_cancelled()),
        "the caller was dropped"
    );

    // With nobody waiting, the activation panics; the task itself fails
    // the snapshot.
    release.notify_one();
    area.events
        .wait_for("the failure of the panicked sync", |event| {
            matches!(
                event,
                CatalogSourceEvent::SyncFailed {
                    reason: refusal::SYNC_ABORTED,
                    ..
                }
            )
        })
        .await;
    assert_eq!(
        harness.statuses(&source.id).await,
        [(1, "failed".to_owned())]
    );
    let snapshot = harness
        .rows(
            "SELECT id FROM ps_catalog_source_snapshots WHERE source_id = {}",
            &[SqlArg::Text(source.id.clone())],
        )
        .await
        .first()
        .expect("the snapshot")
        .text("id")
        .expect("text");
    assert_eq!(
        failure_reason(harness, &snapshot).await.as_deref(),
        Some(refusal::SYNC_ABORTED)
    );
    assert_eq!(
        area.store
            .calls()
            .iter()
            .filter(|call| **call == "claim_snapshot")
            .count(),
        1,
        "no other claim took the snapshot out of building"
    );

    // The lock went with the task: the next sync claims normally.
    area.store.panic_activation.store(false, Ordering::SeqCst);
    let next = area.sync(&source.id, films("Beta", 10), false).await;
    assert_eq!(activated(&next), (2, 10));
}

/// A local HTTP fixture: the list path redirects once to a path that
/// carries the synthetic credentials, which answers the list; `/broken`
/// answers 500. One request per connection.
async fn list_server(list: Vec<u8>) -> u16 {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let port = listener.local_addr().expect("address").port();
    let list = Arc::new(list);
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let list = Arc::clone(&list);
            tokio::spawn(async move {
                let mut head = Vec::new();
                let mut buffer = [0u8; 2048];
                while !head.windows(4).any(|window| window == b"\r\n\r\n") {
                    match stream.read(&mut buffer).await {
                        Ok(0) | Err(_) => return,
                        Ok(read) => head.extend_from_slice(&buffer[..read]),
                    }
                }
                let line = String::from_utf8_lossy(&head);
                let path = line.split_whitespace().nth(1).unwrap_or("/").to_owned();
                let response = if path.starts_with("/get.php") {
                    format!(
                        "HTTP/1.1 302 Found\r\nlocation: /list.m3u?username={USER}&password={PASS}\r\n\
                         content-length: 0\r\nconnection: close\r\n\r\n"
                    )
                    .into_bytes()
                } else if path.starts_with("/list.m3u") {
                    let mut response = format!(
                        "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                        list.len()
                    )
                    .into_bytes();
                    response.extend_from_slice(&list);
                    response
                } else {
                    b"HTTP/1.1 500 Internal Server Error\r\ncontent-length: 0\r\n\
                      connection: close\r\n\r\n"
                        .to_vec()
                };
                let _ = stream.write_all(&response).await;
                let _ = stream.shutdown().await;
            });
        }
    });
    port
}

async fn http_sync_keeps_secrets_out_of_logs(harness: &Harness) {
    let mut list = String::from_utf8(films("Alpha", 20)).expect("utf-8");
    let _ = write!(
        list,
        "#EXTINF:-1 tvg-name=\"{PASS}\" group-title=\"Movies\",Leaked {USER} Film (2002)\n\
         https://example.invalid/movie/{USER}/{PASS}/99.mkv\n"
    );
    let port = list_server(list.into_bytes()).await;
    let logs = LogCapture::default();
    let mut seen = String::new();
    async {
        let store = Arc::new(RecordingStore::new(harness.store.clone()));
        let events = Arc::new(RecordedEvents::default());
        let runtime = CatalogSourcesRuntime::new(
            store,
            Arc::new(KeyedSourceUrlCipher::new(Arc::new(RwLock::new(Some(
                EncryptionKey::generate(),
            ))))),
            Arc::new(HttpCatalogListFetcher::for_fixture_ports(
                FetchLimits::default(),
                &[port],
            )),
            events.clone(),
            Arc::new(FixedClock(Mutex::new(later(60)))),
            Arc::new(EmptyCatalog),
        );
        runtime.sync.recover().await.expect("recovery runs");
        let mut ids = Vec::new();
        for (name, path) in [
            ("Fixture list", "get.php"),
            ("Broken list", "broken/get.php"),
        ] {
            let source = runtime
                .sources
                .create(
                    NewSourceInput {
                        name: name.to_owned(),
                        origin: NewSourceOrigin::Url(format!(
                            "http://127.0.0.1:{port}/{path}?username={USER}&password={PASS}&type=m3u_plus"
                        )),
                        sync_interval_seconds: None,
                        enabled: true,
                    },
                    None,
                )
                .await
                .expect("created");
            let _ = write!(seen, "{source:?}");
            ids.push(source.id);
        }
        let good = runtime
            .sync
            .run(&ids[0], SyncTrigger::Manual, SyncInput::fetch(false))
            .await
            .expect("the sync runs");
        assert_eq!(activated(&good).0, 1, "the list came through the redirect");
        let checked = runtime.sources.accounts(&ids).await.unwrap();
        assert!(checked.iter().any(|account| account.source_id == ids[0]
            && account.check_reason == Some(refusal::FETCH_FAILED)));
        let _ = write!(seen, "{checked:?}");
        let _ = write!(seen, "{good:?}");
        let broken = runtime
            .sync
            .run(&ids[1], SyncTrigger::Manual, SyncInput::fetch(false))
            .await
            .expect("the sync runs");
        assert_eq!(failed(&broken), refusal::FETCH_FAILED);
        assert_eq!(failed_status(&broken), Some(500));
        let _ = write!(seen, "{broken:?}");
        let tick = runtime.job.tick().await;
        let _ = write!(seen, "{tick:?} {:?}", events.all());
    }
    .with_subscriber(logs.clone())
    .await;

    assert_clean("an outcome, error, event or debug form", &seen);
    let captured = logs.0.lock().expect("lock").clone();
    assert!(
        captured.contains("catalog source snapshot activated")
            && captured.contains("catalog source sync failed"),
        "the sync task's own logs were captured: {captured}"
    );
    assert_clean("a log line", &captured);
    assert_database_clean(harness).await;
}

async fn mass_withdrawal_needs_permission(harness: &Harness) {
    let area = Area::new(harness).recovered().await;
    let source = area.source("Fixture list").await;
    activated(&area.sync(&source.id, films("Alpha", 300), false).await);

    let shrunk = area.sync(&source.id, films("Alpha", 100), false).await;
    assert_eq!(failed(&shrunk), refusal::MASS_WITHDRAWAL);
    assert_eq!(
        active_offers(harness, &source.id).await,
        300,
        "the active snapshot stays"
    );

    let allowed = area.sync(&source.id, films("Alpha", 100), true).await;
    assert_eq!(activated(&allowed), (3, 100));
    assert_eq!(active_offers(harness, &source.id).await, 100);
}

async fn too_many_credentials_leave_no_active_offers(harness: &Harness) {
    let area = Area::new(harness).recovered().await;
    let source = area.source("Fixture list").await;
    let mut list = String::from("#EXTM3U\n");
    for n in 0..1_024 {
        let _ = write!(
            list,
            "#EXTINF:-1 group-title=\"Movies\",Film {n} (2001)\n\
             https://example.invalid/vod/{n}.mkv?token=tok{n:05}\n"
        );
    }
    let outcome = area.sync(&source.id, list.into_bytes(), false).await;
    assert_eq!(failed(&outcome), refusal::TOO_MANY_CREDENTIALS);
    assert_eq!(active_offers(harness, &source.id).await, 0);
    assert_eq!(
        area.store
            .inner
            .active_entries_accepted(&source.id)
            .await
            .expect("read"),
        None
    );
}

async fn refusals_come_in_order_without_writes(harness: &Harness) {
    let area = Area::new(harness);
    let source = area.source("Fixture list").await;

    let before = snapshot_rows(harness).await;
    let pending = area
        .runtime
        .sync
        .run(&source.id, SyncTrigger::Manual, SyncInput::fetch(false))
        .await
        .expect_err("syncs wait for the recovery");
    assert_eq!(reason(&pending), Some(refusal::RECOVERY_PENDING));
    assert_eq!(snapshot_rows(harness).await, before);
    let area = area.recovered().await;

    // A sync in flight holds the source's lock.
    let release = Arc::new(tokio::sync::Notify::new());
    area.fetcher.push(Reply::Held(
        chunked(&films("Alpha", 10), 4_096),
        release.clone(),
    ));
    let opened = area.fetcher.opened.notified();
    let runtime = area.runtime.clone();
    let source_id = source.id.clone();
    let in_flight = tokio::spawn(async move {
        runtime
            .sync
            .run(&source_id, SyncTrigger::Manual, SyncInput::fetch(false))
            .await
    });
    bounded("the fetch opening", opened).await;
    let rows_in_flight = snapshot_rows(harness).await;
    area.runtime
        .sources
        .archive(&source.id, None)
        .await
        .expect("archiving does not wait for the sync");
    let busy = area
        .runtime
        .sync
        .run(&source.id, SyncTrigger::Manual, SyncInput::fetch(false))
        .await
        .expect_err("the lock is held");
    assert_eq!(
        reason(&busy),
        Some(refusal::SYNC_IN_PROGRESS),
        "the lock is checked before the archive"
    );
    assert_eq!(snapshot_rows(harness).await, rows_in_flight);
    release.notify_one();
    let stopped = bounded("the held sync ending", in_flight)
        .await
        .expect("joined")
        .expect("the sync ends");
    assert!(
        matches!(stopped, SyncRunOutcome::Stopped { .. }),
        "an archived source stops the sync: {stopped:?}"
    );

    let archived = area
        .runtime
        .sync
        .run(&source.id, SyncTrigger::Manual, SyncInput::fetch(false))
        .await
        .expect_err("an archived source is not synced");
    assert_eq!(reason(&archived), Some(refusal::ARCHIVED));

    let disabled = area.source("Disabled list").await;
    area.runtime
        .sources
        .edit(EditSourceInput {
            id: disabled.id.clone(),
            name: "Disabled list".to_owned(),
            url: SourceUrlInput::Keep,
            sync_interval_seconds: 86_400,
            enabled: false,
        })
        .await
        .expect("disabled");
    let rows = snapshot_rows(harness).await;
    area.store.clear();
    let skipped = area
        .runtime
        .sync
        .run(&disabled.id, SyncTrigger::Schedule, SyncInput::scheduled())
        .await
        .expect("a scheduled sync of a disabled source leaves silently");
    assert_eq!(skipped, SyncRunOutcome::Skipped);
    assert_eq!(snapshot_rows(harness).await, rows);
    assert!(area.store.writes().is_empty(), "{:?}", area.store.calls());
}

/// Every field and message of every event, as text.
#[derive(Clone, Default)]
struct LogCapture(Arc<Mutex<String>>);

struct FieldText<'a>(&'a mut String);

impl tracing::field::Visit for FieldText<'_> {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        let _ = write!(self.0, "{}={value:?} ", field.name());
    }
}

impl tracing::Subscriber for LogCapture {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        span.record(&mut FieldText(&mut self.0.lock().expect("lock")));
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _: &tracing::span::Id, values: &tracing::span::Record<'_>) {
        values.record(&mut FieldText(&mut self.0.lock().expect("lock")));
    }

    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        event.record(&mut FieldText(&mut self.0.lock().expect("lock")));
    }

    fn enter(&self, _: &tracing::span::Id) {}

    fn exit(&self, _: &tracing::span::Id) {}
}

fn assert_clean(what: &str, text: &str) {
    let lower = text.to_lowercase();
    for secret in [USER, PASS, "get.php"] {
        assert!(!lower.contains(secret), "{what} leaks a synthetic secret");
    }
}

/// No stored text of the area holds the synthetic credentials.
async fn assert_database_clean(harness: &Harness) {
    for (table, columns) in [
        (
            "ps_catalog_sources",
            "name || '|' || COALESCE(url_encrypted, '') || '|' || COALESCE(last_sync_reason, '')",
        ),
        (
            "ps_catalog_source_snapshots",
            "COALESCE(failure_reason, '') || '|' || rejections_json || '|' \
             || COALESCE(key_fingerprint, '')",
        ),
        (
            "ps_catalog_offers",
            "offer_key || '|' || title_raw || '|' || title_normalized || '|' \
             || COALESCE(group_title, '') || '|' || COALESCE(tvg_id, '') || '|' \
             || COALESCE(tvg_name, '') || '|' || COALESCE(audio_hints_json, '')",
        ),
    ] {
        let rows = harness
            .rows(&format!("SELECT {columns} AS v FROM {table}"), &[])
            .await;
        assert!(!rows.is_empty(), "{table} has rows to check");
        for row in rows {
            assert_clean(table, &row.text("v").expect("text"));
        }
    }
}

async fn secrets_never_leave(harness: &Harness) {
    let logs = LogCapture::default();
    let mut seen = String::new();
    async {
        let key = EncryptionKey::generate();
        let area = Area::with_key(harness, Some(key.clone())).recovered().await;
        let source = area.source("Fixture list").await;
        let _ = write!(seen, "{source:?}");
        let mut list = String::from_utf8(films("Alpha", 20)).expect("utf-8");
        let _ = write!(
            list,
            "#EXTINF:-1 tvg-name=\"{PASS}\" group-title=\"Movies\",Leaked {USER} Film (2002)\n\
             https://example.invalid/movie/{USER}/{PASS}/99.mkv\n"
        );
        let list = list.into_bytes();
        let outcome = area.sync(&source.id, list.clone(), false).await;
        let _ = write!(seen, "{outcome:?}");
        area.runtime
            .sources
            .configure_acquisition(&source.id, true, 1)
            .await
            .unwrap();
        let offer = area
            .store
            .active_offer_page(OfferPageRequest {
                source_id: source.id.clone(),
                after: None,
                title_prefix: None,
                limit: Some(1),
            })
            .await
            .unwrap()
            .offers
            .pop()
            .unwrap();
        let target = OfferDownloadTarget::new("synthetic-target".into(), Vec::new()).unwrap();
        let reservation = OfferDownloadReservation::new(offer, target).unwrap();
        let store = &harness.store;
        let admission = store
            .reserve_offer_download(reservation, later(60))
            .await
            .unwrap();
        let OfferDownloadAdmission::Created(download_id) = admission else {
            panic!("expected an acquisition reservation, got {admission:?}");
        };
        let settings = store.catalog_transfer_settings(&source.id).await.unwrap();
        let ticket = store
            .offer_transfer_ticket(download_id, &settings.accounts[0].id, later(0))
            .await
            .unwrap()
            .unwrap();
        let pending = store
            .pending_offer_transfer_keys(&source.id, 50)
            .await
            .unwrap();
        let resolver = Arc::new(OfferUrlResolver::new(
            area.fetcher.clone(),
            Arc::new(KeyedSourceUrlCipher::new(Arc::new(RwLock::new(Some(key))))),
            SyncLimits::default(),
        ));
        area.fetcher.push(Reply::Body(chunked(&list, 16)));
        let url = resolver
            .resolve(OfferUrlRequest {
                source_id: ticket.source_id,
                account_id: ticket.account_id,
                account_expires_at: ticket.account_expires_at,
                revision: ticket.revision,
                encrypted_playlist: ticket.encrypted_playlist,
                requested_key: ticket.offer_key,
                pending_keys: pending,
                fresh: true,
            })
            .await
            .unwrap();
        assert!(url.expose_raw().contains(PASS));
        let _ = write!(seen, "{url:?}");
        store
            .finish_offer_download(download_id, None, later(61))
            .await
            .unwrap();
        area.fetcher.push(Reply::Refuse(
            CatalogRefusal::new(refusal::FETCH_FAILED).with_status(403),
        ));
        let failed = area
            .runtime
            .sync
            .run(&source.id, SyncTrigger::Manual, SyncInput::fetch(false))
            .await;
        let _ = write!(seen, "{failed:?}");
        let refused = area
            .runtime
            .sources
            .create(
                NewSourceInput {
                    name: format!("Named {PASS}"),
                    origin: NewSourceOrigin::Url(source_url()),
                    sync_interval_seconds: None,
                    enabled: true,
                },
                None,
            )
            .await
            .expect_err("refused");
        let _ = write!(seen, "{refused} {refused:?}");
        let tick = area.runtime.job.tick().await;
        let _ = write!(seen, "{tick:?}");
        let _ = write!(seen, "{:?}", area.events.all());
        let read = area.runtime.sources.get(&source.id).await.expect("read");
        let _ = write!(seen, "{read:?}");
    }
    .with_subscriber(logs.clone())
    .await;

    assert_clean("an outcome, error, event or debug form", &seen);
    assert_clean("a log line", &logs.0.lock().expect("lock"));
    assert_database_clean(harness).await;
    let rows = harness
        .rows(
            "SELECT download_id || '|' || source_id || '|' || snapshot_id || '|' ||
           offer_id || '|' || offer_key || '|' || target_title_id || '|' ||
           target_episode_ids || '|' || target_scope_key || '|' || output_stem || '|' ||
           COALESCE(failure_reason, '') AS v FROM ps_catalog_offer_downloads",
            &[],
        )
        .await;
    assert_eq!(rows.len(), 1);
    assert_clean("catalog acquisition rows", &rows[0].text("v").unwrap());
}

async fn idle_tick_writes_nothing(harness: &Harness) {
    let area = Area::new(harness).recovered().await;
    let source = area.source("Fixture list").await;
    activated(&area.sync(&source.id, films("Alpha", 5), false).await);
    // The activation left a comparison due: real work, done by this tick.
    assert!(area.runtime.job.has_work().await.expect("reads"));
    let compared = area.runtime.job.tick().await.expect("the tick runs");
    assert_eq!(compared.comparisons_completed, 1, "{compared:?}");
    area.store.clear();

    assert!(
        !area.runtime.job.has_work().await.expect("reads"),
        "nothing is due and nothing is left to prune"
    );
    let report = area.runtime.job.tick().await.expect("the tick runs");
    assert_eq!(report.sources_due, 0);
    assert_eq!(report.offers_compared, 0);
    assert_eq!(report.offers_pruned, 0);
    assert!(area.store.writes().is_empty(), "{:?}", area.store.calls());
}

async fn tick_runs_its_phases_in_order(harness: &Harness) {
    let key = EncryptionKey::generate();
    let setup = Area::with_key(harness, Some(key.clone())).recovered().await;
    let pruned = setup.source("Pruned list").await;
    activated(&setup.sync(&pruned.id, films("Alpha", 30), false).await);
    activated(&setup.sync(&pruned.id, films("Beta", 30), false).await);
    let due = setup.source("Due list").await;
    // A sync the previous process left `building`.
    harness
        .seed_snapshot(&due.id, "interrupted-snapshot", 1, "building")
        .await;

    let area = setup.restarted(harness, key);
    *area.fetcher.default.lock().expect("lock") = Some(films("Gamma", 12));
    let report = area.runtime.job.tick().await.expect("the tick runs");
    assert!(report.recovery_ran);
    assert_eq!(report.interrupted_snapshots, 1);
    assert_eq!(report.activated, 1, "{report:?}");
    assert!(report.snapshots_purged >= 1, "{report:?}");
    assert!(area.store.first("recover_interrupted") < area.store.first("sources_due"));
    assert!(area.store.first("sources_due") < area.store.first("claim_snapshot"));
    assert!(area.store.first("activate_snapshot") < area.store.first("start_comparison_round"));
    assert!(
        area.store.first("complete_comparison_round") < area.store.first("next_snapshot_to_purge")
    );
    assert_eq!(
        report.comparisons_completed, 2,
        "both active snapshots compared: {report:?}"
    );
    assert_eq!(
        harness.statuses(&due.id).await,
        vec![(1, "failed".to_owned()), (2, "active".to_owned())]
    );
    assert_eq!(
        harness
            .count(
                "SELECT COUNT(*) AS n FROM ps_catalog_source_snapshots
                  WHERE id = 'interrupted-snapshot' AND failure_reason = {}",
                &[SqlArg::Text(refusal::SYNC_INTERRUPTED.to_owned())],
            )
            .await,
        1
    );
}

async fn pruning_respects_its_budget(harness: &Harness) {
    let area = Area::new(harness).recovered().await;
    let source = area.source("Fixture list").await;
    for prefix in ["Alpha", "Beta", "Gamma", "Delta"] {
        activated(&area.sync(&source.id, films(prefix, 20), false).await);
    }
    let pending = "SELECT COUNT(*) AS n FROM ps_catalog_source_snapshots
                    WHERE status IN ('superseded', 'failed') AND offers_purged_at IS NULL";
    assert_eq!(harness.count(pending, &[]).await, 3);

    let job = CatalogSourceJob::new(
        area.runtime.sync.clone(),
        area.store.clone(),
        area.store.clone(),
        area.clock.clone(),
    )
    .with_prune_budget(1);
    let budget = u64::try_from(PURGE_BATCH_SIZE).expect("fits");
    let first = job.tick().await.expect("the tick runs");
    assert_eq!(
        first.snapshots_purged, 1,
        "one batch fits the budget: {first:?}"
    );
    assert!(first.offers_pruned <= budget);
    assert_eq!(harness.count(pending, &[]).await, 2);
    let second = job.tick().await.expect("the tick runs");
    assert_eq!(second.snapshots_purged, 1, "{second:?}");
    assert_eq!(harness.count(pending, &[]).await, 1);
    assert_eq!(
        active_offers(harness, &source.id).await,
        20,
        "the active snapshot stays"
    );
}

async fn summary_retention_converges_without_offers_to_purge(harness: &Harness) {
    let area = Area::new(harness).recovered().await;
    // An uploaded source: never due, so the tick only prunes.
    let source = area
        .runtime
        .sources
        .create(
            NewSourceInput {
                name: "Uploaded list".to_owned(),
                origin: NewSourceOrigin::Upload,
                sync_interval_seconds: None,
                enabled: false,
            },
            None,
        )
        .await
        .expect("created");
    // 45 failed snapshots whose offers an earlier pass purged and marked,
    // before it failed to prune their summaries.
    for generation in 1..=45 {
        harness
            .seed_snapshot(
                &source.id,
                &format!("old-{generation}"),
                generation,
                "failed",
            )
            .await;
    }
    harness
        .exec(
            "UPDATE ps_catalog_source_snapshots SET offers_purged_at = {} WHERE source_id = {}",
            vec![harness.at(later(0)), SqlArg::Text(source.id.clone())],
        )
        .await;
    area.store.clear();
    assert!(
        area.runtime.job.has_work().await.expect("reads"),
        "summaries beyond the retained thirty are work"
    );
    let report = area.runtime.job.tick().await.expect("the tick runs");
    assert_eq!(report.offers_pruned, 0);
    assert_eq!(report.summaries_pruned, 15, "{report:?}");
    assert_eq!(
        harness
            .count(
                "SELECT COUNT(*) AS n FROM ps_catalog_source_snapshots WHERE source_id = {}",
                &[SqlArg::Text(source.id.clone())],
            )
            .await,
        30
    );

    // Converged: the next tick finds nothing and writes nothing.
    area.store.clear();
    assert!(!area.runtime.job.has_work().await.expect("reads"));
    let report = area.runtime.job.tick().await.expect("the tick runs");
    assert_eq!(report.summaries_pruned, 0);
    assert!(area.store.writes().is_empty(), "{:?}", area.store.calls());
}

/// Two uploaded sources, never due, so a tick only prunes; the first in
/// the rounds' order comes first.
async fn two_uploaded_sources(area: &Area) -> (String, String) {
    let mut ids = Vec::new();
    for name in ["First upload", "Second upload"] {
        let source = area
            .runtime
            .sources
            .create(
                NewSourceInput {
                    name: name.to_owned(),
                    origin: NewSourceOrigin::Upload,
                    sync_interval_seconds: None,
                    enabled: false,
                },
                None,
            )
            .await
            .expect("created");
        ids.push(source.id);
    }
    ids.sort();
    let second = ids.pop().expect("two sources");
    let first = ids.pop().expect("two sources");
    (first, second)
}

async fn pruning_passes_over_a_failing_source(harness: &Harness) {
    let area = Area::new(harness).recovered().await;
    let (failing, other) = two_uploaded_sources(&area).await;
    for source_id in [&failing, &other] {
        harness
            .seed_snapshot(source_id, &format!("{source_id}-old"), 1, "failed")
            .await;
    }
    *area.store.fail_prune_of.lock().expect("lock") = Some(failing.clone());
    let pending = "SELECT COUNT(*) AS n FROM ps_catalog_source_snapshots
                    WHERE source_id = {} AND offers_purged_at IS NULL";

    for _ in 0..2 {
        let report = area.runtime.job.tick().await.expect("the tick runs");
        assert!(report.errors >= 1, "{report:?}");
    }
    assert_eq!(
        harness.count(pending, &[SqlArg::Text(other.clone())]).await,
        0,
        "the source after the failing one is pruned"
    );
    assert_eq!(
        harness
            .count(pending, &[SqlArg::Text(failing.clone())])
            .await,
        1
    );

    // Once the failure clears, the failing source converges too.
    *area.store.fail_prune_of.lock().expect("lock") = None;
    let report = area.runtime.job.tick().await.expect("the tick runs");
    assert_eq!(report.errors, 0, "{report:?}");
    assert_eq!(harness.count(pending, &[SqlArg::Text(failing)]).await, 0);
}

async fn summary_retention_passes_over_a_failing_source(harness: &Harness) {
    let area = Area::new(harness).recovered().await;
    let (failing, other) = two_uploaded_sources(&area).await;
    // 35 failed snapshots each, offers already purged: five summaries per
    // source beyond the retained thirty.
    for source_id in [&failing, &other] {
        for generation in 1..=35 {
            harness
                .seed_snapshot(
                    source_id,
                    &format!("{source_id}-old-{generation}"),
                    generation,
                    "failed",
                )
                .await;
        }
    }
    harness
        .exec(
            "UPDATE ps_catalog_source_snapshots SET offers_purged_at = {}",
            vec![harness.at(later(0))],
        )
        .await;
    *area.store.fail_prune_of.lock().expect("lock") = Some(failing.clone());
    let summaries = "SELECT COUNT(*) AS n FROM ps_catalog_source_snapshots WHERE source_id = {}";

    let report = area.runtime.job.tick().await.expect("the tick runs");
    assert!(report.errors >= 1, "{report:?}");
    assert_eq!(report.summaries_pruned, 5, "{report:?}");
    assert_eq!(
        harness
            .count(summaries, &[SqlArg::Text(other.clone())])
            .await,
        30,
        "the source after the failing one converges"
    );
    assert_eq!(
        harness
            .count(summaries, &[SqlArg::Text(failing.clone())])
            .await,
        35
    );

    // The next tick passes over the failing source again, and the
    // converged one stays as it is.
    let report = area.runtime.job.tick().await.expect("the tick runs");
    assert!(report.errors >= 1, "{report:?}");
    assert_eq!(report.summaries_pruned, 0, "{report:?}");
    assert_eq!(harness.count(summaries, &[SqlArg::Text(other)]).await, 30);
}

async fn pending_recovery_blocks_the_sync(harness: &Harness) {
    let area = Area::new(harness);
    area.store.fail_recovery.store(true, Ordering::SeqCst);
    let created = area
        .runtime
        .sources
        .create(
            NewSourceInput {
                name: "Due list".to_owned(),
                origin: NewSourceOrigin::Url(source_url()),
                sync_interval_seconds: None,
                enabled: true,
            },
            None,
        )
        .await
        .expect("created");
    *area.fetcher.default.lock().expect("lock") = Some(films("Alpha", 5));
    area.store.clear();

    let report = area.runtime.job.tick().await.expect("the tick runs");
    assert!(report.recovery_failed);
    assert!(report.has_failures());
    assert_eq!(report.sources_due, 0);
    assert!(!area.store.calls().contains(&"claim_snapshot"));
    let refused = area
        .runtime
        .sync
        .run(&created.id, SyncTrigger::Manual, SyncInput::fetch(false))
        .await
        .expect_err("refused while the recovery is pending");
    assert_eq!(reason(&refused), Some(refusal::RECOVERY_PENDING));

    area.store.fail_recovery.store(false, Ordering::SeqCst);
    let report = area.runtime.job.tick().await.expect("the tick runs");
    assert!(report.recovery_ran && !report.recovery_failed);
    assert_eq!(report.activated, 1, "{report:?}");
}

async fn cancellation_interrupts_due_sync_without_failing_or_postponing_source(harness: &Harness) {
    let area = Area::new(harness).recovered().await;
    let source = area.source("Interrupted list").await;
    let initial_next_sync_at = source.next_sync_at;
    let blocked = Arc::new(tokio::sync::Notify::new());
    // Send more than one batch (1 050 films) so the incomplete snapshot also
    // has persisted offers that flow into existing pruning.
    area.fetcher.push(Reply::BlockedAfterFirst(
        films("Alpha", 1_050),
        Arc::clone(&blocked),
    ));
    let stop = CancellationToken::new();
    let runtime = Arc::clone(&area.runtime);
    let stop_for_tick = stop.clone();
    let tick = tokio::spawn(async move { runtime.job.tick_until(Some(&stop_for_tick)).await });

    bounded("blocked sync body reaches chunk 2", blocked.notified()).await;
    stop.cancel();

    // If `job.rs` called `sync.run` without propagating `stop`, the pending
    // second chunk would never unblock and this timeout would fail.
    let report = tokio::time::timeout(Duration::from_secs(10), tick)
        .await
        .expect("cancelling tick_until must stop the blocked source sync promptly")
        .expect("tick task did not panic")
        .expect("tick succeeded");
    assert_eq!(report.activated, 0, "{report:?}");
    assert_eq!(
        report.failed, 0,
        "interruption is not a source failure: {report:?}"
    );
    assert!(!report.has_failures(), "{report:?}");

    // Incomplete snapshot is failed as interrupted (never activated) and
    // enters the existing prune path.
    let history = area
        .runtime
        .sources
        .snapshots(&source.id, None, Some(10))
        .await
        .expect("history reads");
    assert_eq!(history.len(), 1);
    assert_eq!(
        history[0].status,
        scryer_application::catalog_sources::SnapshotStatus::Failed
    );
    assert_eq!(history[0].failure_reason, Some(refusal::SYNC_INTERRUPTED));
    let refreshed = area
        .runtime
        .sources
        .get(&source.id)
        .await
        .expect("source reads");
    assert_eq!(refreshed.last_sync_outcome, None);
    assert_eq!(refreshed.last_sync_reason, None);
    assert_eq!(
        refreshed.next_sync_at, initial_next_sync_at,
        "interruption must not postpone next_sync_at"
    );
    let due = harness
        .store
        .sources_due(area.clock.now(), 5)
        .await
        .expect("due reads");
    assert_eq!(
        due,
        vec![source.id.clone()],
        "source remains eligible on the next pass"
    );
    assert!(
        area.events
            .all()
            .iter()
            .all(|event| !matches!(event, CatalogSourceEvent::SyncFailed { .. })),
        "interruption must not publish SyncFailed: {:?}",
        area.events.all()
    );
    let purge_target = harness
        .store
        .next_snapshot_to_purge(None)
        .await
        .expect("prune lookup reads");
    assert_eq!(
        purge_target.map(|target| target.snapshot_id),
        Some(history[0].id.clone()),
        "incomplete interrupted snapshot flows into existing pruning"
    );

    // A subsequent real failure must not count the interrupted snapshot as a
    // consecutive failure: backoff stays at the first-failure 15-minute step.
    area.fetcher
        .push(Reply::Refuse(CatalogRefusal::new(refusal::FETCH_FAILED)));
    let failed_report = area.runtime.job.tick().await.expect("tick runs");
    assert_eq!(failed_report.failed, 1, "{failed_report:?}");
    let after_real_failure = area
        .runtime
        .sources
        .get(&source.id)
        .await
        .expect("source reads");
    assert_eq!(
        after_real_failure.next_sync_at,
        Some(area.clock.now() + chrono::Duration::seconds(900)),
        "first real failure after interruption must use consecutive=0 (900s) backoff"
    );
}

fn fixture_account(label: &str, url: &str, expires_at: Option<DateTime<Utc>>) -> AccountInput {
    AccountInput {
        label: label.to_owned(),
        kind: AccountKind::M3uUrl,
        address: Some(AccountAddress::M3uUrl(url.to_owned())),
        expires_at,
        connections: 1,
        enabled: true,
    }
}

async fn source_with_accounts(area: &Area, accounts: Vec<AccountInput>) -> CatalogSource {
    area.runtime
        .sources
        .create(
            NewSourceInput {
                name: "Synthetic provider".to_owned(),
                origin: NewSourceOrigin::Accounts(accounts),
                sync_interval_seconds: None,
                enabled: true,
            },
            None,
        )
        .await
        .unwrap()
}

async fn migrated_account_still_fetches_with_the_original_ciphertext(harness: &Harness) {
    let area = Area::new(harness).recovered().await;
    let raw = "https://example.com/get.php?username=fixture-user&password=fixture-pass";
    let source = source_with_accounts(&area, vec![fixture_account("Fixture", raw, None)]).await;
    // Restore the shape of a pre-0026 source, then run the migration's
    // data statement over its original encryption envelope.
    harness
        .exec(
            "DELETE FROM ps_catalog_source_accounts WHERE source_id = {}",
            vec![SqlArg::Text(source.id.clone())],
        )
        .await;
    let migration = if harness.postgres_engine() {
        include_str!(
            "../../../../../scryer/src/db/primescryer/postgres/0026_catalog_source_accounts.sql"
        )
    } else {
        include_str!(
            "../../../../../scryer/src/db/primescryer/sqlite/0026_catalog_source_accounts.sql"
        )
    };
    let insert = migration.find("INSERT INTO").unwrap();
    harness.exec(&migration[insert..], vec![]).await;
    let accounts = area
        .runtime
        .sources
        .accounts(std::slice::from_ref(&source.id))
        .await
        .unwrap();
    assert_eq!(accounts[0].id, format!("legacy:{}", source.id));
    assert_eq!(
        accounts[0].url.as_ref().map(EncryptedSourceUrl::stored),
        source.url_encrypted.as_deref()
    );
    let outcome = bounded(
        "migrated account sync",
        area.sync(&source.id, films("Fixture", 2), false),
    )
    .await;
    assert_eq!(activated(&outcome), (1, 2));
    assert_eq!(area.fetcher.opened_urls(), [raw]);
}

async fn sync_skips_expired_accounts_and_tries_the_next_after_auth_refusal(harness: &Harness) {
    let area = Area::new(harness).recovered().await;
    let at_expiration = area.clock.now();
    let rejected = "https://example.com/rejected.m3u";
    let working = "https://example.com/working.m3u";
    let mut disabled = fixture_account("Disabled", "https://example.com/disabled.m3u", None);
    disabled.enabled = false;
    let source = source_with_accounts(
        &area,
        vec![
            disabled,
            fixture_account(
                "Expired",
                "https://example.com/expired.m3u",
                Some(at_expiration),
            ),
            fixture_account("Rejected", rejected, None),
            fixture_account("Working", working, None),
        ],
    )
    .await;
    area.fetcher.push(Reply::Refuse(
        CatalogRefusal::new(refusal::FETCH_FAILED).with_status(401),
    ));
    let outcome = bounded(
        "account failover",
        area.sync(&source.id, films("Fixture", 2), false),
    )
    .await;
    assert_eq!(activated(&outcome), (1, 2));
    assert_eq!(area.fetcher.opened_urls(), [rejected, working]);
}

async fn sync_tries_the_next_account_after_an_unreadable_or_useless_playlist(harness: &Harness) {
    let area = Area::new(harness).recovered().await;
    let first = "https://example.com/first.m3u";
    let second = "https://example.com/second.m3u";
    let third = "https://example.com/third.m3u";
    let last = "https://example.com/last.m3u";
    let source = source_with_accounts(
        &area,
        vec![
            fixture_account("First", first, None),
            fixture_account("Second", second, None),
            fixture_account("Third", third, None),
            fixture_account("Last", last, None),
        ],
    )
    .await;
    let mut accounts = harness
        .store
        .source_accounts(std::slice::from_ref(&source.id))
        .await
        .unwrap();
    accounts[1].url = Some(
        EncryptedSourceUrl::parse("enc:v1:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA==".into())
            .unwrap(),
    );
    assert!(matches!(
        harness
            .store
            .write_source_accounts(&source, accounts, area.clock.now())
            .await
            .unwrap(),
        SourceWriteOutcome::Written(_)
    ));

    area.fetcher.push(Reply::Body(chunked(b"#EXTM3U\n", 4096)));
    area.fetcher
        .push(Reply::Body(chunked(b"<html>Sign in</html>\n", 4096)));
    let outcome = bounded(
        "playlist failover",
        area.sync(&source.id, films("Fixture", 4), false),
    )
    .await;
    assert_eq!(activated(&outcome), (1, 4));
    assert_eq!(area.fetcher.opened_urls(), [first, third, last]);
    assert_eq!(
        area.store
            .writes()
            .iter()
            .filter(|&&call| call == "write_offer_batch")
            .count(),
        1
    );

    area.fetcher
        .push(Reply::Body(chunked(b"<html>Sign in</html>\n", 4096)));
    area.fetcher.push(Reply::Refuse(
        CatalogRefusal::new(refusal::FETCH_FAILED).with_status(403),
    ));
    let outcome = bounded(
        "all accounts fail",
        area.sync(&source.id, b"#EXTM3U\n".to_vec(), false),
    )
    .await;
    assert_eq!(failed(&outcome), refusal::NOT_M3U);
    assert_eq!(&area.fetcher.opened_urls()[3..], [first, third, last]);
    assert_eq!(
        area.store
            .active_entries_accepted(&source.id)
            .await
            .unwrap(),
        Some(4)
    );

    area.store.clear();
    let outcome = bounded(
        "mass withdrawal",
        area.sync(&source.id, films("Fixture", 1), false),
    )
    .await;
    assert_eq!(failed(&outcome), refusal::MASS_WITHDRAWAL);
    assert_eq!(&area.fetcher.opened_urls()[6..], [first]);
    assert!(!area.store.calls().contains(&"unarchived_source_revision"));
    assert_eq!(
        area.store
            .active_entries_accepted(&source.id)
            .await
            .unwrap(),
        Some(4)
    );
}

async fn sync_does_not_contact_an_account_disabled_during_the_first_read(harness: &Harness) {
    let area = Area::new(harness).recovered().await;
    let first = "https://example.com/first.m3u";
    let second = "https://example.com/second.m3u";
    let source = source_with_accounts(
        &area,
        vec![
            fixture_account("First", first, None),
            fixture_account("Second", second, None),
        ],
    )
    .await;
    let accounts = harness
        .store
        .source_accounts(std::slice::from_ref(&source.id))
        .await
        .unwrap();
    let release = Arc::new(tokio::sync::Notify::new());
    area.fetcher
        .push(Reply::Held(chunked(b"#EXTM3U\n", 4_096), release.clone()));
    area.fetcher
        .push(Reply::Body(chunked(&films("Fixture", 2), 4_096)));
    let started = bounded(
        "claim the snapshot",
        area.runtime
            .sync
            .start(&source.id, SyncTrigger::Manual, SyncInput::fetch(false)),
    )
    .await
    .unwrap();
    let SyncStart::Started(started) = started else {
        panic!("expected a started sync");
    };
    bounded("the first playlist opens", area.fetcher.opened.notified()).await;
    bounded(
        "disable the second account",
        area.runtime.sources.edit_accounts(
            &source.id,
            AccountEdit::Update(
                accounts[1].id.clone(),
                AccountInput {
                    label: accounts[1].label.clone(),
                    kind: accounts[1].kind,
                    address: None,
                    expires_at: None,
                    enabled: false,
                    connections: accounts[1].connections,
                },
            ),
        ),
    )
    .await
    .unwrap();
    release.notify_one();

    let outcome = bounded("the superseded sync completes", started.outcome())
        .await
        .unwrap();
    assert_eq!(area.fetcher.opened_urls(), [first]);
    assert_eq!(failed(&outcome), refusal::SYNC_SUPERSEDED);
    assert!(!area.store.writes().contains(&"write_offer_batch"));
}

async fn account_edits_preserve_provider_expiration_and_refuse_a_stale_write(harness: &Harness) {
    let area = Area::new(harness).recovered().await;
    let source = source_with_accounts(
        &area,
        vec![fixture_account(
            "Original",
            "https://example.com/list.m3u",
            None,
        )],
    )
    .await;
    let mut accounts = harness
        .store
        .source_accounts(std::slice::from_ref(&source.id))
        .await
        .unwrap();
    let provider_expiry = later(120);
    let expiration = Some(AccountExpiration {
        at: provider_expiry,
        origin: ExpirationOrigin::Provider,
    });
    accounts[0].expiration = expiration;
    let SourceWriteOutcome::Written(current) = harness
        .store
        .write_source_accounts(&source, accounts.clone(), area.clock.now())
        .await
        .unwrap()
    else {
        panic!("expected the first write to win");
    };
    let mut stale = accounts.clone();
    stale[0].label = "Stale label".into();
    assert!(matches!(
        harness
            .store
            .write_source_accounts(&source, stale, area.clock.now())
            .await
            .unwrap(),
        SourceWriteOutcome::Stale
    ));
    assert_eq!(
        harness
            .store
            .source_accounts(std::slice::from_ref(&source.id))
            .await
            .unwrap(),
        accounts
    );
    let original = &accounts[0];
    for expires_at in [None, Some(Some(provider_expiry))] {
        area.runtime
            .sources
            .edit_accounts(
                &current.id,
                AccountEdit::Update(
                    original.id.clone(),
                    AccountInput {
                        label: "Renamed".into(),
                        kind: original.kind,
                        address: None,
                        expires_at,
                        enabled: false,
                        connections: 2,
                    },
                ),
            )
            .await
            .unwrap();
        let edited = harness
            .store
            .source_accounts(std::slice::from_ref(&source.id))
            .await
            .unwrap();
        assert_eq!(edited[0].label, "Renamed");
        assert_eq!(
            edited[0].expiration,
            Some(AccountExpiration {
                at: provider_expiry,
                origin: if expires_at.is_some() {
                    ExpirationOrigin::Manual
                } else {
                    ExpirationOrigin::Provider
                },
            })
        );
        assert_eq!(edited[0].url, original.url);
        assert!(!edited[0].enabled);
    }
}

async fn replacing_an_account_address_clears_only_provider_expiration(harness: &Harness) {
    let area = Area::new(harness).recovered().await;
    let expires_at = later(120);
    let source = source_with_accounts(
        &area,
        vec![
            fixture_account("Provider", "https://example.com/provider.m3u", None),
            fixture_account("Manual", "https://example.com/manual.m3u", Some(expires_at)),
        ],
    )
    .await;
    let ids = std::slice::from_ref(&source.id);
    let mut accounts = harness.store.source_accounts(ids).await.unwrap();
    accounts[0].expiration = Some(AccountExpiration {
        at: expires_at,
        origin: ExpirationOrigin::Provider,
    });
    assert!(matches!(
        harness
            .store
            .write_source_accounts(&source, accounts.clone(), area.clock.now())
            .await
            .unwrap(),
        SourceWriteOutcome::Written(_)
    ));

    for account in &accounts {
        bounded(
            "replace the account address",
            area.runtime.sources.edit_accounts(
                &source.id,
                AccountEdit::Update(
                    account.id.clone(),
                    AccountInput {
                        label: account.label.clone(),
                        kind: account.kind,
                        address: Some(AccountAddress::M3uUrl(
                            "https://example.com/replacement.m3u".into(),
                        )),
                        expires_at: None,
                        enabled: account.enabled,
                        connections: account.connections,
                    },
                ),
            ),
        )
        .await
        .unwrap();
    }

    let edited = harness.store.source_accounts(ids).await.unwrap();
    assert_eq!(edited[0].expiration, None);
    assert_eq!(
        edited[1].expiration,
        Some(AccountExpiration {
            at: expires_at,
            origin: ExpirationOrigin::Manual,
        })
    );
}

async fn legacy_url_replaces_only_the_first_account_and_the_last_account_can_be_removed(
    harness: &Harness,
) {
    let area = Area::new(harness).recovered().await;
    let source = source_with_accounts(
        &area,
        vec![
            fixture_account("First", "https://example.com/first.m3u", None),
            fixture_account("Second", "https://example.com/second.m3u", None),
        ],
    )
    .await;
    let ids = std::slice::from_ref(&source.id);
    let original = harness.store.source_accounts(ids).await.unwrap();
    let replacement = "https://example.com/replacement.m3u";
    let changed = area
        .runtime
        .sources
        .edit(EditSourceInput {
            id: source.id.clone(),
            name: source.name.as_str().into(),
            url: SourceUrlInput::Replace(replacement.into()),
            sync_interval_seconds: 7200,
            enabled: true,
        })
        .await
        .unwrap();
    let accounts = harness.store.source_accounts(ids).await.unwrap();
    assert_eq!(accounts.len(), 2);
    assert_eq!(accounts[0].id, original[0].id);
    assert_ne!(accounts[0].url, original[0].url);
    assert_eq!(
        accounts[0].url.as_ref().map(EncryptedSourceUrl::stored),
        changed.url_encrypted.as_deref()
    );
    assert_eq!(accounts[1], original[1]);
    let outcome = bounded(
        "legacy URL sync",
        area.sync(&source.id, films("Fixture", 2), false),
    )
    .await;
    assert_eq!(activated(&outcome), (1, 2));
    assert_eq!(area.fetcher.opened_urls(), [replacement]);

    for account in accounts {
        let changed = area
            .runtime
            .sources
            .edit_accounts(&source.id, AccountEdit::Remove(account.id))
            .await
            .unwrap();
        if account.position == 1 {
            assert!(changed.url_encrypted.is_none());
        }
    }
    assert!(harness.store.source_accounts(ids).await.unwrap().is_empty());
}

type PlaylistRequest = (Vec<String>, Option<Duration>);

#[derive(Default)]
struct PlaylistClient {
    busy_account: Mutex<Option<String>>,
    requests: Mutex<Vec<PlaylistRequest>>,
    busy: Mutex<Option<String>>,
    calls: Mutex<Vec<(String, usize)>>,
    waiting: tokio::sync::Notify,
    refreshed: tokio::sync::Notify,
}

#[async_trait]
impl scryer_application::DownloadClient for PlaylistClient {
    async fn submit_download(
        &self,
        _: &scryer_application::DownloadClientAddRequest,
    ) -> AppResult<scryer_application::DownloadGrabResult> {
        unreachable!()
    }

    fn deferred_catalog_playlists(&self, _: Duration) -> Vec<String> {
        if self.calls.lock().unwrap().is_empty() {
            return Vec::new();
        }
        self.busy.lock().unwrap().iter().cloned().collect()
    }

    async fn refresh_catalog_offer_accounts(&self, _: &str, _: Option<&str>) {
        self.refreshed.notify_one();
    }

    async fn reserve_catalog_playlist(
        &self,
        id: &str,
        _: usize,
        accounts: &[CatalogTransferAccount],
        priority: Option<Duration>,
    ) -> AppResult<CatalogPlaylistAdmission> {
        self.calls
            .lock()
            .unwrap()
            .push((id.to_owned(), accounts[0].connections));
        self.requests
            .lock()
            .unwrap()
            .push((accounts.iter().map(|a| a.id.clone()).collect(), priority));
        let busy = self.busy.lock().unwrap().as_deref() == Some(id)
            || self.busy_account.lock().unwrap().as_ref() == Some(&accounts[0].id);
        if busy {
            if let Some(ttl) = priority {
                assert!(!ttl.is_zero());
                return Ok(CatalogPlaylistAdmission::Busy);
            }
            self.waiting.notify_one();
            self.refreshed.notified().await;
            return Err(CatalogRefusal::new(refusal::SYNC_SUPERSEDED).into_app_error());
        }
        Ok(CatalogPlaylistAdmission::Reserved(CatalogPlaylistSlot {
            account_id: accounts[0].id.clone(),
            guard: Box::new(()),
        }))
    }
}

async fn two_playlist_accounts(area: &Area) -> (CatalogSource, String, String) {
    let source = source_with_accounts(
        area,
        vec![
            fixture_account("A", &source_url(), None),
            fixture_account("B", "https://example.invalid/second.m3u", None),
        ],
    )
    .await;
    let accounts = area
        .store
        .source_accounts(std::slice::from_ref(&source.id))
        .await
        .unwrap();
    (source, accounts[0].id.clone(), accounts[1].id.clone())
}

async fn overdue_account_is_checked_without_syncing_its_healthy_source(harness: &Harness) {
    bounded("independent account deadline", async {
        let area = Area::new(harness).recovered().await;
        let (source, _, _) = two_playlist_accounts(&area).await;
        let now = area.clock.now();
        area.fetcher
            .checks
            .lock()
            .unwrap()
            .push_back(Reply::Body(chunked(br#"{"user_info":{"auth":0}}"#, 64)));
        area.fetcher
            .push(Reply::Body(chunked(&films("Free", 2), 512)));
        assert_eq!(area.runtime.job.tick().await.unwrap().activated, 1);
        let ids = std::slice::from_ref(&source.id);
        assert!(!area.store.source_accounts(ids).await.unwrap()[0].eligible_at(now));
        *area.clock.0.lock().unwrap() = now + chrono::Duration::seconds(3599);
        area.store.clear();
        assert!(!area.runtime.job.has_work().await.unwrap());
        assert!(area.store.writes().is_empty());
        *area.clock.0.lock().unwrap() = now + chrono::Duration::hours(1);
        assert!(area.runtime.job.has_work().await.unwrap());
        let opened = area.fetcher.opened_urls().len();
        area.fetcher
            .checks
            .lock()
            .unwrap()
            .push_back(Reply::Body(chunked(
                br#"{"user_info":{"auth":1,"status":"Active"}}"#,
                64,
            )));
        let report = area.runtime.job.tick().await.unwrap();
        assert_eq!((report.sources_due, report.errors), (0, 0));
        let urls = area.fetcher.opened_urls();
        assert_eq!(urls.len(), opened + 1);
        assert!(urls[opened].contains("/player_api.php?"));
        let saved = area.store.source_accounts(ids).await.unwrap();
        assert!(saved[0].eligible_at(area.clock.now()));
        assert_eq!(saved[0].checked_at, Some(area.clock.now()));
        assert_eq!(saved[1].checked_at, None);
        assert_eq!(snapshot_rows(harness).await, 1);
        assert!(!area.runtime.job.has_work().await.unwrap());
    })
    .await;
}

async fn refused_playlist_requests_only_the_remaining_busy_account(harness: &Harness) {
    bounded("priority after 401", async {
        let area = Area::new(harness).recovered().await;
        let (_, a, b) = two_playlist_accounts(&area).await;
        let client = Arc::new(PlaylistClient::default());
        *client.busy_account.lock().unwrap() = Some(b.clone());
        area.runtime.sync.bind_download_client(client.clone());
        area.fetcher.push(Reply::Refuse(
            CatalogRefusal::new(refusal::FETCH_FAILED).with_status(401),
        ));
        let report = area.runtime.job.tick().await.unwrap();
        assert_eq!((report.skipped, report.failed, report.errors), (1, 0, 0));
        let requests = client.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].0, [a, b.clone()]);
        assert_eq!(requests[1].0, [b]);
        assert!(requests[1].1.is_some_and(|ttl| !ttl.is_zero()));
        assert_eq!(requests[0].1, requests[1].1);
    })
    .await;
}

async fn busy_after_check_interrupts_without_backoff(harness: &Harness) {
    bounded("reserved account blocked by check", async {
        let area = Area::new(harness).recovered().await;
        let (source, _, b) = two_playlist_accounts(&area).await;
        let client = Arc::new(PlaylistClient::default());
        *client.busy_account.lock().unwrap() = Some(b);
        area.runtime.sync.bind_download_client(client);
        area.fetcher
            .checks
            .lock()
            .unwrap()
            .push_back(Reply::Body(chunked(br#"{"user_info":{"auth":0}}"#, 64)));
        let outcome = area
            .runtime
            .sync
            .run(&source.id, SyncTrigger::Schedule, SyncInput::scheduled())
            .await
            .unwrap();
        assert!(matches!(outcome, SyncRunOutcome::Stopped { .. }));
        let due = area.store.sources_due(area.clock.now(), 5).await.unwrap();
        assert_eq!(due, std::slice::from_ref(&source.id));
        let interrupted = harness
            .count(
                "SELECT COUNT(*) AS n FROM ps_catalog_source_snapshots
             WHERE source_id = {} AND status = 'failed' AND failure_reason = {}",
                &[
                    SqlArg::Text(source.id),
                    SqlArg::Text(refusal::SYNC_INTERRUPTED.to_owned()),
                ],
            )
            .await;
        assert_eq!(interrupted, 1);
    })
    .await;
}

async fn renewed_account_is_retried_only_once_while_waiting(harness: &Harness) {
    bounded("one more try after renewal", async {
        let area = Area::new(harness).recovered().await;
        let (source, a, b) = two_playlist_accounts(&area).await;
        let client = Arc::new(PlaylistClient::default());
        *client.busy_account.lock().unwrap() = Some(b.clone());
        area.runtime.sync.bind_download_client(client.clone());
        for _ in 0..2 {
            area.fetcher.push(Reply::Refuse(
                CatalogRefusal::new(refusal::FETCH_FAILED).with_status(401),
            ));
        }
        let run = area.sync(&source.id, films("B", 2), false);
        let verify = async {
            for n in 1..=2 {
                client.waiting.notified().await;
                *area.clock.0.lock().unwrap() = later(60 + n);
                if n == 2 {
                    *client.busy_account.lock().unwrap() = None;
                }
                area.fetcher
                    .checks
                    .lock()
                    .unwrap()
                    .push_back(Reply::Body(chunked(
                        br#"{"user_info":{"auth":1,"status":"Active"}}"#,
                        64,
                    )));
                area.runtime
                    .sync
                    .check_account(&source.id, &a)
                    .await
                    .unwrap();
            }
        };
        let (outcome, ()) = tokio::join!(run, verify);
        assert_eq!(activated(&outcome).1, 2);
        let requests = client.requests.lock().unwrap();
        assert_eq!(requests.len(), 5);
        assert_eq!(requests[2].0, [a, b.clone()]);
        assert_eq!(requests[4].0, [b]);
    })
    .await;
}

async fn busy_source_does_not_block_the_job_or_claim_a_snapshot(harness: &Harness) {
    bounded("two scheduled sources", async {
        let area = Area::new(harness).recovered().await;
        let a = area.source("Busy").await;
        *area.clock.0.lock().unwrap() = later(61);
        let b = area.source("Free").await;
        let client = Arc::new(PlaylistClient::default());
        *client.busy.lock().unwrap() = Some(a.id.clone());
        area.runtime.sync.bind_download_client(client.clone());
        area.fetcher
            .push(Reply::Body(chunked(&films("Free", 2), 512)));
        area.store.clear();
        let first = area.runtime.job.tick().await.unwrap();
        assert_eq!(
            area.store
                .calls()
                .iter()
                .filter(|&&call| call == "record_account_checks")
                .count(),
            1
        );
        assert_eq!(
            (
                first.sources_due,
                first.skipped,
                first.activated,
                first.failed
            ),
            (2, 1, 1, 0)
        );
        assert!(harness.statuses(&a.id).await.is_empty());
        assert_eq!(active_offers(harness, &b.id).await, 2);
        assert_eq!(
            area.store.sources_due(area.clock.now(), 5).await.unwrap(),
            std::slice::from_ref(&a.id)
        );
        area.store.clear();
        assert!(!area.runtime.job.has_work().await.unwrap());
        let busy = area.runtime.job.tick().await.unwrap();
        assert_eq!(busy.sources_due, 0);
        assert!(area.store.writes().is_empty());
        *client.busy.lock().unwrap() = None;
        area.fetcher
            .push(Reply::Body(chunked(&films("Busy", 2), 512)));
        let next = area.runtime.job.tick().await.unwrap();
        assert_eq!((next.activated, next.skipped), (1, 0));
        assert_eq!(harness.statuses(&a.id).await, [(1, "active".to_owned())]);
        assert_eq!(
            client.calls.lock().unwrap().len(),
            3,
            "one reservation per attempt"
        );
    })
    .await;
}

async fn waiting_playlist_reloads_after_a_provider_check(harness: &Harness) {
    bounded("check while manual sync waits", async {
        let area = Area::new(harness).recovered().await;
        let mut input = fixture_account("Fixture", &source_url(), None);
        input.connections = 3;
        let source = source_with_accounts(&area, vec![input]).await;
        let client = Arc::new(PlaylistClient::default());
        *client.busy.lock().unwrap() = Some(source.id.clone());
        area.runtime.sync.bind_download_client(client.clone());
        let run = area.sync(&source.id, films("Renewed", 2), false);
        let verify = async {
            client.waiting.notified().await;
            *client.busy.lock().unwrap() = None;
            let id = harness
                .store
                .source_accounts(std::slice::from_ref(&source.id))
                .await
                .unwrap()
                .remove(0)
                .id;
            let info = br#"{"user_info":{"auth":1,"status":"Active","max_connections":1}}"#;
            area.fetcher
                .checks
                .lock()
                .unwrap()
                .push_back(Reply::Body(chunked(info, 32)));
            area.runtime
                .sync
                .check_account(&source.id, &id)
                .await
                .unwrap();
        };
        let (result, ()) = tokio::join!(run, verify);
        assert_eq!(activated(&result).1, 2);
        assert_eq!(
            *client.calls.lock().unwrap(),
            [(source.id.clone(), 3), (source.id, 1)]
        );
    })
    .await;
}

async fn provider_checks_respect_manual_settings_revision_and_deadline(harness: &Harness) {
    use scryer_application::catalog_sources::accounts::{AccountCheck, ProviderStatus};

    bounded("provider check and address replacement", async {
        let area = Area::new(harness).recovered().await;
        let mut input = fixture_account("Fixture", &source_url(), Some(later(200_000)));
        input.connections = 4;
        let source = source_with_accounts(&area, vec![input]).await;
        let ids = std::slice::from_ref(&source.id);
        let now = area.clock.now();
        let info = br#"{"user_info":{"auth":"1","status":"Active","max_connections":"2","active_cons":1,"exp_date":"1893456000"}}"#;
        area.fetcher.checks.lock().unwrap().push_back(Reply::Body(chunked(info, 13)));
        let result = area.sync(&source.id, films("Check", 2), false).await;
        assert_eq!(activated(&result).1, 2);
        let original = harness.store.source_accounts(ids).await.unwrap().remove(0);
        assert_eq!(original.checked_at, Some(now));
        assert_eq!(original.expiration.unwrap().origin, ExpirationOrigin::Manual);
        assert_eq!(original.connections, 4);
        assert_eq!(original.effective_connections(), 2);
        let provider = original.provider.unwrap();
        assert_eq!(provider.status, ProviderStatus::Active);
        assert_eq!(provider.expires_at.unwrap().timestamp(), 1_893_456_000);
        assert_eq!(provider.active, Some(1));
        area.runtime.sources.configure_acquisition(&source.id, true, 5).await.unwrap();
        let settings = harness.store.catalog_transfer_settings(&source.id).await.unwrap();
        assert_eq!(settings.accounts[0].connections, 2);
        assert_eq!(settings.accounts[0].expires_at, Some(later(200_000)));

        *area.clock.0.lock().unwrap() = now + chrono::Duration::seconds(86_399);
        area.store.clear();
        let result = area.sync(&source.id, films("Check", 2), false).await;
        assert_eq!(activated(&result).1, 2);
        assert!(!area.store.calls().contains(&"record_account_checks"));
        *area.clock.0.lock().unwrap() = now + chrono::Duration::hours(24);
        area.fetcher.checks.lock().unwrap().push_back(Reply::Refuse(
            CatalogRefusal::new(refusal::FETCH_FAILED).with_status(429),
        ));
        let result = area.sync(&source.id, films("Check", 2), false).await;
        assert_eq!(activated(&result).1, 2);
        let attempt = harness.store.source_accounts(ids).await.unwrap().remove(0);
        assert_eq!(attempt.check_reason, Some(refusal::FETCH_FAILED));
        assert_eq!(attempt.checked_at, Some(area.clock.now()));
        assert_eq!(attempt.provider, original.provider);

        area.fetcher.checks.lock().unwrap().push_back(Reply::Body(chunked(br#"{"user_info":{"auth":0}}"#, 16)));
        area.runtime.sync.check_account(&source.id, &original.id).await.unwrap();
        let blocked = harness.store.source_accounts(ids).await.unwrap().remove(0);
        assert!(!blocked.eligible_at(area.clock.now()));
        assert_eq!(blocked.provider.unwrap().status, ProviderStatus::Blocked);
        assert!(harness.store.catalog_transfer_settings(&source.id).await.unwrap()
            .accounts.is_empty());
        let stopped = area.runtime.sync.run(
            &source.id, SyncTrigger::Schedule, SyncInput::scheduled(),
        ).await.unwrap();
        assert_eq!(failed(&stopped), refusal::NO_ELIGIBLE_ACCOUNT);
        let retry = area.clock.now() + chrono::Duration::hours(1);
        *area.clock.0.lock().unwrap() = retry - chrono::Duration::seconds(1);
        area.store.clear();
        let early = area.runtime.sync.run(
            &source.id, SyncTrigger::Schedule, SyncInput::scheduled(),
        ).await.unwrap();
        assert_eq!(failed(&early), refusal::NO_ELIGIBLE_ACCOUNT);
        assert!(!area.store.calls().contains(&"record_account_checks"));
        assert!(area.store.sources_due(area.clock.now(), 5).await.unwrap().is_empty());
        assert_eq!(area.store.sources_due(retry, 5).await.unwrap(), std::slice::from_ref(&source.id));
        *area.clock.0.lock().unwrap() = retry;
        area.fetcher.checks.lock().unwrap().push_back(Reply::Refuse(
            CatalogRefusal::new(refusal::FETCH_TIMEOUT),
        ));
        let outage = area.runtime.sync.run(
            &source.id, SyncTrigger::Schedule, SyncInput::scheduled(),
        ).await.unwrap();
        assert_eq!(failed(&outage), refusal::NO_ELIGIBLE_ACCOUNT);
        let unchanged = harness.store.source_accounts(ids).await.unwrap().remove(0);
        assert_eq!(unchanged.provider, blocked.provider);
        assert_eq!(unchanged.check_reason, Some(refusal::FETCH_TIMEOUT));
        let renewal = retry + chrono::Duration::hours(1);
        assert!(area.store.sources_due(renewal - chrono::Duration::seconds(1), 5)
            .await.unwrap().is_empty());
        assert_eq!(area.store.sources_due(renewal, 5).await.unwrap(), std::slice::from_ref(&source.id));
        *area.clock.0.lock().unwrap() = renewal;
        area.fetcher.checks.lock().unwrap().push_back(Reply::Body(chunked(info, 13)));
        let renewed = area.sync(&source.id, films("Check", 2), false).await;
        assert_eq!(activated(&renewed).1, 2);
        let resumed = harness.store.catalog_transfer_settings(&source.id).await.unwrap();
        assert_eq!(resumed.accounts[0].connections, 2);
        area.runtime.sources.edit_accounts(&source.id, AccountEdit::Update(
            original.id.clone(), AccountInput {
                label: original.label.clone(),
                kind: original.kind,
                address: Some(AccountAddress::M3uUrl("https://fixture.invalid/list.m3u".into())),
                expires_at: None,
                connections: 4,
                enabled: true,
            },
        )).await.unwrap();
        let stale = AccountCheck {
            id: original.id.clone(),
            url_revision: original.url_revision,
            checked_at: area.clock.now(),
            result: Ok(provider),
        };
        let saved = harness.store.record_account_checks(&source.id, vec![stale]).await.unwrap();
        assert!(saved[0].provider.is_none());
        assert!(saved[0].checked_at.is_none());
        assert_eq!(saved[0].expiration, original.expiration);
        assert!(saved[0].eligible_at(area.clock.now()));
    }).await;
}

async fn provider_expiration_retries_hourly_and_manual_renewal_resumes_sync(harness: &Harness) {
    bounded("provider expiration and manual renewal", async {
        let area = Area::new(harness).recovered().await;
        let source = area.source("Expiry").await;
        let now = area.clock.now();
        let ids = std::slice::from_ref(&source.id);
        let id = harness
            .store
            .source_accounts(ids)
            .await
            .unwrap()
            .remove(0)
            .id;
        let expired = format!(
            r#"{{"user_info":{{"auth":1,"status":"Active","exp_date":{}}}}}"#,
            now.timestamp()
        );
        area.fetcher
            .checks
            .lock()
            .unwrap()
            .push_back(Reply::Body(chunked(expired.as_bytes(), 64)));
        let run = || {
            area.runtime
                .sync
                .run(&source.id, SyncTrigger::Schedule, SyncInput::scheduled())
        };
        assert_eq!(failed(&run().await.unwrap()), refusal::NO_ELIGIBLE_ACCOUNT);
        let retry = now + chrono::Duration::hours(1);
        assert_eq!(
            area.runtime
                .sources
                .get(&source.id)
                .await
                .unwrap()
                .next_sync_at,
            Some(retry)
        );
        *area.clock.0.lock().unwrap() = retry;
        let expired = br#"{"user_info":{"auth":1,"status":"Expired"}}"#;
        area.fetcher
            .checks
            .lock()
            .unwrap()
            .push_back(Reply::Body(chunked(expired, 64)));
        assert_eq!(failed(&run().await.unwrap()), refusal::NO_ELIGIBLE_ACCOUNT);
        assert_eq!(
            area.runtime
                .sources
                .get(&source.id)
                .await
                .unwrap()
                .next_sync_at,
            Some(retry + chrono::Duration::hours(1))
        );
        *area.clock.0.lock().unwrap() = retry + chrono::Duration::minutes(5);
        let renewed = br#"{"user_info":{"auth":1,"status":"Active"}}"#;
        area.fetcher
            .checks
            .lock()
            .unwrap()
            .push_back(Reply::Body(chunked(renewed, 64)));
        let (resumed, accounts) = area
            .runtime
            .sync
            .check_account(&source.id, &id)
            .await
            .unwrap();
        assert!(accounts[0].eligible_at(area.clock.now()));
        assert_eq!(resumed.next_sync_at, Some(area.clock.now()));
        assert_eq!(
            area.store.sources_due(area.clock.now(), 5).await.unwrap(),
            std::slice::from_ref(&source.id)
        );
        area.fetcher
            .push(Reply::Body(chunked(&films("Resumed", 1), 1024)));
        assert_eq!(activated(&run().await.unwrap()).1, 1);
    })
    .await;
}

async fn unlimited_provider_capacity_clears_only_on_a_good_reply(harness: &Harness) {
    bounded("provider capacity", async {
        let area = Area::new(harness).recovered().await;
        let mut input = fixture_account("Fixture", &source_url(), None);
        input.connections = 4;
        let source = source_with_accounts(&area, vec![input]).await;
        let id = harness
            .store
            .source_accounts(std::slice::from_ref(&source.id))
            .await
            .unwrap()
            .remove(0)
            .id;
        let check = || area.runtime.sync.check_account(&source.id, &id);
        for capacity in [r#","max_connections":0"#, r#","max_connections":null"#, ""] {
            let limited = br#"{"user_info":{"auth":1,"status":"Active","max_connections":1}}"#;
            area.fetcher
                .checks
                .lock()
                .unwrap()
                .push_back(Reply::Body(chunked(limited, 64)));
            assert_eq!(check().await.unwrap().1[0].effective_connections(), 1);
            area.fetcher
                .checks
                .lock()
                .unwrap()
                .push_back(Reply::Refuse(CatalogRefusal::new(refusal::FETCH_FAILED)));
            assert_eq!(check().await.unwrap().1[0].effective_connections(), 1);
            let unlimited = format!(r#"{{"user_info":{{"auth":1,"status":"Active"{capacity}}}}}"#);
            area.fetcher
                .checks
                .lock()
                .unwrap()
                .push_back(Reply::Body(chunked(unlimited.as_bytes(), 64)));
            let updated = check().await.unwrap().1.remove(0);
            assert_eq!(updated.provider.unwrap().connections, None);
            assert_eq!(updated.effective_connections(), 4);
        }
    })
    .await;
}

async fn sync_pauses_when_all_accounts_are_expired(harness: &Harness) {
    let area = Area::new(harness).recovered().await;
    let source = source_with_accounts(
        &area,
        vec![
            fixture_account("Expired", "https://example.com/expired.m3u", Some(later(1))),
            fixture_account(
                "Expired at the boundary",
                "https://example.com/limit.m3u",
                Some(area.clock.now()),
            ),
        ],
    )
    .await;
    let outcome = bounded(
        "sync with expired accounts",
        area.runtime
            .sync
            .run(&source.id, SyncTrigger::Schedule, SyncInput::scheduled()),
    )
    .await
    .unwrap();
    assert_eq!(failed(&outcome), refusal::NO_ELIGIBLE_ACCOUNT);
    assert!(area.fetcher.opened_urls().is_empty());
    assert!(
        area.store
            .sources_due(area.clock.now(), 5)
            .await
            .unwrap()
            .is_empty()
    );

    area.runtime
        .sources
        .edit_accounts(
            &source.id,
            AccountEdit::Add(fixture_account(
                "Renewed",
                "https://example.com/renewed.m3u",
                None,
            )),
        )
        .await
        .unwrap();
    assert_eq!(
        area.store.sources_due(area.clock.now(), 5).await.unwrap(),
        [source.id]
    );
}

async fn source_accounts_accept_fifty_and_refuse_a_fifty_first(harness: &Harness) {
    let area = Area::new(harness).recovered().await;
    let accounts = (1..=50)
        .map(|number| {
            fixture_account(
                &format!("Fixture {number}"),
                "https://example.com/fixture.m3u",
                None,
            )
        })
        .collect();
    let source = source_with_accounts(&area, accounts).await;
    let error = area
        .runtime
        .sources
        .edit_accounts(
            &source.id,
            AccountEdit::Add(fixture_account(
                "Extra",
                "https://example.com/extra.m3u",
                None,
            )),
        )
        .await
        .unwrap_err();
    assert_eq!(reason(&error), Some(refusal::ACCOUNT_LIMIT_REACHED));
    let accounts = area.runtime.sources.accounts(&[source.id]).await.unwrap();
    assert_eq!(accounts.len(), 50);
    assert_eq!(accounts[49].position, 49);
}

async fn transfer_uses_the_next_account_at_the_expiration_boundary(harness: &Harness) {
    let area = Area::new(harness).recovered().await;
    let expires_at = later(120);
    let mut disabled = fixture_account("Disabled", "https://example.com/disabled.m3u", None);
    disabled.enabled = false;
    let source = source_with_accounts(
        &area,
        vec![
            disabled,
            fixture_account("First", "https://example.com/first.m3u", Some(expires_at)),
            fixture_account("Second", "https://example.com/second.m3u", None),
        ],
    )
    .await;
    let accounts = area
        .runtime
        .sources
        .accounts(std::slice::from_ref(&source.id))
        .await
        .unwrap();
    bounded(
        "initial sync",
        area.sync(&source.id, films("Fixture", 2), false),
    )
    .await;
    area.runtime
        .sources
        .configure_acquisition(&source.id, true, 1)
        .await
        .unwrap();
    let offer = area
        .store
        .active_offer_page(OfferPageRequest {
            source_id: source.id.clone(),
            after: None,
            title_prefix: None,
            limit: Some(1),
        })
        .await
        .unwrap()
        .offers
        .pop()
        .unwrap();
    let target = OfferDownloadTarget::new("synthetic-target".into(), Vec::new()).unwrap();
    let reservation = OfferDownloadReservation::new(offer, target).unwrap();
    let admission = harness
        .store
        .reserve_offer_download(reservation, area.clock.now())
        .await
        .unwrap();
    let OfferDownloadAdmission::Created(id) = admission else {
        panic!("expected a reservation, got {admission:?}");
    };

    let first = harness
        .store
        .offer_transfer_ticket(id, &accounts[1].id, later(119))
        .await
        .unwrap()
        .unwrap();
    let refusal = harness
        .store
        .offer_transfer_ticket(id, &accounts[1].id, expires_at)
        .await;
    assert!(
        matches!(refusal, Err(error) if error.validation_reason() == Some(refusal::ACCOUNT_EXPIRED))
    );
    let second = harness
        .store
        .offer_transfer_ticket(id, &accounts[2].id, expires_at)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first.account_id, accounts[1].id);
    assert_eq!(second.account_id, accounts[2].id);
    assert_eq!(first.account_expires_at, Some(expires_at));
    assert_eq!(second.account_expires_at, None);
    assert_eq!(first.revision, accounts[1].url_revision);
    assert_eq!(second.revision, accounts[2].url_revision);
    let settings = harness
        .store
        .catalog_transfer_settings(&source.id)
        .await
        .unwrap();
    assert_eq!(settings.connection_limit, 1);
    assert_eq!(settings.accounts.len(), 2);
    assert_eq!(settings.accounts[0].id, first.account_id);
    assert_eq!(settings.accounts[1].id, second.account_id);
}

#[path = "stored_files.rs"]
mod stored_files;

async fn local_playlist_lifecycle(harness: &Harness) {
    bounded("local playlist lifecycle", stored_files::exercise(harness)).await;
}

async fn local_playlist_protects_neighbors(harness: &Harness) {
    bounded(
        "foreign playlist and symlink",
        stored_files::neighbors(harness),
    )
    .await;
}

async fn local_playlist_recovery(harness: &Harness) {
    bounded("local playlist recovery", stored_files::recovery(harness)).await;
}

async fn local_playlist_capacity(harness: &Harness) {
    bounded("local playlist capacity", stored_files::capacity(harness)).await;
}

async fn local_playlist_failed_upload_size(harness: &Harness) {
    bounded(
        "failed playlist upload",
        stored_files::failed_upload_size(harness),
    )
    .await;
}

async fn local_playlist_retry_schedule(harness: &Harness) {
    bounded("retry with another eligible account", async {
        harness.source("src-a", "Remote").await;
        let claim = harness.claimed("src-a", "snap-a").await;
        let outcome = harness
            .store
            .fail_snapshot(
                SnapshotFailure {
                    source_id: claim.source_id,
                    snapshot_id: claim.snapshot_id,
                    reason: refusal::FILE_UPLOAD_REQUIRED,
                    counts: super::counts(0),
                },
                later(1),
            )
            .await
            .unwrap();
        assert!(matches!(
            outcome,
            FailureOutcome::Failed {
                next_sync_at: Some(_),
                ..
            }
        ));
    })
    .await;
}
