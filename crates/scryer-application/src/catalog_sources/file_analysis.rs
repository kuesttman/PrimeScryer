//! A preview never starts a sync. Keep only counts, bounded server fingerprints
//! and (until the first mismatch) the single candidate account.
use std::collections::{HashSet, VecDeque};
use std::fmt;
use std::io::{BufReader, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use chrono::{DateTime, Utc};
use flate2::read::MultiGzDecoder;
use primescryer_m3u::{M3uEntry, M3uError, M3uItem, M3uLimits, M3uParser, UrlFormat, XtreamKind};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

use super::SourceUrlCipher;
use super::accounts::AccountAddress;
use super::fetch::{CatalogListBody, MAX_LIST_BYTES};
use super::refusal::{self, CatalogRefusal};
use super::stored_files::{
    Activation, FileIdentity, FileStore, SpaceReservation, StoredFile, failed,
};
use super::sync_service::BodyReader;
use super::{CatalogClock, EntryRejection, ItemOutcome, OfferKind, normalize_item};
use crate::helpers::{HashDomain, blake3_identity_bytes};

const MAX_SERVERS: usize = 64;
const MAX_RUNNING: usize = 4;
const MAX_PENDING: usize = 64;
const MAX_PER_OWNER: usize = 4;
const TTL: chrono::Duration = chrono::Duration::minutes(10);

fn invalid() -> CatalogRefusal {
    CatalogRefusal::new(refusal::FILE_INVALID)
}

fn busy() -> CatalogRefusal {
    CatalogRefusal::new(refusal::FILE_ANALYSIS_BUSY)
}

#[derive(PartialEq, Eq)]
struct Credentials {
    server: Zeroizing<String>,
    username: Zeroizing<String>,
    password: Zeroizing<String>,
}

impl fmt::Debug for Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Credentials(<redacted>)")
    }
}

impl Credentials {
    fn address(&self) -> AccountAddress {
        AccountAddress::Xtream {
            server: self.server.clone(),
            username: self.username.clone(),
            password: self.password.clone(),
        }
    }

    fn from_entry(entry: &M3uEntry, server: String) -> Option<Self> {
        // The parser validates the numeric id and extension syntax, but also
        // accepts missing extensions and empty path segments. Require the
        // original path to match exactly, before any URL normalization.
        if !matches!(
            &entry.url_facts.format,
            UrlFormat::XtreamPath {
                kind: XtreamKind::Movie | XtreamKind::Series,
                prefixed: true,
                ..
            }
        ) {
            return None;
        }
        let (_, rest) = entry.url.expose_raw().split_once("://")?;
        let (authority, path) = rest.split_once('/')?;
        if authority.contains('@') || path.contains(['?', '#', '\\']) {
            return None;
        }
        let mut parts = path.split('/');
        let _family = parts.next()?;
        let username = parts.next()?;
        let password = parts.next()?;
        if !parts.next()?.contains('.') || parts.next().is_some() {
            return None;
        }
        Some(Self {
            server: Zeroizing::new(server),
            username: credential(username)?,
            password: credential(password)?,
        })
    }
}

fn credential(raw: &str) -> Option<Zeroizing<String>> {
    if raw.split('%').skip(1).any(|part| {
        !part
            .as_bytes()
            .get(..2)
            .is_some_and(|pair| pair.iter().all(u8::is_ascii_hexdigit))
    }) {
        return None;
    }
    // Escapes that do not decode to text would be stored as a wrong password.
    let value = Zeroizing::new(match super::secrets::percent_decode(raw) {
        Some(decoded) => decoded,
        None if raw.contains('%') => return None,
        None => raw.to_owned(),
    });
    if value.trim().is_empty() || value.contains('\u{fffd}') || value.chars().any(char::is_control)
    {
        return None;
    }
    Some(value)
}

#[derive(Default, Debug)]
struct Inspection {
    movies: u64,
    episodes: u64,
    live: u64,
    rejected: u64,
    servers: HashSet<[u8; 32]>,
    servers_capped: bool,
    credentials: Option<Credentials>,
    divergent: bool,
    titles: Option<HashSet<[u8; 32]>>,
    size: i64,
}

