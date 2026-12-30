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

/// The worker is spawned, so its future must be `Send`.
#[allow(dead_code)]
fn the_worker_can_be_spawned(identification: &Identification, app: &AppUseCase) {
    fn spawnable(_: impl Future<Output = ()> + Send) {}
    spawnable(identification.run(app, CancellationToken::new()));
}

#[derive(Default)]
struct RetryLog {
    attempts: Vec<(String, i64, u64)>,
    failed: Vec<(String, &'static str, u64)>,
    completed: bool,
    transient_attempts: u32,
}

struct RetrySteps {
    start: Instant,
    shutdown: CancellationToken,
    log: std::sync::Mutex<RetryLog>,
}

fn retry_work(batch: &str, cursor: i64) -> PlanWork {
    PlanWork {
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
            folder_path: None,
        },
        routes: vec![],
        group: None,
        resolution: GroupResolution::default(),
    }
}

#[async_trait]
impl WorkerSteps for RetrySteps {
    async fn next_work(&self, deferred: &[String]) -> AppResult<Option<PlanWork>> {
        let log = self.log.lock().unwrap();
        if log.failed.is_empty() && !deferred.iter().any(|id| id == "first") {
            return Ok(Some(retry_work("first", 0)));
        }
        if !log.completed && !deferred.iter().any(|id| id == "second") {
            let cursor = i64::from(log.transient_attempts >= 2);
            return Ok(Some(retry_work("second", cursor)));
        }
        if !log.failed.is_empty() && log.completed {
            self.shutdown.cancel();
        }
        Ok(None)
    }

    async fn process(&self, work: &PlanWork) -> AppResult<()> {
        let mut log = self.log.lock().unwrap();
        log.attempts.push((
            work.batch_id.clone(),
            work.cursor,
            self.start.elapsed().as_secs(),
        ));
        if work.batch_id == "second" {
            log.transient_attempts += 1;
            let count = log.transient_attempts;
            if count == 2 || count == 4 {
                log.completed = count == 4;
                return Ok(());
            }
        }
        Err(AppError::Repository("fixture failure".into()))
    }

    async fn fail(&self, work: &PlanWork, reason: &'static str) -> AppResult<()> {
        self.log.lock().unwrap().failed.push((
            work.batch_id.clone(),
            reason,
            self.start.elapsed().as_secs(),
        ));
        Ok(())
    }
}

#[tokio::test(start_paused = true)]
async fn intake_identification_isolates_retries_and_stops_after_eight_failures() {
    let shutdown = CancellationToken::new();
    let steps = RetrySteps {
        start: Instant::now(),
        shutdown: shutdown.clone(),
        log: Default::default(),
    };
    tokio::time::timeout(
        Duration::from_secs(200),
        run_worker(&Notify::new(), shutdown, &steps),
    )
    .await
    .unwrap();
    let RetryLog {
        attempts, failed, ..
    } = steps.log.into_inner().unwrap();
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
    assert_eq!(failed, [("first".to_owned(), refusal::PLAN_FAILED, 91)]);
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
