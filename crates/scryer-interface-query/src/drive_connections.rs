//! Google Drive connection reads, for users who manage system settings. The
//! account and root lists read the database alone; the drive and folder pages
//! call Google.

use async_graphql::{Context, Enum, ID, InputObject, Object, Result as GqlResult, SimpleObject};
use scryer_application::intake::{FilterAction, FilterRule, FilterSyntax, FilterTarget};
use scryer_domain::AppPermission;
use scryer_interface_core::{app_from_ctx, require_app_permission, to_gql_error};
use scryer_interface_media::types::{
    DriveAccountPayload, DriveFolderPagePayload, DriveRootPayload, DriveSharedDrivePagePayload,
    Long,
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

    /// Tests ordered intake filters on one page of a Drive folder. Requires system settings permission.
    /// Paths are relative to the selected folder. Counts describe this page only.
    async fn preview_intake_filter_page(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "The folder, rules and page to test.")] input: IntakeFilterPageInput,
    ) -> GqlResult<IntakeFilterPagePayload> {
        require_app_permission(ctx, AppPermission::ManageSystemSettings).await?;
        let page = app_from_ctx(ctx)?
            .drive_connections()
            .map_err(to_gql_error)?
            .preview_intake_filter_page(
                &input.root_id,
                &input.folder_id,
                input
                    .rules
                    .into_iter()
                    .map(|rule| FilterRule {
                        action: rule.action.into(),
                        target: rule.target.into(),
                        syntax: rule.syntax.into(),
                        pattern: rule.pattern,
                    })
                    .collect(),
                u32::try_from(input.first.unwrap_or(50)).unwrap_or(0),
                input.after,
            )
            .await
            .map_err(to_gql_error)?;
        Ok(IntakeFilterPagePayload {
            items: page
                .items
                .into_iter()
                .map(|item| IntakeItemPayload {
                    id: ID(item.id),
                    name: item.name,
                    target: item.target.into(),
                    size_bytes: item.size_bytes.map(Long::from),
                })
                .collect(),
            unusable_items: page
                .unusable_items
                .into_iter()
                .map(|item| IntakeUnusableItemPayload {
                    id: ID(item.id),
                    name: item.name,
                    code: item.code.to_owned(),
                })
                .collect(),
            rule_matches: page.rule_matches,
            default_matches: page.default_matches,
            pruned_directories: page.pruned_directories,
            admitted_bytes: Long::from(page.admitted_bytes),
            next_cursor: page.next_cursor,
        })
    }
}

/// What an intake filter rule does with the items it matches.
#[derive(Enum, Clone, Copy, Eq, PartialEq)]
#[graphql(remote = "FilterAction")]
enum IntakeFilterAction {
    /// Admit the file or directory.
    Include,
    /// Exclude the file or prune the directory.
    Exclude,
}

/// How an intake filter pattern is written.
#[derive(Enum, Clone, Copy, Eq, PartialEq)]
#[graphql(remote = "FilterSyntax")]
enum IntakeFilterSyntax {
    /// A glob with *, ?, ** and character classes.
    Glob,
    /// A Rust regular expression with bounded compilation.
    Regex,
}

/// Kind of Drive item an intake filter rule applies to.
#[derive(Enum, Clone, Copy, Eq, PartialEq)]
#[graphql(remote = "FilterTarget")]
enum IntakeFilterTarget {
    /// A file other than a shortcut.
    File,
    /// A real directory.
    Directory,
}

/// One ordered intake filter rule. The first applicable rule decides.
#[derive(InputObject)]
struct IntakeFilterRuleInput {
    /// Decision when this is the first applicable rule.
    action: IntakeFilterAction,
    /// Kind of item the rule applies to.
    target: IntakeFilterTarget,
    /// Pattern syntax.
    syntax: IntakeFilterSyntax,
    /// Pattern. A leading slash anchors it at the intake folder.
    /// Directory patterns can match with or without a final slash. A match must consume part of the path before that slash.
    pattern: String,
}

/// The folder, rules and page to test.
#[derive(InputObject)]
struct IntakeFilterPageInput {
    /// The folder ID of a configured Drive root.
    root_id: ID,
    /// The intake folder ID, at or under the configured root.
    folder_id: ID,
    /// Rules in evaluation order, up to 32.
    rules: Vec<IntakeFilterRuleInput>,
    /// Page size from 1 through 100. Defaults to 50.
    first: Option<i32>,
    /// Opaque continuation from the previous page of this same query.
    after: Option<String>,
}

/// What the intake filters admit on one page of a Drive folder.
#[derive(SimpleObject)]
struct IntakeFilterPagePayload {
    /// Admitted direct children. A pruned directory is omitted.
    items: Vec<IntakeItemPayload>,
    /// Children skipped because their paths are invalid or too long. They contribute to no counts or bytes.
    unusable_items: Vec<IntakeUnusableItemPayload>,
    /// Matches per rule in input order, indexed from zero.
    rule_matches: Vec<u32>,
    /// Files admitted by default because no rule matched.
    default_matches: u32,
    /// Directories pruned by rules. Their descendants are not counted.
    pruned_directories: u32,
    /// Total known bytes of admitted files in this page.
    admitted_bytes: Long,
    /// Continue whenever this is present, even if this page has no items.
    next_cursor: Option<String>,
}

/// A direct child of the tested folder that the filters admit.
#[derive(SimpleObject)]
struct IntakeItemPayload {
    /// Drive ID of the admitted item.
    id: ID,
    /// Name as returned by Drive.
    name: String,
    /// Kind of admitted item.
    target: IntakeFilterTarget,
    /// Size when Drive reports it.
    size_bytes: Option<Long>,
}

/// A direct child of the tested folder that cannot be used.
#[derive(SimpleObject)]
struct IntakeUnusableItemPayload {
    /// Drive ID of the skipped item.
    id: ID,
    /// Name as returned by Drive.
    name: String,
    /// Stable reason code for skipping this item.
    code: String,
}
