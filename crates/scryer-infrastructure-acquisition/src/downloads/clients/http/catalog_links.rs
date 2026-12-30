//! Resolves catalog queue keys without retaining a media URL in the engine.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use scryer_application::catalog_sources::offer_downloads::{
    CatalogAccountTransferStatus, CatalogOfferDownloadRepository, CatalogPlaylistAdmission,
    CatalogPlaylistSlot, CatalogTransferAccount, CatalogTransferSettings, OfferTransferTicket,
    parse_offer_download_link_key,
};
use scryer_application::catalog_sources::offer_resolution::{OfferUrlRequest, OfferUrlResolver};
use scryer_application::catalog_sources::{OfferKey, refusal};
use scryer_application::{AppResult, http_release_refusal};
use tokio::sync::Notify;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::engine::MAX_ACTIVE_JOBS;
use super::linked::{LinkOutcome, LinkPurpose, LinkRequest, LinkSource, ResolvedLink};
use super::transfer::{TransferError, catalog_account_refusal};

const ACCOUNT_RETRY_INTERVAL: Duration = Duration::from_secs(30);
pub(super) const MAX_ACCOUNT_COOLDOWN: Duration = Duration::from_secs(300);
const SETTINGS_ERROR_RETRY: Duration = Duration::from_secs(5);

pub(crate) struct CatalogLinks {
    repository: Arc<dyn CatalogOfferDownloadRepository>,
    resolver: Arc<OfferUrlResolver>,
    // Catalog sources and their accounts have explicit configuration caps.
    // Keep their last-use ordering and cooldown even when no job holds a slot.
    sources: Mutex<HashMap<String, Arc<CatalogConnections>>>,
    #[cfg(feature = "test-support")]
    fixture_egress: Option<super::transfer::Egress>,
}

impl CatalogLinks {
    pub(crate) fn new(
        repository: Arc<dyn CatalogOfferDownloadRepository>,
        resolver: Arc<OfferUrlResolver>,
    ) -> Self {
        Self {
            repository,
            resolver,
            sources: Mutex::default(),
            #[cfg(feature = "test-support")]
            fixture_egress: None,
        }
    }

    #[cfg(feature = "test-support")]
    pub(crate) fn with_fixture_ports(mut self, ports: &[u16]) -> Self {
        use scryer_application::catalog_sources::{FetchLimits, HttpCatalogListFetcher};
        self.fixture_egress = Some(super::transfer::Egress::CatalogFixture(Arc::new(
            HttpCatalogListFetcher::for_fixture_ports(FetchLimits::default(), ports),
        )));
        self
    }

    pub(crate) fn invalidate_source(&self, source_id: &str) {
        self.resolver.invalidate_source(source_id);
        if let Some(source) = self.sources().get(source_id) {
            source.invalidate(None, true);
        }
    }

    fn invalidate_account_settings(
        &self,
        source_id: &str,
        account_id: Option<&str>,
    ) -> Option<Arc<CatalogConnections>> {
        let source = self.sources().get(source_id).cloned();
        if let Some(source) = &source {
            source.invalidate(account_id, false);
        }
        if let Some(account_id) = account_id {
            self.resolver.invalidate_account(source_id, account_id);
        }
        source
    }

    pub(crate) async fn refresh_accounts(&self, source_id: &str, account_id: Option<&str>) {
        let source = self.invalidate_account_settings(source_id, account_id);
        if account_id.is_none()
            && let Some(source) = source
        {
            // Legacy URL replacement does not name the account. Compare the
            // saved revisions to invalidate only the changed account's settings.
            self.refresh_settings(source_id, &source).await;
        }
    }

    // Provider facts change the usable accounts, but a verification is not
    // an operator edit and must not give the next slot back to downloads.
    pub(crate) async fn accounts_checked(&self, id: &str, accounts: &[CatalogTransferAccount]) {
        let source = self.sources().get(id).cloned();
        if let Some(source) = source {
            {
                let mut state = source.state();
                state.generation += 1;
                state.settings = None;
                state.refresh_pending(accounts);
                source.changed.notify_waiters();
            }
            self.refresh_settings(id, &source).await;
        }
    }

    // Wake only existing pools. Admission reloads settings before assigning
    // another download, without a settings query per source on every tick.
    pub(crate) fn accounts_rechecked(&self, ids: &[String]) {
        let sources = self.sources();
        for source in ids.iter().filter_map(|id| sources.get(id)) {
            let mut state = source.state();
            state.generation += 1;
            state.settings = None;
            source.changed.notify_waiters();
        }
    }

    pub(crate) fn deferred_playlists(&self, ttl: Duration) -> Vec<String> {
        let wall = self.resolver.now();
        self.sources()
            .iter()
            .filter(|(_, source)| source.playlist_deferred(wall, ttl))
            .map(|(id, _)| id.clone())
            .collect()
    }

    pub(crate) async fn reserve_playlist(
        &self,
        source_id: &str,
        limit: usize,
        accounts: &[CatalogTransferAccount],
        priority: Option<Duration>,
    ) -> AppResult<CatalogPlaylistAdmission> {
        let source = Arc::clone(self.sources().entry(source_id.to_owned()).or_default());
        let permit = match priority {
            Some(ttl) => {
                let Some(permit) =
                    source.try_playlist(source_id, limit, accounts, self.resolver.now(), ttl)
                else {
                    return Ok(CatalogPlaylistAdmission::Busy);
                };
                permit
            }
            None => {
                source
                    .reserve_playlist(source_id, limit, accounts, || self.resolver.now())
                    .await?
            }
        };
        Ok(CatalogPlaylistAdmission::Reserved(CatalogPlaylistSlot {
            account_id: permit.account.id.clone(),
            guard: Box::new(permit),
        }))
    }

    pub(crate) fn transfer_status(
        &self,
        source_ids: &[String],
    ) -> HashMap<String, CatalogAccountTransferStatus> {
        let now = self.resolver.now();
        let sources = self.sources();
        source_ids
            .iter()
            .filter_map(|id| sources.get(id))
            .flat_map(|source| source.status(now))
            .collect()
    }

    pub(crate) fn forget_offers(
        &self,
        keys: Vec<(String, scryer_application::catalog_sources::OfferKey)>,
    ) {
        self.resolver.forget_offers(keys);
    }

    fn sources(&self) -> MutexGuard<'_, HashMap<String, Arc<CatalogConnections>>> {
        self.sources
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    async fn refresh_settings(&self, source_id: &str, source: &CatalogConnections) {
        let fresh = {
            let state = source.state();
            state.settings.is_some() && Instant::now() < state.refresh_at
        };
        if fresh {
            return;
        }
        let _reader = source.settings_reader.lock().await;
        let generation = {
            let state = source.state();
            if state.settings.is_some() && Instant::now() < state.refresh_at {
                return;
            }
            state.generation
        };
        let settings = self.repository.catalog_transfer_settings(source_id).await;
        let mut state = source.state();
        if state.generation != generation {
            return;
        }
        let delay = match &settings {
            Ok(settings) => {
                state.refresh_pending(&settings.accounts);
                let now = self.resolver.now();
                let accounts: HashMap<_, _> = settings
                    .accounts
                    .iter()
                    .map(|account| (account.id.as_str(), account))
                    .collect();
                state.accounts.retain(|id, runtime| {
                    let next = accounts.get(id.as_str()).copied();
                    let changed = next.is_none_or(|account| {
                        account.url_revision != runtime.url_revision
                            || account.expires_at != runtime.expires_at
                    });
                    let expired =
                        next.is_some_and(|account| account.expires_at.is_some_and(|at| at <= now));
                    if changed || expired {
                        runtime.invalidate();
                        self.resolver.invalidate_account(source_id, id);
                    }
                    if let Some(account) = next {
                        runtime.url_revision = account.url_revision;
                        runtime.expires_at = account.expires_at;
                    }
                    next.is_some() || runtime.active != 0
                });
                ACCOUNT_RETRY_INTERVAL
            }
            Err(error) if error.validation_reason().is_some() => {
                for runtime in state.accounts.values_mut() {
                    runtime.invalidate();
                }
                ACCOUNT_RETRY_INTERVAL
            }
            Err(_) => SETTINGS_ERROR_RETRY,
        };
        state.refresh_at = Instant::now() + delay;
        state.settings = Some(settings.map_err(|error| error.validation_reason()));
        source.changed.notify_waiters();
    }
}

#[derive(Default)]
struct CatalogConnections {
    state: Mutex<ConnectionState>,
    settings_reader: tokio::sync::Mutex<()>,
    wait_timer: tokio::sync::Mutex<()>,
    changed: Notify,
}

struct PendingPlaylist {
    // Scheduled demand expires. Manual demand lives exactly as long as its waiter.
    until: Option<Instant>,
    limit: usize,
    accounts: Vec<CatalogTransferAccount>,
}

// The source lock allows only one playlist reader. Release its manual
// demand on every exit, including a dropped reservation future.
struct ManualWait<'a>(&'a CatalogConnections);

impl Drop for ManualWait<'_> {
    fn drop(&mut self) {
        let mut state = self.0.state();
        if state.pending.as_ref().is_some_and(|p| p.until.is_none()) {
            state.pending = None;
            self.0.changed.notify_waiters();
        }
    }
}

struct ConnectionState {
    pending: Option<PendingPlaylist>,
    generation: u64,
    settings: Option<Result<CatalogTransferSettings, Option<&'static str>>>,
    refresh_at: Instant,
    accounts: HashMap<String, AccountConnections>,
    active: usize,
    last_use: u64,
}

impl ConnectionState {
    // Refresh limits without adding refused accounts to a pending request.
    fn refresh_pending(&mut self, accounts: &[CatalogTransferAccount]) {
        if let Some(pending) = &mut self.pending {
            let requested: HashSet<_> = pending.accounts.iter().map(|a| a.id.as_str()).collect();
            let remaining = accounts
                .iter()
                .filter(|a| requested.contains(a.id.as_str()))
                .cloned()
                .collect();
            pending.accounts = remaining;
            if pending.accounts.is_empty() {
                self.pending = None;
            }
        }
    }

    // Protect exactly one usable place across both limits, even when more
    // than one download completes before the scheduler returns.
    fn free_playlist_account(&self, wall: DateTime<Utc>, now: Instant) -> Option<&str> {
        let pending = self
            .pending
            .as_ref()
            .filter(|p| p.until.is_none_or(|until| now < until))?;
        pending
            .accounts
            .iter()
            .find(|a| {
                a.expires_at.is_none_or(|at| at > wall)
                    && self.accounts.get(&a.id).is_none_or(|runtime| {
                        runtime.active < a.connections
                            && runtime.cooldown.is_none_or(|(until, _)| until <= now)
                    })
            })
            .map(|a| a.id.as_str())
    }
}

impl Default for ConnectionState {
    fn default() -> Self {
        Self {
            pending: None,
            generation: 0,
            settings: None,
            refresh_at: Instant::now(),
            accounts: HashMap::new(),
            active: 0,
            last_use: 0,
        }
    }
}

#[derive(Default)]
struct AccountConnections {
    active: usize,
    last_used: u64,
    url_revision: i64,
    expires_at: Option<DateTime<Utc>>,
    changed: CancellationToken,
    failures: u32,
    cooldown: Option<(Instant, &'static str)>,
    refused_files: HashSet<OfferKey>,
}

impl AccountConnections {
    fn invalidate(&mut self) {
        self.changed.cancel();
        self.changed = CancellationToken::new();
        self.cooldown = None;
        self.failures = 0;
        self.refused_files.clear();
    }

