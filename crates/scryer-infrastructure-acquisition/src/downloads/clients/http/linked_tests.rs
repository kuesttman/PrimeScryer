use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use scryer_application::catalog_sources::HttpCatalogListFetcher;
use scryer_application::catalog_sources::offer_downloads::offer_download_link_key;
use scryer_application::{AppError, DownloadClient, http_release_refusal};
use scryer_domain::download_identity::DownloadId;
use wiremock::matchers::{header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::engine::{HttpEngine, HttpEngineLimits, MAX_LINK_REFRESHES};
use super::linked::{
    CONNECTIONS_PER_LINK, LinkOutcome, LinkPurpose, LinkRequest, LinkSource, LinkedFile,
    LinkedJobRequest, ResolvedLink, linked_resource, plan_linked_job,
};
use super::state::{
    HttpFileRole, HttpJob, HttpJobState, HttpQueueDocument, HttpStateStore, RecordedValidator,
    part_path_for,
};
use super::transfer::Egress;
use super::{
    HttpDownloadClient, completed_download_for, job_to_completed_download, queue_item_for,
};

const BODY: &[u8] = b"synthetic-linked-payload-0123456789";
const ETAG: &str = "\"synthetic-linked-v1\"";
/// A failure bound only; every wait below ends on a state change.
const WAIT_BOUND: Duration = Duration::from_mins(1);
const OWNER_CLIENT_TYPE: &str = "synthetic-debrid";

// ---------------------------------------------------------------------------
// fixtures

type Answer = Box<dyn Fn(&LinkRequest<'_>, usize) -> LinkOutcome + Send + Sync>;

/// A link source that answers from a script: given the request and how many
/// times its key was asked for before, and records every request.
struct ScriptedLinks {
    answer: Answer,
    calls: std::sync::Mutex<Vec<(String, String, LinkPurpose)>>,
    finished: std::sync::Mutex<Vec<(String, Option<&'static str>)>>,
}

impl ScriptedLinks {
    fn new(
        answer: impl Fn(&LinkRequest<'_>, usize) -> LinkOutcome + Send + Sync + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            answer: Box::new(answer),
            calls: std::sync::Mutex::new(Vec::new()),
            finished: std::sync::Mutex::new(Vec::new()),
        })
    }

    /// Every request so far, as (key, purpose).
    fn calls(&self) -> Vec<(String, LinkPurpose)> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .map(|(_, key, purpose)| (key.clone(), *purpose))
            .collect()
    }
}

#[async_trait]
impl LinkSource for ScriptedLinks {
    async fn finish(
        &self,
        key: &str,
        reason: Option<&'static str>,
    ) -> scryer_application::AppResult<()> {
        self.finished.lock().unwrap().push((key.to_owned(), reason));
        Ok(())
    }

    async fn resolve(&self, request: &LinkRequest<'_>) -> LinkOutcome {
        let earlier = {
            let mut calls = self.calls.lock().unwrap();
            let earlier = calls
                .iter()
                .filter(|(_, key, _)| key == request.key)
                .count();
            calls.push((
                request.job_id.to_string(),
                request.key.to_string(),
                request.purpose,
            ));
            earlier
        };
        (self.answer)(request, earlier)
    }
}

fn ready(url: &str) -> LinkOutcome {
    LinkOutcome::Ready(ResolvedLink::new(reqwest::Url::parse(url).unwrap()))
}

fn engine_named(
    dir: &Path,
    client_id: &str,
    source: Option<Arc<dyn LinkSource>>,
) -> Arc<HttpEngine> {
    let engine = HttpEngine::new_with_link_source(
        client_id.to_string(),
        dir.to_path_buf(),
        HttpEngineLimits {
            max_concurrent_downloads: 2,
            max_connections_per_host: 2,
            bandwidth_limit_kbps: None,
        },
        Egress::Direct,
        "direct".to_string(),
        None,
        source,
    );
    engine.set_backoff_unit(Duration::ZERO);
    engine
}

fn engine(dir: &Path, source: Arc<ScriptedLinks>) -> Arc<HttpEngine> {
    engine_named(
        dir,
        &format!("synthetic-linked-{}", uuid::Uuid::new_v4()),
        Some(source as Arc<dyn LinkSource>),
    )
}

/// Wait until the job satisfies `done`, re-checking on every queue change.
async fn wait_for(engine: &Arc<HttpEngine>, id: &str, done: impl Fn(&HttpJob) -> bool) -> HttpJob {
    let mut changes = engine.subscribe();
    tokio::time::timeout(WAIT_BOUND, async {
        loop {
            if let Some(job) = engine.job(id).await.expect("queue readable")
                && done(&job)
            {
                return job;
            }
            changes.changed().await.expect("engine alive");
        }
    })
    .await
    .expect("the job reached the awaited state")
}

fn file(role: HttpFileRole, relative_path: &str, key: &str, size: Option<u64>) -> LinkedFile {
    LinkedFile {
        role,
        relative_path: relative_path.to_string(),
        link_key: key.to_string(),
        size_bytes: size,
        language: (role == HttpFileRole::Subtitle).then(|| "en".to_string()),
    }
}

fn job_request(folder: &str, files: Vec<LinkedFile>) -> LinkedJobRequest {
    LinkedJobRequest {
        download_id: Some(uuid::Uuid::new_v4().to_string()),
        title_id: "title-synthetic".into(),
        title_name: "Synthetic Show".into(),
        facet: "series".into(),
        release_name: "Synthetic.Show.S01.WEB".into(),
        category: Some("series".into()),
        job_folder: folder.to_string(),
        files,
        expected_size_bytes: None,
        expected_duration_seconds: None,
        verify: Default::default(),
        subtitle_required: false,
    }
}

fn media(relative_path: &str, key: &str) -> LinkedFile {
    file(
        HttpFileRole::Media,
        relative_path,
        key,
        Some(BODY.len() as u64),
    )
}

fn plan(request: LinkedJobRequest) -> Result<HttpJob, AppError> {
    plan_linked_job(
        request,
        Path::new("/srv/synthetic"),
        "planned".into(),
        chrono::Utc::now(),
    )
}

/// Every byte the downloader recorded under its state directory once its
/// workers ended. A job reads as finished before its last queue document is
/// written, so reading earlier races that write and misses what it records.
/// The workers end by themselves: a shutdown would skip that document.
async fn recorded_state(engine: &HttpEngine, dir: &Path) -> Vec<u8> {
    let workers = engine.workers();
    workers.close();
    tokio::time::timeout(WAIT_BOUND, workers.wait())
        .await
        .expect("the engine's workers end");
    let mut bytes = Vec::new();
    let mut pending = vec![dir.join(super::state::STATE_DIR_NAME)];
    while let Some(next) = pending.pop() {
        for entry in std::fs::read_dir(&next).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_dir() {
                pending.push(entry.path());
            } else {
                bytes.extend(std::fs::read(entry.path()).unwrap());
            }
        }
    }
    assert!(contains(&bytes, "\"jobs\""), "the queue was recorded");
    assert!(
        !contains(&bytes, "\"downloading\""),
        "the last queue document was recorded"
    );
    bytes
}

fn contains(haystack: &[u8], needle: &str) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle.as_bytes())
}

