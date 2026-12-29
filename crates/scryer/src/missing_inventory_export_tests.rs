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

#[tokio::test]
async fn missing_inventory_export_dropping_body_drops_pending_catalog_read() {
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

    let (started, mut entered) = tokio::sync::oneshot::channel();
    let (dropped, mut finished) = tokio::sync::oneshot::channel();
    let reader = SuspendedRead {
        started: Some(started),
        dropped: Some(dropped),
    };
    let mut body = export_body(ExportFormat::M3u, &[], Box::new(reader)).into_data_stream();
    let first = tokio::time::timeout(Duration::from_secs(30), body.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(first.as_ref(), b"#EXTM3U\n");
    // Poll the next read once to start it, then drop the body as Hyper does.
    assert!(futures_util::FutureExt::now_or_never(body.next()).is_none());
    assert!(entered.try_recv().is_ok());
    assert!(matches!(
        finished.try_recv(),
        Err(tokio::sync::oneshot::error::TryRecvError::Empty)
    ));
    drop(body);
    assert!(finished.try_recv().is_ok());
}

#[tokio::test]
async fn missing_inventory_export_http_requires_privileged_library_access() {
    let ctx = integration_test_common::TestContext::new().await;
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
    let router = Router::new().route(PATH, post(handler)).with_state(auth);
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
}
