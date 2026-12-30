use async_graphql::{Context, Object, Result as GqlResult};
use scryer_domain::AppPermission;
use scryer_interface_core::{app_from_ctx, require_app_permission, to_gql_error};

use super::download_service_types::*;

#[derive(Default)]
pub struct DownloadServiceQueries;

#[Object]
impl DownloadServiceQueries {
    /// Saved settings without the access key.
    async fn download_service_connection(
        &self,
        ctx: &Context<'_>,
    ) -> GqlResult<Option<DownloadServiceConnection>> {
        require_app_permission(ctx, AppPermission::ManageCatalogSettings).await?;
        let service = app_from_ctx(ctx)?
            .download_service()
            .map_err(to_gql_error)?;
        service
            .connection()
            .await
            .map(|row| row.map(Into::into))
            .map_err(to_gql_error)
    }

    /// Current service health.
    async fn download_service_health(&self, ctx: &Context<'_>) -> GqlResult<DownloadServiceHealth> {
        require_app_permission(ctx, AppPermission::ManageCatalogSettings).await?;
        let service = app_from_ctx(ctx)?
            .download_service()
            .map_err(to_gql_error)?;
        service.health().await.map(Into::into).map_err(to_gql_error)
    }

    /// Latest scan runs.
    async fn download_service_scans(&self, ctx: &Context<'_>) -> GqlResult<DownloadServiceScans> {
        require_app_permission(ctx, AppPermission::ManageCatalogSettings).await?;
        let service = app_from_ctx(ctx)?
            .download_service()
            .map_err(to_gql_error)?;
        service.scans().await.map(Into::into).map_err(to_gql_error)
    }

    /// Current transfers and queued titles.
    async fn download_service_downloads(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "Cursor returned by the previous queue page.")] after: Option<String>,
        #[graphql(desc = "Page size from 1 to 500, default 100.")] limit: Option<i32>,
    ) -> GqlResult<DownloadServiceDownloads> {
        require_app_permission(ctx, AppPermission::ManageCatalogSettings).await?;
        let service = app_from_ctx(ctx)?
            .download_service()
            .map_err(to_gql_error)?;
        service
            .downloads(after, limit.unwrap_or(100))
            .await
            .map(Into::into)
            .map_err(to_gql_error)
    }

    /// Service logs at or above the minimum level.
    async fn download_service_logs(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "Cursor from the last page, including an empty page.")] after: Option<
            String,
        >,
        #[graphql(desc = "Minimum level, info, warning or error.")] level: Option<String>,
        #[graphql(desc = "Page size from 1 to 500, default 100.")] limit: Option<i32>,
    ) -> GqlResult<DownloadServiceLogs> {
        require_app_permission(ctx, AppPermission::ManageCatalogSettings).await?;
        let service = app_from_ctx(ctx)?
            .download_service()
            .map_err(to_gql_error)?;
        service
            .logs(
                after,
                level.unwrap_or_else(|| "info".into()),
                limit.unwrap_or(100),
            )
            .await
            .map(Into::into)
            .map_err(to_gql_error)
    }
}