/// An HTTP server that answers each path in `bodies` with its body and
/// counts the connections it is answering at once. A connection counts as
/// active from its request until all but the last byte of its answer is
/// written, so only a genuinely overlapping request can raise the peak.
async fn counting_server(bodies: HashMap<String, Vec<u8>>) -> (String, Arc<AtomicUsize>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let reported = Arc::clone(&peak);
    let bodies = Arc::new(bodies);
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            let (active, peak, bodies) =
                (Arc::clone(&active), Arc::clone(&peak), Arc::clone(&bodies));
            tokio::spawn(async move {
                let mut head = Vec::new();
                let mut byte = [0u8; 1];
                while !head.ends_with(b"\r\n\r\n") {
                    if stream.read(&mut byte).await.unwrap_or(0) == 0 {
                        return;
                    }
                    head.push(byte[0]);
                }
                let now = active.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(now, Ordering::SeqCst);
                let head = String::from_utf8_lossy(&head).into_owned();
                let target = head.split_whitespace().nth(1).unwrap_or_default();
                let path = target.split('?').next().unwrap_or_default();
                let Some(body) = bodies.get(path) else {
                    active.fetch_sub(1, Ordering::SeqCst);
                    let _ = stream
                        .write_all(
                            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        )
                        .await;
                    return;
                };
                let mut answer = format!(
                    "HTTP/1.1 200 OK\r\nETag: {ETAG}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                )
                .into_bytes();
                answer.extend_from_slice(&body[..body.len() - 1]);
                let _ = stream.write_all(&answer).await;
                let _ = stream.flush().await;
                active.fetch_sub(1, Ordering::SeqCst);
                let _ = stream.write_all(&body[body.len() - 1..]).await;
                let _ = stream.shutdown().await;
            });
        }
    });
    (format!("http://{address}"), reported)
}

// ---------------------------------------------------------------------------
// planning

#[test]
fn paths_that_leave_or_blur_the_job_folder_are_refused_by_code() {
    for bad in [
        "",
        "/abs/Synthetic.Show.S01E01.mkv",
        "../Synthetic.Show.S01E01.mkv",
        "Season 01/../../Synthetic.Show.S01E01.mkv",
        "Season 01/./Synthetic.Show.S01E01.mkv",
        "Season 01//Synthetic.Show.S01E01.mkv",
        "Season 01/",
        "Season 01\\..\\Synthetic.Show.S01E01.mkv",
        "C:Synthetic.Show.S01E01.mkv",
        "Season 01/.. /Synthetic.Show.S01E01.mkv",
        "Season 01/Synthetic.Show.S01E01.mkv.",
        "Season 01/nul.mkv",
        "Season 01/Synthetic\0.mkv",
    ] {
        let error = plan(job_request(
            "Synthetic.Show.S01",
            vec![media(bad, "item-1/file-1")],
        ))
        .expect_err(bad);
        assert_eq!(
            error.validation_reason(),
            Some(http_release_refusal::FILE_PATH_INVALID),
            "{bad:?}: {error}"
        );
    }
    for folder in ["", ".", "..", ".scryer-http", "a/b", "a\\b"] {
        let error = plan(job_request(
            folder,
            vec![media("Synthetic.Show.S01E01.mkv", "item-1/file-1")],
        ))
        .expect_err(folder);
        assert_eq!(
            error.validation_reason(),
            Some(http_release_refusal::FILE_PATH_INVALID),
            "{folder:?}"
        );
    }
    // Two files under one name, without regard to case, and a file where
    // another needs a folder.
    for (first, second) in [
        ("Season 01/A.mkv", "season 01/a.MKV"),
        ("Season 01", "Season 01/A.mkv"),
        ("Season 01/A.mkv", "Season 01"),
    ] {
        let error = plan(job_request(
            "Synthetic.Show.S01",
            vec![
                media(first, "item-1/file-1"),
                media(second, "item-1/file-2"),
            ],
        ))
        .expect_err(second);
        assert_eq!(
            error.validation_reason(),
            Some(http_release_refusal::FILE_PATH_INVALID),
            "{first:?} then {second:?}"
        );
    }
}

#[test]
fn a_planned_job_lands_under_its_folder_and_records_keys_not_urls() {
    let job = plan(job_request(
        "Synthetic.Show.S01",
        vec![
            media("Season 01/Synthetic.Show.S01E01.mkv", "item-1/file-1"),
            file(
                HttpFileRole::Subtitle,
                "Season 01/Subs/Synthetic.Show.S01E01.en.srt",
                "item-1/file-2",
                None,
            ),
        ],
    ))
    .unwrap();
    let folder = Path::new("/srv/synthetic/Synthetic.Show.S01");
    assert_eq!(job.output_dir, folder);
    assert_eq!(job.output_basename, "Synthetic.Show.S01");
    assert_eq!(
        job.files[0].final_path,
        folder.join("Season 01").join("Synthetic.Show.S01E01.mkv")
    );
    assert_eq!(
        job.files[1].final_path,
        folder
            .join("Season 01")
            .join("Subs")
            .join("Synthetic.Show.S01E01.en.srt")
    );
    assert!(job.files.iter().all(|file| file.resource.url.is_empty()));
    assert_eq!(job.files[0].link_key.as_deref(), Some("item-1/file-1"));
    assert_eq!(job.files[0].resource.size_bytes, Some(BODY.len() as i64));
    assert!(job.reports_folder());
}

#[test]
fn a_job_without_media_too_many_files_or_an_empty_key_is_refused_by_code() {
    let subtitle_only = plan(job_request(
        "Synthetic.Show.S01",
        vec![file(HttpFileRole::Subtitle, "a.srt", "item-1/file-1", None)],
    ))
    .unwrap_err();
    assert_eq!(
        subtitle_only.validation_reason(),
        Some(http_release_refusal::NO_MEDIA_RESOURCE)
    );
    let crowded = plan(job_request(
        "Synthetic.Show.S01",
        (0..=super::linked::MAX_LINKED_JOB_FILES)
            .map(|index| media(&format!("f{index}.mkv"), "item-1/file"))
            .collect(),
    ))
    .unwrap_err();
    assert_eq!(
        crowded.validation_reason(),
        Some(http_release_refusal::TOO_MANY_FILES)
    );
    let keyless = plan(job_request("Synthetic.Show.S01", vec![media("a.mkv", " ")])).unwrap_err();
    assert_eq!(
        keyless.validation_reason(),
        Some(http_release_refusal::LINK_KEY_INVALID)
    );
}

#[tokio::test]
async fn an_engine_without_a_link_source_refuses_linked_jobs_and_queues_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let engine = engine_named(dir.path(), "synthetic-plain", None);
    let error = engine
        .add_linked_job(job_request(
            "Synthetic.Show.S01",
            vec![media("a.mkv", "item-1/file-1")],
        ))
        .await
        .unwrap_err();
    assert_eq!(
        error.validation_reason(),
        Some(http_release_refusal::LINK_SOURCE_UNAVAILABLE)
    );
    assert!(engine.jobs_where(|_| true).await.unwrap().is_empty());
}

#[test]
fn a_resolved_link_debugs_as_its_host_only() {
    let link = ResolvedLink::new(
        reqwest::Url::parse("https://cdn.synthetic.invalid/dl/1?token=link-secret").unwrap(),
    );
    let shown = format!("{link:?}");
    assert!(shown.contains("cdn.synthetic.invalid"), "{shown}");
    assert!(!shown.contains("link-secret"), "{shown}");
}

// ---------------------------------------------------------------------------
// transfers