impl Inspection {
    fn observe(&mut self, item: &M3uItem) -> Result<(), CatalogRefusal> {
        match normalize_item(item) {
            ItemOutcome::Header => return Ok(()),
            ItemOutcome::Refused(error) => return Err(error),
            ItemOutcome::Rejected(EntryRejection::LiveChannel) => {
                self.live += 1;
                // Group names and segmented extensions are only hints. Both
                // /live/ and the short Xtream path have a Live URL kind.
                if let M3uItem::Entry(entry) = item
                    && matches!(
                        &entry.url_facts.format,
                        UrlFormat::XtreamPath {
                            kind: XtreamKind::Live,
                            ..
                        }
                    )
                {
                    return Ok(());
                }
            }
            ItemOutcome::Offer(offer) => {
                if let Some(titles) = &mut self.titles
                    && offer.kind != OfferKind::Unknown
                {
                    let title = format!(
                        "{:?}/{:?}/{}",
                        offer.kind, offer.year, offer.title_normalized
                    );
                    titles.insert(blake3_identity_bytes(
                        HashDomain::CatalogSourceCredentialIdentity,
                        &title,
                    ));
                    if titles.len() > super::domain::MAX_ENTRIES_PER_SNAPSHOT as usize {
                        return Err(CatalogRefusal::new(refusal::FILE_TOO_LARGE));
                    }
                }
                match offer.kind {
                    OfferKind::Movie => self.movies += 1,
                    OfferKind::Episode => self.episodes += 1,
                    OfferKind::Unknown => self.rejected += 1,
                }
            }
            ItemOutcome::Rejected(_) => self.rejected += 1,
        }
        // Even an entry with a rejected title can contradict the account.
        // An unreadable address cannot be proved to belong to it either.
        let candidate = match item {
            M3uItem::Entry(entry) => self.candidate(entry),
            _ => None,
        };
        if !self.divergent {
            match (&self.credentials, candidate) {
                (None, Some(first)) => self.credentials = Some(first),
                (Some(first), Some(next)) if first == &next => {}
                _ => {
                    self.divergent = true;
                    self.credentials = None;
                }
            }
        }
        Ok(())
    }

    fn candidate(&mut self, entry: &M3uEntry) -> Option<Credentials> {
        let facts = &entry.url_facts;
        let host = facts.host.as_deref()?;
        let mut server = format!("{}://{host}", facts.scheme);
        if let Some(port) = facts.port {
            server.push(':');
            server.push_str(&port.to_string());
        }
        if !self.servers_capped {
            let key = blake3_identity_bytes(HashDomain::CatalogSourceCredentialIdentity, &server);
            if self.servers.len() < MAX_SERVERS {
                self.servers.insert(key);
            } else if !self.servers.contains(&key) {
                self.servers_capped = true;
            }
        }
        if self.divergent {
            return None;
        }
        Credentials::from_entry(entry, server)
    }
}

fn read_error(error: std::io::Error) -> CatalogRefusal {
    // BodyReader preserves the transport refusal inside the I/O error.
    error
        .get_ref()
        .and_then(|cause| cause.downcast_ref::<CatalogRefusal>())
        .copied()
        .unwrap_or_else(invalid)
}

fn inspect(reader: impl Read, limit: u64) -> Result<Inspection, CatalogRefusal> {
    inspect_upload(reader, limit, None)
}

fn inspect_upload(
    reader: impl Read,
    limit: u64,
    output: Option<&mut dyn Write>,
) -> Result<Inspection, CatalogRefusal> {
    // Probe one byte past the wire limit. A plain Take(limit) would turn
    // truncation at a member or entry boundary into a successful EOF.
    let mut wire = reader.take(limit + 1);
    let mut magic = [0; 2];
    wire.read_exact(&mut magic).map_err(read_error)?;
    let input = magic.as_slice().chain(&mut wire);
    let result = if magic == [0x1f, 0x8b] {
        parse_upload(MultiGzDecoder::new(input), limit, output)
    } else {
        parse_upload(input, limit, output)
    };
    if wire.limit() == 0 {
        return Err(CatalogRefusal::new(refusal::FILE_TOO_LARGE));
    }
    result
}

struct Tee<'a, R>(R, &'a mut dyn Write);

impl<R: Read> Read for Tee<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.0.read(buf)?;
        self.1.write_all(&buf[..n]).map_err(|error| {
            std::io::Error::other(
                error
                    .get_ref()
                    .and_then(|inner| inner.downcast_ref::<CatalogRefusal>())
                    .copied()
                    .unwrap_or_else(failed),
            )
        })?;
        Ok(n)
    }
}

