use super::*;
use scryer_application::acquisition_sources::{
    PreparedIndexerEdit, SourceChange, SourceLimits, SourceTestCapabilities, SourceTestProjection,
    SourceTestResult, SourceTestStatus,
};
use scryer_application::{
    INDEXER_ROUTING_SETTINGS_KEY, IndexerClient, IndexerConfigRepository, IndexerConfigUpdate,
    IndexerManagementClient, IndexerPluginProvider, SETTINGS_SCOPE_SYSTEM,
};
use scryer_domain::{AppPermission, ConfigFieldDef, IndexerConfig};
use scryer_infrastructure_acquisition::indexers::config_store::IndexerConfigStore;
use scryer_infrastructure_sql::runtime::{SqlArg, SqlRuntime, StoreDatastore};
use scryer_interface::context::ApiSchema;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};

struct IndexerSpy {
    provider: Arc<dyn IndexerPluginProvider>,
    clients: AtomicUsize,
    validation_error: Mutex<Option<AppError>>,
}

impl IndexerPluginProvider for IndexerSpy {
    fn client_for_provider(&self, _: &IndexerConfig) -> Option<Arc<dyn IndexerClient>> {
        self.clients.fetch_add(1, Ordering::Relaxed);
        None
    }

    fn management_client_for_provider(
        &self,
        _: &IndexerConfig,
    ) -> Option<Arc<dyn IndexerManagementClient>> {
        self.clients.fetch_add(1, Ordering::Relaxed);
        None
    }

    fn available_provider_types(&self) -> Vec<String> {
        self.provider.available_provider_types()
    }

    fn scoring_policies(&self) -> Vec<scryer_rules::UserPolicy> {
        Vec::new()
    }

    fn config_fields_for_provider(&self, provider: &str) -> Vec<ConfigFieldDef> {
        self.provider.config_fields_for_provider(provider)
    }

    fn validate_config_for_provider(&self, provider: &str, config: &str) -> AppResult<()> {
        if let Some(error) = self.validation_error.lock().unwrap().take() {
            return Err(error);
        }
        self.provider.validate_config_for_provider(provider, config)
    }
}

async fn seed_source_routing(ctx: &TestContext) {
    ctx.settings_store
        .batch_ensure_setting_definitions(vec![SettingDefinitionSeed {
            category: "media".into(),
            scope: SETTINGS_SCOPE_SYSTEM.into(),
            key_name: INDEXER_ROUTING_SETTINGS_KEY.into(),
            data_type: "json".into(),
            default_value_json: "{}".into(),
            is_sensitive: false,
            validation_json: None,
        }])
        .await
        .unwrap();
}

