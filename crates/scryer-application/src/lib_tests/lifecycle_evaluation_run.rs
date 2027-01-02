//! The background run of a rule evaluation an operator asks for.
//!
//! Each test holds the pass at a batch of candidate writes, so what a request
//! answers, what a cancel leaves behind and what a restart finds never depend
//! on how fast the pass runs.

use super::lifecycle_evaluation::{
    EvaluationFixture, InMemoryLifecycleEvaluationRepo, MONITORED_SOURCE, UNKNOWN_SOURCE,
    evaluation_app, seed_title, swap_source_in_place,
};
use super::*;
use crate::error_reasons::{jobs as job_reasons, lifecycle as reasons};
use crate::lifecycle_rules::{
    LIFECYCLE_EVALUATION_TITLE_CHUNK, LifecycleEvaluationTrigger, LifecycleGates,
    LifecycleSourceDraft, candidate_reason,
};
use scryer_domain::{
    LifecycleCandidate, LifecycleCandidateState, LifecycleEvaluationRun,
    LifecycleEvaluationRunStatus, LifecycleRuleState,
};

struct RunFixture {
    evaluation: EvaluationFixture,
    job_runs: Arc<RecordingJobRunRepo>,
}

fn run_fixture() -> RunFixture {
    let mut evaluation = evaluation_app();
    let job_runs = Arc::new(RecordingJobRunRepo::default());
    evaluation.app = evaluation
        .app
        .with_test_overrides(|services| services.with_job_runs(job_runs.clone()));
    RunFixture {
        evaluation,
        job_runs,
    }
}

impl RunFixture {
    fn app(&self) -> &AppUseCase {
        &self.evaluation.app
    }

    fn store(&self) -> &InMemoryLifecycleEvaluationRepo {
        &self.evaluation.evaluation
    }

    /// Put monitored titles with these ids in the catalog, so two fixtures
    /// hold the same titles and a pass reads them in a known order.
    async fn seed_titles(&self, ids: impl IntoIterator<Item = String>) {
        let titles = &self.app().services.catalog.titles;
        let template = seed_title(self.app(), &self.evaluation.user, "Template", true).await;
        titles.delete(&template.id).await.expect("drop template");
        for id in ids {
            let mut title = template.clone();
            title.name = format!("Movie {id}");
            title.id = id;
            titles.create(title).await.expect("seed title");
        }
    }

    async fn request(&self, rule_set_id: Option<&str>) -> LifecycleEvaluationTrigger {
        within_deadline(
            "the evaluation request to answer",
            self.app().run_lifecycle_evaluation_now(
                &self.evaluation.user,
                rule_set_id.map(str::to_string),
            ),
        )
        .await
        .expect("request an evaluation")
    }

    /// Start a run and return its id.
    async fn start(&self, rule_set_id: Option<&str>) -> String {
        let trigger = self.request(rule_set_id).await;
        assert!(trigger.started, "{trigger:?}");
        assert_eq!(trigger.reason, None);
        trigger.job_run.expect("a started run is returned").id
    }

    /// The stored record of `run_id` once it ended and the tracker let it go.
    async fn ended(&self, run_id: &str) -> JobRunRecord {
        let record = wait_for("the evaluation run to end", || async {
            self.job_runs
                .recorded_runs()
                .await
                .into_iter()
                .find(|run| run.id == run_id && run.status.is_terminal())
        })
        .await;
        wait_until("the tracker to let the run go", || async {
            self.tracked(run_id).await.is_none()
        })
        .await;
        record
    }

    async fn tracked(&self, run_id: &str) -> Option<JobRun> {
        self.app()
            .runtime
            .jobs
            .job_run_tracker
            .active_run(run_id)
            .await
    }

    /// Replace the rule's stored source with text that does not compile, as a
    /// rule saved by an older version can hold.
    async fn break_source(&self, rule_set_id: &str) {
        let rules = &self.evaluation.rules;
        let mut revision = rules
            .get_revision(rule_set_id, 1)
            .await
            .expect("read revision")
            .expect("revision exists");
        revision.rego_source.push_str("\nunfinished if {\n");
        rules.replace_revision_in_place(revision).await;
    }
}

