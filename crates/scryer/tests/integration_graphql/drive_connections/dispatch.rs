use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::{Path, Query, Request, State};
use axum::http::{Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{DateTime, TimeDelta, Utc};
use scryer_application::AppUseCase;
use scryer_application::drive_connections::ports::{
    AccountWrite, DriveClock, DriveRepository, DriveSecretCipher, NewDriveAccount,
};
use scryer_application::drive_connections::{
    DriveAccount, DriveAccountKind, DriveRoot, SecretText,
};
use scryer_application::intake::archive_scope::{
    ArchiveRepository, LibraryDriveProof, SetLibraryDriveBinding,
};
use scryer_application::intake::execution::undo::{UndoRequest, UndoScope};
use scryer_application::intake::execution::worker::{Binding, Change, Receipt};
use scryer_application::intake::execution::{
    Command, Control, Effect, EffectState, Execution, FOLDER_KEY_PREFIX, Repository, Run, RunState,
};
use scryer_application::intake::{InventorySource, refusal};
use scryer_infrastructure_sql::runtime::{SqlArg, SqlRuntime, StoreDatastore};
use tokio::sync::{Barrier, Notify};

use super::*;

const ACCOUNT: &str = "writer-account";
const OTHER: &str = "other-account";
const RUN: &str = "6f0c2f0e-5d3b-4c57-9a3e-1b7d0f4c8a21";
const MD5: &str = "0123456789abcdef0123456789abcdef";
const CATALOG_TITLE_NFD: &str = "Se\u{301}rie";
const CATALOG_SEASON_NFD: &str = "E\u{301}poca 01";
const CATALOG_TITLE_NFC: &str = "Série";
const CATALOG_SEASON_NFC: &str = "Época 01";
const COPY_NAME: &str = "Cópia.mkv";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum ReadKind {
    Review,
    Destination,
    Ancestor,
    FinalSource,
}

#[derive(Debug, PartialEq, Eq)]
enum DriveRequest {
    Get(ReadKind, String),
    List(String, bool),
    Patch,
}

struct ReadBarrier {
    keys: [(ReadKind, &'static str); 2],
    gate: Arc<Barrier>,
}

struct Clock(Mutex<DateTime<Utc>>);

impl Clock {
    fn set(&self, now: DateTime<Utc>) {
        *self.0.lock().unwrap() = now;
    }
}

impl DriveClock for Clock {
    fn now(&self) -> DateTime<Utc> {
        *self.0.lock().unwrap()
    }
}

type PendingPatch = (String, tokio::sync::oneshot::Sender<StatusCode>);
type PatchQueue = tokio::sync::mpsc::UnboundedReceiver<PendingPatch>;

struct Remote {
    barrier: Mutex<Option<tokio::sync::mpsc::UnboundedSender<PendingPatch>>>,
    active: AtomicU64,
    peak: AtomicU64,
    journal: Arc<IntakeStore>,
    clock: Arc<Clock>,
    source: Mutex<(String, u64)>,
    patches: Mutex<Vec<(String, String)>>,
    preexisting_archive_folders: bool,
    catalog_review: bool,
    folders: Mutex<HashMap<String, Value>>,
    generated: Mutex<Vec<String>>,
    writes: Mutex<Vec<String>>,
    changed_version: AtomicU64,
    retained_version: AtomicU64,
    published_version: Option<AtomicU64>,
    rate_limit_source: AtomicBool,
    rate_limit_survivor: AtomicBool,
    delay_survivor: AtomicBool,
    lose_folder_reply: AtomicBool,
    pause_at_recovery: AtomicBool,
    pause_at_proof: AtomicBool,
    pause_at_destination: AtomicBool,
    lose_reply: AtomicBool,
    proof_requested: Notify,
    release_proof: Notify,
    requests: Mutex<Vec<DriveRequest>>,
    read_barrier: Mutex<Option<ReadBarrier>>,
    moved_season: AtomicBool,
    paged_homonym: AtomicBool,
}

impl Remote {
    fn creates_catalog_folders(&self) -> bool {
        !self.preexisting_archive_folders && self.published_version.is_some()
    }

    fn item(&self, id: &str) -> Option<Value> {
        let (name, parent, version, folder) = match id {
            "drive" => ("Shared", String::new(), 1, true),
            "incoming" => ("Incoming", "drive".into(), 1, true),
            "downloads" => ("Downloads", "drive".into(), 1, true),
            "discards" => ("Descartados", "downloads".into(), 1, true),
            "title" if self.catalog_review => ("Fixture Show", "discards".into(), 1, true),
            "season" if self.catalog_review => ("Temporada 1", "title".into(), 1, true),
            "title" if self.preexisting_archive_folders => ("Title", "discards".into(), 1, true),
            "season" if self.preexisting_archive_folders => {
                let parent = if self.moved_season.load(Ordering::SeqCst) {
                    "incoming"
                } else {
                    "title"
                };
                ("Filme", parent.into(), 1, true)
            }
            "retained" => (
                "Retained.mkv",
                "incoming".into(),
                self.retained_version.load(Ordering::SeqCst),
                false,
            ),
            "published" if self.published_version.is_some() => {
                ("Published", "drive".into(), 1, true)
            }
            "published-title" if self.creates_catalog_folders() => {
                (CATALOG_TITLE_NFD, "published".into(), 1, true)
            }
            "published-season" if self.creates_catalog_folders() => {
                (CATALOG_SEASON_NFD, "published-title".into(), 1, true)
            }
            "published-season" if self.published_version.is_some() => {
                ("Season 01", "published".into(), 1, true)
            }
            "published-neighbor" if self.published_version.is_some() => {
                ("Neighbor.mkv", "published-season".into(), 7, false)
            }
            "published-copy" => {
                let version = self.published_version.as_ref()?.load(Ordering::SeqCst);
                if version == 0 {
                    return None;
                }
                ("Episode.mkv", "published-season".into(), version, false)
            }
            "incoming-neighbor" => ("Neighbor.mkv", "incoming".into(), 1, false),
            "archive-neighbor" => ("Other title", "discards".into(), 1, true),
            "changed" => (
                "Changed.mkv",
                "incoming".into(),
                self.changed_version.load(Ordering::SeqCst),
                false,
            ),
            "source" => {
                let (parent, version) = self.source.lock().unwrap().clone();
                (COPY_NAME, parent, version, false)
            }
            _ => return self.folders.lock().unwrap().get(id).cloned(),
        };
        let md5 = if self.catalog_review && id == "published-copy" {
            "fedcba9876543210fedcba9876543210"
        } else {
            MD5
        };
        Some(json!({
            "id": id, "name": name, "driveId": "drive", "trashed": false,
            "parents": if parent.is_empty() { vec![] } else { vec![parent] },
            "mimeType": if folder { "application/vnd.google-apps.folder" } else { "video/x-matroska" },
            "size": "10", "version": version.to_string(), "md5Checksum": md5,
            "capabilities": {"canAddChildren": true, "canListChildren": true,
                "canRename": true, "canMoveItemWithinDrive": true, "canCopy": true}
        }))
    }
}

async fn item(
    State(remote): State<Arc<Remote>>,
    Path(id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let fields = query["fields"].as_str();
    let kind = if fields.ends_with("capabilities(canCopy,canRename,canMoveItemWithinDrive)") {
        ReadKind::FinalSource
    } else if fields.ends_with("capabilities(canAddChildren,canListChildren)") {
        ReadKind::Destination
    } else if fields.ends_with("trashed,driveId") {
        ReadKind::Ancestor
    } else {
        ReadKind::Review
    };
    remote
        .requests
        .lock()
        .unwrap()
        .push(DriveRequest::Get(kind, id.clone()));
    let barrier = remote
        .read_barrier
        .lock()
        .unwrap()
        .as_ref()
        .and_then(|barrier| {
            barrier
                .keys
                .contains(&(kind, id.as_str()))
                .then(|| barrier.gate.clone())
        });
    if let Some(barrier) = barrier {
        barrier.wait().await;
    }
    if id == "retained" && remote.delay_survivor.swap(false, Ordering::SeqCst) {
        // The endpoint clock skips backoff. Model a late reply on the
        // dispatcher's own clock independently of the HTTP retry budget.
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(16)).await;
        tokio::time::resume();
    }
    if (id == "source" && remote.rate_limit_source.load(Ordering::SeqCst))
        || (id == "retained" && remote.rate_limit_survivor.load(Ordering::SeqCst))
    {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({"error":{"code":429}})),
        )
            .into_response();
    }
    if (id == "source"
        && kind == ReadKind::Review
        && remote.pause_at_recovery.swap(false, Ordering::SeqCst))
        || (id == "source"
            && kind == ReadKind::FinalSource
            && remote.pause_at_proof.swap(false, Ordering::SeqCst))
        || (id == "season"
            && kind == ReadKind::Destination
            && remote.pause_at_destination.swap(false, Ordering::SeqCst))
    {
        remote.proof_requested.notify_one();
        remote.release_proof.notified().await;
    }
    match remote.item(&id) {
        Some(item) => Json(item).into_response(),
        None => (StatusCode::NOT_FOUND, Json(json!({"error":{"code":404}}))).into_response(),
    }
}

async fn children(
    State(remote): State<Arc<Remote>>,
    Query(query): Query<HashMap<String, String>>,
) -> Json<Value> {
    let filter = &query["q"];
    let value = filter.split('\'').nth(1).expect("Drive filter value");
    let continuation = query.get("pageToken");
    remote
        .requests
        .lock()
        .unwrap()
        .push(DriveRequest::List(value.into(), continuation.is_some()));
    if value == "season" && remote.paged_homonym.load(Ordering::SeqCst) {
        return match continuation.map(String::as_str) {
            None => Json(json!({"files": [], "nextPageToken": "homonym"})),
            Some("homonym") => Json(json!({"files": [{
                "id": "homonym", "name": "Co\u{301}pia.mkv", "driveId": "drive", "parents": ["season"],
                "mimeType": "video/x-matroska", "trashed": false,
            }]})),
            Some(other) => panic!("unexpected token {other}"),
        };
    }
    let generated = remote.generated.lock().unwrap();
    let items: Vec<_> = [
        "incoming",
        "downloads",
        "discards",
        "title",
        "season",
        "retained",
        "published",
        "published-title",
        "published-season",
        "published-copy",
        "published-neighbor",
        "incoming-neighbor",
        "archive-neighbor",
        "changed",
        "source",
    ]
    .into_iter()
    .chain(generated.iter().map(String::as_str))
    .filter_map(|id| remote.item(id))
    .filter(|item| {
        if filter.starts_with("name = ") {
            assert_eq!(query["driveId"], "drive");
            item["name"].as_str() == Some(value)
        } else {
            assert!(filter.contains(" in parents"));
            item["parents"][0].as_str() == Some(value)
        }
    })
    .collect();
    Json(json!({"files": items}))
}

async fn record_drive_writes(
    State(remote): State<Arc<Remote>>,
    request: Request,
    next: Next,
) -> Response {
    if request.method() != Method::GET && request.uri().path().starts_with("/drive/") {
        remote.writes.lock().unwrap().push(format!(
            "{} {}",
            request.method(),
            request.uri().path()
        ));
    }
    next.run(request).await
}

async fn generate_ids(
    State(remote): State<Arc<Remote>>,
    Query(query): Query<HashMap<String, String>>,
) -> Json<Value> {
    assert_eq!(query["count"], "1");
    assert_eq!(query["space"], "drive");
    let work = remote
        .journal
        .next_dispatch(remote.clock.now())
        .await
        .unwrap()
        .unwrap();
    let effect = &work.effects[0];
    assert!(effect.intent.create_folder);
    assert_eq!(effect.state, EffectState::Prepared);
    assert!(effect.receipt.is_none());
    let mut generated = remote.generated.lock().unwrap();
    let id = format!("generated-{}", generated.len() + 1);
    generated.push(id.clone());
    Json(json!({"ids": [id]}))
}

async fn create_folder(State(remote): State<Arc<Remote>>, Json(body): Json<Value>) -> Response {
    let id = body["id"].as_str().unwrap();
    let (name, parent) = match id {
        "generated-1" if remote.creates_catalog_folders() => (CATALOG_TITLE_NFC, "discards"),
        "generated-2" if remote.creates_catalog_folders() => (CATALOG_SEASON_NFC, "generated-1"),
        "generated-1" => ("Title", "discards"),
        "generated-2" => ("Filme", "generated-1"),
        _ => panic!("unexpected folder ID {id}"),
    };
    let mime = "application/vnd.google-apps.folder";
    assert_eq!(
        body,
        json!({"id": id, "name": name, "parents": [parent], "mimeType": mime})
    );
    let work = remote
        .journal
        .next_dispatch(remote.clock.now())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(work.state, RunState::Reconciling);
    let effect = &work.effects[0];
    assert!(effect.intent.create_folder);
    assert_eq!(effect.state, EffectState::Armed);
    let receipt = effect.receipt.as_ref().unwrap();
    assert_eq!(receipt.folder_id.as_deref(), Some(id));
    assert_eq!(receipt.parent_id, parent);
    assert!(receipt.after.is_none());
    let prior = remote.folders.lock().unwrap().insert(
        id.into(),
        json!({
            "id": id, "name": name, "parents": [parent], "mimeType": mime,
            "version": "1", "driveId": "drive", "trashed": false,
            "capabilities": {"canAddChildren": true, "canListChildren": true},
        }),
    );
    assert!(
        prior.is_none(),
        "creation must happen once for the journaled ID"
    );
    if remote.lose_folder_reply.swap(false, Ordering::SeqCst) {
        return lost_response();
    }
    Json(json!({"id": id})).into_response()
}

fn lost_response() -> Response {
    let lost = std::io::Error::new(std::io::ErrorKind::ConnectionReset, "fixture response lost");
    let stream = futures_util::stream::iter([Ok(Bytes::from_static(b"{")), Err(lost)]);
    Body::from_stream(stream).into_response()
}

async fn patch(
    State(remote): State<Arc<Remote>>,
    Path(id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
    Json(body): Json<Value>,
) -> Response {
    let barrier = remote.barrier.lock().unwrap().clone();
    if barrier.is_none() {
        assert_eq!(id, "source");
        assert_eq!(body, json!({"name": COPY_NAME}));
    }
    remote.requests.lock().unwrap().push(DriveRequest::Patch);
    let parent = &query["addParents"];
    let old_parent = &query["removeParents"];
    let head = remote
        .journal
        .next_dispatch(remote.clock.now())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(head.state, RunState::Reconciling);
    let effect = head
        .effects
        .iter()
        .find(|e| e.intent.snapshot.before.id == id)
        .unwrap();
    assert_eq!(body, json!({"name": effect.intent.snapshot.before.name}));
    assert_eq!(effect.state, EffectState::Armed);
    assert_eq!(effect.intent.snapshot.before.id, id);
    assert_eq!(effect.receipt.as_ref().unwrap().parent_id, *parent);
    if !remote.preexisting_archive_folders {
        let folders = remote.journal.effects(RUN, None, 0, 2).await.unwrap();
        assert_eq!(folders.len(), 2);
        for (folder, id) in folders.iter().zip(["generated-1", "generated-2"]) {
            assert_eq!(folder.state, EffectState::DriveConfirmed);
            let receipt = folder.receipt.as_ref().unwrap();
            assert_eq!(receipt.folder_id.as_deref(), Some(id));
            assert_eq!(receipt.after.as_ref().unwrap().id, id);
        }
    }
    remote
        .patches
        .lock()
        .unwrap()
        .push((old_parent.clone(), parent.clone()));
    if let Some(barrier) = barrier {
        let active = remote.active.fetch_add(1, Ordering::SeqCst) + 1;
        remote.peak.fetch_max(active, Ordering::SeqCst);
        let (send, receive) = tokio::sync::oneshot::channel();
        barrier.send((id.clone(), send)).unwrap();
        let status = receive.await.unwrap_or(StatusCode::SERVICE_UNAVAILABLE);
        remote.active.fetch_sub(1, Ordering::SeqCst);
        if status != StatusCode::OK {
            return (
                status,
                [("retry-after", "37")],
                Json(json!({"error":{"errors":[{"reason":"userRateLimitExceeded"}]}})),
            )
                .into_response();
        }
        if id != "source" {
            let mut items = remote.folders.lock().unwrap();
            let file = items.get_mut(&id).unwrap();
            assert_eq!(file["parents"], json!([old_parent]));
            file["parents"] = json!([parent]);
            file["version"] = json!(if parent == "incoming" { "9" } else { "8" });
            return Json(json!({"id":id})).into_response();
        }
    }
    if remote.lose_reply.swap(false, Ordering::SeqCst) {
        return lost_response();
    }
    let mut source = remote.source.lock().unwrap();
    assert_eq!(source.0, *old_parent);
    source.0.clone_from(parent);
    source.1 += 1;
    Json(json!({"id": id})).into_response()
}

struct Server(tokio::task::JoinHandle<()>);

impl Drop for Server {
    fn drop(&mut self) {
        self.0.abort();
    }
}

struct Fixture {
    _server: Server,
    ctx: TestContext,
    app: AppUseCase,
    drive: Arc<DriveConnections>,
    remote: Arc<Remote>,
    actor: User,
    libraries: Vec<String>,
    datastore: StoreDatastore,
}

impl Fixture {
    async fn new() -> Self {
        Self::build(true, false).await
    }

    async fn with_missing_archive_folders() -> Self {
        Self::build(false, false).await
    }

    async fn with_published_survivor() -> Self {
        Self::build(true, true).await
    }

    async fn build(preexisting_archive_folders: bool, published_survivor: bool) -> Self {
        Self::build_with_catalog_review(preexisting_archive_folders, published_survivor, false)
            .await
    }

    async fn build_with_catalog_review(
        preexisting_archive_folders: bool,
        published_survivor: bool,
        catalog_review: bool,
    ) -> Self {
        Self::build_on(
            preexisting_archive_folders,
            published_survivor,
            catalog_review,
            None,
        )
        .await
    }

    async fn build_on(
        preexisting_archive_folders: bool,
        published_survivor: bool,
        catalog_review: bool,
        backend: Option<StoreDatastore>,
    ) -> Self {
        let ctx = TestContext::new().await;
        let actor = User::new_admin("dispatch-owner");
        ctx.users.create(actor.clone()).await.unwrap();
        // The worker reads the owner's permissions back from storage.
        scryer_application::LibraryRepository::set_app_permission_mask_for_user(
            &ctx.libraries,
            &actor.id,
            scryer_domain::AppPermissionMask::ALL,
        )
        .await
        .unwrap();
        super::super::seed_typed_settings_definitions(&ctx).await;
        let datastore = backend.unwrap_or_else(|| ctx.db.datastore());
        let journal = Arc::new(IntakeStore::new(datastore.clone()));
        let now = if catalog_review {
            Utc::now()
        } else {
            "2026-01-01T00:00:00Z".parse().unwrap()
        };
        let clock = Arc::new(Clock(Mutex::new(now)));
        let remote = Arc::new(Remote {
            barrier: Default::default(),
            active: Default::default(),
            peak: Default::default(),
            journal: journal.clone(),
            clock: clock.clone(),
            source: Mutex::new(("incoming".into(), 7)),
            patches: Mutex::default(),
            preexisting_archive_folders,
            catalog_review,
            folders: Mutex::default(),
            generated: Mutex::default(),
            writes: Mutex::default(),
            changed_version: AtomicU64::new(7),
            retained_version: AtomicU64::new(7),
            published_version: published_survivor.then(|| AtomicU64::new(7)),
            rate_limit_source: AtomicBool::new(false),
            rate_limit_survivor: AtomicBool::new(false),
            delay_survivor: AtomicBool::new(false),
            lose_folder_reply: AtomicBool::new(false),
            pause_at_recovery: AtomicBool::new(false),
            pause_at_proof: AtomicBool::new(false),
            pause_at_destination: AtomicBool::new(false),
            lose_reply: AtomicBool::new(false),
            proof_requested: Notify::new(),
            release_proof: Notify::new(),
            requests: Mutex::default(),
            read_barrier: Mutex::default(),
            moved_season: AtomicBool::new(false),
            paged_homonym: AtomicBool::new(false),
        });
        let router = Router::new()
            .route("/token", post(|| async {
                Json(json!({"access_token":"fixture-token","token_type":"Bearer","expires_in":3600}))
            }))
            .route("/drive/v3/files", get(children).post(create_folder))
            .route("/drive/v3/files/generateIds", get(generate_ids))
            .route("/drive/v3/files/{id}", get(item).patch(patch))
            .fallback(|| async { StatusCode::NOT_FOUND })
            .layer(middleware::from_fn_with_state(remote.clone(), record_drive_writes))
            .with_state(remote.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = Server(tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap()
        }));
        let accounts = Arc::new(DriveConnectionStore::new(datastore.clone()));
        let cipher = Arc::new(KeyedDriveSecretCipher::new(ctx.db.encryption_key_state()));
        let (key, _) = fresh_key();
        let account = |id: &str| {
            let email = format!("{id}@example.invalid");
            let secret = service_key(id, id, &key);
            NewDriveAccount {
                account: DriveAccount {
                    id: id.into(),
                    kind: DriveAccountKind::ServiceAccount,
                    email,
                    project_id: None,
                    key_id: id.into(),
                    credential_revision: 1,
                    write_access: Default::default(),
                    is_primary: false,
                    last_tested_at: None,
                    last_test_reason: None,
                    created_at: now,
                    updated_at: now,
                },
                secret: cipher.seal(id, 1, &secret).unwrap(),
                created_by_user_id: None,
            }
        };
        assert_eq!(
            accounts
                .insert_accounts(vec![account(ACCOUNT), account(OTHER)])
                .await
                .unwrap(),
            [AccountWrite::Done, AccountWrite::Done]
        );
        let root = DriveRoot {
            drive_id: "drive".into(),
            drive_name: "Shared".into(),
            folder_id: "drive".into(),
            folder_name: "Shared".into(),
        };
        assert_eq!(
            accounts.save_root(root, (ACCOUNT, 1), now).await.unwrap(),
            AccountWrite::Done
        );
        let gateway = GoogleDriveGateway::with_test_endpoints(
            format!("{url}/token"),
            format!("{url}/drive/v3"),
        );
        let drive = Arc::new(
            DriveConnections::new(accounts, cipher, Arc::new(gateway), clock)
                .with_intake_execution_review(
                    scryer_application::intake::execution_review::ExecutionReview::new(
                        journal.clone(),
                    ),
                )
                .with_intake_execution(Execution::new(journal.clone())),
        );
        drive
            .set_write_access(&actor.id, ACCOUNT, 0, true)
            .await
            .unwrap();
        let app = ctx
            .app
            .with_test_overrides(|builder| builder.with_drive_connections(drive.clone()));

        let connected = journal.archive_drive("drive").await.unwrap();
        let library = "series_default_library";
        // Authentication and library permissions use the common SQLite
        // context. Mirror only its synthetic root when Drive uses PostgreSQL.
        async fn add_root(datastore: &StoreDatastore, library: &str) {
            let at = datastore
                .timestamp_text_arg("2026-01-01T00:00:00.000Z")
                .unwrap();
            SqlRuntime::execute_write(
                datastore,
                "test_intake_dispatch_library_root",
                "INSERT INTO library_roots (id, library_id, path, normalized_path, is_default, created_at, updated_at)
                 VALUES ('dispatch-root', {}, '/fixture/dispatch-library', '/fixture/dispatch-library', {}, {}, {})",
                vec![text(library), SqlArg::Bool(false), at.clone(), at],
            ).await.unwrap();
        }
        add_root(&datastore, library).await;
        if matches!(&datastore, StoreDatastore::Postgres { .. }) {
            add_root(&ctx.db.datastore(), library).await;
        }
        if published_survivor {
            SqlRuntime::execute_write(&datastore, "test_intake_dispatch_catalog_title",
                "INSERT INTO titles (id, library_id, root_folder_id, name, facet, created_at)
                 VALUES ('dispatch-show', {}, 'dispatch-root', 'Fixture Show', 'series', '2026-01-01T00:00:00Z')",
                vec![text(library)],
            ).await.unwrap();
            let catalog_folder = if remote.creates_catalog_folders() {
                format!("{CATALOG_TITLE_NFD}/{CATALOG_SEASON_NFD}")
            } else {
                "Season 01".into()
            };
            SqlRuntime::execute_write(
                &datastore,
                "test_intake_dispatch_catalog_files",
                "INSERT INTO media_files (id, title_id, file_path, size_bytes, created_at) VALUES
                 ('dispatch-episode', 'dispatch-show', {}, 10, '2026-01-01T00:00:00Z'),
                 ('dispatch-neighbor', 'dispatch-show', {}, 10, '2026-01-01T00:00:00Z')",
                vec![
                    text(format!(
                        "/fixture/dispatch-library/{catalog_folder}/Episode.mkv"
                    )),
                    text(format!(
                        "/fixture/dispatch-library/{catalog_folder}/Neighbor.mkv"
                    )),
                ],
            )
            .await
            .unwrap();
        }
        let mut route_root = None;
        for root in journal.binding_page(&connected, "", 100).await.unwrap() {
            if root.root_id == "dispatch-root" {
                route_root = Some((root.root_id.clone(), root.path.clone()));
            }
            if published_survivor && root.root_id == "dispatch-root" {
                let binding = app
                    .set_intake_library_drive_binding(
                        &actor,
                        SetLibraryDriveBinding {
                            drive_id: "drive".into(),
                            root_id: root.root_id,
                            folder_id: Some("published".into()),
                            outside_drive: false,
                            expected_version: root.version,
                        },
                    )
                    .await
                    .unwrap();
                assert_eq!(binding.matched_sample_count, Some(2));
            } else {
                journal
                    .save_library_drive_binding(
                        connected.clone(),
                        root,
                        LibraryDriveProof::OutsideDrive,
                    )
                    .await
                    .unwrap();
            }
        }
        let (root_id, root_path) = route_root.expect("default series library root");
        let mut scope = journal.archive_scope(&connected).await.unwrap();
        assert!(scope.complete);
        if !published_survivor {
            scope.catalog_roots = None; // Approvals written before catalog survivor lookup.
        }
        let source = InventorySource {
            folder_id: "incoming".into(),
            ..connected.inventory.source.clone()
        };
        let context = serde_json::from_value(json!({
            "format": 1, "archive_scope": scope,
            "inventory": {"account_id": ACCOUNT, "credential_revision": 1, "source": source, "rules": []},
            "routes": [{
                "selection": {"kind": "Series", "library_id": library, "root_id": root_id, "drive_id": "drive"},
                "root_path": root_path, "drive_folder_id": "drive",
                "naming": {"template": "{title}", "folder_template": "{title}",
                    "season_template": "Season {season}", "specials_template": "Specials",
                    "colon_replacement": "remove", "missing_metadata": "skip"},
            }],
        })).unwrap();
        let binding = Binding {
            schedule: Default::default(),
            control_version: 0,
            account_id: ACCOUNT.into(),
            credential_revision: 1,
            source,
            context: Some(context),
            write_revision: Some(1),
            start: None,
            restored: false,
            principal: Some(connected.principal),
            undo_discard: None,
        };
        let libraries = vec![library.into()];
        if catalog_review {
            return Self {
                _server: server,
                ctx,
                app,
                drive,
                remote,
                actor,
                libraries,
                datastore,
            };
        }
        let time = datastore
            .timestamp_text_arg("2026-01-01T00:00:00.000Z")
            .unwrap();
        SqlRuntime::execute_write(
            &datastore,
            "test_start_intake_dispatch",
            "INSERT INTO ps_intake_exec_runs (id, owner_id, batch_id, request_id, request_body,
                library_ids, binding, state, effect_count, created_at, next_run_at)
             VALUES ({}, {}, 'batch', 'fixture', {}, {}, {}, 'QUEUED', {}, {}, {})",
            vec![
                text(RUN),
                text(&actor.id),
                text("{}"),
                text(json!(libraries).to_string()),
                text(serde_json::to_string(&binding).unwrap()),
                SqlArg::I64(if preexisting_archive_folders {
                    1
                } else if published_survivor {
                    3
                } else {
                    4
                }),
                time.clone(),
                time,
            ],
        )
        .await
        .unwrap();
        let evidence = |id, name, path| {
            json!({
                "id": id, "name": name, "path": path, "parent_id": "incoming",
                "mime_type": "video/x-matroska", "version": "7", "md5": MD5, "size": 10,
            })
        };
        let title_key = format!("{FOLDER_KEY_PREFIX}title");
        let leaf_key = format!("{FOLDER_KEY_PREFIX}leaf");
        let (title_name, season_name) = if remote.creates_catalog_folders() {
            (CATALOG_TITLE_NFC, CATALOG_SEASON_NFC)
        } else {
            ("Title", "Filme")
        };
        let title_path = format!("Downloads/Descartados/{title_name}");
        let season_path = format!("{title_path}/{season_name}");
        let mut folders = vec![
            json!({"name": "Downloads", "id": "downloads"}),
            json!({"name": "Descartados", "id": "discards"}),
        ];
        let folder_intent = |key: &str, name: &str, path: &str, parents: &[Value]| {
            json!({
                "group_version": 1, "create_folder": true, "snapshot": {
                    "format": 1, "before": {"id": key, "name": name, "path": path},
                    "destination_path": path, "destination_anchor_id": "drive", "folders": parents,
                }
            })
        };
        let mut effects = Vec::new();
        if !preexisting_archive_folders {
            effects.push((
                title_key.as_str(),
                folder_intent(&title_key, title_name, &title_path, &folders),
            ));
        }
        let title_id = if preexisting_archive_folders {
            "title"
        } else {
            &title_key
        };
        folders.push(json!({"name": title_name, "id": title_id}));
        if !preexisting_archive_folders {
            effects.push((
                leaf_key.as_str(),
                folder_intent(&leaf_key, season_name, &season_path, &folders),
            ));
        }
        let leaf_id = if preexisting_archive_folders {
            "season"
        } else {
            &leaf_key
        };
        folders.push(json!({"name": season_name, "id": leaf_id}));
        let survivor = if published_survivor {
            let path = if remote.creates_catalog_folders() {
                format!("Published/{CATALOG_TITLE_NFD}/{CATALOG_SEASON_NFD}/Episode.mkv")
            } else {
                "Published/Season 01/Episode.mkv".into()
            };
            json!({"id": "published-copy", "name": "Episode.mkv", "path": path,
                "parent_id": "published-season", "mime_type": "video/x-matroska", "version": "7",
                "md5": MD5, "size": 10})
        } else {
            evidence("retained", "Retained.mkv", "Incoming/Retained.mkv")
        };
        let file_intent = |id, name| {
            json!({
                "group_version": 1, "snapshot": {
                    "format": 1, "before": evidence(id, name, name),
                    "survivor": survivor,
                    "destination_path": format!("{season_path}/{name}"),
                    "destination_anchor_id": "drive", "folders": folders,
                }
            })
        };
        if !preexisting_archive_folders && !published_survivor {
            effects.push(("changed", file_intent("changed", "Changed.mkv")));
        }
        effects.push(("source", file_intent("source", COPY_NAME)));
        for (index, (id, intent)) in effects.into_iter().enumerate() {
            SqlRuntime::execute_write(&datastore, "test_seed_intake_dispatch_intent",
                "INSERT INTO ps_intake_exec_effects (run_id, sequence, group_id, drive_id, drive_file_id, state, intent)
                 VALUES ({}, {}, 'group', 'drive', {}, 'PENDING', {})",
                vec![text(RUN), SqlArg::I64(index as i64 + 1), text(id), text(intent.to_string())],
            ).await.unwrap();
        }
        Self {
            _server: server,
            ctx,
            app,
            drive,
            remote,
            actor,
            libraries,
            datastore,
        }
    }

    async fn approve_catalog_version(&self) -> String {
        use scryer_application::intake::execution::{Approval, Mode};
        use scryer_application::intake::execution_review::{
            Action, Request, ReviewRepository, State,
        };
        use scryer_application::intake::identification::{
            CatalogTarget, IdentificationRepository, PlanDecision, PlanDetails, PlanGroup,
            PlanRoute, PlannedItem,
        };
        use scryer_application::intake::{
            FilterTarget, InventoryDecision, InventoryObservation, InventoryPage,
            InventoryRepository, InventoryState,
        };

        let store = self.remote.journal.as_ref();
        let owner = &self.actor.id;
        let now = self.remote.clock.now();
        SqlRuntime::execute_write(
            &self.datastore,
            "test_link_dispatch_episode",
            "INSERT INTO episodes (id, title_id, episode_type, season_number, episode_number, created_at)
             VALUES ('dispatch-e1', 'dispatch-show', 'standard', '1', '1', '2026-01-01T00:00:00Z')",
            vec![],
        )
        .await
        .unwrap();
        SqlRuntime::execute_write(
            &self.datastore,
            "test_link_dispatch_versions",
            "INSERT INTO file_episode_map (file_id, episode_id)
             SELECT id, 'dispatch-e1' FROM media_files WHERE title_id = 'dispatch-show'",
            vec![],
        )
        .await
        .unwrap();

        let mut inventory = store.archive_drive("drive").await.unwrap().inventory;
        inventory.source.folder_id = "incoming".into();
        inventory.source.folder_name = Some("Incoming".into());
        inventory.source.folder_path = None;
        let batch = InventoryRepository::start(store, owner, "version-copy", inventory, now)
            .await
            .unwrap();
        let work = InventoryRepository::work(store, now)
            .await
            .unwrap()
            .unwrap();
        let folder = store.next_folder(&work, now).await.unwrap().unwrap();
        store
            .accept(
                &work,
                &folder,
                InventoryPage {
                    observed: 1,
                    skipped_ids: vec![],
                    items: vec![InventoryObservation {
                        id: "source".into(),
                        name: COPY_NAME.into(),
                        path: Some(COPY_NAME.into()),
                        decision: InventoryDecision::Included,
                        target: FilterTarget::File,
                        rule_index: None,
                        reason: None,
                        size_bytes: Some(10),
                        md5: Some(MD5.into()),
                        mime_type: Some("video/x-matroska".into()),
                        version: Some(7),
                    }],
                    next_token: None,
                },
                now,
            )
            .await
            .unwrap();
        store
            .finish(&work, InventoryState::Ready, None, now)
            .await
            .unwrap();
        let batch = store.batch(owner, &batch.id, now).await.unwrap();
        let route: PlanRoute = serde_json::from_value(json!({
            "selection": {"kind": "Series", "library_id": "series_default_library",
                "root_id": "dispatch-root", "drive_id": "drive"},
            "root_path": "/fixture/dispatch-library", "drive_folder_id": "published",
            "naming": {"template": "{title}", "folder_template": "{title}",
                "season_template": "Season {season}", "specials_template": "Specials",
                "colon_replacement": "remove", "missing_metadata": "skip"},
        }))
        .unwrap();
        IdentificationRepository::start(store, owner, &batch.id, batch.revision, None, vec![route])
            .await
            .unwrap();
        let work = IdentificationRepository::work(store, &[])
            .await
            .unwrap()
            .unwrap();
        let file = store.observed(&work).await.unwrap().remove(0);
        let target = CatalogTarget {
            sequence: file.sequence,
            title_id: "dispatch-show".into(),
            season: Some(1),
            episode_id: Some("dispatch-e1".into()),
            size: file.size,
            additional_episode_ids: vec![],
        };
        let facts = store.catalog_targets(&[target]).await.unwrap().remove(0);
        assert!(facts.multiple_files);
        let group = PlanGroup {
            id: "group".into(),
            sequence: file.sequence,
            label: "Fixture Show".into(),
            title_id: Some("dispatch-show".into()),
            version: 1,
        };
        let plan = PlannedItem {
            file,
            group,
            decision: PlanDecision::Keep,
            reason: refusal::EVIDENCE_MISSING.into(),
            details: PlanDetails {
                title_id: Some("dispatch-show".into()),
                title: Some("Fixture Show".into()),
                season: Some(1),
                episode: Some(1),
                episode_id: Some("dispatch-e1".into()),
                ..Default::default()
            },
            coverage_key: None,
            alternative: None,
            catalog_pair: None,
        }
        .keep_for_catalog_archive(facts.archive_pairs);
        assert_eq!(
            plan.details.pair.as_ref().unwrap().media_file_id.as_deref(),
            Some("dispatch-episode")
        );
        IdentificationRepository::save(store, &work, vec![plan])
            .await
            .unwrap();
        let work = IdentificationRepository::work(store, &[])
            .await
            .unwrap()
            .unwrap();
        IdentificationRepository::save(store, &work, vec![])
            .await
            .unwrap();

        let review = ReviewRepository::start(
            store,
            Request {
                owner: owner.clone(),
                batch: batch.id,
                request_id: "review-version-copy".into(),
                inventory_revision: batch.revision,
                plan_version: 1,
            },
            now,
        )
        .await
        .unwrap();
        let worker = self.drive.intake_execution_review().unwrap();
        assert!(worker.step(&self.drive).await.unwrap());
        assert!(worker.step(&self.drive).await.unwrap());
        let ready = ReviewRepository::get(store, owner, &review.id, now)
            .await
            .unwrap()
            .review;
        assert_eq!(ready.state, State::Ready);
        let row = ReviewRepository::items(store, &ready.id, "group", 0, 10)
            .await
            .unwrap()
            .remove(0);
        assert_eq!(row.action, Action::ArchiveIdentical);
        assert_eq!(row.reason, None);
        assert_eq!(row.snapshot.survivor.unwrap().id, "published-neighbor");

        let run = store
            .seal(
                owner,
                &Approval {
                    preview_id: ready.id,
                    expected_plan_version: ready.plan_version,
                    expected_selection_version: ready.selection_version,
                    mode: Mode::AllEligible,
                    request_id: "approve-version-copy".into(),
                },
                &self.libraries,
                now,
            )
            .await
            .unwrap();
        let run = store.copy_page(owner, &run.id, now).await.unwrap();
        assert_eq!(run.state, RunState::Approved);
        let run = store
            .control(
                owner,
                &self.libraries,
                &Control {
                    id: run.id,
                    expected_version: run.version,
                    command: Command::Start {
                        request_id: "archive-version-copy".into(),
                    },
                },
                now,
            )
            .await
            .unwrap();
        assert_eq!(run.state, RunState::Queued);
        run.id
    }

    async fn step(&self) -> Option<Duration> {
        self.drive
            .intake_execution()
            .unwrap()
            .dispatch_page_for_test(&self.app, &self.drive)
            .await
            .unwrap()
    }

    async fn status(&self, id: &str) -> Run {
        self.remote.journal.get(&self.actor.id, id).await.unwrap()
    }

    async fn effects(&self) -> [Effect; 4] {
        self.remote
            .journal
            .effects(RUN, None, 0, 4)
            .await
            .unwrap()
            .try_into()
            .unwrap()
    }

    async fn next_run_at(&self) -> DateTime<Utc> {
        SqlRuntime::fetch_optional(
            self.datastore.read_exec(),
            "SELECT next_run_at FROM ps_intake_exec_runs WHERE id = {}",
            &[text(RUN)],
        )
        .await
        .unwrap()
        .unwrap()
        .timestamp("next_run_at")
        .unwrap()
    }
}

