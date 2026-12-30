use std::collections::{HashSet, VecDeque};

use async_trait::async_trait;
use grammers_mtsender::InvocationError;
use grammers_session::Session;
use grammers_tl_types as tl;
use tokio::sync::mpsc;

use super::*;
use crate::rpc::{Action, Outcome, Rpc};
use crate::session::Store;

struct Script {
    steps: VecDeque<(&'static str, Result<Outcome>)>,
    store: Store,
}

#[async_trait]
impl Rpc for Script {
    fn store(&self) -> &Store {
        &self.store
    }

    fn unix_time(&self) -> i32 {
        1_000
    }

    async fn auth(&mut self, action: Action<'_>) -> Result<Outcome> {
        let (expected, result) = self.steps.pop_front().expect("unexpected call");
        let name = match action {
            Action::Export => "export",
            Action::Import(token) => {
                assert_eq!(self.store.home_dc_id().unwrap(), 4);
                assert_eq!(token, b"transfer");
                "import"
            }
            Action::Send(phone) => {
                assert_eq!(phone, "synthetic");
                "send"
            }
            Action::Confirm(phone, hash, code) => {
                assert_eq!((phone, hash, code), ("synthetic", "hash", "12345"));
                "confirm"
            }
            Action::Password(value) => {
                assert_eq!(value, "password");
                "password"
            }
            Action::Logout => "logout",
        };
        assert_eq!(name, expected);
        result
    }

    async fn dialogs(
        &mut self,
        _: tl::functions::messages::GetDialogs,
    ) -> Result<tl::enums::messages::Dialogs> {
        panic!("unexpected dialogs")
    }

    async fn counters(
        &mut self,
        _: tl::functions::messages::GetSearchCounters,
    ) -> Result<Vec<tl::enums::messages::SearchCounter>> {
        panic!("unexpected counters")
    }