fn parse_upload(
    reader: impl Read,
    limit: u64,
    output: Option<&mut dyn Write>,
) -> Result<Inspection, CatalogRefusal> {
    match output {
        Some(out) => parse(Tee(reader.take(limit + 1), out), limit, true),
        None => parse(reader, limit, false),
    }
}

fn parse(reader: impl Read, limit: u64, storage: bool) -> Result<Inspection, CatalogRefusal> {
    let limits = M3uLimits {
        max_total_bytes: limit,
        ..M3uLimits::default()
    };
    let mut parser = M3uParser::with_limits(BufReader::new(reader), limits);
    let mut result = Inspection {
        titles: storage.then(HashSet::new),
        ..Default::default()
    };
    let mut first_address_error = None;
    for item in parser.by_ref() {
        let item = item.map_err(|error| match error {
            M3uError::Read(error) => read_error(error),
            M3uError::TotalBytesExceeded { .. } => CatalogRefusal::new(refusal::FILE_TOO_LARGE),
            _ => invalid(),
        })?;
        if let M3uItem::Entry(entry) = &item
            && let Err(error) = super::fetch::validate_file_address(entry.url.expose_raw())
        {
            first_address_error.get_or_insert(error);
            // Do not silently convert the remaining entries to a single account.
            result.rejected += 1;
            result.divergent = true;
            result.credentials = None;
            continue;
        }
        result.observe(&item)?;
    }
    let stats = parser.stats();
    result.size = stats.bytes_read as i64;
    if stats.looks_like_hls_manifest() {
        return Err(CatalogRefusal::new(refusal::HLS_MANIFEST));
    }
    if result.movies + result.episodes == 0
        && let Some(error) = first_address_error
    {
        return Err(error);
    }
    if stats.header_lines == 0 && stats.entries_accepted == 0 {
        return Err(invalid());
    }
    Ok(result)
}

/// The only information returned across the HTTP boundary.
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileSummary {
    movies: u64,
    episodes: u64,
    live: u64,
    rejected: u64,
    servers: usize,
    servers_capped: bool,
    convertible: bool,
    reason: Option<&'static str>,
    analysis_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    added: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    removed: Option<usize>,
}

struct Pending {
    id: String,
    reserved: bool,
    owner: String,
    expires: DateTime<Utc>,
    address: AccountAddress,
}

#[derive(Default)]
struct State {
    running: HashSet<String>,
    pending: VecDeque<Pending>,
    expiring: bool,
}

impl State {
    fn check_stage(&mut self, owner: &str, now: DateTime<Utc>) -> Result<(), CatalogRefusal> {
        self.pending.retain(|entry| entry.expires > now);
        if self
            .pending
            .iter()
            .filter(|entry| {
                entry.owner == owner && matches!(entry.address, AccountAddress::File(_))
            })
            .count()
            >= MAX_PER_OWNER
        {
            return Err(CatalogRefusal::new(refusal::FILE_PENDING_LIMIT));
        }
        if self.pending.len() >= MAX_PENDING {
            return Err(busy());
        }
        Ok(())
    }

    // Check before reading the body and again before insertion. Only evict
    // after a successful analysis, in insertion order even for equal clocks.
    fn replacement(
        &mut self,
        owner: &str,
        now: DateTime<Utc>,
    ) -> Result<Option<usize>, CatalogRefusal> {
        self.pending.retain(|entry| entry.expires > now);
        let preview = |entry: &Pending| {
            entry.owner == owner && !matches!(entry.address, AccountAddress::File(_))
        };
        if self.pending.iter().filter(|entry| preview(entry)).count() >= MAX_PER_OWNER {
            return self
                .pending
                .iter()
                .position(|entry| preview(entry) && !entry.reserved)
                .map(Some)
                .ok_or_else(busy);
        }
        if self.pending.len() >= MAX_PENDING {
            return Err(busy());
        }
        Ok(None)
    }
}

/// All file IDs used by one mutation. Dropping a failed or cancelled
/// mutation releases its reservations without changing their deadlines.
pub struct FileReservations<'a> {
    files: &'a FileAnalyses,
    owner: &'a str,
    ids: HashSet<String>,
}

