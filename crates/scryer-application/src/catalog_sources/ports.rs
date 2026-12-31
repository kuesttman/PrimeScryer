//! Repository ports of catalog sources: sources, the sync of a snapshot, the
//! pruning of old snapshots and the paged reads (DOMAIN-MODEL sections 7, 8
//! and 13).
//!
//! Four traits, one per area, so one store implements them all while a test
//! doubles only the one it exercises. Every operation the model describes as
//! a transaction is one method, and the store runs it whole in one
//! transaction that starts with the source lock. The clock is an argument:
//! no store reads the time. The source URL only ever crosses these ports
//! encrypted, inside [`EncryptedSourceUrl`]; a store never sees it in clear.

use std::fmt;

use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use chrono::{DateTime, Utc};

use super::accounts::CatalogSourceAccount;
use super::builder::BuildSummary;
use super::domain::{
    BUILD_BATCH_SIZE, CatalogOffer, CatalogSnapshot, CatalogSource, ComparisonStatus,
    DomainViolation, NetworkPolicy, RejectionCounts, SourceAdapter, SourceName, SourceOrigin,
    SyncInterval, SyncTrigger, has_forbidden_control,
};
use super::refusal;
use super::write::CatalogOfferWrite;
use crate::AppResult;

/// Most offers one batch writes, in one statement.
pub const MAX_OFFER_BATCH: usize = BUILD_BATCH_SIZE;
/// Most due sources one tick of the job reads.
pub const MAX_DUE_SOURCES: i64 = 5;
/// Snapshot summaries one retention pass deletes at most.
pub const SUMMARY_PRUNE_BATCH: i64 = 100;
/// First retry delay after a failed sync, in seconds (15 minutes).
pub const FAILURE_BACKOFF_BASE_SECONDS: i64 = 900;
/// Most recent snapshots read to count consecutive failures.
pub const FAILURE_BACKOFF_WINDOW: i64 = 6;

/// When a failed sync is retried: `min(interval, 15 min × 2^n)`, where `n`
/// is the number of consecutive failed snapshots, at most
/// [`FAILURE_BACKOFF_WINDOW`], right before the one that just failed.
pub fn failure_backoff_seconds(interval: SyncInterval, consecutive_failures: i64) -> i64 {
    let exponent = consecutive_failures.clamp(0, FAILURE_BACKOFF_WINDOW);
    let factor = 1i64 << exponent;
    FAILURE_BACKOFF_BASE_SECONDS
        .saturating_mul(factor)
        .min(interval.seconds())
}

/// Prefix of the envelope the at-rest encryption helper writes
/// (`scryer_infrastructure_crypto::encrypt_value`): `enc:v1:` and the
/// standard base64 of the nonce, the ciphertext and the tag.
pub const ENCRYPTED_URL_PREFIX: &str = "enc:v1:";
/// Fewest bytes an envelope decodes to: a 12-byte nonce and a 16-byte tag.
pub const ENCRYPTED_URL_MIN_BYTES: usize = 12 + 16;

/// The source URL as encrypted by the application. Opaque to the store,
/// which writes and reads it as is. Only the encryption envelope is
/// accepted, so a URL in clear never reaches a store. `Debug` never prints
/// it.
#[derive(Clone, PartialEq, Eq)]
pub struct EncryptedSourceUrl(String, Option<super::stored_files::StoredFile>);

impl EncryptedSourceUrl {
    /// Takes the encrypted form, as the encryption helper writes it or as
    /// the store reads it back. Empty text, text with a control character
    /// and anything that is not the envelope (a URL in clear included) are
    /// refused; the refusal names the field, never the value.
    pub fn parse(stored: String) -> Result<Self, DomainViolation> {
        const FIELD: &str = "url_encrypted";
        if stored.is_empty() {
            return Err(DomainViolation::Length { field: FIELD });
        }
        if has_forbidden_control(&stored) {
            return Err(DomainViolation::ControlCharacter { field: FIELD });
        }
        let sealed = stored
            .strip_prefix(ENCRYPTED_URL_PREFIX)
            .and_then(|encoded| STANDARD.decode(encoded).ok())
            .is_some_and(|bytes| bytes.len() >= ENCRYPTED_URL_MIN_BYTES);
        if !sealed {
            return Err(DomainViolation::Invariant {
                rule: "url_encrypted_is_an_envelope",
            });
        }
        Ok(Self(stored, None))
    }

