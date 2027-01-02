use axum::Router;
use axum::http::Request;
use axum::routing::post;
use flate2::Compression;
use flate2::write::GzEncoder;
use scryer_application::missing_offers::MissingOffers;
use scryer_domain::AppPermissionMask;
use scryer_infrastructure_library::missing_offers::MissingOfferStore;
use scryer_infrastructure_sql::runtime::StoreDatastore;
use scryer_interface::context::{AuthRuntimeStateHandle, AuthRuntimeStateSnapshot};
use std::sync::Arc;
use tower::ServiceExt;

use super::*;
use crate::middleware::{
    AuthlessWebClientProofState, WebSocketOriginPolicy, integration_test_common,
};
use crate::rate_limit::ScryerRateLimiter;

/// A list with `count` offers of the movie with TMDB id 7.
fn list(count: usize, file_name: &str) -> Vec<u8> {
    let mut bytes = json!({
        "type": "header", "format": 1, "builtAt": "2020-01-01T00:00:00Z",
        "sources": [{"key": "drive", "kind": "DRIVE", "name": "Fonte A", "enabled": true}]
    })
    .to_string()
    .into_bytes();
    bytes.push(b'\n');
    for number in 0..count {
        let offer = json!({
            "type": "offer", "target": {"kind": "movie", "tmdb": 7}, "source": "drive",
            "offer": format!("ref-{number}"), "intent": "MISSING", "certain": true, "rank": 0,
            "fileName": file_name
        });
        bytes.extend(offer.to_string().into_bytes());
        bytes.push(b'\n');
    }
    let digest = scryer_application::plugin_wasm_blake3_digest(&bytes);
    let end = json!({
        "type": "end", "count": count, "blake3": digest.split_once(':').unwrap().1
    });
    bytes.extend(end.to_string().into_bytes());
    bytes
}

fn gzip(bytes: &[u8]) -> Vec<u8> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(bytes).unwrap();
    encoder.finish().unwrap()
}

struct Call<'a> {
    token: Option<&'a str>,
    query: &'a str,
    encoding: Option<&'a str>,
    length: Option<usize>,
}

async fn call(router: &Router, call: Call<'_>, body: Body) -> (StatusCode, Value) {
    let mut request = Request::post(format!("{PATH}{}", call.query));
    if let Some(token) = call.token {
        request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    if let Some(encoding) = call.encoding {
        request = request.header(header::CONTENT_ENCODING, encoding);
    }
    if let Some(length) = call.length {
        request = request.header(header::CONTENT_LENGTH, length);
    }
    let mut request = request.body(body).unwrap();
    request
        .extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 3000))));
    let response = timeout(Duration::from_secs(120), router.clone().oneshot(request))
        .await
        .unwrap()
        .unwrap();
    let status = response.status();
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let bytes = axum::body::to_bytes(response.into_body(), 4096)
        .await
        .unwrap();
    let text = std::str::from_utf8(&bytes).unwrap();
    for sent in ["fixture.invalid", "samplepass"] {
        assert!(!text.contains(sent), "{text}");
    }
    (status, serde_json::from_slice(&bytes).unwrap())
}

