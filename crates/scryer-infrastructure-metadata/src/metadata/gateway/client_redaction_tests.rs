//! The gateway endpoint may carry a key in its query string. These tests
//! configure a synthetic key and check that it reaches the gateway on every
//! request while never appearing in a log line or an error message.

use super::*;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const FIXTURE_KEY: &str = "fixture-gateway-key-7f3a";

#[derive(Clone, Default)]
struct CapturedLogs(Arc<std::sync::Mutex<String>>);

impl CapturedLogs {
    fn text(&self) -> String {
        self.0.lock().unwrap().clone()
    }
}

impl tracing::field::Visit for CapturedLogs {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        let mut logs = self.0.lock().unwrap();
        logs.push_str(&format!("{}={value:?}\n", field.name()));
    }
}

impl tracing::Subscriber for CapturedLogs {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        metadata.target().starts_with("scryer")
    }
    fn max_level_hint(&self) -> Option<tracing::level_filters::LevelFilter> {
        Some(tracing::level_filters::LevelFilter::TRACE)
    }
    fn new_span(&self, span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        span.record(&mut self.clone());
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, values: &tracing::span::Record<'_>) {
        values.record(&mut self.clone());
    }
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        event.record(&mut self.clone());
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

fn keyed_client(base: &str) -> MetadataGatewayClient {
    MetadataGatewayClient::new_without_enrollment_store(
        format!("{base}/graphql?key={FIXTURE_KEY}"),
        SmgEnrollmentConfig {
            registration_secret: None,
        },
    )
}

fn search_tvdb_variables() -> serde_json::Value {
    json!({ "query": "Fixture Query", "type": "movie", "limit": 10, "year": null })
}

fn search_tvdb_payload() -> serde_json::Value {
    json!({ "data": { "searchTvdb": { "results": [] } } })
}

fn assert_logs_redacted(logs: &str, expected_message: &str) {
    assert!(logs.contains(expected_message), "{logs}");
    assert!(logs.contains("key=REDACTED"), "{logs}");
    assert!(!logs.contains(FIXTURE_KEY), "{logs}");
}

/// The redaction is display-only: the gateway still receives the key.
async fn assert_every_request_carried_the_key(server: &MockServer) {
    let requests = server.received_requests().await.unwrap();
    assert!(!requests.is_empty());
    for request in requests {
        assert!(
            request
                .url
                .query_pairs()
                .any(|(name, value)| name == "key" && value == FIXTURE_KEY),
            "{}",
            request.url
        );
    }
}

#[tokio::test]
async fn apq_get_logs_the_endpoint_without_its_key() {
    let logs = CapturedLogs::default();
    let _logging = tracing::dispatcher::set_default(&tracing::Dispatch::new(logs.clone()));
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/graphql"))
        .and(query_param("operationName", OP_SEARCH_TVDB))
        .respond_with(ResponseTemplate::new(200).set_body_json(search_tvdb_payload()))
        .expect(1)
        .mount(&server)
        .await;
    let client = keyed_client(&server.uri());

    let _: SearchTvdbResponse = client
        .execute_graphql_apq(
            OP_SEARCH_TVDB,
            graphql_docs::SEARCH_TVDB_QUERY,
            &client.search_hash,
            search_tvdb_variables(),
        )
        .await
        .expect("APQ GET should succeed");

    assert_logs_redacted(&logs.text(), "APQ GET request");
    assert_every_request_carried_the_key(&server).await;
}

#[tokio::test]
async fn post_logs_the_endpoint_without_its_key() {
    let logs = CapturedLogs::default();
    let _logging = tracing::dispatcher::set_default(&tracing::Dispatch::new(logs.clone()));
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .respond_with(ResponseTemplate::new(200).set_body_json(search_tvdb_payload()))
        .expect(1)
        .mount(&server)
        .await;
    let client = keyed_client(&server.uri());

    let _: SearchTvdbResponse = client
        .execute_graphql(json!({
            "operationName": OP_SEARCH_TVDB,
            "query": graphql_docs::SEARCH_TVDB_QUERY,
            "variables": search_tvdb_variables(),
        }))
        .await
        .expect("POST should succeed");

    assert_logs_redacted(&logs.text(), "sending metadata gateway request");
    assert_every_request_carried_the_key(&server).await;
}

