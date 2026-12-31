//! Resolves a bounded batch of offer keys against one fresh playlist read.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::io::BufRead;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use primescryer_m3u::{M3uItem, M3uLimits, M3uParser, RejectReason, SecretUrl};
use tokio::runtime::Handle;
use tokio::sync::oneshot;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::domain::OfferKey;
use super::fetch::CatalogListFetcher;
use super::key::offer_key;
use super::offer::normalize_entry;
use super::ports::EncryptedSourceUrl;
use super::refusal::{self, CatalogRefusal};
use super::runtime_ports::{CatalogClock, SourceUrlCipher, SystemCatalogClock};
use super::secrets::{SanitizeOutcome, SecretSanitizer, SourceUrl};
use super::sync_service::{BodyReader, SyncLimits, read_refusal};

/// Results of a complete read. Both the keys and the redacted URL values
/// are held in memory. An absent key carries the missing-offer refusal.
pub type OfferUrls = HashMap<OfferKey, Result<OfferUrl, CatalogRefusal>>;

/// A transfer URL with no printable URL components.
#[derive(Clone, PartialEq, Eq)]
pub struct OfferUrl(SecretUrl);

impl OfferUrl {
    /// Reads the URL to initiate the transfer.
    pub fn expose_raw(&self) -> &str {
        self.0.expose_raw()
    }
}

impl fmt::Debug for OfferUrl {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("OfferUrl([redacted])")
    }
}

const MAX_CACHED_URLS_PER_ACCOUNT: usize = 1_000;
const MISSING_CACHE_VALIDITY: Duration = Duration::from_mins(1);

type ResolveResult = Result<OfferUrl, CatalogRefusal>;

/// A request from the transfer worker. The caller reads the pending keys from
/// durable requests for the same source in one query.
pub struct OfferUrlRequest {
    pub source_id: String,
    pub account_id: String,
    pub account_expires_at: Option<DateTime<Utc>>,
    pub revision: i64,
    pub encrypted_playlist: EncryptedSourceUrl,
    pub requested_key: OfferKey,
    pub pending_keys: HashSet<OfferKey>,
    /// A retry after a link refusal needs a fresh scan.
    pub fresh: bool,
}

#[derive(Clone, PartialEq, Eq)]
struct ReadVersion {
    url_revision: i64,
    expires_at: Option<DateTime<Utc>>,
}

struct PendingRead {
    version: ReadVersion,
    account_expires_at: Option<DateTime<Utc>>,
    encrypted_playlist: EncryptedSourceUrl,
    keys: HashSet<OfferKey>,
    waiting: Vec<ReadWaiter>,
}

struct ActiveRead {
    version: ReadVersion,
    keys: HashSet<OfferKey>,
    waiting: Vec<ReadWaiter>,
    stop: CancellationToken,
}

struct ReadWaiter {
    key: OfferKey,
    sender: oneshot::Sender<ResolveResult>,
    // The playlist uses a provider connection too. Keep a slot until the
    // underlying body closes, including when its last waiter is cancelled.
    _reservation: Option<Arc<dyn Send + Sync>>,
}

struct ReadReceiver<'a> {
    receiver: Option<oneshot::Receiver<ResolveResult>>,
    changed: &'a tokio::sync::Notify,
}

impl Drop for ReadReceiver<'_> {
    fn drop(&mut self) {
        drop(self.receiver.take());
        self.changed.notify_one();
    }
}

struct CachedRead {
    version: ReadVersion,
    missing_expires_at: Instant,
    urls: OfferUrls,
}

#[derive(Default)]
struct SourceReadState {
    cache: Option<CachedRead>,
    pending: Option<PendingRead>,
    active: Option<ActiveRead>,
    running: bool,
    version: Option<ReadVersion>,
}

#[derive(Default)]
struct SourceReadQueue {
    state: Mutex<SourceReadState>,
    invalidated: CancellationToken,
    waiters_changed: tokio::sync::Notify,
}

/// Keeps one playlist read in flight per account. A normal request for a key
/// already being read can join that pass. Cached hits are consumed on use.
/// Misses expire after a minute. Invalidation clears the affected account reads.
pub struct OfferUrlResolver {
    queues: Mutex<HashMap<String, HashMap<String, Arc<SourceReadQueue>>>>,
    fetcher: Arc<dyn CatalogListFetcher>,
    cipher: Arc<dyn SourceUrlCipher>,
    limits: SyncLimits,
    clock: Arc<dyn CatalogClock>,
}

