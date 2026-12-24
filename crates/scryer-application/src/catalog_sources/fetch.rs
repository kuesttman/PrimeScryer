//! Reading a source list by URL (DOMAIN-MODEL sections 10 and 13).
//!
//! [`CatalogListFetcher`] is the port: it opens the list at a source URL and
//! hands back a [`CatalogListBody`] read in chunks, so a sync never holds the
//! whole list. [`HttpCatalogListFetcher`] is the adapter over the upstream
//! HTTP client:
//! - only globally routable unicast destinations (`is_public_ip`, which
//!   judges an IPv4-mapped IPv6 address as its IPv4 address), each one
//!   resolved within the fetch deadline, checked and pinned before it is
//!   contacted, by a client that connects directly and never through a proxy;
//! - redirects (301, 302, 303, 307 and 308 with a usable `Location`) followed
//!   by hand, at most three, each target validated again before the next
//!   hop; any other non-2xx answer is a failure with its status as a fact;
//! - a bare `GET`: no cookie, no credential header, no `If-None-Match` or
//!   `If-Modified-Since`, and nothing of the response is kept;
//! - the body counted while it is read, refused past the byte limit;
//! - a deadline on the answer, on each chunk and on the whole fetch.
//!
//! A transport failure becomes a reason code once, here, from the typed
//! surface (`OutboundDestinationError`, `GuardFailure`,
//! `reqwest::Error::is_*`, the status),
//! and is never formatted with its causes nor logged. No URL, nor any part of
//! a `Location`, ever reaches a log, an error or a value this module returns.

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use scryer_outbound_http::OutboundDestinationError;
use tokio::time::Instant;

use super::refusal::{self, CatalogRefusal};
use super::secrets::SourceUrl;

/// Most bytes a sync reads from a source URL (512 MiB).
pub const MAX_LIST_BYTES: u64 = 512 * 1024 * 1024;
/// Most bytes an uploaded list may hold (64 MiB). The sync service refuses
/// a larger upload before it claims a snapshot; this is its own cap, not the
/// GraphQL endpoint's, which does not bound a multipart request.
pub const MAX_UPLOAD_BYTES: u64 = 64 * 1024 * 1024;
/// Bytes an uploaded list hands to the reader at a time.
const UPLOAD_CHUNK_BYTES: usize = 64 * 1024;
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

/// Resolves a host name to the addresses a fetch would contact.
#[async_trait]
trait HostResolver: Send + Sync {
    async fn resolve(&self, host: &str, port: u16) -> std::io::Result<Vec<SocketAddr>>;
}

/// The system resolver.
struct SystemResolver;

#[async_trait]
impl HostResolver for SystemResolver {
    async fn resolve(&self, host: &str, port: u16) -> std::io::Result<Vec<SocketAddr>> {
        tokio::net::lookup_host((host, port))
            .await
            .map(Iterator::collect)
    }
}

/// Which resolved addresses a fetch may contact.
trait AddressPolicy: Send + Sync {
    fn allows(&self, address: SocketAddr) -> bool;
}

/// The production policy: globally routable unicast addresses only.
struct PublicAddresses;

impl AddressPolicy for PublicAddresses {
    fn allows(&self, address: SocketAddr) -> bool {
        is_public_ip(address.ip())
    }
}

/// Whether `ip` is a globally routable unicast address. An IPv4 address
/// mapped into IPv6 is judged as the IPv4 address it carries.
///
/// IPv4 refuses this network (0/8), private space (10/8, 172.16/12,
/// 192.168/16), shared address space (100.64/10, which holds cloud metadata
/// endpoints such as 100.100.100.200), loopback, link-local (169.254/16),
/// IETF protocol assignments (192.0.0/24), documentation, benchmarking
/// (198.18/15), multicast, reserved space (240/4) and broadcast.
///
/// IPv6 allows global unicast (2000::/3) only, without the IETF protocol
/// assignments (2001::/23, Teredo included), documentation (2001:db8::/32,
/// 3fff::/20) and 6to4 (2002::/16), which embeds an IPv4 address of any kind.
/// Everything outside 2000::/3 (loopback, unspecified, IPv4-compatible,
/// NAT64, unique local, link-local, multicast) is refused.
fn is_public_ip(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(ip) => is_public_ipv4(ip),
        IpAddr::V6(ip) => is_public_ipv6(ip),
    }
}

