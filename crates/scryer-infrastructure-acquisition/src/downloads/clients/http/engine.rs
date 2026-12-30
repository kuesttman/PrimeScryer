//! The running side of one configured HTTP downloader: its queue in memory,
//! the bounded scheduler, and the workers that transfer each job.
//!
//! The queue document on disk is the record. Every state change is written
//! there before it is reported; byte progress goes to the job's own progress
//! file, written only after the bytes are synced. A restart (or a
//! configuration change) reloads both and picks up whatever was queued or in
//! flight.

use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use scryer_application::disk::{Disk, Parents};
use scryer_application::{AppError, AppResult};
use tokio::sync::{Mutex, OnceCell, watch};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use tracing::{info, warn};

use super::catalog_links::{CatalogRound, CatalogTransferPermit};
use super::linked::{
    LinkOutcome, LinkPurpose, LinkRequest, LinkSource, LinkedJobRequest, ResolvedLink,
    plan_linked_job,
};
use super::selection::media_final_path;
use super::state::{
    CatalogProgress, CatalogRetryCheckpoint, HttpFileRole, HttpJob, HttpJobFile, HttpJobProgress,
    HttpJobState, HttpQueueDocument, HttpStateStore, RefusedVariant, safe_file_stem,
};
use super::transfer::{
    BandwidthLimiter, CHECKPOINT_BYTES, CHECKPOINT_INTERVAL, Checkpoint, CheckpointCadence, Clock,
    Egress, MediaCheck, MediaProbe, NativeMediaProbe, TransferContext, TransferError,
    TransferTimeouts, system_clock, transfer_file, transfer_file_from,
};

/// Jobs that may wait or run at once. Submissions past this are refused.
pub(crate) const MAX_ACTIVE_JOBS: usize = 1000;
/// Finished and failed jobs kept for history; the oldest beyond this are
/// dropped from the queue document (their files stay where they are).
pub(crate) const MAX_RETAINED_FINISHED_JOBS: usize = 2000;
/// The first retry's wait; later retries double it.
const DEFAULT_BACKOFF_UNIT: Duration = Duration::from_secs(1);
/// New links asked for one file, in one run of its job, after the server
/// refused the link in use.
pub(crate) const MAX_LINK_REFRESHES: u32 = 2;
/// Waits a link source may ask for in a row before the file is given up on.
pub(crate) const MAX_LINK_WAITS: u32 = 12;
/// The longest one such wait lasts, whatever the source asked for.
pub(crate) const MAX_LINK_WAIT: Duration = Duration::from_mins(10);
const MAX_CATALOG_RETRY_WAITS: u32 = 20;
const MAX_CATALOG_RETRY_TIME: Duration = Duration::from_hours(2);

/// Operator-tunable limits, adjustable without restarting transfers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct HttpEngineLimits {
    pub max_concurrent_downloads: usize,
    pub max_connections_per_host: usize,
    pub bandwidth_limit_kbps: Option<u64>,
}

#[derive(Default)]
struct EngineInner {
    document: HttpQueueDocument,
    running: HashMap<String, RunningJob>,
    // This job counts toward admission before the writer publishes it.
    pending_catalog_job: Option<PendingCatalogJob>,
    catalog_retries: HashMap<String, CatalogLinkRetry>,
    catalog_rounds: HashMap<String, CatalogRound>,
}

struct PendingCatalogJob {
    job: HttpJob,
    pruned: Vec<String>,
}

struct CatalogLinkRetry {
    spent: Duration,
    wait_started: tokio::time::Instant,
    next_attempt: tokio::time::Instant,
    retry_at: Option<DateTime<Utc>>,
    waits: u32,
    lookup_started: Option<tokio::time::Instant>,
}

impl CatalogLinkRetry {
    fn new(now: tokio::time::Instant) -> Self {
        Self {
            spent: Duration::ZERO,
            wait_started: now,
            next_attempt: now,
            retry_at: None,
            waits: 0,
            lookup_started: None,
        }
    }

    fn charge_lookup(&mut self, now: tokio::time::Instant) {
        if let Some(started) = self.lookup_started.take() {
            self.spent = self
                .spent
                .saturating_add(now.saturating_duration_since(started));
        }
    }

    fn restore(
        checkpoint: &CatalogRetryCheckpoint,
        now: tokio::time::Instant,
        wall: DateTime<Utc>,
    ) -> Self {
        let remaining = checkpoint
            .retry_at
            .and_then(|until| (until - wall).to_std().ok())
            .unwrap_or_default()
            .min(checkpoint.cooldown)
            .min(MAX_CATALOG_RETRY_TIME);
        Self {
            spent: checkpoint
                .spent
                .saturating_add(checkpoint.cooldown.saturating_sub(remaining)),
            wait_started: now,
            next_attempt: now + remaining,
            retry_at: checkpoint.retry_at,
            waits: checkpoint.waits,
            lookup_started: None,
        }
    }

    fn charge_cooldown(&mut self, now: tokio::time::Instant) {
        self.spent = self.spent.saturating_add(
            now.min(self.next_attempt)
                .saturating_duration_since(self.wait_started),
        );
        self.wait_started = now;
        self.next_attempt = now;
        self.retry_at = None;
    }

    fn checkpoint(&self) -> CatalogRetryCheckpoint {
        CatalogRetryCheckpoint {
            spent: self.spent,
            waits: self.waits,
            cooldown: self
                .next_attempt
                .saturating_duration_since(self.wait_started),
            retry_at: self.retry_at,
        }
    }

    fn defer(
        &mut self,
        now: tokio::time::Instant,
        wall: DateTime<Utc>,
        requested: Option<Duration>,
        work: Duration,
    ) -> Result<tokio::time::Instant, TransferError> {
        self.charge_cooldown(now - work);
        self.spent = self.spent.saturating_add(work);
        let remaining = MAX_CATALOG_RETRY_TIME.saturating_sub(self.spent);
        if self.waits >= MAX_CATALOG_RETRY_WAITS || remaining.is_zero() {
            return Err(catalog_retry_exhausted());
        }
        self.waits += 1;
        let wait = link_wait(requested.filter(|delay| !delay.is_zero()), self.waits)
            .max(Duration::from_secs(5))
            .min(remaining);
        self.wait_started = now;
        self.next_attempt = now + wait;
        self.retry_at = chrono::Duration::from_std(wait)
            .ok()
            .and_then(|delay| wall.checked_add_signed(delay));
        Ok(self.next_attempt)
    }
}

fn catalog_retry_exhausted() -> TransferError {
    TransferError::Refused(
        scryer_application::http_release_refusal::LINK_UNAVAILABLE,
        "the download link did not become usable within the retry budget".into(),
    )
}

enum CatalogAdmission {
    Waiting {
        cancel: CancellationToken,
        parked: Arc<AtomicBool>,
    },
    Ready(Result<Option<Arc<CatalogTransferPermit>>, TransferError>),
}

struct RunningJob {
    cancel: CancellationToken,
    live: Arc<LiveProgress>,
    admission_host: Option<String>,
}

/// In-memory progress of a running job, for queue listings only.
pub(crate) struct LiveProgress {
    pub file_index: AtomicU64,
    pub current_file_bytes: Arc<AtomicU64>,
    started_at: Instant,
    started_bytes: AtomicU64,
    retry_at: std::sync::atomic::AtomicI64,
}

pub(crate) struct HttpEngine {
    pub(crate) client_id: String,
    pub(crate) download_dir: PathBuf,
    store: HttpStateStore,
    queue_limits: super::queue_limits::QueueLimits,
    settings: std::sync::OnceLock<Arc<dyn scryer_application::SettingsRepository>>,
    limits: std::sync::Mutex<HttpEngineLimits>,
    egress: std::sync::Mutex<Egress>,
    /// What the egress was built from; an unchanged key keeps the client and
    /// its connection pool.
    egress_key: std::sync::Mutex<String>,
    #[cfg(test)]
    egress_builds: AtomicU64,
    limiter: Arc<BandwidthLimiter>,
    host_limiter: super::transfer::HostLimiter,
    backoff_unit: std::sync::Mutex<Duration>,
    media_probe: std::sync::Mutex<Arc<dyn MediaProbe>>,
    checkpoint_cadence: std::sync::Mutex<CheckpointCadence>,
    clock: std::sync::Mutex<Clock>,
    inner: Mutex<EngineInner>,
    catalog_admissions: std::sync::Mutex<HashMap<String, CatalogAdmission>>,
    /// Document writes requested so far. A write covers every request made
    /// before its snapshot was taken.
    persist_requests: AtomicU64,
    /// Held by the one writer; holds the request count its last write
    /// covered.
    save_lock: Mutex<u64>,
    #[cfg(test)]
    document_writes: AtomicU64,
    #[cfg(test)]
    progress_writes: AtomicU64,
    started: OnceCell<()>,
    has_queue_document: AtomicBool,
    /// Whether the client is enabled. A disabled engine starts no transfer,
    /// and a running one stops after the file it is on.
    enabled: AtomicBool,
    /// The workers of the engine this one replaced, which must stop before
    /// this one reads the queue they write.
    predecessor: std::sync::Mutex<Option<TaskTracker>>,
    shutdown: CancellationToken,
    tasks: TaskTracker,
    revision: watch::Sender<u64>,
    /// Resolves the links of files planned with a link key. The `http`
    /// client has none.
    link_source: std::sync::OnceLock<Arc<dyn LinkSource>>,
    /// The waits link sources asked for, as the engine waited them.
    #[cfg(test)]
    link_waits: std::sync::Mutex<Vec<Duration>>,
}

impl HttpEngine {
    pub(crate) fn new(
        client_id: String,
        download_dir: PathBuf,
        limits: HttpEngineLimits,
        egress: Egress,
        egress_key: String,
        predecessor: Option<TaskTracker>,
    ) -> Arc<Self> {
        Self::new_with_link_source(
            client_id,
            download_dir,
            limits,
            egress,
            egress_key,
            predecessor,
            None,
        )
    }

    /// An engine whose owner resolves the links of the jobs it plans with
    /// [`Self::add_linked_job`].
    pub(crate) fn new_with_link_source(
        client_id: String,
        download_dir: PathBuf,
        limits: HttpEngineLimits,
        egress: Egress,
        egress_key: String,
        predecessor: Option<TaskTracker>,
        link_source: Option<Arc<dyn LinkSource>>,
    ) -> Arc<Self> {
        let store = HttpStateStore::for_client(&download_dir, &client_id);
        Arc::new(Self {
            client_id,
            download_dir,
            store,
            queue_limits: super::queue_limits::queue_limits(),
            settings: std::sync::OnceLock::new(),
            host_limiter: super::transfer::HostLimiter::new(limits.max_connections_per_host),
            limiter: Arc::new(BandwidthLimiter::new(bytes_per_second(
                limits.bandwidth_limit_kbps,
            ))),
            limits: std::sync::Mutex::new(limits),
            egress: std::sync::Mutex::new(egress),
            egress_key: std::sync::Mutex::new(egress_key),
            #[cfg(test)]
            egress_builds: AtomicU64::new(1),
            backoff_unit: std::sync::Mutex::new(DEFAULT_BACKOFF_UNIT),
            media_probe: std::sync::Mutex::new(Arc::new(NativeMediaProbe)),
            checkpoint_cadence: std::sync::Mutex::new(CheckpointCadence {
                bytes: CHECKPOINT_BYTES,
                interval: CHECKPOINT_INTERVAL,
            }),
            clock: std::sync::Mutex::new(system_clock()),
            inner: Mutex::new(EngineInner::default()),
            catalog_admissions: std::sync::Mutex::default(),
            persist_requests: AtomicU64::new(0),
            save_lock: Mutex::new(0),
            #[cfg(test)]
            document_writes: AtomicU64::new(0),
            #[cfg(test)]
            progress_writes: AtomicU64::new(0),
            started: OnceCell::new(),
            has_queue_document: AtomicBool::new(false),
            enabled: AtomicBool::new(true),
            predecessor: std::sync::Mutex::new(predecessor),
            shutdown: CancellationToken::new(),
            tasks: TaskTracker::new(),
            revision: watch::channel(0).0,
            link_source: link_source
                .map(std::sync::OnceLock::from)
                .unwrap_or_default(),
            #[cfg(test)]
            link_waits: std::sync::Mutex::new(Vec::new()),
        })
    }

