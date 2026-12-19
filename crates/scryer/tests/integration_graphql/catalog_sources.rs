//! Catalog sources through GraphQL: management, syncs by URL and by upload,
//! coded refusals, permissions, events, and the source URL staying secret.

use super::*;
use async_graphql::{Request, UploadValue, Variables};
use scryer_application::catalog_sources::{
    CatalogSourcesRuntime, DomainCatalogSourceEvents, FetchLimits, HttpCatalogListFetcher,
    SyncLimits, SystemCatalogClock,
};
use scryer_application::testing::AppUseCaseTestExt;
use scryer_application::{TotpCredentialRecord, TotpRepository, UserRepository};
use scryer_domain::{
    AppPermission, AppPermissionMask, DomainEvent, DomainEventFilter, DomainEventPayload,
    DomainEventType, User,
};
use scryer_infrastructure_identity::users::totp_store::TotpStore;
use scryer_infrastructure_library::catalog_local_facts::CatalogLocalFactsStore;
use scryer_infrastructure_library::catalog_sources::{CatalogSourceStore, KeyedSourceUrlCipher};
use scryer_interface::context::{InteractiveSession, MfaVerification};
use std::fmt::Write as _;
use std::sync::{Arc, Mutex};
use tracing_subscriber::layer::SubscriberExt;

const USER: &str = "synthuser";
const PASS: &str = "synthpass";

const UPLOAD: &str = "mutation($id: ID!, $file: CatalogListUpload!) { \
    uploadCatalogSource(id: $id, file: $file) { sourceId snapshotId generation status } }";

const SOURCE_FIELDS: &str = "id name origin hasUrl enabled syncIntervalSeconds nextSyncAt \
    lastSyncAt lastSyncOutcome lastSyncReason lastSyncGeneration lastSyncEntriesAccepted \
    lastSyncEntriesRejected archivedAt createdAt updatedAt";
const SNAPSHOT_FIELDS: &str = "id sourceId generation status trigger failureReason entriesRead \
    entriesAccepted entriesRejected duplicateEntries bytesRead rejections { code count } \
    startedAt completedAt activatedAt supersededAt";

/// A synthetic list of `count` films whose stream URLs carry the source's
/// credentials in their path.
fn films(count: usize) -> String {
    let mut list = String::from("#EXTM3U\n");
    for n in 1..=count {
        let _ = write!(
            list,
            "#EXTINF:-1 group-title=\"Movies\",Fixture Film {n} (2001)\n\
             http://example.invalid/movie/{USER}/{PASS}/{n}.mkv\n"
        );
    }
    list
}

/// Records the fields of every event and span the application crates emit.
#[derive(Clone, Default)]
struct CapturedLogs(Arc<Mutex<String>>);

struct FieldWriter<'a>(&'a mut String);

impl tracing::field::Visit for FieldWriter<'_> {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        let _ = write!(self.0, "{}={value:?} ", field.name());
    }
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for CapturedLogs {
    fn on_new_span(
        &self,
        attrs: &tracing::span::Attributes<'_>,
        _id: &tracing::span::Id,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        if attrs.metadata().target().starts_with("scryer") {
            attrs.record(&mut FieldWriter(&mut self.0.lock().unwrap()));
        }
    }

    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        if event.metadata().target().starts_with("scryer") {
            event.record(&mut FieldWriter(&mut self.0.lock().unwrap()));
        }
    }
}

struct Harness {
    ctx: TestContext,
    app: scryer_application::AppUseCase,
    schema: scryer_interface::context::ApiSchema,
    actor: User,
    list_server: crate::common::GatedHttpServer,
    /// Every response the schema gave, as JSON, for the secrecy checks.
    transcript: Mutex<String>,
}

impl Harness {
    /// A test app whose catalog source runtime may fetch only from its list
    /// server, which serves `list` once its gate is open.
    async fn new(list: String, open: bool) -> Self {
        Self::with_limits(list, open, SyncLimits::default()).await
    }