fn is_public_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    let this_network = a == 0;
    let shared = a == 100 && b & 0xC0 == 64;
    let protocol_assignments = a == 192 && b == 0 && c == 0;
    let benchmarking = a == 198 && b & 0xFE == 18;
    // 224/4 multicast, 240/4 reserved and the broadcast address.
    let multicast_or_reserved = a >= 224;
    !(this_network
        || ip.is_private()
        || shared
        || ip.is_loopback()
        || ip.is_link_local()
        || protocol_assignments
        || ip.is_documentation()
        || benchmarking
        || multicast_or_reserved)
}

fn is_public_ipv6(ip: Ipv6Addr) -> bool {
    let [s0, s1, _, _, _, _, _, _] = ip.segments();
    let global_unicast = s0 & 0xE000 == 0x2000;
    let protocol_assignments = s0 == 0x2001 && s1 & 0xFE00 == 0;
    let documentation = (s0 == 0x2001 && s1 == 0x0DB8) || (s0 == 0x3FFF && s1 & 0xF000 == 0);
    let six_to_four = s0 == 0x2002;
    global_unicast && !protocol_assignments && !documentation && !six_to_four
}

/// Loopback IPv4 on the fixture ports, and what the production policy
/// allows. Fixture servers listen on 127.0.0.1 only; an IPv4-mapped or IPv6
/// loopback address is still judged by the production policy.
#[cfg(any(test, feature = "test-support"))]
struct FixturePorts(Vec<u16>);

#[cfg(any(test, feature = "test-support"))]
impl AddressPolicy for FixturePorts {
    fn allows(&self, address: SocketAddr) -> bool {
        let fixture = matches!(address.ip(), IpAddr::V4(ip) if ip.is_loopback())
            && self.0.contains(&address.port());
        fixture || PublicAddresses.allows(address)
    }
}

/// Why a destination may not be contacted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GuardFailure {
    /// An address the policy refuses.
    Forbidden,
    /// The host did not resolve, or resolved to nothing.
    Unresolved,
    /// No host or port to contact.
    Invalid,
    /// The pinned client could not be built.
    Build,
}

/// Resolves a destination, checks every address it resolves to and pins
/// the client to exactly those addresses, so the address checked is the
/// address contacted. The client connects directly, never through a proxy.
struct DestinationGuard {
    resolver: Arc<dyn HostResolver>,
    policy: Arc<dyn AddressPolicy>,
}

impl DestinationGuard {
    fn public() -> Self {
        Self {
            resolver: Arc::new(SystemResolver),
            policy: Arc::new(PublicAddresses),
        }
    }

    async fn client_for(&self, url: &reqwest::Url) -> Result<reqwest::Client, GuardFailure> {
        self.client_for_with_decoding(url, true).await
    }

    async fn client_for_with_decoding(
        &self,
        url: &reqwest::Url,
        decode_bodies: bool,
    ) -> Result<reqwest::Client, GuardFailure> {
        let host = url.host_str().ok_or(GuardFailure::Invalid)?;
        let port = url.port_or_known_default().ok_or(GuardFailure::Invalid)?;
        let literal = host
            .strip_prefix('[')
            .and_then(|inner| inner.strip_suffix(']'))
            .unwrap_or(host)
            .parse::<IpAddr>();
        let addresses = match literal {
            Ok(ip) => vec![SocketAddr::new(ip, port)],
            Err(_) => self
                .resolver
                .resolve(host, port)
                .await
                .map_err(|_| GuardFailure::Unresolved)?,
        };
        if addresses.is_empty() {
            return Err(GuardFailure::Unresolved);
        }
        if !addresses.iter().all(|address| self.policy.allows(*address)) {
            return Err(GuardFailure::Forbidden);
        }
        scryer_outbound_http::direct_pinned_reqwest_client_with_decoding(
            host,
            &addresses,
            decode_bodies,
        )
        .map_err(|_| GuardFailure::Build)
    }
}

