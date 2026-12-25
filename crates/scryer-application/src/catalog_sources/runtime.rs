//! The catalog source runtime an assembly installs: the source service, the
//! sync service, the comparison service and the job over one store, and the
//! use cases the host and the job runner call.

use std::sync::Arc;

use super::compare_phase::{CatalogComparisonPhase, ComparisonPhasePorts};
use super::comparison_ports::{
    CatalogComparisonReadRepository, CatalogComparisonRepository, CatalogDecisionRepository,
    ComparisonCursor, ComparisonFields, ComparisonPage,
};
use super::comparison_service::{CatalogComparisonService, ComparisonServicePorts};
use super::events::DomainCatalogSourceEvents;
use super::fetch::CatalogListFetcher;
use super::job::{CatalogSourceJob, CatalogSourceJobReport};
use super::local_facts::LocalFactsCollector;
use super::offer_downloads::CatalogOfferDownloadRepository;
use super::ports::{
    CatalogSnapshotPruneRepository, CatalogSnapshotSyncRepository, CatalogSourceReadRepository,
    CatalogSourceRepository, RecoveryReport,
};
use super::runtime_ports::{CatalogClock, CatalogSourceEvents, SourceUrlCipher};
use super::source_service::CatalogSourceService;
use super::sync_service::{CatalogSourceSyncService, SyncLimits, SyncPorts};
use crate::AppResult;

/// The services of the area, sharing one store.
pub struct CatalogSourcesRuntime {
    /// Sources: create, edit, read, archive.
    pub sources: CatalogSourceService,
    /// Syncs.
    pub sync: Arc<CatalogSourceSyncService>,
    /// The scheduled job.
    pub job: CatalogSourceJob,
    /// Recompute, decisions, and the review, verdict and plan reads.
    pub comparison: CatalogComparisonService,
    /// Durable reservations of catalog offer transfers.
    pub offer_downloads: Option<Arc<dyn CatalogOfferDownloadRepository>>,
    pub(crate) offer_submission_lock: tokio::sync::Mutex<()>,
    /// The domain event sink the services publish to, when the assembly
    /// installed one; the services builder binds it.
    domain_events: Option<Arc<DomainCatalogSourceEvents>>,
}

impl std::fmt::Debug for CatalogSourcesRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CatalogSourcesRuntime")
            .field("sync", &self.sync)
            .field("job", &self.job)
            .finish_non_exhaustive()
    }
}

impl CatalogSourcesRuntime {
    /// The runtime over a store that serves every port of the area, and the
    /// collector of the local catalog facts.
    pub fn new<S>(
        store: Arc<S>,
        cipher: Arc<dyn SourceUrlCipher>,
        fetcher: Arc<dyn CatalogListFetcher>,
        events: Arc<dyn CatalogSourceEvents>,
        clock: Arc<dyn CatalogClock>,
        collector: Arc<dyn LocalFactsCollector>,
    ) -> Self
    where
        S: CatalogSourceRepository
            + CatalogSnapshotSyncRepository
            + CatalogSnapshotPruneRepository
            + CatalogSourceReadRepository
            + CatalogComparisonRepository
            + CatalogDecisionRepository
            + CatalogComparisonReadRepository
            + 'static,
    {
        Self::with_sync_limits(
            store,
            cipher,
            fetcher,
            events,
            clock,
            collector,
            SyncLimits::default(),
        )
    }