fn two_pages() -> Vec<String> {
    (0..LIFECYCLE_EVALUATION_TITLE_CHUNK + 5)
        .map(|index| format!("title-{index:04}"))
        .collect()
}

fn summary(record: &JobRunRecord) -> serde_json::Value {
    serde_json::from_str(record.summary_json.as_deref().expect("a stored result"))
        .expect("the result is JSON")
}

// ── Starting ────────────────────────────────────────────────────────────────

/// The request answers while the pass still runs, asking again returns that
/// run instead of a second one, and the finished run carries the result.
#[tokio::test]
async fn a_request_answers_at_once_and_asking_again_returns_the_same_run() {
    let fixture = run_fixture();
    fixture
        .seed_titles(["a", "b", "c"].map(str::to_string))
        .await;
    let rule_set_id = fixture.evaluation.armed_rule(MONITORED_SOURCE, 7).await;
    fixture.evaluation.open_evaluation_gate().await;
    let (reached, resume) = fixture.store().hold_next_candidate_batch().await;

    let first = fixture.request(Some(&rule_set_id)).await;
    assert!(first.started);
    assert_eq!(first.reason, None);
    let run = first.job_run.expect("the run is returned");
    assert_eq!(run.job_key, JobKey::LifecycleRuleEvaluation);
    assert_eq!(run.trigger_source, JobTriggerSource::Manual);
    assert_eq!(
        run.activity.trigger_ref_id.as_deref(),
        Some(rule_set_id.as_str())
    );
    assert!(run.controls.cancellable);

    within_deadline("the pass to reach its first page", reached)
        .await
        .expect("page reached");
    assert!(
        fixture.store().all_candidates().await.is_empty(),
        "the request answered before the pass recorded anything"
    );

    let again = fixture.request(Some(&rule_set_id)).await;
    assert!(!again.started);
    assert_eq!(again.reason, Some(reasons::EVALUATION_ALREADY_RUNNING));
    assert_eq!(
        again.job_run.map(|run| run.id),
        Some(run.id.clone()),
        "asking again returns the run in progress"
    );
    // One rule's run does not keep the scheduled lease bookkeeping waiting.
    fixture
        .app()
        .ensure_job_can_start(JobKey::LifecycleRuleEvaluation, None)
        .await
        .expect("the job itself is free");

    resume.send(()).expect("resume the pass");
    let record = fixture.ended(&run.id).await;
    assert_eq!(record.status, JobRunStatus::Completed);
    assert_eq!(record.activity.outcome_reason, None);
    let result = summary(&record);
    assert_eq!(result["titlesEvaluated"], 3);
    assert_eq!(result["candidatesCreated"], 3);
    assert_eq!(fixture.job_runs.recorded_runs().await.len(), 1);
    assert_eq!(fixture.store().all_runs().await.len(), 1);
    assert_eq!(fixture.store().all_candidates().await.len(), 3);
    assert!(
        fixture.store().all_action_runs().await.is_empty(),
        "an evaluation acts on nothing"
    );

    let next = fixture.start(Some(&rule_set_id)).await;
    assert_ne!(next, run.id, "an ended run does not block the next one");
    fixture.ended(&next).await;
}

/// Two requests that arrive together start one run.
#[tokio::test]
async fn simultaneous_requests_start_one_run() {
    let fixture = run_fixture();
    fixture.seed_titles(["a".to_string()]).await;
    let rule_set_id = fixture.evaluation.armed_rule(MONITORED_SOURCE, 7).await;
    fixture.evaluation.open_evaluation_gate().await;
    let (reached, resume) = fixture.store().hold_next_candidate_batch().await;

    let (left, right) = tokio::join!(
        fixture.request(Some(&rule_set_id)),
        fixture.request(Some(&rule_set_id)),
    );
    assert_ne!(left.started, right.started, "exactly one request starts it");
    let left = left.job_run.expect("run").id;
    let right = right.job_run.expect("run").id;
    assert_eq!(left, right);

    within_deadline("the pass to reach its page", reached)
        .await
        .expect("page reached");
    resume.send(()).expect("resume the pass");
    fixture.ended(&left).await;
    assert_eq!(fixture.job_runs.recorded_runs().await.len(), 1);
}