/// The list fetcher over the upstream HTTP client.
pub struct HttpCatalogListFetcher {
    limits: FetchLimits,
    guard: DestinationGuard,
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
    /// The source's strict egress policy for one download hop. The HTTP
    /// transfer engine calls this for the first request and each redirect.
    pub async fn prepare_offer_download_hop(
        &self,
        url: &reqwest::Url,
        is_redirect: bool,
    ) -> Result<reqwest::Client, CatalogRefusal> {
        let hop = if is_redirect {
            Hop::Redirect
        } else {
            Hop::First
        };
        let checked = scryer_outbound_http::validate_untrusted_public_http_url(url.as_str(), LABEL)
            .map_err(|error| destination_refusal(&error, hop))?;
        tokio::time::timeout(
            self.limits.response_timeout,
            self.guard.client_for_with_decoding(&checked, false),
        )
        .await
        .map_err(|_| CatalogRefusal::new(refusal::FETCH_TIMEOUT))?
        .map_err(|error| guard_refusal(error, hop))
    }
    /// A fetcher with the default limits.
    pub fn new() -> Self {
        Self::with_limits(FetchLimits::default())
    }

    /// A fetcher with explicit limits. Destinations are always public.
    pub fn with_limits(limits: FetchLimits) -> Self {
        Self {
            limits,
            guard: DestinationGuard::public(),
        }
    }

    /// A fetcher that also reaches 127.0.0.1 on `ports`, where a test runs
    /// its fixture servers; every other destination goes through the
    /// production policy. Tests only.
    #[cfg(any(test, feature = "test-support"))]
    pub fn for_fixture_ports(limits: FetchLimits, ports: &[u16]) -> Self {
        Self {
            limits,
            guard: DestinationGuard {
                resolver: Arc::new(SystemResolver),
                policy: Arc::new(FixturePorts(ports.to_vec())),
            },
        }
    }

    /// A fetcher with its resolver and policy replaced; tests only.
    #[cfg(test)]
    fn with_parts(
        limits: FetchLimits,
        resolver: Arc<dyn HostResolver>,
        policy: Arc<dyn AddressPolicy>,
    ) -> Self {
        Self {
            limits,
            guard: DestinationGuard { resolver, policy },
        }
    }
}

/// Parses HTTP delay-seconds or an HTTP date relative to a supplied clock.
pub fn retry_after(raw: &str, now: chrono::DateTime<chrono::Utc>) -> Option<Duration> {
    let raw = raw.trim();
    if let Ok(seconds) = raw.parse::<u64>() {
        return Some(Duration::from_secs(seconds));
    }
    let at = chrono::DateTime::parse_from_rfc2822(raw).ok()?;
    Some(
        (at.with_timezone(&chrono::Utc) - now)
            .to_std()
            .unwrap_or(Duration::ZERO),
    )
}

/// Which hop a destination refusal is about.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Hop {
    /// The configured URL.
    First,
    /// A redirect target.
    Redirect,
}

/// The code of a URL the outbound helpers refused. On a redirect, a target
/// the source may not use is `CATALOG_SOURCE_REDIRECT_INVALID`.
fn destination_refusal(error: &OutboundDestinationError, hop: Hop) -> CatalogRefusal {
    use OutboundDestinationError as Error;
    let reason = match (error, hop) {
        (Error::ClientBuild { .. } | Error::TrustBundle { .. }, _) => refusal::FETCH_FAILED,
        (_, Hop::Redirect) => refusal::REDIRECT_INVALID,
        (Error::ResolveFailed { .. } | Error::NoResolvedAddresses { .. }, Hop::First) => {
            refusal::DESTINATION_UNRESOLVED
        }
        (Error::ForbiddenAddress { .. }, Hop::First) => refusal::DESTINATION_PRIVATE,
        (Error::BlockedLinkLocalOrMetadata { .. }, Hop::First) => refusal::DESTINATION_BLOCKED,
        (Error::UnsupportedScheme { .. }, Hop::First) => refusal::URL_SCHEME_UNSUPPORTED,
        (Error::EmbeddedCredentials { .. }, Hop::First) => refusal::URL_EMBEDDED_CREDENTIALS,
        (Error::InvalidUrl { .. } | Error::MissingHost { .. }, Hop::First) => refusal::URL_INVALID,
    };
    CatalogRefusal::new(reason)
}

