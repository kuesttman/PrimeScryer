use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::{Value, json};
use wiremock::{Mock, Request, Respond, ResponseTemplate};

use super::{Fake, google_error, key_file, raw_api, raw_reply};
use crate::client::{DriveScope, Environment, Pause};
use crate::{
    DriveWrite, DriveWriteDestination, DriveWriteOutcome, DriveWriteParent, DriveWriteRoot,
    DriveWriteSnapshot, DriveWriter, ServiceAccountCredential, codes, write_codes,
};

#[derive(Clone, Copy)]
enum Op {
    Create,
    Copy,
    Move,
}

impl Op {
    fn target(self) -> &'static str {
        match self {
            Self::Create | Self::Copy => "generated",
            Self::Move => "source",
        }
    }

    fn request(self) -> (&'static str, &'static str, Value) {
        match self {
            Self::Create => (
                "POST",
                "/drive/v3/files",
                json!({"id":"generated","name":"Café","parents":["destination"],
                       "mimeType":"application/vnd.google-apps.folder"}),
            ),
            Self::Copy => (
                "POST",
                "/drive/v3/files/source/copy",
                json!({"id":"generated","name":"Café","parents":["destination"]}),
            ),
            Self::Move => ("PATCH", "/drive/v3/files/source", json!({"name":"Café"})),
        }
    }

    async fn run(self, writer: &DriveWriter) -> DriveWriteOutcome {
        let source = snapshot("source", Some("root"), "before.mkv", self, 7);
        let destination = DriveWriteDestination {
            parent: destination_parent("root", "destination"),
            name: "Café".into(),
        };
        self.run_to(writer, &source, &destination).await
    }

    async fn run_to(
        self,
        writer: &DriveWriter,
        source: &DriveWriteSnapshot,
        destination: &DriveWriteDestination,
    ) -> DriveWriteOutcome {
        tokio::time::timeout(Duration::from_secs(10), async {
            match self {
                Self::Create => writer.create_folder(self.target(), destination).await,
                Self::Copy => writer.copy_file(source, self.target(), destination).await,
                Self::Move => writer.move_and_rename(source, destination).await,
            }
        })
        .await
        .expect("write did not settle")
    }
}

fn destination_parent(parent_id: &str, name: &str) -> DriveWriteParent {
    DriveWriteParent {
        id: "destination".into(),
        parent_id: Some(parent_id.into()),
        name: name.into(),
        drive_id: "drive".into(),
    }
}

fn snapshot(
    id: &str,
    parent: Option<&str>,
    name: &str,
    op: Op,
    version: u64,
) -> DriveWriteSnapshot {
    let file = !matches!(op, Op::Create);
    DriveWriteSnapshot {
        id: id.into(),
        parent_id: parent.map(str::to_owned),
        name: name.into(),
        drive_id: "drive".into(),
        mime_type: if file {
            "video/x-matroska"
        } else {
            "application/vnd.google-apps.folder"
        }
        .into(),
        size: file.then_some(10),
        md5: file.then(|| "0123456789abcdef0123456789abcdef".into()),
        version,
    }
}

fn resource(proof: DriveWriteSnapshot) -> Value {
    json!({
        "id": proof.id, "driveId": proof.drive_id, "name": proof.name,
        "mimeType": proof.mime_type, "version": proof.version.to_string(),
        "parents": proof.parent_id.into_iter().collect::<Vec<_>>(),
        "size": proof.size.map(|size| size.to_string()), "md5Checksum": proof.md5,
        "capabilities": {"canAddChildren":true,"canRename":true,"canListChildren":true,
                         "canMoveItemWithinDrive":true,"canCopy":true}
    })
}