#[tokio::test]
async fn batch_logs_the_endpoint_without_its_key() {
    let logs = CapturedLogs::default();
    let _logging = tracing::dispatcher::set_default(&tracing::Dispatch::new(logs.clone()));
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": {
                "searchTitlesBatch": [{
                    "query": "Fixture Movie",
                    "type": "movie",
                    "year": 2020,
                    "results": []
                }]
            }
        })))
        .expect(1)
        .mount(&server)
        .await;
    let client = keyed_client(&server.uri());
    let queries = vec![MetadataSearchQuery {
        query: "Fixture Movie".to_string(),
        type_hint: "movie".to_string(),
        year: Some(2020),
        imdb_id: None,
        tmdb_id: None,
        tvdb_id: None,
    }];

    let results = client
        .search_titles_batch(&queries, "movie", "eng", false)
        .await
        .expect("batch should succeed");

    assert_eq!(results.len(), 1);
    assert_logs_redacted(&logs.text(), "sending metadata gateway request");
    assert_every_request_carried_the_key(&server).await;
}

/// A local listener that answers each request with bytes that are not HTTP.
/// The client fails to parse the response, a permanent transport error, so
/// each request makes exactly one attempt and nothing waits on a timer. The
/// answer goes out only after the request head has arrived, and connections
/// stay open, so the client never sees an early message or a reset instead.
/// Each request line is recorded so the test can check what was sent.
async fn non_http_server() -> (
    String,
    Arc<std::sync::Mutex<Vec<String>>>,
    tokio::task::JoinHandle<()>,
) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let request_lines = Arc::new(std::sync::Mutex::new(Vec::new()));
    let recorded = request_lines.clone();
    let task = tokio::spawn(async move {
        let mut open = Vec::new();
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut head = Vec::new();
            let mut chunk = [0u8; 1024];
            while !head.windows(4).any(|window| window == b"\r\n\r\n") {
                match stream.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(read) => head.extend_from_slice(&chunk[..read]),
                }
            }
            let head = String::from_utf8_lossy(&head);
            let request_line = head.lines().next().unwrap_or_default().to_string();
            recorded.lock().unwrap().push(request_line);
            let _ = stream.write_all(b"NOT HTTP\r\n\r\n").await;
            open.push(stream);
        }
    });
    (format!("http://{address}"), request_lines, task)
}

#[tokio::test]
async fn transport_failures_keep_the_key_out_of_errors_and_logs() {
    let logs = CapturedLogs::default();
    let _logging = tracing::dispatcher::set_default(&tracing::Dispatch::new(logs.clone()));
    let (base, request_lines, server) = non_http_server().await;
    let client = keyed_client(&base);

    let get_error = client
        .execute_graphql_apq::<SearchTvdbResponse>(
            OP_SEARCH_TVDB,
            graphql_docs::SEARCH_TVDB_QUERY,
            &client.search_hash,
            search_tvdb_variables(),
        )
        .await
        .map(|_| ())
        .expect_err("APQ GET against a non-HTTP server must fail")
        .to_string();
    let post_error = client
        .execute_graphql::<SearchTvdbResponse>(json!({
            "operationName": OP_SEARCH_TVDB,
            "query": graphql_docs::SEARCH_TVDB_QUERY,
            "variables": search_tvdb_variables(),
        }))
        .await
        .map(|_| ())
        .expect_err("POST against a non-HTTP server must fail")
        .to_string();
    server.abort();

    // Both requests reached the listener with the key; only display lost it.
    let request_lines = request_lines.lock().unwrap().clone();
    assert_eq!(request_lines.len(), 2, "{request_lines:?}");
    assert!(
        request_lines[0].starts_with("GET /graphql?key="),
        "{request_lines:?}"
    );
    assert!(
        request_lines[1].starts_with("POST /graphql?key="),
        "{request_lines:?}"
    );
    for line in &request_lines {
        assert!(line.contains(&format!("key={FIXTURE_KEY}")), "{line}");
    }

    for error in [&get_error, &post_error] {
        assert!(error.contains("metadata gateway"), "{error}");
        assert!(!error.contains(FIXTURE_KEY), "{error}");
        assert!(!error.contains("for url"), "{error}");
    }
    let logs = logs.text();
    assert_logs_redacted(&logs, "APQ GET request failed");
    assert!(logs.contains("sending metadata gateway request"), "{logs}");
}

