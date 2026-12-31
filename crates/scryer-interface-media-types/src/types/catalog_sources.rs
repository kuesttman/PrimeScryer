//! GraphQL catalog source types. A source's URL may carry credentials: it is
//! accepted on input and never returned, encrypted or not; a payload says only
//! whether one is stored. Comparison rows carry the offer's text fields and
//! never anything of its stream URL, which no column stores.

use std::sync::Arc;

use async_graphql::{
    Context, Enum, ID, InputObject, InputValueResult, MaybeUndefined, Scalar, ScalarType,
    SimpleObject, Value,
};
use chrono::{DateTime, Utc};
use scryer_application::catalog_sources::accounts::{
    AccountAddress, AccountInput, AccountKind, AccountUpdate, CatalogSourceAccount,
    ExpirationOrigin, ProviderStatus,
};
use scryer_application::catalog_sources::comparison_ports::{
    ClearOutcome, ComparisonPage, ComparisonPageWarning, ComparisonRow, ComparisonState,
    RecomputeOutcome, SourceComparisonState, VerdictCounts,
};
use scryer_application::catalog_sources::file_analysis::FileReservations;
use scryer_application::catalog_sources::offer_downloads::CatalogAccountTransferStatus;
use scryer_application::catalog_sources::{CatalogRefusal, refusal};
use scryer_application::catalog_sources::{
    CatalogReviewDecision, CatalogSnapshot, CatalogSource, ComparisonStatus, MatchCandidate,
    MatchVerdict, OfferKind, ReviewDecision, SnapshotStatus, SourceOrigin, StartedSync,
    SyncOutcome, SyncTrigger, UploadedBytes,
};

use super::MediaFacetValue;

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

/// How an account receives its playlist address.
#[derive(Enum, Copy, Clone, Eq, PartialEq)]
pub enum CatalogSourceAccountKind {
    /// A locally stored encrypted M3U playlist.
    File,
    /// A direct M3U playlist URL.
    #[graphql(name = "M3U_URL")]
    M3uUrl,
    /// A playlist URL built from Xtream credentials.
    Xtream,
}

impl From<AccountKind> for CatalogSourceAccountKind {
    fn from(value: AccountKind) -> Self {
        match value {
            AccountKind::File => Self::File,
            AccountKind::M3uUrl => Self::M3uUrl,
            AccountKind::Xtream => Self::Xtream,
        }
    }
}

impl From<CatalogSourceAccountKind> for AccountKind {
    fn from(value: CatalogSourceAccountKind) -> Self {
        match value {
            CatalogSourceAccountKind::File => Self::File,
            CatalogSourceAccountKind::M3uUrl => Self::M3uUrl,
            CatalogSourceAccountKind::Xtream => Self::Xtream,
        }
    }
}

/// Who supplied the expiration of an account.
#[derive(Enum, Copy, Clone, Eq, PartialEq)]
pub enum CatalogSourceExpirationOrigin {
    /// Set by the operator.
    Manual,
    /// Reported by the provider.
    Provider,
}

/// Account status reported by the provider.
#[derive(Enum, Copy, Clone, Eq, PartialEq)]
pub enum CatalogSourceAccountProviderStatus {
    /// The provider accepts this account.
    Active,
    /// The subscription has expired.
    Expired,
    /// The provider blocked, disabled or refused the account.
    Blocked,
    /// The provider returned an unrecognized status.
    Unknown,
}

/// Current download usage and provider cooldown for one catalog source account.
#[derive(SimpleObject, Default, Clone)]
pub struct CatalogSourceAccountTransferStatusPayload {
    /// Transfers currently holding a connection slot on this account.
    pub active_transfers: i32,
    /// UTC time when the provider cooldown ends, or null when there is no cooldown.
    pub cooldown_until: Option<DateTime<Utc>>,
    /// Reason code for the current provider cooldown, or null.
    pub cooldown_reason: Option<String>,
}

impl From<CatalogAccountTransferStatus> for CatalogSourceAccountTransferStatusPayload {
    fn from(status: CatalogAccountTransferStatus) -> Self {
        Self {
            active_transfers: status.active_transfers,
            cooldown_until: status.cooldown_until,
            cooldown_reason: status.cooldown_reason.map(str::to_owned),
        }
    }
}

