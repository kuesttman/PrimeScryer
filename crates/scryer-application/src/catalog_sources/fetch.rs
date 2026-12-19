//! Reading a source list by URL (DOMAIN-MODEL sections 10 and 13).
//!
//! [`CatalogListFetcher`] is the port: it opens the list at a source URL and
//! hands back a [`CatalogListBody`] read in chunks, so a sync never holds the
//! whole list. [`HttpCatalogListFetcher`] is the adapter over the upstream
//! HTTP client:
//! - only public destinations (`prepare_untrusted_public_http_target`), each
//!   one resolved, checked and pinned before it is contacted;
//! - redirects followed by hand, at most three, each `Location` checked and
//!   its destination validated again before the next hop;
//! - a bare `GET`: no cookie, no credential header, no `If-None-Match` or
//!   `If-Modified-Since`, and nothing of the response is kept;
//! - the body counted while it is read, refused past the byte limit;
//! - a deadline on the answer, on each chunk and on the whole fetch.
//!
//! A transport failure becomes a reason code once, here, from the typed
//! surface (`OutboundDestinationError`, `reqwest::Error::is_*`, the status),
//! and is never formatted with its causes nor logged. No URL, nor any part of
//! a `Location`, ever reaches a log, an error or a value this module returns.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use scryer_outbound_http::OutboundDestinationError;
use tokio::time::Instant;

use super::refusal::{self, CatalogRefusal};
use super::secrets::SourceUrl;

/// Most bytes a sync reads from a source URL (512 MiB).
pub const MAX_LIST_BYTES: u64 = 512 * 1024 * 1024;
/// Most redirects a fetch follows.
pub const MAX_REDIRECTS: usize = 3;
/// Label the outbound helpers attach to their own errors. Those errors are
/// classified here and never shown.
const LABEL: &str = "catalog source";

/// Bounds of one fetch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FetchLimits {
    /// Most body bytes read (decoded), counted chunk by chunk.
    pub max_body_bytes: u64,
    /// Longest wait for the answer of one hop.
    pub response_timeout: Duration,
    /// Longest wait for the next chunk of the body.
    pub idle_timeout: Duration,
    /// Longest the whole fetch may take, redirects and body included.
    pub total_timeout: Duration,
}

impl Default for FetchLimits {
    fn default() -> Self {
        Self {
            max_body_bytes: MAX_LIST_BYTES,
            response_timeout: Duration::from_secs(60),
            idle_timeout: Duration::from_secs(60),
            total_timeout: Duration::from_secs(30 * 60),
        }
    }
}

/// Opens the list at a source URL.
#[async_trait]
pub trait CatalogListFetcher: Send + Sync {
    /// Contacts the source and returns its body once a success status is
    /// answered. Every refusal names a code of the area.
    async fn open(&self, url: &SourceUrl) -> Result<Box<dyn CatalogListBody>, CatalogRefusal>;
}

/// The body of a list, read chunk by chunk.
#[async_trait]
pub trait CatalogListBody: Send {
    /// The next chunk, or `None` at the end of the body.
    async fn next_chunk(&mut self) -> Result<Option<Vec<u8>>, CatalogRefusal>;
}

/// Turns a URL into a client pinned to its validated destination.
#[async_trait]
trait DestinationGuard: Send + Sync {
    async fn client_for(
        &self,
        url: &reqwest::Url,
    ) -> Result<reqwest::Client, OutboundDestinationError>;
}

/// The production guard: public destinations only, resolved and pinned.
struct PublicDestinationGuard;

#[async_trait]
impl DestinationGuard for PublicDestinationGuard {
    async fn client_for(
        &self,
        url: &reqwest::Url,
    ) -> Result<reqwest::Client, OutboundDestinationError> {
        scryer_outbound_http::prepare_untrusted_public_http_target_from_url(url.clone(), LABEL)
            .await
            .map(|target| target.client().clone())
    }
}

/// The list fetcher over the upstream HTTP client.
pub struct HttpCatalogListFetcher {
    limits: FetchLimits,
    guard: Arc<dyn DestinationGuard>,
}

impl fmt::Debug for HttpCatalogListFetcher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpCatalogListFetcher")
            .field("limits", &self.limits)
            .finish_non_exhaustive()
    }
}