impl OfferUrlResolver {
    /// Uses the same fetcher and budgets as catalog source synchronization.
    pub fn new(
        fetcher: Arc<dyn CatalogListFetcher>,
        cipher: Arc<dyn SourceUrlCipher>,
        limits: SyncLimits,
    ) -> Self {
        Self {
            queues: Mutex::new(HashMap::new()),
            fetcher,
            cipher,
            limits,
            clock: Arc::new(SystemCatalogClock),
        }
    }

    /// Uses the same clock for ticket selection and playlist expiration checks.
    pub fn with_clock(mut self, clock: Arc<dyn CatalogClock>) -> Self {
        self.clock = clock;
        self
    }

    /// Current time for reading a transfer ticket for this resolver.
    pub fn now(&self) -> DateTime<Utc> {
        self.clock.now()
    }

    fn account_expired(&self, expires_at: Option<DateTime<Utc>>) -> bool {
        expires_at.is_some_and(|expires_at| expires_at <= self.now())
    }

    /// Drop cached and queued reads for a source that no longer supplies downloads.
    pub fn invalidate_source(&self, source_id: &str) {
        let accounts = self
            .queues
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(source_id);
        for queue in accounts.into_iter().flat_map(HashMap::into_values) {
            queue.invalidated.cancel();
        }
    }

    /// Discard queued, active and cached reads for only the changed account.
    pub fn invalidate_account(&self, source_id: &str, account_id: &str) {
        let mut queues = self
            .queues
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(accounts) = queues.get_mut(source_id) {
            if let Some(queue) = accounts.remove(account_id) {
                queue.invalidated.cancel();
            }
            if accounts.is_empty() {
                queues.remove(source_id);
            }
        }
    }

    /// Drop a settled reservation from the warmed URLs, including an ongoing read.
    pub fn forget_offer(&self, source_id: &str, key: &OfferKey) {
        self.forget_source_offers(source_id, HashSet::from([key]));
    }

    /// Releases the cached URLs of a committed reservation batch.
    pub fn forget_offers(&self, keys: Vec<(String, OfferKey)>) {
        let mut by_source = HashMap::<&str, HashSet<&OfferKey>>::new();
        for (source_id, key) in &keys {
            by_source.entry(source_id).or_default().insert(key);
        }
        for (source_id, keys) in by_source {
            self.forget_source_offers(source_id, keys);
        }
    }

    fn forget_source_offers(&self, source_id: &str, keys: HashSet<&OfferKey>) {
        let queues = self
            .queues
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(source_id)
            .map(|accounts| accounts.values().cloned().collect::<Vec<_>>())
            .unwrap_or_default();
        for queue in queues {
            let mut state = queue
                .state
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if let Some(cache) = &mut state.cache {
                for &key in &keys {
                    if cache.urls.get(key).is_some_and(Result::is_ok) {
                        cache.urls.remove(key);
                    }
                }
            }
            if let Some(active) = &mut state.active {
                for &key in &keys {
                    active.keys.remove(key);
                }
            }
            if let Some(pending) = &mut state.pending {
                let waiting = pending
                    .waiting
                    .iter()
                    .filter(|waiter| !waiter.sender.is_closed())
                    .map(|waiter| &waiter.key)
                    .collect::<HashSet<_>>();
                for key in keys.difference(&waiting) {
                    pending.keys.remove(*key);
                }
            }
        }
    }

    /// Resolves one worker's key and warms the cache for the pending batch.
    pub async fn resolve(self: &Arc<Self>, request: OfferUrlRequest) -> ResolveResult {
        self.resolve_inner(request, None).await
    }

    /// Keeps a worker's provider slot while its playlist connection is open.
    pub async fn resolve_with_reservation(
        self: &Arc<Self>,
        request: OfferUrlRequest,
        reservation: Arc<dyn Send + Sync>,
    ) -> ResolveResult {
        self.resolve_inner(request, Some(reservation)).await
    }