/// One account of a catalog source.
#[derive(SimpleObject, Clone)]
pub struct CatalogSourceAccountPayload {
    /// ID of the account.
    pub id: ID,
    /// Display label of the account.
    pub label: String,
    /// How the account receives its playlist address.
    pub kind: CatalogSourceAccountKind,
    /// Whether an address is stored.
    pub has_url: bool,
    /// Uncompressed playlist size in bytes, for stored files only.
    pub file_size: Option<i32>,
    /// Upload time of the active local playlist.
    pub file_uploaded_at: Option<DateTime<Utc>>,
    /// Expiration instant, or null. Expired accounts are not used.
    pub expires_at: Option<DateTime<Utc>>,
    /// Who supplied the expiration, or null.
    pub expires_origin: Option<CatalogSourceExpirationOrigin>,
    /// Configured simultaneous connection limit for the account.
    pub connections: i32,
    /// Whether the account is enabled for selection.
    pub enabled: bool,
    /// Zero-based priority within the source.
    pub position: i32,
    /// When the account was last checked, or null.
    pub checked_at: Option<DateTime<Utc>>,
    /// Reason code of the last account check, or null.
    pub check_reason: Option<String>,
    /// Last known status from the provider, or null before a successful check.
    pub provider_status: Option<CatalogSourceAccountProviderStatus>,
    /// Expiration reported by the provider, independent of any manual override.
    pub provider_expires_at: Option<DateTime<Utc>>,
    /// Simultaneous connection limit reported by the provider, if known.
    pub provider_connections: Option<i32>,
    /// Connections in use at the provider at the last successful check, if known.
    pub provider_active_connections: Option<i32>,
    /// When the account was created.
    pub created_at: DateTime<Utc>,
    /// When the account was last updated.
    pub updated_at: DateTime<Utc>,
    /// Live download usage and cooldown for this account.
    pub transfer_status: CatalogSourceAccountTransferStatusPayload,
}

impl From<CatalogSourceAccount> for CatalogSourceAccountPayload {
    fn from(account: CatalogSourceAccount) -> Self {
        Self {
            id: ID::from(account.id),
            label: account.label,
            kind: account.kind.into(),
            has_url: account.url.is_some(),
            file_size: account
                .url
                .as_ref()
                .and_then(|url| url.file())
                .map(|f| f.size as i32),
            file_uploaded_at: account
                .url
                .as_ref()
                .and_then(|url| url.file())
                .map(|f| f.uploaded_at),
            expires_at: account.expiration.map(|expiry| expiry.at),
            expires_origin: account.expiration.map(|expiry| match expiry.origin {
                ExpirationOrigin::Manual => CatalogSourceExpirationOrigin::Manual,
                ExpirationOrigin::Provider => CatalogSourceExpirationOrigin::Provider,
            }),
            connections: account.connections,
            enabled: account.enabled,
            position: account.position,
            checked_at: account.checked_at,
            check_reason: if account.kind == AccountKind::File && account.url.is_none() {
                Some(refusal::FILE_UPLOAD_REQUIRED.to_owned())
            } else {
                account.check_reason.map(str::to_owned)
            },
            provider_status: account.provider.map(|info| match info.status {
                ProviderStatus::Active => CatalogSourceAccountProviderStatus::Active,
                ProviderStatus::Expired => CatalogSourceAccountProviderStatus::Expired,
                ProviderStatus::Blocked => CatalogSourceAccountProviderStatus::Blocked,
                ProviderStatus::Unknown => CatalogSourceAccountProviderStatus::Unknown,
            }),
            provider_expires_at: account.provider.and_then(|info| info.expires_at),
            provider_connections: account.provider.and_then(|info| info.connections),
            provider_active_connections: account.provider.and_then(|info| info.active),
            created_at: account.created_at,
            updated_at: account.updated_at,
            transfer_status: CatalogSourceAccountTransferStatusPayload::default(),
        }
    }
}

/// Xtream credentials and server address. The API never returns these values.
#[derive(InputObject)]
pub struct CatalogSourceXtreamInput {
    /// Base URL of the Xtream server, including any port and path prefix.
    #[graphql(secret)]
    pub server: String,
    /// Username of the Xtream account.
    #[graphql(secret)]
    pub username: String,
    /// Password of the Xtream account.
    #[graphql(secret)]
    pub password: String,
}

