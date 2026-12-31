//! The sync of a source, end to end (DOMAIN-MODEL section 8, "Recuperar"
//! and "Sincronizar" steps 1 to 6; section 13).
//!
//! [`CatalogSourceSyncService::start`] is the single entry point: the job,
//! the sync button and an upload all go through it, the job waiting for the
//! end through [`CatalogSourceSyncService::run`] and the API answering once
//! the snapshot is claimed. Refusals before the claim
//! write nothing and come in the model's order: recovery pending, the
//! in-process lock of the source busy, the source archived, and a scheduled
//! sync of a disabled source leaving silently. Then the claim creates the
//! `building` snapshot; the list is read in a stream, sanitized, keyed and
//! written in batches of 1 000; the end of the reading checks for an empty or
//! foreign list and a mass withdrawal; and the snapshot is activated. Any
//! failure after the claim fails the snapshot through the store's
//! compare-and-set with the failure's reason code, never an error's text.
//! Events go out after the commit, and only when the compare-and-set took.
//!
//! Everything after the claim runs in a task of its own, which owns the
//! source's in-process lock and the `building` snapshot: dropping the
//! caller's future does not abandon the snapshot, the task still takes it to
//! a terminal. A snapshot left `building` anyway (the process stopped, or
//! the claim committed under a dropped future) is failed as interrupted by
//! the next claim of the source.
//!
//! Parsing is CPU work proportional to the list, so the reading runs on the
//! blocking pool: one task reads the body, parses, builds and writes each
//! batch, waiting on the store from there. Memory stays bounded by one batch
//! and the builder's declared limits. Both tasks carry the caller's tracing
//! dispatcher and span, so what they log goes where the caller's logs go.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::io::{self, BufRead, Read};
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures_util::FutureExt;
use primescryer_m3u::{M3uError, M3uLimits, M3uParser};
use tokio::runtime::Handle;
use tokio_util::sync::CancellationToken;
use tracing::Instrument;
use tracing::instrument::WithSubscriber;

use super::account_check::{check_batch, recheck_batch};
use super::accounts::{AccountCheck, CatalogSourceAccount, DueAccountCheck};
use super::builder::{BuildSummary, SnapshotBuilder};
use super::comparison_service::checked_id;
use super::domain::{BUILD_BATCH_SIZE, RejectionCounts, SourceOrigin, SyncTrigger};
use super::fetch::{
    CatalogListBody, CatalogListFetcher, MAX_LIST_BYTES, MAX_UPLOAD_BYTES, UploadedBytes,
    UploadedListBody,
};
use super::offer_downloads::{
    CatalogPlaylistAdmission, CatalogPlaylistSlot, CatalogTransferAccount,
};
use super::ports::{
    ActivationOutcome, CatalogSnapshotSyncRepository, CatalogSourceReadRepository,
    CatalogSourceRepository, ClaimOutcome, ClaimedSnapshot, FailureOutcome, OfferBatchOutcome,
    RecoveryReport, SnapshotActivation, SnapshotClaim, SnapshotCounts, SnapshotFailure,
};
use super::refusal::{self, CatalogRefusal};
use super::runtime_ports::{
    CatalogClock, CatalogSourceEvent, CatalogSourceEvents, SourceUrlCipher,
};
use super::secrets::SourceUrl;
use super::write::CatalogOfferWrite;
use crate::{AppError, AppResult};

/// What a sync reads.
#[derive(Clone, Default)]
pub struct SyncInput {
    /// Activate even when the list lost more than half the entries of the
    /// active snapshot (`allowMassWithdrawal`).
    pub allow_mass_withdrawal: bool,
    /// The uploaded list, for an upload; none to fetch the source URL. The
    /// bytes stay shared with the request that carried them.
    pub upload: Option<UploadedBytes>,
}

/// Prints the size of an upload, never its bytes.
impl fmt::Debug for SyncInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SyncInput")
            .field("allow_mass_withdrawal", &self.allow_mass_withdrawal)
            .field(
                "upload_bytes",
                &self.upload.as_ref().map(|bytes| (**bytes).as_ref().len()),
            )
            .finish()
    }
}

impl SyncInput {
    /// A scheduled sync: fetch the URL, no withdrawal allowed.
    pub fn scheduled() -> Self {
        Self::default()
    }

    /// A sync that fetches the URL.
    pub fn fetch(allow_mass_withdrawal: bool) -> Self {
        Self {
            allow_mass_withdrawal,
            upload: None,
        }
    }

    /// A sync of an uploaded list.
    pub fn upload(
        bytes: impl AsRef<[u8]> + Send + Sync + 'static,
        allow_mass_withdrawal: bool,
    ) -> Self {
        Self {
            allow_mass_withdrawal,
            upload: Some(Arc::new(bytes)),
        }
    }
}

/// How a sync ended once it was not refused.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum SyncRunOutcome {
    /// The snapshot is active.
    Activated {
        /// The snapshot.
        snapshot_id: String,
        /// Its generation.
        generation: i64,
        /// Entries accepted.
        entries_accepted: i64,
        /// Entries rejected.
        entries_rejected: i64,
        /// `#EXTINF` lines accepted with a tolerated comma before attributes.
        tolerated_extinf: u64,
    },
    /// The sync failed its own snapshot with `reason`.
    Failed {
        /// The snapshot.
        snapshot_id: String,
        /// Its generation.
        generation: i64,
        /// The reason code.
        reason: &'static str,
        /// The HTTP status the source answered, for
        /// `CATALOG_SOURCE_FETCH_FAILED` on a status; the snapshot stores
        /// only the code.
        #[serde(skip_serializing_if = "Option::is_none")]
        http_status: Option<u16>,
    },
    /// A disabled or busy scheduled source has no snapshot to finish.
    Skipped,
    /// The snapshot stopped being `building` under the sync (the source was
    /// archived, or another terminal took it): nothing more was written.
    Stopped {
        /// The snapshot.
        snapshot_id: String,
    },
}

/// Bounds of a sync.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyncLimits {
    /// Most bytes read from a list (512 MiB).
    pub max_list_bytes: u64,
    /// Most bytes an uploaded list may hold (64 MiB).
    pub max_upload_bytes: u64,
}

impl Default for SyncLimits {
    fn default() -> Self {
        Self {
            max_list_bytes: MAX_LIST_BYTES,
            max_upload_bytes: MAX_UPLOAD_BYTES,
        }
    }
}

