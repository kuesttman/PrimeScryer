use async_graphql::{Request, Variables};
use scryer_application::UserRepository;
use scryer_application::testing::AppUseCaseTestExt;
use scryer_domain::AppPermission::{ManageCatalogSettings, ManageSystemSettings};
use scryer_domain::{AppPermissionMask, User};
use scryer_interface::context::{InteractiveSession, MfaVerification};
use serde_json::json;

#[tokio::test]
async fn telegram_checks_each_permission_and_never_echoes_credentials() {
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        let ctx = crate::common::TestContext::new().await;
        let service = scryer_infrastructure_library::telegram::service(
            ctx.db.datastore(), ctx.db.encryption_key_state(),
        );
        let app = ctx.app.with_test_overrides(|builder| builder.with_telegram(service));
        let schema = scryer_interface::build_schema(app, ctx.auth_runtime.clone());
        let mut actor = User::new_admin("telegram-operator");
        actor.authorization.app = AppPermissionMask::ALL;
        actor.authorization.loaded = true;
        ctx.users.create(actor.clone()).await.unwrap();
        let hash = "ab".repeat(16);
        let request = |query: &str, mask, id: i32| {
            let mut user = actor.clone();
            user.authorization.app = mask;
            Request::new(query)
                .variables(Variables::from_json(json!({"hash": hash, "id": id})))
                .data(user)
                .data(InteractiveSession)
                .data(MfaVerification {
                    step_up_verified_until: Some(i64::MAX),
                    ..Default::default()
                })
        };
        let save = "mutation($id: Int!, $hash: String!) {
            setTelegramCredentials(apiId: $id, apiHash: $hash) }";
        let state = "{ telegramConnection { configured connected revocationPending publicName lastError } }";
        for op in [save, state, "{ telegramLogin { qrUrl } }", "{ telegramChannels { id } }",
            "mutation { startTelegramDiscovery }"] {
            let result = schema.execute(request(op, AppPermissionMask::NONE, 42)).await;
            let body = serde_json::to_value(result).unwrap();
            assert_eq!(body["errors"][0]["extensions"]["reason"], "AUTHORIZATION_ACTION_PERMISSION_DENIED");
            assert!(!body.to_string().contains(&hash));
        }
        // Exercise both sides without configuring a live login. Only the
        // permission under test is granted and the credential input is invalid.
        let counts = "{ telegramChannelCounts { total suggested maybe none enabled absent archived } }";
        for (query, required) in [
            (save, ManageSystemSettings),
            ("mutation { startTelegramLogin }", ManageSystemSettings),
            ("mutation { submitTelegramCode(code: \"x\") }", ManageSystemSettings),
            ("mutation { submitTelegramPassword(password: \"x\") }", ManageSystemSettings),
            ("mutation { cancelTelegramLogin }", ManageSystemSettings),
            ("mutation { logoutTelegram }", ManageSystemSettings),
            ("{ telegramLogin { phase } }", ManageSystemSettings),
            ("mutation { leaveTelegramChannels(channels: [{ id: 1, name: \"x\" }], confirmed: true) }", ManageSystemSettings),
            ("mutation { cancelTelegramDepartures }", ManageSystemSettings),
            ("{ telegramDepartures { running startedAt channels { id name status code waitSeconds } } }", ManageSystemSettings),
            (state, ManageCatalogSettings),
            ("{ telegramChannels(archived: true) { id archived missing history { reading filesRead stopReason } } }", ManageCatalogSettings),
            (r#"{ telegramFiles(situation: "MISSING", kind: "MOVIE", search: "Orbit") { channelId channelName totalSize kind situation matchedTitle matchedTitleId episodeIds reason } }"#, ManageCatalogSettings),
            ("{ telegramFileCounts { missing owned better ambiguous unknown } }", ManageCatalogSettings),
            (counts, ManageCatalogSettings),
            ("{ telegramFiles(channelId: 1) { messageId title status } }", ManageCatalogSettings),
            ("{ telegramFileCounts(channelId: 1) { complete incomplete deleted } }", ManageCatalogSettings),
            ("{ telegramHistory(channelId: 1) { filesRead oldBefore stopReason } }", ManageCatalogSettings),
            ("mutation { startTelegramHistory(channelId: 1) }", ManageCatalogSettings),
            ("{ telegramDiscovery { running } }", ManageCatalogSettings),
            ("mutation { startTelegramDiscovery }", ManageCatalogSettings),
            ("mutation { cancelTelegramDiscovery }", ManageCatalogSettings),
            ("mutation { setTelegramChannelEnabled(id: 1, enabled: true) }", ManageCatalogSettings),
            ("mutation { enableSuggestedTelegramChannels(ids: [1]) }", ManageCatalogSettings),
            ("mutation { setTelegramChannelLibrary(id: 1) }", ManageCatalogSettings),
        ] {
            for granted in [ManageSystemSettings, ManageCatalogSettings] {
                let mask = AppPermissionMask::from_permission(granted);
                let response = schema.execute(request(query, mask, -1)).await;
                let body = serde_json::to_value(response).unwrap();
                let reason = &body["errors"][0]["extensions"]["reason"];
                if granted != required {
                    assert_eq!(reason, "AUTHORIZATION_ACTION_PERMISSION_DENIED", "{query}");
                } else {
                    assert!(body.get("errors").is_none()
                        || reason.as_str().is_some_and(|s| s.starts_with("TELEGRAM_")), "{query}");
                    if query == counts {
                        assert_eq!(body["data"]["telegramChannelCounts"], json!({
                            "total": 0, "suggested": 0, "maybe": 0, "none": 0, "enabled": 0, "absent": 0, "archived": 0
                        }));
                    }
                }
                assert!(!body.to_string().contains(&hash));
            }
        }
        for (query, id) in [(save, -1), (save, 42), (state, 42)] {
            let response = schema.execute(request(query, AppPermissionMask::ALL, id)).await;
            assert_eq!(response.errors.is_empty(), id > 0);
            let body = serde_json::to_value(response).unwrap();
            assert!(!body.to_string().contains(&hash));
            if query == state {
                assert_eq!(body["data"]["telegramConnection"]["configured"], true);
            }
        }

        for (channels, confirmed, reason) in [
            ("[{ id: 1, name: \"x\" }]", false, "TELEGRAM_LEAVE_UNCONFIRMED"),
            ("[]", true, "TELEGRAM_INVALID_REQUEST"),
            ("[{ id: 1, name: \"x\" }, { id: 1, name: \"x\" }]", true, "TELEGRAM_INVALID_REQUEST"),
            ("[{ id: \"x\", name: \"x\" }]", true, "TELEGRAM_INVALID_REQUEST"),
            ("[{ id: 1, name: \"x\" }]", true, "TELEGRAM_INVALID_STATE"),
        ] {
            let query = format!(
                "mutation {{ leaveTelegramChannels(channels: {channels}, confirmed: {confirmed}) }}"
            );
            let response = schema.execute(request(&query, AppPermissionMask::ALL, 42)).await;
            let body = serde_json::to_value(response).unwrap();
            assert_eq!(body["errors"][0]["extensions"]["reason"], reason, "{query}");
        }

        // An unreadable sealed value must be opaque even when opening it fails.
        sqlx::query("UPDATE ps_telegram_account SET state = 'CONNECTED', account_id = 17, session_encrypted = ? WHERE id = 1")
            .bind("synthetic-unreadable-session")
            .execute(ctx.db.pool())
            .await
            .unwrap();
        for query in [state, "mutation { startTelegramDiscovery }"] {
            let response = schema.execute(request(query, AppPermissionMask::ALL, 42)).await;
            let body = serde_json::to_value(response).unwrap();
            if query == state {
                assert_eq!(body["data"]["telegramConnection"]["connected"], true);
            } else {
                assert_eq!(body["errors"][0]["extensions"]["reason"], "TELEGRAM_SECRET_UNREADABLE");
            }
            assert!(!body.to_string().contains("synthetic-unreadable-session"));
            assert!(!body.to_string().contains(&hash));
        }
        let logout = "mutation { logoutTelegram }";
        let response = schema.execute(request(logout, AppPermissionMask::ALL, 42)).await;
        let body = serde_json::to_value(response).unwrap();
        assert_eq!(body["errors"][0]["extensions"]["reason"], "TELEGRAM_LOGOUT_UNCONFIRMED");
        let response = schema.execute(request(state, AppPermissionMask::ALL, 42)).await;
        let body = serde_json::to_value(response).unwrap();
        assert_eq!(body["data"]["telegramConnection"]["revocationPending"], true);
        let forget = "mutation { logoutTelegram(forget: true) }";
        let response = schema.execute(request(forget, AppPermissionMask::ALL, 42)).await;
        assert!(response.errors.is_empty());

        super::seed_typed_settings_definitions(&ctx).await;
        ctx.settings_store.upsert_setting_value(
            "system", "auth.mfa.require_config_step_up", None, "true", "test", None,
        ).await.unwrap();
        ctx.auth_runtime.apply_saved_security_settings(true, true);
        for op in ["mutation { startTelegramDiscovery }", "mutation { cancelTelegramDiscovery }",
            "mutation { leaveTelegramChannels(channels: [{ id: 1, name: \"x\" }], confirmed: true) }"] {
            let req = Request::new(op).data(actor.clone()).data(InteractiveSession);
            let body = serde_json::to_value(schema.execute(req).await).unwrap();
            assert_eq!(body["errors"][0]["extensions"]["code"], "TOTP_ENROLLMENT_REQUIRED");
        }
    })
    .await
    .unwrap();
}
