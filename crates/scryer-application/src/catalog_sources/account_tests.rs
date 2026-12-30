use super::*;

#[test]
fn xtream_encodes_credentials_and_keeps_the_port_and_base_path() {
    let address = AccountAddress::Xtream {
        server: "https://example.com:8443/provider%20one/".to_owned().into(),
        username: "fake+user&é".to_owned().into(),
        password: "fake#pass=/".to_owned().into(),
    };
    let debug = format!("{address:?}");
    let (_, playlist) = address.into_url().unwrap();
    let url = url::Url::parse(playlist.expose_raw()).unwrap();
    assert_eq!(url.port(), Some(8443));
    assert_eq!(url.path(), "/provider%20one/get.php");
    assert_eq!(
        url.query_pairs().into_owned().collect::<Vec<_>>(),
        [
            ("username".into(), "fake+user&é".into()),
            ("password".into(), "fake#pass=/".into()),
            ("type".into(), "m3u_plus".into()),
            ("output".into(), "ts".into()),
        ]
    );
    assert_eq!(playlist.to_string(), "https://example.com:8443/…");
    let redacted = format!("{debug} {playlist:?}");
    assert!(!redacted.contains("fake+user"));
    assert!(!redacted.contains("fake#pass"));
    assert!(!redacted.contains("fake%2Buser"));
}

#[test]
fn invalid_xtream_server_errors_do_not_repeat_the_input() {
    let refusal = AccountAddress::Xtream {
        server: "https://example.com/?fake-secret".to_owned().into(),
        username: "fake-user".to_owned().into(),
        password: "fake-password".to_owned().into(),
    }
    .into_url()
    .unwrap_err();
    assert_eq!(refusal.reason(), refusal::ACCOUNT_INPUT_INVALID);
    assert!(!format!("{:?}", refusal.into_app_error()).contains("fake-"));
}

#[test]
fn query_redaction_preserves_the_parsers_ambiguous_authority_rule() {
    let raw = "https://example.invalid/get.php?mail=fixture@example.invalid";
    let url = SourceUrl::parse(raw).unwrap();
    assert_eq!(
        url.to_string(),
        primescryer_m3u::SecretUrl::new(raw).redacted()
    );
}
