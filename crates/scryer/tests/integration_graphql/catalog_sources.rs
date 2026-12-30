//! Catalog sources through GraphQL: management, syncs by URL and by upload,
//! the comparison with the local catalog, review decisions and the dry-run
//! plan, coded refusals, permissions, events, and the source URL and stream
//! credentials staying secret.

use super::*;
use async_graphql::{Request, UploadValue, Variables};
use scryer_application::catalog_sources::{
    CatalogSourcesRuntime, DomainCatalogSourceEvents, FetchLimits, HttpCatalogListFetcher,
    SyncLimits, SystemCatalogClock, refusal,
};
use scryer_application::testing::AppUseCaseTestExt;
use scryer_application::{TotpCredentialRecord, TotpRepository, UserRepository};
use scryer_domain::{
    AppPermission, AppPermissionMask, DomainEvent, DomainEventFilter, DomainEventPayload,
    DomainEventType, MediaFacet, Title, User,
};
use scryer_infrastructure_identity::users::totp_store::TotpStore;
use scryer_infrastructure_library::catalog_local_facts::CatalogLocalFactsStore;
use scryer_infrastructure_library::catalog_sources::{CatalogSourceStore, KeyedSourceUrlCipher};
use scryer_infrastructure_library::media::search::media_file_store::MediaFileStore;
use scryer_infrastructure_sql::runtime::{SqlArg, SqlRuntime, StoreDatastore};
use scryer_interface::context::{InteractiveSession, MfaVerification};
use std::fmt::Write as _;
use std::sync::{Arc, Mutex};
use tracing_subscriber::layer::SubscriberExt;

use scryer_application::catalog_sources::offer_resolution::OfferUrlResolver;
use scryer_application::{
    ClientJobLocator, DownloadClient, DownloadClientConfigRepository, DownloadSubmissionIdentity,
    DownloadSubmissionRepository, ImportRepository, MediaFileRepository,
};
use scryer_domain::{
    CompletedDownload, DownloadClientConfig, DownloadQueueItem, ImportDecision,
    download_identity::DownloadId,
};
use scryer_infrastructure_acquisition::downloads::{
    clients::PrioritizedDownloadClientRouter, config_store::DownloadClientConfigStore,
};
use scryer_infrastructure_workflow::workflow::{
    file_importer::FsFileImporter,
    stores::{DownloadRegistryStore, DownloadSubmissionStore, ImportStore},
};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path},
};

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
pub(crate) struct CapturedLogs(pub(crate) Arc<Mutex<String>>);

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
    /// The catalog source runtime the app was built over, to tick its job.
    runtime: Arc<CatalogSourcesRuntime>,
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
        Self::with_context(TestContext::new().await, list, open, limits).await
    }

    async fn with_context(ctx: TestContext, list: String, open: bool, limits: SyncLimits) -> Self {
        let list_server = crate::common::GatedHttpServer::start(list, open).await;
        let port = list_server
            .uri()
            .rsplit(':')
            .next()
            .and_then(|port| port.parse::<u16>().ok())
            .expect("list server port");
        let events = Arc::new(DomainCatalogSourceEvents::new());
        let catalog_store = Arc::new(CatalogSourceStore::new(ctx.db.datastore()));
        let runtime = Arc::new(
            CatalogSourcesRuntime::with_sync_limits(
                catalog_store.clone(),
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
            .with_domain_events(events)
            .with_offer_downloads(catalog_store),
        );
        let app = ctx
            .app
            .with_test_overrides(|builder| builder.with_catalog_sources(runtime.clone()));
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
            runtime,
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
    let configure = "mutation($id: ID!, $connections: Int!) {
        configureCatalogSourceAcquisition(id: $id, enabled: true, connections: $connections) {
            acquisitionEnabled acquisitionConnections
        }
    }";
    let account_operations = [
        r#"mutation($id: ID!) { addCatalogSourceAccount(sourceId: $id,
            input: {label: "Fixture", kind: M3U_URL, url: "https://example.invalid/list"}) { id } }"#,
        r#"mutation($id: ID!) { updateCatalogSourceAccount(sourceId: $id, accountId: "account",
            input: {label: "Fixture", kind: M3U_URL, connections: 1, enabled: false}) { id } }"#,
        r#"mutation($id: ID!) { checkCatalogSourceAccount(sourceId: $id, accountId: "account") { id } }"#,
        r#"mutation($id: ID!) { removeCatalogSourceAccount(sourceId: $id, accountId: "account") { id } }"#,
        r#"mutation($id: ID!) { reorderCatalogSourceAccounts(sourceId: $id, accountIds: []) { id } }"#,
    ];
    let operations = [
        (configure, json!({ "id": "source-1", "connections": 1 })),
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
        (QUEUE, id.clone()),
        (
            "query($id: ID!) { catalogComparisonPage(sourceId: $id, verdict: MISSING) \
             { nextCursor } }",
            id.clone(),
        ),
        (
            "query($id: ID!) { catalogAcquisitionPlan(sourceId: $id) { nextCursor } }",
            id.clone(),
        ),
        (
            "query($id: ID!) { catalogOfferDecisions(sourceId: $id) { nextCursor } }",
            id.clone(),
        ),
        (
            DECIDE,
            json!({ "id": "source-1", "key": "a".repeat(64), "decision": "REJECT" }),
        ),
        (CLEAR, json!({ "id": "source-1", "key": "a".repeat(64) })),
        (RECOMPUTE, id.clone()),
    ];
    for (query, variables) in operations
        .into_iter()
        .chain(account_operations.map(|query| (query, id.clone())))
    {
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
    let url_source = harness
        .create(json!({
            "name": "Acquisition fixture", "origin": "URL", "url": harness.source_url()
        }))
        .await;
    let source_id = url_source["id"].as_str().unwrap();
    for query in account_operations {
        let refused = refusal_of(
            harness
                .execute(without_step_up(query, json!({"id": source_id})))
                .await,
        );
        assert_eq!(refused["code"], "MFA_STEP_UP_REQUIRED", "{query}");
    }
    let refused = refusal_of(
        harness
            .execute(without_step_up(
                configure,
                json!({"id": source_id, "connections": 1}),
            ))
            .await,
    );
    assert_eq!(refused["code"], "MFA_STEP_UP_REQUIRED");
    for connections in [1, 50] {
        let configured = harness
            .data(
                configure,
                json!({"id": source_id, "connections": connections}),
            )
            .await;
        assert_eq!(
            configured["configureCatalogSourceAcquisition"]["acquisitionEnabled"],
            true
        );
        assert_eq!(
            configured["configureCatalogSourceAcquisition"]["acquisitionConnections"],
            connections
        );
    }
    for connections in [0, 51] {
        let refused = refusal_of(
            harness
                .execute(harness.request(
                    configure,
                    json!({"id": source_id, "connections": connections}),
                ))
                .await,
        );
        assert_eq!(refused["reason"], refusal::ACQUISITION_CONNECTIONS_INVALID);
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
    // Nor do decisions and recomputes: each reaches the service, which
    // answers for a source with no snapshot.
    let key = "a".repeat(64);
    let decide = refusal_of(
        harness
            .execute(without_step_up(
                DECIDE,
                json!({ "id": id["id"], "key": key, "decision": "REJECT" }),
            ))
            .await,
    );
    assert_eq!(decide["reason"], "CATALOG_SOURCE_DECISION_OFFER_NOT_ACTIVE");
    for (query, variables, field, result) in [
        (
            CLEAR,
            json!({ "id": id["id"], "key": key }),
            "clearCatalogOfferDecision",
            "NO_DECISION",
        ),
        (
            RECOMPUTE,
            id.clone(),
            "recomputeCatalogComparison",
            "NO_ACTIVE_SNAPSHOT",
        ),
    ] {
        let response = harness.execute(without_step_up(query, variables)).await;
        assert!(response.errors.is_empty(), "{:?}", response.errors);
        assert_eq!(response.data.into_json().unwrap()[field], result);
    }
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

// --- comparison, review decisions and the plan ------------------------------

const STATE_FIELDS: &str = "snapshotId status run completedAt failureReason \
    counts { owned missing versionDiffers notInCatalog uncertain total }";
const ITEM_FIELDS: &str = "offerId offerKey kind title year seasonNumber episodeNumber \
    resolution videoCodec verdict reasonCode confidence targetTitleId targetEpisodeId \
    targetFacet candidates { titleId reason score } appliedDecision comparisonRun";
const DECISION_FIELDS: &str = "sourceId offerKey decision targetTitleId targetEpisodeId \
    offerTitle decidedByUserId decidedAt";
const DECIDE: &str = "mutation($id: ID!, $key: String!, $decision: CatalogOfferDecision!, \
    $title: ID, $episode: ID) { decideCatalogOffer(sourceId: $id, offerKey: $key, \
    decision: $decision, targetTitleId: $title, targetEpisodeId: $episode) \
    { sourceId offerKey decision targetTitleId targetEpisodeId offerTitle decidedByUserId \
    decidedAt } }";
const CLEAR: &str = "mutation($id: ID!, $key: String!) { \
    clearCatalogOfferDecision(sourceId: $id, offerKey: $key) }";
const RECOMPUTE: &str = "mutation($id: ID!) { recomputeCatalogComparison(sourceId: $id) }";
const QUEUE: &str = "query($id: ID!, $limit: Int, $cursor: String) { \
    catalogReviewQueue(sourceId: $id, limit: $limit, cursor: $cursor) { nextCursor } }";
const UNKNOWN_SOURCE: &str = "00000000-0000-4000-8000-000000000000";

fn page_fields() -> String {
    format!("comparison {{ {STATE_FIELDS} }} items {{ {ITEM_FIELDS} }} nextCursor partial warning")
}

/// The synthetic list compared with [`Harness::seed_local_catalog`]: seven
/// films whose stream URLs carry credentials in their path, some repeating
/// them in `tvg-name` and `group-title` (blanked by the sanitizer), and an
/// eighth entry whose title repeats one (left out).
fn comparison_list() -> String {
    let titles = [
        "Quiet Harbor (2001) 1080p",
        "Amber Coast (2002) 1080p",
        "Silent Field (2003)",
        "Twin Lanterns (2004)",
        "Nowhere Story (2005)",
        "Spare Reel (2006)",
        "Mirror Lake (2008)",
    ];
    let mut list = String::from("#EXTM3U\n");
    for (n, title) in titles.iter().enumerate() {
        let metadata = if n % 2 == 0 {
            format!("tvg-name=\"{title} {USER}\" group-title=\"Movies {PASS}\"")
        } else {
            "group-title=\"Movies\"".to_owned()
        };
        let _ = write!(
            list,
            "#EXTINF:-1 {metadata},{title}\n\
             http://example.invalid/movie/{USER}/{PASS}/{n}.mkv\n"
        );
    }
    let _ = write!(
        list,
        "#EXTINF:-1 group-title=\"Movies\",Leaked {PASS} Film (2009)\n\
         http://example.invalid/movie/{USER}/{PASS}/99.mkv\n"
    );
    list
}

/// Every `nextCursor` of `transcript`, decoded from base64 URL-safe, one a
/// line.
fn decoded_cursors(transcript: &str) -> String {
    const MARK: &str = "\"nextCursor\":\"";
    let mut decoded = String::new();
    for (start, _) in transcript.match_indices(MARK) {
        let rest = &transcript[start + MARK.len()..];
        let cursor = &rest[..rest.find('"').expect("a closed cursor")];
        let mut bits = 0u32;
        let mut held = 0u32;
        let mut bytes = Vec::new();
        for c in cursor.bytes() {
            let value = match c {
                b'A'..=b'Z' => c - b'A',
                b'a'..=b'z' => c - b'a' + 26,
                b'0'..=b'9' => c - b'0' + 52,
                b'-' => 62,
                b'_' => 63,
                _ => panic!("not base64 URL-safe: {cursor}"),
            };
            bits = (bits << 6) | u32::from(value);
            held += 6;
            if held >= 8 {
                held -= 8;
                bytes.push(u8::try_from(bits >> held).expect("one byte"));
                bits &= (1 << held) - 1;
            }
        }
        decoded.push_str(&String::from_utf8(bytes).expect("a UTF-8 cursor"));
        decoded.push('\n');
    }
    decoded
}

/// The titles of the items of a page, in order.
fn item_titles(page: &Value) -> Vec<String> {
    page["items"]
        .as_array()
        .expect("page items")
        .iter()
        .map(|item| item["title"].as_str().expect("an item title").to_owned())
        .collect()
}

/// The item of a page whose title starts with `name`.
fn item_named<'a>(page: &'a Value, name: &str) -> &'a Value {
    page["items"]
        .as_array()
        .expect("page items")
        .iter()
        .find(|item| {
            item["title"]
                .as_str()
                .is_some_and(|title| title.starts_with(name))
        })
        .unwrap_or_else(|| panic!("no item {name} in {page}"))
}

impl Harness {
    async fn add_movie(&self, id: &str, name: &str, year: i32) {
        self.add_title(id, name, year, MediaFacet::Movie).await;
    }

    async fn add_title(&self, id: &str, name: &str, year: i32, facet: MediaFacet) {
        let root_folder_id = default_library_root_id(&self.ctx, &facet).await;
        self.ctx
            .titles
            .create(Title {
                id: id.to_owned(),
                name: name.to_owned(),
                library_id: scryer_domain::default_library_id_for_facet(&facet),
                facet,
                monitored: true,
                tags: vec![],
                canonical_tags: vec![],
                external_ids: vec![],
                root_folder_id,
                created_by: None,
                created_at: chrono::Utc::now(),
                year: Some(year),
                overview: None,
                poster_url: None,
                poster_source_url: None,
                background_url: None,
                background_source_url: None,
                sort_title: None,
                catalog_sort_key: String::new(),
                slug: None,
                imdb_id: None,
                runtime_minutes: None,
                popularity: None,
                content_status: None,
                language: None,
                first_aired: None,
                network: None,
                studio: None,
                country: None,
                aliases: vec![],
                tagged_aliases: vec![],
                metadata_language: Some("eng".to_owned()),
                metadata_fetched_at: None,
                min_availability: None,
                digital_release_date: None,
                automatic_naming: None,
                movie_release_dates: None,
                folder_path: None,
            })
            .await
            .expect("a synthetic local title");
    }

    async fn add_episode(&self, id: &str, title_id: &str) {
        sqlx::query(
            "INSERT INTO episodes (id, title_id, episode_type, episode_number, season_number,
                                   created_at, monitored)
             VALUES (?, ?, 'standard', '1', '1', '2026-01-01T00:00:00Z', 1)",
        )
        .bind(id)
        .bind(title_id)
        .execute(self.ctx.db.pool())
        .await
        .expect("a synthetic episode");
    }

    async fn add_file(&self, id: &str, title_id: &str, width: i64, height: i64) {
        sqlx::query(
            "INSERT INTO media_files (id, title_id, file_path, size_bytes, scan_status,
                                      created_at, video_width, video_height)
             VALUES (?, ?, ?, 100, 'scanned', '2026-01-01T00:00:00Z', ?, ?)",
        )
        .bind(id)
        .bind(title_id)
        .bind(format!("/synthetic/{id}.mkv"))
        .bind(width)
        .bind(height)
        .execute(self.ctx.db.pool())
        .await
        .expect("a synthetic media file");
    }

    /// A local catalog with one case of each verdict for
    /// [`comparison_list`]: an owned film, one owned at a lower resolution,
    /// two films with no file, and two pairs of films under one name.
    async fn seed_local_catalog(&self) {
        self.add_movie("movie-owned", "Quiet Harbor", 2001).await;
        self.add_file("file-owned", "movie-owned", 1920, 1080).await;
        self.add_movie("movie-differs", "Amber Coast", 2002).await;
        self.add_file("file-differs", "movie-differs", 1280, 720)
            .await;
        self.add_movie("movie-missing", "Silent Field", 2003).await;
        self.add_movie("movie-spare", "Spare Reel", 2006).await;
        self.add_movie("movie-twin-a", "Twin Lanterns", 2004).await;
        self.add_movie("movie-twin-b", "Twin Lanterns", 2004).await;
        self.add_movie("movie-lake-a", "Mirror Lake", 2008).await;
        self.add_movie("movie-lake-b", "Mirror Lake", 2008).await;
    }

    async fn comparison_page(
        &self,
        field: &str,
        source_id: &str,
        extra: &str,
        limit: Option<i64>,
        cursor: Option<&str>,
    ) -> Value {
        let fields = page_fields();
        self.data(
            &format!(
                "query($id: ID!, $limit: Int, $cursor: String) {{ {field}(sourceId: $id{extra}, \
                 limit: $limit, cursor: $cursor) {{ {fields} }} }}"
            ),
            json!({ "id": source_id, "limit": limit, "cursor": cursor }),
        )
        .await[field]
            .clone()
    }

    async fn queue(&self, source_id: &str, limit: Option<i64>, cursor: Option<&str>) -> Value {
        self.comparison_page("catalogReviewQueue", source_id, "", limit, cursor)
            .await
    }

    async fn verdict(
        &self,
        source_id: &str,
        verdict: &str,
        limit: Option<i64>,
        cursor: Option<&str>,
    ) -> Value {
        self.comparison_page(
            "catalogComparisonPage",
            source_id,
            &format!(", verdict: {verdict}"),
            limit,
            cursor,
        )
        .await
    }

    async fn plan(&self, source_id: &str, limit: Option<i64>, cursor: Option<&str>) -> Value {
        self.comparison_page("catalogAcquisitionPlan", source_id, "", limit, cursor)
            .await
    }

    async fn decisions(&self, source_id: &str, limit: Option<i64>, cursor: Option<&str>) -> Value {
        self.data(
            &format!(
                "query($id: ID!, $limit: Int, $cursor: String) {{ catalogOfferDecisions(\
                 sourceId: $id, limit: $limit, cursor: $cursor) {{ items {{ {DECISION_FIELDS} }} \
                 nextCursor }} }}"
            ),
            json!({ "id": source_id, "limit": limit, "cursor": cursor }),
        )
        .await["catalogOfferDecisions"]
            .clone()
    }

    async fn decide(
        &self,
        source_id: &str,
        key: &str,
        decision: &str,
        title: Option<&str>,
    ) -> Value {
        self.data(
            DECIDE,
            json!({ "id": source_id, "key": key, "decision": decision, "title": title }),
        )
        .await["decideCatalogOffer"]
            .clone()
    }

    /// Ticks the catalog source job until the source's comparison is
    /// complete at round `run`, and returns the review queue's first page
    /// read then.
    async fn compared(&self, source_id: &str, run: i64) -> Value {
        let found = Arc::new(Mutex::new(Value::Null));
        crate::common::wait_until(&format!("comparison {run} of {source_id}"), || {
            let found = found.clone();
            async move {
                self.runtime
                    .job
                    .tick()
                    .await
                    .expect("a catalog source job tick");
                let page = self.queue(source_id, None, None).await;
                let done =
                    page["comparison"]["status"] == "COMPLETE" && page["comparison"]["run"] == run;
                if done {
                    *found.lock().unwrap() = page;
                }
                done
            }
        })
        .await;
        found.lock().unwrap().clone()
    }

    async fn comparison_events(&self) -> Vec<DomainEventPayload> {
        self.app
            .list_domain_events(
                &self.actor,
                &DomainEventFilter {
                    event_types: Some(vec![
                        DomainEventType::CatalogSourceComparisonCompleted,
                        DomainEventType::CatalogSourceDecisionChanged,
                    ]),
                    limit: 100,
                    ..Default::default()
                },
            )
            .await
            .expect("catalog comparison events")
            .into_iter()
            .map(|event| event.payload)
            .collect()
    }

    async fn set_disabled_facets(&self, facets: &str) {
        self.ctx
            .settings_store
            .upsert_setting_value(
                "system",
                "ui.disabled_facets",
                None,
                facets.to_owned(),
                "test",
                None,
            )
            .await
            .expect("the disabled facets");
    }
}

