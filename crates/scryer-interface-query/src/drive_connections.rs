//! Google Drive connection reads, for users who manage system settings. The
//! account and root lists read the database alone; the drive and folder pages
//! call Google.

use async_graphql::{Context, ID, InputObject, Object, Result as GqlResult, SimpleObject};
use scryer_application::intake::execution::undo::{PreviewFields, UndoScope};
use scryer_domain::AppPermission;
use scryer_interface_core::{app_from_ctx, require_app_permission, to_gql_error};
use scryer_interface_media::types::{
    CurrentIntakeBatchPayload, DriveAccountPayload, DriveFolderPagePayload,
    DriveRootDiagnosticPayload, DriveRootPayload, DriveSharedDrivePagePayload, IntakeBatchPayload,
    IntakeDiscardPathPayload, IntakeExecutionCountPayload, IntakeExecutionEffectsPayload,
    IntakeExecutionGroupsPayload, IntakeExecutionHistoryPayload, IntakeExecutionItemsPayload,
    IntakeExecutionPayload, IntakeExecutionPreviewPayload, IntakeFilterRuleInput,
    IntakeFilterTarget, IntakeInventoryDecision, IntakeInventoryItemsPayload,
    IntakeLibraryDriveBindingsPayload, IntakePlanCountPayload, IntakePlanGroupsPayload,
    IntakePlanItemsPayload, IntakePlanStatusPayload, IntakeProfilesPayload,
    IntakeUndoPreviewPayload, Long,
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

    /// Checks up to 50 configured roots with this account. Calls Google when
    /// capabilities or refusal reasons are selected.
    async fn drive_root_diagnostics(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "The connected account to test.")] account_id: ID,
    ) -> GqlResult<Vec<DriveRootDiagnosticPayload>> {
        require_app_permission(ctx, AppPermission::ManageSystemSettings).await?;
        let app = app_from_ctx(ctx)?;
        let connections = app.drive_connections().map_err(to_gql_error)?;
        let fields = ctx.look_ahead();
        if !fields.field("capabilities").exists() && !fields.field("reason").exists() {
            let roots = connections.roots().await.map_err(to_gql_error)?;
            return Ok(roots
                .into_iter()
                .map(|root| DriveRootDiagnosticPayload {
                    drive_id: ID(root.drive_id),
                    drive_name: root.drive_name,
                    folder_name: root.folder_name,
                    capabilities: None,
                    reason: None,
                })
                .collect());
        }
        let diagnostics = connections
            .diagnose_roots(&account_id)
            .await
            .map_err(to_gql_error)?;
        Ok(diagnostics.into_iter().map(Into::into).collect())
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
                input.rules.into_iter().map(Into::into).collect(),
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
    /// The caller's intake scan and its current counts.
    async fn intake_batch(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "The intake batch ID.")] id: ID,
    ) -> GqlResult<IntakeBatchPayload> {
        let actor = require_app_permission(ctx, AppPermission::ManageSystemSettings).await?;
        app_from_ctx(ctx)?
            .drive_connections()
            .map_err(to_gql_error)?
            .inventory()
            .map_err(to_gql_error)?
            .batch(&actor.id, &id)
            .await
            .map(Into::into)
            .map_err(to_gql_error)
    }

    /// The caller's most recent unexpired intake batch and its original draft.
    async fn current_intake_batch(
        &self,
        ctx: &Context<'_>,
    ) -> GqlResult<Option<CurrentIntakeBatchPayload>> {
        let actor = require_app_permission(ctx, AppPermission::ManageSystemSettings).await?;
        app_from_ctx(ctx)?
            .drive_connections()
            .map_err(to_gql_error)?
            .inventory()
            .map_err(to_gql_error)?
            .current(&actor.id)
            .await
            .map(|batch| batch.map(Into::into))
            .map_err(to_gql_error)
    }

    /// Entries from the caller's scan, ordered by observation. Defaults to 50 and allows at most 100.
    async fn intake_items(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "The intake batch ID.")] batch_id: ID,
        #[graphql(desc = "The cursor returned for the same batch and decision.")] after: Option<
            String,
        >,
        #[graphql(desc = "The maximum number of entries to return.")] first: Option<i32>,
        #[graphql(desc = "Restrict the page to this decision.")] decision: Option<
            IntakeInventoryDecision,
        >,
    ) -> GqlResult<IntakeInventoryItemsPayload> {
        let actor = require_app_permission(ctx, AppPermission::ManageSystemSettings).await?;
        app_from_ctx(ctx)?
            .drive_connections()
            .map_err(to_gql_error)?
            .inventory()
            .map_err(to_gql_error)?
            .items(
                &actor.id,
                &batch_id,
                after.as_deref(),
                u32::try_from(first.unwrap_or(50)).unwrap_or(0),
                decision.map(Into::into),
            )
            .await
            .map(Into::into)
            .map_err(to_gql_error)
    }

    /// Current identification state for the caller's inventory.
    async fn intake_plan(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "The intake batch ID.")] batch_id: ID,
    ) -> GqlResult<Option<IntakePlanStatusPayload>> {
        let actor = require_app_permission(ctx, AppPermission::ManageSystemSettings).await?;
        let app = app_from_ctx(ctx)?;
        app.drive_connections()
            .map_err(to_gql_error)?
            .intake_identification()
            .map_err(to_gql_error)?
            .status(&app, &actor, &batch_id)
            .await
            .map(|status| status.map(Into::into))
            .map_err(to_gql_error)
    }

    /// Totals by decision for a completed identification.
    async fn intake_plan_counts(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "The intake batch ID.")] batch_id: ID,
    ) -> GqlResult<Vec<IntakePlanCountPayload>> {
        let actor = require_app_permission(ctx, AppPermission::ManageSystemSettings).await?;
        let app = app_from_ctx(ctx)?;
        app.drive_connections()
            .map_err(to_gql_error)?
            .intake_identification()
            .map_err(to_gql_error)?
            .counts(&app, &actor, &batch_id)
            .await
            .map(|counts| counts.into_iter().map(Into::into).collect())
            .map_err(to_gql_error)
    }

    /// Title groups for a completed identification. Defaults to 50 and allows at most 100.
    async fn intake_plan_groups(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "The intake batch ID.")] batch_id: ID,
        #[graphql(desc = "The cursor from the previous page of this batch.")] after: Option<String>,
        #[graphql(desc = "The maximum number of groups to return.")] first: Option<i32>,
    ) -> GqlResult<IntakePlanGroupsPayload> {
        let actor = require_app_permission(ctx, AppPermission::ManageSystemSettings).await?;
        let app = app_from_ctx(ctx)?;
        app.drive_connections()
            .map_err(to_gql_error)?
            .intake_identification()
            .map_err(to_gql_error)?
            .groups(
                &app,
                &actor,
                &batch_id,
                after.as_deref(),
                u32::try_from(first.unwrap_or(50)).unwrap_or(0),
            )
            .await
            .map(Into::into)
            .map_err(to_gql_error)
    }

    /// Decisions and proposed filenames for one group. Defaults to 50 and allows at most 100.
    async fn intake_plan_items(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "The intake batch ID.")] batch_id: ID,
        #[graphql(desc = "The title group ID.")] group_id: ID,
        #[graphql(desc = "The cursor from the previous page of this group.")] after: Option<String>,
        #[graphql(desc = "The maximum number of files to return.")] first: Option<i32>,
    ) -> GqlResult<IntakePlanItemsPayload> {
        let actor = require_app_permission(ctx, AppPermission::ManageSystemSettings).await?;
        let app = app_from_ctx(ctx)?;
        app.drive_connections()
            .map_err(to_gql_error)?
            .intake_identification()
            .map_err(to_gql_error)?
            .items(
                &app,
                &actor,
                &batch_id,
                &group_id,
                after.as_deref(),
                u32::try_from(first.unwrap_or(50)).unwrap_or(0),
            )
            .await
            .map(Into::into)
            .map_err(to_gql_error)
    }

    /// Reads the archive path and version for a connected shared drive.
    async fn intake_discard_path(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "The connected shared drive ID.")] drive_id: ID,
    ) -> GqlResult<IntakeDiscardPathPayload> {
        let actor = require_app_permission(ctx, AppPermission::ManageSystemSettings).await?;
        app_from_ctx(ctx)?
            .intake_discard_path(&actor, &drive_id)
            .await
            .map(Into::into)
            .map_err(to_gql_error)
    }

    /// Lists library roots and their binding states for a connected drive. Defaults to 50 and allows at most 100.
    async fn intake_library_drive_bindings(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "The connected shared drive ID.")] drive_id: ID,
        #[graphql(desc = "The cursor from the previous page.")] after: Option<String>,
        #[graphql(desc = "The maximum number of library roots to return.")] first: Option<i32>,
    ) -> GqlResult<IntakeLibraryDriveBindingsPayload> {
        let actor = require_app_permission(ctx, AppPermission::ManageSystemSettings).await?;
        let fields = ctx.look_ahead();
        let (page, summary) = app_from_ctx(ctx)?
            .intake_library_drive_bindings(
                &actor,
                &drive_id,
                after.as_deref(),
                u32::try_from(first.unwrap_or(50)).unwrap_or(0),
                fields.field("items").exists() || fields.field("nextCursor").exists(),
                fields.field("summary").exists(),
            )
            .await
            .map_err(to_gql_error)?;
        Ok(IntakeLibraryDriveBindingsPayload::from_page(page, summary))
    }

    /// State of the caller's execution review.
    async fn intake_execution_preview(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "The review ID.")] id: ID,
    ) -> GqlResult<IntakeExecutionPreviewPayload> {
        let actor = require_app_permission(ctx, AppPermission::ManageSystemSettings).await?;
        let app = app_from_ctx(ctx)?;
        let service = app
            .drive_connections()
            .and_then(|drive| drive.intake_execution_review())
            .map_err(to_gql_error)?;
        let review = service.get(&app, &actor, &id).await.map_err(to_gql_error)?;
        IntakeExecutionPreviewPayload::for_review(service, review, ctx.look_ahead())
            .await
            .map_err(to_gql_error)
    }

    /// Counts reviewed files by action, including blocked files.
    async fn intake_execution_counts(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "The review ID.")] preview_id: ID,
    ) -> GqlResult<Vec<IntakeExecutionCountPayload>> {
        let actor = require_app_permission(ctx, AppPermission::ManageSystemSettings).await?;
        let app = app_from_ctx(ctx)?;
        app.drive_connections()
            .and_then(|drive| drive.intake_execution_review())
            .map_err(to_gql_error)?
            .counts(&app, &actor, &preview_id)
            .await
            .map(|counts| counts.into_iter().map(Into::into).collect())
            .map_err(to_gql_error)
    }

    /// Groups in an execution review. Defaults to 50 and allows at most 100.
    async fn intake_execution_groups(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "The review ID.")] preview_id: ID,
        #[graphql(desc = "The cursor from the previous page of this review.")] after: Option<
            String,
        >,
        #[graphql(desc = "The maximum number of groups to return.")] first: Option<i32>,
    ) -> GqlResult<IntakeExecutionGroupsPayload> {
        let actor = require_app_permission(ctx, AppPermission::ManageSystemSettings).await?;
        let app = app_from_ctx(ctx)?;
        app.drive_connections()
            .and_then(|drive| drive.intake_execution_review())
            .map_err(to_gql_error)?
            .groups(
                &app,
                &actor,
                &preview_id,
                after.as_deref(),
                u32::try_from(first.unwrap_or(50)).unwrap_or(0),
            )
            .await
            .map(Into::into)
            .map_err(to_gql_error)
    }

    /// Files in one execution group. Defaults to 50 and allows at most 100.
    async fn intake_execution_items(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "The review ID.")] preview_id: ID,
        #[graphql(desc = "The title group ID.")] group_id: ID,
        #[graphql(desc = "The cursor from the previous page of this group.")] after: Option<String>,
        #[graphql(desc = "The maximum number of files to return.")] first: Option<i32>,
    ) -> GqlResult<IntakeExecutionItemsPayload> {
        let actor = require_app_permission(ctx, AppPermission::ManageSystemSettings).await?;
        let app = app_from_ctx(ctx)?;
        app.drive_connections()
            .and_then(|drive| drive.intake_execution_review())
            .map_err(to_gql_error)?
            .items(
                &app,
                &actor,
                &preview_id,
                &group_id,
                after.as_deref(),
                u32::try_from(first.unwrap_or(50)).unwrap_or(0),
            )
            .await
            .map(Into::into)
            .map_err(to_gql_error)
    }

    /// Reads an approval owned by the caller.
    async fn intake_execution(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "The execution ID.")] id: ID,
    ) -> GqlResult<IntakeExecutionPayload> {
        let actor = require_app_permission(ctx, AppPermission::ManageSystemSettings).await?;
        let app = app_from_ctx(ctx)?;
        let service = app
            .drive_connections()
            .and_then(|drive| drive.intake_execution())
            .map_err(to_gql_error)?;
        let run = service.get(&app, &actor, &id).await.map_err(to_gql_error)?;
        IntakeExecutionPayload::for_run(service, run, ctx.look_ahead())
            .await
            .map_err(to_gql_error)
    }

    /// Lists approvals owned by the caller with current library access.
    async fn intake_execution_history(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "The cursor from the previous page.")] after: Option<String>,
        #[graphql(desc = "Page size from 1 through 100.", default = 50)] first: i32,
    ) -> GqlResult<IntakeExecutionHistoryPayload> {
        let actor = require_app_permission(ctx, AppPermission::ManageSystemSettings).await?;
        let app = app_from_ctx(ctx)?;
        let service = app
            .drive_connections()
            .and_then(|drive| drive.intake_execution())
            .map_err(to_gql_error)?;
        let page = service
            .history(
                &app,
                &actor,
                after.as_deref(),
                u32::try_from(first).unwrap_or(0),
            )
            .await
            .map_err(to_gql_error)?;
        IntakeExecutionHistoryPayload::for_page(service, page, ctx.look_ahead())
            .await
            .map_err(to_gql_error)
    }

    /// Lists complete journaled intents for an approved execution.
    async fn intake_execution_effects(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "The execution ID.")] execution_id: ID,
        #[graphql(desc = "The review group ID, or omit to read all groups.")] group_id: Option<ID>,
        #[graphql(desc = "The cursor from the previous page.")] after: Option<String>,
        #[graphql(desc = "Page size from 1 through 100.", default = 50)] first: i32,
    ) -> GqlResult<IntakeExecutionEffectsPayload> {
        let actor = require_app_permission(ctx, AppPermission::ManageSystemSettings).await?;
        let app = app_from_ctx(ctx)?;
        app.drive_connections()
            .and_then(|drive| drive.intake_execution())
            .map_err(to_gql_error)?
            .effects(
                &app,
                &actor,
                &execution_id,
                group_id.as_ref().map(|id| id.0.as_str()),
                after.as_deref(),
                u32::try_from(first).unwrap_or(0),
            )
            .await
            .map(Into::into)
            .map_err(to_gql_error)
    }

    /// Reviews an undo of a group or of the original archival execution.
    async fn preview_intake_undo(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "The original execution ID.")] execution_id: ID,
        #[graphql(desc = "The original group ID, or omit to review the entire execution.")]
        group_id: Option<ID>,
        #[graphql(desc = "The cursor from the previous page of this review.")] after: Option<
            String,
        >,
        #[graphql(desc = "Page size from 1 through 100.", default = 50)] first: i32,
    ) -> GqlResult<IntakeUndoPreviewPayload> {
        let actor = require_app_permission(ctx, AppPermission::ManageSystemSettings).await?;
        let app = app_from_ctx(ctx)?;
        app.drive_connections()
            .and_then(|drive| drive.intake_execution())
            .map_err(to_gql_error)?
            .preview_undo(
                &app,
                &actor,
                UndoScope {
                    run_id: execution_id.0,
                    group_id: group_id.map(|id| id.0),
                },
                after.as_deref(),
                u32::try_from(first).unwrap_or(0),
                PreviewFields {
                    verify_live: ctx.look_ahead().field("items").field("reason").exists(),
                    count_files: ctx.look_ahead().field("fileCount").exists(),
                },
            )
            .await
            .map(Into::into)
            .map_err(to_gql_error)
    }

    /// The caller's saved intake profiles. Defaults to 50 and allows at most 100.
    async fn intake_profiles(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "The cursor returned by the previous profile page.")] after: Option<
            String,
        >,
        #[graphql(desc = "The maximum number of profiles to return.")] first: Option<i32>,
    ) -> GqlResult<IntakeProfilesPayload> {
        let actor = require_app_permission(ctx, AppPermission::ManageSystemSettings).await?;
        app_from_ctx(ctx)?
            .drive_connections()
            .map_err(to_gql_error)?
            .inventory()
            .map_err(to_gql_error)?
            .profiles(
                &actor.id,
                after.as_deref(),
                u32::try_from(first.unwrap_or(50)).unwrap_or(0),
            )
            .await
            .map(Into::into)
            .map_err(to_gql_error)
    }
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