impl FileReservations<'_> {
    pub fn reserve(&mut self, id: &str) -> Result<AccountAddress, CatalogRefusal> {
        let mut state = self.files.state.lock().unwrap_or_else(|e| e.into_inner());
        let now = self.files.clock.now();
        let entry = state
            .pending
            .iter_mut()
            .find(|entry| {
                entry.id == id
                    && entry.owner == self.owner
                    && !entry.reserved
                    && entry.expires > now
            })
            .ok_or_else(|| CatalogRefusal::new(refusal::FILE_ANALYSIS_INVALID))?;
        self.ids.insert(entry.id.clone());
        entry.reserved = true;
        Ok(entry.address.clone())
    }

    pub(super) fn commit(mut self) {
        if !self.ids.is_empty() {
            let mut state = self.files.state.lock().unwrap_or_else(|e| e.into_inner());
            state.pending.retain(|entry| !self.ids.contains(&entry.id));
            self.ids.clear();
        }
    }
}

impl Drop for FileReservations<'_> {
    fn drop(&mut self) {
        if self.ids.is_empty() {
            return;
        }
        let mut state = self.files.state.lock().unwrap_or_else(|e| e.into_inner());
        for entry in &mut state.pending {
            if self.ids.contains(&entry.id) {
                entry.reserved = false;
            }
        }
    }
}

/// One bounded store per catalog runtime. Both transports share it.
pub struct FileAnalyses {
    clock: Arc<dyn CatalogClock>,
    cleanup: Arc<tokio::sync::Notify>,
    sync_wake: OnceLock<Arc<tokio::sync::Notify>>,
    sync_requested: AtomicBool,
    earlier_expiry: Arc<tokio::sync::Notify>,
    started: std::sync::Once,
    state: Mutex<State>,
    reserved_bytes: Arc<Mutex<u64>>,
    inventory: Mutex<super::stored_files::Inventory>,
    storage: Option<(Arc<dyn FileStore>, Arc<dyn SourceUrlCipher>)>,
}

struct Permit(Arc<FileAnalyses>, String);

impl Drop for Permit {
    fn drop(&mut self) {
        self.0
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .running
            .remove(&self.1);
    }
}

impl FileAnalyses {
    pub(super) fn new(clock: Arc<dyn CatalogClock>) -> Self {
        Self {
            clock,
            state: Mutex::default(),
            reserved_bytes: Arc::default(),
            inventory: Mutex::default(),
            storage: None,
            cleanup: Arc::default(),
            sync_wake: OnceLock::new(),
            sync_requested: AtomicBool::new(false),
            earlier_expiry: Arc::default(),
            started: std::sync::Once::new(),
        }
    }

    fn begin(self: &Arc<Self>, owner: &str) -> Result<Permit, CatalogRefusal> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.replacement(owner, self.clock.now())?;
        self.permit(&mut state, owner)
    }

    fn permit(self: &Arc<Self>, state: &mut State, owner: &str) -> Result<Permit, CatalogRefusal> {
        if state.running.len() >= MAX_RUNNING || !state.running.insert(owner.to_owned()) {
            return Err(busy());
        }
        Ok(Permit(self.clone(), owner.to_owned()))
    }

    pub async fn analyze(
        self: &Arc<Self>,
        owner: &str,
        body: Box<dyn CatalogListBody>,
    ) -> Result<FileSummary, CatalogRefusal> {
        let permit = self.begin(owner)?;
        let stop = CancellationToken::new();
        let reader = BodyReader::new(body, tokio::runtime::Handle::current(), Some(stop.clone()));
        let _cancel_on_disconnect = stop.drop_guard();
        // Keep the slot until the blocking reader exits, even on cancellation.
        let (result, _permit) =
            tokio::task::spawn_blocking(move || (inspect(reader, MAX_LIST_BYTES), permit))
                .await
                .map_err(|_| invalid())?;
        self.finish(owner, result?)
    }

    fn finish(
        self: &Arc<Self>,
        owner: &str,
        result: Inspection,
    ) -> Result<FileSummary, CatalogRefusal> {
        let live_only =
            result.live > 0 && result.movies == 0 && result.episodes == 0 && result.rejected == 0;
        let analysis_id = if let Some(credentials) = result.credentials.filter(|_| !live_only) {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let now = self.clock.now();
            if let Some(index) = state.replacement(owner, now)? {
                state.pending.remove(index);
            }
            let id = uuid::Uuid::new_v4().to_string();
            state.pending.push_back(Pending {
                id: id.clone(),
                reserved: false,
                owner: owner.to_owned(),
                expires: now + TTL,
                address: credentials.address(),
            });
            if !state.expiring {
                state.expiring = true;
                Self::expire(Arc::downgrade(self));
            } else {
                self.earlier_expiry.notify_one();
            }
            Some(id)
        } else {
            None
        };
        Ok(FileSummary {
            movies: result.movies,
            episodes: result.episodes,
            live: result.live,
            rejected: result.rejected,
            servers: result.servers.len(),
            servers_capped: result.servers_capped,
            convertible: analysis_id.is_some(),
            reason: analysis_id.is_none().then_some(if live_only {
                refusal::FILE_NO_MOVIES_OR_SERIES
            } else {
                refusal::FILE_NOT_CONVERTIBLE
            }),
            analysis_id,
            added: None,
            removed: None,
        })
    }

    // One sleeper, even if many previews are immediately consumed. No strong
    // reference to the runtime or any credentials survives across the wait.
    fn expire(store: std::sync::Weak<Self>) {
        tokio::spawn(async move {
            while let Some(files) = store.upgrade() {
                let delay = {
                    let mut state = files.state.lock().unwrap_or_else(|e| e.into_inner());
                    let now = files.clock.now();
                    state.pending.retain(|entry| entry.expires > now);
                    let Some(next) = state.pending.iter().map(|entry| entry.expires).min() else {
                        state.expiring = false;
                        return;
                    };
                    (next - now).to_std().unwrap_or_default()
                };
                let earlier = files.earlier_expiry.clone();
                drop(files);
                tokio::select! {
                    _ = tokio::time::sleep(delay) => {}
                    _ = earlier.notified() => {}
                }
            }
        });
    }

    /// Called only after the configuration permission and step-up checks.
    pub fn reservations<'a>(&'a self, owner: &'a str) -> FileReservations<'a> {
        FileReservations {
            files: self,
            owner,
            ids: HashSet::new(),
        }
    }

    #[cfg(feature = "test-support")]
    pub fn is_running_for_test(&self, owner: &str) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .running
            .contains(owner)
    }
}

