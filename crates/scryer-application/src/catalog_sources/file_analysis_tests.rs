use super::*;
use flate2::{Compression, write::GzEncoder};
use std::io::Write;

const MOVIE: &str =
    "#EXTM3U\n#EXTINF:-1,Film\nhttps://fixture.invalid:8443/movie/test+user/test%23pass/42.mkv\n";
const SERIES: &str =
    "#EXTINF:-1,Show S01E02\nhttps://fixture.invalid:8443/series/test+user/test%23pass/7.mp4\n";
const LIVE: &str = "#EXTINF:-1,News\nhttp://other.invalid/live/another/account/1.ts\n";

fn gzip(data: &[u8]) -> Vec<u8> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(data).unwrap();
    encoder.finish().unwrap()
}

#[test]
fn one_account_ignores_live_and_keeps_secrets_out_of_debug() {
    let list = format!("{LIVE}{SERIES}");
    let result = inspect(MOVIE.as_bytes().chain(list.as_bytes()), MAX_LIST_BYTES).unwrap();
    assert_eq!((result.movies, result.episodes, result.live), (1, 1, 1));
    assert_eq!((result.servers.len(), result.rejected), (1, 0));
    let debug = format!("{result:?}");
    let address = result.credentials.unwrap().address();
    for secret in ["fixture.invalid", "test+user", "test#pass", "https://"] {
        assert!(!debug.contains(secret));
        assert!(!format!("{address:?}").contains(secret));
    }
    let (_, url) = address.into_url().unwrap();
    assert!(
        url.expose_raw()
            .starts_with("https://fixture.invalid:8443/get.php?")
    );
    assert!(
        url.expose_raw()
            .contains("username=test%2Buser&password=test%23pass")
    );
}

#[test]
fn one_divergence_is_final_even_when_followed_by_matching_entries() {
    for different in [
        SERIES.replace("test+user", "another"),
        SERIES.replace("test%23pass", "another"),
        SERIES.replace("fixture.invalid", "other.invalid"),
        SERIES.replace("8443", "8444"),
        SERIES.replace("https:", "http:"),
        SERIES.replace("7.mp4", "7"),
        SERIES.replace("7.mp4", "7.mp4?token=hidden"),
        SERIES.replace("series/", "series//"),
        SERIES.replace("/series/test+user/test%23pass/", "/video/"),
        SERIES.replace("https://", "https://user:pass@"),
        SERIES.replace("https://", "ftp://"),
    ] {
        let list = format!("{MOVIE}{different}{SERIES}");
        let result = inspect(list.as_bytes(), MAX_LIST_BYTES).unwrap();
        assert!(result.credentials.is_none());
    }
    assert!(
        inspect(LIVE.as_bytes(), MAX_LIST_BYTES)
            .unwrap()
            .credentials
            .is_none()
    );
}

#[test]
fn a_live_classification_does_not_hide_conflicting_account_evidence() {
    for path in [
        "movie/B/senha/2.m3u8",
        "movie/B/senha/2.mp4",
        "series/B/senha/2.m3u8",
        "opaque/2.mp4",
    ] {
        let list = format!(
            "{MOVIE}#EXTINF:-1 group-title=\"Canal\",Film B\nhttps://fixture.invalid:8443/{path}\n"
        );
        assert!(
            inspect(list.as_bytes(), MAX_LIST_BYTES)
                .unwrap()
                .credentials
                .is_none()
        );
    }
    let short = LIVE.replace("/live/", "/");
    let list = format!("{MOVIE}{short}");
    assert!(
        inspect(list.as_bytes(), MAX_LIST_BYTES)
            .unwrap()
            .credentials
            .is_some()
    );
}

#[test]
fn servers_are_capped_and_rejections_counted() {
    let mut list = String::from("#EXTM3U\n#EXTINF:-1,Bad\nnot-a-url\n");
    for n in 0..=MAX_SERVERS {
        list.push_str(&SERIES.replace("fixture", &format!("fixture{n}")));
    }
    let result = inspect(list.as_bytes(), MAX_LIST_BYTES).unwrap();
    assert_eq!(result.servers.len(), MAX_SERVERS);
    assert!(result.servers_capped);
    assert_eq!(result.rejected, 1);
    assert!(result.credentials.is_none());
}