#[tokio::test]
async fn a_request_that_starts_nothing_says_why_by_code() {
    let fixture = run_fixture();
    fixture.seed_titles(["a".to_string()]).await;
    let rule_set_id = fixture.evaluation.armed_rule(MONITORED_SOURCE, 7).await;

    let gated = fixture.request(Some(&rule_set_id)).await;
    assert!(!gated.started);
    assert_eq!(gated.reason, Some(reasons::EVALUATION_GATE_DISABLED));
    assert!(gated.job_run.is_none());

    fixture.evaluation.open_evaluation_gate().await;
    super::lifecycle_rules::set_rule_state(
        fixture.app(),
        &fixture.evaluation.user,
        &rule_set_id,
        LifecycleRuleState::Disabled,
        None,
    )
    .await;
    let disabled = fixture.request(Some(&rule_set_id)).await;
    assert!(!disabled.started);
    assert_eq!(disabled.reason, Some(reasons::RULE_DISABLED));
    assert!(disabled.job_run.is_none());

    assert!(fixture.job_runs.recorded_runs().await.is_empty());
    assert!(fixture.store().all_runs().await.is_empty());
}

// ── Progress and stopping ───────────────────────────────────────────────────

#[tokio::test]
async fn progress_counts_the_evaluated_titles_of_the_rule() {
    let fixture = run_fixture();
    let ids = two_pages();
    let total = ids.len() as i64;
    fixture.seed_titles(ids).await;
    let rule_set_id = fixture.evaluation.armed_rule(MONITORED_SOURCE, 7).await;
    fixture.evaluation.open_evaluation_gate().await;

    let (first_page, resume_first) = fixture.store().hold_next_candidate_batch().await;
    let run_id = fixture.start(Some(&rule_set_id)).await;
    within_deadline("the first page", first_page)
        .await
        .expect("first page reached");
    let progress = fixture
        .tracked(&run_id)
        .await
        .expect("run is active")
        .activity
        .progress;
    assert_eq!((progress.done, progress.total), (Some(0), Some(total)));
    assert_eq!(progress.unit, Some(crate::JobProgressUnit::Titles));

    let (second_page, resume_second) = fixture.store().hold_next_candidate_batch().await;
    resume_first.send(()).expect("resume the first page");
    within_deadline("the second page", second_page)
        .await
        .expect("second page reached");
    let progress = fixture
        .tracked(&run_id)
        .await
        .expect("run is active")
        .activity
        .progress;
    assert_eq!(
        (progress.done, progress.total),
        (Some(LIFECYCLE_EVALUATION_TITLE_CHUNK as i64), Some(total))
    );

    resume_second.send(()).expect("resume the second page");
    let record = fixture.ended(&run_id).await;
    assert_eq!(record.status, JobRunStatus::Completed);
    assert_eq!(
        (
            record.activity.progress.done,
            record.activity.progress.total
        ),
        (Some(total), Some(total))
    );
}