#[tokio::test]
async fn acquisition_sources_are_inert_and_keep_native_indexers() {
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        let spy = Arc::new(IndexerSpy {
            provider: Arc::new(scryer_plugins::build_indexer_plugin_provider(&[], &[])),
            clients: AtomicUsize::new(0),
            validation_error: Mutex::new(None),
        });
        let ctx = TestContext::new_with_indexer_provider(spy.clone()).await;
        seed_source_routing(&ctx).await;
        let admin = ctx.app.find_or_create_default_user().await.unwrap();
        assert!(ctx.app.get_acquisition_settings(&admin).await.unwrap().enabled);
        let mut wake = std::pin::pin!(ctx.app.acquisition_wake_for_test().notified());
        assert!(!wake.as_mut().enable());
        let mut indexers_changed = ctx.app.subscribe_indexers_changed(&admin).await.unwrap();
        sqlx::raw_sql(
            "CREATE TRIGGER reject_source_wanted BEFORE INSERT ON wanted_items
             BEGIN SELECT RAISE(ABORT, 'source management must not create wanted work'); END;
             CREATE TRIGGER reject_source_download BEFORE INSERT ON download_submissions
             BEGIN SELECT RAISE(ABORT, 'source management must not submit downloads'); END;
             CREATE TRIGGER reject_source_transcode BEFORE INSERT ON transcode_jobs
             BEGIN SELECT RAISE(ABORT, 'source management must not queue conversions'); END;",
        )
        .execute(ctx.db.pool())
        .await
        .unwrap();

        let watched = [&ctx.nzbgeek_server, &ctx.nzbget_server, &ctx.smg_server];
        let mut counts = Vec::new();
        for server in watched {
            counts.push(server.received_requests().await.unwrap().len());
        }

        let create = r#"mutation {
            createAcquisitionSource(input: {kind: TORZNAB, name: "Synthetic",
                baseUrl: "https://indexer.example.invalid", apiKey: "synthetic-secret"}) {
                id nativeRef enabled revision
            }
        }"#;
        let blank_name = create.replace("Synthetic", "  ");
        let refused = schema_exec(&ctx, &blank_name, Some(admin.clone())).await;
        assert_eq!(refused["errors"][0]["extensions"]["reason"], "ACQUISITION_SOURCE_INVALID_CONFIGURATION");
        *spy.validation_error.lock().unwrap() =
            Some(AppError::Repository("synthetic provider failure".into()));
        let unavailable = schema_exec(&ctx, create, Some(admin.clone())).await;
        assert_eq!(unavailable["errors"][0]["extensions"]["code"], "INTERNAL_ERROR");
        assert!(!unavailable.to_string().contains("synthetic-secret"));
        let provider_unavailable =
            scryer_application::error_reasons::integration::INDEXER_PROVIDER_UNAVAILABLE;
        *spy.validation_error.lock().unwrap() = Some(AppError::validation_refused(
            provider_unavailable,
            "synthetic provider unavailable",
        ));
        let unavailable = schema_exec(&ctx, create, Some(admin.clone())).await;
        assert_eq!(unavailable["errors"][0]["extensions"]["reason"], provider_unavailable);
        assert!(indexers_changed.is_empty());

        let created = schema_exec(&ctx, create, Some(admin.clone())).await;
        assert_no_errors(&created);
        indexers_changed.try_recv().expect("created indexer notification");
        assert!(!created.to_string().contains("synthetic-secret"));
        let source = &created["data"]["createAcquisitionSource"];
        let id = source["id"].as_str().unwrap();
        let native = source["nativeRef"].as_str().unwrap();
        for (facet, category) in [("movie", "2000"), ("series", "5000"), ("anime", "5070")] {
            let routing = ctx.settings_store
                .get_setting_json(SETTINGS_SCOPE_SYSTEM, INDEXER_ROUTING_SETTINGS_KEY, Some(facet.into()))
                .await.unwrap().unwrap();
            let routing: Value = serde_json::from_str(&routing).unwrap();
            assert_eq!(routing[native]["categories"], serde_json::json!([category]));
        }
        assert_eq!(source["enabled"], false);
        let flags: (bool, bool, bool) = sqlx::query_as(
            "SELECT is_enabled, enable_auto_search, enable_interactive_search FROM indexers WHERE id = ?",
        )
        .bind(native)
        .fetch_one(ctx.db.pool())
        .await
        .unwrap();
        assert_eq!(flags, (false, false, false));
        let at_rest: String = sqlx::query_scalar("SELECT config_json FROM indexers WHERE id = ?")
            .bind(native).fetch_one(ctx.db.pool()).await.unwrap();
        assert!(!at_rest.contains("synthetic-secret"));
        let invalid_url = create.replace("https://indexer.example.invalid", "https://indexer.example.invalid?apikey=query-secret");
        let error = schema_exec(&ctx, &invalid_url, Some(admin.clone())).await;
        assert_eq!(error["errors"][0]["extensions"]["reason"], "ACQUISITION_SOURCE_INVALID_CONFIGURATION");
        assert!(!error.to_string().contains("query-secret"));
        assert!(!error.to_string().contains("synthetic-secret"));

        let indexers = IndexerConfigStore::new(ctx.db.datastore(), ctx.db.encryption_key_state());
        indexers.update(IndexerConfigUpdate {
            id: native.into(),
            config_json: Some(serde_json::json!({
                "base_url": "https://indexer.example.invalid",
                "api_key": "synthetic-secret",
                "additional_params": "passkey=synthetic-passkey",
            }).to_string()),
            ..Default::default()
        }).await.unwrap();
        for (endpoint, expected_key, expected_params) in [
            (r#"baseUrl: "https://indexer.example.invalid/""#, Some("synthetic-secret"), Some("passkey=synthetic-passkey")),
            (r#"apiKey: """#, None, Some("passkey=synthetic-passkey")),
            (r#"baseUrl: "https://other.example.invalid", apiKey: "fresh-key""#, Some("fresh-key"), None),
            (r#"baseUrl: "https://indexer.example.invalid""#, None, None),
        ] {
            let update_endpoint = format!(r#"mutation {{
                updateAcquisitionSource(id: "{id}", input: {{{endpoint}}}) {{ id }}
            }}"#);
            let edited = schema_exec(&ctx, &update_endpoint, Some(admin.clone())).await;
            assert_no_errors(&edited);
            let config = indexers.get_by_id(native).await.unwrap().unwrap();
            let config: Value = serde_json::from_str(config.config_json.as_deref().unwrap()).unwrap();
            assert_eq!(config["api_key"].as_str(), expected_key);
            assert_eq!(config["additional_params"].as_str(), expected_params);
            indexers_changed.try_recv().expect("connection edit notification");
        }

        sqlx::query("UPDATE ps_acquisition_sources SET tested_at = ?, test_reason = 'SYNTHETIC' WHERE id = ?")
            .bind("2026-01-01T00:00:00.000Z")
            .bind(id)
            .execute(ctx.db.pool())
            .await
            .unwrap();
        let invalid_limits = format!(r#"mutation {{
            updateAcquisitionSource(id: "{id}", input: {{limits: {{requestLimit: 3}}}}) {{ id }}
        }}"#);
        let refused = schema_exec(&ctx, &invalid_limits, Some(admin.clone())).await;
        assert_eq!(refused["errors"][0]["extensions"]["reason"], "ACQUISITION_SOURCE_INVALID_LIMITS");
        assert!(indexers_changed.is_empty());

        let edit = format!(r#"mutation {{
            updateAcquisitionSource(id: "{id}", input: {{name: "Renamed",
                baseUrl: "https://updated.example.invalid", apiKey: "rotated-secret",
                limits: {{requestLimit: 3, windowSeconds: 60, maxInFlight: 1}}}}) {{ name requestLimit testedAt testReason }}
        }}"#);
        let edited = schema_exec(&ctx, &edit, Some(admin.clone())).await;
        assert_no_errors(&edited);
        indexers_changed.try_recv().expect("edited indexer notification");
        assert_eq!(edited["data"]["updateAcquisitionSource"]["name"], "Renamed");
        assert_eq!(edited["data"]["updateAcquisitionSource"]["requestLimit"], 3);
        assert!(edited["data"]["updateAcquisitionSource"]["testedAt"].is_null());
        assert!(edited["data"]["updateAcquisitionSource"]["testReason"].is_null());
        assert!(!edited.to_string().contains("rotated-secret"));

        for enabled in [true, false] {
            let toggle = format!(
                r#"mutation {{ setAcquisitionSourceEnabled(id: "{id}", enabled: {enabled}) {{ enabled }} }}"#
            );
            let toggled = schema_exec(&ctx, &toggle, Some(admin.clone())).await;
            assert_no_errors(&toggled);
            assert_eq!(toggled["data"]["setAcquisitionSourceEnabled"]["enabled"], enabled);
        }
        let unlink = format!(r#"mutation {{ unlinkAcquisitionSource(id: "{id}") }}"#);
        assert_no_errors(&schema_exec(&ctx, &unlink, Some(admin.clone())).await);

        // Simulate a previously configured native indexer with its own search settings.
        sqlx::query("UPDATE indexers SET is_enabled = true, enable_auto_search = true, max_requests_per_month = 13 WHERE id = ?")
            .bind(native)
            .execute(ctx.db.pool())
            .await
            .unwrap();
        let link = format!(
            r#"mutation {{ linkAcquisitionSource(nativeRef: "{native}") {{ id revision enabled nativeMaxRequestsPerMonth }} }}"#
        );
        let linked = schema_exec(&ctx, &link, Some(admin.clone())).await;
        assert_no_errors(&linked);
        let linked = &linked["data"]["linkAcquisitionSource"];
        let linked_id = linked["id"].as_str().unwrap();
        assert_eq!(linked["nativeMaxRequestsPerMonth"], 13);
        let duplicate = schema_exec(&ctx, &link, Some(admin.clone())).await;
        assert_eq!(duplicate["errors"][0]["extensions"]["reason"], "ACQUISITION_SOURCE_ALREADY_LINKED");
        assert!(
            sqlx::query_scalar::<_, bool>("SELECT enable_auto_search FROM indexers WHERE id = ?")
                .bind(native).fetch_one(ctx.db.pool()).await.unwrap()
        );

        let second = schema_exec(&ctx, &create.replace("TORZNAB", "NEWZNAB"), Some(admin.clone())).await;
        assert_no_errors(&second);
        let second = &second["data"]["createAcquisitionSource"];
        let reorder = format!(r#"mutation {{
            reorderAcquisitionSources(order: [
                {{id: "{}", revision: {}}}, {{id: "{linked_id}", revision: {}}}
            ])
        }}"#, second["id"].as_str().unwrap(), second["revision"], linked["revision"]);
        let (left, right) = tokio::join!(
            schema_exec(&ctx, &reorder, Some(admin.clone())),
            schema_exec(&ctx, &reorder, Some(admin.clone()))
        );
        let (winner, stale) = if left["errors"].is_null() {(left, right)} else {(right, left)};
        assert_eq!(winner["data"]["reorderAcquisitionSources"], true);
        assert_eq!(stale["errors"][0]["extensions"]["reason"], "ACQUISITION_SOURCE_STALE");

        sqlx::query("DELETE FROM indexers WHERE id = ?")
            .bind(native)
            .execute(ctx.db.pool())
            .await
            .unwrap();
        // Reconstruct the configuration store as startup does.
        let restarted = IndexerConfigStore::new(ctx.db.datastore(), ctx.db.encryption_key_state());
        let page = restarted.acquisition_sources().unwrap().page(2, 0, SourceTestProjection::Omit).await.unwrap();
        assert_eq!(page[0].id, second["id"].as_str().unwrap());
        assert_eq!(page[1].id, linked_id);
        assert_eq!(page[1].reason, Some("ACQUISITION_SOURCE_INDEXER_MISSING"));
        let schema = scryer_interface::build_schema(ctx.app.clone(), ctx.auth_runtime.clone());
        let response = schema.execute(async_graphql::Request::new(
            "{ acquisitionSources(first: 1, offset: 1) { nodes { id nativeRef reason testReason } } }",
        ).data(admin)).await;
        let listed = serde_json::to_value(response).unwrap();
        assert_no_errors(&listed);
        let row = &listed["data"]["acquisitionSources"]["nodes"][0];
        assert_eq!(row["id"], linked_id);
        assert_eq!(row["reason"], "ACQUISITION_SOURCE_INDEXER_MISSING");
        assert!(!listed.to_string().contains("rotated-secret"));
        assert!(!wake.as_mut().enable());
        assert_eq!(spy.clients.load(Ordering::Relaxed), 0);
        for (server, before) in watched.into_iter().zip(counts) {
            assert_eq!(server.received_requests().await.unwrap().len(), before);
        }
    }).await.expect("source operations must finish");
}