#[tokio::test]
async fn a_multi_file_job_completes_into_its_folder_one_connection_at_a_time() {
    let first = b"synthetic-episode-one-payload".to_vec();
    let second = b"synthetic-episode-two-payload-longer".to_vec();
    let subtitle = b"1\n00:00:01,000 --> 00:00:02,000\nsynthetic\n".to_vec();
    let (base, peak) = counting_server(HashMap::from([
        ("/dl/one".to_string(), first.clone()),
        ("/dl/two".to_string(), second.clone()),
        ("/dl/sub".to_string(), subtitle.clone()),
    ]))
    .await;
    let links = ScriptedLinks::new(move |request, _| {
        let name = request.key.rsplit('/').next().unwrap();
        ready(&format!("{base}/dl/{name}?token=secret-{name}"))
    });
    let dir = tempfile::tempdir().unwrap();
    let engine = engine(dir.path(), Arc::clone(&links));
    // A checkpoint after every byte, so progress is recorded while each
    // link is in use.
    engine.set_checkpoint_cadence(1, Duration::from_hours(1));

    let id = engine
        .add_linked_job(job_request(
            "Synthetic.Show.S01",
            vec![
                file(
                    HttpFileRole::Media,
                    "Season 01/Synthetic.Show.S01E01.mkv",
                    "item-7/one",
                    Some(first.len() as u64),
                ),
                file(
                    HttpFileRole::Media,
                    "Season 01/Synthetic.Show.S01E02.mkv",
                    "item-7/two",
                    Some(second.len() as u64),
                ),
                file(
                    HttpFileRole::Subtitle,
                    "Season 01/Subs/Synthetic.Show.S01E01.en.srt",
                    "item-7/sub",
                    None,
                ),
            ],
        ))
        .await
        .unwrap();
    let done = wait_for(&engine, &id, |job| job.state.is_terminal()).await;
    assert_eq!(done.state, HttpJobState::Completed, "{:?}", done.error);

    let folder = dir.path().join("Synthetic.Show.S01");
    let season = folder.join("Season 01");
    assert_eq!(
        std::fs::read(season.join("Synthetic.Show.S01E01.mkv")).unwrap(),
        first
    );
    assert_eq!(
        std::fs::read(season.join("Synthetic.Show.S01E02.mkv")).unwrap(),
        second
    );
    let subtitle_path = season.join("Subs").join("Synthetic.Show.S01E01.en.srt");
    assert_eq!(std::fs::read(&subtitle_path).unwrap(), subtitle);

    // Each file asked for its link once, in order, and no two transfers
    // ever overlapped.
    assert_eq!(
        links.calls(),
        vec![
            ("item-7/one".to_string(), LinkPurpose::Start),
            ("item-7/two".to_string(), LinkPurpose::Start),
            ("item-7/sub".to_string(), LinkPurpose::Start),
        ]
    );
    assert_eq!(peak.load(Ordering::SeqCst), CONNECTIONS_PER_LINK);

    // Reported as its folder, sized across every file.
    let total = (first.len() + second.len() + subtitle.len()) as u64;
    assert_eq!(done.durable_bytes(), total);
    assert_eq!(done.known_total_bytes(), Some(total));
    let completed = completed_download_for(&done, OWNER_CLIENT_TYPE).unwrap();
    assert_eq!(completed.client_type, OWNER_CLIENT_TYPE);
    assert_eq!(completed.dest_dir, folder.to_string_lossy());
    assert_eq!(completed.name, "Synthetic.Show.S01");
    assert_eq!(completed.size_bytes, Some(total as i64));
    assert_eq!(
        completed.subtitle_paths,
        vec![subtitle_path.to_string_lossy().into_owned()]
    );
    let item = queue_item_for(&done, None, OWNER_CLIENT_TYPE);
    assert_eq!(item.client_type, OWNER_CLIENT_TYPE);
    assert_eq!(item.size_bytes, Some(total as i64));
    assert_eq!(item.progress_percent, 100);

    // Progress was recorded while the links were in use, yet no link
    // reached the queue document or a progress file.
    assert!(engine.progress_writes() >= 3);
    let recorded = recorded_state(&engine, dir.path()).await;
    assert!(!contains(&recorded, "secret-"));
    assert!(!contains(&recorded, "/dl/"));
}

#[tokio::test]
async fn a_restart_mid_job_resumes_the_unfinished_file_with_a_fresh_link() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/dl/two"))
        .and(query_param("token", "resume-secret"))
        .and(header("range", "bytes=4-"))
        .and(header("if-range", ETAG))
        .respond_with(
            ResponseTemplate::new(206)
                .insert_header("etag", ETAG)
                .insert_header(
                    "content-range",
                    format!("bytes 4-{}/{}", BODY.len() - 1, BODY.len()).as_str(),
                )
                .set_body_bytes(&BODY[4..]),
        )
        .expect(1)
        .mount(&server)
        .await;

    let dir = tempfile::tempdir().unwrap();
    let client_id = "synthetic-linked-restart";
    // As an interruption leaves it: the first file finished, the second
    // four bytes in, the job still marked as downloading.
    let mut job = plan_linked_job(
        job_request(
            "Synthetic.Show.S01",
            vec![
                media("Synthetic.Show.S01E01.mkv", "item-7/one"),
                media("Synthetic.Show.S01E02.mkv", "item-7/two"),
            ],
        ),
        dir.path(),
        "linked-item".into(),
        chrono::Utc::now(),
    )
    .unwrap();
    std::fs::create_dir_all(&job.output_dir).unwrap();
    let done_file = &mut job.files[0];
    std::fs::write(&done_file.final_path, BODY).unwrap();
    done_file.complete = true;
    done_file.bytes_done = BODY.len() as u64;
    done_file.total_bytes = Some(BODY.len() as u64);
    let partial = &mut job.files[1];
    let part_path = part_path_for(&partial.final_path, 1);
    std::fs::write(&part_path, &BODY[..4]).unwrap();
    partial.partial_path = Some(part_path);
    partial.bytes_done = 4;
    partial.total_bytes = Some(BODY.len() as u64);
    partial.validator = Some(RecordedValidator {
        etag: Some(ETAG.into()),
        last_modified: None,
    });
    job.state = HttpJobState::Downloading;
    HttpStateStore::for_client(dir.path(), client_id)
        .save(&HttpQueueDocument {
            version: 1,
            jobs: vec![job.clone()],
        })
        .await
        .unwrap();

    let uri = server.uri();
    let links = ScriptedLinks::new(move |request, _| match request.key {
        "item-7/two" => ready(&format!("{uri}/dl/two?token=resume-secret")),
        _ => LinkOutcome::Refused {
            reason: http_release_refusal::LINK_REFUSED,
            message: "only the unfinished file should ask for a link".into(),
        },
    });
    let engine = engine_named(
        dir.path(),
        client_id,
        Some(Arc::clone(&links) as Arc<dyn LinkSource>),
    );
    engine.ensure_started().await.unwrap();
    let done = wait_for(&engine, &job.id, |job| job.state.is_terminal()).await;
    assert_eq!(done.state, HttpJobState::Completed, "{:?}", done.error);
    assert_eq!(
        links.calls(),
        vec![("item-7/two".to_string(), LinkPurpose::Resume)]
    );
    assert_eq!(done.files[1].attempt, 1);
    assert_eq!(std::fs::read(&done.files[1].final_path).unwrap(), BODY);
    assert!(!contains(
        &recorded_state(&engine, dir.path()).await,
        "resume-secret"
    ));
}

