use async_graphql::{
    Context, Enum, ID, InputObject, InputValueError, InputValueResult, Object, Result as GqlResult,
    Scalar, ScalarType, SimpleObject, Value,
};
use chrono::{DateTime, Utc};
use scryer_application::acquisition_sources::{
    AcquisitionSource, IndexerSourceConfig, IndexerSourceEdit, SourceKind, SourceLimits,
    SourceRevision, SourceSearchType, SourceTestProjection, SourceTestResult, SourceTestStatus,
};
use scryer_domain::AppPermission::ManageSystemSettings;
use scryer_interface_core::{
    actor_from_ctx, app_from_ctx, require_config_app_permission, to_gql_error,
};
use scryer_interface_media::types::Long;

#[derive(Clone, Copy, Enum, Eq, PartialEq)]
/// Protocol of a native acquisition indexer.
enum AcquisitionSourceKind {
    /// Torznab torrent indexer.
    Torznab,
    /// Newznab Usenet indexer.
    Newznab,
}

/// A write-only indexer endpoint or credential.
struct AcquisitionSourceConnectionValue(String);

/// A write-only indexer endpoint or credential.
#[Scalar]
impl ScalarType for AcquisitionSourceConnectionValue {
    fn parse(value: Value) -> InputValueResult<Self> {
        match value {
            Value::String(value) => Ok(Self(value)),
            _ => Err(InputValueError::custom("Expected a connection string")),
        }
    }

    fn to_value(&self) -> Value {
        Value::Null
    }
}

#[derive(InputObject)]
/// Usage limits for future acquisition from a source.
struct AcquisitionSourceLimitsInput {
    /// Maximum requests per window. Set together with windowSeconds.
    request_limit: Option<i32>,
    /// Request window in seconds. Set together with requestLimit.
    window_seconds: Option<i32>,
    /// Maximum concurrent requests. Omit for no source concurrency limit.
    max_in_flight: Option<i32>,
}

impl From<AcquisitionSourceLimitsInput> for SourceLimits {
    fn from(value: AcquisitionSourceLimitsInput) -> Self {
        Self {
            request_limit: value.request_limit,
            window_seconds: value.window_seconds,
            max_in_flight: value.max_in_flight,
        }
    }
}

#[derive(InputObject)]
/// Configuration of a source with a new inactive native indexer.
struct CreateAcquisitionSourceInput {
    /// Provider protocol.
    kind: AcquisitionSourceKind,
    /// Name in the native indexer settings.
    name: String,
    /// Base endpoint without credentials, query parameters or fragment.
    #[graphql(secret)]
    base_url: AcquisitionSourceConnectionValue,
    /// Write-only provider API key.
    #[graphql(secret)]
    api_key: Option<AcquisitionSourceConnectionValue>,
    /// Native download client to associate with the indexer.
    download_client_id: Option<ID>,
    /// Source limits. Omit for no additional limits.
    limits: Option<AcquisitionSourceLimitsInput>,
}

#[derive(InputObject)]
/// Patch a source. Native fields can be edited for inactive unmanaged indexers.
struct UpdateAcquisitionSourceInput {
    /// New native indexer name. Omit to keep the current name.
    name: Option<String>,
    /// New endpoint. Changing its origin clears omitted connection settings.
    #[graphql(secret)]
    base_url: Option<AcquisitionSourceConnectionValue>,
    /// Replacement API key. An empty string clears an optional key.
    #[graphql(secret)]
    api_key: Option<AcquisitionSourceConnectionValue>,
    /// Replace source limits. An empty object clears all source limits.
    limits: Option<AcquisitionSourceLimitsInput>,
}

#[derive(InputObject)]
/// Source identity and revision observed before reordering.
struct AcquisitionSourceRevisionInput {
    /// Source to move.
    id: ID,
    /// Revision from the latest list.
    revision: Long,
}