/// A cancel lands between pages: the page in flight is recorded whole, no
/// later page is read, and nothing is closed as out of scope, because the walk
/// did not see every title.
#[tokio::test]
async fn a_cancel_stops_between_pages_and_closes_nothing_it_did_not_see() {
    let fixture = run_fixture();
    fixture.seed_titles(["gone".to_string()]).await;
    let rule_set_id = fixture.evaluation.armed_rule(MONITORED_SOURCE, 7).await;
    fixture.evaluation.open_evaluation_gate().await;
    fixture.evaluation.evaluate().await;
    fixture
        .app()
        .services
        .catalog
        .titles
        .delete("gone")
        .await
        .expect("drop the title");
    let ids = two_pages();
    let total = ids.len();
    fixture.seed_titles(ids).await;
    let gone = |candidates: Vec<LifecycleCandidate>| {
        candidates
            .into_iter()
            .find(|candidate| candidate.title_id == "gone")
            .expect("the candidate of the missing title")
    };

    let (reached, resume) = fixture.store().hold_next_candidate_batch().await;
    let run_id = fixture.start(Some(&rule_set_id)).await;
    within_deadline("the first page", reached)
        .await
        .expect("first page reached");
    let cancelling = fixture
        .app()
        .cancel_job_run(&fixture.evaluation.user, &run_id)
        .await
        .expect("cancel the run");
    assert_eq!(cancelling.status, JobRunStatus::Cancelling);
    resume.send(()).expect("resume the page");

    let record = fixture.ended(&run_id).await;
    assert_eq!(record.status, JobRunStatus::Cancelled);
    assert_eq!(
        record.activity.outcome_reason.as_deref(),
        Some(job_reasons::RUN_CANCELLED)
    );
    let page = LIFECYCLE_EVALUATION_TITLE_CHUNK;
    assert_eq!(summary(&record)["titlesEvaluated"], page);
    assert_eq!(summary(&record)["candidatesCreated"], page);
    let candidates = fixture.store().all_candidates().await;
    assert_eq!(candidates.len(), page + 1);
    assert_eq!(gone(candidates).state, LifecycleCandidateState::Observing);
    let partial = last_run(&fixture).await;
    assert_eq!(partial.status, LifecycleEvaluationRunStatus::Failed);
    assert_eq!(partial.evaluated_count, page as i64);
    assert!(partial.finished_at.is_some());

    // The next whole pass picks up where the cancelled one left off.
    let run_id = fixture.start(Some(&rule_set_id)).await;
    let record = fixture.ended(&run_id).await;
    assert_eq!(record.status, JobRunStatus::Completed);
    assert_eq!(summary(&record)["titlesEvaluated"], total);
    assert_eq!(summary(&record)["candidatesCreated"], total - page);
    let candidates = fixture.store().all_candidates().await;
    assert_eq!(candidates.len(), total + 1);
    let gone = gone(candidates);
    assert_eq!(gone.state, LifecycleCandidateState::Canceled);
    assert_eq!(gone.state_reason, candidate_reason::OUT_OF_SCOPE);
}

#[tokio::test]
async fn a_shutdown_ends_the_run_as_interrupted() {
    let fixture = run_fixture();
    fixture.seed_titles(two_pages()).await;
    let rule_set_id = fixture.evaluation.armed_rule(MONITORED_SOURCE, 7).await;
    fixture.evaluation.open_evaluation_gate().await;
    let (reached, resume) = fixture.store().hold_next_candidate_batch().await;
    let run_id = fixture.start(Some(&rule_set_id)).await;
    within_deadline("the first page", reached)
        .await
        .expect("first page reached");

    fixture
        .app()
        .restore_coordinator()
        .shutdown_workers
        .cancel();
    resume.send(()).expect("resume the page");

    let record = fixture.ended(&run_id).await;
    assert_eq!(record.status, JobRunStatus::Failed);
    assert_eq!(
        record.activity.outcome_reason.as_deref(),
        Some(reasons::EVALUATION_INTERRUPTED)
    );
    assert_eq!(
        last_run(&fixture).await.status,
        LifecycleEvaluationRunStatus::Failed
    );
}

/// The newest evaluation row.
async fn last_run(fixture: &RunFixture) -> LifecycleEvaluationRun {
    fixture
        .store()
        .all_runs()
        .await
        .pop()
        .expect("an evaluation row")
}

// ── Failing ─────────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_rule_that_does_not_compile_fails_its_run_with_that_code() {
    let fixture = run_fixture();
    fixture.seed_titles(["a".to_string()]).await;
    let rule_set_id = fixture.evaluation.armed_rule(MONITORED_SOURCE, 7).await;
    fixture.evaluation.open_evaluation_gate().await;
    fixture.break_source(&rule_set_id).await;

    let run_id = fixture.start(Some(&rule_set_id)).await;
    let record = fixture.ended(&run_id).await;
    assert_eq!(record.status, JobRunStatus::Failed);
    assert_eq!(
        record.activity.outcome_reason.as_deref(),
        Some(reasons::RULE_COMPILE_FAILED)
    );
    assert!(record.error_text.is_some());
    assert!(fixture.store().all_candidates().await.is_empty());
}

