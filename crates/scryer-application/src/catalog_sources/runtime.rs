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
use super::job::{CatalogSourceJob, CatalogSourceJobReport, CatalogSourcePass};
use super::local_facts::LocalFactsCollector;
use super::numbering_passes::{CatalogNumberingPasses, NumberingPass};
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
    /// Short-lived, single-use account addresses shared by HTTP and GraphQL.
    pub files: Arc<super::file_analysis::FileAnalyses>,
    /// Syncs.
    pub sync: Arc<CatalogSourceSyncService>,
    /// The scheduled job.
    pub job: CatalogSourceJob,
    /// Recompute, decisions, and the review, verdict and plan reads.
    pub comparison: CatalogComparisonService,
    /// Numbering changes of the catalog waiting for a recompute.
    pub(crate) numbering: Arc<CatalogNumberingPasses>,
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
        let numbering = Arc::new(CatalogNumberingPasses::new(comparisons.clone()));
        let phase = CatalogComparisonPhase::new(ComparisonPhasePorts {
            comparisons,
            collector,
            events: events.clone(),
            clock: clock.clone(),
        });
        let reads: Arc<dyn CatalogSourceReadRepository> = store.clone();
        let job = CatalogSourceJob::new(sync.clone(), sources_port.clone(), store, clock.clone())
            .with_comparison(phase)
            .with_numbering(numbering.clone());
        Self {
            files: Arc::new(super::file_analysis::FileAnalyses::new(clock.clone())),
            sources: CatalogSourceService::new(sources_port, reads, cipher, events, clock),
            sync,
            job,
            comparison,
            numbering,
            offer_downloads: None,
            offer_submission_lock: tokio::sync::Mutex::new(()),
            domain_events: None,
        }
    }

    /// Installs local playlist staging and recovery.
    pub fn with_file_store(mut self, store: Arc<dyn super::stored_files::FileStore>) -> Self {
        self.files = Arc::new(super::file_analysis::FileAnalyses::configured(
            self.sources.clock.clone(),
            store,
            self.sources.cipher.clone(),
        ));
        self.sources.files = Some(Arc::downgrade(&self.files));
        self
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

    /// Wake transfers after a settings change, with the changed account if applicable.
    pub async fn refresh_catalog_offer_accounts(&self, source_id: &str, account_id: Option<&str>) {
        self.services
            .integrations
            .download_client
            .refresh_catalog_offer_accounts(source_id, account_id)
            .await;
    }

    /// Current usage and provider cooldowns for accounts of the requested sources.
    pub fn catalog_account_transfer_status(
        &self,
        source_ids: &[String],
    ) -> std::collections::HashMap<String, super::offer_downloads::CatalogAccountTransferStatus>
    {
        self.services
            .integrations
            .download_client
            .catalog_account_transfer_status(source_ids)
    }

    pub(crate) fn forget_catalog_offer_urls(&self, keys: Vec<(String, super::OfferKey)>) {
        if !keys.is_empty() {
            self.services
                .integrations
                .download_client
                .forget_catalog_offer_urls(keys);
        }
    }

    /// Runs `work`, which may write many titles, as one numbering pass: its
    /// episode and bridge changes ask each affected catalog source for one
    /// comparison, once `work` and every pass around it have ended. Without a
    /// runtime it only runs `work`.
    pub(crate) async fn in_catalog_numbering_pass<T>(&self, work: impl Future<Output = T>) -> T {
        let pass = self.begin_catalog_numbering_pass();
        let done = work.await;
        self.finish_catalog_numbering_pass(pass).await;
        done
    }

    /// Opens a numbering pass for work that is not one future.
    pub(crate) fn begin_catalog_numbering_pass(&self) -> Option<NumberingPass> {
        self.catalog_sources()
            .map(|runtime| runtime.numbering.begin())
    }

    /// Closes a pass of [`Self::begin_catalog_numbering_pass`]. The titles are
    /// already written, so a failure is logged; the changes stay recorded and
    /// the job's next tick settles them.
    pub(crate) async fn finish_catalog_numbering_pass(&self, pass: Option<NumberingPass>) {
        let Some(pass) = pass else {
            return;
        };
        match pass.finish().await {
            Ok(sources) if sources.is_empty() => {}
            Ok(sources) => tracing::info!(
                sources = sources.len(),
                "catalog comparison requested after numbering changes"
            ),
            Err(error) => tracing::warn!(
                %error,
                "could not settle numbering changes; the catalog source job will"
            ),
        }
    }

    /// The startup recovery of the area. Without a runtime there is nothing
    /// to recover.
    pub async fn recover_catalog_sources(&self) -> AppResult<RecoveryReport> {
        match self.catalog_sources() {
            Some(runtime) => {
                runtime.files.start_cleanup();
                runtime.sync.recover().await
            }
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
    pub(crate) async fn prepare_catalog_source_tick(&self) -> Option<CatalogSourcePass> {
        self.catalog_sources()?
            .job
            .prepare_tick()
            .await
            .unwrap_or(Some(CatalogSourcePass::Full))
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
        pass: CatalogSourcePass,
    ) -> AppResult<CatalogSourceJobReport> {
        let Some(runtime) = self.catalog_sources() else {
            return Ok(CatalogSourceJobReport::default());
        };
        match pass {
            CatalogSourcePass::FollowUp => runtime.job.tick_follow_up_until(stop).await,
            CatalogSourcePass::Prepared(batch) => {
                runtime.job.tick_with_checks(stop, Some(batch)).await
            }
            CatalogSourcePass::Full => runtime.job.tick_until(stop).await,
        }
    }
}
