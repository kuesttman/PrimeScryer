//! The HTTP side: access token, retries and the read calls.

use std::future::{Future, poll_fn};
use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::Poll;
use std::time::{Duration, Instant};

use reqwest::{Client, StatusCode, Url, header};
use scryer_outbound_http::{BoundedBodyError, no_redirect_reqwest_client, read_body_bounded};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use tokio::sync::{Mutex, Semaphore, watch};

use crate::credential::ServiceAccountCredential;
use crate::error::{DriveError, Failure, Source, classify};
use crate::model::{
    DRIVE_FIELDS, DriveItem, DriveItemKind, FolderPage, ITEM_FIELDS, SharedDrive, SharedDrivePage,
    StartPageToken,
};
use crate::oauth::{OAuthAnswer, OAuthClient};
use crate::runtime::{Clock, Jitter, RandomJitter, SystemClock};

pub(crate) const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
pub(crate) const API_BASE_URL: &str = "https://www.googleapis.com/drive/v3";

#[path = "write.rs"]
pub(crate) mod write;

pub(crate) const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// A page of 1000 items with the fields above stays well below this.
const MAX_BODY_BYTES: usize = 8 * 1024 * 1024;
const TOKEN_RENEW_MARGIN: Duration = Duration::from_secs(300);
/// The longest a caller waits for a token, queueing for a renewal included.
const TOKEN_DEADLINE: Duration = Duration::from_secs(60);
/// Google issues one hour; anything past a day is not a token lifetime.
const MAX_TOKEN_LIFETIME_SECONDS: u64 = 24 * 3600;
const MAX_ATTEMPTS: u32 = 8;
const MAX_BACKOFF: Duration = Duration::from_secs(64);
pub(crate) const MAX_PAGE_SIZE: u32 = 1000;
const MAX_DRIVE_PAGE_SIZE: u32 = 100;
pub const MAX_CONCURRENT_READS_PER_ACCOUNT: usize = 8;

/// Shared by the read-only and writer clients of the same connected account.
pub struct DriveReadBudget(Semaphore, std::sync::Mutex<AccountTraffic>);

#[derive(Default)]
struct AccountTraffic {
    sent: std::collections::VecDeque<tokio::time::Instant>,
    reserved: usize,
    quota: Option<(Arc<dyn Clock>, Instant, Duration)>,
    quota_failures: u32,
}

impl AccountTraffic {
    fn remaining(&self) -> Duration {
        self.quota
            .as_ref()
            .map_or(Duration::ZERO, |(clock, started, delay)| {
                delay.saturating_sub(clock.now().saturating_duration_since(*started))
            })
    }
}

// Reserve capacity before taking the control fence. Charge the rolling
// window on transport handoff, never for abandoned preparations.
struct RequestSlot<'a>(&'a DriveReadBudget);

impl RequestSlot<'_> {
    fn sent(self) {
        self.0.traffic().sent.push_back(tokio::time::Instant::now());
    }
}

impl Drop for RequestSlot<'_> {
    fn drop(&mut self) {
        self.0.traffic().reserved -= 1;
    }
}

impl DriveReadBudget {
    fn traffic(&self) -> std::sync::MutexGuard<'_, AccountTraffic> {
        self.1.lock().unwrap_or_else(|e| e.into_inner())
    }

    async fn slot(&self) -> RequestSlot<'_> {
        // 50 requests in any rolling second, including retries and mutations.
        loop {
            let wake = {
                let mut traffic = self.traffic();
                let now = tokio::time::Instant::now();
                while traffic
                    .sent
                    .front()
                    .is_some_and(|at| now.duration_since(*at) >= Duration::from_secs(1))
                {
                    traffic.sent.pop_front();
                }
                if traffic.sent.len() + traffic.reserved < 50 {
                    traffic.reserved += 1;
                    return RequestSlot(self);
                }
                traffic.sent.front().copied().unwrap_or(now) + Duration::from_secs(1)
            };
            tokio::time::sleep_until(wake).await;
        }
    }

    fn throttle(&self, env: &Environment, delay: Duration) {
        let mut traffic = self.traffic();
        if delay > traffic.remaining() {
            traffic.quota = Some((env.clock.clone(), env.clock.now(), delay));
        }
    }
}

impl Default for DriveReadBudget {
    fn default() -> Self {
        Self(
            Semaphore::new(MAX_CONCURRENT_READS_PER_ACCOUNT),
            Default::default(),
        )
    }
}

/// OAuth scopes a caller may ask for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DriveScope {
    /// `drive.metadata.readonly`: list and read metadata, never content.
    #[default]
    MetadataReadonly,
    /// `drive.readonly`: also required by `drives.get`.
    Readonly,
    /// `drive.metadata`
    Metadata,
    /// `drive.file`
    File,
    /// `drive`
    Full,
}