#[tokio::test]
async fn a_failure_without_its_own_code_still_ends_the_run_with_one() {
    let fixture = run_fixture();
    fixture.seed_titles(["a".to_string()]).await;
    let rule_set_id = fixture.evaluation.armed_rule(MONITORED_SOURCE, 7).await;
    fixture.evaluation.open_evaluation_gate().await;
    fixture
        .store()
        .fail_next_run_start
        .store(true, Ordering::SeqCst);

    let run_id = fixture.start(Some(&rule_set_id)).await;
    let record = fixture.ended(&run_id).await;
    assert_eq!(record.status, JobRunStatus::Failed);
    assert_eq!(
        record.activity.outcome_reason.as_deref(),
        Some(reasons::RULE_EVALUATION_FAILED)
    );

    // The failure released the rule.
    let run_id = fixture.start(Some(&rule_set_id)).await;
    assert_eq!(fixture.ended(&run_id).await.status, JobRunStatus::Completed);
}

/// Over every rule, one that fails does not stop the others.
#[tokio::test]
async fn a_pass_over_every_rule_reports_the_rule_that_failed() {
    let fixture = run_fixture();
    fixture.seed_titles(["a".to_string()]).await;
    let broken = fixture.evaluation.armed_rule(MONITORED_SOURCE, 7).await;
    fixture.evaluation.armed_rule(MONITORED_SOURCE, 7).await;
    fixture.evaluation.open_evaluation_gate().await;
    fixture.break_source(&broken).await;

    let run_id = fixture.start(None).await;
    let record = fixture.ended(&run_id).await;
    assert_eq!(record.status, JobRunStatus::Warning);
    assert_eq!(record.activity.trigger_ref_id, None);
    let result = summary(&record);
    assert_eq!(result["rulesEvaluated"], 1);
    assert_eq!(result["rulesFailed"], 1);
    assert_eq!(result["candidatesCreated"], 1);
}

// ── Restarting ──────────────────────────────────────────────────────────────

/// A process that ends mid-pass leaves two rows saying "running". The next
/// start closes both, and the rule can be evaluated again.
#[tokio::test]
async fn a_restart_leaves_nothing_running() {
    let fixture = run_fixture();
    fixture.seed_titles(["a".to_string()]).await;
    let rule_set_id = fixture.evaluation.armed_rule(MONITORED_SOURCE, 7).await;
    fixture.evaluation.open_evaluation_gate().await;
    // Never resumed: the first process does not come back.
    let (reached, _resume) = fixture.store().hold_next_candidate_batch().await;
    let run_id = fixture.start(Some(&rule_set_id)).await;
    within_deadline("the first page", reached)
        .await
        .expect("first page reached");
    assert_eq!(
        last_run(&fixture).await.status,
        LifecycleEvaluationRunStatus::Running
    );

    let (restarted, user) = bootstrap();
    let restarted = restarted.with_test_overrides(|services| {
        services
            .with_lifecycle_rule_set_store(fixture.evaluation.rules.clone())
            .with_lifecycle_evaluation_store(fixture.evaluation.evaluation.clone())
            .with_media_files(Arc::new(MockMediaFileRepo::default()))
            .with_job_runs(fixture.job_runs.clone())
    });
    restarted
        .reconcile_interrupted_job_runs(&[])
        .await
        .expect("reconcile interrupted runs");

    let record = fixture
        .job_runs
        .recorded_runs()
        .await
        .into_iter()
        .find(|run| run.id == run_id)
        .expect("the interrupted run");
    assert_eq!(record.status, JobRunStatus::Failed);
    let closed = last_run(&fixture).await;
    assert_eq!(closed.status, LifecycleEvaluationRunStatus::Failed);
    assert!(closed.finished_at.is_some());
    assert!(closed.error.is_some());

    super::lifecycle_rules::store_lifecycle_gates(
        &restarted,
        LifecycleGates {
            evaluation_enabled: true,
            ..Default::default()
        },
    )
    .await;
    let again = restarted
        .run_lifecycle_evaluation_now(&user, Some(rule_set_id))
        .await
        .expect("request an evaluation");
    assert!(again.started, "{again:?}");
}

