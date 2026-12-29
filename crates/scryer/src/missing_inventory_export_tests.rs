use super::*;
use axum::Router;
use axum::http::Request;
use axum::routing::post;
use futures_util::StreamExt;
use scryer_application::missing_inventory::ExportEpisode;
use scryer_domain::AppPermissionMask;
use std::{net::Ipv4Addr, time::Duration};
use tower::ServiceExt;

use crate::middleware::{
    AuthlessWebClientProofState, WebSocketOriginPolicy, integration_test_common,
};
use crate::rate_limit::ScryerRateLimiter;

#[test]
fn missing_inventory_export_escapes_playlist_lines_and_csv_formulas() {
    let row = ExportEntry {
        id: "part\r\n#directive".into(),
        title: "=HYPERLINK(\"x\")\r\n#EXTM3U\0\u{2028}尾".into(),
        episode: Some(ExportEpisode {
            season: "2".into(),
            number: Some("3".into()),
            title: Some("@formula".into()),
        }),
        ..Default::default()
    };
    let m3u = format_page(ExportFormat::M3u, true, &[row]);
    let lines: Vec<_> = m3u.lines().collect();
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[0], "#EXTM3U");
    assert!(lines[1].starts_with("#EXTINF:-1,=HYPERLINK"));
    assert!(!lines[1].contains(|c: char| c.is_control() || c == '\u{2028}'));
    assert_eq!(
        lines[2],
        "urn:primescryer:missing:episode:part%0D%0A%23directive"
    );

    for input in ["=sum", "+sum", "-sum", "@sum", "\tsum", "\rsum", "  =sum"] {
        let mut output = String::new();
        csv_cell(&mut output, input);
        assert_eq!(output, format!("\"'{input}\""));
    }
    let mut output = String::new();
    csv_cell(&mut output, "A,\"B\"\r\nC\0");
    assert_eq!(output, "\"A,\"\"B\"\"\r\nC \"");
}

struct SuspendedRead {
    started: Option<tokio::sync::oneshot::Sender<()>>,
    dropped: Option<tokio::sync::oneshot::Sender<()>>,
}

impl Drop for SuspendedRead {
    fn drop(&mut self) {
        let _ = self.dropped.take().unwrap().send(());
    }
}

#[async_trait::async_trait]
impl ExportReader for SuspendedRead {
    async fn next_page(&mut self) -> scryer_application::AppResult<Vec<ExportEntry>> {
        assert!(self.started.take().unwrap().send(()).is_ok());
        std::future::pending().await
    }
}

#[tokio::test]
async fn missing_inventory_export_dropping_body_drops_pending_catalog_read() {
    let (started, entered) = tokio::sync::oneshot::channel();
    let (dropped, finished) = tokio::sync::oneshot::channel();
    let reader = SuspendedRead {
        started: Some(started),
        dropped: Some(dropped),
    };
    let slots = export_slots();
    let body = export_body(
        ExportFormat::M3u,
        vec![ExportEntry::default()],
        Box::new(reader),
        slots.clone().try_acquire_owned().unwrap(),
        Instant::now() + EXPORT_TIMEOUT,
    );
    tokio::time::timeout(Duration::from_secs(30), entered)
        .await
        .unwrap()
        .unwrap();
    drop(body);
    tokio::time::timeout(Duration::from_secs(30), finished)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(slots.available_permits(), 2);
}

#[tokio::test]
async fn missing_inventory_export_total_deadline_drops_pending_catalog_read() {
    tokio::time::pause();
    let (started, entered) = tokio::sync::oneshot::channel();
    let (dropped, mut finished) = tokio::sync::oneshot::channel();
    let slots = export_slots();
    let mut body = export_body(
        ExportFormat::M3u,
        vec![ExportEntry::default()],
        Box::new(SuspendedRead {
            started: Some(started),
            dropped: Some(dropped),
        }),
        slots.clone().try_acquire_owned().unwrap(),
        Instant::now() + EXPORT_TIMEOUT,
    )
    .into_data_stream();
    timeout(Duration::from_secs(5), entered)
        .await
        .unwrap()
        .unwrap();
    tokio::time::advance(Duration::from_secs(299)).await;
    assert!(matches!(
        finished.try_recv(),
        Err(tokio::sync::oneshot::error::TryRecvError::Empty)
    ));
    tokio::time::advance(Duration::from_secs(1)).await;
    timeout(Duration::from_secs(5), finished)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(slots.available_permits(), 2);
    assert!(
        timeout(Duration::from_secs(5), body.next())
            .await
            .unwrap()
            .unwrap()
            .is_ok()
    );
    assert!(
        timeout(Duration::from_secs(5), body.next())
            .await
            .unwrap()
            .unwrap()
            .is_err()
    );
}