impl Default for HttpCatalogListFetcher {
    fn default() -> Self {
        Self::new()
    }
}

impl HttpCatalogListFetcher {
    /// A fetcher with the default limits.
    pub fn new() -> Self {
        Self::with_limits(FetchLimits::default())
    }

    /// A fetcher with explicit limits. Destinations are always public.
    pub fn with_limits(limits: FetchLimits) -> Self {
        Self {
            limits,
            guard: Arc::new(PublicDestinationGuard),
        }
    }

    /// A fetcher whose destinations go through `guard`; tests only.
    #[cfg(test)]
    fn with_guard(limits: FetchLimits, guard: Arc<dyn DestinationGuard>) -> Self {
        Self { limits, guard }
    }
}

/// Which hop a destination refusal is about.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Hop {
    /// The configured URL.
    First,
    /// A redirect target.
    Redirect,
}

/// The code of a destination the outbound helpers refused. On a redirect,
/// a target the source may not use is `CATALOG_SOURCE_REDIRECT_INVALID`.
fn destination_refusal(error: &OutboundDestinationError, hop: Hop) -> CatalogRefusal {
    use OutboundDestinationError as Error;
    let reason = match (error, hop) {
        (Error::ResolveFailed { .. } | Error::NoResolvedAddresses { .. }, _) => {
            refusal::DESTINATION_UNRESOLVED
        }
        (Error::ClientBuild { .. } | Error::TrustBundle { .. }, _) => refusal::FETCH_FAILED,
        (_, Hop::Redirect) => refusal::REDIRECT_INVALID,
        (Error::ForbiddenAddress { .. }, Hop::First) => refusal::DESTINATION_PRIVATE,
        (Error::BlockedLinkLocalOrMetadata { .. }, Hop::First) => refusal::DESTINATION_BLOCKED,
        (Error::UnsupportedScheme { .. }, Hop::First) => refusal::URL_SCHEME_UNSUPPORTED,
        (Error::EmbeddedCredentials { .. }, Hop::First) => refusal::URL_EMBEDDED_CREDENTIALS,
        (Error::InvalidUrl { .. } | Error::MissingHost { .. }, Hop::First) => refusal::URL_INVALID,
    };
    CatalogRefusal::new(reason)
}

/// Where a transport failure happened.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Sending the request and waiting for the answer.
    Answer,
    /// Reading the body of a success answer.
    Body,
}

/// The one classification of a transport failure, from its typed surface:
/// a timeout is `CATALOG_SOURCE_FETCH_TIMEOUT`; any other failure while the
/// body of a success answer streams (the connection closed early, a body
/// shorter than declared, a compressed body that does not decode) ends the
/// list before it is complete, `CATALOG_SOURCE_TRUNCATED`; anything else is
/// `CATALOG_SOURCE_FETCH_FAILED`. The error is never formatted.
fn transport_refusal(error: &reqwest::Error, phase: Phase) -> CatalogRefusal {
    let reason = if error.is_timeout() {
        refusal::FETCH_TIMEOUT
    } else if phase == Phase::Body {
        refusal::TRUNCATED
    } else {
        refusal::FETCH_FAILED
    };
    CatalogRefusal::new(reason)
}

/// The next hop of a redirect: the `Location`, resolved against the current
/// URL, must be an absolute `http` or `https` URL with a host and no user
/// information. Nothing of it is ever logged or returned.
fn redirect_target(
    current: &reqwest::Url,
    location: Option<&reqwest::header::HeaderValue>,
) -> Result<reqwest::Url, CatalogRefusal> {
    let invalid = || CatalogRefusal::new(refusal::REDIRECT_INVALID);
    let location = location
        .and_then(|value| value.to_str().ok())
        .ok_or_else(invalid)?;
    let next = current.join(location).map_err(|_| invalid())?;
    scryer_outbound_http::validate_untrusted_public_http_url(next.as_str(), LABEL)
        .map_err(|error| destination_refusal(&error, Hop::Redirect))
}

/// Time left before `deadline`, or the timeout refusal when none is.
fn remaining(deadline: Instant) -> Result<Duration, CatalogRefusal> {
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        Err(CatalogRefusal::new(refusal::FETCH_TIMEOUT))
    } else {
        Ok(left)
    }
}