#[derive(Clone, Copy)]
enum Case {
    Applied(u16),
    Rejected(u16, &'static str),
    CollisionBefore,
    CollisionAfter,
    Outside,
    Shortcut,
    SourceChanged,
    DeepDestination,
    AncestorChanged,
}

struct Script {
    op: Op,
    case: Case,
    writes: AtomicUsize,
    source_version: AtomicU64,
    applied: AtomicBool,
}

impl Script {
    fn new(op: Op, case: Case) -> Self {
        Self {
            op,
            case,
            writes: AtomicUsize::new(0),
            source_version: AtomicU64::new(7),
            applied: AtomicBool::new(false),
        }
    }

    fn read(&self, path: &str) -> Option<Value> {
        let applied = self.applied.load(Ordering::SeqCst);
        let value = match path.strip_prefix("/drive/v3/files")? {
            "" => {
                if matches!(self.case, Case::SourceChanged) {
                    self.source_version.store(8, Ordering::SeqCst);
                }
                let occupied = matches!(self.case, Case::CollisionBefore)
                    || applied && matches!(self.case, Case::CollisionAfter);
                let files = if occupied {
                    vec![resource(snapshot(
                        "other",
                        Some("destination"),
                        "Cafe\u{301}",
                        Op::Create,
                        1,
                    ))]
                } else {
                    vec![]
                };
                return Some(json!({"files":files}));
            }
            "/destination" => {
                let parent = if matches!(self.case, Case::Outside) {
                    "outside"
                } else if matches!(self.case, Case::DeepDestination | Case::AncestorChanged) {
                    "level-2"
                } else {
                    "root"
                };
                let mut value = resource(snapshot(
                    "destination",
                    Some(parent),
                    "destination",
                    Op::Create,
                    7,
                ));
                if matches!(self.case, Case::Shortcut) {
                    value["mimeType"] = json!("application/vnd.google-apps.shortcut");
                }
                return Some(value);
            }
            "/root" | "/outside" => {
                let id = &path["/drive/v3/files/".len()..];
                snapshot(id, None, id, Op::Create, 7)
            }
            "/level-1" => {
                let parent = if applied && matches!(self.case, Case::AncestorChanged) {
                    "outside"
                } else {
                    "root"
                };
                snapshot("level-1", Some(parent), "level-1", Op::Create, 7)
            }
            "/level-2" => snapshot("level-2", Some("level-1"), "level-2", Op::Create, 7),
            "/source" if applied && matches!(self.op, Op::Move) => snapshot(
                "source",
                Some("destination"),
                "Café",
                self.op,
                self.source_version.load(Ordering::SeqCst) + 1,
            ),
            "/source" => snapshot(
                "source",
                Some("root"),
                "before.mkv",
                Op::Copy,
                self.source_version.load(Ordering::SeqCst),
            ),
            "/generated" if applied => {
                snapshot("generated", Some("destination"), "Café", self.op, 1)
            }
            _ => return None,
        };
        Some(resource(value))
    }
}

#[derive(Clone)]
struct Responder(Arc<Script>);

impl Respond for Responder {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        if request.method.as_str() == "GET" {
            return match self.0.read(request.url.path()) {
                Some(value) => ResponseTemplate::new(200).set_body_json(value),
                None => google_error(404, "notFound"),
            };
        }
        self.0.writes.fetch_add(1, Ordering::SeqCst);
        match self.0.case {
            Case::Rejected(status, reason) => {
                let response = google_error(status, reason);
                if status == 429 {
                    return response.insert_header("Retry-After", "17");
                }
                response
            }
            Case::Applied(status) => {
                self.0.applied.store(true, Ordering::SeqCst);
                ResponseTemplate::new(status).set_body_json(json!({}))
            }
            Case::CollisionAfter => {
                self.0.applied.store(true, Ordering::SeqCst);
                google_error(503, "backendError")
            }
            Case::DeepDestination | Case::AncestorChanged => {
                self.0.applied.store(true, Ordering::SeqCst);
                ResponseTemplate::new(200).set_body_json(json!({}))
            }
            _ => panic!("unexpected write"),
        }
    }
}