/// Settings for a new catalog source account.
#[derive(InputObject)]
pub struct CatalogSourceAccountInput {
    /// Display label of the account.
    pub label: String,
    /// How the account receives its playlist address.
    pub kind: CatalogSourceAccountKind,
    /// Playlist URL for M3U_URL. The API never returns it.
    #[graphql(secret)]
    pub url: Option<String>,
    /// Server and credentials for XTREAM. The API never returns them.
    #[graphql(secret)]
    pub xtream: Option<CatalogSourceXtreamInput>,
    /// Single-use analysis ID for XTREAM (ten minutes) or FILE (one hour).
    #[graphql(secret)]
    pub analysis_id: Option<String>,
    /// Expiration instant. Expired accounts are not used.
    pub expires_at: Option<DateTime<Utc>>,
    /// Configured simultaneous connection limit, from 1 to 50.
    #[graphql(default = 1)]
    pub connections: i32,
    /// Whether the account is enabled for selection.
    #[graphql(default = true)]
    pub enabled: bool,
}

impl CatalogSourceAccountInput {
    pub fn into_domain(
        self,
        analyses: &mut FileReservations<'_>,
    ) -> Result<AccountInput, CatalogRefusal> {
        Ok(AccountInput {
            label: self.label,
            kind: self.kind.into(),
            address: account_address(self.kind, self.url, self.xtream, self.analysis_id, analyses)?,
            expires_at: self.expires_at,
            connections: self.connections,
            enabled: self.enabled,
        })
    }
}

/// Settings for editing a catalog source account.
#[derive(InputObject)]
pub struct UpdateCatalogSourceAccountInput {
    /// Display label of the account.
    pub label: String,
    /// How the account receives its playlist address.
    pub kind: CatalogSourceAccountKind,
    /// Replacement playlist URL for M3U_URL. Omit all address fields to keep the saved address.
    #[graphql(secret)]
    pub url: Option<String>,
    /// Replacement Xtream server and credentials. Omit all address fields to keep the saved address.
    #[graphql(secret)]
    pub xtream: Option<CatalogSourceXtreamInput>,
    /// Single-use analysis ID for XTREAM (ten minutes) or FILE (one hour).
    #[graphql(secret)]
    pub analysis_id: Option<String>,
    /// Expiration instant. Omit to keep it, except for provider expiration when replacing the address. Pass null to clear it.
    pub expires_at: MaybeUndefined<DateTime<Utc>>,
    /// Configured simultaneous connection limit, from 1 to 50.
    pub connections: i32,
    /// Whether the account is enabled for selection.
    pub enabled: bool,
}

impl UpdateCatalogSourceAccountInput {
    pub fn into_domain(
        self,
        analyses: &mut FileReservations<'_>,
    ) -> Result<AccountUpdate, CatalogRefusal> {
        Ok(AccountInput {
            label: self.label,
            kind: self.kind.into(),
            address: account_address(self.kind, self.url, self.xtream, self.analysis_id, analyses)?,
            expires_at: match self.expires_at {
                MaybeUndefined::Undefined => None,
                MaybeUndefined::Null => Some(None),
                MaybeUndefined::Value(at) => Some(Some(at)),
            },
            connections: self.connections,
            enabled: self.enabled,
        })
    }
}