fn service_key(account: &str, key_id: &str, pem: &str) -> SecretText {
    SecretText::new(
        json!({
            "type": "service_account", "client_email": format!("{account}@example.invalid"),
            "private_key_id": key_id, "private_key": pem,
            "token_uri": "https://oauth2.googleapis.com/token",
        })
        .to_string(),
    )
}

fn text(value: impl Into<String>) -> SqlArg {
    SqlArg::Text(value.into())
}

fn assert_move_proofs(requests: &[DriveRequest], destination: &str) {
    use ReadKind::{Ancestor, Destination, FinalSource, Review};

    // The writer lists the name only after both ancestry branches finish.
    let mut gets = HashMap::new();
    let mut remaining = requests;
    while let Some((DriveRequest::Get(kind, id), rest)) = remaining.split_first() {
        *gets.entry((*kind, id.as_str())).or_insert(0) += 1;
        remaining = rest;
    }
    let archive = destination == "season";
    let other = if archive { "incoming" } else { "season" };
    let mut expected = HashMap::from([
        ((Review, "source"), 1),
        ((Destination, destination), 1),
        ((Ancestor, other), 1),
    ]);
    for id in ["drive", "downloads", "discards", "title"] {
        expected.insert((Ancestor, id), 1);
        expected.insert((Review, id), 1);
    }
    for id in ["season", "incoming"] {
        expected.insert((Review, id), 1);
    }
    if archive {
        // The survivor has its own proof even when its ancestry is shared.
        expected.insert((Review, "retained"), 1);
        expected.insert((Review, "incoming"), 2);
        expected.insert((Review, "drive"), 2);
    }
    assert_eq!(gets, expected);

    // These steps are serial. In particular the fresh survivor read must
    // follow the writer's final source GET and precede the PATCH.
    let mut tail = vec![
        DriveRequest::List(destination.into(), false),
        DriveRequest::Get(FinalSource, "source".into()),
    ];
    if archive {
        tail.push(DriveRequest::Get(Review, "retained".into()));
    }
    tail.extend([
        DriveRequest::Patch,
        DriveRequest::Get(Review, "source".into()),
        DriveRequest::Get(Review, destination.into()),
        DriveRequest::List(destination.into(), false),
    ]);
    assert_eq!(remaining, tail.as_slice());
}

