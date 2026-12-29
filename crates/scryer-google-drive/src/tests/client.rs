use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::json;
use tokio::sync::{Barrier, oneshot};

use crate::client::Pause;
use wiremock::matchers::{header, method, path, query_param, query_param_is_missing};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::{Fake, KEY, google_error, item, key_file, raw_api, raw_reply};
use crate::{
    DriveClient, DriveClientConfig, DriveError, DriveItem, DriveItemKind, ServiceAccountCredential,
};

async fn mount_get(fake: &Fake, id: &str, response: ResponseTemplate, times: u64) {
    Mock::given(method("GET"))
        .and(path(format!("/drive/v3/files/{id}")))
        .respond_with(response)
        .up_to_n_times(times)
        .expect(times)
        .mount(&fake.server)
        .await;
}

fn ok_item() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "id": "f1", "name": "a.mkv", "mimeType": "video/x-matroska",
        "size": "5368709120", "md5Checksum": "abc", "parents": ["p"],
        "trashed": false, "capabilities": {"canRename": true, "canTrash": true}
    }))
}

#[tokio::test]
async fn get_item_reads_only_the_fields_in_use() {
    let fake = Fake::start().await;
    fake.tokens(1).await;
    Mock::given(method("GET"))
        .and(path("/drive/v3/files/f1"))
        .and(header("authorization", "Bearer tok-1"))
        .and(query_param("supportsAllDrives", "true"))
        .respond_with(ok_item())
        .expect(1)
        .mount(&fake.server)
        .await;

    let found = fake.client().get_item("f1").await.unwrap();

    assert_eq!(found.kind(), DriveItemKind::File);
    assert_eq!(found.size, Some(5_368_709_120));
    assert_eq!(found.md5.as_deref(), Some("abc"));
    assert!(found.capabilities.can_rename && found.capabilities.can_trash);
    assert!(!found.capabilities.can_delete);
    let url = fake.requests_to("/drive/v3/files/f1").await[0]
        .url
        .to_string();
    assert!(url.contains("md5Checksum") && !url.contains("webViewLink"));
}

#[tokio::test]
async fn a_read_requires_http_200_even_with_a_valid_response_body() {
    let fake = Fake::start().await;
    fake.tokens(1).await;
    let body = item("f1", "file.mkv", "file");
    mount_get(
        &fake,
        "f1",
        ResponseTemplate::new(201).set_body_json(body),
        1,
    )
    .await;

    assert_eq!(
        fake.client().get_item("f1").await.unwrap_err(),
        DriveError::ResponseInvalid,
    );
}

fn folder(id: &str) -> DriveItem {
    serde_json::from_value(item(id, id, "folder")).unwrap()
}

#[tokio::test]
async fn a_shared_drive_folder_is_listed_from_that_drive() {
    let fake = Fake::start().await;
    fake.tokens(1).await;
    Mock::given(path("/drive/v3/files"))
        .and(query_param("corpora", "drive"))
        .and(query_param("driveId", "d1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"files": []})))
        .expect(1)
        .mount(&fake.server)
        .await;
    let mut dir = folder("dir");
    dir.drive_id = Some("d1".to_string());

    fake.client()
        .list_folder_page(&dir, None, 10)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_folder_that_cannot_be_listed_is_not_an_empty_page() {
    let fake = Fake::start().await;
    fake.tokens(0).await;
    let mut dir = folder("dir");
    dir.capabilities.can_list_children = false;

    let error = fake
        .client()
        .list_folder_page(&dir, None, 10)
        .await
        .unwrap_err();

    assert_eq!(error.code(), "DRIVE_FOLDER_NOT_LISTABLE");
    assert!(fake.server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn folder_pages_follow_the_page_token() {
    let fake = Fake::start().await;
    fake.tokens(1).await;
    Mock::given(path("/drive/v3/files"))
        .and(query_param_is_missing("pageToken"))
        .and(query_param("q", "'dir' in parents and trashed = false"))
        .and(query_param("supportsAllDrives", "true"))
        .and(query_param("includeItemsFromAllDrives", "true"))
        .and(query_param("pageSize", "1000"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"files": [item("a", "a", "file")], "nextPageToken": "n2"})),
        )
        .expect(1)
        .mount(&fake.server)
        .await;
    Mock::given(path("/drive/v3/files"))
        .and(query_param("pageToken", "n2"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"files": [item("b", "b", "file")]})),
        )
        .expect(1)
        .mount(&fake.server)
        .await;
    let client = fake.client();

    let first = client
        .list_folder_page(&folder("dir"), None, 5000)
        .await
        .unwrap();
    let second = client
        .list_folder_page(&folder("dir"), first.next_page_token.as_deref(), 5000)
        .await
        .unwrap();

    assert_eq!(first.items[0].id, "a");
    assert_eq!(second.items[0].id, "b");
    assert_eq!(second.next_page_token, None);
}

#[tokio::test]
async fn an_incomplete_search_is_refused() {
    let fake = Fake::start().await;
    fake.tokens(1).await;
    Mock::given(path("/drive/v3/files"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"files": [], "incompleteSearch": true})),
        )
        .mount(&fake.server)
        .await;

    let error = fake
        .client()
        .list_folder_page(&folder("dir"), None, 10)
        .await
        .unwrap_err();

    assert_eq!(error, DriveError::ListingIncomplete);
}

