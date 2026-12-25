//! The versions report of a library: a paged, read-only plan that sorts the
//! several files a title keeps for one film or episode into its quality
//! profiles. Its cursor is opaque to clients.

use async_graphql::{Context, ID, Object, Result as GqlResult};
use scryer_application::decode_version_slot_plan_cursor;
use scryer_domain::LibraryPermission;
use scryer_interface_core::{actor_from_ctx, app_from_ctx, to_gql_error};
use scryer_interface_media::types::VersionPlanPagePayload;

/// Versions report reads.
#[derive(Default)]
pub(crate) struct VersionSlotPlanQueries;

#[Object]
impl VersionSlotPlanQueries {
    /// A library's titles that keep several files for one film or episode,
    /// or a version in another folder, by name, each with a dry-run plan
    /// that sorts its files into its quality profiles. Nothing is changed,
    /// moved or renamed. Requires permission to manage the library's titles.
    async fn library_version_slot_plan(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "Library whose titles are reported.")] library_id: ID,
        #[graphql(
            desc = "Titles per page from 1 through 100; defaults to 25. A page also ends early once it holds enough files."
        )]
        limit: Option<i32>,
        #[graphql(desc = "Cursor returned by the previous page.")] cursor: Option<String>,
    ) -> GqlResult<VersionPlanPagePayload> {
        let app = app_from_ctx(ctx)?;
        let actor = actor_from_ctx(ctx)?;
        let library_id = library_id.to_string();
        let after = cursor
            .as_deref()
            .map(decode_version_slot_plan_cursor)
            .transpose()
            .map_err(to_gql_error)?;
        // The page is read only for a selection that shows it; `totals`
        // alone costs its own count and nothing else.
        let shows_page = {
            let selected = ctx.look_ahead();
            selected.field("items").exists() || selected.field("nextCursor").exists()
        };
        if !shows_page {
            app.require_library_permission(&actor, &library_id, LibraryPermission::ManageTitles)
                .await
                .map_err(to_gql_error)?;
            return Ok(VersionPlanPagePayload::without_items(library_id));
        }
        let first = limit.map(|limit| usize::try_from(limit).unwrap_or(0));
        let page = app
            .library_version_slot_plan(&actor, &library_id, after, first)
            .await
            .map_err(to_gql_error)?;
        Ok(VersionPlanPagePayload::from_page(library_id, page))
    }
}