#[derive(Clone, Copy, Enum, Eq, PartialEq)]
/// Outcome of the last capabilities request.
enum AcquisitionSourceTestStatus {
    /// The provider returned a valid capabilities document.
    Reachable,
    /// The provider rejected the credential.
    CredentialRejected,
    /// The endpoint did not respond successfully within the probe budget.
    Unreachable,
    /// The response did not contain valid capabilities.
    InvalidResponse,
    /// A local indexer limit or the provider refused the request.
    RateLimited,
}

#[derive(Clone, Copy, Enum, Eq, PartialEq)]
/// Search mode advertised as available by the provider.
enum AcquisitionSourceSearchType {
    /// General search.
    General,
    /// TV search.
    Tv,
    /// Movie search.
    Movie,
    /// Music search.
    Music,
    /// Audio search.
    Audio,
    /// Book search.
    Book,
}

#[derive(SimpleObject)]
/// Redacted result of an explicit capabilities request.
struct AcquisitionSourceTestPayload {
    /// Outcome of the probe.
    status: AcquisitionSourceTestStatus,
    /// Elapsed probe time in milliseconds.
    duration_ms: i32,
    /// When the outcome was obtained.
    tested_at: DateTime<Utc>,
    /// Numeric category IDs when the provider advertises them.
    category_ids: Option<Vec<i32>>,
    /// Available search modes when the provider advertises them.
    search_types: Option<Vec<AcquisitionSourceSearchType>>,
}

impl From<SourceTestResult> for AcquisitionSourceTestPayload {
    fn from(value: SourceTestResult) -> Self {
        Self {
            status: match value.status {
                SourceTestStatus::Reachable => AcquisitionSourceTestStatus::Reachable,
                SourceTestStatus::CredentialRejected => {
                    AcquisitionSourceTestStatus::CredentialRejected
                }
                SourceTestStatus::Unreachable => AcquisitionSourceTestStatus::Unreachable,
                SourceTestStatus::InvalidResponse => AcquisitionSourceTestStatus::InvalidResponse,
                SourceTestStatus::RateLimited => AcquisitionSourceTestStatus::RateLimited,
            },
            duration_ms: value.duration_ms,
            tested_at: value.tested_at,
            category_ids: value.capabilities.category_ids,
            search_types: value.capabilities.search_types.map(|types| {
                types
                    .into_iter()
                    .map(|kind| match kind {
                        SourceSearchType::General => AcquisitionSourceSearchType::General,
                        SourceSearchType::Tv => AcquisitionSourceSearchType::Tv,
                        SourceSearchType::Movie => AcquisitionSourceSearchType::Movie,
                        SourceSearchType::Music => AcquisitionSourceSearchType::Music,
                        SourceSearchType::Audio => AcquisitionSourceSearchType::Audio,
                        SourceSearchType::Book => AcquisitionSourceSearchType::Book,
                    })
                    .collect()
            }),
        }
    }
}

#[derive(SimpleObject)]
/// Acquisition source and its public native indexer settings.
struct AcquisitionSourcePayload {
    /// Source ID.
    id: ID,
    /// Provider protocol.
    kind: AcquisitionSourceKind,
    /// ID of the native indexer.
    native_ref: ID,
    /// Current native indexer name, if it is available.
    name: Option<String>,
    /// Eligibility for future acquisition.
    enabled: bool,
    /// Preference position. Lower positions come first.
    position: Long,
    /// Source request limit per window.
    request_limit: Option<i32>,
    /// Duration of the source request window in seconds.
    window_seconds: Option<i32>,
    /// Source concurrent request limit.
    max_in_flight: Option<i32>,
    /// Minimum interval between native indexer requests in seconds.
    native_rate_limit_seconds: Option<Long>,
    /// Burst allowance of the native indexer.
    native_rate_limit_burst: Option<Long>,
    /// Native sustained query limit per minute.
    native_max_queries_per_minute: Option<Long>,
    /// Native request limit per UTC calendar month.
    native_max_requests_per_month: Option<Long>,
    /// Native grab limit per UTC calendar month.
    native_max_grabs_per_month: Option<Long>,
    /// Associated native download client ID, if configured.
    download_client_id: Option<ID>,
    /// Revision used for conditional reordering.
    revision: Long,
    /// Time of the last explicit connection test, if recorded.
    tested_at: Option<DateTime<Utc>>,
    /// Stable result code of the last explicit connection test, if recorded.
    test_reason: Option<String>,
    /// Last explicit connection test for the current native indexer settings.
    last_test: Option<AcquisitionSourceTestPayload>,
    /// Stable code explaining why the native indexer is unavailable.
    reason: Option<String>,
}

