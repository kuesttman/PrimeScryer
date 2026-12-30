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
    let issue = || {
        files
            .finish("one", inspect(MOVIE.as_bytes(), MAX_LIST_BYTES).unwrap())
            .unwrap()
            .analysis_id
            .unwrap()
    };
    let first = issue();
    let second = issue();
    let invalid = |user: &str, id: &str| {
        assert_eq!(
            files.take(user, id).unwrap_err().reason(),
            refusal::FILE_ANALYSIS_INVALID
        );
    };
    invalid("two", &first);
    assert!(files.take("one", &first).is_ok());
    invalid("one", &first);
    clock.0.store(600, std::sync::atomic::Ordering::SeqCst);
    invalid("one", &second);
    for _ in 0..MAX_PENDING {
        issue();
    }
    assert_eq!(
        files
            .finish("one", inspect(MOVIE.as_bytes(), MAX_LIST_BYTES).unwrap())
            .err()
            .unwrap()
            .reason(),
        refusal::FILE_ANALYSIS_BUSY
    );
}
