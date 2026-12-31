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
    assert_eq!(upload.content_length(), Some(200_001));
    assert_eq!(Upload::new(Body::empty(), None).content_length(), None);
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
            refusal::FILE_UPLOAD_INTERRUPTED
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
    let scratch = tempfile::tempdir().unwrap();
    let cipher = Arc::new(
        KeyedSourceUrlCipher::new(ctx.db.encryption_key_state()).with_data_dir(scratch.path()),
    );
    let runtime = Arc::new(
        CatalogSourcesRuntime::new(
            Arc::new(CatalogSourceStore::new(ctx.db.datastore())),
            cipher.clone(),
            Arc::new(HttpCatalogListFetcher::new()),
            Arc::new(NullCatalogSourceEvents),
            Arc::new(SystemCatalogClock),
            Arc::new(CatalogLocalFactsStore::new(ctx.db.datastore())),
        )
        .with_file_store(Arc::new(CatalogSourceStore::new(ctx.db.datastore()))),
    );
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
    let restricted_token = app
        .issue_password_change_required_token(&admin, None, false, None)
        .await
        .unwrap();
    let (_, claims) = app
        .authenticate_token_with_claims(&restricted_token)
        .await
        .unwrap();
    assert_eq!(
        claims.session_scope,
        JwtSessionScope::PasswordChangeRequired
    );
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
    let proof = AuthlessWebClientProofState::new();
    let router = Router::new()
        .route(PATH, post(handler))
        .with_state(AuthState {
            app,
            schema: schema.clone(),
            auth_runtime: auth_runtime.clone(),
            rate_limiter: ScryerRateLimiter::from_env(Default::default()),
            ws_origin_policy: WebSocketOriginPolicy::default(),
            list_account_origin_policy: Default::default(),
            authless_web_client_proof: proof.clone(),
        });
    let post_file = |path: &str, token: Option<&str>, body: Body, status| {
        let mut request = Request::post(path);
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
    let upload = |token: Option<&str>, body: Body, status| post_file(PATH, token, body, status);
    upload(None, Body::from(LIST), StatusCode::UNAUTHORIZED).await;
    upload(Some(&viewer_token), Body::from(LIST), StatusCode::FORBIDDEN).await;
    upload(
        Some(&restricted_token),
        Body::from(LIST),
        StatusCode::UNAUTHORIZED,
    )
    .await;
    auth_runtime.apply_saved_security_settings(false, false);
    upload(None, Body::from(LIST), StatusCode::UNAUTHORIZED).await;
    upload_with_web_proof(&router, auth_runtime.clone(), proof).await;
    auth_runtime.apply_saved_security_settings(true, false);

    // Keep the body open until the HTTP request is dropped. The second
    // request must be refused while the first reader owns the slot.
    let (started, reading) = tokio::sync::oneshot::channel();
    let blocked = Body::from_stream(futures_util::stream::once(async move {
        started.send(()).unwrap();
        std::future::pending::<Result<Bytes, std::io::Error>>().await
    }));
    {
        let pending = upload(Some(&admin_token), blocked, StatusCode::OK);
        tokio::pin!(pending);
        tokio::select! {
            _ = &mut pending => panic!("upload finished before disconnect"),
            result = reading => result.unwrap(),
        }
        let unread = Body::from_stream(futures_util::stream::poll_fn(
            |_| -> std::task::Poll<Option<Result<Bytes, std::io::Error>>> {
                panic!("a busy request must not read the body")
            },
        ));
        let busy = upload(Some(&admin_token), unread, StatusCode::TOO_MANY_REQUESTS).await;
        assert_eq!(busy["reason"], refusal::FILE_ANALYSIS_BUSY);
    }
    // The idle timeout must not be able to release the slot for us.
    timeout(IDLE_TIMEOUT / 2, async {
        while runtime.files.is_running_for_test(&admin.id) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let padding = format!("#{}\n", "x".repeat(1024)).repeat(2048);
    let large = LIST.replace("#EXTINF", &format!("{padding}#EXTINF"));
    assert!(large.len() > 2 * 1024 * 1024);
    let parsed = upload(Some(&admin_token), Body::from(large), StatusCode::OK).await;
    assert_eq!(parsed["movies"], 1);

    let cut = Body::from_stream(futures_util::stream::iter([
        Ok(axum::body::Bytes::from_static(LIST.as_bytes())),
        Err(std::io::Error::from(std::io::ErrorKind::UnexpectedEof)),
    ]));
    let failed = upload(Some(&admin_token), cut, StatusCode::REQUEST_TIMEOUT).await;
    assert_eq!(failed["reason"], refusal::FILE_UPLOAD_INTERRUPTED);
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
    let mixed = format!("{LIST}{}", LIST.replace("sampleuser", "different"));
    let staged = post_file(
        &format!("{PATH}?store=true"),
        Some(&admin_token),
        Body::from(mixed.clone()),
        StatusCode::OK,
    )
    .await;
    assert_eq!(staged["convertible"], false);
    assert!(staged["analysisId"].is_string());
    let local = create
        .replace("Provider", "Local")
        .replace("XTREAM", "FILE")
        .replace(
            "kind hasUrl",
            "kind hasUrl fileSize fileUploadedAt checkReason",
        );
    let response = schema
        .execute(request(&local, json!({"id": staged["analysisId"]})))
        .await;
    assert!(response.errors.is_empty());
    let data = response.data.into_json().unwrap();
    let account = &data["createCatalogSource"]["accounts"][0];
    assert_eq!(account["kind"], "FILE");
    assert_eq!(account["fileSize"], mixed.len());
    assert!(account["fileUploadedAt"].is_string());
    assert!(account["checkReason"].is_null());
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
    let duplicate = schema
        .execute(request(create, json!({"id": next["analysisId"]})))
        .await;
    assert_eq!(
        serde_json::to_value(duplicate).unwrap()["errors"][0]["extensions"]["reason"],
        refusal::NAME_TAKEN
    );
    let invalid_update = update.replace("connections: 1", "connections: 0");
    let retry_vars = json!({
        "s": source["id"], "a": source["accounts"][0]["id"], "id": next["analysisId"]
    });
    let rejected = schema
        .execute(request(&invalid_update, retry_vars.clone()))
        .await;
    assert_eq!(
        serde_json::to_value(rejected).unwrap()["errors"][0]["extensions"]["reason"],
        refusal::ACCOUNT_CONNECTIONS_INVALID
    );
    let response = schema.execute(request(update, retry_vars.clone())).await;
    assert!(response.errors.is_empty());
    let replay = schema.execute(request(update, retry_vars)).await;
    assert_eq!(
        serde_json::to_value(replay).unwrap()["errors"][0]["extensions"]["reason"],
        refusal::FILE_ANALYSIS_INVALID
    );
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

async fn upload_with_web_proof(
    router: &Router,
    auth_runtime: AuthRuntimeStateHandle,
    proof: AuthlessWebClientProofState,
) {
    use crate::middleware::{
        AuthlessAccessPolicy, AuthlessWebClientProofRouteState, authless_web_client_proof_handler,
    };

    let peer = ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 3000)));
    let mut request = Request::get("/authless-client")
        .body(Body::empty())
        .unwrap();
    request.extensions_mut().insert(peer);
    let response = authless_web_client_proof_handler(
        State(AuthlessWebClientProofRouteState {
            auth_runtime,
            policy: AuthlessAccessPolicy {
                allow_unauthenticated_public_access: false,
            },
            proof,
            allowlist: Default::default(),
            local_trust: Default::default(),
        }),
        request,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let cookie = response.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let bytes = axum::body::to_bytes(response.into_body(), 4096)
        .await
        .unwrap();
    let data: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    for (with_proof, status) in [(false, StatusCode::UNAUTHORIZED), (true, StatusCode::OK)] {
        let mut request = Request::post(PATH).header(header::COOKIE, &cookie);
        if with_proof {
            request = request.header("x-scryer-web-client", data["proof"].as_str().unwrap());
        }
        let mut request = request.body(Body::from(LIST)).unwrap();
        request.extensions_mut().insert(peer);
        assert_eq!(
            router.clone().oneshot(request).await.unwrap().status(),
            status
        );
    }
}

#[tokio::test(start_paused = true)]
async fn idle_upload_is_interrupted_even_before_the_first_byte() {
    let body = Body::from_stream(futures_util::stream::pending::<Result<Bytes, std::io::Error>>());
    let mut upload = Upload::new(body, None);
    let result = timeout(IDLE_TIMEOUT * 2, upload.next_chunk())
        .await
        .unwrap();
    assert_eq!(
        result.unwrap_err().reason(),
        refusal::FILE_UPLOAD_INTERRUPTED
    );
}
