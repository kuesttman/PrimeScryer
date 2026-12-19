//! Catalog source changes and syncs, for users who manage catalog settings.
//! Settings changes need a recent second-factor check where form login is on.
//! A source's URL is accepted on input and never returned.

use async_graphql::{Context, ID, Object, Result as GqlResult};
use scryer_application::AppError;
use scryer_application::catalog_sources::{
    CatalogRefusal, CatalogSourcesRuntime, EditSourceInput, NewSourceInput, NewSourceOrigin,
    SourceUrlInput, SyncInput, SyncStart, SyncTrigger, refusal,
};
use scryer_domain::AppPermission;
use tracing::Instrument;

use crate::context::{
    app_from_ctx, require_app_permission, require_config_app_permission, to_gql_error,
};
use crate::types::{
    CatalogListUpload, CatalogSourceOriginValue, CatalogSourcePayload, CatalogSyncStartedPayload,
    CreateCatalogSourceInput, UpdateCatalogSourceInput,
};

fn refused(reason: &'static str) -> async_graphql::Error {
    to_gql_error(CatalogRefusal::new(reason).into_app_error())
}

/// Starts a sync and answers once its snapshot is claimed. The rest runs in
/// the background and leaves its outcome on the snapshot.
async fn start_sync(
    runtime: &CatalogSourcesRuntime,
    source_id: &str,
    trigger: SyncTrigger,
    input: SyncInput,
) -> GqlResult<CatalogSyncStartedPayload> {
    match runtime
        .sync
        .start(source_id, trigger, input)
        .await
        .map_err(to_gql_error)?
    {
        SyncStart::Started(started) => {
            let payload = CatalogSyncStartedPayload::from_started(&started);
            let span = tracing::info_span!(
                "catalog_source_sync",
                source_id = %started.source_id,
                snapshot_id = %started.snapshot_id,
                generation = started.generation,
            );
            // Awaiting the outcome keeps the sync's own failure path for a
            // task that stops early; the outcome is already on the snapshot.
            // A shutdown may cancel both; the startup recovery then fails the
            // `building` snapshot as `CATALOG_SOURCE_SYNC_INTERRUPTED`.
            tokio::spawn(
                async move {
                    if let Err(error) = (*started).outcome().await {
                        tracing::warn!(
                            reason = error.reason().unwrap_or(refusal::SYNC_ABORTED),
                            "catalog source sync stopped after it was accepted"
                        );
                    }
                }
                .instrument(span),
            );
            Ok(payload)
        }
        // A guard no client can trip: only a scheduled sync of a disabled
        // source is skipped, and operators never schedule.
        SyncStart::Skipped => Err(to_gql_error(AppError::Repository(
            "catalog sources: an operator sync was skipped".to_owned(),
        ))),
    }
}

/// Catalog source changes and syncs.
#[derive(Default)]
pub struct CatalogSourceMutations;

