use super::*;

#[test]
fn external_work_is_an_activity_run_without_a_local_worker() {
    let key = JobKey::parse("external_work").expect("external work key");
    assert!(key.is_long_running());
    assert!(!key.manual_trigger_allowed());
    assert_eq!(key.interval_seconds(), None);
}

use crate::external_work::*;
use chrono::{TimeDelta, Utc};

fn at(seconds: i64) -> chrono::DateTime<Utc> {
    chrono::DateTime::UNIX_EPOCH + TimeDelta::seconds(seconds)
}

fn instance(store: &Arc<RecordingJobRunRepo>) -> AppUseCase {
    let app = bootstrap_media_request_app()
        .app
        .with_test_overrides(|services| services.with_job_runs(store.clone()));
    app.runtime.environment.set_fixed_now_for_tests(Some(at(0)));
    app
}

fn start() -> Start {
    Start {
        key: Some("batch-1".into()),
        name: "Batch".into(),
        kind: "COPY_2".into(),
        server: Some("worker".into()),
        total: Some(100),
        unit: Unit::Items,
        timeout_minutes: None,
    }
}

fn report(done: i64) -> Report {
    Report {
        done,
        failed: 0,
        ..Default::default()
    }
}

#[tokio::test]
async fn external_work_throttles_changes_and_flushes_the_last_snapshot() {
    let store = Arc::new(RecordingJobRunRepo::default());
    let app = instance(&store);
    let actor = test_admin_user();
    let now = at(0);
    let advance = |seconds| {
        app.runtime
            .environment
            .set_fixed_now_for_tests(Some(now + TimeDelta::seconds(seconds)))
    };
    let writes = || store.update_job_run_calls.load(Ordering::SeqCst);
    advance(0);
    let run = app.start_external_work(&actor, start()).await.unwrap();
    let id = &run.id;
    assert_eq!(run.display_name, "Batch");
    assert_eq!(run.activity.runs_on.worker(), Some("worker"));
    assert!(run.controls.cancellable && run.controls.pausable);
    for i in 1..15 {
        advance(i);
        assert_eq!(
            app.report_external_work(&actor, id, report(i))
                .await
                .unwrap(),
            None
        );
    }
    let live = app.active_job_runs(&actor).await.unwrap().pop().unwrap();
    assert_eq!(live.activity.progress.done, Some(14));
    assert_eq!(writes(), 0);
    advance(15);
    app.report_external_work(&actor, id, report(14))
        .await
        .unwrap();
    assert_eq!(writes(), 1);
    advance(30);
    app.report_external_work(&actor, id, report(14))
        .await
        .unwrap();
    assert_eq!(writes(), 1);
    advance(329);
    let read = app.active_job_runs(&actor).await.unwrap().pop().unwrap();
    let details = read.external_work().unwrap();
    assert!(!app.external_work_no_signal(details.last_report_at, details.timeout_minutes));
    advance(330);
    assert!(app.external_work_no_signal(details.last_report_at, details.timeout_minutes));
    assert_eq!(writes(), 1);
    app.report_external_work(&actor, id, report(20))
        .await
        .unwrap();
    assert_eq!(writes(), 2);
    let live = app.active_job_runs(&actor).await.unwrap().pop().unwrap();
    let details = live.external_work().unwrap();
    assert!(!app.external_work_no_signal(details.last_report_at, details.timeout_minutes));
    advance(331);
    app.report_external_work(&actor, id, report(21))
        .await
        .unwrap();
    assert_eq!(writes(), 2);
    let ended = app
        .finish_external_work(&actor, id, Outcome::Completed)
        .await
        .unwrap();
    assert_eq!(ended.status, JobRunStatus::Completed);
    assert!(!ended.controls.pausable);
    assert_eq!(
        store.recorded_runs().await[0].activity.progress.done,
        Some(21)
    );
    assert_eq!(
        app.start_external_work(&actor, start())
            .await
            .unwrap()
            .status,
        JobRunStatus::Completed
    );
    assert!(
        app.report_external_work(&actor, id, report(30))
            .await
            .is_err()
    );
    assert_eq!(writes(), 3);
}

