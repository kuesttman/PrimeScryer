use std::time::Duration;

use anthropic::transport::{
    AttemptOptions, Body, HttpClient, TransportError,
    http::{HeaderMap, Request, Response, StatusCode, header::RETRY_AFTER},
};
use futures_util::StreamExt;
use scryer_outbound_http::{
    AsyncOutboundHttpError, no_redirect_reqwest_client, parse_retry_after,
    send_reqwest_request_with_cooldown_budget,
};

use crate::{Error, ErrorKind};

pub(super) const MAX_BYTES: usize = 8 * 1024 * 1024;
pub(super) const MAX_EVENT_BYTES: usize = 1024 * 1024;

pub(super) fn failure(status: StatusCode, headers: &HeaderMap) -> Error {
    let kind = match status.as_u16() {
        401 | 403 => ErrorKind::Unauthorized,
        429 => ErrorKind::RateLimited,
        408 | 500..=599 => ErrorKind::Unavailable,
        _ => ErrorKind::Rejected,
    };
    let retry_after = headers
        .get(RETRY_AFTER)
        .and_then(|header| header.to_str().ok())
        .and_then(parse_retry_after)
        .map(|(duration, _)| duration);
    Error {
        kind,
        retry_after,
        stream_error_event: false,
    }
}

/// Both protocols carry credentials and private conversation data. Never replay
/// a completion, including across an HTTP redirect. Dropping the body cancels it.
pub(super) struct Outbound;

impl HttpClient for Outbound {
    async fn send(
        &self,
        request: Request<Body>,
        _: AttemptOptions,
    ) -> Result<Response<Body>, TransportError> {
        let (parts, body) = request.into_parts();
        let request = no_redirect_reqwest_client()
            .request(parts.method, parts.uri.to_string())
            .timeout(Duration::from_secs(180))
            .headers(parts.headers)
            .body(
                body.try_into_bytes()
                    .map_err(|_| TransportError::other("Expected JSON request"))?,
            );
        let response =
            match send_reqwest_request_with_cooldown_budget(request, Some(Duration::ZERO)).await {
                Ok(response) => response,
                Err(AsyncOutboundHttpError::CooldownBudgetExceeded { remaining, .. }) => {
                    let retry = remaining.as_secs() + u64::from(remaining.subsec_nanos() > 0);
                    return Response::builder()
                        .status(StatusCode::TOO_MANY_REQUESTS)
                        .header(RETRY_AFTER, retry)
                        .body(Body::default())
                        .map_err(TransportError::other);
                }
                Err(AsyncOutboundHttpError::Request(_)) => {
                    return Err(TransportError::io("Provider request failed"));
                }
            };
        let mut result = Response::new(Body::default());
        *result.status_mut() = response.status();
        *result.version_mut() = response.version();
        *result.headers_mut() = response.headers().clone();
        let mut remaining = MAX_BYTES;
        *result.body_mut() = Body::from_stream(response.bytes_stream().map(move |chunk| {
            let bytes = chunk.map_err(|_| TransportError::io("Provider stream failed"))?;
            remaining = remaining
                .checked_sub(bytes.len())
                .ok_or_else(|| TransportError::other("Provider response too large"))?;
            Ok::<_, TransportError>(bytes)
        }));
        Ok(result)
    }
}
