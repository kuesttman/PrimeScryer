use super::catalog_sources::SecretCatalogInput;
use crate::context::{app_from_ctx, require_config_app_permission, to_gql_error};
use async_graphql::{Context, ID, InputObject, Object, Result as GqlResult};
use scryer_application::drive_connections::SecretText;
use scryer_application::telegram::{LeaveRequest, Step, TelegramService, refusal};
use scryer_domain::AppPermission;
use std::sync::Arc;

async fn settings(
    ctx: &Context<'_>,
    permission: AppPermission,
) -> GqlResult<(Arc<TelegramService>, String)> {
    let actor = require_config_app_permission(ctx, permission).await?;
    Ok((
        app_from_ctx(ctx)?.telegram().map_err(to_gql_error)?.clone(),
        actor.id,
    ))
}

fn channel_id(id: ID) -> GqlResult<i64> {
    id.0.parse()
        .map_err(|_| to_gql_error(refusal::refused(refusal::INVALID_REQUEST)))
}

/// One channel or group the operator chose to leave.
#[derive(InputObject)]
struct TelegramLeaveInput {
    /// Dialog identifier.
    id: ID,
    /// Name shown to the operator. A dialog that no longer has it is refused.
    name: String,
    /// Whether leaving is confirmed for a monitored dialog, whose files are then no longer searched.
    #[graphql(default)]
    source_confirmed: bool,
}

/// Telegram connection and inventory actions.
#[derive(Default)]
pub struct TelegramMutations;

#[Object]
impl TelegramMutations {
    /// Store Telegram API credentials while disconnected.
    async fn set_telegram_credentials(
        &self,
        ctx: &Context<'_>,
        #[graphql(secret, desc = "Telegram application identifier.")] api_id: SecretCatalogInput<
            i32,
        >,
        #[graphql(secret, desc = "Telegram application hash.")] api_hash: SecretCatalogInput<
            String,
        >,
    ) -> GqlResult<bool> {
        let (app, _) = settings(ctx, AppPermission::ManageSystemSettings).await?;
        app.configure(api_id.0, SecretText::new(api_hash.0))
            .await
            .map_err(to_gql_error)?;
        Ok(true)
    }

    /// Start one Telegram login by QR or phone.
    async fn start_telegram_login(
        &self,
        ctx: &Context<'_>,
        #[graphql(secret, desc = "International phone number, omitted for QR login.")]
        phone: Option<SecretCatalogInput<String>>,
    ) -> GqlResult<bool> {
        let (app, actor) = settings(ctx, AppPermission::ManageSystemSettings).await?;
        app.begin(&actor, phone.map(|value| SecretText::new(value.0)))
            .await
            .map_err(to_gql_error)?;
        Ok(true)
    }

    /// Confirm a Telegram phone login code.
    async fn submit_telegram_code(
        &self,
        ctx: &Context<'_>,
        #[graphql(secret, desc = "One-time login code.")] code: SecretCatalogInput<String>,
    ) -> GqlResult<bool> {
        let (app, actor) = settings(ctx, AppPermission::ManageSystemSettings).await?;
        app.submit(&actor, Step::Code(SecretText::new(code.0)))
            .await
            .map_err(to_gql_error)?;
        Ok(true)
    }

    /// Complete Telegram two-step verification.
    async fn submit_telegram_password(
        &self,
        ctx: &Context<'_>,
        #[graphql(secret, desc = "Two-step verification password.")] password: SecretCatalogInput<
            String,
        >,
    ) -> GqlResult<bool> {
        let (app, actor) = settings(ctx, AppPermission::ManageSystemSettings).await?;
        app.submit(&actor, Step::Password(SecretText::new(password.0)))
            .await
            .map_err(to_gql_error)?;
        Ok(true)
    }

    /// Cancel the current operator's pending Telegram login.
    async fn cancel_telegram_login(&self, ctx: &Context<'_>) -> GqlResult<bool> {
        let (app, actor) = settings(ctx, AppPermission::ManageSystemSettings).await?;
        app.cancel_login(&actor).await.map_err(to_gql_error)?;
        Ok(true)
    }

