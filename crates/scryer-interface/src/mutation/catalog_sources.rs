//! Catalog source changes, syncs and review decisions, for users who manage
//! catalog settings. Settings changes need a recent second-factor check where
//! form login is on; syncs, decisions and recomputes do not. A source's URL
//! is accepted on input and never returned.

use std::borrow::Cow;

use async_graphql::{
    Context, Enum, ID, InputObject, InputType, InputValueError, InputValueResult, Object,
    Result as GqlResult, SimpleObject, Value, registry::Registry,
};
use scryer_application::AppError;
use scryer_application::catalog_sources::accounts::{AccountEdit, CatalogSourceAccount};
use scryer_application::catalog_sources::file_analysis::FileReservations;
use scryer_application::catalog_sources::offer_downloads::{
    OfferDownloadInput, OfferDownloadTargetInput,
};
use scryer_application::catalog_sources::{
    CatalogOfferDownloadResult, CatalogRefusal, CatalogSource, CatalogSourcesRuntime, DecideInput,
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
    CatalogOfferDecisionValue, CatalogRecomputeResultValue, CatalogSourceAccountInput,
    CatalogSourceAccountPayload, CatalogSourceOriginValue, CatalogSourcePayload,
    CatalogSyncStartedPayload, CreateCatalogSourceInput, UpdateCatalogSourceAccountInput,
    UpdateCatalogSourceInput,
};

/// GraphQL's input coercion errors can echo the rejected value. Keep the
/// public input type but suppress that value before the error reaches a caller.
pub(super) struct SecretCatalogInput<T>(pub(super) T);

impl<T: InputType> InputType for SecretCatalogInput<T> {
    type RawValueType = T::RawValueType;

    fn type_name() -> Cow<'static, str> {
        T::type_name()
    }

    fn create_type_info(registry: &mut Registry) -> String {
        T::create_type_info(registry)
    }

    fn parse(value: Option<Value>) -> InputValueResult<Self> {
        T::parse(value)
            .map(Self)
            .map_err(|_| InputValueError::custom("Invalid catalog source input."))
    }

    fn to_value(&self) -> Value {
        Value::Null
    }

    fn as_raw_value(&self) -> Option<&Self::RawValueType> {
        self.0.as_raw_value()
    }
}

fn refused(reason: &'static str) -> async_graphql::Error {
    to_gql_error(CatalogRefusal::new(reason).into_app_error())
}

async fn source_payload(
    ctx: &Context<'_>,
    runtime: &CatalogSourcesRuntime,
    source: CatalogSource,
) -> GqlResult<CatalogSourcePayload> {
    let accounts = if ctx.look_ahead().field("accounts").exists() {
        runtime
            .sources
            .accounts(std::slice::from_ref(&source.id))
            .await
            .map_err(to_gql_error)?
    } else {
        Vec::new()
    };
    source_with_accounts(ctx, source, accounts)
}

fn source_with_accounts(
    ctx: &Context<'_>,
    source: CatalogSource,
    rows: Vec<CatalogSourceAccount>,
) -> GqlResult<CatalogSourcePayload> {
    let accounts_field = ctx.look_ahead().field("accounts");
    let accounts = if accounts_field.exists() {
        let ids = std::slice::from_ref(&source.id);
        let mut status = if accounts_field.field("transferStatus").exists() {
            app_from_ctx(ctx)?.catalog_account_transfer_status(ids)
        } else {
            Default::default()
        };
        rows.into_iter()
            .map(|account| {
                let transfer_status = status.remove(&account.id).unwrap_or_default();
                let mut payload = CatalogSourceAccountPayload::from(account);
                payload.transfer_status = transfer_status.into();
                payload
            })
            .collect()
    } else {
        Vec::new()
    };
    let mut payload = CatalogSourcePayload::from_domain(source);
    payload.accounts = accounts;
    Ok(payload)
}