    /// In-memory playlist reference. It is never serialized as an address.
    pub fn local(file: super::stored_files::StoredFile) -> Self {
        Self(String::new(), Some(file))
    }

    pub fn file(&self) -> Option<&super::stored_files::StoredFile> {
        self.1.as_ref()
    }

    pub fn envelope(&self) -> Option<String> {
        self.1.is_none().then(|| self.0.clone())
    }

    /// The encrypted form, to store or to decrypt.
    pub fn stored(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for EncryptedSourceUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("EncryptedSourceUrl(<redacted>)")
    }
}

/// A source to create.
#[derive(Debug, Clone, PartialEq)]
pub struct NewCatalogSource {
    /// Application id.
    pub id: String,
    /// Operator's name, already checked against the URL's secrets.
    pub name: SourceName,
    /// How the list is read.
    pub adapter: SourceAdapter,
    /// Where the list comes from.
    pub origin: SourceOrigin,
    /// The initial accounts, in position order.
    pub accounts: Vec<CatalogSourceAccount>,
    /// Destinations it may reach.
    pub network_policy: NetworkPolicy,
    /// Sync interval.
    pub sync_interval: SyncInterval,
    /// Whether the schedule syncs it.
    pub enabled: bool,
    /// First scheduled sync. An enabled source without one syncs at
    /// creation; a disabled source keeps none.
    pub next_sync_at: Option<DateTime<Utc>>,
    /// Who created it.
    pub created_by_user_id: Option<String>,
}

/// What an edit does to the stored URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceUrlChange {
    /// The URL stays as stored.
    Keep,
    /// The URL is replaced; the URL revision goes up.
    Replace(EncryptedSourceUrl),
}

/// An edit of a source's settings.
#[derive(Debug, Clone, PartialEq)]
pub struct CatalogSourceEdit {
    /// The source.
    pub id: String,
    /// New name, already checked against the URL's secrets.
    pub name: SourceName,
    /// URL change.
    pub url: SourceUrlChange,
    /// Network policy; a different one raises the URL revision.
    pub network_policy: NetworkPolicy,
    /// Sync interval.
    pub sync_interval: SyncInterval,
    /// Whether the schedule syncs it. Turning it on with nothing scheduled
    /// schedules a sync now; turning it off clears the schedule. Neither
    /// cancels a sync in flight.
    pub enabled: bool,
    /// The URL revision the edit was checked against. When given, the edit
    /// is written only if the source is still on it, under the same lock as
    /// the write; otherwise nothing is written ([`SourceWriteOutcome::Stale`]).
    pub expected_url_revision: Option<i64>,
}

/// What an edit, archive or unarchive found.
#[derive(Debug, Clone, PartialEq)]
pub enum SourceWriteOutcome {
    /// The source as written.
    Written(Box<CatalogSource>),
    /// The source already was as asked (archiving an archived source,
    /// unarchiving one that is not archived); nothing was written.
    Unchanged(Box<CatalogSource>),
    /// No source has the id.
    NotFound,
    /// The source is archived (`CATALOG_SOURCE_ARCHIVED`); nothing changed.
    Archived,
    /// The source left the URL revision the edit expected
    /// (`CATALOG_SOURCE_EDIT_CONFLICT`); nothing changed.
    Stale,
}

/// A request to start building a snapshot (step 2 of a sync).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotClaim {
    /// The source.
    pub source_id: String,
    /// Id of the snapshot to create.
    pub snapshot_id: String,
    /// What started the sync.
    pub trigger: SyncTrigger,
}

