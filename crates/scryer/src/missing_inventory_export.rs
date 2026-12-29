use std::{io, net::SocketAddr, sync::Arc, time::Duration};

use axum::Json;
use axum::body::{Body, Bytes};
use axum::extract::{ConnectInfo, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use futures_util::{StreamExt, stream};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use scryer_application::error_reasons::authorization::LIBRARY_ACCESS_DENIED;
use scryer_application::missing_inventory::{ExportEntry, ExportFormat, ExportReader, Filter};
use scryer_application::{AppError, JwtSessionScope};
use serde::Deserialize;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc};
use tokio::time::{Instant, timeout, timeout_at};

use crate::error_reasons::{
    HTTP_MISSING_EXPORT_AUTHENTICATION_REQUIRED as AUTHENTICATION_REQUIRED,
    HTTP_MISSING_EXPORT_BUSY as BUSY, HTTP_MISSING_EXPORT_FAILED as FAILED,
    HTTP_MISSING_EXPORT_REQUEST_INVALID as REQUEST_INVALID,
};
use crate::middleware::{AuthState, resolve_actor};

pub(crate) const PATH: &str = "/api/missing-inventory/export";
const SEND_TIMEOUT: Duration = Duration::from_secs(30);
const EXPORT_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const URN_ENCODE: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~');

#[cfg(test)]
#[path = "missing_inventory_export_tests.rs"]
mod tests;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    format: ExportFormat,
    #[serde(default)]
    filter: Filter,
}

pub(crate) fn export_slots() -> Arc<Semaphore> {
    Arc::new(Semaphore::new(2))
}

pub(crate) async fn handler(
    State((state, slots)): State<(AuthState, Arc<Semaphore>)>,
    headers: HeaderMap,
    ConnectInfo(remote_addr): ConnectInfo<SocketAddr>,
    body: Bytes,
) -> Response {
    let Ok(Some(actor)) = resolve_actor(&state, &headers, Some(remote_addr)).await else {
        return authentication_required();
    };
    if actor.token_claims.session_scope != JwtSessionScope::Full {
        return authentication_required();
    }
    let Ok(Request { format, filter }) = serde_json::from_slice(&body) else {
        return refusal(
            StatusCode::BAD_REQUEST,
            REQUEST_INVALID,
            "Invalid missing inventory export request",
        );
    };
    let Ok(permit) = slots.try_acquire_owned() else {
        return refusal(
            StatusCode::TOO_MANY_REQUESTS,
            BUSY,
            "Both missing inventory export slots are in use",
        );
    };
    let deadline = Instant::now() + EXPORT_TIMEOUT;
    // Initial failures still have an HTTP status and a coded body.
    let (first, reader) = match timeout_at(deadline, async {
        let mut reader = state
            .app
            .missing_inventory_export(&actor.user, filter, format)
            .await?;
        let first = reader.next_page().await?;
        Ok((first, reader))
    })
    .await
    {
        Ok(Ok(prepared)) => prepared,
        Ok(Err(AppError::Unauthorized(_) | AppError::UnauthorizedReason { .. })) => {
            return refusal(
                StatusCode::FORBIDDEN,
                LIBRARY_ACCESS_DENIED,
                "You do not have access to this library",
            );
        }
        Ok(Err(error)) => return failed(error),
        Err(_) => {
            return refusal(
                StatusCode::GATEWAY_TIMEOUT,
                FAILED,
                "The missing inventory export timed out",
            );
        }
    };
    let (content_type, disposition) = match format {
        ExportFormat::M3u => (
            "audio/x-mpegurl; charset=utf-8",
            "attachment; filename=\"primescryer-missing.m3u\"",
        ),
        ExportFormat::Csv => (
            "text/csv; charset=utf-8",
            "attachment; filename=\"primescryer-missing.csv\"",
        ),
    };
    let mut response = export_body(format, first, reader, permit, deadline).into_response();
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    headers.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_static(disposition),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn export_body(
    format: ExportFormat,
    first: Vec<ExportEntry>,
    mut reader: Box<dyn ExportReader>,
    permit: OwnedSemaphorePermit,
    deadline: Instant,
) -> Body {
    let (send, receive) = mpsc::channel(1);
    let producer = tokio::spawn(async move {
        let result = tokio::select! {
            biased;
            _ = send.closed() => Err(io::Error::new(io::ErrorKind::BrokenPipe, FAILED)),
            _ = tokio::time::sleep_until(deadline) => Err(export_timeout()),
            result = produce(format, first, reader.as_mut(), &send) => result,
        };
        drop(reader);
        drop(permit);
        result
    });
    let chunks = stream::unfold(receive, |mut receive| async move {
        receive.recv().await.map(|bytes| (Ok(bytes), receive))
    });
    // The terminal result travels independently of the bounded data buffer.
    // On timeout a full channel must never turn into a successful EOF.
    let end = stream::once(async move {
        match producer.await {
            Ok(Ok(())) => None,
            Ok(Err(error)) => Some(Err(error)),
            Err(error) => {
                tracing::warn!(%error, "missing inventory export producer failed");
                Some(Err(io::Error::other(FAILED)))
            }
        }
    })
    .filter_map(std::future::ready);
    Body::from_stream(chunks.chain(end))
}

async fn produce(
    format: ExportFormat,
    mut entries: Vec<ExportEntry>,
    reader: &mut dyn ExportReader,
    send: &mpsc::Sender<Bytes>,
) -> io::Result<()> {
    let mut first = true;
    loop {
        let chunk = Bytes::from(format_page(format, first, &entries));
        timeout(SEND_TIMEOUT, send.send(chunk))
            .await
            .map_err(|_| export_timeout())?
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, FAILED))?;
        if entries.is_empty() {
            return Ok(());
        }
        first = false;
        entries = reader.next_page().await.map_err(|error| {
            tracing::warn!(%error, "missing inventory export stream failed");
            io::Error::other(FAILED)
        })?;
        if entries.is_empty() {
            return Ok(());
        }
    }
}