#[tokio::test]
async fn a_refused_link_is_replaced_by_a_fresh_one() {
    let server = MockServer::start().await;
    for (token, status) in [("first", 410), ("second", 403)] {
        Mock::given(method("GET"))
            .and(path("/dl/one"))
            .and(query_param("token", token))
            .respond_with(ResponseTemplate::new(status))
            .expect(1)
            .mount(&server)
            .await;
    }
    Mock::given(method("GET"))
        .and(path("/dl/one"))
        .and(query_param("token", "third"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(BODY))
        .expect(1)
        .mount(&server)
        .await;

    let uri = server.uri();
    let links = ScriptedLinks::new(move |_, earlier| {
        let token = ["first", "second", "third"][earlier];
        ready(&format!("{uri}/dl/one?token={token}"))
    });
    let dir = tempfile::tempdir().unwrap();
    let engine = engine(dir.path(), Arc::clone(&links));
    let id = engine
        .add_linked_job(job_request(
            "Synthetic.Movie.2001",
            vec![media("Synthetic.Movie.2001.mkv", "item-3/one")],
        ))
        .await
        .unwrap();
    let done = wait_for(&engine, &id, |job| job.state.is_terminal()).await;
    assert_eq!(done.state, HttpJobState::Completed, "{:?}", done.error);
    assert_eq!(MAX_LINK_REFRESHES, 2);
    assert_eq!(
        links.calls(),
        vec![
            ("item-3/one".to_string(), LinkPurpose::Start),
            ("item-3/one".to_string(), LinkPurpose::Refused),
            ("item-3/one".to_string(), LinkPurpose::Refused),
        ]
    );
    // A refused link is neither a geo block nor a media variant.
    assert_eq!(done.forbidden_requests, 0);
    assert_eq!(done.files[0].forbidden_answers, 0);
    assert!(done.refused_variants.is_empty());
    assert_eq!(done.files[0].attempt, 1);
    assert_eq!(std::fs::read(&done.files[0].final_path).unwrap(), BODY);
}

#[tokio::test]
async fn links_refused_past_the_bound_fail_the_job_with_a_code() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/dl/one"))
        .respond_with(ResponseTemplate::new(403))
        .expect(u64::from(MAX_LINK_REFRESHES) + 1)
        .mount(&server)
        .await;
    let uri = server.uri();
    let links = ScriptedLinks::new(move |_, earlier| {
        ready(&format!("{uri}/dl/one?token=attempt-{earlier}"))
    });
    let dir = tempfile::tempdir().unwrap();
    let engine = engine(dir.path(), Arc::clone(&links));
    let id = engine
        .add_linked_job(job_request(
            "Synthetic.Movie.2001",
            vec![media("Synthetic.Movie.2001.mkv", "item-3/one")],
        ))
        .await
        .unwrap();
    let done = wait_for(&engine, &id, |job| job.state.is_terminal()).await;
    assert_eq!(done.state, HttpJobState::Failed);
    assert_eq!(
        done.error_reason.as_deref(),
        Some(http_release_refusal::LINK_REFUSED)
    );
    assert_eq!(links.calls().len(), MAX_LINK_REFRESHES as usize + 1);
    assert!(!contains(
        &recorded_state(&engine, dir.path()).await,
        "attempt-"
    ));
}

#[tokio::test]
async fn a_source_asking_to_wait_is_waited_out_and_asked_again() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/dl/one"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(BODY))
        .expect(1)
        .mount(&server)
        .await;
    let uri = server.uri();
    let links = ScriptedLinks::new(move |_, earlier| match earlier {
        0 => LinkOutcome::RetryAfter {
            wait: Some(Duration::from_millis(5)),
            message: "the file is still being prepared".into(),
            reason: None,
        },
        _ => ready(&format!("{uri}/dl/one?token=late")),
    });
    let dir = tempfile::tempdir().unwrap();
    let engine = engine(dir.path(), Arc::clone(&links));
    let id = engine
        .add_linked_job(job_request(
            "Synthetic.Movie.2001",
            vec![media("Synthetic.Movie.2001.mkv", "item-3/one")],
        ))
        .await
        .unwrap();
    let done = wait_for(&engine, &id, |job| job.state.is_terminal()).await;
    assert_eq!(done.state, HttpJobState::Completed, "{:?}", done.error);
    assert_eq!(done.error, None);
    assert_eq!(engine.link_waits(), vec![Duration::from_millis(5)]);
    assert_eq!(
        links.calls(),
        vec![
            ("item-3/one".to_string(), LinkPurpose::Start),
            ("item-3/one".to_string(), LinkPurpose::Start),
        ]
    );
}

#[tokio::test]
async fn catalog_link_retries_release_the_slot_and_keep_the_retry_window() {
    catalog_link_retry_scenario(RetryScenario::Exhausted).await;
}

