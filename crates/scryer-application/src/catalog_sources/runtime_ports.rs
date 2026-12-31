//! Ports the catalog source services need besides the store: the cipher of
//! the source URL, the events they emit and the clock they read.
//!
//! The application cannot depend on the at-rest encryption crate, so the URL
//! is sealed and opened through [`SourceUrlCipher`], which the assembly
//! implements over the same key and helper as every other configuration
//! secret. Events go out through [`CatalogSourceEvents`] only after the
//! transaction that justifies them committed; their payload holds ids,
//! generations, counts and codes, never a URL, a name or a title.

use std::fmt;

use async_trait::async_trait;
use chrono::{DateTime, Utc};

use super::comparison_ports::VerdictCounts;
use super::domain::{OfferKey, ReviewDecision};
use super::ports::EncryptedSourceUrl;
use super::refusal::CatalogRefusal;
use super::secrets::SourceUrl;

/// Seals and opens the source URL with the instance's at-rest key.
pub trait SourceUrlCipher: Send + Sync {
    /// Local encrypted playlist storage, when configured by the runtime.
    fn file_vault(&self) -> Result<super::stored_files::FileVault, CatalogRefusal> {
        Err(CatalogRefusal::new(
            super::refusal::ENCRYPTION_KEY_UNAVAILABLE,
        ))
    }

    /// Encrypts the URL. Without a key, nothing is sealed:
    /// `CATALOG_SOURCE_ENCRYPTION_KEY_UNAVAILABLE`.
    fn encrypt(&self, url: &SourceUrl) -> Result<EncryptedSourceUrl, CatalogRefusal>;

    /// Decrypts a stored URL. Without a key,
    /// `CATALOG_SOURCE_ENCRYPTION_KEY_UNAVAILABLE`; with a key that does not
    /// open the value (another key sealed it, or it is damaged),
    /// `CATALOG_SOURCE_URL_UNREADABLE`; a value that opens to a URL that is
    /// not acceptable is refused with that URL's code.
    fn decrypt(&self, url: &EncryptedSourceUrl) -> Result<SourceUrl, CatalogRefusal>;
}

/// What happened to a source's configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceChange {
    /// The source was created.
    Created,
    /// Its settings were edited.
    Edited,
    /// It was archived.
    Archived,
    /// It was unarchived.
    Unarchived,
}

impl SourceChange {
    /// Stable name of the change.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Created => "created",
            Self::Edited => "edited",
            Self::Archived => "archived",
            Self::Unarchived => "unarchived",
        }
    }
}

/// An event of the area (DOMAIN-MODEL section 14). Only ids, generations,
/// counts and codes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CatalogSourceEvent {
    /// `CatalogSourceChanged`: a source was created, edited, archived or
    /// unarchived.
    Changed {
        /// The source.
        source_id: String,
        /// What changed.
        change: SourceChange,
    },
    /// `CatalogSourceSnapshotActivated`: a sync activated its snapshot.
    SnapshotActivated {
        /// The source.
        source_id: String,
        /// The activated snapshot.
        snapshot_id: String,
        /// Its generation.
        generation: i64,
        /// Entries it accepted.
        entries_accepted: i64,
        /// Entries it rejected.
        entries_rejected: i64,
    },
    /// `CatalogSourceSyncFailed`: a sync failed its own snapshot.
    SyncFailed {
        /// The source.
        source_id: String,
        /// The failed snapshot.
        snapshot_id: String,
        /// Its generation.
        generation: i64,
        /// The reason code.
        reason: &'static str,
    },
    /// `CatalogSourceComparisonCompleted`: a comparison round of the active
    /// snapshot closed as `complete`.
    ComparisonCompleted {
        /// The source.
        source_id: String,
        /// The compared snapshot.
        snapshot_id: String,
        /// The round.
        run: i64,
        /// Offers per verdict.
        counts: VerdictCounts,
    },
    /// `CatalogSourceDecisionChanged`: the operator decided on an offer key
    /// or cleared the decision.
    DecisionChanged {
        /// The source.
        source_id: String,
        /// The decided key.
        offer_key: OfferKey,
        /// The decision now stored; none once it was cleared.
        decision: Option<ReviewDecision>,
    },
}

/// Where the area's events go. Called only after the transaction behind the
/// event committed, and only when its compare-and-set took.
#[async_trait]
pub trait CatalogSourceEvents: Send + Sync {
    /// Publishes one event. Publishing never fails the operation that caused
    /// it: an implementation keeps its own errors.
    async fn publish(&self, event: CatalogSourceEvent);
}

/// Drops every event, for a runtime whose events nobody reads. The assembly
/// installs [`super::events::DomainCatalogSourceEvents`] instead.
#[derive(Debug, Clone, Copy, Default)]
pub struct NullCatalogSourceEvents;

#[async_trait]
impl CatalogSourceEvents for NullCatalogSourceEvents {
    async fn publish(&self, _event: CatalogSourceEvent) {}
}

/// The clock the services read. Stores never read the time: the services
/// pass it in.
pub trait CatalogClock: Send + Sync {
    /// Now.
    fn now(&self) -> DateTime<Utc>;
}

/// The system clock.
#[derive(Clone, Copy, Default)]
pub struct SystemCatalogClock;

impl fmt::Debug for SystemCatalogClock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SystemCatalogClock")
    }
}

impl CatalogClock for SystemCatalogClock {
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }
}