impl DriveScope {
    pub(crate) fn url(self) -> &'static str {
        match self {
            Self::MetadataReadonly => "https://www.googleapis.com/auth/drive.metadata.readonly",
            Self::Readonly => "https://www.googleapis.com/auth/drive.readonly",
            Self::Metadata => "https://www.googleapis.com/auth/drive.metadata",
            Self::File => "https://www.googleapis.com/auth/drive.file",
            Self::Full => "https://www.googleapis.com/auth/drive",
        }
    }
}

#[derive(Clone, Debug)]
pub struct DriveClientConfig {
    pub scopes: Vec<DriveScope>,
}

impl Default for DriveClientConfig {
    fn default() -> Self {
        Self {
            scopes: vec![DriveScope::default()],
        }
    }
}

/// Where requests go and how time passes. Only tests change these.
#[derive(Clone)]
pub(crate) struct Environment {
    pub(crate) http: Client,
    pub(crate) token_url: String,
    pub(crate) api_base_url: String,
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) jitter: Arc<dyn Jitter>,
    /// Holds a request that is about to be sent.
    #[cfg(test)]
    pub(crate) before_dispatch: Option<Arc<Pause>>,
}

#[cfg(test)]
#[derive(Default)]
pub(crate) struct Pause {
    pub(crate) armed: std::sync::atomic::AtomicBool,
    pub(crate) reached: tokio::sync::Notify,
    pub(crate) release: tokio::sync::Notify,
}

impl Environment {
    pub(crate) fn official() -> Self {
        Self {
            http: no_redirect_reqwest_client(),
            token_url: TOKEN_URL.to_string(),
            api_base_url: API_BASE_URL.to_string(),
            clock: Arc::new(SystemClock),
            jitter: Arc::new(RandomJitter),
            #[cfg(test)]
            before_dispatch: None,
        }
    }

    #[cfg(feature = "test-endpoints")]
    pub(crate) fn local(token_url: String, api_base_url: String) -> Self {
        Self {
            token_url,
            api_base_url,
            clock: Arc::new(crate::runtime::EndpointClock::default()),
            ..Self::official()
        }
    }
}

/// An access token. It lives only in memory and has no `Debug`.
struct AccessToken {
    value: String,
    renew_at: Instant,
    generation: u64,
}

#[derive(Default)]
struct TokenSlot {
    current: Option<AccessToken>,
    issued: u64,
    /// How the latest failed renewal ended, for those who waited on it.
    last_failure: Option<DriveError>,
}

#[derive(Deserialize)]
pub(crate) struct TokenAnswer {
    pub(crate) access_token: String,
    pub(crate) expires_in: u64,
}

#[derive(Deserialize)]
struct ErrorAnswer {
    error: GoogleError,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum GoogleError {
    Api(ErrorDetail),
    OAuth(String),
}

#[derive(Deserialize)]
struct ErrorDetail {
    #[serde(default)]
    errors: Vec<ErrorReason>,
}

#[derive(Deserialize)]
struct ErrorReason {
    reason: Option<String>,
    location: Option<String>,
}

/// One failed attempt.
pub(crate) enum Attempt {
    Network,
    Answered {
        status: u16,
        reason: Option<String>,
        retry_after: Option<Duration>,
    },
    BadBody,
    /// The client was retired; nothing more is sent.
    Retired,
    /// The client was retired after dispatch; the remote effect is unknown.
    RetiredInFlight,
}

enum Credential {
    ServiceAccount(ServiceAccountCredential),
    OAuth(OAuthClient),
}

/// A read-only Drive client for one account.
pub struct DriveClient {
    credential: Credential,
    scope: String,
    environment: Environment,
    token: Mutex<TokenSlot>,
    /// Read before queueing: a change means the renewal waited on failed.
    failed_renewals: AtomicU64,
    retired: watch::Sender<bool>,
    read_budget: Arc<DriveReadBudget>,
}

impl DriveClient {
    pub fn new(
        credential: ServiceAccountCredential,
        config: DriveClientConfig,
    ) -> Result<Self, DriveError> {
        Self::with_environment(credential, config, Environment::official())
    }

    /// A client that asks these addresses instead of Google's, for the tests of
    /// the crates that use this one. Not built into the product.
    #[cfg(feature = "test-endpoints")]
    pub fn with_endpoints(
        credential: ServiceAccountCredential,
        config: DriveClientConfig,
        token_url: String,
        api_base_url: String,
    ) -> Result<Self, DriveError> {
        Self::with_environment(
            credential,
            config,
            Environment::local(token_url, api_base_url),
        )
    }

    pub(crate) fn with_environment(
        credential: ServiceAccountCredential,
        config: DriveClientConfig,
        environment: Environment,
    ) -> Result<Self, DriveError> {
        if config.scopes.is_empty() {
            return Err(DriveError::RequestInvalid);
        }
        let scope = config
            .scopes
            .iter()
            .map(|scope| scope.url())
            .collect::<Vec<_>>()
            .join(" ");
        Ok(Self::for_credential(
            Credential::ServiceAccount(credential),
            scope,
            environment,
        ))
    }