#[test]
fn gzip_is_detected_across_chunks_and_all_members_must_finish() {
    let mut data = gzip(MOVIE.as_bytes());
    data.extend(gzip(SERIES.as_bytes()));
    let (one, rest) = data.split_at(1);
    let result = inspect(one.chain(rest), MAX_LIST_BYTES).unwrap();
    assert_eq!((result.movies, result.episodes), (1, 1));
    assert!(result.credentials.is_some());
    data.pop();
    assert_eq!(
        inspect(&data[..], MAX_LIST_BYTES).unwrap_err().reason(),
        refusal::FILE_INVALID
    );
}

#[test]
fn bounds_both_wire_and_expansion_including_exact_fit() {
    let data = MOVIE.repeat(32);
    let compressed = gzip(data.as_bytes());
    let limit = data.len() as u64;
    assert!(inspect(&compressed[..], limit).is_ok());
    assert!(inspect(data.as_bytes(), limit).is_ok());
    assert_eq!(
        inspect(&compressed[..], limit - 1).unwrap_err().reason(),
        refusal::FILE_TOO_LARGE
    );
    let mut wire = gzip(MOVIE.as_bytes());
    for _ in 0..10 {
        wire.extend(gzip(&[]));
    }
    assert_eq!(
        inspect(&wire[..], wire.len() as u64 - 1)
            .unwrap_err()
            .reason(),
        refusal::FILE_TOO_LARGE
    );
}

#[derive(Default)]
struct Clock(std::sync::atomic::AtomicI64);

impl CatalogClock for Clock {
    fn now(&self) -> DateTime<Utc> {
        DateTime::from_timestamp(self.0.load(std::sync::atomic::Ordering::SeqCst), 0).unwrap()
    }
}

#[tokio::test]
async fn analyses_are_exclusive_per_user_and_tickets_are_private_expiring_and_single_use() {
    let clock = Arc::new(Clock::default());
    let files = Arc::new(FileAnalyses::new(clock.clone()));
    let permit = files.begin("one").unwrap();
    assert_eq!(
        files.begin("one").err().unwrap().reason(),
        refusal::FILE_ANALYSIS_BUSY
    );
    assert!(files.begin("two").is_ok());
    drop(permit);
    assert!(files.begin("one").is_ok());
    let first = issue(&files, "one");
    let second = issue(&files, "one");
    let invalid = |user: &str, id: &str| {
        assert_eq!(
            files.reservations(user).reserve(id).unwrap_err().reason(),
            refusal::FILE_ANALYSIS_INVALID
        );
    };
    invalid("two", &first);
    let mut request = files.reservations("one");
    request.reserve(&first).unwrap();
    invalid("one", &first);
    assert!(request.reserve(&first).is_err());
    drop(request);
    let mut retry = files.reservations("one");
    retry.reserve(&first).unwrap();
    retry.commit();
    invalid("one", &first);

    let mut cancelled = files.reservations("one");
    cancelled.reserve(&second).unwrap();
    clock.0.store(599, std::sync::atomic::Ordering::SeqCst);
    drop(cancelled);
    assert!(files.reservations("one").reserve(&second).is_ok());
    clock.0.store(600, std::sync::atomic::Ordering::SeqCst);
    invalid("one", &second);
}

fn issue(files: &Arc<FileAnalyses>, owner: &str) -> String {
    files
        .finish(owner, inspect(MOVIE.as_bytes(), MAX_LIST_BYTES).unwrap())
        .unwrap()
        .analysis_id
        .unwrap()
}

#[tokio::test]
async fn fifth_upload_replaces_only_the_owners_oldest_available_analysis() {
    let files = Arc::new(FileAnalyses::new(Arc::new(Clock::default())));
    let other = issue(&files, "other");
    let first = issue(&files, "one");
    let second = issue(&files, "one");
    let third = issue(&files, "one");
    let fourth = issue(&files, "one");
    assert!(files.begin("one").is_ok());
    // A cancelled upload must not evict an existing ID on admission.
    assert!(files.reservations("one").reserve(&first).is_ok());
    let fifth = issue(&files, "one");
    assert!(files.reservations("other").reserve(&other).is_ok());
    let mut saving = files.reservations("one");
    assert!(saving.reserve(&first).is_err());
    for id in [&second, &third, &fourth, &fifth] {
        saving.reserve(id).unwrap();
    }
    assert_eq!(
        files.begin("one").err().unwrap().reason(),
        refusal::FILE_ANALYSIS_BUSY
    );
    drop(saving);
    assert!(files.begin("one").is_ok());
}