// ── Same result ─────────────────────────────────────────────────────────────

/// How a pass is made in the comparison below.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PassKind {
    /// One read and one write per subject, inside the call: what every pass
    /// did before pages were read and written together.
    PerSubject,
    /// Reads and writes by page, inside the call.
    ByPage,
    /// Reads and writes by page, in the background run.
    Background,
}

/// A candidate without the ids and clock readings that differ between two
/// passes over the same data.
#[derive(Clone, Debug, PartialEq)]
struct CandidateShape {
    title_id: String,
    generation: i64,
    state: LifecycleCandidateState,
    state_reason: String,
    reason_codes: Vec<String>,
    revision_number: i64,
    grace_days: i64,
    grace: chrono::Duration,
    held: bool,
    matched_last_pass: bool,
    decided_actions_json: Option<String>,
}

/// Everything one pass decided: the report, the evaluation row's counts and
/// every candidate.
#[derive(Clone, Debug, PartialEq)]
struct PassShape {
    report: serde_json::Value,
    status: LifecycleEvaluationRunStatus,
    counts: [i64; 7],
    candidates: Vec<CandidateShape>,
}

async fn make_pass(fixture: &RunFixture, rule_set_id: &str, kind: PassKind) -> PassShape {
    let store = fixture.store();
    let per_subject = kind == PassKind::PerSubject;
    store
        .fail_candidate_write_batches
        .store(per_subject, Ordering::SeqCst);
    store
        .fail_subject_candidate_lists
        .store(per_subject, Ordering::SeqCst);
    store
        .fail_subject_completion_lists
        .store(per_subject, Ordering::SeqCst);
    let single_before = store.single_candidate_writes.load(Ordering::SeqCst);
    let report = if kind == PassKind::Background {
        let run_id = fixture.start(Some(rule_set_id)).await;
        let record = fixture.ended(&run_id).await;
        assert_eq!(record.status, JobRunStatus::Completed, "{record:?}");
        summary(&record)
    } else {
        serde_json::to_value(fixture.evaluation.evaluate().await).expect("serialize report")
    };
    let single_writes = store.single_candidate_writes.load(Ordering::SeqCst) - single_before;
    if per_subject {
        assert!(single_writes > 0, "each subject wrote on its own");
    } else {
        assert_eq!(single_writes, 0, "a page writes its candidates together");
    }

    let run = last_run(fixture).await;
    let mut candidates: Vec<CandidateShape> = store
        .all_candidates()
        .await
        .into_iter()
        .map(|candidate| CandidateShape {
            grace: candidate.due_at - candidate.first_matched_at,
            held: candidate.held_since.is_some(),
            matched_last_pass: candidate.last_matched_at == run.started_at,
            title_id: candidate.title_id,
            generation: candidate.match_generation,
            state: candidate.state,
            state_reason: candidate.state_reason,
            reason_codes: candidate.reason_codes,
            revision_number: candidate.revision_number,
            grace_days: candidate.grace_days,
            decided_actions_json: candidate.decided_actions_json,
        })
        .collect();
    candidates.sort_by(|left, right| {
        (&left.title_id, left.generation).cmp(&(&right.title_id, right.generation))
    });
    PassShape {
        report,
        status: run.status,
        counts: [
            run.evaluated_count,
            run.matched_count,
            run.no_match_count,
            run.unknown_count,
            run.error_count,
            run.canceled_candidates,
            run.superseded_candidates,
        ],
        candidates,
    }
}