/// In-process locks by source: the sync holds one set, the comparison
/// another. Taking one never waits.
#[derive(Clone, Default)]
pub(super) struct SourceLocks(Arc<Mutex<HashSet<String>>>);

impl SourceLocks {
    /// The source's lock, or none when another task holds it.
    pub(super) fn try_lock(&self, source_id: &str) -> Option<SourceLockGuard> {
        let mut held = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if !held.insert(source_id.to_owned()) {
            return None;
        }
        Some(SourceLockGuard {
            locks: Arc::clone(&self.0),
            source_id: source_id.to_owned(),
        })
    }
}

/// Releases the source's lock when the work ends, however it ends.
pub(super) struct SourceLockGuard {
    locks: Arc<Mutex<HashSet<String>>>,
    source_id: String,
}

impl Drop for SourceLockGuard {
    fn drop(&mut self) {
        self.locks
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.source_id);
    }
}

/// The ports a sync needs.
#[derive(Clone)]
pub struct SyncPorts {
    /// Sources.
    pub sources: Arc<dyn CatalogSourceRepository>,
    /// Snapshot sync.
    pub snapshots: Arc<dyn CatalogSnapshotSyncRepository>,
    /// Reads.
    pub reads: Arc<dyn CatalogSourceReadRepository>,
    /// URL cipher.
    pub cipher: Arc<dyn SourceUrlCipher>,
    /// List fetcher.
    pub fetcher: Arc<dyn CatalogListFetcher>,
    /// Events.
    pub events: Arc<dyn CatalogSourceEvents>,
    /// Clock.
    pub clock: Arc<dyn CatalogClock>,
}

/// The sync of catalog sources.
pub struct CatalogSourceSyncService {
    work: SyncWork,
    recovery_pending: AtomicBool,
    recovery_lock: tokio::sync::Mutex<()>,
    locks: SourceLocks,
    schedule_seconds: AtomicU64,
}

/// What the work after a claim needs, cloned into the task that owns it.
#[derive(Clone)]
struct SyncWork {
    ports: SyncPorts,
    client: Arc<std::sync::OnceLock<Arc<dyn crate::DownloadClient>>>,
    connection_limit: usize,
    limits: SyncLimits,
}

impl fmt::Debug for CatalogSourceSyncService {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CatalogSourceSyncService")
            .field("limits", &self.work.limits)
            .field("recovery_pending", &self.recovery_pending())
            .finish_non_exhaustive()
    }
}

fn refused(reason: &'static str) -> AppError {
    CatalogRefusal::new(reason).into_app_error()
}

fn not_found() -> AppError {
    AppError::not_found_reason(refusal::NOT_FOUND, refusal::describe(refusal::NOT_FOUND))
}

fn no_counts() -> SnapshotCounts {
    SnapshotCounts {
        entries_read: 0,
        entries_accepted: 0,
        entries_rejected: 0,
        rejections: RejectionCounts::new(),
        duplicate_entries: 0,
        bytes_read: 0,
    }
}

/// Why the reading of a list stopped before its end.
#[derive(Debug)]
enum BuildStop {
    /// A refusal of the area, with the counts so far.
    Refused(CatalogRefusal, SnapshotCounts),
    /// A complete read with no offers to write.
    NoOffers(CatalogRefusal, SnapshotCounts),
    /// The snapshot is no longer `building`: stop without a terminal.
    NotBuilding,
    /// The store or the reading task failed; its text is dropped.
    Aborted(SnapshotCounts),
}

/// A list read to its end.
#[derive(Debug)]
struct Built {
    summary: BuildSummary,
    fingerprint: String,
    bytes_read: i64,
    /// `#EXTINF` lines accepted with a tolerated comma before attributes.
    tolerated_extinf: u64,
}

impl CatalogSourceSyncService {
    /// The service over its ports. The startup recovery is pending until
    /// [`Self::recover`] succeeds once.
    pub fn new(ports: SyncPorts) -> Self {
        Self {
            work: SyncWork {
                ports,
                client: Arc::default(),
                connection_limit: 1,
                limits: SyncLimits::default(),
            },
            recovery_pending: AtomicBool::new(true),
            recovery_lock: tokio::sync::Mutex::new(()),
            locks: SourceLocks::default(),
            schedule_seconds: AtomicU64::new(
                crate::jobs::CATALOG_SOURCE_SYNC_INTERVAL_SECONDS.unsigned_abs(),
            ),
        }
    }

    pub(crate) fn set_schedule_interval(&self, interval: Duration) {
        self.schedule_seconds
            .store(interval.as_secs(), Ordering::Relaxed);
    }

    fn priority_ttl(&self) -> Duration {
        Duration::from_secs(self.schedule_seconds.load(Ordering::Relaxed) * 2)
    }

    pub(super) fn deferred_playlists(&self) -> Vec<String> {
        self.work.client.get().map_or_else(Vec::new, |client| {
            client.deferred_catalog_playlists(self.priority_ttl())
        })
    }

    /// Bind the shared playlist and transfer pool once during assembly.
    pub fn bind_download_client(&self, client: Arc<dyn crate::DownloadClient>) {
        let _ = self.work.client.set(client);
    }