impl From<AcquisitionSource> for AcquisitionSourcePayload {
    fn from(value: AcquisitionSource) -> Self {
        Self {
            id: value.id.into(),
            kind: match value.kind {
                SourceKind::Torznab => AcquisitionSourceKind::Torznab,
                SourceKind::Newznab => AcquisitionSourceKind::Newznab,
            },
            native_ref: value.native_ref.into(),
            name: value.name,
            enabled: value.enabled,
            position: value.position.into(),
            request_limit: value.limits.request_limit,
            window_seconds: value.limits.window_seconds,
            max_in_flight: value.limits.max_in_flight,
            native_rate_limit_seconds: value.native_rate_limit_seconds.map(Into::into),
            native_rate_limit_burst: value.native_rate_limit_burst.map(Into::into),
            native_max_queries_per_minute: value.native_max_queries_per_minute.map(Into::into),
            native_max_requests_per_month: value.native_max_requests_per_month.map(Into::into),
            native_max_grabs_per_month: value.native_max_grabs_per_month.map(Into::into),
            download_client_id: value.download_client_id.map(Into::into),
            revision: value.revision.into(),
            tested_at: value.tested_at,
            test_reason: value.test_reason,
            last_test: value.last_test.map(Into::into),
            reason: value.reason.map(str::to_owned),
        }
    }
}

#[derive(SimpleObject)]
/// One page of acquisition sources in preference order.
struct AcquisitionSourcePagePayload {
    /// Sources on this page.
    nodes: Vec<AcquisitionSourcePayload>,
    /// Whether further sources follow this page.
    has_more: bool,
}

#[derive(Default)]
pub struct AcquisitionSourceQueries;

#[Object]
impl AcquisitionSourceQueries {
    /// List acquisition sources in preference order.
    async fn acquisition_sources(
        &self,
        ctx: &Context<'_>,
        #[graphql(default = 50, desc = "Page size, clamped to 1 through 100.")] first: i32,
        #[graphql(default = 0, desc = "Number of sources to skip.")] offset: i32,
    ) -> GqlResult<AcquisitionSourcePagePayload> {
        let nodes = ctx.look_ahead().field("nodes");
        let last_test = nodes.field("lastTest");
        let tests =
            if last_test.field("categoryIds").exists() || last_test.field("searchTypes").exists() {
                SourceTestProjection::Capabilities
            } else if last_test.exists()
                || nodes.field("testedAt").exists()
                || nodes.field("testReason").exists()
            {
                SourceTestProjection::Summary
            } else {
                SourceTestProjection::Omit
            };
        let page = app_from_ctx(ctx)?
            .acquisition_sources(&actor_from_ctx(ctx)?, first, offset, tests)
            .await
            .map_err(to_gql_error)?;
        Ok(AcquisitionSourcePagePayload {
            nodes: page.nodes.into_iter().map(Into::into).collect(),
            has_more: page.has_more,
        })
    }
}

#[derive(Default)]
pub struct AcquisitionSourceMutations;

