use async_graphql::{Context, ID, Object, Result as GqlResult};
use scryer_domain::AppPermission;

use super::catalog_sources::SecretCatalogInput;
use crate::context::{app_from_ctx, require_config_app_permission, to_gql_error};
use crate::types::{IndexSourceInput, IndexSourcePayload};

#[derive(Default)]
pub struct IndexSourceMutations;

#[Object]
impl IndexSourceMutations {
    /// Register an index site. The site is not contacted.
    async fn create_index_source(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "Settings of the new site.", secret)] input: SecretCatalogInput<
            IndexSourceInput,
        >,
    ) -> GqlResult<IndexSourcePayload> {
        require_config_app_permission(ctx, AppPermission::ManageSystemSettings).await?;
        let service = app_from_ctx(ctx)?.index_sources().map_err(to_gql_error)?;
        let (name, base_url, password) = input.0.into_parts();
        service
            .create(&name, &base_url, password)
            .await
            .map(Into::into)
            .map_err(to_gql_error)
    }

    /// Edit an index site. A new address needs the password again.
    async fn update_index_source(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "Site to edit.")] id: ID,
        #[graphql(desc = "Replacement settings.", secret)] input: SecretCatalogInput<
            IndexSourceInput,
        >,
    ) -> GqlResult<IndexSourcePayload> {
        require_config_app_permission(ctx, AppPermission::ManageSystemSettings).await?;
        let service = app_from_ctx(ctx)?.index_sources().map_err(to_gql_error)?;
        let (name, base_url, password) = input.0.into_parts();
        service
            .update(&id, &name, &base_url, password)
            .await
            .map(Into::into)
            .map_err(to_gql_error)
    }

    /// Forget an index site. Nothing on the site changes.
    async fn remove_index_source(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "Site to forget.")] id: ID,
    ) -> GqlResult<bool> {
        require_config_app_permission(ctx, AppPermission::ManageSystemSettings).await?;
        let service = app_from_ctx(ctx)?.index_sources().map_err(to_gql_error)?;
        service.remove(&id).await.map_err(to_gql_error)?;
        Ok(true)
    }

    /// Read the first page of the folder and store the result. A site that
    /// refuses the read is reported in the result code, not as an error.
    async fn test_index_source(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "Site to read.")] id: ID,
    ) -> GqlResult<IndexSourcePayload> {
        require_config_app_permission(ctx, AppPermission::ManageSystemSettings).await?;
        let service = app_from_ctx(ctx)?.index_sources().map_err(to_gql_error)?;
        service
            .test(&id)
            .await
            .map(Into::into)
            .map_err(to_gql_error)
    }
}
