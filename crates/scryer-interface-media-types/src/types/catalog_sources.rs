//! GraphQL catalog source types. A source's URL may carry credentials: it is
//! accepted on input and never returned, encrypted or not; a payload says only
//! whether one is stored.

use std::sync::Arc;

use async_graphql::{
    Context, Enum, ID, InputObject, InputValueResult, Scalar, ScalarType, SimpleObject, Value,
};
use chrono::{DateTime, Utc};
use scryer_application::catalog_sources::{
    CatalogSnapshot, CatalogSource, SnapshotStatus, SourceOrigin, StartedSync, SyncOutcome,
    SyncTrigger, UploadedBytes,
};

/// The value GraphQL multipart puts in a variable that carries a file.
const MULTIPART_FILE_PREFIX: &str = "#__graphql_file__:";

/// A catalog list uploaded through GraphQL multipart. Any value is accepted
/// here and checked by [`CatalogListUpload::bytes`], so a value that names no
/// file of the request is refused with a reason instead of failing the
/// request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CatalogListUpload(Option<usize>);

/// A catalog list supplied through GraphQL multipart upload.
#[Scalar(name = "CatalogListUpload")]
impl ScalarType for CatalogListUpload {
    fn parse(value: Value) -> InputValueResult<Self> {
        let index = match &value {
            Value::String(text) => text
                .strip_prefix(MULTIPART_FILE_PREFIX)
                .and_then(|index| index.parse::<usize>().ok()),
            _ => None,
        };
        Ok(Self(index))
    }

    fn to_value(&self) -> Value {
        Value::Null
    }
}

impl CatalogListUpload {
    /// The bytes of the file this value names, shared with the request; none
    /// when it names no file of the request.
    pub fn bytes(&self, ctx: &Context<'_>) -> Option<UploadedBytes> {
        let upload = ctx.query_env.uploads.get(self.0?)?;
        // The multipart files stay in memory (async-graphql without its
        // `tempfile` feature), so this shares them instead of copying.
        Some(Arc::new(upload.content.clone()))
    }
}

/// Where a catalog source reads its list from.
#[derive(Enum, Copy, Clone, Eq, PartialEq)]
#[graphql(name = "CatalogSourceOrigin", rename_items = "SCREAMING_SNAKE_CASE")]
pub enum CatalogSourceOriginValue {
    /// A URL fetched on schedule or on demand.
    Url,
    /// Lists the operator uploads.
    Upload,
}

impl CatalogSourceOriginValue {
    pub fn from_domain(value: SourceOrigin) -> Self {
        match value {
            SourceOrigin::Url => Self::Url,
            SourceOrigin::Upload => Self::Upload,
        }
    }
}

/// How the last sync of a catalog source ended.
#[derive(Enum, Copy, Clone, Eq, PartialEq)]
#[graphql(name = "CatalogSyncOutcome", rename_items = "SCREAMING_SNAKE_CASE")]
pub enum CatalogSyncOutcomeValue {
    /// A snapshot was activated.
    Activated,
    /// The sync failed; the reason code says why.
    Failed,
}

impl CatalogSyncOutcomeValue {
    pub fn from_domain(value: SyncOutcome) -> Self {
        match value {
            SyncOutcome::Activated => Self::Activated,
            SyncOutcome::Failed => Self::Failed,
        }
    }
}

/// Life cycle of a catalog snapshot.
#[derive(Enum, Copy, Clone, Eq, PartialEq)]
#[graphql(name = "CatalogSnapshotStatus", rename_items = "SCREAMING_SNAKE_CASE")]
pub enum CatalogSnapshotStatusValue {
    /// Being written by a sync.
    Building,
    /// The snapshot the source currently offers.
    Active,
    /// Replaced by a newer active snapshot.
    Superseded,
    /// The sync failed or was interrupted.
    Failed,
}

impl CatalogSnapshotStatusValue {
    pub fn from_domain(value: SnapshotStatus) -> Self {
        match value {
            SnapshotStatus::Building => Self::Building,
            SnapshotStatus::Active => Self::Active,
            SnapshotStatus::Superseded => Self::Superseded,
            SnapshotStatus::Failed => Self::Failed,
        }
    }
}

