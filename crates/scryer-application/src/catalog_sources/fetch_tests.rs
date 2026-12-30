//! The list fetcher against local fixture servers.
//!
//! Production destinations go through the public-only policy, which refuses
//! every loopback address. The fixtures here listen on 127.0.0.1, so the
//! tests use `for_fixture_ports`, whose policy lets through exactly the
//! fixture's own ports on 127.0.0.1 and judges every other address with the
//! production policy. The client is always the production one: pinned to the
//! checked addresses and connecting directly. Name resolution is replaced
//! only where a test needs a host name to resolve to a chosen address.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

use super::*;

/// Failure bound of every wait on the real clock. A correct run never
/// comes near it.
const BOUND: Duration = Duration::from_secs(60);

fn fetcher_for(ports: &[u16], limits: FetchLimits) -> HttpCatalogListFetcher {
    HttpCatalogListFetcher::for_fixture_ports(limits, ports)
}

/// Resolves the listed names to fixed addresses; any other name does not
/// resolve, and `PENDING` never answers.
struct FixedResolver(HashMap<&'static str, Vec<SocketAddr>>);

const PENDING: &str = "pending.example.invalid";

#[async_trait]
impl HostResolver for FixedResolver {
    async fn resolve(&self, host: &str, _port: u16) -> std::io::Result<Vec<SocketAddr>> {
        if host == PENDING {
            std::future::pending::<()>().await;
        }
        self.0
            .get(host)
            .cloned()
            .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::NotFound))
    }
}

/// A fetcher whose names resolve through `names`, under the fixture policy
/// for `ports` (none: the production policy alone).
fn fetcher_resolving(
    ports: &[u16],
    names: &[(&'static str, &[&str])],
    limits: FetchLimits,
) -> HttpCatalogListFetcher {
    let names = names
        .iter()
        .map(|(name, addresses)| {
            let addresses = addresses
                .iter()
                .map(|address| address.parse::<SocketAddr>().expect("a fixture address"))
                .collect();
            (*name, addresses)
        })
        .collect();
    HttpCatalogListFetcher::with_parts(
        limits,
        Arc::new(FixedResolver(names)),
        Arc::new(FixturePorts(ports.to_vec())),
    )
}

fn port_of(server: &MockServer) -> u16 {
    server.address().port()
}

fn url(raw: &str) -> SourceUrl {
    SourceUrl::parse(raw).expect("a fixture URL")
}

/// Headers a fetch never sends, on any hop.
const FORBIDDEN_HEADERS: [&str; 5] = [
    "cookie",
    "authorization",
    "proxy-authorization",
    "if-none-match",
    "if-modified-since",
];

fn assert_bare(requests: &[Request]) {
    assert!(!requests.is_empty());
    for request in requests {
        for header in FORBIDDEN_HEADERS {
            assert!(
                !request.headers.contains_key(header),
                "{header} on {}",
                request.url.path()
            );
        }
    }
}

/// The reason of a refused open.
async fn open_refusal(fetcher: &HttpCatalogListFetcher, target: &str) -> CatalogRefusal {
    match tokio::time::timeout(BOUND, fetcher.open(&url(target))).await {
        Err(_) => panic!("the fetch did not settle"),
        Ok(Ok(_)) => panic!("the fetch was expected to be refused"),
        Ok(Err(refusal)) => refusal,
    }
}

/// An open that succeeds.
async fn opened(fetcher: &HttpCatalogListFetcher, target: &str) -> Box<dyn CatalogListBody> {
    tokio::time::timeout(BOUND, fetcher.open(&url(target)))
        .await
        .expect("the fetch settles")
        .unwrap_or_else(|refusal| panic!("the fetch was refused: {}", refusal.reason()))
}

/// Reads a body to the end, or to its first refusal.
async fn drain(mut body: Box<dyn CatalogListBody>) -> Result<Vec<u8>, CatalogRefusal> {
    let mut all = Vec::new();
    loop {
        let chunk = tokio::time::timeout(BOUND, body.next_chunk())
            .await
            .expect("the read settles")?;
        match chunk {
            Some(chunk) => all.extend_from_slice(&chunk),
            None => return Ok(all),
        }
    }
}

const LIST: &str =
    "#EXTM3U\n#EXTINF:-1,Fixture Film (2001)\nhttp://example.invalid/movie/a/b/1.mkv\n";

#[tokio::test]
async fn a_connection_uses_the_checked_dns_answer_without_resolving_again() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct ChangingResolver {
        fixture: SocketAddr,
        calls: AtomicUsize,
    }

    #[async_trait]
    impl HostResolver for ChangingResolver {
        async fn resolve(&self, _: &str, port: u16) -> std::io::Result<Vec<SocketAddr>> {
            assert_eq!(port, self.fixture.port());
            let address = if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
                self.fixture
            } else {
                SocketAddr::from(([127, 0, 0, 2], port))
            };
            Ok(vec![address])
        }
    }

    struct OnlyFixture(SocketAddr);

    impl AddressPolicy for OnlyFixture {
        fn allows(&self, address: SocketAddr) -> bool {
            address == self.0 || PublicAddresses.allows(address)
        }
    }

    let server = MockServer::start().await;
    let fixture = *server.address();
    Mock::given(method("GET"))
        .and(path("/list.m3u"))
        .respond_with(ResponseTemplate::new(200).set_body_string(LIST))
        .expect(1)
        .mount(&server)
        .await;
    let resolver = Arc::new(ChangingResolver {
        fixture,
        calls: AtomicUsize::new(0),
    });
    let fetcher = HttpCatalogListFetcher::with_parts(
        FetchLimits::default(),
        resolver.clone(),
        Arc::new(OnlyFixture(fixture)),
    );
    let target = format!("http://pinned.example.invalid:{}/list.m3u", fixture.port());
    let result = drain(opened(&fetcher, &target).await).await.expect("body");
    assert_eq!(result, LIST.as_bytes());
    assert_eq!(resolver.calls.load(Ordering::SeqCst), 1);

    // A new fetch checks the current answer instead of reusing the first.
    assert_eq!(
        open_refusal(&fetcher, &target).await.reason(),
        refusal::DESTINATION_PRIVATE
    );
    assert_eq!(resolver.calls.load(Ordering::SeqCst), 2);
}