    /// [`Self::new`] with the sync bounded by `limits`.
    pub fn with_sync_limits<S>(
        store: Arc<S>,
        cipher: Arc<dyn SourceUrlCipher>,
        fetcher: Arc<dyn CatalogListFetcher>,
        events: Arc<dyn CatalogSourceEvents>,
        clock: Arc<dyn CatalogClock>,
        collector: Arc<dyn LocalFactsCollector>,
        limits: SyncLimits,
    ) -> Self
    where
        S: CatalogSourceRepository
            + CatalogSnapshotSyncRepository
            + CatalogSnapshotPruneRepository
            + CatalogSourceReadRepository
            + CatalogComparisonRepository
            + CatalogDecisionRepository
            + CatalogComparisonReadRepository
            + 'static,
    {
        let sources_port: Arc<dyn CatalogSourceRepository> = store.clone();
        let sync = Arc::new(
            CatalogSourceSyncService::new(SyncPorts {
                sources: sources_port.clone(),
                snapshots: store.clone(),
                reads: store.clone(),
                cipher: cipher.clone(),
                fetcher,
                events: events.clone(),
                clock: clock.clone(),
            })
            .with_limits(limits),
        );
        let comparisons: Arc<dyn CatalogComparisonRepository> = store.clone();
        let comparison = CatalogComparisonService::new(ComparisonServicePorts {
            comparisons: comparisons.clone(),
            decisions: store.clone(),
            reads: store.clone(),
            events: events.clone(),
            clock: clock.clone(),
        });
        let phase = CatalogComparisonPhase::new(ComparisonPhasePorts {
            comparisons,
            collector,
            events: events.clone(),
            clock: clock.clone(),
        });
        let reads: Arc<dyn CatalogSourceReadRepository> = store.clone();
        let job = CatalogSourceJob::new(sync.clone(), sources_port.clone(), store, clock.clone())
            .with_comparison(phase);
        Self {
            sources: CatalogSourceService::new(sources_port, reads, cipher, events, clock),
            sync,
            job,
            comparison,
            offer_downloads: None,
            offer_submission_lock: tokio::sync::Mutex::new(()),
            domain_events: None,
        }
    }

    /// Installs the database port for explicit offer acquisition.
    pub fn with_offer_downloads(
        mut self,
        repository: Arc<dyn CatalogOfferDownloadRepository>,
    ) -> Self {
        self.offer_downloads = Some(repository);
        self
    }

    /// The same runtime with `sink` recorded as the domain event sink its
    /// services were built over, for the services builder to bind.
    pub fn with_domain_events(mut self, sink: Arc<DomainCatalogSourceEvents>) -> Self {
        self.domain_events = Some(sink);
        self
    }

    /// Binds the domain event sink, if any, to the event log and the live
    /// feed's wake signal.
    pub(crate) fn bind_domain_events(
        &self,
        log: Arc<dyn crate::DomainEventRepository>,
        wake: tokio::sync::broadcast::Sender<i64>,
    ) {
        if let Some(sink) = &self.domain_events {
            sink.bind(log, wake);
        }
    }
}

impl crate::AppUseCase {
    /// The catalog source runtime, when the assembly installed one.
    pub fn catalog_sources(&self) -> Option<&Arc<CatalogSourcesRuntime>> {
        self.services.catalog_sources.as_ref()
    }

    /// The catalog source runtime for a request about one source. Without a
    /// runtime there is no source: `CATALOG_SOURCE_NOT_FOUND`.
    pub fn catalog_source_runtime(&self) -> AppResult<&Arc<CatalogSourcesRuntime>> {
        self.catalog_sources().ok_or_else(|| {
            crate::AppError::not_found_reason(
                super::refusal::NOT_FOUND,
                super::refusal::describe(super::refusal::NOT_FOUND),
            )
        })
    }

    /// Release URLs after changing the authorization or location of a source.
    pub fn invalidate_catalog_offer_urls(&self, source_id: &str) {
        self.services
            .integrations
            .download_client
            .invalidate_catalog_offer_urls(source_id);
    }

    pub(crate) fn forget_catalog_offer_urls(&self, keys: Vec<(String, super::OfferKey)>) {
        if !keys.is_empty() {
            self.services
                .integrations
                .download_client
                .forget_catalog_offer_urls(keys);
        }
    }

