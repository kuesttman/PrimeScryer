use super::*;

#[test]
fn xtream_encodes_credentials_and_keeps_the_port_and_base_path() {
    let address = AccountAddress::Xtream {
        server: "https://example.com:8443/provider%20one/".into(),
        username: "fake+user&é".into(),
        password: "fake#pass=/".into(),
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
    let redacted = format!("{debug} {playlist:?}");
    assert!(!redacted.contains("fake+user"));
    assert!(!redacted.contains("fake#pass"));
    assert!(!redacted.contains("fake%2Buser"));
}

#[test]
fn invalid_xtream_server_errors_do_not_repeat_the_input() {
    let refusal = AccountAddress::Xtream {
        server: "https://example.com/?fake-secret".into(),
        username: "fake-user".into(),
        password: "fake-password".into(),
    }
    .into_url()
    .unwrap_err();
    assert_eq!(refusal.reason(), refusal::ACCOUNT_INPUT_INVALID);
    assert!(!format!("{:?}", refusal.into_app_error()).contains("fake-"));
}
