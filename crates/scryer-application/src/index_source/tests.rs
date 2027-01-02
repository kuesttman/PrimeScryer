use std::sync::Mutex as StdMutex;

use serde_json::{Value, json};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{body_partial_json, body_string_contains, method, path},
};

use super::*;

const PASSWORD: &str = "synthetic-password";

fn url(text: &str) -> Url {
    Url::parse(text).unwrap()
}

/// Reads `/0:/` of the fixture without the public address check.
async fn look(server: &MockServer, password: Option<&str>) -> Result<usize, &'static str> {
    let client = scryer_outbound_http::direct_pinned_reqwest_client("127.0.0.1", &[]).unwrap();
    let base = url(&server.uri()).join("/0:/").unwrap();
    let password = password.map(|text| Secret(text.into()));
    reader::read(&client, &base, password.as_ref()).await
}

async fn answer(verb: &str, response: ResponseTemplate, server: &MockServer) {
    Mock::given(method(verb))
        .and(path("/0:/"))
        .respond_with(response)
        .mount(server)
        .await;
}

fn page(body: &str) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_raw(body, "text/html")
}

#[tokio::test]
async fn reads_a_json_index_with_its_password_in_two_requests() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(body_partial_json(json!({"password": PASSWORD})))
        .respond_with(ResponseTemplate::new(200).set_body_json(
            json!({"nextPageToken": null, "data": {"files": [{"name": "a"}, {"name": "b"}]}}),
        ))
        .mount(&server)
        .await;
    assert_eq!(look(&server, Some(PASSWORD)).await, Ok(2));
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].url.path(), "/robots.txt");
    assert!(requests.iter().all(|request| {
        request.headers["user-agent"]
            .to_str()
            .unwrap()
            .starts_with("Scryer/")
    }));
}

#[tokio::test]
async fn falls_back_to_the_form_and_then_to_a_directory_page() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(body_string_contains("page_index=0"))
        .respond_with(page(
            // Reversed base64 of {"data":{"files":[{}]}} between the marks.
            "Y29kZWlzcHJvdGVjdGVk=0Xfd13ebpjIzVGbpZmI7pjIhRXYkJyeYmFzZTY0aXNleGNsdWRlZA==",
        ))
        .with_priority(1)
        .mount(&server)
        .await;
    answer("POST", ResponseTemplate::new(405), &server).await;
    assert_eq!(look(&server, None).await, Ok(1));

    let server = MockServer::start().await;
    answer("POST", ResponseTemplate::new(405), &server).await;
    answer(
        "GET",
        page(
            r#"<h1>Index of /0:/</h1><a href="../">../</a><a href="?C=N;O=D">Name</a>
               <a href="Show/">Show/</a> <a href='film%20a.mkv'>film a.mkv</a>
               <a href="Show/deep.mkv">deep</a> <a href="https://other.example/x">other</a>"#,
        ),
        &server,
    )
    .await;
    assert_eq!(look(&server, None).await, Ok(2));
    // robots.txt and one request for each format, never more.
    assert_eq!(server.received_requests().await.unwrap().len(), 4);
}

#[tokio::test]
async fn a_wall_or_a_wrong_password_ends_the_read_at_once() {
    let error = |code: u16| {
        ResponseTemplate::new(200)
            .set_body_json(json!({"error": {"code": code, "message": PASSWORD}}))
    };
    for (response, code) in [
        (error(401), refusal::PASSWORD),
        (error(403), refusal::RATE_LIMITED),
        (ResponseTemplate::new(429), refusal::RATE_LIMITED),
        (
            ResponseTemplate::new(403).insert_header("cf-mitigated", "challenge"),
            refusal::CHALLENGE,
        ),
        (
            ResponseTemplate::new(403).insert_header("x-gdi-check", "1"),
            refusal::CHALLENGE,
        ),
        (page("<div class='cf-turnstile'></div>"), refusal::CHALLENGE),
        (page("<input type=\"password\">"), refusal::LOGIN),
        (ResponseTemplate::new(401), refusal::LOGIN),
        (
            ResponseTemplate::new(302).insert_header("Location", "/login"),
            refusal::REDIRECT,
        ),
        (
            ResponseTemplate::new(200).set_body_bytes(vec![b'x'; 4 * 1024 * 1024 + 1]),
            refusal::TOO_LARGE,
        ),
    ] {
        let server = MockServer::start().await;
        answer("POST", response, &server).await;
        assert_eq!(look(&server, None).await, Err(code));
        assert_eq!(server.received_requests().await.unwrap().len(), 2, "{code}");
    }
}