fn export_timeout() -> io::Error {
    tracing::warn!("missing inventory export timed out");
    io::Error::new(io::ErrorKind::TimedOut, FAILED)
}

fn authentication_required() -> Response {
    refusal(
        StatusCode::UNAUTHORIZED,
        AUTHENTICATION_REQUIRED,
        "Authentication is required to export missing inventory",
    )
}

fn failed(error: AppError) -> Response {
    tracing::warn!(%error, "missing inventory export failed");
    refusal(
        StatusCode::INTERNAL_SERVER_ERROR,
        FAILED,
        "The missing inventory export failed",
    )
}

fn refusal(status: StatusCode, reason: &'static str, message: &'static str) -> Response {
    (
        status,
        [(header::CACHE_CONTROL, "no-store")],
        Json(serde_json::json!({ "error": message, "reason": reason })),
    )
        .into_response()
}

fn format_page(format: ExportFormat, first: bool, entries: &[ExportEntry]) -> String {
    let mut output = String::new();
    if first {
        output.push_str(match format {
            ExportFormat::M3u => "#EXTM3U\n",
            ExportFormat::Csv => {
                "library,type,title,year,external_ids,season,episode,episode_title,date\r\n"
            }
        });
    }
    for entry in entries {
        let kind = if entry.episode.is_some() {
            "episode"
        } else {
            "movie"
        };
        let year = entry.year.map(|year| year.to_string()).unwrap_or_default();
        let (season, number, episode_title) =
            entry.episode.as_ref().map_or(("", "", ""), |episode| {
                (
                    episode.season.as_str(),
                    episode.number.as_deref().unwrap_or(""),
                    episode.title.as_deref().unwrap_or(""),
                )
            });
        match format {
            ExportFormat::M3u => {
                use std::fmt::Write as _;

                output.push_str("#EXTINF:-1,");
                m3u_label(&mut output, &entry.title);
                if !year.is_empty() {
                    let _ = write!(output, " ({year})");
                }
                if entry.episode.is_some() {
                    output.push_str(" - S");
                    m3u_label(&mut output, season);
                    output.push('E');
                    m3u_label(&mut output, number);
                    if !episode_title.is_empty() {
                        output.push_str(" - ");
                        m3u_label(&mut output, episode_title);
                    }
                }
                let id = utf8_percent_encode(&entry.id, URN_ENCODE);
                let _ = write!(output, "\nurn:primescryer:missing:{kind}:{id}\n");
            }
            ExportFormat::Csv => {
                let ids = entry
                    .external_ids
                    .as_ref()
                    .map(|ids| ids.to_string())
                    .unwrap_or_default();
                let cells = [
                    entry.library.as_str(),
                    kind,
                    &entry.title,
                    &year,
                    &ids,
                    season,
                    number,
                    episode_title,
                    entry.date.as_deref().unwrap_or(""),
                ];
                for (index, cell) in cells.into_iter().enumerate() {
                    if index != 0 {
                        output.push(',');
                    }
                    csv_cell(&mut output, cell);
                }
                output.push_str("\r\n");
            }
        }
    }
    output
}

fn m3u_label(output: &mut String, label: &str) {
    output.extend(label.chars().map(|c| {
        if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') {
            ' '
        } else {
            c
        }
    }));
}

fn csv_cell(output: &mut String, cell: &str) {
    output.push('"');
    let formula = |text: &str| text.starts_with(['=', '+', '-', '@', '\t', '\r']);
    if formula(cell)
        || formula(cell.trim_start_matches(|c: char| c.is_whitespace() || c.is_control()))
    {
        output.push('\'');
    }
    for c in cell.chars() {
        match c {
            '"' => output.push_str("\"\""),
            '\t' | '\r' | '\n' => output.push(c),
            c if c.is_control() => output.push(' '),
            c => output.push(c),
        }
    }
    output.push('"');
}
