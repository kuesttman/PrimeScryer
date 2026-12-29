use super::*;
use scryer_application::{
    IndexerClient, IndexerConfigRepository, IndexerManagementClient, IndexerPluginProvider,
};
use scryer_domain::{ConfigFieldDef, IndexerConfig};
use scryer_infrastructure_acquisition::indexers::config_store::IndexerConfigStore;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

struct IndexerSpy {
    provider: Arc<dyn IndexerPluginProvider>,
    clients: AtomicUsize,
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
        self.provider.validate_config_for_provider(provider, config)
    }
}

#[tokio::test]
async fn acquisition_sources_are_inert_and_keep_native_indexers() {
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        let spy = Arc::new(IndexerSpy {
            provider: Arc::new(scryer_plugins::build_indexer_plugin_provider(&[], &[])),
            clients: AtomicUsize::new(0),
        });
        let ctx = TestContext::new_with_indexer_provider(spy.clone()).await;
        let admin = ctx.app.find_or_create_default_user().await.unwrap();
        assert!(ctx.app.get_acquisition_settings(&admin).await.unwrap().enabled);
        let mut wake = std::pin::pin!(ctx.app.acquisition_wake_for_test().notified());
        assert!(!wake.as_mut().enable());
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
        let created = schema_exec(&ctx, create, Some(admin.clone())).await;
        assert_no_errors(&created);
        assert!(!created.to_string().contains("synthetic-secret"));
        let source = &created["data"]["createAcquisitionSource"];
        let id = source["id"].as_str().unwrap();
        let native = source["nativeRef"].as_str().unwrap();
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

        let edit = format!(r#"mutation {{
            updateAcquisitionSource(id: "{id}", input: {{name: "Renamed",
                baseUrl: "https://updated.example.invalid", apiKey: "rotated-secret",
                limits: {{requestLimit: 3, windowSeconds: 60, maxInFlight: 1}}}}) {{ name requestLimit testedAt testReason }}
        }}"#);
        let edited = schema_exec(&ctx, &edit, Some(admin.clone())).await;
        assert_no_errors(&edited);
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
        let page = restarted.acquisition_sources().unwrap().page(2, 0).await.unwrap();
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
