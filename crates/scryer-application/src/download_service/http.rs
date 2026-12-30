//! Dedicated operator-approved endpoint. Private HTTP is allowed here only.
//! Never pass reqwest or deserializer diagnostics across this boundary.
use reqwest::{Client, StatusCode};
use serde::Deserialize;
use serde_json::Value;

use super::refusal::{CONTRACT, REDIRECT, TIMEOUT, TOO_LARGE, UNREACHABLE};
use super::{Downloads, Failure, Health, Logs, Reply, Request, Secret};

const MAX_BODY: usize = 4 * 1024 * 1024;
const INVALID: Failure = Failure::Local(CONTRACT);

pub(super) use scryer_outbound_http::download_service_client as client;

fn transport(error: reqwest::Error) -> Failure {
    Failure::Local(if error.is_timeout() {
        TIMEOUT
    } else {
        UNREACHABLE
    })
}

pub(super) async fn fetch(
    client: &Client,
    base: &str,
    key: &Secret,
    request: &Request,
) -> Result<Reply, Failure> {
    let get = |path: &str| client.get(format!("{base}/{path}")).bearer_auth(&key.0);
    let query = match request {
        Request::Health => get("health"),
        Request::Scans => get("scans"),
        Request::Downloads { after, limit } => get("downloads")
            .query(&[("after", after)])
            .query(&[("limit", limit)]),
        Request::Logs {
            after,
            level,
            limit,
        } => get("logs")
            .query(&[("after", after)])
            .query(&[("level", level)])
            .query(&[("limit", limit)]),
    };
    let mut response = query.send().await.map_err(transport)?;
    let status = response.status();
    if status.is_redirection() {
        return Err(Failure::Local(REDIRECT));
    }
    if response
        .content_length()
        .is_some_and(|len| len > MAX_BODY as u64)
    {
        return Err(Failure::Local(TOO_LARGE));
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(transport)? {
        if chunk.len() > MAX_BODY - body.len() {
            return Err(Failure::Local(TOO_LARGE));
        }
        body.extend_from_slice(&chunk);
    }
    let key = Secret(key.0.clone());
    let request = request.clone();
    tokio::task::spawn_blocking(move || decode(status, &body, &key, &request))
        .await
        .map_err(|_| INVALID)?
}

fn valid_code(code: &str) -> bool {
    (1..=100).contains(&code.len())
        && code
            .bytes()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_')
}

// Check decoded text, including escaped characters and map keys. A provider
// that accidentally echoes Authorization must never expose it to a reader.
fn echoes(value: &Value, key: &str) -> bool {
    match value {
        Value::String(s) => s.contains(key),
        Value::Array(items) => items.iter().any(|v| echoes(v, key)),
        Value::Object(map) => map.iter().any(|(k, v)| k.contains(key) || echoes(v, key)),
        _ => false,
    }
}

#[derive(Deserialize)]
struct RemoteError {
    code: String,
    #[serde(rename = "message")]
    _message: String,
}

fn decode(
    status: StatusCode,
    body: &[u8],
    key: &Secret,
    request: &Request,
) -> Result<Reply, Failure> {
    let value: Value = serde_json::from_slice(body).map_err(|_| INVALID)?;
    if status != StatusCode::OK {
        if !matches!(status.as_u16(), 400 | 401 | 500 | 503) {
            return Err(INVALID);
        }
        let error: RemoteError = serde_json::from_value(value).map_err(|_| INVALID)?;
        return Err(if valid_code(&error.code) && !error.code.contains(&key.0) {
            Failure::Remote(error.code)
        } else {
            INVALID
        });
    }
    if echoes(&value, &key.0) {
        return Err(INVALID);
    }
    match request {
        Request::Health => {
            let data: Health = serde_json::from_value(value).map_err(|_| INVALID)?;
            let c = &data.checks;
            if ![
                &c.service.code,
                &c.drive.code,
                &c.session.code,
                &c.disk.code,
                &c.inventory.code,
            ]
            .into_iter()
            .all(|code| valid_code(code))
            {
                return Err(INVALID);
            }
            Ok(Reply::Health(data))
        }
        Request::Scans => serde_json::from_value(value)
            .map(Reply::Scans)
            .map_err(|_| INVALID),
        Request::Downloads { limit, .. } => {
            let data: Downloads = serde_json::from_value(value).map_err(|_| INVALID)?;
            if data.in_progress.len() > 500
                || data.queue.items.len() > *limit as usize
                || data.queue.next.as_ref().is_some_and(|v| v.len() > 4096)
            {
                return Err(INVALID);
            }
            Ok(Reply::Downloads(data))
        }
        Request::Logs { limit, .. } => {
            let data: Logs = serde_json::from_value(value).map_err(|_| INVALID)?;
            if data.items.len() > *limit as usize || data.next.len() > 4096 {
                return Err(INVALID);
            }
            Ok(Reply::Logs(data))
        }
    }
}