    pub(super) async fn recheck_due(
        &self,
        due: Vec<DueAccountCheck>,
        stop: Option<&CancellationToken>,
    ) -> AppResult<()> {
        if due.is_empty() {
            return Ok(());
        }
        let ports = &self.work.ports;
        let cancel = stop.cloned().unwrap_or_default();
        let checks = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Ok(()),
            checks = recheck_batch(ports, due) => checks,
        };
        let changed = ports.sources.record_due_checks(checks).await?;
        if let Some(client) = self.work.client.get() {
            client.catalog_accounts_rechecked(&changed);
        }
        Ok(())
    }

    /// Explicit checks also allow disabled accounts, so an operator can
    /// verify replacement credentials before enabling one.
    pub async fn check_account(
        &self,
        source_id: &str,
        account_id: &str,
    ) -> AppResult<(super::domain::CatalogSource, Vec<CatalogSourceAccount>)> {
        checked_id(source_id)?;
        let ports = &self.work.ports;
        let source = ports
            .sources
            .get_source(source_id)
            .await?
            .ok_or_else(not_found)?;
        if source.archived_at.is_some() {
            return Err(refused(refusal::ARCHIVED));
        }
        if source.origin == SourceOrigin::Upload {
            return Err(refused(refusal::UPLOAD_HAS_NO_URL));
        }
        let account = ports
            .sources
            .source_accounts(std::slice::from_ref(&source.id))
            .await?
            .into_iter()
            .find(|account| account.id == account_id)
            .ok_or_else(|| refused(refusal::ACCOUNT_NOT_FOUND))?;
        if account.kind == super::accounts::AccountKind::File {
            return Err(refused(refusal::ACCOUNT_CHECK_UNSUPPORTED));
        }
        let checks = check_batch(ports, std::slice::from_ref(&account), false).await;
        let saved = self.work.save_checks(source_id, checks).await?;
        if !saved
            .iter()
            .any(|row| row.id == account.id && row.url_revision == account.url_revision)
        {
            return Err(refused(refusal::EDIT_CONFLICT));
        }
        let source = if source.enabled
            && (source.next_sync_at.is_none()
                || source.last_sync_reason == Some(refusal::NO_ELIGIBLE_ACCOUNT))
        {
            ports
                .sources
                .get_source(source_id)
                .await?
                .ok_or_else(not_found)?
        } else {
            source
        };
        Ok((source, saved))
    }

    /// The same service with other limits.
    pub fn with_limits(mut self, limits: SyncLimits) -> Self {
        self.work.limits = limits;
        self
    }

    /// Whether the startup recovery still has to run.
    pub fn recovery_pending(&self) -> bool {
        self.recovery_pending.load(Ordering::Acquire)
    }

    /// The startup recovery: every `building` snapshot fails with
    /// `CATALOG_SOURCE_SYNC_INTERRUPTED` and every running comparison is
    /// pending again. Until it succeeds once, every sync is refused with
    /// `CATALOG_SOURCE_RECOVERY_PENDING`; after that it never runs again in
    /// this process, so it can never take a sync in flight.
    pub async fn recover(&self) -> AppResult<RecoveryReport> {
        let _serialized = self.recovery_lock.lock().await;
        if !self.recovery_pending() {
            return Ok(RecoveryReport::default());
        }
        let ports = &self.work.ports;
        let report = ports
            .snapshots
            .recover_interrupted(ports.clock.now())
            .await?;
        self.recovery_pending.store(false, Ordering::Release);
        if report.interrupted_snapshots > 0 || report.reset_comparisons > 0 {
            tracing::info!(
                interrupted_snapshots = report.interrupted_snapshots,
                reset_comparisons = report.reset_comparisons,
                "catalog sources recovered from an interrupted run"
            );
        }
        Ok(report)
    }

    /// Syncs a source and waits for its end: [`Self::start`], then
    /// [`StartedSync::outcome`]. Every failure after the claim is a
    /// [`SyncRunOutcome::Failed`] with its code; a scheduled sync of a
    /// disabled or busy source is [`SyncRunOutcome::Skipped`].
    pub async fn run(
        &self,
        source_id: &str,
        trigger: SyncTrigger,
        input: SyncInput,
    ) -> AppResult<SyncRunOutcome> {
        self.run_until(source_id, trigger, input, None).await
    }

    /// [`Self::run`] with cooperative cancellation: when `stop` is cancelled
    /// during fetch, body reading, between offer batches, or before activation,
    /// the building snapshot fails safely with `CATALOG_SOURCE_SYNC_INTERRUPTED`
    /// and is never activated.
    pub async fn run_until(
        &self,
        source_id: &str,
        trigger: SyncTrigger,
        input: SyncInput,
        stop: Option<CancellationToken>,
    ) -> AppResult<SyncRunOutcome> {
        match self.start_until(source_id, trigger, input, stop).await? {
            SyncStart::Skipped => Ok(SyncRunOutcome::Skipped),
            SyncStart::Started(started) => (*started).outcome().await,
        }
    }

    /// Starts the sync of a source and answers once its snapshot is claimed,
    /// without waiting for the list to be read. `trigger` is `upload` exactly
    /// when `input` carries an upload. Refused before any write, in this
    /// order: `CATALOG_SOURCE_ID_INVALID` (an id outside the common
    /// domain), `_RECOVERY_PENDING`, `_SYNC_IN_PROGRESS` (the
    /// source's in-process lock is held), `_NOT_FOUND`, `_ARCHIVED`; a
    /// scheduled sync of a disabled or busy source is [`SyncStart::Skipped`]. A
    /// source with nothing to read (an uploaded source without an upload) is
    /// `_URL_REQUIRED`, an upload to a URL source `_UPLOAD_ORIGIN_URL`, and
    /// an upload above [`SyncLimits::max_upload_bytes`] `_BODY_TOO_LARGE`;
    /// none of these reads the upload. A `building` snapshot the claim meets is an orphan
    /// (this caller holds the source's lock) and fails as
    /// `_SYNC_INTERRUPTED` in the claim's transaction. The rest runs in a
    /// task of its own that takes the snapshot to a terminal whether or not
    /// anyone waits for it.
    pub async fn start(
        &self,
        source_id: &str,
        trigger: SyncTrigger,
        input: SyncInput,
    ) -> AppResult<SyncStart> {
        self.start_until(source_id, trigger, input, None).await
    }

    /// [`Self::start`] with cooperative cancellation propagated into fetch,
    /// streaming reads, batch writes, and pre-activation.
    pub async fn start_until(
        &self,
        source_id: &str,
        trigger: SyncTrigger,
        input: SyncInput,
        stop: Option<CancellationToken>,
    ) -> AppResult<SyncStart> {
        if stop.as_ref().is_some_and(CancellationToken::is_cancelled) {
            return Ok(SyncStart::Skipped);
        }
        if (trigger == SyncTrigger::Upload) != input.upload.is_some() {
            return Err(AppError::Validation(
                "catalog sources: an upload sync takes the uploaded list, and only it does"
                    .to_owned(),
            ));
        }
        checked_id(source_id)?;
        if self.recovery_pending() {
            return Err(refused(refusal::RECOVERY_PENDING));
        }
        let Some(lock) = self.locks.try_lock(source_id) else {
            return Err(refused(refusal::SYNC_IN_PROGRESS));
        };
        let ports = &self.work.ports;
        let source = ports
            .sources
            .get_source(source_id)
            .await?
            .ok_or_else(not_found)?;
        if source.archived_at.is_some() {
            return Err(refused(refusal::ARCHIVED));
        }
        if trigger == SyncTrigger::Schedule && !source.enabled {
            return Ok(SyncStart::Skipped);
        }
        if input.upload.is_none() && source.origin == SourceOrigin::Upload {
            return Err(refused(refusal::URL_REQUIRED));
        }
        if let Some(upload) = &input.upload {
            if source.origin == SourceOrigin::Url {
                return Err(refused(refusal::UPLOAD_ORIGIN_URL));
            }
            let size = u64::try_from((**upload).as_ref().len()).unwrap_or(u64::MAX);
            if size > self.work.limits.max_upload_bytes {
                return Err(refused(refusal::BODY_TOO_LARGE));
            }
        }

        // A scheduled pass must never park the entire job behind a download.
        // A full pool is a read-only skip, even when checks are due. With no
        // eligible account we must first let the provider confirm a renewal.
        let limit = source.acquisition_connections.max(1) as usize;
        let mut reserved = None;
        let priority = (trigger == SyncTrigger::Schedule).then(|| self.priority_ttl());
        if priority.is_some()
            && let Some(client) = self.work.client.get()
        {
            let mut accounts = ports
                .sources
                .source_accounts(std::slice::from_ref(&source.id))
                .await?;
            let cancel = stop.clone().unwrap_or_default();
            let mut candidates = self.work.candidates(&accounts);
            if candidates.is_empty() {
                let checks = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return Ok(SyncStart::Skipped),
                    checks = check_batch(ports, &accounts, true) => checks,
                };
                if !checks.is_empty() {
                    accounts = self.work.save_checks(source_id, checks).await?;
                    candidates = self.work.candidates(&accounts);
                }
            }
            if !candidates.is_empty() {
                match client
                    .reserve_catalog_playlist(source_id, limit, &candidates, priority)
                    .await?
                {
                    CatalogPlaylistAdmission::Busy => return Ok(SyncStart::Skipped),
                    CatalogPlaylistAdmission::Reserved(slot) => reserved = Some(slot),
                    CatalogPlaylistAdmission::Unmanaged => {}
                }
            }
            if cancel.is_cancelled() {
                return Ok(SyncStart::Skipped);
            }
        }

        let claim = ports
            .snapshots
            .claim_snapshot(
                SnapshotClaim {
                    source_id: source_id.to_owned(),
                    snapshot_id: uuid::Uuid::new_v4().to_string(),
                    trigger,
                },
                ports.clock.now(),
            )
            .await?;
        let claimed = match claim {
            ClaimOutcome::Claimed(claimed) => claimed,
            ClaimOutcome::NotFound => return Err(not_found()),
            ClaimOutcome::Archived => return Err(refused(refusal::ARCHIVED)),
            ClaimOutcome::Disabled => return Ok(SyncStart::Skipped),
        };
        if let Some(orphan) = &claimed.interrupted_snapshot_id {
            tracing::warn!(
                source_id = %claimed.source_id,
                snapshot_id = %orphan,
                "catalog source sync found a snapshot left building and failed it as interrupted"
            );
        }

        // From here on the task owns the lock and the snapshot, so dropping
        // this future leaves both to it.
        let mut work = self.work.clone();
        work.connection_limit = limit;
        let owned = claimed.clone();
        let dispatch = tracing::dispatcher::get_default(tracing::Dispatch::clone);
        let task = tokio::spawn(
            async move {
                let _lock = lock;
                // A panic of the work is caught here, in the task that
                // outlives its caller, and the snapshot fails by its
                // compare-and-set before the lock goes. Release builds use
                // `panic = "abort"`, so there the process ends instead and the
                // recovery at the next start fails the snapshot.
                let completion =
                    AssertUnwindSafe(work.complete(&owned, input, stop, priority, reserved))
                        .catch_unwind();
                match completion.await {
                    Ok(outcome) => outcome,
                    Err(_) => {
                        tracing::warn!(
                            source_id = %owned.source_id,
                            snapshot_id = %owned.snapshot_id,
                            "catalog source sync panicked and failed its snapshot as aborted"
                        );
                        work.fail(
                            &owned,
                            CatalogRefusal::new(refusal::SYNC_ABORTED),
                            no_counts(),
                        )
                        .await
                    }
                }
            }
            .in_current_span()
            .with_subscriber(dispatch),
        );
        Ok(SyncStart::Started(Box::new(StartedSync {
            source_id: claimed.source_id.clone(),
            snapshot_id: claimed.snapshot_id.clone(),
            generation: claimed.generation,
            task,
            work: self.work.clone(),
            claimed,
        })))
    }
}

