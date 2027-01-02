//! The store on both engines, and the mapping of the gateway. No network.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use async_trait::async_trait;
use aws_lc_rs::encoding::AsDer;
use aws_lc_rs::rsa::{KeyPair, KeySize};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use chrono::{DateTime, TimeZone, Utc};
use scryer_application::drive_connections::domain::ParsedKey;
use scryer_application::drive_connections::ports::{
    AccountWrite, AuthorizedDriveWrite, DriveClock, DriveGateway, DriveRepository, DriveResult,
    DriveSecretCipher, KeyReplacement, NewDriveAccount, PendingAuthorization, SystemDriveClock,
    WriteAccessChange,
};
use scryer_application::drive_connections::{
    DriveAbilities, DriveAccount, DriveAccountKind, DriveConnections, DriveCredential, DriveFolder,
    DriveFolders, DriveRoot, SealedSecret, SecretText, SharedDrives, refusal,
};
use scryer_application::intake::{DiscardPaths, IntakeScope, MAX_DEPTH, refusal as intake};
use scryer_application::{AppError, AppResult};
use scryer_google_drive::{
    DriveItem, DriveWrite, DriveWriteDestination, DriveWriteOutcome, DriveWriteParent, FolderPage,
};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot, watch};

use super::gateway::{ROOT_CHECKS_TIME, check_all, gravest, root_refusal};
use super::{DriveConnectionStore, GoogleDriveGateway, KeyedDriveSecretCipher};
use crate::encryption::EncryptionKey;
use crate::media::catalog_sources::tests::Harness;
use crate::queries::sql_runtime::{SqlArg, StoreDatastore};
use scryer_application::drive_connections::domain::{MAX_ACCOUNTS, MAX_ROOTS};

fn new_account(id: &str, email: &str, key_id: &str) -> NewDriveAccount {
    let at = Utc.with_ymd_and_hms(2026, 1, 2, 3, 4, 5).unwrap();
    NewDriveAccount {
        account: DriveAccount {
            id: id.into(),
            kind: DriveAccountKind::ServiceAccount,
            email: email.into(),
            project_id: Some("proj".into()),
            key_id: key_id.into(),
            credential_revision: 1,
            write_access: Default::default(),
            is_primary: false,
            last_tested_at: None,
            last_test_reason: None,
            created_at: at,
            updated_at: at,
        },
        secret: SealedSecret::new(format!("sealed-{id}")),
        created_by_user_id: None,
    }
}

async fn accounts_and_roots(harness: &Harness) {
    let store = DriveConnectionStore::new(harness.datastore.clone());
    let now = Utc.with_ymd_and_hms(2026, 2, 1, 0, 0, 0).unwrap();

    let written = store
        .insert_accounts(vec![
            new_account("b", "a@x", "k1"),
            new_account("a", "b@x", "k2"),
            new_account("c", "a@x", "k1"),
        ])
        .await
        .unwrap();
    assert_eq!(
        written,
        [
            AccountWrite::Done,
            AccountWrite::Done,
            AccountWrite::Duplicate
        ]
    );
    // The first file of the upload, whatever the ids sort like.
    let (primary, secret) = store.primary_secret().await.unwrap().unwrap();
    assert_eq!((primary.id.as_str(), secret.stored()), ("b", "sealed-b"));

    assert_eq!(
        store.set_primary("a", 1, vec![], now).await.unwrap(),
        AccountWrite::Done
    );
    assert_eq!(
        store.set_primary("zz", 1, vec![], now).await.unwrap(),
        AccountWrite::NotFound
    );
    store
        .record_test("a", 1, now, Some(refusal::AUTH_FAILED))
        .await
        .unwrap();
    let (tested, _) = store.account_secret("a").await.unwrap().unwrap();
    assert!(tested.is_primary);
    assert_eq!(tested.last_tested_at, Some(now));
    assert_eq!(
        tested.last_test_reason.as_deref(),
        Some(refusal::AUTH_FAILED)
    );

    let replacement = KeyReplacement {
        actor_id: "operator".into(),
        account_id: "a".into(),
        expected_revision: 1,
        email: "b@x".into(),
        key_id: "k3".into(),
        project_id: None,
        secret: SealedSecret::new("sealed-new"),
        checked_roots: Vec::new(),
        at: now,
        write_access: None,
    };
    assert_eq!(
        store.replace_key(replacement.clone()).await.unwrap().0,
        AccountWrite::Done
    );
    let (replaced, secret) = store.account_secret("a").await.unwrap().unwrap();
    assert_eq!(
        (replaced.key_id.as_str(), secret.stored()),
        ("k3", "sealed-new")
    );
    assert_eq!(replaced.credential_revision, 2);
    assert_eq!(replaced.last_tested_at, None);
    // What was checked against the replaced revision no longer counts.
    assert_eq!(
        store.replace_key(replacement).await.unwrap().0,
        AccountWrite::Changed
    );
    assert_eq!(
        store.record_test("a", 1, now, None).await.unwrap(),
        AccountWrite::Changed
    );

    assert_eq!(
        store.remove_account("a", "operator", now).await.unwrap().0,
        AccountWrite::Done
    );
    let left = store.list_accounts().await.unwrap();
    assert_eq!(left.len(), 1);
    assert!(left[0].is_primary, "the oldest one left is promoted");
    assert_eq!(
        store.remove_account("a", "operator", now).await.unwrap().0,
        AccountWrite::NotFound
    );

    let mut root = DriveRoot {
        drive_id: "d1".into(),
        drive_name: "Films".into(),
        folder_id: "f1".into(),
        folder_name: "Movies".into(),
    };
    let main = (left[0].id.as_str(), left[0].credential_revision);
    for stale in [("gone", 1), (main.0, main.1 + 1)] {
        assert_eq!(
            store.save_root(root.clone(), stale, now).await.unwrap(),
            AccountWrite::Changed
        );
    }
    store.save_root(root.clone(), main, now).await.unwrap();
    root.folder_id = "f2".into();
    store.save_root(root.clone(), main, now).await.unwrap();
    assert_eq!(
        store.list_roots().await.unwrap(),
        std::slice::from_ref(&root)
    );
    let mut discard = scryer_application::intake::archive_scope::DiscardPath::default();
    assert_eq!(
        store.list_discard_paths().await.unwrap(),
        [("d1".to_owned(), discard.clone())]
    );
    discard.path = "Archive/Old".into();
    discard.version = 2;
    crate::queries::sql_runtime::SqlRuntime::execute_write(
        &harness.datastore,
        "test_configure_archive_path",
        "UPDATE ps_drive_roots SET discard_path = {}, discard_path_version = {} WHERE drive_id = {}",
        vec![
            SqlArg::Text(discard.path.clone()),
            SqlArg::I64(discard.version),
            SqlArg::Text("d1".into()),
        ],
    )
    .await
    .unwrap();
    assert_eq!(
        store.list_discard_paths().await.unwrap(),
        [("d1".to_owned(), discard)]
    );

    // With folders chosen, the main account stays, and the mark only moves to
    // an account checked against every one of them.
    assert_eq!(
        store
            .remove_account(main.0, "operator", now)
            .await
            .unwrap()
            .0,
        AccountWrite::InUse
    );
    store
        .insert_accounts(vec![new_account("z", "z@x", "k9")])
        .await
        .unwrap();
    assert_eq!(
        store.set_primary("z", 1, vec![], now).await.unwrap(),
        AccountWrite::Changed
    );
    assert_eq!(
        store.set_primary("z", 1, vec![root], now).await.unwrap(),
        AccountWrite::Done
    );
    store.remove_root("d1").await.unwrap();
    assert!(store.list_roots().await.unwrap().is_empty());
}

#[tokio::test]
async fn sqlite_store() {
    let harness = Harness::sqlite_with_catalog().await;
    accounts_and_roots(&harness).await;
}

#[tokio::test]
async fn postgres_store() {
    let Some(harness) = Harness::postgres_with_catalog("drive_connections").await else {
        return;
    };
    accounts_and_roots(&harness).await;
    harness.finish().await;
}

async fn oauth_replacement_preserves_roots_and_updates_identity(harness: &Harness) {
    let store = DriveConnectionStore::new(harness.datastore.clone());
    let now = Utc.with_ymd_and_hms(2026, 2, 1, 0, 0, 0).unwrap();
    let mut connected = new_account("oauth", "before@example.invalid", "before");
    connected.account.kind = DriveAccountKind::OauthUser;
    assert_eq!(
        store.insert_accounts(vec![connected]).await.unwrap(),
        [AccountWrite::Done]
    );
    let root = root(1);
    assert_eq!(
        store
            .save_root(root.clone(), ("oauth", 1), now)
            .await
            .unwrap(),
        AccountWrite::Done
    );
    store
        .record_test("oauth", 1, now, Some(refusal::OAUTH_REVOKED))
        .await
        .unwrap();

    let mut replacement = KeyReplacement {
        actor_id: "operator".into(),
        account_id: "oauth".into(),
        expected_revision: 1,
        email: "after@example.invalid".into(),
        key_id: "after".into(),
        project_id: None,
        secret: SealedSecret::new("sealed-replacement"),
        checked_roots: Vec::new(),
        at: now,
        write_access: None,
    };
    assert_eq!(
        store.replace_key(replacement.clone()).await.unwrap().0,
        AccountWrite::Changed
    );
    replacement.checked_roots.push(root.clone());
    assert_eq!(
        store.replace_key(replacement.clone()).await.unwrap().0,
        AccountWrite::Done
    );
    assert_eq!(
        store.replace_key(replacement).await.unwrap().0,
        AccountWrite::Changed
    );
    let (account, secret) = store.primary_secret().await.unwrap().unwrap();
    assert_eq!(account.id, "oauth");
    assert_eq!(account.email, "after@example.invalid");
    assert_eq!(account.key_id, "after");
    assert_eq!(secret.stored(), "sealed-replacement");
    assert_eq!(account.credential_revision, 2);
    assert_eq!(account.last_test_reason, None);
    assert_eq!(store.list_roots().await.unwrap(), [root]);
}

#[tokio::test]
async fn sqlite_oauth_replacement() {
    oauth_replacement_preserves_roots_and_updates_identity(&Harness::sqlite_with_catalog().await)
        .await;
}

#[tokio::test]
async fn postgres_oauth_replacement() {
    let Some(harness) = Harness::postgres_with_catalog("drive_oauth_replacement").await else {
        return;
    };
    oauth_replacement_preserves_roots_and_updates_identity(&harness).await;
    harness.finish().await;
}

/// An id no engine would find is refused the same way on both, before a query.
async fn invalid_ids_are_refused(harness: &Harness) {
    let service = DriveConnections::new(
        Arc::new(DriveConnectionStore::new(harness.datastore.clone())),
        Arc::new(KeyedDriveSecretCipher::new(Arc::new(RwLock::new(None)))),
        Arc::new(GoogleDriveGateway::new()),
        Arc::new(SystemDriveClock),
    );
    for id in ["a\u{0}b", "", "a b"] {
        let refusals = [
            service.remove_root(id).await.err(),
            service.remove_account("operator", id).await.err(),
            service.set_primary(id).await.err(),
            service.test_account(id).await.err(),
            service
                .replace_key("operator", id, SecretText::new("{}"))
                .await
                .err(),
            service.save_root(id, "f1").await.err(),
        ];
        for error in refusals {
            assert!(
                matches!(
                    error,
                    Some(AppError::ValidationRefused {
                        reason: refusal::REQUEST_INVALID,
                        ..
                    })
                ),
                "{id:?}: {error:?}"
            );
        }
    }
}

#[tokio::test]
async fn sqlite_invalid_ids() {
    invalid_ids_are_refused(&Harness::sqlite_with_catalog().await).await;
}

#[tokio::test]
async fn postgres_invalid_ids() {
    let Some(harness) = Harness::postgres_with_catalog("drive_invalid_ids").await else {
        return;
    };
    invalid_ids_are_refused(&harness).await;
    harness.finish().await;
}

#[test]
fn the_cipher_refuses_without_a_key_and_round_trips_with_one() {
    let secret = SecretText::new("FAKE-KEY");
    let none = KeyedDriveSecretCipher::new(Arc::new(RwLock::new(None)));
    assert_eq!(
        none.seal("a", 1, &secret).unwrap_err(),
        refusal::ENCRYPTION_KEY_UNAVAILABLE
    );

    let keyed = KeyedDriveSecretCipher::new(Arc::new(RwLock::new(Some(EncryptionKey::generate()))));
    let sealed = keyed.seal("a", 1, &secret).unwrap();
    assert!(!sealed.stored().contains("FAKE-KEY"));
    assert_eq!(keyed.open("a", 1, &sealed).unwrap().expose(), "FAKE-KEY");
    // Copied to another account's row, or left from an earlier revision.
    for (account, revision) in [("b", 1), ("a", 2)] {
        assert_eq!(
            keyed.open(account, revision, &sealed).unwrap_err(),
            refusal::SECRET_UNREADABLE
        );
    }
    let plain = SealedSecret::new("FAKE-KEY");
    assert_eq!(
        keyed.open("a", 1, &plain).unwrap_err(),
        refusal::SECRET_UNREADABLE
    );
    let other = KeyedDriveSecretCipher::new(Arc::new(RwLock::new(Some(EncryptionKey::generate()))));
    assert_eq!(
        other.open("a", 1, &sealed).unwrap_err(),
        refusal::SECRET_UNREADABLE
    );
}

/// A key file with a key generated here.
fn key_file() -> String {
    key_file_for("robot@example.invalid")
}

fn key_file_for(email: &str) -> String {
    let pair = KeyPair::generate(KeySize::Rsa2048).expect("test key");
    let der = AsDer::as_der(&pair).expect("pkcs8");
    let dashes = "-".repeat(5);
    let body = STANDARD.encode(der.as_ref());
    serde_json::json!({
        "client_email": email,
        "private_key_id": "k1",
        "private_key": format!(
            "{dashes}BEGIN {label}{dashes}\n{body}\n{dashes}END {label}{dashes}\n",
            label = "PRIVATE KEY"
        ),
    })
    .to_string()
}

#[test]
fn a_replaced_or_forgotten_credential_never_reuses_its_client() {
    let gateway = GoogleDriveGateway::new();
    let credential = |account: &str, revision, key: &str| DriveCredential {
        account_id: account.into(),
        kind: DriveAccountKind::ServiceAccount,
        revision,
        key: SecretText::new(key),
    };
    let key = key_file();
    let first = gateway.client(&credential("a", 1, &key)).unwrap();
    let again = gateway.client(&credential("a", 1, &key)).unwrap();
    assert!(Arc::ptr_eq(&first, &again));

    // Same email and key id, another key: the revision is what differs.
    let next = key_file();
    let replaced = gateway.client(&credential("a", 2, &next)).unwrap();
    assert!(!Arc::ptr_eq(&first, &replaced));
    // Whoever still holds the earlier one can do nothing more with it, even
    // before `retire` is called.
    assert!(first.is_retired() && !replaced.is_retired());
    gateway.retire("a", 1);
    let kept = gateway.client(&credential("a", 2, &next)).unwrap();
    assert!(Arc::ptr_eq(&replaced, &kept));
    // A late caller with the old revision builds nothing.
    assert_eq!(
        gateway.client(&credential("a", 1, &key)).err(),
        Some(refusal::CREDENTIAL_CHANGED)
    );
    gateway.retire("a", i64::MAX);
    assert_eq!(
        gateway.client(&credential("a", 2, &next)).err(),
        Some(refusal::CREDENTIAL_CHANGED)
    );
    assert!(gateway.clients().held.is_empty());

    for account in 0..=MAX_ACCOUNTS {
        gateway
            .client(&credential(&format!("n{account}"), 1, &key))
            .unwrap();
    }
    assert_eq!(gateway.clients().held.len(), MAX_ACCOUNTS);
}

pub(super) struct ReviewClock(pub Mutex<DateTime<Utc>>);