    pub fn for_oauth(credential: OAuthClient) -> Self {
        Self::for_oauth_in(credential, Environment::official())
    }

    #[cfg(feature = "test-endpoints")]
    pub fn for_oauth_with_endpoints(
        credential: OAuthClient,
        token_url: String,
        api_base_url: String,
    ) -> Self {
        Self::for_oauth_in(
            credential,
            Environment {
                token_url,
                api_base_url,
                ..Environment::official()
            },
        )
    }

    pub(crate) fn for_oauth_in(credential: OAuthClient, environment: Environment) -> Self {
        Self::for_credential(
            Credential::OAuth(credential),
            DriveScope::Readonly.url().to_owned(),
            environment,
        )
    }

    fn for_credential(credential: Credential, scope: String, environment: Environment) -> Self {
        Self {
            credential,
            scope,
            environment,
            token: Mutex::default(),
            failed_renewals: AtomicU64::new(0),
            retired: watch::Sender::new(false),
            read_budget: Arc::default(),
        }
    }

    pub fn with_read_budget(mut self, budget: Arc<DriveReadBudget>) -> Self {
        self.read_budget = budget;
        self
    }

    fn share_read_limit(&mut self, client: &Self) {
        self.read_budget = client.read_budget.clone();
    }

    /// `files.get`.
    pub async fn get_item(&self, item_id: &str) -> Result<DriveItem, DriveError> {
        self.item(item_id, None).await
    }

    /// [`Self::get_item`] that gives up, retries included, within `budget`, and
    /// says what Google answered until then.
    pub async fn get_item_within(
        &self,
        item_id: &str,
        budget: Duration,
    ) -> Result<DriveItem, DriveError> {
        let deadline = self.environment.clock.now() + budget;
        self.item(item_id, Some(deadline)).await
    }

    async fn item(
        &self,
        item_id: &str,
        deadline: Option<Instant>,
    ) -> Result<DriveItem, DriveError> {
        self.item_with_fields(item_id, ITEM_FIELDS, deadline).await
    }

    pub(crate) async fn item_with_fields(
        &self,
        item_id: &str,
        fields: &str,
        deadline: Option<Instant>,
    ) -> Result<DriveItem, DriveError> {
        checked_id(item_id)?;
        let url = self.url(
            &format!("files/{item_id}"),
            &[("fields", fields), ("supportsAllDrives", "true")],
        )?;
        self.get_json_until(url, deadline).await
    }

    /// One page of `files.list` over the children of a folder, trash excluded.
    /// Takes the folder as read, which says which shared drive holds it.
    pub async fn list_folder_page(
        &self,
        folder: &DriveItem,
        page_token: Option<&str>,
        page_size: u32,
    ) -> Result<FolderPage, DriveError> {
        checked_id(&folder.id)?;
        if folder.kind() != DriveItemKind::Folder {
            return Err(DriveError::RequestInvalid);
        }
        // Without this permission Drive answers an empty list, not a refusal.
        if !folder.capabilities.can_list_children {
            return Err(DriveError::FolderNotListable);
        }
        let query = format!("'{}' in parents and trashed = false", folder.id);
        self.search_page(&query, folder.drive_id.as_deref(), page_token, page_size)
            .await
    }

    /// Searches an entire shared drive for a literal file name, excluding trash.
    pub async fn list_drive_name_page(
        &self,
        drive_id: &str,
        name: &str,
        page_token: Option<&str>,
        page_size: u32,
    ) -> Result<FolderPage, DriveError> {
        let escaped = name.replace('\\', "\\\\").replace('\'', "\\'");
        let query = format!("name = '{escaped}' and trashed = false");
        self.search_page(&query, Some(drive_id), page_token, page_size)
            .await
    }

    /// One page of the folders directly inside a folder, by name.
    pub async fn list_child_folders_page(
        &self,
        folder: &DriveItem,
        page_token: Option<&str>,
        page_size: u32,
    ) -> Result<FolderPage, DriveError> {
        checked_id(&folder.id)?;
        if !folder.capabilities.can_list_children {
            return Err(DriveError::FolderNotListable);
        }
        let query = format!(
            "'{}' in parents and mimeType = 'application/vnd.google-apps.folder' and trashed = false",
            folder.id
        );
        self.search_page_ordered(
            &query,
            folder.drive_id.as_deref(),
            page_token,
            page_size,
            Some("name_natural"),
            ITEM_FIELDS,
        )
        .await
    }

    /// `drives.list`. Like `drives.get`, Google accepts it only with
    /// [`DriveScope::Readonly`] or [`DriveScope::Full`].
    pub async fn list_shared_drives_page(
        &self,
        page_token: Option<&str>,
        page_size: u32,
    ) -> Result<SharedDrivePage, DriveError> {
        let fields = format!("nextPageToken,drives({DRIVE_FIELDS})");
        let page_size = page_size.clamp(1, MAX_DRIVE_PAGE_SIZE).to_string();
        let mut parameters = vec![("fields", fields.as_str()), ("pageSize", &page_size)];
        if let Some(token) = page_token {
            parameters.push(("pageToken", token));
        }
        self.get_json(self.url("drives", &parameters)?).await
    }