/// How a sync started once it was not refused.
#[derive(Debug)]
pub enum SyncStart {
    /// A disabled or busy scheduled source has no snapshot to finish.
    Skipped,
    /// The snapshot is claimed and its list is being read.
    Started(Box<StartedSync>),
}

/// A claimed snapshot whose list a task of its own reads to a terminal.
/// Dropping it leaves the sync to that task.
pub struct StartedSync {
    /// The source.
    pub source_id: String,
    /// The claimed `building` snapshot.
    pub snapshot_id: String,
    /// Its generation.
    pub generation: i64,
    task: tokio::task::JoinHandle<AppResult<SyncRunOutcome>>,
    work: SyncWork,
    claimed: ClaimedSnapshot,
}

/// Prints the ids and the generation only.
impl fmt::Debug for StartedSync {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StartedSync")
            .field("source_id", &self.source_id)
            .field("snapshot_id", &self.snapshot_id)
            .field("generation", &self.generation)
            .finish_non_exhaustive()
    }
}

impl StartedSync {
    /// Waits for the end of the sync.
    pub async fn outcome(self) -> AppResult<SyncRunOutcome> {
        match self.task.await {
            Ok(outcome) => outcome,
            // The task itself failed (its failure write panicked, or the
            // runtime cancelled it): its lock is released; the snapshot, if
            // still building, fails here, and otherwise at the next claim.
            Err(_) => {
                self.work
                    .fail(
                        &self.claimed,
                        CatalogRefusal::new(refusal::SYNC_ABORTED),
                        no_counts(),
                    )
                    .await
            }
        }
    }
}

impl SyncWork {
    fn candidates(&self, accounts: &[CatalogSourceAccount]) -> Vec<CatalogTransferAccount> {
        let now = self.ports.clock.now();
        accounts
            .iter()
            .filter(|account| account.eligible_at(now))
            .map(|account| CatalogTransferAccount {
                id: account.id.clone(),
                position: account.position,
                connections: account.effective_connections() as usize,
                expires_at: account.expiration.map(|expiry| expiry.at),
                url_revision: account.url_revision,
            })
            .collect()
    }

