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
async fn intake_identification_backoff_grows_caps_and_resets() {
    let wake = Notify::new();
    let shutdown = CancellationToken::new();
    let start = tokio::time::Instant::now();
    let mut attempts = Vec::new();
    let mut outcomes = [
        false, false, false, false, false, false, false, true, false, true,
    ]
    .into_iter();
    tokio::time::timeout(
        Duration::from_secs(200),
        run_worker(&wake, shutdown.clone(), || {
            attempts.push(start.elapsed().as_secs());
            std::future::ready(match outcomes.next() {
                Some(true) => Ok(true),
                Some(false) => Err(AppError::Repository("offline".into())),
                None => {
                    shutdown.cancel();
                    Ok(false)
                }
            })
        }),
    )
    .await
    .unwrap();
    assert_eq!(attempts, [0, 1, 3, 7, 15, 31, 61, 91, 91, 92, 92]);
    assert_eq!(
        definitive_refusal(&AppError::Repository("offline".into())),
        None
    );
    assert_eq!(
        definitive_refusal(&refused(refusal::PLAN_ROUTE)),
        Some(refusal::PLAN_ROUTE)
    );
}