#[tokio::test]
async fn intake_dispatch_backs_off_after_two_refused_closes_at_the_same_version() {
    tokio::time::timeout(Duration::from_secs(60), async {
        let fixture = Fixture::new().await;
        // An exhausted RECONCILING run is due, but cannot be closed.
        SqlRuntime::execute_write(
            &fixture.datastore,
            "test_stalled_intake_dispatch",
            "UPDATE ps_intake_exec_runs SET state = 'RECONCILING', cursor = effect_count
             WHERE id = {}",
            vec![text(RUN)],
        )
        .await
        .unwrap();
        assert_eq!(fixture.step().await, Some(Duration::ZERO));
        SqlRuntime::execute_write(
            &fixture.datastore,
            "test_new_intake_dispatch_version",
            "UPDATE ps_intake_exec_runs SET version = version + 1 WHERE id = {}",
            vec![text(RUN)],
        )
        .await
        .unwrap();
        assert_eq!(fixture.step().await, Some(Duration::ZERO));
        let error = fixture
            .drive
            .intake_execution()
            .unwrap()
            .dispatch_page_for_test(&fixture.app, &fixture.drive)
            .await
            .unwrap_err();
        assert_eq!(error.validation_reason(), Some(refusal::EXEC_STATE));
    })
    .await
    .expect("refused close must reach the dispatcher's failure delay");
}