    /// The end of a hydration pass: asks for one comparison of each source
    /// with an offer `changes` can move. Without a runtime or a change,
    /// nothing is read. The titles are already hydrated, so a failure is
    /// logged and the offers wait for the next snapshot or change.
    pub(crate) async fn recompute_catalog_sources_after_hydration(
        &self,
        changes: &super::CatalogNumberingChanges,
    ) {
        let Some(runtime) = self.catalog_sources() else {
            return;
        };
        match runtime.comparison.recompute_affected(changes).await {
            Ok(sources) if sources.is_empty() => {}
            Ok(sources) => tracing::info!(
                sources = sources.len(),
                titles = changes.titles().len(),
                "catalog comparison requested after numbering changes"
            ),
            Err(error) => tracing::warn!(
                %error,
                titles = changes.titles().len(),
                "could not request the catalog comparison after numbering changes"
            ),
        }
    }

    /// The startup recovery of the area. Without a runtime there is nothing
    /// to recover.
    pub async fn recover_catalog_sources(&self) -> AppResult<RecoveryReport> {
        match self.catalog_sources() {
            Some(runtime) => runtime.sync.recover().await,
            None => Ok(RecoveryReport::default()),
        }
    }

    /// Closes reservations orphaned by a restart or by a failed terminal write.
    pub async fn recover_catalog_offer_downloads(&self) -> AppResult<()> {
        if let Some(runtime) = self.catalog_sources()
            && let Some(repository) = &runtime.offer_downloads
        {
            let _submission = runtime.offer_submission_lock.lock().await;
            if let Some(jobs) = self
                .services
                .integrations
                .download_client
                .catalog_offer_jobs(None, false)
                .await?
            {
                repository
                    .reconcile_offer_downloads(&jobs, chrono::Utc::now(), &|keys| {
                        self.forget_catalog_offer_urls(keys)
                    })
                    .await?;
            }
        }
        Ok(())
    }

    /// The dry-run acquisition plan of a source, with the instance's disabled
    /// facets read once for the request, after its id, cursor and page size
    /// are checked. Without a runtime, there is no source:
    /// `CATALOG_SOURCE_NOT_FOUND`.
    pub async fn catalog_acquisition_plan(
        &self,
        source_id: &str,
        after: Option<ComparisonCursor>,
        limit: Option<i64>,
        fields: ComparisonFields,
    ) -> AppResult<ComparisonPage> {
        let runtime = self.catalog_source_runtime()?;
        runtime
            .comparison
            .check_page(source_id, after.as_ref(), limit)?;
        let disabled = self.disabled_facets().await?;
        runtime
            .comparison
            .acquisition_plan(source_id, after, limit, fields, &disabled)
            .await
    }

    /// Whether a tick of the catalog source job has work. A failed read says
    /// yes, so the run records the failure.
    pub(crate) async fn catalog_source_sync_tick_has_work(&self) -> bool {
        match self.catalog_sources() {
            Some(runtime) => runtime.job.has_work().await.unwrap_or(true),
            None => false,
        }
    }

    /// Whether a comparison follow-up round has healthy work left.
    pub(crate) async fn catalog_source_sync_follow_up_has_work(&self) -> bool {
        match self.catalog_sources() {
            Some(runtime) => runtime.job.has_follow_up_work().await.unwrap_or(false),
            None => false,
        }
    }

    /// One tick of the catalog source job, stopping cleanly once `stop` is
    /// cancelled.
    pub(crate) async fn run_catalog_source_sync_job_until(
        &self,
        stop: Option<&tokio_util::sync::CancellationToken>,
        follow_up: bool,
    ) -> AppResult<CatalogSourceJobReport> {
        match self.catalog_sources() {
            Some(runtime) if follow_up => runtime.job.tick_follow_up_until(stop).await,
            Some(runtime) => runtime.job.tick_until(stop).await,
            None => Ok(CatalogSourceJobReport::default()),
        }
    }
}