fn account_address(
    kind: CatalogSourceAccountKind,
    url: Option<String>,
    xtream: Option<CatalogSourceXtreamInput>,
    analysis_id: Option<String>,
    analyses: &mut FileReservations<'_>,
) -> Result<Option<AccountAddress>, CatalogRefusal> {
    if let Some(id) = analysis_id {
        if kind == CatalogSourceAccountKind::M3uUrl || url.is_some() || xtream.is_some() {
            return Err(CatalogRefusal::new(refusal::ACCOUNT_INPUT_INVALID));
        }
        return analyses.reserve(&id).map(Some);
    }
    match (kind, url, xtream) {
        (_, None, None) => Ok(None),
        (CatalogSourceAccountKind::M3uUrl, Some(url), None) => {
            Ok(Some(AccountAddress::M3uUrl(url)))
        }
        (CatalogSourceAccountKind::Xtream, None, Some(xtream)) => {
            Ok(Some(AccountAddress::Xtream {
                server: xtream.server.into(),
                username: xtream.username.into(),
                password: xtream.password.into(),
            }))
        }
        _ => Err(CatalogRefusal::new(refusal::ACCOUNT_INPUT_INVALID)),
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
    /// Whether acquisition is authorized for this source.
    pub acquisition_enabled: bool,
    /// Maximum simultaneous transfers from this source.
    pub acquisition_connections: i64,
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
    /// Accounts in selection order.
    pub accounts: Vec<CatalogSourceAccountPayload>,
}

impl CatalogSourcePayload {
    pub fn from_domain(source: CatalogSource) -> Self {
        Self {
            id: ID::from(source.id),
            name: source.name.as_str().to_owned(),
            origin: CatalogSourceOriginValue::from_domain(source.origin),
            has_url: source.url_encrypted.is_some(),
            enabled: source.enabled,
            acquisition_enabled: source.acquisition_enabled,
            acquisition_connections: source.acquisition_connections,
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
            accounts: Vec::new(),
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
    /// The comparison state of the active snapshot of each source of the
    /// page, read in one statement for the page and only when selected. A
    /// source with no active snapshot has no entry.
    pub comparisons: Vec<CatalogSourceComparisonPayload>,
}

/// The comparison state of one catalog source's active snapshot, listed
/// with a page of sources.
#[derive(SimpleObject, Clone)]
pub struct CatalogSourceComparisonPayload {
    /// ID of the source.
    pub source_id: ID,
    /// The comparison state of its active snapshot.
    pub comparison: CatalogComparisonStatePayload,
}

impl CatalogSourceComparisonPayload {
    pub fn from_domain(state: SourceComparisonState) -> Self {
        Self {
            source_id: ID::from(state.source_id),
            comparison: CatalogComparisonStatePayload::from_domain(state.state),
        }
    }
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
    /// Legacy address for the first account. Supply either this field or accounts.
    #[graphql(secret)]
    pub url: Option<String>,
    /// Initial accounts, in selection order. Only URL sources have accounts.
    pub accounts: Option<Vec<CatalogSourceAccountInput>>,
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
    /// A new M3U URL for the first account. Omit to keep the stored address.
    #[graphql(secret)]
    pub url: Option<String>,
    /// How often the schedule syncs the source, in seconds.
    pub sync_interval_seconds: i64,
    /// Whether the schedule syncs the source; always false for an uploaded source.
    pub enabled: bool,
}

/// State of the comparison of a catalog source's active snapshot.
#[derive(Enum, Copy, Clone, Eq, PartialEq)]
#[graphql(
    name = "CatalogComparisonStatus",
    rename_items = "SCREAMING_SNAKE_CASE"
)]
pub enum CatalogComparisonStatusValue {
    /// A new round is due; the job starts it on its next tick.
    Pending,
    /// A round is running.
    Running,
    /// The last round finished; counts are valid.
    Complete,
    /// The last round failed; the failure reason code says why.
    Failed,
}

impl CatalogComparisonStatusValue {
    pub fn from_domain(value: ComparisonStatus) -> Self {
        match value {
            ComparisonStatus::Pending => Self::Pending,
            ComparisonStatus::Running => Self::Running,
            ComparisonStatus::Complete => Self::Complete,
            ComparisonStatus::Failed => Self::Failed,
        }
    }
}

/// Verdict of the comparison of one catalog offer with the local catalog.
#[derive(Enum, Copy, Clone, Eq, PartialEq)]
#[graphql(name = "CatalogMatchVerdict", rename_items = "SCREAMING_SNAKE_CASE")]
pub enum CatalogMatchVerdictValue {
    /// The local catalog has a file linked to the target now.
    Owned,
    /// The target exists locally with no linked file now.
    Missing,
    /// Owned, but the offer has a higher resolution class.
    VersionDiffers,
    /// No local title fits the offer, or the operator rejected it.
    NotInCatalog,
    /// Anything else; the reason code says why.
    Uncertain,
}

impl CatalogMatchVerdictValue {
    pub fn from_domain(value: MatchVerdict) -> Self {
        match value {
            MatchVerdict::Owned => Self::Owned,
            MatchVerdict::Missing => Self::Missing,
            MatchVerdict::VersionDiffers => Self::VersionDiffers,
            MatchVerdict::NotInCatalog => Self::NotInCatalog,
            MatchVerdict::Uncertain => Self::Uncertain,
        }
    }

    pub fn into_domain(self) -> MatchVerdict {
        match self {
            Self::Owned => MatchVerdict::Owned,
            Self::Missing => MatchVerdict::Missing,
            Self::VersionDiffers => MatchVerdict::VersionDiffers,
            Self::NotInCatalog => MatchVerdict::NotInCatalog,
            Self::Uncertain => MatchVerdict::Uncertain,
        }
    }
}

/// What a catalog offer is.
#[derive(Enum, Copy, Clone, Eq, PartialEq)]
#[graphql(name = "CatalogOfferKind", rename_items = "SCREAMING_SNAKE_CASE")]
pub enum CatalogOfferKindValue {
    /// A film.
    Movie,
    /// One episode of a series.
    Episode,
    /// Nothing in the entry says, or it names a range of episodes.
    Unknown,
}

impl CatalogOfferKindValue {
    pub fn from_domain(value: OfferKind) -> Self {
        match value {
            OfferKind::Movie => Self::Movie,
            OfferKind::Episode => Self::Episode,
            OfferKind::Unknown => Self::Unknown,
        }
    }
}

/// An operator's decision on a catalog offer key.
#[derive(Enum, Copy, Clone, Eq, PartialEq)]
#[graphql(name = "CatalogOfferDecision", rename_items = "SCREAMING_SNAKE_CASE")]
pub enum CatalogOfferDecisionValue {
    /// The offer is the decided target title, or episode of it.
    Accept,
    /// The offer is not in the local catalog.
    Reject,
    /// Keep the heuristic verdict, out of the plan and the review queue.
    Ignore,
}

impl CatalogOfferDecisionValue {
    pub fn from_domain(value: ReviewDecision) -> Self {
        match value {
            ReviewDecision::Accept => Self::Accept,
            ReviewDecision::Reject => Self::Reject,
            ReviewDecision::Ignore => Self::Ignore,
        }
    }

    pub fn into_domain(self) -> ReviewDecision {
        match self {
            Self::Accept => ReviewDecision::Accept,
            Self::Reject => ReviewDecision::Reject,
            Self::Ignore => ReviewDecision::Ignore,
        }
    }
}

/// Why a comparison page holds no items although the source has offers.
#[derive(Enum, Copy, Clone, Eq, PartialEq)]
#[graphql(
    name = "CatalogComparisonPageWarning",
    rename_items = "SCREAMING_SNAKE_CASE"
)]
pub enum CatalogComparisonPageWarningValue {
    /// The plan lists items only once the comparison is complete.
    ComparisonIncomplete,
}