    pub(crate) async fn search_page(
        &self,
        query: &str,
        drive_id: Option<&str>,
        page_token: Option<&str>,
        page_size: u32,
    ) -> Result<FolderPage, DriveError> {
        self.search_page_ordered(query, drive_id, page_token, page_size, None, ITEM_FIELDS)
            .await
    }

    async fn search_page_ordered(
        &self,
        query: &str,
        drive_id: Option<&str>,
        page_token: Option<&str>,
        page_size: u32,
        order_by: Option<&str>,
        item_fields: &str,
    ) -> Result<FolderPage, DriveError> {
        let fields = format!("nextPageToken,incompleteSearch,files({item_fields})");
        let page_size = page_size.clamp(1, MAX_PAGE_SIZE).to_string();
        let mut parameters = vec![
            ("q", query),
            ("fields", fields.as_str()),
            ("pageSize", page_size.as_str()),
            ("supportsAllDrives", "true"),
            ("includeItemsFromAllDrives", "true"),
        ];
        // The default corpus is what the account has touched, so a shared
        // drive is asked for by name: otherwise a homonym could be missed.
        if let Some(drive_id) = drive_id {
            checked_id(drive_id)?;
            parameters.extend([("corpora", "drive"), ("driveId", drive_id)]);
        }
        if let Some(token) = page_token {
            parameters.push(("pageToken", token));
        }
        if let Some(order_by) = order_by {
            parameters.push(("orderBy", order_by));
        }
        let page: FolderPage = self.get_json(self.url("files", &parameters)?).await?;
        if page.incomplete_search {
            return Err(DriveError::ListingIncomplete);
        }
        Ok(page)
    }

    /// `drives.get`. Google accepts it only with [`DriveScope::Readonly`] or
    /// [`DriveScope::Full`].
    pub async fn get_shared_drive(&self, drive_id: &str) -> Result<SharedDrive, DriveError> {
        self.shared_drive_before(drive_id, None).await
    }

    pub(crate) async fn shared_drive_before(
        &self,
        drive_id: &str,
        deadline: Option<Instant>,
    ) -> Result<SharedDrive, DriveError> {
        checked_id(drive_id)?;
        let url = self.url(&format!("drives/{drive_id}"), &[("fields", DRIVE_FIELDS)])?;
        self.get_json_until(url, deadline).await
    }

    /// `changes.getStartPageToken`, for a shared drive when one is given.
    pub async fn start_page_token(&self, drive_id: Option<&str>) -> Result<String, DriveError> {
        let mut parameters = vec![("supportsAllDrives", "true")];
        if let Some(drive_id) = drive_id {
            checked_id(drive_id)?;
            parameters.push(("driveId", drive_id));
        }
        let url = self.url("changes/startPageToken", &parameters)?;
        let answer: StartPageToken = self.get_json(url).await?;
        Ok(answer.start_page_token)
    }

    fn url(&self, path: &str, parameters: &[(&str, &str)]) -> Result<Url, DriveError> {
        let base = &self.environment.api_base_url;
        let mut url =
            Url::parse(&format!("{base}/{path}")).map_err(|_| DriveError::RequestInvalid)?;
        url.query_pairs_mut().extend_pairs(parameters);
        Ok(url)
    }

    /// A GET with token renewal and retries. Safe to repeat: it only reads.
    async fn get_json<T: DeserializeOwned>(&self, url: Url) -> Result<T, DriveError> {
        self.get_json_until(url, None).await
    }