/// Literal destinations that are not globally routable unicast.
const NOT_PUBLIC: &[&str] = &[
    "http://127.0.0.1:9/list.m3u",
    "http://0.0.0.1/list.m3u",
    "http://10.0.0.1/list.m3u",
    "http://172.16.0.1/list.m3u",
    "http://192.168.1.1/list.m3u",
    "http://169.254.169.254/list.m3u",
    "http://100.64.0.1/list.m3u",
    "http://100.100.100.200/list.m3u",
    "http://100.127.255.254/list.m3u",
    "http://192.0.0.170/list.m3u",
    "http://192.0.2.1/list.m3u",
    "http://198.18.0.1/list.m3u",
    "http://198.19.255.254/list.m3u",
    "http://224.0.0.1/list.m3u",
    "http://240.0.0.1/list.m3u",
    "http://255.255.255.255/list.m3u",
    "http://[::1]/list.m3u",
    "http://[::]/list.m3u",
    "http://[::ffff:127.0.0.1]:9/",
    "http://[::ffff:a9fe:a9fe]/list.m3u",
    "http://[::ffff:10.0.0.1]/list.m3u",
    "http://[::ffff:100.100.100.200]/list.m3u",
    "http://[::127.0.0.1]/list.m3u",
    "http://[64:ff9b::7f00:1]/list.m3u",
    "http://[fc00::1]/list.m3u",
    "http://[fd00:ec2::254]/list.m3u",
    "http://[fe80::1]/list.m3u",
    "http://[ff02::1]/list.m3u",
    "http://[2001::1]/list.m3u",
    "http://[2001:db8::1]/list.m3u",
    "http://[2002:7f00:1::1]/list.m3u",
    "http://[3fff::1]/list.m3u",
];

#[tokio::test]
async fn the_public_guard_refuses_every_destination_that_is_not_public() {
    let fetcher = HttpCatalogListFetcher::new();
    for target in NOT_PUBLIC {
        assert_eq!(
            open_refusal(&fetcher, target).await.reason(),
            refusal::DESTINATION_PRIVATE,
            "{target}"
        );
    }
}

#[test]
fn only_globally_routable_unicast_is_public() {
    for public in [
        "1.1.1.1",
        "8.8.8.8",
        "100.63.255.255",
        "100.128.0.1",
        "198.17.255.255",
        "198.20.0.1",
        "223.255.255.254",
        "::ffff:8.8.8.8",
        "64:ff9b::808:808",
        "2606:4700:4700::1111",
        "2001:200::1",
        "2a00:1450::1",
    ] {
        let ip = public.parse::<IpAddr>().expect("an address");
        assert!(PublicAddresses.allows(SocketAddr::new(ip, 80)), "{public}");
    }
    for private in [
        "100.100.100.200",
        "::ffff:127.0.0.1",
        "::ffff:169.254.169.254",
        "::ffff:100.64.0.1",
        "192.0.0.9",
        "198.18.0.1",
        "240.0.0.1",
        "2001:1ff::1",
        "3fff:fff::1",
    ] {
        let ip = private.parse::<IpAddr>().expect("an address");
        assert!(
            !PublicAddresses.allows(SocketAddr::new(ip, 80)),
            "{private}"
        );
    }
}