fn writer(environment: Environment) -> DriveWriter {
    let credential = ServiceAccountCredential::from_json(&key_file("ignored")).unwrap();
    let roots = vec![DriveWriteRoot {
        drive_id: "drive".into(),
        folder_id: "root".into(),
    }];
    DriveWriter::service_account_in(credential, roots, environment).unwrap()
}

async fn mount_script(fake: &Fake, op: Op, case: Case) -> Arc<Script> {
    let script = Arc::new(Script::new(op, case));
    Mock::given(|request: &Request| request.url.path().starts_with("/drive/v3/"))
        .respond_with(Responder(script.clone()))
        .mount(&fake.server)
        .await;
    script
}

#[tokio::test]
async fn folder_creations_and_file_moves_reuse_the_same_parent_snapshot() {
    let fake = Fake::start().await;
    fake.tokens(2).await;
    let files: HashMap<_, _> = [
        snapshot("root", None, "root", Op::Create, 7),
        snapshot("destination", Some("root"), "title", Op::Create, 7),
        snapshot("source-1", Some("root"), "episode-1.mkv", Op::Move, 7),
        snapshot("source-2", Some("root"), "episode-2.mkv", Op::Move, 7),
    ]
    .into_iter()
    .map(|item| (item.id.clone(), resource(item)))
    .collect();
    let files = Arc::new(Mutex::new(files));
    let server = files.clone();
    Mock::given(|request: &Request| request.url.path().starts_with("/drive/v3/files"))
        .respond_with(move |request: &Request| {
            let mut files = server.lock().unwrap();
            let path = request.url.path();
            match (
                request.method.as_str(),
                path.strip_prefix("/drive/v3/files/"),
            ) {
                ("GET", Some(id)) => match files.get(id) {
                    Some(item) => ResponseTemplate::new(200).set_body_json(item),
                    None => google_error(404, "notFound"),
                },
                ("GET", None) => ResponseTemplate::new(200).set_body_json(json!({
                    "files": files.values().filter(|item| item["parents"] == json!(["destination"]))
                        .collect::<Vec<_>>()
                })),
                ("POST", None) => {
                    let payload: Value = serde_json::from_slice(&request.body).unwrap();
                    let id = payload["id"].as_str().unwrap();
                    let name = payload["name"].as_str().unwrap();
                    let parent = payload["parents"][0].as_str().unwrap();
                    let parent_item = files.get_mut(parent).unwrap();
                    let version = parent_item["version"]
                        .as_str()
                        .unwrap()
                        .parse::<u64>()
                        .unwrap();
                    parent_item["version"] = json!((version + 1).to_string());
                    let child = resource(snapshot(id, Some(parent), name, Op::Create, 1));
                    assert!(files.insert(id.into(), child).is_none());
                    ResponseTemplate::new(200).set_body_json(json!({"id": id}))
                }
                ("PATCH", Some(id)) => {
                    let payload: Value = serde_json::from_slice(&request.body).unwrap();
                    let query: HashMap<_, _> = request.url.query_pairs().collect();
                    let item = files.get_mut(id).unwrap();
                    let version = item["version"].as_str().unwrap().parse::<u64>().unwrap();
                    item["version"] = json!((version + 1).to_string());
                    item["name"] = payload["name"].clone();
                    item["parents"] = json!([query["addParents"]]);
                    ResponseTemplate::new(200).set_body_json(json!({"id": id}))
                }
                _ => panic!("unexpected request"),
            }
        })
        .mount(&fake.server)
        .await;
    let writer = writer(fake.environment());
    let mut destination = DriveWriteDestination {
        parent: destination_parent("root", "title"),
        name: String::new(),
    };
    for (folder_id, folder_name) in [("season-1", "Season 1"), ("season-2", "Season 2")] {
        destination.name = folder_name.into();
        assert_eq!(
            tokio::time::timeout(
                Duration::from_secs(10),
                writer.create_folder(folder_id, &destination),
            )
            .await
            .unwrap(),
            DriveWriteOutcome::AppliedAndConfirmed,
        );
    }
    for (file_id, file_name) in [("source-1", "episode-1.mkv"), ("source-2", "episode-2.mkv")] {
        destination.name = file_name.into();
        let source = snapshot(file_id, Some("root"), file_name, Op::Move, 7);
        assert_eq!(
            Op::Move.run_to(&writer, &source, &destination).await,
            DriveWriteOutcome::AppliedAndConfirmed,
        );
    }
    assert_eq!(files.lock().unwrap()["destination"]["version"], "9");
}

