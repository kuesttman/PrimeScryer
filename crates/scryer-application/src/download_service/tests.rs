use super::*;
use serde_json::json;
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{header, method, path, query_param},
};

const TOKEN: &str = "synthetic-token";

async fn read(server: &MockServer, key: &str) -> Result<Reply, Failure> {
    let client = http::client().unwrap();
    http::fetch(
        &client,
        &server.uri(),
        &Secret(key.into()),
        &Request::Logs {
            after: Some("a&b".into()),
            level: "warning".into(),
            limit: 10,
        },
    )
    .await
}

#[tokio::test]
async fn bearer_cursor_level_and_empty_page_are_preserved() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/logs"))
        .and(header("authorization", "Bearer synthetic-token"))
        .and(query_param("after", "a&b"))
        .and(query_param("level", "warning"))
        .and(query_param("limit", "10"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"items":[],"next":"advance"})),
        )
        .mount(&server)
        .await;
    Mock::given(header("authorization", "Bearer wrong"))
        .respond_with(
            ResponseTemplate::new(401)
                .set_body_json(json!({"code":"AUTH_REQUIRED","message":TOKEN})),
        )
        .mount(&server)
        .await;
    let Ok(Reply::Logs(page)) = read(&server, TOKEN).await else {
        panic!("missing page")
    };
    assert_eq!(page.next, "advance");
    let error = read(&server, "wrong").await.err().unwrap();
    assert_eq!(error.code(), "AUTH_REQUIRED");
    assert!(!format!("{error:?}").contains(TOKEN));
    assert!(!format!("{:?}", Secret(TOKEN.into())).contains(TOKEN));
}

#[tokio::test]
async fn rejects_redirect_overflow_invalid_and_echoed_secrets() {
    for (response, reason) in [
        (
            ResponseTemplate::new(302).insert_header("Location", "/elsewhere"),
            refusal::REDIRECT,
        ),
        (
            ResponseTemplate::new(200).set_body_bytes(vec![b'x'; 4 * 1024 * 1024 + 1]),
            refusal::TOO_LARGE,
        ),
        (
            ResponseTemplate::new(200).set_body_json(json!({"items":[]})),
            refusal::CONTRACT,
        ),
        (
            ResponseTemplate::new(200)
                .set_body_string(r#"{"items":[],"next":"synthetic-\u0074oken"}"#),
            refusal::CONTRACT,
        ),
        (
            ResponseTemplate::new(500).set_body_json(json!({"code":"not a code","message":TOKEN})),
            refusal::CONTRACT,
        ),
    ] {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(response)
            .expect(1)
            .mount(&server)
            .await;
        assert_eq!(read(&server, TOKEN).await.err().unwrap().code(), reason);
    }
}

#[tokio::test(start_paused = true)]
async fn a_stalled_response_times_out() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_delay(std::time::Duration::from_secs(60)))
        .mount(&server)
        .await;
    assert_eq!(
        read(&server, TOKEN).await.err().unwrap().code(),
        refusal::TIMEOUT
    );
}

#[test]
fn future_stages_work_but_missing_nullable_fields_do_not() {
    let mut body = json!({"in_progress":[{"path":"fixture","stage":"new_stage","bytes_done":1,
        "bytes_total":null,"bytes_per_second":null}], "queue":{"items":[],"total":0,"next":null}});
    assert!(serde_json::from_value::<Downloads>(body.clone()).is_ok());
    body["queue"].as_object_mut().unwrap().remove("next");
    assert!(serde_json::from_value::<Downloads>(body).is_err());
}

#[test]
fn base_accepts_http_but_not_credentials_query_or_fragments() {
    assert_eq!(
        base("http://service.example/api/v1/").unwrap(),
        "http://service.example/api/v1"
    );
    for url in [
        "file:///path",
        "http://u@service.example",
        "https://service.example/?key=x",
        "https://service.example/#fragment",
    ] {
        assert!(base(url).is_err());
    }
}