/// The `building` snapshot a claim created.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimedSnapshot {
    /// The source.
    pub source_id: String,
    /// The new snapshot.
    pub snapshot_id: String,
    /// Its generation.
    pub generation: i64,
    /// The URL revision it reads; activation requires the source to still be
    /// on it.
    pub url_revision: i64,
    /// The accounts at that revision, in position order.
    pub accounts: Vec<CatalogSourceAccount>,
    /// A `building` snapshot of the source the claim found and failed with
    /// `CATALOG_SOURCE_SYNC_INTERRUPTED`, in the same transaction.
    pub interrupted_snapshot_id: Option<String>,
}

/// What a claim did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClaimOutcome {
    /// A `building` snapshot was created.
    Claimed(ClaimedSnapshot),
    /// No source has the id.
    NotFound,
    /// The source is archived (`CATALOG_SOURCE_ARCHIVED`).
    Archived,
    /// A scheduled sync of a disabled source: a silent no-op.
    Disabled,
}

impl ClaimOutcome {
    /// The reason code of a refused claim.
    pub fn refusal(&self) -> Option<&'static str> {
        match self {
            Self::Archived => Some(refusal::ARCHIVED),
            Self::Claimed(_) | Self::NotFound | Self::Disabled => None,
        }
    }
}

/// What writing a batch of offers did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OfferBatchOutcome {
    /// The snapshot was still `building`; the rows were inserted.
    Written {
        /// Rows inserted.
        rows: u64,
    },
    /// The snapshot is no longer `building` (or does not exist); nothing was
    /// written and the sync stops.
    NotBuilding,
}

/// The counts a snapshot stores when it ends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotCounts {
    /// Entries read.
    pub entries_read: i64,
    /// Entries accepted.
    pub entries_accepted: i64,
    /// Entries rejected.
    pub entries_rejected: i64,
    /// Rejections and redactions by code.
    pub rejections: RejectionCounts,
    /// Accepted entries that repeat an earlier key.
    pub duplicate_entries: i64,
    /// Bytes read.
    pub bytes_read: i64,
}

impl SnapshotCounts {
    /// The counts of a finished reading.
    pub fn from_summary(summary: &BuildSummary, bytes_read: i64) -> Self {
        Self {
            entries_read: summary.entries_read,
            entries_accepted: summary.entries_accepted,
            entries_rejected: summary.entries_rejected,
            rejections: summary.rejections.clone(),
            duplicate_entries: summary.duplicate_entries,
            bytes_read,
        }
    }
}

/// Step 5 of a sync: make a `building` snapshot the active one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotActivation {
    /// The source.
    pub source_id: String,
    /// The `building` snapshot.
    pub snapshot_id: String,
    /// Its counts.
    pub counts: SnapshotCounts,
    /// Its key fingerprint.
    pub key_fingerprint: String,
}

/// What an activation did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActivationOutcome {
    /// The snapshot is active and the previous one superseded.
    Activated {
        /// Generation of the activated snapshot.
        generation: i64,
        /// Next scheduled sync, set only when the source is enabled.
        next_sync_at: Option<DateTime<Utc>>,
    },
    /// The source URL or network policy changed since the claim
    /// (`CATALOG_SOURCE_SYNC_SUPERSEDED`); nothing changed, and the caller
    /// fails the snapshot with that code.
    Superseded,
    /// The source is archived; nothing changed.
    Archived,
    /// The snapshot is no longer `building`, or no such snapshot of the
    /// source exists; nothing changed.
    NotBuilding,
}

/// Step 6 of a sync: fail a `building` snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotFailure {
    /// The source.
    pub source_id: String,
    /// The `building` snapshot.
    pub snapshot_id: String,
    /// The reason code, one of the area's codes; never an error's text.
    pub reason: &'static str,
    /// Counts so far. The snapshot stores the entry counts and the bytes
    /// read.
    pub counts: SnapshotCounts,
}

