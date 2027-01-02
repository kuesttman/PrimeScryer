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

async fn fill_remaining_slots(store: &RecordingJobRunRepo) {
    let template = store.recorded_runs().await.pop().unwrap();
    for index in 1..MAX_ACTIVE {
        store
            .seed(JobRunRecord {
                id: format!("external-work-{index}"),
                ..template.clone()
            })
            .await;
    }
}

async fn drop_after_write(
    store: &RecordingJobRunRepo,
    request: impl Future<Output = AppResult<JobRun>>,
) -> String {
    let (written, release) = store.hold_next_write().await;
    let mut request = Box::pin(request);
    let id = tokio::select! {
        id = written => id.expect("row written"),
        result = &mut request => panic!("request finished before release: {result:?}"),
    };
    drop(request);
    release.send(()).expect("write must survive the request");
    id
}

#[tokio::test]
async fn external_work_keyless_start_survives_dropped_request() {
    within_deadline("control registered work", async {
        let store = Arc::new(RecordingJobRunRepo::default());
        let app = instance(&store);
        let actor = test_admin_user();
        let input = Start {
            key: None,
            ..start()
        };
        let id = drop_after_write(&store, app.start_external_work(&actor, input)).await;
        let paused = app
            .control_external_work(&actor, &id, Command::Pause)
            .await
            .unwrap();
        assert_eq!(paused.id, id);
        assert_eq!(paused.status, JobRunStatus::Paused);
        assert_eq!(store.recorded_runs().await.len(), 1);
    })
    .await;
}

#[tokio::test]
async fn external_work_finish_releases_slot_after_dropped_request() {
    within_deadline("retire finished work", async {
        let store = Arc::new(RecordingJobRunRepo::default());
        let app = instance(&store);
        let actor = test_admin_user();
        let id = app.start_external_work(&actor, start()).await.unwrap().id;
        let finish = app.finish_external_work(&actor, &id, Outcome::Completed);
        assert_eq!(drop_after_write(&store, finish).await, id);
        wait_until("slot removed", || async {
            !app.has_external_slot(&id).await
        })
        .await;
        assert!(
            app.runtime
                .jobs
                .job_run_tracker
                .active_run(&id)
                .await
                .is_none()
        );
        assert_eq!(
            store.recorded_runs().await[0].status,
            JobRunStatus::Completed
        );
    })
    .await;
}

#[tokio::test]
async fn external_work_reclaims_unlocked_slot_missing_from_tracker() {
    within_deadline("reclaim missing run", async {
        let store = Arc::new(RecordingJobRunRepo::default());
        let actor = test_admin_user();
        let app = instance(&store);
        let mut ended = app.start_external_work(&actor, start()).await.unwrap();
        fill_remaining_slots(&store).await;
        let app = instance(&store);
        app.reconcile_interrupted_job_runs(&[]).await.unwrap();
        // Simulate a finish interrupted after the tracker retired the run.
        ended.status = JobRunStatus::Completed;
        store.runs.lock().await[0].status = ended.status;
        app.runtime
            .jobs
            .job_run_tracker
            .upsert_active_run(ended.clone())
            .await;
        app.start_external_work(
            &actor,
            Start {
                key: None,
                ..start()
            },
        )
        .await
        .unwrap();
        assert!(!app.has_external_slot(&ended.id).await);
        assert_eq!(store.update_job_run_calls.load(Ordering::SeqCst), 0);
    })
    .await;
}