    /// The link-source waits this engine has waited so far.
    #[cfg(test)]
    pub(crate) fn link_waits(&self) -> Vec<Duration> {
        self.link_waits
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// Apply new limits to transfers that start from now on.
    pub(crate) fn retained_finished_jobs(&self) -> usize {
        self.queue_limits.retained
    }

    pub(crate) fn bind_settings(&self, settings: Arc<dyn scryer_application::SettingsRepository>) {
        self.settings.get_or_init(|| settings);
    }

    pub(crate) fn set_limits(&self, limits: HttpEngineLimits) {
        *self.limits.lock().unwrap_or_else(|p| p.into_inner()) = limits;
        self.host_limiter.set_limit(limits.max_connections_per_host);
        self.limiter
            .set_rate(bytes_per_second(limits.bandwidth_limit_kbps));
    }

    /// Whether the egress in use was built from `key`.
    pub(crate) fn has_egress_key(&self, key: &str) -> bool {
        *self.egress_key.lock().unwrap_or_else(|p| p.into_inner()) == key
    }

    /// Replace the egress for transfers that start from now on.
    pub(crate) fn set_egress(&self, egress: Egress, key: String) {
        *self.egress.lock().unwrap_or_else(|p| p.into_inner()) = egress;
        *self.egress_key.lock().unwrap_or_else(|p| p.into_inner()) = key;
        #[cfg(test)]
        self.egress_builds.fetch_add(1, Ordering::Relaxed);
    }

    /// Egress clients built for this engine, including its first.
    #[cfg(test)]
    pub(crate) fn egress_builds(&self) -> u64 {
        self.egress_builds.load(Ordering::Relaxed)
    }

    fn limits(&self) -> HttpEngineLimits {
        *self.limits.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn egress(&self) -> Egress {
        self.egress
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    fn backoff_unit(&self) -> Duration {
        *self.backoff_unit.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Shorten retry waits so tests drive retries without waiting on the
    /// clock.
    #[cfg(test)]
    pub(crate) fn set_backoff_unit(&self, unit: Duration) {
        *self.backoff_unit.lock().unwrap_or_else(|p| p.into_inner()) = unit;
    }

    fn media_probe(&self) -> Arc<dyn MediaProbe> {
        Arc::clone(&self.media_probe.lock().unwrap_or_else(|p| p.into_inner()))
    }

    /// Replace the probe that checks finished media files.
    #[cfg(test)]
    pub(crate) fn set_media_probe(&self, probe: Arc<dyn MediaProbe>) {
        *self.media_probe.lock().unwrap_or_else(|p| p.into_inner()) = probe;
    }

    fn checkpoint_cadence(&self) -> CheckpointCadence {
        *self
            .checkpoint_cadence
            .lock()
            .unwrap_or_else(|p| p.into_inner())
    }

    /// Checkpoint after fewer bytes, so tests see several checkpoints in a
    /// small body.
    #[cfg(test)]
    pub(crate) fn set_checkpoint_cadence(&self, bytes: u64, interval: Duration) {
        *self
            .checkpoint_cadence
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = CheckpointCadence { bytes, interval };
    }

    fn clock(&self) -> Clock {
        Arc::clone(&self.clock.lock().unwrap_or_else(|p| p.into_inner()))
    }

    /// Replace the clock that decides whether a resource URL has expired.
    #[cfg(test)]
    pub(crate) fn set_clock(&self, clock: Clock) {
        *self.clock.lock().unwrap_or_else(|p| p.into_inner()) = clock;
    }

    /// Queue documents written since the engine started.
    #[cfg(test)]
    pub(crate) fn document_writes(&self) -> u64 {
        self.document_writes.load(Ordering::Relaxed)
    }

    /// Progress files written since the engine started.
    #[cfg(test)]
    pub(crate) fn progress_writes(&self) -> u64 {
        self.progress_writes.load(Ordering::Relaxed)
    }

    /// Stop scheduling and ask every worker to checkpoint and stop. Their
    /// jobs stay recorded as they were, for the successor to resume.
    pub(crate) fn begin_shutdown(&self) {
        self.shutdown.cancel();
        self.clear_catalog_admissions();
        self.tasks.close();
    }

    /// The engine's workers, for a successor to wait on.
    pub(crate) fn workers(&self) -> TaskTracker {
        self.tasks.clone()
    }

    pub(crate) fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Acquire)
    }

    /// Enable or disable the client. Disabling starts no new transfer and
    /// lets a running one finish its current file before the job goes back
    /// to the queue. Enabling schedules the queue again.
    pub(crate) fn set_enabled(self: &Arc<Self>, enabled: bool) {
        let was = self.enabled.swap(enabled, Ordering::AcqRel);
        if !enabled {
            self.clear_catalog_admissions();
        }
        if enabled
            && !was
            && !self.shutdown.is_cancelled()
            && tokio::runtime::Handle::try_current().is_ok()
        {
            let engine = Arc::clone(self);
            self.tasks.spawn(async move { engine.schedule().await });
        }
    }

    #[cfg(test)]
    pub(crate) fn is_shut_down(&self) -> bool {
        self.shutdown.is_cancelled()
    }

    /// A receiver that changes whenever the queue document does.
    #[cfg(test)]
    pub(crate) fn subscribe(&self) -> watch::Receiver<u64> {
        self.revision.subscribe()
    }

    /// Load the queue document once, after any predecessor for the same
    /// client has stopped writing, and resume what was queued or running.
    pub(crate) async fn ensure_started(self: &Arc<Self>) -> AppResult<()> {
        if self.shutdown.is_cancelled() {
            return Err(AppError::download_submit_unavailable(
                "the HTTP downloader's configuration changed; try again",
            ));
        }
        self.started
            .get_or_try_init(|| async {
                let predecessor = self
                    .predecessor
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .take();
                if let Some(predecessor) = predecessor {
                    predecessor.wait().await;
                }
                // Once per start, before anything writes: no current writer
                // uses these names, so this cannot race a save.
                self.store.remove_legacy_staging().await;
                let stored = self.store.load_if_present().await?;
                self.has_queue_document
                    .store(stored.is_some(), Ordering::Release);
                let mut document = stored.unwrap_or_else(HttpStateStore::empty_document);
                let mut changed = false;
                for job in &mut document.jobs {
                    if job.state.is_terminal() {
                        continue;
                    }
                    // Checkpoints after the document's last write live in
                    // the job's progress file.
                    if let Some(progress) = self.store.load_progress(&job.id).await
                        && progress.apply_if_newer(job)
                    {
                        changed = true;
                    }
                    // Nothing runs before this point, so a job recorded as
                    // downloading was interrupted and goes back to the queue.
                    if job.state == HttpJobState::Downloading {
                        job.state = HttpJobState::Queued;
                        changed = true;
                    }
                }
                let now = tokio::time::Instant::now();
                let wall = self.clock()();
                let retries: HashMap<_, _> = document
                    .jobs
                    .iter()
                    .filter_map(|job| {
                        let checkpoint = job.catalog_retry.as_ref()?;
                        (!job.state.is_terminal()).then(|| {
                            (
                                job.id.clone(),
                                CatalogLinkRetry::restore(checkpoint, now, wall),
                            )
                        })
                    })
                    .collect();
                let deadlines = retries
                    .values()
                    .map(|retry| retry.next_attempt)
                    .filter(|deadline| *deadline > now)
                    .collect::<Vec<_>>();
                {
                    let mut inner = self.inner.lock().await;
                    inner.document = document;
                    inner.catalog_retries = retries;
                }
                for deadline in deadlines {
                    self.wake_after_retry(deadline);
                }
                if changed {
                    self.persist().await?;
                }
                Ok::<(), AppError>(())
            })
            .await?;
        self.schedule().await;
        Ok(())
    }

    /// Write the current document.
    ///
    /// One writer at a time, and a write covers every request made before it
    /// took its snapshot: callers change the document first and request the
    /// write after, so a burst of requests waiting behind one write is served
    /// by the next single write of the newest state.
    async fn persist(self: &Arc<Self>) -> AppResult<()> {
        self.persist_with_catalog_job(None).await.map(|_| ())
    }

    async fn persist_with_catalog_job(
        self: &Arc<Self>,
        job: Option<HttpJob>,
    ) -> AppResult<Vec<String>> {
        let requested = self.persist_requests.fetch_add(1, Ordering::AcqRel) + 1;
        let mut covered = self.save_lock.lock().await;
        self.retry_catalog_admission().await?;
        if job.is_none() && *covered >= requested {
            return Ok(Vec::new());
        }
        let covers = self.persist_requests.load(Ordering::Acquire);
        let snapshot = {
            let mut inner = self.inner.lock().await;
            let mut snapshot = inner.document.clone();
            if let Some(job) = job {
                self.check_admission(&inner, &job)?;
                snapshot.jobs.push(job.clone());
                let pruned = prune_finished(&mut snapshot, self.queue_limits.retained);
                inner.pending_catalog_job = Some(PendingCatalogJob { job, pruned });
            }
            snapshot
        };
        let pruned = match self.store.save(&snapshot).await {
            Ok(()) => self.settle_catalog_job(true).await.unwrap_or_default(),
            Err(error) => self.reconcile_pending_catalog_job().await?.ok_or(error)?,
        };
        self.has_queue_document.store(true, Ordering::Release);
        *covered = covers;
        #[cfg(test)]
        self.document_writes.fetch_add(1, Ordering::Relaxed);
        self.revision.send_modify(|revision| *revision += 1);
        Ok(pruned)
    }

    /// Called under the queue writer lock, with no inner lock during the read.
    async fn reconcile_pending_catalog_job(&self) -> AppResult<Option<Vec<String>>> {
        let identity = self
            .inner
            .lock()
            .await
            .pending_catalog_job
            .as_ref()
            .map(|pending| (pending.job.id.clone(), pending.job.download_id.clone()));
        let Some((id, download_id)) = identity else {
            return Ok(None);
        };
        let present = self.store.load_if_present().await?.is_some_and(|document| {
            document
                .jobs
                .iter()
                .any(|job| job.id == id && job.download_id == download_id)
        });
        Ok(self.settle_catalog_job(present).await)
    }

    async fn settle_catalog_job(&self, adopt: bool) -> Option<Vec<String>> {
        let mut inner = self.inner.lock().await;
        let pending = inner.pending_catalog_job.take()?;
        if !adopt {
            return None;
        }
        let pruned_ids: std::collections::HashSet<_> = pending.pruned.iter().collect();
        inner
            .document
            .jobs
            .retain(|job| !pruned_ids.contains(&job.id));
        inner.document.jobs.push(pending.job);
        self.has_queue_document.store(true, Ordering::Release);
        Some(pending.pruned)
    }

    /// Reconcile an earlier write before continuing under the same writer lock.
    async fn retry_catalog_admission(self: &Arc<Self>) -> AppResult<()> {
        let Some(pruned) = self.reconcile_pending_catalog_job().await? else {
            return Ok(());
        };
        self.revision.send_modify(|revision| *revision += 1);
        let engine = Arc::clone(self);
        self.tasks.spawn(async move {
            // The caller may still be saving. Release the writer before scheduling.
            drop(engine.save_lock.lock().await);
            engine.forget_progress(&pruned).await;
            engine.schedule().await;
        });
        Ok(())
    }

    fn check_admission(&self, inner: &EngineInner, job: &HttpJob) -> AppResult<()> {
        let admissions = self.catalog_admissions();
        let mut active = usize::from(inner.pending_catalog_job.is_some());
        let mut same_source = 0;
        for existing in inner
            .document
            .jobs
            .iter()
            .filter(|job| !job.state.is_terminal())
        {
            let parked = matches!(
                admissions.get(&existing.id),
                Some(CatalogAdmission::Waiting { parked, .. }) if parked.load(Ordering::Acquire)
            );
            active += usize::from(!parked);
            same_source += usize::from(
                job.catalog_source_id.is_some()
                    && job.catalog_source_id == existing.catalog_source_id,
            );
        }
        if active >= self.queue_limits.active || same_source >= self.queue_limits.active {
            return Err(AppError::download_submit_unavailable(format!(
                "the HTTP downloader reached its limit of {} unfinished downloads for this queue or source",
                self.queue_limits.active
            )));
        }
        if let Some(id) = &job.download_id
            && (inner
                .pending_catalog_job
                .as_ref()
                .and_then(|pending| pending.job.download_id.as_ref())
                == Some(id)
                || inner
                    .document
                    .jobs
                    .iter()
                    .any(|existing| existing.download_id.as_ref() == Some(id)))
        {
            return Err(AppError::validation_refused(
                crate::error_reasons::ACQUISITION_HTTP_DOWNLOAD_ALREADY_SUBMITTED,
                "this download was already submitted to the HTTP downloader",
            ));
        }
        Ok(())
    }

    pub(crate) async fn add_job(self: &Arc<Self>, job: HttpJob) -> AppResult<()> {
        self.ensure_started().await?;
        if super::catalog_job(&job) {
            // Let the writer settle the admission even if the requester is dropped.
            let engine = Arc::clone(self);
            return self
                .tasks
                .spawn(async move {
                    let pruned = engine.persist_with_catalog_job(Some(job)).await?;
                    engine.forget_progress(&pruned).await;
                    engine.schedule().await;
                    Ok(())
                })
                .await
                .map_err(|_| {
                    AppError::Repository(
                        "the HTTP queue writer did not finish the submission".into(),
                    )
                })?;
        }
        if self.inner.lock().await.pending_catalog_job.is_some() {
            let _writer = self.save_lock.lock().await;
            self.retry_catalog_admission().await?;
        }
        let pruned = {
            let mut inner = self.inner.lock().await;
            self.check_admission(&inner, &job)?;
            inner.document.jobs.push(job);
            prune_finished(&mut inner.document, self.queue_limits.retained)
        };
        self.persist().await?;
        self.forget_progress(&pruned).await;
        self.schedule().await;
        Ok(())
    }

    /// Take over finished jobs another engine of this client recorded, so
    /// they are listed and reported here as they were there. Their files
    /// stay where that engine wrote them. Only completed jobs are taken, and
    /// none whose id this queue already holds. Returns how many were taken.
    pub(crate) async fn adopt_finished(self: &Arc<Self>, jobs: Vec<HttpJob>) -> AppResult<usize> {
        self.ensure_started().await?;
        let (adopted, pruned) = {
            let mut inner = self.inner.lock().await;
            let held: std::collections::HashSet<String> = inner
                .document
                .jobs
                .iter()
                .map(|job| job.id.clone())
                .collect();
            let mut adopted = 0;
            for job in jobs {
                if job.state == HttpJobState::Completed && !held.contains(&job.id) {
                    inner.document.jobs.push(job);
                    adopted += 1;
                }
            }
            if adopted == 0 {
                return Ok(0);
            }
            (
                adopted,
                prune_finished(&mut inner.document, self.queue_limits.retained),
            )
        };
        self.persist().await?;
        self.forget_progress(&pruned).await;
        Ok(adopted)
    }

    /// Queue a job its owner planned: files at relative paths under one job
    /// folder, each fetched from a link the engine's link source resolves.
    /// Returns the job's client item id.
    ///
    /// Nothing is probed per file: publication never replaces a file
    /// already under a final name, so an occupied destination fails that
    /// file when it finishes instead.
    pub(crate) async fn add_linked_job(
        self: &Arc<Self>,
        request: LinkedJobRequest,
    ) -> AppResult<String> {
        let source = self.link_source.get().ok_or_else(|| {
            AppError::validation_refused(
                scryer_application::http_release_refusal::LINK_SOURCE_UNAVAILABLE,
                "this downloader cannot resolve download links",
            )
        })?;
        let catalog_id = request.files.first().and_then(|file| {
            scryer_application::catalog_sources::offer_downloads::parse_offer_download_link_key(
                &file.link_key,
            )
        });
        let id = catalog_id.map_or_else(|| uuid::Uuid::new_v4().to_string(), |id| id.as_str());
        if catalog_id.is_some()
            && let Some((existing, _)) = self.job_with_live(&id).await?
            && existing.download_id == request.download_id
        {
            return Ok(id);
        }
        let mut job = plan_linked_job(request, &self.download_dir, id.clone(), Utc::now())?;
        if catalog_id.is_some()
            && let Some(key) = job.files[0].link_key.as_deref()
        {
            job.catalog_source_id = source.catalog_source_id(key).await?;
        }
        super::check_download_dir(&self.download_dir).await?;
        self.add_job(job).await.map_err(|error| {
            if catalog_id.is_some()
                && error.validation_reason().is_none()
                && !error.is_download_submit_unavailable()
            {
                AppError::DownloadSubmitAmbiguous(
                    "the catalog download could not be recorded in the HTTP queue".into(),
                )
                .with_ambiguous_download_submission_client(
                    Some(self.client_id.clone()),
                    "http".to_owned(),
                )
            } else {
                error
            }
        })?;
        Ok(id)
    }

    pub(crate) fn bind_link_source(&self, source: Arc<dyn LinkSource>) {
        let _ = self.link_source.set(source);
    }

    /// One job and, while it runs, its live progress. Only that job is cloned.
    pub(crate) async fn job_with_live(
        self: &Arc<Self>,
        id: &str,
    ) -> AppResult<Option<(HttpJob, Option<LiveSnapshot>)>> {
        self.ensure_started().await?;
        let inner = self.inner.lock().await;
        Ok(inner
            .document
            .jobs
            .iter()
            .find(|job| job.id == id)
            .map(|job| (job.clone(), live_of(&inner, job))))
    }

    pub(crate) async fn catalog_jobs(self: &Arc<Self>) -> AppResult<Option<Vec<HttpJob>>> {
        self.ensure_started().await?;
        let _writer = self.save_lock.lock().await;
        self.retry_catalog_admission().await?;
        {
            let inner = self.inner.lock().await;
            if self.has_queue_document.load(Ordering::Acquire) {
                return Ok(Some(
                    inner
                        .document
                        .jobs
                        .iter()
                        .filter(|job| super::catalog_job(job))
                        .cloned()
                        .collect(),
                ));
            }
        }
        // A queue missing at startup may have since been initialized.
        Ok(self.store.load_if_present().await?.map(|document| {
            document
                .jobs
                .into_iter()
                .filter(super::catalog_job)
                .collect()
        }))
    }

    /// The jobs `matches` accepts, with live progress for those running.
    /// Jobs it rejects are never cloned.
    pub(crate) async fn jobs_where(
        self: &Arc<Self>,
        matches: impl Fn(&HttpJob) -> bool,
    ) -> AppResult<Vec<(HttpJob, Option<LiveSnapshot>)>> {
        self.ensure_started().await?;
        let inner = self.inner.lock().await;
        Ok(inner
            .document
            .jobs
            .iter()
            .filter(|job| matches(job))
            .map(|job| (job.clone(), live_of(&inner, job)))
            .collect())
    }

    /// Read one job by its native ID without collecting live progress.
    pub(crate) async fn job(self: &Arc<Self>, id: &str) -> AppResult<Option<HttpJob>> {
        self.ensure_started().await?;
        let inner = self.inner.lock().await;
        Ok(inner.document.jobs.iter().find(|job| job.id == id).cloned())
    }

    pub(crate) async fn pause(self: &Arc<Self>, id: &str) -> AppResult<()> {
        self.ensure_started().await?;
        {
            let mut inner = self.inner.lock().await;
            let job = find_job_mut(&mut inner.document, id)?;
            match job.state {
                HttpJobState::Queued | HttpJobState::Downloading => {
                    job.state = HttpJobState::Paused;
                    job.updated_at = Utc::now();
                }
                HttpJobState::Paused => return Ok(()),
                state => {
                    return Err(AppError::validation_refused(
                        crate::error_reasons::ACQUISITION_DOWNLOAD_NOT_PAUSABLE,
                        format!("a {} download cannot be paused", state_label(state)),
                    ));
                }
            }
            if let Some(retry) = inner.catalog_retries.get_mut(id) {
                let now = tokio::time::Instant::now();
                retry.charge_cooldown(now);
                retry.charge_lookup(now);
                let checkpoint = retry.checkpoint();
                find_job_mut(&mut inner.document, id)?.catalog_retry = Some(checkpoint);
            }
            if let Some(CatalogAdmission::Waiting { cancel, .. }) =
                self.catalog_admissions().remove(id)
            {
                cancel.cancel();
            }
            if let Some(running) = inner.running.get(id) {
                running.cancel.cancel();
            }
            inner.catalog_rounds.remove(id);
        }
        self.persist().await
    }

    pub(crate) async fn resume(self: &Arc<Self>, id: &str) -> AppResult<()> {
        self.ensure_started().await?;
        {
            let mut inner = self.inner.lock().await;
            let job = find_job_mut(&mut inner.document, id)?;
            match job.state {
                HttpJobState::Paused => {
                    job.state = HttpJobState::Queued;
                    job.updated_at = Utc::now();
                }
                HttpJobState::Queued | HttpJobState::Downloading => return Ok(()),
                state => {
                    return Err(AppError::validation_refused(
                        crate::error_reasons::ACQUISITION_DOWNLOAD_NOT_RESUMABLE,
                        format!("a {} download cannot be resumed", state_label(state)),
                    ));
                }
            }
        }
        self.persist().await?;
        self.schedule().await;
        Ok(())
    }

    /// Drop a job from the queue. Its files, finished or partial, stay on
    /// disk: this client never deletes anything it downloaded. Only the
    /// job's own progress file under the state directory goes with it.
    pub(crate) async fn remove(self: &Arc<Self>, id: &str, remove_data: bool) -> AppResult<()> {
        self.ensure_started().await?;
        let (removed, running, link) = {
            let mut inner = self.inner.lock().await;
            if let Some(CatalogAdmission::Waiting { cancel, .. }) =
                self.catalog_admissions().remove(id)
            {
                cancel.cancel();
            }
            let running = inner.running.get(id);
            if let Some(running) = running {
                running.cancel.cancel();
            }
            let running = running.is_some();
            let job = inner.document.jobs.iter().find(|job| job.id == id);
            let link = job.and_then(|job| job.files.iter().find_map(|file| file.link_key.clone()));
            let removed = job.is_some();
            inner.document.jobs.retain(|job| job.id != id);
            inner.catalog_retries.remove(id);
            inner.catalog_rounds.remove(id);
            (removed, running, link)
        };
        if !removed {
            return Err(AppError::not_found_reason(
                crate::error_reasons::ACQUISITION_HTTP_DOWNLOAD_NOT_FOUND,
                format!("the HTTP downloader has no download {id}"),
            ));
        }
        if remove_data {
            warn!(
                client_id = self.client_id.as_str(),
                item_id = id,
                "the HTTP downloader does not remove downloaded data; the files were left in place"
            );
        }
        self.persist().await?;
        let finished = if let Some(source) = self.link_source.get()
            && let Some(link) = link
        {
            source
                .finish(
                    &link,
                    Some(scryer_application::catalog_sources::refusal::SYNC_ABORTED),
                )
                .await
        } else {
            Ok(())
        };
        // A running worker may still checkpoint; it forgets the progress
        // itself once it has stopped and finds the job gone.
        if !running {
            self.forget_progress(&[id.to_owned()]).await;
        }
        self.schedule().await;
        finished
    }

    /// Remove the progress files of jobs that have left the queue, each by
    /// its own job id. A file whose name another queued job's id also maps
    /// to is kept.
    async fn forget_progress(&self, ids: &[String]) {
        if ids.is_empty() {
            return;
        }
        let forget: Vec<&String> = {
            let inner = self.inner.lock().await;
            let kept: std::collections::HashSet<String> = inner
                .document
                .jobs
                .iter()
                .map(|job| safe_file_stem(&job.id))
                .collect();
            ids.iter()
                .filter(|id| !kept.contains(&safe_file_stem(id)))
                .collect()
        };
        for id in forget {
            self.store.remove_progress(id).await;
        }
    }

    fn catalog_admissions(&self) -> std::sync::MutexGuard<'_, HashMap<String, CatalogAdmission>> {
        self.catalog_admissions
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    fn clear_catalog_admissions(&self) {
        for (_, admission) in self.catalog_admissions().drain() {
            if let CatalogAdmission::Waiting { cancel, .. } = admission {
                cancel.cancel();
            }
        }
    }

    /// Start queued jobs up to the concurrency and per-host limits.
    ///
    /// Boxed with an explicit `Send` bound: a finishing worker calls back in
    /// here, and the recursion through the spawned worker would otherwise
    /// leave the compiler unable to prove the future `Send`.
    fn schedule(self: &Arc<Self>) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(self.schedule_inner())
    }

    async fn schedule_inner(self: &Arc<Self>) {
        if self.shutdown.is_cancelled() || self.started.get().is_none() || !self.is_enabled() {
            return;
        }
        let limits = self.limits();
        let mut inner = self.inner.lock().await;
        let now = tokio::time::Instant::now();
        let candidates = inner
            .document
            .jobs
            .iter()
            .enumerate()
            .filter(|(_, job)| {
                job.state == HttpJobState::Queued
                    && !inner.running.contains_key(&job.id)
                    && inner
                        .catalog_retries
                        .get(&job.id)
                        .is_none_or(|retry| retry.next_attempt <= now)
            })
            .map(|(index, _)| index)
            .collect::<Vec<_>>();
        let mut admissions = self.catalog_admissions();
        if self.shutdown.is_cancelled() || !self.is_enabled() {
            return;
        }
        for index in candidates {
            let job = &inner.document.jobs[index];
            let id = job.id.clone();
            let catalog_key = job.files.iter().filter_map(|file| file.link_key.as_deref()).find(|key| {
                scryer_application::catalog_sources::offer_downloads::parse_offer_download_link_key(key).is_some()
            });
            let has_slot = inner.running.len() < limits.max_concurrent_downloads.max(1);
            let admission = match (catalog_key, self.link_source.get()) {
                (Some(key), Some(source)) => match admissions.get(&id) {
                    None if has_slot => {
                        let cancel = self.shutdown.child_token();
                        let parked = Arc::new(AtomicBool::new(false));
                        admissions.insert(
                            id.clone(),
                            CatalogAdmission::Waiting {
                                cancel: cancel.clone(),
                                parked: Arc::clone(&parked),
                            },
                        );
                        let key = key.to_owned();
                        let source_id = job.catalog_source_id.clone();
                        let round = inner.catalog_rounds.get(&id).cloned().unwrap_or_default();
                        let engine = Arc::clone(self);
                        let source = Arc::clone(source);
                        self.tasks.spawn(async move {
                            let permit = tokio::select! {
                                () = cancel.cancelled() => return,
                                permit = source.admit(&key, source_id.as_deref(), &parked, &round) => permit,
                            };
                            {
                                let inner = engine.inner.lock().await;
                                let mut admissions = engine.catalog_admissions();
                                if cancel.is_cancelled() || !engine.is_enabled() {
                                    return;
                                }
                                if inner.running.len()
                                    >= engine.limits().max_concurrent_downloads.max(1)
                                {
                                    admissions.remove(&id);
                                    return;
                                }
                                admissions.insert(id, CatalogAdmission::Ready(permit));
                            }
                            engine.schedule().await;
                        });
                        continue;
                    }
                    Some(CatalogAdmission::Ready(_)) if has_slot => match admissions.remove(&id) {
                        Some(CatalogAdmission::Ready(permit)) => permit,
                        _ => unreachable!("admission was ready under the queue lock"),
                    },
                    Some(CatalogAdmission::Ready(_)) => {
                        admissions.remove(&id);
                        continue;
                    }
                    _ => continue,
                },
                _ if has_slot => Ok(None),
                _ => continue,
            };
            let admission_host = if !matches!(&admission, Ok(None)) {
                None
            } else {
                job.files
                    .iter()
                    .find(|file| !file.complete && file.skipped_error.is_none())
                    .and_then(|file| url::Url::parse(&file.resource.url).ok())
                    .and_then(|url| {
                        url.host_str()
                            .map(|host| host.trim_end_matches('.').to_ascii_lowercase())
                    })
            };
            if admission_host.as_ref().is_some_and(|host| {
                inner
                    .running
                    .values()
                    .filter(|job| job.admission_host.as_ref() == Some(host))
                    .count()
                    >= limits.max_connections_per_host.max(1)
            }) {
                continue;
            }
            let cancel = self.shutdown.child_token();
            let live = Arc::new(LiveProgress {
                file_index: AtomicU64::new(0),
                current_file_bytes: Arc::new(AtomicU64::new(0)),
                started_at: Instant::now(),
                started_bytes: AtomicU64::new(0),
                retry_at: std::sync::atomic::AtomicI64::new(0),
            });
            let job = &mut inner.document.jobs[index];
            live.started_bytes
                .store(job.durable_bytes(), Ordering::Relaxed);
            job.state = HttpJobState::Downloading;
            job.error = None;
            job.error_reason = None;
            job.updated_at = Utc::now();
            inner.running.insert(
                id.clone(),
                RunningJob {
                    cancel: cancel.clone(),
                    live: Arc::clone(&live),
                    admission_host,
                },
            );
            let retrying = inner.catalog_retries.contains_key(&id);
            let engine = Arc::clone(self);
            self.tasks.spawn(async move {
                engine.run_job(id, cancel, live, admission, retrying).await;
            });
        }
    }

    fn wake_after_retry(self: &Arc<Self>, deadline: tokio::time::Instant) {
        let engine = Arc::clone(self);
        self.tasks.spawn(async move {
            tokio::select! {
                () = engine.shutdown.cancelled() => {},
                () = tokio::time::sleep_until(deadline) => engine.schedule().await,
            }
        });
    }

    async fn defer_catalog_job(
        &self,
        id: &str,
        cancel: &CancellationToken,
        delay: Option<Duration>,
        work: Duration,
        reason: Option<&'static str>,
    ) -> Result<tokio::time::Instant, TransferError> {
        let mut inner = self.inner.lock().await;
        if cancel.is_cancelled() {
            return Err(TransferError::Cancelled);
        }
        let now = tokio::time::Instant::now();
        let wall = self.clock()();
        let retry = inner
            .catalog_retries
            .entry(id.to_owned())
            .or_insert_with(|| CatalogLinkRetry::new(now));
        let deadline = retry.defer(now, wall, delay, work).map_err(|error| {
            reason.map_or(error, |reason| {
                TransferError::Refused(
                    reason,
                    scryer_application::catalog_sources::refusal::describe(reason).into(),
                )
            })
        })?;
        let checkpoint = retry.checkpoint();
        let job = find_job_mut(&mut inner.document, id).map_err(|_| TransferError::Cancelled)?;
        if job.state != HttpJobState::Downloading {
            return Err(TransferError::Cancelled);
        }
        job.state = HttpJobState::Queued;
        job.catalog_retry = Some(checkpoint);
        if let Some(reason) = reason {
            job.error_reason = Some(reason.into());
            job.error = Some(scryer_application::catalog_sources::refusal::describe(reason).into());
            inner.catalog_rounds.remove(id);
        }
        Ok(deadline)
    }

    async fn finish_catalog_deferral(self: &Arc<Self>, id: &str, deadline: tokio::time::Instant) {
        let queued = {
            let mut inner = self.inner.lock().await;
            inner.running.remove(id);
            inner
                .document
                .jobs
                .iter()
                .find(|job| job.id == id)
                .map(|job| {
                    job.state == HttpJobState::Queued && inner.catalog_retries.contains_key(id)
                })
        };
        match queued {
            Some(true) => self.wake_after_retry(deadline),
            Some(false) => {}
            None => {
                // The deferral may have saved a snapshot taken before removal.
                self.persist_removed_job(id).await;
            }
        }
        self.revision.send_modify(|revision| *revision += 1);
        self.schedule().await;
    }

    async fn run_job(
        self: Arc<Self>,
        id: String,
        cancel: CancellationToken,
        live: Arc<LiveProgress>,
        admission: Result<Option<Arc<CatalogTransferPermit>>, TransferError>,
        retrying: bool,
    ) {
        if !retrying && let Err(error) = self.persist().await {
            warn!(client_id = self.client_id.as_str(), error = %error, "HTTP downloader could not record a started download");
        }
        let mut outcome = match admission {
            Ok(Some(permit)) => {
                let result = self.transfer_job(&id, &cancel, &live, Some(&permit)).await;
                if matches!(
                    result,
                    Err(TransferError::CatalogAccountRefused { .. }
                        | TransferError::CatalogFileAuthRefused)
                ) {
                    let mut inner = self.inner.lock().await;
                    if !cancel.is_cancelled() {
                        let round = inner.catalog_rounds.entry(id.clone()).or_default();
                        match &result {
                            Err(TransferError::CatalogAccountRefused {
                                reason,
                                wait,
                                retry_round,
                            }) => {
                                permit.refuse(reason, *wait, *retry_round, round);
                            }
                            Err(TransferError::CatalogFileAuthRefused) => {
                                permit.skip_refused_file(round);
                            }
                            _ => unreachable!("matched catalog refusals"),
                        }
                    }
                }
                result
            }
            Ok(None) => self.transfer_job(&id, &cancel, &live, None).await,
            Err(error) => Err(error),
        };
        if matches!(
            outcome,
            Err(TransferError::CatalogAccountChanged
                | TransferError::CatalogAccountRefused { .. }
                | TransferError::CatalogFileAuthRefused)
        ) {
            let mut inner = self.inner.lock().await;
            if !cancel.is_cancelled() {
                if let Ok(job) = find_job_mut(&mut inner.document, &id) {
                    job.state = HttpJobState::Queued;
                }
                inner.running.remove(&id);
                drop(inner);
                self.revision.send_modify(|revision| *revision += 1);
                self.schedule().await;
                return;
            }
            outcome = Err(TransferError::Cancelled);
        }
        let deferral = match &outcome {
            Err(TransferError::DeferCatalogLink { delay, work }) => Some((*delay, *work, None)),
            Err(TransferError::CatalogRoundRefused { reason, delay }) => {
                Some((Some(*delay), Duration::ZERO, Some(*reason)))
            }
            _ => None,
        };
        if let Some((delay, work, reason)) = deferral {
            let deferred = self
                .defer_catalog_job(&id, &cancel, delay, work, reason)
                .await;
            outcome = match deferred {
                Ok(deadline) => match self.persist().await {
                    Ok(()) => {
                        self.finish_catalog_deferral(&id, deadline).await;
                        return;
                    }
                    Err(_) => Err(TransferError::Refused(
                        scryer_application::http_release_refusal::LINK_UNAVAILABLE,
                        "the download retry could not be recorded".into(),
                    )),
                },
                Err(error) => Err(error),
            };
        }
        let (found, finished_link) = {
            let mut inner = self.inner.lock().await;
            inner.running.remove(&id);
            let (found, finished_link) =
                match inner.document.jobs.iter_mut().find(|job| job.id == id) {
                    None => (false, None),
                    Some(job) => {
                        match &outcome {
                            Err(_) if cancel.is_cancelled() && super::catalog_job(job) => {}
                            Ok(()) => {
                                job.state = HttpJobState::Completed;
                                job.error = None;
                                job.error_reason = None;
                                job.completed_at = Some(Utc::now());
                                info!(item_id = id.as_str(), "HTTP download completed");
                            }
                            // Paused, removed or shutting down: the control
                            // operation already recorded the job's state.
                            Err(
                                TransferError::Cancelled | TransferError::DeferCatalogLink { .. },
                            ) => {}
                            Err(error) => {
                                let message = error.message();
                                warn!(
                                    item_id = id.as_str(),
                                    error = message.as_str(),
                                    "HTTP download failed"
                                );
                                job.state = HttpJobState::Failed;
                                job.error = Some(message);
                                job.error_reason = error.reason().map(str::to_owned);
                            }
                        }
                        if job.state.is_terminal() {
                            // Never tried again; only the refusals stay, for the
                            // record.
                            job.media_fallbacks = Vec::new();
                            job.catalog_retry = None;
                        }
                        job.updated_at = Utc::now();
                        let link = if job.state.is_terminal() {
                            job.files.iter().find_map(|file| file.link_key.clone())
                        } else {
                            None
                        };
                        (true, link)
                    }
                };
            if !found || finished_link.is_some() {
                inner.catalog_retries.remove(&id);
                inner.catalog_rounds.remove(&id);
            }
            (found, finished_link)
        };
        if found && !self.shutdown.is_cancelled() {
            match self.persist().await {
                Ok(()) => {
                    if let Some(source) = self.link_source.get()
                        && let Some(link) = finished_link
                    {
                        let reason = outcome.as_ref().err().map(|error| {
                            error.reason().unwrap_or(
                                scryer_application::http_release_refusal::LINK_UNAVAILABLE,
                            )
                        });
                        if source.finish(&link, reason).await.is_err() {
                            warn!(
                                item_id = id.as_str(),
                                "HTTP downloader could not close the download link"
                            );
                        }
                    }
                }
                Err(error) => {
                    warn!(client_id = self.client_id.as_str(), error = %error, "HTTP downloader could not record a finished download");
                }
            }
        }
        // Removed while it ran: this worker wrote its last checkpoint, so
        // the progress file goes once the queue without the job is recorded.
        if !found {
            self.persist_removed_job(&id).await;
        }
        self.schedule().await;
    }

    async fn persist_removed_job(self: &Arc<Self>, id: &str) {
        match self.persist().await {
            Ok(()) => self.forget_progress(&[id.to_owned()]).await,
            Err(error) => {
                warn!(client_id = self.client_id.as_str(), error = %error, "HTTP downloader could not record a removed download");
            }
        }
    }

    async fn transfer_job(
        self: &Arc<Self>,
        id: &str,
        cancel: &CancellationToken,
        live: &Arc<LiveProgress>,
        catalog_permit: Option<&Arc<CatalogTransferPermit>>,
    ) -> Result<(), TransferError> {
        let timeouts = TransferTimeouts::load(self.settings.get().map(Arc::as_ref)).await;
        let (file_count, output_dir) = {
            let inner = self.inner.lock().await;
            let job = inner
                .document
                .jobs
                .iter()
                .find(|job| job.id == id)
                .ok_or(TransferError::Cancelled)?;
            (job.files.len(), job.output_dir.clone())
        };
        // A slow or hung filesystem must not hold every other caller of the
        // engine behind the lock.
        Disk::process()
            .create_dir(&output_dir, Parents::Create)
            .await
            .map_err(|error| {
                TransferError::Permanent(format!(
                    "could not create {}: {}",
                    output_dir.display(),
                    error.words()
                ))
            })?;
        let mut index = 0;
        while index < file_count {
            let (mut file, expected_duration_seconds, verify, subtitle_required) = {
                let inner = self.inner.lock().await;
                let job = inner
                    .document
                    .jobs
                    .iter()
                    .find(|job| job.id == id)
                    .ok_or(TransferError::Cancelled)?;
                (
                    job.files[index].clone(),
                    job.expected_duration_seconds,
                    job.verify.clone(),
                    job.subtitle_required,
                )
            };
            if file.complete || file.skipped_error.is_some() {
                index += 1;
                continue;
            }
            if cancel.is_cancelled() {
                return Err(TransferError::Cancelled);
            }
            if !self.is_enabled() {
                // Disabled between files: the finished ones stay finished
                // and the job waits in the queue for the client to return.
                self.requeue(id).await;
                return Err(TransferError::Cancelled);
            }
            live.file_index.store(index as u64, Ordering::Relaxed);
            live.current_file_bytes
                .store(file.bytes_done, Ordering::Relaxed);
            let probe = self.media_probe();
            let checkpoint = JobCheckpoint {
                engine: self,
                job_id: id,
                file_index: index,
                last_catalog_progress: std::sync::Mutex::new(None),
            };
            let egress = self.egress();
            #[cfg(feature = "test-support")]
            let egress = file
                .link_key
                .as_deref()
                .and_then(|key| self.link_source.get()?.fixture_egress(key))
                .unwrap_or(egress);
            let context = TransferContext {
                egress,
                checkpoint: &checkpoint,
                cancel,
                live_bytes: &live.current_file_bytes,
                limiter: Some(self.limiter.as_ref()),
                host_limiter: Some(&self.host_limiter),
                backoff_unit: self.backoff_unit(),
                timeouts,
                cadence: self.checkpoint_cadence(),
                clock: self.clock(),
                media_check: (file.role == HttpFileRole::Media).then(|| MediaCheck {
                    probe: probe.as_ref(),
                    expected_duration_seconds,
                    verify,
                }),
            };
            let transferred = match file.link_key.clone() {
                None => transfer_file(&context, &mut file).await,
                Some(key) => {
                    self.transfer_linked(&context, id, &key, &mut file, catalog_permit)
                        .await
                }
            };
            match transferred {
                Ok(()) => index += 1,
                Err(error @ (TransferError::Forbidden(_) | TransferError::Rejected(_)))
                    if file.role == HttpFileRole::Media =>
                {
                    // The same file slot is tried again with the next
                    // candidate, from zero bytes.
                    self.advance_media_candidate(id, index, &error).await?;
                    live.current_file_bytes.store(0, Ordering::Relaxed);
                }
                Err(
                    error @ (TransferError::Cancelled
                    | TransferError::DeferCatalogLink { .. }
                    | TransferError::CatalogAccountChanged
                    | TransferError::CatalogAccountRefused { .. }
                    | TransferError::CatalogFileAuthRefused),
                ) => {
                    return Err(error);
                }
                Err(error) if file.role == HttpFileRole::Subtitle => {
                    let language = file.language.as_deref().unwrap_or("unlabelled");
                    if subtitle_required {
                        let message = format!(
                            "the required {language} subtitle could not be downloaded: {}; the media file is on disk",
                            error.message()
                        );
                        return Err(match error.reason() {
                            Some(reason) => TransferError::Refused(reason, message),
                            None => TransferError::Permanent(message),
                        });
                    }
                    warn!(
                        item_id = id,
                        language,
                        error = error.message().as_str(),
                        "HTTP download skipping a subtitle it could not fetch"
                    );
                    self.skip_file(id, index, &error).await?;
                    index += 1;
                }
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    /// Fetch one file whose link the link source resolves: a link for the
    /// start or resume, and a new one each time the server refuses the link
    /// in use, a bounded number of times. The link lives only in this call.
    async fn transfer_linked(
        &self,
        context: &TransferContext<'_>,
        job_id: &str,
        key: &str,
        file: &mut HttpJobFile,
        catalog_permit: Option<&Arc<CatalogTransferPermit>>,
    ) -> Result<(), TransferError> {
        let Some(source) = self.link_source.get() else {
            return Err(TransferError::Refused(
                scryer_application::http_release_refusal::LINK_SOURCE_UNAVAILABLE,
                "this downloader cannot resolve the file's download link".into(),
            ));
        };
        let mut purpose = if file.bytes_done > 0 {
            LinkPurpose::Resume
        } else {
            LinkPurpose::Start
        };
        let mut refreshes = 0u32;
        let mut refreshed_file_auth = false;
        loop {
            let link = self
                .resolve_link(
                    source.as_ref(),
                    context.cancel,
                    job_id,
                    key,
                    purpose,
                    catalog_permit,
                )
                .await?;
            match transfer_file_from(context, file, Some(link.url()), catalog_permit.is_some())
                .await
            {
                Err(TransferError::CatalogFileAuthRefused) => {
                    if !refreshed_file_auth {
                        refreshed_file_auth = true;
                        purpose = LinkPurpose::Refused;
                        continue;
                    }
                    if !context.cancel.is_cancelled()
                        && let (Some(permit), Some(offer_key)) =
                            (catalog_permit, link.catalog_offer())
                    {
                        permit.file_refused(offer_key.clone());
                    }
                    return Err(TransferError::CatalogFileAuthRefused);
                }
                Ok(()) => {
                    if let Some(permit) = catalog_permit {
                        permit.succeeded();
                    }
                    return Ok(());
                }
                Err(error @ (TransferError::Forbidden(_) | TransferError::Rejected(_))) => {
                    drop(link);
                    refreshes += 1;
                    if refreshes > MAX_LINK_REFRESHES {
                        return Err(TransferError::Refused(
                            scryer_application::http_release_refusal::LINK_REFUSED,
                            format!(
                                "the server refused {} links in a row for this file; the last one: {}",
                                refreshes,
                                error.message()
                            ),
                        ));
                    }
                    info!(
                        item_id = job_id,
                        refreshes,
                        reason = error.message().as_str(),
                        "HTTP download asking for a new link after a refusal"
                    );
                    purpose = LinkPurpose::Refused;
                }
                other => return other,
            }
        }
    }

    /// Ask the link source for a link, waiting out each "not yet" answer up
    /// to a bound. Catalog cooldowns go back to the scheduler.
    async fn resolve_link(
        &self,
        source: &dyn LinkSource,
        cancel: &CancellationToken,
        job_id: &str,
        key: &str,
        purpose: LinkPurpose,
        catalog_permit: Option<&Arc<CatalogTransferPermit>>,
    ) -> Result<ResolvedLink, TransferError> {
        let request = LinkRequest {
            job_id,
            key,
            purpose,
            catalog_permit,
        };
        let catalog =
            scryer_application::catalog_sources::offer_downloads::parse_offer_download_link_key(
                key,
            )
            .is_some();
        let clock = self.clock();
        let mut waits = 0u32;
        loop {
            let started = tokio::time::Instant::now();
            let remaining = if catalog {
                let mut inner = self.inner.lock().await;
                if cancel.is_cancelled() {
                    return Err(TransferError::Cancelled);
                }
                let retry = inner
                    .catalog_retries
                    .entry(job_id.to_owned())
                    .or_insert_with(|| CatalogLinkRetry::new(started));
                retry.charge_cooldown(started);
                retry.lookup_started = Some(started);
                MAX_CATALOG_RETRY_TIME.saturating_sub(retry.spent)
            } else {
                Duration::MAX
            };
            if remaining.is_zero() {
                return Err(catalog_retry_exhausted());
            }
            let outcome = tokio::select! {
                () = cancel.cancelled() => return Err(TransferError::Cancelled),
                outcome = async {
                    if catalog {
                        tokio::time::timeout(remaining, source.resolve(&request)).await
                            .map_err(|_| catalog_retry_exhausted())
                    } else {
                        Ok(source.resolve(&request).await)
                    }
                } => outcome?,
            };
            if catalog {
                let mut inner = self.inner.lock().await;
                if cancel.is_cancelled() {
                    return Err(TransferError::Cancelled);
                }
                if let Some(retry) = inner.catalog_retries.get_mut(job_id) {
                    let now = tokio::time::Instant::now();
                    if matches!(
                        &outcome,
                        LinkOutcome::RetryAfter {
                            reason: Some(
                                scryer_application::catalog_sources::refusal::NO_ELIGIBLE_ACCOUNT
                            ),
                            ..
                        }
                    ) {
                        // Operator renewal suspends the provider retry budget.
                        // Admission handles further account checks while queued.
                        *retry = CatalogLinkRetry::new(now);
                    } else {
                        retry.charge_lookup(now);
                    }
                }
            }
            match outcome {
                LinkOutcome::Ready(link) => return Ok(link),
                LinkOutcome::AccountRefused {
                    reason,
                    wait,
                    retry_round,
                } => {
                    return Err(TransferError::CatalogAccountRefused {
                        reason,
                        wait,
                        retry_round,
                    });
                }
                LinkOutcome::AccountChanged => return Err(TransferError::CatalogAccountChanged),
                LinkOutcome::Refused { reason, message } => {
                    return Err(TransferError::Refused(reason, message));
                }
                LinkOutcome::RetryAfter { wait, message, .. } => {
                    if catalog {
                        return Err(TransferError::DeferCatalogLink {
                            delay: wait,
                            work: Duration::ZERO,
                        });
                    }
                    waits += 1;
                    let wait = link_wait(wait, waits);
                    if waits > MAX_LINK_WAITS {
                        return Err(TransferError::Refused(
                            scryer_application::http_release_refusal::LINK_UNAVAILABLE,
                            format!("no download link after {MAX_LINK_WAITS} waits: {message}"),
                        ));
                    }
                    let live = self
                        .inner
                        .lock()
                        .await
                        .running
                        .get(job_id)
                        .map(|running| Arc::clone(&running.live));
                    if let Some(live) = &live {
                        let until = clock().timestamp().saturating_add(wait.as_secs() as i64);
                        live.retry_at.store(until, Ordering::Relaxed);
                        self.revision.send_modify(|revision| *revision += 1);
                    }
                    warn!(
                        item_id = job_id,
                        retry_in_secs = wait.as_secs(),
                        waits,
                        reason = message.as_str(),
                        "HTTP download waiting for a download link"
                    );
                    #[cfg(test)]
                    self.link_waits
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .push(wait);
                    let cancelled = tokio::select! {
                        () = cancel.cancelled() => true,
                        () = tokio::time::sleep(wait) => false,
                    };
                    if let Some(live) = &live {
                        live.retry_at.store(0, Ordering::Relaxed);
                        self.revision.send_modify(|revision| *revision += 1);
                    }
                    if cancelled {
                        return Err(TransferError::Cancelled);
                    }
                }
            }
        }
    }

    /// Put a job that stopped early back in the queue, unless a control
    /// operation already moved it elsewhere.
    async fn requeue(self: &Arc<Self>, id: &str) {
        let mut inner = self.inner.lock().await;
        if let Some(job) = inner.document.jobs.iter_mut().find(|job| job.id == id)
            && job.state == HttpJobState::Downloading
        {
            job.state = HttpJobState::Queued;
            job.updated_at = Utc::now();
            info!(
                item_id = id,
                "HTTP download waiting while its client is disabled"
            );
        }
    }

    /// Record that an optional file was given up on, so it is neither tried
    /// again nor reported as delivered.
    async fn skip_file(
        self: &Arc<Self>,
        id: &str,
        index: usize,
        error: &TransferError,
    ) -> Result<(), TransferError> {
        {
            let mut inner = self.inner.lock().await;
            let job = inner
                .document
                .jobs
                .iter_mut()
                .find(|job| job.id == id)
                .ok_or(TransferError::Cancelled)?;
            job.files[index].skipped_error = Some(error.message());
            job.files[index].skipped_reason = error.reason().map(str::to_owned);
            job.progress_revision = job.progress_revision.saturating_add(1);
            job.updated_at = Utc::now();
            if super::catalog_job(job) {
                job.catalog_retry = None;
                inner.catalog_retries.remove(id);
            }
        }
        self.persist()
            .await
            .map_err(|error| TransferError::Permanent(error.to_string()))
    }

    /// Give up on the active media resource and switch the job to its next
    /// fallback, or fail it when none is left. The new candidate writes a
    /// fresh attempt file; whatever the earlier one wrote stays on disk.
    async fn advance_media_candidate(
        self: &Arc<Self>,
        id: &str,
        index: usize,
        error: &TransferError,
    ) -> Result<(), TransferError> {
        let outcome = {
            let mut inner = self.inner.lock().await;
            let job = inner
                .document
                .jobs
                .iter_mut()
                .find(|job| job.id == id)
                .ok_or(TransferError::Cancelled)?;
            job.refused_variants.push(RefusedVariant {
                forbidden: matches!(error, TransferError::Forbidden(_)),
                error: error.message(),
            });
            job.updated_at = Utc::now();
            let next = usize::try_from(job.candidate_index)
                .ok()
                .and_then(|position| job.media_fallbacks.get(position))
                .cloned();
            match next {
                Some(resource) => {
                    job.candidate_index = job.candidate_index.saturating_add(1);
                    let final_path =
                        media_final_path(&job.output_dir, &job.output_basename, &resource);
                    let candidate = job.candidate_index;
                    let slot = &mut job.files[index];
                    let attempt = slot.attempt.saturating_add(1);
                    *slot = HttpJobFile {
                        role: HttpFileRole::Media,
                        resource,
                        final_path,
                        partial_path: None,

                        catalog_partial_identity: None,
                        catalog_progress: None,
                        publication: None,
                        attempt,
                        bytes_done: 0,
                        total_bytes: None,
                        validator: None,
                        complete: false,
                        language: slot.language.clone(),
                        forbidden_answers: 0,
                        skipped_error: None,
                        skipped_reason: None,
                        link_key: None,
                    };
                    job.catalog_retry = None;
                    inner.catalog_retries.remove(id);
                    info!(
                        item_id = id,
                        candidate,
                        reason = error.message().as_str(),
                        "HTTP download moving to the next media variant"
                    );
                    Ok(())
                }
                None => Err(TransferError::Permanent(job.exhausted_message())),
            }
        };
        self.persist()
            .await
            .map_err(|error| TransferError::Permanent(error.to_string()))?;
        outcome
    }

    /// Record one file's durable progress: in the job's progress file while
    /// the file transfers, in the document once the file is finished.
    async fn record_file(
        self: &Arc<Self>,
        job_id: &str,
        index: usize,
        file: &HttpJobFile,
        synced: bool,
    ) -> AppResult<bool> {
        let (progress, renewed) = {
            let mut inner = self.inner.lock().await;
            let Some(job) = inner.document.jobs.iter_mut().find(|job| job.id == job_id) else {
                // Removed while it ran; nothing left to record against.
                return Ok(false);
            };
            let Some(slot) = job.files.get_mut(index) else {
                return Ok(false);
            };
            let finishes = file.complete && !slot.complete;
            // The progress file carries bytes only; a new final name goes
            // into the document.
            let renamed = slot.final_path != file.final_path
                || slot.partial_path != file.partial_path
                || slot.catalog_partial_identity != file.catalog_partial_identity
                || slot.publication != file.publication;
            let catalog = file.link_key.as_deref()
                .and_then(scryer_application::catalog_sources::offer_downloads::parse_offer_download_link_key)
                .is_some();
            let mut catalog_progress = slot.catalog_progress;
            let mut renewed = false;
            if catalog {
                let point = catalog_progress
                    .get_or_insert_with(|| CatalogProgress::from_existing(slot.bytes_done));
                renewed = (synced && point.record(file.bytes_done, CHECKPOINT_BYTES)) || finishes;
            }
            *slot = file.clone();
            slot.catalog_progress = catalog_progress;
            job.progress_revision = job.progress_revision.saturating_add(1);
            job.updated_at = Utc::now();
            // Persist the new high-water mark with a cleared durable budget.
            // Otherwise the progress file already carries the mark.
            let cleared_budget = renewed && job.catalog_retry.take().is_some();
            let progress =
                (!finishes && !renamed && !cleared_budget).then(|| HttpJobProgress::of(job));
            if renewed {
                inner.catalog_retries.remove(job_id);
            }
            (progress, renewed)
        };
        // A successor loads the queue only after every worker here has
        // stopped, so a final checkpoint during shutdown still belongs here.
        match progress {
            Some(progress) => {
                self.store.save_progress(job_id, &progress).await?;
                #[cfg(test)]
                self.progress_writes.fetch_add(1, Ordering::Relaxed);
                self.revision.send_modify(|revision| *revision += 1);
            }
            None => self.persist().await?,
        }
        Ok(renewed)
    }

    /// Record a `403 Forbidden` answer against the file and the job.
    async fn record_forbidden(
        self: &Arc<Self>,
        job_id: &str,
        index: usize,
        file: &HttpJobFile,
    ) -> AppResult<()> {
        {
            let mut inner = self.inner.lock().await;
            let Some(job) = inner.document.jobs.iter_mut().find(|job| job.id == job_id) else {
                return Ok(());
            };
            if let Some(slot) = job.files.get_mut(index) {
                let catalog_progress = slot.catalog_progress;
                *slot = file.clone();
                slot.catalog_progress = catalog_progress;
            }
            job.forbidden_requests = job.forbidden_requests.saturating_add(1);
            job.updated_at = Utc::now();
        }
        self.persist().await
    }

    /// Prove the download directory can hold this client's queue.
    pub(crate) async fn check_writable(&self) -> AppResult<()> {
        // The queue's writer lock: a first document written here must not
        // race a persist, and both stage under the same sibling name.
        let _writer = self.save_lock.lock().await;
        self.store.initialize().await
    }
}

struct JobCheckpoint<'a> {
    engine: &'a Arc<HttpEngine>,
    job_id: &'a str,
    file_index: usize,
    last_catalog_progress: std::sync::Mutex<Option<tokio::time::Instant>>,
}

#[async_trait]
impl Checkpoint for JobCheckpoint<'_> {
    async fn record(&self, file: &HttpJobFile) -> AppResult<()> {
        self.engine
            .record_file(self.job_id, self.file_index, file, false)
            .await
            .map(|_| ())
    }

    async fn record_written(&self, file: &HttpJobFile) -> AppResult<()> {
        if self
            .engine
            .record_file(self.job_id, self.file_index, file, true)
            .await?
        {
            *self
                .last_catalog_progress
                .lock()
                .unwrap_or_else(|error| error.into_inner()) = Some(tokio::time::Instant::now());
        }
        Ok(())
    }

    fn retry_work_since(&self, started: tokio::time::Instant) -> Duration {
        let last_progress = *self
            .last_catalog_progress
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        last_progress
            .map_or(started, |progress| started.max(progress))
            .elapsed()
    }

    async fn record_forbidden(&self, file: &HttpJobFile) -> AppResult<()> {
        self.engine
            .record_forbidden(self.job_id, self.file_index, file)
            .await
    }
}

/// A queue listing's view of a running job.
#[derive(Clone, Copy, Debug)]
pub(crate) struct LiveSnapshot {
    pub bytes_done: u64,
    pub bytes_per_second: Option<f64>,
    pub retry_at: i64,
}

impl LiveSnapshot {
    fn of(job: &HttpJob, live: &LiveProgress) -> Self {
        let index = live.file_index.load(Ordering::Relaxed) as usize;
        let finished: u64 = job
            .files
            .iter()
            .take(index)
            .map(|file| file.total_bytes.unwrap_or(file.bytes_done))
            .sum();
        let current = live.current_file_bytes.load(Ordering::Relaxed);
        let bytes_done = finished.saturating_add(current).max(job.durable_bytes());
        let elapsed = live.started_at.elapsed().as_secs_f64();
        let moved = bytes_done.saturating_sub(live.started_bytes.load(Ordering::Relaxed));
        let bytes_per_second = (elapsed >= 1.0 && moved > 0).then(|| moved as f64 / elapsed);
        Self {
            bytes_done,
            bytes_per_second,
            retry_at: live.retry_at.load(Ordering::Relaxed),
        }
    }
}

fn link_wait(wait: Option<Duration>, waits: u32) -> Duration {
    wait.unwrap_or_else(|| Duration::from_secs(5 << waits.saturating_sub(1).min(7)))
        .min(MAX_LINK_WAIT)
}

fn live_of(inner: &EngineInner, job: &HttpJob) -> Option<LiveSnapshot> {
    inner
        .running
        .get(&job.id)
        .map(|running| LiveSnapshot::of(job, &running.live))
        .or_else(|| {
            let retry = inner.catalog_retries.get(&job.id)?;
            (job.state == HttpJobState::Queued && retry.retry_at.is_some()).then(|| LiveSnapshot {
                bytes_done: job.durable_bytes(),
                bytes_per_second: None,
                retry_at: retry.retry_at.map_or(0, |time| time.timestamp()),
            })
        })
}

fn find_job_mut<'a>(document: &'a mut HttpQueueDocument, id: &str) -> AppResult<&'a mut HttpJob> {
    document
        .jobs
        .iter_mut()
        .find(|job| job.id == id)
        .ok_or_else(|| {
            AppError::not_found_reason(
                crate::error_reasons::ACQUISITION_HTTP_DOWNLOAD_NOT_FOUND,
                format!("the HTTP downloader has no download {id}"),
            )
        })
}

