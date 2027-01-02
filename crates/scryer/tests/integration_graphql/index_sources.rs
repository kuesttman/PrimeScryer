use std::sync::Arc;

use async_graphql::{Request, Variables};
use scryer_application::UserRepository;
use scryer_application::index_source::Service;
use scryer_application::testing::AppUseCaseTestExt;
use scryer_domain::{AppPermission, AppPermissionMask, User};
use scryer_infrastructure_library::index_source::IndexSourceStore;
use scryer_interface::context::{InteractiveSession, MfaVerification};
use serde_json::{Value, json};

use crate::common::TestContext;

const FIELDS: &str = "{ id name baseUrl hasPassword checkedAt resultCode itemCount }";

#[tokio::test]
async fn index_site_operations_are_scoped_and_never_return_the_password() {
    let ctx = TestContext::new().await;
    let store = IndexSourceStore::new(ctx.db.datastore(), ctx.db.encryption_key_state());
    let service = Arc::new(Service::new(Arc::new(store)));
    let app = ctx
        .app
        .with_test_overrides(|builder| builder.with_index_sources(service.clone()));
    let schema = scryer_interface::build_schema(app, ctx.auth_runtime.clone());
    let mut user = User::new_admin("index-operator");
    user.authorization.loaded = true;
    ctx.users.create(user.clone()).await.unwrap();
    let password = "synthetic-test-password";
    let run = async |query: &str, variables: Value, permission| {
        let mut actor = user.clone();
        actor.authorization.app = AppPermissionMask::from_permission(permission);
        let request = Request::new(query)
            .variables(Variables::from_json(variables))
            .data(actor)
            .data(InteractiveSession)
            .data(MfaVerification {
                step_up_verified_until: Some(i64::MAX),
                ..Default::default()
            });
        let response = serde_json::to_value(schema.execute(request).await).unwrap();
        assert!(!response.to_string().contains(password), "{query}");
        response
    };
    let system = AppPermission::ManageSystemSettings;
    let catalog = AppPermission::ManageCatalogSettings;
    let reason = |response: &Value| response["errors"][0]["extensions"]["reason"].clone();

    let list = format!("{{ indexSources {FIELDS} }}");
    let create = format!(
        "mutation($input:IndexSourceInput!) {{ createIndexSource(input:$input) {FIELDS} }}"
    );
    let update = format!(
        "mutation($id:ID!,$input:IndexSourceInput!) {{ updateIndexSource(id:$id,input:$input) {FIELDS} }}"
    );
    let test = format!("mutation($id:ID!) {{ testIndexSource(id:$id) {FIELDS} }}");
    let remove = "mutation($id:ID!) { removeIndexSource(id:$id) }";
    // A literal loopback address keeps the test off the network.
    let site = json!({"name": "Fixture", "baseUrl": "http://127.0.0.1:9/0:", "password": password});
    let missing = json!({"id": "missing", "input": site});

    for (operation, permission) in [
        (list.as_str(), system),
        (create.as_str(), catalog),
        (update.as_str(), catalog),
        (test.as_str(), catalog),
        (remove, catalog),
    ] {
        let denied = run(operation, missing.clone(), permission).await;
        assert_eq!(
            reason(&denied),
            "AUTHORIZATION_ACTION_PERMISSION_DENIED",
            "{operation}"
        );
    }
    // A rejected value is not echoed either.
    let malformed = json!({"input": {"name": 1, "baseUrl": password, "password": password}});
    assert!(run(&create, malformed, system).await["errors"][0].is_object());

    let created = run(&create, json!({"input": site}), system).await;
    let created = &created["data"]["createIndexSource"];
    let id = created["id"].clone();
    assert_eq!(
        *created,
        json!({"id": id, "name": "Fixture", "baseUrl": "http://127.0.0.1:9/0:/",
            "hasPassword": true, "checkedAt": null, "resultCode": null, "itemCount": null})
    );
    let again = run(&create, json!({"input": site}), system).await;
    assert_eq!(reason(&again), "INDEX_SOURCE_DUPLICATE");
    let moved =
        json!({"id": id, "input": {"name": "Fixture", "baseUrl": "http://127.0.0.1:9/1:/"}});
    let moved = run(&update, moved, system).await;
    assert_eq!(reason(&moved), "INDEX_SOURCE_PASSWORD_REENTER");

    let read = run(&test, json!({"id": id}), system).await;
    let read = &read["data"]["testIndexSource"];
    assert_eq!(read["resultCode"], "INDEX_SOURCE_PRIVATE_ADDRESS");
    assert!(read["checkedAt"].is_string() && read["itemCount"].is_null());
    let listed = run(&list, json!({}), catalog).await;
    assert_eq!(listed["data"]["indexSources"], json!([read]));

    let open = json!({"id": id, "input": {"name": "Renamed", "baseUrl": "http://127.0.0.1:9/0:/",
        "removePassword": true}});
    let open = run(&update, open, system).await;
    let open = &open["data"]["updateIndexSource"];
    assert_eq!(open["hasPassword"], false);
    assert_eq!(open["resultCode"], Value::Null);
    for expected in [json!({"removeIndexSource": true}), Value::Null] {
        let removed = run(remove, json!({"id": id}), system).await;
        assert_eq!(removed["data"], expected);
    }
    assert!(service.list().await.unwrap().is_empty());
}