#[tokio::test]
async fn intake_dispatch_shares_reads_only_within_their_proof() {
    tokio::time::timeout(Duration::from_secs(60), async {
        let fixture = Fixture::new().await;
        fixture.remote.requests.lock().unwrap().clear();
        fixture.step().await;
        fixture.step().await;
        assert_eq!(fixture.status(RUN).await.state, RunState::Done);

        assert_move_proofs(&fixture.remote.requests.lock().unwrap(), "season");
    })
    .await
    .expect("dispatch must finish with separately counted proofs");
}

#[tokio::test]
async fn intake_dispatch_opens_independent_requests_together() {
    tokio::time::timeout(Duration::from_secs(60), async {
        for keys in [
            [(ReadKind::Review, "source"), (ReadKind::Review, "retained")],
            [
                (ReadKind::Review, "downloads"),
                (ReadKind::Review, "season"),
            ],
            [
                (ReadKind::Destination, "season"),
                (ReadKind::Ancestor, "incoming"),
            ],
        ] {
            let fixture = Fixture::new().await;
            let gate = Arc::new(Barrier::new(3));
            *fixture.remote.read_barrier.lock().unwrap() = Some(ReadBarrier {
                keys,
                gate: gate.clone(),
            });
            let ((), ()) = tokio::join!(
                async {
                    fixture.step().await;
                    fixture.step().await;
                },
                async {
                    gate.wait().await;
                    *fixture.remote.read_barrier.lock().unwrap() = None;
                },
            );
            assert_eq!(fixture.status(RUN).await.state, RunState::Done);
        }
    })
    .await
    .expect("both GET handlers in each proof must reach the barrier");
}

#[tokio::test]
async fn intake_dispatch_detects_nfc_homonym_on_later_page() {
    tokio::time::timeout(Duration::from_secs(60), async {
        let fixture = Fixture::new().await;
        fixture.remote.paged_homonym.store(true, Ordering::SeqCst);
        fixture.step().await;
        let effects = fixture
            .remote
            .journal
            .effects(RUN, None, 0, 1)
            .await
            .unwrap();
        assert_eq!(effects[0].state, EffectState::Skipped);
        assert_eq!(
            effects[0].reason.as_deref(),
            Some("DRIVE_WRITE_NAME_OCCUPIED"),
        );
        let requests = fixture.remote.requests.lock().unwrap();
        assert!(requests.contains(&DriveRequest::List("season".into(), true)));
        assert!(!requests.contains(&DriveRequest::Patch));
    })
    .await
    .expect("a canonical homonym prevents dispatch");
}

#[tokio::test]
async fn intake_dispatch_rechecks_ancestor_and_survivor_before_sending() {
    tokio::time::timeout(Duration::from_secs(60), async {
        for move_ancestor in [true, false] {
            let fixture = Fixture::new().await;
            let remote = &fixture.remote;
            remote
                .pause_at_destination
                .store(move_ancestor, Ordering::SeqCst);
            remote
                .pause_at_proof
                .store(!move_ancestor, Ordering::SeqCst);
            tokio::join!(fixture.step(), async {
                remote.proof_requested.notified().await;
                if move_ancestor {
                    remote.moved_season.store(true, Ordering::SeqCst);
                } else {
                    remote.retained_version.store(8, Ordering::SeqCst);
                }
                remote.release_proof.notify_one();
            });
            let effects = remote.journal.effects(RUN, None, 0, 1).await.unwrap();
            let reason = if move_ancestor {
                refusal::EXEC_SOURCE_CHANGED
            } else {
                refusal::EXEC_SURVIVOR_UNPROVED
            };
            assert_eq!(effects[0].reason.as_deref(), Some(reason));
            assert!(effects[0].receipt.is_none());
            assert!(remote.patches.lock().unwrap().is_empty());
        }
    })
    .await
    .expect("changed evidence before Arm prevents PATCH");
}

#[tokio::test]
async fn intake_dispatch_defers_a_late_survivor_recheck_without_arming() {
    use scryer_application::drive_connections::refusal as drive_refusal;

    for reason in [drive_refusal::RATE_LIMITED, drive_refusal::UNAVAILABLE] {
        tokio::time::timeout(Duration::from_secs(60), async {
            let fixture = Fixture::new().await;
            let remote = &fixture.remote;
            let quota = reason == drive_refusal::RATE_LIMITED;
            remote.pause_at_proof.store(true, Ordering::SeqCst);
            tokio::join!(fixture.step(), async {
                remote.proof_requested.notified().await;
                remote.requests.lock().unwrap().clear();
                remote.rate_limit_survivor.store(quota, Ordering::SeqCst);
                remote.delay_survivor.store(!quota, Ordering::SeqCst);
                remote.release_proof.notify_one();
            });
            {
                let requests = remote.requests.lock().unwrap();
                assert!(!requests.is_empty());
                assert!(requests.iter().all(|request| {
                    *request == DriveRequest::Get(ReadKind::Review, "retained".into())
                }));
                if quota {
                    // A fifth GET would require at least 1 + 2 + 4 + 8 seconds
                    // on the endpoint clock, even without jitter.
                    assert!(requests.len() <= 4, "{requests:?}");
                }
            }
            let effects = remote.journal.effects(RUN, None, 0, 1).await.unwrap();
            assert_eq!(effects[0].state, EffectState::Prepared);
            assert!(effects[0].receipt.is_none());
            assert!(remote.writes.lock().unwrap().is_empty());
            let run = fixture.status(RUN).await;
            assert_eq!(run.state, RunState::Running);
            assert_eq!(run.reason.as_deref(), Some(reason));
            let due = fixture.next_run_at().await;
            assert!(due > remote.clock.now());
            remote.rate_limit_survivor.store(false, Ordering::SeqCst);
            assert_eq!(
                fixture.step().await,
                Some((due - remote.clock.now()).to_std().unwrap())
            );
            remote.clock.set(due);
            fixture.step().await;
            fixture.step().await;
            assert_eq!(fixture.status(RUN).await.state, RunState::Done);
            assert_eq!(remote.patches.lock().unwrap().len(), 1);
        })
        .await
        .expect("the survivor recheck retries without operator intervention");
    }
}

#[tokio::test]
async fn intake_dispatch_preserves_source_refusal_when_survivor_also_changed() {
    tokio::time::timeout(Duration::from_secs(60), async {
        let fixture = Fixture::new().await;
        fixture.remote.source.lock().unwrap().1 = 8;
        fixture.remote.retained_version.store(8, Ordering::SeqCst);
        fixture.step().await;
        let effects = fixture
            .remote
            .journal
            .effects(RUN, None, 0, 1)
            .await
            .unwrap();
        assert_eq!(
            effects[0].reason.as_deref(),
            Some(refusal::EXEC_SOURCE_CHANGED)
        );
        assert!(fixture.remote.patches.lock().unwrap().is_empty());
    })
    .await
    .expect("the source refusal precedes the survivor refusal");
}