    async fn resolve_inner(
        self: &Arc<Self>,
        request: OfferUrlRequest,
        reservation: Option<Arc<dyn Send + Sync>>,
    ) -> ResolveResult {
        if self.account_expired(request.account_expires_at) {
            self.invalidate_account(&request.source_id, &request.account_id);
            return Err(CatalogRefusal::new(refusal::EDIT_CONFLICT));
        }
        let source_id = request.source_id;
        let account_id = request.account_id;
        let version = ReadVersion {
            url_revision: request.revision,
            expires_at: request.account_expires_at,
        };
        let queue = {
            let mut queues = self
                .queues
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            Arc::clone(
                queues
                    .entry(source_id.clone())
                    .or_default()
                    .entry(account_id.clone())
                    .or_default(),
            )
        };
        let (send, wait) = oneshot::channel();
        {
            let mut state = queue
                .state
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if queue.invalidated.is_cancelled()
                || state
                    .version
                    .as_ref()
                    .is_some_and(|current| current.url_revision > version.url_revision)
            {
                return Err(CatalogRefusal::new(refusal::EDIT_CONFLICT));
            }
            state.version = Some(version.clone());
            if request.fresh
                || state
                    .cache
                    .as_ref()
                    .is_some_and(|cache| cache.version != version)
            {
                state.cache = None;
            }
            if let Some(cached) = &mut state.cache {
                let missing_is_current = Instant::now() < cached.missing_expires_at;
                cached.urls.retain(|key, result| {
                    if result.is_err() {
                        missing_is_current
                    } else {
                        request.pending_keys.contains(key) || key == &request.requested_key
                    }
                });
                if let Some(result) = cached.urls.get(&request.requested_key) {
                    if result.is_err() {
                        return result.clone();
                    }
                    return cached
                        .urls
                        .remove(&request.requested_key)
                        .expect("cached offer");
                }
            }
            if state
                .pending
                .as_ref()
                .is_some_and(|current| current.version != version)
                && let Some(stale) = state.pending.take()
            {
                for waiter in stale.waiting {
                    let _ = waiter
                        .sender
                        .send(Err(CatalogRefusal::new(refusal::EDIT_CONFLICT)));
                }
            }
            let waiter = ReadWaiter {
                key: request.requested_key,
                sender: send,
                _reservation: reservation,
            };
            if !request.fresh
                && state.pending.is_none()
                && let Some(active) = &mut state.active
                && active.version == version
                && active.keys.contains(&waiter.key)
                && !active.stop.is_cancelled()
            {
                active.waiting.push(waiter);
            } else {
                state.cache = None;
                let next = state.pending.get_or_insert_with(|| PendingRead {
                    version,
                    account_expires_at: request.account_expires_at,
                    encrypted_playlist: request.encrypted_playlist,
                    keys: HashSet::new(),
                    waiting: Vec::new(),
                });
                next.keys.extend(request.pending_keys);
                next.keys.insert(waiter.key.clone());
                next.waiting.push(waiter);
                if !state.running {
                    state.running = true;
                    tokio::spawn(Arc::clone(self).drain(source_id, account_id, Arc::clone(&queue)));
                }
            }
        }
        let mut wait = ReadReceiver {
            receiver: Some(wait),
            changed: &queue.waiters_changed,
        };
        wait.receiver
            .as_mut()
            .expect("playlist receiver")
            .await
            .unwrap_or_else(|_| Err(CatalogRefusal::new(refusal::SYNC_ABORTED)))
    }

