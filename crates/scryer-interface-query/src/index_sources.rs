use async_graphql::{Context, Object, Result as GqlResult};
use scryer_domain::AppPermission;
use scryer_interface_core::{app_from_ctx, require_app_permission, to_gql_error};
use scryer_interface_media::types::IndexSourcePayload;

#[derive(Default)]
pub struct IndexSourceQueries;

#[Object]
impl IndexSourceQueries {
    /// Registered index sites by name, at most 50, without their passwords.
    async fn index_sources(&self, ctx: &Context<'_>) -> GqlResult<Vec<IndexSourcePayload>> {
        require_app_permission(ctx, AppPermission::ManageCatalogSettings).await?;
        let service = app_from_ctx(ctx)?.index_sources().map_err(to_gql_error)?;
        let sources = service.list().await.map_err(to_gql_error)?;
        Ok(sources.into_iter().map(Into::into).collect())
    }
}