impl FileAnalyses {
    pub(super) fn configured(
        clock: Arc<dyn CatalogClock>,
        store: Arc<dyn FileStore>,
        cipher: Arc<dyn SourceUrlCipher>,
    ) -> Self {
        Self {
            storage: Some((store, cipher)),
            ..Self::new(clock)
        }
    }

    /// The worker also uses this signal for comparison-only follow-ups.
    pub fn bind_sync_wake(&self, wake: Arc<tokio::sync::Notify>) {
        let _ = self.sync_wake.set(wake);
    }

    pub(crate) fn signal_sync(&self) {
        if let Some(wake) = self.sync_wake.get() {
            self.restore_sync_request();
            wake.notify_one();
        }
    }

    pub(crate) fn restore_sync_request(&self) {
        self.sync_requested.store(true, Ordering::Release);
    }

    /// Coalesce activations into one pass that includes due sources.
    pub fn take_sync_request(&self) -> bool {
        self.sync_requested.swap(false, Ordering::AcqRel)
    }

    pub(super) fn signal_cleanup(&self) {
        self.cleanup.notify_one();
    }

    pub(super) fn start_cleanup(self: &Arc<Self>) {
        if self.storage.is_none() {
            return;
        }
        self.started.call_once(|| {
            let weak = Arc::downgrade(self);
            let signal = self.cleanup.clone();
            tokio::spawn(async move {
                let mut audit = 0u8;
                while let Some(files) = weak.upgrade() {
                    if files.cleanup_step(audit == 0).await.is_err() {
                        tracing::warn!(
                            reason = refusal::FILE_DISCARD_FAILED,
                            "catalog file cleanup deferred"
                        );
                    }
                    audit = (audit + 1) % 60;
                    drop(files);
                    tokio::select! {
                        _ = signal.notified() => {}
                        _ = tokio::time::sleep(std::time::Duration::from_secs(60)) => {}
                    }
                }
            });
        });
    }

    pub async fn cleanup_step(&self, audit: bool) -> crate::AppResult<usize> {
        let Some((store, cipher)) = &self.storage else {
            return Ok(0);
        };
        let vault = cipher
            .file_vault()
            .map_err(CatalogRefusal::into_app_error)?;
        if audit {
            vault.audit(store.clone()).await.report(&self.inventory);
        }
        vault.clean(store.as_ref(), self.clock.now()).await
    }