#[tokio::test]
async fn restarted_catalog_job_fails_with_code_when_its_time_budget_is_spent() {
    tokio::time::timeout(WAIT_BOUND, async {
        let dir = tempfile::tempdir().unwrap();
        let offer = DownloadId::new();
        let mut request = job_request(
            "fixture",
            vec![media("fixture.avi", &offer_download_link_key(offer))],
        );
        request.download_id = Some(offer.to_wire());
        let wall = chrono::Utc::now();
        let mut job = plan_linked_job(request, dir.path(), offer.as_str(), wall).unwrap();
        job.catalog_retry = Some(super::state::CatalogRetryCheckpoint {
            spent: Duration::from_hours(2) - Duration::from_secs(5),
            waits: 1,
            cooldown: Duration::from_secs(5),
            retry_at: Some(wall),
        });
        let client_id = "catalog-retry-restart-fixture";
        HttpStateStore::for_client(dir.path(), client_id)
            .save(&HttpQueueDocument {
                version: 1,
                jobs: vec![job.clone()],
            })
            .await
            .unwrap();
        let source = ScriptedLinks::new(|_, _| LinkOutcome::RetryAfter {
            wait: None,
            message: "fixture unavailable".into(),
            reason: None,
        });
        let engine = engine_named(dir.path(), client_id, Some(source.clone()));
        engine.set_clock(Arc::new(move || wall));
        let failed = wait_for(&engine, &job.id, |job| job.state.is_terminal()).await;
        assert_eq!(failed.state, HttpJobState::Failed);
        assert_eq!(
            failed.error_reason.as_deref(),
            Some(http_release_refusal::LINK_UNAVAILABLE)
        );
        assert!(source.calls().is_empty());
        engine.begin_shutdown();
        engine.workers().wait().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn catalog_link_retry_ignores_time_queued_after_cooldown() {
    catalog_link_retry_scenario(RetryScenario::Queued).await;
}

#[tokio::test]
async fn catalog_link_retry_ignores_time_paused() {
    catalog_link_retry_scenario(RetryScenario::Paused).await;
}

#[derive(Default)]
struct PausedLookup {
    calls: AtomicUsize,
    resolving: tokio::sync::Notify,
}

#[async_trait]
impl LinkSource for PausedLookup {
    async fn resolve(&self, _: &LinkRequest<'_>) -> LinkOutcome {
        match self.calls.fetch_add(1, Ordering::Relaxed) {
            0 | 2 => LinkOutcome::RetryAfter {
                wait: Some(Duration::from_secs(5)),
                message: "fixture unavailable".into(),
                reason: None,
            },
            _ => {
                self.resolving.notify_one();
                std::future::pending().await
            }
        }
    }
}

#[tokio::test(start_paused = true)]
async fn catalog_pause_during_lookup_keeps_attempts_and_charges_only_active_time() {
    let scenario = async {
        let dir = tempfile::tempdir().unwrap();
        let source = Arc::new(PausedLookup::default());
        let engine = engine_named(dir.path(), "pause-catalog-lookup", Some(source.clone()));
        let offer = DownloadId::new();
        let key = offer_download_link_key(offer);
        let mut request = job_request("fixture", vec![media("fixture.avi", &key)]);
        request.download_id = Some(offer.to_wire());
        let job = engine.add_linked_job(request).await.unwrap();

        wait_for(&engine, &job, |job| {
            job.catalog_retry
                .as_ref()
                .is_some_and(|retry| retry.waits == 1)
        })
        .await;
        tokio::time::advance(Duration::from_secs(5)).await;
        source.resolving.notified().await;
        tokio::time::advance(Duration::from_secs(7)).await;
        engine.pause(&job).await.unwrap();
        let paused = engine
            .job(&job)
            .await
            .unwrap()
            .unwrap()
            .catalog_retry
            .unwrap();
        assert_eq!(paused.waits, 1);
        assert_eq!(paused.spent, Duration::from_secs(12));
        assert_eq!(paused.cooldown, Duration::ZERO);

        tokio::time::advance(Duration::from_hours(3)).await;
        engine.resume(&job).await.unwrap();
        let resumed = wait_for(&engine, &job, |job| {
            job.catalog_retry
                .as_ref()
                .is_some_and(|retry| retry.waits == 2)
        })
        .await;
        assert_eq!(resumed.catalog_retry.unwrap().spent, paused.spent);
        engine.begin_shutdown();
        engine.workers().wait().await;
    };
    tokio::pin!(scenario);
    let deadline = std::time::Instant::now() + WAIT_BOUND;
    loop {
        tokio::select! {
            () = &mut scenario => break,
            () = tokio::task::yield_now() => {
                assert!(std::time::Instant::now() < deadline, "pause scenario timed out");
            }
        }
    }
}

#[derive(Clone, Copy)]
enum RetryScenario {
    Exhausted,
    Queued,
    Paused,
}

async fn catalog_link_retry_scenario(scenario: RetryScenario) {
    const AVI: &[u8] = b"RIFF\x04\0\0\0AVI ";
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/dead"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/healthy"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(AVI))
        .expect(if matches!(scenario, RetryScenario::Exhausted) {
            1
        } else {
            2
        })
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let first_id = DownloadId::new();
    let first_key = offer_download_link_key(first_id);
    let url = server.uri();
    let links = ScriptedLinks::new(move |request, earlier| {
        if request.key == first_key
            && matches!(scenario, RetryScenario::Exhausted)
            && request.purpose != LinkPurpose::Refused
        {
            ready(&format!("{url}/dead"))
        } else if request.key == first_key
            && (earlier < 2 || matches!(scenario, RetryScenario::Exhausted))
        {
            LinkOutcome::RetryAfter {
                wait: if earlier == 0 {
                    Some(Duration::ZERO)
                } else {
                    None
                },
                message: "synthetic unavailable source".into(),
                reason: None,
            }
        } else {
            ready(&format!("{url}/healthy"))
        }
    });
    let engine = HttpEngine::new_with_link_source(
        "catalog-link-backoff".into(),
        dir.path().to_path_buf(),
        HttpEngineLimits {
            max_concurrent_downloads: 1,
            max_connections_per_host: 1,
            bandwidth_limit_kbps: None,
        },
        Egress::CatalogFixture(Arc::new(HttpCatalogListFetcher::for_fixture_ports(
            Default::default(),
            &[server.address().port()],
        ))),
        "catalog-link-backoff".into(),
        None,
        Some(links),
    );
    let request = |name: &str, id: DownloadId| {
        let mut request = job_request(
            name,
            vec![file(
                HttpFileRole::Media,
                &format!("{name}.avi"),
                &offer_download_link_key(id),
                Some(AVI.len() as u64),
            )],
        );
        request.download_id = Some(id.to_wire());
        request.verify.require_video = false;
        request
    };
    tokio::time::pause();
    let started = tokio::time::Instant::now();
    let wall = chrono::Utc::now();
    engine.set_clock(Arc::new(move || {
        wall + tokio::time::Instant::now().duration_since(started)
    }));
    let waiting = engine
        .add_linked_job(request("waiting", first_id))
        .await
        .unwrap();

    // Keep the fixture runtime runnable while observing the queue so paused
    // time advances only when the test advances it.
    let observe = |id: String, expected: Option<i64>| {
        let engine = Arc::clone(&engine);
        async move {
            let deadline = std::time::Instant::now() + WAIT_BOUND;
            loop {
                let (job, live) = engine.job_with_live(&id).await.unwrap().unwrap();
                if expected.map_or(job.state.is_terminal(), |retry_at| {
                    job.state == HttpJobState::Queued
                        && live.is_some_and(|live| live.retry_at == retry_at)
                }) {
                    return job;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "queue state did not arrive"
                );
                tokio::task::yield_now().await;
            }
        }
    };
    observe(waiting.clone(), Some(wall.timestamp() + 5)).await;
    let healthy = engine
        .add_linked_job(request("healthy", DownloadId::new()))
        .await
        .unwrap();
    assert_eq!(observe(healthy, None).await.state, HttpJobState::Completed);
    match scenario {
        RetryScenario::Queued => {
            engine.set_enabled(false);
            tokio::time::advance(Duration::from_hours(3)).await;
            engine.set_enabled(true);
            observe(waiting.clone(), Some(wall.timestamp() + 3 * 3600 + 10)).await;
            tokio::time::advance(Duration::from_secs(10)).await;
            assert_eq!(observe(waiting, None).await.state, HttpJobState::Completed);
        }
        RetryScenario::Paused => {
            engine.pause(&waiting).await.unwrap();
            tokio::time::advance(Duration::from_hours(3)).await;
            engine.resume(&waiting).await.unwrap();
            observe(waiting.clone(), Some(wall.timestamp() + 3 * 3600 + 10)).await;
            tokio::time::advance(Duration::from_secs(10)).await;
            assert_eq!(observe(waiting, None).await.state, HttpJobState::Completed);
        }
        RetryScenario::Exhausted => {
            let mut elapsed = Duration::ZERO;
            let mut cooldown = Duration::from_secs(5);
            let limit = Duration::from_hours(2);
            while elapsed < limit {
                tokio::time::advance(cooldown).await;
                elapsed += cooldown;
                if elapsed < limit {
                    cooldown = (cooldown * 2)
                        .min(Duration::from_mins(10))
                        .min(limit - elapsed);
                    observe(
                        waiting.clone(),
                        Some(wall.timestamp() + (elapsed + cooldown).as_secs() as i64),
                    )
                    .await;
                }
            }
            let failed = observe(waiting, None).await;
            assert_eq!(failed.state, HttpJobState::Failed);
            assert_eq!(
                failed.error_reason.as_deref(),
                Some(http_release_refusal::LINK_UNAVAILABLE)
            );
        }
    }
}

#[derive(Clone, Default)]
pub(super) struct DownloadLog(pub(super) Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for DownloadLog {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn catalog_links_wait_for_retry_after_and_publish_safe_movie_and_episode_names() {
    const SECRET: &str = "synthetic-offer-credential";
    const AVI: &[u8] = b"RIFF\x04\0\0\0AVI ";
    let captured = DownloadLog::default();
    let writer = captured.clone();
    let _subscriber = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::INFO)
            .with_writer(move || writer.clone())
            .finish(),
    );
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/123"))
        .and(query_param("token", SECRET))
        .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "5"))
        .with_priority(1)
        .up_to_n_times(1)
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/123"))
        .and(query_param("token", SECRET))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_bytes(AVI)
                .insert_header("Content-Type", "application/octet-stream")
                .insert_header("ETag", format!("\"{SECRET}\"")),
        )
        .with_priority(2)
        .expect(2)
        .mount(&server)
        .await;

    let url = format!("{}/123?token={SECRET}", server.uri());
    let links = ScriptedLinks::new(move |_, _| ready(&url));
    let dir = tempfile::tempdir().unwrap();
    let engine = HttpEngine::new_with_link_source(
        "synthetic-catalog".to_owned(),
        dir.path().to_path_buf(),
        HttpEngineLimits {
            max_concurrent_downloads: 1,
            max_connections_per_host: 1,
            bandwidth_limit_kbps: None,
        },
        Egress::CatalogFixture(Arc::new(HttpCatalogListFetcher::for_fixture_ports(
            Default::default(),
            &[server.address().port()],
        ))),
        "synthetic-catalog".to_owned(),
        None,
        Some(links),
    );
    let client = HttpDownloadClient {
        engine: Arc::clone(&engine),
    };
    for (index, stem) in ["example_film.2024", "example_series.S01E02"]
        .into_iter()
        .enumerate()
    {
        let download_id = DownloadId::new();
        let mut request = job_request(
            stem,
            vec![file(
                HttpFileRole::Media,
                &format!("{stem}.bin"),
                &offer_download_link_key(download_id),
                None,
            )],
        );
        request.download_id = Some(download_id.to_wire());
        request.verify.require_video = false;
        if index == 0 {
            tokio::time::pause();
        }
        let id = engine.add_linked_job(request).await.unwrap();
        if index == 0 {
            // Keep the paused runtime active until the real fixture's HTTP
            // response arrives, so auto-advance cannot consume the retry.
            let deadline = std::time::Instant::now() + WAIT_BOUND;
            loop {
                let (_, live) = engine.job_with_live(&id).await.unwrap().unwrap();
                if live.is_some_and(|live| live.retry_at > 0) {
                    break;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "retry was not scheduled"
                );
                tokio::task::yield_now().await;
            }
            tokio::time::advance(Duration::from_secs(4)).await;
            let (_, live) = engine.job_with_live(&id).await.unwrap().unwrap();
            assert!(live.is_some_and(|live| live.retry_at > 0));
            tokio::time::advance(Duration::from_secs(1)).await;
            tokio::time::resume();
        }
        let done = wait_for(&engine, &id, |job| job.state.is_terminal()).await;
        assert_eq!(done.state, HttpJobState::Completed, "{:?}", done.error);
        let file = &done.files[0];
        assert_eq!(
            file.final_path.file_name().unwrap(),
            format!("{stem}.avi").as_str()
        );
        assert_eq!(
            file.validator
                .as_ref()
                .and_then(|value| value.etag.as_ref())
                .map(String::len),
            Some(64)
        );
        let completed = client.list_completed_downloads().await.unwrap();
        let completion = completed
            .iter()
            .find(|item| item.download_client_item_id == id)
            .unwrap();
        assert!(completion.parameters.iter().any(|(key, value)| {
            key == scryer_application::catalog_sources::offer_downloads::OFFER_COMPLETION_PARAMETER
                && value == "1"
        }));
        let history = client.list_history().await.unwrap();
        assert_eq!(history.len(), index + 1);
        let row = history
            .iter()
            .find(|row| row.download_client_item_id == id)
            .unwrap();
        assert_eq!(row.tracked_state, None);
        assert_eq!(tokio::fs::read(&file.final_path).await.unwrap(), AVI);
    }
    assert!(!contains(
        &recorded_state(&engine, dir.path()).await,
        SECRET
    ));
    let log = captured.0.lock().unwrap();
    assert!(contains(&log, "HTTP catalog download deferred"));
    assert!(contains(&log, "retry_after"));
    assert!(contains(&log, "429"));
    assert!(!contains(&log, SECRET));
}

