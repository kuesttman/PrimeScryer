use base64::Engine as _;
use wiremock::matchers::{header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;

const DOCUMENT: &[u8] = br#"{"format":1,"release_groups":[{"key":"fixturegrp","display":"FixtureGRP","tier":"scene","place":"tail","names":3}]}"#;

struct NoSettings;

#[async_trait]
impl SettingsRepository for NoSettings {
    async fn get_setting_json(
        &self,
        _scope: &str,
        _key: &str,
        _scope_id: Option<String>,
    ) -> AppResult<Option<String>> {
        Ok(None)
    }
    async fn upsert_setting_json(
        &self,
        _scope: &str,
        _key: &str,
        _scope_id: Option<String>,
        _value: String,
        _source: &str,
        _user: Option<String>,
    ) -> AppResult<()> {
        Ok(())
    }
    async fn delete_setting_value(
        &self,
        _scope: &str,
        _key: &str,
        _scope_id: Option<String>,
    ) -> AppResult<()> {
        Ok(())
    }
    async fn delete_values_for_scope_id(&self, _scope_id: &str) -> AppResult<u32> {
        Ok(0)
    }
}

async fn signed_client(server: &MockServer) -> MetadataGatewayClient {
    signed_client_at(&server.uri()).await
}

async fn signed_client_at(base: &str) -> MetadataGatewayClient {
    let client = MetadataGatewayClient::new_with_enrollment_store(
        format!("{base}/graphql"),
        Arc::new(NoSettings),
        SmgEnrollmentConfig {
            registration_secret: Some("fixture-secret".into()),
        },
    );
    *client.mtls_state.write().await = MtlsState::Enrolled {
        client: smg_reqwest_client(),
        auth: InstanceAuth::Pq {
            instance_id: Arc::new("fixture-instance".into()),
            seed_b64: Arc::new(base64::engine::general_purpose::STANDARD.encode([7u8; 32])),
            key_id: Arc::new("fixture-key".into()),
            enrollment_generation: Some(1),
        },
    };
    client
}

fn packed(document: &[u8]) -> Vec<u8> {
    zstd::stream::encode_all(document, 3).expect("pack")
}

fn hash_of(document: &[u8]) -> String {
    blake3::hash(document).to_hex().to_string()
}

fn file_path(hash: &str) -> String {
    format!("{REFERENCE_BUNDLE_PATH}/{hash}.json.zst")
}

async fn mount_redirect(server: &MockServer, location: &str) {
    Mock::given(method("GET"))
        .and(path(REFERENCE_BUNDLE_PATH))
        .respond_with(ResponseTemplate::new(302).insert_header("location", location))
        .mount(server)
        .await;
}

fn has_instance_auth(request: &wiremock::Request) -> bool {
    request
        .headers
        .keys()
        .any(|name| name.as_str().starts_with("x-scryer-"))
}

#[tokio::test]
async fn the_check_is_signed_and_the_download_is_not() {
    let server = MockServer::start().await;
    let hash = hash_of(DOCUMENT);
    mount_redirect(&server, &file_path(&hash)).await;
    Mock::given(method("GET"))
        .and(path(file_path(&hash)))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(packed(DOCUMENT)))
        .mount(&server)
        .await;

    let fetched = signed_client(&server)
        .await
        .fetch_reference_bundle(None)
        .await
        .expect("fetch");
    assert_eq!(
        fetched,
        ReferenceBundleFetch::Bundle {
            blake3: hash.clone(),
            json: DOCUMENT.to_vec(),
        }
    );

    let requests = server.received_requests().await.expect("requests");
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].url.path(), REFERENCE_BUNDLE_PATH);
    assert!(has_instance_auth(&requests[0]), "the check was not signed");
    assert!(!requests[0].headers.contains_key("if-none-match"));
    assert_eq!(requests[1].url.path(), file_path(&hash));
    assert!(
        !has_instance_auth(&requests[1]),
        "the public download carried instance auth"
    );
}

