//! Tests against a local fake of the token endpoint and the Drive API. The
//! key is generated here; no real credential or account is involved.

mod access;
mod client;
mod credential;
mod resolve;
mod write;

use std::future::Future;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use aws_lc_rs::encoding::AsDer;
use aws_lc_rs::rsa::{KeyPair, KeySize};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::client::Environment;
use crate::runtime::{Clock, Jitter};
use crate::{DriveClient, DriveClientConfig, ServiceAccountCredential};

pub(crate) struct TestKey {
    pub(crate) pair: KeyPair,
    /// The base64 body of the PEM, which must appear nowhere else.
    pub(crate) secret: String,
    pub(crate) pem: String,
}

pub(crate) static KEY: LazyLock<TestKey> = LazyLock::new(|| {
    let pair = KeyPair::generate(KeySize::Rsa2048).expect("test key");
    let der = AsDer::as_der(&pair).expect("pkcs8");
    let secret = STANDARD.encode(der.as_ref());
    // Assembled so no secret scanner mistakes the source for a key.
    let dashes = "-".repeat(5);
    let pem = format!(
        "{dashes}BEGIN {label}{dashes}\n{secret}\n{dashes}END {label}{dashes}\n",
        label = "PRIVATE KEY"
    );
    TestKey { pair, secret, pem }
});

pub(crate) fn key_file(token_uri: &str) -> String {
    json!({
        "type": "service_account",
        "client_email": "robot@example.invalid",
        "private_key_id": "test-key-id",
        "private_key": KEY.pem,
        "token_uri": token_uri,
    })
    .to_string()
}

/// A clock that only moves when told to sleep or advance.
pub(crate) struct FakeClock {
    start: Instant,
    elapsed: Mutex<Duration>,
    pub(crate) sleeps: Mutex<Vec<Duration>>,
}

impl FakeClock {
    pub(crate) fn advance(&self, duration: Duration) {
        *self.elapsed.lock().unwrap() += duration;
    }
}

#[async_trait::async_trait]
impl Clock for FakeClock {
    fn now(&self) -> Instant {
        self.start + *self.elapsed.lock().unwrap()
    }

    fn unix_seconds(&self) -> u64 {
        1_700_000_000 + self.elapsed.lock().unwrap().as_secs()
    }

    async fn sleep(&self, duration: Duration) {
        self.sleeps.lock().unwrap().push(duration);
        self.advance(duration);
    }
}

struct FixedJitter;

impl Jitter for FixedJitter {
    fn jitter(&self) -> Duration {
        Duration::from_millis(250)
    }
}

pub(crate) struct Fake {
    pub(crate) server: MockServer,
    pub(crate) clock: Arc<FakeClock>,
}

impl Fake {
    pub(crate) async fn start() -> Self {
        Self {
            server: MockServer::start().await,
            clock: Arc::new(FakeClock {
                start: Instant::now(),
                elapsed: Mutex::default(),
                sleeps: Mutex::default(),
            }),
        }
    }

    pub(crate) fn environment(&self) -> Environment {
        scryer_outbound_http::install_default_rustls_provider();
        Environment {
            http: reqwest::Client::builder()
                .no_proxy()
                .build()
                .expect("test http client"),
            token_url: format!("{}/token", self.server.uri()),
            api_base_url: format!("{}/drive/v3", self.server.uri()),
            clock: self.clock.clone(),
            jitter: Arc::new(FixedJitter),
            before_dispatch: None,
        }
    }

    /// A client whose API calls go elsewhere; tokens still come from here.
    pub(crate) fn client_for_api(&self, api_base_url: String) -> DriveClient {
        let mut environment = self.environment();
        environment.api_base_url = api_base_url;
        let credential = ServiceAccountCredential::from_json(&key_file("x")).expect("credential");
        DriveClient::with_environment(credential, DriveClientConfig::default(), environment)
            .expect("client")
    }

    pub(crate) fn client(&self) -> DriveClient {
        let credential =
            ServiceAccountCredential::from_json(&key_file("https://ignored.invalid/token"))
                .expect("credential");
        DriveClient::with_environment(credential, DriveClientConfig::default(), self.environment())
            .expect("client")
    }

    /// Issues `tok-1`, then `tok-2`, and so on, expecting `times` requests.
    pub(crate) async fn tokens(&self, times: u64) {
        for number in 1..=times {
            Mock::given(method("POST"))
                .and(path("/token"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "access_token": format!("tok-{number}"),
                    "expires_in": 3600,
                })))
                .up_to_n_times(1)
                .expect(1)
                .mount(&self.server)
                .await;
        }
    }

    pub(crate) async fn requests_to(&self, request_path: &str) -> Vec<wiremock::Request> {
        self.server
            .received_requests()
            .await
            .expect("recording")
            .into_iter()
            .filter(|request| request.url.path() == request_path)
            .collect()
    }
}

/// A bare HTTP server for what the mock cannot do: cut a body short, or hold
/// answers back. `answer` receives the request head and returns the raw reply.
/// Returns the API base URL.
pub(crate) async fn raw_api<F, Fut>(answer: F) -> String
where
    F: Fn(String) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = String> + Send,
{
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let address = listener.local_addr().expect("address");
    let answer = Arc::new(answer);
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let answer = answer.clone();
            tokio::spawn(async move {
                let mut head = Vec::new();
                let mut chunk = [0_u8; 1024];
                while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                    match stream.read(&mut chunk).await {
                        Ok(0) | Err(_) => return,
                        Ok(read) => head.extend_from_slice(&chunk[..read]),
                    }
                }
                let reply = answer(String::from_utf8_lossy(&head).into_owned()).await;
                let _ = stream.write_all(reply.as_bytes()).await;
                let _ = stream.shutdown().await;
            });
        }
    });
    format!("http://{address}/drive/v3")
}

/// A complete reply that closes the connection.
pub(crate) fn raw_reply(status: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

pub(crate) fn item(id: &str, name: &str, kind: &str) -> Value {
    let mime = match kind {
        "folder" => "application/vnd.google-apps.folder",
        "shortcut" => "application/vnd.google-apps.shortcut",
        _ => "video/x-matroska",
    };
    json!({"id": id, "name": name, "mimeType": mime, "parents": ["root"],
           "capabilities": {"canListChildren": true}})
}

pub(crate) fn google_error(status: u16, reason: &str) -> ResponseTemplate {
    ResponseTemplate::new(status).set_body_json(json!({
        "error": {
            "code": status,
            // Misleading on purpose: only `reason` may be read.
            "message": "rateLimitExceeded dailyLimitExceeded",
            "errors": [{"reason": reason}],
        }
    }))
}

mod oauth;