impl CatalogComparisonPageWarningValue {
    pub fn from_domain(value: ComparisonPageWarning) -> Self {
        match value {
            ComparisonPageWarning::ComparisonIncomplete => Self::ComparisonIncomplete,
        }
    }
}

/// What clearing a decision on a catalog offer key did.
#[derive(Enum, Copy, Clone, Eq, PartialEq)]
#[graphql(
    name = "CatalogDecisionClearResult",
    rename_items = "SCREAMING_SNAKE_CASE"
)]
pub enum CatalogDecisionClearResultValue {
    /// The decision is gone and the comparison is pending again.
    Cleared,
    /// The key had no decision; nothing changed.
    NoDecision,
}

impl CatalogDecisionClearResultValue {
    /// The result of an outcome that is not a refusal; none for a refusal.
    pub fn from_outcome(value: ClearOutcome) -> Option<Self> {
        match value {
            ClearOutcome::Cleared => Some(Self::Cleared),
            ClearOutcome::NoDecision => Some(Self::NoDecision),
            ClearOutcome::NotFound | ClearOutcome::Archived => None,
        }
    }
}

/// What a request to recompute a catalog comparison did.
#[derive(Enum, Copy, Clone, Eq, PartialEq)]
#[graphql(name = "CatalogRecomputeResult", rename_items = "SCREAMING_SNAKE_CASE")]
pub enum CatalogRecomputeResultValue {
    /// The comparison is pending; the job starts a new round on its next tick.
    Requested,
    /// The source has no active snapshot to compare; nothing changed.
    NoActiveSnapshot,
}

impl CatalogRecomputeResultValue {
    /// The result of an outcome that is not a refusal; none for a refusal.
    pub fn from_outcome(value: RecomputeOutcome) -> Option<Self> {
        match value {
            RecomputeOutcome::Requested => Some(Self::Requested),
            RecomputeOutcome::NoActiveSnapshot => Some(Self::NoActiveSnapshot),
            RecomputeOutcome::NotFound | RecomputeOutcome::Archived => None,
        }
    }
}

