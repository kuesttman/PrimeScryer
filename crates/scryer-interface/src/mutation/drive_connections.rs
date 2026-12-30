//! Google Drive connection changes, for users who manage system settings,
//! with a recent second-factor check where form login is on. Key files are
//! accepted on input and never returned. Intake controls queue journaled work.

use async_graphql::{Context, ID, Object, Result as GqlResult};
use scryer_application::drive_connections::{DriveConnections, SecretText};
use scryer_application::intake::{
    InventoryState,
    archive_scope::SetLibraryDriveBinding,
    execution::undo::{UndoRequest, UndoScope},
    execution::{Approval, Command, Control, Execution, Run},
    execution_review::{Request, Selection},
    identification::GroupResolution,
    refusal,
};
use scryer_domain::AppPermission;
use scryer_interface_core::require_app_permission;

use crate::context::{app_from_ctx, require_config_app_permission, to_gql_error};
use crate::types::{
    DriveAccountTestPayload, DriveKeyFile, DriveKeyUploadPayload, DriveOAuthSecret,
    DriveOAuthStartPayload, DriveRootPayload, IntakeBatchPayload, IntakeDiscardPathPayload,
    IntakeExecutionApprovalMode, IntakeExecutionPayload, IntakeExecutionPreviewPayload,
    IntakeLibraryDriveBindingPayload, IntakeProfilePayload, Long, ResolveIntakeGroupInput,
    StartIntakeIdentificationInput, StartIntakePreviewInput,
};

/// Google Drive connection changes.
#[derive(Default)]
pub struct DriveConnectionMutations;

async fn connections(
    ctx: &Context<'_>,
) -> GqlResult<(std::sync::Arc<DriveConnections>, scryer_domain::User)> {
    let actor = require_config_app_permission(ctx, AppPermission::ManageSystemSettings).await?;
    let app = app_from_ctx(ctx)?;
    let connections = app.drive_connections().map_err(to_gql_error)?.clone();
    Ok((connections, actor))
}

async fn intake(
    ctx: &Context<'_>,
) -> GqlResult<(std::sync::Arc<DriveConnections>, scryer_domain::User)> {
    let actor = require_app_permission(ctx, AppPermission::ManageSystemSettings).await?;
    let drive = app_from_ctx(ctx)?
        .drive_connections()
        .map_err(to_gql_error)?
        .clone();
    Ok((drive, actor))
}

/// The change is already saved here, so a failed progress read must not report it as refused.
async fn saved_run(ctx: &Context<'_>, service: &Execution, run: Run) -> IntakeExecutionPayload {
    let (payload, error) =
        IntakeExecutionPayload::for_saved_run(service, run, ctx.look_ahead()).await;
    if let Some(error) = error {
        tracing::warn!(%error, "intake execution progress is unavailable");
    }
    payload
}

async fn control_execution(
    ctx: &Context<'_>,
    execution_id: ID,
    expected_version: Long,
    command: Command,
) -> GqlResult<IntakeExecutionPayload> {
    let (drive, actor) = intake(ctx).await?;
    let service = drive.intake_execution().map_err(to_gql_error)?;
    let run = service
        .control(
            &app_from_ctx(ctx)?,
            &actor,
            Control {
                id: execution_id.0,
                expected_version: expected_version.0,
                command,
            },
        )
        .await
        .map_err(to_gql_error)?;
    Ok(saved_run(ctx, service, run).await)
}

async fn change_intake(
    ctx: &Context<'_>,
    batch_id: ID,
    state: InventoryState,
) -> GqlResult<IntakeBatchPayload> {
    let (drive, actor) = intake(ctx).await?;
    drive
        .inventory()
        .map_err(to_gql_error)?
        .change(&actor.id, &batch_id, state)
        .await
        .map(Into::into)
        .map_err(to_gql_error)
}

