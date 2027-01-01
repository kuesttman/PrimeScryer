//! The background job run of a rule evaluation an operator asked for.
//!
//! A pass over a large library takes far longer than a request may, so the
//! request only starts a run of [`JobKey::LifecycleRuleEvaluation`] and
//! answers with it. The run carries the progress, the cancel control and the
//! result, and the generic reconciliation of interrupted runs closes one a
//! restart left behind. A run evaluates and records candidates; it never acts
//! on them.

use scryer_domain::{AppPermission, LifecycleRuleSet, MediaFacet, User};
use tracing::{Instrument, debug, warn};

use super::evaluation::{LifecycleEvaluationReport, LifecycleEvaluationTrigger};
use crate::error_reasons::lifecycle as reasons;
use crate::scripts::scheduler::LifecycleRuleFireGuard;
use crate::{
    AppError, AppResult, AppUseCase, DomainEventActor, JobKey, JobProgressUnit, JobRun,
    JobRunActivity, JobRunHandle, JobRunOutcome, JobRunProgress, JobRunRegistration, JobRunStatus,
    JobTriggerSource,
};

/// Operation type of the run that evaluates only `rule_set_id`. The run over
/// every rule keeps the job's own operation type.
fn rule_evaluation_operation_type(rule_set_id: &str) -> String {
    format!("{}:{rule_set_id}", JobKey::LifecycleRuleEvaluation.as_str())
}

/// The background run an evaluation reports to and stops for: how many of the
/// planned titles are evaluated, and whether the run was asked to stop.
pub(crate) struct LifecycleEvaluationFollow {
    handle: JobRunHandle,
    /// Titles per library and facet, without the facets turned off. `None`
    /// until planned, or when the count could not be read: progress then
    /// shows no total.
    titles: Option<Vec<(String, MediaFacet, u64)>>,
    total: u64,
    /// Titles of the rules that ended.
    ended: u64,
    /// Titles the current rule evaluated so far.
    current: u64,
}

impl LifecycleEvaluationFollow {
    fn new(handle: JobRunHandle) -> Self {
        Self {
            handle,
            titles: None,
            total: 0,
            ended: 0,
            current: 0,
        }
    }

    fn into_handle(self) -> JobRunHandle {
        self.handle
    }

    /// Whether the run was cancelled, or Scryer is shutting down.
    pub(super) fn stop_requested(&self) -> bool {
        self.handle.cancellation().is_cancelled()
    }

    /// Count the titles `rules` will walk, in one grouped read.
    pub(super) async fn plan(&mut self, app: &AppUseCase, rules: &[&LifecycleRuleSet]) {
        match app.lifecycle_evaluation_title_counts().await {
            Ok(titles) => {
                self.titles = Some(titles);
                self.total = rules.iter().map(|rule| self.titles_of(rule)).sum();
            }
            Err(error) => debug!(
                error = %error,
                "could not count the titles of a lifecycle evaluation; its progress shows no total"
            ),
        }
        self.publish().await;
    }

    /// One page of `titles` was evaluated and recorded.
    pub(super) async fn advance(&mut self, titles: usize) {
        self.current += titles as u64;
        self.publish().await;
    }

    /// `rule` was evaluated, failed, or was left to another run.
    pub(super) async fn end_rule(&mut self, rule: &LifecycleRuleSet) {
        self.ended += if self.titles.is_some() {
            self.titles_of(rule)
        } else {
            self.current
        };
        self.current = 0;
        self.publish().await;
    }

    fn titles_of(&self, rule: &LifecycleRuleSet) -> u64 {
        self.titles
            .iter()
            .flatten()
            .filter(|(library_id, _, _)| {
                rule.library_ids.is_empty() || rule.library_ids.contains(library_id)
            })
            .map(|(_, _, count)| count)
            .sum()
    }

    /// Show the progress. The handle keeps it in memory and stores it at a
    /// bounded rate.
    async fn publish(&mut self) {
        let done = self.ended + self.current;
        // Titles added while the pass runs must not show more done than
        // there is.
        let total = self.titles.is_some().then(|| self.total.max(done));
        self.handle
            .set_progress(JobRunProgress {
                done: i64::try_from(done).ok(),
                total: total.and_then(|total| i64::try_from(total).ok()),
                unit: Some(JobProgressUnit::Titles),
                ..JobRunProgress::default()
            })
            .await;
    }
}