#[async_trait]
impl CatalogListFetcher for HttpCatalogListFetcher {
    async fn open(&self, url: &SourceUrl) -> Result<Box<dyn CatalogListBody>, CatalogRefusal> {
        let deadline = Instant::now() + self.limits.total_timeout;
        let mut current =
            scryer_outbound_http::validate_untrusted_public_http_url(url.expose_raw(), LABEL)
                .map_err(|error| destination_refusal(&error, Hop::First))?;
        let mut redirects = 0usize;
        loop {
            let hop = if redirects == 0 {
                Hop::First
            } else {
                Hop::Redirect
            };
            let client = self
                .guard
                .client_for(&current)
                .await
                .map_err(|error| destination_refusal(&error, hop))?;
            // A bare GET: the client keeps no cookies and sends no
            // credential or conditional header.
            let request = client.get(current.clone()).timeout(remaining(deadline)?);
            let wait = self.limits.response_timeout.min(remaining(deadline)?);
            let response = match tokio::time::timeout(wait, request.send()).await {
                Err(_) => return Err(CatalogRefusal::new(refusal::FETCH_TIMEOUT)),
                Ok(Err(error)) => return Err(transport_refusal(&error, Phase::Answer)),
                Ok(Ok(response)) => response,
            };
            let status = response.status();
            if status.is_redirection() {
                if redirects >= MAX_REDIRECTS {
                    return Err(CatalogRefusal::new(refusal::REDIRECT_LIMIT_EXCEEDED));
                }
                current =
                    redirect_target(&current, response.headers().get(reqwest::header::LOCATION))?;
                redirects += 1;
                continue;
            }
            if !status.is_success() {
                return Err(CatalogRefusal::new(refusal::FETCH_FAILED).with_status(status.as_u16()));
            }
            if response
                .content_length()
                .is_some_and(|length| length > self.limits.max_body_bytes)
            {
                return Err(CatalogRefusal::new(refusal::BODY_TOO_LARGE));
            }
            return Ok(Box::new(HttpListBody {
                response,
                read: 0,
                limits: self.limits,
                deadline,
            }));
        }
    }
}

/// A success answer's body, counted while it is read.
struct HttpListBody {
    response: reqwest::Response,
    read: u64,
    limits: FetchLimits,
    deadline: Instant,
}

#[async_trait]
impl CatalogListBody for HttpListBody {
    async fn next_chunk(&mut self) -> Result<Option<Vec<u8>>, CatalogRefusal> {
        let wait = self.limits.idle_timeout.min(remaining(self.deadline)?);
        let chunk = match tokio::time::timeout(wait, self.response.chunk()).await {
            Err(_) => return Err(CatalogRefusal::new(refusal::FETCH_TIMEOUT)),
            Ok(Err(error)) => return Err(transport_refusal(&error, Phase::Body)),
            Ok(Ok(None)) => return Ok(None),
            Ok(Ok(Some(chunk))) => chunk,
        };
        let size = u64::try_from(chunk.len()).unwrap_or(u64::MAX);
        self.read = self.read.saturating_add(size);
        if self.read > self.limits.max_body_bytes {
            return Err(CatalogRefusal::new(refusal::BODY_TOO_LARGE));
        }
        Ok(Some(chunk.to_vec()))
    }
}

/// An uploaded list already in memory, handed over in one chunk.
pub struct UploadedListBody {
    bytes: Option<Vec<u8>>,
}

impl UploadedListBody {
    /// The body of an upload.
    pub fn new(bytes: Vec<u8>) -> Self {
        Self { bytes: Some(bytes) }
    }
}

impl fmt::Debug for UploadedListBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UploadedListBody")
            .field("bytes", &self.bytes.as_ref().map_or(0, Vec::len))
            .finish()
    }
}

#[async_trait]
impl CatalogListBody for UploadedListBody {
    async fn next_chunk(&mut self) -> Result<Option<Vec<u8>>, CatalogRefusal> {
        Ok(self.bytes.take())
    }
}

#[cfg(test)]
#[path = "fetch_tests.rs"]
mod tests;