/// Keep the newest finished jobs within the retention bound and return the
/// ids dropped. Dropping a job from the document leaves its files untouched.
fn prune_finished(document: &mut HttpQueueDocument, retained: usize) -> Vec<String> {
    let finished = document
        .jobs
        .iter()
        .filter(|job| job.state.is_terminal())
        .count();
    if finished <= retained {
        return Vec::new();
    }
    let excess = finished - retained;
    let mut by_age: Vec<(chrono::DateTime<Utc>, String)> = document
        .jobs
        .iter()
        .filter(|job| job.state.is_terminal())
        .map(|job| (job.updated_at, job.id.clone()))
        .collect();
    by_age.sort();
    let drop: std::collections::HashSet<String> =
        by_age.into_iter().take(excess).map(|(_, id)| id).collect();
    document.jobs.retain(|job| !drop.contains(&job.id));
    drop.into_iter().collect()
}

fn bytes_per_second(kbps: Option<u64>) -> u64 {
    kbps.filter(|kbps| *kbps > 0)
        .map_or_default(|kbps| kbps.saturating_mul(1024))
}

pub(crate) fn state_label(state: HttpJobState) -> &'static str {
    match state {
        HttpJobState::Queued => "queued",
        HttpJobState::Downloading => "downloading",
        HttpJobState::Paused => "paused",
        HttpJobState::Completed => "completed",
        HttpJobState::Failed => "failed",
    }
}