    async fn drain(
        self: Arc<Self>,
        source_id: String,
        account_id: String,
        queue: Arc<SourceReadQueue>,
    ) {
        loop {
            let (version, account_expires_at, encrypted_playlist, keys, stop) = {
                let mut state = queue
                    .state
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                if queue.invalidated.is_cancelled() {
                    if let Some(pending) = state.pending.take() {
                        for waiter in pending.waiting {
                            let _ = waiter
                                .sender
                                .send(Err(CatalogRefusal::new(refusal::EDIT_CONFLICT)));
                        }
                    }
                    return;
                }
                let Some(mut pending) = state.pending.take() else {
                    state.running = false;
                    if state
                        .cache
                        .as_ref()
                        .is_none_or(|cache| cache.urls.is_empty())
                    {
                        let mut queues = self
                            .queues
                            .lock()
                            .unwrap_or_else(|error| error.into_inner());
                        if Arc::strong_count(&queue) == 2
                            && let Some(accounts) = queues.get_mut(&source_id)
                            && accounts
                                .get(&account_id)
                                .is_some_and(|current| Arc::ptr_eq(current, &queue))
                        {
                            accounts.remove(&account_id);
                            if accounts.is_empty() {
                                queues.remove(&source_id);
                            }
                        }
                    }
                    return;
                };
                pending.waiting.retain(|waiter| !waiter.sender.is_closed());
                if pending.waiting.is_empty() {
                    continue;
                }
                let stop = queue.invalidated.child_token();
                state.active = Some(ActiveRead {
                    version: pending.version.clone(),
                    keys: pending.keys.clone(),
                    waiting: pending.waiting,
                    stop: stop.clone(),
                });
                (
                    pending.version,
                    pending.account_expires_at,
                    pending.encrypted_playlist,
                    pending.keys,
                    stop,
                )
            };
            let result = if self.account_expired(account_expires_at) {
                Err(CatalogRefusal::new(refusal::EDIT_CONFLICT))
            } else {
                let playlist = match encrypted_playlist.file() {
                    Some(file) => self
                        .cipher
                        .file_vault()
                        .map(|vault| Playlist::Local(vault.body(file.identity.clone()))),
                    None => self
                        .cipher
                        .decrypt(&encrypted_playlist)
                        .map(Playlist::Remote),
                };
                match playlist {
                    Ok(url) => {
                        let read = read_offer_urls_until(
                            self.fetcher.as_ref(),
                            url,
                            self.limits,
                            keys,
                            stop.clone(),
                        );
                        tokio::pin!(read);
                        loop {
                            tokio::select! {
                                result = &mut read => break result,
                                () = queue.waiters_changed.notified() => {
                                    let mut state = queue.state.lock().unwrap_or_else(|error| error.into_inner());
                                    let active = state.active.as_mut().expect("active playlist read");
                                    if active.waiting.iter().all(|waiter| waiter.sender.is_closed()) {
                                        stop.cancel();
                                    } else {
                                        active.waiting.retain(|waiter| !waiter.sender.is_closed());
                                    }
                                }
                            }
                        }
                    }
                    Err(error) => Err(error),
                }
            };
            let mut state = queue
                .state
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let active = state
                .active
                .take()
                .expect("the source read owns its active batch");
            let stale = queue.invalidated.is_cancelled()
                || state.version.as_ref() != Some(&version)
                || self.account_expired(account_expires_at);
            let served = active
                .waiting
                .iter()
                .map(|waiter| waiter.key.clone())
                .collect::<HashSet<_>>();
            for waiter in active.waiting {
                let outcome = if stale {
                    Err(CatalogRefusal::new(refusal::EDIT_CONFLICT))
                } else {
                    match &result {
                        Ok(urls) => urls
                            .get(&waiter.key)
                            .cloned()
                            .unwrap_or(Err(CatalogRefusal::new(refusal::OFFER_URL_MISSING))),
                        Err(error) => Err(*error),
                    }
                };
                let _ = waiter.sender.send(outcome);
            }
            if !stale
                && state.pending.is_none()
                && let Ok(urls) = result
            {
                state.cache = Some(CachedRead {
                    version,
                    missing_expires_at: Instant::now() + MISSING_CACHE_VALIDITY,
                    urls: urls
                        .into_iter()
                        .filter(|(key, result)| {
                            active.keys.contains(key)
                                && match result {
                                    Ok(_) => !served.contains(key),
                                    Err(error) => error.reason() == refusal::OFFER_URL_MISSING,
                                }
                        })
                        .take(MAX_CACHED_URLS_PER_ACCOUNT)
                        .collect(),
                });
            }
        }
    }
}

/// Opens the original source using its configured fetch policy. The caller
/// supplies one set of pending keys for the source and owns serialization
/// of refreshes and the lifetime of the results.
pub async fn read_offer_urls(
    fetcher: &dyn CatalogListFetcher,
    source_url: SourceUrl,
    limits: SyncLimits,
    keys: HashSet<OfferKey>,
) -> Result<OfferUrls, CatalogRefusal> {
    read_offer_urls_until(
        fetcher,
        Playlist::Remote(source_url),
        limits,
        keys,
        CancellationToken::new(),
    )
    .await
}

enum Playlist {
    Remote(SourceUrl),
    Local(Box<dyn super::CatalogListBody>),
}

async fn read_offer_urls_until(
    fetcher: &dyn CatalogListFetcher,
    playlist: Playlist,
    limits: SyncLimits,
    keys: HashSet<OfferKey>,
    stop: CancellationToken,
) -> Result<OfferUrls, CatalogRefusal> {
    if keys.is_empty() {
        return Ok(HashMap::new());
    }
    let (body, config) = match playlist {
        Playlist::Remote(url) => {
            let body = tokio::select! {
                biased;
                () = stop.cancelled() => return Err(CatalogRefusal::new(refusal::EDIT_CONFLICT)),
                result = fetcher.open(&url) => result?,
            };
            (body, Some(url))
        }
        Playlist::Local(body) => (body, None),
    };
    let handle = Handle::current();
    tokio::task::spawn_blocking(move || {
        scan(
            BodyReader::new(body, handle, Some(stop)),
            config
                .as_ref()
                .map(SourceUrl::expose_raw)
                .unwrap_or_default(),
            M3uLimits {
                max_total_bytes: limits.max_list_bytes,
                ..M3uLimits::default()
            },
            keys,
        )
    })
    .await
    .map_err(|_| CatalogRefusal::new(refusal::SYNC_ABORTED))?
}

