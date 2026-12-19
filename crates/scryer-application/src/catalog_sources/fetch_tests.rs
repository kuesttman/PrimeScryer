//! The list fetcher against local fixture servers.
//!
//! Production destinations go through the public-only guard, which refuses
//! every loopback address. The fixtures here listen on loopback, so the tests
//! hand the fetcher a guard that lets through exactly the fixture's own ports
//! (with a client pinned the same way) and sends every other destination to
//! the production guard. That guard type exists only under `cfg(test)`, and
//! the public constructors always use the public guard.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use scryer_outbound_http::OutboundDestinationError;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;

/// Lets through loopback on the fixture ports only.
struct FixtureGuard {
    ports: Vec<u16>,
}

#[async_trait]
impl DestinationGuard for FixtureGuard {
    async fn client_for(
        &self,
        url: &reqwest::Url,
    ) -> Result<reqwest::Client, OutboundDestinationError> {
        let fixture = url.host_str() == Some("127.0.0.1")
            && url.port().is_some_and(|port| self.ports.contains(&port));
        if fixture {
            scryer_outbound_http::prepare_plugin_http_target_from_url(
                url.clone(),
                LABEL,
                &scryer_outbound_http::PluginEgressPolicy::default(),
            )
            .await
            .map(|target| target.client().clone())
        } else {
            PublicDestinationGuard.client_for(url).await
        }
    }
}

fn fetcher_for(ports: &[u16], limits: FetchLimits) -> HttpCatalogListFetcher {
    HttpCatalogListFetcher::with_guard(
        limits,
        Arc::new(FixtureGuard {
            ports: ports.to_vec(),
        }),
    )
}

fn port_of(server: &MockServer) -> u16 {
    server.address().port()
}

fn url(raw: &str) -> SourceUrl {
    SourceUrl::parse(raw).expect("a fixture URL")
}

/// The reason of a refused open.
async fn open_refusal(fetcher: &HttpCatalogListFetcher, target: &str) -> CatalogRefusal {
    match fetcher.open(&url(target)).await {
        Ok(_) => panic!("the fetch was expected to be refused"),
        Err(refusal) => refusal,
    }
}

/// Reads a body to the end, or to its first refusal.
async fn drain(mut body: Box<dyn CatalogListBody>) -> Result<Vec<u8>, CatalogRefusal> {
    let mut all = Vec::new();
    while let Some(chunk) = body.next_chunk().await? {
        all.extend_from_slice(&chunk);
    }
    Ok(all)
}

const LIST: &str =
    "#EXTM3U\n#EXTINF:-1,Fixture Film (2001)\nhttp://example.invalid/movie/a/b/1.mkv\n";

#[tokio::test]
async fn the_public_guard_refuses_private_and_loopback_destinations() {
    let fetcher = HttpCatalogListFetcher::new();
    for target in [
        "http://127.0.0.1:9/list.m3u",
        "http://10.0.0.1/list.m3u",
        "http://192.168.1.1/list.m3u",
        "http://[::1]/list.m3u",
    ] {
        assert_eq!(
            open_refusal(&fetcher, target).await.reason(),
            refusal::DESTINATION_PRIVATE,
            "{target}"
        );
    }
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

    let body = fetcher
        .open(&url(&format!("{}/list.m3u", server.uri())))
        .await
        .expect("the list opens");
    assert_eq!(drain(body).await.expect("the body reads"), LIST.as_bytes());

    let requests = server.received_requests().await.expect("captured");
    assert_eq!(requests.len(), 1);
    for header in [
        "cookie",
        "authorization",
        "proxy-authorization",
        "if-none-match",
        "if-modified-since",
    ] {
        assert!(!requests[0].headers.contains_key(header), "{header}");
    }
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

    let body = fetcher
        .open(&url(&format!("{}/first", server.uri())))
        .await
        .expect("the redirect is followed");
    assert_eq!(drain(body).await.expect("the body reads"), LIST.as_bytes());

    let requests = server.received_requests().await.expect("captured");
    assert_eq!(requests.len(), 2);
    assert!(!requests[1].headers.contains_key("cookie"));
}