#[tokio::test]
async fn a_mapped_loopback_address_is_refused_even_on_a_live_fixture_port() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_string(LIST))
        .mount(&server)
        .await;
    let port = port_of(&server);
    let fetcher = fetcher_for(&[port], FetchLimits::default());
    for target in [
        format!("http://[::ffff:127.0.0.1]:{port}/list.m3u"),
        format!("http://[::ffff:7f00:1]:{port}/list.m3u"),
    ] {
        assert_eq!(
            open_refusal(&fetcher, &target).await.reason(),
            refusal::DESTINATION_PRIVATE,
            "{target}"
        );
    }
    assert!(
        server
            .received_requests()
            .await
            .expect("captured")
            .is_empty()
    );
}

#[tokio::test]
async fn a_name_that_resolves_to_a_forbidden_address_is_refused() {
    let fetcher = fetcher_resolving(
        &[],
        &[
            ("mapped.example.invalid", &["[::ffff:127.0.0.1]:80"]),
            ("metadata.example.invalid", &["[::ffff:a9fe:a9fe]:80"]),
            ("cgnat.example.invalid", &["100.100.100.200:80"]),
            ("mixed.example.invalid", &["8.8.8.8:80", "100.64.0.1:80"]),
            ("empty.example.invalid", &[]),
        ],
        FetchLimits::default(),
    );
    for name in [
        "mapped.example.invalid",
        "metadata.example.invalid",
        "cgnat.example.invalid",
        "mixed.example.invalid",
    ] {
        assert_eq!(
            open_refusal(&fetcher, &format!("http://{name}/list.m3u"))
                .await
                .reason(),
            refusal::DESTINATION_PRIVATE,
            "{name}"
        );
    }
    for name in ["empty.example.invalid", "unknown.example.invalid"] {
        assert_eq!(
            open_refusal(&fetcher, &format!("http://{name}/list.m3u"))
                .await
                .reason(),
            refusal::DESTINATION_UNRESOLVED,
            "{name}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn resolution_counts_against_the_deadline() {
    // The resolver never answers and nothing else runs, so the paused clock
    // advances straight to the deadline.
    let fetcher = fetcher_resolving(&[], &[], timeout_limits());
    let refusal = open_refusal(&fetcher, &format!("http://{PENDING}/list.m3u")).await;
    assert_eq!(refusal.reason(), refusal::FETCH_TIMEOUT);
}

const PROXY_VARIABLES: [&str; 6] = [
    "HTTP_PROXY",
    "http_proxy",
    "HTTPS_PROXY",
    "https_proxy",
    "ALL_PROXY",
    "all_proxy",
];

/// Set only in the child process of the proxy test.
const PROXY_CHILD_MARKER: &str = "SCRYER_CATALOG_FETCH_PROXY_CHILD";
/// The name the child fetches through, pinned to the fixture.
const PINNED_NAME: &str = "list.example.invalid";

/// A "proxy" that records the request line of every connection and closes
/// it: a request routed through it fails, and the line tells which.
async fn recording_proxy() -> (u16, Arc<std::sync::Mutex<Vec<String>>>) {
    let proxy = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = proxy.local_addr().expect("address").port();
    let lines = Arc::new(std::sync::Mutex::new(Vec::new()));
    let recorded = Arc::clone(&lines);
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = proxy.accept().await {
            let mut head = Vec::new();
            let mut byte = [0u8; 1];
            while head.len() < 4_096 && !head.ends_with(b"\r\n") {
                match stream.read(&mut byte).await {
                    Ok(1) => head.push(byte[0]),
                    _ => break,
                }
            }
            recorded
                .lock()
                .expect("lock")
                .push(String::from_utf8_lossy(&head).trim_end().to_owned());
            drop(stream);
        }
    });
    (port, lines)
}

/// Reads a child's pipe to its end on its own task.
fn read_all<R>(mut pipe: R) -> tokio::task::JoinHandle<Vec<u8>>
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let mut bytes = Vec::new();
        let _ = pipe.read_to_end(&mut bytes).await;
        bytes
    })
}

/// The bytes of a pipe reader, bounded.
async fn bounded_join(reader: tokio::task::JoinHandle<Vec<u8>>) -> Vec<u8> {
    tokio::time::timeout(BOUND, reader)
        .await
        .expect("the child's output ends in time")
        .expect("joined")
}