#[Object]
impl AcquisitionSourceMutations {
    /// Create a source and an inactive native indexer.
    async fn create_acquisition_source(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "Provider configuration and optional source limits.")]
        input: CreateAcquisitionSourceInput,
    ) -> GqlResult<AcquisitionSourcePayload> {
        let actor = require_config_app_permission(ctx, ManageSystemSettings).await?;
        let kind = match input.kind {
            AcquisitionSourceKind::Torznab => SourceKind::Torznab,
            AcquisitionSourceKind::Newznab => SourceKind::Newznab,
        };
        app_from_ctx(ctx)?
            .create_acquisition_source(
                &actor,
                kind,
                IndexerSourceConfig {
                    name: input.name,
                    base_url: input.base_url.0,
                    api_key: input.api_key.map(|key| key.0),
                    download_client_id: input.download_client_id.map(|id| id.to_string()),
                },
                input.limits.map(Into::into).unwrap_or_default(),
            )
            .await
            .map(Into::into)
            .map_err(to_gql_error)
    }

    /// Create a source linked to an existing native indexer.
    async fn link_acquisition_source(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "ID of the existing native indexer.")] native_ref: ID,
    ) -> GqlResult<AcquisitionSourcePayload> {
        let actor = require_config_app_permission(ctx, ManageSystemSettings).await?;
        app_from_ctx(ctx)?
            .link_acquisition_source(&actor, native_ref.to_string())
            .await
            .map(Into::into)
            .map_err(to_gql_error)
    }

    /// Edit source limits or its inactive native indexer settings.
    async fn update_acquisition_source(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "ID of the source to edit.")] id: ID,
        #[graphql(desc = "Fields to change.")] input: UpdateAcquisitionSourceInput,
    ) -> GqlResult<AcquisitionSourcePayload> {
        let actor = require_config_app_permission(ctx, ManageSystemSettings).await?;
        app_from_ctx(ctx)?
            .update_acquisition_source(
                &actor,
                id.as_ref(),
                IndexerSourceEdit {
                    name: input.name,
                    base_url: input.base_url.map(|url| url.0),
                    api_key: input.api_key.map(|key| key.0),
                },
                input.limits.map(Into::into),
            )
            .await
            .map(Into::into)
            .map_err(to_gql_error)
    }

    /// Set whether this source is eligible for future acquisition.
    async fn set_acquisition_source_enabled(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "ID of the source to toggle.")] id: ID,
        #[graphql(desc = "Whether the source is eligible for future acquisition.")] enabled: bool,
    ) -> GqlResult<AcquisitionSourcePayload> {
        let actor = require_config_app_permission(ctx, ManageSystemSettings).await?;
        app_from_ctx(ctx)?
            .set_acquisition_source_enabled(&actor, id.as_ref(), enabled)
            .await
            .map(Into::into)
            .map_err(to_gql_error)
    }

    /// Test the linked indexer with a capabilities request, even when acquisition is disabled.
    async fn test_acquisition_source(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "ID of the source to test.")] id: ID,
    ) -> GqlResult<AcquisitionSourceTestPayload> {
        let actor = require_config_app_permission(ctx, ManageSystemSettings).await?;
        app_from_ctx(ctx)?
            .test_acquisition_source(&actor, id.as_ref())
            .await
            .map(Into::into)
            .map_err(to_gql_error)
    }

    /// Permute the selected preference positions using the observed source revisions.
    async fn reorder_acquisition_sources(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "Two to 100 distinct sources in the desired relative order.")] order: Vec<
            AcquisitionSourceRevisionInput,
        >,
    ) -> GqlResult<bool> {
        let actor = require_config_app_permission(ctx, ManageSystemSettings).await?;
        let order: Vec<_> = order
            .into_iter()
            .map(|entry| SourceRevision {
                id: entry.id.to_string(),
                revision: entry.revision.0,
            })
            .collect();
        app_from_ctx(ctx)?
            .reorder_acquisition_sources(&actor, &order)
            .await
            .map_err(to_gql_error)?;
        Ok(true)
    }

    /// Remove the source link and keep the native indexer.
    async fn unlink_acquisition_source(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "ID of the source to unlink.")] id: ID,
    ) -> GqlResult<bool> {
        let actor = require_config_app_permission(ctx, ManageSystemSettings).await?;
        app_from_ctx(ctx)?
            .unlink_acquisition_source(&actor, id.as_ref())
            .await
            .map_err(to_gql_error)?;
        Ok(true)
    }
}