async fn source_request(schema: &ApiSchema, query: &str, actor: &User) -> Value {
    let response = schema
        .execute(async_graphql::Request::new(query).data(actor.clone()))
        .await;
    serde_json::to_value(response).unwrap()
}

async fn source_write(datastore: &StoreDatastore, sql: &str, args: Vec<SqlArg>) {
    SqlRuntime::execute_write(datastore, "acquisition_source_fixture", sql, args)
        .await
        .unwrap();
}

async fn source_counts(datastore: &StoreDatastore) -> (i64, i64) {
    let row = SqlRuntime::fetch_optional(
        datastore.read_exec(),
        "SELECT (SELECT COUNT(*) FROM indexers) AS indexers,
                (SELECT COUNT(*) FROM ps_acquisition_sources) AS sources",
        &[],
    )
    .await
    .unwrap()
    .unwrap();
    (row.i64("indexers").unwrap(), row.i64("sources").unwrap())
}

async fn acquisition_source_write_contract(
    ctx: &TestContext,
    datastore: &StoreDatastore,
    indexers: Arc<IndexerConfigStore>,
) {
    seed_source_routing(ctx).await;
    let app = ctx
        .app
        .with_test_overrides(|builder| builder.with_test_indexer_configs(indexers.clone()));
    let schema = scryer_interface::build_schema(app.clone(), ctx.auth_runtime.clone());
    let admin = ctx.app.find_or_create_default_user().await.unwrap();
    let mut system_only = admin.clone();
    system_only.authorization.loaded = true;
    system_only.authorization.app =
        AppPermissionMask::from_permission(AppPermission::ManageSystemSettings);
    let mut catalog_only = system_only.clone();
    catalog_only.authorization.app =
        AppPermissionMask::from_permission(AppPermission::ManageCatalogSettings);
    let mut neither = system_only.clone();
    neither.authorization.app = AppPermissionMask::NONE;

    let create = r#"mutation {
        createAcquisitionSource(input: {kind: TORZNAB, name: "  Synthetic  ",
            baseUrl: "https://indexer.example.invalid"}) { id name nativeRef position }
    }"#;
    let list = "{ acquisitionSources { nodes { id position revision } } }";
    let before = source_counts(datastore).await;
    for actor in [&system_only, &catalog_only] {
        assert_no_errors(&source_request(&schema, list, actor).await);
        let denied = source_request(&schema, create, actor).await;
        assert_eq!(denied["errors"][0]["extensions"]["code"], "UNAUTHORIZED");
        assert_eq!(source_counts(datastore).await, before);
    }
    let denied = source_request(&schema, list, &neither).await;
    assert_eq!(denied["errors"][0]["extensions"]["code"], "UNAUTHORIZED");

    let created = source_request(&schema, create, &admin).await;
    assert_no_errors(&created);
    let created = &created["data"]["createAcquisitionSource"];
    assert_eq!(created["name"], "Synthetic");
    let id = created["id"].as_str().unwrap();
    let native_ref = created["nativeRef"].as_str().unwrap();
    let counts = source_counts(datastore).await;
    assert_eq!(counts, (before.0 + 1, before.1 + 1));

    // Force source insertion to fail after the transaction inserts its indexer.
    source_write(
        datastore,
        "CREATE UNIQUE INDEX ps_test_one_source ON ps_acquisition_sources ((1))",
        vec![],
    )
    .await;
    let mut changes = app.subscribe_indexers_changed(&admin).await.unwrap();
    let rejected = source_request(&schema, create, &admin).await;
    assert_eq!(
        rejected["errors"][0]["extensions"]["code"],
        "INTERNAL_ERROR"
    );
    assert_eq!(source_counts(datastore).await, counts);
    assert!(changes.is_empty());
    source_write(datastore, "DROP INDEX ps_test_one_source", vec![]).await;

    let test = format!(r#"mutation {{ testAcquisitionSource(id: "{id}") {{ status }} }}"#);
    let denied = source_request(&schema, &test, &catalog_only).await;
    assert_eq!(denied["errors"][0]["extensions"]["code"], "UNAUTHORIZED");

    let store = indexers.acquisition_sources().unwrap();
    let tested_config = indexers.get_by_id(native_ref).await.unwrap().unwrap();
    let mut test_result = SourceTestResult {
        status: SourceTestStatus::Reachable,
        duration_ms: 23,
        tested_at: chrono::Utc::now(),
        capabilities: SourceTestCapabilities {
            category_ids: Some(vec![2000]),
            search_types: None,
        },
    };
    store
        .record_test(id, &tested_config, None, &test_result)
        .await
        .unwrap();
    test_result.duration_ms = 32;
    store
        .record_test(id, &tested_config, None, &test_result)
        .await
        .unwrap();
    assert_eq!(
        store
            .source(id)
            .await
            .unwrap()
            .last_test
            .unwrap()
            .duration_ms,
        32
    );
    let enabled = indexers
        .update(IndexerConfigUpdate {
            id: native_ref.into(),
            is_enabled: Some(true),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(enabled.is_enabled);
    assert_eq!(
        store
            .source(id)
            .await
            .unwrap()
            .last_test
            .unwrap()
            .duration_ms,
        32
    );
    indexers
        .update(IndexerConfigUpdate {
            id: native_ref.into(),
            is_enabled: Some(false),
            ..Default::default()
        })
        .await
        .unwrap();
    let mut parent = enabled.clone();
    parent.id = "source-test-prowlarr".into();
    parent.provider_type = "prowlarr".into();
    let mut parent = indexers.create(parent).await.unwrap();
    let mut child = enabled;
    child.id = "source-test-prowlarr-child".into();
    child.managed_parent_config_id = Some(parent.id.clone());
    child.managed_child_key = Some("7".into());
    let mut child = indexers.create(child).await.unwrap();
    let linked = source_request(
        &schema,
        &format!(
            r#"mutation {{ linkAcquisitionSource(nativeRef: "{}") {{ id }} }}"#,
            child.id
        ),
        &admin,
    )
    .await;
    assert_no_errors(&linked);
    let child_source = linked["data"]["linkAcquisitionSource"]["id"]
        .as_str()
        .unwrap();
    store
        .record_test(child_source, &child, Some(&parent), &test_result)
        .await
        .unwrap();

    // The same fields are rewritten by the managed indexer sync.
    let before_sync = child.clone();
    child = indexers
        .update_from_sync_snapshot(
            IndexerConfigUpdate {
                id: child.id.clone(),
                name: Some("Synced child".into()),
                provider_type: Some(child.provider_type.clone()),
                derived_base_url: Some(child.base_url.clone()),
                config_json: child.config_json.clone(),
                managed_parent_config_id: Some(child.managed_parent_config_id.clone()),
                managed_child_key: Some(child.managed_child_key.clone()),
                ..Default::default()
            },
            &before_sync,
        )
        .await
        .unwrap();
    assert!(
        store
            .source(child_source)
            .await
            .unwrap()
            .last_test
            .is_some()
    );
    store
        .record_test(child_source, &before_sync, Some(&parent), &test_result)
        .await
        .expect("an in-flight probe survives an equivalent sync");

    parent = indexers
        .update(IndexerConfigUpdate {
            id: parent.id.clone(),
            name: Some("Renamed Prowlarr".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(
        store
            .source(child_source)
            .await
            .unwrap()
            .last_test
            .is_some()
    );

    for patch in [
        IndexerConfigUpdate {
            derived_base_url: Some("https://other-parent.example.invalid".into()),
            ..Default::default()
        },
        IndexerConfigUpdate {
            config_json: Some(r#"{"api_key":"replacement-parent-key"}"#.into()),
            ..Default::default()
        },
    ] {
        store
            .record_test(child_source, &child, Some(&parent), &test_result)
            .await
            .unwrap();
        let before_edit = parent.clone();
        parent = indexers
            .update(IndexerConfigUpdate {
                id: parent.id.clone(),
                ..patch
            })
            .await
            .unwrap();
        assert!(
            store
                .source(child_source)
                .await
                .unwrap()
                .last_test
                .is_none()
        );
        let stale = store
            .record_test(child_source, &child, Some(&before_edit), &test_result)
            .await
            .unwrap_err();
        assert_eq!(stale.validation_reason(), Some("ACQUISITION_SOURCE_STALE"));
    }
    store.unlink(child_source).await.unwrap();

    // A backoff earned by the old connection must not block the corrected one.
    let backoff = scryer_application::IndexerSystemBackoff {
        disabled_until: chrono::Utc::now() + chrono::TimeDelta::hours(1),
        escalation_level: 1,
    };
    for patch in [
        r#"apiKey: "new-synthetic-key""#,
        r#"baseUrl: "https://other-indexer.example.invalid""#,
    ] {
        let tested_config = indexers.get_by_id(native_ref).await.unwrap().unwrap();
        store
            .record_test(id, &tested_config, None, &test_result)
            .await
            .unwrap();
        indexers
            .set_system_backoff(native_ref, backoff.clone())
            .await
            .unwrap();
        let edit_connection = format!(
            r#"mutation {{
            updateAcquisitionSource(id: "{id}", input: {{{patch}}}) {{
                lastTest {{ status }}
            }}
        }}"#
        );
        let changed = source_request(&schema, &edit_connection, &system_only).await;
        assert_no_errors(&changed);
        assert!(changed["data"]["updateAcquisitionSource"]["lastTest"].is_null());
        changes.try_recv().expect("connection edit notification");
        let stale = store
            .record_test(id, &tested_config, None, &test_result)
            .await
            .unwrap_err();
        assert_eq!(stale.validation_reason(), Some("ACQUISITION_SOURCE_STALE"));
        assert!(store.source(id).await.unwrap().last_test.is_none());
        assert!(
            !indexers
                .list_system_backoffs()
                .await
                .unwrap()
                .contains_key(native_ref)
        );
    }
    indexers
        .set_system_backoff(native_ref, backoff)
        .await
        .unwrap();
    let edit = format!(
        r#"mutation {{
        updateAcquisitionSource(id: "{id}", input: {{name: "Edited", limits: {{maxInFlight: 2}}}}) {{
            name revision maxInFlight
        }}
    }}"#
    );
    let denied = source_request(&schema, &edit, &catalog_only).await;
    assert_eq!(denied["errors"][0]["extensions"]["code"], "UNAUTHORIZED");
    let before_edit = store.source(id).await.unwrap();
    source_write(
        datastore,
        "UPDATE indexers SET is_enabled = TRUE WHERE id = {}",
        vec![SqlArg::Text(native_ref.into())],
    )
    .await;
    let blocked = source_request(&schema, &edit, &system_only).await;
    assert_eq!(
        blocked["errors"][0]["extensions"]["reason"],
        "ACQUISITION_SOURCE_INDEXER_EDIT_BLOCKED"
    );
    let unchanged = store.source(id).await.unwrap();
    assert_eq!(unchanged.revision, before_edit.revision);
    assert_eq!(unchanged.name.as_deref(), Some("Synthetic"));
    assert_eq!(unchanged.limits.max_in_flight, None);
    assert!(changes.is_empty());
    source_write(
        datastore,
        "UPDATE indexers SET is_enabled = FALSE WHERE id = {}",
        vec![SqlArg::Text(native_ref.into())],
    )
    .await;

    let mut stale_indexer = indexers.get_by_id(native_ref).await.unwrap().unwrap();
    source_write(
        datastore,
        "UPDATE indexers SET updated_at = {} WHERE id = {}",
        vec![
            SqlArg::Timestamp(stale_indexer.updated_at - chrono::TimeDelta::seconds(1)),
            SqlArg::Text(native_ref.into()),
        ],
    )
    .await;
    stale_indexer.name = "Stale name".into();
    let error = store
        .change(
            id,
            SourceChange::Edit {
                limits: Some(SourceLimits {
                    max_in_flight: Some(3),
                    ..Default::default()
                }),
                indexer: Some(Box::new(PreparedIndexerEdit {
                    indexer: stale_indexer,
                    connection_changed: false,
                })),
            },
        )
        .await
        .err()
        .expect("stale native edit must be rejected");
    assert_eq!(error.validation_reason(), Some("ACQUISITION_SOURCE_STALE"));
    let unchanged = store.source(id).await.unwrap();
    assert_eq!(unchanged.revision, before_edit.revision);
    assert_eq!(unchanged.name.as_deref(), Some("Synthetic"));
    assert_eq!(unchanged.limits.max_in_flight, None);

    let edited = source_request(&schema, &edit, &system_only).await;
    assert_no_errors(&edited);
    assert_eq!(edited["data"]["updateAcquisitionSource"]["name"], "Edited");
    assert_eq!(edited["data"]["updateAcquisitionSource"]["maxInFlight"], 2);
    assert!(
        indexers
            .list_system_backoffs()
            .await
            .unwrap()
            .contains_key(native_ref),
        "renaming keeps the provider's backoff"
    );
    changes.try_recv().expect("edited indexer notification");

    let template = indexers.get_by_id(native_ref).await.unwrap().unwrap();
    let mut links = Vec::new();
    for _ in 0..2 {
        let mut native = template.clone();
        native.id = scryer_domain::Id::new().0;
        let native = indexers.create(native).await.unwrap();
        links.push(format!(
            r#"mutation {{
            linkAcquisitionSource(nativeRef: "{}") {{ id position }}
        }}"#,
            native.id
        ));
    }
    let (first, duplicate, second) = tokio::join!(
        source_request(&schema, &links[0], &admin),
        source_request(&schema, &links[0], &admin),
        source_request(&schema, &links[1], &admin),
    );
    let (winner, refused) = if first["errors"].is_null() {
        (first, duplicate)
    } else {
        (duplicate, first)
    };
    assert_no_errors(&winner);
    assert_no_errors(&second);
    assert_eq!(
        refused["errors"][0]["extensions"]["reason"],
        "ACQUISITION_SOURCE_ALREADY_LINKED"
    );
    let before_reorder = store.page(4, 0, SourceTestProjection::Omit).await.unwrap();
    assert_eq!(
        before_reorder
            .iter()
            .map(|row| row.position)
            .collect::<Vec<_>>(),
        [0, 1, 2]
    );
    let reverse = before_reorder
        .iter()
        .rev()
        .map(|row| format!(r#"{{ id: "{}", revision: {} }}"#, row.id, row.revision))
        .collect::<Vec<_>>()
        .join(", ");
    let reorder = format!("mutation {{ reorderAcquisitionSources(order: [{reverse}]) }}");
    let (first, second) = tokio::join!(
        source_request(&schema, &reorder, &admin),
        source_request(&schema, &reorder, &admin),
    );
    let (winner, refused) = if first["errors"].is_null() {
        (first, second)
    } else {
        (second, first)
    };
    assert_eq!(winner["data"]["reorderAcquisitionSources"], true);
    assert_eq!(
        refused["errors"][0]["extensions"]["reason"],
        "ACQUISITION_SOURCE_STALE"
    );
    let reordered = store.page(4, 0, SourceTestProjection::Omit).await.unwrap();
    assert_eq!(
        reordered.iter().map(|row| row.position).collect::<Vec<_>>(),
        [0, 1, 2]
    );
    for (row, prior) in reordered.iter().zip(before_reorder.iter().rev()) {
        assert_eq!(row.id, prior.id);
        assert_eq!(row.revision, prior.revision + 1);
    }
}

#[tokio::test]
async fn sqlite_acquisition_source_writes() {
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        let ctx = TestContext::new().await;
        let datastore = ctx.db.datastore();
        let indexers = Arc::new(IndexerConfigStore::new(
            datastore.clone(),
            ctx.db.encryption_key_state(),
        ));
        acquisition_source_write_contract(&ctx, &datastore, indexers).await;
    })
    .await
    .expect("SQLite source operations must finish");
}