#[tokio::test]
async fn shared_drive_and_start_page_token() {
    let fake = Fake::start().await;
    fake.tokens(1).await;
    Mock::given(path("/drive/v3/drives/d1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "d1", "name": "Films", "capabilities": {"canTrashChildren": true}
        })))
        .mount(&fake.server)
        .await;
    Mock::given(path("/drive/v3/changes/startPageToken"))
        .and(query_param("driveId", "d1"))
        .and(query_param("supportsAllDrives", "true"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"startPageToken": "991"})))
        .expect(1)
        .mount(&fake.server)
        .await;
    let client = fake.client();

    let drive = client.get_shared_drive("d1").await.unwrap();
    let token = client.start_page_token(Some("d1")).await.unwrap();

    assert_eq!(drive.name, "Films");
    assert!(drive.capabilities.can_trash_children);
    assert!(!drive.capabilities.can_delete_children);
    assert_eq!(token, "991");
}

#[tokio::test]
async fn ids_that_could_change_the_request_are_refused_before_sending() {
    let fake = Fake::start().await;
    fake.tokens(0).await;
    let client = fake.client();

    for id in ["", "../drives/x", "a'b", "a?b=1"] {
        assert_eq!(
            client.get_item(id).await.unwrap_err(),
            DriveError::RequestInvalid
        );
    }
    assert!(fake.server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn simultaneous_calls_share_one_token() {
    let fake = Fake::start().await;
    fake.tokens(1).await;
    mount_get(&fake, "f1", ok_item(), 3).await;
    let client = fake.client();

    let (a, b, c) = tokio::join!(
        client.get_item("f1"),
        client.get_item("f1"),
        client.get_item("f1")
    );

    assert!(a.is_ok() && b.is_ok() && c.is_ok());
}

#[tokio::test]
async fn the_token_is_renewed_before_it_expires() {
    let fake = Fake::start().await;
    fake.tokens(2).await;
    mount_get(&fake, "f1", ok_item(), 3).await;
    let client = fake.client();

    client.get_item("f1").await.unwrap();
    fake.clock.advance(Duration::from_secs(3600 - 301));
    client.get_item("f1").await.unwrap();
    fake.clock.advance(Duration::from_secs(1));
    client.get_item("f1").await.unwrap();

    let sent: Vec<_> = fake
        .requests_to("/drive/v3/files/f1")
        .await
        .iter()
        .map(|r| r.headers["authorization"].to_str().unwrap().to_string())
        .collect();
    assert_eq!(sent, ["Bearer tok-1", "Bearer tok-1", "Bearer tok-2"]);
}

/// The barrier holds every refusal until all three calls have sent the old
/// token, so none of them can start with the new one.
#[tokio::test]
async fn simultaneous_401s_renew_once() {
    let fake = Fake::start().await;
    fake.tokens(2).await;
    let barrier = Arc::new(Barrier::new(3));
    let sent = Arc::new(Mutex::new(Vec::new()));
    let seen = sent.clone();
    let api = raw_api(move |head| {
        let old = head.contains("Bearer tok-1");
        seen.lock()
            .unwrap()
            .push(if old { "tok-1" } else { "tok-2" });
        let barrier = barrier.clone();
        async move {
            if old {
                barrier.wait().await;
                raw_reply(
                    "401 Unauthorized",
                    r#"{"error":{"errors":[{"reason":"authError"}]}}"#,
                )
            } else {
                raw_reply(
                    "200 OK",
                    r#"{"id":"f1","name":"a","mimeType":"video/x-matroska"}"#,
                )
            }
        }
    })
    .await;
    let client = fake.client_for_api(api);

    let (a, b, c) = tokio::join!(
        client.get_item("f1"),
        client.get_item("f1"),
        client.get_item("f1")
    );

    assert!(a.is_ok() && b.is_ok() && c.is_ok(), "{a:?} {b:?} {c:?}");
    assert_eq!(
        *sent.lock().unwrap(),
        ["tok-1", "tok-1", "tok-1", "tok-2", "tok-2", "tok-2"]
    );
    assert_eq!(fake.requests_to("/token").await.len(), 2);
}

#[tokio::test]
async fn a_second_401_is_an_authentication_failure() {
    let fake = Fake::start().await;
    fake.tokens(2).await;
    mount_get(&fake, "f1", google_error(401, "authError"), 2).await;

    let error = fake.client().get_item("f1").await.unwrap_err();

    assert_eq!(error.code(), "DRIVE_AUTH_FAILED");
}

#[tokio::test]
async fn quota_that_passes_is_retried_with_growing_jittered_waits() {
    let fake = Fake::start().await;
    fake.tokens(1).await;
    mount_get(&fake, "f1", google_error(429, "rateLimitExceeded"), 1).await;
    mount_get(&fake, "f1", google_error(403, "userRateLimitExceeded"), 1).await;
    mount_get(&fake, "f1", google_error(503, "backendError"), 1).await;
    mount_get(&fake, "f1", ok_item(), 1).await;

    fake.client().get_item("f1").await.unwrap();

    assert_eq!(
        *fake.clock.sleeps.lock().unwrap(),
        [1250, 2250, 4250].map(Duration::from_millis)
    );
}

#[tokio::test]
async fn quota_that_does_not_pass_stops_after_eight_attempts() {
    let fake = Fake::start().await;
    fake.tokens(1).await;
    mount_get(&fake, "f1", google_error(403, "rateLimitExceeded"), 8).await;

    let error = fake.client().get_item("f1").await.unwrap_err();

    assert_eq!(error, DriveError::RateLimited { attempts: 8 });
    let sleeps = fake.clock.sleeps.lock().unwrap().clone();
    assert_eq!(sleeps.len(), 7);
    assert_eq!(sleeps[6], Duration::from_secs(64));
}

#[tokio::test]
async fn refusals_that_cannot_pass_are_not_retried() {
    let cases = [
        (
            403,
            "insufficientFilePermissions",
            "DRIVE_PERMISSION_DENIED",
        ),
        (404, "notFound", "DRIVE_ITEM_NOT_FOUND"),
        (400, "invalid", "DRIVE_REQUEST_INVALID"),
        (403, "dailyLimitExceeded", "DRIVE_DAILY_LIMIT_EXCEEDED"),
        (302, "moved", "DRIVE_RESPONSE_INVALID"),
    ];
    for (status, reason, code) in cases {
        let fake = Fake::start().await;
        fake.tokens(1).await;
        mount_get(&fake, "f1", google_error(status, reason), 1).await;

        let error = fake.client().get_item("f1").await.unwrap_err();

        assert_eq!(error.code(), code);
        assert!(fake.clock.sleeps.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn network_failures_are_retried_and_then_reported() {
    let fake = Fake::start().await;
    fake.tokens(1).await;
    let mut environment = fake.environment();
    // Nothing listens on port 1.
    environment.api_base_url = "http://127.0.0.1:1/drive/v3".to_string();
    let credential = ServiceAccountCredential::from_json(&key_file("x")).unwrap();
    let client =
        DriveClient::with_environment(credential, DriveClientConfig::default(), environment)
            .unwrap();

    let error = client.get_item("secretname").await.unwrap_err();

    assert_eq!(error, DriveError::Unavailable { attempts: 8 });
    assert!(!format!("{error} {error:?}").contains("secretname"));
}

#[tokio::test]
async fn a_refused_assertion_is_an_authentication_failure() {
    let fake = Fake::start().await;
    Mock::given(path("/token"))
        .respond_with(
            ResponseTemplate::new(400)
                .set_body_json(json!({"error": "invalid_grant", "error_description": "x"})),
        )
        .expect(1)
        .mount(&fake.server)
        .await;

    let error = fake.client().get_item("f1").await.unwrap_err();

    assert_eq!(error, DriveError::AuthFailed);
    assert!(!format!("{error} {error:?}").contains(&KEY.secret[..24]));
}

#[tokio::test]
async fn the_token_uri_of_the_file_is_never_used() {
    let fake = Fake::start().await;
    let attacker = MockServer::start().await;
    fake.tokens(1).await;
    mount_get(&fake, "f1", ok_item(), 1).await;
    let credential =
        ServiceAccountCredential::from_json(&key_file(&format!("{}/token", attacker.uri())))
            .unwrap();
    let client =
        DriveClient::with_environment(credential, DriveClientConfig::default(), fake.environment())
            .unwrap();

    client.get_item("f1").await.unwrap();

    assert!(attacker.received_requests().await.unwrap().is_empty());
    let form = String::from_utf8(fake.requests_to("/token").await[0].body.clone()).unwrap();
    assert!(!form.contains(&KEY.secret[..24]));
}

async fn token_endpoint_answers(fake: &Fake, response: ResponseTemplate) {
    Mock::given(path("/token"))
        .respond_with(response)
        .mount(&fake.server)
        .await;
}

#[tokio::test]
async fn simultaneous_callers_share_one_failed_renewal() {
    let fake = Fake::start().await;
    token_endpoint_answers(&fake, google_error(503, "backendError")).await;
    let client = fake.client();

    let (a, b, c) = tokio::join!(
        client.get_item("f1"),
        client.get_item("f1"),
        client.get_item("f1")
    );

    let error = a.unwrap_err();
    assert_eq!(error.code(), "DRIVE_UNAVAILABLE");
    assert_eq!(b.unwrap_err(), error);
    assert_eq!(c.unwrap_err(), error);
    let one_round = fake.requests_to("/token").await.len();
    assert_eq!(
        error,
        DriveError::Unavailable {
            attempts: one_round as u32
        }
    );

    // Whoever arrives afterwards tries again.
    client.get_item("f1").await.unwrap_err();
    assert_eq!(fake.requests_to("/token").await.len(), 2 * one_round);
}

#[tokio::test]
async fn a_renewal_gives_up_within_its_total_deadline() {
    let fake = Fake::start().await;
    token_endpoint_answers(&fake, google_error(503, "backendError")).await;

    fake.client().get_item("f1").await.unwrap_err();

    let waited: Duration = fake.clock.sleeps.lock().unwrap().iter().sum();
    assert!(waited < Duration::from_secs(60), "{waited:?}");
}

#[tokio::test]
async fn a_body_over_the_limit_is_final() {
    for status in [200, 403] {
        let fake = Fake::start().await;
        fake.tokens(1).await;
        let huge = vec![b' '; 8 * 1024 * 1024 + 1];
        mount_get(
            &fake,
            "f1",
            ResponseTemplate::new(status).set_body_bytes(huge),
            1,
        )
        .await;

        let error = fake.client().get_item("f1").await.unwrap_err();

        assert_eq!(error, DriveError::ResponseInvalid, "{status}");
    }
}

/// The reason is in the body: losing it must not turn a quota refusal into a
/// permission one.
#[tokio::test]
async fn an_error_body_cut_short_is_temporary() {
    let fake = Fake::start().await;
    fake.tokens(1).await;
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let api = raw_api(move |_| {
        let first = seen.fetch_add(1, Ordering::SeqCst) == 0;
        async move {
            if first {
                "HTTP/1.1 403 Forbidden\r\nContent-Length: 100\r\nConnection: close\r\n\r\n{"
                    .to_string()
            } else {
                raw_reply(
                    "200 OK",
                    r#"{"id":"f1","name":"a","mimeType":"video/x-matroska"}"#,
                )
            }
        }
    })
    .await;

    let found = fake.client_for_api(api).get_item("f1").await;

    assert_eq!(found.unwrap().id, "f1");
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn a_token_lifetime_that_makes_no_sense_is_refused() {
    for expires_in in [0, 86_401, u64::MAX] {
        let fake = Fake::start().await;
        token_endpoint_answers(
            &fake,
            ResponseTemplate::new(200)
                .set_body_json(json!({"access_token": "t", "expires_in": expires_in})),
        )
        .await;

        let error = fake.client().get_item("f1").await.unwrap_err();

        assert_eq!(error, DriveError::ResponseInvalid, "{expires_in}");
    }
}

#[tokio::test]
async fn shared_drives_are_listed_a_page_at_a_time() {
    let fake = Fake::start().await;
    fake.tokens(1).await;
    Mock::given(path("/drive/v3/drives"))
        .and(query_param("pageSize", "100"))
        .and(query_param("pageToken", "p2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "drives": [{"id": "d1", "name": "Films",
                        "capabilities": {"canRename": true}}],
            "nextPageToken": "p3"
        })))
        .expect(1)
        .mount(&fake.server)
        .await;

    let page = fake
        .client()
        .list_shared_drives_page(Some("p2"), 500)
        .await
        .unwrap();

    assert!(page.drives[0].capabilities.can_rename);
    assert_eq!(page.next_page_token.as_deref(), Some("p3"));
}

#[tokio::test]
async fn only_folders_are_listed_for_browsing() {
    let fake = Fake::start().await;
    fake.tokens(1).await;
    Mock::given(path("/drive/v3/files"))
        .and(query_param(
            "q",
            "'dir' in parents and mimeType = 'application/vnd.google-apps.folder' and trashed = false",
        ))
        .and(query_param("orderBy", "name_natural"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"files": []})))
        .expect(1)
        .mount(&fake.server)
        .await;

    fake.client()
        .list_child_folders_page(&folder("dir"), None, 100)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_retired_client_asks_for_no_token() {
    let fake = Fake::start().await;
    let client = fake.client();

    client.retire();

    let refused = client.get_item("item1").await.unwrap_err();
    assert_eq!(refused, DriveError::CredentialInvalid);
    assert!(fake.requests_to("/token").await.is_empty());
}

#[tokio::test]
async fn authenticating_asks_for_a_new_token_every_time() {
    let fake = Fake::start().await;
    fake.tokens(2).await;
    let client = fake.client();

    client.authenticate().await.unwrap();
    client.authenticate().await.unwrap();

    assert_eq!(fake.requests_to("/token").await.len(), 2);
}

#[tokio::test]
async fn authenticating_reports_a_key_google_no_longer_accepts() {
    let fake = Fake::start().await;
    fake.tokens(1).await;
    let client = fake.client();
    client.authenticate().await.unwrap();
    token_endpoint_answers(
        &fake,
        ResponseTemplate::new(400).set_body_json(json!({"error": "invalid_grant"})),
    )
    .await;

    // The token still held would pass; a new assertion does not.
    let refused = client.authenticate().await.unwrap_err();
    assert_eq!(refused, DriveError::AuthFailed);
}

/// An answer that is sent only when the test says so.
struct Held {
    url: String,
    reached: oneshot::Receiver<()>,
    release: oneshot::Sender<()>,
    calls: Arc<AtomicUsize>,
}

async fn held(body: &'static str) -> Held {
    let (reached_tx, reached) = oneshot::channel();
    let (release, released) = oneshot::channel();
    let reached_tx = Arc::new(Mutex::new(Some(reached_tx)));
    let released = Arc::new(Mutex::new(Some(released)));
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let url = raw_api(move |_| {
        seen.fetch_add(1, Ordering::SeqCst);
        let reached = reached_tx.lock().unwrap().take();
        let released = released.lock().unwrap().take();
        async move {
            if let Some(reached) = reached {
                let _ = reached.send(());
            }
            if let Some(released) = released {
                let _ = released.await;
            }
            raw_reply("200 OK", body)
        }
    })
    .await;
    Held {
        url,
        reached,
        release,
        calls,
    }
}

/// Only turns a step that never happens into a failure.
async fn within<T>(step: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(60), step)
        .await
        .expect("the step happens")
}