#[tokio::test]
async fn a_proxy_in_the_environment_is_never_used() {
    // The child process has the proxy variables from its creation, so this
    // process never changes its own environment.
    let (proxy_port, lines) = recording_proxy().await;
    let proxy = format!("http://synthuser:synthpass@127.0.0.1:{proxy_port}");
    let test_name = format!(
        "{}::proxy_child_fetches_through_a_pinned_name",
        module_path!()
            .split_once("::")
            .map_or(module_path!(), |(_, rest)| rest)
    );
    let mut command = tokio::process::Command::new(std::env::current_exe().expect("test binary"));
    command
        .args([test_name.as_str(), "--exact", "--ignored", "--nocapture"])
        .env(PROXY_CHILD_MARKER, "1")
        .env_remove("NO_PROXY")
        .env_remove("no_proxy")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    for name in PROXY_VARIABLES {
        command.env(name, &proxy);
    }
    let mut child = command.spawn().expect("the child starts");
    let stdout = read_all(child.stdout.take().expect("piped stdout"));
    let stderr = read_all(child.stderr.take().expect("piped stderr"));
    let status = match tokio::time::timeout(BOUND, child.wait()).await {
        Ok(status) => status.expect("the child is waited on"),
        Err(_) => {
            // Kill and reap the child before failing, so nothing outlives
            // the test.
            child.kill().await.expect("the child is killed and reaped");
            panic!("the child did not end in time");
        }
    };
    let stdout = String::from_utf8_lossy(&bounded_join(stdout).await).into_owned();
    let stderr = String::from_utf8_lossy(&bounded_join(stderr).await).into_owned();
    assert!(status.success(), "child failed:\n{stdout}\n{stderr}");
    assert!(stdout.contains("1 passed"), "the child test ran: {stdout}");

    // The proxy saw the control request of an ordinary client, so the
    // variables were live, and nothing of the fetcher.
    let lines = lines.lock().expect("lock").clone();
    assert!(!lines.is_empty(), "the control request reached the proxy");
    assert!(
        lines
            .iter()
            .all(|line| line.contains(&format!("{PINNED_NAME}:")) && line.contains("/control")),
        "only the control request reached the proxy: {lines:?}"
    );
}

/// Runs only as the child of `a_proxy_in_the_environment_is_never_used`,
/// with the proxy variables in its environment from the start.
#[tokio::test]
#[ignore = "run in its own process by a_proxy_in_the_environment_is_never_used"]
async fn proxy_child_fetches_through_a_pinned_name() {
    if std::env::var_os(PROXY_CHILD_MARKER).is_none() {
        return;
    }
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/first"))
        .respond_with(ResponseTemplate::new(302).insert_header("location", "/list.m3u"))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/list.m3u"))
        .respond_with(ResponseTemplate::new(200).set_body_string(LIST))
        .mount(&server)
        .await;
    let port = port_of(&server);
    let fixture = format!("127.0.0.1:{port}");
    let fetcher = fetcher_resolving(
        &[port],
        &[(PINNED_NAME, &[fixture.as_str()])],
        FetchLimits::default(),
    );

    // The name resolves nowhere but through the pin, so reading the list
    // proves the pin took the fetch to the fixture, directly.
    let body = opened(&fetcher, &format!("http://{PINNED_NAME}:{port}/first")).await;
    assert_eq!(drain(body).await.expect("the body reads"), LIST.as_bytes());
    let requests = server.received_requests().await.expect("captured");
    assert_eq!(requests.len(), 2);
    assert_bare(&requests);
    for request in &requests {
        assert_eq!(
            request
                .headers
                .get("host")
                .and_then(|value| value.to_str().ok()),
            Some(format!("{PINNED_NAME}:{port}").as_str()),
            "the request went to the fixture under the pinned name"
        );
    }

    // Control: an ordinary client honours the variables and goes to the
    // proxy, which closes the connection.
    let control = tokio::time::timeout(
        BOUND,
        scryer_outbound_http::generic_reqwest_client()
            .get(format!("http://{PINNED_NAME}:{port}/control"))
            .send(),
    )
    .await
    .expect("the control request ends in time");
    assert!(control.is_err(), "the proxy closes every connection");
}

#[tokio::test]
async fn a_list_is_read_whole_with_a_bare_get() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/list.m3u"))
        .respond_with(ResponseTemplate::new(200).set_body_string(LIST))
        .expect(1)
        .mount(&server)
        .await;
    let fetcher = fetcher_for(&[port_of(&server)], FetchLimits::default());

    let body = opened(&fetcher, &format!("{}/list.m3u", server.uri())).await;
    assert_eq!(drain(body).await.expect("the body reads"), LIST.as_bytes());

    let requests = server.received_requests().await.expect("captured");
    assert_eq!(requests.len(), 1);
    assert_bare(&requests);
}