    async fn save_checks(
        &self,
        source_id: &str,
        checks: Vec<AccountCheck>,
    ) -> AppResult<Vec<CatalogSourceAccount>> {
        let refresh = checks.iter().any(|check| check.result.is_ok());
        let saved = self
            .ports
            .sources
            .record_account_checks(source_id, checks)
            .await?;
        if refresh && let Some(client) = self.client.get() {
            client
                .catalog_accounts_checked(source_id, &self.candidates(&saved))
                .await;
        }
        Ok(saved)
    }

    /// Steps 3 to 6 of a claimed snapshot: read, end, activate or fail.
    async fn complete(
        &self,
        claimed: &ClaimedSnapshot,
        input: SyncInput,
        stop: Option<CancellationToken>,
        priority: Option<Duration>,
        reserved: Option<CatalogPlaylistSlot>,
    ) -> AppResult<SyncRunOutcome> {
        if stop.as_ref().is_some_and(CancellationToken::is_cancelled) {
            return self
                .fail(
                    claimed,
                    CatalogRefusal::new(refusal::SYNC_INTERRUPTED),
                    no_counts(),
                )
                .await;
        }
        match self
            .read_list(claimed, input.upload, stop.clone(), priority, reserved)
            .await
        {
            Ok(built) => {
                self.finish(claimed, built, input.allow_mass_withdrawal, stop.as_ref())
                    .await
            }
            Err(BuildStop::Refused(refusal, counts) | BuildStop::NoOffers(refusal, counts)) => {
                self.fail(claimed, refusal, counts).await
            }
            Err(BuildStop::Aborted(counts)) => {
                self.fail(claimed, CatalogRefusal::new(refusal::SYNC_ABORTED), counts)
                    .await
            }
            Err(BuildStop::NotBuilding) => Ok(SyncRunOutcome::Stopped {
                snapshot_id: claimed.snapshot_id.clone(),
            }),
        }
    }