#[tokio::test]
#[ignore = "requires SCRYER_TEST_POSTGRES_URL pointing to an isolated PostgreSQL test database"]
async fn postgres_acquisition_source_writes() {
    use scryer_infrastructure_datastore::{MigrationMode, postgres, ps_migrations};
    use std::time::Duration;

    tokio::time::timeout(Duration::from_secs(240), async {
        let url =
            std::env::var("SCRYER_TEST_POSTGRES_URL").expect("configure PostgreSQL test database");
        let admin = sqlx::PgPool::connect(&url).await.unwrap();
        let namespace = format!("ps_acq_sources_{}", uuid::Uuid::new_v4().simple());
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!("CREATE SCHEMA {namespace}")))
            .execute(&admin)
            .await
            .unwrap();

        let options: sqlx::postgres::PgConnectOptions = url.parse().unwrap();
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(8)
            .connect_with(options.options([("search_path", namespace.as_str())]))
            .await
            .unwrap();
        let test_pool = pool.clone();
        let test = tokio::spawn(async move {
            tokio::time::timeout(Duration::from_secs(180), async {
                postgres::replay_source_catalog_for_fresh_install(&test_pool, None)
                    .await
                    .unwrap();
                ps_migrations::postgres::run_ps_migrations(&test_pool, MigrationMode::Apply)
                    .await
                    .unwrap();
                let ctx = TestContext::new().await;
                // Keep the shared auth and routing fixture. All source and native indexer writes use PostgreSQL.
                let datastore = StoreDatastore::Postgres { pool: test_pool };
                let indexers = Arc::new(IndexerConfigStore::new(
                    datastore.clone(),
                    ctx.db.encryption_key_state(),
                ));
                acquisition_source_write_contract(&ctx, &datastore, indexers).await;
            })
            .await
            .expect("PostgreSQL source operations must finish");
        })
        .await;
        pool.close().await;
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "DROP SCHEMA {namespace} CASCADE"
        )))
        .execute(&admin)
        .await
        .unwrap();
        test.unwrap();
    })
    .await
    .expect("PostgreSQL source fixture must finish");
}