#[tokio::test]
async fn redirects_are_followed_without_carrying_cookies() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/first"))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("location", "/second")
                .insert_header("set-cookie", "session=fixture-session-value"),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/second"))
        .respond_with(ResponseTemplate::new(200).set_body_string(LIST))
        .mount(&server)
        .await;
    let fetcher = fetcher_for(&[port_of(&server)], FetchLimits::default());

    let body = opened(&fetcher, &format!("{}/first", server.uri())).await;
    assert_eq!(drain(body).await.expect("the body reads"), LIST.as_bytes());

    let requests = server.received_requests().await.expect("captured");
    assert_eq!(requests.len(), 2);
    assert_bare(&requests);
}

#[tokio::test]
async fn no_hop_carries_a_forbidden_header_across_servers() {
    // The first server redirects to a second one and back through it, with
    // a cookie and credentials offered on the way.
    let first = MockServer::start().await;
    let second = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/start"))
        .respond_with(
            ResponseTemplate::new(301)
                .insert_header("location", format!("{}/middle", second.uri()).as_str())
                .insert_header("set-cookie", "session=fixture-session-value")
                .insert_header("www-authenticate", "Basic realm=\"fixture\""),
        )
        .mount(&first)
        .await;
    Mock::given(method("GET"))
        .and(path("/middle"))
        .respond_with(
            ResponseTemplate::new(307)
                .insert_header("location", format!("{}/end", first.uri()).as_str())
                .insert_header("set-cookie", "other=fixture-cookie-value"),
        )
        .mount(&second)
        .await;
    Mock::given(method("GET"))
        .and(path("/end"))
        .respond_with(ResponseTemplate::new(200).set_body_string(LIST))
        .mount(&first)
        .await;
    let fetcher = fetcher_for(&[port_of(&first), port_of(&second)], FetchLimits::default());

    let body = opened(&fetcher, &format!("{}/start", first.uri())).await;
    assert_eq!(drain(body).await.expect("the body reads"), LIST.as_bytes());

    let mut requests = first.received_requests().await.expect("captured");
    requests.extend(second.received_requests().await.expect("captured"));
    assert_eq!(requests.len(), 3);
    assert_bare(&requests);
}

#[tokio::test]
async fn a_redirect_to_a_destination_the_source_may_not_use_is_refused_at_the_hop() {
    let server = MockServer::start().await;
    let port = port_of(&server);
    // Another loopback port: a destination the fixture policy does not allow.
    let other = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let other_port = other.local_addr().expect("address").port();
    let targets = [
        ("/to-private", "http://10.0.0.1/list.m3u".to_owned()),
        (
            "/to-loopback",
            format!("http://127.0.0.1:{other_port}/list.m3u"),
        ),
        (
            "/to-mapped-loopback",
            format!("http://[::ffff:127.0.0.1]:{port}/list.m3u"),
        ),
        (
            "/to-mapped-metadata",
            "http://[::ffff:a9fe:a9fe]/list.m3u".to_owned(),
        ),
        ("/to-cgnat", "http://100.100.100.200/list.m3u".to_owned()),
        (
            "/to-name-mapped",
            format!("http://mapped.example.invalid:{port}/list.m3u"),
        ),
        (
            "/to-name-cgnat",
            "http://cgnat.example.invalid/list.m3u".to_owned(),
        ),
        (
            "/to-unresolved",
            "http://unknown.example.invalid/list.m3u".to_owned(),
        ),
        ("/to-file", "file:///etc/passwd".to_owned()),
        (
            "/to-userinfo",
            "http://synthuser:synthpass@example.invalid/list.m3u".to_owned(),
        ),
    ];
    for (from, to) in &targets {
        Mock::given(method("GET"))
            .and(path(*from))
            .respond_with(ResponseTemplate::new(302).insert_header("location", to.as_str()))
            .mount(&server)
            .await;
    }
    let mapped = format!("[::ffff:127.0.0.1]:{port}");
    let fetcher = fetcher_resolving(
        &[port],
        &[
            ("mapped.example.invalid", &[mapped.as_str()]),
            ("cgnat.example.invalid", &["100.100.100.200:80"]),
        ],
        FetchLimits::default(),
    );

    for (from, _) in &targets {
        let refusal = open_refusal(&fetcher, &format!("{}{from}", server.uri())).await;
        let expected = if *from == "/to-unresolved" {
            refusal::DESTINATION_UNRESOLVED
        } else {
            refusal::REDIRECT_INVALID
        };
        assert_eq!(refusal.reason(), expected, "{from}");
    }
    // Only the first hop of each case reached the fixture.
    let requests = server.received_requests().await.expect("captured");
    assert_eq!(requests.len(), targets.len());
}

