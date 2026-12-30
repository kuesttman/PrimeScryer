use async_graphql::{Request, Variables};
use scryer_application::UserRepository;
use scryer_application::testing::AppUseCaseTestExt;
use scryer_domain::{AppPermissionMask, User};
use scryer_interface::context::{InteractiveSession, MfaVerification};
use serde_json::json;

#[tokio::test]
async fn telegram_requires_catalog_permission_and_never_echoes_credentials() {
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
        let state = "{ telegramConnection { configured connected publicName lastError } }";
        for op in [save, state, "{ telegramLogin { qrUrl } }", "{ telegramChannels { id } }",
            "mutation { startTelegramDiscovery }"] {
            let result = schema.execute(request(op, AppPermissionMask::NONE, 42)).await;
            let body = serde_json::to_value(result).unwrap();
            assert_eq!(body["errors"][0]["extensions"]["reason"], "AUTHORIZATION_ACTION_PERMISSION_DENIED");
            assert!(!body.to_string().contains(&hash));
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

        // An unreadable sealed value must be opaque even when opening it fails.
        sqlx::query("UPDATE ps_telegram_account SET state = 'CONNECTED', session_encrypted = ? WHERE id = 1")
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
    })
    .await
    .unwrap();
}