#[cfg(test)]
mod catalog_retry_tests {
    use super::*;

    use scryer_application::catalog_sources::offer_downloads::offer_download_link_key;
    use scryer_domain::download_identity::DownloadId;

    async fn catalog_fixture_engine(dir: &std::path::Path, clock: Clock) -> Arc<HttpEngine> {
        let engine = HttpEngine::new(
            "catalog-progress-fixture".into(),
            dir.to_path_buf(),
            HttpEngineLimits {
                max_concurrent_downloads: 1,
                max_connections_per_host: 1,
                bandwidth_limit_kbps: None,
            },
            Egress::Direct,
            "direct".into(),
            None,
        );
        engine.set_clock(clock);
        engine.set_enabled(false);
        engine.ensure_started().await.unwrap();
        engine
    }

    fn fixture_clock() -> Clock {
        let wall = Utc::now();
        let started = tokio::time::Instant::now();
        Arc::new(move || wall + chrono::Duration::from_std(started.elapsed()).unwrap())
    }

    async fn add_catalog_fixture(engine: &Arc<HttpEngine>) -> (String, HttpJobFile) {
        let offer = DownloadId::new();
        let id = offer.as_str();
        let mut job = super::super::tests::seeded_job(&engine.download_dir, "", 0);
        job.id = id.clone();
        job.download_id = Some(offer.to_wire());
        job.files[0].link_key = Some(offer_download_link_key(offer));
        job.files[0].resource.range_support = scryer_plugin_sdk::HttpRangeSupport::KnownNo;
        job.files[0].total_bytes = None;
        let file = job.files[0].clone();
        engine.add_job(job).await.unwrap();
        (id, file)
    }