#[tokio::test]
async fn acquisition_source_connection_tests_only_caps_and_redacts_the_result() {
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{method, path, query_param},
    };

    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        let ctx = TestContext::new().await;
        seed_source_routing(&ctx).await;
        seed_typed_settings_definitions(&ctx).await;
        let app = ctx.app.with_test_overrides(|builder| {
            builder.with_indexer_caps_refresher(Arc::new(
                scryer_infrastructure_acquisition::indexers::caps::DirectNabCapsSnapshotRefresher::new(),
            ))
        });
        let schema = scryer_interface::build_schema(app, ctx.auth_runtime.clone());
        let indexers = IndexerConfigStore::new(ctx.db.datastore(), ctx.db.encryption_key_state());
        let actor = ctx.app.find_or_create_default_user().await.unwrap();
        let disabled = source_request(
            &schema,
            "mutation { updateAcquisitionSettings(input: {enabled: false, pollIntervalSeconds: 60, longTailBackfillMaxScopesPerCycle: 500, longTailReconvergeDays: 0}) { enabled } }",
            &actor,
        ).await;
        assert_no_errors(&disabled);
        assert_eq!(disabled["data"]["updateAcquisitionSettings"]["enabled"], false);

        for (case, (kind, status, http, body)) in [
            ("TORZNAB", "REACHABLE", 200, r#"<caps><server title="synthetic-key"/><searching><search available="yes"/><movie-search available="no"/></searching><categories><category id="2000" name="synthetic-key"/><category id="synthetic-key"/></categories></caps>"#),
            ("NEWZNAB", "CREDENTIAL_REJECTED", 200, r#"<error code="100" description="synthetic-key"/>"#),
            ("TORZNAB", "CREDENTIAL_REJECTED", 401, "synthetic-key"),
            ("NEWZNAB", "INVALID_RESPONSE", 200, "<html>synthetic-key</html>"),
            ("TORZNAB", "INVALID_RESPONSE", 302, "synthetic-key"),
            ("TORZNAB", "RATE_LIMITED", 429, "synthetic-key"),
            ("NEWZNAB", "RATE_LIMITED", 200, r#"<error code="500" description="synthetic-key"/>"#),
            ("NEWZNAB", "UNREACHABLE", 503, "synthetic-key"),
        ].into_iter().enumerate() {
            let server = MockServer::start().await;
            let mut response = ResponseTemplate::new(http).set_body_string(body);
            if http == 302 {
                response = response.insert_header("Location", "/api?t=search");
            }
            Mock::given(method("GET"))
                .and(path("/api"))
                .and(query_param("t", "caps"))
                .and(query_param("apikey", "synthetic-key"))
                .respond_with(response)
                .expect(1)
                .mount(&server).await;
            let created = source_request(&schema, &format!(
                r#"mutation {{ createAcquisitionSource(input: {{kind: {kind}, name: "Synthetic {case}", baseUrl: "{}", apiKey: "synthetic-key"}}) {{ id enabled nativeRef }} }}"#,
                server.uri(),
            ), &actor).await;
            assert_no_errors(&created);
            let source = &created["data"]["createAcquisitionSource"];
            assert_eq!(source["enabled"], false);
            let id = source["id"].as_str().unwrap();
            let native_ref = source["nativeRef"].as_str().unwrap();
            if status == "REACHABLE" {
                indexers.update(IndexerConfigUpdate {
                    id: native_ref.to_owned(),
                    max_queries_per_minute: Some(Some(1)),
                    ..Default::default()
                }).await.unwrap();
            }
            let before = indexers.get_by_id(native_ref).await.unwrap().unwrap();
            let fields = "status durationMs testedAt categoryIds searchTypes";
            let body = source_request(&schema, &format!(
                r#"mutation {{ testAcquisitionSource(id: "{id}") {{ {fields} }} }}"#
            ), &actor).await;
            assert_no_errors(&body);
            assert!(!body.to_string().contains("synthetic-key"));
            let result = &body["data"]["testAcquisitionSource"];
            assert_eq!(result["status"], status);
            assert!(result["testedAt"].is_string());
            assert!(result["durationMs"].as_i64().is_some_and(|ms| ms >= 0));
            let after = indexers.get_by_id(native_ref).await.unwrap().unwrap();
            assert_eq!(after.updated_at, before.updated_at);
            assert_eq!(after.config_json, before.config_json);
            assert_eq!(after.caps_snapshot_json, before.caps_snapshot_json);
            assert!(!after.is_enabled);
            if status == "REACHABLE" {
                assert_eq!(result["categoryIds"], serde_json::json!([2000]));
                assert_eq!(result["searchTypes"], serde_json::json!(["GENERAL"]));
            }
            let requests = server.received_requests().await.unwrap();
            assert_eq!(requests.len(), 1);
            assert_eq!(requests[0].url.query_pairs().count(), 2);

            let listed = source_request(&schema, &format!(
                "{{ acquisitionSources {{ nodes {{ id lastTest {{ {fields} }} }} }} }}"
            ), &actor).await;
            assert_no_errors(&listed);
            let listed = listed["data"]["acquisitionSources"]["nodes"].as_array().unwrap();
            assert_eq!(listed.iter().find(|row| row["id"] == id).unwrap()["lastTest"], *result);

            if status == "REACHABLE" {
                let limited = source_request(&schema, &format!(
                    r#"mutation {{ testAcquisitionSource(id: "{id}") {{ status }} }}"#
                ), &actor).await;
                assert_no_errors(&limited);
                assert_eq!(limited["data"]["testAcquisitionSource"]["status"], "RATE_LIMITED");
                assert_eq!(server.received_requests().await.unwrap().len(), 1);
            }
            indexers.delete(native_ref).await.unwrap();
            let missing = source_request(&schema, &format!(
                r#"mutation {{ testAcquisitionSource(id: "{id}") {{ status }} }}"#
            ), &actor).await;
            assert_eq!(missing["errors"][0]["extensions"]["reason"], "ACQUISITION_SOURCE_INDEXER_MISSING");
            assert!(!missing.to_string().contains("synthetic-key"));
        }
    }).await.expect("source connection cases completed");
}

