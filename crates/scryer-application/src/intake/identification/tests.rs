use super::*;

const FIRST_HASH: &str = "0123456789abcdef0123456789abcdef";
const OTHER_HASH: &str = "fedcba9876543210fedcba9876543210";

#[test]
fn intake_identification_requires_both_md5_and_size_to_assert_identical() {
    assert_eq!(
        compare_bytes(Some(FIRST_HASH), Some(10), Some(FIRST_HASH), Some(10)),
        ByteComparison::Identical
    );
    assert_eq!(
        compare_bytes(Some(FIRST_HASH), Some(10), Some(FIRST_HASH), Some(11)),
        ByteComparison::Conflict
    );
    assert_eq!(
        compare_bytes(Some(FIRST_HASH), Some(10), Some(OTHER_HASH), Some(10)),
        ByteComparison::Different
    );
    assert_eq!(
        compare_bytes(Some(FIRST_HASH), Some(10), None, Some(10)),
        ByteComparison::Unknown
    );
    assert_eq!(
        compare_bytes(Some(FIRST_HASH), Some(10), None, Some(11)),
        ByteComparison::Different
    );
    assert_eq!(
        compare_bytes(Some("not-md5"), Some(10), Some("not-md5"), Some(10)),
        ByteComparison::Unknown
    );
    assert_eq!(
        compare_bytes(Some(FIRST_HASH), None, Some(FIRST_HASH), Some(10)),
        ByteComparison::Unknown
    );
}

#[test]
fn intake_identification_does_not_guess_an_episode_from_a_folder_or_an_absolute() {
    assert!(
        parse_name("Example Show S02E03.mkv")
            .unwrap()
            .season
            .is_some()
    );
    assert_eq!(
        parse_name("Example Show S00E03.mkv").unwrap().season,
        Some(0)
    );
    assert!(parse_name("Example Show S02E03-E04.mkv").map_or(true, |name| name.unsupported));
    assert!(parse_name("Example Show - 03.mkv").map_or(true, |name| name.unsupported));
    assert!(parse_name("Example Show S02E03.pt-BR.srt").is_err());
}

#[tokio::test(start_paused = true)]
async fn intake_identification_isolates_retries_and_stops_after_eight_failures() {
    use std::cell::{Cell, RefCell};

    let wake = Notify::new();
    let shutdown = CancellationToken::new();
    let start = tokio::time::Instant::now();
    let attempts = RefCell::new(Vec::new());
    let failed = RefCell::new(Vec::new());
    let completed = Cell::new(false);
    let transient_attempts = Cell::new(0);
    let next = |batch: &str, cursor| PlanWork {
        batch_id: batch.into(),
        owner_id: "owner".into(),
        cursor,
        version: 1,
        phase: PlanPhase::Classify,
        source: InventorySource {
            drive_id: "drive".into(),
            root_id: "root".into(),
            folder_id: "entry".into(),
            folder_name: None,
        },
        routes: vec![],
        group: None,
        resolution: GroupResolution::default(),
    };
    tokio::time::timeout(
        Duration::from_secs(200),
        run_worker(
            &wake,
            shutdown.clone(),
            async |deferred: &[String]| {
                if failed.borrow().is_empty() && !deferred.iter().any(|id| id == "first") {
                    return Ok(Some(next("first", 0)));
                }
                if !completed.get() && !deferred.iter().any(|id| id == "second") {
                    let cursor = i64::from(transient_attempts.get() >= 2);
                    return Ok(Some(next("second", cursor)));
                }
                if !failed.borrow().is_empty() && completed.get() {
                    shutdown.cancel();
                }
                Ok(None)
            },
            async |work: &PlanWork| {
                attempts.borrow_mut().push((
                    work.batch_id.clone(),
                    work.cursor,
                    start.elapsed().as_secs(),
                ));
                if work.batch_id == "second" {
                    let count = transient_attempts.get() + 1;
                    transient_attempts.set(count);
                    if count == 2 || count == 4 {
                        completed.set(count == 4);
                        return Ok(());
                    }
                }
                Err(AppError::Repository("fixture failure".into()))
            },
            async |work: &PlanWork, reason: &'static str| {
                failed.borrow_mut().push((
                    work.batch_id.clone(),
                    reason,
                    start.elapsed().as_secs(),
                ));
                Ok(())
            },
        ),
    )
    .await
    .unwrap();
    let attempts = attempts.into_inner();
    assert_eq!(
        attempts
            .iter()
            .filter(|(id, _, _)| id == "first")
            .map(|(_, _, time)| *time)
            .collect::<Vec<_>>(),
        [0, 1, 3, 7, 15, 31, 61, 91]
    );
    assert_eq!(
        attempts
            .iter()
            .filter(|(id, _, _)| id == "second")
            .map(|(_, cursor, time)| (*cursor, *time))
            .collect::<Vec<_>>(),
        [(0, 0), (0, 1), (1, 1), (1, 2)]
    );
    assert_eq!(
        failed.into_inner(),
        [("first".to_owned(), refusal::PLAN_FAILED, 91)]
    );
    assert_eq!(
        definitive_refusal(&AppError::Repository("offline".into())),
        None
    );
    assert_eq!(
        definitive_refusal(&refused(refusal::PLAN_ROUTE)),
        Some(refusal::PLAN_ROUTE)
    );
    // A revoked permission has its own code, but the plan must stay resumable.
    assert_eq!(
        definitive_refusal(&AppError::UnauthorizedReason {
            message: "fixture".into(),
            reason: crate::error_reasons::authorization::ACTION_PERMISSION_DENIED,
        }),
        Some(refusal::PLAN_ROUTE)
    );
}