/// Where a gateway or proxy echoes the request URI back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Echo {
    /// In the body of an HTTP error.
    HttpError,
    /// In a GraphQL error message.
    GraphqlError,
    /// As a string where the client expects an object, so it lands in the
    /// JSON decode error.
    DataString,
}

struct EchoRequestUri {
    echo: Echo,
}

impl wiremock::Respond for EchoRequestUri {
    fn respond(&self, request: &wiremock::Request) -> ResponseTemplate {
        let uri = request.url.to_string();
        match self.echo {
            Echo::GraphqlError => ResponseTemplate::new(200).set_body_json(json!({
                "errors": [{ "message": format!("fixture gateway rejected {uri}") }]
            })),
            Echo::DataString => ResponseTemplate::new(200).set_body_json(json!({
                "data": format!("fixture gateway data {uri}")
            })),
            // 400, not 5xx or 401: those take the retry and re-enrollment
            // paths, which wait on timers or need a signed client.
            Echo::HttpError => {
                ResponseTemplate::new(400).set_body_string(format!("fixture proxy rejected {uri}"))
            }
        }
    }
}

fn search_queries() -> Vec<MetadataSearchQuery> {
    vec![MetadataSearchQuery {
        query: "Fixture Movie".to_string(),
        type_hint: "movie".to_string(),
        year: Some(2020),
        imdb_id: None,
        tmdb_id: None,
        tvdb_id: None,
    }]
}

/// The error of every gateway path against `echo`. A string `data` is valid
/// for the bulk partial path, which returns `data` as JSON, so that path is
/// only exercised for the other echoes.
async fn echo_errors(client: &MetadataGatewayClient, echo: Echo) -> Vec<String> {
    let mut errors = vec![
        client
            .execute_graphql_apq::<SearchTvdbResponse>(
                OP_SEARCH_TVDB,
                graphql_docs::SEARCH_TVDB_QUERY,
                &client.search_hash,
                search_tvdb_variables(),
            )
            .await
            .map(|_| ())
            .expect_err("APQ GET must fail"),
        client
            .execute_graphql::<SearchTvdbResponse>(json!({
                "operationName": OP_SEARCH_TVDB,
                "query": graphql_docs::SEARCH_TVDB_QUERY,
                "variables": search_tvdb_variables(),
            }))
            .await
            .map(|_| ())
            .expect_err("POST must fail"),
        client
            .search_titles_batch(&search_queries(), "movie", "eng", false)
            .await
            .map(|_| ())
            .expect_err("batch must fail"),
    ];
    if echo != Echo::DataString {
        errors.push(
            client
                .post_batched_graphql_partial("{ fixture }")
                .await
                .map(|_| ())
                .expect_err("bulk partial must fail"),
        );
    }
    errors.into_iter().map(|error| error.to_string()).collect()
}

#[tokio::test]
async fn echoed_request_uri_is_redacted_in_previews_messages_and_decode_errors() {
    for echo in [Echo::HttpError, Echo::GraphqlError, Echo::DataString] {
        let logs = CapturedLogs::default();
        let _logging = tracing::dispatcher::set_default(&tracing::Dispatch::new(logs.clone()));
        let server = MockServer::start().await;
        Mock::given(path("/graphql"))
            .respond_with(EchoRequestUri { echo })
            .mount(&server)
            .await;
        let client = keyed_client(&server.uri());

        let errors = echo_errors(&client, echo).await;

        let logs = logs.text();
        assert!(!logs.contains(FIXTURE_KEY), "{echo:?}: {logs}");
        for error in &errors {
            assert!(!error.contains(FIXTURE_KEY), "{echo:?}: {error}");
            if echo == Echo::DataString {
                // Only the category and position of the decode failure.
                assert!(
                    error.contains("invalid JSON: data error at line 1 column"),
                    "{error}"
                );
                assert!(!error.contains("fixture gateway data"), "{error}");
            } else {
                assert!(
                    error.contains("fixture"),
                    "the echo must reach the error: {error}"
                );
                assert!(error.contains("key=REDACTED"), "{error}");
            }
        }
        match echo {
            Echo::HttpError => assert!(logs.contains("fixture proxy rejected"), "{logs}"),
            // The preview of the undecodable body is logged, redacted.
            Echo::DataString => assert!(logs.contains("fixture gateway data"), "{logs}"),
            Echo::GraphqlError => {}
        }
        assert_every_request_carried_the_key(&server).await;
    }
}

