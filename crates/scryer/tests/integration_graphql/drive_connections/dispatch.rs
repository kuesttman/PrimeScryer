use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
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
use scryer_application::intake::archive_scope::ArchiveRepository;
use scryer_application::intake::execution::undo::{UndoRequest, UndoScope};
use scryer_application::intake::execution::worker::{Binding, Change, Receipt};
use scryer_application::intake::execution::{
    Command, Control, EffectState, Execution, Repository, Run, RunState,
};
use scryer_application::intake::{InventorySource, refusal};
use scryer_infrastructure_sql::runtime::{SqlArg, SqlRuntime, StoreDatastore};
use tokio::sync::Notify;

use super::*;

const ACCOUNT: &str = "writer-account";
const OTHER: &str = "other-account";
const RUN: &str = "dispatch-fixture";
const MD5: &str = "0123456789abcdef0123456789abcdef";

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

struct Remote {
    journal: Arc<IntakeStore>,
    clock: Arc<Clock>,
    source: Mutex<(String, u64)>,
    patches: Mutex<Vec<(String, String)>>,
    pause_at_proof: AtomicBool,
    lose_reply: AtomicBool,
    proof_requested: Notify,
    release_proof: Notify,
}

impl Remote {
    fn item(&self, id: &str) -> Option<Value> {
        let (name, parent, version, folder) = match id {
            "drive" => ("Shared", String::new(), 1, true),
            "incoming" => ("Incoming", "drive".into(), 1, true),
            "downloads" => ("Downloads", "drive".into(), 1, true),
            "discards" => ("Descartados", "downloads".into(), 1, true),
            "title" => ("Title", "discards".into(), 1, true),
            "season" => ("Filme", "title".into(), 1, true),
            "retained" => ("Retained.mkv", "incoming".into(), 7, false),
            "source" => {
                let (parent, version) = self.source.lock().unwrap().clone();
                ("Copy.mkv", parent, version, false)
            }
            _ => return None,
        };
        Some(json!({
            "id": id, "name": name, "driveId": "drive", "trashed": false,
            "parents": if parent.is_empty() { vec![] } else { vec![parent] },
            "mimeType": if folder { "application/vnd.google-apps.folder" } else { "video/x-matroska" },
            "size": "10", "version": version.to_string(), "md5Checksum": MD5,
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
    let is_last_proof = query.get("fields").is_some_and(|fields| {
        fields.ends_with("capabilities(canCopy,canRename,canMoveItemWithinDrive)")
    });
    if id == "source" && is_last_proof && remote.pause_at_proof.swap(false, Ordering::SeqCst) {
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
    let parent = query["q"].split('\'').nth(1).expect("Drive parent filter");
    let items: Vec<_> = [
        "incoming",
        "downloads",
        "discards",
        "title",
        "season",
        "retained",
        "source",
    ]
    .into_iter()
    .filter_map(|id| remote.item(id))
    .filter(|item| item["parents"][0].as_str() == Some(parent))
    .collect();
    Json(json!({"files": items}))
}

async fn patch(
    State(remote): State<Arc<Remote>>,
    Path(id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
    Json(body): Json<Value>,
) -> Response {
    assert_eq!(id, "source");
    assert_eq!(body, json!({"name": "Copy.mkv"}));
    let parent = &query["addParents"];
    let old_parent = &query["removeParents"];
    let head = remote
        .journal
        .next_dispatch(remote.clock.now())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(head.state, RunState::Reconciling);
    let effect = &head.effects[0];
    assert_eq!(effect.state, EffectState::Armed);
    assert_eq!(effect.intent.snapshot.before.id, id);
    assert_eq!(effect.receipt.as_ref().unwrap().parent_id, *parent);
    remote
        .patches
        .lock()
        .unwrap()
        .push((old_parent.clone(), parent.clone()));
    if remote.lose_reply.swap(false, Ordering::SeqCst) {
        let lost =
            std::io::Error::new(std::io::ErrorKind::ConnectionReset, "fixture response lost");
        let stream = futures_util::stream::iter([Ok(Bytes::from_static(b"{")), Err(lost)]);
        return Body::from_stream(stream).into_response();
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
    _ctx: TestContext,
    app: AppUseCase,
    drive: Arc<DriveConnections>,
    remote: Arc<Remote>,
    actor: User,
    libraries: Vec<String>,
    datastore: StoreDatastore,
}

impl Fixture {
    async fn new() -> Self {
        let ctx = TestContext::new().await;
        let actor = User::new_admin("dispatch-owner");
        ctx.users.create(actor.clone()).await.unwrap();
        let datastore = ctx.db.datastore();
        let journal = Arc::new(IntakeStore::new(datastore.clone()));
        let now = "2026-01-01T00:00:00Z".parse().unwrap();
        let clock = Arc::new(Clock(Mutex::new(now)));
        let remote = Arc::new(Remote {
            journal: journal.clone(),
            clock: clock.clone(),
            source: Mutex::new(("incoming".into(), 7)),
            patches: Mutex::default(),
            pause_at_proof: AtomicBool::new(false),
            lose_reply: AtomicBool::new(false),
            proof_requested: Notify::new(),
            release_proof: Notify::new(),
        });
        let router = Router::new()
            .route("/token", post(|| async {
                Json(json!({"access_token":"fixture-token","token_type":"Bearer","expires_in":3600}))
            }))
            .route("/drive/v3/files", get(children))
            .route("/drive/v3/files/{id}", get(item).patch(patch))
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

        let connected = journal.archive_drive("drive").await.unwrap();
        let library = "series_default_library";
        let at = datastore
            .timestamp_text_arg("2026-01-01T00:00:00.000Z")
            .unwrap();
        SqlRuntime::execute_write(&datastore, "test_intake_dispatch_library_root",
            "INSERT INTO library_roots (id, library_id, path, normalized_path, is_default, created_at, updated_at)
             VALUES ('dispatch-root', {}, '/fixture/dispatch-library', '/fixture/dispatch-library', {}, {}, {})",
            vec![text(library), SqlArg::Bool(false), at.clone(), at],
        ).await.unwrap();
        let mut route_root = None;
        for root in journal.binding_page(&connected, "", 100).await.unwrap() {
            if root.root_id == "dispatch-root" {
                route_root = Some((root.root_id.clone(), root.path.clone()));
            }
            journal
                .save_library_drive_binding(connected.clone(), root, None)
                .await
                .unwrap();
        }
        let (root_id, root_path) = route_root.expect("default series library root");
        let scope = journal.archive_scope(&connected).await.unwrap();
        assert!(scope.complete);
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
        let time = datastore
            .timestamp_text_arg("2026-01-01T00:00:00.000Z")
            .unwrap();
        SqlRuntime::execute_write(
            &datastore,
            "test_start_intake_dispatch",
            "INSERT INTO ps_intake_exec_runs (id, owner_id, batch_id, request_id, request_body,
                library_ids, binding, state, effect_count, created_at, next_run_at)
             VALUES ({}, {}, 'batch', 'fixture', '{}', {}, {}, 'QUEUED', 1, {}, {})",
            vec![
                text(RUN),
                text(&actor.id),
                text(json!(libraries).to_string()),
                text(serde_json::to_string(&binding).unwrap()),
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
        let folders: Vec<_> = ["Downloads", "Descartados", "Title", "Filme"]
            .into_iter()
            .zip(["downloads", "discards", "title", "season"])
            .map(|(name, id)| json!({"name": name, "id": id}))
            .collect();
        let intent = json!({
            "group_version": 1, "snapshot": {
                "format": 1, "before": evidence("source", "Copy.mkv", "Copy.mkv"),
                "survivor": evidence("retained", "Retained.mkv", "Incoming/Retained.mkv"),
                "destination_path": "Downloads/Descartados/Title/Filme/Copy.mkv",
                "destination_anchor_id": "drive",
                "folders": folders,
            },
        });
        SqlRuntime::execute_write(&datastore, "test_seed_intake_dispatch_intent",
            "INSERT INTO ps_intake_exec_effects (run_id, sequence, group_id, drive_id, drive_file_id, state, intent)
             VALUES ({}, 1, 'group', 'drive', 'source', 'PENDING', {})",
            vec![text(RUN), text(intent.to_string())],
        ).await.unwrap();
        let app = ctx
            .app
            .with_test_overrides(|builder| builder.with_drive_connections(drive.clone()));
        Self {
            _server: server,
            _ctx: ctx,
            app,
            drive,
            remote,
            actor,
            libraries,
            datastore,
        }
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

#[tokio::test]
async fn intake_dispatch_arms_before_patch_and_runs_the_inverse() {
    tokio::time::timeout(Duration::from_secs(60), async {
        let fixture = Fixture::new().await;
        fixture.step().await;
        fixture.step().await;
        let run = fixture.status(RUN).await;
        assert_eq!(run.state, RunState::Done);
        assert_eq!(*fixture.remote.source.lock().unwrap(), ("season".into(), 8));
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
                .save_library_drive_binding(renewed.clone(), root, None)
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
        fixture.step().await; // Dispatches the second PATCH.
        fixture.step().await; // Closes without another PATCH.
        assert_eq!(fixture.status(&inverse.id).await.state, RunState::Done);
        assert_eq!(
            *fixture.remote.source.lock().unwrap(),
            ("incoming".into(), 9)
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
async fn intake_dispatch_lost_response_waits_for_operator_to_cancel() {
    tokio::time::timeout(Duration::from_secs(60), async {
        let fixture = Fixture::new().await;
        fixture.remote.lose_reply.store(true, Ordering::SeqCst);
        let start = fixture.remote.clock.now();
        fixture.step().await;
        assert_eq!(fixture.status(RUN).await.state, RunState::Reconciling);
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
async fn intake_dispatch_restored_armed_effect_is_read_only() {
    tokio::time::timeout(Duration::from_secs(60), async {
        let fixture = Fixture::new().await;
        let store = &fixture.remote.journal;
        let now = fixture.remote.clock.now();
        let pending = store.next_dispatch(now).await.unwrap().unwrap();
        assert!(store.checkpoint(&pending, Change::Prepare).await.unwrap());
        let prepared = store.next_dispatch(now).await.unwrap().unwrap();
        let receipt = Receipt {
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
                .checkpoint(&prepared, Change::Arm(receipt))
                .await
                .unwrap()
        );
        SqlRuntime::execute_write(&fixture.datastore, "test_mark_intake_binding_restored",
            "UPDATE ps_intake_exec_runs SET binding = json_set(binding, '$.restored', json('true')),
                reason_code = 'INTAKE_EXEC_RESTORED', version = version + 1 WHERE id = {}",
            vec![text(RUN)],
        ).await.unwrap();
        fixture.remote.clock.set(now + TimeDelta::minutes(10));
        fixture.step().await;
        assert_eq!(fixture.status(RUN).await.state, RunState::Paused);
        assert!(fixture.remote.patches.lock().unwrap().is_empty());
        assert_eq!(
            *fixture.remote.source.lock().unwrap(),
            ("incoming".into(), 7)
        );
    })
    .await
    .expect("restored execution reconciles without writing");
}