impl DriveClock for ReviewClock {
    fn now(&self) -> DateTime<Utc> {
        *self.0.lock().unwrap()
    }
}

pub(super) struct ReviewDriveFixture {
    pub files: Vec<DriveItem>,
    pub next_error: Mutex<Option<(&'static str, &'static str)>>,
    /// Every read fails while set, as when the network is down.
    pub outage: std::sync::atomic::AtomicBool,
    pub reads: AtomicUsize,
    pub writer_builds: AtomicUsize,
}

pub(super) async fn review_drive(
    datastore: StoreDatastore,
    fixture: Arc<ReviewDriveFixture>,
    clock: Arc<ReviewClock>,
) -> (DriveConnections, Arc<DriveConnectionStore>) {
    let now = clock.now();
    let store = Arc::new(DriveConnectionStore::new(datastore));
    let cipher = Arc::new(KeyedDriveSecretCipher::new(Arc::new(RwLock::new(Some(
        EncryptionKey::generate(),
    )))));
    let mut primary = new_account("catalogue-account", "review@example.invalid", "fixture");
    primary.account.kind = DriveAccountKind::OauthUser;
    primary.secret = cipher
        .seal("catalogue-account", 1, &SecretText::new("fixture"))
        .unwrap();
    store
        .insert_accounts(vec![
            primary,
            new_account("other-account", "other@example.invalid", "other"),
        ])
        .await
        .unwrap();
    let root = DriveRoot {
        drive_id: "drive".into(),
        drive_name: "Shared".into(),
        folder_id: "drive-root".into(),
        folder_name: "Downloads".into(),
    };
    assert_eq!(
        store
            .save_root(root, ("catalogue-account", 1), now)
            .await
            .unwrap(),
        AccountWrite::Done
    );
    let gateway = Arc::new(PausedGateway {
        inner: GoogleDriveGateway::new(),
        reached: Mutex::new(None),
        release: Mutex::new(None),
        review: Some(fixture),
    });
    (
        DriveConnections::new(store.clone(), cipher, gateway, clock),
        store,
    )
}

/// The real client cache behind a first Drive call that waits to be released.
struct PausedGateway {
    inner: GoogleDriveGateway,
    reached: Mutex<Option<oneshot::Sender<()>>>,
    release: Mutex<Option<oneshot::Receiver<()>>>,
    review: Option<Arc<ReviewDriveFixture>>,
}

#[async_trait]
impl DriveGateway for PausedGateway {
    fn parse_key(&self, key_file: &str) -> DriveResult<ParsedKey> {
        self.inner.parse_key(key_file)
    }

    fn begin_oauth(
        &self,
        _input: Option<&SecretText>,
        _stored: Option<&SecretText>,
        _state: &str,
        _login_hint: Option<&str>,
        _scope: scryer_google_drive::OAuthScope,
    ) -> DriveResult<PendingAuthorization> {
        unreachable!("not part of saving a folder")
    }

    async fn finish_oauth(
        &self,
        _continuation: &SecretText,
        _state: &str,
        _response: &SecretText,
    ) -> DriveResult<ParsedKey> {
        unreachable!("not part of saving a folder")
    }

    fn build_writer(
        &self,
        approval: AuthorizedDriveWrite,
    ) -> DriveResult<scryer_google_drive::DriveWriter> {
        if let Some(fixture) = &self.review {
            fixture.writer_builds.fetch_add(1, Ordering::SeqCst);
            panic!("execution review and approval must not build a writer");
        }
        self.inner.build_writer(approval)
    }

    async fn diagnose_root(
        &self,
        credential: &DriveCredential,
        root: &DriveRoot,
        deadline: tokio::time::Instant,
    ) -> DriveResult<scryer_application::drive_connections::DriveRootCapabilities> {
        self.inner.diagnose_root(credential, root, deadline).await
    }

    async fn folder(
        &self,
        credential: &DriveCredential,
        folder_id: &str,
    ) -> DriveResult<DriveFolder> {
        self.inner.client(credential)?;
        let (reached, release) = (
            self.reached.lock().unwrap().take().unwrap(),
            self.release.lock().unwrap().take().unwrap(),
        );
        reached.send(()).unwrap();
        release.await.unwrap();
        Ok(DriveFolder {
            id: folder_id.into(),
            name: "Movies".into(),
            drive_id: Some("d1".into()),
            abilities: DriveAbilities {
                read: true,
                ..DriveAbilities::default()
            },
        })
    }

    async fn shared_drive_name(
        &self,
        credential: &DriveCredential,
        _drive_id: &str,
    ) -> DriveResult<String> {
        // What the real call does before anything reaches Google.
        self.inner.client(credential)?;
        Ok("Films".into())
    }

    fn retire(&self, account_id: &str, revisions_up_to: i64) {
        self.inner.retire(account_id, revisions_up_to);
    }

    async fn check_account(&self, _credential: &DriveCredential) -> DriveResult<SharedDrives> {
        unreachable!("not part of saving a folder")
    }

    async fn shared_drives(
        &self,
        _credential: &DriveCredential,
        _page_token: Option<&str>,
    ) -> DriveResult<SharedDrives> {
        unreachable!("not part of saving a folder")
    }

    async fn intake_page(
        &self,
        _credential: &DriveCredential,
        _scope: IntakeScope<'_>,
        _folder_id: &str,
        _first: u32,
        _page_token: Option<&str>,
        _deadline: tokio::time::Instant,
    ) -> DriveResult<scryer_application::intake::IntakeChildren> {
        unreachable!("not part of saving a folder")
    }

    async fn review_item(
        &self,
        _: &DriveCredential,
        id: &str,
        _: tokio::time::Instant,
    ) -> DriveResult<DriveItem> {
        let fixture = self.review.as_ref().expect("review fixture");
        fixture.reads.fetch_add(1, Ordering::SeqCst);
        if fixture.outage.load(Ordering::SeqCst) {
            return Err(refusal::UNAVAILABLE);
        }
        {
            let mut next = fixture.next_error.lock().unwrap();
            if let Some((target, code)) = *next
                && target == id
            {
                *next = None;
                return Err(code);
            }
        }
        fixture
            .files
            .iter()
            .find(|file| file.id == id)
            .cloned()
            .ok_or(refusal::ITEM_NOT_FOUND)
    }

    async fn review_children(
        &self,
        _: &DriveCredential,
        parent: &DriveItem,
        after: Option<&str>,
        _: tokio::time::Instant,
    ) -> DriveResult<FolderPage> {
        assert!(after.is_none());
        let fixture = self.review.as_ref().expect("review fixture");
        fixture.reads.fetch_add(1, Ordering::SeqCst);
        let files: Vec<_> = fixture
            .files
            .iter()
            .filter(|file| matches!(file.parents.as_slice(), [id] if id == &parent.id))
            .map(|file| {
                serde_json::json!({
                    "id": file.id, "name": file.name, "driveId": file.drive_id,
                    "mimeType": file.mime_type, "parents": file.parents,
                    "version": file.version.map(|value| value.to_string())
                })
            })
            .collect();
        Ok(serde_json::from_value(serde_json::json!({ "files": files })).unwrap())
    }

    async fn check_intake_anchor(
        &self,
        _credential: &DriveCredential,
        _root: &DriveRoot,
        _entry_id: &str,
        _discards: &DiscardPaths,
        _deadline: tokio::time::Instant,
    ) -> DriveResult<()> {
        unreachable!("not part of saving a folder")
    }

    async fn folders(
        &self,
        _credential: &DriveCredential,
        _parent_id: &str,
        _page_token: Option<&str>,
    ) -> DriveResult<DriveFolders> {
        unreachable!("not part of saving a folder")
    }

    async fn check_key(&self, _key: &SecretText) -> DriveResult<()> {
        unreachable!("not part of saving a folder")
    }

    async fn open_folders(
        &self,
        _kind: DriveAccountKind,
        _key: &SecretText,
        _roots: &[DriveRoot],
    ) -> DriveResult<()> {
        unreachable!("not part of saving a folder")
    }

    async fn open_stored_folders(
        &self,
        _credential: &DriveCredential,
        _roots: &[DriveRoot],
    ) -> DriveResult<()> {
        unreachable!("not part of saving a folder")
    }
}

/// Only turns a step that never happens into a failure.
async fn within<T>(step: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(std::time::Duration::from_secs(60), step)
        .await
        .expect("the step happens")
}

#[tokio::test]
async fn oauth_gateway_connects_renews_and_reconnects_with_the_saved_client() {
    use serde_json::json;

    const READONLY_SCOPE: &str = "https://www.googleapis.com/auth/drive.readonly";
    const EMAIL: &str = "user+drive@example.invalid";
    let listener = within(tokio::net::TcpListener::bind("127.0.0.1:0"))
        .await
        .unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let mut gateway = GoogleDriveGateway::new();
    gateway.endpoints = Some((format!("{base}/token"), format!("{base}/drive/v3")));
    let provider = tokio::spawn(async move {
        for (target, grant, bearer, answer) in [
            (
                "/token",
                Some(("authorization_code", "code", "first-code")),
                None,
                json!({
                    "access_token": "first-access",
                    "refresh_token": "first-refresh",
                    "expires_in": 3600,
                    "scope": READONLY_SCOPE,
                    "token_type": "Bearer"
                }),
            ),
            (
                "/drive/v3/about",
                None,
                Some("first-access"),
                json!({"user": {"emailAddress": EMAIL, "permissionId": "drive-user"}}),
            ),
            (
                "/token",
                Some(("refresh_token", "refresh_token", "first-refresh")),
                None,
                json!({"access_token": "renewed-access", "expires_in": 3600, "token_type": "Bearer"}),
            ),
            (
                "/drive/v3/drives",
                None,
                Some("renewed-access"),
                json!({"drives": []}),
            ),
            (
                "/token",
                Some(("authorization_code", "code", "second-code")),
                None,
                json!({
                    "access_token": "second-access",
                    "refresh_token": "second-refresh",
                    "expires_in": 3600,
                    "scope": READONLY_SCOPE,
                    "token_type": "Bearer"
                }),
            ),
            (
                "/drive/v3/about",
                None,
                Some("second-access"),
                json!({"user": {"emailAddress": EMAIL, "permissionId": "drive-user"}}),
            ),
        ] {
            let (stream, _) = listener.accept().await.unwrap();
            let mut stream = BufReader::new(stream);
            let mut line = String::new();
            stream.read_line(&mut line).await.unwrap();
            let method = if grant.is_some() { "POST" } else { "GET" };
            let mut request = line.split_ascii_whitespace();
            assert_eq!(request.next(), Some(method));
            assert_eq!(request.next().unwrap().split('?').next(), Some(target));
            let mut length = 0;
            let mut authorization = None;
            loop {
                line.clear();
                assert_ne!(stream.read_line(&mut line).await.unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
                let (name, value) = line.split_once(':').unwrap();
                if name.eq_ignore_ascii_case("content-length") {
                    length = value.trim().parse().unwrap();
                }
                if name.eq_ignore_ascii_case("authorization") {
                    authorization = Some(value.trim().to_owned());
                }
            }
            if let Some(bearer) = bearer {
                assert_eq!(authorization, Some(format!("Bearer {bearer}")));
            }
            if let Some((grant_type, key, value)) = grant {
                let mut body = vec![0; length];
                stream.read_exact(&mut body).await.unwrap();
                let form: std::collections::HashMap<_, _> =
                    url::form_urlencoded::parse(&body).collect();
                assert_eq!(form["grant_type"], grant_type);
                assert_eq!(form["client_id"], "test-client");
                assert_eq!(form["client_secret"], "synthetic-secret");
                assert_eq!(form[key], value);
            }
            let answer = answer.to_string();
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}",
                answer.len()
            );
            stream.write_all(response.as_bytes()).await.unwrap();
            stream.shutdown().await.unwrap();
        }
    });

    within(async {
        let input =
            SecretText::new(r#"{"client_id":"test-client","client_secret":"synthetic-secret"}"#);
        let first = gateway
            .begin_oauth(
                Some(&input),
                None,
                "first-state",
                None,
                scryer_google_drive::OAuthScope::Readonly,
            )
            .unwrap();
        let connected = gateway
            .finish_oauth(
                &first.continuation,
                "first-state",
                &SecretText::new("first-code"),
            )
            .await
            .unwrap();
        assert_eq!(connected.email, EMAIL);
        assert_eq!(connected.key_id, "drive-user");
        let credential = DriveCredential {
            account_id: "connected".into(),
            revision: 1,
            kind: DriveAccountKind::OauthUser,
            key: connected.secret,
        };
        assert!(
            gateway
                .check_account(&credential)
                .await
                .unwrap()
                .drives
                .is_empty()
        );

        let next = gateway
            .begin_oauth(
                None,
                Some(&credential.key),
                "second-state",
                Some(&connected.email),
                scryer_google_drive::OAuthScope::Readonly,
            )
            .unwrap();
        let url = url::Url::parse(&next.url).unwrap();
        let params: std::collections::HashMap<_, _> = url.query_pairs().collect();
        assert_eq!(params["client_id"], "test-client");
        assert_eq!(params["login_hint"], EMAIL);
        let reconnected = gateway
            .finish_oauth(
                &next.continuation,
                "second-state",
                &SecretText::new("second-code"),
            )
            .await
            .unwrap();
        assert_eq!(reconnected.key_id, connected.key_id);
        let stored: serde_json::Value = serde_json::from_str(reconnected.secret.expose()).unwrap();
        assert_eq!(stored["refresh_token"], "second-refresh");
        provider.await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn a_request_in_flight_cannot_bring_a_removed_key_back() {
    let harness = Harness::sqlite_with_catalog().await;
    let (reached, was_reached) = oneshot::channel();
    let (release, released) = oneshot::channel();
    let gateway = Arc::new(PausedGateway {
        inner: GoogleDriveGateway::new(),
        reached: Mutex::new(Some(reached)),
        release: Mutex::new(Some(released)),
        review: None,
    });
    let service = Arc::new(DriveConnections::new(
        Arc::new(DriveConnectionStore::new(harness.datastore.clone())),
        Arc::new(KeyedDriveSecretCipher::new(Arc::new(RwLock::new(Some(
            EncryptionKey::generate(),
        ))))),
        gateway.clone(),
        Arc::new(SystemDriveClock),
    ));
    service
        .add_service_accounts(vec![SecretText::new(key_file())], None)
        .await
        .unwrap();
    let id = service.accounts().await.unwrap()[0].id.clone();

    let saving = service.clone();
    let save = tokio::spawn(async move { saving.save_root("d1", "f1").await });
    within(was_reached).await.unwrap();
    within(service.remove_account("operator", &id))
        .await
        .unwrap();
    release.send(()).unwrap();

    let error = within(save).await.unwrap().unwrap_err();
    assert!(
        matches!(
            error,
            AppError::ValidationRefused {
                reason: refusal::CREDENTIAL_CHANGED,
                ..
            }
        ),
        "{error:?}"
    );
    assert!(gateway.inner.clients().held.is_empty());
}

/// A Drive that answers from this machine. Folder `fN` is the top of the
/// shared drive `dN`, except as its name says.
struct FakeDrive {
    token_url: String,
    api_base_url: String,
    /// The folders asked about, in the order the requests arrived.
    asked: Arc<Mutex<Vec<String>>>,
    drive_methods: Arc<Mutex<Vec<String>>>,
    arrived: mpsc::UnboundedReceiver<()>,
    list_arrived: mpsc::UnboundedReceiver<String>,
    list_release: watch::Sender<bool>,
    scenario: Arc<Mutex<IntakeScenario>>,
    /// Folder answers wait until this is true.
    release: watch::Sender<bool>,
}

#[derive(Clone, Copy, Default)]
enum IntakeScenario {
    #[default]
    Normal,
    Rename,
    Moved,
    Gone,
    NotListable,
    InvalidName,
    Incomplete,
    DailyLimit,
    RejectToken,
    SiblingFolders,
    DriveAccessLost,
    EntryTrashed,
    OAuthReadonly,
    OAuthWrite,
    OAuthRevoked,
}

async fn fake_drive(held: bool) -> FakeDrive {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let asked = Arc::new(Mutex::new(Vec::new()));
    let drive_methods = Arc::new(Mutex::new(Vec::new()));
    let methods = drive_methods.clone();
    let (arrival, arrived) = mpsc::unbounded_channel();
    let (release, released) = watch::channel(!held);
    let seen = asked.clone();
    let (list_arrival, list_arrived) = mpsc::unbounded_channel();
    let (list_release, list_released) = watch::channel(true);
    let scenario = Arc::new(Mutex::new(IntakeScenario::Normal));
    let scripted = scenario.clone();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let (seen, arrival, mut released) = (seen.clone(), arrival.clone(), released.clone());
            let methods = methods.clone();
            let (list_arrival, mut list_released) = (list_arrival.clone(), list_released.clone());
            let scripted = scripted.clone();
            tokio::spawn(async move {
                let mut head = Vec::new();
                let mut chunk = [0_u8; 1024];
                while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                    match stream.read(&mut chunk).await {
                        Ok(0) | Err(_) => return,
                        Ok(read) => head.extend_from_slice(&chunk[..read]),
                    }
                }
                let head = String::from_utf8_lossy(&head);
                let mut request = head.split_whitespace();
                if let (Some(method), Some(path)) = (request.next(), request.next())
                    && path.starts_with("/drive/")
                {
                    methods.lock().unwrap().push(method.into());
                }
                let folder = head
                    .split_once("/drive/v3/files/")
                    .and_then(|(_, rest)| rest.split_once('?'))
                    .map(|(id, _)| id.to_owned());
                let (status, body) = match folder {
                    None if head.starts_with("GET /drive/v3/about?") => (
                        "200 OK",
                        serde_json::json!({"user": {
                            "emailAddress": "oauth@example.invalid", "permissionId": "drive-user"
                        }}),
                    ),
                    None if head.starts_with("GET /drive/v3/files?") => {
                        let folder = [
                            "intake-entry",
                            "intake-nested",
                            "intake-scale",
                            "intake-sibling-a",
                            "intake-sibling-b",
                        ]
                        .into_iter()
                        .chain(DISCARD_TREE.iter().map(|(id, ..)| *id))
                        // Last: every list also names the drive.
                        .chain(["intake-drive"])
                        .find(|id| head.contains(id))
                        .expect("known list parent");
                        seen.lock().unwrap().push(format!("list {folder}"));
                        let _ = list_arrival.send(folder.to_owned());
                        if list_released.wait_for(|open| *open).await.is_err() {
                            return;
                        }
                        let scenario = *scripted.lock().unwrap();
                        fake_inventory_response(scenario, folder, &head)
                    }
                    None if head.starts_with("GET /drive/v3/drives/diagnostic-drive?") => {
                        seen.lock().unwrap().push("diagnostic-drive".to_owned());
                        (
                            "200 OK",
                            serde_json::json!({
                                "id": "diagnostic-drive",
                                "name": "Diagnostic Drive",
                                "capabilities": {"canDeleteChildren": true},
                            }),
                        )
                    }
                    None => {
                        assert!(
                            head.starts_with("POST /token "),
                            "unscripted Drive method or path"
                        );
                        let scenario = *scripted.lock().unwrap();
                        match scenario {
                            IntakeScenario::OAuthRevoked => (
                                "400 Bad Request",
                                serde_json::json!({"error": "invalid_grant"}),
                            ),
                            IntakeScenario::OAuthReadonly | IntakeScenario::OAuthWrite => {
                                let scope = if matches!(scenario, IntakeScenario::OAuthWrite) {
                                    "https://www.googleapis.com/auth/drive"
                                } else {
                                    "https://www.googleapis.com/auth/drive.readonly"
                                };
                                (
                                    "200 OK",
                                    serde_json::json!({
                                        "access_token": "t", "refresh_token": "refresh",
                                        "expires_in": 3600, "scope": scope, "token_type": "Bearer"
                                    }),
                                )
                            }
                            _ => (
                                "200 OK",
                                serde_json::json!({"access_token": "t", "expires_in": 3600}),
                            ),
                        }
                    }
                    Some(id) => {
                        assert!(head.starts_with("GET "));
                        seen.lock().unwrap().push(id.clone());
                        let _ = arrival.send(());
                        if released.wait_for(|open| *open).await.is_err() {
                            return;
                        }
                        let scenario = *scripted.lock().unwrap();
                        if matches!(scenario, IntakeScenario::DriveAccessLost)
                            || (id == "intake-nested" && matches!(scenario, IntakeScenario::Gone))
                        {
                            fake_folder("gone")
                        } else {
                            let (status, mut body) = fake_folder(&id);
                            if matches!(scenario, IntakeScenario::EntryTrashed)
                                && id != "intake-root"
                            {
                                body["trashed"] = serde_json::json!(true);
                            }
                            if id == "intake-nested" {
                                match scenario {
                                    IntakeScenario::Rename => {
                                        body["name"] = serde_json::json!("renamed")
                                    }
                                    IntakeScenario::Moved => {
                                        body["parents"] = serde_json::json!(["intake-root"])
                                    }
                                    _ => {}
                                }
                            }
                            (status, body)
                        }
                    }
                };
                let body = body.to_string();
                let reply = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(reply.as_bytes()).await;
                let _ = stream.shutdown().await;
            });
        }
    });
    FakeDrive {
        token_url: format!("{base}/token"),
        api_base_url: format!("{base}/drive/v3"),
        asked,
        drive_methods,
        arrived,
        list_arrived,
        list_release,
        scenario,
        release,
    }
}