/// Four passes that between them open, keep, cancel, exclude, hold and
/// supersede candidates.
async fn make_passes(kind: PassKind) -> Vec<PassShape> {
    let fixture = run_fixture();
    let user = &fixture.evaluation.user;
    let titles = fixture.app().services.catalog.titles.clone();
    fixture
        .seed_titles(["a", "b", "c", "d", "late"].map(str::to_string))
        .await;
    titles
        .update_monitored("late", false)
        .await
        .expect("unmonitor");
    let rule_set_id = fixture.evaluation.armed_rule(MONITORED_SOURCE, 7).await;
    fixture.evaluation.open_evaluation_gate().await;
    let mut passes = vec![make_pass(&fixture, &rule_set_id, kind).await];

    titles
        .update_monitored("b", false)
        .await
        .expect("unmonitor");
    titles
        .update_monitored("late", true)
        .await
        .expect("monitor");
    fixture
        .app()
        .exclude_lifecycle_subject(user, "c", None, None)
        .await
        .expect("exclude");
    passes.push(make_pass(&fixture, &rule_set_id, kind).await);

    let reference = fixture.store().all_candidates().await.remove(0);
    swap_source_in_place(
        &fixture.evaluation,
        &rule_set_id,
        UNKNOWN_SOURCE,
        &reference,
    )
    .await;
    passes.push(make_pass(&fixture, &rule_set_id, kind).await);

    fixture
        .app()
        .update_lifecycle_rule_source(
            user,
            &rule_set_id,
            LifecycleSourceDraft {
                rego_source: heads_source(
                    MONITORED_SOURCE,
                    &[scryer_rules::lifecycle_actions::LifecycleActionHead::Unmonitor],
                ),
                grace_days: 30,
                max_titles_per_run: None,
            },
        )
        .await
        .expect("edit the source");
    passes.push(make_pass(&fixture, &rule_set_id, kind).await);
    assert!(
        fixture.store().all_action_runs().await.is_empty(),
        "an evaluation acts on nothing"
    );
    passes
}

/// Reading and writing by page, and running in the background, decide exactly
/// what one read and one write per subject decides.
#[tokio::test]
async fn every_kind_of_pass_decides_the_same() {
    let expected = make_passes(PassKind::PerSubject).await;
    assert_eq!(make_passes(PassKind::ByPage).await, expected);
    assert_eq!(make_passes(PassKind::Background).await, expected);

    // The passes really covered each kind of decision.
    let decisions =
        |pass: &PassShape| -> Vec<(String, i64, LifecycleCandidateState, String, bool)> {
            pass.candidates
                .iter()
                .map(|candidate| {
                    (
                        candidate.title_id.clone(),
                        candidate.generation,
                        candidate.state,
                        candidate.state_reason.clone(),
                        candidate.held,
                    )
                })
                .collect()
        };
    use LifecycleCandidateState::{Canceled, Excluded, Observing};
    let row = |title: &str, generation: i64, state, reason: &str, held: bool| {
        (
            title.to_string(),
            generation,
            state,
            reason.to_string(),
            held,
        )
    };
    let first = candidate_reason::FIRST_MATCH;
    let superseded = candidate_reason::REVISION_SUPERSEDED;
    assert_eq!(
        decisions(&expected[0]),
        ["a", "b", "c", "d"].map(|title| row(title, 1, Observing, first, false))
    );
    for (pass, held) in [(&expected[1], false), (&expected[2], true)] {
        assert_eq!(
            decisions(pass),
            [
                row("a", 1, Observing, first, held),
                row("b", 1, Canceled, candidate_reason::NO_MATCH, false),
                row("c", 1, Excluded, candidate_reason::EXCLUDED, false),
                row("d", 1, Observing, first, held),
                row("late", 1, Observing, first, held),
            ]
        );
    }
    let last = decisions(&expected[3]);
    for title in ["a", "d", "late"] {
        let of_title: Vec<_> = last
            .iter()
            .filter(|(id, ..)| id == title)
            .map(|(_, generation, state, reason, _)| (*generation, *state, reason.as_str()))
            .collect();
        assert_eq!(
            of_title,
            [(1, Canceled, superseded), (2, Observing, first)],
            "{title}"
        );
    }
}
