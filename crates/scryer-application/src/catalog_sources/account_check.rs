//! Only the typed account facts cross this boundary. The request URL,
//! response, provider messages and parse errors stay here.
use std::time::Duration;

use chrono::{DateTime, Utc};
use futures_util::{StreamExt, stream};
use serde::Deserialize;
use serde_json::Value;

use super::accounts::{
    AccountCheck, CatalogSourceAccount, DueAccountCheck, ProviderInfo, ProviderStatus,
};
use super::fetch::CatalogListFetcher;
use super::refusal::{self, CatalogRefusal};
use super::secrets::SourceUrl;
use super::sync_service::SyncPorts;

pub(super) const CHECK_BYTES: usize = 256 * 1024;
const PARALLEL_CHECKS: usize = 4;
const CHECK_TIMEOUT: Duration = Duration::from_secs(15);

pub(super) fn player_url(playlist: &SourceUrl) -> Result<SourceUrl, CatalogRefusal> {
    let unsupported = || CatalogRefusal::new(refusal::ACCOUNT_CHECK_UNSUPPORTED);
    let mut url = url::Url::parse(playlist.expose_raw()).map_err(|_| unsupported())?;
    if !url.path().ends_with("/get.php") {
        return Err(unsupported());
    }
    let mut username = None;
    let mut password = None;
    for (key, value) in url.query_pairs() {
        let field = match key.as_ref() {
            "username" => &mut username,
            "password" => &mut password,
            _ => continue,
        };
        if value.trim().is_empty() || field.replace(value.into_owned()).is_some() {
            return Err(unsupported());
        }
    }
    url.path_segments_mut()
        .map_err(|_| unsupported())?
        .pop()
        .push("player_api.php");
    url.set_fragment(None);
    url.query_pairs_mut()
        .clear()
        .append_pair("username", &username.ok_or_else(unsupported)?)
        .append_pair("password", &password.ok_or_else(unsupported)?);
    SourceUrl::parse(url.as_str())
}

#[derive(Deserialize)]
struct Response {
    user_info: UserInfo,
}

#[derive(Deserialize)]
struct UserInfo {
    auth: Value,
    status: Option<String>,
    exp_date: Option<Value>,
    max_connections: Option<Value>,
    active_cons: Option<Value>,
}

fn number(value: Value) -> Result<i64, ()> {
    match value {
        Value::Number(n) => n.as_i64().ok_or(()),
        Value::String(s) => s.trim().parse().map_err(|_| ()),
        _ => Err(()),
    }
}

fn count(value: Option<Value>) -> Result<Option<i32>, ()> {
    value
        .map(|value| {
            let n = i32::try_from(number(value)?).map_err(|_| ())?;
            (n >= 0).then_some(n).ok_or(())
        })
        .transpose()
}

fn decode(bytes: &[u8]) -> Result<ProviderInfo, ()> {
    let info = serde_json::from_slice::<Response>(bytes)
        .map_err(|_| ())?
        .user_info;
    let authenticated = match info.auth {
        Value::Bool(auth) => auth,
        value => match number(value)? {
            0 => false,
            1 => true,
            _ => return Err(()),
        },
    };
    if authenticated
        && info.status.as_deref().is_none_or(|s| s.trim().is_empty())
        && info.exp_date.is_none()
        && info.max_connections.is_none()
        && info.active_cons.is_none()
    {
        return Err(());
    }
    let status = match info
        .status
        .as_deref()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "expired" => ProviderStatus::Expired,
        _ if !authenticated => ProviderStatus::Blocked,
        "banned" | "disabled" | "blocked" | "suspended" => ProviderStatus::Blocked,
        "active" => ProviderStatus::Active,
        _ => ProviderStatus::Unknown,
    };
    let expires_at = match info.exp_date {
        None => None,
        Some(Value::String(s)) if s.trim().is_empty() => None,
        Some(value) => {
            let seconds = number(value)?;
            // UTC timestamps must also fit the date input and the storage format.
            if !(0..=253_402_300_799).contains(&seconds) {
                return Err(());
            }
            // Zero means no expiry, never 1970.
            (seconds > 0)
                .then(|| DateTime::<Utc>::from_timestamp(seconds, 0).ok_or(()))
                .transpose()?
        }
    };
    Ok(ProviderInfo {
        status,
        expires_at,
        connections: count(info.max_connections)?.filter(|n| *n > 0),
        active: count(info.active_cons)?,
    })
}

pub(super) async fn read_info(
    fetcher: &dyn CatalogListFetcher,
    url: &SourceUrl,
) -> Result<ProviderInfo, CatalogRefusal> {
    tokio::time::timeout(CHECK_TIMEOUT, async {
        let mut body = fetcher.open_check(url).await?;
        let mut bytes = Vec::new();
        while let Some(chunk) = body.next_chunk().await? {
            if chunk.len() > CHECK_BYTES - bytes.len() {
                return Err(CatalogRefusal::new(refusal::BODY_TOO_LARGE));
            }
            bytes.extend_from_slice(&chunk);
        }
        tokio::task::spawn_blocking(move || decode(&bytes))
            .await
            .ok()
            .and_then(Result::ok)
            .ok_or_else(|| CatalogRefusal::new(refusal::ACCOUNT_RESPONSE_INVALID))
    })
    .await
    .map_err(|_| CatalogRefusal::new(refusal::FETCH_TIMEOUT))?
}

pub(super) async fn check_batch(
    ports: &SyncPorts,
    accounts: &[CatalogSourceAccount],
    automatic: bool,
) -> Vec<AccountCheck> {
    let now = ports.clock.now();
    let due = accounts
        .iter()
        .filter_map(|account| {
            if account.kind == super::accounts::AccountKind::File {
                return None;
            }
            if automatic && (!account.enabled || account.url.is_none() || !account.check_due(now)) {
                return None;
            }
            let api = account
                .url
                .as_ref()
                .ok_or_else(|| CatalogRefusal::new(refusal::URL_REQUIRED))
                .and_then(|sealed| ports.cipher.decrypt(sealed))
                .and_then(|url| player_url(&url));
            if automatic
                && matches!(&api, Err(e) if e.reason() == refusal::ACCOUNT_CHECK_UNSUPPORTED)
            {
                return None;
            }
            Some((account.id.clone(), account.url_revision, api))
        })
        .collect::<Vec<_>>();
    run_checks(ports, due).await
}

pub(super) async fn recheck_batch(
    ports: &SyncPorts,
    accounts: Vec<DueAccountCheck>,
) -> Vec<AccountCheck> {
    let due = accounts
        .into_iter()
        .map(|account| {
            let api = ports
                .cipher
                .decrypt(&account.url)
                .and_then(|url| player_url(&url));
            (account.id, account.url_revision, api)
        })
        .collect();
    run_checks(ports, due).await
}

async fn run_checks(
    ports: &SyncPorts,
    due: Vec<(String, i64, Result<SourceUrl, CatalogRefusal>)>,
) -> Vec<AccountCheck> {
    stream::iter(due)
        .map(|(id, url_revision, api)| async move {
            let checked_at = ports.clock.now();
            let result = match api {
                Ok(url) => read_info(ports.fetcher.as_ref(), &url).await,
                Err(error) => Err(error),
            };
            AccountCheck {
                id,
                url_revision,
                checked_at,
                result: result.map_err(CatalogRefusal::reason),
            }
        })
        .buffer_unordered(PARALLEL_CHECKS)
        .collect()
        .await
}