/// The code of a destination the guard refused. From the second hop on,
/// every destination the source may not use, unresolved included, is
/// `CATALOG_SOURCE_REDIRECT_INVALID`.
fn guard_refusal(failure: GuardFailure, hop: Hop) -> CatalogRefusal {
    let reason = match (failure, hop) {
        (GuardFailure::Build, _) => refusal::FETCH_FAILED,
        (_, Hop::Redirect) => refusal::REDIRECT_INVALID,
        (GuardFailure::Forbidden, Hop::First) => refusal::DESTINATION_PRIVATE,
        (GuardFailure::Unresolved, Hop::First) => refusal::DESTINATION_UNRESOLVED,
        (GuardFailure::Invalid, Hop::First) => refusal::URL_INVALID,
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

/// The `Location` of an answer that redirects, resolved against the
/// current URL: only 301, 302, 303, 307 and 308 redirect, and only with a
/// `Location` that is text and resolves to a URL. Any other answer, 304 and
/// a redirect without a usable `Location` included, is `None` and is judged
/// by its status. Nothing of the `Location` is ever logged or returned.
fn redirect_location(
    status: reqwest::StatusCode,
    current: &reqwest::Url,
    location: Option<&reqwest::header::HeaderValue>,
) -> Option<reqwest::Url> {
    if !matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308) {
        return None;
    }
    let location = location?.to_str().ok()?;
    current.join(location).ok()
}

/// The next hop of a redirect: an absolute `http` or `https` URL with a host
/// and no user information, or `CATALOG_SOURCE_REDIRECT_INVALID`.
fn redirect_target(next: &reqwest::Url) -> Result<reqwest::Url, CatalogRefusal> {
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
            // Resolving the destination counts against the deadlines too.
            let wait = self.limits.response_timeout.min(remaining(deadline)?);
            let client = match tokio::time::timeout(wait, self.guard.client_for(&current)).await {
                Err(_) => return Err(CatalogRefusal::new(refusal::FETCH_TIMEOUT)),
                Ok(Err(failure)) => return Err(guard_refusal(failure, hop)),
                Ok(Ok(client)) => client,
            };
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
            let location = response.headers().get(reqwest::header::LOCATION);
            if let Some(next) = redirect_location(status, &current, location) {
                if redirects >= MAX_REDIRECTS {
                    return Err(CatalogRefusal::new(refusal::REDIRECT_LIMIT_EXCEEDED));
                }
                current = redirect_target(&next)?;
                redirects += 1;
                continue;
            }
            if !status.is_success() {
                let mut error =
                    CatalogRefusal::new(refusal::FETCH_FAILED).with_status(status.as_u16());
                if matches!(status.as_u16(), 429 | 503)
                    && let Some(raw) = response
                        .headers()
                        .get(reqwest::header::RETRY_AFTER)
                        .and_then(|value| value.to_str().ok())
                    && let Some(delay) = retry_after(raw, chrono::Utc::now())
                {
                    error = error.with_retry_after(delay);
                }
                return Err(error);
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

/// The bytes of an uploaded list, shared with the request that carried them
/// so they are held once.
pub type UploadedBytes = Arc<dyn AsRef<[u8]> + Send + Sync>;

/// An uploaded list already in memory, handed over in chunks.
pub struct UploadedListBody {
    bytes: UploadedBytes,
    offset: usize,
}

impl UploadedListBody {
    /// The body of an upload.
    pub fn new(bytes: UploadedBytes) -> Self {
        Self { bytes, offset: 0 }
    }
}

impl fmt::Debug for UploadedListBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UploadedListBody")
            .field("bytes", &(*self.bytes).as_ref().len())
            .field("offset", &self.offset)
            .finish()
    }
}

#[async_trait]
impl CatalogListBody for UploadedListBody {
    async fn next_chunk(&mut self) -> Result<Option<Vec<u8>>, CatalogRefusal> {
        let all = (*self.bytes).as_ref();
        if self.offset >= all.len() {
            return Ok(None);
        }
        let end = all
            .len()
            .min(self.offset.saturating_add(UPLOAD_CHUNK_BYTES));
        let chunk = all[self.offset..end].to_vec();
        self.offset = end;
        Ok(Some(chunk))
    }
}

#[cfg(test)]
#[path = "fetch_tests.rs"]
mod tests;
