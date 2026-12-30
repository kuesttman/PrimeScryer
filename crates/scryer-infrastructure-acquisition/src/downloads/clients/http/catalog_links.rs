//! Resolves catalog queue keys without retaining a media URL in the engine.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use async_trait::async_trait;
use scryer_application::catalog_sources::offer_downloads::{
    CatalogOfferDownloadRepository, parse_offer_download_link_key,
};
use scryer_application::catalog_sources::offer_resolution::{OfferUrlRequest, OfferUrlResolver};
use scryer_application::catalog_sources::refusal;
use scryer_application::http_release_refusal;
use tokio::sync::Notify;

use super::engine::MAX_ACTIVE_JOBS;
use super::linked::{LinkOutcome, LinkPurpose, LinkRequest, LinkSource, ResolvedLink};

const ACCOUNT_RETRY_INTERVAL: Duration = Duration::from_secs(30);

pub(crate) struct CatalogLinks {
    repository: Arc<dyn CatalogOfferDownloadRepository>,
    resolver: Arc<OfferUrlResolver>,
    sources: Mutex<HashMap<String, Weak<CatalogConnections>>>,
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
    }

    pub(crate) fn forget_offers(
        &self,
        keys: Vec<(String, scryer_application::catalog_sources::OfferKey)>,
    ) {
        self.resolver.forget_offers(keys);
    }

    fn source(&self, source_id: String, maximum: usize) -> Arc<CatalogConnections> {
        let mut sources = self
            .sources
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        sources.retain(|_, source| source.strong_count() != 0);
        let source = sources.entry(source_id).or_default();
        let connections = source.upgrade().unwrap_or_else(|| {
            let connections = Arc::new(CatalogConnections::new(maximum));
            *source = Arc::downgrade(&connections);
            connections
        });
        connections.set_maximum(maximum);
        connections
    }
}

struct CatalogConnections {
    counts: Mutex<(usize, usize)>,
    changed: Notify,
}

impl CatalogConnections {
    fn new(maximum: usize) -> Self {
        Self {
            counts: Mutex::new((maximum, 0)),
            changed: Notify::new(),
        }
    }

    fn set_maximum(&self, maximum: usize) {
        self.counts
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .0 = maximum;
        self.changed.notify_waiters();
    }

    async fn acquire(self: Arc<Self>) -> CatalogTransferPermit {
        loop {
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            {
                let mut counts = self
                    .counts
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                if counts.1 < counts.0 {
                    counts.1 += 1;
                    return CatalogTransferPermit(Arc::clone(&self));
                }
            }
            changed.await;
        }
    }
}

/// Releases the source's active connection when the engine drops the link.
pub(crate) struct CatalogTransferPermit(Arc<CatalogConnections>);

impl Drop for CatalogTransferPermit {
    fn drop(&mut self) {
        self.0
            .counts
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .1 -= 1;
        self.0.changed.notify_waiters();
    }
}

#[async_trait]
impl LinkSource for CatalogLinks {
    #[cfg(feature = "test-support")]
    fn fixture_egress(&self, key: &str) -> Option<super::transfer::Egress> {
        parse_offer_download_link_key(key)?;
        self.fixture_egress.clone()
    }

    async fn admit(
        &self,
        key: &str,
    ) -> Result<Option<CatalogTransferPermit>, super::transfer::TransferError> {
        use super::transfer::TransferError;
        let id = parse_offer_download_link_key(key).ok_or_else(|| {
            TransferError::Refused(
                http_release_refusal::LINK_KEY_INVALID,
                "the catalog transfer key is not valid".into(),
            )
        })?;
        let mut failures = 0;
        loop {
            match self
                .repository
                .offer_transfer_ticket(id, self.resolver.now())
                .await
            {
                Ok(Some(ticket)) => {
                    return Ok(Some(
                        self.source(ticket.source_id, ticket.connection_limit)
                            .acquire()
                            .await,
                    ));
                }
                Ok(None) => break,
                // Admission is cancellable and runs outside a transfer slot.
                // While the operator renews an account, the job stays queued.
                Err(error) if error.validation_reason() == Some(refusal::NO_ELIGIBLE_ACCOUNT) => {
                    tokio::time::sleep(ACCOUNT_RETRY_INTERVAL).await;
                }
                Err(error) if error.validation_reason().is_some() => {
                    let code = error.validation_reason().expect("validation reason");
                    return Err(TransferError::Refused(code, refusal::describe(code).into()));
                }
                Err(_) if failures < super::engine::MAX_LINK_WAITS => {
                    failures += 1;
                    tokio::time::sleep(Duration::from_secs(5)).await;
                }
                Err(_) => break,
            }
        }
        Err(TransferError::Refused(
            http_release_refusal::LINK_UNAVAILABLE,
            "the catalog transfer reservation is unavailable".into(),
        ))
    }