#[tokio::test]
async fn missing_inventory_export_unread_body_times_out_and_releases_slot() {
    tokio::time::pause();
    struct ReadyPage {
        started: Option<tokio::sync::oneshot::Sender<()>>,
        dropped: Option<tokio::sync::oneshot::Sender<()>>,
    }

    impl Drop for ReadyPage {
        fn drop(&mut self) {
            let _ = self.dropped.take().unwrap().send(());
        }
    }

    #[async_trait::async_trait]
    impl ExportReader for ReadyPage {
        async fn next_page(&mut self) -> scryer_application::AppResult<Vec<ExportEntry>> {
            self.started
                .take()
                .expect("one pending page")
                .send(())
                .unwrap();
            Ok(vec![ExportEntry::default()])
        }
    }

    let (started, entered) = tokio::sync::oneshot::channel();
    let (dropped, mut finished) = tokio::sync::oneshot::channel();
    let slots = export_slots();
    let mut body = export_body(
        ExportFormat::M3u,
        vec![ExportEntry::default()],
        Box::new(ReadyPage {
            started: Some(started),
            dropped: Some(dropped),
        }),
        slots.clone().try_acquire_owned().unwrap(),
        Instant::now() + EXPORT_TIMEOUT,
    )
    .into_data_stream();
    tokio::time::timeout(Duration::from_secs(5), entered)
        .await
        .unwrap()
        .unwrap();
    tokio::time::advance(Duration::from_secs(29)).await;
    assert!(matches!(
        finished.try_recv(),
        Err(tokio::sync::oneshot::error::TryRecvError::Empty)
    ));
    assert_eq!(slots.available_permits(), 1);
    tokio::time::advance(Duration::from_secs(1)).await;
    tokio::time::timeout(Duration::from_secs(5), finished)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(slots.available_permits(), 2);
    assert!(
        timeout(Duration::from_secs(5), body.next())
            .await
            .unwrap()
            .unwrap()
            .is_ok()
    );
    assert!(
        timeout(Duration::from_secs(5), body.next())
            .await
            .unwrap()
            .unwrap()
            .is_err()
    );
}

