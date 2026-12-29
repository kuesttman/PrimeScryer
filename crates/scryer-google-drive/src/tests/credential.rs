use aws_lc_rs::signature::{RSA_PKCS1_2048_8192_SHA256, UnparsedPublicKey};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::{Value, json};

use super::{KEY, key_file};
use crate::client::{API_BASE_URL, Environment, TOKEN_URL};
use crate::error::codes;
use crate::{DriveError, ServiceAccountCredential};

fn decode(part: &str) -> Value {
    serde_json::from_slice(&URL_SAFE_NO_PAD.decode(part).unwrap()).unwrap()
}

#[test]
fn assertion_is_rs256_signed_for_the_given_audience() {
    let credential = ServiceAccountCredential::from_json(&key_file("x")).unwrap();
    let assertion = credential
        .signed_assertion(TOKEN_URL, "scope-a", 100)
        .unwrap();
    let parts: Vec<&str> = assertion.split('.').collect();
    assert_eq!(parts.len(), 3);
    assert_eq!(decode(parts[0])["alg"], "RS256");
    assert_eq!(decode(parts[0])["kid"], "test-key-id");
    assert_eq!(
        decode(parts[1]),
        json!({"iss": "robot@example.invalid", "scope": "scope-a",
               "aud": TOKEN_URL, "iat": 100, "exp": 3700})
    );
    let signed = format!("{}.{}", parts[0], parts[1]);
    let public = aws_lc_rs::signature::KeyPair::public_key(&KEY.pair);
    UnparsedPublicKey::new(&RSA_PKCS1_2048_8192_SHA256, public.as_ref())
        .verify(
            signed.as_bytes(),
            &URL_SAFE_NO_PAD.decode(parts[2]).unwrap(),
        )
        .expect("valid signature");
}

#[test]
fn production_addresses_are_googles() {
    scryer_outbound_http::install_default_rustls_provider();
    let environment = Environment::official();
    assert_eq!(environment.token_url, "https://oauth2.googleapis.com/token");
    assert_eq!(environment.api_base_url, API_BASE_URL);
}

#[test]
fn debug_and_errors_never_show_the_key() {
    let credential = ServiceAccountCredential::from_json(&key_file("x")).unwrap();
    let shown = format!("{credential:?} {credential:#?}");
    assert!(!shown.contains(&KEY.secret[..24]), "{shown}");
    assert!(!shown.contains("robot@"), "{shown}");

    let mut broken = vec![
        // The key where a string is expected, so a parser would quote it.
        format!(
            r#"{{"client_email": "{}", "private_key_id": 1}}"#,
            KEY.secret
        ),
        format!(r#"{{"private_key": "{}""#, KEY.secret),
        key_file("x").replace("BEGIN PRIVATE", "BEGIN OTHER"),
        "x".repeat(70 * 1024),
    ];
    broken.push(
        json!({"client_email": "a", "private_key_id": "b",
                       "private_key": KEY.secret})
        .to_string(),
    );
    for input in broken {
        let error = ServiceAccountCredential::from_json(&input).unwrap_err();
        assert_eq!(error, DriveError::CredentialInvalid);
        let shown = format!("{error} {error:?} {}", error.code());
        assert!(!shown.contains(&KEY.secret[..24]), "{shown}");
    }
}

#[test]
fn codes_are_distinct_screaming_snake_and_prefixed() {
    let mut seen = std::collections::HashSet::new();
    for code in codes::ALL.iter().chain(crate::write_codes::ALL) {
        assert!(seen.insert(code), "{code}");
        assert!(code.starts_with("DRIVE_"), "{code}");
        assert!(
            code.bytes().all(|b| b.is_ascii_uppercase() || b == b'_'),
            "{code}"
        );
    }
}

#[test]
fn the_stored_form_keeps_only_the_fields_in_use() {
    let uploaded = json!({
        "type": "service_account", "project_id": "proj", "client_id": "123",
        "client_email": "robot@example.invalid", "private_key_id": "k1",
        "private_key": KEY.pem, "token_uri": "https://attacker.invalid/token",
    })
    .to_string();

    let (credential, stored) =
        ServiceAccountCredential::from_json_with_stored_form(&uploaded).unwrap();

    assert_eq!(credential.project_id(), Some("proj"));
    assert_eq!(credential.private_key_id(), "k1");
    let kept: Value = serde_json::from_str(stored.expose()).unwrap();
    let mut names: Vec<&str> = kept
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "client_email",
            "private_key",
            "private_key_id",
            "project_id"
        ]
    );
    assert!(!format!("{stored:?}").contains(&KEY.secret[..24]));
    ServiceAccountCredential::from_json(stored.expose()).unwrap();
}

/// Both engines must store what is accepted, so metadata PostgreSQL would
/// refuse, or no real key has, is refused at the file.
#[test]
fn metadata_with_control_characters_or_absurd_length_is_refused() {
    let valid = json!({
        "project_id": "proj", "client_email": "robot@example.invalid",
        "private_key_id": "k1", "private_key": KEY.pem,
    });
    ServiceAccountCredential::from_json(&valid.to_string()).unwrap();
    for field in ["project_id", "client_email", "private_key_id"] {
        for value in ["a\u{0}b".to_owned(), "a\nb".to_owned(), "a".repeat(400)] {
            let mut file = valid.clone();
            file[field] = json!(value);
            let refused = ServiceAccountCredential::from_json(&file.to_string());
            assert_eq!(
                refused.err(),
                Some(DriveError::CredentialInvalid),
                "{field}"
            );
        }
    }
}