#[tokio::test]
async fn external_work_repeats_desired_state_even_after_restart() {
    let store = Arc::new(RecordingJobRunRepo::default());
    let actor = test_admin_user();
    let app = instance(&store);
    let (a, b) = tokio::join!(
        app.start_external_work(&actor, start()),
        app.start_external_work(&actor, start())
    );
    let id = a.unwrap().id;
    assert_eq!(id, b.unwrap().id);
    assert_eq!(store.recorded_runs().await.len(), 1);
    app.control_external_work(&actor, &id, Command::Pause)
        .await
        .unwrap();
    assert_eq!(store.recorded_runs().await[0].summary_json, None);
    let app = instance(&store);
    assert_eq!(app.reconcile_interrupted_job_runs(&[]).await.unwrap(), 0);
    assert_eq!(
        app.active_job_runs(&actor).await.unwrap()[0].status,
        JobRunStatus::Paused
    );
    let writes = || store.update_job_run_calls.load(Ordering::SeqCst);
    let paused = writes();
    let (a, b) = tokio::join!(
        app.report_external_work(&actor, &id, report(1)),
        app.report_external_work(&actor, &id, report(1))
    );
    assert_eq!([a.unwrap(), b.unwrap()], [Some(Command::Pause); 2]);
    assert_eq!(writes(), paused);
    let app = instance(&store);
    assert_eq!(
        app.report_external_work(&actor, &id, report(1))
            .await
            .unwrap(),
        Some(Command::Pause)
    );
    assert_eq!(writes(), paused);
    assert_eq!(
        app.start_external_work(&actor, start()).await.unwrap().id,
        id
    );
    assert_eq!(
        app.resume_job_run(&actor, &id).await.unwrap().status,
        JobRunStatus::Running
    );
    assert_eq!(
        app.report_external_work(&actor, &id, report(2))
            .await
            .unwrap(),
        None
    );
    app.cancel_job_run(&actor, &id).await.unwrap();
    assert!(app.pause_job_run(&actor, &id).await.is_err());
    let stopping = writes();
    assert_eq!(
        app.report_external_work(&actor, &id, report(3))
            .await
            .unwrap(),
        Some(Command::Stop)
    );
    let app = instance(&store);
    assert_eq!(
        app.report_external_work(&actor, &id, report(3))
            .await
            .unwrap(),
        Some(Command::Stop)
    );
    assert_eq!(writes(), stopping);
    assert_eq!(
        app.finish_external_work(&actor, &id, Outcome::Cancelled)
            .await
            .unwrap()
            .status,
        JobRunStatus::Cancelled
    );
}

#[tokio::test]
async fn external_work_checks_management_before_any_change() {
    let store = Arc::new(RecordingJobRunRepo::default());
    let app = instance(&store);
    let user = library_permission_user_with_grants("reader", &[]);
    let admin = test_admin_user();
    let id = app.start_external_work(&admin, start()).await.unwrap().id;
    for error in [
        app.start_external_work(&user, start()).await.unwrap_err(),
        app.report_external_work(&user, &id, report(1))
            .await
            .unwrap_err(),
        app.control_external_work(&user, &id, Command::Pause)
            .await
            .unwrap_err(),
        app.finish_external_work(&user, &id, Outcome::Completed)
            .await
            .unwrap_err(),
        app.cancel_job_run(&user, &id).await.unwrap_err(),
    ] {
        assert!(matches!(
            error,
            AppError::Unauthorized(_) | AppError::UnauthorizedReason { .. }
        ));
    }
    assert_eq!(store.update_job_run_calls.load(Ordering::SeqCst), 0);
    assert_eq!(store.recorded_runs().await.len(), 1);
}

