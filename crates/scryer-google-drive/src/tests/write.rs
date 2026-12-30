use std::collections::HashMap;
use std::future::{Future, pending, poll_fn};
use std::pin::pin;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::Poll;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::{Value, json};
use tokio::sync::Notify;
use wiremock::matchers::{method, path};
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
    RateLimitedUntil(&'static str),
    CollisionBefore,
    CollisionAfter(u16),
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
    copy_version: AtomicU64,
    applied: AtomicBool,
    edited: AtomicBool,
}

impl Script {
    fn new(op: Op, case: Case) -> Self {
        Self {
            op,
            case,
            writes: AtomicUsize::new(0),
            source_version: AtomicU64::new(7),
            copy_version: AtomicU64::new(1),
            applied: AtomicBool::new(false),
            edited: AtomicBool::new(false),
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
                    || applied && matches!(self.case, Case::CollisionAfter(_));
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
            "/generated" if applied && matches!(self.op, Op::Copy) => snapshot(
                "generated",
                Some("destination"),
                "Café",
                Op::Copy,
                self.copy_version.load(Ordering::SeqCst),
            ),
            "/generated" if applied => {
                snapshot("generated", Some("destination"), "Café", self.op, 1)
            }
            _ => return None,
        };
        let mut value = resource(value);
        if path == "/drive/v3/files/source" && self.edited.load(Ordering::SeqCst) {
            value["md5Checksum"] = json!("ffffffffffffffffffffffffffffffff");
        }
        Some(value)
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
            Case::RateLimitedUntil(date) => {
                google_error(429, "rateLimitExceeded").insert_header("Retry-After", date)
            }
            Case::Applied(status) => {
                self.0.applied.store(true, Ordering::SeqCst);
                ResponseTemplate::new(status).set_body_json(json!({}))
            }
            Case::CollisionAfter(status) => {
                self.0.applied.store(true, Ordering::SeqCst);
                ResponseTemplate::new(status).set_body_json(json!({}))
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
        script.edited.store(true, Ordering::SeqCst);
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
async fn successful_move_three_levels_below_root_uses_thirteen_drive_calls() {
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
    assert_eq!(calls.len(), 15);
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
        2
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
async fn an_applied_write_with_a_new_homonym_pauses_the_caller() {
    for status in [200, 201, 409, 503] {
        for op in [Op::Copy, Op::Move] {
            let fake = Fake::start().await;
            fake.tokens(2).await;
            let script = mount_script(&fake, op, Case::CollisionAfter(status)).await;
            let writer = writer(fake.environment());
            let duplicate = DriveWriteOutcome::AppliedWithDuplicateName {
                code: write_codes::DRIVE_WRITE_APPLIED_NAME_DUPLICATE,
            };
            assert_eq!(op.run(&writer).await, duplicate, "mutation status {status}");
            assert_eq!(
                op.run(&writer).await,
                duplicate,
                "reconciling status {status}"
            );
            assert_eq!(script.writes.load(Ordering::SeqCst), 1);
        }
    }
}

#[tokio::test]
async fn invalid_sources_never_dispatch_a_write() {
    let outside = DriveWriteOutcome::refused(write_codes::DRIVE_WRITE_OUTSIDE_ROOT);
    for (case, op, expected) in [
        ("outside", Op::Move, outside),
        ("unconfigured drive", Op::Copy, outside),
        ("configured root", Op::Move, outside),
        ("folder inside itself", Op::Move, outside),
        (
            "multiple parents",
            Op::Move,
            DriveWriteOutcome::Diverged { reason: None },
        ),
        (
            "trashed",
            Op::Move,
            DriveWriteOutcome::Diverged { reason: None },
        ),
        (
            "shortcut",
            Op::Move,
            DriveWriteOutcome::refused(codes::DRIVE_SHORTCUT_NOT_FOLLOWED),
        ),
        (
            "missing capability",
            Op::Move,
            DriveWriteOutcome::refused(write_codes::DRIVE_WRITE_CAPABILITY_MISSING),
        ),
    ] {
        let fake = Fake::start().await;
        // These two are refused before the write token is requested.
        let refused_early = matches!(case, "configured root" | "folder inside itself");
        fake.tokens(if refused_early { 1 } else { 2 }).await;
        let mut source = snapshot("source", Some("root"), "before.mkv", Op::Move, 7);
        let mut destination = DriveWriteDestination {
            parent: destination_parent("root", "destination"),
            name: "Café".into(),
        };
        match case {
            "outside" => source.parent_id = Some("outside".into()),
            "unconfigured drive" => {
                source.drive_id = "other-drive".into();
                source.parent_id = Some("other-root".into());
                let mut parent = snapshot("other-root", None, "other-root", Op::Create, 7);
                parent.drive_id.clone_from(&source.drive_id);
                mount_item(&fake, resource(parent)).await;
            }
            "configured root" => source = snapshot("root", None, "root", Op::Create, 7),
            "folder inside itself" => {
                source = snapshot("source", Some("root"), "folder", Op::Create, 7);
                destination.parent.parent_id = Some("source".into());
                mount_item(
                    &fake,
                    resource(snapshot(
                        "destination",
                        Some("source"),
                        "destination",
                        Op::Create,
                        7,
                    )),
                )
                .await;
            }
            "shortcut" => source.mime_type = "application/vnd.google-apps.shortcut".into(),
            _ => {}
        }
        let mut item = json!({
            "id": source.id, "name": source.name, "mimeType": source.mime_type,
            "parents": source.parent_id.iter().collect::<Vec<_>>(), "driveId": source.drive_id,
            "version": source.version.to_string(), "size": source.size.map(|size| size.to_string()),
            "md5Checksum": source.md5, "trashed": case == "trashed",
            "capabilities": {"canRename": true, "canMoveItemWithinDrive": case != "missing capability", "canCopy": true}
        });
        if case == "multiple parents" {
            item["parents"] = json!(["root", "other"]);
        }
        mount_item(&fake, item).await;
        let script = mount_script(&fake, op, Case::Applied(200)).await;
        assert_eq!(
            op.run_to(&writer(fake.environment()), &source, &destination)
                .await,
            expected,
            "{case}",
        );
        assert_eq!(script.writes.load(Ordering::SeqCst), 0, "{case}");
    }
}

async fn mount_item(fake: &Fake, item: Value) {
    let id = item["id"].as_str().unwrap();
    Mock::given(method("GET"))
        .and(path(format!("/drive/v3/files/{id}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(item))
        .mount(&fake.server)
        .await;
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
            DriveWriteOutcome::AwaitingConfirmation {
                code: write_codes::DRIVE_WRITE_NOT_YET_CONFIRMED,
            },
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
async fn retry_after_http_date_sets_the_write_cooldown() {
    let fake = Fake::start().await;
    fake.tokens(2).await;
    let script = mount_script(
        &fake,
        Op::Move,
        Case::RateLimitedUntil("Tue, 14 Nov 2023 22:13:37 GMT"),
    )
    .await;
    let writer = writer(fake.environment());
    assert_eq!(
        Op::Move.run(&writer).await,
        DriveWriteOutcome::Refused {
            code: codes::DRIVE_RATE_LIMITED,
            retry_after: Some(Duration::from_secs(17)),
        },
    );
    assert_eq!(script.writes.load(Ordering::SeqCst), 1);
    Op::Move.run(&writer).await;
    assert_eq!(script.writes.load(Ordering::SeqCst), 2);
    assert_eq!(
        fake.clock.sleeps.lock().unwrap().as_slice(),
        &[Duration::from_secs(17)]
    );
}

#[tokio::test]
async fn a_success_reply_without_a_visible_effect_requires_the_same_intent() {
    let fake = Fake::start().await;
    fake.tokens(2).await;
    let script = mount_script(&fake, Op::Move, Case::Rejected(200, "")).await;
    let writer = writer(fake.environment());
    assert_eq!(
        Op::Move.run(&writer).await,
        DriveWriteOutcome::AwaitingConfirmation {
            code: write_codes::DRIVE_WRITE_NOT_YET_CONFIRMED,
        },
    );
    script.applied.store(true, Ordering::SeqCst);
    assert_eq!(
        Op::Move.run(&writer).await,
        DriveWriteOutcome::AlreadyInDesiredState
    );
    assert_eq!(script.writes.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn write_401_refuses_without_replay_and_renews_on_the_next_intent() {
    let fake = Fake::start().await;
    fake.tokens(3).await;
    let script = mount_script(&fake, Op::Move, Case::Rejected(401, "authError")).await;
    let writer = writer(fake.environment());
    let refused = DriveWriteOutcome::refused(codes::DRIVE_AUTH_FAILED);
    assert_eq!(Op::Move.run(&writer).await, refused);
    assert_eq!(script.writes.load(Ordering::SeqCst), 1);
    assert_eq!(fake.requests_to("/token").await.len(), 2);
    assert_eq!(Op::Move.run(&writer).await, refused);

    let requests = fake.requests_to("/drive/v3/files/source").await;
    let tokens: Vec<_> = requests
        .iter()
        .filter(|request| request.method.as_str() == "PATCH")
        .map(|request| request.headers["authorization"].to_str().unwrap())
        .collect();
    assert_eq!(tokens, ["Bearer tok-2", "Bearer tok-3"]);
}

#[tokio::test]
async fn copy_accepts_a_409_and_a_copy_version_that_advances_independently() {
    let fake = Fake::start().await;
    fake.tokens(2).await;
    let script = mount_script(&fake, Op::Copy, Case::Applied(409)).await;
    let writer = writer(fake.environment());
    script.copy_version.store(2, Ordering::SeqCst);
    assert_eq!(
        Op::Copy.run(&writer).await,
        DriveWriteOutcome::AlreadyInDesiredState
    );
    script.copy_version.store(3, Ordering::SeqCst);
    assert_eq!(
        Op::Copy.run(&writer).await,
        DriveWriteOutcome::AlreadyInDesiredState
    );
    assert_eq!(script.source_version.load(Ordering::SeqCst), 7);
    assert_eq!(script.writes.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_contending_write_waits_and_reconciles_the_same_intent() {
    let fake = Fake::start().await;
    fake.tokens(2).await;
    let script = mount_script(&fake, Op::Move, Case::Applied(200)).await;
    let pause = Arc::new(Pause::default());
    let mut environment = fake.environment();
    environment.before_dispatch = Some(pause.clone());
    let writer = writer(environment);
    writer.authenticate_for_test().await.unwrap();
    pause.armed.store(true, Ordering::SeqCst);

    let contender = async {
        tokio::time::timeout(Duration::from_secs(10), pause.reached.notified())
            .await
            .unwrap();
        let mut waiting = pin!(Op::Move.run(&writer));
        let waits = poll_fn(|cx| Poll::Ready(waiting.as_mut().poll(cx).is_pending())).await;
        assert!(
            waits,
            "the contender returned while the first write held the lock"
        );
        pause.armed.store(false, Ordering::SeqCst);
        pause.release.notify_one();
        waiting.await
    };
    let (first, second) = tokio::join!(Op::Move.run(&writer), contender);
    assert_eq!(first, DriveWriteOutcome::AppliedAndConfirmed);
    assert_eq!(second, DriveWriteOutcome::AlreadyInDesiredState);
    assert_eq!(script.writes.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn confirmation_timeout_leaves_the_intent_pending_with_a_code() {
    let fake = Fake::start().await;
    fake.tokens(2).await;
    let script = Arc::new(Script::new(Op::Move, Case::Applied(200)));
    let reached = Arc::new(Notify::new());
    let mut environment = fake.environment();
    let server = script.clone();
    let proof_read = reached.clone();
    environment.api_base_url = raw_api(move |head| {
        let server = server.clone();
        let proof_read = proof_read.clone();
        async move {
            let (method, path) = request_line(&head);
            if method == "PATCH" {
                server.writes.fetch_add(1, Ordering::SeqCst);
                server.applied.store(true, Ordering::SeqCst);
                return raw_reply("200 OK", "{}");
            }
            if path == "/drive/v3/files/source" && server.applied.load(Ordering::SeqCst) {
                proof_read.notify_one();
                return pending().await;
            }
            scripted_read(&server, path)
        }
    })
    .await;
    let writer = writer(environment);
    let source = snapshot("source", Some("root"), "before.mkv", Op::Move, 7);
    let destination = DriveWriteDestination {
        parent: destination_parent("root", "destination"),
        name: "Café".into(),
    };
    let expire_proof = async {
        tokio::time::timeout(Duration::from_secs(10), reached.notified())
            .await
            .unwrap();
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(61)).await;
    };
    let (outcome, ()) = tokio::join!(
        tokio::time::timeout(
            Duration::from_secs(120),
            writer.move_and_rename(&source, &destination)
        ),
        expire_proof,
    );
    assert_eq!(
        outcome.unwrap(),
        DriveWriteOutcome::AwaitingConfirmation {
            code: write_codes::DRIVE_WRITE_CONFIRMATION_TIMEOUT,
        },
    );
    assert_eq!(script.writes.load(Ordering::SeqCst), 1);
}

fn request_line(head: &str) -> (&str, &str) {
    let mut line = head.lines().next().unwrap().split_whitespace();
    let method = line.next().unwrap();
    let path = line.next().unwrap().split('?').next().unwrap();
    (method, path)
}

fn scripted_read(script: &Script, path: &str) -> String {
    match script.read(path) {
        Some(value) => raw_reply("200 OK", &value.to_string()),
        None => raw_reply("404 Not Found", "{}"),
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

#[tokio::test]
async fn retiring_after_dispatch_keeps_read_only_confirmation_available() {
    for applied in [false, true] {
        let fake = Fake::start().await;
        fake.tokens(2).await;
        let script = Arc::new(Script::new(Op::Move, Case::Applied(200)));
        let reached = Arc::new(Notify::new());
        let mut environment = fake.environment();
        let server = script.clone();
        let mutation = reached.clone();
        environment.api_base_url = raw_api(move |head| {
            let server = server.clone();
            let mutation = mutation.clone();
            async move {
                let (method, path) = request_line(&head);
                if method == "PATCH" {
                    server.writes.fetch_add(1, Ordering::SeqCst);
                    server.applied.store(applied, Ordering::SeqCst);
                    mutation.notify_one();
                    return pending().await;
                }
                scripted_read(&server, path)
            }
        })
        .await;
        let writer = writer(environment);
        let retire = async {
            tokio::time::timeout(Duration::from_secs(10), reached.notified())
                .await
                .unwrap();
            writer.retire();
        };
        let (outcome, ()) = tokio::join!(Op::Move.run(&writer), retire);
        let expected = if applied {
            DriveWriteOutcome::AppliedAndConfirmed
        } else {
            DriveWriteOutcome::AwaitingConfirmation {
                code: write_codes::DRIVE_WRITE_NOT_YET_CONFIRMED,
            }
        };
        assert_eq!(outcome, expected);
        assert_eq!(
            Op::Move.run(&writer).await,
            DriveWriteOutcome::refused(codes::DRIVE_CREDENTIAL_INVALID),
        );
        assert_eq!(script.writes.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test]
async fn inspecting_a_move_reads_only_the_file_even_after_writer_retirement() {
    use crate::DriveMoveInspection;

    tokio::time::timeout(Duration::from_secs(15), async {
        let fake = Fake::start().await;
        fake.tokens(1).await;
        let script = mount_script(&fake, Op::Move, Case::Applied(200)).await;
        let reader = fake.client();
        let writer = writer(fake.environment());
        writer.retire();
        let source = snapshot("source", Some("root"), "before.mkv", Op::Move, 7);
        let destination = DriveWriteDestination {
            parent: destination_parent("root", "destination"),
            name: "Café".into(),
        };
        assert!(
            matches!(reader.inspect_move(&source, &destination).await.unwrap(),
            DriveMoveInspection::Before(item) if item.version == Some(7))
        );
        script.applied.store(true, Ordering::SeqCst);
        assert!(
            matches!(reader.inspect_move(&source, &destination).await.unwrap(),
            DriveMoveInspection::After(item) if item.version == Some(8))
        );
        script.source_version.store(8, Ordering::SeqCst);
        assert!(
            matches!(reader.inspect_move(&source, &destination).await.unwrap(),
            DriveMoveInspection::After(item) if item.version == Some(9))
        );
        let calls = fake.requests_to("/drive/v3/files/source").await;
        assert_eq!(calls.len(), 3);
        assert!(calls.iter().all(|call| call.method.as_str() == "GET"));
        assert_eq!(script.writes.load(Ordering::SeqCst), 0);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn inspecting_a_move_diverges_at_the_next_version_if_metadata_differs() {
    use crate::DriveMoveInspection;

    tokio::time::timeout(Duration::from_secs(15), async {
        let fake = Fake::start().await;
        fake.tokens(1).await;
        let source = snapshot("source", Some("root"), "before.mkv", Op::Move, 7);
        let destination = DriveWriteDestination {
            parent: destination_parent("root", "destination"),
            name: "Café".into(),
        };
        let reader = fake.client();
        for (name, parent, trashed) in [
            ("other.mkv", "destination", false),
            ("Café", "other-parent", false),
            ("Café", "destination", true),
        ] {
            let mut item = resource(snapshot("source", Some(parent), name, Op::Move, 8));
            item["trashed"] = json!(trashed);
            let response = Mock::given(method("GET"))
                .and(path("/drive/v3/files/source"))
                .respond_with(ResponseTemplate::new(200).set_body_json(item))
                .expect(1)
                .mount_as_scoped(&fake.server)
                .await;
            let inspection = reader.inspect_move(&source, &destination).await.unwrap();
            assert!(
                matches!(inspection, DriveMoveInspection::Diverged(item)
                if item.version == Some(8)),
                "{name} {parent} trashed={trashed}"
            );
            drop(response);
        }
        let calls = fake.requests_to("/drive/v3/files/source").await;
        assert_eq!(calls.len(), 3);
        assert!(calls.iter().all(|call| call.method.as_str() == "GET"));
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn dispatch_makes_one_attempt_and_leaves_proof_to_the_reader() {
    use crate::{DriveMoveDispatch, DriveMoveInspection};

    tokio::time::timeout(Duration::from_secs(30), async {
        for (case, status) in [
            (Case::Applied(200), 200),
            (Case::Applied(503), 503),
            (Case::Rejected(429, "rateLimitExceeded"), 429),
            (Case::Rejected(400, "badRequest"), 400),
        ] {
            let fake = Fake::start().await;
            fake.tokens(3).await;
            let script = mount_script(&fake, Op::Move, case).await;
            let writer = writer(fake.environment());
            let source = snapshot("source", Some("root"), "before.mkv", Op::Move, 7);
            let destination = DriveWriteDestination {
                parent: destination_parent("root", "destination"),
                name: "Café".into(),
            };
            let prepared = writer.prepare_move(&source, &destination).await.unwrap();
            assert_eq!(script.writes.load(Ordering::SeqCst), 0);
            let outcome = prepared.dispatch().await;
            match status {
                200 => {
                    assert!(matches!(outcome, DriveMoveDispatch::Accepted));
                    // The first read can lag behind an accepted mutation.
                    script.applied.store(false, Ordering::SeqCst);
                }
                503 => assert!(matches!(outcome, DriveMoveDispatch::Uncertain)),
                429 => assert!(matches!(outcome, DriveMoveDispatch::Rejected(
                    DriveWriteOutcome::Refused { retry_after: Some(delay), .. }
                ) if delay == Duration::from_secs(17))),
                _ => assert!(matches!(outcome, DriveMoveDispatch::Rejected(_))),
            }
            let inspection = fake
                .client()
                .inspect_move(&source, &destination)
                .await
                .unwrap();
            if status == 503 {
                assert!(matches!(inspection, DriveMoveInspection::After(_)));
            } else {
                assert!(matches!(inspection, DriveMoveInspection::Before(_)));
            }
            assert_eq!(script.writes.load(Ordering::SeqCst), 1);
            let calls = fake.requests_to("/drive/v3/files/source").await;
            let patch = calls
                .iter()
                .find(|call| call.method.as_str() == "PATCH")
                .unwrap();
            assert!(!patch.headers.contains_key("if-match"));
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn prepared_folder_dispatch_reuses_the_supplied_id_on_conflict() {
    tokio::time::timeout(Duration::from_secs(15), async {
        let fake = Fake::start().await;
        fake.tokens(3).await;
        Mock::given(method("GET"))
            .and(path("/drive/v3/files/generateIds"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"ids":["generated"]})))
            .expect(1)
            .mount(&fake.server)
            .await;
        let script = mount_script(&fake, Op::Create, Case::Applied(409)).await;
        let writer = writer(fake.environment());
        let destination = DriveWriteDestination {
            parent: destination_parent("root", "destination"),
            name: "Café".into(),
        };
        let id = writer.generate_folder_id().await.unwrap();
        assert_eq!(id, "generated");
        let prepared = writer
            .prepare_create_folder(&id, &destination)
            .await
            .unwrap();
        assert_eq!(script.writes.load(Ordering::SeqCst), 0);
        assert_eq!(
            prepared.dispatch().await,
            crate::DriveMoveDispatch::Accepted
        );
        let item = fake.client().get_item("generated").await.unwrap();
        assert_eq!(item.id, "generated");
        assert_eq!(item.parents, ["destination"]);
        assert_eq!(item.name, "Café");
        assert_eq!(item.kind(), crate::DriveItemKind::Folder);
        assert_eq!(script.writes.load(Ordering::SeqCst), 1);
        assert!(
            fake.server
                .received_requests()
                .await
                .unwrap()
                .iter()
                .all(|call| {
                    !call.url.path().starts_with("/drive/")
                        || call.method.as_str() == "GET"
                        || (call.method.as_str() == "POST" && call.url.path() == "/drive/v3/files")
                })
        );
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn prepared_folder_does_not_adopt_an_unrelated_homonym() {
    tokio::time::timeout(Duration::from_secs(15), async {
        let fake = Fake::start().await;
        fake.tokens(1).await;
        let script = mount_script(&fake, Op::Create, Case::CollisionBefore).await;
        let writer = writer(fake.environment());
        let destination = DriveWriteDestination {
            parent: destination_parent("root", "destination"),
            name: "Café".into(),
        };
        assert!(matches!(
            writer
                .prepare_create_folder("generated", &destination)
                .await,
            Err(DriveWriteOutcome::Refused {
                code: write_codes::DRIVE_WRITE_NAME_OCCUPIED,
                ..
            })
        ));
        assert_eq!(script.writes.load(Ordering::SeqCst), 0);
        assert!(
            fake.server
                .received_requests()
                .await
                .unwrap()
                .iter()
                .all(|call| {
                    !call.url.path().starts_with("/drive/") || call.method.as_str() == "GET"
                })
        );
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn retired_or_expired_move_receipt_never_dispatches() {
    use crate::DriveMoveDispatch;

    tokio::time::timeout(Duration::from_secs(60), async {
        let fake = Fake::start().await;
        fake.tokens(4).await;
        let script = mount_script(&fake, Op::Move, Case::Applied(200)).await;
        let source = snapshot("source", Some("root"), "before.mkv", Op::Move, 7);
        let destination = DriveWriteDestination {
            parent: destination_parent("root", "destination"),
            name: "Café".into(),
        };
        let retired_writer = writer(fake.environment());
        let pending = retired_writer
            .prepare_move(&source, &destination)
            .await
            .unwrap();
        retired_writer.retire();
        assert_eq!(pending.dispatch().await, DriveMoveDispatch::NotSent);

        let expired_writer = writer(fake.environment());
        let pending = expired_writer
            .prepare_move(&source, &destination)
            .await
            .unwrap();
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(15)).await;
        assert_eq!(pending.dispatch().await, DriveMoveDispatch::Expired);
        tokio::time::resume();
        assert_eq!(script.writes.load(Ordering::SeqCst), 0);
        assert!(!script.applied.load(Ordering::SeqCst));
        let calls = fake.requests_to("/drive/v3/files/source").await;
        assert!(calls.iter().all(|call| call.method.as_str() == "GET"));
    })
    .await
    .unwrap();
}