#[tokio::test]
async fn intake_dispatch_arms_before_patch_and_runs_the_inverse() {
    tokio::time::timeout(Duration::from_secs(60), async {
        let fixture = Fixture::new().await;
        fixture.step().await;
        fixture.step().await;
        let run = fixture.status(RUN).await;
        assert_eq!(run.state, RunState::Done, "paused by {:?}", run.reason);
        assert_eq!(*fixture.remote.source.lock().unwrap(), ("season".into(), 8));
        // Drive advances a moved file again on its own, seconds later.
        fixture.remote.source.lock().unwrap().1 += 1;
        fixture
            .app
            .update_library(
                &fixture.actor,
                &fixture.libraries[0],
                Some("Renamed Series".into()),
                None,
                None,
            )
            .await
            .unwrap();
        let journal = &fixture.remote.journal;
        let still_current = journal.archive_drive("drive").await.unwrap();
        assert!(
            journal
                .archive_scope(&still_current)
                .await
                .unwrap()
                .complete
        );

        let (pem, _) = fresh_key();
        fixture
            .drive
            .replace_key(
                &fixture.actor.id,
                ACCOUNT,
                service_key(ACCOUNT, "rotated-key", &pem),
            )
            .await
            .unwrap();
        let account = fixture
            .drive
            .accounts()
            .await
            .unwrap()
            .into_iter()
            .find(|account| account.id == ACCOUNT)
            .unwrap();
        assert_eq!(account.credential_revision, 2);
        fixture
            .drive
            .set_write_access(
                &fixture.actor.id,
                ACCOUNT,
                account.write_access.revision,
                true,
            )
            .await
            .unwrap();
        let renewed = journal.archive_drive("drive").await.unwrap();
        for root in journal.binding_page(&renewed, "", 100).await.unwrap() {
            journal
                .save_library_drive_binding(renewed.clone(), root, LibraryDriveProof::OutsideDrive)
                .await
                .unwrap();
        }

        let inverse = fixture
            .drive
            .intake_execution()
            .unwrap()
            .confirm_undo(
                &fixture.app,
                &fixture.actor,
                UndoRequest {
                    scope: UndoScope {
                        run_id: RUN.into(),
                        group_id: None,
                    },
                    expected_version: run.version,
                    request_id: "reverse-fixture".into(),
                },
            )
            .await
            .unwrap();
        fixture.step().await; // Materializes the inverse.
        fixture.remote.requests.lock().unwrap().clear();
        fixture.step().await; // Dispatches the second PATCH.
        fixture.step().await; // Closes without another PATCH.
        assert_eq!(fixture.status(&inverse.id).await.state, RunState::Done);
        assert_move_proofs(&fixture.remote.requests.lock().unwrap(), "incoming");
        assert_eq!(
            *fixture.remote.source.lock().unwrap(),
            ("incoming".into(), 10)
        );
        assert_eq!(
            *fixture.remote.patches.lock().unwrap(),
            [
                ("incoming".into(), "season".into()),
                ("season".into(), "incoming".into()),
            ]
        );
        assert_eq!(fixture.remote.item("retained").unwrap()["version"], "7");
        let original = fixture
            .remote
            .journal
            .effects(RUN, None, 0, 1)
            .await
            .unwrap();
        assert_eq!(
            original[0].undone_by_run_id.as_deref(),
            Some(inverse.id.as_str())
        );
    })
    .await
    .expect("intake dispatch and inverse finish");
}

#[tokio::test]
async fn intake_dispatch_and_undo_leave_the_published_survivor_in_place() {
    tokio::time::timeout(Duration::from_secs(60), async {
        let fixture = Fixture::build_with_catalog_review(true, true, true).await;
        let published =
            ["published-copy", "published-neighbor"].map(|id| fixture.remote.item(id).unwrap());
        let run_id = fixture.approve_catalog_version().await;
        fixture.step().await;
        fixture.step().await;
        let run = fixture.status(&run_id).await;
        assert_eq!(run.state, RunState::Done, "paused by {:?}", run.reason);
        assert_eq!(*fixture.remote.source.lock().unwrap(), ("season".into(), 8));
        assert_eq!(
            ["published-copy", "published-neighbor"].map(|id| fixture.remote.item(id).unwrap()),
            published
        );

        let inverse = fixture
            .drive
            .intake_execution()
            .unwrap()
            .confirm_undo(
                &fixture.app,
                &fixture.actor,
                UndoRequest {
                    scope: UndoScope {
                        run_id,
                        group_id: None,
                    },
                    expected_version: run.version,
                    request_id: "undo-published-copy".into(),
                },
            )
            .await
            .unwrap();
        fixture.step().await;
        fixture.step().await;
        fixture.step().await;
        assert_eq!(fixture.status(&inverse.id).await.state, RunState::Done);
        assert_eq!(
            *fixture.remote.source.lock().unwrap(),
            ("incoming".into(), 9)
        );
        assert_eq!(
            ["published-copy", "published-neighbor"].map(|id| fixture.remote.item(id).unwrap()),
            published
        );
        assert_eq!(
            *fixture.remote.writes.lock().unwrap(),
            [
                "PATCH /drive/v3/files/source",
                "PATCH /drive/v3/files/source"
            ]
        );
    })
    .await
    .expect("archival with a published survivor and undo finish");
}

#[tokio::test]
async fn intake_dispatch_creates_nfc_folders_and_undoes_a_copy_from_an_nfd_library() {
    tokio::time::timeout(Duration::from_secs(60), async {
        let fixture = Fixture::build(false, true).await;
        let remote = &fixture.remote;
        let survivor = remote.item("published-copy").unwrap();

        fixture.step().await;
        let title = remote.item("generated-1").unwrap();
        assert_eq!(title["name"], CATALOG_TITLE_NFC);
        fixture.step().await;
        let season = remote.item("generated-2").unwrap();
        assert_eq!(season["name"], CATALOG_SEASON_NFC);
        fixture.step().await;
        fixture.step().await;
        let run = fixture.status(RUN).await;
        assert_eq!(run.state, RunState::Done, "paused by {:?}", run.reason);
        assert_eq!(*remote.source.lock().unwrap(), ("generated-2".into(), 8));
        assert_eq!(remote.item("published-copy").unwrap(), survivor);

        let inverse = fixture
            .drive
            .intake_execution()
            .unwrap()
            .confirm_undo(
                &fixture.app,
                &fixture.actor,
                UndoRequest {
                    scope: UndoScope {
                        run_id: RUN.into(),
                        group_id: None,
                    },
                    expected_version: run.version,
                    request_id: "undo-nfd-library-copy".into(),
                },
            )
            .await
            .unwrap();
        fixture.step().await;
        fixture.step().await;
        fixture.step().await;
        assert_eq!(fixture.status(&inverse.id).await.state, RunState::Done);
        assert_eq!(*remote.source.lock().unwrap(), ("incoming".into(), 9));
        assert_eq!(remote.item("generated-1").unwrap(), title);
        assert_eq!(remote.item("generated-2").unwrap(), season);
        assert_eq!(remote.item("published-copy").unwrap(), survivor);
        assert_eq!(
            *remote.writes.lock().unwrap(),
            [
                "POST /drive/v3/files",
                "POST /drive/v3/files",
                "PATCH /drive/v3/files/source",
                "PATCH /drive/v3/files/source",
            ]
        );
    })
    .await
    .expect("NFC folder creation, archive and undo finish");
}

#[tokio::test]
async fn intake_dispatch_skips_when_the_approved_published_survivor_changes() {
    tokio::time::timeout(Duration::from_secs(60), async {
        for version in [8, 0] {
            let fixture = Fixture::with_published_survivor().await;
            fixture
                .remote
                .published_version
                .as_ref()
                .unwrap()
                .store(version, Ordering::SeqCst);
            fixture.step().await;
            let effects = fixture
                .remote
                .journal
                .effects(RUN, None, 0, 1)
                .await
                .unwrap();
            assert_eq!(
                effects[0].state,
                EffectState::Skipped,
                "survivor version {version}"
            );
            assert_eq!(
                effects[0].reason.as_deref(),
                Some(refusal::EXEC_SURVIVOR_UNPROVED)
            );
            assert_eq!(
                *fixture.remote.source.lock().unwrap(),
                ("incoming".into(), 7)
            );
            assert!(fixture.remote.writes.lock().unwrap().is_empty());
        }
    })
    .await
    .expect("stale and missing published survivors prevent moves");
}

#[tokio::test]
async fn intake_dispatch_lost_response_waits_for_operator_to_cancel() {
    tokio::time::timeout(Duration::from_secs(60), async {
        let fixture = Fixture::new().await;
        fixture.remote.lose_reply.store(true, Ordering::SeqCst);
        let start = fixture.remote.clock.now();
        fixture.step().await;
        let run = fixture.status(RUN).await;
        assert_eq!(
            run.state,
            RunState::Reconciling,
            "stopped by {:?}",
            run.reason
        );
        fixture.remote.clock.set(start + TimeDelta::seconds(599));
        fixture.step().await;
        assert_eq!(fixture.status(RUN).await.state, RunState::Reconciling);
        assert_eq!(fixture.remote.patches.lock().unwrap().len(), 1);

        fixture.remote.clock.set(start + TimeDelta::seconds(630));
        fixture.step().await;
        let paused = fixture.status(RUN).await;
        assert_eq!(paused.state, RunState::Paused);
        assert_eq!(paused.reason.as_deref(), Some(refusal::EXEC_RETRY_READY));
        assert!(fixture.step().await.is_none());
        assert_eq!(fixture.remote.patches.lock().unwrap().len(), 1);

        fixture
            .remote
            .journal
            .control(
                &fixture.actor.id,
                &fixture.libraries,
                &Control {
                    id: RUN.into(),
                    expected_version: paused.version,
                    command: Command::Cancel,
                },
                fixture.remote.clock.now(),
            )
            .await
            .unwrap();
        fixture.step().await;
        assert_eq!(fixture.status(RUN).await.state, RunState::Cancelled);
        assert_eq!(
            fixture
                .remote
                .journal
                .effects(RUN, None, 0, 1)
                .await
                .unwrap()[0]
                .state,
            EffectState::NotApplied
        );
        assert_eq!(fixture.remote.patches.lock().unwrap().len(), 1);
        assert_eq!(
            *fixture.remote.source.lock().unwrap(),
            ("incoming".into(), 7)
        );
    })
    .await
    .expect("intake lost-response fixture finishes");
}

#[tokio::test]
async fn intake_dispatch_shutdown_during_recheck_preserves_resume() {
    tokio::time::timeout(Duration::from_secs(60), async {
        let fixture = Fixture::new().await;
        let remote = &fixture.remote;
        remote.lose_reply.store(true, Ordering::SeqCst);
        fixture.step().await;
        remote
            .clock
            .set(remote.clock.now() + TimeDelta::minutes(11));
        fixture.step().await;
        let paused = fixture.status(RUN).await;
        assert_eq!(paused.reason.as_deref(), Some(refusal::EXEC_RETRY_READY));
        fixture.command(Command::Resume).await;
        let resumed = fixture.status(RUN).await;

        remote.pause_at_recovery.store(true, Ordering::SeqCst);
        let token = tokio_util::sync::CancellationToken::new();
        tokio::join!(fixture.parallel_step(1, &token), async {
            remote.proof_requested.notified().await;
            token.cancel();
            remote.release_proof.notify_one();
        });
        assert_eq!(fixture.status(RUN).await.version, resumed.version);
        assert_eq!(remote.patches.lock().unwrap().len(), 1);

        let restarted = Execution::new(Arc::new(IntakeStore::new(fixture.datastore.clone())));
        for _ in 0..2 {
            restarted
                .dispatch_page_for_test(&fixture.app, &fixture.drive)
                .await
                .unwrap();
        }
        assert_eq!(fixture.status(RUN).await.state, RunState::Done);
        assert_eq!(remote.patches.lock().unwrap().len(), 2);
    })
    .await
    .expect("shutdown preserves the authorized retry across restart");
}

#[tokio::test]
async fn intake_dispatch_resumes_a_diverged_move_from_a_fresh_read() {
    tokio::time::timeout(Duration::from_secs(60), async {
        let fixture = Fixture::new().await;
        fixture.remote.lose_reply.store(true, Ordering::SeqCst);
        fixture.step().await;
        assert_eq!(fixture.status(RUN).await.state, RunState::Reconciling);
        *fixture.remote.source.lock().unwrap() = ("title".into(), 8);
        let due = fixture.next_run_at().await;
        fixture.remote.clock.set(due);
        fixture.step().await;
        let paused = fixture.status(RUN).await;
        assert_eq!(paused.state, RunState::Paused);
        assert_eq!(
            paused.reason.as_deref(),
            Some(refusal::EXEC_EFFECT_DIVERGED)
        );

        // The file is where the run left it, two versions later.
        *fixture.remote.source.lock().unwrap() = ("season".into(), 9);
        fixture
            .remote
            .journal
            .control(
                &fixture.actor.id,
                &fixture.libraries,
                &Control {
                    id: RUN.into(),
                    expected_version: paused.version,
                    command: Command::Resume,
                },
                fixture.remote.clock.now(),
            )
            .await
            .unwrap();
        // One pass confirms the move, the next one finds nothing left and closes.
        fixture.step().await;
        fixture.step().await;
        let run = fixture.status(RUN).await;
        assert_eq!(run.state, RunState::Done, "paused by {:?}", run.reason);
        let effect = fixture
            .remote
            .journal
            .effects(RUN, None, 0, 1)
            .await
            .unwrap()
            .remove(0);
        assert_eq!(effect.state, EffectState::DriveConfirmed);
        let proof = effect.receipt.unwrap().after.unwrap();
        assert_eq!(proof.version.as_deref(), Some("9"));
        assert_eq!(fixture.remote.patches.lock().unwrap().len(), 1);
    })
    .await
    .expect("diverged move resumes");
}

