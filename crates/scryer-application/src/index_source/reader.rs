//! One bounded look at an index site: robots.txt, then the folder in each
//! known format until one answers. At most four requests, one at a time.
//!
//! Only public addresses are contacted, resolved and pinned by the outbound
//! helper, without proxy or redirect. A human check, a sign-in or a robots.txt
//! exclusion ends the read. No address, page text or transport error leaves
//! this module, only a code.
use std::sync::LazyLock;
use std::time::Duration;

use async_trait::async_trait;
use base64::{Engine, engine::general_purpose::STANDARD};
use regex::Regex;
use reqwest::{Client, Response, StatusCode};
use scryer_outbound_http::{BoundedBodyError, OutboundDestinationError, read_body_bounded};
use serde_json::{Value, json};
use url::Url;

use super::refusal::{
    ADDRESS, CHALLENGE, FORMAT, LOGIN, NOT_FOUND, PASSWORD, PRIVATE_ADDRESS, RATE_LIMITED,
    REDIRECT, ROBOTS, SITE_ERROR, TIMEOUT, TOO_LARGE, UNREACHABLE,
};
use super::robots::Robots;
use super::{Reader, Secret};

pub(super) const LABEL: &str = "index site";
/// Covers name resolution and every request.
const DEADLINE: Duration = Duration::from_secs(30);
const MAX_BODY: usize = 4 * 1024 * 1024;

// Bhadoo 1.x puts these around the reversed base64 of its answer.
const SEALED_PREFIX: &str = "Y29kZWlzcHJvdGVjdGVk";
const SEALED_SUFFIX: &str = "YmFzZTY0aXNleGNsdWRlZA==";

pub(super) struct PublicReader;

#[async_trait]
impl Reader for PublicReader {
    async fn read(&self, base: &Url, password: Option<&Secret>) -> Result<usize, &'static str> {
        tokio::time::timeout(DEADLINE, async {
            let target = scryer_outbound_http::prepare_untrusted_public_http_target_from_url(
                base.clone(),
                LABEL,
            )
            .await
            .map_err(|error| destination(&error))?;
            read(target.client(), target.url(), password).await
        })
        .await
        .unwrap_or(Err(TIMEOUT))
    }
}

fn destination(error: &OutboundDestinationError) -> &'static str {
    match error {
        OutboundDestinationError::ForbiddenAddress { .. }
        | OutboundDestinationError::BlockedLinkLocalOrMetadata { .. } => PRIVATE_ADDRESS,
        OutboundDestinationError::InvalidUrl { .. }
        | OutboundDestinationError::UnsupportedScheme { .. }
        | OutboundDestinationError::MissingHost { .. }
        | OutboundDestinationError::EmbeddedCredentials { .. } => ADDRESS,
        _ => UNREACHABLE,
    }
}

fn transport(error: &reqwest::Error) -> &'static str {
    if error.is_timeout() {
        TIMEOUT
    } else {
        UNREACHABLE
    }
}

#[derive(Clone, Copy)]
enum Format {
    /// GoIndex, GDI 2.x and GDIndex.
    Json,
    /// goindex-extended, G-Index and Bhadoo 1.x.
    Form,
    /// Directory pages of nginx, Apache, lighttpd and `http.server`.
    Html,
}

pub(super) async fn read(
    client: &Client,
    base: &Url,
    password: Option<&Secret>,
) -> Result<usize, &'static str> {
    let robots = base.join("/robots.txt").map_err(|_| ADDRESS)?;
    let (status, body) = send(client.get(robots)).await?;
    // RFC 9309: an absent file allows everything, a failing server nothing.
    if status.is_server_error() {
        return Err(SITE_ERROR);
    }
    if status.is_success() && !Robots::parse(&String::from_utf8_lossy(&body)).allows(base) {
        return Err(ROBOTS);
    }
    let password = password.map_or("", |secret| secret.0.as_str());
    let mut failure = FORMAT;
    for format in [Format::Json, Format::Form, Format::Html] {
        let request = match format {
            Format::Json => client.post(base.clone()).json(&json!({
                "id": "", "type": "folder", "password": password,
                "page_token": "", "page_index": 0,
            })),
            Format::Form => client
                .post(base.clone())
                .header(
                    reqwest::header::CONTENT_TYPE,
                    "application/x-www-form-urlencoded",
                )
                .body(
                    url::form_urlencoded::Serializer::new(String::new())
                        .append_pair("password", password)
                        .append_pair("page_token", "")
                        .append_pair("page_index", "0")
                        .finish(),
                ),
            Format::Html => client.get(base.clone()),
        };
        let (status, body) = send(request).await?;
        let base = base.clone();
        let outcome = tokio::task::spawn_blocking(move || listing(&base, status, &body))
            .await
            .map_err(|_| FORMAT)?;
        match outcome {
            Ok(items) => return Ok(items),
            // The site understood the request, or wants someone to step in.
            Err(code @ (PASSWORD | CHALLENGE | LOGIN | RATE_LIMITED)) => return Err(code),
            // Another format may still fit. A plain answer such as "not found"
            // says more than "unknown format".
            Err(FORMAT) => {}
            Err(code) => failure = code,
        }
    }
    Err(failure)
}

