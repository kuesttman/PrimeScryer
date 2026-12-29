use std::collections::HashSet;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use scryer_domain::{AppPermission, IndexerConfig, NewIndexerConfig, User};

use crate::{AppError, AppResult, AppUseCase};

mod connection;
pub mod refusal;

pub use connection::{
    SourceSearchType, SourceTestCapabilities, SourceTestProjection, SourceTestResult,
    SourceTestStatus,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceKind {
    Torznab,
    Newznab,
}

impl SourceKind {
    pub fn provider(self) -> &'static str {
        match self {
            Self::Torznab => "torznab",
            Self::Newznab => "newznab",
        }
    }

    pub fn from_provider(value: &str) -> AppResult<Self> {
        match value {
            "torznab" => Ok(Self::Torznab),
            "newznab" => Ok(Self::Newznab),
            _ => Err(refusal::unsupported_indexer()),
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct SourceLimits {
    pub request_limit: Option<i32>,
    pub window_seconds: Option<i32>,
    pub max_in_flight: Option<i32>,
}

impl SourceLimits {
    fn validate(self) -> AppResult<Self> {
        if self.request_limit.is_some() != self.window_seconds.is_some()
            || [self.request_limit, self.window_seconds, self.max_in_flight]
                .into_iter()
                .flatten()
                .any(|value| value <= 0)
        {
            return Err(AppError::validation_refused(
                refusal::INVALID_LIMITS,
                "Use positive limits and set the request limit and window together.",
            ));
        }
        Ok(self)
    }
}

pub struct AcquisitionSource {
    pub id: String,
    pub kind: SourceKind,
    pub native_ref: String,
    pub name: Option<String>,
    pub enabled: bool,
    pub position: i64,
    pub limits: SourceLimits,
    pub native_rate_limit_seconds: Option<i64>,
    pub native_rate_limit_burst: Option<i64>,
    pub native_max_queries_per_minute: Option<i64>,
    pub native_max_requests_per_month: Option<i64>,
    pub native_max_grabs_per_month: Option<i64>,
    pub download_client_id: Option<String>,
    pub revision: i64,
    pub tested_at: Option<DateTime<Utc>>,
    pub test_reason: Option<String>,
    pub last_test: Option<SourceTestResult>,
    pub reason: Option<&'static str>,
}

pub struct SourceTestTarget {
    pub native_ref: String,
    pub kind: SourceKind,
}

pub struct SourcePage {
    pub nodes: Vec<AcquisitionSource>,
    pub has_more: bool,
}

#[derive(Clone)]
pub struct SourceRevision {
    pub id: String,
    pub revision: i64,
}

pub enum SourceAttachment {
    New(Box<IndexerConfig>),
    Existing(String),
}

pub struct PreparedIndexerEdit {
    pub indexer: IndexerConfig,
    pub connection_changed: bool,
}

pub enum SourceChange {
    Edit {
        limits: Option<SourceLimits>,
        indexer: Option<Box<PreparedIndexerEdit>>,
    },
    SetEnabled(bool),
}

#[async_trait]
pub trait AcquisitionSourceRepository: Send + Sync {
    async fn page(
        &self,
        limit: i64,
        offset: i64,
        tests: SourceTestProjection,
    ) -> AppResult<Vec<AcquisitionSource>>;
    async fn source(&self, id: &str) -> AppResult<AcquisitionSource>;
    async fn test_target(&self, id: &str) -> AppResult<SourceTestTarget>;
    async fn attach(
        &self,
        attachment: SourceAttachment,
        limits: SourceLimits,
    ) -> AppResult<AcquisitionSource>;
    async fn change(&self, id: &str, change: SourceChange) -> AppResult<AcquisitionSource>;
    async fn reorder(&self, order: &[SourceRevision]) -> AppResult<()>;
    async fn unlink(&self, id: &str) -> AppResult<()>;
    async fn record_test(
        &self,
        id: &str,
        config: &IndexerConfig,
        tested_parent: Option<&IndexerConfig>,
        result: &SourceTestResult,
    ) -> AppResult<()>;
}

/// Typed connection input. The native indexer remains the sole owner of credentials.
pub struct IndexerSourceConfig {
    pub name: String,
    pub base_url: String,
    pub api_key: Option<String>,
    pub download_client_id: Option<String>,
}

#[derive(Default)]
pub struct IndexerSourceEdit {
    pub name: Option<String>,
    pub base_url: Option<String>,
    pub api_key: Option<String>,
}

pub(crate) fn endpoint(value: &str) -> AppResult<&str> {
    let value = value.trim();
    let url = url::Url::parse(value).map_err(|_| refusal::invalid_configuration())?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(refusal::invalid_configuration());
    }
    Ok(value)
}

pub(crate) fn redact_configuration_error(error: AppError) -> AppError {
    match error {
        unavailable @ AppError::ValidationRefused {
            reason: crate::error_reasons::integration::INDEXER_PROVIDER_UNAVAILABLE,
            ..
        } => unavailable,
        AppError::Validation(_)
        | AppError::ValidationRefused { .. }
        | AppError::ValidationRefusedWithCount { .. } => refusal::invalid_configuration(),
        other => other,
    }
}

impl AppUseCase {
    fn source_repository(&self) -> AppResult<&dyn AcquisitionSourceRepository> {
        self.services
            .integrations
            .indexer_configs
            .acquisition_sources()
            .ok_or_else(|| AppError::Repository("acquisition source store is unavailable".into()))
    }

    async fn source_repository_for_write(
        &self,
        actor: &User,
    ) -> AppResult<&dyn AcquisitionSourceRepository> {
        self.require_app_permission(actor, AppPermission::ManageSystemSettings)
            .await?;
        self.source_repository()
    }

    pub async fn acquisition_sources(
        &self,
        actor: &User,
        first: i32,
        offset: i32,
        tests: SourceTestProjection,
    ) -> AppResult<SourcePage> {
        self.require_indexer_config_read_permission(actor).await?;
        let size = first.clamp(1, 100) as usize;
        let mut nodes = self
            .source_repository()?
            .page(size as i64 + 1, i64::from(offset.max(0)), tests)
            .await?;
        let has_more = nodes.len() > size;
        nodes.truncate(size);
        Ok(SourcePage { nodes, has_more })
    }

    pub async fn create_acquisition_source(
        &self,
        actor: &User,
        kind: SourceKind,
        config: IndexerSourceConfig,
        limits: SourceLimits,
    ) -> AppResult<AcquisitionSource> {
        let store = self.source_repository_for_write(actor).await?;
        self.require_app_permission(actor, AppPermission::ManageCatalogSettings)
            .await?;
        let limits = limits.validate()?;
        let base_url = endpoint(&config.base_url)?;
        let mut document = serde_json::json!({ "base_url": base_url });
        if let Some(key) = config.api_key {
            document["api_key"] = key.into();
        }
        let indexer = self
            .prepare_inert_source_indexer(
                actor,
                NewIndexerConfig {
                    name: config.name,
                    provider_type: kind.provider().into(),
                    rate_limit_seconds: None,
                    rate_limit_burst: None,
                    max_queries_per_minute: None,
                    max_requests_per_month: None,
                    max_grabs_per_month: None,
                    is_enabled: false,
                    enable_interactive_search: false,
                    enable_auto_search: false,
                    proxy_config_id: None,
                    download_client_id: config.download_client_id,
                    config_json: Some(document.to_string()),
                },
            )
            .await
            .map_err(redact_configuration_error)?;
        let source = store
            .attach(SourceAttachment::New(Box::new(indexer)), limits)
            .await?;
        // The source and its indexer are already committed and inert. Failing here
        // would invite a retry that creates a second pair; startup backfills the
        // missing routing entry.
        if let Err(error) = self
            .ensure_indexer_routing_entry_for_indexer(actor, &source.native_ref)
            .await
        {
            tracing::warn!(indexer_id = %source.native_ref, %error, "failed to write routing for a new acquisition source");
        }
        self.publish_indexers_changed();
        Ok(source)
    }

    pub async fn link_acquisition_source(
        &self,
        actor: &User,
        native_ref: String,
    ) -> AppResult<AcquisitionSource> {
        self.source_repository_for_write(actor)
            .await?
            .attach(
                SourceAttachment::Existing(native_ref),
                SourceLimits::default(),
            )
            .await
    }

    pub async fn update_acquisition_source(
        &self,
        actor: &User,
        id: &str,
        config: IndexerSourceEdit,
        limits: Option<SourceLimits>,
    ) -> AppResult<AcquisitionSource> {
        let store = self.source_repository_for_write(actor).await?;
        let limits = limits.map(SourceLimits::validate).transpose()?;
        let indexer =
            if config.name.is_some() || config.base_url.is_some() || config.api_key.is_some() {
                let source = store.source(id).await?;
                let current = self
                    .services
                    .integrations
                    .indexer_configs
                    .get_by_id(&source.native_ref)
                    .await?
                    .ok_or_else(refusal::missing_indexer)?;
                if current.provider_type != source.kind.provider() {
                    return Err(refusal::unsupported_indexer());
                }
                Some(Box::new(
                    self.prepare_acquisition_source_indexer_edit(current, config)?,
                ))
            } else {
                None
            };
        let reconnected = indexer
            .as_ref()
            .filter(|edit| edit.connection_changed)
            .map(|edit| edit.indexer.id.clone());
        let updated = store
            .change(id, SourceChange::Edit { limits, indexer })
            .await?;
        if let Some(indexer_id) = reconnected {
            // The saved backoff ended with the old connection; drop its mirror too.
            self.services
                .integrations
                .indexer_client
                .reset_indexer_backoff(&indexer_id)
                .await;
        }
        self.publish_indexers_changed();
        Ok(updated)
    }

    pub async fn set_acquisition_source_enabled(
        &self,
        actor: &User,
        id: &str,
        enabled: bool,
    ) -> AppResult<AcquisitionSource> {
        self.source_repository_for_write(actor)
            .await?
            .change(id, SourceChange::SetEnabled(enabled))
            .await
    }

    pub async fn reorder_acquisition_sources(
        &self,
        actor: &User,
        order: &[SourceRevision],
    ) -> AppResult<()> {
        let store = self.source_repository_for_write(actor).await?;
        let mut unique = HashSet::new();
        if !(2..=100).contains(&order.len()) || order.iter().any(|entry| !unique.insert(&entry.id))
        {
            return Err(AppError::validation_refused(
                refusal::INVALID_ORDER,
                "Supply 2 to 100 distinct sources.",
            ));
        }
        store.reorder(order).await
    }

    pub async fn unlink_acquisition_source(&self, actor: &User, id: &str) -> AppResult<()> {
        self.source_repository_for_write(actor)
            .await?
            .unlink(id)
            .await
    }
}