    /// As [`Harness::new`], with the sync limits given.
    async fn with_limits(list: String, open: bool, limits: SyncLimits) -> Self {
        let ctx = TestContext::new().await;
        let list_server = crate::common::GatedHttpServer::start(list, open).await;
        let port = list_server
            .uri()
            .rsplit(':')
            .next()
            .and_then(|port| port.parse::<u16>().ok())
            .expect("list server port");
        let events = Arc::new(DomainCatalogSourceEvents::new());
        let runtime = Arc::new(
            CatalogSourcesRuntime::with_sync_limits(
                Arc::new(CatalogSourceStore::new(ctx.db.datastore())),
                Arc::new(KeyedSourceUrlCipher::new(ctx.db.encryption_key_state())),
                Arc::new(HttpCatalogListFetcher::for_fixture_ports(
                    FetchLimits::default(),
                    &[port],
                )),
                events.clone(),
                Arc::new(SystemCatalogClock),
                Arc::new(CatalogLocalFactsStore::new(ctx.db.datastore())),
                limits,
            )
            .with_domain_events(events),
        );
        let app = ctx
            .app
            .with_test_overrides(|builder| builder.with_catalog_sources(runtime));
        app.recover_catalog_sources()
            .await
            .expect("catalog source recovery");
        let schema = scryer_interface::build_schema(app.clone(), ctx.auth_runtime.clone());
        let mut actor = User::new_admin("catalog-operator");
        actor.authorization.app = AppPermissionMask::ALL;
        actor.authorization.loaded = true;
        ctx.users.create(actor.clone()).await.unwrap();
        Self {
            ctx,
            app,
            schema,
            actor,
            list_server,
            transcript: Mutex::new(String::new()),
        }
    }

    fn source_url(&self) -> String {
        format!(
            "{}/get.php?username={USER}&password={PASS}&type=m3u_plus",
            self.list_server.uri()
        )
    }

    async fn execute(&self, request: Request) -> async_graphql::Response {
        let response = self.schema.execute(request).await;
        self.transcript
            .lock()
            .unwrap()
            .push_str(&serde_json::to_string(&response).unwrap());
        response
    }

    fn request(&self, query: &str, variables: Value) -> Request {
        Request::new(query)
            .variables(Variables::from_json(variables))
            .data(self.actor.clone())
            .data(InteractiveSession)
            .data(MfaVerification {
                step_up_verified_until: Some(i64::MAX),
                ..Default::default()
            })
    }

    /// The data of a query that must succeed, as JSON.
    async fn data(&self, query: &str, variables: Value) -> Value {
        let response = self.execute(self.request(query, variables)).await;
        assert!(response.errors.is_empty(), "{:?}", response.errors);
        response.data.into_json().unwrap()
    }

    /// The extensions of the only error of a query that must fail.
    async fn refusal(&self, query: &str, variables: Value) -> Value {
        refusal_of(self.execute(self.request(query, variables)).await)
    }

    async fn create(&self, input: Value) -> Value {
        self.data(
            &format!(
                "mutation($input: CreateCatalogSourceInput!) {{ \
                 createCatalogSource(input: $input) {{ {SOURCE_FIELDS} }} }}"
            ),
            json!({ "input": input }),
        )
        .await["createCatalogSource"]
            .clone()
    }

    async fn upload(&self, source_id: &str, list: &str) -> async_graphql::Response {
        let mut request = self.request(UPLOAD, json!({ "id": source_id, "file": null }));
        request.set_upload(
            "variables.file",
            UploadValue {
                filename: "list.m3u".to_owned(),
                content_type: Some("audio/x-mpegurl".to_owned()),
                content: list.as_bytes().to_vec().into(),
            },
        );
        self.execute(request).await
    }

    /// Uploads `list` once the source's previous sync let go of it. A sync
    /// holds the source until its task ends, a little after its snapshot is
    /// final; the refusal of the upload is the signal that it still does.
    async fn upload_when_free(&self, source_id: &str, list: &str) -> Value {
        let accepted = Arc::new(Mutex::new(Value::Null));
        crate::common::wait_until(&format!("source {source_id} free to upload"), || {
            let accepted = accepted.clone();
            async move {
                let response = self.upload(source_id, list).await;
                if response.errors.is_empty() {
                    *accepted.lock().unwrap() =
                        response.data.into_json().unwrap()["uploadCatalogSource"].clone();
                    return true;
                }
                let refused = refusal_of(response);
                assert_eq!(refused["reason"], "CATALOG_SOURCE_SYNC_IN_PROGRESS");
                false
            }
        })
        .await;
        accepted.lock().unwrap().clone()
    }