fn fake_folder(id: &str) -> (&'static str, serde_json::Value) {
    let refused = |status, reason| {
        (
            status,
            serde_json::json!({"error": {"errors": [{"reason": reason}]}}),
        )
    };
    match id {
        id if id.starts_with("intake-") => ("200 OK", fake_intake_folder(id)),
        "diagnostic-folder" | "diagnostic-other-folder" => (
            "200 OK",
            serde_json::json!({
                "id": id,
                "name": "Diagnostic folder",
                "mimeType": "application/vnd.google-apps.folder",
                "driveId": "diagnostic-drive",
                "capabilities": {
                    "canListChildren": true,
                    "canAddChildren": true,
                    "canMoveChildrenWithinDrive": true,
                    "canMoveChildrenOutOfDrive": false,
                    "canRename": false,
                    "canCopy": true,
                },
            }),
        ),
        "gone" => refused("404 Not Found", "notFound"),
        "spent" => refused("403 Forbidden", "dailyLimitExceeded"),
        _ => (
            "200 OK",
            serde_json::json!({
                "id": id,
                "name": id,
                "mimeType": "application/vnd.google-apps.folder",
                "driveId": id.replace('f', "d"),
                "capabilities": {"canListChildren": true},
            }),
        ),
    }
}

const DEFAULT_DISCARDS: &str = "Downloads/Descartados";

/// Folders of `intake-drive` as (id, parent, name).
const DISCARD_TREE: [(&str, &str, &str); 7] = [
    ("intake-downloads", "intake-drive", "Downloads"),
    ("intake-homonym-top", "intake-drive", "Descartados"),
    ("intake-discards", "intake-downloads", "Descartados"),
    ("intake-quarantine", "intake-downloads", "Quarentena"),
    // Decomposed, as Drive may hold it.
    ("intake-archive", "intake-quarantine", "Ja\u{301} vistos"),
    ("intake-homonym", "intake-quarantine", "Descartados"),
    ("intake-old-season", "intake-archive", "Season"),
];

fn fake_intake_folder(id: &str) -> serde_json::Value {
    use serde_json::json;

    let mut folder = json!({
        "id": id, "name": id, "mimeType": "application/vnd.google-apps.folder",
        "driveId": "intake-drive", "parents": ["intake-root"],
        "capabilities": {"canListChildren": true},
    });
    if let Some(kind) = id.strip_prefix("intake-via-") {
        folder["parents"] = json!([format!("intake-{kind}")]);
    } else if let Some(depth) = id.strip_prefix("intake-depth-") {
        let depth: usize = depth.parse().unwrap();
        folder["parents"] = json!([format!("intake-depth-{}", depth + 1)]);
    } else {
        match id {
            "intake-root" | "intake-outside" => folder["parents"] = json!([]),
            "intake-trashed" => folder["trashed"] = json!(true),
            "intake-shortcut" => folder["mimeType"] = json!("application/vnd.google-apps.shortcut"),
            "intake-foreign" => folder["driveId"] = json!("another-drive"),
            "intake-wrong-id" => folder["id"] = json!("intake-other"),
            "intake-two-parents" => folder["parents"] = json!(["intake-root", "intake-other"]),
            "intake-cycle" => folder["parents"] = json!([id]),
            "intake-nested" => {
                folder["name"] = json!("shows");
                folder["parents"] = json!(["intake-entry"]);
            }
            "intake-sibling-a" | "intake-sibling-b" => {
                folder["parents"] = json!(["intake-entry"]);
            }
            "intake-drive" => folder["parents"] = json!([]),
            id => {
                if let Some((_, parent, name)) =
                    DISCARD_TREE.iter().find(|(folder, ..)| *folder == id)
                {
                    folder["name"] = json!(name);
                    folder["parents"] = json!([parent]);
                }
            }
        }
    }
    folder
}

fn fake_inventory_response(
    scenario: IntakeScenario,
    folder: &str,
    head: &str,
) -> (&'static str, serde_json::Value) {
    use serde_json::json;

    match scenario {
        IntakeScenario::DailyLimit => (
            "403 Forbidden",
            json!({"error": {"errors": [{"reason": "dailyLimitExceeded"}]}}),
        ),
        IntakeScenario::RejectToken if head.contains("pageToken=inventory-next") => (
            "400 Bad Request",
            json!({"error": {"errors": [{"reason": "invalid", "location": "pageToken"}]}}),
        ),
        IntakeScenario::Incomplete if folder == "intake-nested" => {
            ("200 OK", json!({"incompleteSearch": true}))
        }
        _ => {
            let mut response = fake_intake_list(folder, head);
            if matches!(scenario, IntakeScenario::SiblingFolders)
                && folder == "intake-entry"
                && !head.contains("pageToken=")
            {
                response["files"]
                    .as_array_mut()
                    .unwrap()
                    .extend(["intake-sibling-a", "intake-sibling-b"].map(fake_intake_folder));
            }
            if folder == "intake-entry"
                && matches!(scenario, IntakeScenario::NotListable)
                && let Some(files) = response["files"].as_array_mut()
            {
                for file in files {
                    if file["id"] == "intake-nested" {
                        file["capabilities"]["canListChildren"] = json!(false);
                    }
                }
            }
            if matches!(scenario, IntakeScenario::InvalidName)
                && let Some(files) = response["files"].as_array_mut()
            {
                for file in files {
                    if file["id"] == "nested-video" {
                        file["name"] = json!("invalid\0name");
                    } else if file["id"] == "intake-child" {
                        file["name"] = json!("invalid/name");
                    }
                }
            }
            ("200 OK", response)
        }
    }
}

fn fake_intake_list(folder: &str, head: &str) -> serde_json::Value {
    use serde_json::json;

    if folder == "intake-drive" || DISCARD_TREE.iter().any(|(id, ..)| *id == folder) {
        let files: Vec<_> = DISCARD_TREE
            .iter()
            .filter(|(_, parent, _)| *parent == folder)
            .map(|(id, ..)| fake_intake_folder(id))
            .collect();
        return json!({"files": files});
    }
    let kept = json!({
        "id": "intake-pruned", "name": "skip", "mimeType": "application/vnd.google-apps.folder",
        "driveId": "intake-drive", "parents": ["intake-entry"],
        "capabilities": {"canListChildren": true},
    });
    let mut child = json!({
        "id": "intake-child", "name": "child", "mimeType": "video/mp4",
        "driveId": "intake-drive", "parents": ["intake-entry"],
    });
    let token = head
        .split_once("pageToken=")
        .map(|(_, rest)| rest.split(['&', ' ']).next().unwrap());
    if head.contains("pageSize=200") {
        if head.contains("intake-scale") {
            let start = token.map_or(0, |token| token.parse::<usize>().unwrap());
            let end = (start + 200).min(70_000);
            let files = (start..end)
                .map(|id| {
                    json!({
                        "id": format!("file-{id}"), "name": format!("file-{id}.mkv"),
                        "mimeType": "video/mp4", "size": "1", "driveId": "intake-drive",
                        "parents": ["intake-scale"],
                    })
                })
                .collect::<Vec<_>>();
            return if end < 70_000 {
                json!({"files": files, "nextPageToken": end.to_string()})
            } else {
                json!({"files": files})
            };
        }
        if folder == "intake-nested" || folder.starts_with("intake-sibling-") {
            let file_id = if folder == "intake-nested" {
                "nested-video".to_owned()
            } else {
                format!("{folder}-video")
            };
            return json!({"files": [{
                "id": file_id, "name": "episode.mkv", "mimeType": "video/mp4",
                "size": "8", "driveId": "intake-drive", "parents": [folder],
            }]});
        }
        child["size"] = json!("42");
        return match token {
            None => json!({
                "files": [kept, {
                    "id": "intake-nested", "name": "shows", "mimeType": "application/vnd.google-apps.folder",
                    "driveId": "intake-drive", "parents": ["intake-entry"],
                    "capabilities": {"canListChildren": true},
                }, {
                    "id": "skip-shortcut", "name": "shortcut", "mimeType": "application/vnd.google-apps.shortcut",
                    "driveId": "intake-drive", "parents": ["intake-entry"],
                }],
                "nextPageToken": "inventory-next",
            }),
            Some("inventory-next") => json!({"files": [kept, child]}),
            Some(_) => panic!("unscripted inventory continuation"),
        };
    }
    match token {
        None => return json!({"files": [kept]}),
        Some("incomplete") => return json!({"incompleteSearch": true}),
        Some("shortcut") => child["mimeType"] = json!("application/vnd.google-apps.shortcut"),
        Some("trashed") => child["trashed"] = json!(true),
        Some("foreign") => child["driveId"] = json!("another-drive"),
        Some("wrong-parent") => child["parents"] = json!(["intake-other"]),
        Some("no-parent") => child["parents"] = json!([]),
        Some("two-parents") => child["parents"] = json!(["intake-entry", "intake-other"]),
        Some("overflow") => child["size"] = json!("9223372036854775808"),
        Some("oversized") => {}
        Some(token) => panic!("unscripted page token {token}"),
    }
    json!({"files": [kept, child], "nextPageToken": "more"})
}

impl FakeDrive {
    fn gateway(&self) -> GoogleDriveGateway {
        let mut gateway = GoogleDriveGateway::new();
        gateway.endpoints = Some((self.token_url.clone(), self.api_base_url.clone()));
        gateway
    }
}