/// What started a catalog sync.
#[derive(Enum, Copy, Clone, Eq, PartialEq)]
#[graphql(name = "CatalogSyncTrigger", rename_items = "SCREAMING_SNAKE_CASE")]
pub enum CatalogSyncTriggerValue {
    /// The scheduled job.
    Schedule,
    /// An operator's sync request.
    Manual,
    /// An upload.
    Upload,
}

impl CatalogSyncTriggerValue {
    pub fn from_domain(value: SyncTrigger) -> Self {
        match value {
            SyncTrigger::Schedule => Self::Schedule,
            SyncTrigger::Manual => Self::Manual,
            SyncTrigger::Upload => Self::Upload,
        }
    }
}

/// A catalog source. Its URL is never returned.
#[derive(SimpleObject, Clone)]
pub struct CatalogSourcePayload {
    /// ID of the source.
    pub id: ID,
    /// Display name.
    pub name: String,
    /// Where the list comes from.
    pub origin: CatalogSourceOriginValue,
    /// Whether a URL is stored. The URL itself is never returned.
    pub has_url: bool,
    /// Whether the schedule syncs the source; always false for an uploaded source.
    pub enabled: bool,
    /// How often the schedule syncs the source, in seconds.
    pub sync_interval_seconds: i64,
    /// When the schedule next syncs the source, or null.
    pub next_sync_at: Option<DateTime<Utc>>,
    /// When the last sync ended, or null.
    pub last_sync_at: Option<DateTime<Utc>>,
    /// How the last sync ended, or null.
    pub last_sync_outcome: Option<CatalogSyncOutcomeValue>,
    /// Reason code of the last failed sync, or null.
    pub last_sync_reason: Option<String>,
    /// Generation of the last sync's snapshot, or null.
    pub last_sync_generation: Option<i64>,
    /// Entries the last sync accepted, or null.
    pub last_sync_entries_accepted: Option<i64>,
    /// Entries the last sync rejected, or null.
    pub last_sync_entries_rejected: Option<i64>,
    /// When the source was archived, or null.
    pub archived_at: Option<DateTime<Utc>>,
    /// When the source was created.
    pub created_at: DateTime<Utc>,
    /// When the source's settings last changed.
    pub updated_at: DateTime<Utc>,
}

impl CatalogSourcePayload {
    pub fn from_domain(source: CatalogSource) -> Self {
        Self {
            id: ID::from(source.id),
            name: source.name.as_str().to_owned(),
            origin: CatalogSourceOriginValue::from_domain(source.origin),
            has_url: source.url_encrypted.is_some(),
            enabled: source.enabled,
            sync_interval_seconds: source.sync_interval.seconds(),
            next_sync_at: source.next_sync_at,
            last_sync_at: source.last_sync_at,
            last_sync_outcome: source
                .last_sync_outcome
                .map(CatalogSyncOutcomeValue::from_domain),
            last_sync_reason: source.last_sync_reason.map(str::to_owned),
            last_sync_generation: source.last_sync_generation,
            last_sync_entries_accepted: source.last_sync_entries_accepted,
            last_sync_entries_rejected: source.last_sync_entries_rejected,
            archived_at: source.archived_at,
            created_at: source.created_at,
            updated_at: source.updated_at,
        }
    }
}

/// A page of catalog sources, by name.
#[derive(SimpleObject, Clone)]
pub struct CatalogSourcePagePayload {
    /// The sources of the page.
    pub items: Vec<CatalogSourcePayload>,
    /// Cursor of the next page, or null on the last page.
    pub next_cursor: Option<String>,
}

/// How many entries of a snapshot one reason rejected or redacted.
#[derive(SimpleObject, Clone)]
pub struct CatalogRejectionCountPayload {
    /// The reason code.
    pub code: String,
    /// Entries it counts.
    pub count: i64,
}