#[tokio::test]
async fn missing_inventory_export_http_authorizes_and_limits_concurrent_exports() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("inventory.sqlite");
    let ctx =
        integration_test_common::TestContext::new_with_database_path(database.to_str().unwrap())
            .await;
    sqlx::query(
        "INSERT INTO titles
        (id, name, facet, library_id, root_folder_id, monitored, status, created_at)
        VALUES ('sample-film', '+Film\r\nTitle', 'movie', 'movie_default_library',
                'canonical_root_for_movie_default_library', FALSE, 'active', '2020-01-01')",
    )
    .execute(ctx.db.pool())
    .await
    .unwrap();
    let admin = ctx.app.find_or_create_default_user().await.unwrap();
    let viewer = ctx
        .app
        .create_user(
            &admin,
            "export-viewer".into(),
            "viewer-password".into(),
            AppPermissionMask::NONE,
            Vec::new(),
        )
        .await
        .unwrap();
    let admin_token = ctx.app.issue_access_token(&admin).await.unwrap();
    let viewer_token = ctx.app.issue_access_token(&viewer).await.unwrap();
    let auth = AuthState {
        app: ctx.app.clone(),
        schema: ctx.schema.clone(),
        auth_runtime: scryer_interface::context::AuthRuntimeStateHandle::new(
            scryer_interface::context::AuthRuntimeStateSnapshot {
                form_login_enabled: true,
                skip_login_for_local_ips: false,
                effective_form_login_enabled: true,
                webauthn_configured: false,
                passkey_enabled: false,
                env_override_active: false,
                env_override_description: None,
                epoch: 1,
            },
        ),
        rate_limiter: ScryerRateLimiter::from_env(Default::default()),
        ws_origin_policy: WebSocketOriginPolicy::default(),
        list_account_origin_policy: Default::default(),
        authless_web_client_proof: AuthlessWebClientProofState::new(),
    };
    let slots = export_slots();
    let router = Router::new()
        .route(PATH, post(handler))
        .with_state((auth, slots.clone()));
    for (token, body, status, reason) in [
        (
            None,
            r#"{"format":"m3u"}"#,
            StatusCode::UNAUTHORIZED,
            Some(AUTHENTICATION_REQUIRED),
        ),
        (
            Some(viewer_token.as_str()),
            r#"{"format":"csv"}"#,
            StatusCode::FORBIDDEN,
            Some(LIBRARY_ACCESS_DENIED),
        ),
        (
            Some(admin_token.as_str()),
            r#"{"format":"json"}"#,
            StatusCode::BAD_REQUEST,
            Some(REQUEST_INVALID),
        ),
        (
            Some(admin_token.as_str()),
            r#"{"format":"m3u"}"#,
            StatusCode::OK,
            None,
        ),
        (
            Some(admin_token.as_str()),
            r#"{"format":"csv","filter":{"facets":["movie"],"libraryIds":["movie_default_library"],"gap":"ANY_GAP"}}"#,
            StatusCode::OK,
            None,
        ),
    ] {
        let mut request = Request::post(PATH);
        if let Some(token) = token {
            request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        let mut request = request.body(Body::from(body)).unwrap();
        request
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::from((Ipv4Addr::LOCALHOST, 3000))));
        let response =
            tokio::time::timeout(Duration::from_secs(30), router.clone().oneshot(request))
                .await
                .unwrap()
                .unwrap();
        assert_eq!(response.status(), status);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        if reason.is_none() {
            let extension = if body.contains("\"csv\"") {
                "csv"
            } else {
                "m3u"
            };
            let expected = format!("attachment; filename=\"primescryer-missing.{extension}\"");
            assert_eq!(
                response.headers()[header::CONTENT_DISPOSITION]
                    .to_str()
                    .unwrap(),
                expected
            );
        }
        let bytes = tokio::time::timeout(
            Duration::from_secs(30),
            axum::body::to_bytes(response.into_body(), 4096),
        )
        .await
        .unwrap()
        .unwrap();
        if let Some(reason) = reason {
            let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(body["reason"], reason);
        } else if body.contains("\"csv\"") {
            let csv = std::str::from_utf8(&bytes).unwrap();
            assert!(csv.starts_with(
                "library,type,title,year,external_ids,season,episode,episode_title,date\r\n"
            ));
            assert!(csv.contains("\"movie\",\"'+Film\r\nTitle\","));
        } else {
            assert_eq!(
                bytes.as_ref(),
                b"#EXTM3U\n#EXTINF:-1,+Film  Title\nurn:primescryer:missing:movie:sample-film\n"
            );
        }
    }

    sqlx::query(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 205)
         INSERT INTO titles
         (id, name, facet, library_id, root_folder_id, monitored, status, created_at)
         SELECT 'film-' || i, 'Film ' || i, 'movie', 'movie_default_library',
                'canonical_root_for_movie_default_library', FALSE, 'active', '2020-01-01'
         FROM n",
    )
    .execute(ctx.db.pool())
    .await
    .unwrap();
    let request = || {
        let mut request = Request::post(PATH)
            .header(header::AUTHORIZATION, format!("Bearer {admin_token}"))
            .body(Body::from(r#"{"format":"csv"}"#))
            .unwrap();
        request
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::from((Ipv4Addr::LOCALHOST, 3000))));
        request
    };
    let first = tokio::time::timeout(Duration::from_secs(30), router.clone().oneshot(request()))
        .await
        .unwrap()
        .unwrap();
    let second = tokio::time::timeout(Duration::from_secs(30), router.clone().oneshot(request()))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first.status(), StatusCode::OK);
    assert_eq!(second.status(), StatusCode::OK);
    assert_eq!(slots.available_permits(), 0);
    let busy = tokio::time::timeout(Duration::from_secs(30), router.oneshot(request()))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(busy.status(), StatusCode::TOO_MANY_REQUESTS);
    let bytes = tokio::time::timeout(
        Duration::from_secs(30),
        axum::body::to_bytes(busy.into_body(), 4096),
    )
    .await
    .unwrap()
    .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["reason"], "HTTP_MISSING_EXPORT_BUSY");
    drop((first, second));
}