#[tokio::test]
async fn a_list_is_received_whole_from_who_may_send_it_or_not_at_all() {
    let ctx = integration_test_common::TestContext::new().await;
    sqlx::raw_sql(
        "INSERT INTO titles (id, name, facet, library_id, monitored, status, created_at, root_folder_id)
         VALUES ('film', 'Film', 'movie', 'movie_default_library', FALSE, 'active', '2020-01-01',
                 'canonical_root_for_movie_default_library');
         INSERT INTO title_external_ids (id, title_id, library_id, source, external_kind,
                                         external_id, external_key, created_at, updated_at)
         VALUES ('film-tmdb', 'film', 'movie_default_library', 'tmdb', '', '7', 'tmdb:7',
                 '2020-01-01', '2020-01-01');",
    )
    .execute(ctx.db.pool())
    .await
    .unwrap();
    let app = ctx.app.clone();
    let admin = app.find_or_create_default_user().await.unwrap();
    let viewer = app
        .create_user(
            &admin,
            "offer-viewer".into(),
            "fixture-password".into(),
            AppPermissionMask::NONE,
            vec![],
        )
        .await
        .unwrap();
    // An account that can do nothing but this kind of work.
    let programs = app
        .create_user(
            &admin,
            "offer-programs".into(),
            "fixture-password".into(),
            AppPermissionMask::RUN_EXTERNAL_WORK,
            vec![],
        )
        .await
        .unwrap();
    let programs_token = app.issue_access_token(&programs).await.unwrap();
    let viewer_token = app.issue_access_token(&viewer).await.unwrap();
    let restricted_token = app
        .issue_password_change_required_token(&admin, None, false, None)
        .await
        .unwrap();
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
    let router = Router::new()
        .route(PATH, post(handler))
        .with_state(AuthState {
            schema: scryer_interface::build_schema(app.clone(), auth_runtime.clone()),
            app: app.clone(),
            auth_runtime,
            rate_limiter: ScryerRateLimiter::from_env(Default::default()),
            ws_origin_policy: WebSocketOriginPolicy::default(),
            list_account_origin_policy: Default::default(),
            authless_web_client_proof: AuthlessWebClientProofState::new(),
        });
    let program_call = || Call {
        token: Some(&programs_token),
        query: "",
        encoding: None,
        length: None,
    };
    let complete = list(4, "a.mkv");

    for (token, status, reason) in [
        (
            None,
            StatusCode::UNAUTHORIZED,
            refusal::AUTHENTICATION_REQUIRED,
        ),
        (
            Some(restricted_token.as_str()),
            StatusCode::UNAUTHORIZED,
            refusal::AUTHENTICATION_REQUIRED,
        ),
        (
            Some(viewer_token.as_str()),
            StatusCode::FORBIDDEN,
            ACTION_PERMISSION_DENIED,
        ),
    ] {
        let call_as = Call {
            token,
            ..program_call()
        };
        let (got, body) = call(&router, call_as, Body::from(complete.clone())).await;
        assert_eq!((got, body["reason"].as_str()), (status, Some(reason)));
    }

    let (status, body) = call(&router, program_call(), Body::from(complete.clone())).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({"accepted": 4, "unmatched": 0, "written": 4, "removed": 0})
    );
    // The same list, compressed, writes nothing.
    let compressed = Call {
        encoding: Some("gzip"),
        ..program_call()
    };
    let (status, body) = call(&router, compressed, Body::from(gzip(&complete))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({"accepted": 4, "unmatched": 0, "written": 0, "removed": 0})
    );

    let compressed = gzip(&complete);
    let mut garbled = compressed.clone();
    garbled[..10].fill(0);
    let address = list(4, "https://user:samplepass@fixture.invalid/a.mkv");
    for (sent, encoding, length, status, body) in [
        (
            complete[..complete.len() / 2].to_vec(),
            None,
            None,
            StatusCode::BAD_REQUEST,
            json!({"reason": refusal::INCOMPLETE}),
        ),
        (
            compressed[..compressed.len() / 2].to_vec(),
            Some("gzip"),
            None,
            StatusCode::BAD_REQUEST,
            json!({"reason": refusal::INCOMPLETE}),
        ),
        (
            garbled,
            Some("gzip"),
            None,
            StatusCode::BAD_REQUEST,
            json!({"reason": refusal::INCOMPLETE}),
        ),
        (
            complete.clone(),
            Some("br"),
            None,
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            json!({"reason": refusal::FORMAT_UNSUPPORTED}),
        ),
        (
            address,
            None,
            None,
            StatusCode::BAD_REQUEST,
            json!({"reason": refusal::UNSAFE_TEXT, "line": 2}),
        ),
        (
            complete.clone(),
            None,
            Some(MAX_BYTES + 1),
            StatusCode::PAYLOAD_TOO_LARGE,
            json!({"reason": refusal::TOO_LARGE}),
        ),
        // A small body that expands past the limit.
        (
            gzip(&vec![b' '; MAX_BYTES + 1]),
            Some("gzip"),
            None,
            StatusCode::PAYLOAD_TOO_LARGE,
            json!({"reason": refusal::TOO_LARGE}),
        ),
        (
            list(1, "a.mkv"),
            None,
            None,
            StatusCode::CONFLICT,
            json!({"reason": refusal::SHRINK_REFUSED, "stored": 4, "received": 1}),
        ),
    ] {
        let call_with = Call {
            encoding,
            length,
            ..program_call()
        };
        assert_eq!(
            call(&router, call_with, Body::from(sent)).await,
            (status, body)
        );
    }
    let interrupted = Body::from_stream(futures_util::stream::iter([
        Ok(Bytes::from(complete.clone())),
        Err(std::io::Error::from(std::io::ErrorKind::UnexpectedEof)),
    ]));
    let (status, body) = call(&router, program_call(), interrupted).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["reason"], refusal::INCOMPLETE);

    // While one list is being received another is refused, unread.
    let receiving = app.begin_missing_offer_send(&admin).await.unwrap();
    let unread = Body::from_stream(futures_util::stream::poll_fn(
        |_| -> std::task::Poll<Option<Result<Bytes, std::io::Error>>> {
            panic!("a busy request must not read the body")
        },
    ));
    let (status, body) = call(&router, program_call(), unread).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(body, json!({"reason": refusal::BUSY}));
    drop(receiving);

    // Nothing above changed the list.
    let stored = || async {
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM ps_missing_offers")
            .fetch_one(ctx.db.pool())
            .await
            .unwrap()
    };
    assert_eq!(stored().await, 4);
    let shrink = Call {
        query: "?allowShrink=true",
        ..program_call()
    };
    let (status, body) = call(&router, shrink, Body::from(list(1, "a.mkv"))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["removed"], 3);
    assert_eq!(stored().await, 1);
}

#[tokio::test(start_paused = true)]
async fn a_send_that_stops_arriving_is_incomplete() {
    // Nothing is stored here, so the database is never opened.
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .connect_lazy("sqlite::memory:")
        .unwrap();
    let datastore = StoreDatastore::sqlite(pool, Arc::new(tokio::sync::Mutex::new(())));
    let offers = MissingOffers::new(Arc::new(MissingOfferStore::new(datastore)));
    let body = Body::from_stream(futures_util::stream::pending::<Result<Bytes, std::io::Error>>());
    let send = offers.begin(chrono::Utc::now()).unwrap();
    let options = Options {
        allow_shrink: false,
    };
    let result = timeout(
        IDLE_TIMEOUT * 2,
        receive(send, Encoding::Plain, body, options),
    )
    .await
    .unwrap();
    assert_eq!(
        result.unwrap_err().validation_reason(),
        Some(refusal::INCOMPLETE)
    );
    // The place is free again.
    assert!(offers.begin(chrono::Utc::now()).is_ok());
}