    /// The browser repeats only a mixed upload. A replacement is explicitly
    /// selected on its account. No client-supplied string becomes a path.
    pub async fn stage(
        self: &Arc<Self>,
        owner: &str,
        account: Option<String>,
        body: Box<dyn CatalogListBody>,
    ) -> crate::AppResult<FileSummary> {
        let permit = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state
                .check_stage(owner, self.clock.now())
                .and_then(|()| self.permit(&mut state, owner))
                .map_err(CatalogRefusal::into_app_error)?
        };
        let (store, cipher) = self
            .storage
            .as_ref()
            .ok_or_else(|| failed().into_app_error())?;
        let vault = cipher
            .file_vault()
            .map_err(CatalogRefusal::into_app_error)?;
        let (activation, previous) = match account.as_deref() {
            Some(id) => {
                let (revision, previous) = store.target(id).await?;
                (Activation::Replace { revision }, previous)
            }
            None => (Activation::Create, None),
        };
        let identity = FileIdentity::new(account);
        let length = body.content_length();
        let pool = self.reserved_bytes.clone();
        let (vault, reservation, in_flight) = tokio::task::spawn_blocking(move || {
            vault.prepare()?;
            let guard = SpaceReservation::acquire(pool.clone(), length, || vault.available())?;
            let in_flight = *pool.lock().unwrap_or_else(|e| e.into_inner());
            Ok::<_, CatalogRefusal>((vault, guard, in_flight))
        })
        .await
        .map_err(|_| failed().into_app_error())?
        .map_err(CatalogRefusal::into_app_error)?;
        store
            .register(identity.clone(), self.clock.now(), in_flight)
            .await?;
        let stop = CancellationToken::new();
        let reader = BodyReader::new(body, tokio::runtime::Handle::current(), Some(stop.clone()));
        let _cancel = stop.drop_guard();
        let creating = activation == Activation::Create;
        let journal = store.clone();
        let (identity, result, added, removed, _permit) = tokio::task::spawn_blocking(move || {
            // A missing or unreadable baseline only prevents the comparison.
            let old = previous.and_then(|file| {
                vault
                    .read(&file, |input| parse(input, MAX_LIST_BYTES, true))
                    .ok()
                    .and_then(|inspection| inspection.titles)
            });
            let stored = std::cell::Cell::new(0);
            let saved = vault.save(&identity, reservation, &stored, |out| {
                let result = inspect_upload(reader, MAX_LIST_BYTES, Some(out))?;
                if result.movies + result.episodes == 0 {
                    return Err(CatalogRefusal::new(refusal::FILE_NO_MOVIES_OR_SERIES));
                }
                if result.credentials.is_some() && creating {
                    return Err(CatalogRefusal::new(refusal::ACCOUNT_INPUT_INVALID));
                }
                Ok(result)
            });
            // Keep accounting with the writer even if the request was cancelled.
            if saved.is_err()
                && stored.get() > 0
                && tokio::runtime::Handle::current()
                    .block_on(journal.record_partial(identity.id.clone(), stored.get() as i64))
                    .is_err()
            {
                tracing::warn!(
                    reason = refusal::FILE_STORAGE_FAILED,
                    "failed to record partial catalog file size"
                );
            }
            let mut result = saved?;
            let current = result.titles.take().unwrap_or_default();
            let added = old.as_ref().map(|old| current.difference(old).count());
            let removed = old.as_ref().map(|old| old.difference(&current).count());
            Ok::<_, CatalogRefusal>((identity, result, added, removed, permit))
        })
        .await
        .map_err(|_| failed().into_app_error())?
        .map_err(CatalogRefusal::into_app_error)?;
        let now = self.clock.now();
        store
            .uploaded(identity.id.clone(), result.size, now)
            .await?;
        let id = uuid::Uuid::new_v4().to_string();
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state
            .check_stage(owner, now)
            .map_err(CatalogRefusal::into_app_error)?;
        state.pending.push_back(Pending {
            id: id.clone(),
            owner: owner.to_owned(),
            reserved: false,
            expires: now + chrono::Duration::hours(1),
            address: AccountAddress::File(StoredFile {
                identity,
                size: result.size,
                uploaded_at: now,
                activation: Some(activation),
            }),
        });
        if !state.expiring {
            state.expiring = true;
            Self::expire(Arc::downgrade(self));
        }
        Ok(FileSummary {
            movies: result.movies,
            episodes: result.episodes,
            rejected: result.rejected,
            live: result.live,
            servers: result.servers.len(),
            servers_capped: result.servers_capped,
            analysis_id: Some(id),
            convertible: false,
            reason: None,
            added,
            removed,
        })
    }
}

#[cfg(test)]
#[path = "file_analysis_tests.rs"]
mod tests;