    fn cool_down(
        &mut self,
        failures_at_admission: u32,
        reason: &'static str,
        wait: Option<Duration>,
    ) -> Instant {
        // Simultaneous refusals of the same account belong to the same backoff step.
        self.failures = self.failures.max(failures_at_admission.saturating_add(1));
        let delay = ACCOUNT_RETRY_INTERVAL
            .saturating_mul(1 << (self.failures - 1).min(4))
            .min(MAX_ACCOUNT_COOLDOWN)
            .max(wait.unwrap_or_default());
        let until = Instant::now() + delay;
        if let Some((previous, _)) = self.cooldown
            && previous > until
        {
            return previous;
        }
        self.cooldown = Some((until, reason));
        until
    }
}

#[derive(Clone, Default)]
pub(crate) struct CatalogRound {
    tried: HashMap<String, AccountAttempt>,
    attempts: u64,
}

#[derive(Clone)]
struct AccountAttempt {
    settings: CancellationToken,
    reason: &'static str,
    order: u64,
    retry_at: Option<Instant>,
    // Only a first retryable refusal can be reconsidered in the same round.
    reconsider: bool,
}

impl CatalogRound {
    fn attempt(&self, id: &str) -> Option<&AccountAttempt> {
        self.tried
            .get(id)
            .filter(|attempt| !attempt.settings.is_cancelled())
    }

    fn tried_account(
        &mut self,
        permit: &CatalogTransferPermit,
        reason: &'static str,
        retry_at: Option<Instant>,
        reconsider: bool,
    ) {
        self.attempts += 1;
        self.tried.insert(
            permit.account.id.clone(),
            AccountAttempt {
                settings: permit.changed.clone(),
                reason,
                order: self.attempts,
                retry_at,
                reconsider,
            },
        );
    }

    fn exhausted(
        &self,
        accounts: &[CatalogTransferAccount],
        wall: DateTime<Utc>,
        now: Instant,
    ) -> Option<Selection> {
        let attempts = accounts
            .iter()
            .filter(|account| account.expires_at.is_none_or(|at| at > wall))
            .filter_map(|account| self.attempt(&account.id));
        // Prefer the cause of the retry, then account failures over individual
        // offer failures. Use the latest refusal among equally useful ones.
        let reason = attempts
            .clone()
            .max_by_key(|attempt| {
                let priority = match attempt.reason {
                    refusal::OFFER_URL_MISSING => 0,
                    refusal::OFFER_URL_AMBIGUOUS | http_release_refusal::LINK_REFUSED => 1,
                    refusal::FETCH_FAILED => 2,
                    _ => 3,
                };
                (attempt.retry_at.is_some(), priority, attempt.order)
            })?
            .reason;
        let delay = attempts
            .filter_map(|attempt| attempt.retry_at)
            .min()
            .map(|until| until.saturating_duration_since(now));
        Some(Selection::Exhausted { reason, delay })
    }
}

enum Selection {
    Reserved(Arc<CatalogTransferPermit>),
    Waiting(Option<Instant>),
    Exhausted {
        reason: &'static str,
        delay: Option<Duration>,
    },
}

impl CatalogConnections {
    fn state(&self) -> MutexGuard<'_, ConnectionState> {
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }

    fn invalidate(&self, account_id: Option<&str>, all: bool) {
        let mut state = self.state();
        state.generation += 1;
        state.pending = None;
        state.settings = None;
        if all {
            for account in state.accounts.values_mut() {
                account.invalidate();
            }
        } else if let Some(id) = account_id
            && let Some(account) = state.accounts.get_mut(id)
        {
            account.invalidate();
        }
        self.changed.notify_waiters();
    }

    fn status(&self, wall: DateTime<Utc>) -> HashMap<String, CatalogAccountTransferStatus> {
        let now = Instant::now();
        self.state()
            .accounts
            .iter()
            .map(|(id, account)| {
                let cooldown = account.cooldown.filter(|(until, _)| {
                    *until > now && account.expires_at.is_none_or(|at| at > wall)
                });
                (
                    id.clone(),
                    CatalogAccountTransferStatus {
                        active_transfers: account.active as i32,
                        cooldown_until: cooldown.and_then(|(until, _)| {
                            chrono::Duration::from_std(until - now)
                                .ok()
                                .and_then(|delay| wall.checked_add_signed(delay))
                        }),
                        cooldown_reason: cooldown.map(|(_, reason)| reason),
                    },
                )
            })
            .collect()
    }

    // An idle scheduled tick must not create a job run just to rediscover a
    // full pool. Only the scheduler can renew this demand, never a download.
    fn playlist_deferred(&self, wall: DateTime<Utc>, ttl: Duration) -> bool {
        let mut state = self.state();
        let now = Instant::now();
        let Some(pending) = state.pending.as_ref() else {
            return false;
        };
        let Some(until) = pending.until else {
            return true;
        };
        if until <= now
            || pending
                .accounts
                .iter()
                .any(|a| a.expires_at.is_some_and(|at| at <= wall))
            || (state.active < pending.limit && state.free_playlist_account(wall, now).is_some())
        {
            return false;
        }
        state.pending.as_mut().unwrap().until = Some(now + ttl);
        true
    }

    fn try_playlist(
        self: &Arc<Self>,
        source_id: &str,
        limit: usize,
        accounts: &[CatalogTransferAccount],
        wall: DateTime<Utc>,
        ttl: Duration,
    ) -> Option<Arc<CatalogTransferPermit>> {
        let mut state = self.state();
        // On the next tick honour the protected account before considering
        // earlier candidates again. Use the current limits and revisions.
        let promised = state
            .free_playlist_account(wall, Instant::now())
            .and_then(|id| accounts.iter().find(|a| a.id == id));
        state.pending = None;
        if let Some(account) = promised
            && let Selection::Reserved(permit) = self.reserve(
                &mut state,
                source_id,
                limit,
                std::slice::from_ref(account),
                wall,
                None,
            )
        {
            return Some(permit);
        }
        if let Selection::Reserved(permit) =
            self.reserve(&mut state, source_id, limit, accounts, wall, None)
        {
            return Some(permit);
        }
        if !ttl.is_zero() {
            state.pending = Some(PendingPlaylist {
                until: Some(Instant::now() + ttl),
                limit,
                accounts: accounts.to_vec(),
            });
        }
        None
    }

    async fn reserve_playlist(
        self: &Arc<Self>,
        source_id: &str,
        limit: usize,
        accounts: &[CatalogTransferAccount],
        clock: impl Fn() -> DateTime<Utc> + Send,
    ) -> AppResult<Arc<CatalogTransferPermit>> {
        let generation = self.state().generation;
        let _wait = ManualWait(self);
        loop {
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            let now = clock();
            let wake_at = {
                let mut state = self.state();
                if state.generation != generation {
                    return Err(scryer_application::catalog_sources::CatalogRefusal::new(
                        refusal::SYNC_SUPERSEDED,
                    )
                    .into_app_error());
                }
                let expiry = accounts
                    .iter()
                    .filter_map(|account| account.expires_at)
                    .max();
                if accounts
                    .iter()
                    .all(|a| a.expires_at.is_some_and(|at| at <= now))
                {
                    return Err(scryer_application::catalog_sources::CatalogRefusal::new(
                        refusal::NO_ELIGIBLE_ACCOUNT,
                    )
                    .into_app_error());
                }
                match self.reserve(&mut state, source_id, limit, accounts, now, None) {
                    Selection::Reserved(permit) => {
                        state.pending = None;
                        return Ok(permit);
                    }
                    Selection::Waiting(cooldown) => {
                        if state.pending.as_ref().is_none_or(|p| p.until.is_some()) {
                            state.pending = Some(PendingPlaylist {
                                until: None,
                                limit,
                                accounts: accounts.to_vec(),
                            });
                        }
                        let last_expiry = expiry
                            .filter(|_| accounts.iter().all(|a| a.expires_at.is_some()))
                            .and_then(|at| (at - now).to_std().ok())
                            .and_then(|delay| Instant::now().checked_add(delay));
                        cooldown.into_iter().chain(last_expiry).min()
                    }
                    Selection::Exhausted { .. } => unreachable!("a new round has no attempts"),
                }
            };
            if let Some(deadline) = wake_at {
                tokio::select! {
                    _ = &mut changed => {}
                    _ = tokio::time::sleep_until(deadline) => {}
                }
            } else {
                changed.await;
            }
        }
    }

    #[cfg(test)]
    fn select(
        self: &Arc<Self>,
        source_id: &str,
        limit: usize,
        accounts: &[CatalogTransferAccount],
        wall: DateTime<Utc>,
        round: &CatalogRound,
    ) -> Selection {
        let mut state = self.state();
        self.reserve(&mut state, source_id, limit, accounts, wall, Some(round))
    }

    fn reserve(
        self: &Arc<Self>,
        state: &mut ConnectionState,
        source_id: &str,
        limit: usize,
        accounts: &[CatalogTransferAccount],
        wall: DateTime<Utc>,
        download: Option<&CatalogRound>,
    ) -> Selection {
        let now = Instant::now();
        let fresh = CatalogRound::default();
        let round = download.unwrap_or(&fresh);
        let protected = download.and_then(|_| state.free_playlist_account(wall, now));
        let limit = limit.saturating_sub(usize::from(protected.is_some()));
        let mut next = protected.and_then(|_| state.pending.as_ref().and_then(|p| p.until));
        let mut has_untried = false;
        let mut untried_full = false;
        let mut best = None::<(&CatalogTransferAccount, usize, u64)>;
        let mut recovered = None::<(&CatalogTransferAccount, usize, u64)>;
        for account in accounts {
            if account.expires_at.is_some_and(|at| at <= wall) {
                continue;
            }
            let tried = round.attempt(&account.id);
            let untried = tried.is_none();
            has_untried |= untried;
            let runtime = state.accounts.get(&account.id);
            let (active, used) = runtime.map_or((0, 0), |value| (value.active, value.last_used));
            if active + usize::from(protected == Some(account.id.as_str())) >= account.connections {
                untried_full |= untried;
                continue;
            }
            if tried.is_some_and(|attempt| !attempt.reconsider) {
                continue;
            }
            if let Some((until, _)) = runtime.and_then(|runtime| runtime.cooldown)
                && until > now
            {
                next = Some(next.map_or(until, |current: Instant| current.min(until)));
                continue;
            }
            let candidate = if untried { &mut best } else { &mut recovered };
            // Compare the ratios exactly, then oldest use, then display position.
            if candidate.is_none_or(|(other, other_active, other_used)| {
                (active * other.connections, used, account.position)
                    < (
                        other_active * account.connections,
                        other_used,
                        other.position,
                    )
            }) {
                *candidate = Some((account, active, used));
            }
        }
        if !has_untried && let Some(exhausted) = round.exhausted(accounts, wall, now) {
            return exhausted;
        }
        let candidate = best.or(recovered.filter(|_| untried_full));
        if state.active < limit
            && let Some((account, _, _)) = candidate
        {
            state.active += 1;
            state.last_use += 1;
            let runtime = state.accounts.entry(account.id.clone()).or_default();
            runtime.active += 1;
            runtime.last_used = state.last_use;
            runtime.url_revision = account.url_revision;
            runtime.expires_at = account.expires_at;
            return Selection::Reserved(Arc::new(CatalogTransferPermit {
                source: Arc::clone(self),
                source_id: source_id.to_owned(),
                account: account.clone(),
                changed: runtime.changed.clone(),
                failures: runtime.failures,
            }));
        }
        Selection::Waiting(next)
    }
}

/// A slot counted atomically against both the account and the source.
pub(crate) struct CatalogTransferPermit {
    source: Arc<CatalogConnections>,
    source_id: String,
    account: CatalogTransferAccount,
    // Invalidates a pending lookup and suppresses reports from old settings.
    // The permit itself remains counted until its last holder drops it.
    changed: CancellationToken,
    failures: u32,
}