async fn send(request: reqwest::RequestBuilder) -> Result<(StatusCode, Vec<u8>), &'static str> {
    let response = request.send().await.map_err(|error| transport(&error))?;
    let status = response.status();
    if declares_challenge(&response) {
        return Err(CHALLENGE);
    }
    if status.is_redirection() {
        return Err(REDIRECT);
    }
    if status == StatusCode::TOO_MANY_REQUESTS {
        return Err(RATE_LIMITED);
    }
    match read_body_bounded(response, MAX_BODY).await {
        Ok(body) => Ok((status, body)),
        Err(BoundedBodyError::TooLarge { .. }) => Err(TOO_LARGE),
        Err(BoundedBodyError::Read(error)) => Err(transport(&error)),
    }
}

/// Cloudflare and GDI 2.x announce their checks in a header.
fn declares_challenge(response: &Response) -> bool {
    let headers = response.headers();
    headers
        .get("cf-mitigated")
        .is_some_and(|value| value == "challenge")
        || headers.contains_key("x-gdi-check")
}

fn listing(base: &Url, status: StatusCode, body: &[u8]) -> Result<usize, &'static str> {
    let text = String::from_utf8_lossy(body);
    if status.is_success() {
        // Some file servers answer a POST with the directory page.
        let found = serde_json::from_str(&text)
            .ok()
            .or_else(|| unseal(&text))
            .map(|value| entries(&value))
            .or_else(|| links(base, &text).map(Ok));
        if let Some(outcome) = found {
            return outcome;
        }
    }
    // A file may be called "Captcha", so a listing is recognized first.
    if let Some(wall) = wall(&text) {
        return Err(wall);
    }
    Err(match status {
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => LOGIN,
        StatusCode::NOT_FOUND | StatusCode::GONE => NOT_FOUND,
        // Plain file servers refuse POST this way.
        StatusCode::METHOD_NOT_ALLOWED | StatusCode::NOT_IMPLEMENTED => FORMAT,
        status if status.is_server_error() => SITE_ERROR,
        _ => FORMAT,
    })
}

/// The only place that reads the words of a page: a human check or a sign-in
/// form has no other mark when the site answers 200.
fn wall(page: &str) -> Option<&'static str> {
    let page = page.to_ascii_lowercase();
    let has = |marks: &[&str]| marks.iter().any(|mark| page.contains(mark));
    if has(&[
        "captcha",
        "cf-chl",
        "challenge-platform",
        "just a moment",
        "turnstile",
        "verify you are human",
        "checking your browser",
    ]) {
        Some(CHALLENGE)
    } else if has(&["type=\"password\"", "type='password'", "type=password"]) {
        Some(LOGIN)
    } else {
        None
    }
}

fn unseal(text: &str) -> Option<Value> {
    let middle = text
        .trim()
        .strip_prefix(SEALED_PREFIX)?
        .strip_suffix(SEALED_SUFFIX)?;
    let plain: String = middle.chars().rev().collect();
    serde_json::from_slice(&STANDARD.decode(plain).ok()?).ok()
}

fn entries(answer: &Value) -> Result<usize, &'static str> {
    // GDIndex answers `null` for a folder that does not exist.
    if answer.is_null() {
        return Err(NOT_FOUND);
    }
    for error in [&answer["error"], &answer["data"]["error"]] {
        if error.is_null() {
            continue;
        }
        if wall(&error.to_string()) == Some(CHALLENGE) {
            return Err(CHALLENGE);
        }
        let code = error["code"]
            .as_u64()
            .or_else(|| error["code"].as_str()?.parse().ok());
        return Err(match code {
            Some(401) => PASSWORD,
            Some(403 | 429) => RATE_LIMITED,
            Some(404) => NOT_FOUND,
            _ => SITE_ERROR,
        });
    }
    answer["data"]["files"]
        .as_array()
        .or_else(|| answer["files"].as_array())
        .map(Vec::len)
        .ok_or(FORMAT)
}

/// Direct children linked from a directory page. `None` when the page is not
/// one, so a site that draws its list in the browser is not an empty folder.
fn links(base: &Url, page: &str) -> Option<usize> {
    static MARK: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)index of |directory listing for |parent directory|href=["']\.\./?["']"#)
            .expect("directory mark pattern")
    });
    static LINK: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?is)<a\s[^>]*?href\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+))"#)
            .expect("link pattern")
    });
    if !MARK.is_match(page) {
        return None;
    }
    Some(
        LINK.captures_iter(page)
            .filter_map(|link| {
                let link = link.get(1).or(link.get(2)).or(link.get(3))?;
                base.join(link.as_str().trim()).ok()
            })
            .filter(|url| {
                // Column sorting, the folder above and other sites are not
                // content.
                url.origin() == base.origin()
                    && url.query().is_none()
                    && url.path().strip_prefix(base.path()).is_some_and(|name| {
                        let name = name.strip_suffix('/').unwrap_or(name);
                        !name.is_empty() && !name.contains('/')
                    })
            })
            .count(),
    )
}