    fn fixture_live() -> LiveProgress {
        LiveProgress {
            file_index: AtomicU64::new(0),
            current_file_bytes: Arc::new(AtomicU64::new(0)),
            started_at: Instant::now(),
            started_bytes: AtomicU64::new(0),
            retry_at: std::sync::atomic::AtomicI64::new(0),
        }
    }

    #[tokio::test]
    async fn parked_downloads_leave_admission_room_for_other_sources() {
        let dir = tempfile::tempdir().unwrap();
        let engine = catalog_fixture_engine(dir.path(), fixture_clock()).await;
        let mut inner = engine.inner.lock().await;
        let mut job = super::super::tests::seeded_job(dir.path(), "", 0);
        job.catalog_source_id = Some("source-without-accounts".into());
        let mut admissions = engine.catalog_admissions();
        for index in 0..engine.queue_limits.active {
            let mut parked_job = job.clone();
            parked_job.id = format!("parked-{index}");
            parked_job.download_id = None;
            inner.document.jobs.push(parked_job.clone());
            admissions.insert(
                parked_job.id,
                CatalogAdmission::Waiting {
                    cancel: CancellationToken::new(),
                    parked: Arc::new(AtomicBool::new(true)),
                },
            );
        }
        drop(admissions);
        let refused = engine.check_admission(&inner, &job).unwrap_err();
        assert_eq!(refused.validation_reason(), None, "{refused}");
        job.catalog_source_id = Some("source-with-a-free-account".into());
        assert!(engine.check_admission(&inner, &job).is_ok());
    }