    async fn resolve(&self, request: &LinkRequest<'_>) -> LinkOutcome {
        let Some(download_id) = parse_offer_download_link_key(request.key) else {
            return LinkOutcome::Refused {
                reason: http_release_refusal::LINK_KEY_INVALID,
                message: "the catalog transfer key is not valid".into(),
            };
        };
        let ticket = match self
            .repository
            .offer_transfer_ticket(download_id, self.resolver.now())
            .await
        {
            Ok(Some(ticket)) => ticket,
            Ok(None) => return unavailable(),
            Err(error) => return ticket_refusal(error),
        };
        // A refused URL invalidates the playlist snapshot. A resume may
        // use a URL already read for this pending job.
        let pending_keys = match self
            .repository
            .pending_offer_transfer_keys(&ticket.source_id, MAX_ACTIVE_JOBS as i64)
            .await
        {
            Ok(keys) => keys,
            Err(_) => return retry_link(),
        };
        let result = self
            .resolver
            .resolve(OfferUrlRequest {
                source_id: ticket.source_id,
                account_id: ticket.account_id.clone(),
                account_expires_at: ticket.account_expires_at,
                revision: ticket.revision,
                encrypted_playlist: ticket.encrypted_playlist,
                requested_key: ticket.offer_key,
                pending_keys,
                fresh: request.purpose == LinkPurpose::Refused,
            })
            .await;
        // The selected account can change during the read, including at an
        // expiration boundary where the source revision stays the same.
        match self
            .repository
            .offer_transfer_ticket(download_id, self.resolver.now())
            .await
        {
            Ok(Some(current))
                if current.account_id == ticket.account_id
                    && current.revision == ticket.revision => {}
            Ok(Some(_)) => return retry_link(),
            Ok(None) => return unavailable(),
            Err(error) => return ticket_refusal(error),
        }
        match result {
            Ok(url) => match reqwest::Url::parse(url.expose_raw()) {
                Ok(url) => LinkOutcome::Ready(ResolvedLink::for_catalog(url)),
                Err(_) => refusal_outcome(refusal::URL_INVALID),
            },
            Err(error) if retryable_playlist_refusal(error) => LinkOutcome::RetryAfter {
                wait: error.retry_after(),
                message: refusal::describe(error.reason()).into(),
                reason: Some(error.reason()),
            },
            Err(error) => refusal_outcome(error.reason()),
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
    ) || (error.reason() == refusal::FETCH_FAILED
        && matches!(
            error.status(),
            None | Some(408 | 429 | 500 | 502 | 503 | 504)
        ))
}

fn ticket_refusal(error: scryer_application::AppError) -> LinkOutcome {
    match error.validation_reason() {
        Some(refusal::NO_ELIGIBLE_ACCOUNT) => LinkOutcome::RetryAfter {
            wait: Some(ACCOUNT_RETRY_INTERVAL),
            message: refusal::describe(refusal::NO_ELIGIBLE_ACCOUNT).into(),
            reason: Some(refusal::NO_ELIGIBLE_ACCOUNT),
        },
        Some(reason) => refusal_outcome(reason),
        None => retry_link(),
    }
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

    use std::collections::HashSet;
    use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

    use chrono::{DateTime, Utc};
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
    use wiremock::{Mock, MockServer, ResponseTemplate, matchers::method};

    struct FixtureTicket {
        id: DownloadId,
        allowed: AtomicBool,
        account: AtomicU8,
        switch_on_pending_keys: Option<u8>,
        offer_key: OfferKey,
    }

    fn fixture_key() -> OfferKey {
        OfferKey::parse(&"a".repeat(64)).unwrap()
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
            _now: DateTime<Utc>,
        ) -> AppResult<Option<OfferTransferTicket>> {
            assert_eq!(id, self.id);
            if !self.allowed.load(Ordering::Relaxed) {
                return Err(scryer_application::catalog_sources::CatalogRefusal::new(
                    refusal::ACQUISITION_DISABLED,
                )
                .into_app_error());
            }
            let account = self.account.load(Ordering::Relaxed);
            if account == 0 {
                return Err(scryer_application::catalog_sources::CatalogRefusal::new(
                    refusal::NO_ELIGIBLE_ACCOUNT,
                )
                .into_app_error());
            }
            Ok(Some(OfferTransferTicket {
                source_id: "fixture-source".into(),
                account_id: format!("fixture-account-{account}"),
                account_expires_at: None,
                revision: 1,
                encrypted_playlist: EncryptedSourceUrl::parse(
                    "enc:v1:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA==".into(),
                )
                .unwrap(),
                offer_key: self.offer_key.clone(),
                connection_limit: 1,
            }))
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
            unreachable!("not a recovery fixture")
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

    #[test]
    fn playlist_refusals_retry_dns_and_timeouts_but_stop_on_policy() {
        use scryer_application::catalog_sources::refusal::CatalogRefusal;

        for reason in [
            refusal::DESTINATION_UNRESOLVED,
            refusal::FETCH_TIMEOUT,
            refusal::EDIT_CONFLICT,
            refusal::SYNC_ABORTED,
        ] {
            assert!(retryable_playlist_refusal(CatalogRefusal::new(reason)));
        }
        for reason in [
            refusal::DESTINATION_PRIVATE,
            refusal::URL_SCHEME_UNSUPPORTED,
            refusal::REDIRECT_INVALID,
        ] {
            assert!(!retryable_playlist_refusal(CatalogRefusal::new(reason)));
        }
    }

    #[tokio::test]
    async fn catalog_link_honors_playlist_retry_after_and_rechecks_authorization() {
        tokio::time::timeout(std::time::Duration::from_secs(30), async {
            let server = MockServer::start().await;
            let cases = [
                ("9", Some(std::time::Duration::from_secs(9))),
                ("0", None),
                ("Sat, 01 Jan 2000 00:00:00 GMT", None),
                ("invalid", None),
            ];
            for (index, (header, _)) in cases.iter().enumerate() {
                Mock::given(method("GET"))
                    .respond_with(ResponseTemplate::new(503).insert_header("Retry-After", *header))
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
            let request = LinkRequest {
                job_id: "fixture-job",
                key: &key,
                purpose: LinkPurpose::Start,
            };
            let _permit = links.admit(&key).await.unwrap().unwrap();
            for (header, expected) in cases {
                assert!(
                    matches!(
                        links.resolve(&request).await,
                        LinkOutcome::RetryAfter { wait, .. } if wait == expected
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
        use scryer_application::catalog_sources::{
            domain::OfferKind,
            key::offer_key,
            offer::{NormalizedOffer, normalize_title},
        };

        tokio::time::timeout(std::time::Duration::from_secs(60), async {
            let server = MockServer::start().await;
            let playlist = "#EXTM3U\n#EXTINF:-1,Example Film (2024)\nhttps://example.invalid/movie/demo/synthetic/1.mkv\n";
            let offer_key = offer_key(&NormalizedOffer {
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
            });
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
                offer_key,
            });
            let links = CatalogLinks::new(repository, resolver);
            let key = offer_download_link_key(id);
            let request = LinkRequest {
                job_id: "fixture-job",
                key: &key,
                purpose: LinkPurpose::Start,
            };
            assert!(matches!(links.resolve(&request).await, LinkOutcome::RetryAfter { .. }));
            assert!(matches!(links.resolve(&request).await, LinkOutcome::Ready(_)));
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
            offer_key: fixture_key(),
        });
        let resolver = Arc::new(OfferUrlResolver::new(
            Arc::new(HttpCatalogListFetcher::new()),
            Arc::new(FixtureCipher("https://example.invalid/list.m3u".into())),
            SyncLimits::default(),
        ));
        let links = CatalogLinks::new(repository.clone(), resolver);
        let key = offer_download_link_key(id);
        let request = LinkRequest {
            job_id: "fixture-job",
            key: &key,
            purpose: LinkPurpose::Start,
        };
        assert!(matches!(
            links.resolve(&request).await,
            LinkOutcome::RetryAfter {
                wait: Some(wait),
                reason: Some(refusal::NO_ELIGIBLE_ACCOUNT),
                ..
            } if wait == ACCOUNT_RETRY_INTERVAL
        ));
        let waiting = links.admit(&key);
        tokio::pin!(waiting);
        assert!(poll!(&mut waiting).is_pending());
        for _ in 0..super::super::engine::MAX_LINK_WAITS {
            tokio::time::advance(ACCOUNT_RETRY_INTERVAL).await;
            assert!(poll!(&mut waiting).is_pending());
        }
        repository.account.store(1, Ordering::Relaxed);
        assert!(
            tokio::time::timeout(Duration::from_mins(2), waiting)
                .await
                .unwrap()
                .unwrap()
                .is_some()
        );
    }

    #[tokio::test]
    async fn a_source_permit_limits_parallel_transfers_and_wakes_waiters() {
        let source = Arc::new(CatalogConnections::new(1));
        let first = Arc::clone(&source).acquire().await;
        let waiting = Arc::clone(&source).acquire();
        tokio::pin!(waiting);
        assert!(poll!(&mut waiting).is_pending());
        drop(first);
        let second = tokio::time::timeout(std::time::Duration::from_secs(10), waiting)
            .await
            .unwrap();
        let extra = Arc::clone(&source).acquire();
        tokio::pin!(extra);
        assert!(poll!(&mut extra).is_pending());
        source.set_maximum(2);
        let third = tokio::time::timeout(std::time::Duration::from_secs(10), extra)
            .await
            .unwrap();
        drop((second, third));
    }
}
