//! Catalog source reads, for users who manage catalog settings. A source's
//! URL is never returned.

use async_graphql::{Context, ID, Object, Result as GqlResult};
use scryer_application::catalog_sources::CatalogRefusal;
use scryer_application::catalog_sources::domain::{SNAPSHOT_PAGE, SOURCE_PAGE};
use scryer_application::catalog_sources::refusal;
use scryer_domain::AppPermission;
use scryer_interface_core::{app_from_ctx, require_app_permission, to_gql_error};
use scryer_interface_media::types::{
    CatalogSnapshotPagePayload, CatalogSnapshotPayload, CatalogSourcePagePayload,
    CatalogSourcePayload,
};

/// The generation a snapshot page cursor names, or
/// `CATALOG_SOURCE_PAGE_CURSOR_INVALID`.
fn snapshot_cursor(cursor: Option<String>) -> GqlResult<Option<i64>> {
    cursor
        .map(|cursor| {
            cursor.parse::<i64>().map_err(|_| {
                to_gql_error(CatalogRefusal::new(refusal::PAGE_CURSOR_INVALID).into_app_error())
            })
        })
        .transpose()
}

/// Whether a page of `len` rows filled the size it was asked for.
fn page_is_full(len: usize, size: i64) -> bool {
    i64::try_from(len).is_ok_and(|len| len >= size)
}

/// Catalog source reads.
#[derive(Default)]
pub struct CatalogSourceQueries;

#[Object]
impl CatalogSourceQueries {
    /// Catalog sources by name. Archived sources are left out unless asked for.
    async fn catalog_sources(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "Page size from 1 through 100; defaults to 100.")] limit: Option<i32>,
        #[graphql(desc = "Cursor returned by the previous page.")] cursor: Option<String>,
        #[graphql(desc = "Whether archived sources are listed; defaults to false.")]
        include_archived: Option<bool>,
    ) -> GqlResult<CatalogSourcePagePayload> {
        require_app_permission(ctx, AppPermission::ManageCatalogSettings).await?;
        let app = app_from_ctx(ctx)?;
        let Some(runtime) = app.catalog_sources() else {
            return Ok(CatalogSourcePagePayload {
                items: Vec::new(),
                next_cursor: None,
            });
        };
        let limit = limit.map(i64::from);
        let sources = runtime
            .sources
            .list(cursor, limit, include_archived.unwrap_or(false))
            .await
            .map_err(to_gql_error)?;
        let full = page_is_full(sources.len(), SOURCE_PAGE.clamp(limit));
        let next_cursor = sources
            .last()
            .filter(|_| full)
            .map(|source| source.name.as_str().to_owned());
        Ok(CatalogSourcePagePayload {
            items: sources
                .into_iter()
                .map(CatalogSourcePayload::from_domain)
                .collect(),
            next_cursor,
        })
    }

    /// One catalog source, archived or not.
    async fn catalog_source(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "ID of the source.")] id: ID,
    ) -> GqlResult<CatalogSourcePayload> {
        require_app_permission(ctx, AppPermission::ManageCatalogSettings).await?;
        let app = app_from_ctx(ctx)?;
        let runtime = app.catalog_source_runtime().map_err(to_gql_error)?;
        let source = runtime
            .sources
            .get(id.as_str())
            .await
            .map_err(to_gql_error)?;
        Ok(CatalogSourcePayload::from_domain(source))
    }

    /// A catalog source's snapshots, newest first.
    async fn catalog_source_snapshots(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "ID of the source.")] source_id: ID,
        #[graphql(desc = "Page size from 1 through 100; defaults to 20.")] limit: Option<i32>,
        #[graphql(desc = "Cursor returned by the previous page.")] cursor: Option<String>,
    ) -> GqlResult<CatalogSnapshotPagePayload> {
        require_app_permission(ctx, AppPermission::ManageCatalogSettings).await?;
        let app = app_from_ctx(ctx)?;
        let runtime = app.catalog_source_runtime().map_err(to_gql_error)?;
        let limit = limit.map(i64::from);
        let before_generation = snapshot_cursor(cursor)?;
        let snapshots = runtime
            .sources
            .snapshots(source_id.as_str(), before_generation, limit)
            .await
            .map_err(to_gql_error)?;
        let full = page_is_full(snapshots.len(), SNAPSHOT_PAGE.clamp(limit));
        let next_cursor = snapshots
            .last()
            .filter(|_| full)
            .map(|snapshot| snapshot.generation.to_string());
        Ok(CatalogSnapshotPagePayload {
            items: snapshots
                .into_iter()
                .map(CatalogSnapshotPayload::from_domain)
                .collect(),
            next_cursor,
        })
    }
}