#[tokio::test]
async fn retiring_a_client_ends_the_request_waiting_on_drive() {
    let fake = Fake::start().await;
    fake.tokens(1).await;
    let api = held(r#"{"id":"f1","name":"a","mimeType":"video/x-matroska"}"#).await;
    let client = Arc::new(fake.client_for_api(api.url));
    let running = client.clone();
    let first = tokio::spawn(async move { running.get_item("f1").await });

    within(api.reached).await.unwrap();
    client.retire();
    // The answer is still held: nothing waits for it.
    let ended = within(first).await.unwrap().unwrap_err();
    let refused = within(client.get_item("f1")).await.unwrap_err();

    assert_eq!(ended, DriveError::CredentialInvalid);
    assert_eq!(refused, DriveError::CredentialInvalid);
    assert_eq!(api.calls.load(Ordering::SeqCst), 1);
    drop(api.release);
}

fn pausing_client(fake: &Fake) -> (Arc<DriveClient>, Arc<Pause>) {
    let pause = Arc::new(Pause::default());
    let mut environment = fake.environment();
    environment.before_dispatch = Some(pause.clone());
    let client = DriveClient::with_environment(
        ServiceAccountCredential::from_json(&key_file("x")).unwrap(),
        DriveClientConfig::default(),
        environment,
    )
    .unwrap();
    (Arc::new(client), pause)
}

#[tokio::test]
async fn a_read_is_not_handed_to_the_transport_after_retirement() {
    let fake = Fake::start().await;
    fake.tokens(1).await;
    let (client, pause) = pausing_client(&fake);
    within(client.authenticate()).await.unwrap();
    pause.armed.store(true, Ordering::SeqCst);
    let running = client.clone();
    let read = tokio::spawn(async move { running.get_item("f1").await });

    within(pause.reached.notified()).await;
    client.retire();
    pause.release.notify_one();
    let refused = within(read).await.unwrap().unwrap_err();

    assert_eq!(refused, DriveError::CredentialInvalid);
    assert!(fake.requests_to("/drive/v3/files/f1").await.is_empty());
}

#[tokio::test]
async fn a_token_request_is_not_handed_to_the_transport_after_retirement() {
    let fake = Fake::start().await;
    fake.tokens(0).await;
    let (client, pause) = pausing_client(&fake);
    pause.armed.store(true, Ordering::SeqCst);
    let running = client.clone();
    let asking = tokio::spawn(async move { running.authenticate().await });

    within(pause.reached.notified()).await;
    client.retire();
    pause.release.notify_one();
    let refused = within(asking).await.unwrap().unwrap_err();

    assert_eq!(refused, DriveError::CredentialInvalid);
    assert!(fake.requests_to("/token").await.is_empty());
}

#[tokio::test]
async fn a_token_that_arrives_after_retirement_is_discarded() {
    let fake = Fake::start().await;
    let token = held(r#"{"access_token":"late","expires_in":3600}"#).await;
    let mut environment = fake.environment();
    environment.token_url = token.url.replace("/drive/v3", "/token");
    let client = Arc::new(
        DriveClient::with_environment(
            ServiceAccountCredential::from_json(&key_file("x")).unwrap(),
            DriveClientConfig::default(),
            environment,
        )
        .unwrap(),
    );
    let running = client.clone();
    let first = tokio::spawn(async move { running.get_item("f1").await });

    within(token.reached).await.unwrap();
    client.retire();
    token.release.send(()).unwrap();
    let refused = within(first).await.unwrap().unwrap_err();

    assert_eq!(refused, DriveError::CredentialInvalid);
    assert!(fake.requests_to("/drive/v3/files/f1").await.is_empty());
}

#[tokio::test]
async fn a_rate_limit_answered_within_the_budget_is_what_is_reported() {
    // Only rate limits, then a rate limit followed by failures of the service.
    for after in [429, 503] {
        let fake = Fake::start().await;
        fake.tokens(1).await;
        mount_get(&fake, "f1", google_error(429, "rateLimitExceeded"), 1).await;
        let rest = google_error(after, "rateLimitExceeded");
        Mock::given(method("GET"))
            .and(path("/drive/v3/files/f1"))
            .respond_with(rest)
            .mount(&fake.server)
            .await;

        let error = fake
            .client()
            .get_item_within("f1", Duration::from_secs(60))
            .await
            .unwrap_err();

        assert!(
            matches!(error, DriveError::RateLimited { .. }),
            "{after}: {error:?}"
        );
        let waited: Duration = fake.clock.sleeps.lock().unwrap().iter().sum();
        assert!(waited < Duration::from_secs(60), "{waited:?}");
    }
}