    /// The deadline bounds the reads and their retries; a token renewal keeps
    /// its own, since its outcome is shared with other callers.
    async fn get_json_until<T: DeserializeOwned>(
        &self,
        url: Url,
        deadline: Option<Instant>,
    ) -> Result<T, DriveError> {
        let source = if url.path().ends_with("/files")
            && url.query_pairs().any(|(key, _)| key == "pageToken")
        {
            Source::ApiContinuation
        } else {
            Source::Api
        };
        let mut attempts = 0;
        // A rate limit Google answered with is not lost to a later silence.
        let mut limited = false;
        let ended = |error, limited| match error {
            DriveError::Unavailable { attempts } if limited => DriveError::RateLimited { attempts },
            other => other,
        };
        let mut renewed = false;
        let mut refused_generation = None;
        let remaining = || {
            deadline.map_or(REQUEST_TIMEOUT, |deadline| {
                deadline
                    .saturating_duration_since(self.environment.clock.now())
                    .min(REQUEST_TIMEOUT)
            })
        };
        loop {
            // Only an HTTP read occupies a slot. Token renewal and retry waits
            // must not block other clients sharing this account's budget.
            let (token, generation) = self.access_token(refused_generation).await?;
            let queue_time = remaining();
            if queue_time.is_zero() {
                return Err(ended(DriveError::Unavailable { attempts }, limited));
            }
            let waiting = self.while_in_use(self.read_budget.0.acquire());
            let permit = tokio::time::timeout(queue_time, waiting)
                .await
                .map_err(|_| DriveError::RateLimited { attempts })?
                .ok_or(DriveError::CredentialInvalid)?
                .expect("the account read semaphore is never closed");
            let slot = tokio::time::timeout(remaining(), self.read_budget.slot())
                .await
                .map_err(|_| DriveError::RateLimited { attempts })?;
            let timeout = remaining();
            if timeout.is_zero() {
                return Err(ended(DriveError::Unavailable { attempts }, limited));
            }
            attempts += 1;
            let request = self.environment.http.get(url.clone()).bearer_auth(token);
            slot.sent();
            let failed = match self.send(request, timeout, source).await {
                Ok(answer) => return Ok(answer),
                Err(failed) => failed,
            };
            drop(permit);
            let hint = match &failed {
                Attempt::Answered { retry_after, .. } => *retry_after,
                _ => None,
            };
            match self.judge(source, failed) {
                Failure::TokenRefused if !renewed => {
                    renewed = true;
                    refused_generation = Some(generation);
                    // A renewal is not a retry of a failing service.
                    attempts -= 1;
                }
                Failure::TokenRefused => return Err(DriveError::AuthFailed),
                failure => {
                    limited |= deadline.is_some() && matches!(failure, Failure::Quota);
                    self.wait_or_give_up(failure, attempts, deadline, hint)
                        .await
                        .map_err(|error| ended(error, limited))?;
                }
            }
        }
    }

    /// Ends this client, for a credential that was replaced or removed. Once
    /// this returns, no new request of it is handed to the HTTP transport, and
    /// the calls waiting on Google end with an error, their answers unused.
    ///
    /// A request already handed to the transport may still be written to the
    /// socket, as if it had been sent just before: the key is still good at
    /// Google at that moment.
    pub fn retire(&self) {
        // Waits only for a request being advanced right now, never for Google.
        self.retired.send_replace(true);
    }

    pub fn is_retired(&self) -> bool {
        *self.retired.borrow()
    }

    fn refuse_if_retired(&self) -> Result<(), DriveError> {
        if self.is_retired() {
            return Err(DriveError::CredentialInvalid);
        }
        Ok(())
    }

    /// Requests a fresh token, proving Google still accepts the credential.
    pub async fn authenticate(&self) -> Result<(), DriveError> {
        self.token.lock().await.current = None;
        self.access_token(None).await.map(drop)
    }

    /// The cached token, renewed before it expires or when the caller says the
    /// generation it used was refused. The lock is held while renewing, so
    /// simultaneous callers share one renewal and its outcome, good or bad.
    async fn access_token(&self, refused: Option<u64>) -> Result<(String, u64), DriveError> {
        let deadline = self.environment.clock.now() + TOKEN_DEADLINE;
        let failed_before = self.failed_renewals.load(Ordering::Acquire);
        let mut slot = self.token.lock().await;
        self.refuse_if_retired()?;
        if let Some(token) = &slot.current
            && refused != Some(token.generation)
            && self.environment.clock.now() < token.renew_at
        {
            return Ok((token.value.clone(), token.generation));
        }
        if self.failed_renewals.load(Ordering::Acquire) != failed_before
            && let Some(error) = slot.last_failure
        {
            return Err(error);
        }
        if self.environment.clock.now() >= deadline {
            return Err(DriveError::Unavailable { attempts: 0 });
        }
        slot.current = None;
        let (answer, requested_at) = match self.request_token(deadline).await {
            Ok(answer) => answer,
            Err(error) => {
                slot.last_failure = Some(error);
                self.failed_renewals.fetch_add(1, Ordering::Release);
                return Err(error);
            }
        };
        // Retired while Google was answering: the token is not kept or used.
        self.refuse_if_retired()?;
        let renew_at = renew_at(requested_at, answer.expires_in);
        let Some(renew_at) = renew_at else {
            slot.last_failure = Some(DriveError::ResponseInvalid);
            self.failed_renewals.fetch_add(1, Ordering::Release);
            return Err(DriveError::ResponseInvalid);
        };
        slot.issued += 1;
        let generation = slot.issued;
        let value = answer.access_token.clone();
        slot.current = Some(AccessToken {
            value: answer.access_token,
            renew_at,
            generation,
        });
        Ok((value, generation))
    }

