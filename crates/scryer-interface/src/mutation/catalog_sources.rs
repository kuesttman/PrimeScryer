//! Catalog source changes, syncs and review decisions, for users who manage
//! catalog settings. Settings changes need a recent second-factor check where
//! form login is on; syncs, decisions and recomputes do not. A source's URL
//! is accepted on input and never returned.

use async_graphql::{Context, Enum, ID, InputObject, Object, Result as GqlResult, SimpleObject};
use scryer_application::AppError;
use scryer_application::catalog_sources::offer_downloads::{
    OfferDownloadInput, OfferDownloadTargetInput,
};
use scryer_application::catalog_sources::{
    CatalogOfferDownloadResult, CatalogRefusal, CatalogSourcesRuntime, DecideInput,
    EditSourceInput, NewSourceInput, NewSourceOrigin, SourceUrlInput, SyncInput, SyncStart,
    SyncTrigger, refusal,
};
use scryer_domain::AppPermission;
use tracing::Instrument;

use crate::context::{
    app_from_ctx, require_app_permission, require_config_app_permission, to_gql_error,
};
use crate::types::{
    CatalogDecisionClearResultValue, CatalogListUpload, CatalogOfferDecisionPayload,
    CatalogOfferDecisionValue, CatalogRecomputeResultValue, CatalogSourceOriginValue,
    CatalogSourcePayload, CatalogSyncStartedPayload, CreateCatalogSourceInput,
    UpdateCatalogSourceInput,
};

fn refused(reason: &'static str) -> async_graphql::Error {
    to_gql_error(CatalogRefusal::new(reason).into_app_error())
}

