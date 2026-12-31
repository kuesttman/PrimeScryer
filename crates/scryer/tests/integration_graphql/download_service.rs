use std::sync::Arc;

use async_graphql::{Request, Variables};
use scryer_application::UserRepository;
use scryer_application::download_service::Service;
use scryer_application::testing::AppUseCaseTestExt;
use scryer_domain::{AppPermission, AppPermissionMask, User};
use scryer_infrastructure_library::download_service::DownloadServiceStore;
use scryer_interface::context::{InteractiveSession, MfaVerification};
use serde_json::json;

use crate::common::TestContext;

#[tokio::test]
async fn download_service_operations_are_scoped_and_never_return_the_key() {
    let ctx = TestContext::new().await;
    let store = DownloadServiceStore::new(ctx.db.datastore(), ctx.db.encryption_key_state());
    let service = Arc::new(Service::new(Arc::new(store)));
    let app = ctx
        .app
        .with_test_overrides(|builder| builder.with_download_service(service.clone()));
    let schema = scryer_interface::build_schema(app, ctx.auth_runtime.clone());
    let mut user = User::new_admin("service-operator");
    user.authorization.loaded = true;
    ctx.users.create(user.clone()).await.unwrap();
    let token = "synthetic-test-token";
    let request = |query: &str, permission| {
        let mut actor = user.clone();
        actor.authorization.app = AppPermissionMask::from_permission(permission);
        Request::new(query)
            .variables(Variables::from_json(json!({"input": {
                "name":"Fixture","baseUrl":"http://service.example","enabled":false,"apiKey":token
            }})))
            .data(actor)
            .data(InteractiveSession)
            .data(MfaVerification {
                step_up_verified_until: Some(i64::MAX),
                ..Default::default()
            })
    };
    let reads = [
        "{ downloadServiceConnection { name baseUrl enabled hasKey } }",
        "{ downloadServiceHealth { state } }",
        "{ downloadServiceScans { full { state } } }",
        "{ downloadServiceDownloads { queue { total } } }",
        "{ downloadServiceLogs { next } }",
    ];
    let writes = [
        "mutation($input:DownloadServiceInput!) { createDownloadService(input:$input) }",
        "mutation($input:DownloadServiceInput!) { updateDownloadService(input:$input) }",
        "mutation { testDownloadService }",
        "mutation { removeDownloadService }",
    ];
    let system = AppPermission::ManageSystemSettings;
    let catalog = AppPermission::ManageCatalogSettings;
    for (operations, permission) in [(&reads[..], system), (&writes[..], catalog)] {
        for operation in operations {
            let response = schema.execute(request(operation, permission)).await;
            let json = serde_json::to_value(response).unwrap();
            assert!(!json.to_string().contains(token));
            assert_eq!(
                json["errors"][0]["extensions"]["reason"], "AUTHORIZATION_ACTION_PERMISSION_DENIED",
                "{operation}"
            );
        }
    }
    let invalid = request(writes[0], system).variables(Variables::from_json(json!({
        "input": {
            "name":"Fixture", "baseUrl":"https://service.example/?bad=1",
            "enabled":true, "apiKey":token
        }
    })));
    let invalid = serde_json::to_value(schema.execute(invalid).await).unwrap();
    assert_eq!(
        invalid["errors"][0]["extensions"]["reason"],
        "DOWNLOAD_SERVICE_SETTINGS"
    );
    assert!(!invalid.to_string().contains(token));

    for operation in &writes[..2] {
        let response = schema.execute(request(operation, system)).await;
        assert!(!serde_json::to_string(&response).unwrap().contains(token));
        assert!(response.errors.is_empty());
    }
    let changed = request(writes[1], system).variables(Variables::from_json(json!({
        "input": {
            "name":"Fixture", "baseUrl":"https://replacement.example", "enabled":false
        }
    })));
    let refused = serde_json::to_value(schema.execute(changed).await).unwrap();
    assert_eq!(
        refused["errors"][0]["extensions"]["reason"],
        "DOWNLOAD_SERVICE_KEY"
    );
    assert!(!refused.to_string().contains(token));
    let result = schema.execute(request(reads[0], catalog)).await;
    assert!(!serde_json::to_string(&result).unwrap().contains(token));
    assert_eq!(
        result.data.into_json().unwrap()["downloadServiceConnection"],
        json!({"name":"Fixture","baseUrl":"http://service.example","enabled":false,"hasKey":true})
    );
    for operation in &reads[1..] {
        let response = schema.execute(request(operation, catalog)).await;
        let json = serde_json::to_value(response).unwrap();
        assert_eq!(
            json["errors"][0]["extensions"]["reason"],
            "DOWNLOAD_SERVICE_DISABLED"
        );
    }
    assert!(
        schema
            .execute(request(writes[3], system))
            .await
            .errors
            .is_empty()
    );
    assert!(service.connection().await.unwrap().is_none());
}