    async fn request_token(&self, deadline: Instant) -> Result<(TokenAnswer, Instant), DriveError> {
        let token_url = &self.environment.token_url;
        let mut attempts = 0;
        loop {
            self.refuse_if_retired()?;
            attempts += 1;
            let requested_at = self.environment.clock.now();
            let timeout = deadline
                .saturating_duration_since(requested_at)
                .min(REQUEST_TIMEOUT);
            let slot = tokio::time::timeout(timeout, self.read_budget.slot())
                .await
                .map_err(|_| DriveError::RateLimited { attempts })?;
            slot.sent();
            let (answer, source) = match &self.credential {
                Credential::ServiceAccount(credential) => {
                    let assertion = credential.signed_assertion(
                        token_url,
                        &self.scope,
                        self.environment.clock.unix_seconds(),
                    )?;
                    // The assertion is base64url and dots: nothing needs escaping.
                    let request = self
                        .environment
                        .http
                        .post(token_url)
                        .header(reqwest::header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                        .body(format!(
                            "grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Ajwt-bearer&assertion={assertion}"
                        ));
                    (
                        self.send::<TokenAnswer>(request, timeout, Source::Token)
                            .await,
                        Source::Token,
                    )
                }
                Credential::OAuth(credential) => {
                    let request = credential.refresh_request(&self.environment);
                    let answer = match self
                        .send::<OAuthAnswer>(request, timeout, Source::OAuthToken)
                        .await
                    {
                        Ok(answer) => {
                            answer.validate(credential.scope(), false)?;
                            // Google's refresh flow reuses the stored refresh token.
                            Ok(answer.token)
                        }
                        Err(failed) => Err(failed),
                    };
                    (answer, Source::OAuthToken)
                }
            };
            match answer {
                Ok(answer) => return Ok((answer, requested_at)),
                Err(failed) => {
                    let hint = match &failed {
                        Attempt::Answered { retry_after, .. } => *retry_after,
                        _ => None,
                    };
                    let failure = self.judge(source, failed);
                    self.wait_or_give_up(failure, attempts, Some(deadline), hint)
                        .await?;
                }
            }
        }
    }

    async fn send<T: DeserializeOwned>(
        &self,
        request: reqwest::RequestBuilder,
        timeout: Duration,
        source: Source,
    ) -> Result<T, Attempt> {
        self.send_guarded(request, timeout, source, ()).await
    }

    async fn send_guarded<T: DeserializeOwned>(
        &self,
        request: reqwest::RequestBuilder,
        timeout: Duration,
        source: Source,
        guard: impl Send,
    ) -> Result<T, Attempt> {
        #[cfg(test)]
        if let Some(pause) = &self.environment.before_dispatch
            && pause.armed.load(Ordering::Acquire)
        {
            pause.reached.notify_one();
            pause.release.notified().await;
        }
        let mut dispatched = false;
        let answer = self
            .while_in_use(async {
                dispatched = true;
                let mut guard = Some(guard);
                let mut exchange = pin!(self.environment.exchange(request, timeout, source));
                poll_fn(|cx| {
                    let answer = exchange.as_mut().poll(cx);
                    // The first poll hands the request to reqwest under both
                    // the retirement mark and the caller's control fence.
                    drop(guard.take());
                    answer
                })
                .await
            })
            .await;
        answer.unwrap_or(Err(if dispatched {
            Attempt::RetiredInFlight
        } else {
            Attempt::Retired
        }))
    }

    /// Runs a call only while the client is in use. Each step of the call holds
    /// the retirement mark for reading, so the call is not advanced, and hands
    /// nothing to the transport, after `retire` returned.
    async fn while_in_use<T>(&self, call: impl Future<Output = T>) -> Option<T> {
        let mut changes = self.retired.subscribe();
        let mut call = pin!(call);
        let guarded = poll_fn(|context| {
            let retired = self.retired.borrow();
            if *retired {
                return Poll::Ready(None);
            }
            call.as_mut().poll(context).map(Some)
        });
        let retirement = async move {
            // The sender lives as long as the client.
            let _ = changes.wait_for(|retired| *retired).await;
        };
        tokio::select! {
            biased;
            () = retirement => None,
            answer = guarded => answer,
        }
    }

    fn judge(&self, source: Source, failed: Attempt) -> Failure {
        match failed {
            Attempt::Network => Failure::Transient,
            Attempt::BadBody => Failure::Final(DriveError::ResponseInvalid),
            Attempt::Retired | Attempt::RetiredInFlight => {
                Failure::Final(DriveError::CredentialInvalid)
            }
            Attempt::Answered { status, reason, .. } => {
                tracing::debug!(status, ?source, "Google Drive refused a request");
                classify(source, status, reason.as_deref())
            }
        }
    }

    /// Exponential backoff with jitter for the retryable failures. Gives up
    /// after the last attempt, or before a wait that would pass the deadline.
    async fn wait_or_give_up(
        &self,
        failure: Failure,
        attempts: u32,
        deadline: Option<Instant>,
        retry_after: Option<Duration>,
    ) -> Result<(), DriveError> {
        let exhausted = match failure {
            Failure::Quota => DriveError::RateLimited { attempts },
            Failure::Transient => DriveError::Unavailable { attempts },
            Failure::TokenRefused => return Err(DriveError::AuthFailed),
            Failure::Final(error) => return Err(error),
        };
        let mut step = self.environment.backoff(attempts);
        if matches!(failure, Failure::Quota) {
            step = step.max(retry_after.unwrap_or_default());
            self.read_budget.throttle(&self.environment, step);
        }
        let too_late = deadline.is_some_and(|deadline| {
            step >= deadline.saturating_duration_since(self.environment.clock.now())
        }) || step > MAX_BACKOFF;
        if attempts >= MAX_ATTEMPTS || too_late {
            tracing::warn!(
                code = exhausted.code(),
                attempts,
                "giving up on Google Drive"
            );
            return Err(exhausted);
        }
        self.environment.clock.sleep(step).await;
        Ok(())
    }
}

impl Environment {
    fn backoff(&self, attempts: u32) -> Duration {
        let step = Duration::from_secs(1 << (attempts.min(MAX_ATTEMPTS) - 1));
        (step + self.jitter.jitter()).min(MAX_BACKOFF)
    }