/// What asking for an evaluation run came to.
enum LifecycleEvaluationStart {
    Started(JobRun),
    /// A run is already doing what was asked for.
    AlreadyRunning(JobRun),
    /// Work that is not an evaluation run of this scope holds the rule, or
    /// the job.
    Busy,
}

/// What a finished pass over every rule stores on its job run.
pub(crate) struct LifecycleEvaluationSummary {
    pub(crate) text: String,
    pub(crate) json: Option<String>,
    /// Some rule failed; the others were evaluated.
    pub(crate) warning: bool,
}

/// Lease bookkeeping runs whether or not the gate is open, so it is reported
/// on both paths: an operator reading "nothing was evaluated" still needs to
/// see that leases moved.
pub(crate) fn lifecycle_evaluation_summary(
    report: &LifecycleEvaluationReport,
) -> LifecycleEvaluationSummary {
    let json = serde_json::to_string(report).ok();
    let lease_text = format!(
        "{} request lease(s) expired, {} started",
        report.leases_expired, report.leases_activated
    );
    if !report.gate_enabled {
        return LifecycleEvaluationSummary {
            text: format!(
                "Lifecycle evaluation is disabled by the instance gate; nothing was evaluated ({lease_text})"
            ),
            json,
            warning: false,
        };
    }
    let mut text = format!(
        "Evaluated {} rule(s) over {} title(s): {} candidate(s) opened, {} canceled, {} superseded, {} held; {lease_text}",
        report.rules_evaluated,
        report.titles_evaluated,
        report.candidates_created,
        report.candidates_canceled,
        report.candidates_superseded,
        report.candidates_held,
    );
    if report.rules_failed > 0 {
        text.push_str(&format!(
            "; {} rule(s) failed and their candidates were held",
            report.rules_failed
        ));
    }
    LifecycleEvaluationSummary {
        text,
        json,
        warning: report.rules_failed > 0,
    }
}

/// How an evaluation's job run ends: the outcome, and the reason code it
/// records when it is not a plain success.
fn evaluation_run_end(
    scoped: bool,
    cancelled: bool,
    result: AppResult<LifecycleEvaluationReport>,
) -> (Option<&'static str>, JobRunOutcome) {
    let failed = |reason: &'static str, error_text: String| {
        (Some(reason), JobRunOutcome::Failed { error_text })
    };
    let report = match result {
        Ok(report) => report,
        Err(error) => {
            return failed(
                error.reason().unwrap_or(reasons::RULE_EVALUATION_FAILED),
                error.to_string(),
            );
        }
    };
    if report.stopped {
        if !cancelled {
            return failed(
                reasons::EVALUATION_INTERRUPTED,
                "Scryer shut down before the evaluation reached every title".to_string(),
            );
        }
        // The handle records the cancel reason.
        return (
            None,
            JobRunOutcome::Cancelled {
                summary_text: Some(format!(
                    "Cancelled after {} title(s): {} candidate(s) opened, {} canceled",
                    report.titles_evaluated, report.candidates_created, report.candidates_canceled
                )),
                summary_json: serde_json::to_string(&report).ok(),
            },
        );
    }
    if !scoped {
        let summary = lifecycle_evaluation_summary(&report);
        return (
            (!report.gate_enabled).then_some(reasons::EVALUATION_GATE_DISABLED),
            JobRunOutcome::Finished {
                summary_text: Some(summary.text),
                summary_json: summary.json,
                library_scan_progress: None,
                status: summary.warning.then_some(JobRunStatus::Warning),
            },
        );
    }
    if let Some(failure) = &report.first_failure {
        return failed(
            failure.reason.unwrap_or(reasons::RULE_EVALUATION_FAILED),
            failure.message.clone(),
        );
    }
    if report.gate_enabled && report.rules_considered == 0 {
        return failed(
            reasons::RULE_SET_NOT_FOUND,
            "the lifecycle rule was deleted before it was evaluated".to_string(),
        );
    }
    // The gate, or the rule, was turned off between the request and the run.
    let skipped = if !report.gate_enabled {
        Some((
            reasons::EVALUATION_GATE_DISABLED,
            "the instance lifecycle evaluation gate is off, so nothing was evaluated",
        ))
    } else if report.rules_evaluated == 0 {
        Some((
            reasons::RULE_DISABLED,
            "the lifecycle rule is disabled, so it was not evaluated",
        ))
    } else {
        None
    };
    (
        skipped.map(|(reason, _)| reason),
        JobRunOutcome::Finished {
            summary_text: Some(skipped.map_or_else(
                || {
                    format!(
                        "Evaluated {} title(s): {} candidate(s) opened, {} canceled",
                        report.titles_evaluated,
                        report.candidates_created,
                        report.candidates_canceled
                    )
                },
                |(_, text)| text.to_string(),
            )),
            summary_json: serde_json::to_string(&report).ok(),
            library_scan_progress: None,
            status: None,
        },
    )
}