struct UnreadBody;

#[async_trait::async_trait]
impl CatalogListBody for UnreadBody {
    async fn next_chunk(&mut self) -> Result<Option<Vec<u8>>, CatalogRefusal> {
        panic!("the pending limit must be checked before reading")
    }
}

#[tokio::test]
async fn pending_capacity_is_checked_before_reading_and_never_evicts_another_owner() {
    let files = Arc::new(FileAnalyses::new(Arc::new(Clock::default())));
    for owner in 0..16 {
        for _ in 0..4 {
            issue(&files, &owner.to_string());
        }
    }
    assert_eq!(
        tokio::time::timeout(
            std::time::Duration::from_secs(10),
            files.analyze("new", Box::new(UnreadBody))
        )
        .await
        .unwrap()
        .err()
        .unwrap()
        .reason(),
        refusal::FILE_ANALYSIS_BUSY
    );
    assert_eq!(
        files
            .finish("new", inspect(MOVIE.as_bytes(), MAX_LIST_BYTES).unwrap())
            .err()
            .unwrap()
            .reason(),
        refusal::FILE_ANALYSIS_BUSY
    );
    assert!(files.begin("0").is_ok());
    issue(&files, "0");
}

#[tokio::test]
async fn only_four_analyses_can_run_at_once() {
    let files = Arc::new(FileAnalyses::new(Arc::new(Clock::default())));
    let slots = ["one", "two", "three", "four"].map(|owner| files.begin(owner).unwrap());
    assert_eq!(
        files.begin("five").err().unwrap().reason(),
        refusal::FILE_ANALYSIS_BUSY
    );
    drop(slots);
    assert!(files.begin("five").is_ok());
}

#[tokio::test]
async fn live_only_is_distinct_from_a_mixed_playlist() {
    let files = Arc::new(FileAnalyses::new(Arc::new(Clock::default())));
    let summary = files
        .finish("one", inspect(LIVE.as_bytes(), MAX_LIST_BYTES).unwrap())
        .unwrap();
    assert_eq!(summary.reason, Some(refusal::FILE_NO_MOVIES_OR_SERIES));
    assert!(!summary.convertible);
    assert!(summary.analysis_id.is_none());
}

#[test]
fn escapes_that_are_not_text_do_not_become_a_password() {
    let list = MOVIE.replace("test%23pass", "test%FFpass");
    let result = inspect(list.as_bytes(), MAX_LIST_BYTES).unwrap();
    assert!(result.credentials.is_none());
}

#[test]
fn storage_checks_each_destination_and_bounds_expansion() {
    for host in [
        "127.0.0.1",
        "[::1]",
        "10.1.2.3",
        "localhost",
        "user:pass@fixture.invalid",
    ] {
        let list = format!("{MOVIE}{}", SERIES.replace("fixture.invalid", host));
        for result in [
            inspect(list.as_bytes(), MAX_LIST_BYTES),
            inspect_upload(list.as_bytes(), MAX_LIST_BYTES, Some(&mut std::io::sink())),
        ] {
            let result = result.unwrap();
            assert_eq!((result.movies, result.episodes, result.rejected), (1, 0, 1));
            assert!(result.credentials.is_none());
        }
    }
    let blocked = MOVIE.replace("fixture.invalid", "10.1.2.3");
    let refusal = inspect_upload(
        blocked.as_bytes(),
        MAX_LIST_BYTES,
        Some(&mut std::io::sink()),
    )
    .unwrap_err();
    assert_eq!(refusal.reason(), refusal::DESTINATION_PRIVATE);
    let compressed = gzip(MOVIE.repeat(50).as_bytes());
    assert_eq!(
        inspect_upload(&compressed[..], 512, Some(&mut std::io::sink()))
            .unwrap_err()
            .reason(),
        refusal::FILE_TOO_LARGE
    );
}