#[tokio::test]
async fn intake_filter_page_checks_confinement_before_listing_and_validates_children() {
    let drive = fake_drive(false).await;
    let gateway = drive.gateway();
    let key = DriveCredential {
        account_id: "intake".into(),
        kind: DriveAccountKind::ServiceAccount,
        revision: 1,
        key: SecretText::new(key_file()),
    };
    let root = DriveRoot {
        drive_id: "intake-drive".into(),
        drive_name: "Intake".into(),
        folder_id: "intake-root".into(),
        folder_name: "Root".into(),
    };
    let deadline = || tokio::time::Instant::now() + ROOT_CHECKS_TIME;
    let mut bad_chains = vec![];
    for kind in ["trashed", "shortcut", "foreign"] {
        let bad = format!("intake-{kind}");
        let entry = format!("intake-via-{kind}");
        bad_chains.push((vec![bad.clone()], intake::FOLDER_OUTSIDE_ROOT));
        bad_chains.push((vec![entry, bad], intake::FOLDER_OUTSIDE_ROOT));
    }
    for folder in ["intake-outside", "intake-wrong-id", "intake-two-parents"] {
        bad_chains.push((vec![folder.to_owned()], intake::FOLDER_OUTSIDE_ROOT));
    }
    bad_chains.push((vec!["intake-cycle".into(); 2], intake::FOLDER_OUTSIDE_ROOT));
    bad_chains.push((
        (0..=MAX_DEPTH)
            .map(|depth| format!("intake-depth-{depth}"))
            .collect(),
        intake::FILTER_LIMIT,
    ));
    for (reads, expected) in bad_chains {
        let error = within(gateway.intake_page(
            &key,
            IntakeScope {
                root: &root,
                entry: None,
                ancestors: None,
            },
            &reads[0],
            2,
            None,
            deadline(),
        ))
        .await
        .unwrap_err();
        assert_eq!(error, expected, "{}", reads[0]);
        assert_eq!(std::mem::take(&mut *drive.asked.lock().unwrap()), reads);
    }
    for (token, first, accepted) in [
        (None, 2, true),
        (Some("shortcut"), 2, true),
        (Some("trashed"), 2, false),
        (Some("foreign"), 2, false),
        (Some("wrong-parent"), 2, false),
        (Some("no-parent"), 2, false),
        (Some("two-parents"), 2, false),
        (Some("oversized"), 1, false),
        (Some("overflow"), 2, false),
        (Some("incomplete"), 2, false),
    ] {
        let page = within(gateway.intake_page(
            &key,
            IntakeScope {
                root: &root,
                entry: None,
                ancestors: None,
            },
            "intake-entry",
            first,
            token,
            deadline(),
        ))
        .await;
        if accepted {
            let children = page.unwrap();
            assert_eq!(children.items.len(), 1, "{token:?}");
            assert_eq!(children.items[0].id, "intake-pruned");
            assert_eq!(children.next_page_token.as_deref(), token.map(|_| "more"));
        } else {
            assert_eq!(page.unwrap_err(), refusal::LISTING_INCOMPLETE, "{token:?}");
        }
        assert_eq!(
            std::mem::take(&mut *drive.asked.lock().unwrap()),
            ["intake-entry", "intake-root", "list intake-entry"],
            "{token:?}"
        );
    }
}

#[tokio::test]
async fn removing_an_account_being_promoted_stops_its_folder_checks() {
    let harness = Harness::sqlite_with_catalog().await;
    let mut drive = fake_drive(true).await;
    let store = Arc::new(DriveConnectionStore::new(harness.datastore.clone()));
    let service = Arc::new(DriveConnections::new(
        store.clone(),
        Arc::new(KeyedDriveSecretCipher::new(Arc::new(RwLock::new(Some(
            EncryptionKey::generate(),
        ))))),
        Arc::new(drive.gateway()),
        Arc::new(SystemDriveClock),
    ));
    for email in ["a@example.invalid", "b@example.invalid"] {
        service
            .add_service_accounts(vec![SecretText::new(key_file_for(email))], None)
            .await
            .unwrap();
    }
    let accounts = service.accounts().await.unwrap();
    let (main, other) = (accounts[0].id.clone(), accounts[1].id.clone());
    for n in 1..=5 {
        let chosen = DriveRoot {
            folder_id: format!("f{n}"),
            ..root(n)
        };
        let written = store
            .save_root(chosen, (&main, 1), Utc::now())
            .await
            .unwrap();
        assert_eq!(written, AccountWrite::Done);
    }

    let promoting = (service.clone(), other.clone());
    let promotion = tokio::spawn(async move { promoting.0.set_primary(&promoting.1).await });
    // The first group is waiting for Google.
    for _ in 0..4 {
        within(drive.arrived.recv()).await.unwrap();
    }
    within(service.remove_account("operator", &other))
        .await
        .unwrap();
    drive.release.send(true).unwrap();

    let error = within(promotion).await.unwrap().unwrap_err();
    assert!(
        matches!(
            error,
            AppError::ValidationRefused {
                reason: refusal::CREDENTIAL_CHANGED,
                ..
            }
        ),
        "{error:?}"
    );
    assert_eq!(drive.asked.lock().unwrap().len(), 4);
}

/// The real store, which does not answer a write until released, after it has
/// committed.
struct SlowAnswer {
    inner: DriveConnectionStore,
    committed: mpsc::UnboundedSender<()>,
    release: watch::Receiver<bool>,
    lose_reply: AtomicBool,
}

impl SlowAnswer {
    async fn hold<T>(&self, answer: AppResult<T>) -> AppResult<T> {
        if self.lose_reply.load(Ordering::SeqCst) {
            return self.after_commit(answer);
        }
        let _ = self.committed.send(());
        let _ = self.release.clone().wait_for(|open| *open).await;
        answer
    }

    fn after_commit<T>(&self, answer: AppResult<T>) -> AppResult<T> {
        let answer = answer?;
        if self.lose_reply.load(Ordering::SeqCst) {
            return Err(AppError::Repository("fixture lost the commit reply".into()));
        }
        Ok(answer)
    }
}

#[async_trait]
impl DriveRepository for SlowAnswer {
    async fn list_accounts(&self) -> AppResult<Vec<DriveAccount>> {
        self.inner.list_accounts().await
    }

    async fn account_secret(&self, id: &str) -> AppResult<Option<(DriveAccount, SealedSecret)>> {
        self.inner.account_secret(id).await
    }

    async fn primary_secret(&self) -> AppResult<Option<(DriveAccount, SealedSecret)>> {
        self.inner.primary_secret().await
    }

    async fn insert_accounts(
        &self,
        accounts: Vec<NewDriveAccount>,
    ) -> AppResult<Vec<AccountWrite>> {
        self.inner.insert_accounts(accounts).await
    }

    async fn replace_key(
        &self,
        replacement: KeyReplacement,
    ) -> AppResult<(AccountWrite, Option<scryer_domain::DomainEvent>)> {
        let written = self.inner.replace_key(replacement).await;
        self.hold(written).await
    }

    async fn set_write_access(
        &self,
        id: &str,
        change: WriteAccessChange,
    ) -> AppResult<(AccountWrite, Option<scryer_domain::DomainEvent>)> {
        self.after_commit(self.inner.set_write_access(id, change).await)
    }

    async fn set_primary(
        &self,
        id: &str,
        expected_revision: i64,
        checked_roots: Vec<DriveRoot>,
        now: DateTime<Utc>,
    ) -> AppResult<AccountWrite> {
        self.inner
            .set_primary(id, expected_revision, checked_roots, now)
            .await
    }

    async fn remove_account(
        &self,
        id: &str,
        actor_id: &str,
        now: DateTime<Utc>,
    ) -> AppResult<(AccountWrite, Option<scryer_domain::DomainEvent>)> {
        let written = self.inner.remove_account(id, actor_id, now).await;
        self.hold(written).await
    }

    async fn record_test(
        &self,
        id: &str,
        revision: i64,
        at: DateTime<Utc>,
        reason: Option<&str>,
    ) -> AppResult<AccountWrite> {
        self.inner.record_test(id, revision, at, reason).await
    }

    async fn list_roots(&self) -> AppResult<Vec<DriveRoot>> {
        self.inner.list_roots().await
    }

    async fn discard_path(&self, drive_id: &str) -> AppResult<Option<String>> {
        self.inner.discard_path(drive_id).await
    }

    async fn save_root(
        &self,
        root: DriveRoot,
        checked_with: (&str, i64),
        now: DateTime<Utc>,
    ) -> AppResult<AccountWrite> {
        self.after_commit(self.inner.save_root(root, checked_with, now).await)
    }

    async fn remove_root(&self, drive_id: &str) -> AppResult<()> {
        self.after_commit(self.inner.remove_root(drive_id).await)
    }

    async fn list_discard_paths(
        &self,
    ) -> AppResult<
        Vec<(
            String,
            scryer_application::intake::archive_scope::DiscardPath,
        )>,
    > {
        self.inner.list_discard_paths().await
    }
}

