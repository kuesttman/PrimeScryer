//! Google Drive connection reads, for users who manage system settings. The
//! account and root lists read the database alone; the drive and folder pages
//! call Google.

use async_graphql::{Context, ID, Object, Result as GqlResult};
use scryer_domain::AppPermission;
use scryer_interface_core::{app_from_ctx, require_app_permission, to_gql_error};
use scryer_interface_media::types::{
    DriveAccountPayload, DriveFolderPagePayload, DriveRootPayload, DriveSharedDrivePagePayload,
};

/// Google Drive connections.
#[derive(Default)]
pub struct DriveConnectionQueries;

#[Object]
impl DriveConnectionQueries {
    /// The connected Google accounts, without their credentials.
    async fn drive_accounts(&self, ctx: &Context<'_>) -> GqlResult<Vec<DriveAccountPayload>> {
        require_app_permission(ctx, AppPermission::ManageSystemSettings).await?;
        let app = app_from_ctx(ctx)?;
        let accounts = app
            .drive_connections()
            .map_err(to_gql_error)?
            .accounts()
            .await
            .map_err(to_gql_error)?;
        Ok(accounts.into_iter().map(Into::into).collect())
    }

    /// The folder chosen in each shared drive.
    async fn drive_roots(&self, ctx: &Context<'_>) -> GqlResult<Vec<DriveRootPayload>> {
        require_app_permission(ctx, AppPermission::ManageSystemSettings).await?;
        let app = app_from_ctx(ctx)?;
        let roots = app
            .drive_connections()
            .map_err(to_gql_error)?
            .roots()
            .await
            .map_err(to_gql_error)?;
        Ok(roots.into_iter().map(Into::into).collect())
    }

    /// One page of the shared drives of the main account. Calls Google.
    async fn drive_shared_drives(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "The token of the next page, from the previous one.")] page_token: Option<
            String,
        >,
    ) -> GqlResult<DriveSharedDrivePagePayload> {
        require_app_permission(ctx, AppPermission::ManageSystemSettings).await?;
        let app = app_from_ctx(ctx)?;
        let page = app
            .drive_connections()
            .map_err(to_gql_error)?
            .shared_drives(page_token.as_deref())
            .await
            .map_err(to_gql_error)?;
        Ok(page.into())
    }

    /// One page of the folders inside a folder, by name; a shared drive's ID
    /// names its top folder. Calls Google.
    async fn drive_folders(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "The folder to list, or a shared drive ID for its top folder.")] parent_id: ID,
        #[graphql(desc = "The token of the next page, from the previous one.")] page_token: Option<
            String,
        >,
    ) -> GqlResult<DriveFolderPagePayload> {
        require_app_permission(ctx, AppPermission::ManageSystemSettings).await?;
        let app = app_from_ctx(ctx)?;
        let page = app
            .drive_connections()
            .map_err(to_gql_error)?
            .folders(&parent_id, page_token.as_deref())
            .await
            .map_err(to_gql_error)?;
        Ok(page.into())
    }
}