#[tokio::test]
async fn intake_dispatch_rechecks_write_access_user_and_account_before_patch() {
    tokio::time::timeout(Duration::from_secs(90), async {
        for change in ["write", "user", "account"] {
            let fixture = Fixture::new().await;
            fixture.remote.pause_at_proof.store(true, Ordering::SeqCst);
            let task = tokio::spawn({
                let drive = fixture.drive.clone();
                let app = fixture.app.clone();
                async move {
                    drive
                        .intake_execution()
                        .unwrap()
                        .dispatch_page_for_test(&app, &drive)
                        .await
                        .unwrap()
                }
            });
            fixture.remote.proof_requested.notified().await;
            let journaled = fixture
                .remote
                .journal
                .effects(RUN, None, 0, 1)
                .await
                .unwrap();
            assert_eq!(journaled[0].state, EffectState::Prepared);
            match change {
                "write" => {
                    fixture
                        .drive
                        .set_write_access(&fixture.actor.id, ACCOUNT, 1, false)
                        .await
                        .unwrap();
                }
                "user" => {
                    let admin = User::system_execution_actor();
                    fixture
                        .app
                        .set_user_login_enabled(&admin, &fixture.actor.id, false, false)
                        .await
                        .unwrap();
                }
                "account" => fixture.drive.set_primary(OTHER).await.unwrap(),
                _ => unreachable!(),
            }
            fixture.remote.release_proof.notify_one();
            task.await.unwrap();
            assert_eq!(
                fixture.status(RUN).await.state,
                RunState::Paused,
                "{change}"
            );
            assert!(
                fixture.remote.patches.lock().unwrap().is_empty(),
                "{change}"
            );
            assert_eq!(
                *fixture.remote.source.lock().unwrap(),
                ("incoming".into(), 7),
                "{change}"
            );
        }
    })
    .await
    .expect("authorization changes prevent dispatch");
}

#[tokio::test]
async fn intake_dispatch_proves_created_folders_skips_changed_file_and_retries_reads() {
    tokio::time::timeout(Duration::from_secs(60), async {
        let fixture = Fixture::with_missing_archive_folders().await;
        let remote = &fixture.remote;
        let unchanged = ["retained", "incoming-neighbor", "archive-neighbor"]
            .map(|id| (id, remote.item(id).unwrap()));
        // Change the first approved file after the intent has been frozen.
        remote.changed_version.store(8, Ordering::SeqCst);
        let changed = remote.item("changed").unwrap();

        remote.lose_folder_reply.store(true, Ordering::SeqCst);
        fixture.step().await;
        let [title, leaf, changed_effect, source] = fixture.effects().await;
        assert_eq!(
            title.state,
            EffectState::SentUnproved,
            "stopped by {:?}",
            title.reason
        );
        assert_eq!(
            title.receipt.unwrap().folder_id.as_deref(),
            Some("generated-1")
        );
        assert_eq!(leaf.state, EffectState::Pending);
        assert_eq!(changed_effect.state, EffectState::Pending);
        assert_eq!(source.state, EffectState::Pending);
        let title_on_drive = remote.item("generated-1").unwrap();
        assert_eq!(title_on_drive["parents"], json!(["discards"]));
        assert!(remote.patches.lock().unwrap().is_empty());

        let due = fixture.next_run_at().await;
        remote.clock.set(due);
        fixture.step().await;
        assert_eq!(
            fixture.effects().await[0].state,
            EffectState::DriveConfirmed
        );
        assert_eq!(*remote.generated.lock().unwrap(), ["generated-1"]);
        assert!(remote.patches.lock().unwrap().is_empty());

        fixture.step().await;
        assert_eq!(
            fixture.effects().await[1].state,
            EffectState::DriveConfirmed
        );
        let leaf_on_drive = remote.item("generated-2").unwrap();
        assert_eq!(leaf_on_drive["parents"], json!(["generated-1"]));
        assert!(remote.patches.lock().unwrap().is_empty());

        remote.rate_limit_source.store(true, Ordering::SeqCst);
        fixture.step().await;
        let [_, _, skipped, deferred] = fixture.effects().await;
        assert_eq!(skipped.state, EffectState::Skipped);
        assert_eq!(
            skipped.reason.as_deref(),
            Some(refusal::EXEC_SOURCE_CHANGED)
        );
        assert_eq!(deferred.state, EffectState::Prepared);
        let run = fixture.status(RUN).await;
        assert_eq!(
            run.reason.as_deref(),
            Some(scryer_application::drive_connections::refusal::RATE_LIMITED)
        );
        let due = fixture.next_run_at().await;
        assert!(due > remote.clock.now());
        remote.rate_limit_source.store(false, Ordering::SeqCst);
        assert_eq!(
            fixture.step().await,
            Some((due - remote.clock.now()).to_std().unwrap())
        );
        assert_eq!(fixture.status(RUN).await.version, run.version);
        assert!(remote.patches.lock().unwrap().is_empty());

        remote.clock.set(due);
        remote.requests.lock().unwrap().clear();
        fixture.step().await;
        fixture.step().await;
        let run = fixture.status(RUN).await;
        assert_eq!(run.state, RunState::Partial);
        assert_eq!(
            fixture.effects().await[3].state,
            EffectState::DriveConfirmed
        );
        assert_eq!(
            remote
                .requests
                .lock()
                .unwrap()
                .iter()
                .filter(|request| {
                    **request == DriveRequest::Get(ReadKind::Review, "source".into())
                })
                .count(),
            2, // The rate-limited preflight is read again, and confirmation is fresh.
        );
        assert_eq!(
            remote.item("source").unwrap()["parents"],
            json!(["generated-2"])
        );
        assert_eq!(remote.item("changed").unwrap(), changed);
        for (id, before) in &unchanged {
            assert_eq!(&remote.item(id).unwrap(), before);
        }

        let inverse = fixture
            .drive
            .intake_execution()
            .unwrap()
            .confirm_undo(
                &fixture.app,
                &fixture.actor,
                UndoRequest {
                    scope: UndoScope {
                        run_id: RUN.into(),
                        group_id: None,
                    },
                    expected_version: run.version,
                    request_id: "undo-with-folders".into(),
                },
            )
            .await
            .unwrap();
        fixture.step().await;
        fixture.step().await;
        fixture.step().await;
        assert_eq!(fixture.status(&inverse.id).await.state, RunState::Done);
        assert!(fixture.step().await.is_none());
        assert_eq!(*remote.source.lock().unwrap(), ("incoming".into(), 9));
        assert_eq!(remote.item("generated-1").unwrap(), title_on_drive);
        assert_eq!(remote.item("generated-2").unwrap(), leaf_on_drive);
        assert_eq!(remote.item("changed").unwrap(), changed);
        for (id, before) in unchanged {
            assert_eq!(remote.item(id).unwrap(), before);
        }
        assert_eq!(
            *remote.generated.lock().unwrap(),
            ["generated-1", "generated-2"]
        );
        assert_eq!(
            *remote.patches.lock().unwrap(),
            [
                ("incoming".into(), "generated-2".into()),
                ("generated-2".into(), "incoming".into()),
            ]
        );
        assert_eq!(
            *remote.writes.lock().unwrap(),
            [
                "POST /drive/v3/files",
                "POST /drive/v3/files",
                "PATCH /drive/v3/files/source",
                "PATCH /drive/v3/files/source",
            ]
        );
    })
    .await
    .expect("folder creation and inverse complete");
}

#[tokio::test]
async fn intake_sparse_outside_binding_requires_reproof_when_catalog_changes() {
    tokio::time::timeout(Duration::from_secs(60), async {
        let fixture = Fixture::new().await;
        let journal = &fixture.remote.journal;
        let drive = journal.archive_drive("drive").await.unwrap();
        let root = || journal.library_drive_binding(&drive, "dispatch-root");
        let schema = scryer_interface::build_schema(fixture.app.clone(), fixture.ctx.auth_runtime.clone());
        let execute = |query, vars| {
            let request = async_graphql::Request::new(query)
                .variables(Variables::from_json(vars))
                .data(fixture.actor.clone())
                .data(InteractiveSession)
                .data(MfaVerification { step_up_verified_until: Some(i64::MAX), ..Default::default() });
            let result = schema.execute(request);
            async move { serde_json::to_value(result.await).unwrap() }
        };
        let declare_outside = |version| execute(r#"mutation ($version: Long!) {
            setIntakeLibraryDriveBinding(driveId: "drive", libraryRootId: "dispatch-root",
                expectedVersion: $version, outsideDrive: true) { state folderId }
        }"#, json!({"version": version}));
        let expect_outside_sparse = |response: Value| {
            assert!(response.get("errors").is_none(), "{response}");
            assert_eq!(response["data"]["setIntakeLibraryDriveBinding"],
                json!({"state": "OUTSIDE_DRIVE_SPARSE", "folderId": null}));
        };
        expect_outside_sparse(declare_outside(root().await.unwrap().version).await);
        let empty = root().await.unwrap();
        assert!(empty.verified);
        assert_eq!(empty.folder_id, None);
        assert_eq!(empty.sparse_count, Some(0));

        let at = fixture.datastore.timestamp_text_arg("2026-01-01T00:00:00.000Z").unwrap();
        SqlRuntime::execute_write(&fixture.datastore, "test_seed_sparse_outside_title",
            "INSERT INTO titles (id, library_id, root_folder_id, name, facet, created_at)
             VALUES ('sparse-title', 'series_default_library', 'dispatch-root', 'Fixture', 'series', {})",
            vec![at.clone()],
        ).await.unwrap();
        SqlRuntime::execute_write(&fixture.datastore, "test_seed_sparse_outside_file",
            "INSERT INTO media_files (id, title_id, file_path, size_bytes, created_at)
            VALUES ('sparse-file', 'sparse-title', '/fixture/dispatch-library/Incoming/Cópia.mkv', 10, {})",
            vec![at.clone()],
        ).await.unwrap();
        let stale = root().await.unwrap();
        assert!(!stale.verified);
        assert!(journal.archive_scope(&drive).await.unwrap().sparse_reproof_required);
        let present = declare_outside(stale.version).await;
        assert_eq!(present["errors"][0]["extensions"]["reason"], refusal::EXEC_BINDING_PRESENT_ON_DRIVE);
        assert_eq!(root().await.unwrap().version, stale.version);

        SqlRuntime::execute_write(&fixture.datastore, "test_move_sparse_file_outside_drive",
            "UPDATE media_files SET file_path = '/fixture/dispatch-library/Outside.mkv' WHERE id = 'sparse-file'",
            vec![],
        ).await.unwrap();
        expect_outside_sparse(declare_outside(stale.version).await);
        let single = root().await.unwrap();
        assert!(single.verified);
        assert_eq!(single.folder_id, None);
        assert_eq!(single.sparse_count, Some(1));
        SqlRuntime::execute_write(&fixture.datastore, "test_change_sparse_outside_file",
            "UPDATE media_files SET file_path = '/fixture/dispatch-library/Replacement.mkv' WHERE id = 'sparse-file'",
            vec![],
        ).await.unwrap();
        assert!(!root().await.unwrap().verified);
        expect_outside_sparse(declare_outside(single.version).await);
        assert!(root().await.unwrap().verified);

        SqlRuntime::execute_write(&fixture.datastore, "test_seed_second_sparse_outside_file",
            "INSERT INTO media_files (id, title_id, file_path, size_bytes, created_at)
             VALUES ('another-file', 'sparse-title', '/fixture/dispatch-library/Another.mkv', 10, {})",
            vec![at],
        ).await.unwrap();
        assert!(!root().await.unwrap().verified);
        let scope = journal.archive_scope(&drive).await.unwrap();
        assert!(!scope.complete && scope.sparse_reproof_required);
        let list = execute(r#"{
            intakeLibraryDriveBindings(driveId: "drive") { items { libraryRootId state } }
        }"#, json!({})).await;
        assert!(list.get("errors").is_none(), "{list}");
        let roots = list["data"]["intakeLibraryDriveBindings"]["items"].as_array().unwrap();
        let binding = roots.iter().find(|root| root["libraryRootId"] == "dispatch-root").unwrap();
        assert_eq!(binding["state"], "REPROOF_REQUIRED");
        assert!(fixture.remote.writes.lock().unwrap().is_empty());
    }).await.expect("sparse outside binding fixture finishes");
}

impl Fixture {
    async fn arm_source(&self) {
        let store = &self.remote.journal;
        let now = self.remote.clock.now();
        let pending = store.next_dispatch(now).await.unwrap().unwrap();
        assert!(
            store
                .checkpoint(&pending, pending.effects.first(), Change::Prepare)
                .await
                .unwrap()
        );
        let prepared = store.next_dispatch(now).await.unwrap().unwrap();
        let receipt = Receipt {
            attempt: 1,
            progress: Default::default(),
            armed_at: now,
            parent_id: "season".into(),
            parent_name: "Filme".into(),
            parent_parent_id: Some("title".into()),
            earlier_uncertain: false,
            after: None,
            folder_id: None,
        };
        assert!(
            store
                .checkpoint(&prepared, prepared.effects.first(), Change::Arm(receipt))
                .await
                .unwrap()
        );
    }
}