    async fn fixture_deferral(
        checkpoint: &JobCheckpoint<'_>,
        request_started: tokio::time::Instant,
    ) -> Result<(), TransferError> {
        let engine = checkpoint.engine;
        let id = checkpoint.job_id;
        find_job_mut(&mut engine.inner.lock().await.document, id)
            .unwrap()
            .state = HttpJobState::Downloading;
        let deadline = engine
            .defer_catalog_job(
                id,
                &CancellationToken::new(),
                Some(Duration::from_secs(5)),
                checkpoint.retry_work_since(request_started),
                None,
            )
            .await?;
        engine.persist().await.unwrap();
        tokio::time::advance(deadline.saturating_duration_since(tokio::time::Instant::now())).await;
        Ok(())
    }

    #[tokio::test]
    async fn healthy_catalog_checkpoints_write_only_progress() {
        tokio::time::timeout(Duration::from_secs(30), async {
            let dir = tempfile::tempdir().unwrap();
            let engine = catalog_fixture_engine(dir.path(), fixture_clock()).await;
            let (id, mut file) = add_catalog_fixture(&engine).await;
            let documents = engine.document_writes();
            let progress = engine.progress_writes();
            for checkpoint in 1..=3 {
                file.bytes_done = checkpoint * CHECKPOINT_BYTES;
                assert!(engine.record_file(&id, 0, &file, true).await.unwrap());
            }
            assert_eq!(engine.document_writes(), documents);
            assert_eq!(engine.progress_writes(), progress + 3);
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn catalog_first_advance_clears_the_persisted_retry_budget() {
        tokio::time::timeout(Duration::from_secs(30), async {
            let dir = tempfile::tempdir().unwrap();
            let engine = catalog_fixture_engine(dir.path(), fixture_clock()).await;
            let (id, mut file) = add_catalog_fixture(&engine).await;
            engine
                .defer_catalog_job(&id, &CancellationToken::new(), None, Duration::ZERO, None)
                .await
                .unwrap();
            engine.persist().await.unwrap();
            let documents = engine.document_writes();
            let progress = engine.progress_writes();
            file.bytes_done = CHECKPOINT_BYTES;
            assert!(engine.record_file(&id, 0, &file, true).await.unwrap());
            assert!(
                engine.store.load().await.unwrap().jobs[0]
                    .catalog_retry
                    .is_none()
            );
            file.bytes_done += CHECKPOINT_BYTES;
            assert!(engine.record_file(&id, 0, &file, true).await.unwrap());
            assert_eq!(engine.document_writes(), documents + 1);
            assert_eq!(engine.progress_writes(), progress + 1);
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn removed_catalog_deferral_forgets_only_its_progress_without_a_wake() {
        tokio::time::timeout(Duration::from_secs(30), async {
            let dir = tempfile::tempdir().unwrap();
            let engine = catalog_fixture_engine(dir.path(), fixture_clock()).await;
            let (id, file) = add_catalog_fixture(&engine).await;
            engine.record_file(&id, 0, &file, false).await.unwrap();
            let progress = engine.store.progress_path(&id);
            assert!(progress.is_file());
            let neighbor = progress.with_file_name("neighbor.json");
            tokio::fs::write(&neighbor, b"fixture").await.unwrap();
            let cancel = CancellationToken::new();
            engine.inner.lock().await.running.insert(
                id.clone(),
                RunningJob {
                    cancel: cancel.clone(),
                    live: Arc::new(fixture_live()),
                    admission_host: None,
                },
            );
            let deadline = engine
                .defer_catalog_job(&id, &cancel, Some(MAX_LINK_WAIT), Duration::ZERO, None)
                .await
                .unwrap();
            engine.remove(&id, false).await.unwrap();
            assert!(progress.is_file());
            engine.finish_catalog_deferral(&id, deadline).await;
            assert!(!progress.exists());
            assert_eq!(tokio::fs::read(&neighbor).await.unwrap(), b"fixture");
            assert!(engine.tasks.is_empty());
        })
        .await
        .unwrap();
    }

    struct LinkAnswers(AtomicU64);

    #[async_trait]
    impl LinkSource for LinkAnswers {
        async fn resolve(&self, request: &LinkRequest<'_>) -> LinkOutcome {
            match self.0.fetch_add(1, Ordering::Relaxed) {
                1 => LinkOutcome::Ready(ResolvedLink::new(
                    reqwest::Url::parse("https://fixture.invalid/video").unwrap(),
                )),
                call => {
                    if call == 2 {
                        assert_eq!(request.purpose, LinkPurpose::Refused);
                    }
                    LinkOutcome::RetryAfter {
                        wait: None,
                        message: "fixture offline".into(),
                        reason: None,
                    }
                }
            }
        }
    }

    async fn recover_catalog_admission_on_ordinary_persist(after_rename: bool) {
        tokio::time::timeout(Duration::from_secs(30), async {
            let dir = tempfile::tempdir().unwrap();
            let engine = catalog_fixture_engine(dir.path(), fixture_clock()).await;
            let mut ordinary = super::super::tests::seeded_job(dir.path(), "", 0);
            ordinary.state = HttpJobState::Paused;
            let ordinary_id = ordinary.id.clone();
            let mut ordinary_file = ordinary.files[0].clone();
            engine.add_job(ordinary).await.unwrap();
            let offer = DownloadId::new();
            let mut job = super::super::tests::seeded_job(dir.path(), "", 0);
            job.id = offer.as_str();
            job.download_id = Some(offer.to_wire());
            job.files[0].link_key = Some(offer_download_link_key(offer));
            job.state = HttpJobState::Queued;
            let id = job.id.clone();
            let fault = if after_rename {
                &engine.store.fail_after_rename
            } else {
                &engine.store.fail_before_rename
            };
            fault.store(true, Ordering::Relaxed);
            engine
                .store
                .fail_next_queue_read
                .store(true, Ordering::Relaxed);
            assert!(engine.add_job(job).await.is_err());
            assert!(engine.job(&id).await.unwrap().is_none());

            let mut revisions = engine.subscribe();
            engine.set_enabled(true);
            ordinary_file.final_path.set_extension("mkv");
            engine
                .record_file(&ordinary_id, 0, &ordinary_file, false)
                .await
                .unwrap();
            assert!(engine.job(&ordinary_id).await.unwrap().is_some());
            assert_eq!(engine.job(&id).await.unwrap().is_some(), after_rename);
            let stored = engine.store.load().await.unwrap();
            assert!(stored.jobs.iter().any(|job| {
                job.id == ordinary_id && job.files[0].final_path == ordinary_file.final_path
            }));
            assert_eq!(stored.jobs.iter().any(|job| job.id == id), after_rename);

            if after_rename {
                loop {
                    if engine.job(&id).await.unwrap().unwrap().state.is_terminal() {
                        break;
                    }
                    revisions.changed().await.unwrap();
                }
            }
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn ordinary_persist_recovers_catalog_job_after_rename_and_failed_read() {
        recover_catalog_admission_on_ordinary_persist(true).await;
    }

    #[tokio::test]
    async fn ordinary_persist_discards_catalog_job_before_rename_and_failed_read() {
        recover_catalog_admission_on_ordinary_persist(false).await;
    }

    #[tokio::test]
    async fn catalog_admission_failure_before_rename_leaves_both_queues_unchanged() {
        tokio::time::timeout(Duration::from_secs(30), async {
            let dir = tempfile::tempdir().unwrap();
            let engine = catalog_fixture_engine(dir.path(), fixture_clock()).await;
            engine.persist().await.unwrap();
            let mut job = super::super::tests::seeded_job(dir.path(), "", 0);
            let offer = DownloadId::new();
            job.files[0].link_key = Some(offer_download_link_key(offer));
            let id = job.id.clone();
            engine
                .store
                .fail_before_rename
                .store(true, Ordering::Relaxed);
            assert!(engine.add_job(job).await.is_err());
            assert!(engine.job(&id).await.unwrap().is_none());
            assert!(engine.catalog_jobs().await.unwrap().unwrap().is_empty());
            assert!(engine.store.load().await.unwrap().jobs.is_empty());
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn catalog_job_survives_directory_sync_failure_and_is_scheduled() {
        tokio::time::timeout(Duration::from_secs(30), async {
            let dir = tempfile::tempdir().unwrap();
            let engine = catalog_fixture_engine(dir.path(), fixture_clock()).await;
            engine
                .store
                .fail_after_rename
                .store(true, Ordering::Relaxed);
            let (id, _) = add_catalog_fixture(&engine).await;
            // Use the real scheduling path, including the first worker persist.
            find_job_mut(&mut engine.inner.lock().await.document, &id)
                .unwrap()
                .state = HttpJobState::Queued;
            engine.set_enabled(true);
            let mut revisions = engine.subscribe();
            loop {
                if engine.job(&id).await.unwrap().unwrap().state.is_terminal() {
                    break;
                }
                revisions.changed().await.unwrap();
            }
            let mut other = super::super::tests::seeded_job(dir.path(), "", 0);
            other.state = HttpJobState::Paused;
            engine.add_job(other).await.unwrap();
            assert!(
                engine
                    .store
                    .load()
                    .await
                    .unwrap()
                    .jobs
                    .iter()
                    .any(|job| job.id == id)
            );
        })
        .await
        .unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn no_eligible_account_restarts_the_catalog_retry_budget() {
        use scryer_application::catalog_sources::refusal::NO_ELIGIBLE_ACCOUNT;

        struct NoEligibleAccount;

        #[async_trait]
        impl LinkSource for NoEligibleAccount {
            async fn resolve(&self, _: &LinkRequest<'_>) -> LinkOutcome {
                LinkOutcome::RetryAfter {
                    wait: Some(Duration::from_secs(30)),
                    message: "fixture account expired".into(),
                    reason: Some(NO_ELIGIBLE_ACCOUNT),
                }
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let engine = catalog_fixture_engine(dir.path(), fixture_clock()).await;
        let (id, file) = add_catalog_fixture(&engine).await;
        let key = file.link_key.unwrap();
        let cancel = CancellationToken::new();

        tokio::time::timeout(Duration::from_mins(1), async {
            {
                let mut inner = engine.inner.lock().await;
                let mut retry = CatalogLinkRetry::new(tokio::time::Instant::now());
                retry.spent = MAX_CATALOG_RETRY_TIME - Duration::from_secs(1);
                retry.waits = MAX_CATALOG_RETRY_WAITS;
                inner.catalog_retries.insert(id.clone(), retry);
                find_job_mut(&mut inner.document, &id).unwrap().state = HttpJobState::Downloading;
            }

            let result = engine
                .resolve_link(
                    &NoEligibleAccount,
                    &cancel,
                    &id,
                    &key,
                    LinkPurpose::Start,
                    None,
                )
                .await;
            let Err(TransferError::DeferCatalogLink { delay, work }) = result else {
                panic!("expected the catalog download to defer for account renewal");
            };
            assert_eq!(delay, Some(Duration::from_secs(30)));
            let deadline = engine
                .defer_catalog_job(&id, &cancel, delay, work, None)
                .await
                .unwrap();
            {
                let inner = engine.inner.lock().await;
                let retry = inner.catalog_retries[&id].checkpoint();
                assert_eq!(retry.spent, Duration::ZERO);
                assert_eq!(retry.waits, 1);
                assert_eq!(retry.cooldown, Duration::from_secs(30));
            }

            tokio::time::advance(deadline - tokio::time::Instant::now()).await;
            let renewed = LinkAnswers(AtomicU64::new(1));
            assert!(
                engine
                    .resolve_link(&renewed, &cancel, &id, &key, LinkPurpose::Start, None)
                    .await
                    .is_ok()
            );
        })
        .await
        .unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn catalog_link_refresh_after_long_transfer_gets_a_fresh_retry_budget() {
        let dir = tempfile::tempdir().unwrap();
        let engine = catalog_fixture_engine(dir.path(), fixture_clock()).await;
        let (id, mut file) = add_catalog_fixture(&engine).await;
        let key = file.link_key.clone().unwrap();
        let source = LinkAnswers(AtomicU64::new(0));
        let cancel = CancellationToken::new();
        let resolve = |purpose| engine.resolve_link(&source, &cancel, &id, &key, purpose, None);
        let checkpoint = JobCheckpoint {
            engine: &engine,
            job_id: &id,
            file_index: 0,
            last_catalog_progress: std::sync::Mutex::new(None),
        };
        assert!(matches!(
            resolve(LinkPurpose::Start).await,
            Err(TransferError::DeferCatalogLink { .. })
        ));
        fixture_deferral(&checkpoint, tokio::time::Instant::now())
            .await
            .unwrap();
        assert!(resolve(LinkPurpose::Start).await.is_ok());
        assert!(engine.inner.lock().await.catalog_retries.contains_key(&id));

        checkpoint.record(&file).await.unwrap();
        assert!(engine.inner.lock().await.catalog_retries.contains_key(&id));

        let request_started = tokio::time::Instant::now();
        tokio::time::advance(Duration::from_hours(3)).await;
        file.bytes_done = CHECKPOINT_BYTES;
        checkpoint.record_written(&file).await.unwrap();
        assert!(!engine.inner.lock().await.catalog_retries.contains_key(&id));
        assert!(
            engine.store.load().await.unwrap().jobs[0]
                .catalog_retry
                .is_none()
        );
        assert!(matches!(
            resolve(LinkPurpose::Refused).await,
            Err(TransferError::DeferCatalogLink { .. })
        ));
        fixture_deferral(&checkpoint, request_started)
            .await
            .unwrap();
        let retry = engine
            .job(&id)
            .await
            .unwrap()
            .unwrap()
            .catalog_retry
            .unwrap();
        assert_eq!(retry.waits, 1);
        assert_eq!(retry.cooldown, Duration::from_secs(5));
    }

    #[tokio::test(start_paused = true)]
    async fn more_than_twenty_catalog_interruptions_with_new_durable_bytes_can_retry() {
        let dir = tempfile::tempdir().unwrap();
        let engine = catalog_fixture_engine(dir.path(), fixture_clock()).await;
        let (id, mut file) = add_catalog_fixture(&engine).await;
        let checkpoint = JobCheckpoint {
            engine: &engine,
            job_id: &id,
            file_index: 0,
            last_catalog_progress: std::sync::Mutex::new(None),
        };
        for attempt in 1..=MAX_CATALOG_RETRY_WAITS + 1 {
            let request_started = tokio::time::Instant::now();
            tokio::time::advance(Duration::from_mins(10)).await;
            file.bytes_done = u64::from(attempt) * CHECKPOINT_BYTES;
            checkpoint.record_written(&file).await.unwrap();
            fixture_deferral(&checkpoint, request_started)
                .await
                .unwrap();
        }
        let job = engine.store.load().await.unwrap().jobs.remove(0);
        assert_eq!(job.catalog_retry.unwrap().waits, 1);
        assert_eq!(
            job.files[0].catalog_progress.unwrap().high_water,
            file.bytes_done
        );
    }

    async fn catalog_repeated_offset(restart: bool) {
        let dir = tempfile::tempdir().unwrap();
        let clock = fixture_clock();
        let mut engine = catalog_fixture_engine(dir.path(), clock.clone()).await;
        let (id, mut file) = add_catalog_fixture(&engine).await;
        for attempt in 0..=MAX_CATALOG_RETRY_WAITS {
            if restart && attempt == MAX_CATALOG_RETRY_WAITS / 2 {
                engine.begin_shutdown();
                engine.workers().wait().await;
                engine = catalog_fixture_engine(dir.path(), clock.clone()).await;
                let job = engine.job(&id).await.unwrap().unwrap();
                assert_eq!(job.catalog_retry.unwrap().waits, attempt);
                file = job.files[0].clone();
                assert_eq!(file.catalog_progress.unwrap().high_water, CHECKPOINT_BYTES);
            }
            let checkpoint = JobCheckpoint {
                engine: &engine,
                job_id: &id,
                file_index: 0,
                last_catalog_progress: std::sync::Mutex::new(None),
            };
            assert_eq!(
                super::super::transfer::resume_range(&file, file.bytes_done),
                super::super::transfer::RangeRequest::Whole
            );
            super::super::transfer::start_new_attempt(&mut file);
            checkpoint.record(&file).await.unwrap();
            let request_started = tokio::time::Instant::now();
            tokio::time::advance(Duration::from_secs(1)).await;
            file.bytes_done = CHECKPOINT_BYTES;
            checkpoint.record_written(&file).await.unwrap();
            let outcome = fixture_deferral(&checkpoint, request_started).await;
            if attempt == MAX_CATALOG_RETRY_WAITS {
                assert_eq!(
                    outcome.unwrap_err().reason(),
                    Some(scryer_application::http_release_refusal::LINK_UNAVAILABLE)
                );
            } else {
                outcome.unwrap();
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn catalog_without_range_cannot_renew_at_the_same_offset() {
        catalog_repeated_offset(false).await;
    }

    #[tokio::test(start_paused = true)]
    async fn catalog_without_range_cannot_renew_at_the_same_offset_after_restart() {
        catalog_repeated_offset(true).await;
    }

    #[tokio::test(start_paused = true)]
    async fn catalog_retry_checkpoint_preserves_attempt_limit_across_restart() {
        let now = tokio::time::Instant::now();
        let wall = Utc::now();
        let mut retry = CatalogLinkRetry::restore(
            &CatalogRetryCheckpoint {
                spent: Duration::ZERO,
                waits: 0,
                cooldown: Duration::ZERO,
                retry_at: None,
            },
            now,
            wall,
        );
        for count in 0..MAX_CATALOG_RETRY_WAITS {
            let at = now + Duration::from_secs(5 * u64::from(count));
            let at_wall = wall + chrono::Duration::seconds(5 * i64::from(count));
            retry
                .defer(at, at_wall, Some(Duration::from_secs(5)), Duration::ZERO)
                .unwrap();
            let json = serde_json::to_vec(&retry.checkpoint()).unwrap();
            let checkpoint = serde_json::from_slice(&json).unwrap();
            retry = CatalogLinkRetry::restore(&checkpoint, at, at_wall);
        }
        let limit = Duration::from_secs(5 * u64::from(MAX_CATALOG_RETRY_WAITS));
        let failure = retry
            .defer(now + limit, wall, None, Duration::ZERO)
            .unwrap_err();
        assert_eq!(
            failure.reason(),
            Some(scryer_application::http_release_refusal::LINK_UNAVAILABLE)
        );
    }

    #[test]
    fn catalog_retry_checkpoint_keeps_spent_time_and_remaining_cooldown() {
        let now = tokio::time::Instant::now();
        let wall = Utc::now();
        let checkpoint = CatalogRetryCheckpoint {
            spent: MAX_CATALOG_RETRY_TIME - Duration::from_secs(10),
            waits: 3,
            cooldown: Duration::from_secs(10),
            retry_at: Some(wall + chrono::Duration::seconds(7)),
        };
        let mut retry = CatalogLinkRetry::restore(&checkpoint, now, wall);
        assert_eq!(retry.next_attempt, now + Duration::from_secs(7));
        let failure = retry
            .defer(now + Duration::from_secs(7), wall, None, Duration::ZERO)
            .unwrap_err();
        assert_eq!(
            failure.reason(),
            Some(scryer_application::http_release_refusal::LINK_UNAVAILABLE)
        );
    }
}