impl AppUseCase {
    /// Evaluate one rule, or every enabled rule, in the background.
    ///
    /// Returns as soon as the run is registered. Asking again while the same
    /// evaluation runs starts nothing and returns that run.
    pub async fn run_lifecycle_evaluation_now(
        &self,
        actor: &User,
        rule_set_id: Option<String>,
    ) -> AppResult<LifecycleEvaluationTrigger> {
        self.require_app_permission(actor, AppPermission::ManageSystemSettings)
            .await?;

        let declined = |reason: &'static str, message: String| LifecycleEvaluationTrigger {
            started: false,
            message: Some(message),
            job_run: None,
            reason: Some(reason),
        };
        if !self.load_lifecycle_gates().await?.evaluation_enabled {
            return Ok(declined(
                reasons::EVALUATION_GATE_DISABLED,
                "the instance lifecycle evaluation gate is off, so nothing was evaluated"
                    .to_string(),
            ));
        }
        let rule_set = match rule_set_id {
            Some(rule_set_id) => {
                let rule_set = self.require_lifecycle_rule_set(&rule_set_id).await?;
                if !rule_set.evaluates() {
                    return Ok(declined(
                        reasons::RULE_DISABLED,
                        format!(
                            "lifecycle rule {} is disabled, so it was not evaluated",
                            rule_set.name
                        ),
                    ));
                }
                Some(rule_set)
            }
            None => None,
        };