/// One snapshot of a catalog source: the list one sync read.
#[derive(SimpleObject, Clone)]
pub struct CatalogSnapshotPayload {
    /// ID of the snapshot.
    pub id: ID,
    /// ID of the source.
    pub source_id: ID,
    /// Generation within the source, from 1.
    pub generation: i64,
    /// Where the snapshot is in its life cycle.
    pub status: CatalogSnapshotStatusValue,
    /// What started the sync.
    pub trigger: CatalogSyncTriggerValue,
    /// Reason code of a failed snapshot, or null.
    pub failure_reason: Option<String>,
    /// Entries read.
    pub entries_read: i64,
    /// Entries accepted.
    pub entries_accepted: i64,
    /// Entries rejected.
    pub entries_rejected: i64,
    /// Entries repeated within the list.
    pub duplicate_entries: i64,
    /// Bytes read.
    pub bytes_read: i64,
    /// Rejections and redactions by reason code.
    pub rejections: Vec<CatalogRejectionCountPayload>,
    /// When the sync started.
    pub started_at: DateTime<Utc>,
    /// When the sync ended, or null.
    pub completed_at: Option<DateTime<Utc>>,
    /// When the snapshot became active, or null.
    pub activated_at: Option<DateTime<Utc>>,
    /// When a newer snapshot replaced it, or null.
    pub superseded_at: Option<DateTime<Utc>>,
}

impl CatalogSnapshotPayload {
    pub fn from_domain(snapshot: CatalogSnapshot) -> Self {
        Self {
            id: ID::from(snapshot.id),
            source_id: ID::from(snapshot.source_id),
            generation: snapshot.generation,
            status: CatalogSnapshotStatusValue::from_domain(snapshot.status),
            trigger: CatalogSyncTriggerValue::from_domain(snapshot.trigger),
            failure_reason: snapshot.failure_reason.map(str::to_owned),
            entries_read: snapshot.entries_read,
            entries_accepted: snapshot.entries_accepted,
            entries_rejected: snapshot.entries_rejected,
            duplicate_entries: snapshot.duplicate_entries,
            bytes_read: snapshot.bytes_read,
            rejections: snapshot
                .rejections
                .iter()
                .map(|(code, count)| CatalogRejectionCountPayload {
                    code: code.to_owned(),
                    count,
                })
                .collect(),
            started_at: snapshot.started_at,
            completed_at: snapshot.completed_at,
            activated_at: snapshot.activated_at,
            superseded_at: snapshot.superseded_at,
        }
    }
}

/// A page of a catalog source's snapshots, newest first.
#[derive(SimpleObject, Clone)]
pub struct CatalogSnapshotPagePayload {
    /// The snapshots of the page.
    pub items: Vec<CatalogSnapshotPayload>,
    /// Cursor of the next page, or null on the last page.
    pub next_cursor: Option<String>,
}

/// A sync that started: its snapshot is claimed and the list is read in the
/// background. Follow the snapshot for the outcome.
#[derive(SimpleObject, Clone)]
pub struct CatalogSyncStartedPayload {
    /// ID of the source.
    pub source_id: ID,
    /// ID of the snapshot the sync writes.
    pub snapshot_id: ID,
    /// Generation of that snapshot.
    pub generation: i64,
    /// Status of the snapshot when the sync was accepted.
    pub status: CatalogSnapshotStatusValue,
}

impl CatalogSyncStartedPayload {
    pub fn from_started(started: &StartedSync) -> Self {
        Self {
            source_id: ID::from(started.source_id.clone()),
            snapshot_id: ID::from(started.snapshot_id.clone()),
            generation: started.generation,
            status: CatalogSnapshotStatusValue::Building,
        }
    }
}

/// A new catalog source.
#[derive(InputObject)]
pub struct CreateCatalogSourceInput {
    /// Display name.
    pub name: String,
    /// Where the list comes from.
    pub origin: CatalogSourceOriginValue,
    /// The list's URL, for a URL source only. It is stored encrypted and never returned.
    #[graphql(secret)]
    pub url: Option<String>,
    /// How often the schedule syncs the source, in seconds; the default when omitted.
    pub sync_interval_seconds: Option<i64>,
    /// Whether the schedule syncs the source; defaults to true. An uploaded
    /// source is always stored disabled.
    pub enabled: Option<bool>,
}

/// New settings of a catalog source.
#[derive(InputObject)]
pub struct UpdateCatalogSourceInput {
    /// ID of the source.
    pub id: ID,
    /// Display name.
    pub name: String,
    /// A new URL; omitted keeps the stored one. It is stored encrypted and never returned.
    #[graphql(secret)]
    pub url: Option<String>,
    /// How often the schedule syncs the source, in seconds.
    pub sync_interval_seconds: i64,
    /// Whether the schedule syncs the source; always false for an uploaded source.
    pub enabled: bool,
}
