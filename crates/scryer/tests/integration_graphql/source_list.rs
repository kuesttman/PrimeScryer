use super::*;
use chrono::{SecondsFormat, TimeDelta, Utc};
use scryer_domain::AppPermission;

const LIST: &str = "{ unifiedAcquisitionSources {
    nodes { id kind name account enabled state validUntil daysLeft serverId } truncated
} }";

async fn list(ctx: &TestContext, actor: &User) -> Vec<Value> {
    let listed = schema_exec(ctx, LIST, Some(actor.clone())).await;
    assert_no_errors(&listed);
    let page = &listed["data"]["unifiedAcquisitionSources"];
    assert_eq!(page["truncated"], false);
    page["nodes"].as_array().unwrap().clone()
}

fn ids(nodes: &[Value]) -> Vec<&str> {
    nodes
        .iter()
        .map(|node| node["id"].as_str().unwrap())
        .collect()
}

fn find<'a>(nodes: &'a [Value], id: &str) -> &'a Value {
    nodes
        .iter()
        .find(|node| node["id"] == id)
        .unwrap_or_else(|| panic!("{id} is not listed"))
}

fn actor_with(admin: &User, permissions: &[AppPermission]) -> User {
    let mut actor = admin.clone();
    actor.authorization.loaded = true;
    actor.authorization.app = AppPermissionMask::from_permissions(permissions.iter().copied());
    actor
}

/// Two indexers, one linked and with a priority of its own, a download client,
/// a playlist with three accounts and a Telegram account.
async fn seed(ctx: &TestContext) {
    // The half day keeps the rounded count of days still while the test runs.
    let at = |hours: i64| {
        (Utc::now() + TimeDelta::hours(hours)).to_rfc3339_opts(SecondsFormat::Millis, true)
    };
    let (past, soon, later) = (at(-1), at(36), at(24 * 40));
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "INSERT INTO indexers (id, name, provider_type, base_url, is_enabled, created_at, updated_at)
         VALUES ('ix-a', 'Indexer A', 'torznab', 'https://a.example.invalid', 1, '{past}', '{past}'),
                ('ix-b', 'Indexer B', 'newznab', 'https://b.example.invalid', 1, '{past}', '{past}');
         INSERT INTO ps_acquisition_sources (id, kind, native_ref, position)
         VALUES ('linked', 'newznab', 'ix-b', 7);
         INSERT INTO download_clients (id, name, client_type, config_json, status, client_priority, created_at, updated_at)
         VALUES ('dc-a', 'Client A', 'synthetic', '{{\"host\":\"client.example.invalid\"}}', 'healthy', 9, '{past}', '{past}');
         INSERT INTO ps_catalog_sources (id, name, adapter, origin, enabled, created_at, updated_at)
         VALUES ('pl', 'Playlist A', 'm3u', 'url', 1, '{past}', '{past}');
         INSERT INTO ps_catalog_source_accounts
             (id, source_id, label, url_encrypted, expires_at, expires_origin, position, enabled, created_at, updated_at)
         VALUES ('ended', 'pl', 'Account 1', 'sealed-address', '{past}', 'manual', 0, 1, '{past}', '{past}'),
                ('ending', 'pl', 'Account 2', 'sealed-address', '{soon}', 'manual', 1, 1, '{past}', '{past}'),
                ('valid', 'pl', 'Account 3', 'sealed-address', '{later}', 'manual', 2, 1, '{past}', '{past}');
         INSERT INTO ps_telegram_account (id, revision, api_encrypted, session_encrypted, account_id, public_name, state, updated_at)
         VALUES (1, 1, 'sealed-key', 'sealed-key', 7, 'Synthetic Person', 'CONNECTED', '{past}');"
    )))
    .execute(ctx.db.pool())
    .await
    .unwrap();
}

/// Everything that decides where a search or a download goes.
async fn native_settings(ctx: &TestContext) -> Vec<String> {
    let mut rows = Vec::new();
    for sql in [
        "SELECT id || ':' || updated_at || ':' || is_enabled || ':' || enable_auto_search FROM indexers ORDER BY id",
        "SELECT id || ':' || updated_at || ':' || client_priority FROM download_clients ORDER BY id",
        "SELECT id || ':' || position || ':' || revision FROM ps_acquisition_sources ORDER BY id",
        "SELECT id || ':' || updated_at || ':' || position FROM ps_catalog_source_accounts ORDER BY id",
        "SELECT id || ':' || COALESCE(value_json, '') FROM settings_values ORDER BY id",
    ] {
        rows.extend(
            sqlx::query_scalar::<_, String>(sql)
                .fetch_all(ctx.db.pool())
                .await
                .unwrap(),
        );
    }
    rows
}