#[tokio::test]
async fn a_key_without_enrollment_authenticates_only_the_check() {
    let server = MockServer::start().await;
    let hash = hash_of(DOCUMENT);
    let download_path = file_path(&hash);
    Mock::given(method("GET"))
        .and(path(REFERENCE_BUNDLE_PATH))
        .and(query_param("key", "fixture+key&value"))
        .and(header("if-none-match", "\"previous\""))
        .respond_with(ResponseTemplate::new(302).insert_header("location", download_path.as_str()))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(download_path.as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(packed(DOCUMENT)))
        .mount(&server)
        .await;

    let client = MetadataGatewayClient::new_without_enrollment_store(
        format!(
            "{}/nested/graphql?ignored=1&key=fixture%2Bkey%26value",
            server.uri()
        ),
        SmgEnrollmentConfig {
            registration_secret: None,
        },
    );
    assert_eq!(
        client
            .fetch_reference_bundle(Some("previous"))
            .await
            .unwrap(),
        ReferenceBundleFetch::Bundle {
            blake3: hash,
            json: DOCUMENT.to_vec(),
        }
    );

    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].url.path(), REFERENCE_BUNDLE_PATH);
    assert_eq!(requests[0].url.query_pairs().count(), 1);
    assert_eq!(requests[1].url.path(), download_path);
    assert!(requests[1].url.query().is_none());
    assert!(!requests[1].headers.contains_key("referer"));
    assert!(requests.iter().all(|request| !has_instance_auth(request)));
}