/// What failing a snapshot did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureOutcome {
    /// The snapshot was `building` and is now `failed`; the source records
    /// the failure. Only this outcome emits the failure event.
    Failed {
        /// Generation of the failed snapshot.
        generation: i64,
        /// The retry scheduled with backoff, when the source is enabled, not
        /// archived and still on the snapshot's URL revision.
        next_sync_at: Option<DateTime<Utc>>,
    },
    /// The snapshot is no longer `building`, or no such snapshot of the
    /// source exists; nothing changed.
    NotBuilding,
}

/// What the startup recovery changed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RecoveryReport {
    /// `building` snapshots now `failed` with
    /// `CATALOG_SOURCE_SYNC_INTERRUPTED`.
    pub interrupted_snapshots: u64,
    /// Active snapshots whose `running` comparison is `pending` again.
    pub reset_comparisons: u64,
}

/// A terminal snapshot whose offers are not pruned yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PurgeTarget {
    /// The source.
    pub source_id: String,
    /// The snapshot.
    pub snapshot_id: String,
}

/// What one pruning batch did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PurgeOutcome {
    /// Offers were deleted, up to one batch.
    Deleted {
        /// Offers deleted (their comparison rows go with them).
        offers: u64,
        /// No offer is left: the snapshot is marked `offers_purged_at`.
        finished: bool,
    },
    /// The snapshot is not `superseded` or `failed`, is already marked, or
    /// does not exist; nothing was deleted.
    Skipped,
}

/// The active snapshot a page was read from, read in the same statement as
/// its rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveSnapshotState {
    /// The snapshot.
    pub snapshot_id: String,
    /// Its generation.
    pub generation: i64,
    /// Its accepted entries.
    pub entries_accepted: i64,
    /// When it became active.
    pub activated_at: Option<DateTime<Utc>>,
    /// State of its comparison.
    pub comparison_status: ComparisonStatus,
    /// Its comparison round.
    pub comparison_run: i64,
    /// When its last comparison round completed.
    pub comparison_completed_at: Option<DateTime<Utc>>,
}

/// Where the next page of offers starts: after this offer of this snapshot.
#[derive(Clone, PartialEq, Eq)]
pub struct OfferPageCursor {
    /// The snapshot the page was read from.
    pub snapshot_id: String,
    /// The last offer's normalized title.
    pub title_normalized: String,
    /// The last offer's id.
    pub offer_id: String,
}

/// Prints the ids only: the title is list text.
impl fmt::Debug for OfferPageCursor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OfferPageCursor")
            .field("snapshot_id", &self.snapshot_id)
            .field("offer_id", &self.offer_id)
            .finish_non_exhaustive()
    }
}

/// A page of the offers of a source's active snapshot, by normalized title.
#[derive(Clone, PartialEq, Eq)]
pub struct OfferPageRequest {
    /// The source.
    pub source_id: String,
    /// Where the page starts; none for the first page.
    pub after: Option<OfferPageCursor>,
    /// Only titles starting with this normalized prefix.
    pub title_prefix: Option<String>,
    /// Page size; clamped to the offer page limits.
    pub limit: Option<i64>,
}

/// Prints whether a prefix was given, not the prefix.
impl fmt::Debug for OfferPageRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OfferPageRequest")
            .field("source_id", &self.source_id)
            .field("after", &self.after)
            .field("has_title_prefix", &self.title_prefix.is_some())
            .field("limit", &self.limit)
            .finish()
    }
}

/// A page of offers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OfferPage {
    /// The active snapshot, or none when the source has no active snapshot.
    pub snapshot: Option<ActiveSnapshotState>,
    /// The offers, by normalized title then id.
    pub offers: Vec<CatalogOffer>,
    /// The cursor of the next page, when there is one.
    pub next: Option<OfferPageCursor>,
}

/// Sources: configuration, schedule and archiving.
#[async_trait]
pub trait CatalogSourceRepository: Send + Sync {
    /// Stores a new source. A taken name is `CATALOG_SOURCE_NAME_TAKEN`; a
    /// URL source without a URL is `CATALOG_SOURCE_URL_REQUIRED`.
    async fn create_source(
        &self,
        source: NewCatalogSource,
        now: DateTime<Utc>,
    ) -> AppResult<CatalogSource>;