#[tokio::test]
async fn cancelling_a_catalog_job_keeps_the_checkpointed_partial() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    const PREFIX: &[u8] = b"RIFF\x10\0\0\0AVI ";
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        tokio::time::timeout(WAIT_BOUND, async {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                request.push(stream.read_u8().await.unwrap());
            }
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1024\r\nConnection: close\r\n\r\n")
                .await
                .unwrap();
            stream.write_all(PREFIX).await.unwrap();
            let mut eof = [0_u8; 1];
            assert_eq!(stream.read(&mut eof).await.unwrap(), 0);
        })
        .await
        .unwrap();
    });

    let dir = tempfile::tempdir().unwrap();
    let url = format!("http://{address}/catalog-body");
    let engine = HttpEngine::new_with_link_source(
        "catalog-cancel".into(),
        dir.path().to_path_buf(),
        HttpEngineLimits {
            max_concurrent_downloads: 1,
            max_connections_per_host: 1,
            bandwidth_limit_kbps: None,
        },
        Egress::CatalogFixture(Arc::new(HttpCatalogListFetcher::for_fixture_ports(
            Default::default(),
            &[address.port()],
        ))),
        "catalog-cancel".into(),
        None,
        Some(ScriptedLinks::new(move |_, _| ready(&url))),
    );
    engine.set_checkpoint_cadence(1, Duration::from_hours(1));
    let download_id = DownloadId::new();
    let key = offer_download_link_key(download_id);
    let mut request = job_request("catalog-cancel", vec![media("fixture.avi", &key)]);
    request.download_id = Some(download_id.to_wire());
    request.verify.require_video = false;
    let id = engine.add_linked_job(request).await.unwrap();
    let checkpointed = wait_for(&engine, &id, |job| {
        job.files[0].bytes_done == PREFIX.len() as u64
    })
    .await;
    engine.remove(&id, false).await.unwrap();
    tokio::time::timeout(WAIT_BOUND, server)
        .await
        .unwrap()
        .unwrap();
    assert!(engine.job(&id).await.unwrap().is_none());
    assert_eq!(
        tokio::fs::read(checkpointed.files[0].part_path())
            .await
            .unwrap(),
        PREFIX
    );
    assert!(!checkpointed.files[0].final_path.exists());
}