#[tokio::test]
async fn concurrent_source_edit_after_the_final_read_is_divergence() {
    let fake = Fake::start().await;
    fake.tokens(2).await;
    let script = mount_script(&fake, Op::Move, Case::Applied(200)).await;
    let pause = Arc::new(Pause::default());
    let mut environment = fake.environment();
    environment.before_dispatch = Some(pause.clone());
    let writer = writer(environment);
    // The pause is also used by token dispatch, so prime authentication first.
    writer.authenticate_for_test().await.unwrap();
    pause.armed.store(true, Ordering::SeqCst);
    let edit = async {
        tokio::time::timeout(Duration::from_secs(10), pause.reached.notified())
            .await
            .unwrap();
        script.source_version.fetch_add(1, Ordering::SeqCst);
        pause.release.notify_one();
    };
    let (outcome, ()) = tokio::join!(Op::Move.run(&writer), edit);
    assert_eq!(outcome, DriveWriteOutcome::Diverged { reason: None });
    assert_eq!(script.writes.load(Ordering::SeqCst), 1);
    let requests = fake.server.received_requests().await.unwrap();
    let mutation = requests
        .iter()
        .position(|request| request.method.as_str() == "PATCH")
        .unwrap();
    assert_eq!(requests[mutation - 1].method.as_str(), "GET");
    assert_eq!(requests[mutation - 1].url.path(), "/drive/v3/files/source");
}

#[tokio::test]
async fn successful_move_three_levels_below_root_uses_twelve_drive_calls() {
    let fake = Fake::start().await;
    fake.tokens(2).await;
    mount_script(&fake, Op::Move, Case::DeepDestination).await;
    let source = snapshot("source", Some("root"), "before.mkv", Op::Move, 7);
    let destination = DriveWriteDestination {
        parent: destination_parent("level-2", "destination"),
        name: "Café".into(),
    };
    assert_eq!(
        Op::Move
            .run_to(&writer(fake.environment()), &source, &destination)
            .await,
        DriveWriteOutcome::AppliedAndConfirmed,
    );
    let calls = fake.server.received_requests().await.unwrap();
    assert_eq!(calls.len(), 14);
    for folder in ["destination", "level-2", "level-1", "root"] {
        let path = format!("/drive/v3/files/{folder}");
        assert_eq!(
            calls.iter().filter(|call| call.url.path() == path).count(),
            2
        );
    }
    assert_eq!(
        calls
            .iter()
            .filter(|call| call.url.path() == "/token")
            .count(),
        2
    );
    assert_eq!(
        calls
            .iter()
            .filter(|call| call.url.path() == "/drive/v3/files")
            .count(),
        1
    );
}