    /// Revoke the Telegram session or retry a pending revocation. Keeps the channels.
    async fn logout_telegram(
        &self,
        ctx: &Context<'_>,
        #[graphql(
            default,
            desc = "Discard the local session even if Telegram does not confirm logout."
        )]
        forget: bool,
    ) -> GqlResult<bool> {
        let (app, _) = settings(ctx, AppPermission::ManageSystemSettings).await?;
        app.logout(forget).await.map_err(to_gql_error)?;
        Ok(true)
    }

    /// Refresh the Telegram inventory in the background.
    async fn start_telegram_discovery(&self, ctx: &Context<'_>) -> GqlResult<bool> {
        let (app, _) = settings(ctx, AppPermission::ManageCatalogSettings).await?;
        app.refresh().await.map_err(to_gql_error)?;
        Ok(true)
    }

    /// Stop the running discovery without marking unseen channels as absent.
    async fn cancel_telegram_discovery(&self, ctx: &Context<'_>) -> GqlResult<bool> {
        let (app, _) = settings(ctx, AppPermission::ManageCatalogSettings).await?;
        app.cancel_discovery().await.map_err(to_gql_error)?;
        Ok(true)
    }

    /// Leave channels and groups in the background, one at a time. Nothing is deleted in Telegram or here. Read the result of each one from telegramDepartures.
    async fn leave_telegram_channels(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "From 1 through 100 distinct dialogs.")] channels: Vec<TelegramLeaveInput>,
        #[graphql(
            desc = "Must be true. Returning to a private group can require a new invitation."
        )]
        confirmed: bool,
    ) -> GqlResult<bool> {
        let (app, actor) = settings(ctx, AppPermission::ManageSystemSettings).await?;
        let requests = channels
            .into_iter()
            .map(|channel| {
                Ok(LeaveRequest {
                    id: channel_id(channel.id)?,
                    name: channel.name,
                    source_confirmed: channel.source_confirmed,
                })
            })
            .collect::<GqlResult<Vec<_>>>()?;
        app.leave(&actor, requests, confirmed)
            .await
            .map_err(to_gql_error)?;
        Ok(true)
    }

    /// Stop before the next dialog. The one being left is still settled, so read the outcome from telegramDepartures. Dialogs already left are not joined again.
    async fn cancel_telegram_departures(&self, ctx: &Context<'_>) -> GqlResult<bool> {
        let (app, _) = settings(ctx, AppPermission::ManageSystemSettings).await?;
        app.cancel_leave().await.map_err(to_gql_error)?;
        Ok(true)
    }

    /// Enable or disable one Telegram channel or group.
    async fn set_telegram_channel_enabled(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "Dialog identifier.")] id: ID,
        #[graphql(desc = "Whether to enable this dialog.")] enabled: bool,
    ) -> GqlResult<bool> {
        let (app, _) = settings(ctx, AppPermission::ManageCatalogSettings).await?;
        app.enable(channel_id(id)?, enabled)
            .await
            .map_err(to_gql_error)?;
        Ok(true)
    }

    /// Enable only the supplied suggestions and return the number newly enabled.
    async fn enable_suggested_telegram_channels(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "Up to 10000 suggested dialog IDs shown to the operator.")] ids: Vec<ID>,
    ) -> GqlResult<i32> {
        let (app, _) = settings(ctx, AppPermission::ManageCatalogSettings).await?;
        let ids = ids
            .into_iter()
            .map(channel_id)
            .collect::<GqlResult<Vec<_>>>()?;
        app.enable_suggested(ids).await.map_err(to_gql_error)
    }

    /// Choose or clear the destination library of a Telegram dialog.
    async fn set_telegram_channel_library(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "Dialog identifier.")] id: ID,
        #[graphql(desc = "Destination library, omitted to clear the selection.")]
        library_id: Option<ID>,
    ) -> GqlResult<bool> {
        let (app, _) = settings(ctx, AppPermission::ManageCatalogSettings).await?;
        app.destination(channel_id(id)?, library_id.map(|id| id.0))
            .await
            .map_err(to_gql_error)?;
        Ok(true)
    }

    /// Request a background read of one monitored Telegram dialog.
    async fn start_telegram_history(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "Dialog identifier.")] channel_id: ID,
    ) -> GqlResult<bool> {
        let (app, _) = settings(ctx, AppPermission::ManageCatalogSettings).await?;
        drop(
            app.request_history(self::channel_id(channel_id)?)
                .await
                .map_err(to_gql_error)?,
        );
        Ok(true)
    }
}