fn scan(
    reader: impl BufRead,
    config_url: &str,
    limits: M3uLimits,
    keys: HashSet<OfferKey>,
) -> Result<OfferUrls, CatalogRefusal> {
    let mut parser = M3uParser::with_limits(reader, limits);
    let mut sanitizer = SecretSanitizer::new((!config_url.is_empty()).then_some(config_url));
    let missing = CatalogRefusal::new(refusal::OFFER_URL_MISSING);
    let ambiguous = CatalogRefusal::new(refusal::OFFER_URL_AMBIGUOUS);
    let mut results: OfferUrls = keys.into_iter().map(|key| (key, Err(missing))).collect();

    let mut accepted = false;
    while let Some(item) = parser.next() {
        if parser.stats().looks_like_hls_manifest() {
            return Err(CatalogRefusal::new(refusal::HLS_MANIFEST));
        }
        let entry = match item.map_err(|error| read_refusal(&error))? {
            M3uItem::Header(header) => {
                sanitizer.observe_header(&header);
                continue;
            }
            M3uItem::Entry(entry) => entry,
            // The sync refuses such a list as a whole, so its offers cannot
            // be told missing here.
            M3uItem::Rejected(rejection) if rejection.reason == RejectReason::LineTooLong => {
                return Err(CatalogRefusal::new(refusal::LINE_TOO_LONG).at_line(rejection.line));
            }
            _ => continue,
        };
        let own = sanitizer.observe(&entry)?;
        if config_url.is_empty()
            && super::fetch::validate_file_address(entry.url.expose_raw()).is_err()
        {
            continue;
        }
        let Ok(offer) = normalize_entry(&entry) else {
            continue;
        };
        let offer = match sanitizer.sanitize(&own, offer) {
            SanitizeOutcome::Clean(offer) | SanitizeOutcome::Redacted { offer, .. } => offer,
            SanitizeOutcome::Rejected(_) => continue,
        };
        accepted = true;
        if let Some(result) = results.get_mut(&offer_key(offer.offer())) {
            match result {
                Ok(url) if url.0 != entry.url => {
                    *result = Err(ambiguous);
                }
                Err(reason) if *reason == missing => *result = Ok(OfferUrl(entry.url)),
                _ => {}
            }
        }
    }
    if parser.stats().looks_like_hls_manifest() {
        return Err(CatalogRefusal::new(refusal::HLS_MANIFEST));
    }
    if !accepted {
        let stats = parser.stats();
        let looks_like_m3u =
            stats.bytes_read == 0 || stats.header_lines > 0 || stats.entries_accepted > 0;
        return Err(CatalogRefusal::new(if looks_like_m3u {
            refusal::EMPTY
        } else {
            refusal::NOT_M3U
        }));
    }
    Ok(results)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog_sources::SnapshotBuilder;
    use crate::catalog_sources::fetch::{CatalogListBody, UploadedListBody};
    use async_trait::async_trait;
    use futures_util::poll;
    use std::time::Duration;
    use tokio::sync::{Semaphore, mpsc};

    const CONFIG: &str = "https://example.invalid/catalog";
    const SINGLE: &str = "#EXTM3U\n#EXTINF:-1,Example Film (2024)\nhttps://example.invalid/movie/user/synthetic-secret/1.mkv\n";
    const DUPLICATE: &str = "#EXTINF:-1,Example Film (2024)\nhttps://example.invalid/movie/user/synthetic-secret/1.mkv\n";
    const CONFLICT: &str = "#EXTINF:-1,Example Film (2024)\nhttps://example.invalid/movie/user/synthetic-secret/2.mkv\n";

    fn fixture_key(playlist: &str) -> OfferKey {
        let mut builder = SnapshotBuilder::new(Some(CONFIG));
        M3uParser::with_limits(playlist.as_bytes(), M3uLimits::default())
            .find_map(|item| builder.push(&item.unwrap()).unwrap())
            .expect("fixture produces a synchronized offer")
            .offer_key()
            .clone()
    }

    #[test]
    fn a_rejected_local_url_does_not_make_a_valid_offer_ambiguous() {
        let key = fixture_key(SINGLE);
        let list = format!(
            "{SINGLE}{}",
            CONFLICT.replace("example.invalid", "127.0.0.1")
        );
        let result = scan(
            list.as_bytes(),
            "",
            M3uLimits::default(),
            HashSet::from([key.clone()]),
        )
        .unwrap();
        assert!(
            result[&key]
                .as_ref()
                .unwrap()
                .expose_raw()
                .contains("example.invalid")
        );
    }

    #[test]
    fn repeated_url_is_accepted_and_later_distinct_url_is_ambiguous() {
        let key = fixture_key(SINGLE);
        let duplicates = format!("{SINGLE}{DUPLICATE}");
        let read = |playlist: &str| {
            scan(
                playlist.as_bytes(),
                CONFIG,
                M3uLimits::default(),
                HashSet::from([key.clone()]),
            )
            .unwrap()
        };
        let result = read(&duplicates);
        assert!(result[&key].is_ok());
        assert!(!format!("{result:?}").contains("synthetic-secret"));
        let conflict = format!("{duplicates}{CONFLICT}{DUPLICATE}");
        assert_eq!(
            read(&conflict)[&key].as_ref().unwrap_err().reason(),
            refusal::OFFER_URL_AMBIGUOUS
        );
        assert_eq!(
            read(&SINGLE.replace("Example Film", "Different Film"))[&key]
                .as_ref()
                .unwrap_err()
                .reason(),
            refusal::OFFER_URL_MISSING
        );
        let too_long = format!(
            "{SINGLE}{}\n",
            "x".repeat(M3uLimits::default().max_line_bytes + 1)
        );
        for (playlist, reason) in [
            ("", refusal::EMPTY),
            ("#EXTM3U\n", refusal::EMPTY),
            ("<html>error</html>\n", refusal::NOT_M3U),
            (too_long.as_str(), refusal::LINE_TOO_LONG),
        ] {
            assert_eq!(
                scan(
                    playlist.as_bytes(),
                    CONFIG,
                    M3uLimits::default(),
                    HashSet::from([key.clone()])
                )
                .unwrap_err()
                .reason(),
                reason
            );
        }
    }

    struct ControlledFetcher {
        playlist: String,
        opened: mpsc::UnboundedSender<()>,
        release: Semaphore,
    }

    #[async_trait]
    impl CatalogListFetcher for ControlledFetcher {
        async fn open(&self, _: &SourceUrl) -> Result<Box<dyn CatalogListBody>, CatalogRefusal> {
            self.opened.send(()).unwrap();
            self.release.acquire().await.unwrap().forget();
            Ok(Box::new(UploadedListBody::new(Arc::new(
                self.playlist.as_bytes().to_vec(),
            ))))
        }
    }

    struct FixtureCipher;

    impl SourceUrlCipher for FixtureCipher {
        fn encrypt(&self, _: &SourceUrl) -> Result<EncryptedSourceUrl, CatalogRefusal> {
            Ok(
                EncryptedSourceUrl::parse("enc:v1:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA==".into())
                    .unwrap(),
            )
        }

        fn decrypt(&self, _: &EncryptedSourceUrl) -> Result<SourceUrl, CatalogRefusal> {
            SourceUrl::parse(CONFIG)
        }
    }

    #[tokio::test]
    async fn expiring_an_account_discards_its_active_read_and_skips_its_queued_read() {
        struct FixedClock(Mutex<DateTime<Utc>>);

        impl CatalogClock for FixedClock {
            fn now(&self) -> DateTime<Utc> {
                *self.0.lock().unwrap()
            }
        }

        tokio::time::timeout(Duration::from_secs(60), async {
            let (opened, mut starts) = mpsc::unbounded_channel();
            let fetcher = Arc::new(ControlledFetcher {
                playlist: SINGLE.into(),
                opened,
                release: Semaphore::new(0),
            });
            let cipher = Arc::new(FixtureCipher);
            let encrypted_playlist = cipher.encrypt(&SourceUrl::parse(CONFIG).unwrap()).unwrap();
            let now = DateTime::from_timestamp(1_900_000_000, 0).unwrap();
            let expires_at = now + chrono::Duration::seconds(1);
            let clock = Arc::new(FixedClock(Mutex::new(now)));
            let resolver = Arc::new(
                OfferUrlResolver::new(fetcher.clone(), cipher, SyncLimits::default())
                    .with_clock(clock.clone()),
            );
            let request = |account_id: &str, account_expires_at, fresh| OfferUrlRequest {
                source_id: "source-a".into(),
                account_id: account_id.into(),
                revision: 1,
                account_expires_at,
                encrypted_playlist: encrypted_playlist.clone(),
                requested_key: fixture_key(SINGLE),
                pending_keys: HashSet::new(),
                fresh,
            };
            let first = resolver.resolve(request("account-a", Some(expires_at), false));
            tokio::pin!(first);
            assert!(poll!(&mut first).is_pending());
            assert_eq!(starts.recv().await, Some(()));
            let queued = resolver.resolve(request("account-a", Some(expires_at), true));
            tokio::pin!(queued);
            assert!(poll!(&mut queued).is_pending());

            *clock.0.lock().unwrap() = expires_at;
            fetcher.release.add_permits(1);
            assert_eq!(first.await.unwrap_err().reason(), refusal::EDIT_CONFLICT);
            assert_eq!(queued.await.unwrap_err().reason(), refusal::EDIT_CONFLICT);
            assert!(starts.try_recv().is_err());

            let next = resolver.resolve(request("account-b", None, false));
            tokio::pin!(next);
            assert!(poll!(&mut next).is_pending());
            assert_eq!(starts.recv().await, Some(()));
            fetcher.release.add_permits(1);
            next.await.unwrap();
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn dropping_the_last_waiter_cancels_the_playlist_read() {
        tokio::time::timeout(Duration::from_secs(60), async {
            let (opened, mut starts) = mpsc::unbounded_channel();
            let fetcher = Arc::new(ControlledFetcher {
                playlist: SINGLE.into(),
                opened,
                release: Semaphore::new(0),
            });
            let cipher = Arc::new(FixtureCipher);
            let encrypted_playlist = cipher.encrypt(&SourceUrl::parse(CONFIG).unwrap()).unwrap();
            let resolver = Arc::new(OfferUrlResolver::new(
                fetcher.clone(),
                cipher,
                SyncLimits::default(),
            ));
            let request = || OfferUrlRequest {
                source_id: "source-a".into(),
                account_id: "account-a".into(),
                account_expires_at: None,
                revision: 1,
                encrypted_playlist: encrypted_playlist.clone(),
                requested_key: fixture_key(SINGLE),
                pending_keys: HashSet::new(),
                fresh: true,
            };
            let mut cancelled = Box::pin(resolver.resolve(request()));
            assert!(poll!(&mut cancelled).is_pending());
            assert_eq!(starts.recv().await, Some(()));
            drop(cancelled);

            let mut next = Box::pin(resolver.resolve(request()));
            assert!(poll!(&mut next).is_pending());
            assert_eq!(starts.recv().await, Some(()));
            fetcher.release.add_permits(1);
            next.await.unwrap();
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn editing_an_account_during_an_active_read_refuses_the_old_link() {
        tokio::time::timeout(Duration::from_secs(60), async {
            let (opened, mut starts) = mpsc::unbounded_channel();
            let fetcher = Arc::new(ControlledFetcher {
                playlist: SINGLE.into(),
                opened,
                release: Semaphore::new(0),
            });
            let cipher = Arc::new(FixtureCipher);
            let encrypted_playlist = cipher.encrypt(&SourceUrl::parse(CONFIG).unwrap()).unwrap();
            let resolver = Arc::new(OfferUrlResolver::new(
                fetcher.clone(),
                cipher,
                SyncLimits::default(),
            ));
            let request = |revision| OfferUrlRequest {
                source_id: "source-a".into(),
                account_id: "fixture-account".into(),
                account_expires_at: None,
                revision,
                encrypted_playlist: encrypted_playlist.clone(),
                requested_key: fixture_key(SINGLE),
                pending_keys: HashSet::new(),
                fresh: false,
            };
            let first = resolver.resolve(request(1));
            tokio::pin!(first);
            assert!(poll!(&mut first).is_pending());
            assert_eq!(starts.recv().await, Some(()));

            resolver.invalidate_source("source-a");
            fetcher.release.add_permits(1);
            assert_eq!(first.await.unwrap_err().reason(), refusal::EDIT_CONFLICT);

            let edited = resolver.resolve(request(2));
            tokio::pin!(edited);
            assert!(poll!(&mut edited).is_pending());
            assert_eq!(starts.recv().await, Some(()));
            fetcher.release.add_permits(1);
            edited.await.unwrap();
        })
        .await
        .unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn pending_jobs_share_reads_and_cache_missing_keys_until_invalidation() {
        tokio::time::timeout(Duration::from_mins(5), async {
            let (opened, mut starts) = mpsc::unbounded_channel();
            let second_offer = SINGLE
                .replace("Example Film", "Other Film")
                .replace("/1.mkv", "/2.mkv");
            let third_offer = SINGLE
                .replace("Example Film", "Third Film")
                .replace("/1.mkv", "/3.mkv");
            let fetcher = Arc::new(ControlledFetcher {
                playlist: format!(
                    "{SINGLE}{}{}",
                    second_offer.strip_prefix("#EXTM3U\n").unwrap(),
                    third_offer.strip_prefix("#EXTM3U\n").unwrap(),
                ),
                opened,
                release: Semaphore::new(0),
            });
            let cipher = Arc::new(FixtureCipher);
            let encrypted_playlist = cipher.encrypt(&SourceUrl::parse(CONFIG).unwrap()).unwrap();
            let resolver = Arc::new(OfferUrlResolver::new(
                fetcher.clone(),
                cipher,
                SyncLimits::default(),
            ));
            let key = fixture_key(SINGLE);
            let other_key = fixture_key(&second_offer);
            let third_key = fixture_key(&third_offer);
            let missing_key = fixture_key(&SINGLE.replace("Example Film", "Missing Film"));
            let request = |requested_key, fresh| OfferUrlRequest {
                source_id: "source-a".into(),
                account_id: "fixture-account".into(),
                account_expires_at: None,
                revision: 1,
                encrypted_playlist: encrypted_playlist.clone(),
                requested_key,
                pending_keys: HashSet::from([
                    key.clone(),
                    other_key.clone(),
                    third_key.clone(),
                    missing_key.clone(),
                ]),
                fresh,
            };
            let first = resolver.resolve(request(key.clone(), false));
            tokio::pin!(first);
            assert!(poll!(&mut first).is_pending());
            assert_eq!(starts.recv().await, Some(()));

            let second = resolver.resolve(request(key.clone(), false));
            tokio::pin!(second);
            assert!(poll!(&mut second).is_pending());
            assert!(starts.try_recv().is_err());
            fetcher.release.add_permits(1);
            assert_eq!(first.await.unwrap(), second.await.unwrap());

            for _ in 0..2 {
                resolver.forget_offer("source-a", &missing_key);
                assert_eq!(
                    resolver
                        .resolve(request(missing_key.clone(), false))
                        .await
                        .unwrap_err()
                        .reason(),
                    refusal::OFFER_URL_MISSING,
                );
                assert!(starts.try_recv().is_err());
            }

            for key in [&other_key, &third_key] {
                tokio::time::advance(MISSING_CACHE_VALIDITY + Duration::from_secs(1)).await;
                let queued = resolver.resolve(request(key.clone(), false));
                tokio::pin!(queued);
                assert!(matches!(poll!(&mut queued), std::task::Poll::Ready(Ok(_))));
                assert!(starts.try_recv().is_err());
            }

            let expired = resolver.resolve(request(missing_key.clone(), false));
            tokio::pin!(expired);
            assert!(poll!(&mut expired).is_pending());
            assert_eq!(starts.recv().await, Some(()));
            fetcher.release.add_permits(1);
            assert_eq!(
                expired.await.unwrap_err().reason(),
                refusal::OFFER_URL_MISSING
            );

            resolver.forget_offers(vec![
                ("source-a".into(), other_key.clone()),
                ("source-a".into(), missing_key.clone()),
            ]);
            let still_cached = resolver.resolve(request(third_key.clone(), false));
            tokio::pin!(still_cached);
            assert!(matches!(
                poll!(&mut still_cached),
                std::task::Poll::Ready(Ok(_))
            ));
            assert!(starts.try_recv().is_err());
            let evicted = resolver.resolve(request(other_key.clone(), false));
            tokio::pin!(evicted);
            assert!(poll!(&mut evicted).is_pending());
            assert_eq!(starts.recv().await, Some(()));
            fetcher.release.add_permits(1);
            evicted.await.unwrap();

            // Expiration can select a new account without a configuration edit.
            let switched = resolver.resolve(OfferUrlRequest {
                account_id: "renewed-account".into(),
                ..request(third_key.clone(), false)
            });
            tokio::pin!(switched);
            assert!(poll!(&mut switched).is_pending());
            assert_eq!(starts.recv().await, Some(()));
            fetcher.release.add_permits(1);
            switched.await.unwrap();

            resolver.invalidate_source("source-a");
            let resumed = resolver.resolve(request(missing_key.clone(), false));
            tokio::pin!(resumed);
            assert!(poll!(&mut resumed).is_pending());
            assert_eq!(starts.recv().await, Some(()));
            let third = resolver.resolve(request(missing_key.clone(), false));
            tokio::pin!(third);
            assert!(poll!(&mut third).is_pending());
            assert!(starts.try_recv().is_err());
            fetcher.release.add_permits(1);
            for result in [resumed.await, third.await] {
                assert_eq!(result.unwrap_err().reason(), refusal::OFFER_URL_MISSING);
            }
            assert!(starts.try_recv().is_err());
        })
        .await
        .unwrap();
    }
}