    /// Edits a source's settings. A taken name is
    /// `CATALOG_SOURCE_NAME_TAKEN`. The URL revision goes up when the URL is
    /// replaced or the network policy changes.
    async fn edit_source(
        &self,
        edit: CatalogSourceEdit,
        now: DateTime<Utc>,
    ) -> AppResult<SourceWriteOutcome>;

    /// Accounts grouped by source and ordered by position, in one read.
    async fn source_accounts(&self, source_ids: &[String]) -> AppResult<Vec<CatalogSourceAccount>>;

    /// Oldest overdue checks across enabled sources, capped at MAX_SOURCE_ACCOUNTS.
    async fn due_account_checks(
        &self,
        now: DateTime<Utc>,
    ) -> AppResult<Vec<super::accounts::DueAccountCheck>>;

    /// Persist one tick in a single transaction. Return the sources whose
    /// provider facts were refreshed, so their transfer pools can wake.
    async fn record_due_checks(
        &self,
        checks: Vec<super::accounts::AccountCheck>,
    ) -> AppResult<Vec<String>>;

    /// Apply a bounded batch to matching URL revisions and return the current accounts.
    async fn record_account_checks(
        &self,
        source_id: &str,
        checks: Vec<super::accounts::AccountCheck>,
    ) -> AppResult<Vec<CatalogSourceAccount>>;

    /// Replaces the ordered account set if the source name and revision
    /// still match the values used to validate the account settings.
    async fn write_source_accounts(
        &self,
        source: &CatalogSource,
        accounts: Vec<CatalogSourceAccount>,
        now: DateTime<Utc>,
    ) -> AppResult<SourceWriteOutcome>;

    /// One source.
    async fn get_source(&self, id: &str) -> AppResult<Option<CatalogSource>>;

    /// The current URL revision of an unarchived source. Account edits
    /// update the account set and this revision in the same transaction.
    async fn unarchived_source_revision(&self, id: &str) -> AppResult<Option<i64>>;

    /// Updates the acquisition authorization and transfer limit on an active source.
    async fn configure_source_acquisition(
        &self,
        id: &str,
        enabled: bool,
        connections: i64,
        now: DateTime<Utc>,
    ) -> AppResult<SourceWriteOutcome>;

    /// Drops closed offer requests older than the history cutoff.
    async fn prune_closed_offer_downloads(&self, cutoff: DateTime<Utc>) -> AppResult<u32>;

    /// Sources by name, after `after_name`, at most `limit` (1 to 100);
    /// archived ones only when `include_archived`.
    async fn list_sources(
        &self,
        after_name: Option<String>,
        limit: Option<i64>,
        include_archived: bool,
    ) -> AppResult<Vec<CatalogSource>>;

    /// Number of sources, archived ones included, for the instance limit.
    async fn count_sources(&self) -> AppResult<i64>;

    /// Archives a source: disabled and unscheduled; its `building` snapshot
    /// fails with `CATALOG_SOURCE_ARCHIVED` and its active one is superseded.
    /// Decisions stay. Archiving an archived source changes nothing.
    async fn archive_source(
        &self,
        id: &str,
        archived_by_user_id: Option<String>,
        now: DateTime<Utc>,
    ) -> AppResult<SourceWriteOutcome>;

    /// Unarchives a source: enabled, with a sync scheduled now. Unarchiving
    /// a source that is not archived changes nothing.
    async fn unarchive_source(&self, id: &str, now: DateTime<Utc>)
    -> AppResult<SourceWriteOutcome>;

    /// Ids of enabled sources due at `now`, oldest due first, at most
    /// `limit` (1 to 5).
    async fn sources_due(&self, now: DateTime<Utc>, limit: i64) -> AppResult<Vec<String>> {
        self.sources_due_excluding(now, limit, &[]).await
    }

