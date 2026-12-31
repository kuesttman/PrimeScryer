//! PrimeScryer catalog sources: M3U lists read into snapshots of offers.
//!
//! This module holds the pure core of the area: the reason codes, the domain
//! types of the `ps_catalog_*` tables with their write-boundary validation,
//! the normalized offer built from a parser entry, the offer key and snapshot
//! fingerprint, the credential sanitizer, and the pure comparison of an offer
//! with the local catalog facts gathered for it. Nothing in that core touches
//! the database, the network or a clock. Around it, the services over ports:
//! sources, the sync, the list fetcher, the comparison and decisions, and
//! the scheduled job. The source of
//! truth is `docs/primescryer/DOMAIN-MODEL.md`.

mod account_check;
pub mod accounts;
pub mod builder;
pub mod compare;
pub mod compare_phase;
pub mod comparison_ports;
pub mod comparison_service;
pub mod domain;
pub mod events;
pub mod fetch;
pub mod file_analysis;
mod file_blocks;
pub mod job;
pub mod key;
pub mod local_facts;
pub mod numbering_passes;
pub mod offer;
pub mod offer_downloads;
pub mod offer_filename;
pub mod offer_resolution;
mod offer_submission;
pub mod ports;
pub mod refusal;
pub mod runtime;
pub mod runtime_ports;
pub mod secrets;
pub mod source_service;
pub mod stored_files;
pub mod sync_service;
pub mod write;

pub use builder::{BuildSummary, SnapshotBuilder};
pub use compare::{
    CATALOG_COMPARE_V1, CATALOG_COMPARE_V2, CATALOG_COMPARE_V3, CompareOffer, ComparePolicy,
    ImdbKeys, ImdbRelation, LocalEpisode, LocalFacts, LocalFactsError, LocalTitle, LocalTitleKind,
    MatchOutcome, OfferDecision, POLICY_VERSION, Possession, TITLES_PER_KEY_CAP, compare,
    resolution_class,
};
pub use domain::{
    AudioHint, AudioHints, CatalogMatch, CatalogOffer, CatalogReviewDecision, CatalogSnapshot,
    CatalogSource, ComparisonStatus, DomainViolation, MatchCandidate, MatchVerdict, NetworkPolicy,
    OfferKey, OfferKind, RejectionCounts, Resolution, ReviewDecision, SnapshotStatus,
    SourceAdapter, SourceName, SourceOrigin, SyncInterval, SyncOutcome, SyncTrigger, VideoCodec,
};
pub use key::{Admission, KEY_VERSION, PreparedOffer, SnapshotKeys, offer_key};
pub use local_facts::{
    AcceptedTarget, LOCAL_FACTS_BATCH_MAX, LocalFactsCollectError, LocalFactsCollector,
    LocalFactsRequest, UNNUMBERED_EPISODE,
};
pub use offer::{EntryRejection, ItemOutcome, NormalizedOffer, normalize_entry, normalize_item};
pub use offer_submission::CatalogOfferDownloadResult;
pub use refusal::CatalogRefusal;
pub use secrets::{
    EntryCredentials, SanitizeOutcome, SanitizedOffer, SecretSanitizer, SourceUrl,
    validate_source_name,
};
pub use write::CatalogOfferWrite;

pub use compare_phase::{COMPARE_OFFER_BUDGET, CatalogComparisonPhase, ComparisonPhasePorts};
pub use comparison_service::{CatalogComparisonService, ComparisonServicePorts, DecideInput};
pub use events::DomainCatalogSourceEvents;
pub use fetch::{
    CatalogListBody, CatalogListFetcher, FetchLimits, HttpCatalogListFetcher, MAX_UPLOAD_BYTES,
    UploadedBytes,
};
pub use job::{CatalogSourceJob, CatalogSourceJobReport};
pub use numbering_passes::{CatalogNumberingPasses, NumberingPass};
pub use runtime::CatalogSourcesRuntime;
pub use runtime_ports::{
    CatalogClock, CatalogSourceEvent, CatalogSourceEvents, NullCatalogSourceEvents, SourceChange,
    SourceUrlCipher, SystemCatalogClock,
};
pub use source_service::{
    CatalogSourceService, EditSourceInput, NewSourceInput, NewSourceOrigin, SourceUrlInput,
};
pub use sync_service::{
    CatalogSourceSyncService, StartedSync, SyncInput, SyncLimits, SyncRunOutcome, SyncStart,
};
pub use tokio_util::sync::CancellationToken;