#[tokio::test]
async fn mixed_order_persists_and_no_search_or_download_follows_it() {
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        let ctx = TestContext::new().await;
        seed(&ctx).await;
        let admin = ctx.app.find_or_create_default_user().await.unwrap();

        let before = list(&ctx, &admin).await;
        for (id, state, days) in [
            ("PLAYLIST:ended", "EXPIRED", Some(0)),
            ("PLAYLIST:ending", "EXPIRING", Some(2)),
            ("PLAYLIST:valid", "READY", Some(40)),
            ("TELEGRAM:1", "NO_PROGRAM", None),
            ("INDEXER:ix-a", "READY", None),
            ("DOWNLOAD_CLIENT:dc-a", "READY", None),
        ] {
            let node = find(&before, id);
            assert_eq!(node["state"], state, "{id}");
            assert_eq!(node["daysLeft"].as_i64(), days, "{id}");
        }
        let account = find(&before, "PLAYLIST:ending");
        assert_eq!(account["name"], "Playlist A");
        assert_eq!(account["account"], "Account 2");
        for hidden in ["example.invalid", "sealed", "Synthetic Person"] {
            assert!(!Value::from(before.clone()).to_string().contains(hidden));
        }
        // The linked indexer starts in the order of its own screen.
        let order = ids(&before);
        let place = |id: &str| order.iter().position(|entry| *entry == id).unwrap();
        assert!(place("INDEXER:ix-b") < place("INDEXER:ix-a"));

        let linked = "{ acquisitionSources { nodes { id nativeRef position revision } } }";
        let linked_before = schema_exec(&ctx, linked, Some(admin.clone())).await;
        assert_no_errors(&linked_before);
        let native = native_settings(&ctx).await;
        let mut wake = std::pin::pin!(ctx.app.acquisition_wake_for_test().notified());
        assert!(!wake.as_mut().enable());
        let indexers_changed = ctx.app.subscribe_indexers_changed(&admin).await.unwrap();
        let mut guards = String::new();
        for (table, event) in [
            ("indexers", "UPDATE"),
            ("download_clients", "UPDATE"),
            ("ps_acquisition_sources", "UPDATE"),
            ("ps_catalog_source_accounts", "UPDATE"),
            ("wanted_items", "INSERT"),
            ("download_submissions", "INSERT"),
        ] {
            guards.push_str(&format!(
                "CREATE TRIGGER source_list_guard_{table} BEFORE {event} ON {table}
                 BEGIN SELECT RAISE(ABORT, 'the order of the list is informational'); END;"
            ));
        }
        sqlx::raw_sql(sqlx::AssertSqlSafe(guards)).execute(ctx.db.pool()).await.unwrap();

        for (source, target) in [
            ("DOWNLOAD_CLIENT:dc-a", "PLAYLIST:ended"),
            ("INDEXER:ix-a", "PLAYLIST:ended"),
            ("PLAYLIST:valid", "DOWNLOAD_CLIENT:dc-a"),
        ] {
            let moved = schema_exec(
                &ctx,
                &format!(
                    r#"mutation {{ moveUnifiedAcquisitionSource(id: "{source}", targetId: "{target}") }}"#
                ),
                Some(admin.clone()),
            )
            .await;
            assert_no_errors(&moved);
        }
        let after = list(&ctx, &admin).await;
        assert_eq!(
            ids(&after)[..5],
            [
                "PLAYLIST:valid",
                "DOWNLOAD_CLIENT:dc-a",
                "INDEXER:ix-a",
                "PLAYLIST:ended",
                "PLAYLIST:ending",
            ]
        );
        assert_eq!(after.len(), before.len());

        assert_eq!(native_settings(&ctx).await, native);
        assert_eq!(
            schema_exec(&ctx, linked, Some(admin.clone())).await,
            linked_before
        );
        assert!(!wake.as_mut().enable());
        assert!(indexers_changed.is_empty());

        let unknown = schema_exec(
            &ctx,
            r#"mutation { moveUnifiedAcquisitionSource(id: "INDEXER:gone", targetId: "INDEXER:ix-a") }"#,
            Some(admin.clone()),
        )
        .await;
        assert_eq!(
            unknown["errors"][0]["extensions"]["reason"],
            "SOURCE_LIST_NOT_FOUND"
        );
    })
    .await
    .expect("the list must answer");
}