        let start = self
            .start_lifecycle_evaluation_run(actor, rule_set.as_ref())
            .await?;
        Ok(match start {
            LifecycleEvaluationStart::Started(run) => LifecycleEvaluationTrigger {
                started: true,
                message: Some("Lifecycle evaluation started".to_string()),
                job_run: Some(run),
                reason: None,
            },
            LifecycleEvaluationStart::AlreadyRunning(run) => LifecycleEvaluationTrigger {
                job_run: Some(run),
                ..declined(
                    reasons::EVALUATION_ALREADY_RUNNING,
                    "this lifecycle evaluation is already in progress".to_string(),
                )
            },
            LifecycleEvaluationStart::Busy => match rule_set {
                Some(rule_set) => declined(
                    reasons::RULE_ALREADY_RUNNING,
                    format!("lifecycle rule {} is already running", rule_set.name),
                ),
                None => declined(
                    reasons::EVALUATION_ALREADY_RUNNING,
                    "a lifecycle evaluation run is already in progress".to_string(),
                ),
            },
        })
    }

    /// Run the job over every rule for `actor`, who asked for it by its job
    /// key. With the evaluation gate off it still keeps the request leases.
    pub(crate) async fn start_manual_lifecycle_evaluation(
        &self,
        actor: &User,
    ) -> AppResult<JobRun> {
        match self.start_lifecycle_evaluation_run(actor, None).await? {
            LifecycleEvaluationStart::Started(run) => Ok(run),
            LifecycleEvaluationStart::AlreadyRunning(_) | LifecycleEvaluationStart::Busy => {
                Err(AppError::validation_refused(
                    crate::error_reasons::jobs::ALREADY_RUNNING,
                    format!(
                        "{} is already running",
                        JobKey::LifecycleRuleEvaluation.display_name()
                    ),
                ))
            }
        }
    }

    async fn start_lifecycle_evaluation_run(
        &self,
        actor: &User,
        rule_set: Option<&LifecycleRuleSet>,
    ) -> AppResult<LifecycleEvaluationStart> {
        let job_key = JobKey::LifecycleRuleEvaluation;
        let operation_type = rule_set.map_or_else(
            || job_key.as_str().to_string(),
            |rule_set| rule_evaluation_operation_type(&rule_set.id),
        );
        // Held until the run is in the tracker, so two requests at once
        // start one run and both get it.
        let _start = self
            .runtime
            .jobs
            .lifecycle_evaluation_start_lock
            .lock()
            .await;
        if let Some(active) = self
            .runtime
            .jobs
            .job_run_tracker
            .active_operation(job_key, &operation_type)
            .await
        {
            // The scheduled run of this job only keeps the request leases.
            return Ok(if active.trigger_source == JobTriggerSource::Manual {
                LifecycleEvaluationStart::AlreadyRunning(active)
            } else {
                LifecycleEvaluationStart::Busy
            });
        }
        // The same claim a scheduled fire takes: a rule never evaluates or
        // acts beside itself. A pass over every rule claims each in turn.
        let claim = match rule_set {
            Some(rule_set) => match self.claim_lifecycle_rule_run(&rule_set.id) {
                Some(claim) => Some(claim),
                None => return Ok(LifecycleEvaluationStart::Busy),
            },
            None => None,
        };
        let handle = self
            .register_job_run(
                JobRunRegistration::new(
                    job_key,
                    JobTriggerSource::Manual,
                    DomainEventActor::from(actor),
                )
                .operation_type(operation_type)
                .owner(Some(actor.id.clone()))
                .activity(JobRunActivity {
                    trigger_ref_id: rule_set.map(|rule_set| rule_set.id.clone()),
                    ..JobRunActivity::default()
                })
                .cancellable()
                .cancellation(self.restore_coordinator().shutdown_workers.child_token()),
            )
            .await?;
        let accepted = self.registered_run_payload(&handle).await;

        let log_span = crate::jobs::jobs::job_log_span(handle.record(), actor);
        let app = self.clone();
        let rule_set_id = rule_set.map(|rule_set| rule_set.id.clone());
        // Tracked, so a restore drain waits for the run.
        self.restore_coordinator().spawn_task(
            async move {
                if let Err(error) = app
                    .drive_lifecycle_evaluation_run(handle, rule_set_id, claim)
                    .await
                {
                    warn!(error = %error, "could not record the end of a lifecycle evaluation run");
                }
            }
            .instrument(log_span),
        );
        Ok(LifecycleEvaluationStart::Started(accepted))
    }

    async fn drive_lifecycle_evaluation_run(
        &self,
        handle: JobRunHandle,
        rule_set_id: Option<String>,
        claim: Option<LifecycleRuleFireGuard>,
    ) -> AppResult<()> {
        let mut follow = LifecycleEvaluationFollow::new(handle);
        let result = match rule_set_id.as_deref() {
            Some(rule_set_id) => {
                self.evaluate_lifecycle_rules(Some(rule_set_id), false, Some(&mut follow))
                    .await
            }
            None => {
                self.run_lifecycle_rule_evaluation_job_following(Some(&mut follow))
                    .await
            }
        };
        // Released before the run ends, so whoever sees the end can start
        // the rule again.
        drop(claim);
        let mut handle = follow.into_handle();
        let (reason, outcome) =
            evaluation_run_end(rule_set_id.is_some(), handle.is_cancel_requested(), result);
        if let Some(reason) = reason {
            crate::jobs::image_runs::record_outcome_reason(&mut handle, reason).await;
        }
        handle.finish(outcome).await
    }

    /// How many titles an evaluation can walk in each library, by facet,
    /// leaving out the facets turned off for the instance.
    async fn lifecycle_evaluation_title_counts(&self) -> AppResult<Vec<(String, MediaFacet, u64)>> {
        let disabled_facets = self.disabled_facets().await?;
        let mut counts = self
            .services
            .catalog
            .titles
            .title_counts_by_library_and_facet()
            .await?;
        counts.retain(|(_, facet, _)| !disabled_facets.contains(facet));
        Ok(counts)
    }

    /// Close the evaluation rows a previous process, or a request that was
    /// dropped, left `running`. Called at startup, before anything evaluates.
    pub(crate) async fn close_interrupted_lifecycle_evaluations(&self) {
        match self
            .services
            .customization
            .lifecycle_evaluation
            .close_interrupted_evaluation_runs(
                self.runtime.environment.now(),
                "the evaluation was interrupted before it finished",
            )
            .await
        {
            Ok(0) => {}
            Ok(closed) => warn!(closed, "closed interrupted lifecycle evaluation runs"),
            Err(error) => {
                warn!(error = %error, "could not close interrupted lifecycle evaluation runs");
            }
        }
    }
}