#[tokio::test]
async fn external_work_rejects_before_delivery_and_can_retry_a_failed_finish() {
    let store = Arc::new(RecordingJobRunRepo::default());
    let app = instance(&store);
    let actor = test_admin_user();
    let mut request = start();
    request.timeout_minutes = Some(1);
    request.unit = Unit::Bytes;
    request.total = Some(i64::MAX);
    let id = app.start_external_work(&actor, request).await.unwrap().id;
    app.control_external_work(&actor, &id, Command::Pause)
        .await
        .unwrap();
    let mut snapshot = report(i64::from(i32::MAX) + 1);
    snapshot.message = Some("see scheme://user:pass@example.invalid".into());
    assert_eq!(
        app.report_external_work(&actor, &id, snapshot.clone())
            .await
            .unwrap_err()
            .reason(),
        Some(refusal::CREDENTIAL_URL)
    );
    snapshot.message = Some("working".into());
    snapshot.items.push(Item {
        name: "sample".into(),
        result: ItemResult::Failed,
        before: Some("a".into()),
        after: None,
        error_code: Some("BUSY".into()),
    });
    snapshot.failed = 1;
    snapshot.rate = Some(0.5);
    snapshot.estimated_finish_at = Some(at(0) + TimeDelta::minutes(2));
    assert_eq!(
        app.report_external_work(&actor, &id, snapshot.clone())
            .await
            .unwrap(),
        Some(Command::Pause)
    );
    store.reject_terminal_updates.store(true, Ordering::SeqCst);
    assert!(
        app.finish_external_work(&actor, &id, Outcome::Warning)
            .await
            .is_err()
    );
    let live = app.active_job_runs(&actor).await.unwrap().pop().unwrap();
    let details = live.external_work().unwrap();
    app.runtime
        .environment
        .set_fixed_now_for_tests(Some(at(60)));
    assert!(app.external_work_no_signal(details.last_report_at, details.timeout_minutes));
    assert_eq!(live.status, JobRunStatus::Paused);
    store.reject_terminal_updates.store(false, Ordering::SeqCst);
    let finished = app
        .finish_external_work(&actor, &id, Outcome::Warning)
        .await
        .unwrap();
    assert_eq!(
        finished.activity.progress.unit,
        Some(JobProgressUnit::Bytes)
    );
    assert_eq!(finished.activity.progress.done, Some(snapshot.done));
    assert_eq!(finished.activity.progress.rate, snapshot.rate);
    assert_eq!(
        finished.activity.progress.estimated_finish_at,
        snapshot.estimated_finish_at
    );
    let saved = JobRun::from_record(&store.recorded_runs().await[0], None);
    assert_eq!(saved.external_work().unwrap().items, snapshot.items);
    assert_eq!(saved.external_work().unwrap().failed, 1);
    assert_eq!(saved.status, JobRunStatus::Warning);
}