#[tokio::test]
async fn a_redirect_to_a_private_destination_is_refused_at_the_hop() {
    let server = MockServer::start().await;
    // Another loopback port: a destination the fixture guard does not allow.
    let other = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let other_port = other.local_addr().expect("address").port();
    for (from, to) in [
        ("/to-private", "http://10.0.0.1/list.m3u".to_owned()),
        (
            "/to-loopback",
            format!("http://127.0.0.1:{other_port}/list.m3u"),
        ),
        ("/to-file", "file:///etc/passwd".to_owned()),
        (
            "/to-userinfo",
            "http://user:pass@example.invalid/list.m3u".to_owned(),
        ),
    ] {
        Mock::given(method("GET"))
            .and(path(from))
            .respond_with(ResponseTemplate::new(302).insert_header("location", to.as_str()))
            .mount(&server)
            .await;
    }
    Mock::given(method("GET"))
        .and(path("/no-location"))
        .respond_with(ResponseTemplate::new(302))
        .mount(&server)
        .await;
    let fetcher = fetcher_for(&[port_of(&server)], FetchLimits::default());

    for from in [
        "/to-private",
        "/to-loopback",
        "/to-file",
        "/to-userinfo",
        "/no-location",
    ] {
        let refusal = open_refusal(&fetcher, &format!("{}{from}", server.uri())).await;
        assert_eq!(refusal.reason(), refusal::REDIRECT_INVALID, "{from}");
    }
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
    let body = fetcher
        .open(&url(&format!("{}/r0", three.uri())))
        .await
        .expect("three redirects are allowed");
    assert_eq!(drain(body).await.expect("the body reads"), LIST.as_bytes());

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
/// `response`, then closes the connection or keeps it open forever.
async fn raw_server(response: Vec<u8>, keep_open: bool) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("address");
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
        if keep_open {
            std::future::pending::<()>().await;
        }
    });
    address
}

#[tokio::test]
async fn a_body_without_a_length_is_counted_while_read() {
    let mut response = b"HTTP/1.1 200 OK\r\nconnection: close\r\n\r\n".to_vec();
    response.extend(std::iter::repeat_n(b'#', 100));
    let address = raw_server(response, false).await;
    let fetcher = fetcher_for(&[address.port()], small_limits(64));
    let body = fetcher
        .open(&url(&format!("http://{address}/list.m3u")))
        .await
        .expect("the answer has no declared length");
    assert_eq!(
        drain(body).await.expect_err("too large").reason(),
        refusal::BODY_TOO_LARGE
    );
}

#[tokio::test]
async fn a_body_shorter_than_declared_is_truncated() {
    let response =
        b"HTTP/1.1 200 OK\r\ncontent-length: 100\r\nconnection: close\r\n\r\n#EXTM3U\n".to_vec();
    let address = raw_server(response, false).await;
    let fetcher = fetcher_for(&[address.port()], FetchLimits::default());
    let body = fetcher
        .open(&url(&format!("http://{address}/list.m3u")))
        .await
        .expect("the head arrives");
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

#[tokio::test(start_paused = true)]
async fn a_source_that_never_answers_times_out_on_the_paused_clock() {
    // The fixture accepts, reads the request and never answers. With the
    // clock paused, the runtime advances to the deadline once nothing else
    // can run, so no real time passes.
    let address = raw_server(Vec::new(), true).await;
    let fetcher = fetcher_for(&[address.port()], timeout_limits());
    let refusal = open_refusal(&fetcher, &format!("http://{address}/list.m3u")).await;
    assert_eq!(refusal.reason(), refusal::FETCH_TIMEOUT);
}

#[tokio::test(start_paused = true)]
async fn a_body_that_stalls_times_out_on_the_paused_clock() {
    let response = b"HTTP/1.1 200 OK\r\ncontent-length: 100\r\n\r\n#EXTM3U\n".to_vec();
    let address = raw_server(response, true).await;
    let fetcher = fetcher_for(&[address.port()], timeout_limits());
    let mut body = fetcher
        .open(&url(&format!("http://{address}/list.m3u")))
        .await
        .expect("the head arrives");
    let mut refusal = None;
    // The first chunk may or may not arrive before the stall; the read
    // after it times out.
    for _ in 0..3 {
        match body.next_chunk().await {
            Ok(Some(_)) => continue,
            Ok(None) => panic!("the body never ends"),
            Err(error) => {
                refusal = Some(error);
                break;
            }
        }
    }
    assert_eq!(
        refusal.map(CatalogRefusal::reason),
        Some(refusal::FETCH_TIMEOUT)
    );
}

#[tokio::test]
async fn an_upload_is_one_chunk() {
    let body: Box<dyn CatalogListBody> = Box::new(UploadedListBody::new(LIST.as_bytes().to_vec()));
    assert_eq!(drain(body).await.expect("in memory"), LIST.as_bytes());
}