#[tokio::test]
async fn a_request_dropped_after_the_commit_still_retires_the_key() {
    for replacing in [false, true] {
        let harness = Harness::sqlite_with_catalog().await;
        let drive = fake_drive(false).await;
        let (committed, mut was_committed) = mpsc::unbounded_channel();
        let (release, released) = watch::channel(false);
        let gateway = Arc::new(drive.gateway());
        let service = DriveConnections::new(
            Arc::new(SlowAnswer {
                inner: DriveConnectionStore::new(harness.datastore.clone()),
                committed,
                release: released,
                lose_reply: AtomicBool::new(false),
            }),
            Arc::new(KeyedDriveSecretCipher::new(Arc::new(RwLock::new(Some(
                EncryptionKey::generate(),
            ))))),
            gateway.clone(),
            Arc::new(SystemDriveClock),
        );
        let key = key_file();
        service
            .add_service_accounts(vec![SecretText::new(key.clone())], None)
            .await
            .unwrap();
        let id = service.accounts().await.unwrap()[0].id.clone();
        // What an operation in flight holds.
        let old = gateway
            .client(&DriveCredential {
                account_id: id.clone(),
                kind: DriveAccountKind::ServiceAccount,
                revision: 1,
                key: SecretText::new(key),
            })
            .unwrap();

        let request = async {
            if replacing {
                service
                    .replace_key("operator", &id, SecretText::new(key_file()))
                    .await
            } else {
                service.remove_account("operator", &id).await
            }
        };
        // The request is dropped as soon as the commit is done.
        within(async {
            tokio::select! {
                _ = request => panic!("the store has not answered yet"),
                _ = was_committed.recv() => {}
            }
        })
        .await;
        release.send(true).unwrap();
        within(service.finish_writes()).await;

        assert!(old.is_retired(), "replacing: {replacing}");
        assert!(old.get_item("f1").await.is_err());
        assert!(drive.asked.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn failures_in_different_groups_give_one_code_in_any_order() {
    let drive = fake_drive(false).await;
    let gateway = drive.gateway();
    let key = SecretText::new(key_file());
    let chosen = |folder: &str, n: usize| DriveRoot {
        folder_id: folder.to_owned(),
        ..root(n)
    };
    let fine = (2..=5)
        .map(|n| chosen(&format!("f{n}"), n))
        .collect::<Vec<_>>();
    for (first, last) in [("gone", "spent"), ("spent", "gone")] {
        let mut roots = vec![chosen(first, 1)];
        roots.extend(fine.clone());
        roots.push(chosen(last, 6));
        let code = within(gateway.open_folders(DriveAccountKind::ServiceAccount, &key, &roots))
            .await
            .unwrap_err();
        assert_eq!(code, refusal::DAILY_LIMIT_EXCEEDED);
    }
}

#[tokio::test(start_paused = true)]
async fn checking_all_the_folders_has_one_deadline() {
    let roots = (1..=MAX_ROOTS)
        .map(|n| DriveRoot {
            folder_id: format!("f{n}"),
            ..root(n)
        })
        .collect::<Vec<_>>();
    // One folder answers; the others never do.
    for (answer, expected) in [
        (refusal::ROOT_NOT_ACCESSIBLE, refusal::UNAVAILABLE),
        (refusal::AUTH_FAILED, refusal::AUTH_FAILED),
    ] {
        let asked = Arc::new(AtomicUsize::new(0));
        let counted = asked.clone();
        let started = tokio::time::Instant::now();
        let code = check_all(&roots, move |root, _| {
            counted.fetch_add(1, Ordering::SeqCst);
            async move {
                if root.folder_id == "f1" {
                    return Err(answer);
                }
                std::future::pending().await
            }
        })
        .await
        .unwrap_err();

        assert_eq!(code, expected);
        let took = started.elapsed();
        assert!(
            took >= ROOT_CHECKS_TIME && took < ROOT_CHECKS_TIME * 2,
            "{took:?}"
        );
        assert_eq!(asked.load(Ordering::SeqCst), 5);
    }
}

#[tokio::test(start_paused = true)]
async fn a_slow_folder_does_not_keep_the_others_from_being_asked() {
    let roots = (1..=MAX_ROOTS)
        .map(|n| DriveRoot {
            folder_id: format!("f{n}"),
            ..root(n)
        })
        .collect::<Vec<_>>();
    let asked = Arc::new(AtomicUsize::new(0));
    let counted = asked.clone();
    let code = check_all(&roots, move |root, _| {
        counted.fetch_add(1, Ordering::SeqCst);
        async move {
            match root.folder_id.as_str() {
                "f1" => std::future::pending().await,
                "f5" => Err(refusal::DAILY_LIMIT_EXCEEDED),
                _ => Ok(()),
            }
        }
    })
    .await
    .unwrap_err();

    assert_eq!(code, refusal::DAILY_LIMIT_EXCEEDED);
    assert_eq!(asked.load(Ordering::SeqCst), MAX_ROOTS);
}

#[test]
fn only_what_a_key_cannot_open_is_a_folder_refusal() {
    for code in [
        refusal::ITEM_NOT_FOUND,
        refusal::PERMISSION_DENIED,
        refusal::ROOT_NOT_FOLDER,
        refusal::FOLDER_NOT_LISTABLE,
    ] {
        assert_eq!(root_refusal(code), refusal::ROOT_NOT_ACCESSIBLE);
    }
    for code in [
        refusal::UNAVAILABLE,
        refusal::RATE_LIMITED,
        refusal::DAILY_LIMIT_EXCEEDED,
        refusal::AUTH_FAILED,
    ] {
        assert_eq!(root_refusal(code), code);
    }
}

#[test]
fn an_operational_failure_outranks_a_folder_refusal_in_any_order() {
    let ranked = [
        refusal::AUTH_FAILED,
        refusal::DAILY_LIMIT_EXCEEDED,
        refusal::RATE_LIMITED,
        refusal::UNAVAILABLE,
        refusal::RESPONSE_INVALID,
        refusal::ROOT_NOT_ACCESSIBLE,
    ];
    for (position, first) in ranked.iter().enumerate() {
        for later in &ranked[position..] {
            assert_eq!(gravest(vec![first, later]), Some(*first));
            assert_eq!(gravest(vec![later, first]), Some(*first));
        }
    }
    assert_eq!(gravest(Vec::new()), None);
}

/// Codes of the client reach clients of the API unchanged, so each one needs
/// its sentence in the application.
#[test]
fn every_client_code_is_known_to_the_application() {
    for code in scryer_google_drive::codes::ALL {
        assert!(
            refusal::ALL.iter().any(|(known, _)| known == code),
            "{code}"
        );
    }
}

#[test]
fn an_unusable_key_file_is_refused_without_quoting_it() {
    let gateway = GoogleDriveGateway::new();
    let error = gateway
        .parse_key(r#"{"client_email": "a@x", "private_key": "FAKE-KEY"}"#)
        .unwrap_err();
    assert_eq!(error, refusal::CREDENTIAL_INVALID);
}

// ---------------------------------------------------------------------------
// Races on PostgreSQL, where READ COMMITTED lets two writers read the same
// state. A gate transaction holds a lock both writers need, so both are
// inside their transaction before either may finish. No timing: the test
// releases the gate once the database reports the two as blocked behind it.
// ---------------------------------------------------------------------------

struct Gate {
    transaction: sqlx::Transaction<'static, sqlx::Postgres>,
    pid: i32,
    observer: sqlx::PgPool,
}

impl Gate {
    async fn close(harness: &Harness, sql: &'static str) -> Self {
        let StoreDatastore::Postgres { pool } = &harness.datastore else {
            panic!("the gate is PostgreSQL only");
        };
        let mut transaction = pool.begin().await.unwrap();
        let pid = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *transaction)
            .await
            .unwrap();
        sqlx::query(sql).execute(&mut *transaction).await.unwrap();
        let url = std::env::var("SCRYER_TEST_POSTGRES_URL").unwrap();
        Self {
            transaction,
            pid,
            observer: sqlx::PgPool::connect(&url).await.unwrap(),
        }
    }

    /// Returns once `count` backends wait on the gate, directly or behind one
    /// that does.
    async fn wait_for(&self, count: i64) {
        let blocked = "WITH RECURSIVE waiting(pid) AS (
                SELECT pid FROM pg_stat_activity WHERE $1 = ANY(pg_blocking_pids(pid))
              UNION
                SELECT a.pid FROM pg_stat_activity a
                  JOIN waiting w ON w.pid = ANY(pg_blocking_pids(a.pid)))
            SELECT COUNT(*) FROM waiting";
        // The bound only turns a writer that never blocks into a failure.
        tokio::time::timeout(std::time::Duration::from_secs(120), async {
            loop {
                let held: i64 = sqlx::query_scalar(blocked)
                    .bind(self.pid)
                    .fetch_one(&self.observer)
                    .await
                    .unwrap();
                if held >= count {
                    return;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the writers reach the gate");
    }

    async fn open(self) {
        self.transaction.commit().await.unwrap();
        self.observer.close().await;
    }
}

fn root(drive: usize) -> DriveRoot {
    DriveRoot {
        drive_id: format!("d{drive}"),
        drive_name: "Films".into(),
        folder_id: "f1".into(),
        folder_name: "Movies".into(),
    }
}

async fn count_rows(harness: &Harness, table: &str) -> i64 {
    harness
        .count(&format!("SELECT COUNT(*) AS n FROM {table}"), &[])
        .await
}

#[tokio::test]
async fn postgres_two_writers_cannot_both_take_the_last_account_slot() {
    let Some(harness) = Harness::postgres_with_catalog("drive_last_account").await else {
        return;
    };
    let store = DriveConnectionStore::new(harness.datastore.clone());
    for n in 1..MAX_ACCOUNTS {
        let account = new_account(&format!("s{n}"), &format!("{n}@x"), "k");
        store.insert_accounts(vec![account]).await.unwrap();
    }

    let gate = Gate::close(&harness, "LOCK TABLE ps_drive_accounts IN SHARE MODE").await;
    let spawn = |id: &str| {
        let (store, account) = (store.clone(), new_account(id, &format!("{id}@x"), "k"));
        tokio::spawn(async move { store.insert_accounts(vec![account]).await.unwrap() })
    };
    let (one, two) = (spawn("one"), spawn("two"));
    gate.wait_for(2).await;
    gate.open().await;

    let mut written = [one.await.unwrap(), two.await.unwrap()].concat();
    written.sort_by_key(|write| *write != AccountWrite::Done);
    assert_eq!(written, [AccountWrite::Done, AccountWrite::LimitReached]);
    let held = count_rows(&harness, "ps_drive_accounts").await;
    assert_eq!(held, MAX_ACCOUNTS as i64);
    harness.finish().await;
}

#[tokio::test]
async fn postgres_two_writers_cannot_both_take_the_last_root_slot() {
    let Some(harness) = Harness::postgres_with_catalog("drive_last_root").await else {
        return;
    };
    let store = DriveConnectionStore::new(harness.datastore.clone());
    let now = Utc.with_ymd_and_hms(2026, 2, 1, 0, 0, 0).unwrap();
    store
        .insert_accounts(vec![new_account("a", "a@x", "k1")])
        .await
        .unwrap();
    for n in 1..MAX_ROOTS {
        store.save_root(root(n), ("a", 1), now).await.unwrap();
    }

    let gate = Gate::close(&harness, "LOCK TABLE ps_drive_roots IN SHARE MODE").await;
    let spawn = |drive: usize| {
        let store = store.clone();
        tokio::spawn(async move { store.save_root(root(drive), ("a", 1), now).await.unwrap() })
    };
    let (one, two) = (spawn(MAX_ROOTS), spawn(MAX_ROOTS + 1));
    gate.wait_for(2).await;
    gate.open().await;

    let mut written = [one.await.unwrap(), two.await.unwrap()];
    written.sort_by_key(|write| *write != AccountWrite::Done);
    assert_eq!(written, [AccountWrite::Done, AccountWrite::LimitReached]);
    let held = count_rows(&harness, "ps_drive_roots").await;
    assert_eq!(held, MAX_ROOTS as i64);
    harness.finish().await;
}

#[tokio::test]
async fn postgres_promoting_an_account_being_removed_keeps_a_primary_one() {
    let Some(harness) = Harness::postgres_with_catalog("drive_promote_remove").await else {
        return;
    };
    let store = DriveConnectionStore::new(harness.datastore.clone());
    let now = Utc.with_ymd_and_hms(2026, 2, 1, 0, 0, 0).unwrap();
    store
        .insert_accounts(vec![
            new_account("a", "a@x", "k1"),
            new_account("b", "b@x", "k2"),
        ])
        .await
        .unwrap();

    let gate = Gate::close(
        &harness,
        "SELECT id FROM ps_drive_accounts WHERE id = 'b' FOR UPDATE",
    )
    .await;
    let removing = store.clone();
    let remove =
        tokio::spawn(async move { removing.remove_account("b", "operator", now).await.unwrap() });
    gate.wait_for(1).await;
    let promoting = store.clone();
    let promote =
        tokio::spawn(async move { promoting.set_primary("b", 1, vec![], now).await.unwrap() });
    gate.wait_for(2).await;
    gate.open().await;

    assert_eq!(remove.await.unwrap(), (AccountWrite::Done, None));
    assert_eq!(promote.await.unwrap(), AccountWrite::NotFound);
    let (primary, _) = store.primary_secret().await.unwrap().expect("a primary");
    assert_eq!(primary.id, "a");
    harness.finish().await;
}

async fn seed_inventory_user(harness: &Harness, user: &str) {
    use crate::queries::sql_runtime::{SqlArg, SqlRuntime};
    SqlRuntime::execute_write(
        &harness.datastore,
        "seed_intake_user",
        "INSERT INTO users (id, username, password_hash, password_change_required, account_kind, status)
         VALUES ({}, {}, NULL, FALSE, 'local', 'active')",
        vec![SqlArg::Text(user.into()), SqlArg::Text(user.into())],
    )
    .await
    .unwrap();
}

async fn inventory_prunes_and_resumes(harness: &Harness) {
    seed_inventory_user(harness, "operator").await;
    use scryer_application::intake::{
        FilterAction, FilterRule, FilterSyntax, FilterTarget, Inventory, InventoryDecision,
        InventoryRepository, InventorySnapshot, InventoryState, PREVIEW_TTL,
    };

    let fake = fake_drive(false).await;
    let key = Arc::new(RwLock::new(Some(EncryptionKey::generate())));
    let drive_store = Arc::new(DriveConnectionStore::new(harness.datastore.clone()));
    let build = || {
        DriveConnections::new(
            drive_store.clone(),
            Arc::new(KeyedDriveSecretCipher::new(key.clone())),
            Arc::new(fake.gateway()),
            Arc::new(SystemDriveClock),
        )
        .with_inventory(Inventory::new(Arc::new(super::IntakeStore::new(
            harness.datastore.clone(),
        ))))
    };
    tokio::time::timeout(std::time::Duration::from_secs(180), async {
        let drive = build();
        drive
            .add_service_accounts(vec![SecretText::new(key_file())], None)
            .await
            .unwrap();
        let account = drive.accounts().await.unwrap().remove(0);
        assert_eq!(
            drive_store
                .save_root(
                    DriveRoot {
                        drive_id: "intake-drive".into(),
                        drive_name: "Intake".into(),
                        folder_id: "intake-root".into(),
                        folder_name: "Root".into(),
                    },
                    (&account.id, account.credential_revision),
                    Utc::now(),
                )
                .await
                .unwrap(),
            AccountWrite::Done
        );
        let rules = vec![FilterRule {
            action: FilterAction::Exclude,
            target: FilterTarget::Directory,
            syntax: FilterSyntax::Glob,
            pattern: "skip/".into(),
        }];
        let inventory = drive.inventory().unwrap();
        for invalid in ["name\nwith control".to_owned(), "é".repeat(128)] {
            let error = inventory
                .start(
                    &drive,
                    "operator",
                    "intake-root",
                    "intake-entry",
                    Some(invalid),
                    None,
                    rules.clone(),
                    "invalid-folder-name",
                )
                .await
                .unwrap_err();
            assert_eq!(error.validation_reason(), Some(refusal::REQUEST_INVALID));
        }
        let long_request = "r".repeat(129);
        let error = inventory
            .start(
                &drive,
                "operator",
                "intake-root",
                "intake-entry",
                None,
                None,
                rules.clone(),
                &long_request,
            )
            .await
            .unwrap_err();
        assert_eq!(error.validation_reason(), Some(refusal::REQUEST_INVALID));
        let folder_name = format!("{}x", "é".repeat(127));
        let batch = inventory
            .start(
                &drive,
                "operator",
                "intake-root",
                "intake-entry",
                Some(folder_name.clone()),
                Some("Downloads/Outros".into()),
                rules.clone(),
                "request",
            )
            .await
            .unwrap();
        let retry = inventory
            .start(
                &drive,
                "operator",
                "intake-root",
                "intake-entry",
                Some("Renamed since the first request".into()),
                Some("Renamed/Outros".into()),
                rules,
                "request",
            )
            .await
            .unwrap();
        assert_eq!(retry.id, batch.id);
        let current = inventory.current("operator").await.unwrap().unwrap();
        assert_eq!(current.source.folder_name, Some(folder_name));
        assert_eq!(
            current.source.folder_path.as_deref(),
            Some("Downloads/Outros")
        );
        let competing = inventory
            .start(
                &drive,
                "someone-else",
                "intake-root",
                "intake-entry",
                None,
                None,
                vec![],
                "other",
            )
            .await
            .unwrap_err();
        assert_eq!(competing.validation_reason(), Some(intake::INVENTORY_BUSY));
        assert!(inventory.batch("someone-else", &batch.id).await.is_err());
        let mut worker = inventory.worker();
        assert!(worker.step(&drive).await.unwrap()); // first page, with continuation
        assert_eq!(
            inventory
                .batch("operator", &batch.id)
                .await
                .unwrap()
                .summary
                .pruned_directories,
            1
        );
        inventory
            .change("operator", &batch.id, InventoryState::Paused)
            .await
            .unwrap();
        while worker.step(&drive).await.unwrap() {}
        drop(worker);
        drop(drive);

        let drive = build(); // Rebuild application services over the same database.
        let inventory = drive.inventory().unwrap();
        inventory
            .change("operator", &batch.id, InventoryState::Scanning)
            .await
            .unwrap();
        let mut worker = inventory.worker();
        while worker.step(&drive).await.unwrap() {}
        let batch = inventory.batch("operator", &batch.id).await.unwrap();
        assert_eq!(batch.state, InventoryState::Ready);
        assert_eq!(batch.summary.rule_matches, [1]); // repeated ID on page two
        assert_eq!(batch.observed, 5);
        assert_eq!(batch.summary.default_matches, 2);
        assert_eq!(batch.summary.pruned_directories, 1);
        assert_eq!(batch.summary.admitted_bytes, 50);
        let admitted = inventory
            .items(
                "operator",
                &batch.id,
                None,
                1,
                Some(InventoryDecision::Included),
            )
            .await
            .unwrap();
        assert_eq!(admitted.items[0].path.as_deref(), Some("shows/"));
        let cursor = admitted.next_cursor.as_deref();
        let continuation = inventory
            .items(
                "operator",
                &batch.id,
                cursor,
                2,
                Some(InventoryDecision::Included),
            )
            .await
            .unwrap();
        assert_eq!(
            continuation
                .items
                .iter()
                .map(|item| item.path.as_deref())
                .collect::<Vec<_>>(),
            [Some("child"), Some("shows/episode.mkv")]
        );
        assert!(continuation.next_cursor.is_none());
        let excluded = inventory
            .items(
                "operator",
                &batch.id,
                None,
                1,
                Some(InventoryDecision::Excluded),
            )
            .await
            .unwrap();
        assert_eq!(excluded.items[0].path, None);
        let profile = inventory
            .save_profile("operator", &batch.id, batch.revision, "Test")
            .await
            .unwrap();
        assert_eq!(
            inventory
                .profiles("operator", None, 50)
                .await
                .unwrap()
                .items[0]
                .id,
            profile.id
        );

        {
            let asked = fake.asked.lock().unwrap();
            assert_eq!(
                asked
                    .iter()
                    .filter(|call| *call == "list intake-entry")
                    .count(),
                2
            );
            assert!(asked.iter().any(|call| call == "list intake-nested"));
            assert!(
                !asked
                    .iter()
                    .any(|call| call.contains("intake-pruned") || call.contains("skip-shortcut"))
            );
            let methods = fake.drive_methods.lock().unwrap();
            assert!(!methods.is_empty());
            assert!(methods.iter().all(|method| method == "GET"));
        }

        let store = super::IntakeStore::new(harness.datastore.clone());
        {
            let large = inventory
                .start(
                    &drive,
                    "operator",
                    "intake-root",
                    "intake-scale",
                    None,
                    None,
                    vec![],
                    "scale",
                )
                .await
                .unwrap();
            while worker.step(&drive).await.unwrap() {}
            let large = inventory.batch("operator", &large.id).await.unwrap();
            assert_eq!(large.state, InventoryState::Ready);
            assert_eq!(large.observed, 70_000);
            assert_eq!(large.summary.default_matches, 70_000);
            assert_eq!(large.summary.admitted_bytes, 70_000);
        }

        let cancelled = inventory
            .start(
                &drive,
                "operator",
                "intake-root",
                "intake-entry",
                None,
                None,
                vec![],
                "cancel",
            )
            .await
            .unwrap();
        let before_cancel = fake.asked.lock().unwrap().len();
        let cancelled = inventory
            .change("operator", &cancelled.id, InventoryState::Cancelled)
            .await
            .unwrap();
        assert_eq!(cancelled.state, InventoryState::Cancelled);
        assert!(!worker.step(&drive).await.unwrap());
        assert_eq!(fake.asked.lock().unwrap().len(), before_cancel);

        let capped = inventory
            .start(
                &drive,
                "operator",
                "intake-root",
                "intake-entry",
                None,
                None,
                vec![],
                "cap",
            )
            .await
            .unwrap();
        use crate::queries::sql_runtime::{SqlArg, SqlRuntime};
        SqlRuntime::execute_write(
            &harness.datastore,
            "test_intake_near_cap",
            "UPDATE ps_intake_batches SET observed = {} WHERE id = {}",
            vec![SqlArg::I64(249_999), SqlArg::Text(capped.id.clone())],
        )
        .await
        .unwrap();
        while worker.step(&drive).await.unwrap() {}
        let capped = inventory.batch("operator", &capped.id).await.unwrap();
        assert_eq!(capped.state, InventoryState::Failed);
        assert_eq!(capped.observed, 250_000);
        assert_eq!(capped.reason.as_deref(), Some(intake::ENTRY_LIMIT));

        let tomorrow = Utc::now() + PREVIEW_TTL + chrono::Duration::seconds(1);
        // An expired batch no longer holds its request ID.
        let again = store
            .start(
                "operator",
                "request",
                InventorySnapshot {
                    source: current.source.clone(),
                    account_id: account.id.clone(),
                    credential_revision: account.credential_revision,
                    rules: vec![],
                },
                tomorrow,
            )
            .await
            .unwrap();
        assert_ne!(again.id, batch.id);
        inventory
            .change("operator", &again.id, InventoryState::Cancelled)
            .await
            .unwrap();
        assert!(!store.prune_chunk(Utc::now()).await.unwrap());
        while store.prune_chunk(tomorrow).await.unwrap() {}
        assert!(inventory.batch("operator", &batch.id).await.is_err());
        assert_eq!(
            inventory
                .profiles("operator", None, 50)
                .await
                .unwrap()
                .items[0]
                .id,
            profile.id
        );
        let denied = inventory
            .delete_profile("someone-else", &profile.id)
            .await
            .unwrap_err();
        assert_eq!(denied.validation_reason(), Some(intake::PROFILE_NOT_FOUND));
        inventory
            .delete_profile("operator", &profile.id)
            .await
            .unwrap();
        assert!(
            inventory
                .profiles("operator", None, 50)
                .await
                .unwrap()
                .items
                .is_empty()
        );
    })
    .await
    .expect("the synthetic inventory finishes within the test bound");
}

#[tokio::test]
async fn sqlite_inventory_prunes_and_resumes() {
    inventory_prunes_and_resumes(&Harness::sqlite_with_catalog().await).await;
}

#[tokio::test]
async fn postgres_inventory_prunes_and_resumes() {
    let Some(harness) = Harness::postgres_with_catalog("intake_inventory").await else {
        return;
    };
    inventory_prunes_and_resumes(&harness).await;
    harness.finish().await;
}

async fn inventory_regressions(harness: &Harness) {
    use crate::queries::sql_runtime::{SqlArg, SqlRuntime};
    use scryer_application::intake::{
        FilterAction, FilterRule, FilterSyntax, FilterTarget, INVENTORY_LIMIT, Inventory,
        InventoryDecision, InventoryObservation, InventoryPage, InventoryRepository,
        InventoryState, PREVIEW_TTL,
    };

    let mut fake = fake_drive(false).await;
    let store = Arc::new(super::IntakeStore::new(harness.datastore.clone()));
    let keys = Arc::new(RwLock::new(Some(EncryptionKey::generate())));
    let drive_store = Arc::new(DriveConnectionStore::new(harness.datastore.clone()));
    let drive = DriveConnections::new(
        drive_store.clone(),
        Arc::new(KeyedDriveSecretCipher::new(keys)),
        Arc::new(fake.gateway()),
        Arc::new(SystemDriveClock),
    )
    .with_inventory(Inventory::new(store.clone()));
    let owner = "inventory-owner";
    let other = "inventory-other";
    for user in [owner, other] {
        seed_inventory_user(harness, user).await;
    }
    drive
        .add_service_accounts(
            vec![
                SecretText::new(key_file()),
                SecretText::new(key_file_for("other@example.test")),
            ],
            None,
        )
        .await
        .unwrap();
    let accounts = drive.accounts().await.unwrap();
    let primary = accounts.iter().find(|account| account.is_primary).unwrap();
    let secondary = accounts.iter().find(|account| !account.is_primary).unwrap();
    assert_eq!(
        drive_store
            .save_root(
                DriveRoot {
                    drive_id: "intake-drive".into(),
                    drive_name: "Drive".into(),
                    folder_id: "intake-root".into(),
                    folder_name: "Root".into(),
                },
                (&primary.id, primary.credential_revision),
                Utc::now(),
            )
            .await
            .unwrap(),
        AccountWrite::Done
    );
    let inventory = drive.inventory().unwrap();
    let rules = vec![FilterRule {
        action: FilterAction::Exclude,
        target: FilterTarget::Directory,
        syntax: FilterSyntax::Glob,
        pattern: "skip/".into(),
    }];
    macro_rules! start {
        ($request:expr) => {
            inventory.start(
                &drive,
                owner,
                "intake-root",
                "intake-entry",
                None,
                None,
                rules.clone(),
                $request,
            )
        };
    }

    for (scenario, code) in [
        (IntakeScenario::Rename, refusal::LISTING_INCOMPLETE),
        (IntakeScenario::Moved, intake::FOLDER_OUTSIDE_ROOT),
        (IntakeScenario::Gone, refusal::ITEM_NOT_FOUND),
        (IntakeScenario::NotListable, refusal::FOLDER_NOT_LISTABLE),
        (IntakeScenario::Incomplete, refusal::LISTING_INCOMPLETE),
    ] {
        let before = fake.asked.lock().unwrap().len();
        let request = format!("branch-{code}-{before}");
        *fake.scenario.lock().unwrap() = scenario;
        let start = start!(&request).await.unwrap();
        let mut worker = inventory.worker();
        while worker.step(&drive).await.unwrap() {}
        let batch = inventory.batch(owner, &start.id).await.unwrap();
        assert_eq!(batch.state, InventoryState::Ready);
        assert_eq!(batch.observed, 4);
        assert_eq!(batch.summary.unusable, 1);
        assert_eq!(batch.summary.admitted_bytes, 42);
        let page = inventory
            .items(owner, &batch.id, None, 1, Some(InventoryDecision::Unusable))
            .await
            .unwrap();
        let item = &page.items[0];
        assert_eq!(item.drive_file_id, "intake-nested");
        assert_eq!(item.name.as_deref(), Some("shows"));
        assert_eq!(item.parent_path.as_deref(), Some(""));
        assert_eq!(item.reason.as_deref(), Some(code));
        let calls = fake.asked.lock().unwrap();
        if matches!(scenario, IntakeScenario::Gone) {
            assert!(calls[before..].ends_with(&[
                "intake-nested".to_owned(),
                "intake-entry".to_owned(),
                "intake-root".to_owned(),
            ]));
        }
        if matches!(scenario, IntakeScenario::NotListable) {
            assert!(
                !calls[before..]
                    .iter()
                    .any(|call| call == "intake-nested" || call == "list intake-nested")
            );
        }
    }

    for (scenario, request) in [
        (IntakeScenario::DriveAccessLost, "drive-access-lost"),
        (IntakeScenario::EntryTrashed, "entry-trashed"),
    ] {
        *fake.scenario.lock().unwrap() = IntakeScenario::SiblingFolders;
        let batch = start!(request).await.unwrap();
        let mut worker = inventory.worker();
        // The two entry pages and the first child warm the ancestor cache.
        for _ in 0..3 {
            assert!(worker.step(&drive).await.unwrap());
        }
        let pending = SqlRuntime::fetch_optional(
            harness.datastore.read_exec(),
            "SELECT COUNT(*) AS n FROM ps_intake_folders WHERE batch_id = {}",
            &[SqlArg::Text(batch.id.clone())],
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(pending.i64("n").unwrap(), 2);
        let before = fake.asked.lock().unwrap().len();
        *fake.scenario.lock().unwrap() = scenario;
        assert!(worker.step(&drive).await.unwrap());
        let failed = inventory.batch(owner, &batch.id).await.unwrap();
        assert_eq!(failed.state, InventoryState::Failed);
        assert_eq!(failed.reason.as_deref(), Some(intake::ANCHOR_UNUSABLE));
        assert_eq!(failed.summary.unusable, 0);
        let calls = fake.asked.lock().unwrap();
        assert_eq!(calls[before], "intake-sibling-a");
        assert!(
            calls[before + 1..]
                .iter()
                .any(|call| call == "intake-entry")
        );
    }

    *fake.scenario.lock().unwrap() = IntakeScenario::InvalidName;
    let batch = start!("invalid-name").await.unwrap();
    let mut worker = inventory.worker();
    while worker.step(&drive).await.unwrap() {}
    let completed = inventory.batch(owner, &batch.id).await.unwrap();
    assert_eq!(completed.state, InventoryState::Ready);
    assert_eq!(completed.summary.unusable, 2);
    let page = inventory
        .items(owner, &batch.id, None, 1, Some(InventoryDecision::Unusable))
        .await
        .unwrap();
    assert_eq!(page.items[0].drive_file_id, "intake-child");
    assert_eq!(page.items[0].parent_path.as_deref(), Some(""));
    let cursor = page.next_cursor.as_deref().expect("more unusable entries");
    let page = inventory
        .items(
            owner,
            &batch.id,
            Some(cursor),
            1,
            Some(InventoryDecision::Unusable),
        )
        .await
        .unwrap();
    assert!(page.next_cursor.is_none());
    let invalid = &page.items[0];
    assert_eq!(invalid.drive_file_id, "nested-video");
    assert_eq!(invalid.name.as_deref(), Some("invalid\0name"));
    assert_eq!(invalid.parent_path.as_deref(), Some("shows/"));
    assert_eq!(invalid.reason.as_deref(), Some(intake::PATH_INVALID));

    *fake.scenario.lock().unwrap() = IntakeScenario::RejectToken;
    let batch = start!("token-replay").await.unwrap();
    let mut worker = inventory.worker();
    for _ in 0..2 {
        assert!(worker.step(&drive).await.unwrap());
    }
    drop(worker);
    *fake.scenario.lock().unwrap() = IntakeScenario::Normal;
    let mut worker = inventory.worker();
    while worker.step(&drive).await.unwrap() {}
    let resumed = inventory.batch(owner, &batch.id).await.unwrap();
    assert_eq!(resumed.state, InventoryState::Ready);
    assert_eq!(resumed.observed, 5);
    assert_eq!(resumed.summary.rule_matches, [1]);
    assert_eq!(resumed.summary.default_matches, 2);
    assert_eq!(resumed.summary.admitted_bytes, 50);

    *fake.scenario.lock().unwrap() = IntakeScenario::RejectToken;
    let batch = start!("token-exhaustion").await.unwrap();
    // First page plus one rejected continuation per worker, across restarts.
    for _ in 0..3 {
        let mut worker = inventory.worker();
        assert!(worker.step(&drive).await.unwrap());
        assert!(worker.step(&drive).await.unwrap());
    }
    let failed = inventory.batch(owner, &batch.id).await.unwrap();
    assert_eq!(failed.state, InventoryState::Failed);
    assert_eq!(failed.reason.as_deref(), Some(refusal::PAGE_TOKEN_REJECTED));
    assert_eq!(failed.observed, 3);
    assert_eq!(failed.summary.rule_matches, [1]);

    for code in [refusal::DAILY_LIMIT_EXCEEDED, refusal::UNAVAILABLE] {
        *fake.scenario.lock().unwrap() = if code == refusal::DAILY_LIMIT_EXCEEDED {
            IntakeScenario::DailyLimit
        } else {
            IntakeScenario::Normal
        };
        let batch = start!(code).await.unwrap();
        let mut worker = inventory.worker();
        if code == refusal::UNAVAILABLE {
            while fake.list_arrived.try_recv().is_ok() {}
            fake.list_release.send_replace(false);
            let expire_list = async {
                assert_eq!(
                    fake.list_arrived.recv().await.as_deref(),
                    Some("intake-entry")
                );
                // Pause only after the request is held, so virtual time cannot
                // outrun the real socket exchange that reaches the listing.
                tokio::time::pause();
                tokio::time::advance(std::time::Duration::from_secs(60)).await;
                tokio::time::resume();
            };
            let (stepped, ()) = tokio::join!(worker.step(&drive), expire_list);
            assert!(stepped.unwrap());
            fake.list_release.send_replace(true);
        } else {
            assert!(worker.step(&drive).await.unwrap());
        }
        let paused = inventory.batch(owner, &batch.id).await.unwrap();
        assert_eq!(paused.state, InventoryState::Paused);
        assert_eq!(paused.reason.as_deref(), Some(code));
        assert_eq!(paused.observed, 0);
        inventory
            .change(owner, &batch.id, InventoryState::Cancelled)
            .await
            .unwrap();
    }
    *fake.scenario.lock().unwrap() = IntakeScenario::Normal;

    for (request, state, resume_in_flight) in [
        ("cancel-in-flight", InventoryState::Cancelled, false),
        ("pause-in-flight", InventoryState::Paused, false),
        ("resume-in-flight", InventoryState::Paused, true),
    ] {
        while fake.list_arrived.try_recv().is_ok() {}
        let batch = start!(request).await.unwrap();
        fake.list_release.send_replace(false);
        let mut worker = inventory.worker();
        let change = async {
            assert_eq!(
                fake.list_arrived.recv().await.as_deref(),
                Some("intake-entry")
            );
            let changed = inventory.change(owner, &batch.id, state).await.unwrap();
            assert_eq!(changed.state, state);
            if resume_in_flight {
                inventory
                    .change(owner, &batch.id, InventoryState::Scanning)
                    .await
                    .unwrap();
            }
            fake.list_release.send_replace(true);
        };
        let (step, ()) = tokio::join!(worker.step(&drive), change);
        assert!(step.unwrap());
        let after = inventory.batch(owner, &batch.id).await.unwrap();
        assert_eq!(
            after.state,
            if resume_in_flight {
                InventoryState::Scanning
            } else {
                state
            }
        );
        assert_eq!(
            after.observed, 0,
            "a result from the old revision was accepted"
        );
        assert!(
            inventory
                .items(owner, &batch.id, None, 10, None)
                .await
                .unwrap()
                .items
                .is_empty()
        );
        if state != InventoryState::Cancelled {
            if !resume_in_flight {
                inventory
                    .change(owner, &batch.id, InventoryState::Scanning)
                    .await
                    .unwrap();
            }
            while worker.step(&drive).await.unwrap() {}
            let finished = inventory.batch(owner, &batch.id).await.unwrap();
            assert_eq!(finished.state, InventoryState::Ready);
            assert_eq!(finished.observed, 5);
        }
    }

    for switch_account in [false, true] {
        while fake.list_arrived.try_recv().is_ok() {}
        let batch = start!(if switch_account {
            "account-change"
        } else {
            "revision-change"
        })
        .await
        .unwrap();
        fake.list_release.send_replace(false);
        let mut worker = inventory.worker();
        let change = async {
            assert_eq!(
                fake.list_arrived.recv().await.as_deref(),
                Some("intake-entry")
            );
            if switch_account {
                drive.set_primary(&secondary.id).await.unwrap();
            } else {
                drive
                    .replace_key("operator", &primary.id, SecretText::new(key_file()))
                    .await
                    .unwrap();
            }
            fake.list_release.send_replace(true);
        };
        let (step, ()) = tokio::join!(worker.step(&drive), change);
        assert!(step.unwrap());
        let failed = inventory.batch(owner, &batch.id).await.unwrap();
        assert_eq!(failed.state, InventoryState::Failed);
        assert_eq!(failed.reason.as_deref(), Some(refusal::CREDENTIAL_CHANGED));
        assert_eq!(failed.observed, 0);
    }

    let batch = start!("exact-cap").await.unwrap();
    let now = Utc::now();
    SqlRuntime::execute_write(
        &harness.datastore,
        "seed_intake_near_limit",
        "UPDATE ps_intake_batches SET observed = {} WHERE id = {}",
        vec![
            SqlArg::I64(INVENTORY_LIMIT - 1),
            SqlArg::Text(batch.id.clone()),
        ],
    )
    .await
    .unwrap();
    let work = store.work(now).await.unwrap().unwrap();
    let folder = store.next_folder(&work, now).await.unwrap().unwrap();
    store
        .accept(
            &work,
            &folder,
            InventoryPage {
                observed: 1,
                items: vec![InventoryObservation {
                    id: "last-file".into(),
                    name: "file.mkv".into(),
                    target: FilterTarget::File,
                    decision: InventoryDecision::Included,
                    path: Some("file.mkv".into()),
                    rule_index: None,
                    size_bytes: Some(1),
                    md5: None,
                    mime_type: None,
                    version: None,
                    reason: None,
                }],
                skipped_ids: vec![],
                next_token: None,
            },
            now,
        )
        .await
        .unwrap();
    let mut worker = inventory.worker();
    while worker.step(&drive).await.unwrap() {}
    let last = inventory.batch(owner, &batch.id).await.unwrap();
    assert_eq!(last.state, InventoryState::Ready);
    assert_eq!(last.observed, INVENTORY_LIMIT);
    assert_eq!(
        inventory
            .change(other, &batch.id, InventoryState::Cancelled)
            .await
            .unwrap_err()
            .validation_reason(),
        Some(intake::BATCH_NOT_FOUND)
    );
    assert_eq!(
        inventory
            .items(other, &batch.id, None, 5, None)
            .await
            .unwrap_err()
            .validation_reason(),
        Some(intake::BATCH_NOT_FOUND)
    );
    let current = store.current(owner, now).await.unwrap().unwrap();
    assert_eq!(current.batch.id, batch.id);
    assert_eq!(current.source.folder_id, "intake-entry");
    assert_eq!(current.rules, rules);
    assert!(store.current(other, now).await.unwrap().is_none());
    assert!(
        store
            .current(owner, now + PREVIEW_TTL + chrono::Duration::seconds(1))
            .await
            .unwrap()
            .is_none()
    );

    for index in 0..99 {
        let id = uuid::Uuid::new_v4().to_string();
        SqlRuntime::execute_write(
            &harness.datastore,
            "seed_intake_profile",
            "INSERT INTO ps_intake_profiles (id, owner_id, name, source, rules, updated_at)
             SELECT {}, owner_id, {}, {}, '[]', expires_at FROM ps_intake_batches WHERE id = {}",
            vec![
                SqlArg::Text(id),
                SqlArg::Text(format!("Profile {index}")),
                SqlArg::Text(serde_json::to_string(&current.source).unwrap()),
                SqlArg::Text(batch.id.clone()),
            ],
        )
        .await
        .unwrap();
    }
    inventory
        .save_profile(owner, &batch.id, last.revision, "Hundredth")
        .await
        .unwrap();
    let renamed = inventory
        .save_profile(owner, &batch.id, last.revision, "Renamed")
        .await
        .unwrap();
    assert_eq!(renamed.name, "Renamed");
    let extra = start!("profile-quota").await.unwrap();
    let mut worker = inventory.worker();
    while worker.step(&drive).await.unwrap() {}
    let extra = inventory.batch(owner, &extra.id).await.unwrap();
    assert_eq!(
        inventory
            .save_profile(owner, &extra.id, extra.revision, "Excess")
            .await
            .unwrap_err()
            .validation_reason(),
        Some(intake::PROFILE_LIMIT)
    );
}

#[tokio::test]
async fn sqlite_inventory_regressions() {
    let harness = Harness::sqlite_with_catalog().await;
    tokio::time::timeout(
        std::time::Duration::from_secs(180),
        inventory_regressions(&harness),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn postgres_inventory_regressions() {
    let Some(harness) = Harness::postgres_with_catalog("intake_regressions").await else {
        return;
    };
    tokio::time::timeout(
        std::time::Duration::from_secs(180),
        inventory_regressions(&harness),
    )
    .await
    .unwrap();
    harness.finish().await;
}

#[tokio::test]
async fn inventory_reuses_ancestors_until_expiry_and_checks_a_moved_target() {
    use scryer_application::intake::{IntakeAncestorCache, IntakePath};

    let fake = fake_drive(false).await;
    let gateway = fake.gateway();
    let key = DriveCredential {
        account_id: "inventory".into(),
        kind: DriveAccountKind::ServiceAccount,
        revision: 1,
        key: SecretText::new(key_file()),
    };
    let root = DriveRoot {
        drive_id: "intake-drive".into(),
        drive_name: "Drive".into(),
        folder_id: "intake-root".into(),
        folder_name: "Root".into(),
    };
    let at = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
    let discards = DiscardPaths::protecting(DEFAULT_DISCARDS).unwrap();
    let mut cache = IntakeAncestorCache::default();
    macro_rules! read_page {
        ($now:expr, $folder:expr, $path:expr, $token:expr) => {
            within(gateway.intake_page(
                &key,
                IntakeScope {
                    root: &root,
                    entry: Some(IntakePath {
                        folder_id: "intake-entry",
                        relative_path: $path,
                        discards: &discards,
                    }),
                    ancestors: Some((&mut cache, $now)),
                },
                $folder,
                200,
                $token,
                tokio::time::Instant::now() + ROOT_CHECKS_TIME,
            ))
            .await
        };
    }

    let first = read_page!(at, "intake-nested", "shows/", None).unwrap();
    assert_eq!(
        std::mem::take(&mut *fake.asked.lock().unwrap()),
        [
            "intake-nested",
            "intake-entry",
            "intake-root",
            "list intake-nested"
        ]
    );
    let warm = at + chrono::Duration::seconds(30);
    for (folder, path) in [
        ("intake-sibling-a", "intake-sibling-a/"),
        ("intake-sibling-b", "intake-sibling-b/"),
    ] {
        let sibling = read_page!(warm, folder, path, None).unwrap();
        assert_eq!(sibling.items[0].id, format!("{folder}-video"));
        assert_eq!(
            std::mem::take(&mut *fake.asked.lock().unwrap()),
            [folder.to_owned(), format!("list {folder}")]
        );
    }
    let cached = read_page!(warm, "intake-nested", "shows/", Some("continuation")).unwrap();
    assert_eq!(first.items[0].id, cached.items[0].id);
    assert_eq!(
        std::mem::take(&mut *fake.asked.lock().unwrap()),
        ["intake-nested", "list intake-nested"]
    );
    let expired = read_page!(
        at + chrono::Duration::minutes(5),
        "intake-nested",
        "shows/",
        None
    )
    .unwrap();
    assert_eq!(expired.items[0].id, first.items[0].id);
    assert_eq!(
        std::mem::take(&mut *fake.asked.lock().unwrap()),
        [
            "intake-nested",
            "intake-entry",
            "intake-root",
            "list intake-nested"
        ]
    );
    *fake.scenario.lock().unwrap() = IntakeScenario::Moved;
    let error = read_page!(
        at + chrono::Duration::seconds(301),
        "intake-nested",
        "shows/",
        None
    )
    .unwrap_err();
    assert_eq!(error, intake::FOLDER_OUTSIDE_ROOT);
    assert_eq!(*fake.asked.lock().unwrap(), ["intake-nested"]);
}

#[tokio::test]
async fn the_configured_and_the_default_discards_are_never_listed_or_entered() {
    use scryer_application::intake::IntakePath;

    let fake = fake_drive(false).await;
    let gateway = fake.gateway();
    let key = DriveCredential {
        account_id: "discards".into(),
        kind: DriveAccountKind::ServiceAccount,
        revision: 1,
        key: SecretText::new(key_file()),
    };
    let root = DriveRoot {
        drive_id: "intake-drive".into(),
        drive_name: "Drive".into(),
        folder_id: "intake-drive".into(),
        folder_name: "Drive".into(),
    };
    let deadline = || tokio::time::Instant::now() + ROOT_CHECKS_TIME;
    for (configured, listings, refused) in [
        (
            DEFAULT_DISCARDS,
            vec![
                (
                    "intake-drive",
                    vec!["intake-downloads", "intake-homonym-top"],
                ),
                ("intake-downloads", vec!["intake-quarantine"]),
                (
                    "intake-quarantine",
                    vec!["intake-archive", "intake-homonym"],
                ),
                ("intake-archive", vec!["intake-old-season"]),
            ],
            vec!["intake-discards"],
        ),
        (
            "Downloads/Quarentena/J\u{e1} vistos",
            vec![
                (
                    "intake-drive",
                    vec!["intake-downloads", "intake-homonym-top"],
                ),
                ("intake-downloads", vec!["intake-quarantine"]),
                ("intake-quarantine", vec!["intake-homonym"]),
                ("intake-homonym", vec![]),
            ],
            vec!["intake-discards", "intake-archive", "intake-old-season"],
        ),
        (
            "Descartados",
            vec![
                ("intake-drive", vec!["intake-downloads"]),
                ("intake-downloads", vec!["intake-quarantine"]),
            ],
            vec!["intake-discards", "intake-homonym-top"],
        ),
    ] {
        let discards = DiscardPaths::protecting(configured).unwrap();
        let scope = |folder_id, relative_path| IntakeScope {
            root: &root,
            entry: Some(IntakePath {
                folder_id,
                relative_path,
                discards: &discards,
            }),
            ancestors: None,
        };
        for (folder, expected) in listings {
            within(gateway.check_intake_anchor(&key, &root, folder, &discards, deadline()))
                .await
                .unwrap();
            let page =
                within(gateway.intake_page(&key, scope(folder, ""), folder, 200, None, deadline()))
                    .await
                    .unwrap();
            let ids: Vec<_> = page.items.iter().map(|item| item.id.as_str()).collect();
            assert_eq!(ids, expected, "{configured}: {folder}");
            assert_eq!(page.observed, expected.len());
            assert!(page.skipped_ids.is_empty());
        }
        for folder in refused {
            let anchor =
                within(gateway.check_intake_anchor(&key, &root, folder, &discards, deadline()))
                    .await;
            assert_eq!(
                anchor,
                Err(intake::ANCHOR_UNUSABLE),
                "{configured}: {folder}"
            );
            fake.asked.lock().unwrap().clear();
            let page =
                within(gateway.intake_page(&key, scope(folder, ""), folder, 200, None, deadline()))
                    .await;
            assert_eq!(
                page.unwrap_err(),
                intake::ANCHOR_UNUSABLE,
                "{configured}: {folder}"
            );
            assert!(
                !fake
                    .asked
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|call| call.starts_with("list "))
            );
        }
    }
    // A folder observed before the path was configured is not read after it.
    let discards = DiscardPaths::protecting("Downloads/Quarentena/J\u{e1} vistos").unwrap();
    let page = within(gateway.intake_page(
        &key,
        IntakeScope {
            root: &root,
            entry: Some(IntakePath {
                folder_id: "intake-quarantine",
                relative_path: "J\u{e1} vistos/Season/",
                discards: &discards,
            }),
            ancestors: None,
        },
        "intake-old-season",
        200,
        None,
        deadline(),
    ))
    .await;
    assert_eq!(page.unwrap_err(), intake::ANCHOR_UNUSABLE);
}

async fn an_inventory_reads_the_discard_path_of_its_drive(harness: &Harness) {
    use crate::queries::sql_runtime::SqlRuntime;
    use scryer_application::intake::{Inventory, InventoryState};

    seed_inventory_user(harness, "operator").await;
    let fake = fake_drive(false).await;
    let store = Arc::new(DriveConnectionStore::new(harness.datastore.clone()));
    let drive = DriveConnections::new(
        store.clone(),
        Arc::new(KeyedDriveSecretCipher::new(Arc::new(RwLock::new(Some(
            EncryptionKey::generate(),
        ))))),
        Arc::new(fake.gateway()),
        Arc::new(SystemDriveClock),
    )
    .with_inventory(Inventory::new(Arc::new(super::IntakeStore::new(
        harness.datastore.clone(),
    ))));
    drive
        .add_service_accounts(vec![SecretText::new(key_file())], None)
        .await
        .unwrap();
    let account = drive.accounts().await.unwrap().remove(0);
    let root = DriveRoot {
        drive_id: "intake-drive".into(),
        drive_name: "Drive".into(),
        folder_id: "intake-drive".into(),
        folder_name: "Drive".into(),
    };
    assert_eq!(store.discard_path("intake-drive").await.unwrap(), None);
    assert_eq!(
        store
            .save_root(root, (&account.id, 1), Utc::now())
            .await
            .unwrap(),
        AccountWrite::Done
    );
    assert_eq!(
        store.discard_path("intake-drive").await.unwrap().as_deref(),
        Some(DEFAULT_DISCARDS)
    );
    let inventory = drive.inventory().unwrap();
    for (configured, entry, state, observed) in [
        // Quarantine, its two folders and the season inside one of them.
        (None, "intake-downloads", InventoryState::Ready, 4),
        (None, "intake-archive", InventoryState::Ready, 1),
        (
            Some("Downloads/Quarentena/J\u{e1} vistos"),
            "intake-downloads",
            InventoryState::Ready,
            2,
        ),
        (
            Some("Downloads/Quarentena/J\u{e1} vistos"),
            "intake-archive",
            InventoryState::Failed,
            0,
        ),
        (
            Some("Downloads/Quarentena/J\u{e1} vistos"),
            "intake-discards",
            InventoryState::Failed,
            0,
        ),
    ] {
        if let Some(path) = configured {
            SqlRuntime::execute_write(
                &harness.datastore,
                "test_configure_discard_path",
                "UPDATE ps_drive_roots SET discard_path = {} WHERE drive_id = {}",
                vec![
                    SqlArg::Text(path.into()),
                    SqlArg::Text("intake-drive".into()),
                ],
            )
            .await
            .unwrap();
        }
        let request = format!("{entry}-{}", configured.is_some());
        let batch = inventory
            .start(
                &drive,
                "operator",
                "intake-drive",
                entry,
                None,
                None,
                vec![],
                &request,
            )
            .await
            .unwrap();
        let mut worker = inventory.worker();
        while worker.step(&drive).await.unwrap() {}
        let batch = inventory.batch("operator", &batch.id).await.unwrap();
        assert_eq!(batch.state, state, "{request}");
        assert_eq!(batch.observed, observed, "{request}");
        assert_eq!(
            batch.reason.as_deref(),
            (state == InventoryState::Failed).then_some(intake::ANCHOR_UNUSABLE),
            "{request}"
        );
    }
}

#[tokio::test]
async fn sqlite_inventory_discard_path() {
    within(an_inventory_reads_the_discard_path_of_its_drive(
        &Harness::sqlite_with_catalog().await,
    ))
    .await;
}

#[tokio::test]
async fn postgres_inventory_discard_path() {
    let Some(harness) = Harness::postgres_with_catalog("intake_discard_path").await else {
        return;
    };
    within(an_inventory_reads_the_discard_path_of_its_drive(&harness)).await;
    harness.finish().await;
}

async fn drive_writer_is_bound_to_approval_and_credential(harness: &Harness) {
    let store = Arc::new(DriveConnectionStore::new(harness.datastore.clone()));
    let cipher = Arc::new(KeyedDriveSecretCipher::new(Arc::new(RwLock::new(Some(
        EncryptionKey::generate(),
    )))));
    let mut account = new_account("writer", "fixture@example.invalid", "key");
    let key = key_file();
    account.secret = cipher.seal("writer", 1, &SecretText::new(&key)).unwrap();
    store.insert_accounts(vec![account]).await.unwrap();
    store
        .save_root(root(1), ("writer", 1), Utc::now())
        .await
        .unwrap();
    let gateway = Arc::new(GoogleDriveGateway::new());
    let drive = DriveConnections::new(
        store.clone(),
        cipher,
        gateway.clone(),
        Arc::new(SystemDriveClock),
    );
    assert!(matches!(drive.write_client("writer", 1).await, Err(error)
        if error.validation_reason() == Some(refusal::WRITE_DISABLED)));
    let (pending, event) = drive
        .set_write_access("operator", "writer", 0, true)
        .await
        .unwrap();
    assert!(pending.is_none());
    let event = event.unwrap();
    assert_eq!(event.actor_user_id.as_deref(), Some("operator"));
    assert!(matches!(
        event.payload,
        scryer_domain::DomainEventPayload::ConfigurationChanged(ref data)
            if data.resource_id.as_deref() == Some("writer")
                && data.resource_type == "drive_account_write_access"
                && data.action == scryer_domain::ConfigurationChangeAction::Saved
    ));
    // Readers can outlive their accounts. Building a writer must not retire
    // any of those in-flight operations, even when the cache is full.
    let readers: Vec<_> = (0..MAX_ACCOUNTS)
        .map(|index| {
            gateway
                .client(&DriveCredential {
                    account_id: format!("reader-{index}"),
                    kind: DriveAccountKind::ServiceAccount,
                    revision: 1,
                    key: SecretText::new(&key),
                })
                .unwrap()
        })
        .collect();
    let writer = drive.write_client("writer", 1).await.unwrap();
    assert!(readers.iter().all(|client| !client.is_retired()));
    assert_eq!(gateway.clients().held.len(), MAX_ACCOUNTS);
    assert!(!gateway.clients().held.contains_key("writer"));
    assert!(Arc::ptr_eq(
        &writer,
        &drive.write_client("writer", 1).await.unwrap()
    ));
    assert!(
        matches!(drive.set_write_access("operator", "writer", 0, false).await,
        Err(error) if error.validation_reason() == Some(refusal::WRITE_REVISION_CONFLICT))
    );

    let (_, disable) = drive
        .set_write_access("operator", "writer", 1, false)
        .await
        .unwrap();
    assert!(matches!(
        disable.unwrap().payload,
        scryer_domain::DomainEventPayload::ConfigurationChanged(ref data)
            if data.action == scryer_domain::ConfigurationChangeAction::Deleted
    ));
    assert!(matches!(drive.write_client("writer", 1).await, Err(error)
        if error.validation_reason() == Some(refusal::WRITE_DISABLED)));
    drive
        .set_write_access("operator", "writer", 2, true)
        .await
        .unwrap();
    assert!(!Arc::ptr_eq(
        &writer,
        &drive.write_client("writer", 1).await.unwrap(),
    ));
}

async fn probe_writer(writer: &scryer_google_drive::DriveWriter) -> DriveWriteOutcome {
    // An invalid generated ID keeps the probe local even if retirement fails.
    writer
        .create_folder(
            "",
            &DriveWriteDestination {
                parent: DriveWriteParent {
                    id: "diagnostic-folder".into(),
                    parent_id: None,
                    name: "Root".into(),
                    drive_id: "diagnostic-drive".into(),
                },
                name: "Fixture".into(),
            },
        )
        .await
}

async fn held_writer_refuses_after_service_changes(lose_reply: bool) {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Change {
        Disable,
        ReplaceKey,
        RemoveAccount,
        SaveRoot,
        RemoveRoot,
    }
    let key = key_file();
    let replacement_key = key_file();
    let other_key = key_file_for("other@example.invalid");
    for change in [
        Change::Disable,
        Change::ReplaceKey,
        Change::RemoveAccount,
        Change::SaveRoot,
        Change::RemoveRoot,
    ] {
        // Each change starts from its own migrated catalog, so the bound is per change.
        within(async {
            let harness = Harness::sqlite_with_catalog().await;
            let remote = fake_drive(false).await;
            let (committed, _) = mpsc::unbounded_channel();
            let (_release, released) = watch::channel(true);
            let store = Arc::new(SlowAnswer {
                inner: DriveConnectionStore::new(harness.datastore),
                committed,
                release: released,
                lose_reply: AtomicBool::new(false),
            });
            let drive = DriveConnections::new(
                store.clone(),
                Arc::new(KeyedDriveSecretCipher::new(Arc::new(RwLock::new(Some(
                    EncryptionKey::generate(),
                ))))),
                Arc::new(remote.gateway()),
                Arc::new(SystemDriveClock),
            );
            drive
                .add_service_accounts(vec![SecretText::new(key.clone())], None)
                .await
                .unwrap();
            drive
                .save_root("diagnostic-drive", "diagnostic-folder")
                .await
                .unwrap();
            if change == Change::RemoveAccount {
                drive
                    .add_service_accounts(vec![SecretText::new(other_key.clone())], None)
                    .await
                    .unwrap();
            }
            let id = drive.accounts().await.unwrap().pop().unwrap().id;
            drive
                .set_write_access("operator", &id, 0, true)
                .await
                .unwrap();
            let writer = drive.write_client(&id, 1).await.unwrap();
            let conflict = drive.set_write_access("operator", &id, 0, false).await;
            assert!(matches!(conflict, Err(error)
                    if error.validation_reason() == Some(refusal::WRITE_REVISION_CONFLICT)));
            assert_eq!(
                probe_writer(&writer).await,
                DriveWriteOutcome::Refused {
                    code: refusal::REQUEST_INVALID,
                    retry_after: None,
                }
            );

            store.lose_reply.store(lose_reply, Ordering::SeqCst);
            let result = match change {
                Change::Disable => drive
                    .set_write_access("operator", &id, 1, false)
                    .await
                    .map(drop),
                Change::ReplaceKey => drive
                    .replace_key("operator", &id, SecretText::new(replacement_key.clone()))
                    .await
                    .map(drop),
                Change::RemoveAccount => drive.remove_account("operator", &id).await.map(drop),
                Change::SaveRoot => drive
                    .save_root("diagnostic-drive", "diagnostic-other-folder")
                    .await
                    .map(drop),
                Change::RemoveRoot => drive.remove_root("diagnostic-drive").await,
            };
            if lose_reply {
                assert!(
                    matches!(result, Err(AppError::Repository(_))),
                    "{change:?}: {result:?}"
                );
            } else {
                result.unwrap();
            }
            assert_eq!(
                probe_writer(&writer).await,
                DriveWriteOutcome::Refused {
                    code: refusal::CREDENTIAL_INVALID,
                    retry_after: None,
                },
                "{change:?}, lost reply: {lose_reply}"
            );
            let (revision, reason) = match change {
                Change::SaveRoot => {
                    assert_eq!(
                        drive.roots().await.unwrap()[0].folder_id,
                        "diagnostic-other-folder"
                    );
                    let current = drive.write_client(&id, 1).await.unwrap();
                    assert!(!Arc::ptr_eq(&current, &writer));
                    return;
                }
                Change::RemoveRoot => {
                    assert!(drive.roots().await.unwrap().is_empty());
                    (1, refusal::REQUEST_INVALID)
                }
                Change::ReplaceKey => {
                    assert!(matches!(drive.write_client(&id, 1).await, Err(error)
                            if error.validation_reason() == Some(refusal::CREDENTIAL_CHANGED)));
                    (2, refusal::WRITE_DISABLED)
                }
                Change::Disable => (1, refusal::WRITE_DISABLED),
                Change::RemoveAccount => (1, refusal::ACCOUNT_NOT_FOUND),
            };
            let refusal = match drive.write_client(&id, revision).await {
                Err(
                    AppError::ValidationRefused { reason, .. }
                    | AppError::NotFoundReason { reason, .. },
                ) => Some(reason),
                _ => None,
            };
            assert_eq!(
                refusal,
                Some(reason),
                "{change:?}, lost reply: {lose_reply}"
            );
        })
        .await;
    }
}

#[tokio::test]
async fn held_writer_refuses_after_service_changes_commit() {
    held_writer_refuses_after_service_changes(false).await;
}

#[tokio::test]
async fn held_writer_refuses_after_service_changes_even_if_the_commit_reply_is_lost() {
    held_writer_refuses_after_service_changes(true).await;
}

async fn indirect_drive_write_revocations_are_audited(harness: &Harness) {
    let store = Arc::new(DriveConnectionStore::new(harness.datastore.clone()));
    let remote = fake_drive(false).await;
    let drive = DriveConnections::new(
        store,
        Arc::new(KeyedDriveSecretCipher::new(Arc::new(RwLock::new(Some(
            EncryptionKey::generate(),
        ))))),
        Arc::new(remote.gateway()),
        Arc::new(SystemDriveClock),
    );
    let key = key_file();
    drive
        .add_service_accounts(vec![SecretText::new(key.clone())], None)
        .await
        .unwrap();
    let id = drive.accounts().await.unwrap()[0].id.clone();

    let before = count_rows(harness, "domain_events").await;
    let event = drive
        .replace_key("operator", &id, SecretText::new(key))
        .await
        .unwrap();
    assert!(event.is_none());
    assert_eq!(count_rows(harness, "domain_events").await, before);

    drive
        .set_write_access("granting-operator", &id, 1, true)
        .await
        .unwrap();
    let event = drive
        .replace_key("rotating-operator", &id, SecretText::new(key_file()))
        .await
        .unwrap();
    assert_stored_drive_revocation(harness, event, &id, "rotating-operator").await;
    let current = drive.accounts().await.unwrap().pop().unwrap();
    assert_eq!(current.write_access.revision, 3);
    assert!(current.current_write_grant().is_none());
    assert_eq!(count_rows(harness, "domain_events").await, before + 2);

    drive
        .set_write_access("granting-operator", &id, 3, true)
        .await
        .unwrap();
    let event = drive
        .remove_account("removing-operator", &id)
        .await
        .unwrap();
    assert_stored_drive_revocation(harness, event, &id, "removing-operator").await;
    assert_eq!(count_rows(harness, "domain_events").await, before + 4);

    drive
        .add_service_accounts(vec![SecretText::new(key_file())], None)
        .await
        .unwrap();
    let read_only = drive.accounts().await.unwrap()[0].id.clone();
    let event = drive.remove_account("operator", &read_only).await.unwrap();
    assert!(event.is_none());
    assert_eq!(count_rows(harness, "domain_events").await, before + 4);

    let id = connect_fixture_google_account(&drive, &remote).await;
    let flow = drive
        .begin_oauth("operator", Some(&id), None, false)
        .await
        .unwrap();
    let event = drive
        .finish_oauth("operator", &flow.flow_id, SecretText::new("reconnect"))
        .await
        .unwrap();
    assert!(event.is_none());
    assert_eq!(count_rows(harness, "domain_events").await, before + 4);

    *remote.scenario.lock().unwrap() = IntakeScenario::OAuthWrite;
    let (flow, _) = drive
        .set_write_access("granting-operator", &id, 1, true)
        .await
        .unwrap();
    drive
        .finish_oauth(
            "granting-operator",
            &flow.unwrap().flow_id,
            SecretText::new("grant"),
        )
        .await
        .unwrap();

    *remote.scenario.lock().unwrap() = IntakeScenario::OAuthReadonly;
    let flow = drive
        .begin_oauth("reconnecting-operator", Some(&id), None, false)
        .await
        .unwrap();
    let event = drive
        .finish_oauth(
            "reconnecting-operator",
            &flow.flow_id,
            SecretText::new("reconnect"),
        )
        .await
        .unwrap();
    assert_stored_drive_revocation(harness, event, &id, "reconnecting-operator").await;
    assert!(
        drive.accounts().await.unwrap()[0]
            .current_write_grant()
            .is_none()
    );
    assert_eq!(count_rows(harness, "domain_events").await, before + 6);
}

async fn connect_fixture_google_account(drive: &DriveConnections, remote: &FakeDrive) -> String {
    *remote.scenario.lock().unwrap() = IntakeScenario::OAuthReadonly;
    let client = SecretText::new(r#"{"client_id":"fixture","client_secret":"synthetic-secret"}"#);
    let flow = drive
        .begin_oauth("operator", None, Some(client), false)
        .await
        .unwrap();
    drive
        .finish_oauth("operator", &flow.flow_id, SecretText::new("connect"))
        .await
        .unwrap();
    drive.accounts().await.unwrap().pop().unwrap().id
}

async fn assert_stored_drive_revocation(
    harness: &Harness,
    event: Option<scryer_domain::DomainEvent>,
    account_id: &str,
    actor_id: &str,
) {
    let event = event.expect("the committed revocation is returned for publication");
    assert_eq!(event.actor_user_id.as_deref(), Some(actor_id));
    assert!(matches!(
        event.payload,
        scryer_domain::DomainEventPayload::ConfigurationChanged(ref data)
            if data.resource_type == "drive_account_write_access"
                && data.resource_id.as_deref() == Some(account_id)
                && data.action == scryer_domain::ConfigurationChangeAction::Deleted
    ));
    assert_eq!(
        harness
            .count(
                "SELECT COUNT(*) AS n FROM domain_events WHERE event_id = {} AND actor_user_id = {}",
                &[SqlArg::Text(event.event_id), SqlArg::Text(actor_id.to_owned())],
            )
            .await,
        1
    );
}

#[tokio::test]
async fn sqlite_indirect_drive_write_revocations_are_audited() {
    within(async {
        let harness = Harness::sqlite_with_catalog().await;
        indirect_drive_write_revocations_are_audited(&harness).await;
    })
    .await;
}

#[tokio::test]
async fn postgres_indirect_drive_write_revocations_are_audited() {
    within(async {
        let Some(harness) = Harness::postgres_with_catalog("drive_write_revocations").await else {
            return;
        };
        indirect_drive_write_revocations_are_audited(&harness).await;
        harness.finish().await;
    })
    .await;
}

#[tokio::test]
async fn root_diagnostics_record_a_revoked_google_account() {
    within(async {
        let harness = Harness::sqlite_with_catalog().await;
        let remote = fake_drive(false).await;
        let store = Arc::new(DriveConnectionStore::new(harness.datastore));
        let drive = DriveConnections::new(
            store.clone(),
            Arc::new(KeyedDriveSecretCipher::new(Arc::new(RwLock::new(Some(
                EncryptionKey::generate(),
            ))))),
            Arc::new(remote.gateway()),
            Arc::new(SystemDriveClock),
        );
        let id = connect_fixture_google_account(&drive, &remote).await;
        store
            .save_root(root(1), (&id, 1), Utc::now())
            .await
            .unwrap();
        *remote.scenario.lock().unwrap() = IntakeScenario::OAuthRevoked;

        let checks = drive.diagnose_roots(&id).await.unwrap();
        assert_eq!(checks[0].access, Err(refusal::OAUTH_REVOKED));
        let current = drive.accounts().await.unwrap().pop().unwrap();
        assert_eq!(
            current.last_test_reason.as_deref(),
            Some(refusal::OAUTH_REVOKED)
        );
    })
    .await;
}

#[tokio::test]
async fn sqlite_drive_writer_is_bound_to_approval_and_credential() {
    within(async {
        let harness = Harness::sqlite_with_catalog().await;
        drive_writer_is_bound_to_approval_and_credential(&harness).await;
    })
    .await;
}

#[tokio::test]
async fn postgres_drive_writer_is_bound_to_approval_and_credential() {
    within(async {
        let Some(harness) = Harness::postgres_with_catalog("drive_write_access").await else {
            return;
        };
        drive_writer_is_bound_to_approval_and_credential(&harness).await;
        harness.finish().await;
    })
    .await;
}

#[tokio::test]
async fn root_diagnostics_use_only_drive_gets_once_per_resource() {
    within(async {
        let harness = Harness::sqlite_with_catalog().await;
        let remote = fake_drive(false).await;
        let store = Arc::new(DriveConnectionStore::new(harness.datastore));
        let cipher = Arc::new(KeyedDriveSecretCipher::new(Arc::new(RwLock::new(Some(
            EncryptionKey::generate(),
        )))));
        let mut account = new_account("diagnostic", "fixture@example.invalid", "key");
        account.secret = cipher
            .seal("diagnostic", 1, &SecretText::new(key_file()))
            .unwrap();
        store.insert_accounts(vec![account]).await.unwrap();
        let drive = DriveConnections::new(
            store.clone(),
            cipher,
            Arc::new(remote.gateway()),
            Arc::new(SystemDriveClock),
        );
        assert!(drive.diagnose_roots("diagnostic").await.unwrap().is_empty());
        assert!(remote.asked.lock().unwrap().is_empty());
        let now = Utc::now();
        let valid = DriveRoot {
            drive_id: "diagnostic-drive".into(),
            drive_name: "Accessible".into(),
            folder_id: "diagnostic-folder".into(),
            folder_name: "Test folder".into(),
        };
        let absent = DriveRoot {
            drive_id: "absent-drive".into(),
            drive_name: "Unavailable".into(),
            folder_id: "gone".into(),
            folder_name: "Missing folder".into(),
        };
        for root in [valid, absent] {
            store.save_root(root, ("diagnostic", 1), now).await.unwrap();
        }

        let checks = drive.diagnose_roots("diagnostic").await.unwrap();
        assert_eq!(checks.len(), 2);
        assert_eq!(checks[0].drive_id, "diagnostic-drive");
        let caps = checks[0].access.as_ref().unwrap();
        assert!(caps.can_add_children);
        assert!(caps.can_move_children_within_drive);
        assert!(!caps.can_move_children_out_of_drive);
        assert!(!caps.can_rename);
        assert!(caps.can_copy);
        assert_eq!(caps.can_delete, Some(true));
        assert_eq!(caps.warnings, [refusal::ACCOUNT_CAN_DELETE]);
        assert_eq!(checks[1].access, Err(refusal::ITEM_NOT_FOUND));
        let mut asked = remote.asked.lock().unwrap().clone();
        asked.sort();
        assert_eq!(asked, ["diagnostic-drive", "diagnostic-folder", "gone"]);
        assert_eq!(*remote.drive_methods.lock().unwrap(), ["GET", "GET", "GET"]);
    })
    .await;
}