#[tokio::test]
async fn a_3xx_that_does_not_redirect_is_a_failure_with_its_status() {
    let server = MockServer::start().await;
    let cases: [(&str, u16, Option<&str>); 5] = [
        ("/not-modified", 304, Some("/list.m3u")),
        ("/multiple-choices", 300, Some("/list.m3u")),
        ("/use-proxy", 305, Some("/list.m3u")),
        ("/no-location", 302, None),
        ("/bad-location", 302, Some("http://[unclosed/list.m3u")),
    ];
    for (from, status, location) in cases {
        let mut response = ResponseTemplate::new(status);
        if let Some(location) = location {
            response = response.insert_header("location", location);
        }
        Mock::given(method("GET"))
            .and(path(from))
            .respond_with(response)
            .mount(&server)
            .await;
    }
    let fetcher = fetcher_for(&[port_of(&server)], FetchLimits::default());

    for (from, status, _) in cases {
        let refusal = open_refusal(&fetcher, &format!("{}{from}", server.uri())).await;
        assert_eq!(refusal.reason(), refusal::FETCH_FAILED, "{from}");
        assert_eq!(refusal.status(), Some(status), "{from}");
    }
    // None of them was followed.
    let requests = server.received_requests().await.expect("captured");
    assert_eq!(requests.len(), cases.len());
}

/// Mounts `/r0` → `/r1` → … → `/r{hops}`, the last answering the list.
async fn redirect_chain(server: &MockServer, hops: usize) {
    for hop in 0..hops {
        Mock::given(method("GET"))
            .and(path(format!("/r{hop}")))
            .respond_with(
                ResponseTemplate::new(302).insert_header("location", format!("/r{}", hop + 1)),
            )
            .mount(server)
            .await;
    }
    Mock::given(method("GET"))
        .and(path(format!("/r{hops}")))
        .respond_with(ResponseTemplate::new(200).set_body_string(LIST))
        .mount(server)
        .await;
}

#[tokio::test]
async fn three_redirects_are_followed_and_a_fourth_is_refused() {
    let three = MockServer::start().await;
    redirect_chain(&three, 3).await;
    let fetcher = fetcher_for(&[port_of(&three)], FetchLimits::default());
    let body = opened(&fetcher, &format!("{}/r0", three.uri())).await;
    assert_eq!(drain(body).await.expect("the body reads"), LIST.as_bytes());
    assert_bare(&three.received_requests().await.expect("captured"));

    let four = MockServer::start().await;
    redirect_chain(&four, 4).await;
    let fetcher = fetcher_for(&[port_of(&four)], FetchLimits::default());
    let refusal = open_refusal(&fetcher, &format!("{}/r0", four.uri())).await;
    assert_eq!(refusal.reason(), refusal::REDIRECT_LIMIT_EXCEEDED);
    let requested = four
        .received_requests()
        .await
        .expect("captured")
        .iter()
        .map(|request| request.url.path().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(requested, ["/r0", "/r1", "/r2", "/r3"]);
}

#[tokio::test]
async fn a_failure_status_is_fetch_failed_with_the_status_as_a_fact() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(500).set_body_string("fixture failure text"))
        .mount(&server)
        .await;
    let fetcher = fetcher_for(&[port_of(&server)], FetchLimits::default());
    let refusal = open_refusal(&fetcher, &format!("{}/list.m3u", server.uri())).await;
    assert_eq!(refusal.reason(), refusal::FETCH_FAILED);
    assert_eq!(refusal.status(), Some(500));
    let error = refusal.into_app_error();
    assert!(!error.to_string().contains("fixture failure text"));
}

fn small_limits(max_body_bytes: u64) -> FetchLimits {
    FetchLimits {
        max_body_bytes,
        ..FetchLimits::default()
    }
}

#[tokio::test]
async fn a_declared_length_over_the_limit_is_refused_before_reading() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![b'#'; 65]))
        .mount(&server)
        .await;
    let fetcher = fetcher_for(&[port_of(&server)], small_limits(64));
    let refusal = open_refusal(&fetcher, &format!("{}/list.m3u", server.uri())).await;
    assert_eq!(refusal.reason(), refusal::BODY_TOO_LARGE);
}

/// A one-connection HTTP fixture that reads the request head, writes
/// `response`, signals that it answered, then closes the connection or keeps
/// it open forever.
async fn raw_server(response: Vec<u8>, keep_open: bool) -> (SocketAddr, oneshot::Receiver<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("address");
    let (answered, answered_rx) = oneshot::channel();
    tokio::spawn(async move {
        let Ok((mut stream, _)) = listener.accept().await else {
            return;
        };
        let mut head = Vec::new();
        let mut buffer = [0u8; 1024];
        while !head.windows(4).any(|window| window == b"\r\n\r\n") {
            match stream.read(&mut buffer).await {
                Ok(0) | Err(_) => return,
                Ok(read) => head.extend_from_slice(&buffer[..read]),
            }
        }
        if stream.write_all(&response).await.is_err() {
            return;
        }
        let _ = stream.flush().await;
        let _ = answered.send(());
        if keep_open {
            std::future::pending::<()>().await;
        }
    });
    (address, answered_rx)
}