#[tokio::test]
async fn catalog_disk_resume_checks_the_validator_and_preserves_foreign_partials() {
    use scryer_application::disk::{Disk, Open};

    const AVI: &[u8] = b"RIFF\x10\0\0\0AVI synthetic data";
    const OFFSET: usize = 12;
    let server = MockServer::start().await;
    for path_suffix in ["range", "truncate", "foreign"] {
        let route = format!("/{path_suffix}");
        let response = if path_suffix == "range" {
            ResponseTemplate::new(206)
                .insert_header(
                    "Content-Range",
                    format!("bytes {OFFSET}-{}/{}", AVI.len() - 1, AVI.len()),
                )
                .insert_header("ETag", ETAG)
                .set_body_bytes(&AVI[OFFSET..])
        } else {
            ResponseTemplate::new(200)
                .insert_header("ETag", "\"replacement\"")
                .set_body_bytes(AVI)
        };
        Mock::given(method("GET"))
            .and(path(route.as_str()))
            .and(header("range", format!("bytes={OFFSET}-").as_str()))
            .respond_with(response)
            .with_priority(1)
            .expect(1)
            .mount(&server)
            .await;
        if path_suffix != "range" {
            Mock::given(method("GET"))
                .and(path(route.as_str()))
                .respond_with(ResponseTemplate::new(200).set_body_bytes(AVI))
                .with_priority(2)
                .expect(1)
                .mount(&server)
                .await;
        }

        let dir = tempfile::tempdir().unwrap();
        let download_id = DownloadId::new();
        let key = offer_download_link_key(download_id);
        let mut request = job_request(
            "catalog-resume",
            vec![file(
                HttpFileRole::Media,
                "fixture.avi",
                &key,
                Some(AVI.len() as u64),
            )],
        );
        request.download_id = Some(download_id.to_wire());
        request.verify.require_video = false;
        let mut job = plan_linked_job(
            request,
            dir.path(),
            "catalog-resume".into(),
            chrono::Utc::now(),
        )
        .unwrap();
        job.state = HttpJobState::Downloading;
        let file = &mut job.files[0];
        let part = part_path_for(&file.final_path, 1);
        tokio::fs::create_dir_all(part.parent().unwrap())
            .await
            .unwrap();
        tokio::fs::write(&part, &AVI[..OFFSET]).await.unwrap();
        let opened = Disk::process().open(&part, Open::read()).await.unwrap();
        let (device, inode) = Disk::process()
            .opened_single_link_file_number(&opened)
            .await
            .unwrap();
        drop(opened);
        let neighbor = part.with_extension("other-job.part");
        if path_suffix == "foreign" {
            tokio::fs::rename(&part, &neighbor).await.unwrap();
            tokio::fs::write(&part, b"foreign data").await.unwrap();
        }
        file.partial_path = Some(part.clone());
        file.catalog_partial_identity =
            Some(super::state::CatalogPartialIdentity { device, inode });
        file.bytes_done = OFFSET as u64;
        file.total_bytes = Some(AVI.len() as u64);
        file.validator = Some(RecordedValidator {
            etag: Some(scryer_application::blake3_identity_hex(
                scryer_application::HashDomain::CatalogHttpValidator,
                ETAG,
            )),
            last_modified: None,
        });
        let client_id = "catalog-resume-test";
        HttpStateStore::for_client(dir.path(), client_id)
            .save(&HttpQueueDocument {
                version: 1,
                jobs: vec![job.clone()],
            })
            .await
            .unwrap();
        let url = format!("{}{route}", server.uri());
        let engine = HttpEngine::new_with_link_source(
            client_id.into(),
            dir.path().to_path_buf(),
            HttpEngineLimits {
                max_concurrent_downloads: 1,
                max_connections_per_host: 1,
                bandwidth_limit_kbps: None,
            },
            Egress::CatalogFixture(Arc::new(HttpCatalogListFetcher::for_fixture_ports(
                Default::default(),
                &[server.address().port()],
            ))),
            "catalog-resume-test".into(),
            None,
            Some(ScriptedLinks::new(move |_, _| ready(&url))),
        );
        engine.ensure_started().await.unwrap();
        let done = wait_for(&engine, &job.id, |job| job.state.is_terminal()).await;
        assert_eq!(done.state, HttpJobState::Completed, "{:?}", done.error);
        assert_eq!(
            tokio::fs::read(&done.files[0].final_path).await.unwrap(),
            AVI
        );
        assert_eq!(
            done.files[0].attempt,
            if path_suffix == "range" { 1 } else { 2 }
        );
        if path_suffix == "foreign" {
            assert_eq!(tokio::fs::read(&part).await.unwrap(), b"foreign data");
            assert_eq!(tokio::fs::read(&neighbor).await.unwrap(), &AVI[..OFFSET]);
        } else {
            assert_eq!(done.files[0].partial_path.as_ref(), Some(&part));
        }
    }
}