#[tokio::test]
async fn the_list_follows_the_permissions_that_exist() {
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        let ctx = TestContext::new().await;
        seed(&ctx).await;
        let admin = ctx.app.find_or_create_default_user().await.unwrap();
        let system_only = actor_with(&admin, &[AppPermission::ManageSystemSettings]);
        let catalog_only = actor_with(&admin, &[AppPermission::ManageCatalogSettings]);

        // The screens of these kinds ask for catalog settings.
        let full = list(&ctx, &admin).await;
        let partial = list(&ctx, &system_only).await;
        let visible: Vec<_> = ids(&full)
            .into_iter()
            .filter(|id| !id.starts_with("PLAYLIST:") && !id.starts_with("TELEGRAM:"))
            .collect();
        assert_eq!(ids(&partial), visible);
        assert!(visible.len() < full.len());

        // A move from the partial list keeps the places of what it leaves out.
        let moved = schema_exec(
            &ctx,
            r#"mutation { moveUnifiedAcquisitionSource(id: "DOWNLOAD_CLIENT:dc-a", targetId: "INDEXER:ix-b") }"#,
            Some(system_only),
        )
        .await;
        assert_no_errors(&moved);
        let after = list(&ctx, &admin).await;
        assert_eq!(after.len(), full.len());
        assert_eq!(after[0], full[0]);

        for request in [
            LIST,
            r#"mutation { moveUnifiedAcquisitionSource(id: "INDEXER:ix-a", targetId: "INDEXER:ix-b") }"#,
            r#"mutation { createAcquisitionSourceProgram(input: {name: "Program", enabled: true}) }"#,
            r#"mutation { updateAcquisitionSourceProgram(id: "PROGRAM:x", input: {name: "Program", enabled: true}) }"#,
            r#"mutation { deleteAcquisitionSourceProgram(id: "PROGRAM:x") }"#,
        ] {
            let denied = schema_exec(&ctx, request, Some(catalog_only.clone())).await;
            assert_eq!(
                denied["errors"][0]["extensions"]["code"], "UNAUTHORIZED",
                "{request}"
            );
        }
    })
    .await
    .expect("the list must answer");
}

#[tokio::test]
async fn an_external_program_is_ready_while_its_server_reports() {
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        let ctx = TestContext::new().await;
        let admin = ctx.app.find_or_create_default_user().await.unwrap();
        let created = schema_exec(
            &ctx,
            r#"mutation { createAcquisitionSourceProgram(
                input: {name: " Program A ", enabled: true, serverId: "server-a"}) }"#,
            Some(admin.clone()),
        )
        .await;
        assert_no_errors(&created);
        let id = created["data"]["createAcquisitionSourceProgram"]
            .as_str()
            .unwrap();
        let silent = list(&ctx, &admin).await;
        assert_eq!(find(&silent, id)["name"], "Program A");
        assert_eq!(find(&silent, id)["state"], "NO_PROGRAM");

        let reported = schema_exec(
            &ctx,
            r#"mutation { reportExternalServer(input: {id: "server-a", name: "Server A",
                diskFreeBytes: 1, diskTotalBytes: 2, cpuPercent: 1, memoryPercent: 1, bandwidthMbps: 0}) }"#,
            Some(admin.clone()),
        )
        .await;
        assert_no_errors(&reported);
        assert_eq!(find(&list(&ctx, &admin).await, id)["state"], "READY");

        // An ended validity outweighs the signal.
        let edited = schema_exec(
            &ctx,
            &format!(
                r#"mutation {{ updateAcquisitionSourceProgram(id: "{id}", input: {{name: "Program B",
                    enabled: false, serverId: "server-a", validUntil: "2020-01-01T00:00:00Z"}}) }}"#
            ),
            Some(admin.clone()),
        )
        .await;
        assert_no_errors(&edited);
        let listed = list(&ctx, &admin).await;
        assert_eq!(find(&listed, id)["state"], "EXPIRED");
        assert_eq!(find(&listed, id)["daysLeft"], 0);
        assert_eq!(find(&listed, id)["enabled"], false);

        let invalid = schema_exec(
            &ctx,
            r#"mutation { createAcquisitionSourceProgram(
                input: {name: "https://program.example.invalid", enabled: true}) }"#,
            Some(admin.clone()),
        )
        .await;
        assert_eq!(
            invalid["errors"][0]["extensions"]["reason"],
            "SOURCE_LIST_PROGRAM_INVALID"
        );
        assert!(!invalid.to_string().contains("program.example.invalid"));

        let delete = format!(r#"mutation {{ deleteAcquisitionSourceProgram(id: "{id}") }}"#);
        assert_no_errors(&schema_exec(&ctx, &delete, Some(admin.clone())).await);
        assert!(!ids(&list(&ctx, &admin).await).contains(&id));
        let gone = schema_exec(&ctx, &delete, Some(admin)).await;
        assert_eq!(
            gone["errors"][0]["extensions"]["reason"],
            "SOURCE_LIST_NOT_FOUND"
        );
    })
    .await
    .expect("the list must answer");
}