    async fn search(
        &mut self,
        _: tl::functions::messages::Search,
    ) -> Result<tl::enums::messages::Messages> {
        panic!("unexpected search")
    }
}

fn script(
    steps: impl IntoIterator<Item = (&'static str, Result<Outcome>)>,
) -> (Telegram, mpsc::Sender<UpdatesLike>) {
    let (tx, rx) = mpsc::channel(2);
    let rpc = Script {
        steps: steps.into_iter().collect(),
        store: Store::default(),
    };
    (Telegram::new(Box::new(rpc), rx, LoginState::Idle), tx)
}

fn rpc_error(code: i32, name: &str) -> Error {
    InvocationError::Rpc(
        tl::types::RpcError {
            error_code: code,
            error_message: name.into(),
        }
        .into(),
    )
    .into()
}

fn qr() -> Result<Outcome> {
    Ok(Outcome::Qr {
        token: Secret::new(vec![251, 255]),
        expires_at: 1_030,
    })
}

#[tokio::test(start_paused = true)]
async fn qr_renews_before_expiry_then_migrates_on_scan_and_requires_password() {
    let (mut client, updates) = script([
        ("export", qr()),
        ("export", qr()),
        (
            "export",
            Ok(Outcome::Migrate(4, Secret::new(b"transfer".to_vec()))),
        ),
        ("import", Err(rpc_error(401, "SESSION_PASSWORD_NEEDED"))),
        ("password", Ok(Outcome::Authorized)),
        ("logout", Ok(Outcome::LoggedOut)),
    ]);
    let cancel = CancellationToken::new();
    client.start_qr(&cancel).await.unwrap();
    let LoginState::Qr { url, .. } = client.state() else {
        panic!()
    };
    assert_eq!(url.expose(), "tg://login?token=-_8");
    let start = Instant::now();
    client.advance_qr(&cancel).await.unwrap();
    let renewal = start.elapsed();
    assert!((Duration::from_secs(25)..Duration::from_secs(30)).contains(&renewal));
    updates
        .try_send(UpdatesLike::Updates(tl::enums::Updates::UpdateShort(
            tl::types::UpdateShort {
                update: tl::enums::Update::LoginToken,
                date: 1,
            },
        )))
        .unwrap();
    client.advance_qr(&cancel).await.unwrap();
    assert_eq!(start.elapsed(), renewal);
    assert!(matches!(client.state(), LoginState::Password));
    client.password(secret("password"), &cancel).await.unwrap();
    assert!(matches!(client.state(), LoginState::Authorized));
    client.logout(&cancel).await.unwrap();
    assert!(matches!(client.state(), LoginState::LoggedOut));
    assert!(matches!(client.export_session(), Err(Error::InvalidState)));
}

#[tokio::test]
async fn expired_code_drops_the_challenge_and_allows_a_new_login() {
    let (mut client, _) = script([
        ("send", Ok(Outcome::Sent(secret("hash")))),
        ("confirm", Err(rpc_error(400, "PHONE_CODE_EXPIRED"))),
        ("export", Ok(Outcome::Authorized)),
    ]);
    let cancel = CancellationToken::new();
    client
        .request_code(secret("synthetic"), &cancel)
        .await
        .unwrap();
    assert_eq!(
        client.confirm(secret("12345"), &cancel).await,
        Err(Error::CodeExpired)
    );
    assert!(matches!(client.state(), LoginState::Idle));
    client.start_qr(&cancel).await.unwrap();
    assert!(matches!(client.state(), LoginState::Authorized));
}

#[tokio::test]
async fn migration_rejects_unknown_dc_before_import() {
    let (mut client, _) = script([("export", Ok(Outcome::Migrate(99, Secret::new(vec![1]))))]);
    assert_eq!(
        client.start_qr(&CancellationToken::new()).await,
        Err(Error::InvalidResponse)
    );
    client.cancel();
    assert!(matches!(client.state(), LoginState::Cancelled));
    assert!(client.rpc.is_none());
}

fn secret(value: &str) -> Secret<String> {
    Secret::new(value.to_owned())
}

#[tokio::test]
async fn phone_code_and_password_can_be_retried_without_resending() {
    let (mut client, _) = script([
        ("send", Err(rpc_error(303, "PHONE_MIGRATE_4"))),
        ("send", Ok(Outcome::Sent(secret("hash")))),
        ("confirm", Err(rpc_error(400, "PHONE_CODE_INVALID"))),
        ("confirm", Err(rpc_error(401, "SESSION_PASSWORD_NEEDED"))),
        ("password", Err(rpc_error(400, "PASSWORD_HASH_INVALID"))),
        ("password", Ok(Outcome::Authorized)),
    ]);
    let cancel = CancellationToken::new();
    assert_eq!(
        client.confirm(secret("12345"), &cancel).await,
        Err(Error::InvalidState)
    );
    client
        .request_code(secret("synthetic"), &cancel)
        .await
        .unwrap();
    assert_eq!(
        client.confirm(secret("12345"), &cancel).await,
        Err(Error::InvalidCode)
    );
    client.confirm(secret("12345"), &cancel).await.unwrap();
    assert!(matches!(client.state(), LoginState::Password));
    assert_eq!(
        client.password(secret("password"), &cancel).await,
        Err(Error::InvalidPassword)
    );
    client.password(secret("password"), &cancel).await.unwrap();
    assert!(matches!(client.state(), LoginState::Authorized));
}

#[tokio::test(start_paused = true)]
async fn flood_wait_is_returned_without_sleep_or_retry() {
    let (mut client, _) = script([("export", Err(rpc_error(420, "FLOOD_WAIT_137")))]);
    let start = Instant::now();
    assert_eq!(
        client.start_qr(&CancellationToken::new()).await,
        Err(Error::FloodWait { seconds: 137 })
    );
    assert_eq!(start.elapsed(), Duration::ZERO);
}

#[tokio::test(start_paused = true)]
async fn cancellation_and_timeout_are_distinct() {
    let cancel = CancellationToken::new();
    let never = std::future::pending::<Result<()>>();
    assert_eq!(bounded(&cancel, never).await, Err(Error::Timeout));
    let (mut client, _updates) = script([("export", qr())]);
    client.start_qr(&cancel).await.unwrap();
    cancel.cancel();
    assert_eq!(client.advance_qr(&cancel).await, Err(Error::Cancelled));
    assert!(matches!(client.state(), LoginState::Cancelled));
}

#[tokio::test]
async fn session_restores_the_authorized_dc_and_key_only_and_checks_version() {
    let store = Store::default();
    store.set_home_dc_id(4).await.unwrap();
    let mut dc = store.dc_option(4).unwrap().unwrap();
    dc.auth_key = Some([91; 256]);
    store.set_dc_option(&dc).await.unwrap();
    let blob = store.export().unwrap();
    let restored = Store::import(&blob).unwrap();
    assert_eq!(restored.home_dc_id().unwrap(), 4);
    assert_eq!(restored.dc_option(4).unwrap(), Some(dc));
    assert_eq!(restored.export().unwrap().expose(), blob.expose());
    let credentials = Credentials::new(1234567, secret("synthetic")).unwrap();
    let client = Telegram::restore(credentials, Secret::new(blob.expose().clone())).unwrap();
    assert_eq!(client.export_session().unwrap().expose(), blob.expose());
    let mut bytes = blob.expose().clone();
    bytes[0] ^= 1;
    assert!(matches!(
        Store::import(&Secret::new(bytes)),
        Err(Error::InvalidSession)
    ));
    assert!(matches!(
        Store::import(&Secret::new(vec![])),
        Err(Error::InvalidSession)
    ));
}

#[test]
fn secrets_and_unknown_rpc_details_are_redacted() {
    let marker = "synthetic-sensitive";
    let credentials = Credentials::new(1234567, secret(marker)).unwrap();
    let error = rpc_error(400, marker);
    let state = LoginState::Code {
        phone: secret(marker),
        hash: secret(marker),
    };
    let blob = Secret::new(vec![91_u8; 256]);
    let text = format!("{credentials:?} {state:?} {blob:?} {error:?} {error}");
    for forbidden in [marker, "1234567", "91, 91"] {
        assert!(!text.contains(forbidden));
    }
}

#[test]
fn codes_are_unique_and_namespaced() {
    assert_eq!(
        codes::ALL.iter().collect::<HashSet<_>>().len(),
        codes::ALL.len()
    );
    for code in codes::ALL {
        assert!(code.starts_with("TELEGRAM_"));
        assert!(
            code.bytes()
                .all(|b| b.is_ascii_uppercase() || b == b'_' || b.is_ascii_digit())
        );
    }
}

#[test]
fn private_bot_and_self_peers_are_never_channels_even_with_colliding_ids() {
    use grammers_session::types::PeerId;

    let group = PeerId::chat(7).unwrap();
    let chat = tl::types::Chat {
        creator: false,
        left: false,
        deactivated: false,
        call_active: false,
        call_not_empty: false,
        noforwards: true,
        id: 7,
        title: "Example".into(),
        photo: tl::enums::ChatPhoto::Empty,
        participants_count: 5,
        date: 1,
        version: 1,
        migrated_to: None,
        admin_rights: None,
        default_banned_rights: None,
    };
    let peers = [
        PeerId::user(7).unwrap(),
        group,
        PeerId::user(8).unwrap(),
        PeerId::user(9).unwrap(),
    ];
    let page = read::project(
        peers.into_iter().map(|id| (id, 10)),
        vec![chat.into()],
        vec![tl::types::UserEmpty { id: 9 }.into()],
        vec![
            tl::types::MessageService {
                out: false,
                mentioned: false,
                media_unread: false,
                reactions_are_possible: false,
                silent: false,
                post: false,
                legacy: false,
                id: 10,
                from_id: None,
                peer_id: group.into(),
                saved_peer_id: None,
                reply_to: None,
                date: 123,
                action: tl::enums::MessageAction::Empty,
                reactions: None,
                ttl_period: None,
            }
            .into(),
        ],
        true,
    )
    .unwrap();
    assert_eq!(page.channels.len(), 1);
    assert_eq!(page.channels[0].id(), -7);
    assert_eq!(page.channels[0].kind, ChannelKind::Group);
    assert!(page.channels[0].restricted);
    assert_eq!(page.channels[0].last_message_at, Some(123));
    assert!(
        page.next.is_some(),
        "a private last peer must still advance pagination"
    );
}

#[test]
fn counters_are_matched_by_filter_and_not_position() {
    use tl::enums::MessagesFilter::{InputMessagesFilterDocument, InputMessagesFilterVideo};
    let counts = read::counts(vec![
        tl::types::messages::SearchCounter {
            inexact: true,
            filter: InputMessagesFilterDocument,
            count: 11,
        }
        .into(),
        tl::types::messages::SearchCounter {
            inexact: false,
            filter: InputMessagesFilterVideo,
            count: 7,
        }
        .into(),
    ])
    .unwrap();
    assert_eq!(
        (counts.videos, counts.documents, counts.inexact),
        (7, 11, true)
    );
    assert_eq!(read::counts(vec![]), Err(Error::InvalidResponse));
}

#[test]
fn sample_is_recent_unique_and_bounded_by_characters() {
    let rows = (1..=40)
        .chain([40])
        .map(|id| (id, FileSample::new(format!("{id}.mkv"), &"é".repeat(321))))
        .collect();
    let result = read::recent(rows);
    assert_eq!(result.len(), 30);
    assert_eq!(result[0].name, "40.mkv");
    assert_eq!(result[29].name, "11.mkv");
    assert_eq!(result[0].caption, "é".repeat(300));
}