#[tokio::test]
async fn a_body_without_a_length_is_counted_while_read() {
    let mut response = b"HTTP/1.1 200 OK\r\nconnection: close\r\n\r\n".to_vec();
    response.extend(std::iter::repeat_n(b'#', 100));
    let (address, _) = raw_server(response, false).await;
    let fetcher = fetcher_for(&[address.port()], small_limits(64));
    let body = opened(&fetcher, &format!("http://{address}/list.m3u")).await;
    assert_eq!(
        drain(body).await.expect_err("too large").reason(),
        refusal::BODY_TOO_LARGE
    );
}

#[tokio::test]
async fn a_body_shorter_than_declared_is_truncated() {
    let response =
        b"HTTP/1.1 200 OK\r\ncontent-length: 100\r\nconnection: close\r\n\r\n#EXTM3U\n".to_vec();
    let (address, _) = raw_server(response, false).await;
    let fetcher = fetcher_for(&[address.port()], FetchLimits::default());
    let body = opened(&fetcher, &format!("http://{address}/list.m3u")).await;
    assert_eq!(
        drain(body).await.expect_err("cut short").reason(),
        refusal::TRUNCATED
    );
}

fn timeout_limits() -> FetchLimits {
    FetchLimits {
        response_timeout: Duration::from_secs(30),
        idle_timeout: Duration::from_secs(30),
        ..FetchLimits::default()
    }
}

/// Bound of a wait on the paused clock, far past every limit of
/// `timeout_limits`: reaching it means the fetch's own timeout never fired.
const PAUSED_BOUND: Duration = Duration::from_secs(24 * 60 * 60);

#[tokio::test]
async fn a_source_that_never_answers_times_out() {
    // The fixture reads the request and never answers. The request goes out
    // on the real clock; the clock is paused only once the fixture has the
    // request, so the one thing left to happen is the answer timeout.
    let (address, answered) = raw_server(Vec::new(), true).await;
    let fetcher = fetcher_for(&[address.port()], timeout_limits());
    let target = url(&format!("http://{address}/list.m3u"));
    let open = tokio::spawn(async move { fetcher.open(&target).await.err() });
    tokio::time::timeout(BOUND, answered)
        .await
        .expect("the fixture receives the request")
        .expect("the fixture signals");

    tokio::time::pause();
    let refusal = tokio::time::timeout(PAUSED_BOUND, open)
        .await
        .expect("the answer timeout fires")
        .expect("the open task completes")
        .expect("the open is refused");
    assert_eq!(refusal.reason(), refusal::FETCH_TIMEOUT);
}

#[tokio::test]
async fn a_body_that_stalls_times_out() {
    // The head and the first bytes arrive on the real clock and are read
    // whole, however the network splits them. Then the clock is paused, and
    // the only thing left to happen is the idle timeout of the next read.
    const SENT: &[u8] = b"#EXTM3U\n";
    let mut response = b"HTTP/1.1 200 OK\r\ncontent-length: 100\r\n\r\n".to_vec();
    response.extend_from_slice(SENT);
    let (address, answered) = raw_server(response, true).await;
    let fetcher = fetcher_for(&[address.port()], timeout_limits());
    let mut body = opened(&fetcher, &format!("http://{address}/list.m3u")).await;
    tokio::time::timeout(BOUND, answered)
        .await
        .expect("the fixture answers")
        .expect("the fixture signals");
    let mut read = Vec::new();
    while read.len() < SENT.len() {
        let chunk = tokio::time::timeout(BOUND, body.next_chunk())
            .await
            .expect("the sent bytes arrive")
            .expect("the read succeeds")
            .expect("the body has not ended");
        read.extend_from_slice(&chunk);
    }
    assert_eq!(read, SENT);

    tokio::time::pause();
    let refusal = tokio::time::timeout(PAUSED_BOUND, body.next_chunk())
        .await
        .expect("the idle timeout fires")
        .expect_err("the stalled read is refused");
    assert_eq!(refusal.reason(), refusal::FETCH_TIMEOUT);
}

#[tokio::test]
async fn an_upload_reads_back_whole() {
    let body: Box<dyn CatalogListBody> =
        Box::new(UploadedListBody::new(Arc::new(LIST.as_bytes().to_vec())));
    assert_eq!(drain(body).await.expect("in memory"), LIST.as_bytes());
}

