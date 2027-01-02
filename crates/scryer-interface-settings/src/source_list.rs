use async_graphql::{Context, Enum, ID, InputObject, Object, Result as GqlResult, SimpleObject};
use chrono::{DateTime, Utc};
use scryer_application::source_list::{ListedSource, SourceListKind, SourceProgram, SourceState};
use scryer_domain::AppPermission::ManageSystemSettings;
use scryer_interface_core::{
    actor_from_ctx, app_from_ctx, require_config_app_permission, to_gql_error,
};

#[derive(Clone, Copy, Enum, Eq, PartialEq)]
#[graphql(remote = "SourceListKind")]
/// Where a source is registered.
enum UnifiedAcquisitionSourceKind {
    /// Shared drive with a chosen folder.
    Drive,
    /// Download service.
    DownloadService,
    /// Account of a playlist, or a playlist without accounts.
    Playlist,
    /// Telegram account of this instance.
    Telegram,
    /// Program that runs outside this instance.
    Program,
    /// Indexer.
    Indexer,
    /// Download client.
    DownloadClient,
}

#[derive(Clone, Copy, Enum, Eq, PartialEq)]
#[graphql(remote = "SourceState")]
/// Situation of a source, derived from what its own screen has on record.
enum UnifiedAcquisitionSourceState {
    /// Nothing on record stops it.
    Ready,
    /// Its validity ends within three days.
    Expiring,
    /// Its validity ended.
    Expired,
    /// It is registered, but nothing fetches from it.
    NoProgram,
    /// Its last attempt failed or its settings are incomplete.
    Error,
}

#[derive(SimpleObject)]
/// One source of content, whatever its kind. Holds no address, login or key.
struct UnifiedAcquisitionSourcePayload {
    /// Opaque ID on this list.
    id: ID,
    /// Where the source is registered.
    kind: UnifiedAcquisitionSourceKind,
    /// Name the operator gave it. Null for a kind without a name of its own.
    name: Option<String>,
    /// Account label, when the name alone does not tell the source apart.
    account: Option<String>,
    /// Whether the source is switched on where it is registered.
    enabled: bool,
    /// Current situation.
    state: UnifiedAcquisitionSourceState,
    /// End of the validity, if one is on record.
    valid_until: Option<DateTime<Utc>>,
    /// Days until the validity ends, rounded up. Zero once it ended.
    days_left: Option<i32>,
    /// Server an external program runs on, as it reports to Operations.
    server_id: Option<ID>,
}

impl From<ListedSource> for UnifiedAcquisitionSourcePayload {
    fn from(value: ListedSource) -> Self {
        let source = value.source;
        Self {
            id: source.key.to_string().into(),
            kind: source.key.kind.into(),
            name: source.name,
            account: source.account,
            enabled: source.enabled,
            state: value.state.into(),
            valid_until: source.valid_until,
            days_left: value.days_left,
            server_id: source.server_id.map(Into::into),
        }
    }
}

#[derive(SimpleObject)]
/// Every source of content in the operator's order.
struct UnifiedAcquisitionSourceListPayload {
    /// Sources in order. Kinds the caller may not manage are left out.
    nodes: Vec<UnifiedAcquisitionSourcePayload>,
    /// Whether a kind has more sources than the 200 listed.
    truncated: bool,
}

#[derive(InputObject)]
/// An external program. Its credentials stay with the program.
struct AcquisitionSourceProgramInput {
    /// Name of up to 120 characters, without an address.
    name: String,
    /// Whether the program is in use.
    enabled: bool,
    /// End of the validity. Omit for none.
    valid_until: Option<DateTime<Utc>>,
    /// Server it runs on, as it reports to Operations. Omit when unknown.
    server_id: Option<ID>,
}

impl From<AcquisitionSourceProgramInput> for SourceProgram {
    fn from(value: AcquisitionSourceProgramInput) -> Self {
        Self {
            name: value.name,
            enabled: value.enabled,
            valid_until: value.valid_until,
            server_id: value.server_id.map(|id| id.to_string()),
        }
    }
}

#[derive(Default)]
pub struct SourceListQueries;

#[Object]
impl SourceListQueries {
    /// List every source of content in the operator's order. The order is informational: no
    /// search or download uses it.
    async fn unified_acquisition_sources(
        &self,
        ctx: &Context<'_>,
    ) -> GqlResult<UnifiedAcquisitionSourceListPayload> {
        let list = app_from_ctx(ctx)?
            .source_list(&actor_from_ctx(ctx)?)
            .await
            .map_err(to_gql_error)?;
        Ok(UnifiedAcquisitionSourceListPayload {
            nodes: list.sources.into_iter().map(Into::into).collect(),
            truncated: list.truncated,
        })
    }
}

#[derive(Default)]
pub struct SourceListMutations;

#[Object]
impl SourceListMutations {
    /// Give a source the place of another one on the unified list. Priorities set on the screens
    /// of indexers and download clients stay as they are.
    async fn move_unified_acquisition_source(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "ID of the source to move.")] id: ID,
        #[graphql(desc = "ID of the source whose place it takes.")] target_id: ID,
    ) -> GqlResult<bool> {
        let actor = require_config_app_permission(ctx, ManageSystemSettings).await?;
        app_from_ctx(ctx)?
            .move_listed_source(&actor, id.as_ref(), target_id.as_ref())
            .await
            .map_err(to_gql_error)?;
        Ok(true)
    }

    /// Add an external program to the list of sources. Returns its ID on the list.
    async fn create_acquisition_source_program(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "Name and validity of the program.")] input: AcquisitionSourceProgramInput,
    ) -> GqlResult<ID> {
        let actor = require_config_app_permission(ctx, ManageSystemSettings).await?;
        app_from_ctx(ctx)?
            .create_source_program(&actor, input.into())
            .await
            .map(Into::into)
            .map_err(to_gql_error)
    }

    /// Replace the settings of an external program.
    async fn update_acquisition_source_program(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "ID of the program on the list.")] id: ID,
        #[graphql(desc = "Name and validity of the program.")] input: AcquisitionSourceProgramInput,
    ) -> GqlResult<bool> {
        let actor = require_config_app_permission(ctx, ManageSystemSettings).await?;
        app_from_ctx(ctx)?
            .update_source_program(&actor, id.as_ref(), input.into())
            .await
            .map_err(to_gql_error)?;
        Ok(true)
    }

    /// Take an external program off the list. Nothing it fetched is touched.
    async fn delete_acquisition_source_program(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "ID of the program on the list.")] id: ID,
    ) -> GqlResult<bool> {
        let actor = require_config_app_permission(ctx, ManageSystemSettings).await?;
        app_from_ctx(ctx)?
            .delete_source_program(&actor, id.as_ref())
            .await
            .map_err(to_gql_error)?;
        Ok(true)
    }
}
