//! Receives the list of offers an external program built, as newline-delimited
//! JSON, plain or gzip. Nothing of what was sent is logged or sent back.
use std::io::Write;
use std::net::SocketAddr;
use std::time::Duration;

use axum::Json;
use axum::body::{Body, Bytes};
use axum::extract::{ConnectInfo, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use flate2::write::GzDecoder;
use futures_util::StreamExt;
use scryer_application::error_reasons::authorization::ACTION_PERMISSION_DENIED;
use scryer_application::missing_offers::{MAX_BYTES, OfferSend, SendSummary, refusal};
use scryer_application::{AppError, AppResult, JwtSessionScope, RefusalFactValue};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio::time::timeout;

use crate::middleware::{AuthState, resolve_actor};

pub(crate) const PATH: &str = "/api/missing-offers/publish";
const IDLE_TIMEOUT: Duration = Duration::from_secs(60);
const TOTAL_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// Compressed bytes expanded at a time, so the size limit is checked before a
/// small body can fill the memory.
const GZIP_STEP: usize = 16 * 1024;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Options {
    /// Accept a list with less than half of the stored offers.
    #[serde(default)]
    allow_shrink: bool,
}

enum Encoding {
    Plain,
    Gzip(Box<GzDecoder<Vec<u8>>>),
}

impl Encoding {
    fn from_headers(headers: &HeaderMap) -> Option<Self> {
        match headers
            .get(header::CONTENT_ENCODING)
            .map(HeaderValue::as_bytes)
        {
            None | Some(b"identity") => Some(Self::Plain),
            Some(b"gzip") => Some(Self::Gzip(Box::new(GzDecoder::new(Vec::new())))),
            Some(_) => None,
        }
    }

    fn push(&mut self, bytes: &Bytes, send: &mut OfferSend) -> AppResult<()> {
        let Self::Gzip(decoder) = self else {
            return send.push(bytes);
        };
        for step in bytes.chunks(GZIP_STEP) {
            decoder.write_all(step).map_err(|_| refusal::incomplete())?;
            send.push(decoder.get_ref())?;
            decoder.get_mut().clear();
        }
        Ok(())
    }

    fn finish(self, send: &mut OfferSend) -> AppResult<()> {
        match self {
            Self::Plain => Ok(()),
            Self::Gzip(decoder) => {
                let rest = decoder.finish().map_err(|_| refusal::incomplete())?;
                send.push(&rest)
            }
        }
    }
}

pub(crate) async fn handler(
    Query(options): Query<Options>,
    State(state): State<AuthState>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    body: Body,
) -> Response {
    let mut response = publish(&state, &headers, peer, body, options).await;
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

async fn publish(
    state: &AuthState,
    headers: &HeaderMap,
    peer: SocketAddr,
    body: Body,
    options: Options,
) -> Response {
    let Ok(Some(actor)) = resolve_actor(state, headers, Some(peer)).await else {
        return unauthenticated();
    };
    if actor.token_claims.session_scope != JwtSessionScope::Full
        || !actor.has_required_web_client_proof(state, headers)
    {
        return unauthenticated();
    }
    let send = match state.app.begin_missing_offer_send(&actor.user).await {
        Ok(send) => send,
        Err(error) => return refusal_response(error),
    };
    let length = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok()?.parse::<usize>().ok());
    if length.is_some_and(|length| length > MAX_BYTES) {
        return refusal_response(refusal::too_large());
    }
    let Some(encoding) = Encoding::from_headers(headers) else {
        return refused(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            refusal::FORMAT_UNSUPPORTED,
            Map::new(),
        );
    };
    match timeout(TOTAL_TIMEOUT, receive(send, encoding, body, options)).await {
        Ok(Ok(summary)) => Json(summary).into_response(),
        Ok(Err(error)) => refusal_response(error),
        Err(_) => refusal_response(refusal::incomplete()),
    }
}

fn unauthenticated() -> Response {
    refused(
        StatusCode::UNAUTHORIZED,
        refusal::AUTHENTICATION_REQUIRED,
        Map::new(),
    )
}

async fn receive(
    mut send: OfferSend,
    mut encoding: Encoding,
    body: Body,
    options: Options,
) -> AppResult<SendSummary> {
    let mut stream = body.into_data_stream();
    while let Some(chunk) = timeout(IDLE_TIMEOUT, stream.next())
        .await
        .map_err(|_| refusal::incomplete())?
    {
        let chunk = chunk.map_err(|_| refusal::incomplete())?;
        encoding.push(&chunk, &mut send)?;
    }
    encoding.finish(&mut send)?;
    send.finish(options.allow_shrink).await
}

fn refusal_response(error: AppError) -> Response {
    if matches!(
        error,
        AppError::Unauthorized(_) | AppError::UnauthorizedReason { .. }
    ) {
        return refused(StatusCode::FORBIDDEN, ACTION_PERMISSION_DENIED, Map::new());
    }
    let Some(reason) = error.validation_reason() else {
        tracing::warn!(%error, "storing the list of missing offers failed");
        return refused(
            StatusCode::INTERNAL_SERVER_ERROR,
            refusal::STORAGE_FAILED,
            Map::new(),
        );
    };
    let status = match reason {
        refusal::BUSY => StatusCode::TOO_MANY_REQUESTS,
        refusal::TOO_LARGE => StatusCode::PAYLOAD_TOO_LARGE,
        refusal::SHRINK_REFUSED => StatusCode::CONFLICT,
        _ => StatusCode::BAD_REQUEST,
    };
    let facts = error
        .refusal_facts()
        .iter()
        .filter_map(|fact| match &fact.value {
            RefusalFactValue::Text(value) => {
                Some((fact.key.to_string(), json!(value.parse::<u64>().ok()?)))
            }
            RefusalFactValue::List(_) => None,
        })
        .collect();
    refused(status, reason, facts)
}

fn refused(status: StatusCode, reason: &str, mut body: Map<String, Value>) -> Response {
    body.insert("reason".into(), json!(reason));
    (status, Json(Value::Object(body))).into_response()
}

#[cfg(test)]
#[path = "missing_offers_upload_tests.rs"]
mod tests;
