use async_graphql::{Context, Enum, ID, InputObject, Object, Result as GqlResult};
use chrono::{DateTime, Utc};
use scryer_application::AppError;
use scryer_application::external_work as work;
use scryer_interface_media::types::{ExternalWorkItemResult, Long};

use scryer_interface_core::{actor_from_ctx, app_from_ctx, to_gql_error};
use scryer_interface_media::mappers::from_job_run;
use scryer_interface_media::types::{IntoApplication, JobKeyValue, JobRunPayload};

/// Unit used to measure progress for an external run.
#[derive(Enum, Clone, Copy, Eq, PartialEq)]
enum ExternalWorkUnit {
    /// Count individual items.
    Items,
    /// Count bytes.
    Bytes,
}

/// Desired state returned to the producer on each report.
#[derive(Enum, Clone, Copy, Eq, PartialEq)]
enum ExternalWorkCommand {
    /// Keep running or resume if paused.
    None,
    /// Pause work and keep reporting.
    Pause,
    /// Resume paused work. Reports currently return NONE for this state.
    Resume,
    /// Stop work and report the final outcome.
    Stop,
}

/// Request to change the state of an external run.
#[derive(Enum, Clone, Copy, Eq, PartialEq)]
enum ExternalWorkControl {
    /// Ask the producer to pause work.
    Pause,
    /// Ask the producer to resume work.
    Resume,
    /// Ask the producer to stop work.
    Stop,
}

/// Final outcome reported by the producer.
#[derive(Enum, Clone, Copy, Eq, PartialEq)]
enum ExternalWorkOutcome {
    /// The run completed successfully.
    Completed,
    /// The run completed with warnings.
    Warning,
    /// The run failed.
    Failed,
    /// The run was cancelled.
    Cancelled,
}

/// Details for registering an external run or recovering it by replay key.
#[derive(InputObject)]
struct StartExternalWorkInput {
    /// Optional replay key scoped to this user, up to 128 characters.
    key: Option<String>,
    /// Display name, up to 80 characters.
    name: String,
    /// SCREAMING_SNAKE identifier, up to 40 characters.
    kind: String,
    /// Name of the server running the work, up to 128 characters.
    server: Option<String>,
    /// Unit for progress counts and rate.
    unit: ExternalWorkUnit,
    /// Total units of work, if known at registration.
    total: Option<Long>,
    /// Minutes without a report before losing signal, 1 to 60, default 5.
    timeout_minutes: Option<i32>,
}

/// Result of one recent item in a progress report.
#[derive(InputObject)]
struct ExternalWorkItemInput {
    /// Item name, up to 256 characters.
    name: String,
    /// Processing result for this item.
    result: ExternalWorkItemResult,
    /// Label before processing, up to 256 characters.
    before: Option<String>,
    /// Label after processing, up to 256 characters.
    after: Option<String>,
    /// Producer's error code for this item, up to 80 characters.
    error_code: Option<String>,
}

/// Current progress snapshot for an external run.
#[derive(InputObject)]
struct ReportExternalWorkInput {
    /// Units processed so far.
    done: Long,
    /// Omission keeps the previous total.
    total: Option<Long>,
    /// Number of failures so far.
    failed: Long,
    /// Units per second.
    rate: Option<f64>,
    /// Estimated completion time in UTC.
    estimated_finish_at: Option<DateTime<Utc>>,
    /// Current status message, up to 256 characters.
    message: Option<String>,
    /// Snapshot of at most 20 recent items. Omission clears the list.
    items: Option<Vec<ExternalWorkItemInput>>,
}

#[derive(Default)]
pub struct JobMutations;