    pub(crate) async fn exchange<T: DeserializeOwned>(
        &self,
        request: reqwest::RequestBuilder,
        timeout: Duration,
        source: Source,
    ) -> Result<T, Attempt> {
        // Transport errors carry the URL, and with it file names: drop them.
        let (client, request) = request.timeout(timeout).build_split();
        let request = request.map_err(|_| Attempt::Network)?;
        crate::proof::record_request(&request);
        let response = client
            .execute(request)
            .await
            .map_err(|_| Attempt::Network)?;
        let status = response.status();
        let retry_after = response
            .headers()
            .get(header::RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| self.retry_after(value));
        let body = match read_body_bounded(response, MAX_BODY_BYTES).await {
            Ok(body) => body,
            // Asking again would get the same oversized answer.
            Err(BoundedBodyError::TooLarge { .. }) => return Err(Attempt::BadBody),
            // Without the body the answer cannot be classified, so it is
            // treated like a connection that failed.
            Err(BoundedBodyError::Read(_)) => return Err(Attempt::Network),
        };
        if status == StatusCode::OK || (source == Source::Mutation && status.is_success()) {
            return serde_json::from_slice(&body).map_err(|_| Attempt::BadBody);
        }
        let reason = serde_json::from_slice::<ErrorAnswer>(&body)
            .ok()
            .and_then(|answer| match answer.error {
                GoogleError::Api(error) => error.errors.into_iter().find_map(|entry| {
                    match (entry.reason.as_deref(), entry.location.as_deref()) {
                        (Some("invalid" | "invalidParameter"), Some("pageToken")) => {
                            Some("invalidPageToken".to_owned())
                        }
                        _ => entry.reason,
                    }
                }),
                GoogleError::OAuth(code) => Some(code),
            });
        Err(Attempt::Answered {
            status: status.as_u16(),
            reason,
            retry_after,
        })
    }

    fn retry_after(&self, value: &str) -> Option<Duration> {
        if let Ok(seconds) = value.parse() {
            return Some(Duration::from_secs(seconds));
        }
        let date = httpdate::parse_http_date(value).ok()?;
        let remaining = date
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_secs()
            .saturating_sub(self.clock.unix_seconds());
        Some(Duration::from_secs(remaining))
    }
}

/// When to replace a token issued at `requested_at`, or `None` when the
/// lifetime Google sent is not usable.
pub(crate) fn renew_at(requested_at: Instant, expires_in: u64) -> Option<Instant> {
    if expires_in == 0 || expires_in > MAX_TOKEN_LIFETIME_SECONDS {
        return None;
    }
    let lifetime = Duration::from_secs(expires_in);
    requested_at.checked_add(lifetime - TOKEN_RENEW_MARGIN.min(lifetime / 2))
}

/// Ids go into the URL path and into queries, so only the characters Drive
/// uses are accepted.
pub(crate) fn checked_id(id: &str) -> Result<(), DriveError> {
    let valid = !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    valid.then_some(()).ok_or(DriveError::RequestInvalid)
}

#[cfg(test)]
mod read_budget_tests {
    use super::*;
    use crate::tests::{Fake, google_error, item, key_file};
    use tokio::sync::Barrier;
    use wiremock::matchers::path;
    use wiremock::{Mock, ResponseTemplate};

    #[tokio::test(start_paused = true)]
    async fn account_window_charges_handoffs_and_returns_unused_reservations() {
        use std::task::{Context, Waker};
        let budget = DriveReadBudget::default();
        drop(budget.slot().await);
        for _ in 0..50 {
            budget.slot().await.sent();
        }
        let mut next = pin!(budget.slot());
        assert!(
            next.as_mut()
                .poll(&mut Context::from_waker(Waker::noop()))
                .is_pending()
        );
        tokio::time::advance(Duration::from_millis(999)).await;
        assert!(
            next.as_mut()
                .poll(&mut Context::from_waker(Waker::noop()))
                .is_pending()
        );
        tokio::time::advance(Duration::from_millis(1)).await;
        tokio::time::timeout(Duration::from_secs(1), next)
            .await
            .unwrap()
            .sent();
    }

