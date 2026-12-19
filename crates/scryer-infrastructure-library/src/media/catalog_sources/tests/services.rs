//! The catalog source services over the real store, on both engines: the
//! source service, the sync from claim to activation or failure, the secrets
//! that must never leave, and the job's phases.
//!
//! The URL cipher is the production one over a generated key. The list
//! fetcher is scripted in memory (the HTTP adapter has its own tests over a
//! local fixture server), the clock is fixed and every value is synthetic.

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use scryer_application::catalog_sources::domain::PURGE_BATCH_SIZE;
use scryer_application::catalog_sources::ports::{
    ActivationOutcome, CatalogSnapshotPruneRepository, CatalogSnapshotSyncRepository,
    CatalogSourceEdit, CatalogSourceReadRepository, CatalogSourceRepository, ClaimOutcome,
    FailureOutcome, NewCatalogSource, OfferBatchOutcome, OfferPage, OfferPageRequest, PurgeOutcome,
    PurgeTarget, RecoveryReport, SnapshotActivation, SnapshotClaim, SnapshotFailure,
    SourceWriteOutcome,
};
use scryer_application::catalog_sources::refusal::{self, CatalogRefusal};
use scryer_application::catalog_sources::{
    CatalogClock, CatalogListBody, CatalogListFetcher, CatalogOfferWrite, CatalogSnapshot,
    CatalogSource, CatalogSourceEvent, CatalogSourceEvents, CatalogSourceJob,
    CatalogSourcesRuntime, EditSourceInput, NewSourceInput, NewSourceOrigin, SourceChange,
    SourceUrl, SourceUrlInput, SyncInput, SyncRunOutcome, SyncTrigger,
};
use scryer_application::{AppError, AppResult};
use tracing::instrument::WithSubscriber;

use super::{Harness, later};
use crate::encryption::EncryptionKey;
use crate::media::catalog_sources::{CatalogSourceStore, KeyedSourceUrlCipher};
use crate::queries::sql_runtime::SqlArg;

const USER: &str = "synthuser";
const PASS: &str = "synthpass";

/// The synthetic source URL, credentials in the query.
fn source_url() -> String {
    format!("https://example.invalid/get.php?username={USER}&password={PASS}&type=m3u_plus")
}

/// A list of `count` films named `{prefix} Film n`, each stream URL carrying
/// the source's credentials in its path.
fn films(prefix: &str, count: usize) -> Vec<u8> {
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
}

/// A fetcher that replays scripted replies; with none left, `default`.
#[derive(Default)]
struct ScriptedFetcher {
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
}

#[async_trait]
impl CatalogListBody for ScriptedBody {
    async fn next_chunk(&mut self) -> Result<Option<Vec<u8>>, CatalogRefusal> {
        if let Some(hold) = self.hold.take() {
            hold.notified().await;
        }
        match self.chunks.pop_front() {
            Some(chunk) => Ok(Some(chunk)),
            None => match self.end.take() {
                Some(refusal) => Err(refusal),
                None => Ok(None),
            },
        }
    }
}

#[async_trait]
impl CatalogListFetcher for ScriptedFetcher {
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
            },
            Reply::Cut(chunks, refusal) => ScriptedBody {
                chunks,
                end: Some(refusal),
                hold: None,
            },
            Reply::Refuse(refusal) => return Err(refusal),
            Reply::Held(chunks, release) => ScriptedBody {
                chunks,
                end: None,
                hold: Some(release),
            },
        };
        self.opened.notify_one();
        Ok(Box::new(body))
    }
}

/// Events as published.
#[derive(Default)]
struct RecordedEvents(Mutex<Vec<CatalogSourceEvent>>);

impl RecordedEvents {
    fn all(&self) -> Vec<CatalogSourceEvent> {
        self.0.lock().expect("lock").clone()
    }
}

#[async_trait]
impl CatalogSourceEvents for RecordedEvents {
    async fn publish(&self, event: CatalogSourceEvent) {
        self.0.lock().expect("lock").push(event);
    }
}

/// A clock the test moves.
struct FixedClock(Mutex<DateTime<Utc>>);

impl CatalogClock for FixedClock {
    fn now(&self) -> DateTime<Utc> {
        *self.0.lock().expect("lock")
    }
}

/// The real store, recording every call in order and able to fail the
/// recovery. Writes are the calls that may change a row.
struct RecordingStore {
    inner: CatalogSourceStore,
    calls: Mutex<Vec<&'static str>>,
    fail_recovery: AtomicBool,
}

const WRITES: &[&str] = &[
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
];

impl RecordingStore {
    fn new(inner: CatalogSourceStore) -> Self {
        Self {
            inner,
            calls: Mutex::new(Vec::new()),
            fail_recovery: AtomicBool::new(false),
        }
    }

    fn note(&self, call: &'static str) {
        self.calls.lock().expect("lock").push(call);
    }