struct ProbeStore {
    url: std::sync::Mutex<String>,
    records: std::sync::Mutex<Vec<String>>,
    vault_down: std::sync::atomic::AtomicBool,
}

impl ProbeStore {
    fn new(server: &MockServer) -> Arc<Self> {
        Arc::new(Self {
            url: server.uri().into(),
            records: Default::default(),
            vault_down: Default::default(),
        })
    }
}

#[async_trait]
impl Store for ProbeStore {
    async fn load(&self) -> AppResult<Option<Connection>> {
        let url = self.url.lock().unwrap().clone();
        Ok(Some(Connection {
            settings: Settings {
                name: "Fixture".into(),
                base_url: url.clone(),
                enabled: true,
            },
            encrypted: Some(Secret("sealed".into())),
            revision: url,
            checked_at: None,
            result_code: self.records.lock().unwrap().last().cloned(),
        }))
    }

    fn open(&self, _: &Connection) -> AppResult<Secret> {
        if self.vault_down.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(refusal::refused(refusal::VAULT));
        }
        Ok(Secret(TOKEN.into()))
    }

    async fn record(&self, _: &str, code: &str) -> AppResult<()> {
        self.records.lock().unwrap().push(code.into());
        Ok(())
    }

    async fn save(&self, _: Settings, _: Option<Secret>, _: Option<&str>) -> AppResult<()> {
        panic!("unexpected save")
    }

    async fn remove(&self) -> AppResult<()> {
        panic!("unexpected removal")
    }
}

fn health_response() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "state":"attention", "checked_at":"2026-12-30T12:00:00Z",
        "checks":{
            "service":{"state":"attention","code":"SERVICE_PENDING","batch":"pending","failed_titles":2},
            "session":{"state":"ok","code":"SESSION_OK"},
            "drive":{"state":"ok","code":"DRIVE_OK","failed_titles":0,"last_upload_at":null},
            "disk":{"state":"ok","code":"DISK_OK","free_bytes":9999999999_i64,"limit_bytes":1},
            "inventory":{"state":"future","code":"INVENTORY_NEW","files":null}
        }
    }))
}

#[tokio::test]
async fn concurrent_reads_share_one_call_and_only_a_changed_test_result_writes() {
    let server = MockServer::start().await;
    Mock::given(path("/health"))
        .respond_with(health_response())
        .expect(3)
        .mount(&server)
        .await;
    let store = ProbeStore::new(&server);
    let service = Service::new(store.clone());
    // Both futures run on this task and join before its first network wake.
    let (a, b) = tokio::join!(service.health(), service.health());
    assert_eq!(a.unwrap().checks.service.failed_titles, 2);
    assert_eq!(b.unwrap().checks.inventory.code, "INVENTORY_NEW");
    assert!(store.records.lock().unwrap().is_empty());
    assert_eq!(service.test().await.unwrap(), "SERVICE_PENDING");
    assert_eq!(service.test().await.unwrap(), "SERVICE_PENDING");
    assert_eq!(store.records.lock().unwrap().len(), 1);
    let _slots = service.slots.try_acquire_many(4).unwrap();
    let failure = service.health().await.err().unwrap();
    assert_eq!(failure.validation_reason(), Some(refusal::BUSY));
    let failure = service.test().await.unwrap_err();
    assert_eq!(failure.validation_reason(), Some(refusal::BUSY));
    assert_eq!(*store.records.lock().unwrap(), ["SERVICE_PENDING"]);
}

#[tokio::test]
async fn an_unavailable_vault_is_not_recorded_as_a_connection_result() {
    let server = MockServer::start().await;
    Mock::given(path("/health"))
        .respond_with(health_response())
        .expect(0)
        .mount(&server)
        .await;
    let store = ProbeStore::new(&server);
    store
        .vault_down
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let failure = Service::new(store.clone()).test().await.unwrap_err();
    assert_eq!(failure.validation_reason(), Some(refusal::VAULT));
    assert!(store.records.lock().unwrap().is_empty());
}