#[Object]
impl DriveConnectionMutations {
    /// Connects service accounts from their JSON key files. One result per
    /// file, in order. The upload is not all or nothing: the usable files are
    /// stored even when others are refused.
    async fn add_drive_service_accounts(
        &self,
        ctx: &Context<'_>,
        #[graphql(secret, desc = "The text of each service account JSON key file.")] key_files: Vec<
            DriveKeyFile,
        >,
    ) -> GqlResult<Vec<DriveKeyUploadPayload>> {
        let (connections, actor) = connections(ctx).await?;
        let outcomes = connections
            .add_service_accounts(
                key_files
                    .into_iter()
                    .map(|file| SecretText::new(file.into_text()))
                    .collect(),
                Some(actor.id),
            )
            .await
            .map_err(to_gql_error)?;
        Ok(outcomes.into_iter().map(Into::into).collect())
    }

    /// Replaces the stored key of an account with another key of the same
    /// account and disables its write access.
    async fn replace_drive_account_key(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "The connected account.")] account_id: ID,
        #[graphql(secret, desc = "The text of the new JSON key file. Never returned.")]
        key_file: DriveKeyFile,
    ) -> GqlResult<bool> {
        let (connections, actor) = connections(ctx).await?;
        if let Some(event) = connections
            .replace_key(
                &actor.id,
                &account_id,
                SecretText::new(key_file.into_text()),
            )
            .await
            .map_err(to_gql_error)?
        {
            app_from_ctx(ctx)?.publish_stored_domain_event(&event).await;
        }
        Ok(true)
    }

    /// Changes restricted write access for one Drive account. Returns a Google
    /// consent flow when enabling writes requires it, or null when applied.
    async fn set_drive_account_write_access(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "The connected account.")] account_id: ID,
        #[graphql(desc = "The write access revision last read by the caller.")]
        expected_revision: Long,
        #[graphql(desc = "Whether to allow restricted writes.")] enabled: bool,
    ) -> GqlResult<Option<DriveOAuthStartPayload>> {
        let (connections, actor) = connections(ctx).await?;
        let (consent, event) = connections
            .set_write_access(&actor.id, &account_id, expected_revision.0, enabled)
            .await
            .map_err(to_gql_error)?;
        if let Some(event) = event {
            app_from_ctx(ctx)?.publish_stored_domain_event(&event).await;
        }
        Ok(consent.map(Into::into))
    }

    /// Starts a read-only Google sign-in. The pending authorization expires
    /// after ten minutes and can only be completed by the initiating user.
    #[graphql(name = "beginDriveOAuth")]
    async fn begin_drive_oauth(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "The Google account to reconnect, when replacing credentials.")]
        account_id: Option<ID>,
        #[graphql(
            secret,
            desc = "OAuth client JSON, or JSON with client_id and client_secret. Omit to reuse the existing client."
        )]
        client: Option<DriveOAuthSecret>,
        #[graphql(desc = "Allow replacing the connected Google account with a different account.")]
        allow_account_change: Option<bool>,
    ) -> GqlResult<DriveOAuthStartPayload> {
        let (connections, actor) = connections(ctx).await?;
        connections
            .begin_oauth(
                &actor.id,
                account_id.as_ref().map(|id| id.as_str()),
                client.map(|input| SecretText::new(input.into_text())),
                allow_account_change.unwrap_or(false),
            )
            .await
            .map(Into::into)
            .map_err(to_gql_error)
    }

    /// Exchanges the Google return and seals the credentials. Applies write
    /// access only for a completed write consent.
    #[graphql(name = "finishDriveOAuth")]
    async fn finish_drive_oauth(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "The pending authorization returned when signing in.")] flow_id: ID,
        #[graphql(
            secret,
            desc = "The returned URL or the authorization code. Never returned."
        )]
        response: DriveOAuthSecret,
    ) -> GqlResult<bool> {
        let (connections, actor) = connections(ctx).await?;
        if let Some(event) = connections
            .finish_oauth(&actor.id, &flow_id, SecretText::new(response.into_text()))
            .await
            .map_err(to_gql_error)?
        {
            app_from_ctx(ctx)?.publish_stored_domain_event(&event).await;
        }
        Ok(true)
    }

    /// Makes an account the one the instance uses.
    async fn set_primary_drive_account(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "The connected account.")] account_id: ID,
    ) -> GqlResult<bool> {
        let (connections, _) = connections(ctx).await?;
        connections
            .set_primary(&account_id)
            .await
            .map_err(to_gql_error)?;
        Ok(true)
    }

    /// Forgets the stored credential of an account. No Drive file changes.
    async fn remove_drive_account(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "The connected account.")] account_id: ID,
    ) -> GqlResult<bool> {
        let (connections, actor) = connections(ctx).await?;
        if let Some(event) = connections
            .remove_account(&actor.id, &account_id)
            .await
            .map_err(to_gql_error)?
        {
            app_from_ctx(ctx)?.publish_stored_domain_event(&event).await;
        }
        Ok(true)
    }

    /// Signs in with an account and lists what it can do in each shared drive.
    async fn test_drive_account(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "The connected account.")] account_id: ID,
    ) -> GqlResult<DriveAccountTestPayload> {
        let (connections, _) = connections(ctx).await?;
        let test = connections
            .test_account(&account_id)
            .await
            .map_err(to_gql_error)?;
        Ok(test.into())
    }

    /// Chooses the folder the instance may work in for one shared drive.
    async fn save_drive_root(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "The shared drive.")] drive_id: ID,
        #[graphql(desc = "The folder to work in; it must be in that shared drive.")] folder_id: ID,
    ) -> GqlResult<DriveRootPayload> {
        let (connections, _) = connections(ctx).await?;
        let root = connections
            .save_root(&drive_id, &folder_id)
            .await
            .map_err(to_gql_error)?;
        Ok(root.into())
    }

    /// Forgets the chosen folder of a shared drive. No Drive file changes.
    async fn remove_drive_root(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "The shared drive.")] drive_id: ID,
    ) -> GqlResult<bool> {
        let (connections, _) = connections(ctx).await?;
        connections
            .remove_root(&drive_id)
            .await
            .map_err(to_gql_error)?;
        Ok(true)
    }
    /// Starts a read-only recursive inventory of the selected Drive folder.
    async fn start_intake_preview(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "The folder and rules to scan.")] input: StartIntakePreviewInput,
    ) -> GqlResult<IntakeBatchPayload> {
        let (drive, actor) = intake(ctx).await?;
        drive
            .inventory()
            .map_err(to_gql_error)?
            .start(
                &drive,
                &actor.id,
                &input.root_id,
                &input.folder_id,
                input.folder_name,
                input.folder_path,
                input.rules.into_iter().map(Into::into).collect(),
                &input.request_id,
            )
            .await
            .map(Into::into)
            .map_err(to_gql_error)
    }

    /// Pauses the caller's intake scan at its last accepted page.
    async fn pause_intake_batch(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "The intake batch ID.")] batch_id: ID,
    ) -> GqlResult<IntakeBatchPayload> {
        change_intake(ctx, batch_id, InventoryState::Paused).await
    }

    /// Resumes the caller's paused intake scan from its saved cursor.
    async fn resume_intake_batch(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "The intake batch ID.")] batch_id: ID,
    ) -> GqlResult<IntakeBatchPayload> {
        change_intake(ctx, batch_id, InventoryState::Scanning).await
    }

    /// Cancels the caller's intake scan.
    async fn cancel_intake_batch(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "The intake batch ID.")] batch_id: ID,
    ) -> GqlResult<IntakeBatchPayload> {
        change_intake(ctx, batch_id, InventoryState::Cancelled).await
    }

    /// Queues identification of a completed inventory or rebuilds a preview using its current version.
    /// Rebuilding discards all manual group corrections.
    async fn start_intake_identification(
        &self,
        ctx: &Context<'_>,
        #[graphql(
            desc = "The inventory revision, expected plan version for a rebuild, and destination routes."
        )]
        input: StartIntakeIdentificationInput,
    ) -> GqlResult<bool> {
        let (drive, actor) = intake(ctx).await?;
        drive
            .intake_identification()
            .map_err(to_gql_error)?
            .start(
                &app_from_ctx(ctx)?,
                &actor,
                &input.batch_id,
                input.expected_revision.0,
                input.expected_plan_version.map(|version| version.0),
                input.routes.into_iter().map(Into::into).collect(),
            )
            .await
            .map_err(to_gql_error)?;
        Ok(true)
    }

    /// Resumes the caller's identification from its saved checkpoint after INTAKE_PLAN_FAILED
    /// or after access to the routes is restored following INTAKE_PLAN_ROUTE.
    /// Keeps all manual group corrections.
    async fn resume_intake_identification(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "The intake batch ID.")] batch_id: ID,
        #[graphql(desc = "The plan version most recently read by the caller.")]
        expected_plan_version: Long,
    ) -> GqlResult<bool> {
        let (drive, actor) = intake(ctx).await?;
        drive
            .intake_identification()
            .map_err(to_gql_error)?
            .resume(
                &app_from_ctx(ctx)?,
                &actor,
                &batch_id,
                expected_plan_version.0,
            )
            .await
            .map_err(to_gql_error)?;
        Ok(true)
    }

    /// Queues a versioned group correction and recalculates affected decisions.
    async fn resolve_intake_group(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "The group, its expected version and the operator's correction.")]
        input: ResolveIntakeGroupInput,
    ) -> GqlResult<bool> {
        let (drive, actor) = intake(ctx).await?;
        let season = input.season.map(u32::try_from).transpose().map_err(|_| {
            use scryer_application::intake::refusal::{GROUP_RESOLUTION, refused};
            to_gql_error(refused(GROUP_RESOLUTION, None, None))
        })?;
        drive
            .intake_identification()
            .map_err(to_gql_error)?
            .resolve(
                &app_from_ctx(ctx)?,
                &actor,
                &input.batch_id,
                &input.group_id,
                input.expected_version.0,
                GroupResolution {
                    keep: input.keep,
                    title_id: input.title_id.map(|id| id.0),
                    season,
                    kind: input.kind.map(Into::into),
                },
            )
            .await
            .map_err(to_gql_error)?;
        Ok(true)
    }

    /// Validates and saves the archive path for a connected shared drive.
    async fn set_intake_discard_path(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "The connected shared drive ID.")] drive_id: ID,
        #[graphql(desc = "The archive path relative to the shared drive root.")] path: String,
        #[graphql(desc = "The archive path version last read.")] expected_version: Long,
    ) -> GqlResult<IntakeDiscardPathPayload> {
        let actor = require_config_app_permission(ctx, AppPermission::ManageSystemSettings).await?;
        app_from_ctx(ctx)?
            .set_intake_discard_path(&actor, &drive_id, expected_version.0, &path)
            .await
            .map(Into::into)
            .map_err(to_gql_error)
    }

    /// Verifies and saves a library root binding using a bounded catalog sample and Drive reads.
    async fn set_intake_library_drive_binding(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "The connected shared drive ID.")] drive_id: ID,
        #[graphql(desc = "The local library root ID.")] library_root_id: ID,
        #[graphql(desc = "The version last read, or zero to create a binding.")]
        expected_version: Long,
        #[graphql(desc = "The Drive folder ID when binding the root to a folder.")]
        folder_id: Option<ID>,
        #[graphql(
            desc = "Whether the root is outside this drive. An empty catalog needs no file search, and a single catalog file must be absent from the drive."
        )]
        outside_drive: bool,
    ) -> GqlResult<IntakeLibraryDriveBindingPayload> {
        let actor = require_config_app_permission(ctx, AppPermission::ManageSystemSettings).await?;
        app_from_ctx(ctx)?
            .set_intake_library_drive_binding(
                &actor,
                SetLibraryDriveBinding {
                    drive_id: drive_id.0,
                    root_id: library_root_id.0,
                    folder_id: folder_id.map(|id| id.0),
                    outside_drive,
                    expected_version: expected_version.0,
                },
            )
            .await
            .map(Into::into)
            .map_err(to_gql_error)
    }

    /// Prepares a paginated execution review using only Drive reads.
    async fn start_intake_execution_preview(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "The intake batch ID.")] batch_id: ID,
        #[graphql(desc = "The inventory revision last read by the caller.")]
        expected_inventory_revision: Long,
        #[graphql(desc = "The plan version last read by the caller.")] expected_plan_version: Long,
        #[graphql(
            desc = "A caller-chosen ID that makes a repeated request return the same review."
        )]
        request_id: String,
    ) -> GqlResult<IntakeExecutionPreviewPayload> {
        let (drive, actor) = intake(ctx).await?;
        let service = drive.intake_execution_review().map_err(to_gql_error)?;
        let review = service
            .start(
                &app_from_ctx(ctx)?,
                &actor,
                Request {
                    owner: actor.id.clone(),
                    batch: batch_id.0,
                    request_id,
                    inventory_revision: expected_inventory_revision.0,
                    plan_version: expected_plan_version.0,
                },
            )
            .await
            .map_err(to_gql_error)?;
        IntakeExecutionPreviewPayload::for_review(service, review, ctx.look_ahead())
            .await
            .map_err(to_gql_error)
    }

    /// Changes the versioned selection. Supply group IDs or select all eligible groups.
    async fn set_intake_execution_selection(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "The review ID.")] preview_id: ID,
        #[graphql(desc = "The selection version last read by the caller.")]
        expected_selection_version: Long,
        #[graphql(desc = "The groups to change. Omit when changing all eligible groups.")]
        group_ids: Option<Vec<ID>>,
        #[graphql(desc = "Whether to change every eligible group.")] all_eligible: Option<bool>,
        #[graphql(desc = "Whether the groups become selected.")] selected: bool,
    ) -> GqlResult<IntakeExecutionPreviewPayload> {
        let (drive, actor) = intake(ctx).await?;
        let selection = match (all_eligible.unwrap_or(false), group_ids) {
            (true, None) => Selection::AllEligible,
            (false, Some(ids)) => Selection::Groups(ids.into_iter().map(|id| id.0).collect()),
            _ => {
                return Err(to_gql_error(refusal::refused(
                    refusal::EXEC_SELECTION_INELIGIBLE,
                    None,
                    None,
                )));
            }
        };
        let service = drive.intake_execution_review().map_err(to_gql_error)?;
        let review = service
            .select(
                &app_from_ctx(ctx)?,
                &actor,
                &preview_id,
                expected_selection_version.0,
                selection,
                selected,
            )
            .await
            .map_err(to_gql_error)?;
        let (payload, error) =
            IntakeExecutionPreviewPayload::for_saved_review(service, review, ctx.look_ahead())
                .await;
        if let Some(error) = error {
            tracing::warn!(%error, "intake selection totals are unavailable");
        }
        Ok(payload)
    }

    /// Seals the exact review and records its approved effects in the journal.
    async fn approve_intake_execution(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "The execution review ID.")] preview_id: ID,
        #[graphql(desc = "The plan version shown in the review.")] expected_plan_version: Long,
        #[graphql(desc = "The selection version to seal.")] expected_selection_version: Long,
        #[graphql(desc = "Which eligible groups to approve.")] mode: IntakeExecutionApprovalMode,
        #[graphql(desc = "The caller's idempotency key for this approval.")] request_id: String,
    ) -> GqlResult<IntakeExecutionPayload> {
        let (drive, actor) = intake(ctx).await?;
        let service = drive.intake_execution().map_err(to_gql_error)?;
        let run = service
            .approve(
                &app_from_ctx(ctx)?,
                &actor,
                Approval {
                    preview_id: preview_id.0,
                    expected_plan_version: expected_plan_version.0,
                    expected_selection_version: expected_selection_version.0,
                    mode: mode.into(),
                    request_id,
                },
            )
            .await
            .map_err(to_gql_error)?;
        Ok(saved_run(ctx, service, run).await)
    }

    /// Queues the exact approved archival execution.
    async fn start_intake_execution(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "The execution ID.")] execution_id: ID,
        #[graphql(desc = "The execution version the caller last read.")] expected_version: Long,
        #[graphql(desc = "The idempotency key for starting this execution.")] request_id: String,
    ) -> GqlResult<IntakeExecutionPayload> {
        control_execution(
            ctx,
            execution_id,
            expected_version,
            Command::Start { request_id },
        )
        .await
    }

    /// Stops a queued or running execution before its next dispatch.
    async fn pause_intake_execution(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "The execution ID.")] execution_id: ID,
        #[graphql(desc = "The execution version the caller last read.")] expected_version: Long,
    ) -> GqlResult<IntakeExecutionPayload> {
        control_execution(ctx, execution_id, expected_version, Command::Pause).await
    }

    /// Resumes a paused execution from its durable checkpoint.
    async fn resume_intake_execution(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "The execution ID.")] execution_id: ID,
        #[graphql(desc = "The execution version the caller last read.")] expected_version: Long,
    ) -> GqlResult<IntakeExecutionPayload> {
        control_execution(ctx, execution_id, expected_version, Command::Resume).await
    }

    /// Stops further dispatches and reconciles any possible Drive effect.
    async fn cancel_intake_execution(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "The execution ID.")] execution_id: ID,
        #[graphql(desc = "The execution version the caller last read.")] expected_version: Long,
    ) -> GqlResult<IntakeExecutionPayload> {
        control_execution(ctx, execution_id, expected_version, Command::Cancel).await
    }

    /// Closes an execution paused on a diverged effect, preserving its evidence and releasing reservations without writing to Drive.
    async fn close_diverged_intake_execution(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "The execution ID.")] execution_id: ID,
        #[graphql(desc = "The execution version the caller last read.")] expected_version: Long,
    ) -> GqlResult<IntakeExecutionPayload> {
        control_execution(ctx, execution_id, expected_version, Command::CloseDiverged).await
    }

    /// Queues the reviewed inverse moves under their own execution.
    async fn confirm_intake_undo(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "The original execution ID.")] execution_id: ID,
        #[graphql(desc = "The reviewed group ID, or omit for the reviewed entire execution.")]
        group_id: Option<ID>,
        #[graphql(desc = "The original execution version from the undo review.")] expected_version: Long,
        #[graphql(desc = "The caller's idempotency key for this undo.")] request_id: String,
    ) -> GqlResult<IntakeExecutionPayload> {
        let (drive, actor) = intake(ctx).await?;
        let service = drive.intake_execution().map_err(to_gql_error)?;
        let run = service
            .confirm_undo(
                &app_from_ctx(ctx)?,
                &actor,
                UndoRequest {
                    scope: UndoScope {
                        run_id: execution_id.0,
                        group_id: group_id.map(|id| id.0),
                    },
                    expected_version: expected_version.0,
                    request_id,
                },
            )
            .await
            .map_err(to_gql_error)?;
        Ok(saved_run(ctx, service, run).await)
    }

    /// Saves the source and rules of the caller's completed scan as a named profile.
    async fn save_intake_profile(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "The completed intake batch ID.")] batch_id: ID,
        #[graphql(desc = "The batch revision the caller last read.")] expected_revision: Long,
        #[graphql(desc = "Profile name, up to 128 bytes.")] name: String,
    ) -> GqlResult<IntakeProfilePayload> {
        let (drive, actor) = intake(ctx).await?;
        drive
            .inventory()
            .map_err(to_gql_error)?
            .save_profile(&actor.id, &batch_id, expected_revision.0, &name)
            .await
            .map(Into::into)
            .map_err(to_gql_error)
    }

    /// Deletes a saved profile belonging to the caller.
    async fn delete_intake_profile(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "The intake profile ID.")] id: ID,
    ) -> GqlResult<bool> {
        let (drive, actor) = intake(ctx).await?;
        drive
            .inventory()
            .map_err(to_gql_error)?
            .delete_profile(&actor.id, &id)
            .await
            .map_err(to_gql_error)?;
        Ok(true)
    }
}