    fn calls(&self) -> Vec<&'static str> {
        self.calls.lock().expect("lock").clone()
    }

    fn clear(&self) {
        self.calls.lock().expect("lock").clear();
    }

    fn writes(&self) -> Vec<&'static str> {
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
        self.inner.edit_source(edit, now).await
    }

    async fn get_source(&self, id: &str) -> AppResult<Option<CatalogSource>> {
        self.note("get_source");
        self.inner.get_source(id).await
    }

    async fn list_sources(
        &self,
        after_name: Option<String>,
        limit: Option<i64>,
    ) -> AppResult<Vec<CatalogSource>> {
        self.note("list_sources");
        self.inner.list_sources(after_name, limit).await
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

    async fn sources_due(&self, now: DateTime<Utc>, limit: i64) -> AppResult<Vec<String>> {
        self.note("sources_due");
        self.inner.sources_due(now, limit).await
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

    async fn activate_snapshot(
        &self,
        activation: SnapshotActivation,
        now: DateTime<Utc>,
    ) -> AppResult<ActivationOutcome> {
        self.note("activate_snapshot");
        self.inner.activate_snapshot(activation, now).await
    }

    async fn fail_snapshot(
        &self,
        failure: SnapshotFailure,
        now: DateTime<Utc>,
    ) -> AppResult<FailureOutcome> {
        self.note("fail_snapshot");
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
        self.inner.purge_offer_batch(target, now).await
    }

    async fn prune_snapshot_summaries(&self, source_id: &str) -> AppResult<u64> {
        self.note("prune_snapshot_summaries");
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

/// The area over one harness: a runtime, its scripted ports and the
/// recording store.
struct Area {
    runtime: Arc<CatalogSourcesRuntime>,
    store: Arc<RecordingStore>,
    fetcher: Arc<ScriptedFetcher>,
    events: Arc<RecordedEvents>,
    clock: Arc<FixedClock>,
}

impl Area {
    /// A fresh runtime, recovery pending, the key generated.
    fn new(harness: &Harness) -> Self {
        Self::with_key(harness, Some(EncryptionKey::generate()))
    }

    fn with_key(harness: &Harness, key: Option<EncryptionKey>) -> Self {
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
        ));
        Self {
            runtime,
            store,
            fetcher,
            events,
            clock,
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
        ));
        Self {
            runtime,
            store,
            fetcher: self.fetcher.clone(),
            events: self.events.clone(),
            clock: self.clock.clone(),
        }
    }

    async fn recovered(self) -> Self {
        self.runtime.sync.recover().await.expect("recovery runs");
        self
    }

    /// Creates an enabled URL source.
    async fn source(&self, name: &str) -> CatalogSource {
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

    async fn sync(&self, source_id: &str, list: Vec<u8>, allow: bool) -> SyncRunOutcome {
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

on_both_engines!(
    sources_validate_seal_and_announce,
    sources_archive_and_unarchive,
    sources_refuse_without_a_key_and_past_the_limit,
    sync_activates_then_replaces,
    sync_failures_carry_their_code,
    mass_withdrawal_needs_permission,
    too_many_credentials_leave_no_active_offers,
    refusals_come_in_order_without_writes,
    secrets_never_leave,
    idle_tick_writes_nothing,
    tick_runs_its_phases_in_order,
    pruning_respects_its_budget,
    summary_retention_converges_without_offers_to_purge,
    pending_recovery_blocks_the_sync,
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
    let upload_back = area
        .runtime
        .sources
        .unarchive(&upload.id)
        .await
        .expect("unarchived");
    assert!(!upload_back.enabled, "an uploaded source stays unscheduled");
    assert_eq!(upload_back.next_sync_at, None);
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
    opened.await;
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
    let stopped = in_flight.await.expect("joined").expect("the sync ends");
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

async fn secrets_never_leave(harness: &Harness) {
    let logs = LogCapture::default();
    let mut seen = String::new();
    async {
        let area = Area::new(harness).recovered().await;
        let source = area.source("Fixture list").await;
        let _ = write!(seen, "{source:?}");
        let mut list = String::from_utf8(films("Alpha", 20)).expect("utf-8");
        let _ = write!(
            list,
            "#EXTINF:-1 tvg-name=\"{PASS}\" group-title=\"Movies\",Leaked {USER} Film (2002)\n\
             https://example.invalid/movie/{USER}/{PASS}/99.mkv\n"
        );
        let outcome = area.sync(&source.id, list.into_bytes(), false).await;
        let _ = write!(seen, "{outcome:?}");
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

async fn idle_tick_writes_nothing(harness: &Harness) {
    let area = Area::new(harness).recovered().await;
    let source = area.source("Fixture list").await;
    activated(&area.sync(&source.id, films("Alpha", 5), false).await);
    area.store.clear();

    assert!(
        !area.runtime.job.has_work().await.expect("reads"),
        "nothing is due and nothing is left to prune"
    );
    let report = area.runtime.job.tick().await.expect("the tick runs");
    assert_eq!(report.sources_due, 0);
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
    assert!(area.store.first("activate_snapshot") < area.store.first("next_snapshot_to_purge"));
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