#[tokio::test]
async fn intake_dispatch_restored_armed_effect_is_read_only() {
    tokio::time::timeout(Duration::from_secs(60), async {
        let fixture = Fixture::new().await;
        let store = &fixture.remote.journal;
        let now = fixture.remote.clock.now();
        fixture.arm_source().await;
        SqlRuntime::execute_write(&fixture.datastore, "test_mark_intake_binding_restored",
            "UPDATE ps_intake_exec_runs SET binding = json_set(binding, '$.restored', json('true')),
                reason_code = 'INTAKE_EXEC_RESTORED', version = version + 1 WHERE id = {}",
            vec![text(RUN)],
        ).await.unwrap();
        fixture.remote.clock.set(now + TimeDelta::minutes(10));
        fixture.step().await;
        let paused = fixture.status(RUN).await;
        assert_eq!(paused.state, RunState::Paused);
        assert_eq!(
            paused.reason.as_deref(),
            Some(refusal::EXEC_EFFECT_UNCERTAIN)
        );
        let resume = store
            .control(
                &fixture.actor.id,
                &fixture.libraries,
                &Control {
                    id: RUN.into(),
                    expected_version: paused.version,
                    command: Command::Resume,
                },
                fixture.remote.clock.now(),
            )
            .await
            .unwrap_err();
        assert_eq!(resume.validation_reason(), Some(refusal::EXEC_RESTORED));
        assert_eq!(fixture.status(RUN).await.version, paused.version);
        assert!(fixture.step().await.is_none());
        assert!(fixture.remote.patches.lock().unwrap().is_empty());
        assert_eq!(
            *fixture.remote.source.lock().unwrap(),
            ("incoming".into(), 7)
        );
    })
    .await
    .expect("restored execution reconciles without writing");
}

impl Fixture {
    async fn parallel(
        count: usize,
        shared: bool,
        backend: Option<StoreDatastore>,
    ) -> (Self, PatchQueue) {
        let fixture = Self::build_on(true, false, false, backend).await;
        let remote = &fixture.remote;
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        *remote.barrier.lock().unwrap() = Some(tx);
        let template = remote
            .journal
            .effects(RUN, None, 0, 1)
            .await
            .unwrap()
            .remove(0);
        let mut rows = Vec::new();
        let mut args = Vec::new();
        for index in 2..=count {
            let mut intent = template.intent.clone();
            let before = &mut intent.snapshot.before;
            before.id = format!("source-{index}");
            before.name = format!("Copy {index}.mkv");
            before.path = before.name.clone();
            intent.snapshot.destination_path =
                Some(format!("Downloads/Descartados/Title/Filme/{}", before.name));
            let mut item = remote.item("source").unwrap();
            item["id"] = json!(before.id);
            item["name"] = json!(before.name);
            remote.generated.lock().unwrap().push(before.id.clone());
            remote
                .folders
                .lock()
                .unwrap()
                .insert(before.id.clone(), item);
            if !shared {
                let survivor = intent.snapshot.survivor.as_mut().unwrap();
                survivor.id = format!("retained-{index}");
                survivor.name = format!("Keep {index}.mkv");
                survivor.path = format!("Incoming/{}", survivor.name);
                let mut item = remote.item("retained").unwrap();
                item["id"] = json!(survivor.id);
                item["name"] = json!(survivor.name);
                remote.generated.lock().unwrap().push(survivor.id.clone());
                remote
                    .folders
                    .lock()
                    .unwrap()
                    .insert(survivor.id.clone(), item);
            }
            rows.push("({}, {}, 'group', 'drive', {}, 'PENDING', {})");
            args.extend([
                text(RUN),
                SqlArg::I64(index as i64),
                text(&before.id),
                text(serde_json::to_string(&intent).unwrap()),
            ]);
        }
        SqlRuntime::execute_write(&fixture.datastore, "fixture_parallel_files",
            &format!("INSERT INTO ps_intake_exec_effects (run_id, sequence, group_id, drive_id, drive_file_id, state, intent) VALUES {}", rows.join(", ")), args).await.unwrap();
        SqlRuntime::execute_write(
            &fixture.datastore,
            "fixture_parallel_count",
            "UPDATE ps_intake_exec_runs SET effect_count = {} WHERE id = {}",
            vec![SqlArg::I64(count as i64), text(RUN)],
        )
        .await
        .unwrap();
        (fixture, rx)
    }

    async fn parallel_step(&self, limit: usize, shutdown: &tokio_util::sync::CancellationToken) {
        self.drive
            .intake_execution()
            .unwrap()
            .dispatch_with_limit_for_test(&self.app, &self.drive, shutdown, limit)
            .await
            .unwrap();
    }

    async fn command(&self, command: Command) {
        let expected_version = self.status(RUN).await.version;
        self.drive
            .intake_execution()
            .unwrap()
            .control(
                &self.app,
                &self.actor,
                Control {
                    id: RUN.into(),
                    expected_version,
                    command,
                },
            )
            .await
            .unwrap();
    }

    async fn measure_moves(&self, rx: &mut PatchQueue, run: &str, limit: usize) -> i64 {
        let remote = &self.remote;
        let start = remote.clock.now();
        remote.peak.store(0, Ordering::SeqCst);
        let token = tokio_util::sync::CancellationToken::new();
        tokio::join!(self.parallel_step(limit, &token), async {
            for _ in 0..(16 / limit) {
                let mut batch = Vec::new();
                for _ in 0..limit {
                    batch.push(rx.recv().await.unwrap());
                }
                remote
                    .clock
                    .set(remote.clock.now() + TimeDelta::seconds(10));
                for (_, release) in batch {
                    release.send(StatusCode::OK).unwrap();
                }
            }
        });
        assert_eq!(remote.peak.load(Ordering::SeqCst), limit as u64);
        assert!(rx.try_recv().is_err());
        self.step().await;
        assert_eq!(self.status(run).await.state, RunState::Done);
        (remote.clock.now() - start).num_seconds()
    }
}

async fn parallel_case(
    pg: bool,
    count: usize,
    shared: bool,
    check: impl AsyncFnOnce(Fixture, PatchQueue),
) {
    use futures_util::FutureExt;
    use scryer_infrastructure_datastore::{MigrationMode, postgres, ps_migrations};

    if !pg {
        let (fixture, rx) = Fixture::parallel(count, shared, None).await;
        check(fixture, rx).await;
        return;
    }
    let url = std::env::var("SCRYER_TEST_POSTGRES_URL").expect("isolated PostgreSQL test database");
    let admin = sqlx::PgPool::connect(&url).await.unwrap();
    let schema = format!("ps_dispatch_{}", uuid::Uuid::new_v4().simple());
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!("CREATE SCHEMA {schema}")))
        .execute(&admin)
        .await
        .unwrap();
    let options: sqlx::postgres::PgConnectOptions = url.parse().unwrap();
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(8)
        .connect_with(options.options([("search_path", schema.as_str())]))
        .await
        .unwrap();
    let result = std::panic::AssertUnwindSafe(async {
        tokio::time::timeout(Duration::from_secs(180), async {
            postgres::replay_source_catalog_for_fresh_install(&pool, None)
                .await
                .unwrap();
            ps_migrations::postgres::run_ps_migrations(&pool, MigrationMode::Apply)
                .await
                .unwrap();
            let backend = StoreDatastore::Postgres { pool: pool.clone() };
            let (fixture, rx) = Fixture::parallel(count, shared, Some(backend)).await;
            check(fixture, rx).await;
        })
        .await
        .expect("PostgreSQL dispatch fixture finishes");
    })
    .catch_unwind()
    .await;
    pool.close().await;
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!("DROP SCHEMA {schema} CASCADE")))
        .execute(&admin)
        .await
        .unwrap();
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}

#[tokio::test]
async fn intake_parallel_archive_and_undo_reach_the_bound_in_simulated_steps() {
    exercise_intake_parallel_archive_and_undo_reach_the_bound_in_simulated_steps(false).await;
}

#[tokio::test]
#[ignore = "requires SCRYER_TEST_POSTGRES_URL pointing to an isolated PostgreSQL test database"]
async fn postgres_intake_parallel_archive_and_undo_reach_the_bound_in_simulated_steps() {
    exercise_intake_parallel_archive_and_undo_reach_the_bound_in_simulated_steps(true).await;
}

async fn exercise_intake_parallel_archive_and_undo_reach_the_bound_in_simulated_steps(pg: bool) {
    tokio::time::timeout(Duration::from_secs(if pg { 800 } else { 180 }), async {
        for (limit, seconds) in [(1, 160), (8, 20), (16, 10)] {
            parallel_case(pg, 16, false, async |fixture, mut rx| {
                assert_eq!(fixture.measure_moves(&mut rx, RUN, limit).await, seconds);
                let inverse = fixture
                    .drive
                    .intake_execution()
                    .unwrap()
                    .confirm_undo(
                        &fixture.app,
                        &fixture.actor,
                        UndoRequest {
                            scope: UndoScope {
                                run_id: RUN.into(),
                                group_id: None,
                            },
                            expected_version: fixture.status(RUN).await.version,
                            request_id: "parallel-undo".into(),
                        },
                    )
                    .await
                    .unwrap();
                fixture.step().await;
                assert_eq!(
                    fixture.measure_moves(&mut rx, &inverse.id, limit).await,
                    seconds
                );
                let originals = fixture
                    .remote
                    .journal
                    .effects(RUN, None, 0, 16)
                    .await
                    .unwrap();
                assert_eq!(originals.len(), 16);
                assert!(
                    originals
                        .iter()
                        .all(|e| e.undone_by_run_id.as_deref() == Some(inverse.id.as_str()))
                );
            })
            .await;
        }
    })
    .await
    .expect("bounded archive and undo finish");
}

#[tokio::test]
async fn intake_parallel_refills_behind_a_slow_head_and_serializes_shared_survivors() {
    exercise_intake_parallel_refills_behind_a_slow_head_and_serializes_shared_survivors(false)
        .await;
}

#[tokio::test]
#[ignore = "requires SCRYER_TEST_POSTGRES_URL pointing to an isolated PostgreSQL test database"]
async fn postgres_intake_parallel_refills_behind_a_slow_head_and_serializes_shared_survivors() {
    exercise_intake_parallel_refills_behind_a_slow_head_and_serializes_shared_survivors(true).await;
}

async fn exercise_intake_parallel_refills_behind_a_slow_head_and_serializes_shared_survivors(
    pg: bool,
) {
    tokio::time::timeout(Duration::from_secs(if pg { 800 } else { 90 }), async {
        for shared in [false, true] {
            parallel_case(pg, 4, shared, async |fixture, mut rx| {
                let token = tokio_util::sync::CancellationToken::new();
                tokio::join!(fixture.parallel_step(2, &token), async {
                    if shared {
                        for _ in 0..4 {
                            rx.recv().await.unwrap().1.send(StatusCode::OK).unwrap();
                        }
                    } else {
                        let mut first = rx.recv().await.unwrap();
                        let mut second = rx.recv().await.unwrap();
                        if first.0 != "source" {
                            std::mem::swap(&mut first, &mut second);
                        }
                        assert_eq!(first.0, "source");
                        second.1.send(StatusCode::OK).unwrap();
                        for _ in 0..2 {
                            rx.recv().await.unwrap().1.send(StatusCode::OK).unwrap();
                        }
                        first.1.send(StatusCode::OK).unwrap();
                    }
                });
                fixture.step().await;
                assert_eq!(fixture.status(RUN).await.state, RunState::Done);
                assert_eq!(
                    fixture.remote.peak.load(Ordering::SeqCst),
                    if shared { 1 } else { 2 }
                );
                assert_eq!(fixture.remote.item("retained").unwrap()["version"], "7");
            })
            .await;
        }
    })
    .await
    .expect("independent successors do not wait for the head");
}

#[tokio::test]
async fn intake_parallel_control_drains_all_sent_patches() {
    exercise_intake_parallel_control_drains_all_sent_patches(false).await;
}

#[tokio::test]
#[ignore = "requires SCRYER_TEST_POSTGRES_URL pointing to an isolated PostgreSQL test database"]
async fn postgres_intake_parallel_control_drains_all_sent_patches() {
    exercise_intake_parallel_control_drains_all_sent_patches(true).await;
}