#[Object]
impl JobMutations {
    /// Register external work or recover its run by replay key. Requires system settings management.
    /// If the run for `key` has ended, this returns that finished run. Use a new `key` to run it again.
    async fn start_external_work(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "Registration details for the external run.")]
        input: StartExternalWorkInput,
    ) -> GqlResult<JobRunPayload> {
        let app = app_from_ctx(ctx)?;
        let actor = actor_from_ctx(ctx)?;
        let start = work::Start {
            name: input.name,
            kind: input.kind,
            key: input.key,
            server: input.server,
            total: input.total.map(|n| n.0),
            timeout_minutes: input.timeout_minutes,
            unit: match input.unit {
                ExternalWorkUnit::Items => work::Unit::Items,
                ExternalWorkUnit::Bytes => work::Unit::Bytes,
            },
        };
        app.start_external_work(&actor, start)
            .await
            .map(from_job_run)
            .map_err(to_gql_error)
    }

    /// Report a snapshot. Every response repeats the desired state. Apply it idempotently:
    /// PAUSE means stay paused, STOP means stop, and NONE means run or resume.
    /// Keep reporting while paused. Requires system settings management.
    async fn report_external_work(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "Id of the external run to update.")] id: ID,
        #[graphql(desc = "Current progress and recent item results.")]
        input: ReportExternalWorkInput,
    ) -> GqlResult<ExternalWorkCommand> {
        let app = app_from_ctx(ctx)?;
        let actor = actor_from_ctx(ctx)?;
        let report = work::Report {
            done: input.done.0,
            total: input.total.map(|n| n.0),
            failed: input.failed.0,
            rate: input.rate,
            estimated_finish_at: input.estimated_finish_at,
            message: input.message,
            items: input
                .items
                .unwrap_or_default()
                .into_iter()
                .take(21)
                .map(|item| work::Item {
                    name: item.name,
                    before: item.before,
                    after: item.after,
                    error_code: item.error_code,
                    result: match item.result {
                        ExternalWorkItemResult::Ok => work::ItemResult::Ok,
                        ExternalWorkItemResult::Failed => work::ItemResult::Failed,
                        ExternalWorkItemResult::Skipped => work::ItemResult::Skipped,
                    },
                })
                .collect(),
        };
        Ok(
            match app
                .report_external_work(&actor, id.as_str(), report)
                .await
                .map_err(to_gql_error)?
            {
                None => ExternalWorkCommand::None,
                Some(work::Command::Pause) => ExternalWorkCommand::Pause,
                Some(work::Command::Resume) => ExternalWorkCommand::Resume,
                Some(work::Command::Stop) => ExternalWorkCommand::Stop,
            },
        )
    }

    /// End external work with the producer's outcome, even after a STOP request.
    /// Requires system settings management.
    async fn finish_external_work(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "Id of the external run to finish.")] id: ID,
        #[graphql(desc = "Final outcome reported by the producer.")] outcome: ExternalWorkOutcome,
    ) -> GqlResult<JobRunPayload> {
        let app = app_from_ctx(ctx)?;
        let actor = actor_from_ctx(ctx)?;
        let outcome = match outcome {
            ExternalWorkOutcome::Completed => work::Outcome::Completed,
            ExternalWorkOutcome::Warning => work::Outcome::Warning,
            ExternalWorkOutcome::Failed => work::Outcome::Failed,
            ExternalWorkOutcome::Cancelled => work::Outcome::Cancelled,
        };
        app.finish_external_work(&actor, id.as_str(), outcome)
            .await
            .map(from_job_run)
            .map_err(to_gql_error)
    }

    /// Set the desired state returned on every report. Requires system settings management.
    async fn control_external_work(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "Id of the external run to control.")] id: ID,
        #[graphql(desc = "State change to request from the producer.")]
        command: ExternalWorkControl,
    ) -> GqlResult<JobRunPayload> {
        let app = app_from_ctx(ctx)?;
        let actor = actor_from_ctx(ctx)?;
        let command = match command {
            ExternalWorkControl::Pause => work::Command::Pause,
            ExternalWorkControl::Resume => work::Command::Resume,
            ExternalWorkControl::Stop => work::Command::Stop,
        };
        app.control_external_work(&actor, id.as_str(), command)
            .await
            .map(from_job_run)
            .map_err(to_gql_error)
    }

    /// Start the configured background job, or a scheduled script when the key is
    /// `CUSTOM_JOB`, and return its accepted run snapshot.
    async fn trigger_job(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "Job key identifying the server-side job to start.")] job_key: JobKeyValue,
        #[graphql(
            desc = "Scheduled script to run; required with `CUSTOM_JOB` and rejected with any other key."
        )]
        custom_job_id: Option<ID>,
    ) -> GqlResult<JobRunPayload> {
        let app = app_from_ctx(ctx)?;
        let actor = actor_from_ctx(ctx)?;
        let run = match (job_key, custom_job_id) {
            (JobKeyValue::CustomJob, Some(custom_job_id)) => {
                app.trigger_custom_job(&actor, custom_job_id.as_str()).await
            }
            (JobKeyValue::CustomJob, None) => Err(AppError::validation_refused(
                scryer_interface_core::refusal::INTERFACE_CUSTOM_JOB_ID_REQUIRED,
                "customJobId is required for CUSTOM_JOB",
            )),
            (_, Some(_)) => Err(AppError::validation_refused(
                scryer_interface_core::refusal::INTERFACE_CUSTOM_JOB_ID_UNEXPECTED,
                "customJobId is only accepted with CUSTOM_JOB",
            )),
            (job_key, None) => app.trigger_job(&actor, job_key.into_application()).await,
        }
        .map_err(to_gql_error)?;
        Ok(from_job_run(run))
    }

    /// Ask an active run to stop. The run moves to `CANCELLING` and ends when its
    /// work reaches a safe point. Allowed for the run's owner and for users who
    /// manage system settings.
    async fn cancel_job_run(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "Id of the active run.")] id: ID,
    ) -> GqlResult<JobRunPayload> {
        let app = app_from_ctx(ctx)?;
        let actor = actor_from_ctx(ctx)?;
        let run = app
            .cancel_job_run(&actor, id.as_str())
            .await
            .map_err(to_gql_error)?;
        Ok(from_job_run(run))
    }

    /// Pause an active run whose controls say it can be paused. Allowed for the
    /// run's owner and for users who manage system settings.
    async fn pause_job_run(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "Id of the active run.")] id: ID,
    ) -> GqlResult<JobRunPayload> {
        let app = app_from_ctx(ctx)?;
        let actor = actor_from_ctx(ctx)?;
        let run = app
            .pause_job_run(&actor, id.as_str())
            .await
            .map_err(to_gql_error)?;
        Ok(from_job_run(run))
    }

    /// Resume a paused run. Allowed for the run's owner and for users who manage
    /// system settings.
    async fn resume_job_run(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "Id of the paused run.")] id: ID,
    ) -> GqlResult<JobRunPayload> {
        let app = app_from_ctx(ctx)?;
        let actor = actor_from_ctx(ctx)?;
        let run = app
            .resume_job_run(&actor, id.as_str())
            .await
            .map_err(to_gql_error)?;
        Ok(from_job_run(run))
    }

    /// Dismiss failed runs, so `failedJobRuns` leaves them out; they stay in the
    /// job history. A system settings manager may dismiss any, anyone else their
    /// own. Other ids change nothing. Returns how many runs were dismissed.
    async fn dismiss_failed_job_runs(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "Ids of the failed runs.")] ids: Vec<ID>,
    ) -> GqlResult<i32> {
        let app = app_from_ctx(ctx)?;
        let actor = actor_from_ctx(ctx)?;
        let ids: Vec<String> = ids.into_iter().map(|id| id.to_string()).collect();
        let dismissed = app
            .dismiss_failed_job_runs(&actor, &ids)
            .await
            .map_err(to_gql_error)?;
        Ok(i32::try_from(dismissed).unwrap_or(i32::MAX))
    }
}