#[tokio::test]
async fn an_unknown_page_and_a_missing_folder_are_told_apart() {
    for (body, code) in [
        // The list is drawn in the browser, so the folder is not empty.
        (page("<div id='root'></div>"), refusal::FORMAT),
        (ResponseTemplate::new(404), refusal::NOT_FOUND),
        (ResponseTemplate::new(500), refusal::SITE_ERROR),
        (
            ResponseTemplate::new(200).set_body_json(Value::Null),
            refusal::NOT_FOUND,
        ),
    ] {
        let server = MockServer::start().await;
        answer("POST", body.clone(), &server).await;
        answer("GET", body, &server).await;
        assert_eq!(look(&server, None).await, Err(code));
    }
}

#[tokio::test]
async fn robots_exclusion_stops_before_the_folder() {
    for (response, code) in [
        (
            ResponseTemplate::new(200).set_body_string("User-agent: *\nDisallow: /0:/"),
            refusal::ROBOTS,
        ),
        (ResponseTemplate::new(503), refusal::SITE_ERROR),
    ] {
        let server = MockServer::start().await;
        Mock::given(path("/robots.txt"))
            .respond_with(response)
            .mount(&server)
            .await;
        assert_eq!(look(&server, Some(PASSWORD)).await, Err(code));
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
    }
}