async fn exercise_intake_parallel_control_drains_all_sent_patches(pg: bool) {
    tokio::time::timeout(Duration::from_secs(if pg { 800 } else { 120 }), async {
        for action in ["cancel", "pause", "shutdown", "revoke"] {
            parallel_case(pg, 4, false, async |fixture, mut rx| {
                let token = tokio_util::sync::CancellationToken::new();
                tokio::join!(fixture.parallel_step(3, &token), async {
                    let mut replies = Vec::new();
                    for _ in 0..3 {
                        replies.push(rx.recv().await.unwrap());
                    }
                    match action {
                        "cancel" => fixture.command(Command::Cancel).await,
                        "pause" => fixture.command(Command::Pause).await,
                        "shutdown" => token.cancel(),
                        _ => {
                            fixture
                                .drive
                                .set_write_access(&fixture.actor.id, ACCOUNT, 1, false)
                                .await
                                .unwrap();
                        }
                    }
                    for (_, release) in replies {
                        if action == "revoke" {
                            let _ = release.send(StatusCode::SERVICE_UNAVAILABLE);
                        } else {
                            release.send(StatusCode::OK).unwrap();
                        }
                    }
                });
                let effects = fixture
                    .remote
                    .journal
                    .effects(RUN, None, 0, 4)
                    .await
                    .unwrap();
                assert_eq!(fixture.remote.patches.lock().unwrap().len(), 3);
                assert_eq!(effects[3].state, EffectState::Pending);
                let expected = if action == "revoke" {
                    EffectState::SentUnproved
                } else {
                    EffectState::DriveConfirmed
                };
                assert!(effects[..3].iter().all(|effect| effect.state == expected));
                if action == "cancel" {
                    assert_eq!(fixture.status(RUN).await.state, RunState::Partial);
                }
                if action == "pause" {
                    assert_eq!(fixture.status(RUN).await.state, RunState::Paused);
                }
            })
            .await;
        }
    })
    .await
    .expect("control does not wait for transport responses");
}

#[tokio::test]
async fn intake_parallel_quota_keeps_retry_after_despite_a_later_success() {
    exercise_intake_parallel_quota_keeps_retry_after_despite_a_later_success(false).await;
}

#[tokio::test]
#[ignore = "requires SCRYER_TEST_POSTGRES_URL pointing to an isolated PostgreSQL test database"]
async fn postgres_intake_parallel_quota_keeps_retry_after_despite_a_later_success() {
    exercise_intake_parallel_quota_keeps_retry_after_despite_a_later_success(true).await;
}

async fn exercise_intake_parallel_quota_keeps_retry_after_despite_a_later_success(pg: bool) {
    tokio::time::timeout(Duration::from_secs(if pg { 800 } else { 90 }), async {
        for status in [StatusCode::TOO_MANY_REQUESTS, StatusCode::FORBIDDEN] {
            parallel_case(pg, 3, false, async |fixture, mut rx| {
                let remote = &fixture.remote;
                let now = remote.clock.now();
                let token = tokio_util::sync::CancellationToken::new();
                tokio::join!(fixture.parallel_step(2, &token), async {
                    let (id, limited) = rx.recv().await.unwrap();
                    let (_, success) = rx.recv().await.unwrap();
                    limited.send(status).unwrap();
                    loop {
                        let effects = remote.journal.effects(RUN, None, 0, 2).await.unwrap();
                        if effects.iter().any(|e| {
                            e.intent.snapshot.before.id == id && e.state == EffectState::NotApplied
                        }) {
                            break;
                        }
                        tokio::task::yield_now().await;
                    }
                    success.send(StatusCode::OK).unwrap();
                });
                assert_eq!(remote.patches.lock().unwrap().len(), 2);
                let due = now + TimeDelta::seconds(37);
                assert_eq!(fixture.next_run_at().await, due);
                assert_eq!(fixture.step().await, Some(Duration::from_secs(37)));
                remote.clock.set(due);
                tokio::join!(fixture.step(), async {
                    for _ in 0..2 {
                        rx.recv().await.unwrap().1.send(StatusCode::OK).unwrap();
                    }
                });
                fixture.step().await;
                assert_eq!(fixture.status(RUN).await.state, RunState::Done);
                let effects = remote.journal.effects(RUN, None, 0, 3).await.unwrap();
                assert_eq!(
                    effects
                        .iter()
                        .filter(|e| e.receipt.as_ref().unwrap().attempt == 2)
                        .count(),
                    1
                );
            })
            .await;
        }
    })
    .await
    .expect("quota gates admission without replaying a success");
}

#[tokio::test]
async fn intake_parallel_resume_proves_divergence_after_grant_change() {
    exercise_resume_after_grant_change(false).await;
}

#[tokio::test]
#[ignore = "requires SCRYER_TEST_POSTGRES_URL pointing to an isolated PostgreSQL test database"]
async fn postgres_intake_parallel_resume_proves_divergence_after_grant_change() {
    exercise_resume_after_grant_change(true).await;
}

async fn exercise_resume_after_grant_change(pg: bool) {
    tokio::time::timeout(
        Duration::from_secs(240),
        parallel_case(pg, 3, false, async |fixture, _rx| {
            let remote = &fixture.remote;
            let store = &remote.journal;
            fixture.arm_source().await;
            // Keep #2 pending and a separate claim on #3 until Cancel.
            let armed = store
                .next_dispatch(remote.clock.now())
                .await
                .unwrap()
                .unwrap();
            assert!(
                store
                    .checkpoint(&armed, Some(&armed.effects[2]), Change::Prepare)
                    .await
                    .unwrap()
            );
            *remote.source.lock().unwrap() = ("title".into(), 8);
            fixture.step().await;
            assert_eq!(fixture.status(RUN).await.state, RunState::Paused);
            let effects = store.effects(RUN, None, 0, 3).await.unwrap();
            assert_eq!(effects[0].state, EffectState::Diverged);
            assert_eq!(effects[1].state, EffectState::Pending);
            assert_eq!(effects[2].state, EffectState::Prepared);

            *remote.source.lock().unwrap() = ("season".into(), 9);
            for (revision, enabled) in [(1, false), (2, true)] {
                fixture
                    .drive
                    .set_write_access(&fixture.actor.id, ACCOUNT, revision, enabled)
                    .await
                    .unwrap();
            }
            fixture.command(Command::Resume).await;
            fixture.step().await;
            let effects = store.effects(RUN, None, 0, 3).await.unwrap();
            assert_eq!(effects[0].state, EffectState::DriveConfirmed);
            let after = effects[0].receipt.as_ref().unwrap().after.as_ref().unwrap();
            assert_eq!(after.version.as_deref(), Some("9"));
            assert_eq!(after.parent_id.as_deref(), Some("season"));

            fixture
                .parallel_step(1, &tokio_util::sync::CancellationToken::new())
                .await;
            let paused = fixture.status(RUN).await;
            assert_eq!(paused.state, RunState::Paused);
            assert_eq!(
                paused.reason.as_deref(),
                Some(refusal::EXEC_WRITE_GRANT_CHANGED)
            );
            let claims = async || {
                SqlRuntime::fetch_optional(
                    fixture.datastore.read_exec(),
                    "SELECT sequence FROM ps_intake_exec_claims WHERE run_id = {} LIMIT 1",
                    &[text(RUN)],
                )
                .await
                .unwrap()
                .map(|row| row.i64("sequence").unwrap())
            };
            assert_eq!(claims().await, Some(3));
            fixture.command(Command::Cancel).await;
            assert_eq!(fixture.status(RUN).await.state, RunState::Partial);
            assert_eq!(claims().await, None);
            assert!(fixture.step().await.is_none());
            assert!(remote.writes.lock().unwrap().is_empty());
        }),
    )
    .await
    .expect("grant rotation allows proof and cancellation but no new PATCH");
}

#[tokio::test]
async fn intake_parallel_resume_releases_a_refusal_beside_a_lost_send() {
    exercise_resume_after_refusal(false).await;
}

#[tokio::test]
#[ignore = "requires SCRYER_TEST_POSTGRES_URL pointing to an isolated PostgreSQL test database"]
async fn postgres_intake_parallel_resume_releases_a_refusal_beside_a_lost_send() {
    exercise_resume_after_refusal(true).await;
}

async fn exercise_resume_after_refusal(pg: bool) {
    use scryer_application::intake::execution::worker::Next as DispatchNext;

    tokio::time::timeout(
        Duration::from_secs(240),
        parallel_case(pg, 2, false, async |fixture, mut rx| {
            let remote = &fixture.remote;
            let now = remote.clock.now();
            let token = tokio_util::sync::CancellationToken::new();
            remote.lose_reply.store(true, Ordering::SeqCst);
            tokio::join!(fixture.parallel_step(1, &token), async {
                let (id, reply) = rx.recv().await.unwrap();
                assert_eq!(id, "source");
                reply.send(StatusCode::OK).unwrap();
            });
            remote.clock.set(now + TimeDelta::seconds(5));
            let page = remote
                .journal
                .next_dispatch(remote.clock.now())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(page.effects[0].state, EffectState::SentUnproved);
            assert!(
                remote
                    .journal
                    .checkpoint(
                        &page,
                        Some(&page.effects[1]),
                        Change::Record {
                            state: EffectState::NotApplied,
                            reason: Some(refusal::EXEC_ITEM_BUSY),
                            receipt: None,
                            next: DispatchNext::Pause,
                        },
                    )
                    .await
                    .unwrap()
            );
            remote.clock.set(now + TimeDelta::minutes(11));
            fixture.step().await;
            let paused = fixture.status(RUN).await;
            assert_eq!(paused.state, RunState::Paused);
            assert_eq!(paused.reason.as_deref(), Some(refusal::EXEC_ITEM_BUSY));

            fixture.command(Command::Resume).await;
            fixture.step().await;
            let ready = fixture.status(RUN).await;
            assert_eq!(ready.state, RunState::Paused);
            assert_eq!(ready.reason.as_deref(), Some(refusal::EXEC_RETRY_READY));
            assert_eq!(remote.patches.lock().unwrap().len(), 1);
            fixture.command(Command::Resume).await;
            for expected in ["source", "source-2"] {
                tokio::join!(fixture.parallel_step(1, &token), async {
                    let (id, reply) = rx.recv().await.unwrap();
                    assert_eq!(id, expected);
                    reply.send(StatusCode::OK).unwrap();
                });
            }
            fixture.step().await;
            assert_eq!(fixture.status(RUN).await.state, RunState::Done);
            let effects = remote.journal.effects(RUN, None, 0, 2).await.unwrap();
            assert_eq!(effects[0].receipt.as_ref().unwrap().attempt, 2);
            assert_eq!(effects[1].receipt.as_ref().unwrap().attempt, 1);
            assert_eq!(remote.patches.lock().unwrap().len(), 3);
        }),
    )
    .await
    .expect("a pre-arm refusal expires on resume");
}

#[tokio::test]
async fn intake_parallel_one_resume_retries_every_lost_send_after_restart() {
    exercise_lost_sends(false).await;
}

#[tokio::test]
#[ignore = "requires SCRYER_TEST_POSTGRES_URL pointing to an isolated PostgreSQL test database"]
async fn postgres_intake_parallel_one_resume_retries_every_lost_send_after_restart() {
    exercise_lost_sends(true).await;
}

async fn exercise_lost_sends(pg: bool) {
    tokio::time::timeout(
        Duration::from_secs(240),
        parallel_case(pg, 3, false, async |fixture, mut rx| {
            let remote = &fixture.remote;
            let now = remote.clock.now();
            // Drop the entire dispatcher with three durable receipts and no answers.
            let lost = tokio::select! {
                _ = fixture.step() => panic!("all three PATCHes are held"),
                lost = async {
                    let mut lost = Vec::new();
                    for _ in 0..3 { lost.push(rx.recv().await.unwrap()); }
                    lost
                } => lost,
            };
            drop(lost);
            let armed = remote.journal.effects(RUN, None, 0, 3).await.unwrap();
            assert_eq!(armed.len(), 3);
            assert!(armed.iter().all(|e| e.state == EffectState::Armed));
            let restarted = Execution::new(Arc::new(IntakeStore::new(fixture.datastore.clone())));
            let step = || restarted.dispatch_page_for_test(&fixture.app, &fixture.drive);
            remote.clock.set(now + TimeDelta::seconds(599));
            step().await.unwrap();
            assert_eq!(fixture.status(RUN).await.state, RunState::Reconciling);
            assert_eq!(remote.patches.lock().unwrap().len(), 3);
            remote.clock.set(now + TimeDelta::minutes(11));
            step().await.unwrap();
            let paused = fixture.status(RUN).await;
            assert_eq!(paused.reason.as_deref(), Some(refusal::EXEC_RETRY_READY));
            fixture.command(Command::Resume).await;
            let (result, ()) = tokio::join!(step(), async {
                let mut held = Vec::new();
                for _ in 0..3 {
                    held.push(rx.recv().await.unwrap());
                }
                for (_, reply) in held {
                    reply.send(StatusCode::OK).unwrap();
                }
            });
            result.unwrap();
            step().await.unwrap();
            assert_eq!(fixture.status(RUN).await.state, RunState::Done);
            let proved = remote.journal.effects(RUN, None, 0, 3).await.unwrap();
            assert!(proved.iter().all(|effect| {
                let receipt = effect.receipt.as_ref().unwrap();
                receipt.attempt == 2 && receipt.earlier_uncertain && receipt.after.is_some()
            }));
            assert_eq!(remote.patches.lock().unwrap().len(), 6);
        }),
    )
    .await
    .expect("restart and one explicit resume resolve the lost attempts");
}