#[Object]
impl CatalogSourceMutations {
    /// Create a catalog source.
    async fn create_catalog_source(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "The new source.")] input: CreateCatalogSourceInput,
    ) -> GqlResult<CatalogSourcePayload> {
        let actor =
            require_config_app_permission(ctx, AppPermission::ManageCatalogSettings).await?;
        let app = app_from_ctx(ctx)?;
        let runtime = app.catalog_source_runtime().map_err(to_gql_error)?;
        let origin = match (input.origin, input.url) {
            (CatalogSourceOriginValue::Url, url) => NewSourceOrigin::Url(url.unwrap_or_default()),
            (CatalogSourceOriginValue::Upload, None) => NewSourceOrigin::Upload,
            (CatalogSourceOriginValue::Upload, Some(_)) => {
                return Err(refused(refusal::UPLOAD_HAS_NO_URL));
            }
        };
        let source = runtime
            .sources
            .create(
                NewSourceInput {
                    name: input.name,
                    origin,
                    sync_interval_seconds: input.sync_interval_seconds,
                    enabled: input.enabled.unwrap_or(true),
                },
                Some(actor.id),
            )
            .await
            .map_err(to_gql_error)?;
        Ok(CatalogSourcePayload::from_domain(source))
    }

    /// Change a catalog source's settings.
    async fn update_catalog_source(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "The source and its new settings.")] input: UpdateCatalogSourceInput,
    ) -> GqlResult<CatalogSourcePayload> {
        require_config_app_permission(ctx, AppPermission::ManageCatalogSettings).await?;
        let app = app_from_ctx(ctx)?;
        let runtime = app.catalog_source_runtime().map_err(to_gql_error)?;
        let source = runtime
            .sources
            .edit(EditSourceInput {
                id: input.id.to_string(),
                name: input.name,
                url: input
                    .url
                    .map_or(SourceUrlInput::Keep, SourceUrlInput::Replace),
                sync_interval_seconds: input.sync_interval_seconds,
                enabled: input.enabled,
            })
            .await
            .map_err(to_gql_error)?;
        Ok(CatalogSourcePayload::from_domain(source))
    }

    /// Archive a catalog source: it stops syncing at once and its decisions stay.
    async fn archive_catalog_source(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "ID of the source.")] id: ID,
    ) -> GqlResult<CatalogSourcePayload> {
        let actor =
            require_config_app_permission(ctx, AppPermission::ManageCatalogSettings).await?;
        let app = app_from_ctx(ctx)?;
        let runtime = app.catalog_source_runtime().map_err(to_gql_error)?;
        let source = runtime
            .sources
            .archive(id.as_str(), Some(actor.id))
            .await
            .map_err(to_gql_error)?;
        Ok(CatalogSourcePayload::from_domain(source))
    }

    /// Bring an archived catalog source back. A URL source comes back enabled
    /// with a sync due now; an uploaded source comes back disabled.
    async fn unarchive_catalog_source(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "ID of the source.")] id: ID,
    ) -> GqlResult<CatalogSourcePayload> {
        require_config_app_permission(ctx, AppPermission::ManageCatalogSettings).await?;
        let app = app_from_ctx(ctx)?;
        let runtime = app.catalog_source_runtime().map_err(to_gql_error)?;
        let source = runtime
            .sources
            .unarchive(id.as_str())
            .await
            .map_err(to_gql_error)?;
        Ok(CatalogSourcePayload::from_domain(source))
    }

    /// Sync a URL catalog source now. Answers once the sync started; the
    /// snapshot it names carries the outcome.
    async fn sync_catalog_source(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "ID of the source.")] id: ID,
        #[graphql(
            desc = "Whether the sync may activate a list that drops most of the active one; defaults to false."
        )]
        allow_mass_withdrawal: Option<bool>,
    ) -> GqlResult<CatalogSyncStartedPayload> {
        require_app_permission(ctx, AppPermission::ManageCatalogSettings).await?;
        let app = app_from_ctx(ctx)?;
        let runtime = app.catalog_source_runtime().map_err(to_gql_error)?;
        start_sync(
            runtime,
            id.as_str(),
            SyncTrigger::Manual,
            SyncInput::fetch(allow_mass_withdrawal.unwrap_or(false)),
        )
        .await
    }

    /// Sync a catalog source from an uploaded list. Answers once the sync
    /// started; the snapshot it names carries the outcome.
    async fn upload_catalog_source(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "ID of the source.")] id: ID,
        #[graphql(desc = "The M3U list, supplied through GraphQL multipart upload.")]
        file: CatalogListUpload,
        #[graphql(
            desc = "Whether the sync may activate a list that drops most of the active one; defaults to false."
        )]
        allow_mass_withdrawal: Option<bool>,
    ) -> GqlResult<CatalogSyncStartedPayload> {
        require_app_permission(ctx, AppPermission::ManageCatalogSettings).await?;
        let upload = file
            .bytes(ctx)
            .ok_or_else(|| refused(refusal::UPLOAD_INVALID))?;
        let app = app_from_ctx(ctx)?;
        let runtime = app.catalog_source_runtime().map_err(to_gql_error)?;
        start_sync(
            runtime,
            id.as_str(),
            SyncTrigger::Upload,
            SyncInput {
                allow_mass_withdrawal: allow_mass_withdrawal.unwrap_or(false),
                upload: Some(upload),
            },
        )
        .await
    }
}
