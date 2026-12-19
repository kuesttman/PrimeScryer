//! The catalog source runtime an assembly installs: the source service, the
//! sync service and the job over one store, and the use cases the host and
//! the job runner call.

use std::sync::Arc;

use super::fetch::CatalogListFetcher;
use super::job::{CatalogSourceJob, CatalogSourceJobReport};
use super::ports::{
    CatalogSnapshotPruneRepository, CatalogSnapshotSyncRepository, CatalogSourceReadRepository,
    CatalogSourceRepository, RecoveryReport,
};
use super::runtime_ports::{CatalogClock, CatalogSourceEvents, SourceUrlCipher};
use super::source_service::CatalogSourceService;
use super::sync_service::{CatalogSourceSyncService, SyncPorts};
use crate::AppResult;

/// The services of the area, sharing one store.
pub struct CatalogSourcesRuntime {
    /// Sources: create, edit, read, archive.
    pub sources: CatalogSourceService,
    /// Syncs.
    pub sync: Arc<CatalogSourceSyncService>,
    /// The scheduled job.
    pub job: CatalogSourceJob,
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
    /// The runtime over a store that serves every port of the area.
    pub fn new<S>(
        store: Arc<S>,
        cipher: Arc<dyn SourceUrlCipher>,
        fetcher: Arc<dyn CatalogListFetcher>,
        events: Arc<dyn CatalogSourceEvents>,
        clock: Arc<dyn CatalogClock>,
    ) -> Self
    where
        S: CatalogSourceRepository
            + CatalogSnapshotSyncRepository
            + CatalogSnapshotPruneRepository
            + CatalogSourceReadRepository
            + 'static,
    {
        let sources_port: Arc<dyn CatalogSourceRepository> = store.clone();
        let sync = Arc::new(CatalogSourceSyncService::new(SyncPorts {
            sources: sources_port.clone(),
            snapshots: store.clone(),
            reads: store.clone(),
            cipher: cipher.clone(),
            fetcher,
            events: events.clone(),
            clock: clock.clone(),
        }));
        let job = CatalogSourceJob::new(sync.clone(), sources_port.clone(), store, clock.clone());
        Self {
            sources: CatalogSourceService::new(sources_port, cipher, events, clock),
            sync,
            job,
        }
    }
}

impl crate::AppUseCase {
    /// The catalog source runtime, when the assembly installed one.
    pub fn catalog_sources(&self) -> Option<&Arc<CatalogSourcesRuntime>> {
        self.services.catalog_sources.as_ref()
    }

    /// The startup recovery of the area. Without a runtime there is nothing
    /// to recover.
    pub async fn recover_catalog_sources(&self) -> AppResult<RecoveryReport> {
        match self.catalog_sources() {
            Some(runtime) => runtime.sync.recover().await,
            None => Ok(RecoveryReport::default()),
        }
    }

    /// Whether a tick of the catalog source job has work. A failed read says
    /// yes, so the run records the failure.
    pub(crate) async fn catalog_source_sync_tick_has_work(&self) -> bool {
        match self.catalog_sources() {
            Some(runtime) => runtime.job.has_work().await.unwrap_or(true),
            None => false,
        }
    }

    /// One tick of the catalog source job.
    pub(crate) async fn run_catalog_source_sync_job(&self) -> AppResult<CatalogSourceJobReport> {
        match self.catalog_sources() {
            Some(runtime) => runtime.job.tick().await,
            None => Ok(CatalogSourceJobReport::default()),
        }
    }
}