#[tokio::test]
async fn catalog_comparisons_are_reviewed_decided_and_planned_through_graphql() {
    let logs = CapturedLogs::default();
    let _logs = tracing::subscriber::set_default(tracing_subscriber::registry().with(logs.clone()));
    let harness = Harness::new(films(1), true).await;
    seed_typed_settings_definitions(&harness.ctx).await;
    harness.seed_local_catalog().await;
    let source = harness
        .create(json!({ "name": "Compared source", "origin": "UPLOAD" }))
        .await;
    let id = source["id"].as_str().unwrap().to_owned();

    // The comparison states a page of sources lists, and this source's.
    let listed_states = async || {
        harness
            .data(
                &format!(
                    "{{ catalogSources {{ items {{ id }} comparisons {{ sourceId comparison \
                     {{ {STATE_FIELDS} }} }} }} }}"
                ),
                json!({}),
            )
            .await["catalogSources"]
            .clone()
    };
    let listed_state = |page: &Value| {
        page["comparisons"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["sourceId"] == id.as_str())
            .map(|entry| entry["comparison"].clone())
    };

    // Before any snapshot: no state, and the plan says why it is empty.
    let listed = listed_states().await;
    assert!(
        listed["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|source| source["id"] == id.as_str())
    );
    assert_eq!(listed_state(&listed), None);
    let empty = harness.plan(&id, None, None).await;
    assert_eq!(empty["comparison"], Value::Null);
    assert_eq!(empty["items"], json!([]));
    assert_eq!(empty["warning"], "COMPARISON_INCOMPLETE");
    let no_snapshot = harness.data(RECOMPUTE, json!({ "id": id })).await;
    assert_eq!(
        no_snapshot["recomputeCatalogComparison"],
        "NO_ACTIVE_SNAPSHOT"
    );

    let accepted = started(
        harness.upload(&id, &comparison_list()).await,
        "uploadCatalogSource",
    );
    let snapshot_id = accepted["snapshotId"].as_str().unwrap().to_owned();
    harness.wait_for_snapshot(&id, &snapshot_id, "ACTIVE").await;

    // Activated, not yet compared: the job has not ticked, so the state is
    // pending, without counts, and the plan stays empty.
    let pending = harness.queue(&id, None, None).await;
    assert_eq!(pending["comparison"]["snapshotId"], snapshot_id);
    assert_eq!(pending["comparison"]["status"], "PENDING");
    assert_eq!(pending["comparison"]["run"], 0);
    assert_eq!(pending["comparison"]["counts"], Value::Null);
    assert_eq!(pending["comparison"]["failureReason"], Value::Null);
    assert_eq!(pending["items"], json!([]));
    let waiting = harness.plan(&id, None, None).await;
    assert_eq!(waiting["comparison"]["status"], "PENDING");
    assert_eq!(waiting["items"], json!([]));
    assert_eq!(waiting["warning"], "COMPARISON_INCOMPLETE");
    assert_eq!(
        listed_state(&listed_states().await),
        Some(pending["comparison"].clone())
    );

    // The first round completes with one case of each verdict.
    let first = harness.compared(&id, 1).await;
    let state = &first["comparison"];
    assert!(state["completedAt"].is_string());
    assert_eq!(
        state["counts"],
        json!({
            "owned": 1, "missing": 2, "versionDiffers": 1, "notInCatalog": 1,
            "uncertain": 2, "total": 7,
        })
    );
    assert_eq!(first["partial"], false);
    assert_eq!(first["warning"], Value::Null);
    // The page of sources lists the same state the pages carry.
    assert_eq!(listed_state(&listed_states().await), Some(state.clone()));

    // The queue pages the two uncertain films by title.
    let queue_first = harness.queue(&id, Some(1), None).await;
    assert_eq!(queue_first["items"].as_array().unwrap().len(), 1);
    let lake = item_named(&queue_first, "Mirror Lake").clone();
    assert_eq!(lake["verdict"], "UNCERTAIN");
    assert_eq!(lake["kind"], "MOVIE");
    assert_eq!(lake["year"], 2008);
    assert_eq!(lake["reasonCode"], "CATALOG_SOURCE_COMPARE_AMBIGUOUS");
    assert_eq!(lake["targetTitleId"], Value::Null);
    assert_eq!(lake["appliedDecision"], Value::Null);
    assert_eq!(lake["comparisonRun"], 1);
    let mut candidates: Vec<&str> = lake["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .map(|candidate| {
            assert_eq!(candidate["reason"], "CATALOG_SOURCE_EVIDENCE_TITLE_YEAR");
            assert_eq!(candidate["score"], 95);
            candidate["titleId"].as_str().unwrap()
        })
        .collect();
    candidates.sort_unstable();
    assert_eq!(candidates, ["movie-lake-a", "movie-lake-b"]);
    let round_one_cursor = queue_first["nextCursor"].as_str().unwrap().to_owned();
    let queue_second = harness.queue(&id, Some(1), Some(&round_one_cursor)).await;
    let twin = item_named(&queue_second, "Twin Lanterns").clone();
    assert_eq!(queue_second["nextCursor"], Value::Null);

    // The verdict page pages one verdict by title.
    let missing_first = harness.verdict(&id, "MISSING", Some(1), None).await;
    let silent = item_named(&missing_first, "Silent Field").clone();
    assert_eq!(silent["targetTitleId"], "movie-missing");
    assert_eq!(silent["targetFacet"], "MOVIE");
    assert_eq!(silent["confidence"], 95);
    let missing_second = harness
        .verdict(
            &id,
            "MISSING",
            Some(1),
            missing_first["nextCursor"].as_str(),
        )
        .await;
    item_named(&missing_second, "Spare Reel");
    assert_eq!(missing_second["nextCursor"], Value::Null);
    let owned = harness.verdict(&id, "OWNED", None, None).await;
    assert_eq!(
        item_named(&owned, "Quiet Harbor")["targetTitleId"],
        "movie-owned"
    );
    assert_eq!(item_named(&owned, "Quiet Harbor")["resolution"], "1080p");
    let differs = harness.verdict(&id, "VERSION_DIFFERS", None, None).await;
    assert_eq!(item_titles(&differs).len(), 1);
    let nowhere = harness.verdict(&id, "NOT_IN_CATALOG", None, None).await;
    let nowhere_key = item_named(&nowhere, "Nowhere Story")["offerKey"]
        .as_str()
        .unwrap()
        .to_owned();

    // The plan lists the missing and better offers.
    let plan = harness.plan(&id, None, None).await;
    assert_eq!(plan["warning"], Value::Null);
    assert_eq!(plan["comparison"]["status"], "COMPLETE");
    let plan_titles = item_titles(&plan);
    assert_eq!(plan_titles.len(), 3, "{plan}");
    for (title, name) in plan_titles
        .iter()
        .zip(["Amber Coast", "Silent Field", "Spare Reel"])
    {
        assert!(title.starts_with(name), "{plan_titles:?}");
    }

    // Facets turned off for the instance leave the plan, a choice of what to
    // acquire, and stay in the queue and the verdict pages, facts about the
    // list (amendment 3.11).
    harness.set_disabled_facets(r#"["movie"]"#).await;
    let hidden_plan = harness.plan(&id, None, None).await;
    assert_eq!(hidden_plan["items"], json!([]));
    assert_eq!(hidden_plan["warning"], Value::Null);
    assert_eq!(hidden_plan["comparison"]["status"], "COMPLETE");
    assert_eq!(
        item_titles(&harness.verdict(&id, "MISSING", None, None).await).len(),
        2
    );
    assert_eq!(item_titles(&harness.queue(&id, None, None).await).len(), 2);
    harness.set_disabled_facets("[]").await;
    assert_eq!(item_titles(&harness.plan(&id, None, None).await).len(), 3);

    // Decisions: accept a twin, reject a lake, ignore a missing film.
    let twin_key = twin["offerKey"].as_str().unwrap().to_owned();
    let lake_key = lake["offerKey"].as_str().unwrap().to_owned();
    let silent_key = silent["offerKey"].as_str().unwrap().to_owned();
    let accepted = harness
        .decide(&id, &twin_key, "ACCEPT", Some("movie-twin-a"))
        .await;
    assert_eq!(accepted["sourceId"], id);
    assert_eq!(accepted["offerKey"], twin_key);
    assert_eq!(accepted["decision"], "ACCEPT");
    assert_eq!(accepted["targetTitleId"], "movie-twin-a");
    assert_eq!(accepted["decidedByUserId"], harness.actor.id);
    assert!(accepted["decidedAt"].is_string());
    let rejected = harness.decide(&id, &lake_key, "REJECT", None).await;
    assert_eq!(rejected["targetTitleId"], Value::Null);
    harness.decide(&id, &silent_key, "IGNORE", None).await;

    // The queue reflects the decisions at once; the comparison is pending
    // again, without counts, and the plan waits for the next round.
    let decided = harness.queue(&id, None, None).await;
    assert_eq!(decided["items"], json!([]));
    assert_eq!(decided["comparison"]["status"], "PENDING");
    assert_eq!(decided["comparison"]["counts"], Value::Null);
    let waiting = harness.plan(&id, None, None).await;
    assert_eq!(waiting["items"], json!([]));
    assert_eq!(waiting["warning"], "COMPARISON_INCOMPLETE");

    // The decisions page newest first; together the pages hold each one once.
    let decisions_first = harness.decisions(&id, Some(2), None).await;
    assert_eq!(decisions_first["items"].as_array().unwrap().len(), 2);
    let decisions_second = harness
        .decisions(&id, Some(2), decisions_first["nextCursor"].as_str())
        .await;
    assert_eq!(decisions_second["nextCursor"], Value::Null);
    let mut decided_keys: Vec<String> = decisions_first["items"]
        .as_array()
        .unwrap()
        .iter()
        .chain(decisions_second["items"].as_array().unwrap())
        .map(|item| item["offerKey"].as_str().unwrap().to_owned())
        .collect();
    decided_keys.sort_unstable();
    let mut expected_keys = vec![twin_key.clone(), lake_key.clone(), silent_key.clone()];
    expected_keys.sort_unstable();
    assert_eq!(decided_keys, expected_keys);

    // The next round applies them.
    let second = harness.compared(&id, 2).await;
    assert_eq!(second["items"], json!([]));
    assert_eq!(
        second["comparison"]["counts"],
        json!({
            "owned": 1, "missing": 3, "versionDiffers": 1, "notInCatalog": 2,
            "uncertain": 0, "total": 7,
        })
    );
    let plan = harness.plan(&id, None, None).await;
    let plan_titles = item_titles(&plan);
    assert_eq!(plan_titles.len(), 3, "{plan}");
    for (title, name) in plan_titles
        .iter()
        .zip(["Amber Coast", "Spare Reel", "Twin Lanterns"])
    {
        assert!(title.starts_with(name), "{plan_titles:?}");
    }
    let twin = item_named(&plan, "Twin Lanterns");
    assert_eq!(twin["verdict"], "MISSING");
    assert_eq!(twin["targetTitleId"], "movie-twin-a");
    assert_eq!(twin["confidence"], 100);
    assert_eq!(twin["appliedDecision"], "ACCEPT");
    assert_eq!(twin["comparisonRun"], 2);
    let ignored = harness.verdict(&id, "MISSING", None, None).await;
    assert_eq!(
        item_named(&ignored, "Silent Field")["appliedDecision"],
        "IGNORE"
    );
    let not_in_catalog = harness.verdict(&id, "NOT_IN_CATALOG", None, None).await;
    assert_eq!(
        item_named(&not_in_catalog, "Mirror Lake")["appliedDecision"],
        "REJECT"
    );

    // A cursor of the first round is stale now.
    let stale = harness
        .refusal(
            QUEUE,
            json!({ "id": id, "limit": 1, "cursor": round_one_cursor }),
        )
        .await;
    assert_eq!(stale["reason"], "CATALOG_COMPARISON_CURSOR_STALE");

    // Clearing a decision and recomputing bring the lake back to the queue.
    let cleared = harness
        .data(CLEAR, json!({ "id": id, "key": lake_key }))
        .await;
    assert_eq!(cleared["clearCatalogOfferDecision"], "CLEARED");
    let again = harness
        .data(CLEAR, json!({ "id": id, "key": lake_key }))
        .await;
    assert_eq!(again["clearCatalogOfferDecision"], "NO_DECISION");
    let recompute = harness.data(RECOMPUTE, json!({ "id": id })).await;
    assert_eq!(recompute["recomputeCatalogComparison"], "REQUESTED");
    let third = harness.compared(&id, 3).await;
    assert_eq!(item_titles(&third).len(), 1);
    item_named(&third, "Mirror Lake");
    assert_eq!(third["comparison"]["counts"]["uncertain"], 1);

    // An accept may name an episode of its title, never one of another.
    harness
        .add_title("series-harbor", "Harbor Tales", 2010, MediaFacet::Series)
        .await;
    harness.add_episode("episode-harbor", "series-harbor").await;
    harness
        .add_title("series-coast", "Coast Tales", 2011, MediaFacet::Series)
        .await;
    harness.add_episode("episode-coast", "series-coast").await;
    let episode = |key: &str, episode: &str| {
        json!({ "id": id, "key": key, "decision": "ACCEPT", "title": "series-harbor",
                "episode": episode })
    };
    let refused = harness
        .refusal(DECIDE, episode(&nowhere_key, "episode-coast"))
        .await;
    assert_eq!(refused["reason"], "CATALOG_SOURCE_DECISION_TARGET_INVALID");
    let with_episode = harness
        .data(DECIDE, episode(&nowhere_key, "episode-harbor"))
        .await["decideCatalogOffer"]
        .clone();
    assert_eq!(with_episode["targetTitleId"], "series-harbor");
    assert_eq!(with_episode["targetEpisodeId"], "episode-harbor");
    let listed = harness.decisions(&id, None, None).await;
    let listed_nowhere = listed["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["offerKey"] == nowhere_key.as_str())
        .unwrap_or_else(|| panic!("no decision on {nowhere_key} in {listed}"));
    assert_eq!(listed_nowhere["targetEpisodeId"], "episode-harbor");

    // Coded refusals.
    let decide = |key: &str, decision: &str, title: Option<&str>| json!({ "id": id, "key": key, "decision": decision, "title": title });
    for (variables, reason) in [
        (
            decide(&nowhere_key, "ACCEPT", None),
            "CATALOG_SOURCE_DECISION_TARGET_INVALID",
        ),
        (
            decide(&nowhere_key, "ACCEPT", Some(UNKNOWN_SOURCE)),
            "CATALOG_SOURCE_DECISION_TARGET_INVALID",
        ),
        (
            decide(&nowhere_key, "REJECT", Some("movie-spare")),
            "CATALOG_SOURCE_DECISION_TARGET_INVALID",
        ),
        (
            decide(&"a".repeat(64), "REJECT", None),
            "CATALOG_SOURCE_DECISION_OFFER_NOT_ACTIVE",
        ),
        (
            decide("not-a-key", "REJECT", None),
            "CATALOG_SOURCE_OFFER_KEY_INVALID",
        ),
        (
            json!({ "id": "bad id", "key": nowhere_key, "decision": "REJECT" }),
            "CATALOG_SOURCE_ID_INVALID",
        ),
        (
            json!({ "id": UNKNOWN_SOURCE, "key": nowhere_key, "decision": "REJECT" }),
            "CATALOG_SOURCE_NOT_FOUND",
        ),
    ] {
        let refused = harness.refusal(DECIDE, variables.clone()).await;
        assert_eq!(refused["reason"], reason, "{variables}");
    }
    for (query, variables, reason) in [
        (
            QUEUE,
            json!({ "id": id, "limit": 0 }),
            "CATALOG_SOURCE_PAGE_LIMIT_INVALID",
        ),
        (
            QUEUE,
            json!({ "id": id, "limit": 201 }),
            "CATALOG_SOURCE_PAGE_LIMIT_INVALID",
        ),
        (
            QUEUE,
            json!({ "id": id, "cursor": "!!" }),
            "CATALOG_SOURCE_PAGE_CURSOR_INVALID",
        ),
        (
            QUEUE,
            json!({ "id": "bad id" }),
            "CATALOG_SOURCE_ID_INVALID",
        ),
        // A malformed id is refused as such, before its cursor is read.
        (
            QUEUE,
            json!({ "id": "bad id", "cursor": "!!" }),
            "CATALOG_SOURCE_ID_INVALID",
        ),
        (
            "query($id: ID!, $cursor: String) { catalogAcquisitionPlan(sourceId: $id, \
             cursor: $cursor) { nextCursor } }",
            json!({ "id": "bad id", "cursor": "!!" }),
            "CATALOG_SOURCE_ID_INVALID",
        ),
        (
            "query($id: ID!, $cursor: String) { catalogOfferDecisions(sourceId: $id, \
             cursor: $cursor) { nextCursor } }",
            json!({ "id": "bad id", "cursor": decisions_first["nextCursor"] }),
            "CATALOG_SOURCE_ID_INVALID",
        ),
        (
            "query($id: ID!, $limit: Int) { catalogOfferDecisions(sourceId: $id, \
             limit: $limit) { nextCursor } }",
            json!({ "id": id, "limit": 101 }),
            "CATALOG_SOURCE_PAGE_LIMIT_INVALID",
        ),
        (
            "query($id: ID!, $cursor: String) { catalogOfferDecisions(sourceId: $id, \
             cursor: $cursor) { nextCursor } }",
            json!({ "id": id, "cursor": "bm90LWEtY3Vyc29y" }),
            "CATALOG_SOURCE_PAGE_CURSOR_INVALID",
        ),
        (
            "query($id: ID!) { catalogAcquisitionPlan(sourceId: $id, limit: 500) \
             { nextCursor } }",
            json!({ "id": id }),
            "CATALOG_SOURCE_PAGE_LIMIT_INVALID",
        ),
        (
            RECOMPUTE,
            json!({ "id": UNKNOWN_SOURCE }),
            "CATALOG_SOURCE_NOT_FOUND",
        ),
    ] {
        let refused = harness.refusal(query, variables.clone()).await;
        assert_eq!(refused["reason"], reason, "{query} {variables}");
    }
    harness
        .data(
            "mutation($id: ID!) { archiveCatalogSource(id: $id) { id } }",
            json!({ "id": id }),
        )
        .await;
    for (query, variables) in [
        (DECIDE, decide(&nowhere_key, "REJECT", None)),
        (CLEAR, json!({ "id": id, "key": twin_key })),
        (RECOMPUTE, json!({ "id": id })),
    ] {
        let refused = harness.refusal(query, variables).await;
        assert_eq!(refused["reason"], "CATALOG_SOURCE_ARCHIVED", "{query}");
    }

    // Every decision and clear through the API went out as an event, and
    // each completed round with its counts.
    let events = harness.comparison_events().await;
    for (key, decision) in [
        (&twin_key, Some("accept")),
        (&lake_key, Some("reject")),
        (&silent_key, Some("ignore")),
        (&lake_key, None),
        (&nowhere_key, Some("accept")),
    ] {
        assert!(
            events.iter().any(|event| matches!(
                event,
                DomainEventPayload::CatalogSourceDecisionChanged(data)
                    if data.source_id == id
                        && &data.offer_key == key
                        && data.decision.as_deref() == decision
            )),
            "no decision event for {key} {decision:?}"
        );
    }
    let changes = events
        .iter()
        .filter(|event| matches!(event, DomainEventPayload::CatalogSourceDecisionChanged(_)))
        .count();
    assert_eq!(
        changes, 5,
        "the second clear and the refused decisions changed nothing"
    );
    for run in 1..=3 {
        assert!(events.iter().any(|event| matches!(
            event,
            DomainEventPayload::CatalogSourceComparisonCompleted(data)
                if data.source_id == id && data.snapshot_id == snapshot_id && data.run == run
        )));
    }
    assert!(events.iter().any(|event| matches!(
        event,
        DomainEventPayload::CatalogSourceComparisonCompleted(data)
            if data.run == 1 && data.owned == 1 && data.missing == 2 && data.uncertain == 2
    )));

    // The same events as a client reads them, through the audit log.
    let audit = harness
        .data(
            "{ auditLog(eventTypes: [CATALOG_SOURCE_DECISION_CHANGED, \
             CATALOG_SOURCE_COMPARISON_COMPLETED]) { eventType payloadJson } }",
            json!({}),
        )
        .await;
    let audit = audit["auditLog"].as_array().expect("audit events");
    let audited = |kind: &str| {
        audit
            .iter()
            .filter(|event| event["eventType"] == kind)
            .count()
    };
    assert_eq!(audited("CATALOG_SOURCE_DECISION_CHANGED"), 5);
    assert_eq!(audited("CATALOG_SOURCE_COMPARISON_COMPLETED"), 3);

    // No stream URL or credential reached a response, an error, a cursor,
    // an event or a log.
    let mut seen = harness.transcript.lock().unwrap().clone();
    let cursors = decoded_cursors(&seen);
    assert!(cursors.lines().count() >= 3, "{cursors}");
    seen.push_str(&cursors);
    seen.push_str(&serde_json::to_string(&events).unwrap());
    let logs = logs.0.lock().unwrap().clone();
    for secret in [USER, PASS, "example.invalid"] {
        assert!(
            !seen.contains(secret),
            "{secret} reached a response or event"
        );
        assert!(!logs.contains(secret), "{secret} reached a log");
    }
}

const NOT_IN_CATALOG_PAGE: &str = "query($id: ID!, $limit: Int, $cursor: String) { \
    catalogComparisonPage(sourceId: $id, verdict: NOT_IN_CATALOG, limit: $limit, \
    cursor: $cursor) { nextCursor } }";
const DECISION_PAGE: &str = "query($id: ID!, $limit: Int, $cursor: String) { \
    catalogOfferDecisions(sourceId: $id, limit: $limit, cursor: $cursor) { nextCursor } }";

#[tokio::test]
async fn a_complete_comparison_recomputes_and_cursors_of_other_snapshots_or_sources_are_refused() {
    let harness = Harness::new(films(1), true).await;
    let mut ids = Vec::new();
    for name in ["Recomputed source", "Other source"] {
        let source = harness
            .create(json!({ "name": name, "origin": "UPLOAD" }))
            .await;
        let id = source["id"].as_str().unwrap().to_owned();
        let accepted = started(
            harness.upload(&id, &comparison_list()).await,
            "uploadCatalogSource",
        );
        let snapshot_id = accepted["snapshotId"].as_str().unwrap().to_owned();
        harness.wait_for_snapshot(&id, &snapshot_id, "ACTIVE").await;
        ids.push(id);
    }
    let (id, other) = (ids[0].clone(), ids[1].clone());
    // No local catalog: every film is not in it.
    let every_film = json!({
        "owned": 0, "missing": 0, "versionDiffers": 0, "notInCatalog": 7,
        "uncertain": 0, "total": 7,
    });
    let first = harness.compared(&id, 1).await;
    assert_eq!(first["comparison"]["counts"], every_film);
    harness.compared(&other, 1).await;

    // Recomputing a complete comparison sets it pending, without counts,
    // and the next tick runs a new round.
    let requested = harness.data(RECOMPUTE, json!({ "id": id })).await;
    assert_eq!(requested["recomputeCatalogComparison"], "REQUESTED");
    let pending = harness.queue(&id, None, None).await;
    assert_eq!(pending["comparison"]["status"], "PENDING");
    assert_eq!(pending["comparison"]["counts"], Value::Null);
    let second = harness.compared(&id, 2).await;
    assert_eq!(second["comparison"]["counts"], every_film);
    assert!(second["comparison"]["completedAt"].is_string());

    // A cursor of another source is stale here, and so is one of a snapshot
    // a later sync superseded.
    let page =
        |source: &str, cursor: Option<&str>| json!({ "id": source, "limit": 1, "cursor": cursor });
    let other_cursor = harness.data(NOT_IN_CATALOG_PAGE, page(&other, None)).await
        ["catalogComparisonPage"]["nextCursor"]
        .as_str()
        .unwrap()
        .to_owned();
    let refused = harness
        .refusal(NOT_IN_CATALOG_PAGE, page(&id, Some(&other_cursor)))
        .await;
    assert_eq!(refused["reason"], "CATALOG_COMPARISON_CURSOR_STALE");
    let own_cursor = harness.data(NOT_IN_CATALOG_PAGE, page(&id, None)).await
        ["catalogComparisonPage"]["nextCursor"]
        .as_str()
        .unwrap()
        .to_owned();
    harness
        .data(NOT_IN_CATALOG_PAGE, page(&id, Some(&own_cursor)))
        .await;
    let accepted = harness.upload_when_free(&id, &comparison_list()).await;
    let snapshot_id = accepted["snapshotId"].as_str().unwrap().to_owned();
    harness.wait_for_snapshot(&id, &snapshot_id, "ACTIVE").await;
    let refused = harness
        .refusal(NOT_IN_CATALOG_PAGE, page(&id, Some(&own_cursor)))
        .await;
    assert_eq!(refused["reason"], "CATALOG_COMPARISON_CURSOR_STALE");

    // A decision cursor belongs to its source too.
    let offers = harness
        .verdict(&other, "NOT_IN_CATALOG", Some(2), None)
        .await;
    for item in offers["items"].as_array().unwrap() {
        harness
            .decide(&other, item["offerKey"].as_str().unwrap(), "REJECT", None)
            .await;
    }
    let decision_cursor = harness.data(DECISION_PAGE, page(&other, None)).await
        ["catalogOfferDecisions"]["nextCursor"]
        .as_str()
        .unwrap()
        .to_owned();
    let last = harness
        .data(DECISION_PAGE, page(&other, Some(&decision_cursor)))
        .await;
    assert_eq!(last["catalogOfferDecisions"]["nextCursor"], Value::Null);
    let refused = harness
        .refusal(DECISION_PAGE, page(&id, Some(&decision_cursor)))
        .await;
    assert_eq!(refused["reason"], "CATALOG_SOURCE_PAGE_CURSOR_INVALID");
}

#[tokio::test]
async fn a_credential_spelled_like_a_technical_value_reaches_no_api_field() {
    // The stream credentials are canonical values (`hevc`, `1080p`). A
    // `tvg-name` or `group-title` that repeats one is blanked, and no
    // resolution or codec is read from it.
    let list = "#EXTM3U\n\
        #EXTINF:-1 tvg-name=\"Quiet Harbor 1080p\" group-title=\"Filmes hevc\",Quiet Harbor (2001)\n\
        http://example.invalid/movie/hevc/1080p/1.mkv\n\
        #EXTINF:-1 tvg-name=\"Amber Coast hevc\" group-title=\"Filmes 1080p\",Amber Coast (2002) 720p\n\
        http://example.invalid/movie/hevc/1080p/2.mkv\n";
    let harness = Harness::new(films(1), true).await;
    let source = harness
        .create(json!({ "name": "Spelled source", "origin": "UPLOAD" }))
        .await;
    let id = source["id"].as_str().unwrap().to_owned();
    let accepted = started(harness.upload(&id, list).await, "uploadCatalogSource");
    let snapshot_id = accepted["snapshotId"].as_str().unwrap().to_owned();
    harness.wait_for_snapshot(&id, &snapshot_id, "ACTIVE").await;
    harness.compared(&id, 1).await;

    let page = harness.verdict(&id, "NOT_IN_CATALOG", None, None).await;
    let quiet = item_named(&page, "Quiet Harbor");
    assert_eq!(quiet["resolution"], Value::Null);
    assert_eq!(quiet["videoCodec"], Value::Null);
    let amber = item_named(&page, "Amber Coast");
    assert_eq!(amber["resolution"], "720p");
    assert_eq!(amber["videoCodec"], Value::Null);
    let seen = harness.transcript.lock().unwrap().to_lowercase();
    for secret in ["1080p", "hevc"] {
        assert!(!seen.contains(secret), "{secret} reached a response");
    }
}

#[tokio::test]
async fn housekeeping_applies_history_retention_only_to_closed_offer_downloads() {
    let harness = Harness::new(films(1), true).await;
    seed_typed_settings_definitions(&harness.ctx).await;
    let source = harness
        .create(json!({"name": "Retention fixture", "origin": "UPLOAD"}))
        .await;
    let source_id = source["id"].as_str().unwrap();
    let old = "2001-01-01T00:00:00.000Z";
    let recent = chrono::Utc::now()
        .format("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string();
    let pool = harness.ctx.db.pool();
    for (id, closed_at) in [
        ("closed-old", Some(old)),
        ("closed-recent", Some(recent.as_str())),
        ("open", None),
    ] {
        sqlx::query(
            "INSERT INTO ps_catalog_offer_downloads
             (download_id, source_id, snapshot_id, offer_id, offer_key, offer_key_version,
              target_title_id, target_episode_ids, target_scope_key, output_stem, requested_at, closed_at)
             VALUES (?, ?, 'snapshot-a', 'offer-a', ?, 1, ?, '[]', ?, 'synthetic', ?, ?)"
        )
        .bind(id).bind(source_id).bind("a".repeat(64)).bind(id).bind("b".repeat(64))
        .bind(old).bind(closed_at).execute(pool).await.unwrap();
    }
    for (keep, expected) in [
        (true, &["closed-old", "closed-recent", "open"][..]),
        (false, &["closed-recent", "open"][..]),
    ] {
        harness.data(
            "mutation($input: UpdateGeneralSettingsInput!) {
                updateGeneralSettings(input: $input) { keepHistoryForever }
            }",
            json!({"input": {"keepHistoryForever": keep, "historyRetentionDays": 30, "pluginHttpCaBundlePem": ""}}),
        ).await;
        harness.app.run_housekeeping(&harness.actor).await.unwrap();
        let ids = sqlx::query_scalar::<_, String>(
            "SELECT download_id FROM ps_catalog_offer_downloads ORDER BY download_id",
        )
        .fetch_all(pool)
        .await
        .unwrap();
        assert_eq!(ids, expected);
    }
}

#[tokio::test]
async fn catalog_http_offer_imports_films_and_episodes_to_the_linked_targets() {
    exercise_catalog_http_offer_imports(None, OfferImportScenario::LinkedTargets).await;
}

#[tokio::test]
#[ignore = "requires SCRYER_TEST_POSTGRES_URL pointing to an isolated PostgreSQL test database"]
async fn postgres_catalog_http_offer_imports_films_and_episodes_to_the_linked_targets() {
    let Some((admin, pool, schema)) = postgres_offer_import_fixture().await else {
        return;
    };
    exercise_catalog_http_offer_imports(Some(pool.clone()), OfferImportScenario::LinkedTargets)
        .await;
    close_postgres_offer_import_fixture(admin, pool, &schema).await;
}

#[tokio::test]
async fn catalog_http_offer_manual_import_retries() {
    exercise_catalog_http_offer_imports(None, OfferImportScenario::Manual).await;
}

#[tokio::test]
#[ignore = "requires SCRYER_TEST_POSTGRES_URL pointing to an isolated PostgreSQL test database"]
async fn postgres_catalog_http_offer_manual_import_retries() {
    let Some((admin, pool, schema)) = postgres_offer_import_fixture().await else {
        return;
    };
    exercise_catalog_http_offer_imports(Some(pool.clone()), OfferImportScenario::Manual).await;
    close_postgres_offer_import_fixture(admin, pool, &schema).await;
}

#[tokio::test]
async fn queued_http_manual_import_uses_prior_result_when_source_lookup_fails() {
    check_queued_http_import_with_evidence_failure(false, true, 0).await;
}

#[tokio::test]
async fn queued_http_manual_import_defers_when_source_lookup_fails_without_prior_result() {
    check_queued_http_import_with_evidence_failure(false, false, 0).await;
}

#[tokio::test]
async fn queued_http_manual_import_uses_prior_result_before_reading_release_evidence() {
    check_queued_http_import_with_evidence_failure(true, true, 0).await;
}

#[tokio::test]
async fn queued_http_manual_import_defers_when_release_evidence_cannot_be_read() {
    check_queued_http_import_with_evidence_failure(true, false, 0).await;
}

#[tokio::test]
async fn queued_http_manual_import_still_defers_with_nineteen_evidence_retries() {
    check_queued_http_import_with_evidence_failure(true, false, 19).await;
}

#[tokio::test]
async fn queued_http_manual_import_fails_after_twenty_evidence_retries() {
    check_queued_http_import_with_evidence_failure(true, false, 20).await;
}

struct ManualHttpEvidenceFixtureClient {
    source: Option<CompletedDownload>,
}

#[async_trait::async_trait]
impl DownloadClient for ManualHttpEvidenceFixtureClient {
    async fn submit_download(
        &self,
        _: &scryer_application::DownloadClientAddRequest,
    ) -> scryer_application::AppResult<scryer_application::DownloadGrabResult> {
        unreachable!("manual import does not submit a download")
    }

    async fn get_completed_download_for_source(
        &self,
        _: &str,
        _: &str,
        _: &str,
    ) -> scryer_application::AppResult<Option<CompletedDownload>> {
        self.source.clone().map(Some).ok_or_else(|| {
            scryer_application::AppError::Repository("synthetic source read failure".into())
        })
    }
}

async fn check_queued_http_import_with_evidence_failure(
    fail_release_evidence: bool,
    prior_import: bool,
    previous_evidence_retries: u32,
) {
    use scryer_application::{DownloadSubmission, DownloadSubmissionPurpose, SubmissionScope};
    use scryer_domain::{ImportSkipReason, ImportStatus};

    let harness = Harness::new(String::new(), true).await;
    let title_id = "manual-evidence-movie";
    let client_id = "manual-evidence-client";
    let item_id = "manual-evidence-item";
    harness.add_movie(title_id, "Fixture Film", 2001).await;
    let datastore = harness.ctx.db.datastore();
    // The worker reloads the actor's permissions from the library repository.
    scryer_application::LibraryRepository::set_app_permission_mask_for_user(
        &scryer_infrastructure_library::media::libraries::store::LibraryStore::new(
            datastore.clone(),
        ),
        &harness.actor.id,
        harness.actor.authorization.app,
    )
    .await
    .unwrap();
    let imports = Arc::new(ImportStore::new(datastore.clone()));
    let submissions = Arc::new(DownloadSubmissionStore::new(datastore.clone()));
    let locator = ClientJobLocator::new(Some(client_id), "http", item_id);
    let submission = |download_id, item_id: &str| DownloadSubmission {
        download_id,
        title_id: title_id.into(),
        facet: "movie".into(),
        download_client_id: Some(client_id.into()),
        download_client_type: "http".into(),
        download_client_item_id: item_id.into(),
        source_hint: None,
        source_provider_id: None,
        source_provider_name: None,
        source_kind: Some(scryer_application::DownloadSourceKind::HttpResource),
        source_title: Some("Fixture Film".into()),
        info_hash: None,
        release_size_bytes: None,
        release_listing_json: None,
        request_signature: None,
        purpose: DownloadSubmissionPurpose::OperatorQueued,
        scope: SubmissionScope::Title,
        profile_slot: scryer_domain::ProfileSlot::main(),
    };
    submissions
        .record_submission(submission(DownloadId::new(), item_id))
        .await
        .unwrap();
    let found = if fail_release_evidence {
        // The native item lookup still reads its valid submission. Only the
        // release lookup by the completion's observed download ID sees this row.
        let id = DownloadId::new();
        let observed_id = id.to_wire();
        submissions
            .record_submission(submission(id, "release-evidence-item"))
            .await
            .unwrap();
        SqlRuntime::execute_write(
            &datastore,
            "fixture_unreadable_release_evidence",
            "UPDATE download_submissions SET download_id = {}, release_size_bytes = {} WHERE id = {}",
            vec![
                SqlArg::Text(observed_id.clone()),
                SqlArg::Text("synthetic unreadable size".into()),
                SqlArg::Text(id.to_string()),
            ],
        ).await.unwrap();
        assert!(matches!(
            submissions
                .list_by_download_id(Some(client_id), "http", &observed_id)
                .await,
            Err(scryer_application::AppError::RepositoryFailure { .. })
        ));
        Some(CompletedDownload {
            client_type: "http".into(),
            client_id: client_id.into(),
            download_client_item_id: item_id.into(),
            download_id: Some(observed_id),
            name: "Fixture Film".into(),
            release_name: None,
            dest_dir: String::new(),
            category: None,
            size_bytes: None,
            completed_at: None,
            parameters: Vec::new(),
            posted_file_names: Vec::new(),
            subtitle_paths: Vec::new(),
            client_job_protocol: None,
        })
    } else {
        None
    };
    let app = harness.app.with_test_overrides(|builder| {
        builder
            .with_imports(imports.clone())
            .with_download_submissions(submissions)
            .with_download_client(Arc::new(ManualHttpEvidenceFixtureClient { source: found }))
    });
    if prior_import {
        let id = imports
            .queue_import_request(locator.clone(), "movie_download".into(), "{}".into())
            .await
            .unwrap();
        imports
            .update_import_status(&id, ImportStatus::Completed, None)
            .await
            .unwrap();
    }
    let payload = json!({
        "requested_by_user_id": harness.actor.id,
        "title_id": title_id,
        "download_client_item_id": item_id,
        "client_id": client_id,
        "client_type": "http",
        "requested_at": chrono::DateTime::<chrono::Utc>::UNIX_EPOCH.to_rfc3339(),
    });
    let import_id = imports
        .queue_import_request(locator, "manual_import".into(), payload.to_string())
        .await
        .unwrap();
    let previous_result = if previous_evidence_retries == 0 {
        None
    } else {
        let previous = json!({
            "import_id": import_id,
            "client_type": "http",
            "download_client_item_id": item_id,
            "status": ImportStatus::Pending,
            "retry_attempts": previous_evidence_retries,
            "evidence_retry_attempts": previous_evidence_retries,
            "next_retry_at": chrono::DateTime::<chrono::Utc>::UNIX_EPOCH,
            "completed_at": chrono::DateTime::<chrono::Utc>::UNIX_EPOCH,
        })
        .to_string();
        imports
            .update_import_status(&import_id, ImportStatus::Pending, Some(previous.clone()))
            .await
            .unwrap();
        Some(previous)
    };
    let stop = tokio_util::sync::CancellationToken::new();
    let worker = tokio::spawn(
        scryer_application::start_background_manual_import_poller_with_clock(
            app,
            stop.child_token(),
            || chrono::DateTime::<chrono::Utc>::UNIX_EPOCH,
        ),
    );
    let (status, json) = tokio::time::timeout(crate::common::WAIT_UNTIL_TIMEOUT, async {
        loop {
            let record = imports.get_import_by_id(&import_id).await.unwrap().unwrap();
            if let Some(result_json) = record.result_json
                && Some(&result_json) != previous_result.as_ref()
            {
                break (record.status, result_json);
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the queued worker records the outcome");
    stop.cancel();
    tokio::time::timeout(crate::common::WAIT_UNTIL_TIMEOUT, worker)
        .await
        .unwrap()
        .unwrap();

    if prior_import {
        assert_eq!(status, ImportStatus::Skipped, "{json}");
        let result: scryer_domain::ImportResult = serde_json::from_str(&json).unwrap();
        assert_eq!(result.skip_reason, Some(ImportSkipReason::AlreadyImported));
    } else {
        let result: scryer_application::ManualImportExecutionResult =
            serde_json::from_str(&json).unwrap();
        if previous_evidence_retries == 20 {
            assert_eq!(status, ImportStatus::Failed, "{json}");
            assert_eq!(
                result.error_code,
                Some(scryer_domain::ImportErrorCode::IoFailed)
            );
            assert!(result.next_retry_at.is_none());
        } else {
            assert_eq!(status, ImportStatus::Pending, "{json}");
            assert_eq!(result.retry_attempts, previous_evidence_retries + 1);
            assert_eq!(
                result.evidence_retry_attempts,
                previous_evidence_retries + 1
            );
            assert!(result.next_retry_at.is_some());
        }
    }
}

#[tokio::test]
async fn catalog_http_offer_recovers_placement() {
    exercise_catalog_http_offer_imports(None, OfferImportScenario::PlacementRecovery).await;
}

#[tokio::test]
#[ignore = "requires SCRYER_TEST_POSTGRES_URL pointing to an isolated PostgreSQL test database"]
async fn postgres_catalog_http_offer_recovers_placement() {
    let Some((admin, pool, schema)) = postgres_offer_import_fixture().await else {
        return;
    };
    exercise_catalog_http_offer_imports(Some(pool.clone()), OfferImportScenario::PlacementRecovery)
        .await;
    close_postgres_offer_import_fixture(admin, pool, &schema).await;
}

#[tokio::test]
async fn catalog_http_offer_cannot_reuse_an_additional_episode_file() {
    exercise_catalog_http_offer_imports(None, OfferImportScenario::ForeignEpisodeFile).await;
}

#[tokio::test]
async fn catalog_http_offer_recovers_an_episode_after_cataloging_before_promotion() {
    exercise_catalog_http_offer_imports(None, OfferImportScenario::UnpromotedEpisodeFile).await;
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL test database"]
async fn postgres_catalog_http_offer_recovers_an_episode_after_cataloging_before_promotion() {
    let Some((admin, pool, schema)) = postgres_offer_import_fixture().await else {
        return;
    };
    exercise_catalog_http_offer_imports(
        Some(pool.clone()),
        OfferImportScenario::UnpromotedEpisodeFile,
    )
    .await;
    close_postgres_offer_import_fixture(admin, pool, &schema).await;
}

#[tokio::test]
async fn catalog_http_offer_recovers_a_promoted_episode_with_an_additional_file() {
    exercise_catalog_http_offer_imports(None, OfferImportScenario::PromotedEpisodeWithAdditional)
        .await;
}

#[tokio::test]
async fn catalog_http_offer_preserves_another_primary_when_resuming() {
    exercise_catalog_http_offer_imports(None, OfferImportScenario::CompetingPrimary).await;
}

#[tokio::test]
async fn catalog_http_offer_refuses_different_bytes_at_its_cataloged_destination() {
    exercise_catalog_http_offer_imports(None, OfferImportScenario::DifferentDestinationBytes).await;
}

#[tokio::test]
async fn catalog_http_offer_refuses_a_missing_file_at_its_cataloged_destination() {
    exercise_catalog_http_offer_imports(None, OfferImportScenario::MissingDestinationFile).await;
}

#[tokio::test]
async fn catalog_http_transfer_failure_records_history_without_automatic_blocklisting() {
    use scryer_application::{failed_download_handler, tracked_downloads::TrackedDownloadService};
    use scryer_domain::TrackedDownloadState;

    let fixture = Box::pin(prepare_offer_import_fixture(None, false)).await;
    let app = &fixture.harness.app;
    let mut offer_job = fixture.failed_job.clone();
    let reason_code = offer_job
        .attention_reason_code
        .clone()
        .expect("client failure code");
    offer_job.is_scryer_origin = true;
    let offer_item_id = offer_job.download_client_item_id.clone();
    let mut tracker = TrackedDownloadService::new();
    let offer = tracker
        .track(app, offer_job.clone())
        .await
        .unwrap()
        .download_id;
    assert_eq!(offer, fixture.failed_id);
    let tracked = tracker.get_mut_by_download_id(offer).unwrap();
    failed_download_handler::check(tracked);
    assert_eq!(tracked.state, TrackedDownloadState::FailedPending);
    failed_download_handler::process_failed(app, tracked).await;
    assert_eq!(tracked.state, TrackedDownloadState::Failed);
    assert!(
        tracker
            .persist_terminal_state_by_download_id(app, offer, TrackedDownloadState::Failed)
            .await
    );

    let events = app
        .list_domain_events(
            &fixture.harness.actor,
            &DomainEventFilter {
                event_types: Some(vec![DomainEventType::DownloadFailed]),
                limit: 20,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(events.iter().any(|event| match &event.payload {
        DomainEventPayload::DownloadFailed(failure) => {
            failure.download_id.as_deref() == Some(offer_item_id.as_str())
                && failure.reason_code.as_deref() == Some(reason_code.as_str())
        }
        _ => false,
    }));
    let count_blocklist = || async {
        SqlRuntime::fetch_optional(
            fixture.datastore.read_exec(),
            "SELECT COUNT(*) AS total FROM blocklist WHERE title_id = 'failed-movie'",
            &[],
        )
        .await
        .unwrap()
        .unwrap()
        .i64("total")
        .unwrap()
    };
    assert_eq!(count_blocklist().await, 0);
    failed_download_handler::check(tracker.get_mut_by_download_id(offer).unwrap());
    assert_eq!(
        tracker.get_by_download_id(offer).unwrap().state,
        TrackedDownloadState::Failed
    );

    let submissions = DownloadSubmissionStore::new(fixture.datastore.clone());
    let mut ordinary_submission = submissions
        .find_by_canonical_download_id(&offer)
        .await
        .unwrap()
        .unwrap();
    let ordinary_id = DownloadId::new();
    ordinary_submission.download_id = ordinary_id;
    ordinary_submission.download_client_item_id = "fixture-ordinary-failed".into();
    ordinary_submission.source_title = Some("Another Fixture Film".into());
    ordinary_submission.request_signature = None;
    offer_job.download_id = Some(ordinary_id.to_wire());
    offer_job.download_client_item_id = ordinary_submission.download_client_item_id.clone();
    offer_job.id = offer_job.download_client_item_id.clone();
    offer_job.title_name = "Another Fixture Film".into();
    submissions
        .record_submission(ordinary_submission)
        .await
        .unwrap();
    let ordinary = tracker.track(app, offer_job).await.unwrap().download_id;
    let tracked = tracker.get_mut_by_download_id(ordinary).unwrap();
    failed_download_handler::check(tracked);
    assert_eq!(tracked.state, TrackedDownloadState::FailedPending);
    failed_download_handler::process_failed(app, tracked).await;
    assert_eq!(tracked.state, TrackedDownloadState::Failed);
    assert_eq!(count_blocklist().await, 1);

    // The manual command asks the same handler to confirm the blocklist write.
    let tracked = tracker.get_mut_by_download_id(offer).unwrap();
    tracked.state = TrackedDownloadState::FailedPending;
    tracked.manual_failure_cleanup = true;
    tracked.skip_reacquire_on_failure = true;
    failed_download_handler::process_failed(app, tracked).await;
    assert_eq!(tracked.state, TrackedDownloadState::Failed);
    assert_eq!(count_blocklist().await, 2);
}

struct GrabbedFailureHistory(Vec<DownloadQueueItem>);

#[async_trait::async_trait]
impl DownloadClient for GrabbedFailureHistory {
    async fn submit_download(
        &self,
        _: &scryer_application::DownloadClientAddRequest,
    ) -> scryer_application::AppResult<scryer_application::DownloadGrabResult> {
        unreachable!("the grabbed-scope failure scan does not submit downloads")
    }

    async fn list_history(&self) -> scryer_application::AppResult<Vec<DownloadQueueItem>> {
        Ok(self.0.clone())
    }
}

#[tokio::test]
async fn grabbed_scope_failure_scan_skips_failed_offers_but_handles_ordinary_http() {
    Box::pin(check_grabbed_scope_failure_scan(false)).await;
}

#[tokio::test]
async fn grabbed_scope_failure_scan_skips_failed_offers_after_link_is_pruned() {
    Box::pin(check_grabbed_scope_failure_scan(true)).await;
}

async fn check_grabbed_scope_failure_scan(prune_offer_link: bool) {
    use scryer_application::catalog_sources::offer_downloads::parse_offer_download_link_key;
    use scryer_application::{
        AcquisitionScopeState, AcquisitionScopeStateRepository, AcquisitionScopeStatus,
    };
    use scryer_infrastructure_library::media::libraries::state_store::WantedStore;

    let fixture = Box::pin(prepare_offer_import_fixture(None, false)).await;
    let offer_job = &fixture.failed_job;
    let submissions = DownloadSubmissionStore::new(fixture.datastore.clone());
    let mut downloaded = submissions
        .find_by_canonical_download_id(&fixture.failed_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        downloaded
            .request_signature
            .as_deref()
            .and_then(parse_offer_download_link_key),
        Some(fixture.failed_id),
    );
    if prune_offer_link {
        let removed = SqlRuntime::execute_write(
            &fixture.datastore,
            "fixture_prune_offer_link_before_failure_scan",
            "DELETE FROM ps_catalog_offer_downloads WHERE download_id = {}",
            vec![SqlArg::Text(fixture.failed_id.to_string())],
        )
        .await
        .unwrap();
        assert_eq!(removed, 1);
    } else {
        // A legacy submission without a signature still uses the batched lookup.
        SqlRuntime::execute_write(
            &fixture.datastore,
            "fixture_clear_offer_signature_before_failure_scan",
            "UPDATE download_submissions SET request_signature = NULL WHERE id = {}",
            vec![SqlArg::Text(fixture.failed_id.to_string())],
        )
        .await
        .unwrap();
    }
    let ordinary_id = DownloadId::new();
    downloaded.download_id = ordinary_id;
    downloaded.download_client_item_id = "fixture-grabbed-http".into();
    downloaded.source_title = Some("Automatically Grabbed Film".into());
    downloaded.purpose = scryer_application::DownloadSubmissionPurpose::Standard;
    downloaded.request_signature = None;
    submissions.record_submission(downloaded).await.unwrap();

    let wanted = Arc::new(WantedStore::new(fixture.datastore.clone()));
    let timestamp = chrono::Utc::now().to_rfc3339();
    wanted
        .upsert_acquisition_scope_state(&AcquisitionScopeState {
            id: "fixture-grabbed-scope".into(),
            title_id: "failed-movie".into(),
            title_name: None,
            title_slug: None,
            title_facet: None,
            library_id: None,
            library_name: None,
            library_slug: None,
            episode_id: None,
            collection_id: None,
            series_movie_link_id: None,
            season_number: None,
            episode_number: None,
            media_type: "movie".into(),
            last_search_at: None,
            status: AcquisitionScopeStatus::Grabbed,
            grabbed_release: Some(json!({"title": "Automatically Grabbed Film"}).to_string()),
            landed_bar: None,
            latest_release_decision: None,
            mismatch_recovery_eligible: false,
            profile_slot: scryer_domain::ProfileSlot::main(),
            created_at: timestamp.clone(),
            updated_at: timestamp,
        })
        .await
        .unwrap();
    let app_with_history = |history| {
        fixture.harness.app.with_test_overrides(|builder| {
            builder
                .with_acquisition_scope_states(wanted.clone())
                .with_download_client(Arc::new(GrabbedFailureHistory(history)))
        })
    };
    let event_filter = DomainEventFilter {
        event_types: Some(vec![
            DomainEventType::DownloadFailed,
            DomainEventType::ReleaseBlocklisted,
        ]),
        limit: 20,
        ..Default::default()
    };
    let offer_only = app_with_history(vec![offer_job.clone()]);
    for _ in 0..2 {
        Box::pin(scryer_application::testing::scan_grabbed_download_failures(
            &offer_only,
        ))
        .await;
    }
    assert!(
        offer_only
            .list_domain_events(&fixture.harness.actor, &event_filter)
            .await
            .unwrap()
            .is_empty()
    );
    let count_blocklist = || async {
        SqlRuntime::fetch_optional(
            fixture.datastore.read_exec(),
            "SELECT COUNT(*) AS total FROM blocklist WHERE title_id = 'failed-movie'",
            &[],
        )
        .await
        .unwrap()
        .unwrap()
        .i64("total")
        .unwrap()
    };
    assert_eq!(count_blocklist().await, 0);

    let mut ordinary_job = offer_job.clone();
    ordinary_job.id = "fixture-grabbed-http".into();
    ordinary_job.download_client_item_id = ordinary_job.id.clone();
    ordinary_job.download_id = Some(ordinary_id.to_wire());
    ordinary_job.title_name = "Automatically Grabbed Film".into();
    let both_failed = app_with_history(vec![offer_job.clone(), ordinary_job]);
    Box::pin(scryer_application::testing::scan_grabbed_download_failures(
        &both_failed,
    ))
    .await;
    let events = both_failed
        .list_domain_events(&fixture.harness.actor, &event_filter)
        .await
        .unwrap();
    let failures = events
        .iter()
        .filter_map(|event| match &event.payload {
            DomainEventPayload::DownloadFailed(failed) => failed.download_id.as_deref(),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(failures, ["fixture-grabbed-http"]);
    assert_eq!(count_blocklist().await, 1);
}

#[tokio::test]
async fn queued_catalog_offer_reuses_durable_result_before_unreadable_release_evidence() {
    Box::pin(check_queued_offer_with_unreadable_evidence(true)).await;
}

#[tokio::test]
async fn queued_catalog_offer_defers_unreadable_release_evidence_without_durable_result() {
    Box::pin(check_queued_offer_with_unreadable_evidence(false)).await;
}

async fn check_queued_offer_with_unreadable_evidence(prior_import: bool) {
    use scryer_application::catalog_sources::offer_downloads::OFFER_COMPLETION_PARAMETER;
    use scryer_domain::ImportStatus;

    let mut fixture = Box::pin(prepare_offer_import_fixture(None, true)).await;
    let source = &fixture.manual_source;
    let app = &fixture.harness.app;
    let actor = &fixture.harness.actor;
    assert!(
        source
            .parameters
            .iter()
            .any(|(key, value)| { key == OFFER_COMPLETION_PARAMETER && value == "1" })
    );
    if prior_import {
        let result = Box::pin(scryer_application::import_completed_download(
            app, actor, source,
        ))
        .await
        .unwrap();
        assert_eq!(result.decision, ImportDecision::Imported);
    }

    // No tracker runs here. Closing its command channel makes the worker look
    // the source up in the client instead of waiting for a reply.
    drop(fixture.command_rx.take());

    let submissions = DownloadSubmissionStore::new(fixture.datastore.clone());
    let mut shadow = submissions
        .find_by_canonical_download_id(&fixture.manual_id)
        .await
        .unwrap()
        .unwrap();
    let shadow_id = DownloadId::new();
    shadow.download_id = shadow_id;
    shadow.download_client_item_id = "fixture-unreadable-offer-evidence".into();
    shadow.request_signature = None;
    submissions.record_submission(shadow).await.unwrap();
    let observed_id = source.download_id.as_deref().unwrap();
    SqlRuntime::execute_write(
        &fixture.datastore,
        "fixture_unreadable_offer_release_evidence",
        "UPDATE download_submissions SET download_id = {}, release_size_bytes = {} WHERE id = {}",
        vec![
            SqlArg::Text(observed_id.into()),
            SqlArg::Text("synthetic unreadable size".into()),
            SqlArg::Text(shadow_id.to_string()),
        ],
    )
    .await
    .unwrap();
    assert!(matches!(
        submissions
            .list_by_download_id(Some(&source.client_id), "http", observed_id)
            .await,
        Err(scryer_application::AppError::RepositoryFailure { .. })
    ));
    let payload = json!({
        "requested_by_user_id": actor.id,
        "title_id": "linked-show",
        "download_client_item_id": source.download_client_item_id,
        "client_id": source.client_id,
        "client_type": "http",
        "files": [{
            "file_path": source.dest_dir,
            "episode_ids": ["manual-episode"],
        }],
        "requested_at": chrono::DateTime::<chrono::Utc>::UNIX_EPOCH.to_rfc3339(),
    });
    let import_id = fixture
        .imports
        .queue_import_request_with_identity_for_download(
            fixture.manual_locator.clone(),
            "manual_import".into(),
            payload.to_string(),
            None,
            Some(&fixture.manual_id),
        )
        .await
        .unwrap();
    let stop = tokio_util::sync::CancellationToken::new();
    let worker = tokio::spawn(
        scryer_application::start_background_manual_import_poller_with_clock(
            app.clone(),
            stop.child_token(),
            || chrono::DateTime::<chrono::Utc>::UNIX_EPOCH,
        ),
    );
    let (status, json) = tokio::time::timeout(crate::common::WAIT_UNTIL_TIMEOUT, async {
        loop {
            let record = fixture
                .imports
                .get_import_by_id(&import_id)
                .await
                .unwrap()
                .unwrap();
            if let Some(result) = record.result_json {
                break (record.status, result);
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the offer's queued manual import records its outcome");
    stop_offer_poller(stop, worker).await;
    if prior_import {
        assert_eq!(status, ImportStatus::Skipped, "{json}");
        let result: scryer_domain::ImportResult = serde_json::from_str(&json).unwrap();
        assert_eq!(
            result.skip_reason,
            Some(scryer_domain::ImportSkipReason::AlreadyImported)
        );
    } else {
        assert_eq!(status, ImportStatus::Pending, "{json}");
        let result: scryer_application::ManualImportExecutionResult =
            serde_json::from_str(&json).unwrap();
        assert_eq!(result.evidence_retry_attempts, 1);
        assert!(result.next_retry_at.is_some());
    }
}

#[tokio::test]
async fn guarded_episode_promotion_is_atomic_in_sqlite() {
    Box::pin(check_atomic_episode_promotion(None)).await;
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL test database"]
async fn guarded_episode_promotion_is_atomic_in_postgres() {
    let Some((admin, pool, schema)) = postgres_offer_import_fixture().await else {
        return;
    };
    Box::pin(check_atomic_episode_promotion(Some(pool.clone()))).await;
    close_postgres_offer_import_fixture(admin, pool, &schema).await;
}

async fn check_atomic_episode_promotion(postgres: Option<sqlx::PgPool>) {
    let fixture = Box::pin(prepare_offer_import_fixture(postgres, true)).await;
    let store = &fixture.media_files;
    let title_id = "linked-show";
    let source = "fixture-episode-source.mkv";
    let file = |name| scryer_application::InsertMediaFileInput {
        title_id: title_id.into(),
        file_path: fixture
            .library
            .path()
            .join(name)
            .to_string_lossy()
            .into_owned(),
        original_file_path: Some(source.into()),
        size_bytes: 10,
        ..Default::default()
    };
    let offered = store
        .insert_media_file(&file("fixture-episode-offer.mkv"))
        .await
        .unwrap();
    let competing = store
        .insert_media_file(&file("fixture-episode-primary.mkv"))
        .await
        .unwrap();
    SqlRuntime::execute_write(
        &fixture.datastore,
        "fixture_episode_roles",
        "INSERT INTO file_episode_map (file_id, episode_id, role)
         VALUES ({}, 'linked-episode', 'additional'), ({}, 'manual-episode', 'additional'),
                ({}, 'manual-episode', 'primary')",
        vec![
            SqlArg::Text(offered.clone()),
            SqlArg::Text(offered.clone()),
            SqlArg::Text(competing.clone()),
        ],
    )
    .await
    .unwrap();
    let episodes = ["linked-episode".to_owned(), "manual-episode".to_owned()];
    store
        .promote_episode_file_without_replacement(title_id, &[], &offered, source)
        .await
        .unwrap();
    let refusal = store
        .promote_episode_file_without_replacement(title_id, &episodes, &offered, source)
        .await
        .unwrap_err();
    assert_eq!(
        refusal.reason(),
        Some(scryer_application::error_reasons::import::OFFER_DESTINATION_OCCUPIED)
    );
    let after_refusal = store
        .list_live_media_files_for_episode_ids(title_id, &episodes)
        .await
        .unwrap();
    let offered_row = after_refusal
        .iter()
        .find(|row| row.media_file.id == offered)
        .unwrap();
    assert!(offered_row.primary_episode_ids.is_empty());
    let competing_row = after_refusal
        .iter()
        .find(|row| row.media_file.id == competing)
        .unwrap();
    assert_eq!(competing_row.primary_episode_ids, ["manual-episode"]);

    SqlRuntime::execute_write(
        &fixture.datastore,
        "fixture_release_episode_primary",
        "UPDATE file_episode_map SET role = 'additional' WHERE file_id = {}",
        vec![SqlArg::Text(competing)],
    )
    .await
    .unwrap();
    let duplicated = [
        episodes[0].clone(),
        episodes[1].clone(),
        episodes[0].clone(),
    ];
    store
        .promote_episode_file_without_replacement(title_id, &duplicated, &offered, source)
        .await
        .unwrap();
    let after_promotion = store
        .list_live_media_files_for_episode_ids(title_id, &episodes)
        .await
        .unwrap();
    let offered_row = after_promotion
        .iter()
        .find(|row| row.media_file.id == offered)
        .unwrap();
    assert_eq!(offered_row.primary_episode_ids.as_slice(), &episodes);
}

#[tokio::test]
async fn catalog_http_offer_recovers_cleanup() {
    exercise_catalog_http_offer_imports(None, OfferImportScenario::CleanupRecovery).await;
}

#[tokio::test]
#[ignore = "requires SCRYER_TEST_POSTGRES_URL pointing to an isolated PostgreSQL test database"]
async fn postgres_catalog_http_offer_recovers_cleanup() {
    let Some((admin, pool, schema)) = postgres_offer_import_fixture().await else {
        return;
    };
    exercise_catalog_http_offer_imports(Some(pool.clone()), OfferImportScenario::CleanupRecovery)
        .await;
    close_postgres_offer_import_fixture(admin, pool, &schema).await;
}

async fn postgres_offer_import_fixture() -> Option<(sqlx::PgPool, sqlx::PgPool, String)> {
    let Ok(url) = std::env::var("SCRYER_TEST_POSTGRES_URL") else {
        return None;
    };
    let admin = sqlx::PgPool::connect(&url).await.unwrap();
    let schema = format!("ps_offer_import_{}", uuid::Uuid::new_v4().simple());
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
    use scryer_infrastructure_datastore::{MigrationMode, postgres, ps_migrations};
    postgres::replay_source_catalog_for_fresh_install(&pool, None)
        .await
        .unwrap();
    ps_migrations::postgres::run_ps_migrations(&pool, MigrationMode::Apply)
        .await
        .unwrap();
    Some((admin, pool, schema))
}

async fn close_postgres_offer_import_fixture(
    admin: sqlx::PgPool,
    pool: sqlx::PgPool,
    schema: &str,
) {
    pool.close().await;
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!("DROP SCHEMA {schema} CASCADE")))
        .execute(&admin)
        .await
        .unwrap();
}

async fn configure_postgres_offer_catalog(
    harness: &mut Harness,
    datastore: &StoreDatastore,
    titles: &[(&str, MediaFacet)],
) {
    use scryer_infrastructure_library::media::{
        libraries::store::LibraryStore, shows::store::ShowStore, titles::store::TitleStore,
    };

    let title_store = Arc::new(TitleStore::new(datastore.clone()));
    let show_store = Arc::new(ShowStore::new(datastore.clone()));
    let libraries = Arc::new(LibraryStore::new(datastore.clone()));
    let mut root_ids = std::collections::HashMap::new();
    for (title_id, facet) in titles {
        let library_id = scryer_domain::default_library_id_for_facet(facet);
        let root_id = if let Some(root_id) = root_ids.get(&library_id) {
            String::clone(root_id)
        } else {
            let fixture = harness
                .ctx
                .libraries
                .get_by_id(&library_id)
                .await
                .unwrap()
                .unwrap();
            let roots = fixture
                .roots
                .into_iter()
                .map(|root| scryer_application::LibraryRootDraft {
                    id: None,
                    path: root.path,
                    is_default: root.is_default,
                })
                .collect::<Vec<_>>();
            let library = libraries
                .update(&library_id, fixture.name, fixture.slug, roots)
                .await
                .unwrap();
            let root_id = library.roots[0].id.clone();
            root_ids.insert(library_id, root_id.clone());
            root_id
        };
        let mut title = harness
            .ctx
            .titles
            .get_by_id(title_id)
            .await
            .unwrap()
            .unwrap();
        title.root_folder_id = root_id;
        title_store.create(title).await.unwrap();
    }
    let catalog_store = Arc::new(CatalogSourceStore::new(datastore.clone()));
    let events = Arc::new(DomainCatalogSourceEvents::new());
    let list_port = reqwest::Url::parse(&harness.list_server.uri())
        .unwrap()
        .port()
        .unwrap();
    let runtime = Arc::new(
        CatalogSourcesRuntime::with_sync_limits(
            catalog_store.clone(),
            Arc::new(KeyedSourceUrlCipher::new(
                harness.ctx.db.encryption_key_state(),
            )),
            Arc::new(HttpCatalogListFetcher::for_fixture_ports(
                FetchLimits::default(),
                &[list_port],
            )),
            events.clone(),
            Arc::new(SystemCatalogClock),
            Arc::new(CatalogLocalFactsStore::new(datastore.clone())),
            SyncLimits::default(),
        )
        .with_domain_events(events)
        .with_offer_downloads(catalog_store),
    );
    harness.app = harness.app.with_test_overrides(|builder| {
        builder
            .with_test_titles(title_store)
            .with_shows(show_store)
            .with_libraries(libraries)
            .with_catalog_sources(runtime.clone())
    });
    harness.runtime = runtime;
    harness.app.recover_catalog_sources().await.unwrap();
}

const OFFER_FIXTURE_BYTES: &[u8] =
    include_bytes!("../../../../tests/fixtures/import/h264_720p_aac.mkv");

/// Keep the probed streams and runtime of the short Matroska fixture, but
/// give the one-minute synthetic movie a plausible container size. The
/// appended EBML Void is inside the segment and carries no media.
fn offer_fixture_media() -> Vec<u8> {
    let mut bytes = OFFER_FIXTURE_BYTES.to_vec();
    const SEGMENT_SIZE_OFFSET: usize = 44;
    const PADDING: u32 = 800_000;
    assert_eq!(&bytes[40..44], &[0x18, 0x53, 0x80, 0x67]);
    let added = u64::from(PADDING) + 4;
    let size = u64::from_be_bytes(bytes[SEGMENT_SIZE_OFFSET..52].try_into().unwrap());
    bytes[SEGMENT_SIZE_OFFSET..52].copy_from_slice(&(size + added).to_be_bytes());
    bytes.push(0xec);
    bytes.extend_from_slice(&(0x20_0000 | PADDING).to_be_bytes()[1..]);
    bytes.resize(bytes.len() + PADDING as usize, 0);
    bytes
}

struct OfferImportFixture {
    harness: Harness,
    datastore: StoreDatastore,
    client: Arc<PrioritizedDownloadClientRouter>,
    media_files: Arc<MediaFileStore>,
    imports: Arc<ImportStore>,
    ids: Vec<DownloadId>,
    completions: Vec<CompletedDownload>,
    manual_id: DownloadId,
    manual_source: CompletedDownload,
    manual_locator: ClientJobLocator,
    failed_id: DownloadId,
    failed_job: DownloadQueueItem,
    foreign_path: std::path::PathBuf,
    command_rx: Option<
        tokio::sync::mpsc::Receiver<scryer_application::tracked_downloads::TrackedDownloadCommand>,
    >,
    _media: MockServer,
    library: tempfile::TempDir,
    _output: tempfile::TempDir,
}

#[derive(Clone, Copy)]
enum OfferImportScenario {
    LinkedTargets,
    Manual,
    PlacementRecovery,
    ForeignEpisodeFile,
    UnpromotedEpisodeFile,
    CompetingPrimary,
    PromotedEpisodeWithAdditional,
    DifferentDestinationBytes,
    MissingDestinationFile,
    CleanupRecovery,
}

async fn exercise_catalog_http_offer_imports(
    postgres: Option<sqlx::PgPool>,
    scenario: OfferImportScenario,
) {
    let is_postgres = postgres.is_some();
    let mut fixture = Box::pin(prepare_offer_import_fixture(postgres, true)).await;
    let (stop, poller, payload) = Box::pin(complete_automatic_offers(&mut fixture)).await;
    if matches!(scenario, OfferImportScenario::Manual) {
        Box::pin(check_queued_manual_offer(&fixture, payload, is_postgres)).await;
    }
    stop_offer_poller(stop, poller).await;
    match scenario {
        OfferImportScenario::LinkedTargets => Box::pin(check_linked_offer_targets(&fixture)).await,
        OfferImportScenario::Manual => {}
        OfferImportScenario::PlacementRecovery => {
            Box::pin(check_offer_placement_recovery(&fixture)).await
        }
        OfferImportScenario::ForeignEpisodeFile
        | OfferImportScenario::UnpromotedEpisodeFile
        | OfferImportScenario::CompetingPrimary
        | OfferImportScenario::PromotedEpisodeWithAdditional
        | OfferImportScenario::DifferentDestinationBytes
        | OfferImportScenario::MissingDestinationFile => {
            Box::pin(check_occupied_offer_destination(&fixture, scenario)).await
        }
        OfferImportScenario::CleanupRecovery => {
            Box::pin(check_offer_cleanup_recovery(&fixture)).await
        }
    }
}

async fn prepare_offer_import_fixture(
    postgres: Option<sqlx::PgPool>,
    seed_failed_state: bool,
) -> OfferImportFixture {
    let bytes = offer_fixture_media();
    let media = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/download.mkv"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(bytes.to_vec()))
        .mount(&media)
        .await;
    Mock::given(method("GET"))
        .and(path("/missing.mkv"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&media)
        .await;
    let media_url = format!("{}/download.mkv", media.uri());
    let missing_url = format!("{}/missing.mkv", media.uri());
    let mut harness = Harness::new(
        format!(
            "#EXTM3U\n#EXTINF:-1 group-title=\"Movies\",Unrelated Film (2002)\n{media_url}\n\
         #EXTINF:-1 group-title=\"Series\",Unrelated Show S05E19\n{media_url}\n\
         #EXTINF:-1 group-title=\"Series\",Other Show S06E12\n{media_url}\n\
         #EXTINF:-1 group-title=\"Movies\",Missing Film (2003)\n{missing_url}\n"
        ),
        true,
    )
    .await;
    let datastore = postgres.as_ref().map_or_else(
        || harness.ctx.db.datastore(),
        |pool| StoreDatastore::Postgres { pool: pool.clone() },
    );
    // The worker reloads the actor from SQLite and permissions from
    // the library repository, which follows the fixture backend.
    if postgres.is_some() {
        scryer_infrastructure_identity::users::store::UserStore::new(datastore.clone())
            .create(harness.actor.clone())
            .await
            .unwrap();
    }
    let libraries = scryer_infrastructure_library::media::libraries::store::LibraryStore::new(
        datastore.clone(),
    );
    scryer_application::LibraryRepository::set_app_permission_mask_for_user(
        &libraries,
        &harness.actor.id,
        harness.actor.authorization.app,
    )
    .await
    .unwrap();
    seed_typed_settings_definitions(&harness.ctx).await;
    seed_library_settings_definitions(&harness.ctx).await;
    for category in ["movie", "series"] {
        harness
            .ctx
            .settings_store
            .upsert_setting_value(
                "system",
                "import.mode",
                Some(category.to_owned()),
                "\"move\"",
                "test",
                None,
            )
            .await
            .unwrap();
    }
    let library = tempfile::tempdir().unwrap();
    let movie_root = library.path().join("movies");
    let series_root = library.path().join("series");
    tokio::fs::create_dir(&movie_root).await.unwrap();
    tokio::fs::create_dir(&series_root).await.unwrap();
    configure_default_library_root(&harness.ctx, MediaFacet::Movie, &movie_root).await;
    configure_default_library_root(&harness.ctx, MediaFacet::Series, &series_root).await;
    harness.add_movie("linked-movie", "Linked Film", 2001).await;
    harness.add_movie("failed-movie", "Failed Film", 2003).await;
    harness
        .add_title("linked-show", "Linked Show", 2001, MediaFacet::Series)
        .await;
    harness.add_episode("linked-episode", "linked-show").await;
    sqlx::query("UPDATE titles SET runtime_minutes = 1 WHERE id = ?")
        .bind("linked-movie")
        .execute(harness.ctx.db.pool())
        .await
        .unwrap();
    sqlx::query("UPDATE episodes SET duration_seconds = 1 WHERE id = ?")
        .bind("linked-episode")
        .execute(harness.ctx.db.pool())
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO episodes (id, title_id, episode_type, episode_number, season_number,
                              created_at, monitored, duration_seconds)
         VALUES ('manual-episode', 'linked-show', 'standard', '2', '1', '2026-01-01T00:00:00Z', 1, 1)",
    ).execute(harness.ctx.db.pool()).await.unwrap();
    if let Some(pool) = &postgres {
        configure_postgres_offer_catalog(
            &mut harness,
            &datastore,
            &[
                ("linked-movie", MediaFacet::Movie),
                ("failed-movie", MediaFacet::Movie),
                ("linked-show", MediaFacet::Series),
            ],
        )
        .await;
        sqlx::query(
            "INSERT INTO episodes (id, title_id, episode_type, episode_number, season_number,
                      created_at, monitored, duration_seconds)
                     VALUES ($1, $2, 'standard', '1', '1', CURRENT_TIMESTAMP, true, 1),
                            ('manual-episode', $2, 'standard', '2', '1', CURRENT_TIMESTAMP, true, 1)",
        )
        .bind("linked-episode")
        .bind("linked-show")
        .execute(pool)
        .await
        .unwrap();
    }
    harness
        .app
        .save_quality_profile_settings(
            &harness.actor,
            scryer_application::SaveQualityProfileSettings {
                profiles: vec![scryer_application::builtin_default_quality_profile()],
                replace_existing: true,
                global_profile_id: Some(
                    scryer_application::BUILTIN_DEFAULT_QUALITY_PROFILE_ID.into(),
                ),
                category_selections: Vec::new(),
                global_scoring_persona: None,
                category_persona_selections: Vec::new(),
            },
        )
        .await
        .unwrap();

    let config_store = Arc::new(DownloadClientConfigStore::new(
        datastore.clone(),
        harness.ctx.db.encryption_key_state(),
    ));
    let output = tempfile::tempdir().unwrap();
    let now = chrono::Utc::now();
    let config = config_store
        .create(DownloadClientConfig {
            id: format!("offer-import-{}", uuid::Uuid::new_v4()),
            name: "Offer import fixture".into(),
            client_type: "http".into(),
            config_json: json!({"download_dir": output.path()}).to_string(),
            client_priority: 1,
            is_enabled: true,
            status: Default::default(),
            last_error: None,
            last_seen_at: None,
            proxy_config_id: None,
            created_at: now,
            updated_at: now,
        })
        .await
        .unwrap();
    if postgres.is_some() {
        // The application harness still resolves client settings in SQLite;
        // the native router and workflow receipts use the PostgreSQL fixture.
        DownloadClientConfigStore::new(
            harness.ctx.db.datastore(),
            harness.ctx.db.encryption_key_state(),
        )
        .create(config.clone())
        .await
        .unwrap();
    }
    for scope in ["movie", "series"] {
        harness
            .app
            .update_download_client_routing(
                &harness.actor,
                scope,
                vec![scryer_application::DownloadClientRoutingSettingsEntry {
                    client_id: config.id.clone(),
                    enabled: true,
                    category: None,
                    recent_queue_priority: None,
                    older_queue_priority: None,
                    remove_completed: true,
                    remove_failed: true,
                    seeding_profile_id: None,
                }],
            )
            .await
            .unwrap();
    }
    let fixture_port = |url: &str| reqwest::Url::parse(url).unwrap().port().unwrap();
    let list_port = fixture_port(&harness.list_server.uri());
    let media_port = fixture_port(&media.uri());
    let repository = harness.runtime.offer_downloads.as_ref().unwrap().clone();
    let resolver = Arc::new(OfferUrlResolver::new(
        Arc::new(HttpCatalogListFetcher::for_fixture_ports(
            FetchLimits::default(),
            &[list_port],
        )),
        Arc::new(KeyedSourceUrlCipher::new(
            harness.ctx.db.encryption_key_state(),
        )),
        SyncLimits::default(),
    ));
    let client = Arc::new(
        PrioritizedDownloadClientRouter::new(
            config_store,
            harness.ctx.settings_store.clone(),
            harness.ctx.staged_nzb_store.clone(),
            Arc::new(tokio::sync::Semaphore::new(1)),
            None,
        )
        .with_catalog_offer_fixture(repository, resolver, &[media_port]),
    );
    let media_files = Arc::new(MediaFileStore::new(datastore.clone()));
    let imports = Arc::new(ImportStore::new(datastore.clone()));
    let submissions = Arc::new(DownloadSubmissionStore::new(datastore.clone()));
    let (commands, command_rx) = tokio::sync::mpsc::channel(4);
    harness.app = harness.app.with_test_overrides(|builder| {
        builder
            .with_download_client(client.clone())
            .with_file_importer(Arc::new(FsFileImporter::new()))
            .with_media_files(media_files.clone())
            .with_import_artifacts(imports.clone())
            .with_imports(imports.clone())
            .with_download_registry(Arc::new(DownloadRegistryStore::new(datastore.clone())))
            .with_download_submissions(submissions.clone())
            .with_tracked_download_handle(
                scryer_application::tracked_downloads::TrackedDownloadHandle::new(commands),
            )
    });
    harness.schema =
        scryer_interface::build_schema(harness.app.clone(), harness.ctx.auth_runtime.clone());

    let source = harness
        .create(json!({
            "name": "Offer import fixture", "origin": "URL", "url": harness.source_url()
        }))
        .await;
    let source_id = source["id"].as_str().unwrap();
    harness.data(
        "mutation($id: ID!) { configureCatalogSourceAcquisition(id: $id, enabled: true, connections: 1) { id } }",
        json!({"id": source_id}),
    ).await;
    let sync = harness
        .data(
            "mutation($id: ID!) { syncCatalogSource(id: $id) { snapshotId } }",
            json!({"id": source_id}),
        )
        .await;
    let snapshot = sync["syncCatalogSource"]["snapshotId"].as_str().unwrap();
    harness
        .wait_for_snapshot(source_id, snapshot, "ACTIVE")
        .await;
    let offers = SqlRuntime::fetch_all(
        datastore.read_exec(),
        "SELECT id, kind FROM ps_catalog_offers WHERE snapshot_id = {} ORDER BY ordinal LIMIT 4",
        &[SqlArg::Text(snapshot.to_owned())],
    )
    .await
    .unwrap();
    assert_eq!(offers.len(), 4);
    let input = offers.iter().enumerate().map(|(index, row)| {
        let id = row.text("id").unwrap();
        let kind = row.text("kind").unwrap();
        match kind.as_str() {
            "movie" if index == 3 => json!({"offerId": id, "target": {"titleId": "failed-movie", "episodeIds": []}}),
            "movie" => json!({"offerId": id, "target": {"titleId": "linked-movie", "episodeIds": []}}),
            "episode" if index == 2 => json!({"offerId": id, "target": {"titleId": "linked-show", "episodeIds": ["manual-episode"]}}),
            "episode" => json!({"offerId": id, "target": {"titleId": "linked-show", "episodeIds": ["linked-episode"]}}),
            kind => panic!("unexpected fixture offer kind {kind}"),
        }
    }).collect::<Vec<_>>();
    let created = harness
        .data(
            "mutation($input: [CatalogOfferDownloadInput!]!) {
            downloadCatalogOffers(input: $input) { status reason downloadId }
        }",
            json!({"input": input}),
        )
        .await;
    let mut ids = created["downloadCatalogOffers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            assert_eq!(row["status"], "CREATED", "{row}");
            DownloadId::from_wire(row["downloadId"].as_str().unwrap()).unwrap()
        })
        .collect::<Vec<_>>();
    let failed_id = ids.pop().unwrap();
    let failed_job = tokio::time::timeout(crate::common::WAIT_UNTIL_TIMEOUT, async {
        loop {
            if let Some(job) = client
                .list_history()
                .await
                .unwrap()
                .into_iter()
                .find(|job| {
                    job.state == scryer_domain::DownloadQueueState::Failed
                        && job.download_id.as_deref().and_then(|id| {
                            DownloadId::from_wire(id).or_else(|| DownloadId::parse(id))
                        }) == Some(failed_id)
                })
            {
                break job;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the isolated missing media URL produces a failed offer");
    assert!(
        client
            .get_completed_download_for_source(
                &failed_job.client_id,
                &failed_job.client_type,
                &failed_job.download_client_item_id,
            )
            .await
            .unwrap()
            .is_none()
    );
    let failed_payload = client
        .get_cleanup_payload_for_source(
            &failed_job.client_id,
            &failed_job.client_type,
            &failed_job.download_client_item_id,
        )
        .await
        .unwrap()
        .expect("cleanup can still observe the failed catalog offer");
    let foreign_path = std::path::PathBuf::from(&failed_payload.download.dest_dir);
    tokio::fs::create_dir_all(foreign_path.parent().unwrap())
        .await
        .unwrap();
    tokio::fs::write(&foreign_path, &bytes).await.unwrap();
    let mut completions = tokio::time::timeout(crate::common::WAIT_UNTIL_TIMEOUT, async {
        loop {
            let completed = client.list_completed_downloads().await.unwrap();
            if ids.iter().all(|id| {
                completed.iter().any(|item| {
                    item.download_id.as_deref().and_then(|value| {
                        DownloadId::from_wire(value).or_else(|| DownloadId::parse(value))
                    }) == Some(*id)
                })
            }) {
                break completed;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the native HTTP transfers finish before the import worker starts");
    for item in &completions {
        assert_eq!(tokio::fs::read(&item.dest_dir).await.unwrap(), bytes);
    }

    let manual_id = ids.pop().unwrap();
    let manual_index = completions
        .iter()
        .position(|item| {
            item.download_id
                .as_deref()
                .and_then(|id| DownloadId::from_wire(id).or_else(|| DownloadId::parse(id)))
                == Some(manual_id)
        })
        .unwrap();
    let manual_source = completions.remove(manual_index);
    let legacy = completions
        .iter()
        .find(|item| {
            item.download_id.as_deref().is_some_and(|id| {
                DownloadId::from_wire(id).or_else(|| DownloadId::parse(id)) == Some(ids[1])
            })
        })
        .unwrap();
    let legacy_locator = ClientJobLocator::new(
        Some(legacy.client_id.as_str()),
        &legacy.client_type,
        &legacy.download_client_item_id,
    );
    let legacy_state = scryer_domain::TrackedDownloadState::CompletedWithoutImport;
    let manual_locator = ClientJobLocator::new(
        Some(&manual_source.client_id),
        &manual_source.client_type,
        &manual_source.download_client_item_id,
    );
    for (id, source, locator) in [
        (ids[1], legacy, &legacy_locator),
        (manual_id, &manual_source, &manual_locator),
    ] {
        submissions
            .record_identity_tracked_state_for_download(
                Some(&id),
                &DownloadSubmissionIdentity {
                    download_id: source.download_id.clone(),
                },
                Some(locator),
                legacy_state.as_str(),
                None,
                None,
            )
            .await
            .unwrap();
        submissions
            .update_tracked_state(locator, legacy_state.as_str())
            .await
            .unwrap();
    }

    if seed_failed_state {
        let failed_locator = ClientJobLocator::new(
            Some(&failed_job.client_id),
            &failed_job.client_type,
            &failed_job.download_client_item_id,
        );
        submissions
            .record_identity_tracked_state_for_download(
                Some(&failed_id),
                &DownloadSubmissionIdentity {
                    download_id: failed_job.download_id.clone(),
                },
                Some(&failed_locator),
                "failed",
                None,
                None,
            )
            .await
            .unwrap();
    }

    OfferImportFixture {
        harness,
        datastore,
        client,
        media_files,
        imports,
        ids,
        completions,
        manual_id,
        manual_source,
        manual_locator,
        failed_id,
        failed_job,
        foreign_path,
        command_rx: Some(command_rx),
        _media: media,
        library,
        _output: output,
    }
}

async fn complete_automatic_offers(
    fixture: &mut OfferImportFixture,
) -> (
    tokio_util::sync::CancellationToken,
    tokio::task::JoinHandle<()>,
    scryer_application::ManualImportRequestPayload,
) {
    let command_rx = fixture.command_rx.take().unwrap();
    let OfferImportFixture {
        harness,
        datastore,
        client,
        media_files,
        ids,
        completions,
        failed_id,
        failed_job,
        foreign_path,
        ..
    } = fixture;
    let bytes = offer_fixture_media();
    let legacy = completions
        .iter()
        .find(|item| {
            item.download_id
                .as_deref()
                .and_then(|id| DownloadId::from_wire(id).or_else(|| DownloadId::parse(id)))
                == Some(ids[1])
        })
        .unwrap();
    let legacy_state = scryer_domain::TrackedDownloadState::CompletedWithoutImport;
    let stop = tokio_util::sync::CancellationToken::new();
    let poller = tokio::spawn(scryer_application::start_download_queue_poller(
        harness.app.clone(),
        stop.child_token(),
        command_rx,
    ));
    tokio::time::timeout(crate::common::WAIT_UNTIL_TIMEOUT, async {
        loop {
            let queue = harness
                .app
                .list_download_queue_snapshot(&harness.actor)
                .await
                .unwrap();
            if queue.iter().any(|item| {
                item.download_client_item_id == legacy.download_client_item_id
                    && item.tracked_state == Some(legacy_state)
            }) {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the legacy item remains eligible for explicit import after startup");
    assert_eq!(
        SqlRuntime::fetch_optional(
            datastore.read_exec(),
            "SELECT COUNT(*) AS total FROM imports WHERE canonical_download_id = {}",
            &[SqlArg::Text(ids[1].to_string())],
        )
        .await
        .unwrap()
        .unwrap()
        .i64("total")
        .unwrap(),
        0,
        "the legacy offer must not import until the operator asks",
    );
    // An explicit episode selection must agree with the saved offer before
    // either manual entry point can place media.
    let wrong_mapping = scryer_application::ManualImportFileMapping {
        file_path: legacy.dest_dir.clone(),
        episode_id: Some("another-episode".into()),
        episode_ids: Vec::new(),
        series_movie_link_id: None,
        disc_selection: None,
        profile_slot: None,
    };
    let mismatch =
        Some(scryer_application::error_reasons::import::MANUAL_IMPORT_EPISODE_TARGET_UNAVAILABLE);
    let direct = tokio::time::timeout(
        crate::common::WAIT_UNTIL_TIMEOUT,
        Box::pin(scryer_application::execute_manual_import(
            &harness.app,
            &harness.actor,
            "fixture-direct-manual",
            "linked-show",
            Some(legacy),
            vec![wrong_mapping.clone()],
            None,
        )),
    )
    .await
    .unwrap()
    .unwrap_err();
    assert_eq!(direct.reason(), mismatch);
    let payload: scryer_application::ManualImportRequestPayload = serde_json::from_value(json!({
        "requested_by_user_id": harness.actor.id,
        "title_id": "linked-show",
        "download_client_item_id": legacy.download_client_item_id,
        "client_id": legacy.client_id,
        "client_type": legacy.client_type,
        "files": [wrong_mapping],
        "requested_at": chrono::Utc::now().to_rfc3339(),
    }))
    .unwrap();
    let queued = tokio::time::timeout(
        crate::common::WAIT_UNTIL_TIMEOUT,
        Box::pin(scryer_application::execute_queued_manual_import(
            &harness.app,
            "fixture-queued-manual",
            &payload,
        )),
    )
    .await
    .unwrap()
    .unwrap_err();
    assert_eq!(queued.reason(), mismatch);
    let mut failed_manual_payload = payload.clone();
    failed_manual_payload.title_id = Some("failed-movie".into());
    failed_manual_payload.download_client_item_id = failed_job.download_client_item_id.clone();
    failed_manual_payload.client_id = Some(failed_job.client_id.clone());
    failed_manual_payload.files.clear();
    let refused = tokio::time::timeout(
        crate::common::WAIT_UNTIL_TIMEOUT,
        Box::pin(scryer_application::execute_queued_manual_import(
            &harness.app,
            "fixture-failed-offer-manual",
            &failed_manual_payload,
        )),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(refused.0, scryer_domain::ImportStatus::Failed);
    let refusal: scryer_application::ManualImportExecutionResult =
        serde_json::from_str(&refused.1.unwrap()).unwrap();
    assert_eq!(
        refusal.error_code,
        Some(scryer_domain::ImportErrorCode::SourceJobFailed)
    );

    assert_eq!(tokio::fs::read(foreign_path).await.unwrap(), bytes);

    assert!(
        media_files
            .list_media_files_for_title("linked-show")
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(tokio::fs::read(&legacy.dest_dir).await.unwrap(), bytes);

    harness
        .data(
            "mutation($input: RetryTrackedDownloadImportInput!) {
            retryTrackedDownloadImport(input: $input) { kind }
        }",
            json!({"input": {
                "clientId": legacy.client_id,
                "clientType": legacy.client_type,
                "downloadClientItemId": legacy.download_client_item_id,
            }}),
        )
        .await;
    tokio::time::timeout(crate::common::WAIT_UNTIL_TIMEOUT, async {
        loop {
            let complete = SqlRuntime::fetch_optional(datastore.read_exec(),
                "SELECT COUNT(*) AS total FROM imports WHERE source_system = 'http' AND status = 'completed'", &[],
            ).await.unwrap().unwrap().i64("total").unwrap();
            if complete == 2 { break; }
            tokio::task::yield_now().await;
        }
    }).await.expect("the fresh queue poller imports both recorded completions");
    tokio::time::timeout(crate::common::WAIT_UNTIL_TIMEOUT, async {
        loop {
            let settled = SqlRuntime::fetch_optional(
                datastore.read_exec(),
                "SELECT COUNT(*) AS total FROM download_cleanup WHERE status = 'completed' AND download_id IN ({}, {}, {})",
                &[SqlArg::Text(ids[0].to_string()), SqlArg::Text(ids[1].to_string()), SqlArg::Text(failed_id.to_string())],
            )
            .await.unwrap().unwrap().i64("total").unwrap();
            if settled == 3 {
                break;
            }
            tokio::task::yield_now().await;
        }
    }).await.expect("terminal cleanup settles the offer downloads");
    let retained = client.list_history().await.unwrap();
    for item in completions.iter() {
        assert!(
            retained
                .iter()
                .any(|row| row.download_client_item_id == item.download_client_item_id)
        );
        assert_eq!(tokio::fs::read(&item.dest_dir).await.unwrap(), bytes);
    }
    let cleanup_rows = SqlRuntime::fetch_all(
        datastore.read_exec(),
        "SELECT outcome FROM download_cleanup WHERE download_id IN ({}, {})",
        &[
            SqlArg::Text(ids[0].to_string()),
            SqlArg::Text(ids[1].to_string()),
        ],
    )
    .await
    .unwrap();
    assert_eq!(cleanup_rows.len(), 2);
    assert!(
        cleanup_rows
            .iter()
            .all(|row| row.text("outcome").unwrap() == "offer_retained")
    );
    (stop, poller, payload)
}

async fn stop_offer_poller(
    stop: tokio_util::sync::CancellationToken,
    poller: tokio::task::JoinHandle<()>,
) {
    stop.cancel();
    tokio::time::timeout(crate::common::WAIT_UNTIL_TIMEOUT, poller)
        .await
        .unwrap()
        .unwrap();
}

async fn check_queued_manual_offer(
    fixture: &OfferImportFixture,
    payload: scryer_application::ManualImportRequestPayload,
    is_postgres: bool,
) {
    let OfferImportFixture {
        harness,
        imports,
        manual_id,
        manual_source,
        manual_locator,
        ..
    } = fixture;
    let bytes = offer_fixture_media();
    let mut manual_payload = payload;
    manual_payload.download_client_item_id = manual_source.download_client_item_id.clone();
    manual_payload.client_id = Some(manual_source.client_id.clone());
    manual_payload.files = vec![scryer_application::ManualImportFileMapping {
        file_path: manual_source.dest_dir.clone(),
        episode_id: None,
        episode_ids: vec!["manual-episode".into()],
        series_movie_link_id: None,
        disc_selection: None,
        profile_slot: None,
    }];
    let manual_import_id = imports
        .queue_import_request_with_identity_for_download(
            manual_locator.clone(),
            "manual_import".into(),
            serde_json::to_string(&manual_payload).unwrap(),
            None,
            Some(manual_id),
        )
        .await
        .unwrap();
    let external_lock = if is_postgres {
        let repository = harness.runtime.offer_downloads.as_ref().unwrap();
        Some(
            tokio::time::timeout(crate::common::WAIT_UNTIL_TIMEOUT, async {
                loop {
                    if let Some(lock) = repository.try_lock_offer_import(*manual_id).await.unwrap()
                    {
                        break lock;
                    }
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("the previous offer releases the advisory lock"),
        )
    } else {
        None
    };
    let manual_stop = tokio_util::sync::CancellationToken::new();
    let manual_worker = if is_postgres {
        tokio::spawn(
            scryer_application::start_background_manual_import_poller_with_clock(
                harness.app.clone(),
                manual_stop.child_token(),
                || chrono::DateTime::<chrono::Utc>::UNIX_EPOCH,
            ),
        )
    } else {
        tokio::spawn(scryer_application::start_background_manual_import_poller(
            harness.app.clone(),
            manual_stop.child_token(),
        ))
    };
    if let Some(lock) = external_lock {
        let mut deferred = tokio::time::timeout(crate::common::WAIT_UNTIL_TIMEOUT, async {
            loop {
                let record = imports
                    .get_import_by_id(&manual_import_id)
                    .await
                    .unwrap()
                    .unwrap();
                if let Some(result) = record.result_json {
                    assert_eq!(record.status, scryer_domain::ImportStatus::Pending);
                    break serde_json::from_str::<scryer_application::ManualImportExecutionResult>(
                        &result,
                    )
                    .unwrap();
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the manual worker persists its deferral");
        assert_eq!(deferred.retry_attempts, 1);
        assert_eq!(
            deferred.next_retry_at,
            Some(chrono::DateTime::<chrono::Utc>::UNIX_EPOCH + chrono::Duration::seconds(30))
        );
        lock.release().await;
        // Advance only this record's eligibility after observing and testing
        // its backoff. The real worker still owns the entire second pass.
        deferred.next_retry_at = Some(chrono::DateTime::<chrono::Utc>::UNIX_EPOCH);
        imports
            .update_import_status(
                &manual_import_id,
                scryer_domain::ImportStatus::Pending,
                Some(serde_json::to_string(&deferred).unwrap()),
            )
            .await
            .unwrap();
    }
    let manual_result = tokio::time::timeout(crate::common::WAIT_UNTIL_TIMEOUT, async {
        loop {
            let record = imports
                .get_import_by_id(&manual_import_id)
                .await
                .unwrap()
                .unwrap();
            assert_ne!(
                record.status,
                scryer_domain::ImportStatus::Failed,
                "{:?}",
                record.result_json
            );
            if record.status == scryer_domain::ImportStatus::Completed {
                break serde_json::from_str::<scryer_domain::ImportResult>(
                    &record.result_json.unwrap(),
                )
                .unwrap();
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the queued manual offer completes");
    assert_eq!(manual_result.decision, ImportDecision::Imported);
    assert_eq!(manual_result.episode_ids, vec!["manual-episode"]);
    let manual_destination = std::path::PathBuf::from(manual_result.dest_path.unwrap());
    assert!(
        manual_destination
            .file_name()
            .unwrap()
            .to_string_lossy()
            .contains("S01E02")
    );
    let mark_path = manual_destination.clone();
    tokio::task::spawn_blocking(move || {
        std::fs::OpenOptions::new()
            .write(true)
            .open(mark_path)?
            .set_modified(std::time::UNIX_EPOCH)
    })
    .await
    .unwrap()
    .unwrap();
    let marked_mtime = tokio::fs::metadata(&manual_destination)
        .await
        .unwrap()
        .modified()
        .unwrap();
    let replay = tokio::time::timeout(
        crate::common::WAIT_UNTIL_TIMEOUT,
        Box::pin(scryer_application::execute_queued_manual_import(
            &harness.app,
            &manual_import_id,
            &manual_payload,
        )),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(replay.0, scryer_domain::ImportStatus::Skipped);
    let replay: scryer_domain::ImportResult = serde_json::from_str(&replay.1.unwrap()).unwrap();
    assert_eq!(
        replay.skip_reason,
        Some(scryer_domain::ImportSkipReason::AlreadyImported)
    );
    assert_eq!(
        tokio::fs::metadata(&manual_destination)
            .await
            .unwrap()
            .modified()
            .unwrap(),
        marked_mtime
    );
    assert_eq!(tokio::fs::read(&manual_destination).await.unwrap(), bytes);
    assert_eq!(
        tokio::fs::read(&manual_source.dest_dir).await.unwrap(),
        bytes
    );
    manual_stop.cancel();
    tokio::time::timeout(crate::common::WAIT_UNTIL_TIMEOUT, manual_worker)
        .await
        .unwrap()
        .unwrap();
}

async fn check_linked_offer_targets(fixture: &OfferImportFixture) {
    let media_files = &fixture.media_files;
    let bytes = offer_fixture_media();
    for (title, root, expected, episode) in [
        (
            "linked-movie",
            fixture.library.path().join("movies"),
            "Linked Film",
            None,
        ),
        (
            "linked-show",
            fixture.library.path().join("series"),
            "S01E01",
            Some("linked-episode"),
        ),
    ] {
        let mut records = media_files.list_media_files_for_title(title).await.unwrap();
        records.retain(|file| file.episode_id.as_deref() != Some("manual-episode"));
        assert_eq!(records.len(), 1, "{title}");
        assert_eq!(records[0].episode_id.as_deref(), episode);
        let path = std::path::Path::new(&records[0].file_path);
        assert!(path.starts_with(root));
        assert!(
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .contains(expected),
            "{path:?}"
        );
        assert_eq!(tokio::fs::read(path).await.unwrap(), bytes);
    }
}

async fn check_offer_placement_recovery(fixture: &OfferImportFixture) {
    let OfferImportFixture {
        harness,
        datastore,
        media_files,
        completions,
        ..
    } = fixture;
    let bytes = offer_fixture_media();
    let mut placements = Vec::new();
    for item in completions {
        let replay = tokio::time::timeout(
            crate::common::WAIT_UNTIL_TIMEOUT,
            Box::pin(scryer_application::import_completed_download(
                &harness.app,
                &harness.actor,
                item,
            )),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(replay.decision, ImportDecision::Imported);
        assert_eq!(tokio::fs::read(&item.dest_dir).await.unwrap(), bytes);
        placements.push((item, replay));
    }
    let attempts = SqlRuntime::fetch_optional(
        datastore.read_exec(),
        "SELECT COUNT(*) AS total FROM imports WHERE source_system = 'http' AND import_type != 'manual_import'",
        &[],
    )
    .await
    .unwrap()
    .unwrap()
    .i64("total")
    .unwrap();
    assert_eq!(
        attempts, 2,
        "duplicate notifications must reuse the durable results"
    );

    // A completed manual record can hold an AlreadyImported result; it
    // must never shadow the actual placement when the download is replayed.
    let (completed_item, imported) = &placements[0];
    let canonical_id = completed_item
        .download_id
        .as_deref()
        .and_then(|id| DownloadId::from_wire(id).or_else(|| DownloadId::parse(id)))
        .unwrap();
    let mut skipped = imported.clone();
    skipped.import_id = "fixture-manual-skip".into();
    skipped.decision = ImportDecision::Skipped;
    SqlRuntime::execute_write(
        datastore, "fixture_manual_skip_beside_placement",
        "INSERT INTO imports (id, source_system, source_ref, import_type, status, payload_json,
            result_json, created_at, updated_at, canonical_download_id)
         VALUES ('fixture-manual-skip', 'http', {}, 'manual_import', 'completed', {}, {}, {}, {}, {})",
        vec![
            SqlArg::Text(completed_item.download_client_item_id.clone()),
            SqlArg::Json(json!({})),
            SqlArg::Json(serde_json::to_value(&skipped).unwrap()),
            SqlArg::Timestamp(chrono::Utc::now()),
            SqlArg::Timestamp(chrono::Utc::now()),
            SqlArg::Text(canonical_id.to_string()),
        ],
    ).await.unwrap();
    let import_store = ImportStore::new(datastore.clone());
    let chosen = scryer_application::ImportRepository::completed_offer_import_result(
        &import_store,
        &canonical_id,
    )
    .await
    .unwrap()
    .unwrap();
    let chosen: scryer_domain::ImportResult = serde_json::from_str(&chosen).unwrap();
    assert_eq!(chosen.import_id, imported.import_id);
    for status in ["processing", "completed"] {
        SqlRuntime::execute_write(
            datastore,
            "fixture_check_skip_is_not_placement",
            "UPDATE imports SET status = {} WHERE id = {}",
            vec![
                SqlArg::Text(status.into()),
                SqlArg::Text(imported.import_id.clone()),
            ],
        )
        .await
        .unwrap();
        if status == "processing" {
            assert!(
                scryer_application::ImportRepository::completed_offer_import_result(
                    &import_store,
                    &canonical_id
                )
                .await
                .unwrap()
                .is_none()
            );
        }
    }

    // A shutdown can leave the placement and catalog row in place before
    // either import result is written.
    for (item, original) in placements {
        let title_id = original.title_id.as_deref().unwrap();
        let file = media_files
            .list_media_files_for_title(title_id)
            .await
            .unwrap()
            .into_iter()
            .find(|file| file.episode_id.as_deref() != Some("manual-episode"))
            .unwrap();
        let destination = std::path::PathBuf::from(&file.file_path);
        let mark_path = destination.clone();
        tokio::task::spawn_blocking(move || {
            std::fs::OpenOptions::new()
                .write(true)
                .open(mark_path)?
                .set_modified(std::time::UNIX_EPOCH)
        })
        .await
        .unwrap()
        .unwrap();
        let mark = tokio::fs::metadata(&destination)
            .await
            .unwrap()
            .modified()
            .unwrap();
        let cataloged = file.episode_id.is_some();
        if cataloged {
            assert_eq!(original.dest_path.as_deref(), Some(file.file_path.as_str()));
        } else {
            // Identical downloaded bytes do not grant ownership of a path
            // registered to another title.
            SqlRuntime::execute_write(
                datastore,
                "fixture_catalog_foreign_offer_destination",
                "UPDATE media_files SET title_id = 'linked-show' WHERE id = {}",
                vec![SqlArg::Text(file.id.clone())],
            )
            .await
            .unwrap();
            SqlRuntime::execute_write(
                datastore,
                "fixture_retry_foreign_offer_destination",
                "UPDATE imports SET status = 'processing', result_json = NULL WHERE id = {}",
                vec![SqlArg::Text(original.import_id.clone())],
            )
            .await
            .unwrap();
            let refused = tokio::time::timeout(
                crate::common::WAIT_UNTIL_TIMEOUT,
                Box::pin(scryer_application::import_completed_download(
                    &harness.app,
                    &harness.actor,
                    item,
                )),
            )
            .await
            .unwrap()
            .unwrap();
            assert_eq!(
                refused.reason_code.as_deref(),
                Some(scryer_application::error_reasons::import::OFFER_DESTINATION_OCCUPIED)
            );
            assert_eq!(tokio::fs::read(&destination).await.unwrap(), bytes);
            assert_eq!(tokio::fs::read(&item.dest_dir).await.unwrap(), bytes);
        }
        if !cataloged {
            SqlRuntime::execute_write(
                datastore,
                "fixture_restore_offer_destination_owner",
                "UPDATE media_files SET title_id = 'linked-movie' WHERE id = {}",
                vec![SqlArg::Text(file.id.clone())],
            )
            .await
            .unwrap();
        }
        let recovery_states: &[bool] = if cataloged { &[true] } else { &[true, false] };
        for &has_row in recovery_states {
            if !has_row {
                SqlRuntime::execute_write(
                    datastore,
                    "fixture_interruption_before_catalog_insert",
                    "DELETE FROM media_files WHERE id = {}",
                    vec![SqlArg::Text(file.id.clone())],
                )
                .await
                .unwrap();
            }
            SqlRuntime::execute_write(
                datastore,
                "fixture_interrupt_offer_import",
                "UPDATE imports SET status = 'processing', result_json = NULL WHERE id = {}",
                vec![SqlArg::Text(original.import_id.clone())],
            )
            .await
            .unwrap();

            let recovered = tokio::time::timeout(
                crate::common::WAIT_UNTIL_TIMEOUT,
                Box::pin(scryer_application::import_completed_download(
                    &harness.app,
                    &harness.actor,
                    item,
                )),
            )
            .await
            .unwrap()
            .unwrap();
            assert_eq!(recovered.import_id, original.import_id);
            assert_eq!(
                recovered.decision,
                ImportDecision::Imported,
                "{title_id}, has_row={has_row}: {recovered:?}"
            );
            assert_eq!(
                tokio::fs::metadata(&destination)
                    .await
                    .unwrap()
                    .modified()
                    .unwrap(),
                mark
            );
            assert_eq!(tokio::fs::read(&destination).await.unwrap(), bytes);
            assert_eq!(tokio::fs::read(&item.dest_dir).await.unwrap(), bytes);
            let mut files = media_files
                .list_media_files_for_title(title_id)
                .await
                .unwrap();
            files.retain(|file| file.episode_id.as_deref() != Some("manual-episode"));
            assert_eq!(files.len(), 1);
            if has_row {
                assert_eq!(files[0].id, file.id);
            } else {
                assert_ne!(files[0].id, file.id);
            }
        }
    }
}

async fn check_occupied_offer_destination(
    fixture: &OfferImportFixture,
    scenario: OfferImportScenario,
) {
    let (download_id, title_id, episode_id) = match scenario {
        OfferImportScenario::ForeignEpisodeFile
        | OfferImportScenario::UnpromotedEpisodeFile
        | OfferImportScenario::CompetingPrimary
        | OfferImportScenario::PromotedEpisodeWithAdditional => {
            (fixture.ids[1], "linked-show", Some("linked-episode"))
        }
        OfferImportScenario::DifferentDestinationBytes
        | OfferImportScenario::MissingDestinationFile => (fixture.ids[0], "linked-movie", None),
        _ => unreachable!("scenario must exercise an occupied offer destination"),
    };
    let item = fixture
        .completions
        .iter()
        .find(|item| {
            item.download_id
                .as_deref()
                .and_then(|id| DownloadId::from_wire(id).or_else(|| DownloadId::parse(id)))
                == Some(download_id)
        })
        .unwrap();
    let app = &fixture.harness.app;
    let actor = &fixture.harness.actor;
    let previous = tokio::time::timeout(
        crate::common::WAIT_UNTIL_TIMEOUT,
        Box::pin(scryer_application::import_completed_download(
            app, actor, item,
        )),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(previous.decision, ImportDecision::Imported);
    let file = fixture
        .media_files
        .list_media_files_for_title(title_id)
        .await
        .unwrap()
        .into_iter()
        .find(|file| file.episode_id.as_deref() == episode_id)
        .unwrap();
    assert_eq!(previous.dest_path.as_deref(), Some(file.file_path.as_str()));
    let bytes = offer_fixture_media();
    let mut destination_bytes = bytes.clone();
    let saved_destination = fixture.library.path().join("fixture-displaced-file.mkv");
    match scenario {
        OfferImportScenario::ForeignEpisodeFile
        | OfferImportScenario::UnpromotedEpisodeFile
        | OfferImportScenario::CompetingPrimary
        | OfferImportScenario::PromotedEpisodeWithAdditional => {
            if !matches!(scenario, OfferImportScenario::PromotedEpisodeWithAdditional) {
                SqlRuntime::execute_write(
                &fixture.datastore,
                "fixture_additional_episode_file",
                "UPDATE file_episode_map SET role = 'additional' WHERE file_id = {} AND episode_id = 'linked-episode'",
                vec![SqlArg::Text(file.id.clone())],
            ).await.unwrap();
            }
            if matches!(scenario, OfferImportScenario::ForeignEpisodeFile) {
                SqlRuntime::execute_write(
                    &fixture.datastore,
                    "fixture_foreign_episode_source",
                    "UPDATE media_files SET original_file_path = {} WHERE id = {}",
                    vec![
                        SqlArg::Text("another-source.mkv".into()),
                        SqlArg::Text(file.id.clone()),
                    ],
                )
                .await
                .unwrap();
            }
            if matches!(
                scenario,
                OfferImportScenario::CompetingPrimary
                    | OfferImportScenario::PromotedEpisodeWithAdditional
            ) {
                let role = if matches!(scenario, OfferImportScenario::CompetingPrimary) {
                    "primary"
                } else {
                    "additional"
                };
                let primary_path = fixture.library.path().join("fixture-primary.mkv");
                tokio::fs::write(&primary_path, &bytes).await.unwrap();
                let primary_id = fixture
                    .media_files
                    .insert_media_file(&scryer_application::InsertMediaFileInput {
                        title_id: title_id.into(),
                        file_path: primary_path.to_string_lossy().into_owned(),
                        size_bytes: bytes.len() as i64,
                        ..Default::default()
                    })
                    .await
                    .unwrap();
                SqlRuntime::execute_write(
                    &fixture.datastore,
                    "fixture_competing_episode_primary",
                    "INSERT INTO file_episode_map (file_id, episode_id, role) VALUES ({}, 'linked-episode', {})",
                    vec![SqlArg::Text(primary_id), SqlArg::Text(role.into())],
                ).await.unwrap();
            }
        }
        OfferImportScenario::DifferentDestinationBytes => {
            destination_bytes[0] ^= 1;
            tokio::fs::write(&file.file_path, &destination_bytes)
                .await
                .unwrap();
        }
        OfferImportScenario::MissingDestinationFile => {
            tokio::fs::rename(&file.file_path, &saved_destination)
                .await
                .unwrap();
        }
        _ => unreachable!("scenario must exercise an occupied offer destination"),
    }
    SqlRuntime::execute_write(
        &fixture.datastore,
        "fixture_interrupt_occupied_offer_import",
        "UPDATE imports SET status = 'processing', result_json = NULL WHERE id = {}",
        vec![SqlArg::Text(previous.import_id.clone())],
    )
    .await
    .unwrap();

    let refused = tokio::time::timeout(
        crate::common::WAIT_UNTIL_TIMEOUT,
        Box::pin(scryer_application::import_completed_download(
            app, actor, item,
        )),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(refused.import_id, previous.import_id);
    if let Some(episode_id) = episode_id {
        let rows = fixture
            .media_files
            .list_live_media_files_for_episode_ids(title_id, &[episode_id.to_owned()])
            .await
            .unwrap();
        let row = rows
            .iter()
            .find(|row| row.media_file.id == file.id)
            .unwrap();
        let recovered = matches!(
            scenario,
            OfferImportScenario::UnpromotedEpisodeFile
                | OfferImportScenario::PromotedEpisodeWithAdditional
        );
        if matches!(scenario, OfferImportScenario::PromotedEpisodeWithAdditional) {
            assert!(
                rows.iter()
                    .any(|row| row.media_file.id != file.id && !row.media_file.role.is_primary())
            );
        }
        assert_eq!(row.media_file.role.is_primary(), recovered);
        if matches!(scenario, OfferImportScenario::CompetingPrimary) {
            assert!(
                rows.iter()
                    .any(|row| row.media_file.id != file.id && row.media_file.role.is_primary())
            );
        }
        if recovered {
            assert_eq!(refused.decision, ImportDecision::Imported);
            assert_eq!(tokio::fs::read(&item.dest_dir).await.unwrap(), bytes);
            assert_eq!(tokio::fs::read(&file.file_path).await.unwrap(), bytes);
            let record = fixture
                .imports
                .get_import_by_id(&refused.import_id)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(record.status, scryer_domain::ImportStatus::Completed);
            return;
        }
    }
    assert_eq!(refused.decision, ImportDecision::Failed);
    assert_eq!(
        refused.reason_code.as_deref(),
        Some(scryer_application::error_reasons::import::OFFER_DESTINATION_OCCUPIED)
    );
    assert!(!refused.release_burned);
    assert_eq!(tokio::fs::read(&item.dest_dir).await.unwrap(), bytes);
    if matches!(scenario, OfferImportScenario::MissingDestinationFile) {
        assert_eq!(
            tokio::fs::read(&file.file_path).await.unwrap_err().kind(),
            std::io::ErrorKind::NotFound
        );
        assert_eq!(tokio::fs::read(saved_destination).await.unwrap(), bytes);
    } else {
        assert_eq!(
            tokio::fs::read(&file.file_path).await.unwrap(),
            destination_bytes
        );
    }
    let rows = fixture
        .media_files
        .list_media_files_for_title(title_id)
        .await
        .unwrap();
    assert!(
        rows.iter()
            .any(|row| row.id == file.id && row.file_path == file.file_path)
    );
    let history = fixture.client.list_history().await.unwrap();
    assert!(
        history
            .iter()
            .any(|row| row.download_client_item_id == item.download_client_item_id)
    );
    let record = fixture
        .imports
        .get_import_by_id(&refused.import_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(record.status, scryer_domain::ImportStatus::Failed);
    let saved: scryer_domain::ImportResult =
        serde_json::from_str(&record.result_json.unwrap()).unwrap();
    assert_eq!(saved.decision, refused.decision);
    assert_eq!(saved.reason_code, refused.reason_code);
}

async fn check_offer_cleanup_recovery(fixture: &OfferImportFixture) {
    let OfferImportFixture {
        harness,
        datastore,
        client,
        completions,
        ids,
        failed_id,
        failed_job,
        foreign_path,
        ..
    } = fixture;
    let bytes = offer_fixture_media();
    // Prune the actual failed offer's link before re-opening its cleanup
    // receipt, so only the terminal client job can identify it.
    let failed_receipt = SqlRuntime::fetch_optional(
        datastore.read_exec(),
        "SELECT outcome FROM download_cleanup WHERE download_id = {}",
        &[SqlArg::Text(failed_id.to_string())],
    )
    .await
    .unwrap()
    .expect("failed offer has a durable cleanup receipt");
    assert_eq!(failed_receipt.text("outcome").unwrap(), "offer_retained");
    SqlRuntime::execute_write(
        datastore,
        "fixture_prune_failed_offer_link",
        "DELETE FROM ps_catalog_offer_downloads WHERE download_id = {}",
        vec![SqlArg::Text(failed_id.to_string())],
    )
    .await
    .unwrap();
    // Reopen the original receipts as if the previous process stopped before
    // recording their outcome. Exercise both terminal states in a fresh poller.
    for (id, state) in ids
        .iter()
        .chain(std::iter::once(failed_id))
        .zip(["imported", "failed", "failed"])
    {
        SqlRuntime::execute_write(
            datastore,
            "fixture_interrupt_offer_cleanup",
            "UPDATE download_cleanup SET status = 'pending', outcome = NULL, payload_checkpoint = 'malformed',
                    next_attempt_at = created_at, tracked_state = {} WHERE download_id = {}",
            vec![SqlArg::Text(state.into()), SqlArg::Text(id.to_string())],
        )
        .await
        .unwrap();
    }
    let stop = tokio_util::sync::CancellationToken::new();
    let (_commands, command_rx) = tokio::sync::mpsc::channel(1);
    let poller = tokio::spawn(scryer_application::start_download_queue_poller(
        harness.app.clone(),
        stop.child_token(),
        command_rx,
    ));
    tokio::time::timeout(crate::common::WAIT_UNTIL_TIMEOUT, async {
        loop {
            let rows = SqlRuntime::fetch_all(
                datastore.read_exec(),
                "SELECT outcome FROM download_cleanup WHERE status = 'completed' AND download_id IN ({}, {}, {})",
                &[SqlArg::Text(ids[0].to_string()), SqlArg::Text(ids[1].to_string()), SqlArg::Text(failed_id.to_string())],
            ).await.unwrap();
            if rows.len() == 3 {
                assert!(rows.iter().all(|row| row.text("outcome").unwrap() == "offer_retained"));
                break;
            }
            tokio::task::yield_now().await;
        }
    }).await.expect("a fresh poller reconciles the saved cleanup intents");
    stop.cancel();
    tokio::time::timeout(crate::common::WAIT_UNTIL_TIMEOUT, poller)
        .await
        .unwrap()
        .unwrap();
    let retained = client.list_history().await.unwrap();
    for item in completions {
        assert_eq!(tokio::fs::read(&item.dest_dir).await.unwrap(), bytes);
        assert!(
            retained
                .iter()
                .any(|row| row.download_client_item_id == item.download_client_item_id)
        );
    }
    assert!(
        retained
            .iter()
            .any(|row| row.download_client_item_id == failed_job.download_client_item_id)
    );
    assert_eq!(tokio::fs::read(foreign_path).await.unwrap(), bytes);
    // The old import envelope has no marker, and retention has pruned the
    // catalog link. The remaining HTTP job still identifies the offer.
    let mut legacy = completions[0].clone();
    legacy.parameters.clear();
    let legacy_id = legacy
        .download_id
        .as_deref()
        .and_then(|id| DownloadId::from_wire(id).or_else(|| DownloadId::parse(id)))
        .unwrap();
    SqlRuntime::execute_write(
        datastore,
        "fixture_pruned_offer_link",
        "DELETE FROM ps_catalog_offer_downloads WHERE download_id = {}",
        vec![SqlArg::Text(legacy_id.to_string())],
    )
    .await
    .unwrap();
    SqlRuntime::execute_write(
        datastore, "fixture_clear_legacy_offer_result",
        "UPDATE imports SET status = 'processing', result_json = NULL WHERE canonical_download_id = {}",
        vec![SqlArg::Text(legacy_id.to_string())],
    ).await.unwrap();
    let refused = tokio::time::timeout(
        crate::common::WAIT_UNTIL_TIMEOUT,
        Box::pin(scryer_application::import_completed_download(
            &harness.app,
            &harness.actor,
            &legacy,
        )),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        refused.reason_code.as_deref(),
        Some(scryer_application::error_reasons::import::OFFER_LINK_MISSING)
    );
    assert_eq!(tokio::fs::read(&legacy.dest_dir).await.unwrap(), bytes);
}

#[tokio::test]
async fn offer_import_refusals_keep_the_download_bytes() {
    exercise_offer_import_refusals(None).await;
}

#[tokio::test]
#[ignore = "requires SCRYER_TEST_POSTGRES_URL pointing to an isolated PostgreSQL test database"]
async fn postgres_offer_import_retries_keep_the_download_bytes() {
    let Some((admin, pool, schema)) = postgres_offer_import_fixture().await else {
        return;
    };
    exercise_offer_import_refusals(Some(pool.clone())).await;
    close_postgres_offer_import_fixture(admin, pool, &schema).await;
}

async fn exercise_offer_import_refusals(postgres: Option<sqlx::PgPool>) {
    use scryer_application::ImportRetryClaim;
    use scryer_application::catalog_sources::offer_downloads::{
        OFFER_COMPLETION_PARAMETER, OfferDownloadAdmission, OfferDownloadReservation,
        OfferDownloadTarget,
    };
    use scryer_application::error_reasons::import::{
        OFFER_DESTINATION_OCCUPIED, OFFER_DESTINATION_UNWRITABLE, OFFER_EPISODE_MISSING,
        OFFER_FACET_DISABLED, OFFER_LINK_MISSING, OFFER_TITLE_MISSING,
    };

    let database = tempfile::tempdir().unwrap();
    let path = database.path().join("offers.sqlite");
    let mut harness = Harness::with_context(
        TestContext::new_with_database_path(path.to_str().unwrap()).await,
        films(1),
        true,
        SyncLimits::default(),
    )
    .await;
    let datastore = postgres.as_ref().map_or_else(
        || harness.ctx.db.datastore(),
        |pool| StoreDatastore::Postgres { pool: pool.clone() },
    );
    seed_typed_settings_definitions(&harness.ctx).await;
    seed_library_settings_definitions(&harness.ctx).await;
    let library = tempfile::tempdir().unwrap();
    configure_default_library_root(&harness.ctx, MediaFacet::Movie, library.path()).await;
    let recycle = tempfile::tempdir().unwrap();
    harness
        .ctx
        .settings_store
        .batch_ensure_setting_definitions(vec![
            SettingDefinitionSeed {
                category: "media".into(),
                scope: "media".into(),
                key_name: "recycle_bin.enabled".into(),
                data_type: "boolean".into(),
                default_value_json: "false".into(),
                is_sensitive: false,
                validation_json: None,
            },
            SettingDefinitionSeed {
                category: "media".into(),
                scope: "media".into(),
                key_name: "recycle_bin.path".into(),
                data_type: "string".into(),
                default_value_json: "null".into(),
                is_sensitive: false,
                validation_json: None,
            },
        ])
        .await
        .unwrap();

    for (key, value) in [
        ("recycle_bin.enabled", "true".to_string()),
        ("recycle_bin.path", json!(recycle.path()).to_string()),
    ] {
        harness
            .ctx
            .settings_store
            .upsert_setting_value("media", key, None, value, "test", None)
            .await
            .unwrap();
    }
    harness
        .ctx
        .settings_store
        .upsert_setting_value(
            "system",
            "import.mode",
            Some("movie".to_owned()),
            "\"move\"",
            "test",
            None,
        )
        .await
        .unwrap();
    harness.add_movie("offer-movie", "Fixture Film", 2001).await;
    harness
        .add_movie("offer-occupied", "Occupied Film", 2001)
        .await;
    harness
        .add_movie("offer-readonly", "Read Only Film", 2001)
        .await;
    harness
        .add_movie("offer-rejected", "Rejected Film", 2001)
        .await;
    harness
        .add_movie("offer-truth-blocked", "Fixture Short Film", 2001)
        .await;
    sqlx::query("UPDATE titles SET runtime_minutes = 1 WHERE id IN (?, ?, ?, ?)")
        .bind("offer-occupied")
        .bind("offer-readonly")
        .bind("offer-rejected")
        .bind("offer-truth-blocked")
        .execute(harness.ctx.db.pool())
        .await
        .unwrap();
    let incumbent = library.path().join("incumbent.mkv");
    tokio::fs::write(&incumbent, b"incumbent fixture bytes")
        .await
        .unwrap();
    if postgres.is_some() {
        configure_postgres_offer_catalog(
            &mut harness,
            &datastore,
            &[("offer-occupied", MediaFacet::Movie)],
        )
        .await;
    }
    SqlRuntime::execute_write(
        &datastore,
        "seed_occupied_offer_destination",
        "INSERT INTO media_files (id, title_id, file_path, size_bytes, scan_status,
            created_at, video_width, video_height)
         VALUES ('occupied-media', 'offer-occupied', {}, 100, 'scanned', {}, 1280, 720)",
        vec![
            SqlArg::Text(incumbent.to_string_lossy().into_owned()),
            SqlArg::Timestamp(chrono::Utc::now()),
        ],
    )
    .await
    .unwrap();
    harness
        .add_title("offer-show", "Fixture Show", 2001, MediaFacet::Series)
        .await;
    let imports = Arc::new(ImportStore::new(datastore.clone()));
    let submissions = Arc::new(DownloadSubmissionStore::new(datastore.clone()));
    let media_files = Arc::new(MediaFileStore::new(datastore.clone()));
    harness.app = harness.app.with_test_overrides(|builder| {
        builder
            .with_file_importer(Arc::new(FsFileImporter::new()))
            .with_media_files(media_files)
            .with_import_artifacts(imports.clone())
            .with_imports(imports.clone())
            .with_download_registry(Arc::new(DownloadRegistryStore::new(datastore.clone())))
            .with_download_submissions(submissions.clone())
    });
    harness.schema =
        scryer_interface::build_schema(harness.app.clone(), harness.ctx.auth_runtime.clone());
    let source = harness
        .create(json!({
            "name": "Offer import refusal fixture", "origin": "URL", "url": harness.source_url()
        }))
        .await;
    let source_id = source["id"].as_str().unwrap();
    harness.data(
        "mutation($id: ID!) { configureCatalogSourceAcquisition(id: $id, enabled: true, connections: 1) { id } }",
        json!({"id": source_id}),
    ).await;
    let sync = harness
        .data(
            "mutation($id: ID!) { syncCatalogSource(id: $id) { snapshotId } }",
            json!({"id": source_id}),
        )
        .await;
    let snapshot = sync["syncCatalogSource"]["snapshotId"].as_str().unwrap();
    harness
        .wait_for_snapshot(source_id, snapshot, "ACTIVE")
        .await;
    let offer = SqlRuntime::fetch_optional(
        datastore.read_exec(),
        "SELECT id FROM ps_catalog_offers WHERE snapshot_id = {} LIMIT 1",
        &[SqlArg::Text(snapshot.to_owned())],
    )
    .await
    .unwrap()
    .unwrap()
    .text("id")
    .unwrap();
    let repository = harness.runtime.offer_downloads.as_ref().unwrap();
    let candidates = repository
        .offer_download_candidates(&[offer])
        .await
        .unwrap();
    let directory = tempfile::tempdir().unwrap();
    let source_file = directory.path().join("Unrelated.Title.mkv");
    let padded_bytes = offer_fixture_media();

    for (target, reason) in [
        (None, OFFER_LINK_MISSING),
        (Some(("removed-title", Vec::new())), OFFER_TITLE_MISSING),
        (
            Some(("offer-show", vec!["removed-episode".to_owned()])),
            OFFER_EPISODE_MISSING,
        ),
        (Some(("offer-movie", Vec::new())), OFFER_FACET_DISABLED),
        (
            Some(("offer-occupied", Vec::new())),
            OFFER_DESTINATION_OCCUPIED,
        ),
        (Some(("offer-truth-blocked", Vec::new())), "truth_blocked"),
        #[cfg(unix)]
        (
            Some(("offer-readonly", Vec::new())),
            OFFER_DESTINATION_UNWRITABLE,
        ),
        (
            Some(("offer-rejected", Vec::new())),
            "post_download_rule_blocked",
        ),
    ] {
        if postgres.is_some() && !matches!(reason, OFFER_LINK_MISSING | OFFER_DESTINATION_OCCUPIED)
        {
            continue;
        }
        if reason == OFFER_FACET_DISABLED {
            harness.set_disabled_facets(r#"["movie"]"#).await;
        } else if reason == OFFER_DESTINATION_OCCUPIED {
            harness.set_disabled_facets("[]").await;
        } else if reason == "post_download_rule_blocked" {
            harness.app.create_rule_set(
                &harness.actor, "Fixture import rejection".into(), String::new(),
                "import rego.v1\nscore_entry[\"fixture_refusal\"] := scryer.block_score() if { input.file != null }".into(),
                vec![MediaFacet::Movie], 0, None,
            ).await.unwrap();
        }
        let bytes = if reason == "truth_blocked" {
            OFFER_FIXTURE_BYTES
        } else {
            padded_bytes.as_slice()
        };
        tokio::fs::write(&source_file, bytes).await.unwrap();
        let download_id = if let Some((title_id, episodes)) = target {
            // The episode is there to be requested, and gone at the import.
            for episode in &episodes {
                harness.add_episode(episode, title_id).await;
            }
            let target = OfferDownloadTarget::new(title_id.to_owned(), episodes.clone()).unwrap();
            let reservation =
                OfferDownloadReservation::new(candidates[0].offer.clone(), target).unwrap();
            let OfferDownloadAdmission::Created(id) = repository
                .reserve_offer_download(reservation, chrono::Utc::now())
                .await
                .unwrap()
            else {
                panic!("fixture request was not saved");
            };
            repository
                .finish_offer_download(id, None, chrono::Utc::now())
                .await
                .unwrap();
            for episode in &episodes {
                sqlx::query("DELETE FROM episodes WHERE id = ?")
                    .bind(episode)
                    .execute(harness.ctx.db.pool())
                    .await
                    .unwrap();
            }
            id
        } else {
            DownloadId::new()
        };
        // A reservation alone never reaches the network client. Seed the
        // same durable intent a real grab records before publishing its job.
        submissions
            .record_pending_submission(scryer_application::DownloadSubmission {
                download_id,
                title_id: "offer-occupied".into(),
                facet: "movie".into(),
                download_client_id: None,
                download_client_type: String::new(),
                download_client_item_id: String::new(),
                source_hint: None,
                source_provider_id: None,
                source_provider_name: None,
                source_kind: Some(scryer_application::DownloadSourceKind::HttpResource),
                source_title: Some("Unrelated Title S05E19".into()),
                info_hash: None,
                release_size_bytes: None,
                release_listing_json: None,
                request_signature: None,
                purpose: scryer_application::DownloadSubmissionPurpose::OperatorQueued,
                scope: scryer_application::SubmissionScope::Title,
                profile_slot: scryer_domain::ProfileSlot::main(),
            })
            .await
            .unwrap();
        let completed = CompletedDownload {
            client_type: "http".into(),
            client_id: "fixture-http".into(),
            download_client_item_id: download_id.to_string(),
            download_id: Some(download_id.to_string()),
            name: "Unrelated Title".into(),
            release_name: Some("Unrelated Title S05E19".into()),
            dest_dir: source_file.to_string_lossy().into_owned(),
            category: None,
            size_bytes: None,
            completed_at: None,
            parameters: vec![
                (OFFER_COMPLETION_PARAMETER.into(), "1".into()),
                ("archive_password".into(), "synthetic-password".into()),
            ],
            posted_file_names: Vec::new(),
            subtitle_paths: Vec::new(),
            client_job_protocol: None,
        };
        #[cfg(unix)]
        if reason == OFFER_DESTINATION_UNWRITABLE {
            use std::os::unix::fs::PermissionsExt;
            tokio::fs::set_permissions(library.path(), std::fs::Permissions::from_mode(0o555))
                .await
                .unwrap();
        }
        let result = tokio::time::timeout(
            crate::common::WAIT_UNTIL_TIMEOUT,
            Box::pin(scryer_application::import_completed_download(
                &harness.app,
                &harness.actor,
                &completed,
            )),
        )
        .await;
        #[cfg(unix)]
        if reason == OFFER_DESTINATION_UNWRITABLE {
            use std::os::unix::fs::PermissionsExt;
            tokio::fs::set_permissions(library.path(), std::fs::Permissions::from_mode(0o755))
                .await
                .unwrap();
        }
        let result = result.unwrap().unwrap();
        assert_eq!(
            result.reason_code.as_deref(),
            Some(reason),
            "{:?}",
            result.error_message
        );
        assert!(!result.release_burned);
        assert_eq!(tokio::fs::read(&source_file).await.unwrap(), bytes);
        assert_eq!(
            tokio::fs::read(&incumbent).await.unwrap(),
            b"incumbent fixture bytes"
        );
        if reason == OFFER_DESTINATION_OCCUPIED {
            for _ in 0..3 {
                let retry = tokio::time::timeout(
                    crate::common::WAIT_UNTIL_TIMEOUT,
                    scryer_application::retry_failed_import(
                        &harness.app,
                        &harness.actor,
                        &result.import_id,
                        None,
                    ),
                )
                .await
                .unwrap()
                .unwrap();
                assert_eq!(retry.reason_code.as_deref(), Some(reason));
                assert!(!retry.release_burned);
                assert_eq!(tokio::fs::read(&source_file).await.unwrap(), bytes);
                assert_eq!(
                    tokio::fs::read(&incumbent).await.unwrap(),
                    b"incumbent fixture bytes"
                );
                let record = imports
                    .get_import_by_id(&result.import_id)
                    .await
                    .unwrap()
                    .unwrap();
                assert!(record.payload_json.contains(OFFER_COMPLETION_PARAMETER));
                assert!(!record.payload_json.contains("synthetic-password"));
                assert_offer_retry_side_effects_absent(&datastore, recycle.path()).await;
            }
            let guard = repository
                .try_lock_offer_import(download_id)
                .await
                .unwrap()
                .unwrap();
            let busy = tokio::time::timeout(
                crate::common::WAIT_UNTIL_TIMEOUT,
                scryer_application::retry_failed_import(
                    &harness.app,
                    &harness.actor,
                    &result.import_id,
                    None,
                ),
            )
            .await
            .unwrap()
            .unwrap_err();
            assert_eq!(
                busy.reason(),
                Some(scryer_application::error_reasons::import::DOWNLOAD_ALREADY_BEING_IMPORTED)
            );
            drop(guard);
            let record = imports
                .get_import_by_id(&result.import_id)
                .await
                .unwrap()
                .unwrap();
            let mut old_payload: Value = serde_json::from_str(&record.payload_json).unwrap();
            old_payload["completed"]["parameters"] = json!([]);
            let timestamp = chrono::DateTime::parse_from_rfc3339(&record.updated_at)
                .unwrap()
                .with_timezone(&chrono::Utc);
            let claim = ImportRetryClaim {
                download_id,
                import_id: record.id.clone(),
                attempt_id: "fixture-interrupted-offer-retry".into(),
                started_at: timestamp,
                source: ClientJobLocator::new(
                    Some(&completed.client_id),
                    "http",
                    &completed.download_client_item_id,
                ),
                previous_result_json: record.result_json,
            };
            assert!(
                imports
                    .claim_import_retry(&claim, timestamp, &old_payload.to_string())
                    .await
                    .unwrap()
                    .is_claimed()
            );
            let stop = tokio_util::sync::CancellationToken::new();
            let (_sender, commands) = tokio::sync::mpsc::channel(1);
            let poller = tokio::spawn(scryer_application::start_download_queue_poller(
                harness.app.clone(),
                stop.child_token(),
                commands,
            ));
            tokio::time::timeout(crate::common::WAIT_UNTIL_TIMEOUT, async {
                while imports
                    .get_import_retry_claim(&download_id)
                    .await
                    .unwrap()
                    .is_some()
                {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("the poller reconciles the interrupted retry");
            stop.cancel();
            tokio::time::timeout(crate::common::WAIT_UNTIL_TIMEOUT, poller)
                .await
                .unwrap()
                .unwrap();
            let recovered = imports
                .get_import_by_id(&claim.import_id)
                .await
                .unwrap()
                .unwrap();
            let recovered: scryer_domain::ImportResult =
                serde_json::from_str(&recovered.result_json.unwrap()).unwrap();
            assert_eq!(recovered.reason_code.as_deref(), Some(reason));
            assert!(!recovered.release_burned);
            assert_offer_retry_side_effects_absent(&datastore, recycle.path()).await;
            assert_eq!(tokio::fs::read(&source_file).await.unwrap(), bytes);
            assert_eq!(
                tokio::fs::read(&incumbent).await.unwrap(),
                b"incumbent fixture bytes"
            );
        }
        assert!(
            tokio::fs::read_dir(recycle.path())
                .await
                .unwrap()
                .next_entry()
                .await
                .unwrap()
                .is_none()
        );
    }
}

async fn assert_offer_retry_side_effects_absent(
    datastore: &StoreDatastore,
    recycle: &std::path::Path,
) {
    let row = SqlRuntime::fetch_optional(
        datastore.read_exec(),
        "SELECT COUNT(*) AS total FROM blocklist",
        &[],
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(row.i64("total").unwrap(), 0);
    assert!(
        tokio::fs::read_dir(recycle)
            .await
            .unwrap()
            .next_entry()
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn offer_download_refuses_a_disabled_facet_after_syncing_a_fixture_playlist() {
    let harness = Harness::new(films(1), true).await;
    seed_typed_settings_definitions(&harness.ctx).await;
    harness
        .add_movie("facet-film", "Fixture Film 1", 2001)
        .await;
    let source = harness
        .create(json!({
            "name": "Facet fixture", "origin": "URL", "url": harness.source_url()
        }))
        .await;
    let source_id = source["id"].as_str().unwrap();
    let sync = harness
        .data(
            "mutation($id: ID!) { syncCatalogSource(id: $id) { snapshotId } }",
            json!({"id": source_id}),
        )
        .await;
    let snapshot = sync["syncCatalogSource"]["snapshotId"].as_str().unwrap();
    harness
        .wait_for_snapshot(source_id, snapshot, "ACTIVE")
        .await;
    let offer = sqlx::query_scalar::<_, String>(
        "SELECT id FROM ps_catalog_offers WHERE snapshot_id = ? LIMIT 1",
    )
    .bind(snapshot)
    .fetch_one(harness.ctx.db.pool())
    .await
    .unwrap();

    const DOWNLOAD: &str = "mutation($input: [CatalogOfferDownloadInput!]!) {
        downloadCatalogOffers(input: $input) { status reason downloadId }
    }";
    let input = json!({"input": [{"offerId": offer, "target": {"titleId": "facet-film", "episodeIds": []}}]});
    let disabled_source = harness.data(DOWNLOAD, input.clone()).await;
    assert_eq!(
        disabled_source["downloadCatalogOffers"][0]["reason"],
        refusal::ACQUISITION_DISABLED
    );
    harness.set_disabled_facets(r#"["movie"]"#).await;
    let disabled_facet = harness.data(DOWNLOAD, input).await;
    assert_eq!(
        disabled_facet["downloadCatalogOffers"][0]["reason"],
        "SETTINGS_FACET_DISABLED"
    );
    assert!(disabled_facet["downloadCatalogOffers"][0]["downloadId"].is_null());
}

#[tokio::test]
async fn download_catalog_offers_creates_reuses_and_replaces_orphaned_reservations() {
    use scryer_application::catalog_sources::offer_downloads::{
        OfferDownloadAdmission, OfferDownloadReservation, OfferDownloadTarget,
    };
    use scryer_application::catalog_sources::offer_resolution::{
        OfferUrlRequest, OfferUrlResolver,
    };
    use scryer_application::{DownloadClient, DownloadClientConfigRepository};
    use scryer_domain::DownloadClientConfig;
    use scryer_domain::download_identity::DownloadId;
    use scryer_infrastructure_acquisition::downloads::{
        clients::PrioritizedDownloadClientRouter, config_store::DownloadClientConfigStore,
    };

    let mut harness = Harness::new(films(2), true).await;
    seed_typed_settings_definitions(&harness.ctx).await;
    harness
        .add_movie("first-film", "Fixture Film 1", 2001)
        .await;
    harness
        .add_movie("second-film", "Fixture Film 2", 2001)
        .await;
    let config_store = Arc::new(DownloadClientConfigStore::new(
        harness.ctx.db.datastore(),
        harness.ctx.db.encryption_key_state(),
    ));
    let output = tempfile::tempdir().unwrap();
    let now = chrono::Utc::now();
    let config = DownloadClientConfig {
        id: "catalog-http-fixture".into(),
        name: "Catalog HTTP fixture".into(),
        client_type: "http".into(),
        config_json: json!({"download_dir": output.path()}).to_string(),
        client_priority: 1,
        is_enabled: true,
        status: Default::default(),
        last_error: None,
        last_seen_at: None,
        proxy_config_id: None,
        created_at: now,
        updated_at: now,
    };
    config_store.create(config.clone()).await.unwrap();
    let unused_output = tempfile::tempdir().unwrap();
    config_store
        .create(DownloadClientConfig {
            id: "unused-catalog-http-fixture".into(),
            name: "Unused HTTP fixture".into(),
            config_json: json!({"download_dir": unused_output.path()}).to_string(),
            client_priority: 2,
            is_enabled: false,
            ..config
        })
        .await
        .unwrap();
    let repository = harness.runtime.offer_downloads.as_ref().unwrap().clone();
    let port = reqwest::Url::parse(&harness.list_server.uri())
        .unwrap()
        .port()
        .unwrap();
    let resolver = Arc::new(OfferUrlResolver::new(
        Arc::new(HttpCatalogListFetcher::for_fixture_ports(
            FetchLimits::default(),
            &[port],
        )),
        Arc::new(KeyedSourceUrlCipher::new(
            harness.ctx.db.encryption_key_state(),
        )),
        SyncLimits::default(),
    ));
    let client = Arc::new(
        PrioritizedDownloadClientRouter::new(
            config_store,
            harness.ctx.settings_store.clone(),
            harness.ctx.staged_nzb_store.clone(),
            Arc::new(tokio::sync::Semaphore::new(1)),
            None,
        )
        .with_catalog_offer_links(repository.clone(), resolver.clone()),
    );
    harness.app = harness
        .app
        .with_test_overrides(|builder| builder.with_download_client(client.clone()));
    harness.schema =
        scryer_interface::build_schema(harness.app.clone(), harness.ctx.auth_runtime.clone());

    let source = harness
        .create(json!({
            "name": "HTTP queue fixture", "origin": "URL", "url": harness.source_url()
        }))
        .await;
    let source_id = source["id"].as_str().unwrap();
    harness.data(
        "mutation($id: ID!) { configureCatalogSourceAcquisition(id: $id, enabled: true, connections: 1) { id } }",
        json!({"id": source_id}),
    ).await;
    let sync = harness
        .data(
            "mutation($id: ID!) { syncCatalogSource(id: $id) { snapshotId } }",
            json!({"id": source_id}),
        )
        .await;
    let snapshot = sync["syncCatalogSource"]["snapshotId"].as_str().unwrap();
    harness
        .wait_for_snapshot(source_id, snapshot, "ACTIVE")
        .await;
    let offers = sqlx::query_scalar::<_, String>(
        "SELECT id FROM ps_catalog_offers WHERE snapshot_id = ? ORDER BY title_raw LIMIT 2",
    )
    .bind(snapshot)
    .fetch_all(harness.ctx.db.pool())
    .await
    .unwrap();
    assert_eq!(offers.len(), 2);

    let mut candidates = repository
        .offer_download_candidates(&offers[1..])
        .await
        .unwrap();
    let reservation = OfferDownloadReservation::new(
        candidates.pop().unwrap().offer,
        OfferDownloadTarget::new("second-film".into(), Vec::new()).unwrap(),
    )
    .unwrap();
    let OfferDownloadAdmission::Created(orphan) = repository
        .reserve_offer_download(reservation, now)
        .await
        .unwrap()
    else {
        panic!("the orphan fixture must have an open reservation");
    };
    harness.app.recover_catalog_offer_downloads().await.unwrap();
    let still_open = sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM ps_catalog_offer_downloads WHERE download_id = ? AND closed_at IS NULL)"
    ).bind(orphan.as_str()).fetch_one(harness.ctx.db.pool()).await.unwrap();
    assert!(
        still_open,
        "a missing queue file must not close reservations"
    );

    // Hold the synthetic playlist response after the synchronization.
    // A queued job remains active while the next request checks its ID.
    harness.list_server.set_open(false);
    let next_request = harness.list_server.received() + 1;
    const DOWNLOAD: &str = "mutation($input: [CatalogOfferDownloadInput!]!) {
        downloadCatalogOffers(input: $input) { status reason downloadId }
    }";
    let input = |offer_id: &str, title_id: &str| {
        json!({"input": [
            {"offerId": offer_id, "target": {"titleId": title_id, "episodeIds": []}}
        ]})
    };
    let first = input(&offers[0], "first-film");
    let created = harness.data(DOWNLOAD, first.clone()).await;
    let created = &created["downloadCatalogOffers"][0];
    assert_eq!(created["status"], "CREATED", "{created}");
    harness.list_server.wait_for_received(next_request).await;
    let usage = tokio::time::timeout(
        crate::common::WAIT_UNTIL_TIMEOUT,
        harness.data(
            "query($id: ID!) {
                catalogSource(id: $id) { accounts { id transferStatus { ...Usage } } }
                catalogSources { items { accounts { id transferStatus { ...Usage } } } }
            }
            fragment Usage on CatalogSourceAccountTransferStatusPayload {
                activeTransfers cooldownUntil cooldownReason
            }",
            json!({ "id": source_id }),
        ),
    )
    .await
    .unwrap();
    let accounts = &usage["catalogSource"]["accounts"];
    assert_eq!(accounts, &usage["catalogSources"]["items"][0]["accounts"]);
    assert_eq!(accounts.as_array().unwrap().len(), 1);
    assert_eq!(
        accounts[0]["transferStatus"],
        json!({ "activeTransfers": 1, "cooldownUntil": null, "cooldownReason": null })
    );
    let existing = harness.data(DOWNLOAD, first).await;
    let existing = &existing["downloadCatalogOffers"][0];
    assert_eq!(existing["status"], "EXISTING", "{existing}");
    assert_eq!(existing["downloadId"], created["downloadId"]);

    // The first queue now exists. The unused second client still prevents
    // automatic recovery from inferring absence from just the first queue.
    harness.app.recover_catalog_offer_downloads().await.unwrap();
    let still_open = sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM ps_catalog_offer_downloads WHERE download_id = ? AND closed_at IS NULL)"
    ).bind(orphan.as_str()).fetch_one(harness.ctx.db.pool()).await.unwrap();
    assert!(still_open);

    // A directory at the queue path is a read error, even on explicit
    // resubmission. Move the synthetic directory aside before testing absence.
    let unreadable = unused_output
        .path()
        .join(".scryer-http/queue-unused-catalog-http-fixture.json");
    tokio::fs::create_dir_all(&unreadable).await.unwrap();
    let refused = harness
        .data(DOWNLOAD, input(&offers[1], "second-film"))
        .await;
    assert_eq!(refused["downloadCatalogOffers"][0]["status"], "REFUSED");
    assert_eq!(
        refused["downloadCatalogOffers"][0]["reason"],
        "HTTP_RELEASE_LINK_UNAVAILABLE"
    );
    let still_open = sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM ps_catalog_offer_downloads WHERE download_id = ? AND closed_at IS NULL)"
    ).bind(orphan.as_str()).fetch_one(harness.ctx.db.pool()).await.unwrap();
    assert!(still_open);
    tokio::fs::rename(
        &unreadable,
        unused_output.path().join("synthetic-queue-directory"),
    )
    .await
    .unwrap();

    let replacement = harness
        .data(DOWNLOAD, input(&offers[1], "second-film"))
        .await;
    let replacement = &replacement["downloadCatalogOffers"][0];
    assert_eq!(replacement["status"], "CREATED", "{replacement}");
    assert_ne!(replacement["downloadId"], orphan.to_wire());
    let reason = sqlx::query_scalar::<_, String>(
        "SELECT failure_reason FROM ps_catalog_offer_downloads WHERE download_id = ? AND closed_at IS NOT NULL"
    ).bind(orphan.as_str()).fetch_one(harness.ctx.db.pool()).await.unwrap();
    assert_eq!(reason, refusal::SYNC_ABORTED);

    // Pause both jobs before releasing the fixture playlist. Cache probes
    // below then own all reads and can distinguish a hit from a fresh read.
    let first_id = DownloadId::from_wire(created["downloadId"].as_str().unwrap()).unwrap();
    let second_id = DownloadId::from_wire(replacement["downloadId"].as_str().unwrap()).unwrap();
    const CLIENT_ID: &str = "catalog-http-fixture";
    for id in [first_id, second_id] {
        client
            .pause_queue_item_for_client(CLIENT_ID, &id.as_str())
            .await
            .unwrap();
    }
    let settings = repository
        .catalog_transfer_settings(source_id)
        .await
        .unwrap();
    let account = &settings.accounts[0];
    let first_ticket = repository
        .offer_transfer_ticket(first_id, &account.id, chrono::Utc::now())
        .await
        .unwrap()
        .unwrap();
    let second_ticket = repository
        .offer_transfer_ticket(second_id, &account.id, chrono::Utc::now())
        .await
        .unwrap()
        .unwrap();
    harness.list_server.set_open(true);
    let request = |requested_key, fresh| OfferUrlRequest {
        source_id: source_id.into(),
        account_id: first_ticket.account_id.clone(),
        revision: first_ticket.revision,
        account_expires_at: first_ticket.account_expires_at,
        encrypted_playlist: first_ticket.encrypted_playlist.clone(),
        requested_key,
        pending_keys: [
            first_ticket.offer_key.clone(),
            second_ticket.offer_key.clone(),
        ]
        .into(),
        fresh,
    };
    let warm = || resolver.resolve(request(first_ticket.offer_key.clone(), true));
    let probe = || resolver.resolve(request(second_ticket.offer_key.clone(), false));
    warm().await.unwrap();

    use tracing::instrument::WithSubscriber as _;
    use tracing_subscriber::Layer as _;

    let logs = CapturedLogs::default();
    let repository_errors = logs
        .clone()
        .with_filter(tracing_subscriber::filter::filter_fn(|metadata| {
            metadata.is_event()
                && metadata.fields().field("error_id").is_some()
                && metadata.fields().field("error_kind").is_some()
                && metadata.fields().field("error").is_some()
        }));
    let deletion = harness.execute(harness.request(
        "mutation($input: DeleteDownloadInput!) { deleteDownload(input: $input) { commandId } }",
        json!({"input": {
            "clientId": CLIENT_ID, "clientType": "http",
            "downloadClientItemId": second_id.as_str(), "isHistory": false, "removeData": false
        }}),
    )).with_subscriber(tracing_subscriber::registry().with(repository_errors)).await;
    assert!(
        deletion.errors.is_empty(),
        "deleteDownload for {second_id} returned {:?}; server diagnostics: {}",
        deletion.errors,
        scryer_application::url_redaction::redact_url_credentials(&logs.0.lock().unwrap()),
    );
    let deletion = deletion.data.into_json().unwrap();
    let command_id = deletion["deleteDownload"]["commandId"].as_str().unwrap();
    let stop = tokio_util::sync::CancellationToken::new();
    let worker = tokio::spawn(scryer_application::start_background_download_delete_poller(
        harness.app.clone(),
        stop.child_token(),
    ));
    tokio::time::timeout(crate::common::WAIT_UNTIL_TIMEOUT, async {
        loop {
            let status: String =
                sqlx::query_scalar("SELECT status FROM download_queue_commands WHERE id = ?")
                    .bind(command_id)
                    .fetch_one(harness.ctx.db.pool())
                    .await
                    .unwrap();
            if status == "completed" {
                break;
            }
            assert_ne!(status, "failed", "catalog download cancellation failed");
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("catalog download cancellation completes");
    stop.cancel();
    tokio::time::timeout(crate::common::WAIT_UNTIL_TIMEOUT, worker)
        .await
        .unwrap()
        .unwrap();
    let reads = harness.list_server.received();
    probe().await.unwrap();
    assert_eq!(
        harness.list_server.received(),
        reads + 1,
        "cancellation evicts the warmed URL"
    );

    for mutation in [
        "mutation($id: ID!) { configureCatalogSourceAcquisition(id: $id, enabled: false, connections: 1) { id } }",
        "mutation($id: ID!) { archiveCatalogSource(id: $id) { id } }",
    ] {
        warm().await.unwrap();
        let reads = harness.list_server.received();
        harness.data(mutation, json!({"id": source_id})).await;
        probe().await.unwrap();
        assert_eq!(
            harness.list_server.received(),
            reads + 1,
            "{mutation} evicts the warmed URL"
        );
    }
}

#[tokio::test]
async fn a_provider_answer_in_flight_cannot_follow_a_replaced_address() {
    tokio::time::timeout(crate::common::WAIT_UNTIL_TIMEOUT, async {
        let body = json!({
            "user_info": { "auth": 1, "status": "Active", "exp_date": "1893456000",
                           "max_connections": "2", "active_cons": 1, "message": PASS }
        });
        let harness = Harness::new(body.to_string(), true).await;
        let created = harness
            .data(
                "mutation($input: CreateCatalogSourceInput!) {
                createCatalogSource(input: $input) { id accounts { id } }
            }",
                json!({"input": {"name":"Fixture", "origin":"URL", "url": harness.source_url()}}),
            )
            .await;
        let source = &created["createCatalogSource"];
        let ids = json!({"s":source["id"], "a":source["accounts"][0]["id"]});
        let check = "mutation($s: ID!, $a: ID!) {
            checkCatalogSourceAccount(sourceId: $s, accountId: $a) {
                accounts { providerStatus expiresAt expiresOrigin providerExpiresAt
                           providerConnections providerActiveConnections checkReason }
            }
        }";
        let checked = harness.data(check, ids.clone()).await;
        let account = &checked["checkCatalogSourceAccount"]["accounts"][0];
        assert_eq!(account["providerStatus"], "ACTIVE");
        assert_eq!(account["expiresOrigin"], "PROVIDER");
        assert_eq!(account["expiresAt"], account["providerExpiresAt"]);
        assert_eq!(account["providerConnections"], 2);
        assert_eq!(account["providerActiveConnections"], 1);
        assert!(account["checkReason"].is_null());

        harness.list_server.set_open(false);
        let next_request = harness.list_server.received() + 1;
        let (error, ()) = tokio::join!(harness.refusal(check, ids.clone()), async {
            harness.list_server.wait_for_received(next_request).await;
            harness
                .data(
                    r#"mutation($s: ID!, $a: ID!) {
                        updateCatalogSourceAccount(sourceId: $s, accountId: $a, input: {
                            label: "Fixture", kind: M3U_URL, connections: 1, enabled: true,
                            url: "https://fixture.invalid/new.m3u"
                        }) { id }
                    }"#,
                    ids.clone(),
                )
                .await;
            harness.list_server.set_open(true);
        });
        assert_eq!(error["reason"], refusal::EDIT_CONFLICT);
        let current = harness
            .data(
                "query($s: ID!) {
                catalogSource(id: $s) { accounts { checkedAt providerStatus expiresAt } }
            }",
                json!({"s":source["id"]}),
            )
            .await;
        assert_eq!(
            current["catalogSource"]["accounts"][0],
            json!({"checkedAt":null, "providerStatus":null, "expiresAt":null})
        );
        let transcript = harness.transcript.lock().unwrap();
        for secret in [USER, PASS, "player_api.php"] {
            assert!(!transcript.contains(secret));
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn catalog_source_accounts_are_atomic_ordered_and_secret() {
    let harness = Harness::new(films(2), true).await;
    let create = "mutation($input: CreateCatalogSourceInput!) {
        createCatalogSource(input: $input) { id hasUrl accounts { id label kind hasUrl position } }
    }";
    let account = json!({
        "label": "Primary", "kind": "XTREAM",
        "xtream": { "server": "https://example.com:8443/provider",
                    "username": "invented&user", "password": "invented#pass" }
    });
    let second = json!({
        "label": "Secondary", "kind": "M3U_URL", "url": "https://example.com/secondary"
    });
    let input = |accounts: Vec<Value>| {
        json!({
            "input": { "name": "Synthetic provider", "origin": "URL", "accounts": accounts }
        })
    };
    let mut malformed = account.clone();
    malformed["xtream"]["password"] = json!(["invented#pass"]);
    let response = harness
        .execute(harness.request(create, input(vec![malformed])))
        .await;
    assert_eq!(response.errors.len(), 1);
    assert!(!response.errors[0].message.contains("invented#pass"));
    let failed = harness
        .refusal(
            create,
            input(vec![
                account.clone(),
                json!({
                    "label": "Invalid", "kind": "XTREAM",
                    "xtream": { "server": "https://example.com/?invented#pass",
                                "username": "invented&user", "password": "invented#pass" }
                }),
            ]),
        )
        .await;
    assert_eq!(failed["reason"], "CATALOG_SOURCE_ACCOUNT_INPUT_INVALID");
    let listed = harness
        .data(
            "{ catalogSources { items { id accounts { id } } } }",
            json!({}),
        )
        .await;
    assert_eq!(listed["catalogSources"]["items"], json!([]));
    let failed = harness
        .refusal(create, input(vec![second.clone(); 51]))
        .await;
    assert_eq!(failed["reason"], "CATALOG_SOURCE_ACCOUNT_LIMIT_REACHED");

    let created = harness.data(create, input(vec![account, second])).await;
    let source = &created["createCatalogSource"];
    let first = &source["accounts"][0];
    let second = &source["accounts"][1];
    assert_eq!(source["hasUrl"], true);
    assert_eq!(first["kind"], "XTREAM");
    assert_eq!(first["position"], 0);
    let checked = harness.data(
        "mutation($s: ID!, $a: ID!) {
            checkCatalogSourceAccount(sourceId: $s, accountId: $a) {
                accounts { checkedAt checkReason providerStatus providerExpiresAt providerConnections providerActiveConnections }
            }
        }",
        json!({"s": source["id"], "a": second["id"]}),
    ).await;
    let result = &checked["checkCatalogSourceAccount"]["accounts"][1];
    assert_eq!(
        result["checkReason"],
        "CATALOG_SOURCE_ACCOUNT_CHECK_UNSUPPORTED"
    );
    assert!(result["checkedAt"].is_string());
    assert!(result["providerStatus"].is_null());
    assert_eq!(second["position"], 1);
    let usage = harness
        .data(
            "query($id: ID!) {
                catalogSource(id: $id) { accounts { id usage: transferStatus { ...Usage } } }
                catalogSources { items { accounts { id usage: transferStatus { ...Usage } } } }
            }
            fragment Usage on CatalogSourceAccountTransferStatusPayload {
                activeTransfers cooldownUntil cooldownReason
            }",
            json!({ "id": source["id"] }),
        )
        .await;
    let accounts = &usage["catalogSource"]["accounts"];
    assert_eq!(accounts, &usage["catalogSources"]["items"][0]["accounts"]);
    assert_eq!(
        accounts[0]["usage"],
        json!({ "activeTransfers": 0, "cooldownUntil": null, "cooldownReason": null })
    );
    let moved = harness
        .data(
            "mutation($s: ID!, $a: [ID!]!) {
        reorderCatalogSourceAccounts(sourceId: $s, accountIds: $a) {
            accounts { id position }
        }
    }",
            json!({ "s": source["id"], "a": [second["id"], first["id"]] }),
        )
        .await;
    assert_eq!(
        moved["reorderCatalogSourceAccounts"]["accounts"][0]["id"],
        second["id"]
    );
    let update = "mutation($s: ID!, $a: ID!, $input: UpdateCatalogSourceAccountInput!) {
            updateCatalogSourceAccount(sourceId: $s, accountId: $a, input: $input) {
                accounts { id enabled expiresAt expiresOrigin hasUrl connections }
            }
        }";
    let edited = harness
        .data(
            update,
            json!({ "s": source["id"], "a": first["id"], "input": {
                "label": "Renewed", "kind": "XTREAM", "expiresAt": "2040-01-01T00:00:00Z",
                "connections": 50, "enabled": false
            }}),
        )
        .await;
    let edited = &edited["updateCatalogSourceAccount"]["accounts"][1];
    assert_eq!(edited["expiresOrigin"], "MANUAL");
    assert_eq!(edited["hasUrl"], true);
    assert_eq!(edited["connections"], 50);
    assert_eq!(edited["enabled"], false);
    let settings = json!({
        "label": "Renamed", "kind": "XTREAM", "connections": 50, "enabled": false
    });
    for field in ["enabled", "connections"] {
        let mut omitted = settings.clone();
        omitted.as_object_mut().unwrap().remove(field);
        let response = harness
            .execute(harness.request(
                update,
                json!({
                    "s": source["id"], "a": first["id"], "input": omitted
                }),
            ))
            .await;
        assert_eq!(response.errors.len(), 1, "{field} must be required");
    }
    let renamed = harness
        .data(
            update,
            json!({
                "s": source["id"], "a": first["id"], "input": settings
            }),
        )
        .await;
    let renamed = &renamed["updateCatalogSourceAccount"]["accounts"][1];
    assert_eq!(renamed["expiresAt"], edited["expiresAt"]);
    assert_eq!(renamed["expiresOrigin"], "MANUAL");
    assert_eq!(renamed["hasUrl"], true);
    assert_eq!(renamed["enabled"], false);
    let mut settings = settings;
    settings["expiresAt"] = Value::Null;
    let cleared = harness
        .data(
            update,
            json!({
                "s": source["id"], "a": first["id"], "input": settings
            }),
        )
        .await;
    let cleared = &cleared["updateCatalogSourceAccount"]["accounts"][1];
    assert_eq!(cleared["expiresAt"], Value::Null);
    assert_eq!(cleared["expiresOrigin"], Value::Null);

    let remaining = harness
        .data(
            "mutation($s: ID!, $a: ID!) {
        removeCatalogSourceAccount(sourceId: $s, accountId: $a) {
            hasUrl accounts { id position }
        }
    }",
            json!({ "s": source["id"], "a": second["id"] }),
        )
        .await;
    assert_eq!(
        remaining["removeCatalogSourceAccount"]["accounts"][0]["position"],
        0
    );

    let add = "mutation($s: ID!, $input: CatalogSourceAccountInput!) {
        addCatalogSourceAccount(sourceId: $s, input: $input) { accounts { id position } }
    }";
    let added = harness
        .data(
            add,
            json!({ "s": source["id"], "input": {
                "label": "Replacement", "kind": "M3U_URL", "url": "https://example.com/replacement"
            }}),
        )
        .await;
    assert_eq!(
        added["addCatalogSourceAccount"]["accounts"][1]["position"],
        1
    );
    let transcript = harness.transcript.lock().unwrap();
    for secret in [
        "invented&user",
        "invented#pass",
        "invented%26user",
        "invented%23pass",
    ] {
        assert!(!transcript.contains(secret));
    }
}
