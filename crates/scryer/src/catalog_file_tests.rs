use super::*;
use axum::Router;
use axum::http::Request;
use axum::routing::post;
use scryer_application::catalog_sources::{
    CatalogSourcesRuntime, HttpCatalogListFetcher, NetworkPolicy, NullCatalogSourceEvents,
    SourceUrlCipher, SystemCatalogClock,
};
use scryer_application::testing::AppUseCaseTestExt;
use scryer_domain::AppPermissionMask;
use scryer_infrastructure_library::catalog_local_facts::CatalogLocalFactsStore;
use scryer_infrastructure_library::catalog_sources::{CatalogSourceStore, KeyedSourceUrlCipher};
use scryer_interface::context::{
    AuthRuntimeStateHandle, AuthRuntimeStateSnapshot, InteractiveSession, MfaVerification,
};
use std::sync::Arc;
use tower::ServiceExt;

use crate::middleware::{
    AuthlessWebClientProofState, WebSocketOriginPolicy, integration_test_common,
};
use crate::rate_limit::ScryerRateLimiter;

const LIST: &str =
    "#EXTM3U\n#EXTINF:-1,Film\nhttps://fixture.invalid/movie/sampleuser/samplepass/1.mp4\n";

#[tokio::test]
async fn large_frames_are_copied_in_bounded_chunks_and_early_eof_is_an_error() {
    let bytes = vec![b'x'; 200_000];
    let mut upload = Upload::new(Body::from(bytes), Some(200_001));
    tokio::time::timeout(Duration::from_secs(5), async {
        let mut read = 0;
        while read < 200_000 {
            let chunk = upload.next_chunk().await.unwrap().unwrap();
            assert!(!chunk.is_empty() && chunk.len() <= 64 * 1024);
            read += chunk.len();
        }
        assert_eq!(read, 200_000);
        assert_eq!(
            upload.next_chunk().await.unwrap_err().reason(),
            refusal::FILE_INVALID
        );
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn upload_requires_catalog_permission_then_creates_and_replaces_a_secret_account() {
    tokio::time::timeout(Duration::from_secs(90), exercise_route())
        .await
        .unwrap();
}

async fn exercise_route() {
    let ctx = integration_test_common::TestContext::new().await;
    let cipher = Arc::new(KeyedSourceUrlCipher::new(ctx.db.encryption_key_state()));
    let runtime = Arc::new(CatalogSourcesRuntime::new(
        Arc::new(CatalogSourceStore::new(ctx.db.datastore())),
        cipher.clone(),
        Arc::new(HttpCatalogListFetcher::new()),
        Arc::new(NullCatalogSourceEvents),
        Arc::new(SystemCatalogClock),
        Arc::new(CatalogLocalFactsStore::new(ctx.db.datastore())),
    ));
    let app = ctx
        .app
        .with_test_overrides(|builder| builder.with_catalog_sources(runtime.clone()));
    let admin = app.find_or_create_default_user().await.unwrap();
    let viewer = app
        .create_user(
            &admin,
            "file-viewer".into(),
            "fixture-password".into(),
            AppPermissionMask::NONE,
            vec![],
        )
        .await
        .unwrap();
    let admin_token = app.issue_access_token(&admin).await.unwrap();
    let viewer_token = app.issue_access_token(&viewer).await.unwrap();
    let auth_runtime = AuthRuntimeStateHandle::new(AuthRuntimeStateSnapshot {
        form_login_enabled: true,
        skip_login_for_local_ips: false,
        effective_form_login_enabled: true,
        webauthn_configured: false,
        passkey_enabled: false,
        env_override_active: false,
        env_override_description: None,
        epoch: 1,
    });
    let schema = scryer_interface::build_schema(app.clone(), auth_runtime.clone());
    let router = Router::new()
        .route(PATH, post(handler))
        .with_state(AuthState {
            app,
            schema: schema.clone(),
            auth_runtime,
            rate_limiter: ScryerRateLimiter::from_env(Default::default()),
            ws_origin_policy: WebSocketOriginPolicy::default(),
            list_account_origin_policy: Default::default(),
            authless_web_client_proof: AuthlessWebClientProofState::new(),
        });
    let upload = |token: Option<&str>, body: Body, status| {
        let mut request = Request::post(PATH);
        if let Some(token) = token {
            request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        let mut request = request.body(body).unwrap();
        request
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 3000))));
        let service = router.clone();
        async move {
            let response = service.oneshot(request).await.unwrap();
            assert_eq!(response.status(), status);
            assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
            let bytes = axum::body::to_bytes(response.into_body(), 4096)
                .await
                .unwrap();
            let text = std::str::from_utf8(&bytes).unwrap();
            for secret in ["fixture.invalid", "sampleuser", "samplepass", "https://"] {
                assert!(!text.contains(secret));
            }
            serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()
        }
    };
    upload(None, Body::from(LIST), StatusCode::UNAUTHORIZED).await;
    upload(Some(&viewer_token), Body::from(LIST), StatusCode::FORBIDDEN).await;
    let cut = Body::from_stream(futures_util::stream::iter([
        Ok(axum::body::Bytes::from_static(LIST.as_bytes())),
        Err(std::io::Error::from(std::io::ErrorKind::UnexpectedEof)),
    ]));
    let failed = upload(Some(&admin_token), cut, StatusCode::BAD_REQUEST).await;
    assert_eq!(failed["reason"], refusal::FILE_INVALID);
    assert!(failed.get("analysisId").is_none());
    let mixed = Body::from(format!("{LIST}{}", LIST.replace("sampleuser", "different")));
    let summary = upload(Some(&admin_token), mixed, StatusCode::OK).await;
    assert_eq!(summary["convertible"], false);
    assert_eq!(summary["reason"], refusal::FILE_NOT_CONVERTIBLE);
    assert!(summary["analysisId"].is_null());
    let summary = upload(Some(&admin_token), Body::from(LIST), StatusCode::OK).await;
    assert_eq!(summary["convertible"], true);
    assert_eq!(summary["movies"], 1);
    let request = |query: &str, variables| {
        async_graphql::Request::new(query)
            .variables(async_graphql::Variables::from_json(variables))
            .data(admin.clone())
            .data(InteractiveSession)
            .data(MfaVerification {
                step_up_verified_until: Some(i64::MAX),
                ..Default::default()
            })
    };
    let create = "mutation($id: String!) {
        createCatalogSource(input: {name: \"Provider\", origin: URL, accounts: [
            {label: \"First\", kind: XTREAM, analysisId: $id}
        ]}) { id accounts { id kind hasUrl } }
    }";
    let vars = json!({"id": summary["analysisId"]});
    let conflict = create.replace(
        "analysisId: $id",
        r#"analysisId: $id, url: "https://example.invalid""#,
    );
    let refused = schema.execute(request(&conflict, vars.clone())).await;
    assert_eq!(
        serde_json::to_value(refused).unwrap()["errors"][0]["extensions"]["reason"],
        refusal::ACCOUNT_INPUT_INVALID
    );
    let response = schema.execute(request(create, vars.clone())).await;
    assert!(response.errors.is_empty());
    let data = response.data.into_json().unwrap();
    let source = &data["createCatalogSource"];
    assert_eq!(source["accounts"][0]["kind"], "XTREAM");
    assert_eq!(source["accounts"][0]["hasUrl"], true);
    let replay = schema.execute(request(create, vars)).await;
    assert_eq!(
        serde_json::to_value(replay).unwrap()["errors"][0]["extensions"]["reason"],
        refusal::FILE_ANALYSIS_INVALID
    );
    let update = "mutation($s: ID!, $a: ID!, $id: String!) {
        updateCatalogSourceAccount(sourceId: $s, accountId: $a, input: {
            label: \"First\", kind: XTREAM, analysisId: $id, connections: 1, enabled: true
        }) { accounts { kind hasUrl } }
    }";
    let replacement = Body::from(LIST.replace("sampleuser", "replacement"));
    let next = upload(Some(&admin_token), replacement, StatusCode::OK).await;
    let response = schema
        .execute(request(
            update,
            json!({
                "s": source["id"], "a": source["accounts"][0]["id"], "id": next["analysisId"]
            }),
        ))
        .await;
    assert!(response.errors.is_empty());
    let source_id = source["id"].as_str().unwrap();
    let stored = runtime.sources.get(source_id).await.unwrap();
    assert_eq!(stored.network_policy, NetworkPolicy::PublicOnly);
    let accounts = runtime
        .sources
        .accounts(&[source_id.to_owned()])
        .await
        .unwrap();
    assert_eq!(accounts.len(), 1);
    assert_eq!(accounts[0].url_revision, 1);
    let encrypted = accounts[0].url.as_ref().unwrap();
    assert!(
        encrypted
            .stored()
            .starts_with(scryer_application::catalog_sources::ports::ENCRYPTED_URL_PREFIX)
    );
    let playlist = cipher.decrypt(encrypted).unwrap();
    assert!(
        playlist.expose_raw().starts_with(
            "https://fixture.invalid/get.php?username=replacement&password=samplepass&"
        )
    );
}