/// Offers of a complete comparison, per verdict.
#[derive(SimpleObject, Clone)]
pub struct CatalogVerdictCountsPayload {
    /// Owned offers.
    pub owned: i64,
    /// Missing offers.
    pub missing: i64,
    /// Offers owned at a lower resolution class.
    pub version_differs: i64,
    /// Offers not in the local catalog.
    pub not_in_catalog: i64,
    /// Uncertain offers.
    pub uncertain: i64,
    /// Every compared offer.
    pub total: i64,
}

impl CatalogVerdictCountsPayload {
    pub fn from_domain(counts: VerdictCounts) -> Self {
        Self {
            owned: counts.owned,
            missing: counts.missing,
            version_differs: counts.version_differs,
            not_in_catalog: counts.not_in_catalog,
            uncertain: counts.uncertain,
            total: counts.total(),
        }
    }
}

/// The comparison state of a catalog source's active snapshot, read with the
/// page it came with.
#[derive(SimpleObject, Clone)]
pub struct CatalogComparisonStatePayload {
    /// ID of the active snapshot.
    pub snapshot_id: ID,
    /// State of its comparison.
    pub status: CatalogComparisonStatusValue,
    /// Its comparison round, from 0 before the first round.
    pub run: i64,
    /// When its last round completed, or null.
    pub completed_at: Option<DateTime<Utc>>,
    /// Reason code of a failed comparison, or null.
    pub failure_reason: Option<String>,
    /// Offers per verdict, only when the comparison is complete; otherwise
    /// null while they are recomputed.
    pub counts: Option<CatalogVerdictCountsPayload>,
}

impl CatalogComparisonStatePayload {
    pub fn from_domain(state: ComparisonState) -> Self {
        Self {
            snapshot_id: ID::from(state.snapshot_id),
            status: CatalogComparisonStatusValue::from_domain(state.comparison_status),
            run: state.comparison_run,
            completed_at: state.comparison_completed_at,
            failure_reason: state.comparison_failure_reason.map(str::to_owned),
            counts: state.counts.map(CatalogVerdictCountsPayload::from_domain),
        }
    }
}

/// A local title the comparison considered for an offer, with its evidence.
#[derive(SimpleObject, Clone)]
pub struct CatalogMatchCandidatePayload {
    /// ID of the local title.
    pub title_id: ID,
    /// Evidence code that made it a candidate.
    pub reason: String,
    /// Score from 0 to 100.
    pub score: i64,
}

impl CatalogMatchCandidatePayload {
    pub fn from_domain(candidate: MatchCandidate) -> Self {
        Self {
            title_id: ID::from(candidate.title_id),
            reason: candidate.reason,
            score: candidate.score,
        }
    }
}

/// One offer of a catalog source's active snapshot with its comparison: the
/// offer's text fields, never its stream URL.
#[derive(SimpleObject, Clone)]
pub struct CatalogComparisonItemPayload {
    /// ID of the offer.
    pub offer_id: ID,
    /// The offer key, to decide on.
    pub offer_key: String,
    /// What the offer is.
    pub kind: CatalogOfferKindValue,
    /// The offer's title as listed.
    pub title: String,
    /// Year of the offer, or null.
    pub year: Option<i64>,
    /// Season of an episode, or null.
    pub season_number: Option<i64>,
    /// Episode number of an episode, or null.
    pub episode_number: Option<i64>,
    /// Canonical resolution of the offer, such as 1080p, or null.
    pub resolution: Option<String>,
    /// Canonical video codec of the offer, or null.
    pub video_codec: Option<String>,
    /// The verdict.
    pub verdict: CatalogMatchVerdictValue,
    /// Reason code of an uncertain verdict, or null.
    pub reason_code: Option<String>,
    /// Confidence from 0 to 100.
    pub confidence: i64,
    /// ID of the target title, or null.
    pub target_title_id: Option<ID>,
    /// ID of the target episode, or null.
    pub target_episode_id: Option<ID>,
    /// Facet of the target title, or null.
    pub target_facet: Option<MediaFacetValue>,
    /// Up to five candidate titles, by score.
    pub candidates: Vec<CatalogMatchCandidatePayload>,
    /// The decision the round that wrote the row applied, or null. A newer
    /// decision shows here once a later round completes.
    pub applied_decision: Option<CatalogOfferDecisionValue>,
    /// The round that wrote the row; one older than the state's round is
    /// from an earlier round.
    pub comparison_run: i64,
}

