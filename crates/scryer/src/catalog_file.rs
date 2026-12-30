//! A raw upload, independent of multipart snapshot imports. The blocking
//! parser pulls one chunk at a time, providing backpressure to the HTTP body.
use std::net::SocketAddr;
use std::time::Duration;

use axum::Json;
use axum::body::{Body, BodyDataStream, Bytes};
use axum::extract::{ConnectInfo, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use futures_util::StreamExt;
use scryer_application::JwtSessionScope;
use scryer_application::catalog_sources::fetch::MAX_LIST_BYTES;
use scryer_application::catalog_sources::{CatalogListBody, CatalogRefusal, refusal};
use scryer_application::error_reasons::authorization::ACTION_PERMISSION_DENIED;
use scryer_domain::AppPermission;
use serde_json::json;
use tokio::time::timeout;

use crate::middleware::{AuthState, resolve_actor};

pub(crate) const PATH: &str = "/api/catalog-sources/analyze-m3u";
const IDLE_TIMEOUT: Duration = Duration::from_secs(60);
const TOTAL_TIMEOUT: Duration = Duration::from_secs(30 * 60);

struct Upload {
    stream: BodyDataStream,
    remaining: Option<u64>,
    buffered: Bytes,
}

impl Upload {
    fn new(body: Body, remaining: Option<u64>) -> Self {
        Self {
            stream: body.into_data_stream(),
            remaining,
            buffered: Bytes::new(),
        }
    }
}

#[async_graphql::async_trait::async_trait]
impl CatalogListBody for Upload {
    async fn next_chunk(&mut self) -> Result<Option<Vec<u8>>, CatalogRefusal> {
        let interrupted = || CatalogRefusal::new(refusal::FILE_UPLOAD_INTERRUPTED);
        if self.buffered.is_empty() {
            self.buffered = match timeout(IDLE_TIMEOUT, self.stream.next()).await {
                Ok(Some(Ok(bytes))) => bytes,
                Ok(None) if self.remaining.unwrap_or_default() == 0 => return Ok(None),
                _ => return Err(interrupted()),
            };
            if let Some(remaining) = &mut self.remaining {
                *remaining = remaining
                    .checked_sub(self.buffered.len() as u64)
                    .ok_or_else(interrupted)?;
            }
        }
        let size = self.buffered.len().min(64 * 1024);
        Ok(Some(self.buffered.split_to(size).to_vec()))
    }
}

fn refused(status: StatusCode, reason: &'static str) -> Response {
    (status, Json(json!({ "reason": reason }))).into_response()
}

pub(crate) async fn handler(
    State(state): State<AuthState>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    body: Body,
) -> Response {
    let mut response = analyze(&state, headers, peer, body).await;
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    response
}

async fn analyze(state: &AuthState, headers: HeaderMap, peer: SocketAddr, body: Body) -> Response {
    let Ok(Some(actor)) = resolve_actor(state, &headers, Some(peer)).await else {
        return refused(
            StatusCode::UNAUTHORIZED,
            refusal::FILE_AUTHENTICATION_REQUIRED,
        );
    };
    if actor.token_claims.session_scope != JwtSessionScope::Full
        || !actor.has_required_web_client_proof(state, &headers)
    {
        return refused(
            StatusCode::UNAUTHORIZED,
            refusal::FILE_AUTHENTICATION_REQUIRED,
        );
    }
    if state
        .app
        .require_app_permission(&actor.user, AppPermission::ManageCatalogSettings)
        .await
        .is_err()
    {
        return refused(StatusCode::FORBIDDEN, ACTION_PERMISSION_DENIED);
    }
    let Some(runtime) = state.app.catalog_sources() else {
        return refused(StatusCode::SERVICE_UNAVAILABLE, refusal::NOT_FOUND);
    };
    let remaining = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok()?.parse::<u64>().ok());
    if remaining.is_some_and(|size| size > MAX_LIST_BYTES) {
        return refused(StatusCode::PAYLOAD_TOO_LARGE, refusal::FILE_TOO_LARGE);
    }
    let upload = Upload::new(body, remaining);
    match timeout(
        TOTAL_TIMEOUT,
        runtime.files.analyze(&actor.user.id, Box::new(upload)),
    )
    .await
    {
        Ok(Ok(summary)) => Json(summary).into_response(),
        Ok(Err(error)) => {
            let status = match error.reason() {
                refusal::FILE_UPLOAD_INTERRUPTED => StatusCode::REQUEST_TIMEOUT,
                refusal::FILE_ANALYSIS_BUSY => StatusCode::TOO_MANY_REQUESTS,
                refusal::FILE_TOO_LARGE => StatusCode::PAYLOAD_TOO_LARGE,
                _ => StatusCode::BAD_REQUEST,
            };
            (
                status,
                Json(json!({ "reason": error.reason(), "line": error.line() })),
            )
                .into_response()
        }
        Err(_) => refused(
            StatusCode::REQUEST_TIMEOUT,
            refusal::FILE_UPLOAD_INTERRUPTED,
        ),
    }
}

#[cfg(test)]
#[path = "catalog_file_tests.rs"]
mod tests;