#[derive(Default)]
struct SourceTestScheduler(Mutex<Vec<scryer_application::SchedulerFeedbackOutcome>>);

#[async_trait::async_trait]
impl scryer_application::UpstreamScheduler for SourceTestScheduler {
    async fn admit_batch(
        &self,
        request: scryer_application::SchedulerBatchRequest,
    ) -> AppResult<scryer_application::SchedulerBatchDecision> {
        scryer_application::NullUpstreamScheduler
            .admit_batch(request)
            .await
    }

    async fn record_feedback(
        &self,
        feedback: scryer_application::SchedulerFeedback,
    ) -> AppResult<()> {
        self.0.lock().unwrap().push(feedback.outcome);
        Ok(())
    }

    async fn snapshot(
        &self,
        filter: scryer_application::SchedulerSnapshotFilter,
    ) -> AppResult<scryer_application::SchedulerSnapshot> {
        scryer_application::NullUpstreamScheduler
            .snapshot(filter)
            .await
    }
}

#[tokio::test]
async fn explicit_prowlarr_source_test_honors_backoff_and_reports_only_sent_failures() {
    use scryer_application::{IndexerSystemBackoff, SchedulerFeedbackOutcome};
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{method, path, query_param},
    };

    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        let ctx = TestContext::new().await;
        seed_source_routing(&ctx).await;
        let indexers = IndexerConfigStore::new(ctx.db.datastore(), ctx.db.encryption_key_state());
        let scheduler = Arc::new(SourceTestScheduler::default());
        let app = ctx.app.with_test_overrides(|builder| {
            builder.with_indexer_caps_refresher(Arc::new(
                scryer_infrastructure_acquisition::indexers::caps::DirectNabCapsSnapshotRefresher::new()
                    .with_upstream_scheduler(scheduler.clone()),
            ))
        });
        let schema = scryer_interface::build_schema(app, ctx.auth_runtime.clone());
        let actor = ctx.app.find_or_create_default_user().await.unwrap();
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/7/api"))
            .and(query_param("t", "caps"))
            .and(query_param("apikey", "parent-key"))
            .respond_with(ResponseTemplate::new(200).set_body_string("<caps/>"))
            .expect(1)
            .mount(&server)
            .await;
        let created = source_request(&schema, &format!(
            r#"mutation {{ createAcquisitionSource(input: {{kind: NEWZNAB, name: "Child", baseUrl: "{}"}}) {{ id nativeRef }} }}"#,
            server.uri(),
        ), &actor).await;
        assert_no_errors(&created);
        let source = &created["data"]["createAcquisitionSource"];
        let child_id = source["nativeRef"].as_str().unwrap();
        let source_id = source["id"].as_str().unwrap();
        let mut parent = indexers.get_by_id(child_id).await.unwrap().unwrap();
        parent.id = "explicit-test-parent".into();
        parent.provider_type = "prowlarr".into();
        parent.config_json = Some(serde_json::json!({
            "base_url": server.uri(),
            "api_key": "parent-key",
        }).to_string());
        indexers.create(parent.clone()).await.unwrap();
        indexers.update(IndexerConfigUpdate {
            id: child_id.into(),
            managed_parent_config_id: Some(Some(parent.id.clone())),
            managed_child_key: Some(Some("7".into())),
            max_queries_per_minute: Some(Some(1)),
            ..Default::default()
        }).await.unwrap();

        let test = format!(r#"mutation {{ testAcquisitionSource(id: "{source_id}") {{ status }} }}"#);
        let until = chrono::Utc::now() + chrono::TimeDelta::hours(1);
        for id in [child_id, parent.id.as_str()] {
            indexers.set_system_backoff(id, IndexerSystemBackoff {
                disabled_until: until,
                escalation_level: 1,
            }).await.unwrap();
            let blocked = source_request(&schema, &test, &actor).await;
            assert_no_errors(&blocked);
            assert_eq!(blocked["data"]["testAcquisitionSource"]["status"], "RATE_LIMITED");
            assert!(server.received_requests().await.unwrap().is_empty());
            indexers.clear_system_backoff(id).await.unwrap();
        }
        assert!(scheduler.0.lock().unwrap().is_empty());

        source_write(&ctx.db.datastore(), "UPDATE indexers SET disabled_until = {} WHERE id = {}",
            vec![SqlArg::Timestamp(until), SqlArg::Text(parent.id.clone())]).await;
        let blocked = source_request(&schema, &test, &actor).await;
        assert_no_errors(&blocked);
        assert_eq!(blocked["data"]["testAcquisitionSource"]["status"], "RATE_LIMITED");
        assert!(server.received_requests().await.unwrap().is_empty());

        indexers.record_last_error(&parent.id, Some("synthetic".into()),
            Some("ACQUISITION_PROWLARR_AUTH_FAILED".into())).await.unwrap();
        let sent = source_request(&schema, &test, &actor).await;
        assert_no_errors(&sent);
        assert_eq!(sent["data"]["testAcquisitionSource"]["status"], "REACHABLE");
        let paced = source_request(&schema, &test, &actor).await;
        assert_no_errors(&paced);
        assert_eq!(paced["data"]["testAcquisitionSource"]["status"], "RATE_LIMITED");
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
        assert_eq!(*scheduler.0.lock().unwrap(), [
            SchedulerFeedbackOutcome::Success,
            SchedulerFeedbackOutcome::Cancelled,
        ]);

        source_write(&ctx.db.datastore(), "UPDATE indexers SET config_json = {} WHERE id = {}",
            vec![SqlArg::Text("enc:v1:invalid-fixture".into()), SqlArg::Text(parent.id)]).await;
        let storage_error = source_request(&schema, &test, &actor).await;
        assert_eq!(storage_error["errors"][0]["extensions"]["code"], "INTERNAL_ERROR");
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
    }).await.expect("explicit managed probe cases completed");
}