    /// Posts an upload of `list` as a GraphQL multipart request to the HTTP
    /// endpoint, and returns its JSON response.
    async fn upload_over_http(&self, source_id: &str, list: &[u8]) -> Value {
        const BOUNDARY: &str = "catalog-list-boundary";
        let operations = json!({
            "query": UPLOAD,
            "variables": { "id": source_id, "file": null },
        });
        let mut body = Vec::new();
        for (name, value) in [
            ("operations", operations.to_string()),
            ("map", json!({ "0": ["variables.file"] }).to_string()),
        ] {
            body.extend_from_slice(
                format!(
                    "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n\
                     {value}\r\n"
                )
                .as_bytes(),
            );
        }
        body.extend_from_slice(
            format!(
                "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"0\"; \
                 filename=\"list.m3u\"\r\nContent-Type: audio/x-mpegurl\r\n\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(list);
        body.extend_from_slice(format!("\r\n--{BOUNDARY}--\r\n").as_bytes());
        let router = crate::common::graphql_router(
            self.app.clone(),
            self.schema.clone(),
            self.ctx.auth_runtime.clone(),
        );
        let request = axum::http::Request::builder()
            .method("POST")
            .uri("/graphql")
            .header(
                axum::http::header::CONTENT_TYPE,
                format!("multipart/form-data; boundary={BOUNDARY}"),
            )
            .body(axum::body::Body::from(body))
            .unwrap();
        let response = tower::ServiceExt::oneshot(router, request).await.unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    async fn snapshots(&self, source_id: &str, limit: i64, cursor: Option<&str>) -> Value {
        self.data(
            &format!(
                "query($id: ID!, $limit: Int, $cursor: String) {{ catalogSourceSnapshots(\
                 sourceId: $id, limit: $limit, cursor: $cursor) {{ items {{ {SNAPSHOT_FIELDS} }} \
                 nextCursor }} }}"
            ),
            json!({ "id": source_id, "limit": limit, "cursor": cursor }),
        )
        .await["catalogSourceSnapshots"]
            .clone()
    }

    /// Waits until the snapshot `snapshot_id` reaches `status`.
    async fn wait_for_snapshot(&self, source_id: &str, snapshot_id: &str, status: &str) -> Value {
        let found = Arc::new(Mutex::new(Value::Null));
        crate::common::wait_until(&format!("snapshot {snapshot_id} {status}"), || {
            let found = found.clone();
            async move {
                let page = self.snapshots(source_id, 100, None).await;
                let snapshot = page["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|item| item["id"] == snapshot_id)
                    .cloned();
                match snapshot {
                    Some(snapshot) if snapshot["status"] == status => {
                        *found.lock().unwrap() = snapshot;
                        true
                    }
                    _ => false,
                }
            }
        })
        .await;
        found.lock().unwrap().clone()
    }

    async fn catalog_events(&self) -> Vec<DomainEventPayload> {
        self.app
            .list_domain_events(
                &self.actor,
                &DomainEventFilter {
                    event_types: Some(vec![
                        DomainEventType::CatalogSourceChanged,
                        DomainEventType::CatalogSourceSnapshotActivated,
                        DomainEventType::CatalogSourceSyncFailed,
                    ]),
                    limit: 100,
                    ..Default::default()
                },
            )
            .await
            .expect("catalog source events")
            .into_iter()
            .map(|event| event.payload)
            .collect()
    }
}

fn refusal_of(response: async_graphql::Response) -> Value {
    assert_eq!(response.errors.len(), 1, "{response:?}");
    serde_json::to_value(&response.errors[0]).unwrap()["extensions"].clone()
}

fn started(response: async_graphql::Response, field: &str) -> Value {
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    response.data.into_json().unwrap()[field].clone()
}

#[tokio::test]
async fn catalog_sources_are_managed_synced_and_listed_through_graphql() {
    let logs = CapturedLogs::default();
    let _logs = tracing::subscriber::set_default(tracing_subscriber::registry().with(logs.clone()));
    let harness = Harness::new(films(2), true).await;
    let mut seen = String::new();

    let url_source = harness
        .create(json!({ "name": "Fixture source", "origin": "URL", "url": harness.source_url() }))
        .await;
    seen.push_str(&url_source.to_string());
    assert_eq!(url_source["origin"], "URL");
    assert_eq!(url_source["hasUrl"], true);
    assert_eq!(url_source["enabled"], true);
    assert_eq!(url_source["syncIntervalSeconds"], 86_400);
    let url_id = url_source["id"].as_str().unwrap().to_owned();

    let upload_source = harness
        .create(json!({ "name": "Upload source", "origin": "UPLOAD", "enabled": true }))
        .await;
    assert_eq!(upload_source["hasUrl"], false);
    assert_eq!(upload_source["enabled"], false);
    assert_eq!(upload_source["nextSyncAt"], Value::Null);
    let upload_id = upload_source["id"].as_str().unwrap().to_owned();

    // Coded refusals reach the client as codes.
    let create = format!(
        "mutation($input: CreateCatalogSourceInput!) {{ createCatalogSource(input: $input) \
         {{ {SOURCE_FIELDS} }} }}"
    );
    let taken = harness
        .refusal(
            &create,
            json!({ "input": { "name": "Fixture source", "origin": "UPLOAD" } }),
        )
        .await;
    assert_eq!(taken["code"], "VALIDATION_ERROR");
    assert_eq!(taken["reason"], "CATALOG_SOURCE_NAME_TAKEN");
    let invalid = harness
        .refusal(
            &create,
            json!({ "input": { "name": "Broken source", "origin": "URL", "url": "not a url" } }),
        )
        .await;
    assert_eq!(invalid["reason"], "CATALOG_SOURCE_URL_INVALID");
    let upload_with_url = harness
        .refusal(
            &create,
            json!({ "input": {
                "name": "Upload with url",
                "origin": "UPLOAD",
                "url": harness.source_url(),
            } }),
        )
        .await;
    assert_eq!(
        upload_with_url["reason"],
        "CATALOG_SOURCE_UPLOAD_HAS_NO_URL"
    );
    seen.push_str(&upload_with_url.to_string());

    // An edit without a URL keeps the stored one.
    let edited = harness
        .data(
            &format!(
                "mutation($input: UpdateCatalogSourceInput!) {{ \
                 updateCatalogSource(input: $input) {{ {SOURCE_FIELDS} }} }}"
            ),
            json!({ "input": {
                "id": url_id,
                "name": "Renamed source",
                "syncIntervalSeconds": 7_200,
                "enabled": true,
            } }),
        )
        .await["updateCatalogSource"]
        .clone();
    seen.push_str(&edited.to_string());
    assert_eq!(edited["name"], "Renamed source");
    assert_eq!(edited["syncIntervalSeconds"], 7_200);
    assert_eq!(edited["hasUrl"], true);

    // Pages by name, archived sources only when asked for.
    let list = format!(
        "query($limit: Int, $cursor: String, $all: Boolean) {{ catalogSources(limit: $limit, \
         cursor: $cursor, includeArchived: $all) {{ items {{ {SOURCE_FIELDS} }} nextCursor }} }}"
    );
    let first = harness.data(&list, json!({ "limit": 1 })).await["catalogSources"].clone();
    assert_eq!(first["items"][0]["name"], "Renamed source");
    assert_eq!(first["nextCursor"], "Renamed source");
    let second = harness
        .data(&list, json!({ "limit": 1, "cursor": "Renamed source" }))
        .await["catalogSources"]
        .clone();
    assert_eq!(second["items"][0]["name"], "Upload source");
    let last = harness
        .data(&list, json!({ "limit": 1, "cursor": "Upload source" }))
        .await["catalogSources"]
        .clone();
    assert_eq!(last["items"], json!([]));
    assert_eq!(last["nextCursor"], Value::Null);
    let limit = harness.refusal(&list, json!({ "limit": 0 })).await;
    assert_eq!(limit["reason"], "CATALOG_SOURCE_PAGE_LIMIT_INVALID");

    let archive =
        format!("mutation($id: ID!) {{ archiveCatalogSource(id: $id) {{ {SOURCE_FIELDS} }} }}");
    let archived =
        harness.data(&archive, json!({ "id": upload_id })).await["archiveCatalogSource"].clone();
    assert!(archived["archivedAt"].is_string());
    let active_only = harness.data(&list, json!({})).await["catalogSources"].clone();
    assert_eq!(active_only["items"].as_array().unwrap().len(), 1);
    let everything = harness.data(&list, json!({ "all": true })).await["catalogSources"].clone();
    assert_eq!(everything["items"].as_array().unwrap().len(), 2);
    let refused = refusal_of(harness.upload(&upload_id, &films(1)).await);
    assert_eq!(refused["reason"], "CATALOG_SOURCE_ARCHIVED");
    let unarchived = harness
        .data(
            &format!(
                "mutation($id: ID!) {{ unarchiveCatalogSource(id: $id) {{ {SOURCE_FIELDS} }} }}"
            ),
            json!({ "id": upload_id }),
        )
        .await["unarchiveCatalogSource"]
        .clone();
    assert_eq!(unarchived["archivedAt"], Value::Null);

    let missing = harness
        .refusal(
            &format!("query($id: ID!) {{ catalogSource(id: $id) {{ {SOURCE_FIELDS} }} }}"),
            json!({ "id": "00000000-0000-4000-8000-000000000000" }),
        )
        .await;
    assert_eq!(missing["code"], "NOT_FOUND");
    assert_eq!(missing["reason"], "CATALOG_SOURCE_NOT_FOUND");

    // An upload answers once the sync started; the snapshot then activates.
    let first_upload = started(
        harness.upload(&upload_id, &films(3)).await,
        "uploadCatalogSource",
    );
    assert_eq!(first_upload["sourceId"], upload_id);
    assert_eq!(first_upload["generation"], 1);
    assert_eq!(first_upload["status"], "BUILDING");
    let first_snapshot_id = first_upload["snapshotId"].as_str().unwrap().to_owned();
    let snapshot = harness
        .wait_for_snapshot(&upload_id, &first_snapshot_id, "ACTIVE")
        .await;
    seen.push_str(&snapshot.to_string());
    assert_eq!(snapshot["trigger"], "UPLOAD");
    assert_eq!(snapshot["entriesAccepted"], 3);
    assert_eq!(snapshot["failureReason"], Value::Null);
    let second_upload = harness.upload_when_free(&upload_id, &films(3)).await;
    let second_snapshot_id = second_upload["snapshotId"].as_str().unwrap().to_owned();
    harness
        .wait_for_snapshot(&upload_id, &second_snapshot_id, "ACTIVE")
        .await;
    let newest = harness.snapshots(&upload_id, 1, None).await;
    assert_eq!(newest["items"][0]["generation"], 2);
    assert_eq!(newest["nextCursor"], "2");
    let older = harness.snapshots(&upload_id, 1, Some("2")).await;
    assert_eq!(older["items"][0]["generation"], 1);
    assert_eq!(older["items"][0]["status"], "SUPERSEDED");
    let cursor = harness
        .refusal(
            "query($id: ID!) { catalogSourceSnapshots(sourceId: $id, cursor: \"x\") \
             { nextCursor } }",
            json!({ "id": upload_id }),
        )
        .await;
    assert_eq!(cursor["reason"], "CATALOG_SOURCE_PAGE_CURSOR_INVALID");

    // A URL sync reads the list server.
    let sync = harness
        .data(
            "mutation($id: ID!) { syncCatalogSource(id: $id) \
             { sourceId snapshotId generation status } }",
            json!({ "id": url_id }),
        )
        .await["syncCatalogSource"]
        .clone();
    let url_snapshot_id = sync["snapshotId"].as_str().unwrap().to_owned();
    let url_snapshot = harness
        .wait_for_snapshot(&url_id, &url_snapshot_id, "ACTIVE")
        .await;
    seen.push_str(&url_snapshot.to_string());
    assert_eq!(url_snapshot["trigger"], "MANUAL");
    assert_eq!(url_snapshot["entriesAccepted"], 2);
    let source = harness
        .data(
            &format!("query($id: ID!) {{ catalogSource(id: $id) {{ {SOURCE_FIELDS} }} }}"),
            json!({ "id": url_id }),
        )
        .await["catalogSource"]
        .clone();
    seen.push_str(&source.to_string());
    assert_eq!(source["lastSyncOutcome"], "ACTIVATED");
    assert_eq!(source["lastSyncGeneration"], 1);
    assert_eq!(source["lastSyncEntriesAccepted"], 2);

    // The events carry ids, generations and counts.
    crate::common::wait_until("the URL snapshot activation event", || async {
        harness.catalog_events().await.iter().any(|event| {
            matches!(event, DomainEventPayload::CatalogSourceSnapshotActivated(data)
                if data.snapshot_id == url_snapshot_id)
        })
    })
    .await;
    let events = harness.catalog_events().await;
    assert!(events.iter().any(|event| matches!(
        event,
        DomainEventPayload::CatalogSourceChanged(data)
            if data.source_id == url_id && data.change == "created"
    )));
    assert!(events.iter().any(|event| matches!(
        event,
        DomainEventPayload::CatalogSourceChanged(data)
            if data.source_id == upload_id && data.change == "archived"
    )));
    assert!(events.iter().any(|event| matches!(
        event,
        DomainEventPayload::CatalogSourceSnapshotActivated(data)
            if data.source_id == upload_id
                && data.snapshot_id == first_snapshot_id
                && data.generation == 1
                && data.entries_accepted == 3
                && data.entries_rejected == 0
    )));
    seen.push_str(&serde_json::to_string(&events).unwrap());

    // The URL and its credentials never come back, in any response (data
    // and every error with its message) or log.
    seen.push_str(&harness.transcript.lock().unwrap());
    let logs = logs.0.lock().unwrap().clone();
    for secret in [USER, PASS, "get.php"] {
        assert!(
            !seen.contains(secret),
            "{secret} reached a response or event"
        );
        assert!(!logs.contains(secret), "{secret} reached a log");
    }
}

#[tokio::test]
async fn catalog_source_operations_need_catalog_permission_and_settings_need_step_up() {
    let harness = Harness::new(films(1), true).await;
    let mut restricted = harness.actor.clone();
    restricted.authorization.app = AppPermissionMask::NONE;
    let as_restricted = |query: &str, variables: Value| {
        Request::new(query)
            .variables(Variables::from_json(variables))
            .data(restricted.clone())
            .data(MfaVerification {
                step_up_verified_until: Some(i64::MAX),
                ..Default::default()
            })
    };
    let id = json!({ "id": "source-1" });
    let operations = [
        ("{ catalogSources { nextCursor } }", json!({})),
        (
            "query($id: ID!) { catalogSource(id: $id) { id } }",
            id.clone(),
        ),
        (
            "query($id: ID!) { catalogSourceSnapshots(sourceId: $id) { nextCursor } }",
            id.clone(),
        ),
        (
            "mutation { createCatalogSource(input: {name: \"Denied\", origin: UPLOAD}) { id } }",
            json!({}),
        ),
        (
            "mutation($id: ID!) { updateCatalogSource(input: {id: $id, name: \"Denied\", \
             syncIntervalSeconds: 7200, enabled: true}) { id } }",
            id.clone(),
        ),
        (
            "mutation($id: ID!) { archiveCatalogSource(id: $id) { id } }",
            id.clone(),
        ),
        (
            "mutation($id: ID!) { unarchiveCatalogSource(id: $id) { id } }",
            id.clone(),
        ),
        (
            "mutation($id: ID!) { syncCatalogSource(id: $id) { snapshotId } }",
            id.clone(),
        ),
        (UPLOAD, json!({ "id": "source-1", "file": "list.m3u" })),
    ];
    for (query, variables) in operations {
        let refused = refusal_of(harness.execute(as_restricted(query, variables)).await);
        assert_eq!(
            refused["reason"], "AUTHORIZATION_ACTION_PERMISSION_DENIED",
            "{query}"
        );
    }

    // With form login on and a factor enrolled, settings changes need a
    // recent step-up; syncs do not.
    seed_typed_settings_definitions(&harness.ctx).await;
    harness
        .ctx
        .settings_store
        .upsert_setting_value(
            "system",
            "auth.mfa.require_config_step_up",
            None,
            "true",
            "test",
            None,
        )
        .await
        .unwrap();
    harness
        .ctx
        .auth_runtime
        .apply_saved_security_settings(true, true);
    let now = chrono::Utc::now();
    TotpStore::new(
        harness.ctx.db.datastore(),
        harness.ctx.db.encryption_key_state(),
    )
    .upsert_credential(TotpCredentialRecord {
        id: "catalog-factor".into(),
        user_id: harness.actor.id.clone(),
        secret_base32: "JBSWY3DPEHPK3PXP".into(),
        algorithm: "SHA1".into(),
        digits: 6,
        period_seconds: 30,
        last_accepted_step: None,
        created_at: now.to_rfc3339(),
        updated_at: now.to_rfc3339(),
        last_used_at: None,
    })
    .await
    .unwrap();
    let without_step_up = |query: &str, variables: Value| {
        Request::new(query)
            .variables(Variables::from_json(variables))
            .data(harness.actor.clone())
            .data(InteractiveSession)
            .data(MfaVerification {
                step_up_verified_until: None,
                ..Default::default()
            })
    };
    let create =
        "mutation { createCatalogSource(input: {name: \"Stepped\", origin: UPLOAD}) { id } }";
    let refused = refusal_of(harness.execute(without_step_up(create, json!({}))).await);
    assert_eq!(refused["code"], "MFA_STEP_UP_REQUIRED");
    let created = harness.data(create, json!({})).await;
    let id = json!({
        "id": created["createCatalogSource"]["id"].as_str().unwrap(),
    });
    for query in [
        "mutation($id: ID!) { updateCatalogSource(input: {id: $id, name: \"Stepped again\", \
         syncIntervalSeconds: 7200, enabled: false}) { id } }",
        "mutation($id: ID!) { archiveCatalogSource(id: $id) { id } }",
        "mutation($id: ID!) { unarchiveCatalogSource(id: $id) { id } }",
    ] {
        let refused = refusal_of(harness.execute(without_step_up(query, id.clone())).await);
        assert_eq!(refused["code"], "MFA_STEP_UP_REQUIRED", "{query}");
    }
    // Syncs need no step-up: both get past authorization to the source's own
    // refusal. An uploaded source has no URL to sync from, and this upload
    // names no uploaded file.
    let sync = refusal_of(
        harness
            .execute(without_step_up(
                "mutation($id: ID!) { syncCatalogSource(id: $id) { snapshotId } }",
                id.clone(),
            ))
            .await,
    );
    assert_eq!(sync["reason"], "CATALOG_SOURCE_URL_REQUIRED");
    let upload = refusal_of(
        harness
            .execute(without_step_up(
                UPLOAD,
                json!({ "id": id["id"], "file": "list.m3u" }),
            ))
            .await,
    );
    assert_eq!(upload["reason"], "CATALOG_SOURCE_UPLOAD_INVALID");
}

#[tokio::test]
async fn a_list_that_is_not_m3u_fails_its_snapshot_with_a_code_and_an_event() {
    let harness = Harness::new(films(1), true).await;
    let source = harness
        .create(json!({ "name": "Wrong list", "origin": "UPLOAD" }))
        .await;
    let source_id = source["id"].as_str().unwrap().to_owned();
    let accepted = started(
        harness.upload(&source_id, "this is not a playlist\n").await,
        "uploadCatalogSource",
    );
    let snapshot_id = accepted["snapshotId"].as_str().unwrap().to_owned();
    let snapshot = harness
        .wait_for_snapshot(&source_id, &snapshot_id, "FAILED")
        .await;
    assert_eq!(snapshot["failureReason"], "CATALOG_SOURCE_NOT_M3U");
    assert_eq!(snapshot["entriesAccepted"], 0);
    assert_eq!(snapshot["activatedAt"], Value::Null);
    crate::common::wait_until("the sync failure event", || async {
        harness.catalog_events().await.iter().any(|event| {
            matches!(event, DomainEventPayload::CatalogSourceSyncFailed(data)
                if data.snapshot_id == snapshot_id)
        })
    })
    .await;
    let events = harness.catalog_events().await;
    assert!(events.iter().any(|event| matches!(
        event,
        DomainEventPayload::CatalogSourceSyncFailed(data)
            if data.source_id == source_id
                && data.snapshot_id == snapshot_id
                && data.generation == 1
                && data.reason == "CATALOG_SOURCE_NOT_M3U"
    )));
    let source = harness
        .data(
            &format!("query($id: ID!) {{ catalogSource(id: $id) {{ {SOURCE_FIELDS} }} }}"),
            json!({ "id": source_id }),
        )
        .await["catalogSource"]
        .clone();
    assert_eq!(source["lastSyncReason"], "CATALOG_SOURCE_NOT_M3U");
}

#[tokio::test]
async fn uploads_over_http_are_refused_above_the_cap_and_for_url_sources() {
    // A list of one film fits; one of five does not.
    let cap = 256;
    assert!(films(1).len() as u64 <= cap && films(5).len() as u64 > cap);
    let harness = Harness::with_limits(
        films(1),
        true,
        SyncLimits {
            max_upload_bytes: cap,
            ..SyncLimits::default()
        },
    )
    .await;
    let source = harness
        .create(json!({ "name": "Capped source", "origin": "UPLOAD" }))
        .await;
    let source_id = source["id"].as_str().unwrap().to_owned();

    let too_large = harness
        .upload_over_http(&source_id, films(5).as_bytes())
        .await;
    assert_eq!(
        too_large["errors"][0]["extensions"]["reason"], "CATALOG_SOURCE_BODY_TOO_LARGE",
        "{too_large}"
    );
    // Refused before a snapshot was claimed.
    assert_eq!(
        harness.snapshots(&source_id, 10, None).await["items"],
        json!([])
    );

    let fits = harness
        .upload_over_http(&source_id, films(1).as_bytes())
        .await;
    assert!(fits["errors"].is_null(), "{fits}");
    let snapshot_id = fits["data"]["uploadCatalogSource"]["snapshotId"]
        .as_str()
        .unwrap()
        .to_owned();
    let snapshot = harness
        .wait_for_snapshot(&source_id, &snapshot_id, "ACTIVE")
        .await;
    assert_eq!(snapshot["generation"], 1);
    assert_eq!(snapshot["entriesAccepted"], 1);

    let url_source = harness
        .create(json!({
            "name": "URL source",
            "origin": "URL",
            "url": harness.source_url(),
            "enabled": false,
        }))
        .await;
    let url_id = url_source["id"].as_str().unwrap().to_owned();
    let refused = harness.upload_over_http(&url_id, films(1).as_bytes()).await;
    assert_eq!(
        refused["errors"][0]["extensions"]["reason"], "CATALOG_SOURCE_UPLOAD_ORIGIN_URL",
        "{refused}"
    );
    assert_eq!(
        harness.snapshots(&url_id, 10, None).await["items"],
        json!([])
    );
    assert_eq!(harness.list_server.received(), 0);
}

#[tokio::test]
async fn a_second_sync_of_a_syncing_source_is_refused() {
    let harness = Harness::new(films(1), false).await;
    let source = harness
        .create(json!({ "name": "Held source", "origin": "URL", "url": harness.source_url() }))
        .await;
    let id = source["id"].as_str().unwrap().to_owned();
    let sync = "mutation($id: ID!) { syncCatalogSource(id: $id) { snapshotId status } }";
    let first = harness.data(sync, json!({ "id": id })).await["syncCatalogSource"].clone();
    assert_eq!(first["status"], "BUILDING");
    let snapshot_id = first["snapshotId"].as_str().unwrap().to_owned();
    crate::common::wait_until("the held list request", || async {
        harness.list_server.received() > 0
    })
    .await;
    let second = harness.refusal(sync, json!({ "id": id })).await;
    assert_eq!(second["reason"], "CATALOG_SOURCE_SYNC_IN_PROGRESS");
    harness.list_server.set_open(true);
    harness.wait_for_snapshot(&id, &snapshot_id, "ACTIVE").await;
}

#[tokio::test]
async fn catalog_source_events_need_the_catalog_permission_in_feed_history_and_audit() {
    let harness = Harness::new(films(1), true).await;
    let source = harness
        .create(json!({ "name": "Visible source", "origin": "UPLOAD" }))
        .await;
    let source_id = source["id"].as_str().unwrap().to_owned();
    let with = |permissions: &[AppPermission]| {
        let mut actor = harness.actor.clone();
        actor.authorization.app = AppPermissionMask::from_permissions(permissions.iter().copied());
        actor
    };
    let catalog_only = with(&[AppPermission::ManageCatalogSettings]);
    let system_only = with(&[AppPermission::ManageSystemSettings]);
    let both = with(&[
        AppPermission::ManageCatalogSettings,
        AppPermission::ManageSystemSettings,
    ]);
    let created = |events: &[DomainEvent]| {
        events.iter().any(|event| {
            matches!(&event.payload, DomainEventPayload::CatalogSourceChanged(data)
                if data.source_id == source_id && data.change == "created")
        })
    };
    let history = DomainEventFilter {
        limit: 100,
        ..Default::default()
    };
    let live = DomainEventFilter {
        after_sequence: Some(0),
        limit: 100,
        ..Default::default()
    };
    let app = &harness.app;

    assert!(created(
        &app.list_domain_events(&catalog_only, &history)
            .await
            .unwrap()
    ));
    assert!(!created(
        &app.list_domain_events(&system_only, &history)
            .await
            .unwrap()
    ));
    let catalog_feed = app
        .list_domain_events_within_budget(&catalog_only, &live)
        .await
        .unwrap();
    assert!(created(&catalog_feed.events));
    let system_feed = app
        .list_domain_events_within_budget(&system_only, &live)
        .await
        .unwrap();
    assert!(!created(&system_feed.events));
    assert!(!created(
        &app.audit_log(&system_only, &history).await.unwrap()
    ));
    assert!(created(&app.audit_log(&both, &history).await.unwrap()));
    let denied = app
        .audit_log(&catalog_only, &history)
        .await
        .expect_err("the audit log needs system settings");
    assert_eq!(
        denied.reason(),
        Some("AUTHORIZATION_ACTION_PERMISSION_DENIED")
    );
}