#[tokio::test]
async fn cancelling_the_initializer_lets_the_waiter_finish_and_releases_slots() {
    let server = MockServer::start().await;
    Mock::given(path("/health"))
        .respond_with(health_response())
        .mount(&server)
        .await;
    let service = Service::new(ProbeStore::new(&server));
    let mut first = Box::pin(service.health());
    let mut waiter = Box::pin(service.health());
    // Poll both on this task before allowing the initializer to finish I/O.
    assert!(futures_util::poll!(first.as_mut()).is_pending());
    assert!(futures_util::poll!(waiter.as_mut()).is_pending());
    assert_eq!(service.slots.available_permits(), 3);
    drop(first);
    assert_eq!(service.slots.available_permits(), 4);
    let health = tokio::time::timeout(std::time::Duration::from_secs(30), waiter)
        .await
        .expect("waiter blocked after cancellation")
        .unwrap();
    assert_eq!(health.checks.service.code, "SERVICE_PENDING");
    assert_eq!(service.slots.available_permits(), 4);
}

#[tokio::test]
async fn replacement_does_not_join_an_old_read_or_record_its_test_result() {
    let old = MockServer::start().await;
    let new = MockServer::start().await;
    Mock::given(path("/health"))
        .respond_with(ResponseTemplate::new(503).set_body_json(json!({
            "code":"STATE_UNAVAILABLE", "message":"fixture"
        })))
        .expect(1)
        .mount(&old)
        .await;
    Mock::given(path("/health"))
        .respond_with(health_response())
        .expect(1)
        .mount(&new)
        .await;
    let store = ProbeStore::new(&old);
    let service = Service::new(store.clone());
    let mut pending = Box::pin(service.test());
    assert!(futures_util::poll!(pending.as_mut()).is_pending());
    assert_eq!(service.slots.available_permits(), 3);
    *store.url.lock().unwrap() = new.uri();
    let (current, stale) = tokio::time::timeout(std::time::Duration::from_secs(30), async {
        tokio::join!(biased; service.health(), pending)
    })
    .await
    .expect("connection change blocked a read");
    assert_eq!(current.unwrap().checks.service.code, "SERVICE_PENDING");
    assert_eq!(
        stale.unwrap_err().validation_reason(),
        Some(refusal::CONFLICT)
    );
    assert!(store.records.lock().unwrap().is_empty());
}

#[tokio::test]
async fn first_pages_omit_after_from_both_request_urls() {
    let server = MockServer::start().await;
    for (endpoint, body) in [
        ("/logs", json!({"items":[], "next":"advance"})),
        (
            "/downloads",
            json!({"in_progress":[], "queue":{"items":[], "total":0, "next":null}}),
        ),
    ] {
        Mock::given(method("GET"))
            .and(path(endpoint))
            .and(query_param("limit", "100"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .expect(1)
            .mount(&server)
            .await;
    }
    let service = Service::new(ProbeStore::new(&server));
    service.logs(None, "info".into(), 100).await.unwrap();
    service.downloads(None, 100).await.unwrap();
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 2);
    for request in requests {
        assert!(!request.url.query_pairs().any(|(key, _)| key == "after"));
    }
}

#[test]
fn rejects_invalid_paging_inputs_before_network_access() {
    for request in [
        Request::Downloads {
            after: None,
            limit: 501,
        },
        Request::Downloads {
            after: None,
            limit: 0,
        },
        Request::Logs {
            after: None,
            level: "debug".into(),
            limit: 100,
        },
        Request::Logs {
            after: Some("x".repeat(4097)),
            level: "info".into(),
            limit: 1,
        },
    ] {
        assert_eq!(
            request.validate().unwrap_err().validation_reason(),
            Some(refusal::PARAMETERS)
        );
    }
}