#[tokio::test]
async fn a_large_upload_comes_in_bounded_chunks_and_ends() {
    let bytes: Vec<u8> = (0..UPLOAD_CHUNK_BYTES * 2 + 7)
        .map(|n| u8::try_from(n % 251).expect("below 251"))
        .collect();
    let mut body = UploadedListBody::new(Arc::new(bytes.clone()));
    let mut read = Vec::new();
    while let Some(chunk) = body.next_chunk().await.expect("in memory") {
        assert!(!chunk.is_empty() && chunk.len() <= UPLOAD_CHUNK_BYTES);
        read.extend_from_slice(&chunk);
    }
    assert_eq!(read, bytes);
    assert_eq!(body.next_chunk().await.expect("in memory"), None);
    let mut empty = UploadedListBody::new(Arc::new(Vec::<u8>::new()));
    assert_eq!(empty.next_chunk().await.expect("in memory"), None);
}

#[tokio::test]
async fn player_api_uses_the_playlist_guard_and_never_returns_provider_text() {
    use super::super::account_check::{player_url, read_info};
    use super::super::accounts::ProviderStatus;
    use wiremock::matchers::query_param;

    tokio::time::timeout(BOUND, async {
        let server = MockServer::start().await;
        let fetcher = fetcher_for(&[port_of(&server)], FetchLimits::default());
        let responses = [
            (ResponseTemplate::new(500), refusal::FETCH_FAILED),
            (ResponseTemplate::new(429), refusal::FETCH_FAILED),
            (ResponseTemplate::new(200).set_body_string(r#"{"user_info":{"auth":1}}"#),
                refusal::ACCOUNT_RESPONSE_INVALID),
            (ResponseTemplate::new(200).set_body_string(r#"{"user_info":{"auth":1,"exp_date":"bad"}}"#),
                refusal::ACCOUNT_RESPONSE_INVALID),
            (ResponseTemplate::new(200).set_body_string("<html>fixture-secret</html>"),
                refusal::ACCOUNT_RESPONSE_INVALID),
            (ResponseTemplate::new(200).set_body_bytes(vec![b' '; 256 * 1024 + 1]),
                refusal::BODY_TOO_LARGE),
            (ResponseTemplate::new(302).insert_header("Location", "http://10.0.0.1/private"),
                refusal::REDIRECT_INVALID),
        ];
        for (index, (response, reason)) in responses.into_iter().enumerate() {
            let playlist = url(&format!(
                "{}/{index}/get.php?type=m3u_plus&username=fixture%2Buser&password=fixture-secret",
                server.uri()
            ));
            let api = player_url(&playlist).unwrap();
            Mock::given(method("GET"))
                .and(path(format!("/{index}/player_api.php")))
                .and(query_param("username", "fixture+user"))
                .and(query_param("password", "fixture-secret"))
                .respond_with(response)
                .mount(&server)
                .await;
            let error = read_info(&fetcher, &api).await.unwrap_err();
            assert_eq!(error.reason(), reason);
            let printed = format!("{api:?} {error:?} {error}");
            assert!(!printed.contains("fixture"));
        }
        for (index, (info, status, expiry)) in [
            (r#"{"auth":true,"status":"Active","exp_date":1893456000,"max_connections":3,"active_cons":"0"}"#,
             ProviderStatus::Active, Some(1_893_456_000)),
            (r#"{"auth":"1","status":"Banned","exp_date":null}"#, ProviderStatus::Blocked, None),
            (r#"{"auth":1,"status":"Expired","exp_date":""}"#, ProviderStatus::Expired, None),
            (r#"{"auth":1,"status":"Active","exp_date":"0"}"#, ProviderStatus::Active, None),
            (r#"{"auth":0}"#, ProviderStatus::Blocked, None),
            (r#"{"auth":1,"status":"fixture-secret"}"#, ProviderStatus::Unknown, None),
        ].into_iter().enumerate() {
            let api = player_url(&url(&format!(
                "{}/ok/{index}/get.php?username=x&password=y", server.uri()
            ))).unwrap();
            Mock::given(path(format!("/ok/{index}/player_api.php")))
                .respond_with(ResponseTemplate::new(200).set_body_string(
                    format!(r#"{{"user_info":{info},"server_info":"fixture-secret"}}"#)
                )).mount(&server).await;
            let result = read_info(&fetcher, &api).await.unwrap();
            assert_eq!(result.status, status);
            assert_eq!(result.expires_at.map(|at| at.timestamp()), expiry);
            assert!(!format!("{result:?}").contains("fixture-secret"));
        }
        assert_eq!(
            player_url(&url("https://fixture.invalid/list.m3u")).unwrap_err().reason(),
            refusal::ACCOUNT_CHECK_UNSUPPORTED
        );
    }).await.unwrap();
}
