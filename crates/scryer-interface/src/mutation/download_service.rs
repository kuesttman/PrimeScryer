use async_graphql::{Context, InputObject, Object, Result as GqlResult};
use scryer_application::download_service::{Secret, Service, Settings};
use scryer_domain::AppPermission;

use super::catalog_sources::SecretCatalogInput;
use crate::context::{app_from_ctx, require_config_app_permission, to_gql_error};

/// Settings of the download service.
#[derive(InputObject)]
struct DownloadServiceInput {
    /// Display name.
    name: String,
    /// Base URL including the API path.
    base_url: String,
    /// Whether to allow polling.
    enabled: bool,
    /// New access key. Omit to keep the current key at the same address.
    #[graphql(secret)]
    api_key: Option<String>,
}

impl DownloadServiceInput {
    async fn save(self, service: &Service, create: bool) -> GqlResult<bool> {
        let settings = Settings {
            name: self.name,
            base_url: self.base_url,
            enabled: self.enabled,
        };
        service
            .save(settings, self.api_key.map(Secret), create)
            .await
            .map_err(to_gql_error)?;
        Ok(true)
    }
}

#[derive(Default)]
pub struct DownloadServiceMutations;

#[Object]
impl DownloadServiceMutations {
    /// Create the download service connection.
    async fn create_download_service(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "Connection settings and access key.", secret)] input: SecretCatalogInput<
            DownloadServiceInput,
        >,
    ) -> GqlResult<bool> {
        require_config_app_permission(ctx, AppPermission::ManageSystemSettings).await?;
        let service = app_from_ctx(ctx)?
            .download_service()
            .map_err(to_gql_error)?;
        input.0.save(&service, true).await
    }

    /// Edit the download service connection.
    async fn update_download_service(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "Replacement settings.", secret)] input: SecretCatalogInput<
            DownloadServiceInput,
        >,
    ) -> GqlResult<bool> {
        require_config_app_permission(ctx, AppPermission::ManageSystemSettings).await?;
        let service = app_from_ctx(ctx)?
            .download_service()
            .map_err(to_gql_error)?;
        input.0.save(&service, false).await
    }

    /// Remove only the local connection.
    async fn remove_download_service(&self, ctx: &Context<'_>) -> GqlResult<bool> {
        require_config_app_permission(ctx, AppPermission::ManageSystemSettings).await?;
        let service = app_from_ctx(ctx)?
            .download_service()
            .map_err(to_gql_error)?;
        service.remove().await.map_err(to_gql_error)?;
        Ok(true)
    }

    /// Test the saved connection and return its result code.
    async fn test_download_service(&self, ctx: &Context<'_>) -> GqlResult<String> {
        require_config_app_permission(ctx, AppPermission::ManageSystemSettings).await?;
        let service = app_from_ctx(ctx)?
            .download_service()
            .map_err(to_gql_error)?;
        service.test().await.map_err(to_gql_error)
    }
}