#[tokio::test]
async fn reference_bundle_transport_failure_keeps_the_key_out_of_errors_and_logs() {
    let logs = CapturedLogs::default();
    let _logging = tracing::dispatcher::set_default(&tracing::Dispatch::new(logs.clone()));
    let (base, request_lines, server) = non_http_server().await;

    let result = keyed_client(&base).fetch_reference_bundle(None).await;
    server.abort();
    let error = result.expect_err("the bundle check against a non-HTTP server must fail");

    let request_lines = request_lines.lock().unwrap();
    assert_eq!(request_lines.len(), 1);
    let path = super::reference_bundle::REFERENCE_BUNDLE_PATH;
    assert!(request_lines[0] == format!("GET {path}?key={FIXTURE_KEY} HTTP/1.1"));
    for message in [error.to_string(), format!("{error:?}")] {
        assert!(message.contains("SMG reference bundle check failed"));
        assert!(!message.contains(FIXTURE_KEY));
        assert!(!message.contains("for url"));
    }
    let logs = logs.text();
    assert!(!logs.contains(FIXTURE_KEY), "{logs}");
}

#[tokio::test]
async fn a_two_byte_key_omits_echoed_remote_text_whole() {
    for echo in [Echo::HttpError, Echo::GraphqlError] {
        let logs = CapturedLogs::default();
        let _logging = tracing::dispatcher::set_default(&tracing::Dispatch::new(logs.clone()));
        let server = MockServer::start().await;
        Mock::given(path("/graphql"))
            .respond_with(EchoRequestUri { echo })
            .mount(&server)
            .await;
        let client = MetadataGatewayClient::new_without_enrollment_store(
            format!("{}/graphql?key=k7", server.uri()),
            SmgEnrollmentConfig {
                registration_secret: None,
            },
        );

        let errors = echo_errors(&client, echo).await;

        let logs = logs.text();
        assert!(!logs.contains("key=k7"), "{echo:?}: {logs}");
        assert!(!logs.contains("fixture proxy rejected"), "{logs}");
        if echo == Echo::HttpError {
            assert!(logs.contains("[remote text omitted]"), "{logs}");
        }
        for error in &errors {
            assert!(!error.contains("k7"), "{echo:?}: {error}");
            assert!(
                error.ends_with("[remote text omitted]"),
                "{echo:?}: {error}"
            );
        }
        // The key still reaches the gateway.
        for request in server.received_requests().await.unwrap() {
            assert!(
                request
                    .url
                    .query_pairs()
                    .any(|(name, value)| name == "key" && value == "k7"),
                "{}",
                request.url
            );
        }
    }
}

#[tokio::test]
async fn registration_error_preview_redacts_the_echoed_request_uri() {
    let logs = CapturedLogs::default();
    let _logging = tracing::dispatcher::set_default(&tracing::Dispatch::new(logs.clone()));
    let server = MockServer::start().await;
    Mock::given(path("/api/register-challenge"))
        .respond_with(EchoRequestUri {
            echo: Echo::HttpError,
        })
        .expect(1)
        .mount(&server)
        .await;
    let response = scryer_outbound_http::smg_reqwest_client()
        .post(format!(
            "{}/api/register-challenge?key={FIXTURE_KEY}",
            server.uri()
        ))
        .send()
        .await
        .unwrap();

    let error = smg_enrollment::registration_response_error(response, "SMG PQ challenge").await;

    let logs = logs.text();
    assert!(logs.contains("fixture proxy rejected"), "{logs}");
    assert!(logs.contains("key=REDACTED"), "{logs}");
    assert!(!logs.contains(FIXTURE_KEY), "{logs}");
    assert!(!format!("{error:?}").contains(FIXTURE_KEY), "{error:?}");
}