#[tokio::test]
async fn catalog_redirect_requires_a_resolvable_location() {
    tokio::time::timeout(WAIT_BOUND, async {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/missing-location"))
            .respond_with(ResponseTemplate::new(302))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/invalid-location"))
            .respond_with(ResponseTemplate::new(302).insert_header("Location", "http://["))
            .expect(1)
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let uri = server.uri();
        let missing = DownloadId::new();
        let missing_key = offer_download_link_key(missing);
        let engine = HttpEngine::new_with_link_source(
            "invalid-location-fixture".into(),
            dir.path().to_path_buf(),
            HttpEngineLimits {
                max_concurrent_downloads: 1,
                max_connections_per_host: 1,
                bandwidth_limit_kbps: None,
            },
            Egress::CatalogFixture(Arc::new(HttpCatalogListFetcher::for_fixture_ports(
                Default::default(),
                &[server.address().port()],
            ))),
            "invalid-location-fixture".into(),
            None,
            Some(ScriptedLinks::new(move |request, _| {
                let route = if request.key == missing_key {
                    "/missing-location"
                } else {
                    "/invalid-location"
                };
                ready(&format!("{uri}{route}"))
            })),
        );
        for id in [missing, DownloadId::new()] {
            let key = offer_download_link_key(id);
            let mut request = job_request(&id.as_str(), vec![media("fixture.avi", &key)]);
            request.download_id = Some(id.to_wire());
            let id = engine.add_linked_job(request).await.unwrap();
            let failed = wait_for(&engine, &id, |job| job.state.is_terminal()).await;
            assert_eq!(failed.state, HttpJobState::Failed);
            assert_eq!(
                failed.error_reason.as_deref(),
                Some(scryer_application::catalog_sources::refusal::REDIRECT_INVALID)
            );
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn catalog_transfer_refuses_forbidden_redirect_and_unrecognized_bytes() {
    let server = MockServer::start().await;
    let forbidden = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&forbidden)
        .await;
    Mock::given(method("GET"))
        .and(path("/redirect"))
        .respond_with(ResponseTemplate::new(302).insert_header("Location", forbidden.uri()))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/invalid"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_bytes(b"synthetic non-video body".to_vec())
                .insert_header("Content-Type", "video/mp4"),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/redirect-loop"))
        .respond_with(ResponseTemplate::new(302).insert_header("Location", "/redirect-loop"))
        .expect(scryer_application::catalog_sources::fetch::MAX_REDIRECTS as u64 + 1)
        .mount(&server)
        .await;
    let loop_id = DownloadId::new();
    let loop_key = offer_download_link_key(loop_id);
    let looping = loop_key.clone();
    let redirect = DownloadId::new();
    let invalid = DownloadId::new();
    let redirect_key = offer_download_link_key(redirect);
    let uri = server.uri();
    let first_key = redirect_key.clone();
    let links = ScriptedLinks::new(move |request, _| {
        let path = if request.key == first_key {
            "redirect"
        } else if request.key == looping {
            "redirect-loop"
        } else {
            "invalid"
        };
        ready(&format!("{uri}/{path}"))
    });
    let dir = tempfile::tempdir().unwrap();
    let engine = HttpEngine::new_with_link_source(
        "synthetic-boundary".into(),
        dir.path().to_path_buf(),
        HttpEngineLimits {
            max_concurrent_downloads: 1,
            max_connections_per_host: 1,
            bandwidth_limit_kbps: None,
        },
        Egress::CatalogFixture(Arc::new(HttpCatalogListFetcher::for_fixture_ports(
            Default::default(),
            &[server.address().port()],
        ))),
        "synthetic-boundary".into(),
        None,
        Some(links),
    );
    for (download_id, key, reason) in [
        (
            loop_id,
            loop_key,
            scryer_application::catalog_sources::refusal::REDIRECT_LIMIT_EXCEEDED,
        ),
        (
            redirect,
            redirect_key,
            scryer_application::catalog_sources::refusal::REDIRECT_INVALID,
        ),
        (
            invalid,
            offer_download_link_key(invalid),
            http_release_refusal::UNKNOWN_CONTAINER,
        ),
    ] {
        let mut request = job_request(
            &download_id.as_str(),
            vec![file(HttpFileRole::Media, "fixture.bin", &key, None)],
        );
        request.download_id = Some(download_id.to_wire());
        request.verify.require_video = false;
        let id = engine.add_linked_job(request).await.unwrap();
        let done = wait_for(&engine, &id, |job| job.state.is_terminal()).await;
        assert_eq!(done.state, HttpJobState::Failed);
        assert_eq!(
            done.error_reason.as_deref(),
            Some(reason),
            "{:?}",
            done.error
        );
        assert!(
            !tokio::fs::try_exists(&done.files[0].final_path)
                .await
                .unwrap()
        );
    }
}

struct GatedCatalogAdmission {
    parked_key: String,
    entered: tokio::sync::Semaphore,
    release: tokio::sync::Semaphore,
    url: String,
}

#[async_trait]
impl LinkSource for GatedCatalogAdmission {
    async fn catalog_source_id(&self, key: &str) -> scryer_application::AppResult<Option<String>> {
        let source = if key == self.parked_key {
            "parked"
        } else {
            "independent"
        };
        Ok(Some(source.into()))
    }

    async fn admit(
        &self,
        key: &str,
        _: Option<&str>,
        parked: &std::sync::atomic::AtomicBool,
        _: &super::catalog_links::CatalogRound,
    ) -> Result<
        Option<Arc<super::catalog_links::CatalogTransferPermit>>,
        super::transfer::TransferError,
    > {
        if key == self.parked_key {
            parked.store(true, std::sync::atomic::Ordering::Release);
            self.entered.add_permits(1);
            self.release.acquire().await.unwrap().forget();
        }
        Ok(None)
    }

    async fn resolve(&self, _: &LinkRequest<'_>) -> LinkOutcome {
        ready(&self.url)
    }
}

#[tokio::test]
async fn a_job_waiting_for_catalog_admission_leaves_the_global_slot_free() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/body"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"RIFF\x04\0\0\0AVI ".to_vec()))
        .expect(1)
        .mount(&server)
        .await;
    let catalog_id = DownloadId::new();
    let links = Arc::new(GatedCatalogAdmission {
        parked_key: offer_download_link_key(catalog_id),
        entered: tokio::sync::Semaphore::new(0),
        release: tokio::sync::Semaphore::new(0),
        url: format!("{}/body", server.uri()),
    });
    let dir = tempfile::tempdir().unwrap();
    let engine = HttpEngine::new_with_link_source(
        "synthetic-admission".into(),
        dir.path().to_path_buf(),
        HttpEngineLimits {
            max_concurrent_downloads: 1,
            max_connections_per_host: 1,
            bandwidth_limit_kbps: None,
        },
        Egress::CatalogFixture(Arc::new(HttpCatalogListFetcher::for_fixture_ports(
            Default::default(),
            &[server.address().port()],
        ))),
        "direct".into(),
        None,
        Some(links.clone()),
    );
    let mut catalog = job_request(
        "catalog-waiting",
        vec![media("fixture.avi", &offer_download_link_key(catalog_id))],
    );
    catalog.download_id = Some(catalog_id.to_wire());
    let waiting = engine.add_linked_job(catalog).await.unwrap();
    tokio::time::timeout(WAIT_BOUND, links.entered.acquire())
        .await
        .unwrap()
        .unwrap()
        .forget();

    let other_id = DownloadId::new();
    let mut independent = job_request(
        "independent-source",
        vec![file(
            HttpFileRole::Media,
            "fixture.avi",
            &offer_download_link_key(other_id),
            None,
        )],
    );
    independent.download_id = Some(other_id.to_wire());
    independent.verify.require_video = false;
    let id = engine.add_linked_job(independent).await.unwrap();
    let done = wait_for(&engine, &id, |job| job.state.is_terminal()).await;
    assert_eq!(done.state, HttpJobState::Completed);
    assert_eq!(
        engine.job(&waiting).await.unwrap().unwrap().state,
        HttpJobState::Queued
    );
    engine.remove(&waiting, false).await.unwrap();
}

#[tokio::test]
async fn removing_a_waiting_catalog_download_closes_its_link_and_keeps_its_payload() {
    let links = ScriptedLinks::new(|_, _| panic!("a disabled engine must not fetch"));
    let dir = tempfile::tempdir().unwrap();
    let engine = engine(dir.path(), Arc::clone(&links));
    engine.set_enabled(false);
    let download_id = DownloadId::new();
    let key = offer_download_link_key(download_id);
    let mut request = job_request("fixture-catalog", vec![media("fixture.avi", &key)]);
    request.download_id = Some(download_id.to_wire());
    let id = engine.add_linked_job(request).await.unwrap();
    let job = engine.job(&id).await.unwrap().unwrap();
    let partial = job.files[0].part_path();
    tokio::fs::create_dir_all(partial.parent().unwrap())
        .await
        .unwrap();
    tokio::fs::write(&partial, b"synthetic partial")
        .await
        .unwrap();
    engine.remove(&id, false).await.unwrap();
    assert!(engine.job(&id).await.unwrap().is_none());
    assert_eq!(
        links.finished.lock().unwrap().as_slice(),
        &[(
            key,
            Some(scryer_application::catalog_sources::refusal::SYNC_ABORTED)
        )]
    );
    assert_eq!(
        tokio::fs::read(partial).await.unwrap(),
        b"synthetic partial"
    );
}

#[tokio::test]
async fn a_permanent_refusal_from_the_source_fails_the_job_with_its_reason() {
    let links = ScriptedLinks::new(|_, _| LinkOutcome::Refused {
        reason: http_release_refusal::REMOVED,
        message: "the remote item was removed".into(),
    });
    let dir = tempfile::tempdir().unwrap();
    let engine = engine(dir.path(), Arc::clone(&links));
    let id = engine
        .add_linked_job(job_request(
            "Synthetic.Movie.2001",
            vec![media("Synthetic.Movie.2001.mkv", "item-3/one")],
        ))
        .await
        .unwrap();
    let done = wait_for(&engine, &id, |job| job.state.is_terminal()).await;
    assert_eq!(done.state, HttpJobState::Failed);
    assert_eq!(
        done.error_reason.as_deref(),
        Some(http_release_refusal::REMOVED)
    );
    assert_eq!(done.error.as_deref(), Some("the remote item was removed"));
    assert_eq!(links.calls().len(), 1);
}

// ---------------------------------------------------------------------------
// compatibility

#[tokio::test]
async fn a_single_file_queue_document_from_before_link_keys_still_loads() {
    let dir = tempfile::tempdir().unwrap();
    let output_dir = dir.path().join("Synthetic.Show.S01E01");
    let final_path = output_dir.join("Synthetic.Show.S01E01.mp4");
    let mut resource = serde_json::to_value(linked_resource(
        HttpFileRole::Media,
        Some(BODY.len() as u64),
    ))
    .unwrap();
    resource["url"] = "https://media.invalid/clip.mp4".into();
    let document = serde_json::json!({
        "version": 1,
        "jobs": [{
            "id": "legacy-item",
            "title_id": "title-synthetic",
            "title_name": "Synthetic Show",
            "facet": "series",
            "release_name": "Synthetic.Show.S01E01.WEB",
            "output_basename": "Synthetic.Show.S01E01",
            "output_dir": output_dir,
            "files": [{
                "role": "media",
                "resource": resource,
                "final_path": final_path,
                "attempt": 1,
                "bytes_done": BODY.len(),
                "total_bytes": BODY.len(),
                "complete": true
            }],
            "state": "completed",
            "queued_at": "2026-01-01T00:00:00Z",
            "updated_at": "2026-01-01T00:01:00Z",
            "completed_at": "2026-01-01T00:01:00Z"
        }]
    });
    let store = HttpStateStore::for_client(dir.path(), "synthetic-legacy");
    std::fs::create_dir_all(store.path().parent().unwrap()).unwrap();
    std::fs::write(store.path(), serde_json::to_vec(&document).unwrap()).unwrap();

    let loaded = store.load().await.unwrap();
    let job = &loaded.jobs[0];
    assert_eq!(job.files[0].link_key, None);
    assert!(!job.reports_folder());
    let completed = job_to_completed_download(job).unwrap();
    assert_eq!(completed.client_type, "http");
    assert_eq!(completed.dest_dir, final_path.to_string_lossy());

    // Saved again, it gains no field it did not have.
    store.save(&loaded).await.unwrap();
    let saved = std::fs::read(store.path()).unwrap();
    assert!(!contains(&saved, "link_key"));
}