#[tokio::test]
async fn move_confirmation_detects_a_destination_ancestor_leaving_the_root() {
    let fake = Fake::start().await;
    fake.tokens(2).await;
    let script = mount_script(&fake, Op::Move, Case::AncestorChanged).await;
    let source = snapshot("source", Some("root"), "before.mkv", Op::Move, 7);
    let destination = DriveWriteDestination {
        parent: destination_parent("level-2", "destination"),
        name: "Café".into(),
    };
    assert_eq!(
        Op::Move
            .run_to(&writer(fake.environment()), &source, &destination)
            .await,
        DriveWriteOutcome::Diverged {
            reason: Some(write_codes::DRIVE_WRITE_OUTSIDE_ROOT),
        },
    );
    assert_eq!(script.writes.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn lost_responses_are_reconciled_by_id_for_all_three_mutations() {
    for op in [Op::Create, Op::Copy, Op::Move] {
        let fake = Fake::start().await;
        fake.tokens(2).await;
        let script = Arc::new(Script::new(op, Case::Applied(200)));
        let server = script.clone();
        let mut environment = fake.environment();
        environment.api_base_url = raw_api(move |head| {
            let server = server.clone();
            async move {
                let mut line = head.lines().next().unwrap().split_whitespace();
                let method = line.next().unwrap();
                let path = line.next().unwrap().split('?').next().unwrap();
                if method == "GET" {
                    return match server.read(path) {
                        Some(value) => raw_reply("200 OK", &value.to_string()),
                        None => raw_reply("404 Not Found", "{}"),
                    };
                }
                assert!(matches!(method, "PATCH" | "POST"));
                server.applied.store(true, Ordering::SeqCst);
                server.writes.fetch_add(1, Ordering::SeqCst);
                String::new()
            }
        })
        .await;
        let writer = writer(environment);
        assert_eq!(
            op.run(&writer).await,
            DriveWriteOutcome::AppliedAndConfirmed
        );
        assert_eq!(
            op.run(&writer).await,
            DriveWriteOutcome::AlreadyInDesiredState
        );
        assert_eq!(script.writes.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test]
async fn only_the_three_exact_mutations_and_a_separate_write_token_are_used() {
    for op in [Op::Create, Op::Copy, Op::Move] {
        let fake = Fake::start().await;
        fake.tokens(2).await;
        let (method_expected, route, payload) = op.request();
        let case = if matches!(op, Op::Copy) {
            Case::Applied(409)
        } else {
            Case::Applied(200)
        };
        mount_script(&fake, op, case).await;
        let outcome = if matches!(op, Op::Copy) {
            DriveWriteOutcome::AlreadyInDesiredState
        } else {
            DriveWriteOutcome::AppliedAndConfirmed
        };
        assert_eq!(op.run(&writer(fake.environment())).await, outcome);

        let requests = fake.server.received_requests().await.unwrap();
        let mut mutations = 0;
        for request in &requests {
            let method = request.method.as_str();
            let path = request.url.path();
            assert!(!path.contains("permissions"));
            if path == "/token" {
                continue;
            }
            let bearer = request
                .headers
                .get("authorization")
                .unwrap()
                .to_str()
                .unwrap();
            if method == "GET" {
                assert_eq!(bearer, "Bearer tok-1");
                continue;
            }
            mutations += 1;
            assert_eq!((method, path), (method_expected, route));
            assert_eq!(bearer, "Bearer tok-2");
            assert_eq!(
                serde_json::from_slice::<Value>(&request.body).unwrap(),
                payload
            );
            if matches!(op, Op::Move) {
                let query: std::collections::HashMap<_, _> = request.url.query_pairs().collect();
                assert_eq!(query["addParents"], "destination");
                assert_eq!(query["removeParents"], "root");
            }
        }
        assert_eq!(mutations, 1);
        for (request, scope) in fake
            .requests_to("/token")
            .await
            .iter()
            .zip([DriveScope::Readonly, DriveScope::Full])
        {
            let form = std::str::from_utf8(&request.body).unwrap();
            let jwt = form.split_once("&assertion=").unwrap().1;
            let claims = URL_SAFE_NO_PAD
                .decode(jwt.split('.').nth(1).unwrap())
                .unwrap();
            assert_eq!(
                serde_json::from_slice::<Value>(&claims).unwrap()["scope"],
                scope.url()
            );
        }
    }
}

#[tokio::test]
async fn preconditions_and_collisions_block_or_pause_writes() {
    for (case, outcome, writes) in [
        (
            Case::CollisionBefore,
            DriveWriteOutcome::refused(write_codes::DRIVE_WRITE_NAME_OCCUPIED),
            0,
        ),
        (
            Case::CollisionAfter,
            DriveWriteOutcome::Diverged {
                reason: Some(write_codes::DRIVE_WRITE_NAME_OCCUPIED),
            },
            1,
        ),
        (
            Case::Outside,
            DriveWriteOutcome::refused(write_codes::DRIVE_WRITE_OUTSIDE_ROOT),
            0,
        ),
        (
            Case::Shortcut,
            DriveWriteOutcome::refused(codes::DRIVE_SHORTCUT_NOT_FOLLOWED),
            0,
        ),
        (
            Case::SourceChanged,
            DriveWriteOutcome::Diverged { reason: None },
            0,
        ),
    ] {
        let fake = Fake::start().await;
        fake.tokens(1 + u64::from(writes != 0 || matches!(case, Case::SourceChanged)))
            .await;
        let script = mount_script(&fake, Op::Move, case).await;
        assert_eq!(Op::Move.run(&writer(fake.environment())).await, outcome);
        assert_eq!(script.writes.load(Ordering::SeqCst), writes);
    }
}

#[tokio::test]
async fn quota_and_unavailability_set_backoff_without_replaying_the_mutation() {
    for (status, reason, outcome, wait) in [
        (
            403,
            "insufficientFilePermissions",
            DriveWriteOutcome::refused(codes::DRIVE_PERMISSION_DENIED),
            0,
        ),
        (
            403,
            "storageQuotaExceeded",
            DriveWriteOutcome::refused(write_codes::DRIVE_WRITE_STORAGE_QUOTA),
            0,
        ),
        (
            403,
            "userRateLimitExceeded",
            DriveWriteOutcome::Refused {
                code: codes::DRIVE_RATE_LIMITED,
                retry_after: Some(Duration::from_millis(1250)),
            },
            1250,
        ),
        (
            429,
            "rateLimitExceeded",
            DriveWriteOutcome::Refused {
                code: codes::DRIVE_RATE_LIMITED,
                retry_after: Some(Duration::from_secs(17)),
            },
            17_000,
        ),
        (
            503,
            "backendError",
            DriveWriteOutcome::PreviousStateIntact,
            1250,
        ),
    ] {
        let fake = Fake::start().await;
        fake.tokens(2).await;
        let script = mount_script(&fake, Op::Move, Case::Rejected(status, reason)).await;
        let writer = writer(fake.environment());
        assert_eq!(Op::Move.run(&writer).await, outcome);
        assert_eq!(script.writes.load(Ordering::SeqCst), 1);
        if wait != 0 {
            Op::Move.run(&writer).await;
            assert_eq!(
                fake.clock.sleeps.lock().unwrap().as_slice(),
                &[Duration::from_millis(wait)]
            );
        }
    }
}

#[tokio::test]
async fn retiring_the_writer_while_dispatch_is_paused_blocks_the_mutation() {
    let fake = Fake::start().await;
    fake.tokens(2).await;
    let script = mount_script(&fake, Op::Move, Case::Applied(200)).await;
    let pause = Arc::new(Pause::default());
    let mut write_environment = fake.environment();
    write_environment.before_dispatch = Some(pause.clone());
    let writer = writer(write_environment);
    writer.authenticate_for_test().await.unwrap();
    pause.armed.store(true, Ordering::SeqCst);
    let write = Op::Move.run(&writer);
    let disable = async {
        tokio::time::timeout(Duration::from_secs(10), pause.reached.notified())
            .await
            .unwrap();
        writer.retire();
        pause.release.notify_one();
    };
    let (outcome, ()) = tokio::join!(write, disable);
    assert_eq!(
        outcome,
        DriveWriteOutcome::refused(codes::DRIVE_CREDENTIAL_INVALID)
    );
    assert_eq!(script.writes.load(Ordering::SeqCst), 0);
}