#[derive(Default)]
struct HeldSourceCaps {
    requested: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

#[async_trait::async_trait]
impl scryer_application::IndexerCapsSnapshotRefresher for HeldSourceCaps {
    async fn fetch_for_config(
        &self,
        _: &IndexerConfig,
        _: Option<&scryer_domain::ProxyConfig>,
    ) -> AppResult<Option<scryer_domain::IndexerCapsSnapshot>> {
        panic!("only the explicit source probe may run")
    }

    async fn test_saved_connection(
        &self,
        _: &IndexerConfig,
        _: Option<&IndexerConfig>,
        _: Option<&scryer_domain::ProxyConfig>,
        _: Option<&scryer_application::IndexerAccountingContext>,
    ) -> Result<
        scryer_domain::IndexerCapsSnapshot,
        scryer_application::acquisition_sources::SourceTestStatus,
    > {
        self.requested.notify_one();
        self.release.notified().await;
        Ok(scryer_domain::IndexerCapsSnapshot::default())
    }
}

#[tokio::test]
async fn acquisition_source_connection_rejects_overlap_and_times_out_without_holding_the_source() {
    use std::time::Duration;

    tokio::time::timeout(Duration::from_secs(60), async {
        let ctx = TestContext::new().await;
        seed_source_routing(&ctx).await;
        let held = Arc::new(HeldSourceCaps::default());
        let app = ctx
            .app
            .with_test_overrides(|builder| builder.with_indexer_caps_refresher(held.clone()));
        let schema = scryer_interface::build_schema(app, ctx.auth_runtime.clone());
        let actor = ctx.app.find_or_create_default_user().await.unwrap();
        let created = source_request(
            &schema,
            r#"mutation {
            createAcquisitionSource(input: {kind: NEWZNAB, name: "Held probe",
                baseUrl: "https://indexer.example.invalid", apiKey: "synthetic-key"}) { id }
        }"#,
            &actor,
        )
        .await;
        assert_no_errors(&created);
        let id = created["data"]["createAcquisitionSource"]["id"]
            .as_str()
            .unwrap();
        let run =
            format!(r#"mutation {{ testAcquisitionSource(id: "{id}") {{ status durationMs }} }}"#);
        let launch = || {
            let (schema, run, actor) = (schema.clone(), run.clone(), actor.clone());
            tokio::spawn(async move { source_request(&schema, &run, &actor).await })
        };

        let first = launch();
        held.requested.notified().await;
        let overlap = source_request(&schema, &run, &actor).await;
        assert_eq!(
            overlap["errors"][0]["extensions"]["reason"],
            "ACQUISITION_SOURCE_TEST_IN_PROGRESS"
        );
        assert!(!overlap.to_string().contains("synthetic-key"));

        // The fake confirmed the native probe is pending. Advance the
        // request budget directly, then let the database finish on real time.
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(10)).await;
        tokio::time::resume();
        let timed_out = first.await.unwrap();
        assert_no_errors(&timed_out);
        let timed_out = &timed_out["data"]["testAcquisitionSource"];
        assert_eq!(timed_out["status"], "UNREACHABLE");
        assert!(timed_out["durationMs"].as_i64().unwrap() >= 10_000);

        let next = launch();
        held.requested.notified().await;
        let edited = source_request(&schema, &format!(
            r#"mutation {{ updateAcquisitionSource(id: "{id}", input: {{apiKey: "replacement"}}) {{
                lastTest {{ status }}
            }} }}"#
        ), &actor).await;
        assert_no_errors(&edited);
        assert!(edited["data"]["updateAcquisitionSource"]["lastTest"].is_null());
        held.release.notify_one();
        let stale = next.await.unwrap();
        assert_eq!(
            stale["errors"][0]["extensions"]["reason"],
            "ACQUISITION_SOURCE_STALE"
        );
        assert!(!stale.to_string().contains("replacement"));
    })
    .await
    .expect("source connection concurrency and deadline");
}