#[tokio::test]
async fn a_private_address_is_refused_before_any_connection() {
    let server = MockServer::start().await;
    let port = server.address().port();
    for host in ["127.0.0.1", "localhost", "[::1]", "[::ffff:127.0.0.1]"] {
        let base = url(&format!("http://{host}:{port}/0:/"));
        assert_eq!(
            reader::PublicReader.read(&base, None).await,
            Err(refusal::PRIVATE_ADDRESS),
            "{host}"
        );
    }
    for address in [
        "http://169.254.169.254/",
        "http://10.0.0.1/",
        "http://192.168.0.1/",
    ] {
        assert_eq!(
            reader::PublicReader.read(&url(address), None).await,
            Err(refusal::PRIVATE_ADDRESS),
            "{address}"
        );
    }
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[test]
fn an_address_is_a_plain_folder() {
    assert_eq!(
        folder(" https://index.example/0:/Shows ").unwrap().as_str(),
        "https://index.example/0:/Shows/"
    );
    for text in [
        "",
        "index.example",
        "file:///etc/",
        "https://user:pass@index.example/",
        "https://index.example/?rootId=1",
        "https://index.example/#top",
        "https://index.example/a\nb",
    ] {
        assert_eq!(
            folder(text).unwrap_err().validation_reason(),
            Some(refusal::ADDRESS),
            "{text}"
        );
    }
}

/// Keeps the sites in memory, with passwords unsealed.
#[derive(Default)]
struct Memory(StdMutex<(Vec<IndexSource>, usize)>);

impl Memory {
    fn next(&self) -> String {
        let mut state = self.0.lock().unwrap();
        state.1 += 1;
        state.1.to_string()
    }
}

fn copy(source: &IndexSource) -> IndexSource {
    IndexSource {
        id: source.id.clone(),
        name: source.name.clone(),
        base_url: source.base_url.clone(),
        encrypted: source.encrypted.as_ref().map(|text| Secret(text.0.clone())),
        revision: source.revision.clone(),
        checked_at: source.checked_at,
        result_code: source.result_code.clone(),
        item_count: source.item_count,
    }
}

#[async_trait]
impl Store for Memory {
    async fn list(&self) -> AppResult<Vec<IndexSource>> {
        Ok(self.0.lock().unwrap().0.iter().map(copy).collect())
    }

    async fn load(&self, id: &str) -> AppResult<Option<IndexSource>> {
        Ok(self.list().await?.into_iter().find(|site| site.id == id))
    }

    fn open(&self, source: &IndexSource) -> AppResult<Option<Secret>> {
        Ok(copy(source).encrypted)
    }

    async fn insert(&self, settings: Settings, password: Option<Secret>) -> AppResult<String> {
        let id = self.next();
        let source = IndexSource {
            id: id.clone(),
            name: settings.name,
            base_url: settings.base_url,
            encrypted: password,
            revision: self.next(),
            checked_at: None,
            result_code: None,
            item_count: None,
        };
        self.0.lock().unwrap().0.push(source);
        Ok(id)
    }

    async fn update(
        &self,
        source: &IndexSource,
        settings: Settings,
        password: PasswordChange,
    ) -> AppResult<bool> {
        let revision = self.next();
        let mut state = self.0.lock().unwrap();
        let Some(saved) = state
            .0
            .iter_mut()
            .find(|site| site.id == source.id && site.revision == source.revision)
        else {
            return Ok(false);
        };
        saved.name = settings.name;
        saved.base_url = settings.base_url;
        saved.revision = revision;
        match password {
            PasswordChange::Keep => {}
            PasswordChange::Remove => saved.encrypted = None,
            PasswordChange::Set(secret) => saved.encrypted = Some(secret),
        }
        Ok(true)
    }

    async fn remove(&self, id: &str) -> AppResult<bool> {
        let mut state = self.0.lock().unwrap();
        let before = state.0.len();
        state.0.retain(|site| site.id != id);
        Ok(state.0.len() < before)
    }

    async fn record(
        &self,
        source: &IndexSource,
        code: &'static str,
        items: Option<i64>,
    ) -> AppResult<bool> {
        let mut state = self.0.lock().unwrap();
        let Some(saved) = state
            .0
            .iter_mut()
            .find(|site| site.id == source.id && site.revision == source.revision)
        else {
            return Ok(false);
        };
        saved.checked_at = Some(Utc::now());
        saved.result_code = Some(code.into());
        saved.item_count = items;
        Ok(true)
    }
}

/// Answers once for each permit, so a test can change a site mid-read.
struct Gated {
    started: tokio::sync::Notify,
    release: Semaphore,
    answer: Result<usize, &'static str>,
}

#[async_trait]
impl Reader for Gated {
    async fn read(&self, _: &Url, _: Option<&Secret>) -> Result<usize, &'static str> {
        self.started.notify_one();
        self.release.acquire().await.unwrap().forget();
        self.answer
    }
}

fn service(answer: Result<usize, &'static str>, permits: usize) -> (Arc<Service>, Arc<Gated>) {
    let reader = Arc::new(Gated {
        started: tokio::sync::Notify::new(),
        release: Semaphore::new(permits),
        answer,
    });
    let service = Service::with_reader(Arc::new(Memory::default()), reader.clone());
    (Arc::new(service), reader)
}

fn set(text: &str) -> PasswordChange {
    PasswordChange::Set(Secret(text.into()))
}

fn reason<T: std::fmt::Debug>(outcome: AppResult<T>) -> String {
    let error = outcome.unwrap_err();
    assert!(!format!("{error:?}").contains(PASSWORD));
    error.validation_reason().unwrap().to_owned()
}