impl CatalogTransferPermit {
    pub(crate) fn refuse(
        &self,
        reason: &'static str,
        wait: Option<Duration>,
        retry_round: bool,
        round: &mut CatalogRound,
    ) {
        let mut state = self.source.state();
        let runtime = state
            .accounts
            .get_mut(&self.account.id)
            .expect("reserved account");
        if self.changed.is_cancelled() {
            return;
        }
        if matches!(
            reason,
            refusal::OFFER_URL_MISSING | refusal::OFFER_URL_AMBIGUOUS
        ) {
            round.tried_account(self, reason, None, false);
            return;
        }
        let until = runtime.cool_down(self.failures, reason, wait);
        let retry_at = retry_round.then_some(until);
        let reconsider = retry_round && round.attempt(&self.account.id).is_none();
        round.tried_account(self, reason, retry_at, reconsider);
        self.source.changed.notify_waiters();
    }

    pub(crate) fn file_refused(&self, key: OfferKey) {
        let mut state = self.source.state();
        let runtime = state
            .accounts
            .get_mut(&self.account.id)
            .expect("reserved account");
        if self.changed.is_cancelled() {
            return;
        }
        const REFUSED_FILES_LIMIT: usize = 3;
        if runtime.refused_files.len() < REFUSED_FILES_LIMIT {
            runtime.refused_files.insert(key);
        }
        if runtime.refused_files.len() == REFUSED_FILES_LIMIT
            && runtime
                .cooldown
                .is_none_or(|(until, _)| until <= Instant::now())
        {
            runtime.cool_down(self.failures, refusal::ACCOUNT_AUTH_REFUSED, None);
            self.source.changed.notify_waiters();
        }
    }

    pub(crate) fn skip_refused_file(&self, round: &mut CatalogRound) {
        if !self.changed.is_cancelled() {
            round.tried_account(self, http_release_refusal::LINK_REFUSED, None, false);
        }
    }

    pub(crate) fn succeeded(&self) {
        let mut state = self.source.state();
        let runtime = state
            .accounts
            .get_mut(&self.account.id)
            .expect("reserved account");
        if self.changed.is_cancelled() {
            return;
        }
        runtime.refused_files.clear();
        if runtime.failures == self.failures {
            runtime.failures = 0;
            if runtime.cooldown.take().is_some() {
                self.source.changed.notify_waiters();
            }
        }
    }
}

impl Drop for CatalogTransferPermit {
    fn drop(&mut self) {
        let mut state = self.source.state();
        state.active -= 1;
        state
            .accounts
            .get_mut(&self.account.id)
            .expect("reserved account")
            .active -= 1;
        self.source.changed.notify_waiters();
    }
}

#[async_trait]
impl LinkSource for CatalogLinks {
    #[cfg(feature = "test-support")]
    fn fixture_egress(&self, key: &str) -> Option<super::transfer::Egress> {
        parse_offer_download_link_key(key)?;
        self.fixture_egress.clone()
    }

    async fn catalog_source_id(&self, key: &str) -> AppResult<Option<String>> {
        let Some(id) = parse_offer_download_link_key(key) else {
            return Ok(None);
        };
        self.repository.offer_transfer_source(id).await
    }

    async fn admit(
        &self,
        key: &str,
        source_id: Option<&str>,
        parked: &AtomicBool,
        round: &CatalogRound,
    ) -> Result<Option<Arc<CatalogTransferPermit>>, TransferError> {
        let source_id = match source_id {
            Some(source_id) => source_id.to_owned(),
            None => match self.catalog_source_id(key).await {
                Ok(Some(source_id)) => source_id,
                Ok(None) => return Err(unavailable_error()),
                Err(_) => {
                    return Err(TransferError::DeferCatalogLink {
                        delay: Some(SETTINGS_ERROR_RETRY),
                        work: Duration::ZERO,
                    });
                }
            },
        };
        let source = Arc::clone(self.sources().entry(source_id.clone()).or_default());
        let mut failures = 0;
        let mut failed_read = None;
        loop {
            let changed = source.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            self.refresh_settings(&source_id, &source).await;
            let (deadline, selection) = {
                let mut state = source.state();
                let deadline = state.refresh_at;
                match state.settings.take() {
                    Some(Ok(settings)) => {
                        let selection = source.reserve(
                            &mut state,
                            &source_id,
                            settings.connection_limit,
                            &settings.accounts,
                            self.resolver.now(),
                            Some(round),
                        );
                        state.settings = Some(Ok(settings));
                        (deadline, selection)
                    }
                    Some(Err(Some(reason))) => {
                        state.settings = Some(Err(Some(reason)));
                        return Err(TransferError::Refused(
                            reason,
                            refusal::describe(reason).into(),
                        ));
                    }
                    Some(Err(None)) => {
                        state.settings = Some(Err(None));
                        if failed_read != Some(deadline) {
                            failed_read = Some(deadline);
                            failures += 1;
                        }
                        if failures > super::engine::MAX_LINK_WAITS {
                            return Err(unavailable_error());
                        }
                        (deadline, Selection::Waiting(None))
                    }
                    None => continue,
                }
            };
            let wake_at = match selection {
                Selection::Reserved(permit) => return Ok(Some(permit)),
                Selection::Exhausted {
                    reason,
                    delay: Some(delay),
                } => {
                    return Err(TransferError::CatalogRoundRefused { reason, delay });
                }
                Selection::Exhausted {
                    reason,
                    delay: None,
                } => {
                    let message = if reason == http_release_refusal::LINK_REFUSED {
                        TransferError::CatalogFileAuthRefused.message()
                    } else {
                        refusal::describe(reason).into()
                    };
                    return Err(TransferError::Refused(reason, message));
                }
                Selection::Waiting(next) => next.map_or(deadline, |next| next.min(deadline)),
            };
            parked.store(true, Ordering::Release);
            tokio::select! {
                biased;
                () = changed => {}
                () = async {
                    // One waiter keeps the source timer. Dropping it lets
                    // another waiter take over, and each wake shares one read.
                    let _timer = source.wait_timer.lock().await;
                    tokio::time::sleep_until(wake_at).await;
                    source.changed.notify_waiters();
                } => {}
            }
        }
    }

    async fn resolve(&self, request: &LinkRequest<'_>) -> LinkOutcome {
        let Some(download_id) = parse_offer_download_link_key(request.key) else {
            return LinkOutcome::Refused {
                reason: http_release_refusal::LINK_KEY_INVALID,
                message: "the catalog transfer key is not valid".into(),
            };
        };
        let Some(permit) = request.catalog_permit else {
            return unavailable();
        };
        let read_ticket = || {
            self.repository.offer_transfer_ticket(
                download_id,
                &permit.account.id,
                self.resolver.now(),
            )
        };
        let check = |ticket: &OfferTransferTicket| {
            ticket.source_id == permit.source_id
                && ticket.account_id == permit.account.id
                && ticket.revision == permit.account.url_revision
                && ticket.account_expires_at == permit.account.expires_at
                && !permit.changed.is_cancelled()
        };
        let ticket = match read_ticket().await {
            Ok(Some(ticket)) if check(&ticket) => ticket,
            Ok(Some(_)) => return self.account_changed(permit),
            Ok(None) => return unavailable(),
            Err(error) => return self.ticket_error(permit, error),
        };
        let pending_keys = match self
            .repository
            .pending_offer_transfer_keys(&ticket.source_id, MAX_ACTIVE_JOBS as i64)
            .await
        {
            Ok(keys) => keys,
            Err(_) => return retry_link(),
        };
        let offer_key = ticket.offer_key;
        let result = self
            .resolver
            .resolve_with_reservation(
                OfferUrlRequest {
                    source_id: ticket.source_id,
                    account_id: ticket.account_id,
                    account_expires_at: ticket.account_expires_at,
                    revision: ticket.revision,
                    encrypted_playlist: ticket.encrypted_playlist,
                    requested_key: offer_key.clone(),
                    pending_keys,
                    fresh: request.purpose == LinkPurpose::Refused,
                },
                permit.clone(),
            )
            .await;
        // Recheck the reserved account and the authorization after resolving.
        match read_ticket().await {
            Ok(Some(current)) if check(&current) => {}
            Ok(Some(_)) => return self.account_changed(permit),
            Ok(None) => return unavailable(),
            Err(error) => return self.ticket_error(permit, error),
        }
        match result {
            Ok(url) => match reqwest::Url::parse(url.expose_raw()) {
                Ok(url) => LinkOutcome::Ready(ResolvedLink::for_catalog(url, offer_key)),
                Err(_) => account_refused(refusal::URL_INVALID, None, false),
            },
            Err(error)
                if error.reason() == refusal::FETCH_FAILED
                    && let Some(reason) = error.status().and_then(catalog_account_refusal) =>
            {
                account_refused(reason, error.retry_after(), true)
            }
            // A playlist error is local to the reserved account. Admission
            // tries the other accounts before applying any job retry budget.
            Err(error) => account_refused(
                error.reason(),
                error.retry_after(),
                retryable_playlist_refusal(error),
            ),
        }
    }

    async fn finish(
        &self,
        key: &str,
        reason: Option<&'static str>,
    ) -> scryer_application::AppResult<()> {
        if let Some(id) = parse_offer_download_link_key(key)
            && let Some((source_id, offer_key)) = self
                .repository
                .finish_offer_download(id, reason, chrono::Utc::now())
                .await?
        {
            self.resolver.forget_offer(&source_id, &offer_key);
        }
        Ok(())
    }
}

fn retryable_playlist_refusal(
    error: scryer_application::catalog_sources::refusal::CatalogRefusal,
) -> bool {
    matches!(
        error.reason(),
        refusal::FETCH_TIMEOUT
            | refusal::TRUNCATED
            | refusal::DESTINATION_UNRESOLVED
            | refusal::EDIT_CONFLICT
            | refusal::SYNC_ABORTED
            | refusal::SYNC_INTERRUPTED
    ) || (error.reason() == refusal::FETCH_FAILED
        && matches!(error.status(), None | Some(408 | 500..=599)))
}

impl CatalogLinks {
    fn account_changed(&self, permit: &CatalogTransferPermit) -> LinkOutcome {
        if !permit.changed.is_cancelled() {
            self.invalidate_account_settings(&permit.source_id, Some(&permit.account.id));
        }
        LinkOutcome::AccountChanged
    }

    fn ticket_error(
        &self,
        permit: &CatalogTransferPermit,
        error: scryer_application::AppError,
    ) -> LinkOutcome {
        match error.validation_reason() {
            Some(refusal::NO_ELIGIBLE_ACCOUNT | refusal::ACCOUNT_EXPIRED) => {
                self.account_changed(permit)
            }
            Some(
                reason @ (refusal::URL_UNREADABLE | refusal::URL_INVALID | refusal::URL_REQUIRED),
            ) => account_refused(reason, None, false),
            Some(reason) => refusal_outcome(reason),
            None => retry_link(),
        }
    }
}

fn account_refused(reason: &'static str, wait: Option<Duration>, retry_round: bool) -> LinkOutcome {
    LinkOutcome::AccountRefused {
        reason,
        wait: wait.map(|delay| delay.min(super::engine::MAX_LINK_WAIT)),
        retry_round,
    }
}

fn unavailable_error() -> TransferError {
    TransferError::Refused(
        http_release_refusal::LINK_UNAVAILABLE,
        "the catalog transfer reservation is unavailable".into(),
    )
}

fn refusal_outcome(reason: &'static str) -> LinkOutcome {
    LinkOutcome::Refused {
        reason,
        message: refusal::describe(reason).into(),
    }
}