/// The error of an outcome the comparison service did not turn into one
/// itself: its reason code, or `CATALOG_SOURCE_NOT_FOUND` for an outcome
/// without one. The service already refuses both, so this guards a change of
/// the service, not a path a client reaches.
fn outcome_refused(reason: Option<&'static str>) -> async_graphql::Error {
    match reason {
        Some(reason) => refused(reason),
        None => to_gql_error(AppError::not_found_reason(
            refusal::NOT_FOUND,
            refusal::describe(refusal::NOT_FOUND),
        )),
    }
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

/// Local title and episodes that an offer download is intended for.
#[derive(InputObject)]
pub struct CatalogOfferTargetInput {
    /// ID of the local title.
    pub title_id: ID,
    /// IDs of the local episodes. Empty for a movie.
    pub episode_ids: Vec<ID>,
}

/// One explicit download request for an active catalog offer.
#[derive(InputObject)]
pub struct CatalogOfferDownloadInput {
    /// ID of the offer in the source's active snapshot.
    pub offer_id: ID,
    /// Local target. Omit to use the target linked by comparison.
    pub target: Option<CatalogOfferTargetInput>,
}

/// Outcome of an explicit catalog offer download request.
#[derive(Clone, Copy, PartialEq, Eq, Enum)]
pub enum CatalogOfferDownloadStatus {
    /// The download was queued.
    Created,
    /// An open request already exists for the same offer and target.
    Existing,
    /// The request was refused.
    Refused,
}

/// Result for one item of a catalog offer download batch.
#[derive(SimpleObject)]
pub struct CatalogOfferDownloadPayload {
    /// ID of the requested offer.
    pub offer_id: ID,
    /// Whether the download was queued, already open, or refused.
    pub status: CatalogOfferDownloadStatus,
    /// ID of the new or existing download, when available.
    pub download_id: Option<ID>,
    /// Stable reason code when the request was refused.
    pub reason: Option<String>,
}

#[Object]
impl CatalogSourceMutations {
    /// Requests explicit downloads from active offers, with results in input order.
    async fn download_catalog_offers(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "Up to 50 explicit download requests.")] input: Vec<
            CatalogOfferDownloadInput,
        >,
    ) -> GqlResult<Vec<CatalogOfferDownloadPayload>> {
        let actor = require_app_permission(ctx, AppPermission::ManageCatalogSettings).await?;
        let app = app_from_ctx(ctx)?;
        let offer_ids = input
            .iter()
            .map(|item| item.offer_id.clone())
            .collect::<Vec<_>>();
        let results = app
            .request_catalog_offer_downloads(
                &actor,
                input
                    .into_iter()
                    .map(|item| OfferDownloadInput {
                        offer_id: item.offer_id.to_string(),
                        target: item.target.map(|target| OfferDownloadTargetInput {
                            title_id: target.title_id.to_string(),
                            episode_ids: target
                                .episode_ids
                                .into_iter()
                                .map(|id| id.to_string())
                                .collect(),
                        }),
                    })
                    .collect(),
            )
            .await
            .map_err(to_gql_error)?;
        Ok(offer_ids
            .into_iter()
            .zip(results)
            .map(|(offer_id, result)| {
                let (status, download_id, reason) = match result {
                    CatalogOfferDownloadResult::Created(id) => (
                        CatalogOfferDownloadStatus::Created,
                        Some(ID::from(id.to_wire())),
                        None,
                    ),
                    CatalogOfferDownloadResult::Existing(id) => (
                        CatalogOfferDownloadStatus::Existing,
                        Some(ID::from(id.to_wire())),
                        None,
                    ),
                    CatalogOfferDownloadResult::Refused(reason) => (
                        CatalogOfferDownloadStatus::Refused,
                        None,
                        Some(reason.to_owned()),
                    ),
                };
                CatalogOfferDownloadPayload {
                    offer_id,
                    status,
                    download_id,
                    reason,
                }
            })
            .collect())
    }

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
        let replaced_url = input.url.is_some();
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
        if !source.enabled || replaced_url {
            app.invalidate_catalog_offer_urls(&source.id);
        }
        Ok(CatalogSourcePayload::from_domain(source))
    }

    /// Configure acquisition authorization and concurrency for a catalog source.
    async fn configure_catalog_source_acquisition(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "ID of the source.")] id: ID,
        #[graphql(desc = "Whether the source may supply explicit downloads.")] enabled: bool,
        #[graphql(desc = "Maximum simultaneous transfers from this source.")] connections: i64,
    ) -> GqlResult<CatalogSourcePayload> {
        require_config_app_permission(ctx, AppPermission::ManageCatalogSettings).await?;
        let app = app_from_ctx(ctx)?;
        let runtime = app.catalog_source_runtime().map_err(to_gql_error)?;
        let source = runtime
            .sources
            .configure_acquisition(id.as_str(), enabled, connections)
            .await
            .map_err(to_gql_error)?;
        if !source.acquisition_enabled {
            app.invalidate_catalog_offer_urls(&source.id);
        }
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
        app.invalidate_catalog_offer_urls(&source.id);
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

    /// Decide on a catalog offer key: accept it as a local title (or an
    /// episode of it), reject it, or ignore it. The decision replaces any
    /// earlier one on the key and holds for every offer with the key; the
    /// comparison becomes pending and the job's next round applies it.
    async fn decide_catalog_offer(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "ID of the source.")] source_id: ID,
        #[graphql(desc = "Key of an offer of the source's active snapshot.")] offer_key: String,
        #[graphql(desc = "The decision.")] decision: CatalogOfferDecisionValue,
        #[graphql(desc = "Target title of an accept; omitted for a reject or an ignore.")]
        target_title_id: Option<ID>,
        #[graphql(desc = "Target episode of an accept, an episode of the target title.")]
        target_episode_id: Option<ID>,
    ) -> GqlResult<CatalogOfferDecisionPayload> {
        let actor = require_app_permission(ctx, AppPermission::ManageCatalogSettings).await?;
        let app = app_from_ctx(ctx)?;
        let runtime = app.catalog_source_runtime().map_err(to_gql_error)?;
        let decision = runtime
            .comparison
            .decide(
                DecideInput {
                    source_id: source_id.to_string(),
                    offer_key,
                    decision: decision.into_domain(),
                    target_title_id: target_title_id.map(|id| id.to_string()),
                    target_episode_id: target_episode_id.map(|id| id.to_string()),
                },
                &actor.id,
            )
            .await
            .map_err(to_gql_error)?;
        Ok(CatalogOfferDecisionPayload::from_domain(decision))
    }

    /// Clear the decision on a catalog offer key. The comparison becomes
    /// pending and the job's next round computes the offer's verdict again.
    async fn clear_catalog_offer_decision(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "ID of the source.")] source_id: ID,
        #[graphql(desc = "The decided offer key.")] offer_key: String,
    ) -> GqlResult<CatalogDecisionClearResultValue> {
        require_app_permission(ctx, AppPermission::ManageCatalogSettings).await?;
        let app = app_from_ctx(ctx)?;
        let runtime = app.catalog_source_runtime().map_err(to_gql_error)?;
        let outcome = runtime
            .comparison
            .clear_decision(source_id.as_str(), &offer_key)
            .await
            .map_err(to_gql_error)?;
        CatalogDecisionClearResultValue::from_outcome(outcome)
            .ok_or_else(|| outcome_refused(outcome.refusal()))
    }

    /// Compare a catalog source's active snapshot again with the local
    /// catalog. The comparison becomes pending and the job's next tick starts
    /// a new round.
    async fn recompute_catalog_comparison(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "ID of the source.")] source_id: ID,
    ) -> GqlResult<CatalogRecomputeResultValue> {
        require_app_permission(ctx, AppPermission::ManageCatalogSettings).await?;
        let app = app_from_ctx(ctx)?;
        let runtime = app.catalog_source_runtime().map_err(to_gql_error)?;
        let outcome = runtime
            .comparison
            .request_recompute(source_id.as_str())
            .await
            .map_err(to_gql_error)?;
        CatalogRecomputeResultValue::from_outcome(outcome)
            .ok_or_else(|| outcome_refused(outcome.refusal()))
    }
}