    /// Skip pools still full before applying the five-source limit. The
    /// deferred ids are bounded by the configured source cap.
    async fn sources_due_excluding(
        &self,
        now: DateTime<Utc>,
        limit: i64,
        deferred: &[String],
    ) -> AppResult<Vec<String>>;
}

/// The sync of a snapshot: recovery, claim, offer batches and terminals.
#[async_trait]
pub trait CatalogSnapshotSyncRepository: Send + Sync {
    /// Startup recovery: every `building` snapshot fails with
    /// `CATALOG_SOURCE_SYNC_INTERRUPTED`, and every active snapshot with a
    /// `running` comparison goes back to `pending`. With nothing to change,
    /// no write transaction opens.
    async fn recover_interrupted(&self, now: DateTime<Utc>) -> AppResult<RecoveryReport>;

    /// Step 2: hands out the next generation and creates the `building`
    /// snapshot with the source's current URL revision. The caller holds the
    /// source's in-process sync lock, and one instance runs per database
    /// (DOMAIN-MODEL section 2), so a `building` snapshot the claim meets is
    /// an orphan: it fails, by compare-and-set on `building`, with
    /// `CATALOG_SOURCE_SYNC_INTERRUPTED` in the claim's transaction, and the
    /// claim goes on.
    async fn claim_snapshot(
        &self,
        claim: SnapshotClaim,
        now: DateTime<Utc>,
    ) -> AppResult<ClaimOutcome>;

    /// Step 3: inserts up to [`MAX_OFFER_BATCH`] offers in one statement,
    /// provided the snapshot is still `building`.
    async fn write_offer_batch(
        &self,
        source_id: &str,
        snapshot_id: &str,
        offers: Vec<CatalogOfferWrite>,
    ) -> AppResult<OfferBatchOutcome>;

    /// Remove batches from a failed file read before trying another account.
    /// Never clear a snapshot after it has left the building state.
    async fn reset_building_offers(
        &self,
        source_id: &str,
        snapshot_id: &str,
    ) -> AppResult<OfferBatchOutcome>;

    /// Step 5: activates the snapshot and records the sync on the source.
    async fn activate_snapshot(
        &self,
        activation: SnapshotActivation,
        now: DateTime<Utc>,
    ) -> AppResult<ActivationOutcome>;

    /// Step 6: fails the snapshot if it is still `building` and, only then,
    /// records the failure on the source and schedules the retry.
    async fn fail_snapshot(
        &self,
        failure: SnapshotFailure,
        now: DateTime<Utc>,
    ) -> AppResult<FailureOutcome>;
}

/// Pruning of old snapshots. Never touches the active or the `building`
/// snapshot, nor any decision.
#[async_trait]
pub trait CatalogSnapshotPruneRepository: Send + Sync {
    /// The next terminal snapshot with offers left, of a source after
    /// `after_source_id` (round robin), or none.
    async fn next_snapshot_to_purge(
        &self,
        after_source_id: Option<String>,
    ) -> AppResult<Option<PurgeTarget>>;

    /// Deletes one batch of the snapshot's offers; when none is left, marks
    /// it `offers_purged_at`.
    async fn purge_offer_batch(
        &self,
        target: &PurgeTarget,
        now: DateTime<Utc>,
    ) -> AppResult<PurgeOutcome>;

    /// Deletes up to 100 summaries of the source beyond its 30 most recent
    /// snapshots, only `superseded` or `failed` ones whose offers are pruned.
    /// Returns how many it deleted.
    async fn prune_snapshot_summaries(&self, source_id: &str) -> AppResult<u64>;

    /// The next source, by id after `after_source_id` (round robin), with a
    /// summary [`Self::prune_snapshot_summaries`] would delete, or none.
    /// Whether any offer is left to purge plays no part, so a source whose
    /// last pass marked its snapshots and then failed is still found. Reads
    /// only.
    async fn next_source_with_prunable_summaries(
        &self,
        after_source_id: Option<String>,
    ) -> AppResult<Option<String>>;
}