#[tokio::test]
async fn without_enrollment_or_a_key_the_bundle_is_not_requested() {
    let server = MockServer::start().await;
    let client = MetadataGatewayClient::new_without_enrollment_store(
        format!("{}/graphql?ignored=1", server.uri()),
        SmgEnrollmentConfig {
            registration_secret: None,
        },
    );
    assert_eq!(
        client.fetch_reference_bundle(None).await.unwrap(),
        ReferenceBundleFetch::NotAvailable
    );
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn a_current_bundle_is_answered_without_a_download() {
    let server = MockServer::start().await;
    let hash = hash_of(DOCUMENT);
    Mock::given(method("GET"))
        .and(path(REFERENCE_BUNDLE_PATH))
        .and(header("if-none-match", format!("\"{hash}\"").as_str()))
        .respond_with(ResponseTemplate::new(304))
        .mount(&server)
        .await;

    let fetched = signed_client(&server)
        .await
        .fetch_reference_bundle(Some(&hash))
        .await
        .expect("fetch");
    assert_eq!(fetched, ReferenceBundleFetch::Unchanged);
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

#[tokio::test]
async fn a_redirect_to_the_bundle_already_held_is_not_downloaded() {
    let server = MockServer::start().await;
    let hash = hash_of(DOCUMENT);
    mount_redirect(&server, &file_path(&hash)).await;

    let fetched = signed_client(&server)
        .await
        .fetch_reference_bundle(Some(&hash))
        .await
        .expect("fetch");
    assert_eq!(fetched, ReferenceBundleFetch::Unchanged);
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

#[tokio::test]
async fn a_gateway_without_the_bundle_reports_it_not_available() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(REFERENCE_BUNDLE_PATH))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;

    let fetched = signed_client(&server)
        .await
        .fetch_reference_bundle(None)
        .await
        .expect("fetch");
    assert_eq!(fetched, ReferenceBundleFetch::NotAvailable);
}

#[tokio::test]
async fn a_file_that_unpacks_to_another_document_is_refused() {
    let server = MockServer::start().await;
    let hash = hash_of(DOCUMENT);
    mount_redirect(&server, &file_path(&hash)).await;
    Mock::given(method("GET"))
        .and(path(file_path(&hash)))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_bytes(packed(br#"{"format":1,"release_groups":[]}"#)),
        )
        .mount(&server)
        .await;

    assert!(
        signed_client(&server)
            .await
            .fetch_reference_bundle(None)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn a_file_that_is_not_zstd_is_refused() {
    let server = MockServer::start().await;
    let hash = hash_of(DOCUMENT);
    mount_redirect(&server, &file_path(&hash)).await;
    Mock::given(method("GET"))
        .and(path(file_path(&hash)))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(DOCUMENT.to_vec()))
        .mount(&server)
        .await;

    assert!(
        signed_client(&server)
            .await
            .fetch_reference_bundle(None)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn a_redirect_that_is_not_a_bundle_url_is_not_followed() {
    let hash = hash_of(DOCUMENT);
    for location in [
        "https://elsewhere.invalid/api/v1/metadata/reference-bundle/".to_string()
            + &hash
            + ".json.zst",
        format!("/api/v1/other/{hash}.json.zst"),
        format!("{REFERENCE_BUNDLE_PATH}/not-a-hash.json.zst"),
        format!("{REFERENCE_BUNDLE_PATH}/{}.json.zst", hash.to_uppercase()),
        format!("{}?v=1", file_path(&hash)),
        format!("{REFERENCE_BUNDLE_PATH}/{hash}.json"),
    ] {
        let server = MockServer::start().await;
        mount_redirect(&server, &location).await;
        let outcome = signed_client(&server)
            .await
            .fetch_reference_bundle(None)
            .await;
        assert!(outcome.is_err(), "followed {location}");
        assert_eq!(
            server.received_requests().await.unwrap().len(),
            1,
            "requested {location}"
        );
    }
}

/// A gateway that redirects the check to a bundle URL carrying userinfo,
/// then answers the download with a body cut short of its length. Each
/// request line is recorded; every connection closes after its answer.
async fn cut_body_server() -> (
    String,
    Arc<std::sync::Mutex<Vec<String>>>,
    tokio::task::JoinHandle<()>,
) {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let request_lines = Arc::new(std::sync::Mutex::new(Vec::new()));
    let recorded = request_lines.clone();
    let location = format!(
        "http://fixture-user:{FIXTURE_PASSWORD}@{address}{}",
        file_path(&hash_of(DOCUMENT))
    );
    let task = tokio::spawn(async move {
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
            recorded.lock().unwrap().push(request_line.clone());
            let answer = if request_line.starts_with(&format!("GET {REFERENCE_BUNDLE_PATH} ")) {
                format!(
                    "HTTP/1.1 302 Found\r\nLocation: {location}\r\n\
                     Content-Length: 0\r\nConnection: close\r\n\r\n"
                )
            } else {
                "HTTP/1.1 200 OK\r\nContent-Length: 4096\r\nConnection: close\r\n\r\npartial"
                    .to_string()
            };
            let _ = stream.write_all(answer.as_bytes()).await;
            let _ = stream.shutdown().await;
        }
    });
    (format!("http://{address}"), request_lines, task)
}

const FIXTURE_PASSWORD: &str = "fixture-bundle-pass-5c1e";

#[tokio::test]
async fn a_cut_download_keeps_the_bundle_url_out_of_the_error() {
    let (base, request_lines, server) = cut_body_server().await;

    let error = signed_client_at(&base)
        .await
        .fetch_reference_bundle(None)
        .await
        .expect_err("a body cut short of its length must fail")
        .to_string();
    server.abort();

    // The download was requested, so the error comes from reading its body.
    let request_lines = request_lines.lock().unwrap().clone();
    assert_eq!(request_lines.len(), 2, "{request_lines:?}");
    assert!(
        request_lines[1].starts_with(&format!("GET {} ", file_path(&hash_of(DOCUMENT)))),
        "{request_lines:?}"
    );
    assert!(error.contains("reference bundle read failed"), "{error}");
    assert!(!error.contains(FIXTURE_PASSWORD), "{error}");
    assert!(!error.contains("fixture-user"), "{error}");
    assert!(!error.contains("for url"), "{error}");
}

#[test]
fn an_unpacked_document_must_match_the_named_hash() {
    let file = packed(DOCUMENT);
    assert_eq!(
        unpack_and_verify(&file, &hash_of(DOCUMENT)).expect("verified"),
        DOCUMENT
    );
    // The hash of the packed file is not the name.
    assert!(unpack_and_verify(&file, &hash_of(&file)).is_err());
    assert!(unpack_and_verify(b"not zstd", &hash_of(DOCUMENT)).is_err());
}