    #[tokio::test]
    async fn eight_reads_in_backoff_leave_room_for_a_ninth() {
        struct Backoff(Barrier);

        #[async_trait::async_trait]
        impl Clock for Backoff {
            fn now(&self) -> Instant {
                Instant::now()
            }

            fn unix_seconds(&self) -> u64 {
                SystemClock.unix_seconds()
            }

            async fn sleep(&self, _: Duration) {
                self.0.wait().await;
                self.0.wait().await;
            }
        }

        tokio::time::timeout(Duration::from_secs(20), async {
            let fake = Fake::start().await;
            fake.tokens(1).await;
            let slots = MAX_CONCURRENT_READS_PER_ACCOUNT;
            Mock::given(path("/drive/v3/files/busy"))
                .respond_with(google_error(429, "rateLimitExceeded"))
                .up_to_n_times(slots as u64)
                .expect(slots as u64)
                .mount(&fake.server)
                .await;
            for (id, count) in [("busy", slots as u64), ("free", 1)] {
                Mock::given(path(format!("/drive/v3/files/{id}")))
                    .respond_with(ResponseTemplate::new(200).set_body_json(item(id, id, "file")))
                    .expect(count)
                    .mount(&fake.server)
                    .await;
            }
            let backoff = Arc::new(Backoff(Barrier::new(slots + 1)));
            let mut client = fake.client();
            client.environment.clock = backoff.clone();
            let client = Arc::new(client);
            let mut reads = tokio::task::JoinSet::new();
            for _ in 0..slots {
                let client = client.clone();
                reads.spawn(async move { client.get_item("busy").await.unwrap().id });
            }
            backoff.0.wait().await;
            assert_eq!(client.read_budget.0.available_permits(), slots);
            assert_eq!(client.get_item("free").await.unwrap().id, "free");
            backoff.0.wait().await;
            while let Some(read) = reads.join_next().await {
                assert_eq!(read.unwrap(), "busy");
            }
        })
        .await
        .expect("the ninth read finishes before the other eight retry");
    }

    #[tokio::test]
    async fn token_wait_uses_no_read_slot_and_queue_expiry_reports_the_limit() {
        tokio::time::timeout(Duration::from_secs(60), async {
            let fake = Fake::start().await;
            fake.tokens(1).await;
            let client = fake.client();
            client.authenticate().await.unwrap();
            {
                let _token = client.token.lock().await;
                let mut read = pin!(client.get_item("blocked"));
                poll_fn(|cx| {
                    assert!(read.as_mut().poll(cx).is_pending());
                    Poll::Ready(())
                })
                .await;
                assert_eq!(
                    client.read_budget.0.available_permits(),
                    MAX_CONCURRENT_READS_PER_ACCOUNT
                );
            }
            let _full = client
                .read_budget
                .0
                .try_acquire_many(MAX_CONCURRENT_READS_PER_ACCOUNT as u32)
                .unwrap();
            tokio::time::pause();
            let error = client.get_item("queued").await.unwrap_err();
            tokio::time::resume();
            assert_eq!(error, DriveError::RateLimited { attempts: 0 });
            assert!(fake.requests_to("/drive/v3/files/queued").await.is_empty());
        })
        .await
        .expect("the account queue has a bounded wait");
    }

    #[tokio::test]
    async fn clients_for_one_account_share_eight_read_slots() {
        tokio::time::timeout(Duration::from_secs(20), async {
            let fake = Fake::start().await;
            fake.tokens(2).await;
            Mock::given(path("/drive/v3/files/file"))
                .respond_with(
                    ResponseTemplate::new(200).set_body_json(item("file", "file", "file")),
                )
                .expect(9)
                .mount(&fake.server)
                .await;
            let pause = Arc::new(Pause::default());
            let environment = Environment {
                before_dispatch: Some(pause.clone()),
                ..fake.environment()
            };
            let build = || {
                DriveClient::with_environment(
                    ServiceAccountCredential::from_json(&key_file("unused")).unwrap(),
                    DriveClientConfig::default(),
                    environment.clone(),
                )
                .unwrap()
            };
            let main = build();
            let proof = build().with_read_budget(main.read_budget.clone());
            main.authenticate().await.unwrap();
            proof.authenticate().await.unwrap();
            pause.armed.store(true, Ordering::Release);

            let mut reads: Vec<_> = (0..8)
                .map(|index| {
                    let client = if index % 2 == 0 { &main } else { &proof };
                    Box::pin(client.get_item("file"))
                })
                .collect();
            let mut overflow = pin!(proof.get_item("file"));
            poll_fn(|cx| {
                for read in &mut reads {
                    assert!(read.as_mut().poll(cx).is_pending());
                }
                assert_eq!(main.read_budget.0.available_permits(), 0);
                assert!(overflow.as_mut().poll(cx).is_pending());
                Poll::Ready(())
            })
            .await;

            pause.armed.store(false, Ordering::Release);
            pause.release.notify_waiters();
            for read in reads {
                assert_eq!(read.await.unwrap().id, "file");
            }
            assert_eq!(overflow.await.unwrap().id, "file");
        })
        .await
        .expect("waiting reads advance after the shared budget is released");
    }
}