#[tokio::test]
async fn external_work_ignores_submicrosecond_eta_changes() {
    within_deadline("report ETA", async {
        let store = Arc::new(RecordingJobRunRepo::default());
        let app = instance(&store);
        let actor = test_admin_user();
        let id = app.start_external_work(&actor, start()).await.unwrap().id;
        let eta = at(100) + TimeDelta::microseconds(123_456);
        // Start with the precision read back from PostgreSQL, then resend
        // the producer's nanosecond ETA across two checkpoint intervals.
        for (seconds, nanos) in [(15, 0), (30, 999), (45, 999)] {
            app.runtime
                .environment
                .set_fixed_now_for_tests(Some(at(seconds)));
            let mut progress = report(1);
            progress.estimated_finish_at = Some(eta + TimeDelta::nanoseconds(nanos));
            app.report_external_work(&actor, &id, progress)
                .await
                .unwrap();
        }
        assert_eq!(store.update_job_run_calls.load(Ordering::SeqCst), 1);
        let live = app
            .runtime
            .jobs
            .job_run_tracker
            .active_run(&id)
            .await
            .unwrap();
        assert_eq!(live.activity.progress.estimated_finish_at, Some(eta));
    })
    .await;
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
                .unwrap()
                .command,
            Directive::Continue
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
    assert_eq!(
        [a.unwrap().command, b.unwrap().command],
        [Directive::Pause; 2]
    );
    assert_eq!(writes(), paused);
    let app = instance(&store);
    assert_eq!(
        app.report_external_work(&actor, &id, report(1))
            .await
            .unwrap()
            .command,
        Directive::Pause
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
            .unwrap()
            .command,
        Directive::Continue
    );
    app.cancel_job_run(&actor, &id).await.unwrap();
    assert!(app.pause_job_run(&actor, &id).await.is_err());
    let stopping = writes();
    assert_eq!(
        app.report_external_work(&actor, &id, report(3))
            .await
            .unwrap()
            .command,
        Directive::Stop
    );
    let app = instance(&store);
    assert_eq!(
        app.report_external_work(&actor, &id, report(3))
            .await
            .unwrap()
            .command,
        Directive::Stop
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

fn program(name: &str) -> User {
    test_user_with_app_permissions(name, AppPermissionMask::RUN_EXTERNAL_WORK)
}

const DENIED: &str = crate::error_reasons::authorization::ACTION_PERMISSION_DENIED;

#[tokio::test]
async fn external_work_program_runs_only_what_its_account_started() {
    within_deadline("program work", async {
        let store = Arc::new(RecordingJobRunRepo::default());
        let app = instance(&store);
        let (one, other) = (program("one"), program("other"));
        let admin = test_admin_user();

        let own = app.start_external_work(&one, start()).await.unwrap().id;
        let foreign = app.start_external_work(&other, start()).await.unwrap().id;
        let managed = app.start_external_work(&admin, start()).await.unwrap().id;
        assert_ne!(own, foreign, "a replay key belongs to one account");
        assert_eq!(
            app.report_external_work(&one, &own, report(1))
                .await
                .unwrap()
                .command,
            Directive::Continue
        );
        app.report_external_server(&one, server()).await.unwrap();

        for id in [&foreign, &managed] {
            for refused in [
                app.report_external_work(&one, id, report(9))
                    .await
                    .map(drop),
                app.finish_external_work(&one, id, Outcome::Failed)
                    .await
                    .map(drop),
            ] {
                let error = refused.unwrap_err();
                assert!(matches!(error, AppError::UnauthorizedReason { .. }));
                assert_eq!(error.reason(), Some(refusal::NOT_OWNER));
            }
        }
        // The operator's commands stay with the operator, own run or not.
        for id in [&own, &foreign, &managed] {
            for refused in [
                app.control_external_work(&one, id, Command::Resume).await,
                app.cancel_job_run(&one, id).await,
                app.pause_job_run(&one, id).await,
                app.resume_job_run(&one, id).await,
            ] {
                assert_eq!(refused.unwrap_err().reason(), Some(DENIED));
            }
        }
        for refused in [
            app.external_servers(&one, true).await.map(drop),
            app.operations_limits(&one).await.map(drop),
            app.set_operations_limits(&one, limits()).await.map(drop),
            app.external_drive_usage(&one, true).await.map(drop),
        ] {
            assert_eq!(refused.unwrap_err().reason(), Some(DENIED));
        }
        let runs = store.recorded_runs().await;
        assert_eq!(runs.len(), 3);
        assert!(runs.iter().all(|run| run.status == JobRunStatus::Running));
        assert!(
            runs.iter()
                .all(|run| run.id == own || run.activity.progress.done == Some(0))
        );

        let ended = app
            .finish_external_work(&one, &own, Outcome::Completed)
            .await
            .unwrap();
        assert_eq!(ended.status, JobRunStatus::Completed);
    })
    .await;
}

#[tokio::test]
async fn external_work_system_settings_manager_keeps_every_run() {
    within_deadline("manager work", async {
        let store = Arc::new(RecordingJobRunRepo::default());
        let app = instance(&store);
        // A mask stored before the permission existed.
        let manager =
            test_user_with_app_permissions("manager", AppPermissionMask::MANAGE_SYSTEM_SETTINGS);
        let own = app.start_external_work(&manager, start()).await.unwrap().id;
        let foreign = app
            .start_external_work(&program("one"), start())
            .await
            .unwrap()
            .id;
        app.report_external_server(&manager, server())
            .await
            .unwrap();
        for id in [&own, &foreign] {
            app.report_external_work(&manager, id, report(1))
                .await
                .unwrap();
            app.control_external_work(&manager, id, Command::Pause)
                .await
                .unwrap();
            app.finish_external_work(&manager, id, Outcome::Cancelled)
                .await
                .unwrap();
        }
    })
    .await;
}

#[tokio::test]
async fn external_work_without_an_owner_is_left_to_the_manager() {
    within_deadline("ownerless work", async {
        let store = Arc::new(RecordingJobRunRepo::default());
        let one = program("one");
        let id = instance(&store)
            .start_external_work(&one, start())
            .await
            .unwrap()
            .id;
        // A run stored without an account, read back after a restart.
        store.runs.lock().await[0].actor_user_id = None;
        let app = instance(&store);
        for refused in [
            app.report_external_work(&one, &id, report(1))
                .await
                .map(drop),
            app.finish_external_work(&one, &id, Outcome::Completed)
                .await
                .map(drop),
        ] {
            assert_eq!(refused.unwrap_err().reason(), Some(refusal::NOT_OWNER));
        }
        assert_eq!(store.update_job_run_calls.load(Ordering::SeqCst), 0);

        let admin = test_admin_user();
        app.report_external_work(&admin, &id, report(1))
            .await
            .unwrap();
        let ended = app
            .finish_external_work(&admin, &id, Outcome::Completed)
            .await
            .unwrap();
        assert_eq!(ended.status, JobRunStatus::Completed);
    })
    .await;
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
            .unwrap()
            .command,
        Directive::Pause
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
    fill_remaining_slots(&store).await;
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

fn limits() -> OperationsLimits {
    OperationsLimits {
        drive_quota_gb: Some(1),
        quota_action: QuotaAction::Pause,
        bandwidth: vec![Bandwidth {
            server_id: "worker".into(),
            mbps: 400,
        }],
        pauses: vec![],
    }
}

fn server() -> ServerHealth {
    ServerHealth {
        id: "worker".into(),
        name: "Test".into(),
        disk_free_bytes: 5,
        disk_total_bytes: 10,
        cpu_percent: 25.,
        memory_percent: 40.,
        bandwidth_mbps: 10.,
    }
}

#[tokio::test]
async fn external_work_server_signal_idle_checkpoints_and_permissions() {
    within_deadline("server reports", async {
        let store = Arc::new(RecordingJobRunRepo::default());
        let app = instance(&store);
        let actor = test_admin_user();
        let user = library_permission_user_with_grants("reader", &[]);
        for error in [
            app.report_external_server(&user, server())
                .await
                .unwrap_err(),
            app.external_servers(&user, true).await.unwrap_err(),
            app.set_operations_limits(&user, limits())
                .await
                .unwrap_err(),
            app.operations_limits(&user).await.unwrap_err(),
            app.external_drive_usage(&user, true).await.unwrap_err(),
        ] {
            assert!(matches!(
                error,
                AppError::Unauthorized(_) | AppError::UnauthorizedReason { .. }
            ));
        }
        assert_eq!(store.operations_writes.load(Ordering::SeqCst), 0);
        let id = app.start_external_work(&actor, start()).await.unwrap().id;
        let mut sample = server();
        app.report_external_server(&actor, sample.clone())
            .await
            .unwrap();
        sample.cpu_percent = 72.;
        for seconds in [1, 14, 15, 30, 60] {
            app.runtime
                .environment
                .set_fixed_now_for_tests(Some(at(seconds)));
            app.report_external_server(&actor, sample.clone())
                .await
                .unwrap();
            let servers = app.external_servers(&actor, true).await.unwrap();
            assert_eq!(servers[0].snapshot.health, sample);
            assert_eq!(servers[0].active_runs[0].id, id);
            assert_eq!(
                store.operations_writes.load(Ordering::SeqCst),
                if seconds < 15 { 1 } else { 2 }
            );
        }
        for seconds in [359, 360] {
            app.runtime
                .environment
                .set_fixed_now_for_tests(Some(at(seconds)));
            assert_eq!(
                app.external_servers(&actor, false).await.unwrap()[0].no_signal,
                seconds == 360
            );
        }
        assert_eq!(store.operations_writes.load(Ordering::SeqCst), 2);
        assert_eq!(
            instance(&store)
                .external_servers(&actor, false)
                .await
                .unwrap()[0]
                .snapshot
                .health,
            sample
        );
        sample.disk_free_bytes = 11;
        assert_eq!(
            app.report_external_server(&actor, sample)
                .await
                .unwrap_err()
                .reason(),
            Some(refusal::INVALID_SERVER)
        );
    })
    .await;
}

#[tokio::test]
async fn external_work_daily_quota_is_shared_monotone_and_respects_manual_pause() {
    within_deadline("drive accounting", async {
        let store = Arc::new(RecordingJobRunRepo::default());
        let app = instance(&store);
        let actor = test_admin_user();
        app.set_operations_limits(&actor, limits()).await.unwrap();
        let id = app.start_external_work(&actor, start()).await.unwrap().id;
        let other = app
            .start_external_work(
                &actor,
                Start {
                    kind: "UPLOAD".into(),
                    key: None,
                    server: None,
                    ..start()
                },
            )
            .await
            .unwrap()
            .id;
        let upload = |bytes| Report {
            drive_bytes: Some(bytes),
            ..report(0)
        };
        let a = app
            .report_external_work(&actor, &id, upload(600_000_000))
            .await
            .unwrap();
        assert_eq!(a.bandwidth_mbps, Some(400));
        assert_eq!(a.command, Directive::Continue);
        let b = app
            .report_external_work(&actor, &other, upload(400_000_000))
            .await
            .unwrap();
        assert_eq!(b.bandwidth_mbps, None);
        assert_eq!(b.command, Directive::Pause);
        assert_eq!(b.reason, Some(PauseReason::DriveQuota));
        let fresh = app
            .start_external_work(
                &actor,
                Start {
                    key: None,
                    ..start()
                },
            )
            .await
            .unwrap()
            .id;
        assert_eq!(
            app.report_external_work(&actor, &fresh, report(0))
                .await
                .unwrap()
                .command,
            Directive::Continue
        );
        assert_eq!(
            app.report_external_work(&actor, &fresh, upload(0))
                .await
                .unwrap()
                .reason,
            Some(PauseReason::DriveQuota)
        );
        assert_eq!(
            app.external_drive_usage(&actor, false).await.unwrap().total,
            1_000_000_000
        );
        assert_eq!(
            app.report_external_work(&actor, &id, upload(1))
                .await
                .unwrap_err()
                .reason(),
            Some(refusal::INVALID_DRIVE_BYTES)
        );
        assert_eq!(
            app.report_external_work(&actor, &id, report(0))
                .await
                .unwrap()
                .command,
            Directive::Pause
        );
        app.set_operations_limits(
            &actor,
            OperationsLimits {
                quota_action: QuotaAction::Warn,
                ..limits()
            },
        )
        .await
        .unwrap();
        let warning = app
            .report_external_work(&actor, &id, upload(600_000_000))
            .await
            .unwrap();
        assert_eq!(warning.command, Directive::Continue);
        assert!(warning.quota_reached);
        app.set_operations_limits(&actor, limits()).await.unwrap();
        app.control_external_work(&actor, &id, Command::Pause)
            .await
            .unwrap();
        assert_eq!(
            app.report_external_work(&actor, &id, report(0))
                .await
                .unwrap()
                .reason,
            Some(PauseReason::Operator)
        );
        app.finish_external_work(&actor, &other, Outcome::Completed)
            .await
            .unwrap();
        let app = instance(&store);
        assert_eq!(app.operations_limits(&actor).await.unwrap(), limits());
        let usage = app.external_drive_usage(&actor, true).await.unwrap();
        assert_eq!(usage.by_kind["COPY_2"], 600_000_000);
        assert_eq!(usage.by_kind["UPLOAD"], 400_000_000);
        let writes = store.operations_writes.load(Ordering::SeqCst);
        for seconds in [30, 60] {
            app.runtime
                .environment
                .set_fixed_now_for_tests(Some(at(seconds)));
            assert_eq!(
                app.report_external_work(&actor, &id, upload(600_000_000))
                    .await
                    .unwrap()
                    .reason,
                Some(PauseReason::Operator)
            );
        }
        assert_eq!(store.operations_writes.load(Ordering::SeqCst), writes);
        app.runtime
            .environment
            .set_fixed_now_for_tests(Some(at(86400)));
        let next = app
            .report_external_work(&actor, &id, upload(600_000_010))
            .await
            .unwrap();
        assert_eq!(next.reason, Some(PauseReason::Operator));
        assert!(!next.quota_reached);
        assert_eq!(
            app.report_external_work(&actor, &fresh, upload(0))
                .await
                .unwrap()
                .command,
            Directive::Continue
        );
        assert_eq!(
            app.external_drive_usage(&actor, true)
                .await
                .unwrap()
                .by_kind["COPY_2"],
            10
        );
        app.control_external_work(&actor, &id, Command::Resume)
            .await
            .unwrap();
        assert_eq!(
            app.report_external_work(&actor, &id, report(0))
                .await
                .unwrap()
                .command,
            Directive::Continue
        );
    })
    .await;
}

#[tokio::test]
async fn external_work_schedule_releases_only_automatic_pauses() {
    use chrono::{Local, TimeZone};
    use scryer_domain::ScheduleWeekday;
    within_deadline("scheduled commands", async {
        let store = Arc::new(RecordingJobRunRepo::default());
        let app = instance(&store);
        let actor = test_admin_user();
        let set_time = |hour| {
            let time = Local
                .with_ymd_and_hms(2026, 1, 3, hour, 0, 0)
                .earliest()
                .unwrap();
            app.runtime
                .environment
                .set_fixed_now_for_tests(Some(time.with_timezone(&Utc)));
        };
        set_time(18);
        let id = app.start_external_work(&actor, start()).await.unwrap().id;
        app.set_operations_limits(
            &actor,
            OperationsLimits {
                pauses: vec![PauseWindow {
                    name: "Test".into(),
                    days: vec![ScheduleWeekday::Saturday],
                    from: "19:00".into(),
                    until: "21:00".into(),
                    kind: Some(start().kind),
                    enabled: true,
                }],
                ..limits()
            },
        )
        .await
        .unwrap();
        set_time(19);
        let automatic = app
            .report_external_work(&actor, &id, report(0))
            .await
            .unwrap();
        assert_eq!(automatic.command, Directive::Pause);
        assert_eq!(automatic.reason, Some(PauseReason::Schedule));
        let live = async || {
            let tracker = &app.runtime.jobs.job_run_tracker;
            let run = tracker.active_run(&id).await.unwrap();
            run.external_work().unwrap().pause_reason
        };
        assert_eq!(live().await, Some(PauseReason::Schedule));
        assert_eq!(store.recorded_runs().await[0].status, JobRunStatus::Running);
        set_time(21);
        assert_eq!(
            app.report_external_work(&actor, &id, report(0))
                .await
                .unwrap()
                .command,
            Directive::Continue
        );
        // The reply is live state. Entering or leaving a window writes nothing.
        assert_eq!(live().await, None);
        assert_eq!(store.update_job_run_calls.load(Ordering::SeqCst), 0);

        // A manual pause and resume forgets the reply given before it.
        set_time(19);
        let reply = app.report_external_work(&actor, &id, report(0)).await;
        assert_eq!(reply.unwrap().reason, Some(PauseReason::Schedule));
        for command in [Command::Pause, Command::Resume] {
            app.control_external_work(&actor, &id, command)
                .await
                .unwrap();
            assert_eq!(live().await, None);
        }

        // Finishing inside the window does not save the reason.
        let reply = app.report_external_work(&actor, &id, report(0)).await;
        assert_eq!(reply.unwrap().reason, Some(PauseReason::Schedule));
        app.finish_external_work(&actor, &id, Outcome::Completed)
            .await
            .unwrap();
        let saved = store.recorded_runs().await.remove(0);
        assert_eq!(saved.status, JobRunStatus::Completed);
        assert!(!saved.progress_json.unwrap().contains("pauseReason"));
    })
    .await;
}

#[tokio::test]
async fn external_work_server_capacity_allows_refresh_but_rejects_new_ids() {
    within_deadline("server capacity", async {
        let store = Arc::new(RecordingJobRunRepo::default());
        let app = instance(&store);
        let actor = test_admin_user();
        for i in 0..MAX_SERVERS {
            app.report_external_server(
                &actor,
                ServerHealth {
                    id: format!("test-{i}"),
                    ..server()
                },
            )
            .await
            .unwrap();
        }
        assert_eq!(
            app.report_external_server(&actor, server())
                .await
                .unwrap_err()
                .reason(),
            Some(refusal::SERVER_CAPACITY)
        );
        app.report_external_server(
            &actor,
            ServerHealth {
                id: "test-0".into(),
                ..server()
            },
        )
        .await
        .unwrap();
        assert_eq!(store.operations_writes.load(Ordering::SeqCst), MAX_SERVERS);
    })
    .await;
}
