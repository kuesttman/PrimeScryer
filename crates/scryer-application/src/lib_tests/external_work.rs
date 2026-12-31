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

fn instance(store: &Arc<RecordingJobRunRepo>) -> AppUseCase {
    bootstrap_media_request_app()
        .app
        .with_test_overrides(|services| services.with_job_runs(store.clone()))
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
    let now = Utc::now();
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
    assert!(
        !read
            .external_work()
            .unwrap()
            .no_signal(now + TimeDelta::seconds(329))
    );
    advance(330);
    assert!(
        read.external_work()
            .unwrap()
            .no_signal(now + TimeDelta::seconds(330))
    );
    assert_eq!(writes(), 1);
    app.report_external_work(&actor, id, report(20))
        .await
        .unwrap();
    assert_eq!(writes(), 2);
    let live = app.active_job_runs(&actor).await.unwrap().pop().unwrap();
    assert!(
        !live
            .external_work()
            .unwrap()
            .no_signal(now + TimeDelta::seconds(330))
    );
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
async fn external_work_resumes_and_consumes_controls_once_even_after_restart() {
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
    let app = instance(&store);
    assert_eq!(app.reconcile_interrupted_job_runs(&[]).await.unwrap(), 0);
    assert_eq!(
        app.active_job_runs(&actor).await.unwrap()[0].status,
        JobRunStatus::Paused
    );
    let (a, b) = tokio::join!(
        app.report_external_work(&actor, &id, report(1)),
        app.report_external_work(&actor, &id, report(1))
    );
    let replies = [a.unwrap(), b.unwrap()];
    assert!(replies.contains(&Some(Command::Pause)) && replies.contains(&None));
    let app = instance(&store);
    assert_eq!(
        app.report_external_work(&actor, &id, report(1))
            .await
            .unwrap(),
        None
    );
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
        Some(Command::Resume)
    );
    app.cancel_job_run(&actor, &id).await.unwrap();
    assert!(app.pause_job_run(&actor, &id).await.is_err());
    assert_eq!(
        app.report_external_work(&actor, &id, report(3))
            .await
            .unwrap(),
        Some(Command::Stop)
    );
    assert_eq!(
        app.report_external_work(&actor, &id, report(3))
            .await
            .unwrap(),
        None
    );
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
    snapshot.estimated_finish_at = Some(Utc::now() + TimeDelta::minutes(2));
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
    assert!(details.no_signal(details.last_report_at + TimeDelta::minutes(1)));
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