async fn edit_accounts(
    ctx: &Context<'_>,
    source_id: ID,
    resolve: impl FnOnce(&mut FileReservations<'_>) -> Result<AccountEdit, CatalogRefusal> + Send,
) -> GqlResult<CatalogSourcePayload> {
    let actor = require_config_app_permission(ctx, AppPermission::ManageCatalogSettings).await?;
    let app = app_from_ctx(ctx)?;
    let runtime = app.catalog_source_runtime().map_err(to_gql_error)?;
    let mut analyses = runtime.files.reservations(&actor.id);
    let edit = resolve(&mut analyses).map_err(|error| to_gql_error(error.into_app_error()))?;
    let changed_account = match &edit {
        AccountEdit::Update(id, _) | AccountEdit::Remove(id) => Some(id.clone()),
        AccountEdit::Add(_) | AccountEdit::Reorder(_) => None,
    };
    let source = runtime
        .sources
        .edit_accounts_with_analyses(source_id.as_str(), edit, Some(analyses))
        .await
        .map_err(to_gql_error)?;
    app.refresh_catalog_offer_accounts(&source.id, changed_account.as_deref())
        .await;
    source_payload(ctx, runtime, source).await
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
        #[graphql(desc = "The new source.", secret)] input: SecretCatalogInput<
            CreateCatalogSourceInput,
        >,
    ) -> GqlResult<CatalogSourcePayload> {
        let actor =
            require_config_app_permission(ctx, AppPermission::ManageCatalogSettings).await?;
        let app = app_from_ctx(ctx)?;
        let runtime = app.catalog_source_runtime().map_err(to_gql_error)?;
        let input = input.0;
        let mut analyses = runtime.files.reservations(&actor.id);
        let origin = match (input.origin, input.url, input.accounts) {
            (CatalogSourceOriginValue::Url, url, None) => {
                NewSourceOrigin::Url(url.unwrap_or_default())
            }
            (CatalogSourceOriginValue::Url, None, Some(accounts)) => NewSourceOrigin::Accounts(
                accounts
                    .into_iter()
                    .map(|account| account.into_domain(&mut analyses))
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|error| to_gql_error(error.into_app_error()))?,
            ),
            (CatalogSourceOriginValue::Url, Some(_), Some(_)) => {
                return Err(refused(refusal::ACCOUNT_INPUT_INVALID));
            }
            (CatalogSourceOriginValue::Upload, None, None) => NewSourceOrigin::Upload,
            (CatalogSourceOriginValue::Upload, None, Some(accounts)) if accounts.is_empty() => {
                NewSourceOrigin::Upload
            }
            (CatalogSourceOriginValue::Upload, _, _) => {
                return Err(refused(refusal::UPLOAD_HAS_NO_URL));
            }
        };
        let source = runtime
            .sources
            .create_with_analyses(
                NewSourceInput {
                    name: input.name,
                    origin,
                    sync_interval_seconds: input.sync_interval_seconds,
                    enabled: input.enabled.unwrap_or(true),
                },
                Some(actor.id.clone()),
                Some(analyses),
            )
            .await
            .map_err(to_gql_error)?;
        source_payload(ctx, runtime, source).await
    }

    /// Change a catalog source's settings.
    async fn update_catalog_source(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "The source and its new settings.", secret)] input: SecretCatalogInput<
            UpdateCatalogSourceInput,
        >,
    ) -> GqlResult<CatalogSourcePayload> {
        require_config_app_permission(ctx, AppPermission::ManageCatalogSettings).await?;
        let app = app_from_ctx(ctx)?;
        let runtime = app.catalog_source_runtime().map_err(to_gql_error)?;
        let input = input.0;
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
        // Disabling or editing a source also releases any scheduled playlist priority.
        app.refresh_catalog_offer_accounts(&source.id, None).await;
        source_payload(ctx, runtime, source).await
    }

    /// Add an account at the end of a source's selection order.
    async fn add_catalog_source_account(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "ID of the source.")] source_id: ID,
        #[graphql(desc = "Settings for the new account.", secret)] input: SecretCatalogInput<
            CatalogSourceAccountInput,
        >,
    ) -> GqlResult<CatalogSourcePayload> {
        edit_accounts(ctx, source_id, move |analyses| {
            input.0.into_domain(analyses).map(AccountEdit::Add)
        })
        .await
    }

    /// Change an account's settings.
    async fn update_catalog_source_account(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "ID of the source.")] source_id: ID,
        #[graphql(desc = "ID of the account to update.")] account_id: ID,
        #[graphql(desc = "New settings for the account.", secret)] input: SecretCatalogInput<
            UpdateCatalogSourceAccountInput,
        >,
    ) -> GqlResult<CatalogSourcePayload> {
        edit_accounts(ctx, source_id, move |analyses| {
            input
                .0
                .into_domain(analyses)
                .map(|input| AccountEdit::Update(account_id.to_string(), input))
        })
        .await
    }

    /// Check a saved account with its Xtream provider.
    async fn check_catalog_source_account(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "ID of the source.")] source_id: ID,
        #[graphql(desc = "ID of the account to check.")] account_id: ID,
    ) -> GqlResult<CatalogSourcePayload> {
        require_config_app_permission(ctx, AppPermission::ManageCatalogSettings).await?;
        let app = app_from_ctx(ctx)?;
        let runtime = app.catalog_source_runtime().map_err(to_gql_error)?;
        let (source, accounts) = runtime
            .sync
            .check_account(source_id.as_str(), account_id.as_str())
            .await
            .map_err(to_gql_error)?;
        source_with_accounts(ctx, source, accounts)
    }

    /// Remove an account from a catalog source.
    async fn remove_catalog_source_account(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "ID of the source.")] source_id: ID,
        #[graphql(desc = "ID of the account to remove.")] account_id: ID,
    ) -> GqlResult<CatalogSourcePayload> {
        edit_accounts(ctx, source_id, move |_| {
            Ok(AccountEdit::Remove(account_id.to_string()))
        })
        .await
    }

    /// Replace a source's account order with the complete list of account IDs.
    async fn reorder_catalog_source_accounts(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "ID of the source.")] source_id: ID,
        #[graphql(desc = "All account IDs in the desired selection order.")] account_ids: Vec<ID>,
    ) -> GqlResult<CatalogSourcePayload> {
        let ids = account_ids.into_iter().map(|id| id.to_string()).collect();
        edit_accounts(ctx, source_id, move |_| Ok(AccountEdit::Reorder(ids))).await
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
        if source.acquisition_enabled {
            app.refresh_catalog_offer_accounts(&source.id, None).await;
        } else {
            app.invalidate_catalog_offer_urls(&source.id);
        }
        source_payload(ctx, runtime, source).await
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
        source_payload(ctx, runtime, source).await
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
        app.refresh_catalog_offer_accounts(&source.id, None).await;
        source_payload(ctx, runtime, source).await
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