    /// Step 3: try eligible accounts in order. Only a refusal that leaves
    /// the building snapshot untouched may fall through to another account.
    async fn read_list(
        &self,
        claimed: &ClaimedSnapshot,
        upload: Option<UploadedBytes>,
        stop: Option<CancellationToken>,
        priority: Option<Duration>,
        mut reserved: Option<CatalogPlaylistSlot>,
    ) -> Result<Built, BuildStop> {
        if let Some(bytes) = upload {
            return self
                .read_body(
                    claimed,
                    None,
                    Box::new(UploadedListBody::new(bytes)),
                    false,
                    stop,
                )
                .await;
        }
        let cancel = stop.clone().unwrap_or_default();
        let interrupted =
            || BuildStop::Refused(CatalogRefusal::new(refusal::SYNC_INTERRUPTED), no_counts());
        let checks = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(interrupted()),
            checks = check_batch(&self.ports, &claimed.accounts, true) => checks,
        };
        let mut accounts = Cow::Borrowed(claimed.accounts.as_slice());
        if !checks.is_empty() {
            let fresh = self
                .save_checks(&claimed.source_id, checks)
                .await
                .map_err(|_| BuildStop::Aborted(no_counts()))?;
            if self
                .ports
                .sources
                .unarchived_source_revision(&claimed.source_id)
                .await
                .map_err(|_| BuildStop::Aborted(no_counts()))?
                != Some(claimed.url_revision)
            {
                return Err(BuildStop::Refused(
                    CatalogRefusal::new(refusal::SYNC_SUPERSEDED),
                    no_counts(),
                ));
            }
            accounts = Cow::Owned(fresh);
        }
        let mut candidates = self.candidates(&accounts);
        if candidates.is_empty()
            && accounts.iter().any(|account| {
                account.enabled
                    && account.kind == super::accounts::AccountKind::File
                    && account.url.is_none()
            })
        {
            return Err(BuildStop::Refused(
                CatalogRefusal::new(refusal::FILE_UPLOAD_REQUIRED),
                no_counts(),
            ));
        }
        if reserved
            .as_ref()
            .is_some_and(|slot| !candidates.iter().any(|item| item.id == slot.account_id))
        {
            reserved = None;
        }
        // Some(timestamp) is the first attempt. None consumes the one
        // extra attempt even if more provider checks wake the waiter.
        let mut tried = HashMap::new();
        let mut first_refusal: Option<(CatalogRefusal, SnapshotCounts)> = None;
        while !candidates.is_empty() {
            let slot = if reserved.is_some() {
                reserved.take()
            } else if let Some(client) = self.client.get() {
                let result = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return Err(interrupted()),
                    result = client.reserve_catalog_playlist(
                        &claimed.source_id, self.connection_limit, &candidates, priority,
                    ) => result,
                };
                match result {
                    Ok(CatalogPlaylistAdmission::Reserved(slot)) => Some(slot),
                    Ok(CatalogPlaylistAdmission::Unmanaged) => None,
                    Ok(CatalogPlaylistAdmission::Busy) => return Err(interrupted()),
                    Err(error) if error.validation_reason() == Some(refusal::SYNC_SUPERSEDED) => {
                        // A successful check invalidates the pool too. It can
                        // change limits and eligibility without editing the source.
                        let sources = &self.ports.sources;
                        let fresh = sources
                            .source_accounts(std::slice::from_ref(&claimed.source_id))
                            .await
                            .map_err(|_| BuildStop::Aborted(no_counts()))?;
                        if sources
                            .unarchived_source_revision(&claimed.source_id)
                            .await
                            .map_err(|_| BuildStop::Aborted(no_counts()))?
                            != Some(claimed.url_revision)
                        {
                            return Err(BuildStop::Refused(
                                CatalogRefusal::new(refusal::SYNC_SUPERSEDED),
                                no_counts(),
                            ));
                        }
                        candidates = self.candidates(&fresh);
                        candidates.retain(|candidate| match tried.get(&candidate.id) {
                            None => true,
                            Some(None) => false,
                            Some(Some(attempt)) => fresh
                                .get(candidate.position as usize)
                                .is_some_and(|account| {
                                    account.id == candidate.id
                                        && account.check_reason.is_none()
                                        && account.checked_at.is_some_and(|at| at > *attempt)
                                }),
                        });
                        accounts = Cow::Owned(fresh);
                        continue;
                    }
                    Err(error) => {
                        return Err(BuildStop::Refused(
                            CatalogRefusal::new(
                                error.validation_reason().unwrap_or(refusal::SYNC_ABORTED),
                            ),
                            no_counts(),
                        ));
                    }
                }
            } else {
                None
            };
            let index = match &slot {
                Some(slot) => candidates
                    .iter()
                    .position(|item| item.id == slot.account_id)
                    .ok_or_else(|| BuildStop::Aborted(no_counts()))?,
                None => 0,
            };
            let selected = candidates.remove(index);
            let account = accounts
                .get(selected.position as usize)
                .filter(|row| row.id == selected.id)
                .ok_or_else(|| BuildStop::Aborted(no_counts()))?;
            if stop.as_ref().is_some_and(CancellationToken::is_cancelled) {
                return Err(BuildStop::Refused(
                    CatalogRefusal::new(refusal::SYNC_INTERRUPTED),
                    no_counts(),
                ));
            }
            if !account.eligible_at(self.ports.clock.now()) {
                continue;
            }
            if let Some((_, counts)) = &first_refusal {
                // An account change bumps the source revision. While the
                // revision matches, the claimed settings still apply, but
                // time may have made the account ineligible.
                let revision = self
                    .ports
                    .sources
                    .unarchived_source_revision(&claimed.source_id)
                    .await
                    .map_err(|_| BuildStop::Aborted(counts.clone()))?
                    .ok_or(BuildStop::NotBuilding)?;
                if revision != claimed.url_revision {
                    return Err(BuildStop::Refused(
                        CatalogRefusal::new(refusal::SYNC_SUPERSEDED),
                        counts.clone(),
                    ));
                }
                if !account.eligible_at(self.ports.clock.now()) {
                    continue;
                }
            }
            let Some(sealed) = &account.url else {
                continue;
            };
            tried
                .entry(selected.id)
                .and_modify(|attempt| *attempt = None)
                .or_insert_with(|| Some(self.ports.clock.now()));
            if let Some(file) = sealed.file() {
                let vault = match self.ports.cipher.file_vault() {
                    Ok(vault) => vault,
                    Err(error) => {
                        first_refusal.get_or_insert((error, no_counts()));
                        continue;
                    }
                };
                let body = vault.body(file.identity.clone());
                match self
                    .read_body(claimed, None, body, true, stop.clone())
                    .await
                {
                    Err(BuildStop::NoOffers(error, counts)) => {
                        first_refusal.get_or_insert((error, counts));
                        continue;
                    }
                    Err(BuildStop::Refused(error, counts))
                        if matches!(
                            error.reason(),
                            refusal::FILE_UPLOAD_REQUIRED | refusal::FILE_UNKNOWN
                        ) =>
                    {
                        // A bad terminal frame can arrive after full batches
                        // were persisted. A fallback must start at ordinal one.
                        if counts.entries_accepted >= BUILD_BATCH_SIZE as i64 {
                            match self
                                .ports
                                .snapshots
                                .reset_building_offers(&claimed.source_id, &claimed.snapshot_id)
                                .await
                            {
                                Ok(OfferBatchOutcome::Written { .. }) => {}
                                Ok(OfferBatchOutcome::NotBuilding) => {
                                    return Err(BuildStop::NotBuilding);
                                }
                                Err(_) => return Err(BuildStop::Aborted(counts)),
                            }
                        }
                        first_refusal.get_or_insert((error, counts));
                        continue;
                    }
                    result => return result,
                }
            }
            let url = match self.ports.cipher.decrypt(sealed) {
                Ok(url) => url,
                Err(error) => {
                    first_refusal.get_or_insert((error, no_counts()));
                    continue;
                }
            };
            let opened = match stop.as_ref() {
                Some(stop) => tokio::select! {
                    biased;
                    _ = stop.cancelled() => {
                        return Err(BuildStop::Refused(
                            CatalogRefusal::new(refusal::SYNC_INTERRUPTED),
                            no_counts(),
                        ));
                    }
                    opened = self.ports.fetcher.open(&url) => opened,
                },
                None => self.ports.fetcher.open(&url).await,
            };
            match opened {
                Ok(body) => match self
                    .read_body(claimed, Some(url), body, false, stop.clone())
                    .await
                {
                    Err(BuildStop::NoOffers(error, counts)) => {
                        first_refusal.get_or_insert((error, counts));
                    }
                    result => return result,
                },
                Err(error)
                    if error.reason() == refusal::FETCH_FAILED
                        && matches!(error.status(), Some(401 | 403)) =>
                {
                    first_refusal.get_or_insert((error, no_counts()));
                }
                Err(error) => return Err(BuildStop::Refused(error, no_counts())),
            }
        }
        let (error, counts) = first_refusal.unwrap_or_else(|| {
            (
                CatalogRefusal::new(refusal::NO_ELIGIBLE_ACCOUNT),
                no_counts(),
            )
        });
        Err(BuildStop::Refused(error, counts))
    }

    /// Reads one body on the blocking pool, writing each batch as it fills.
    async fn read_body(
        &self,
        claimed: &ClaimedSnapshot,
        config_url: Option<SourceUrl>,
        body: Box<dyn CatalogListBody>,
        stored_file: bool,
        stop: Option<CancellationToken>,
    ) -> Result<Built, BuildStop> {
        // The configured URL joins the sanitizer's needles; it stays in
        // memory and is never logged.
        let config_raw = config_url.map(|url| url.expose_raw().to_owned());
        let limits = M3uLimits {
            max_total_bytes: self.limits.max_list_bytes,
            ..M3uLimits::default()
        };
        let handle = Handle::current();
        let snapshots = Arc::clone(&self.ports.snapshots);
        let source_id = claimed.source_id.clone();
        let snapshot_id = claimed.snapshot_id.clone();
        // The blocking pool has no dispatcher or span of its own: carry the
        // caller's.
        let dispatch = tracing::dispatcher::get_default(tracing::Dispatch::clone);
        let span = tracing::Span::current();
        let task = tokio::task::spawn_blocking(move || {
            tracing::dispatcher::with_default(&dispatch, || {
                let _entered = span.enter();
                let reader = BodyReader::new(body, handle.clone(), stop.clone());
                build_snapshot(
                    reader,
                    limits,
                    config_raw.as_deref(),
                    stored_file,
                    stop.as_ref(),
                    |batch| {
                        handle.block_on(snapshots.write_offer_batch(
                            &source_id,
                            &snapshot_id,
                            batch,
                        ))
                    },
                )
            })
        });
        match task.await {
            Ok(result) => result,
            Err(_) => Err(BuildStop::Aborted(no_counts())),
        }
    }

    /// Steps 4 and 5: the end of the reading, then the activation.
    async fn finish(
        &self,
        claimed: &ClaimedSnapshot,
        built: Built,
        allow_mass_withdrawal: bool,
        stop: Option<&CancellationToken>,
    ) -> AppResult<SyncRunOutcome> {
        let counts = SnapshotCounts::from_summary(&built.summary, built.bytes_read);
        if stop.is_some_and(CancellationToken::is_cancelled) {
            return self
                .fail(
                    claimed,
                    CatalogRefusal::new(refusal::SYNC_INTERRUPTED),
                    counts,
                )
                .await;
        }
        let accepted = built.summary.entries_accepted;
        let previous = match self
            .ports
            .reads
            .active_entries_accepted(&claimed.source_id)
            .await
        {
            Ok(previous) => previous,
            Err(_) => return self.abort(claimed, counts).await,
        };
        let withdrawn = previous.is_some_and(|previous| accepted.saturating_mul(2) < previous);
        if withdrawn && !allow_mass_withdrawal {
            return self
                .fail(
                    claimed,
                    CatalogRefusal::new(refusal::MASS_WITHDRAWAL),
                    counts,
                )
                .await;
        }
        if stop.is_some_and(CancellationToken::is_cancelled) {
            return self
                .fail(
                    claimed,
                    CatalogRefusal::new(refusal::SYNC_INTERRUPTED),
                    counts,
                )
                .await;
        }
        let outcome = self
            .ports
            .snapshots
            .activate_snapshot(
                SnapshotActivation {
                    source_id: claimed.source_id.clone(),
                    snapshot_id: claimed.snapshot_id.clone(),
                    counts: counts.clone(),
                    key_fingerprint: built.fingerprint,
                },
                self.ports.clock.now(),
            )
            .await;
        let outcome = match outcome {
            Ok(outcome) => outcome,
            // The activation did not commit: the snapshot is still
            // `building`, so it fails through the compare-and-set.
            Err(_) => return self.abort(claimed, counts).await,
        };
        match outcome {
            ActivationOutcome::Activated { generation, .. } => {
                tracing::info!(
                    source_id = %claimed.source_id,
                    generation,
                    entries_accepted = counts.entries_accepted,
                    entries_rejected = counts.entries_rejected,
                    tolerated_extinf = built.tolerated_extinf,
                    "catalog source snapshot activated"
                );
                self.ports
                    .events
                    .publish(CatalogSourceEvent::SnapshotActivated {
                        source_id: claimed.source_id.clone(),
                        snapshot_id: claimed.snapshot_id.clone(),
                        generation,
                        entries_accepted: counts.entries_accepted,
                        entries_rejected: counts.entries_rejected,
                    })
                    .await;
                Ok(SyncRunOutcome::Activated {
                    snapshot_id: claimed.snapshot_id.clone(),
                    generation,
                    entries_accepted: counts.entries_accepted,
                    entries_rejected: counts.entries_rejected,
                    tolerated_extinf: built.tolerated_extinf,
                })
            }
            ActivationOutcome::Superseded => {
                self.fail(
                    claimed,
                    CatalogRefusal::new(refusal::SYNC_SUPERSEDED),
                    counts,
                )
                .await
            }
            ActivationOutcome::Archived | ActivationOutcome::NotBuilding => {
                Ok(SyncRunOutcome::Stopped {
                    snapshot_id: claimed.snapshot_id.clone(),
                })
            }
        }
    }

    /// Fails the snapshot on an internal failure, `CATALOG_SOURCE_SYNC_ABORTED`.
    async fn abort(
        &self,
        claimed: &ClaimedSnapshot,
        counts: SnapshotCounts,
    ) -> AppResult<SyncRunOutcome> {
        self.fail(claimed, CatalogRefusal::new(refusal::SYNC_ABORTED), counts)
            .await
    }

    /// Step 6: fails the snapshot with the refusal's code. The snapshot
    /// stores the code only; an HTTP status comes back in the outcome. The
    /// source, its schedule and the event follow only if the
    /// compare-and-set took.
    async fn fail(
        &self,
        claimed: &ClaimedSnapshot,
        refusal: CatalogRefusal,
        counts: SnapshotCounts,
    ) -> AppResult<SyncRunOutcome> {
        let reason = refusal.reason();
        let http_status = refusal.status();
        let outcome = self
            .ports
            .snapshots
            .fail_snapshot(
                SnapshotFailure {
                    source_id: claimed.source_id.clone(),
                    snapshot_id: claimed.snapshot_id.clone(),
                    reason,
                    counts,
                },
                self.ports.clock.now(),
            )
            .await?;
        match outcome {
            FailureOutcome::Failed { generation, .. } if reason == refusal::SYNC_INTERRUPTED => {
                tracing::info!(
                    source_id = %claimed.source_id,
                    generation,
                    reason,
                    "catalog source sync interrupted"
                );
                Ok(SyncRunOutcome::Stopped {
                    snapshot_id: claimed.snapshot_id.clone(),
                })
            }
            FailureOutcome::Failed { generation, .. } => {
                tracing::warn!(
                    source_id = %claimed.source_id,
                    generation,
                    reason,
                    http_status,
                    "catalog source sync failed"
                );
                self.ports
                    .events
                    .publish(CatalogSourceEvent::SyncFailed {
                        source_id: claimed.source_id.clone(),
                        snapshot_id: claimed.snapshot_id.clone(),
                        generation,
                        reason,
                    })
                    .await;
                Ok(SyncRunOutcome::Failed {
                    snapshot_id: claimed.snapshot_id.clone(),
                    generation,
                    reason,
                    http_status,
                })
            }
            FailureOutcome::NotBuilding => Ok(SyncRunOutcome::Stopped {
                snapshot_id: claimed.snapshot_id.clone(),
            }),
        }
    }
}