/// Reads of snapshots and offers.
#[async_trait]
pub trait CatalogSourceReadRepository: Send + Sync {
    /// Accepted entries of the source's active snapshot, if it has one.
    async fn active_entries_accepted(&self, source_id: &str) -> AppResult<Option<i64>>;

    /// The source's snapshots, newest first, before `before_generation`, at
    /// most `limit` (default 20, at most 100).
    async fn snapshot_history(
        &self,
        source_id: &str,
        before_generation: Option<i64>,
        limit: Option<i64>,
    ) -> AppResult<Vec<CatalogSnapshot>>;

    /// A page of the active snapshot's offers, read with the snapshot's state
    /// in one statement. A cursor whose snapshot is no longer active is
    /// `CATALOG_SOURCE_PAGE_CURSOR_STALE`.
    async fn active_offer_page(&self, request: OfferPageRequest) -> AppResult<OfferPage>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_doubles_from_fifteen_minutes_up_to_the_interval() {
        let day = SyncInterval::new(86_400).expect("valid");
        assert_eq!(failure_backoff_seconds(day, 0), 900);
        assert_eq!(failure_backoff_seconds(day, 1), 1_800);
        assert_eq!(failure_backoff_seconds(day, 3), 7_200);
        assert_eq!(failure_backoff_seconds(day, 6), 57_600);
        assert_eq!(failure_backoff_seconds(day, 60), 57_600);
        assert_eq!(failure_backoff_seconds(day, -1), 900);
        let hour = SyncInterval::new(3_600).expect("valid");
        assert_eq!(failure_backoff_seconds(hour, 3), 3_600);
    }

    /// An envelope of `bytes` decoded bytes.
    fn envelope(bytes: usize) -> String {
        format!(
            "{ENCRYPTED_URL_PREFIX}{}",
            STANDARD.encode(vec![7u8; bytes])
        )
    }

    #[test]
    fn only_the_encryption_envelope_is_a_source_url() {
        let sealed = envelope(ENCRYPTED_URL_MIN_BYTES + 20);
        assert_eq!(
            EncryptedSourceUrl::parse(sealed.clone())
                .expect("an envelope")
                .stored(),
            sealed
        );
        EncryptedSourceUrl::parse(envelope(ENCRYPTED_URL_MIN_BYTES)).expect("nonce and tag only");

        let field = "url_encrypted";
        let refused = |value: &str| EncryptedSourceUrl::parse(value.to_owned()).err();
        assert_eq!(refused(""), Some(DomainViolation::Length { field }));
        assert_eq!(
            refused("enc:v1:\u{0}"),
            Some(DomainViolation::ControlCharacter { field })
        );
        for not_sealed in [
            "https://example.invalid/list.m3u".to_owned(),
            "enc:v1:".to_owned(),
            "enc:v1:not base64!".to_owned(),
            envelope(ENCRYPTED_URL_MIN_BYTES - 1),
            envelope(40).replacen("enc:v1:", "enc:v2:", 1),
            format!(" {}", envelope(40)),
        ] {
            assert_eq!(
                EncryptedSourceUrl::parse(not_sealed).err(),
                Some(DomainViolation::Invariant {
                    rule: "url_encrypted_is_an_envelope"
                })
            );
        }
    }

    #[test]
    fn debug_never_prints_the_url_or_list_text() {
        let sealed = envelope(40);
        let url = EncryptedSourceUrl::parse(sealed.clone()).expect("an envelope");
        assert!(!format!("{url:?}").contains(&sealed[ENCRYPTED_URL_PREFIX.len()..]));
        let request = OfferPageRequest {
            source_id: "s".into(),
            after: Some(OfferPageCursor {
                snapshot_id: "b".into(),
                title_normalized: "private title".into(),
                offer_id: "o".into(),
            }),
            title_prefix: Some("private prefix".into()),
            limit: None,
        };
        assert!(!format!("{request:?}").contains("private"));
    }
}