fn retry_link() -> LinkOutcome {
    LinkOutcome::RetryAfter {
        wait: None,
        message: "the catalog source is temporarily unavailable".into(),
        reason: None,
    }
}

fn unavailable() -> LinkOutcome {
    LinkOutcome::Refused {
        reason: http_release_refusal::LINK_UNAVAILABLE,
        message: "the catalog transfer request is unavailable".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::poll;

    use scryer_application::{
        AppResult,
        catalog_sources::{
            HttpCatalogListFetcher, OfferKey, SourceUrl, SourceUrlCipher, SyncLimits,
            offer_downloads::{
                CatalogOfferJobs, OfferDownloadAdmission, OfferDownloadCandidate,
                OfferDownloadReservation, OfferDownloadTarget, OfferTransferTicket,
                offer_download_link_key,
            },
            ports::EncryptedSourceUrl,
        },
    };
    use scryer_domain::download_identity::DownloadId;
    use std::sync::atomic::{AtomicU8, AtomicUsize};
    use wiremock::{Mock, MockServer, ResponseTemplate, matchers::method};

    fn account(id: usize, connections: usize) -> CatalogTransferAccount {
        CatalogTransferAccount {
            id: format!("account-{id}"),
            url_revision: 1,
            expires_at: None,
            connections,
            position: id as i32,
        }
    }

    #[tokio::test(start_paused = true)]
    async fn fifty_transfers_balance_evenly_and_release_both_limits() {
        let source = Arc::new(CatalogConnections::default());
        let accounts: Vec<_> = (0..5).map(|id| account(id, 10)).collect();
        let now = Utc::now();
        let mut counts = HashMap::new();
        let mut held = Vec::new();
        for _ in 0..50 {
            let Selection::Reserved(permit) =
                source.select("source", 50, &accounts, now, &CatalogRound::default())
            else {
                panic!("one of the 50 configured slots must be free");
            };
            *counts.entry(permit.account.id.clone()).or_insert(0) += 1;
            held.push(permit);
        }
        assert_eq!(counts.len(), 5);
        assert!(counts.values().all(|&count| count == 10));
        assert!(matches!(
            source.select("source", 51, &accounts, now, &CatalogRound::default()),
            Selection::Waiting(_)
        ));
        held.pop();
        assert!(matches!(
            source.select("source", 49, &accounts, now, &CatalogRound::default()),
            Selection::Waiting(_)
        ));
        drop(held);
        assert!(
            source
                .status(now)
                .values()
                .all(|status| status.active_transfers == 0)
        );
        counts.clear();
        for _ in 0..50 {
            let Selection::Reserved(permit) =
                source.select("source", 1, &accounts, now, &CatalogRound::default())
            else {
                panic!("the previous transfer released its slot");
            };
            *counts.entry(permit.account.id.clone()).or_insert(0) += 1;
        }
        assert!(counts.values().all(|&count| count == 10));
    }

    #[tokio::test(start_paused = true)]
    async fn a_round_skips_each_refused_account_and_backs_off_only_when_exhausted() {
        let source = Arc::new(CatalogConnections::default());
        let accounts = [account(0, 1), account(1, 1), account(2, 1)];
        let now = Utc::now();
        let mut round = CatalogRound::default();
        for account in &accounts {
            let Selection::Reserved(permit) = source.select("source", 3, &accounts, now, &round)
            else {
                panic!("an untried account must be selected");
            };
            assert_eq!(permit.account.id, account.id);
            permit.refuse(refusal::ACCOUNT_PROVIDER_LIMIT, None, true, &mut round);
            drop(permit);
            let status = source.status(now);
            assert_eq!(status[&account.id].active_transfers, 0);
            assert_eq!(
                status[&account.id].cooldown_reason,
                Some(refusal::ACCOUNT_PROVIDER_LIMIT)
            );
        }
        assert!(matches!(
            source.select("source", 3, &accounts, now, &round),
            Selection::Exhausted {
                reason: refusal::ACCOUNT_PROVIDER_LIMIT,
                ..
            }
        ));
        assert!(matches!(
            source.select("source", 3, &accounts, now, &CatalogRound::default()),
            Selection::Waiting(Some(_))
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn a_provider_limit_can_be_retried_once_while_the_other_account_is_full() {
        let source = Arc::new(CatalogConnections::default());
        let accounts = [account(0, 1), account(1, 1)];
        let now = Utc::now();
        let mut round = CatalogRound::default();
        let Selection::Reserved(first) = source.select("source", 2, &accounts, now, &round) else {
            panic!("first slot");
        };
        assert_eq!(first.account.id, accounts[0].id);
        first.refuse(refusal::ACCOUNT_PROVIDER_LIMIT, None, true, &mut round);
        drop(first);
        let Selection::Reserved(other) =
            source.select("source", 2, &accounts, now, &CatalogRound::default())
        else {
            panic!("another job occupies the second account");
        };
        assert_eq!(other.account.id, accounts[1].id);
        assert!(matches!(
            source.select("source", 2, &accounts, now, &round),
            Selection::Waiting(Some(_))
        ));
        tokio::time::advance(ACCOUNT_RETRY_INTERVAL).await;
        let Selection::Reserved(retry) = source.select("source", 2, &accounts, now, &round) else {
            panic!("the recovered account can be used while the other is full");
        };
        assert_eq!(retry.account.id, accounts[0].id);
        retry.refuse(refusal::ACCOUNT_PROVIDER_LIMIT, None, true, &mut round);
        drop(retry);
        tokio::time::advance(MAX_ACCOUNT_COOLDOWN).await;
        assert!(matches!(
            source.select("source", 2, &accounts, now, &round),
            Selection::Waiting(None)
        ));
        drop(other);
        let Selection::Reserved(next) = source.select("source", 2, &accounts, now, &round) else {
            panic!("the untried account is now free");
        };
        assert_eq!(next.account.id, accounts[1].id);
    }

    #[tokio::test(start_paused = true)]
    async fn skipped_playlist_gets_one_slot_until_claim_edit_or_timeout() {
        let source = Arc::new(CatalogConnections::default());
        let accounts = [account(0, 2)];
        let wall = Utc::now();
        let ttl = Duration::from_secs(600);
        let download = || source.select("source", 2, &accounts, wall, &CatalogRound::default());
        let scheduled = || source.try_playlist("source", 2, &accounts, wall, ttl);
        for action in ["claim", "edit", "timeout"] {
            let Selection::Reserved(first) = download() else {
                panic!("first download")
            };
            let Selection::Reserved(second) = download() else {
                panic!("second download")
            };
            assert!(scheduled().is_none());
            assert!(source.playlist_deferred(wall, ttl));
            drop(first);
            assert!(!source.playlist_deferred(wall, ttl));
            assert!(matches!(download(), Selection::Waiting(_)));
            drop(second);
            let Selection::Reserved(other) = download() else {
                panic!("only one slot is protected")
            };
            assert!(matches!(download(), Selection::Waiting(_)));
            match action {
                "claim" => {
                    let permit = scheduled().expect("next tick takes the protected slot");
                    assert!(matches!(download(), Selection::Waiting(_)));
                    drop(permit);
                }
                "edit" => source.invalidate(None, false),
                _ => tokio::time::advance(ttl).await,
            }
            assert!(matches!(download(), Selection::Reserved(_)));
            drop(other);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn priority_for_the_remaining_account_survives_the_next_full_candidate_list() {
        let source = Arc::new(CatalogConnections::default());
        let accounts = [account(0, 1), account(1, 1)];
        let remaining = &accounts[1..];
        let now = Utc::now();
        let ttl = Duration::from_secs(600);
        let download = || source.select("source", 2, remaining, now, &CatalogRound::default());
        let Selection::Reserved(held) = download() else {
            panic!("download on B")
        };
        assert!(
            source
                .try_playlist("source", 2, remaining, now, ttl)
                .is_none()
        );
        source.state().refresh_pending(&accounts);
        assert!(source.playlist_deferred(now, ttl));
        drop(held);
        assert!(matches!(download(), Selection::Waiting(_)));
        let permit = source
            .try_playlist("source", 2, &accounts, now, ttl)
            .unwrap();
        assert_eq!(permit.account.id, accounts[1].id);
    }

    #[tokio::test(start_paused = true)]
    async fn manual_wait_protects_the_next_slot_until_drop_or_claim() {
        let source = Arc::new(CatalogConnections::default());
        let accounts = [account(0, 1)];
        let now = Utc::now();
        let download = || source.select("source", 1, &accounts, now, &CatalogRound::default());
        for claim in [false, true] {
            let Selection::Reserved(held) = download() else {
                panic!("download")
            };
            let mut waiting = Box::pin(source.reserve_playlist("source", 1, &accounts, || now));
            assert!(poll!(&mut waiting).is_pending());
            drop(held);
            assert!(matches!(download(), Selection::Waiting(_)));
            if claim {
                let permit = tokio::time::timeout(Duration::from_secs(60), waiting)
                    .await
                    .unwrap()
                    .unwrap();
                drop(permit);
            } else {
                drop(waiting);
            }
            assert!(matches!(download(), Selection::Reserved(_)));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn sync_and_download_share_the_same_slot_and_wait_is_cancellable() {
        let source = Arc::new(CatalogConnections::default());
        let accounts = [account(0, 1)];
        let now = Utc::now();
        let Selection::Reserved(held) =
            source.select("source", 2, &accounts, now, &CatalogRound::default())
        else {
            panic!("download must hold the slot");
        };
        {
            let waiting = source.reserve_playlist("source", 2, &accounts, || now);
            tokio::pin!(waiting);
            tokio::select! {
                biased;
                _ = &mut waiting => panic!("no spare slot"),
                _ = std::future::ready(()) => {}
            }
        }
        drop(held);
        let permit = tokio::time::timeout(
            Duration::from_secs(60),
            source.reserve_playlist("source", 2, &accounts, || now),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(matches!(
            source.select("source", 2, &accounts, now, &CatalogRound::default()),
            Selection::Waiting(_)
        ));
        drop(permit);
        assert_eq!(source.state().active, 0);
    }

    struct FixtureTicket {
        id: DownloadId,
        allowed: AtomicBool,
        account: AtomicU8,
        switch_on_pending_keys: Option<u8>,
        settings_reads: AtomicUsize,
        offer_key: OfferKey,
    }

    impl FixtureTicket {
        fn enabled_accounts(&self) -> impl Iterator<Item = u8> {
            let mask = self.account.load(Ordering::Relaxed);
            (0..3).filter(move |index| mask & (1 << index) != 0)
        }
    }

    fn fixture_account_id(index: u8) -> String {
        format!("fixture-account-{}", index + 1)
    }

    fn fixture_key() -> OfferKey {
        OfferKey::parse(&"a".repeat(64)).unwrap()
    }

    fn example_film_key() -> OfferKey {
        use scryer_application::catalog_sources::{
            domain::OfferKind,
            key::offer_key,
            offer::{NormalizedOffer, normalize_title},
        };

        offer_key(&NormalizedOffer {
            kind: OfferKind::Movie,
            title_raw: "Example Film (2024)".into(),
            title_normalized: normalize_title("Example Film"),
            year: Some(2024),
            season_number: None,
            episode_number: None,
            group_title: None,
            tvg_id: None,
            tvg_name: None,
            resolution: None,
            video_codec: None,
            audio_hints: Default::default(),
        })
    }

    #[async_trait]
    impl CatalogOfferDownloadRepository for FixtureTicket {
        async fn offer_download_candidates(
            &self,
            _: &[String],
        ) -> AppResult<Vec<OfferDownloadCandidate>> {
            unreachable!("not a submission fixture")
        }
        async fn reserve_offer_downloads(
            &self,
            _: Vec<OfferDownloadReservation>,
            _: DateTime<Utc>,
        ) -> AppResult<Vec<OfferDownloadAdmission>> {
            unreachable!("not a submission fixture")
        }
        async fn offer_transfer_ticket(
            &self,
            id: DownloadId,
            account_id: &str,
            _now: DateTime<Utc>,
        ) -> AppResult<Option<OfferTransferTicket>> {
            assert_eq!(id, self.id);
            if !self.allowed.load(Ordering::Relaxed) {
                return Err(scryer_application::catalog_sources::CatalogRefusal::new(
                    refusal::ACQUISITION_DISABLED,
                )
                .into_app_error());
            }
            let account = self
                .enabled_accounts()
                .find(|account| fixture_account_id(*account) == account_id);
            let Some(account) = account else {
                return Err(scryer_application::catalog_sources::CatalogRefusal::new(
                    refusal::NO_ELIGIBLE_ACCOUNT,
                )
                .into_app_error());
            };
            let marker = char::from(b'A' + account);
            Ok(Some(OfferTransferTicket {
                source_id: "fixture-source".into(),
                account_id: account_id.into(),
                account_expires_at: None,
                revision: 1,
                encrypted_playlist: EncryptedSourceUrl::parse(format!(
                    "enc:v1:{marker}AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=="
                ))
                .unwrap(),
                offer_key: self.offer_key.clone(),
            }))
        }

        async fn offer_transfer_source(&self, id: DownloadId) -> AppResult<Option<String>> {
            assert_eq!(self.id, id);
            Ok(Some("fixture-source".into()))
        }

        async fn catalog_transfer_settings(
            &self,
            source_id: &str,
        ) -> AppResult<CatalogTransferSettings> {
            assert_eq!(source_id, "fixture-source");
            self.settings_reads.fetch_add(1, Ordering::Relaxed);
            if !self.allowed.load(Ordering::Relaxed) {
                return Err(scryer_application::catalog_sources::CatalogRefusal::new(
                    refusal::ACQUISITION_DISABLED,
                )
                .into_app_error());
            }
            let accounts: Vec<_> = self
                .enabled_accounts()
                .map(|index| CatalogTransferAccount {
                    id: fixture_account_id(index),
                    ..account(index.into(), 1)
                })
                .collect();
            Ok(CatalogTransferSettings {
                connection_limit: accounts.len().max(1),
                accounts,
            })
        }
        async fn offer_import_target(
            &self,
            _: DownloadId,
        ) -> AppResult<Option<OfferDownloadTarget>> {
            unreachable!("not an import fixture")
        }

        async fn pending_offer_transfer_keys(
            &self,
            _: &str,
            _: i64,
        ) -> AppResult<HashSet<OfferKey>> {
            if let Some(account) = self.switch_on_pending_keys {
                self.account.store(account, Ordering::Relaxed);
            }
            Ok(HashSet::from([self.offer_key.clone()]))
        }
        async fn reconcile_offer_downloads(
            &self,
            _: &CatalogOfferJobs,
            _: DateTime<Utc>,
            _: scryer_application::catalog_sources::offer_downloads::ClosedOfferBatch<'_>,
        ) -> AppResult<()> {
            unreachable!("not a recovery fixture")
        }
        async fn finish_offer_download_batch(
            &self,
            _: Vec<(DownloadId, Option<&'static str>)>,
            _: DateTime<Utc>,
            _: scryer_application::catalog_sources::offer_downloads::ClosedOfferBatch<'_>,
        ) -> AppResult<()> {
            unreachable!("not a submission fixture")
        }
        async fn finish_offer_download(
            &self,
            _: DownloadId,
            _: Option<&'static str>,
            _: DateTime<Utc>,
        ) -> AppResult<Option<(String, OfferKey)>> {
            Ok(None)
        }
    }

    struct FixtureCipher(String);

    impl SourceUrlCipher for FixtureCipher {
        fn encrypt(
            &self,
            _: &SourceUrl,
        ) -> Result<EncryptedSourceUrl, scryer_application::catalog_sources::CatalogRefusal>
        {
            unreachable!("only the reader is in use")
        }
        fn decrypt(
            &self,
            _: &EncryptedSourceUrl,
        ) -> Result<SourceUrl, scryer_application::catalog_sources::CatalogRefusal> {
            SourceUrl::parse(&self.0)
        }
    }

    #[tokio::test]
    async fn unusable_playlists_try_the_other_account_before_failing() {
        use super::super::state::HttpJobState;
        use wiremock::matchers::path;

        const AVI: &[u8] = b"RIFF\x04\0\0\0AVI ";
        const HLS: &str = "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:10\n";
        tokio::time::timeout(Duration::from_secs(60), async {
            for (status, body, reason, unreadable, second_missing) in [
                (200, "", refusal::EMPTY, false, false),
                (
                    200,
                    "<html>Unavailable</html>",
                    refusal::NOT_M3U,
                    false,
                    false,
                ),
                (404, "", refusal::FETCH_FAILED, false, false),
                (521, "", refusal::FETCH_FAILED, false, false),
                (200, HLS, refusal::HLS_MANIFEST, false, false),
                (200, HLS, refusal::HLS_MANIFEST, false, true),
                (200, "", refusal::URL_UNREADABLE, true, false),
                (200, "", refusal::OFFER_URL_MISSING, false, false),
                (200, "", refusal::OFFER_URL_MISSING, false, true),
                (200, "", refusal::OFFER_URL_AMBIGUOUS, false, false),
                (200, "", refusal::OFFER_URL_AMBIGUOUS, false, true),
            ] {
                let server = MockServer::start().await;
                let playlist = |title: &str| {
                    format!(
                        "#EXTM3U\n#EXTINF:-1,{title} (2024)\n{}/movie/demo/synthetic/1.avi\n",
                        server.uri(),
                    )
                };
                let body = match reason {
                    refusal::OFFER_URL_MISSING => playlist("Other Film"),
                    refusal::OFFER_URL_AMBIGUOUS => {
                        let first = playlist("Example Film");
                        let second = first.replace("/1.avi", "/2.avi");
                        format!("{first}{}", second.trim_start_matches("#EXTM3U\n"))
                    }
                    _ => body.to_owned(),
                };
                Mock::given(method("GET"))
                    .and(path("/playlist/A"))
                    .respond_with(ResponseTemplate::new(status).set_body_string(body))
                    .expect(if unreadable { 0 } else { 1 })
                    .mount(&server)
                    .await;
                Mock::given(method("GET"))
                    .and(path("/playlist/B"))
                    .respond_with(ResponseTemplate::new(200).set_body_string(playlist(
                        if second_missing {
                            "Other Film"
                        } else {
                            "Example Film"
                        },
                    )))
                    .expect(1)
                    .mount(&server)
                    .await;
                Mock::given(method("GET"))
                    .and(path("/movie/demo/synthetic/1.avi"))
                    .respond_with(ResponseTemplate::new(200).set_body_bytes(AVI))
                    .expect(if second_missing { 0 } else { 1 })
                    .mount(&server)
                    .await;
                let dir = tempfile::tempdir().unwrap();
                let (repository, links, engine) =
                    transfer_fixture(dir.path(), &server, &[], 0b11, unreadable);
                let mut changes = engine.subscribe();
                let id = engine
                    .add_linked_job(film_request(repository.id))
                    .await
                    .unwrap();
                let job = loop {
                    let job = engine.job(&id).await.unwrap().unwrap();
                    if job.state.is_terminal() {
                        break job;
                    }
                    changes.changed().await.unwrap();
                };
                if second_missing {
                    assert_eq!(job.state, HttpJobState::Failed);
                    assert_eq!(job.error_reason.as_deref(), Some(reason));
                } else {
                    assert_eq!(
                        job.state,
                        HttpJobState::Completed,
                        "{reason}: {:?}",
                        job.error
                    );
                }
                assert_eq!(
                    links.transfer_status(&["fixture-source".into()])[&fixture_account_id(0)]
                        .cooldown_reason,
                    (!matches!(
                        reason,
                        refusal::OFFER_URL_MISSING | refusal::OFFER_URL_AMBIGUOUS
                    ))
                    .then_some(reason),
                );
                engine.begin_shutdown();
                engine.workers().wait().await;
            }
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn playlist_outage_waits_for_a_busy_account_without_spending_job_retries() {
        use super::super::state::HttpJobState;
        use wiremock::matchers::path;

        const AVI: &[u8] = b"RIFF\x04\0\0\0AVI ";
        const BOUND: Duration = Duration::from_secs(60);
        let (server, dir, repository, engine, held, id, mut changes) =
            tokio::time::timeout(BOUND, async {
                let server = MockServer::start().await;
                Mock::given(method("GET"))
                    .and(path("/playlist/A"))
                    .respond_with(ResponseTemplate::new(503).insert_header("Retry-After", "120"))
                    .expect(2)
                    .mount(&server)
                    .await;
                let playlist = format!(
                    "#EXTM3U\n#EXTINF:-1,Example Film (2024)\n{}/movie/demo/synthetic/1.avi\n",
                    server.uri(),
                );
                Mock::given(method("GET"))
                    .and(path("/playlist/B"))
                    .respond_with(ResponseTemplate::new(200).set_body_string(playlist))
                    .expect(1)
                    .mount(&server)
                    .await;
                Mock::given(method("GET"))
                    .and(path("/movie/demo/synthetic/1.avi"))
                    .respond_with(ResponseTemplate::new(200).set_body_bytes(AVI))
                    .expect(1)
                    .mount(&server)
                    .await;
                let dir = tempfile::tempdir().unwrap();
                let (repository, links, engine) =
                    transfer_fixture(dir.path(), &server, &[], 0b11, false);
                let source_id = "fixture-source";
                let source = Arc::clone(links.sources().entry(source_id.into()).or_default());
                let account_b = CatalogTransferAccount {
                    id: fixture_account_id(1),
                    ..account(1, 1)
                };
                let Selection::Reserved(held) = source.select(
                    source_id,
                    2,
                    &[account_b],
                    Utc::now(),
                    &CatalogRound::default(),
                ) else {
                    panic!("account B must have one slot to hold");
                };
                let mut changes = engine.subscribe();
                let id = engine
                    .add_linked_job(film_request(repository.id))
                    .await
                    .unwrap();
                loop {
                    let job = engine.job(&id).await.unwrap().unwrap();
                    let statuses = links.transfer_status(&[source_id.into()]);
                    assert!(!job.state.is_terminal(), "{:?}", job.error);
                    assert!(job.catalog_retry.is_none(), "waiting for B spent a retry");
                    if job.state == HttpJobState::Queued
                        && statuses.get(&fixture_account_id(0)).is_some_and(|status| {
                            status.cooldown_reason == Some(refusal::FETCH_FAILED)
                        })
                    {
                        break;
                    }
                    changes.changed().await.unwrap();
                }
                (server, dir, repository, engine, held, id, changes)
            })
            .await
            .unwrap();

        tokio::time::pause();
        let deadline = std::time::Instant::now() + BOUND;
        // Let the one reconsideration of A finish before checking the parked
        // job. A settings read alone can precede the second HTTP response.
        tokio::time::advance(Duration::from_mins(6)).await;
        loop {
            let job = engine.job(&id).await.unwrap().unwrap();
            let refused_twice = held
                .source
                .state()
                .accounts
                .get(&fixture_account_id(0))
                .is_some_and(|account| account.failures == 2 && account.active == 0);
            assert!(job.catalog_retry.is_none());
            assert!(!job.state.is_terminal());
            if refused_twice && job.state == HttpJobState::Queued {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "second refusal of A");
            tokio::task::yield_now().await;
        }
        // Observe each admission check across 25 wakes and 150 virtual minutes.
        for _ in 0..25 {
            let reads = repository.settings_reads.load(Ordering::Relaxed);
            tokio::time::advance(Duration::from_mins(6)).await;
            while repository.settings_reads.load(Ordering::Relaxed) == reads {
                assert!(
                    std::time::Instant::now() < deadline,
                    "admission did not recheck settings"
                );
                tokio::task::yield_now().await;
            }
            let job = engine.job(&id).await.unwrap().unwrap();
            assert_eq!(job.state, HttpJobState::Queued);
            assert!(job.catalog_retry.is_none());
        }
        tokio::time::resume();

        drop(held);
        tokio::time::timeout(BOUND, async {
            loop {
                let job = engine.job(&id).await.unwrap().unwrap();
                if job.state.is_terminal() {
                    assert_eq!(job.state, HttpJobState::Completed, "{:?}", job.error);
                    assert_eq!(
                        tokio::fs::read(&job.files[0].final_path).await.unwrap(),
                        AVI
                    );
                    break;
                }
                changes.changed().await.unwrap();
            }
            engine.begin_shutdown();
            engine.workers().wait().await;
            server.verify().await;
        })
        .await
        .unwrap();
        drop(dir);
    }

    #[tokio::test]
    async fn media_auth_refusal_reads_a_fresh_playlist_before_changing_account() {
        use super::super::state::HttpJobState;
        use wiremock::matchers::path;

        const AVI: &[u8] = b"RIFF\x04\0\0\0AVI ";
        tokio::time::timeout(Duration::from_secs(60), async {
            for (fresh_status, fallback_enabled) in [(200, true), (403, true), (403, false)] {
                let server = MockServer::start().await;
                let base = server.uri();
                let reads = AtomicUsize::new(0);
                Mock::given(method("GET"))
                    .and(path("/playlist/A"))
                    .respond_with(move |_: &wiremock::Request| {
                        let version = reads.fetch_add(1, Ordering::Relaxed);
                        ResponseTemplate::new(200).set_body_string(format!(
                            "#EXTM3U\n#EXTINF:-1,Example Film (2024)\n{base}/movie/demo/synthetic/{version}.avi\n",
                        ))
                    })
                    .expect(2)
                    .mount(&server)
                    .await;
                let fallback = fresh_status == 403 && fallback_enabled;
                Mock::given(method("GET"))
                    .and(path("/playlist/B"))
                    .respond_with(ResponseTemplate::new(200).set_body_string(format!(
                        "#EXTM3U\n#EXTINF:-1,Example Film (2024)\n{}/movie/demo/synthetic/2.avi\n",
                        server.uri(),
                    )))
                    .expect(if fallback { 1 } else { 0 })
                    .mount(&server)
                    .await;
                for (version, status, requests) in [
                    (0, 401, 1),
                    (1, fresh_status, 1),
                    (2, 200, if fallback { 1 } else { 0 }),
                ] {
                    Mock::given(method("GET"))
                        .and(path(format!("/movie/demo/synthetic/{version}.avi")))
                        .respond_with(ResponseTemplate::new(status).set_body_bytes(AVI))
                        .expect(requests)
                        .mount(&server)
                        .await;
                }
                let dir = tempfile::tempdir().unwrap();
                let accounts = if fallback_enabled { 0b11 } else { 0b01 };
                let (repository, links, engine) =
                    transfer_fixture(dir.path(), &server, &[], accounts, false);
                let mut changes = engine.subscribe();
                let id = engine.add_linked_job(film_request(repository.id)).await.unwrap();
                let job = loop {
                    let job = engine.job(&id).await.unwrap().unwrap();
                    if job.state.is_terminal() {
                        break job;
                    }
                    changes.changed().await.unwrap();
                };
                if fresh_status == 403 && !fallback_enabled {
                    assert_eq!(job.state, HttpJobState::Failed);
                    assert_eq!(job.error_reason.as_deref(), Some(http_release_refusal::LINK_REFUSED));
                } else {
                    assert_eq!(job.state, HttpJobState::Completed, "{:?}", job.error);
                }
                assert_eq!(
                    links.transfer_status(&["fixture-source".into()])[&fixture_account_id(0)]
                        .cooldown_reason,
                    None,
                );
                engine.begin_shutdown();
                engine.workers().wait().await;
            }
        })
        .await
        .unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn only_three_distinct_media_refusals_since_success_put_the_account_on_hold() {
        let source = Arc::new(CatalogConnections::default());
        let accounts = [account(0, 1)];
        let now = Utc::now();
        let Selection::Reserved(permit) =
            source.select("source", 1, &accounts, now, &CatalogRound::default())
        else {
            panic!("the account has one free slot");
        };
        let key = |value| OfferKey::from_digest(&[value; 32]);
        for value in [1, 2, 1] {
            permit.file_refused(key(value));
        }
        assert_eq!(source.status(now)[&accounts[0].id].cooldown_reason, None);
        permit.succeeded();
        for value in [3, 4] {
            permit.file_refused(key(value));
        }
        assert_eq!(source.status(now)[&accounts[0].id].cooldown_reason, None);
        permit.file_refused(key(5));
        assert_eq!(
            source.status(now)[&accounts[0].id].cooldown_reason,
            Some(refusal::ACCOUNT_AUTH_REFUSED),
        );
    }

    #[tokio::test]
    async fn transfer_tries_each_refused_account_before_deferring_the_round() {
        use super::super::linked_tests::DownloadLog;
        use super::super::state::HttpJobState;
        use wiremock::matchers::path;

        const SECRET: &str = "synthetic-account-address-marker";
        const AVI: &[u8] = b"RIFF\x04\0\0\0AVI ";
        let logs = DownloadLog::default();
        let writer = logs.clone();
        let _subscriber = tracing::subscriber::set_default(
            tracing_subscriber::fmt()
                .with_max_level(tracing::Level::INFO)
                .with_writer(move || writer.clone())
                .finish(),
        );
        tokio::time::timeout(Duration::from_secs(60), async {
            for refusals in 1..=3 {
                let server = MockServer::start().await;
                let playlist = |marker: char| format!(
                    "#EXTM3U\n#EXTINF:-1,Example Film (2024)\n{}/movie/{marker}/{SECRET}/1.avi\n",
                    server.uri(),
                );
                for (index, (marker, status)) in [('A', 401), ('B', 458), ('C', 429)]
                    .into_iter().enumerate()
                {
                    let requests = u64::from(index <= refusals);
                    let playlist_refused = index == 0 && index < refusals;
                    let list_response = if playlist_refused {
                        ResponseTemplate::new(status).insert_header("Retry-After", "120")
                    } else {
                        ResponseTemplate::new(200).set_body_string(playlist(marker))
                    };
                    Mock::given(method("GET"))
                        .and(path(format!("/playlist/{marker}")))
                        .respond_with(list_response)
                        .expect(requests)
                        .mount(&server)
                        .await;
                    let response = if index < refusals {
                        ResponseTemplate::new(status)
                            .insert_header("Retry-After", "120")
                            .set_body_string(SECRET)
                    } else {
                        ResponseTemplate::new(200).set_body_bytes(AVI)
                    };
                    Mock::given(method("GET"))
                        .and(path(format!("/movie/{marker}/{SECRET}/1.avi")))
                        .respond_with(response)
                        .expect(if playlist_refused { 0 } else { requests })
                        .mount(&server)
                        .await;
                }

                let dir = tempfile::tempdir().unwrap();
                let (repository, links, engine) = transfer_fixture(dir.path(), &server, &[], 0b111, false);
                let mut changes = engine.subscribe();
                let job_id = engine.add_linked_job(film_request(repository.id)).await.unwrap();
                let job = loop {
                    let job = engine.job(&job_id).await.unwrap().unwrap();
                    if job.state.is_terminal() || job.error_reason.is_some() {
                        break job;
                    }
                    changes.changed().await.unwrap();
                };
                let statuses = links.transfer_status(&["fixture-source".into()]);
                assert!(statuses.values().all(|status| status.active_transfers == 0));
                assert_eq!(statuses.values().filter(|status| status.cooldown_reason.is_some()).count(), refusals);
                if refusals == 3 {
                    assert_eq!(job.state, HttpJobState::Queued);
                    assert_eq!(job.error_reason.as_deref(), Some(refusal::ACCOUNT_PROVIDER_LIMIT));
                    assert_eq!(job.catalog_retry.unwrap().waits, 1);
                    let error = job.error.unwrap();
                    assert_eq!(error, refusal::describe(refusal::ACCOUNT_PROVIDER_LIMIT));
                    assert!(!error.contains(SECRET));
                } else {
                    assert_eq!(job.state, HttpJobState::Completed, "{:?}", job.error);
                    assert_eq!(tokio::fs::read(&job.files[0].final_path).await.unwrap(), AVI);
                }
                engine.begin_shutdown();
                engine.workers().wait().await;
            }
        }).await.unwrap();
        let logs = logs.0.lock().unwrap();
        assert!(
            !logs
                .windows(SECRET.len())
                .any(|window| window == SECRET.as_bytes())
        );
    }

    #[tokio::test]
    async fn account_release_and_resume_after_a_checkpoint() {
        use super::super::state::HttpJobState;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use wiremock::matchers::{header, path};

        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        enum Stop {
            Pause,
            Remove,
            Shutdown,
            DisableAndFinish,
            PauseAndResume,
            PauseAndRestart,
            PauseAndFail,
        }

        const AVI: &[u8] = b"RIFF\x10\0\0\0AVI synthetic data";
        const OFFSET: usize = 12;
        const ETAG: &str = "\"fixture-original\"";
        for stop in [
            Stop::Pause,
            Stop::Remove,
            Stop::Shutdown,
            Stop::DisableAndFinish,
            Stop::PauseAndResume,
            Stop::PauseAndRestart,
            Stop::PauseAndFail,
        ] {
            tokio::time::timeout(Duration::from_secs(60), async {
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                let address = listener.local_addr().unwrap();
                let (finish, wait_to_finish) = tokio::sync::oneshot::channel();
                let media = tokio::spawn(async move {
                    let (mut stream, _) = listener.accept().await.unwrap();
                    let mut request = Vec::new();
                    while !request.ends_with(b"\r\n\r\n") {
                        request.push(stream.read_u8().await.unwrap());
                    }
                    let headers = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nETag: {ETAG}\r\nConnection: close\r\n\r\n", AVI.len());
                    stream.write_all(headers.as_bytes()).await.unwrap();
                    stream.write_all(&AVI[..OFFSET]).await.unwrap();
                    if stop == Stop::DisableAndFinish {
                        wait_to_finish.await.unwrap();
                        stream.write_all(&AVI[OFFSET..]).await.unwrap();
                    } else {
                        let mut eof = [0];
                        assert_eq!(stream.read(&mut eof).await.unwrap(), 0);
                    }
                });
                let server = MockServer::start().await;
                let switching = matches!(stop, Stop::PauseAndResume | Stop::PauseAndRestart | Stop::PauseAndFail);
                for (account, url, count) in [
                    ('A', format!("http://{address}/movie/demo/first/1.avi"), 1),
                    ('B', format!("{}/movie/demo/second/1.avi", server.uri()), u64::from(switching)),
                ] {
                    let playlist = format!("#EXTM3U\n#EXTINF:-1,Example Film (2024)\n{url}\n");
                    Mock::given(method("GET")).and(path(format!("/playlist/{account}")))
                        .respond_with(ResponseTemplate::new(200).set_body_string(playlist))
                        .expect(count).mount(&server).await;
                }
                let range_response = if stop == Stop::PauseAndFail {
                    ResponseTemplate::new(400)
                } else {
                    let mut response = ResponseTemplate::new(206)
                        .insert_header("Content-Range", format!("bytes {OFFSET}-{}/{}", AVI.len() - 1, AVI.len()))
                        .set_body_bytes(&AVI[OFFSET..]);
                    if stop == Stop::PauseAndResume {
                        response = response.insert_header("ETag", ETAG);
                    }
                    response
                };
                Mock::given(method("GET")).and(path("/movie/demo/second/1.avi"))
                    .and(header("Range", format!("bytes={OFFSET}-").as_str()))
                    .respond_with(range_response).with_priority(1)
                    .expect(u64::from(switching)).mount(&server).await;
                Mock::given(method("GET")).and(path("/movie/demo/second/1.avi"))
                    .respond_with(ResponseTemplate::new(200).set_body_bytes(AVI)).with_priority(2)
                    .expect(u64::from(stop == Stop::PauseAndRestart)).mount(&server).await;

                let dir = tempfile::tempdir().unwrap();
                let (repository, links, engine) = transfer_fixture(dir.path(), &server, &[address.port()], 0b11, false);
                engine.set_checkpoint_cadence(1, Duration::from_hours(1));
                let mut changes = engine.subscribe();
                let id = engine.add_linked_job(film_request(repository.id)).await.unwrap();
                let partial = loop {
                    let job = engine.job(&id).await.unwrap().unwrap();
                    assert_ne!(job.state, HttpJobState::Failed, "{:?}", job.error);
                    if job.files[0].bytes_done == OFFSET as u64 {
                        break job.files[0].part_path();
                    }
                    changes.changed().await.unwrap();
                };
                let source_ids = ["fixture-source".into()];
                assert_eq!(links.transfer_status(&source_ids)[&fixture_account_id(0)].active_transfers, 1);
                match stop {
                    Stop::Pause => engine.pause(&id).await.unwrap(),
                    Stop::Remove => engine.remove(&id, false).await.unwrap(),
                    Stop::Shutdown => engine.begin_shutdown(),
                    _ => {
                        repository.account.store(0b10, Ordering::Relaxed);
                        links.refresh_accounts("fixture-source", Some(&fixture_account_id(0))).await;
                        if switching {
                            engine.pause(&id).await.unwrap();
                        } else {
                            let key = offer_download_link_key(repository.id);
                            let parked = AtomicBool::new(false);
                            let round = CatalogRound::default();
                            let waiting = links.admit(&key, Some("fixture-source"), &parked, &round);
                            tokio::pin!(waiting);
                            assert!(poll!(&mut waiting).is_pending());
                            assert!(parked.load(Ordering::Acquire));
                            assert_eq!(links.transfer_status(&source_ids)[&fixture_account_id(0)].active_transfers, 1);
                            finish.send(()).unwrap();
                        }
                    }
                }
                media.await.unwrap();
                if switching {
                    engine.resume(&id).await.unwrap();
                }
                if switching || stop == Stop::DisableAndFinish {
                    let job = loop {
                        let job = engine.job(&id).await.unwrap().unwrap();
                        if job.state.is_terminal() { break job; }
                        changes.changed().await.unwrap();
                    };
                    if stop == Stop::PauseAndFail {
                        assert_eq!(job.state, HttpJobState::Failed);
                        assert_eq!(tokio::fs::read(&partial).await.unwrap(), &AVI[..OFFSET]);
                    } else {
                        assert_eq!(job.state, HttpJobState::Completed, "{:?}", job.error);
                        assert_eq!(job.files[0].attempt, if stop == Stop::PauseAndRestart { 2 } else { 1 });
                        assert_eq!(tokio::fs::read(&job.files[0].final_path).await.unwrap(), AVI);
                    }
                } else {
                    assert_eq!(tokio::fs::read(&partial).await.unwrap(), &AVI[..OFFSET]);
                }
                engine.begin_shutdown();
                engine.workers().wait().await;
                assert!(links.transfer_status(&source_ids).values().all(|status| status.active_transfers == 0));
            }).await.unwrap_or_else(|_| panic!("fixture timed out for {stop:?}"));
        }
    }

    fn transfer_fixture(
        dir: &std::path::Path,
        server: &MockServer,
        extra_ports: &[u16],
        enabled_accounts: u8,
        unreadable_first: bool,
    ) -> (
        Arc<FixtureTicket>,
        Arc<CatalogLinks>,
        Arc<super::super::engine::HttpEngine>,
    ) {
        use super::super::engine::{HttpEngine, HttpEngineLimits};
        use super::super::transfer::Egress;

        let repository = Arc::new(FixtureTicket {
            id: DownloadId::new(),
            allowed: AtomicBool::new(true),
            account: AtomicU8::new(enabled_accounts),
            switch_on_pending_keys: None,
            settings_reads: AtomicUsize::new(0),
            offer_key: example_film_key(),
        });
        let mut ports = vec![server.address().port()];
        ports.extend_from_slice(extra_ports);
        let fetcher = Arc::new(HttpCatalogListFetcher::for_fixture_ports(
            Default::default(),
            &ports,
        ));
        let resolver = Arc::new(OfferUrlResolver::new(
            fetcher.clone(),
            Arc::new(PlaylistFixtureCipher {
                base: server.uri(),
                unreadable_first,
            }),
            SyncLimits::default(),
        ));
        let links = Arc::new(CatalogLinks::new(repository.clone(), resolver));
        let engine = HttpEngine::new_with_link_source(
            "fixture-balance".into(),
            dir.to_path_buf(),
            HttpEngineLimits {
                max_concurrent_downloads: 1,
                max_connections_per_host: 1,
                bandwidth_limit_kbps: None,
            },
            Egress::CatalogFixture(fetcher),
            "fixture".into(),
            None,
            Some(links.clone()),
        );
        (repository, links, engine)
    }

    fn film_request(id: DownloadId) -> super::super::linked::LinkedJobRequest {
        use super::super::linked::{LinkedFile, LinkedJobRequest};
        use super::super::state::HttpFileRole;

        LinkedJobRequest {
            download_id: Some(id.to_wire()),
            title_id: "fixture-title".into(),
            title_name: "Example Film".into(),
            facet: "movie".into(),
            release_name: "Example.Film.2024".into(),
            category: None,
            job_folder: "example-film".into(),
            files: vec![LinkedFile {
                role: HttpFileRole::Media,
                relative_path: "example-film.avi".into(),
                link_key: offer_download_link_key(id),
                size_bytes: None,
                language: None,
            }],
            expected_size_bytes: None,
            expected_duration_seconds: None,
            verify: scryer_plugin_sdk::PluginHttpVerify {
                require_video: false,
                ..Default::default()
            },
            subtitle_required: false,
        }
    }

    struct PlaylistFixtureCipher {
        base: String,
        unreadable_first: bool,
    }

    impl SourceUrlCipher for PlaylistFixtureCipher {
        fn encrypt(
            &self,
            _: &SourceUrl,
        ) -> Result<EncryptedSourceUrl, scryer_application::catalog_sources::CatalogRefusal>
        {
            unreachable!("only the reader is in use")
        }

        fn decrypt(
            &self,
            encrypted: &EncryptedSourceUrl,
        ) -> Result<SourceUrl, scryer_application::catalog_sources::CatalogRefusal> {
            let marker = encrypted
                .stored()
                .strip_prefix("enc:v1:")
                .unwrap()
                .chars()
                .next()
                .unwrap();
            if self.unreadable_first && marker == 'A' {
                return Err(scryer_application::catalog_sources::CatalogRefusal::new(
                    refusal::URL_UNREADABLE,
                ));
            }
            SourceUrl::parse(&format!("{}/playlist/{marker}", self.base))
        }
    }

    #[test]
    fn only_transient_playlist_refusals_can_defer_an_exhausted_round() {
        use scryer_application::catalog_sources::refusal::CatalogRefusal;

        for reason in [
            refusal::DESTINATION_UNRESOLVED,
            refusal::FETCH_TIMEOUT,
            refusal::EDIT_CONFLICT,
            refusal::SYNC_ABORTED,
            refusal::SYNC_INTERRUPTED,
        ] {
            assert!(retryable_playlist_refusal(CatalogRefusal::new(reason)));
        }
        for reason in [
            refusal::DESTINATION_PRIVATE,
            refusal::URL_SCHEME_UNSUPPORTED,
            refusal::REDIRECT_INVALID,
            refusal::HLS_MANIFEST,
        ] {
            assert!(!retryable_playlist_refusal(CatalogRefusal::new(reason)));
        }
        for (status, retry) in [
            (None, true),
            (Some(402), false),
            (Some(404), false),
            (Some(408), true),
            (Some(410), false),
            (Some(451), false),
            (Some(503), true),
            (Some(509), true),
            (Some(521), true),
            (Some(530), true),
        ] {
            let error = CatalogRefusal::new(refusal::FETCH_FAILED);
            let error = status.map_or(error, |status| error.with_status(status));
            assert_eq!(retryable_playlist_refusal(error), retry, "{status:?}");
        }
    }

    #[tokio::test]
    async fn catalog_link_honors_playlist_retry_after_and_rechecks_authorization() {
        tokio::time::timeout(std::time::Duration::from_secs(30), async {
            let server = MockServer::start().await;
            let cases = [
                (503, "9", Some(Duration::from_secs(9))),
                (521, "420", Some(Duration::from_secs(420))),
                (503, "0", None),
                (503, "Sat, 01 Jan 2000 00:00:00 GMT", None),
                (503, "invalid", None),
            ];
            for (index, (status, header, _)) in cases.iter().enumerate() {
                Mock::given(method("GET"))
                    .respond_with(
                        ResponseTemplate::new(*status).insert_header("Retry-After", *header),
                    )
                    .with_priority(u8::try_from(index + 1).unwrap())
                    .up_to_n_times(1)
                    .expect(1)
                    .mount(&server)
                    .await;
            }
            let id = DownloadId::new();
            let repository = Arc::new(FixtureTicket {
                id,
                allowed: AtomicBool::new(true),
                account: AtomicU8::new(1),
                switch_on_pending_keys: None,
                settings_reads: AtomicUsize::new(0),
                offer_key: fixture_key(),
            });
            let fetcher = Arc::new(HttpCatalogListFetcher::for_fixture_ports(
                Default::default(),
                &[server.address().port()],
            ));
            let resolver = Arc::new(OfferUrlResolver::new(
                fetcher,
                Arc::new(FixtureCipher(server.uri())),
                SyncLimits::default(),
            ));
            let links = CatalogLinks::new(repository.clone(), resolver);
            let key = offer_download_link_key(id);
            let parked = AtomicBool::new(false);
            let round = CatalogRound::default();
            let permit = links
                .admit(&key, None, &parked, &round)
                .await
                .unwrap()
                .unwrap();
            let request = LinkRequest {
                job_id: "fixture-job",
                key: &key,
                purpose: LinkPurpose::Start,
                catalog_permit: Some(&permit),
            };
            for (_, header, expected) in cases {
                assert!(
                    matches!(
                        links.resolve(&request).await,
                        LinkOutcome::AccountRefused {
                            reason: refusal::FETCH_FAILED,
                            wait,
                            retry_round: true,
                        } if wait == expected
                    ),
                    "{header}"
                );
            }
            repository.allowed.store(false, Ordering::Relaxed);
            assert!(matches!(
                links.resolve(&request).await,
                LinkOutcome::Refused {
                    reason: refusal::ACQUISITION_DISABLED,
                    ..
                }
            ));
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn discards_the_resolved_link_when_the_ticket_switches_accounts() {
        tokio::time::timeout(std::time::Duration::from_secs(60), async {
            let server = MockServer::start().await;
            let playlist = "#EXTM3U\n#EXTINF:-1,Example Film (2024)\nhttps://example.invalid/movie/demo/synthetic/1.mkv\n";
            Mock::given(method("GET"))
                .respond_with(ResponseTemplate::new(200).set_body_string(playlist))
                .expect(2)
                .mount(&server)
                .await;
            let id = DownloadId::new();
            let fetcher = Arc::new(HttpCatalogListFetcher::for_fixture_ports(
                Default::default(),
                &[server.address().port()],
            ));
            let resolver = Arc::new(OfferUrlResolver::new(
                fetcher,
                Arc::new(FixtureCipher(server.uri())),
                SyncLimits::default(),
            ));
            let repository = Arc::new(FixtureTicket {
                id,
                allowed: AtomicBool::new(true),
                account: AtomicU8::new(1),
                switch_on_pending_keys: Some(2),
                settings_reads: AtomicUsize::new(0),
                offer_key: example_film_key(),
            });
            let links = CatalogLinks::new(repository, resolver);
            let key = offer_download_link_key(id);
            let parked = AtomicBool::new(false);
            let round = CatalogRound::default();
            let permit = links.admit(&key, None, &parked, &round).await.unwrap().unwrap();
            let request = LinkRequest {
                job_id: "fixture-job",
                key: &key,
                purpose: LinkPurpose::Start,
                catalog_permit: Some(&permit),
            };
            assert!(matches!(links.resolve(&request).await, LinkOutcome::AccountChanged));
            drop(permit);

            let permit = links.admit(&key, None, &parked, &round).await.unwrap().unwrap();
            let request = LinkRequest {
                job_id: "fixture-job",
                key: &key,
                purpose: LinkPurpose::Start,
                catalog_permit: Some(&permit),
            };
            assert!(matches!(links.resolve(&request).await, LinkOutcome::Ready(_)));
        })
        .await
        .unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn parked_download_cannot_take_the_single_slot_promised_to_a_playlist() {
        let id = DownloadId::new();
        let repository = Arc::new(FixtureTicket {
            id,
            allowed: AtomicBool::new(true),
            account: AtomicU8::new(1),
            switch_on_pending_keys: None,
            settings_reads: AtomicUsize::new(0),
            offer_key: fixture_key(),
        });
        let resolver = Arc::new(OfferUrlResolver::new(
            Arc::new(HttpCatalogListFetcher::new()),
            Arc::new(FixtureCipher("https://example.invalid/list.m3u".into())),
            SyncLimits::default(),
        ));
        let links = CatalogLinks::new(repository, resolver);
        let key = offer_download_link_key(id);
        let round = CatalogRound::default();
        let parked = AtomicBool::new(false);
        let source = "fixture-source";
        let ttl = Some(Duration::from_mins(10));
        tokio::time::timeout(Duration::from_secs(60), async {
            let held = links
                .admit(&key, None, &parked, &round)
                .await
                .unwrap()
                .unwrap();
            let accounts = [held.account.clone()];
            let waiting = links.admit(&key, Some(source), &parked, &round);
            tokio::pin!(waiting);
            assert!(poll!(&mut waiting).is_pending());
            assert!(parked.load(Ordering::Acquire));
            assert!(matches!(
                links
                    .reserve_playlist(source, 1, &accounts, ttl)
                    .await
                    .unwrap(),
                CatalogPlaylistAdmission::Busy
            ));
            links.accounts_checked(source, &accounts).await;
            drop(held);
            assert!(poll!(&mut waiting).is_pending());
            let CatalogPlaylistAdmission::Reserved(slot) = links
                .reserve_playlist(source, 1, &accounts, ttl)
                .await
                .unwrap()
            else {
                panic!("the next tick must take the free slot")
            };
            assert!(poll!(&mut waiting).is_pending());
            drop(slot);
            assert!(waiting.await.unwrap().is_some());
        })
        .await
        .unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn admission_waits_for_an_account_to_be_renewed() {
        let id = DownloadId::new();
        let repository = Arc::new(FixtureTicket {
            id,
            allowed: AtomicBool::new(true),
            account: AtomicU8::new(0),
            switch_on_pending_keys: None,
            settings_reads: AtomicUsize::new(0),
            offer_key: fixture_key(),
        });
        let resolver = Arc::new(OfferUrlResolver::new(
            Arc::new(HttpCatalogListFetcher::new()),
            Arc::new(FixtureCipher("https://example.invalid/list.m3u".into())),
            SyncLimits::default(),
        ));
        let links = CatalogLinks::new(repository.clone(), resolver);
        let key = offer_download_link_key(id);
        let first_parked = AtomicBool::new(false);
        let second_parked = AtomicBool::new(false);
        let round = CatalogRound::default();
        let first = links.admit(&key, None, &first_parked, &round);
        let second = links.admit(&key, None, &second_parked, &round);
        tokio::pin!(first, second);
        assert!(poll!(&mut first).is_pending());
        assert!(poll!(&mut second).is_pending());
        assert!(first_parked.load(Ordering::Acquire));
        assert!(second_parked.load(Ordering::Acquire));
        assert_eq!(repository.settings_reads.load(Ordering::Relaxed), 1);

        tokio::time::advance(ACCOUNT_RETRY_INTERVAL).await;
        assert!(poll!(&mut second).is_pending());
        assert!(poll!(&mut first).is_pending());
        assert_eq!(repository.settings_reads.load(Ordering::Relaxed), 2);

        repository.account.store(1, Ordering::Relaxed);
        links.invalidate_source("fixture-source");
        let first = tokio::time::timeout(Duration::from_secs(1), first)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(poll!(&mut second).is_pending());
        drop(first);
        let second = tokio::time::timeout(Duration::from_secs(1), second)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        drop(second);
        assert_eq!(repository.settings_reads.load(Ordering::Relaxed), 3);
    }

    #[tokio::test(start_paused = true)]
    async fn admissions_share_a_source_refusal_until_settings_change() {
        let id = DownloadId::new();
        let repository = Arc::new(FixtureTicket {
            id,
            allowed: AtomicBool::new(false),
            account: AtomicU8::new(1),
            switch_on_pending_keys: None,
            settings_reads: AtomicUsize::new(0),
            offer_key: fixture_key(),
        });
        let resolver = Arc::new(OfferUrlResolver::new(
            Arc::new(HttpCatalogListFetcher::new()),
            Arc::new(FixtureCipher("https://example.invalid/list.m3u".into())),
            SyncLimits::default(),
        ));
        let links = CatalogLinks::new(repository.clone(), resolver);
        let key = offer_download_link_key(id);
        let round = CatalogRound::default();
        let parked = AtomicBool::new(false);
        tokio::time::timeout(Duration::from_secs(1), async {
            for _ in 0..3 {
                assert_eq!(
                    links
                        .admit(&key, None, &parked, &round)
                        .await
                        .err()
                        .unwrap()
                        .reason(),
                    Some(refusal::ACQUISITION_DISABLED),
                );
            }
            assert_eq!(repository.settings_reads.load(Ordering::Relaxed), 1);

            repository.allowed.store(true, Ordering::Relaxed);
            links.invalidate_source("fixture-source");
            assert!(
                links
                    .admit(&key, None, &parked, &round)
                    .await
                    .unwrap()
                    .is_some()
            );
            assert_eq!(repository.settings_reads.load(Ordering::Relaxed), 2);
        })
        .await
        .unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn exhausted_round_keeps_the_outage_reason_and_provider_delay() {
        let source = Arc::new(CatalogConnections::default());
        let accounts = [account(0, 1), account(1, 1)];
        let now = Utc::now();
        let mut round = CatalogRound::default();
        let Selection::Reserved(first) = source.select("source", 2, &accounts, now, &round) else {
            panic!("account A must be available");
        };
        assert_eq!(first.account.id, accounts[0].id);
        let wait = Duration::from_secs(420);
        first.refuse(refusal::FETCH_FAILED, Some(wait), true, &mut round);
        drop(first);

        let Selection::Reserved(second) = source.select("source", 2, &accounts, now, &round) else {
            panic!("account B must be tried before deferring");
        };
        assert_eq!(second.account.id, accounts[1].id);
        second.refuse(refusal::OFFER_URL_MISSING, None, false, &mut round);
        drop(second);

        assert!(matches!(
            source.select("source", 2, &accounts, now, &round),
            Selection::Exhausted { reason: refusal::FETCH_FAILED, delay: Some(delay) }
                if delay == wait
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn rejection_cooldown_grows_up_to_the_maximum() {
        let source = Arc::new(CatalogConnections::default());
        let accounts = [account(0, 1)];
        let mut now = DateTime::from_timestamp(1_900_000_000, 0).unwrap();
        for seconds in [30, 60, 120, 240, 300, 300] {
            let mut round = CatalogRound::default();
            let Selection::Reserved(permit) = source.select("source", 1, &accounts, now, &round)
            else {
                panic!("previous cooldown expired");
            };
            permit.refuse(refusal::ACCOUNT_AUTH_REFUSED, None, true, &mut round);
            drop(permit);
            let status = source.status(now);
            assert_eq!(
                status[&accounts[0].id].cooldown_until,
                Some(now + chrono::Duration::seconds(seconds))
            );
            assert!(matches!(source.select("source", 1, &accounts, now, &round),
                Selection::Exhausted { reason: refusal::ACCOUNT_AUTH_REFUSED, delay: Some(delay) }
                    if delay == Duration::from_secs(seconds as u64)));
            tokio::time::advance(Duration::from_secs(seconds as u64)).await;
            now += chrono::Duration::seconds(seconds);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn expiration_blocks_new_reservations_while_the_open_slot_still_counts() {
        let source = Arc::new(CatalogConnections::default());
        let before = DateTime::from_timestamp(1_900_000_000, 0).unwrap();
        let expiration = before + chrono::Duration::seconds(5);
        let accounts = [
            CatalogTransferAccount {
                expires_at: Some(expiration),
                ..account(0, 1)
            },
            account(1, 1),
        ];
        let round = CatalogRound::default();
        let Selection::Reserved(first) = source.select("source", 1, &accounts, before, &round)
        else {
            panic!("first account is initially valid");
        };
        assert_eq!(first.account.id, accounts[0].id);
        tokio::time::advance(Duration::from_secs(5)).await;
        assert!(matches!(
            source.select("source", 1, &accounts, expiration, &round),
            Selection::Waiting(_)
        ));
        drop(first);
        let Selection::Reserved(second) = source.select("source", 1, &accounts, expiration, &round)
        else {
            panic!("second account can take over");
        };
        assert_eq!(second.account.id, accounts[1].id);
    }

    #[tokio::test(start_paused = true)]
    async fn editing_an_account_invalidates_its_settings_and_keeps_both_slots_counted() {
        let source = Arc::new(CatalogConnections::default());
        let accounts = [account(0, 1), account(1, 1)];
        let now = Utc::now();
        let round = CatalogRound::default();
        let Selection::Reserved(first) = source.select("source", 2, &accounts, now, &round) else {
            panic!("first slot");
        };
        let Selection::Reserved(second) = source.select("source", 2, &accounts, now, &round) else {
            panic!("second slot");
        };
        source.invalidate(Some(&first.account.id), false);
        assert!(first.changed.is_cancelled());
        assert!(!second.changed.is_cancelled());
        assert_eq!(source.status(now)[&first.account.id].active_transfers, 1);
        assert!(matches!(
            source.select("source", 2, &accounts, now, &round),
            Selection::Waiting(_)
        ));
        drop(first);
        let Selection::Waiting(_) = source.select("source", 2, &accounts[1..], now, &round) else {
            panic!("a disabled account cannot supply the next slot");
        };
        drop(second);
        assert!(
            source
                .status(now)
                .values()
                .all(|status| status.active_transfers == 0)
        );
    }
}
