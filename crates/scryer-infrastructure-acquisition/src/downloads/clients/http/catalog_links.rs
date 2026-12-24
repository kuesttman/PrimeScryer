//! Resolves catalog queue keys without retaining a media URL in the engine.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};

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

pub(crate) struct CatalogLinks {
    repository: Arc<dyn CatalogOfferDownloadRepository>,
    resolver: Arc<OfferUrlResolver>,
    sources: Mutex<HashMap<String, Weak<CatalogConnections>>>,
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
        }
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
    async fn resolve(&self, request: &LinkRequest<'_>) -> LinkOutcome {
        let Some(download_id) = parse_offer_download_link_key(request.key) else {
            return LinkOutcome::Refused {
                reason: http_release_refusal::LINK_KEY_INVALID,
                message: "the catalog transfer key is not valid".into(),
            };
        };
        let ticket = match self.repository.offer_transfer_ticket(download_id).await {
            Ok(Some(ticket)) => ticket,
            Ok(None) => return unavailable(),
            Err(error) => {
                return error
                    .validation_reason()
                    .map_or_else(retry_link, refusal_outcome);
            }
        };
        // Resume and link replacement bypass the cache even if another file
        // for the source has just resolved successfully.
        let pending_keys = match self
            .repository
            .pending_offer_transfer_keys(&ticket.source_id, MAX_ACTIVE_JOBS as i64)
            .await
        {
            Ok(keys) => keys,
            Err(_) => return retry_link(),
        };
        let connections = self.source(ticket.source_id.clone(), ticket.connection_limit);
        let result = self
            .resolver
            .resolve(OfferUrlRequest {
                source_id: ticket.source_id,
                revision: ticket.revision,
                encrypted_playlist: ticket.encrypted_playlist,
                requested_key: ticket.offer_key,
                pending_keys,
                fresh: request.purpose != LinkPurpose::Start,
            })
            .await;
        match result {
            Ok(url) => match reqwest::Url::parse(url.expose_raw()) {
                Ok(url) => LinkOutcome::Ready(
                    ResolvedLink::new(url).with_catalog_permit(connections.acquire().await),
                ),
                Err(_) => refusal_outcome(refusal::URL_INVALID),
            },
            Err(error)
                if matches!(
                    error.reason(),
                    refusal::FETCH_TIMEOUT | refusal::TRUNCATED | refusal::DESTINATION_UNRESOLVED
                ) || (error.reason() == refusal::FETCH_FAILED
                    && matches!(error.status(), None | Some(429 | 503))) =>
            {
                retry_link()
            }
            Err(error) => refusal_outcome(error.reason()),
        }
    }

    async fn finish(
        &self,
        key: &str,
        reason: Option<&'static str>,
    ) -> scryer_application::AppResult<()> {
        if let Some(id) = parse_offer_download_link_key(key) {
            self.repository
                .finish_offer_download(id, reason, chrono::Utc::now())
                .await?;
        }
        Ok(())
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
        wait: std::time::Duration::from_secs(5),
        message: "the catalog source is temporarily unavailable".into(),
    }
}

fn unavailable() -> LinkOutcome {
    LinkOutcome::Refused {
        reason: http_release_refusal::LINK_UNAVAILABLE,
        message: "the catalog transfer request is unavailable".into(),
    }
}