#[tokio::test]
async fn external_work_finish_after_stop_keeps_producer_result_and_no_command() {
    let store = Arc::new(RecordingJobRunRepo::default());
    let actor = test_admin_user();
    let app = instance(&store);
    let id = app.start_external_work(&actor, start()).await.unwrap().id;
    app.cancel_job_run(&actor, &id).await.unwrap();
    // Even a pending command from the previous format is cleared on finish.
    store.runs.lock().await[0].summary_json = Some(r#"{"command":"STOP"}"#.into());
    let app = instance(&store);
    let ended = app
        .finish_external_work(&actor, &id, Outcome::Completed)
        .await
        .unwrap();
    assert_eq!(ended.status, JobRunStatus::Completed);
    let record = &store.recorded_runs().await[0];
    assert_eq!(record.status, JobRunStatus::Completed);
    assert_eq!(record.activity.outcome_reason, None);
    assert_eq!(record.summary_json, None);
    assert_eq!(
        app.report_external_work(&actor, &id, report(0))
            .await
            .unwrap_err()
            .reason(),
        Some(refusal::NOT_ACTIVE)
    );
}

#[tokio::test]
async fn external_work_restart_fails_only_runs_silent_for_more_than_a_day() {
    let store = Arc::new(RecordingJobRunRepo::default());
    let actor = test_admin_user();
    let app = instance(&store);
    let id = app.start_external_work(&actor, start()).await.unwrap().id;
    app.cancel_job_run(&actor, &id).await.unwrap();
    let app = instance(&store);
    app.runtime
        .environment
        .set_fixed_now_for_tests(Some(at(86_400)));
    app.reconcile_interrupted_job_runs(&[]).await.unwrap();
    assert_eq!(
        app.active_job_runs(&actor).await.unwrap()[0].status,
        JobRunStatus::Cancelling
    );

    let app = instance(&store);
    app.runtime
        .environment
        .set_fixed_now_for_tests(Some(at(86_401)));
    app.reconcile_interrupted_job_runs(&[]).await.unwrap();
    assert!(app.active_job_runs(&actor).await.unwrap().is_empty());
    let ended = app.start_external_work(&actor, start()).await.unwrap();
    assert_eq!(ended.status, JobRunStatus::Failed);
    assert_eq!(
        ended.activity.outcome_reason.as_deref(),
        Some("EXTERNAL_WORK_ORPHANED")
    );
    assert!(ended.completed_at.is_some());
    assert_eq!(store.recorded_runs().await[0].summary_json, None);
}

#[tokio::test]
async fn external_work_full_admission_respects_live_heartbeats_and_flushes_stale_progress() {
    let store = Arc::new(RecordingJobRunRepo::default());
    let actor = test_admin_user();
    let app = instance(&store);
    let live = app.start_external_work(&actor, start()).await.unwrap().id;
    let template = store.recorded_runs().await.pop().unwrap();
    for index in 1..MAX_ACTIVE {
        store
            .seed(JobRunRecord {
                id: format!("external-work-{index}"),
                ..template.clone()
            })
            .await;
    }
    let app = instance(&store);
    let mut new = start();
    new.key = Some("new".into());
    app.runtime.environment.set_fixed_now_for_tests(Some(at(1)));
    app.report_external_work(&actor, "external-work-1", report(7))
        .await
        .unwrap();
    app.runtime
        .environment
        .set_fixed_now_for_tests(Some(at(86_400)));
    assert_eq!(
        app.start_external_work(&actor, new.clone())
            .await
            .unwrap_err()
            .reason(),
        Some(refusal::CAPACITY)
    );
    app.report_external_work(&actor, &live, report(0))
        .await
        .unwrap();
    assert_eq!(store.update_job_run_calls.load(Ordering::SeqCst), 0);
    app.runtime
        .environment
        .set_fixed_now_for_tests(Some(at(86_402)));
    store.reject_terminal_updates.store(true, Ordering::SeqCst);
    assert!(app.start_external_work(&actor, new.clone()).await.is_err());
    store.reject_terminal_updates.store(false, Ordering::SeqCst);
    app.start_external_work(&actor, new).await.unwrap();
    let active = app.active_job_runs(&actor).await.unwrap();
    assert_eq!(active.len(), 2);
    assert!(active.iter().any(|run| run.id == live));
    let records = store.recorded_runs().await;
    let stale = records
        .iter()
        .find(|run| run.id == "external-work-1")
        .unwrap();
    assert_eq!(stale.status, JobRunStatus::Failed);
    assert_eq!(stale.activity.progress.done, Some(7));
    assert_eq!(
        stale.activity.outcome_reason.as_deref(),
        Some("EXTERNAL_WORK_ORPHANED")
    );
}

#[tokio::test]
async fn external_work_refuses_invalid_records_and_inactive_store_controls_by_code() {
    let store = Arc::new(RecordingJobRunRepo::default());
    let actor = test_admin_user();
    let app = instance(&store);
    let id = app.start_external_work(&actor, start()).await.unwrap().id;
    store.runs.lock().await[0].progress_json = None;
    let app = instance(&store);
    assert_eq!(
        app.report_external_work(&actor, &id, report(0))
            .await
            .unwrap_err()
            .reason(),
        Some("EXTERNAL_WORK_INVALID_RECORD")
    );
    store.runs.lock().await[0].status = JobRunStatus::Completed;
    assert_eq!(
        app.control_external_work(&actor, &id, Command::Pause)
            .await
            .unwrap_err()
            .reason(),
        Some(refusal::NOT_ACTIVE)
    );
}
