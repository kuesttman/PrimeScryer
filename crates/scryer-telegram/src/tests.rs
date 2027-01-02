use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use grammers_mtsender::InvocationError;
use grammers_session::Session;
use grammers_tl_types as tl;
use tokio::sync::mpsc;

use super::*;
use crate::rpc::{Action, Outcome, Rpc};
use crate::session::Store;

#[derive(Default)]
struct Script {
    stall: Option<(&'static str, CancellationToken)>,
    logout_attempted: CancellationToken,
    folders: VecDeque<i32>,
    pages: VecDeque<(i64, i32, i32, tl::enums::messages::Dialogs)>,
    search_offsets: VecDeque<i32>,
    searches: VecDeque<(tl::enums::MessagesFilter, Vec<tl::enums::Message>)>,
    steps: VecDeque<(&'static str, Result<Outcome>)>,
    chats: VecDeque<tl::enums::Chat>,
    chat_error: Option<Error>,
    departures: Arc<Mutex<Vec<String>>>,
    store: Store,
}

#[async_trait]
impl Rpc for Script {
    async fn public_name(&mut self) -> Result<Option<String>> {
        Ok(Some("fixture".into()))
    }

    fn store(&self) -> &Store {
        &self.store
    }

    fn unix_time(&self) -> i32 {
        1_000
    }

    async fn auth(&mut self, action: Action<'_>) -> Result<Outcome> {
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
            Action::Password(value, _) => {
                assert_eq!(value, "password");
                "password"
            }
            Action::Logout => {
                self.logout_attempted.cancel();
                "logout"
            }
        };
        if let Some((action, signal)) = &self.stall
            && name == *action
        {
            signal.cancel();
            return std::future::pending().await;
        }
        let (expected, result) = self.steps.pop_front().expect("unexpected call");
        assert_eq!(name, expected);
        result
    }

    async fn dialogs(
        &mut self,
        request: tl::functions::messages::GetDialogs,
    ) -> Result<tl::enums::messages::Dialogs> {
        let (peer, message, date, page) = self.pages.pop_front().expect("unexpected dialogs");
        assert_eq!(
            request.folder_id,
            Some(self.folders.pop_front().unwrap_or(0))
        );
        assert_eq!(request.limit, 100);
        assert_eq!(request.exclude_pinned, peer != 0);
        assert_eq!((request.offset_id, request.offset_date), (message, date));
        if peer == 0 {
            assert!(matches!(request.offset_peer, tl::enums::InputPeer::Empty));
        } else {
            assert!(request.offset_peer == tl::types::InputPeerChat { chat_id: peer }.into());
        }
        Ok(page)
    }

    async fn counters(
        &mut self,
        request: tl::functions::messages::GetSearchCounters,
    ) -> Result<Vec<tl::enums::messages::SearchCounter>> {
        use tl::enums::MessagesFilter::{InputMessagesFilterDocument, InputMessagesFilterVideo};
        assert!(request.peer == tl::types::InputPeerChat { chat_id: 7 }.into());
        assert!(request.filters == [InputMessagesFilterVideo, InputMessagesFilterDocument]);
        Ok(counters())
    }

    async fn history(
        &mut self,
        request: crate::rpc::HistoryRpc,
    ) -> Result<tl::enums::messages::Messages> {
        let messages = match request {
            crate::rpc::HistoryRpc::Page(req) => {
                assert_eq!((req.limit, req.offset_id, req.min_id), (100, 15, 9));
                assert!(req.peer == tl::types::InputPeerChat { chat_id: 7 }.into());
                let mut file = file_message(7, 14, &"é".repeat(280));
                if let tl::enums::Message::Message(m) = &mut file {
                    m.message = format!(
                        "{}\nTítulo: Bruma Rubra\n{}",
                        "ç".repeat(1600),
                        "à".repeat(3000)
                    );
                    m.grouped_id = Some(99);
                }
                let mut poster = file_message(7, 11, "");
                if let tl::enums::Message::Message(m) = &mut poster {
                    m.message = "Filme: Bruma Rubra".into();
                    m.media = Some(
                        tl::types::MessageMediaPhoto {
                            spoiler: false,
                            live_photo: false,
                            photo: Some(tl::types::PhotoEmpty { id: 41 }.into()),
                            ttl_seconds: None,
                            video: None,
                        }
                        .into(),
                    );
                }
                let mut video = file_message(7, 12, "");
                if let tl::enums::Message::Message(m) = &mut video {
                    m.message.clear();
                }
                vec![
                    video,
                    file_message(7, 10, "old.mkv"),
                    poster,
                    file_message(8, 13, "foreign.mkv"),
                    file,
                    file_message(7, 9, "previous.mkv"),
                ]
            }
            crate::rpc::HistoryRpc::Group(req) => {
                assert_eq!(req.id.len(), 3);
                let mut edited = file_message(7, 10, "old.mkv");
                if let tl::enums::Message::Message(m) = &mut edited {
                    m.grouped_id = Some(91);
                    m.message = "Moon Meadow".into();
                    m.media = Some(
                        tl::types::MessageMediaPhoto {
                            spoiler: false,
                            live_photo: false,
                            photo: Some(tl::types::PhotoEmpty { id: 42 }.into()),
                            ttl_seconds: None,
                            video: None,
                        }
                        .into(),
                    );
                }
                vec![
                    edited,
                    tl::types::MessageEmpty {
                        id: 14,
                        peer_id: None,
                    }
                    .into(),
                ]
            }
            _ => panic!("unexpected peer"),
        };
        Ok(tl::types::messages::Messages {
            messages,
            topics: vec![],
            chats: vec![],
            users: vec![],
        }
        .into())
    }

    async fn chat(&mut self, request: crate::rpc::ChatRpc) -> Result<tl::enums::messages::Chats> {
        match request {
            crate::rpc::ChatRpc::Group(req) => assert_eq!(req.id, [7]),
            crate::rpc::ChatRpc::Channel(req) => assert!(req.id == [input_channel()]),
        }
        if let Some(error) = self.chat_error.take() {
            return Err(error);
        }
        Ok(tl::types::messages::Chats {
            chats: vec![self.chats.pop_front().expect("unexpected membership")],
        }
        .into())
    }

    async fn leave(&mut self, request: crate::rpc::LeaveRpc) -> Result<()> {
        let call = match request {
            crate::rpc::LeaveRpc::Group(req) => {
                assert!(matches!(req.user_id, tl::enums::InputUser::UserSelf));
                format!("group {} revoke={}", req.chat_id, req.revoke_history)
            }
            crate::rpc::LeaveRpc::Channel(req) => {
                assert!(req.channel == input_channel());
                "channel".into()
            }
        };
        self.departures.lock().unwrap().push(call);
        Ok(())
    }

    async fn search(
        &mut self,
        request: tl::functions::messages::Search,
    ) -> Result<tl::enums::messages::Messages> {
        let (filter, messages) = self.searches.pop_front().expect("unexpected search");
        assert!(request.peer == tl::types::InputPeerChat { chat_id: 7 }.into());
        assert!(request.filter == filter);
        if let Some(before) = self.search_offsets.pop_front() {
            assert_eq!(
                (
                    request.limit,
                    request.offset_id,
                    request.max_id,
                    request.min_id
                ),
                (100, before, before, 0)
            );
        } else {
            assert_eq!(request.limit, 30);
        }
        assert!(request.q.is_empty());
        Ok(tl::types::messages::Messages {
            messages,
            topics: vec![],
            chats: vec![],
            users: vec![],
        }
        .into())
    }
}

fn script(
    steps: impl IntoIterator<Item = (&'static str, Result<Outcome>)>,
) -> (Telegram, mpsc::Sender<UpdatesLike>) {
    let rpc = Script {
        steps: steps.into_iter().collect(),
        ..Default::default()
    };
    scripted(rpc, LoginState::Idle)
}

fn scripted(rpc: Script, state: LoginState) -> (Telegram, mpsc::Sender<UpdatesLike>) {
    let (tx, rx) = mpsc::channel(2);
    (Telegram::new(Box::new(rpc), rx, state), tx)
}

fn rpc_error(code: i32, name: &str) -> Error {
    invocation_error(code, name).into()
}

fn invocation_error(code: i32, name: &str) -> InvocationError {
    InvocationError::Rpc(
        tl::types::RpcError {
            error_code: code,
            error_message: name.into(),
        }
        .into(),
    )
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
        ("password", Ok(Outcome::Authorized(17))),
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
    assert_eq!(client.login_account_id(), Some(17));
    client.logout(&cancel).await.unwrap();
    assert!(matches!(client.state(), LoginState::LoggedOut));
    assert!(matches!(client.export_session(), Err(Error::InvalidState)));
}

#[tokio::test(start_paused = true)]
async fn expired_code_drops_the_challenge_and_allows_a_new_login() {
    let (mut client, _) = script([
        ("send", Ok(Outcome::Sent(secret("hash")))),
        ("confirm", Err(rpc_error(400, "PHONE_CODE_EXPIRED"))),
        ("export", Ok(Outcome::Authorized(17))),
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
    assert_eq!(client.login_account_id(), Some(17));
}

#[tokio::test(start_paused = true)]
async fn migration_rejects_unknown_dc_before_import() {
    let (mut client, _) = script([
        ("export", Ok(Outcome::Migrate(99, Secret::new(vec![1])))),
        ("logout", Err(Error::InvalidSession)),
    ]);
    assert_eq!(
        client.start_qr(&CancellationToken::new()).await,
        Err(Error::InvalidResponse)
    );
    client.cancel().await.unwrap();
    assert!(matches!(client.state(), LoginState::Cancelled));
    assert!(client.rpc.is_none());
}

fn secret(value: &str) -> Secret<String> {
    Secret::new(value.to_owned())
}

#[tokio::test(start_paused = true)]
async fn phone_code_and_password_can_be_retried_without_resending() {
    let (mut client, _) = script([
        ("send", Err(rpc_error(303, "PHONE_MIGRATE_4"))),
        ("send", Ok(Outcome::Sent(secret("hash")))),
        ("confirm", Err(rpc_error(400, "PHONE_CODE_INVALID"))),
        ("confirm", Err(rpc_error(401, "SESSION_PASSWORD_NEEDED"))),
        ("password", Err(rpc_error(400, "PASSWORD_HASH_INVALID"))),
        ("password", Ok(Outcome::Authorized(17))),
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
        client.rpc.as_ref().unwrap().store().home_dc_id().unwrap(),
        4
    );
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
    assert_eq!(client.login_account_id(), Some(17));
}

#[tokio::test(start_paused = true)]
async fn flood_wait_is_returned_without_sleep_or_retry() {
    let (mut client, _) = script([
        ("export", Err(rpc_error(420, "FLOOD_WAIT_137"))),
        ("export", qr()),
    ]);
    let start = Instant::now();
    assert_eq!(
        client.start_qr(&CancellationToken::new()).await,
        Err(Error::FloodWait { seconds: 137 })
    );
    assert_eq!(start.elapsed(), Duration::ZERO);
    client.start_qr(&CancellationToken::new()).await.unwrap();
    assert_eq!(start.elapsed(), Duration::from_secs(137));
}

#[tokio::test(start_paused = true)]
async fn cancellation_and_timeout_are_distinct() {
    let cancel = CancellationToken::new();
    let never = std::future::pending::<Result<()>>();
    assert_eq!(bounded(&cancel, never).await, Err(Error::Timeout));
    let (mut client, _updates) = script([("export", qr()), ("logout", Ok(Outcome::LoggedOut))]);
    client.start_qr(&cancel).await.unwrap();
    cancel.cancel();
    assert_eq!(client.advance_qr(&cancel).await, Err(Error::Cancelled));
    assert!(matches!(client.state(), LoginState::Cancelled));
}

#[tokio::test(start_paused = true)]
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
fn channel_access_denial_has_a_stable_reason() {
    assert_eq!(
        rpc_error(400, "PEER_ID_INVALID"),
        Error::ChannelInaccessible
    );
    assert_eq!(
        rpc_error(400, "CHANNEL_PRIVATE"),
        Error::ChannelInaccessible
    );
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
    let peers = [
        PeerId::user(7).unwrap(),
        group,
        PeerId::user(8).unwrap(),
        PeerId::user(9).unwrap(),
    ];
    let page = read::project(
        peers.into_iter().map(|id| (id, 10)),
        vec![group_chat(7)],
        vec![tl::types::UserEmpty { id: 9 }.into()],
        vec![service_message(7)],
        Some(5),
        None,
    )
    .unwrap();
    assert_eq!(page.channels.len(), 1);
    assert!(!page.truncated);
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
    let counts = read::counts(counters()).unwrap();
    assert_eq!(
        (counts.videos, counts.documents, counts.inexact),
        (7, 11, true)
    );
    assert_eq!(read::counts(vec![]), Err(Error::InvalidResponse));
}

fn counters() -> Vec<tl::enums::messages::SearchCounter> {
    use tl::enums::MessagesFilter::{InputMessagesFilterDocument, InputMessagesFilterVideo};
    vec![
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
    ]
}

#[test]
fn sample_is_recent_unique_and_bounded_by_count() {
    let rows = (1..=40)
        .chain([40])
        .map(|id| {
            (
                id,
                FileSample {
                    name: format!("{id}.mkv"),
                    caption: String::new(),
                    video: true,
                },
            )
        })
        .collect();
    let result = read::recent(rows);
    assert_eq!(result.len(), 30);
    assert_eq!(result[0].name, "40.mkv");
    assert_eq!(result[29].name, "11.mkv");
}

#[test]
fn production_policy_propagates_even_short_flood_waits() {
    let context = grammers_mtsender::RetryContext {
        fail_count: std::num::NonZeroU32::MIN,
        slept_so_far: Duration::ZERO,
        error: invocation_error(420, "FLOOD_WAIT_3"),
    };
    assert!(
        rpc::connection_params()
            .retry_policy
            .should_retry(&context)
            .is_break()
    );
    assert_eq!(Error::from(context.error), Error::FloodWait { seconds: 3 });
}

#[test]
fn transport_connection_limit_has_its_own_code() {
    let status = |status| {
        Error::from(InvocationError::Transport(
            grammers_mtproto::transport::Error::BadStatus { status },
        ))
    };
    assert_eq!(status(429), Error::ConnectionLimit);
    assert_eq!(status(429).code(), "TELEGRAM_CONNECTION_LIMIT");
    assert_eq!(status(500), Error::Unavailable);
}

#[test]
fn email_setup_does_not_issue_a_code_challenge() {
    let code = tl::types::auth::SentCode {
        r#type: tl::types::auth::SentCodeTypeSetUpEmailRequired {
            apple_signin_allowed: false,
            google_signin_allowed: false,
        }
        .into(),
        phone_code_hash: "synthetic".into(),
        next_type: None,
        timeout: None,
    };
    assert!(matches!(
        rpc::sent_code(code.into()),
        Err(Error::UnsupportedLogin)
    ));
}

#[tokio::test(start_paused = true)]
async fn offline_login_without_a_key_needs_no_revocation() {
    for action in ["send", "export"] {
        let (mut client, _) = script([(action, Err(Error::Unavailable))]);
        let cancel = CancellationToken::new();
        let result = if action == "send" {
            client.request_code(secret("synthetic"), &cancel).await
        } else {
            client.start_qr(&cancel).await
        };
        assert_eq!(result, Err(Error::Unavailable));
        client.cancel().await.unwrap();
        assert!(client.take_pending_revocation().is_none());
        assert!(matches!(client.state(), LoginState::Cancelled));
    }
}

async fn keyed_store() -> Store {
    let store = Store::default();
    let mut dc = store
        .dc_option(store.home_dc_id().unwrap())
        .unwrap()
        .unwrap();
    dc.auth_key = Some([42; 256]);
    store.set_dc_option(&dc).await.unwrap();
    store
}

#[tokio::test(start_paused = true)]
async fn cancellation_during_auth_revokes_before_discarding_the_rpc() {
    for (action, state) in [
        ("export", LoginState::Idle),
        ("send", LoginState::Idle),
        (
            "confirm",
            LoginState::Code {
                phone: secret("synthetic"),
                hash: secret("hash"),
            },
        ),
        ("password", LoginState::Password),
    ] {
        let cancel = CancellationToken::new();
        let attempted = CancellationToken::new();
        let rpc = Script {
            store: keyed_store().await,
            stall: Some((action, cancel.clone())),
            logout_attempted: attempted.clone(),
            steps: [("logout", Ok(Outcome::LoggedOut))].into(),
            ..Default::default()
        };
        let (mut client, _updates) = scripted(rpc, state);
        let result = match action {
            "export" => client.start_qr(&cancel).await,
            "send" => client.request_code(secret("synthetic"), &cancel).await,
            "confirm" => client.confirm(secret("12345"), &cancel).await,
            "password" => client.password(secret("password"), &cancel).await,
            _ => unreachable!(),
        };
        assert_eq!(result, Err(Error::Cancelled));
        assert!(attempted.is_cancelled());
        assert!(matches!(client.state(), LoginState::Cancelled));
        assert!(client.rpc.is_none());
    }
}

#[tokio::test(start_paused = true)]
async fn login_timeout_also_revokes_even_on_the_first_request() {
    let attempted = CancellationToken::new();
    let rpc = Script {
        store: keyed_store().await,
        stall: Some(("export", CancellationToken::new())),
        logout_attempted: attempted.clone(),
        steps: [("logout", Err(Error::InvalidSession))].into(),
        ..Default::default()
    };
    let (mut client, _updates) = scripted(rpc, LoginState::Idle);
    let start = Instant::now();
    assert_eq!(
        client.start_qr(&CancellationToken::new()).await,
        Err(Error::Timeout)
    );
    assert_eq!(start.elapsed(), Duration::from_secs(30));
    assert!(attempted.is_cancelled());
    assert!(matches!(client.state(), LoginState::Cancelled));
}

#[tokio::test(start_paused = true)]
async fn cancelled_login_reports_unconfirmed_logout_after_a_short_deadline() {
    let store = keyed_store().await;
    let expected = store.export().unwrap();
    let rpc = Script {
        store,
        stall: Some(("logout", CancellationToken::new())),
        steps: [("export", qr())].into(),
        ..Default::default()
    };
    let (mut client, _updates) = scripted(rpc, LoginState::Idle);
    let cancel = CancellationToken::new();
    client.start_qr(&cancel).await.unwrap();
    // Drop the cleanup future after its first poll. The pending challenge
    // and RPC must still be available for another cancellation attempt.
    tokio::select! {
        biased;
        _ = client.cancel() => panic!("logout returned without a reply"),
        _ = std::future::ready(()) => {}
    }
    assert!(matches!(client.state(), LoginState::Qr { .. }));
    assert!(client.rpc.is_some());
    cancel.cancel();
    let start = Instant::now();
    let error = client.advance_qr(&cancel).await.unwrap_err();
    assert_eq!(error, Error::LogoutUnconfirmed);
    assert_eq!(error.code(), "TELEGRAM_LOGOUT_UNCONFIRMED");
    assert_eq!(start.elapsed(), Duration::from_secs(5));
    assert!(matches!(client.state(), LoginState::Cancelled));
    assert!(client.rpc.is_none());
    assert!(matches!(client.export_session(), Err(Error::InvalidState)));
    assert!(client.take_pending_revocation().unwrap().expose() == expected.expose());
    assert!(client.take_pending_revocation().is_none());
}

#[tokio::test(start_paused = true)]
async fn manual_cancel_only_revokes_pending_logins_that_contacted_telegram() {
    let (mut idle, _) = script([]);
    idle.cancel().await.unwrap();
    let (mut untouched, _) = script([]);
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    assert_eq!(untouched.start_qr(&cancelled).await, Err(Error::Cancelled));
    assert!(matches!(untouched.state(), LoginState::Cancelled));
    let rpc = Script {
        store: keyed_store().await,
        steps: [
            ("send", Ok(Outcome::Sent(secret("hash")))),
            ("logout", Err(Error::Unavailable)),
        ]
        .into(),
        ..Default::default()
    };
    let (mut client, _) = scripted(rpc, LoginState::Idle);
    client
        .request_code(secret("synthetic"), &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(client.cancel().await, Err(Error::LogoutUnconfirmed));
    assert!(matches!(client.state(), LoginState::Cancelled));
}

#[tokio::test(start_paused = true)]
async fn logout_retry_treats_invalid_session_as_success() {
    let (mut client, _) = script([
        ("export", Ok(Outcome::Authorized(17))),
        ("logout", Err(Error::Timeout)),
        ("logout", Err(rpc_error(401, "AUTH_KEY_UNREGISTERED"))),
    ]);
    let cancel = CancellationToken::new();
    client.start_qr(&cancel).await.unwrap();
    assert_eq!(client.logout(&cancel).await, Err(Error::Timeout));
    client.logout(&cancel).await.unwrap();
    assert!(matches!(client.state(), LoginState::LoggedOut));
    assert!(client.rpc.is_none());
}

#[tokio::test(start_paused = true)]
async fn qr_flood_wait_blocks_even_a_queued_scan_until_the_deadline() {
    let flood = Error::FloodWait { seconds: 37 };
    let (mut client, updates) = script([
        ("export", qr()),
        ("export", Err(flood)),
        ("export", Ok(Outcome::Authorized(17))),
    ]);
    let cancel = CancellationToken::new();
    client.start_qr(&cancel).await.unwrap();
    assert_eq!(client.advance_qr(&cancel).await, Err(flood));
    let start = Instant::now();
    let LoginState::Qr { refresh_at, .. } = client.state() else {
        panic!()
    };
    assert_eq!(*refresh_at, start + Duration::from_secs(37));
    updates
        .try_send(UpdatesLike::Updates(tl::enums::Updates::UpdateShort(
            tl::types::UpdateShort {
                update: tl::enums::Update::LoginToken,
                date: 1,
            },
        )))
        .unwrap();
    client.advance_qr(&cancel).await.unwrap();
    assert_eq!(start.elapsed(), Duration::from_secs(37));
}

#[tokio::test(start_paused = true)]
async fn qr_uses_short_renewal_for_clock_skew_only() {
    for expires_at in [1, i32::MAX] {
        let (mut client, _updates) = script([
            (
                "export",
                Ok(Outcome::Qr {
                    token: Secret::new(vec![1]),
                    expires_at,
                }),
            ),
            ("export", Ok(Outcome::Authorized(17))),
        ]);
        let cancel = CancellationToken::new();
        let start = Instant::now();
        client.start_qr(&cancel).await.unwrap();
        client.advance_qr(&cancel).await.unwrap();
        assert_eq!(start.elapsed(), Duration::from_secs(25));
    }
    let (mut client, _) = script([(
        "export",
        Ok(Outcome::Qr {
            token: Secret::new(vec![1]),
            expires_at: 999,
        }),
    )]);
    assert_eq!(
        client.start_qr(&CancellationToken::new()).await,
        Err(Error::QrExpired)
    );
}

fn group_chat(id: i64) -> tl::enums::Chat {
    tl::types::Chat {
        creator: false,
        left: false,
        deactivated: false,
        call_active: false,
        call_not_empty: false,
        noforwards: true,
        id,
        title: "Example".into(),
        photo: tl::enums::ChatPhoto::Empty,
        participants_count: 5,
        date: 1,
        version: 1,
        migrated_to: None,
        admin_rights: None,
        default_banned_rights: None,
    }
    .into()
}

fn service_message(peer: i64) -> tl::enums::Message {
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
        peer_id: grammers_session::types::PeerId::chat(peer).unwrap().into(),
        saved_peer_id: None,
        reply_to: None,
        date: 123,
        action: tl::enums::MessageAction::Empty,
        reactions: None,
        ttl_period: None,
    }
    .into()
}

fn dialog(id: i64, top_message: i32) -> tl::enums::Dialog {
    let settings = tl::types::PeerNotifySettings {
        show_previews: None,
        silent: None,
        mute_until: None,
        ios_sound: None,
        android_sound: None,
        other_sound: None,
        stories_muted: None,
        stories_hide_sender: None,
        stories_ios_sound: None,
        stories_android_sound: None,
        stories_other_sound: None,
    };
    tl::types::Dialog {
        pinned: false,
        unread_mark: false,
        view_forum_as_messages: false,
        peer: tl::types::PeerChat { chat_id: id }.into(),
        top_message,
        read_inbox_max_id: 0,
        read_outbox_max_id: 0,
        unread_count: 0,
        unread_mentions_count: 0,
        unread_reactions_count: 0,
        unread_poll_votes_count: 0,
        notify_settings: settings.into(),
        pts: None,
        draft: None,
        folder_id: None,
        ttl_period: None,
    }
    .into()
}

pub(super) fn file_message(peer: i64, id: i32, name: &str) -> tl::enums::Message {
    let document = tl::types::Document {
        id: i64::from(id),
        access_hash: 0,
        file_reference: vec![],
        date: 0,
        mime_type: "video/mp4".into(),
        size: 0,
        thumbs: None,
        video_thumbs: None,
        dc_id: 2,
        attributes: vec![
            tl::types::DocumentAttributeFilename {
                file_name: name.into(),
            }
            .into(),
        ],
    };
    let media = tl::types::MessageMediaDocument {
        nopremium: false,
        spoiler: false,
        video: false,
        round: false,
        voice: false,
        document: Some(document.into()),
        alt_documents: None,
        video_cover: None,
        video_timestamp: None,
        ttl_seconds: None,
    };
    tl::types::Message {
        out: false,
        mentioned: false,
        media_unread: false,
        silent: false,
        post: false,
        from_scheduled: false,
        legacy: false,
        edit_hide: false,
        pinned: false,
        noforwards: false,
        invert_media: false,
        offline: false,
        video_processing_pending: false,
        paid_suggested_post_stars: false,
        paid_suggested_post_ton: false,
        id,
        from_id: None,
        from_boosts_applied: None,
        from_rank: None,
        peer_id: tl::types::PeerChat { chat_id: peer }.into(),
        saved_peer_id: None,
        fwd_from: None,
        via_bot_id: None,
        via_business_bot_id: None,
        guestchat_via_from: None,
        reply_to: None,
        date: 0,
        message: "unused caption".into(),
        media: Some(media.into()),
        reply_markup: None,
        entities: None,
        views: None,
        forwards: None,
        replies: None,
        edit_date: None,
        post_author: None,
        grouped_id: None,
        reactions: None,
        restriction_reason: None,
        ttl_period: None,
        quick_reply_shortcut_id: None,
        effect: None,
        factcheck: None,
        report_delivery_until_date: None,
        paid_message_stars: None,
        suggested_post: None,
        schedule_repeat_period: None,
        summary_from_language: None,
        rich_message: None,
    }
    .into()
}

fn slice(ids: &[i64]) -> tl::enums::messages::Dialogs {
    counted_slice(ids, 20_000)
}

fn counted_slice(ids: &[i64], count: i32) -> tl::enums::messages::Dialogs {
    tl::types::messages::DialogsSlice {
        count,
        dialogs: ids
            .iter()
            .map(|&id| dialog(id, if id == 7 { 10 } else { 0 }))
            .collect(),
        chats: ids.iter().copied().map(group_chat).collect(),
        messages: if ids.contains(&7) {
            vec![service_message(7)]
        } else {
            vec![]
        },
        users: vec![],
    }
    .into()
}

#[tokio::test(start_paused = true)]
async fn channels_archive_resets_offsets_and_counts_overlapping_peers_per_folder() {
    let rpc = Script {
        folders: [0, 1, 1].into(),
        pages: [
            (0, 0, 0, counted_slice(&[7, 8], 2)),
            // A move during discovery can make this whole page a duplicate.
            (0, 0, 0, counted_slice(&[7], 2)),
            (7, 10, 123, counted_slice(&[9], 2)),
        ]
        .into(),
        ..Default::default()
    };
    let (mut client, _) = scripted(rpc, LoginState::Authorized);
    let cancel = CancellationToken::new();
    let main = client.channels(None, &cancel).await.unwrap();
    assert_eq!(main.channels.len(), 2);
    assert!(main.channels.iter().all(|c| !c.archived));
    let duplicate = client
        .channels(Some(main.next.as_ref().unwrap()), &cancel)
        .await
        .unwrap();
    assert!(duplicate.channels.is_empty() && !duplicate.truncated);
    let archive = client
        .channels(Some(duplicate.next.as_ref().unwrap()), &cancel)
        .await
        .unwrap();
    assert_eq!(archive.channels.len(), 1);
    assert_eq!(archive.channels[0].id(), -9);
    assert!(archive.channels[0].archived);
    assert!(archive.next.is_none() && !archive.truncated);
}

#[tokio::test(start_paused = true)]
async fn channels_archive_truncation_after_an_empty_main_folder_is_not_completion() {
    let rpc = Script {
        folders: [0, 1].into(),
        pages: [
            (0, 0, 0, counted_slice(&[], 0)),
            (0, 0, 0, counted_slice(&[], 1)),
        ]
        .into(),
        ..Default::default()
    };
    let (mut client, _) = scripted(rpc, LoginState::Authorized);
    let cancel = CancellationToken::new();
    let main = client.channels(None, &cancel).await.unwrap();
    assert!(main.next.is_some() && !main.truncated);
    let archive = client.channels(main.next.as_ref(), &cancel).await.unwrap();
    assert!(archive.truncated && archive.next.is_none());
}

#[tokio::test(start_paused = true)]
async fn channels_keep_last_message_offsets_and_end_on_repeated_page() {
    let rpc = Script {
        pages: [
            (0, 0, 0, slice(&[7, 8])),
            (8, 10, 123, slice(&[9])),
            (9, 10, 123, slice(&[9])),
        ]
        .into(),
        ..Default::default()
    };
    let (mut client, _) = scripted(rpc, LoginState::Authorized);
    let cancel = CancellationToken::new();
    let first = client.channels(None, &cancel).await.unwrap();
    assert_eq!(first.channels.len(), 2);
    assert_eq!(first.channels[1].last_message_at, None);
    let second = client.channels(first.next.as_ref(), &cancel).await.unwrap();
    assert_eq!(second.channels[0].id(), -9);
    let last = client
        .channels(second.next.as_ref(), &cancel)
        .await
        .unwrap();
    assert!(last.channels.is_empty());
    assert!(last.next.is_none());
    assert!(last.truncated);
}

#[tokio::test(start_paused = true)]
async fn repeated_last_slice_uses_the_distinct_total_including_previous_pages() {
    for (total, truncated) in [(3, false), (4, true)] {
        let rpc = Script {
            pages: [
                (0, 0, 0, counted_slice(&[7, 8], 4)),
                (8, 10, 123, counted_slice(&[8, 9], 4)),
                (9, 10, 123, counted_slice(&[9], total)),
            ]
            .into(),
            ..Default::default()
        };
        let (mut client, _) = scripted(rpc, LoginState::Authorized);
        let cancel = CancellationToken::new();
        let first = client.channels(None, &cancel).await.unwrap();
        let second = client.channels(first.next.as_ref(), &cancel).await.unwrap();
        assert_eq!(second.channels.len(), 1);
        let last = client
            .channels(second.next.as_ref(), &cancel)
            .await
            .unwrap();
        assert!(last.channels.is_empty());
        assert_eq!(last.next.is_none(), truncated);
        assert_eq!(last.truncated, truncated);
    }
}

#[tokio::test(start_paused = true)]
async fn empty_slice_with_outstanding_dialogs_is_truncated() {
    let rpc = Script {
        pages: [(0, 0, 0, counted_slice(&[], 1))].into(),
        ..Default::default()
    };
    let (mut client, _) = scripted(rpc, LoginState::Authorized);
    let page = client
        .channels(None, &CancellationToken::new())
        .await
        .unwrap();
    assert!(page.truncated && page.next.is_none());
}

#[tokio::test(start_paused = true)]
async fn channels_stop_on_no_new_dialog_even_when_the_cursor_changes() {
    let rpc = Script {
        pages: [
            (0, 0, 0, slice(&[7, 8])),
            (8, 10, 123, slice(&[8, 9])),
            (9, 10, 123, slice(&[8, 7])),
        ]
        .into(),
        ..Default::default()
    };
    let (mut client, _) = scripted(rpc, LoginState::Authorized);
    let cancel = CancellationToken::new();
    let first = client.channels(None, &cancel).await.unwrap();
    let second = client.channels(first.next.as_ref(), &cancel).await.unwrap();
    assert_eq!(second.channels.len(), 1);
    let last = client
        .channels(second.next.as_ref(), &cancel)
        .await
        .unwrap();
    assert!(last.channels.is_empty() && last.next.is_none());
}

#[tokio::test(start_paused = true)]
async fn channels_stop_at_the_page_limit_even_when_every_page_is_new() {
    for extra in [0, 1] {
        check_page_limit(read::MAX_PAGES as i32 + extra).await;
    }
}

async fn check_page_limit(total: i32) {
    let rpc = Script {
        folders: std::iter::repeat_n(0, read::MAX_PAGES)
            .chain([1, 1])
            .collect(),
        pages: (1..=read::MAX_PAGES)
            .map(|n| {
                let peer = n as i64 + 10;
                let previous = if n == 1 { 0 } else { peer - 1 };
                (previous, 0, 0, counted_slice(&[peer], total))
            })
            .chain([
                (0, 0, 0, counted_slice(&[8], 2)),
                (8, 0, 0, counted_slice(&[9], 2)),
            ])
            .collect(),
        ..Default::default()
    };
    let (mut client, _) = scripted(rpc, LoginState::Authorized);
    let cancel = CancellationToken::new();
    let mut cursor = None;
    for page in 1..=read::MAX_PAGES {
        let result = client.channels(cursor.as_ref(), &cancel).await.unwrap();
        assert_eq!(result.channels.len(), 1);
        assert_eq!(
            result.truncated,
            page == read::MAX_PAGES && total > read::MAX_PAGES as i32
        );
        cursor = result.next;
        assert_eq!(cursor.is_none(), result.truncated);
    }
    if total == read::MAX_PAGES as i32 {
        let first = client.channels(cursor.as_ref(), &cancel).await.unwrap();
        assert!(first.next.is_some() && !first.truncated);
        let last = client.channels(first.next.as_ref(), &cancel).await.unwrap();
        assert!(last.next.is_none() && !last.truncated);
    }
}

#[tokio::test(start_paused = true)]
async fn final_dialogs_page_supplies_the_peer_for_counts_and_both_searches() {
    use tl::enums::MessagesFilter::{InputMessagesFilterDocument, InputMessagesFilterVideo};
    let last = tl::types::messages::Dialogs {
        dialogs: vec![dialog(7, 10)],
        chats: vec![group_chat(7)],
        messages: vec![service_message(7)],
        users: vec![],
    };
    let rpc = Script {
        folders: [0, 1].into(),
        pages: [(0, 0, 0, last.into()), (0, 0, 0, counted_slice(&[], 0))].into(),
        searches: [
            (
                InputMessagesFilterVideo,
                vec![
                    file_message(7, 10, "video.mp4"),
                    file_message(8, 12, "other.mp4"),
                    file_message(7, 13, ""),
                ],
            ),
            (
                InputMessagesFilterDocument,
                vec![
                    file_message(7, 11, "new.mkv"),
                    file_message(7, 10, "video.mp4"),
                ],
            ),
        ]
        .into(),
        ..Default::default()
    };
    let (mut client, _) = scripted(rpc, LoginState::Authorized);
    let cancel = CancellationToken::new();
    let page = client.channels(None, &cancel).await.unwrap();
    assert!(page.next.is_some());
    let archive = client.channels(page.next.as_ref(), &cancel).await.unwrap();
    assert!(archive.next.is_none() && !archive.truncated);
    let channel = &page.channels[0];
    assert_eq!(
        client.media_counts(channel, &cancel).await.unwrap(),
        MediaCounts {
            videos: 7,
            documents: 11,
            inexact: true,
        }
    );
    let files = client.sample(channel, &cancel).await.unwrap();
    assert_eq!(files[0].caption, "unused caption");
    assert_eq!(
        files.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(),
        ["", "new.mkv", "video.mp4"]
    );
}

#[tokio::test]
async fn cancellation_during_password_computation_prevents_the_send() {
    let cancel = CancellationToken::new();
    let stop = cancel.clone();
    let result = tokio::time::timeout(
        Duration::from_secs(30),
        rpc::after_calculation(
            &cancel,
            move || {
                stop.cancel();
                Ok(())
            },
            |()| async { panic!("CheckPassword after cancellation") },
        ),
    )
    .await
    .unwrap();
    assert!(matches!(result, Err(Error::Cancelled)));
}

#[tokio::test]
async fn history_bounds_peer_caption_and_explicit_deletion() {
    let rpc = Script {
        pages: [(0, 0, 0, counted_slice(&[7], 1))].into(),
        ..Default::default()
    };
    let (mut client, _) = scripted(rpc, LoginState::Authorized);
    let cancel = CancellationToken::new();
    let page = client.channels(None, &cancel).await.unwrap();
    let channel = &page.channels[0];
    let page = client.history(channel, 15, 9, &cancel).await.unwrap();
    assert_eq!((page.newest, page.oldest, page.files.len()), (14, 10, 3));
    assert_eq!(
        page.files[1].photo_caption.as_deref(),
        Some("Filme: Bruma Rubra")
    );
    assert!(page.files[1].caption.is_empty());
    assert!(page.files[2].photo_caption.is_none());
    let first = &page.files[0];
    assert_eq!((first.id, first.grouped_id), (14, Some(99)));
    assert_eq!(first.caption.chars().count(), 4096);
    assert!(first.caption.contains("Título: Bruma Rubra"));
    assert_eq!(first.name.chars().count(), 255);
    // 10 became a photo, 14 was deleted, and the omitted 12 proves nothing.
    let check = client
        .revisit(channel, &[14, 10, 12], &cancel)
        .await
        .unwrap();
    assert_eq!(check.deleted, [10, 14]);
    assert!(check.files.is_empty());
}

#[tokio::test]
async fn media_search_uses_separate_offsets_and_photo_lookup_is_scoped() {
    use tl::enums::MessagesFilter::{InputMessagesFilterDocument, InputMessagesFilterVideo};
    let rpc = Script {
        pages: [(0, 0, 0, counted_slice(&[7], 1))].into(),
        searches: [
            (
                InputMessagesFilterVideo,
                vec![
                    file_message(7, 31, "out.mp4"),
                    file_message(7, 18, "E01.mp4"),
                    file_message(8, 2, "other.mp4"),
                ],
            ),
            (
                InputMessagesFilterDocument,
                vec![file_message(7, 12, "E02.mkv")],
            ),
        ]
        .into(),
        search_offsets: [31, 15].into(),
        ..Default::default()
    };
    let (mut client, _) = scripted(rpc, LoginState::Authorized);
    let cancel = CancellationToken::new();
    let peers = client.channels(None, &cancel).await.unwrap();
    let peer = &peers.channels[0];
    for (filter, offset, id) in [
        (MediaFilter::Video, 31, 18),
        (MediaFilter::Document, 15, 12),
    ] {
        let page = client
            .search_history(peer, filter, offset, &cancel)
            .await
            .unwrap();
        assert_eq!((page.newest, page.oldest, page.files.len()), (id, id, 1));
        assert!(page.deleted.is_empty());
    }
    let captions = client
        .album_captions(peer, &[9, 10, 11], &cancel)
        .await
        .unwrap();
    assert_eq!(captions, [(10, 91, "Moon Meadow".to_owned())]);
    assert!(
        client
            .album_captions(peer, &[7, 8, 9], &cancel)
            .await
            .unwrap()
            .is_empty()
    );
}

fn input_channel() -> tl::enums::InputChannel {
    tl::types::InputChannel {
        channel_id: 9,
        access_hash: 77,
    }
    .into()
}

fn channel_chat(creator: bool, left: bool) -> tl::enums::Chat {
    tl::types::Channel {
        creator,
        left,
        broadcast: true,
        verified: false,
        megagroup: false,
        restricted: false,
        signatures: false,
        min: false,
        scam: false,
        has_link: false,
        has_geo: false,
        slowmode_enabled: false,
        call_active: false,
        call_not_empty: false,
        fake: false,
        gigagroup: false,
        noforwards: false,
        join_to_send: false,
        join_request: false,
        forum: false,
        stories_hidden: false,
        stories_hidden_min: false,
        stories_unavailable: false,
        signature_profiles: false,
        autotranslation: false,
        broadcast_messages_allowed: false,
        monoforum: false,
        forum_tabs: false,
        in_news: false,
        forum_sidebar: false,
        id: 9,
        access_hash: Some(77),
        title: "Current title".into(),
        username: None,
        photo: tl::enums::ChatPhoto::Empty,
        date: 1,
        restriction_reason: None,
        admin_rights: None,
        banned_rights: None,
        default_banned_rights: None,
        participants_count: None,
        usernames: None,
        stories_max_id: None,
        color: None,
        profile_color: None,
        emoji_status: None,
        level: None,
        subscription_until_date: None,
        bot_verification_icon: None,
        send_paid_messages_stars: None,
        linked_monoforum_id: None,
        linked_community_id: None,
        pinned_msg_id: None,
    }
    .into()
}

fn listed(chat: tl::enums::Chat) -> Channel {
    let id = grammers_session::types::PeerRef::from(&chat).id;
    read::project(
        [(id, 10)].into_iter(),
        vec![chat],
        vec![],
        vec![],
        None,
        None,
    )
    .unwrap()
    .channels
    .remove(0)
}

#[tokio::test(start_paused = true)]
async fn leaving_removes_only_this_account_and_never_revokes_history() {
    let departures = Arc::new(Mutex::new(Vec::new()));
    let rpc = Script {
        departures: departures.clone(),
        ..Default::default()
    };
    let (mut client, _) = scripted(rpc, LoginState::Authorized);
    let cancel = CancellationToken::new();
    for chat in [group_chat(7), channel_chat(false, false)] {
        client.leave(&listed(chat), &cancel).await.unwrap();
    }
    assert_eq!(
        *departures.lock().unwrap(),
        ["group 7 revoke=false", "channel"]
    );
}

#[tokio::test(start_paused = true)]
async fn membership_reports_the_live_title_owner_and_departure() {
    let group = |change: fn(&mut tl::types::Chat)| {
        let tl::enums::Chat::Chat(mut chat) = group_chat(7) else {
            unreachable!()
        };
        change(&mut chat);
        tl::enums::Chat::Chat(chat)
    };
    let member = |name: &str, owned| Membership::Member {
        name: name.into(),
        owned,
    };
    let forbidden = tl::types::ChatForbidden {
        id: 7,
        title: "Example".into(),
    };
    let cases = [
        (group_chat(7), Ok(member("Example", false))),
        (group(|c| c.creator = true), Ok(member("Example", true))),
        (group(|c| c.left = true), Ok(Membership::Gone)),
        (group(|c| c.deactivated = true), Ok(Membership::Gone)),
        (
            group(|c| {
                c.deactivated = true;
                c.migrated_to = Some(input_channel());
            }),
            Ok(Membership::Migrated),
        ),
        (forbidden.into(), Ok(Membership::Gone)),
        // An answer about another chat says nothing about this one.
        (group_chat(8), Err(Error::InvalidResponse)),
    ];
    let channels = [
        (
            channel_chat(false, false),
            Ok(member("Current title", false)),
        ),
        (channel_chat(true, false), Ok(member("Current title", true))),
        (channel_chat(false, true), Ok(Membership::Gone)),
    ];
    let cancel = CancellationToken::new();
    for (handle, cases) in [
        (listed(group_chat(7)), Vec::from(cases)),
        (listed(channel_chat(false, false)), Vec::from(channels)),
    ] {
        for (chat, expected) in cases {
            let rpc = Script {
                chats: [chat].into(),
                ..Default::default()
            };
            let (mut client, _) = scripted(rpc, LoginState::Authorized);
            assert_eq!(client.membership(&handle, &cancel).await, expected);
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_refusal_for_not_being_a_member_means_gone() {
    let cancel = CancellationToken::new();
    for (error, expected) in [
        (rpc_error(400, "USER_NOT_PARTICIPANT"), Ok(Membership::Gone)),
        (
            rpc_error(400, "CHANNEL_PRIVATE"),
            Err(Error::ChannelInaccessible),
        ),
    ] {
        let rpc = Script {
            chat_error: Some(error),
            ..Default::default()
        };
        let (mut client, _) = scripted(rpc, LoginState::Authorized);
        let handle = listed(channel_chat(false, false));
        assert_eq!(client.membership(&handle, &cancel).await, expected);
    }
}

#[test]
fn leaving_refusals_have_their_own_reasons() {
    assert_eq!(rpc_error(400, "USER_CREATOR"), Error::ChannelOwned);
    assert_eq!(rpc_error(400, "USER_NOT_PARTICIPANT"), Error::NotMember);
}