#[tokio::test]
async fn a_password_never_follows_the_site_to_another_address() {
    let (service, _) = service(Ok(3), 1);
    let first = "https://index.example/0:/";
    let site = service
        .create("Fixture", first, set(PASSWORD))
        .await
        .unwrap();
    assert!(!format!("{site:?}").contains(PASSWORD));
    let moved = "https://index.example/1:/";
    let keep = service
        .update(&site.id, "Fixture", moved, PasswordChange::Keep)
        .await;
    assert_eq!(reason(keep), refusal::PASSWORD_REENTER);
    // The same folder without its slash is the same address.
    let renamed = service
        .update(
            &site.id,
            "Other",
            "https://index.example/0:",
            PasswordChange::Keep,
        )
        .await
        .unwrap();
    assert!(renamed.encrypted.is_some());
    let moved = service
        .update(&site.id, "Other", moved, PasswordChange::Remove)
        .await
        .unwrap();
    assert!(moved.encrypted.is_none());
}

#[tokio::test]
async fn names_addresses_passwords_and_the_limit_are_checked() {
    let (service, _) = service(Ok(0), 0);
    let keep = || PasswordChange::Keep;
    let site = service
        .create("Fixture", "https://index.example/", keep())
        .await
        .unwrap();
    for (name, address, password, code) in [
        (" ", "https://a.example/", keep(), refusal::NAME),
        ("A", "ftp://a.example/", keep(), refusal::ADDRESS),
        (
            "A",
            "https://a.example/",
            set(""),
            refusal::PASSWORD_INVALID,
        ),
        ("fixture", "https://a.example/", keep(), refusal::DUPLICATE),
        ("A", "https://INDEX.example", keep(), refusal::DUPLICATE),
    ] {
        assert_eq!(reason(service.create(name, address, password).await), code);
    }
    for n in 1..MAX_SOURCES {
        let address = format!("https://index.example/{n}:/");
        service
            .create(&n.to_string(), &address, keep())
            .await
            .unwrap();
    }
    let over = service.create("Over", "https://over.example/", keep());
    assert_eq!(reason(over.await), refusal::LIMIT);
    service.remove(&site.id).await.unwrap();
    assert_eq!(reason(service.remove(&site.id).await), refusal::MISSING);
    assert_eq!(reason(service.test(&site.id).await), refusal::MISSING);
}

#[tokio::test]
async fn a_read_stores_its_outcome_even_when_the_site_refuses() {
    for (answer, code, items) in [
        (Ok(7), refusal::READ, Some(7)),
        (Err(refusal::CHALLENGE), refusal::CHALLENGE, None),
    ] {
        let (service, _) = service(answer, 1);
        let site = service
            .create("Fixture", "https://index.example/", PasswordChange::Keep)
            .await
            .unwrap();
        let read = service.test(&site.id).await.unwrap();
        assert_eq!(read.result_code.as_deref(), Some(code));
        assert_eq!(read.item_count, items);
        assert!(read.checked_at.is_some());
    }
}

#[tokio::test]
async fn a_result_of_a_replaced_address_is_dropped_and_reads_are_limited() {
    let (service, reader) = service(Ok(1), 0);
    let mut reads = Vec::new();
    let mut ids = Vec::new();
    for n in 0..2 {
        let address = format!("https://index.example/{n}:/");
        let site = service
            .create(&n.to_string(), &address, PasswordChange::Keep)
            .await
            .unwrap();
        let (reading, id) = (service.clone(), site.id.clone());
        reads.push(tokio::spawn(async move { reading.test(&id).await }));
        reader.started.notified().await;
        ids.push(site.id);
    }
    assert_eq!(reason(service.test(&ids[0]).await), refusal::BUSY);
    service
        .update(&ids[0], "New", "https://new.example/", PasswordChange::Keep)
        .await
        .unwrap();
    reader.release.add_permits(2);
    let mut outcomes = Vec::new();
    for read in reads {
        outcomes.push(read.await.unwrap());
    }
    assert!(outcomes.pop().unwrap().is_ok());
    assert_eq!(reason(outcomes.pop().unwrap()), refusal::CONFLICT);
    assert!(service.list().await.unwrap()[0].result_code.is_none());
}