/// The refusal behind a parser failure: the body's own refusal when the
/// reader carried one (read from the typed error, never its text), a list
/// past the byte limit, or a list cut short.
pub(super) fn read_refusal(error: &M3uError) -> CatalogRefusal {
    match error {
        M3uError::TotalBytesExceeded { .. } => CatalogRefusal::new(refusal::BODY_TOO_LARGE),
        M3uError::Read(io) => io
            .get_ref()
            .and_then(|inner| inner.downcast_ref::<CatalogRefusal>())
            .copied()
            .unwrap_or(CatalogRefusal::new(refusal::TRUNCATED)),
        _ => CatalogRefusal::new(refusal::TRUNCATED),
    }
}

/// Reads a list to its end: parse, sanitize, key, and hand each full batch
/// of offers to `write`. Pure but for `write` and cooperative cancellation.
fn build_snapshot<R: BufRead>(
    reader: R,
    limits: M3uLimits,
    config_url: Option<&str>,
    stored_file: bool,
    stop: Option<&CancellationToken>,
    mut write: impl FnMut(Vec<CatalogOfferWrite>) -> AppResult<OfferBatchOutcome>,
) -> Result<Built, BuildStop> {
    let mut parser = M3uParser::with_limits(reader, limits);
    let mut builder = SnapshotBuilder::new(config_url);
    let mut batch = Vec::with_capacity(BUILD_BATCH_SIZE);
    let bytes = |read: u64| i64::try_from(read).unwrap_or(i64::MAX);
    while let Some(item) = parser.next() {
        let counts = |builder: &SnapshotBuilder, read: u64| {
            SnapshotCounts::from_summary(&builder.summary(), bytes(read))
        };
        let item = match item {
            Ok(item) => item,
            Err(error) => {
                let read = parser.stats().bytes_read;
                return Err(BuildStop::Refused(
                    read_refusal(&error),
                    counts(&builder, read),
                ));
            }
        };
        let read = parser.stats().bytes_read;
        if parser.stats().looks_like_hls_manifest() {
            return Err(BuildStop::Refused(
                CatalogRefusal::new(refusal::HLS_MANIFEST),
                counts(&builder, read),
            ));
        }
        let prepared = match builder.push_from(&item, stored_file) {
            Ok(Some(prepared)) => prepared,
            Ok(None) => continue,
            Err(refusal) => return Err(BuildStop::Refused(refusal, counts(&builder, read))),
        };
        let offer = CatalogOfferWrite::from_prepared(prepared)
            .map_err(|refusal| BuildStop::Refused(refusal, counts(&builder, read)))?;
        batch.push(offer);
        if batch.len() >= BUILD_BATCH_SIZE {
            if stop.is_some_and(CancellationToken::is_cancelled) {
                return Err(BuildStop::Refused(
                    CatalogRefusal::new(refusal::SYNC_INTERRUPTED),
                    counts(&builder, read),
                ));
            }
            let full = std::mem::replace(&mut batch, Vec::with_capacity(BUILD_BATCH_SIZE));
            flush(&mut write, full, || counts(&builder, read))?;
        }
    }
    let read = parser.stats().bytes_read;
    if stop.is_some_and(CancellationToken::is_cancelled) {
        return Err(BuildStop::Refused(
            CatalogRefusal::new(refusal::SYNC_INTERRUPTED),
            SnapshotCounts::from_summary(&builder.summary(), bytes(read)),
        ));
    }
    if !batch.is_empty() {
        flush(&mut write, batch, || {
            SnapshotCounts::from_summary(&builder.summary(), bytes(read))
        })?;
    }
    let stats = parser.stats();
    if stats.looks_like_hls_manifest() {
        return Err(BuildStop::Refused(
            CatalogRefusal::new(refusal::HLS_MANIFEST),
            SnapshotCounts::from_summary(&builder.summary(), bytes(read)),
        ));
    }
    let summary = builder.summary();
    if summary.entries_accepted == 0 {
        let reason = if read == 0 || stats.header_lines > 0 || stats.entries_accepted > 0 {
            refusal::EMPTY
        } else {
            refusal::NOT_M3U
        };
        return Err(BuildStop::NoOffers(
            CatalogRefusal::new(reason),
            SnapshotCounts::from_summary(&summary, bytes(read)),
        ));
    }
    Ok(Built {
        summary,
        fingerprint: builder.fingerprint(),
        bytes_read: bytes(read),
        tolerated_extinf: stats.tolerated_extinf,
    })
}

