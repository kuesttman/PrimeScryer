use aws_lc_rs::digest::{SHA256, digest};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use reqwest::Url;
use serde_json::json;
use wiremock::matchers::{header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::client::Environment;
use crate::oauth::{Authorization, OAuthClient};
use crate::{DriveClient, DriveError, DriveScope, OAuthScope};

const STATE: &str = "test-state";

#[tokio::test]
async fn renewal_distinguishes_an_invalid_client_from_an_unexpected_scope() {
    let server = MockServer::start().await;
    for (reply, expected) in [
        (
            ResponseTemplate::new(401).set_body_json(json!({"error": "invalid_client"})),
            DriveError::OAuthClientInvalid,
        ),
        (
            ResponseTemplate::new(200).set_body_json(json!({
                "access_token": "synthetic-access-token",
                "expires_in": 3600,
                "scope": "https://www.googleapis.com/auth/drive",
                "token_type": "Bearer",
            })),
            DriveError::OAuthScopeMismatch,
        ),
    ] {
        let mock = Mock::given(method("POST"))
            .and(path("/token"))
            .respond_with(reply)
            .expect(1)
            .mount_as_scoped(&server)
            .await;
        let credential = OAuthClient::from_stored(
            r#"{"client":{"client_id":"test-app","client_secret":"synthetic-client-secret","redirect_uri":"http://localhost"},"refresh_token":"synthetic-refresh-token"}"#,
        )
        .unwrap();
        let client = DriveClient::for_oauth_in(
            credential,
            Environment {
                token_url: format!("{}/token", server.uri()),
                ..Environment::official()
            },
        );
        assert_eq!(client.authenticate().await.unwrap_err(), expected);
        drop(mock);
    }
}

fn authorization() -> (String, Authorization) {
    Authorization::begin(
        &json!({
            "installed": {
                "client_id": "test-app",
                "client_secret": "synthetic-client-secret",
                "token_uri": "https://ignored.example.invalid"
            }
        })
        .to_string(),
        STATE,
        None,
    )
    .unwrap()
}

#[test]
fn authorization_uses_loopback_pkce_and_the_exact_readonly_scope() {
    let scope = DriveScope::Readonly.url();
    let (link, authorization) = authorization();
    let url = Url::parse(&link).unwrap();
    let params: std::collections::HashMap<_, _> = url.query_pairs().collect();
    assert_eq!(url.host_str(), Some("accounts.google.com"));
    for (key, value) in [
        ("state", STATE),
        ("redirect_uri", "http://localhost"),
        ("scope", scope),
        ("code_challenge_method", "S256"),
        ("access_type", "offline"),
        ("prompt", "consent"),
    ] {
        assert_eq!(params[key], value);
    }
    assert_eq!(params["code_challenge"].len(), 43);
    assert!(!link.contains("synthetic-client-secret"));
    for callback in [
        "http://localhost/?code=value&state=wrong",
        "http://localhost/?code=value&state=test-state&state=bad",
        "http://localhost/?code=value&state=test-state&iss=https://other.invalid",
        "http://elsewhere.invalid/?code=value&state=test-state",
    ] {
        assert_eq!(
            authorization.code(STATE, callback).unwrap_err(),
            DriveError::OAuthStateInvalid
        );
    }
    for callback in [
        "http://localhost/?code=value&state=test-state&scope=https://www.googleapis.com/auth/drive",
        "http://localhost/?code=value&state=test-state&scope=",
    ] {
        assert_eq!(
            authorization.code(STATE, callback).unwrap_err(),
            DriveError::OAuthScopeMismatch
        );
    }
    assert_eq!(
        authorization.code(STATE, "http://localhost/?code=sample%2Fcode&state=test-state&iss=https://accounts.google.com").unwrap(),
        "sample/code"
    );
    assert_eq!(
        authorization.code(STATE, "sample/code").unwrap(),
        "sample/code"
    );
}

#[tokio::test]
async fn exchange_refuses_missing_or_extra_scopes_and_redacts_provider_errors() {
    let server = MockServer::start().await;
    let environment = Environment {
        token_url: format!("{}/token", server.uri()),
        ..Environment::official()
    };
    let (_, authorization) = authorization();
    let readonly = DriveScope::Readonly.url();
    let extra_scope = format!("{readonly} https://www.googleapis.com/auth/drive");
    for scope in [
        None,
        Some(""),
        Some("https://www.googleapis.com/auth/drive.metadata.readonly"),
        Some(extra_scope.as_str()),
    ] {
        let reply = json!({
            "access_token": "synthetic-access-token",
            "refresh_token": "synthetic-refresh-token",
            "expires_in": 3600,
            "scope": scope,
            "token_type": "Bearer",
        });
        let mock = Mock::given(method("POST"))
            .and(path("/token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(reply))
            .expect(1)
            .mount_as_scoped(&server)
            .await;
        let result = authorization
            .exchange(&environment, STATE, "synthetic-code")
            .await;
        assert!(matches!(result, Err(DriveError::OAuthScopeMismatch)));
        drop(mock);
    }
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(ResponseTemplate::new(400).set_body_json(json!({
            "error": "invalid_grant",
            "error_description": "synthetic-code synthetic-client-secret synthetic-refresh-token",
        })))
        .expect(1)
        .mount(&server)
        .await;
    let credential = OAuthClient::from_stored(
        r#"{"client":{"client_id":"test-app","client_secret":"synthetic-client-secret","redirect_uri":"http://localhost"},"refresh_token":"synthetic-refresh-token"}"#,
    ).unwrap();
    let client = DriveClient::for_oauth_in(credential, environment);
    let error = client.authenticate().await.unwrap_err();
    assert_eq!(error, DriveError::OAuthRevoked);
    assert!(!format!("{error:?} {error}").contains("synthetic"));
}

// RFC 7636 fixes SHA-256 for the PKCE S256 challenge.
#[allow(clippy::disallowed_methods)]
#[tokio::test]
async fn a_web_client_exchanges_the_pkce_code_and_returns_only_the_sealable_credential() {
    let server = MockServer::start().await;
    let environment = Environment {
        token_url: format!("{}/token", server.uri()),
        api_base_url: format!("{}/drive/v3", server.uri()),
        ..Environment::official()
    };
    let callback = "http://localhost:1234/return";
    let (link, authorization) = Authorization::begin(
        &json!({
            "web": {
                "client_id": "test-app",
                "client_secret": "synthetic-client-secret",
                "redirect_uris": ["https://ignored.invalid", callback],
            }
        })
        .to_string(),
        STATE,
        None,
    )
    .unwrap();
    let url = Url::parse(&link).unwrap();
    let params = url
        .query_pairs()
        .collect::<std::collections::HashMap<_, _>>();
    assert_eq!(params["redirect_uri"], callback);

    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": "synthetic-access-token",
            "refresh_token": "synthetic-refresh-token",
            "scope": DriveScope::Readonly.url(),
            "expires_in": 3600,
            "token_type": "Bearer",
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/drive/v3/about"))
        .and(query_param("fields", "user(emailAddress,permissionId)"))
        .and(header("authorization", "Bearer synthetic-access-token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "user": { "emailAddress": "user@example.invalid", "permissionId": "identity" }
        })))
        .expect(1)
        .mount(&server)
        .await;

    let connected = authorization
        .connect_with(
            &format!("{callback}?code=synthetic-code&state={STATE}"),
            STATE,
            &environment,
        )
        .await
        .unwrap();
    let (email, identity, to_seal) = connected.into_parts();
    assert_eq!(email, "user@example.invalid");
    assert_eq!(identity, "identity");
    assert!(to_seal.contains("synthetic-refresh-token"));
    assert!(to_seal.contains("synthetic-client-secret"));
    assert!(!to_seal.contains("synthetic-access-token"));
    assert!(!to_seal.contains("synthetic-code"));

    let requests = server.received_requests().await.unwrap();
    let request = requests
        .iter()
        .find(|request| request.url.path() == "/token")
        .unwrap();
    let form = Url::parse(&format!(
        "http://localhost/?{}",
        String::from_utf8_lossy(&request.body)
    ))
    .unwrap();
    let sent = form
        .query_pairs()
        .collect::<std::collections::HashMap<_, _>>();
    assert_eq!(sent["grant_type"], "authorization_code");
    assert_eq!(sent["redirect_uri"], callback);
    assert_eq!(sent["code"], "synthetic-code");
    assert_eq!(
        URL_SAFE_NO_PAD.encode(digest(&SHA256, sent["code_verifier"].as_bytes())),
        params["code_challenge"].as_ref(),
    );
}

#[tokio::test]
async fn write_consent_requires_the_exact_write_scope_in_the_token_answer() {
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        let server = MockServer::start().await;
        let environment = Environment {
            token_url: format!("{}/token", server.uri()),
            ..Environment::official()
        };
        let stored = r#"{"client":{"client_id":"test-app","client_secret":"synthetic-secret","redirect_uri":"http://localhost"},"refresh_token":"synthetic-refresh"}"#;
        let (url, pending) =
            Authorization::resume_with_scope(stored, STATE, None, OAuthScope::Write).unwrap();
        assert_eq!(
            Url::parse(&url).unwrap().query_pairs().find(|(key, _)| key == "scope").unwrap().1,
            DriveScope::Full.url(),
        );
        let sealed = pending.for_sealing().unwrap();
        let pending = Authorization::from_sealed_text(&sealed).unwrap();
        let full = DriveScope::Full.url();
        let readonly = DriveScope::Readonly.url();
        let extra = format!("{full} {readonly}");
        let repeated = format!("{full} {full}");
        for (scope, accepted) in [
            (Some(readonly), false),
            (Some(extra.as_str()), false),
            (Some(repeated.as_str()), false),
            (None, false),
            (Some(full), true),
        ] {
            let mock = Mock::given(method("POST"))
                .and(path("/token"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "access_token": "synthetic-access",
                    "expires_in": 3600,
                    "scope": scope,
                    "token_type": "Bearer",
                })))
                .expect(1)
                .mount_as_scoped(&server)
                .await;
            let result = pending.exchange(&environment, STATE, "synthetic-code").await;
            if accepted {
                assert!(result.is_ok());
            } else {
                assert!(matches!(result, Err(DriveError::OAuthScopeMismatch)));
            }
            drop(mock);
        }
    })
    .await
    .expect("write consent scope checks complete");
}