impl CatalogComparisonItemPayload {
    pub fn from_domain(row: ComparisonRow) -> Self {
        Self {
            offer_id: ID::from(row.offer_id),
            offer_key: row.offer_key.as_str().to_owned(),
            kind: CatalogOfferKindValue::from_domain(row.kind),
            title: row.title_raw,
            year: row.year,
            season_number: row.season_number,
            episode_number: row.episode_number,
            resolution: row.resolution.map(|value| value.as_str().to_owned()),
            video_codec: row.video_codec.map(|value| value.as_str().to_owned()),
            verdict: CatalogMatchVerdictValue::from_domain(row.verdict),
            reason_code: row.reason_code.map(str::to_owned),
            confidence: row.confidence,
            target_title_id: row.target_title_id.map(ID::from),
            target_episode_id: row.target_episode_id.map(ID::from),
            target_facet: row.target_facet.map(MediaFacetValue::from_domain),
            candidates: row
                .candidates
                .into_iter()
                .map(CatalogMatchCandidatePayload::from_domain)
                .collect(),
            applied_decision: row.decision.map(CatalogOfferDecisionValue::from_domain),
            comparison_run: row.row_run,
        }
    }
}

/// A page of comparison rows of a catalog source's active snapshot, by
/// title, read in one statement with the comparison state.
#[derive(SimpleObject, Clone)]
pub struct CatalogComparisonPagePayload {
    /// The active snapshot's comparison state, or null when the source has
    /// no active snapshot.
    pub comparison: Option<CatalogComparisonStatePayload>,
    /// The rows of the page.
    pub items: Vec<CatalogComparisonItemPayload>,
    /// Cursor of the next page, or null on the last page. A cursor of an
    /// earlier round or snapshot is refused as stale.
    pub next_cursor: Option<String>,
    /// Whether some rows are from an earlier round than the state's.
    pub partial: bool,
    /// Why the page is empty, when it is empty for a reason, or null.
    pub warning: Option<CatalogComparisonPageWarningValue>,
}

impl CatalogComparisonPagePayload {
    pub fn from_domain(page: ComparisonPage, next_cursor: Option<String>) -> Self {
        Self {
            comparison: page.state.map(CatalogComparisonStatePayload::from_domain),
            items: page
                .rows
                .into_iter()
                .map(CatalogComparisonItemPayload::from_domain)
                .collect(),
            next_cursor,
            partial: page.partial,
            warning: page
                .warning
                .map(CatalogComparisonPageWarningValue::from_domain),
        }
    }
}

/// An operator's decision on a catalog offer key. It holds for every offer
/// with the key, in any snapshot of the source.
#[derive(SimpleObject, Clone)]
pub struct CatalogOfferDecisionPayload {
    /// ID of the source.
    pub source_id: ID,
    /// The decided offer key.
    pub offer_key: String,
    /// The decision.
    pub decision: CatalogOfferDecisionValue,
    /// ID of the target title of an accept, or null.
    pub target_title_id: Option<ID>,
    /// ID of the target episode of an accept, or null.
    pub target_episode_id: Option<ID>,
    /// Normalized title of the decided offer.
    pub offer_title: String,
    /// ID of the user who decided.
    pub decided_by_user_id: ID,
    /// When the decision was made.
    pub decided_at: DateTime<Utc>,
}

impl CatalogOfferDecisionPayload {
    pub fn from_domain(decision: CatalogReviewDecision) -> Self {
        Self {
            source_id: ID::from(decision.source_id),
            offer_key: decision.offer_key.as_str().to_owned(),
            decision: CatalogOfferDecisionValue::from_domain(decision.decision),
            target_title_id: decision.target_title_id.map(ID::from),
            target_episode_id: decision.target_episode_id.map(ID::from),
            offer_title: decision.offer_title,
            decided_by_user_id: ID::from(decision.decided_by_user_id),
            decided_at: decision.decided_at,
        }
    }
}

/// A page of a catalog source's decisions, newest first.
#[derive(SimpleObject, Clone)]
pub struct CatalogOfferDecisionPagePayload {
    /// The decisions of the page.
    pub items: Vec<CatalogOfferDecisionPayload>,
    /// Cursor of the next page, or null on the last page.
    pub next_cursor: Option<String>,
}