/// Writes one batch; a snapshot no longer `building` stops the reading, and
/// a store failure aborts it.
fn flush(
    write: &mut impl FnMut(Vec<CatalogOfferWrite>) -> AppResult<OfferBatchOutcome>,
    batch: Vec<CatalogOfferWrite>,
    counts: impl FnOnce() -> SnapshotCounts,
) -> Result<(), BuildStop> {
    match write(batch) {
        Ok(OfferBatchOutcome::Written { .. }) => Ok(()),
        Ok(OfferBatchOutcome::NotBuilding) => Err(BuildStop::NotBuilding),
        Err(_) => Err(BuildStop::Aborted(counts())),
    }
}

/// A list body as a blocking [`BufRead`], for the parser on the blocking
/// pool. A refusal of the body travels inside the I/O error, typed.
pub(super) struct BodyReader {
    body: Box<dyn CatalogListBody>,
    handle: Handle,
    stop: Option<CancellationToken>,
    chunk: Vec<u8>,
    position: usize,
    done: bool,
}

impl BodyReader {
    pub(super) fn new(
        body: Box<dyn CatalogListBody>,
        handle: Handle,
        stop: Option<CancellationToken>,
    ) -> Self {
        Self {
            body,
            handle,
            stop,
            chunk: Vec::new(),
            position: 0,
            done: false,
        }
    }
}

impl Read for BodyReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let available = self.fill_buf()?;
        let count = available.len().min(out.len());
        if let (Some(target), Some(source)) = (out.get_mut(..count), available.get(..count)) {
            target.copy_from_slice(source);
        }
        self.consume(count);
        Ok(count)
    }
}

impl BufRead for BodyReader {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        while self.position >= self.chunk.len() && !self.done {
            if self
                .stop
                .as_ref()
                .is_some_and(CancellationToken::is_cancelled)
            {
                return Err(io::Error::other(CatalogRefusal::new(
                    refusal::SYNC_INTERRUPTED,
                )));
            }
            let next = self.handle.block_on(async {
                match &self.stop {
                    Some(stop) => tokio::select! {
                        biased;
                        _ = stop.cancelled() => {
                            Err(CatalogRefusal::new(refusal::SYNC_INTERRUPTED))
                        }
                        chunk = self.body.next_chunk() => chunk,
                    },
                    None => self.body.next_chunk().await,
                }
            });
            match next {
                Ok(Some(chunk)) => {
                    self.chunk = chunk;
                    self.position = 0;
                }
                Ok(None) => self.done = true,
                Err(refusal) => return Err(io::Error::other(refusal)),
            }
        }
        Ok(self.chunk.get(self.position..).unwrap_or(&[]))
    }

    fn consume(&mut self, amount: usize) {
        self.position = self.position.saturating_add(amount).min(self.chunk.len());
    }
}

#[cfg(test)]
#[path = "sync_service_tests.rs"]
mod tests;
