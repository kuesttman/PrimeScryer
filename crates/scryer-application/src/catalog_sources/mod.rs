//! PrimeScryer catalog sources: M3U lists read into snapshots of offers.
//!
//! This module holds the pure core of the area: the reason codes, the domain
//! types of the `ps_catalog_*` tables with their write-boundary validation,
//! the normalized offer built from a parser entry, the offer key and snapshot
//! fingerprint, and the credential sanitizer. Nothing here touches the
//! database, the network or a clock. The source of truth is
//! `docs/primescryer/DOMAIN-MODEL.md`.

pub mod builder;
pub mod domain;
pub mod key;
pub mod offer;
pub mod ports;
pub mod refusal;
pub mod secrets;
pub mod write;

pub use builder::{BuildSummary, SnapshotBuilder};
pub use domain::{
    AudioHint, AudioHints, CatalogMatch, CatalogOffer, CatalogReviewDecision, CatalogSnapshot,
    CatalogSource, ComparisonStatus, DomainViolation, MatchCandidate, MatchVerdict, NetworkPolicy,
    OfferKey, OfferKind, RejectionCounts, Resolution, ReviewDecision, SnapshotStatus,
    SourceAdapter, SourceName, SourceOrigin, SyncInterval, SyncOutcome, SyncTrigger, VideoCodec,
};
pub use key::{Admission, KEY_VERSION, PreparedOffer, SnapshotKeys, offer_key};
pub use offer::{EntryRejection, ItemOutcome, NormalizedOffer, normalize_entry, normalize_item};
pub use refusal::CatalogRefusal;
pub use secrets::{
    EntryCredentials, SanitizeOutcome, SanitizedOffer, SecretSanitizer, SourceUrl,
    validate_source_name,
};
pub use write::CatalogOfferWrite;
