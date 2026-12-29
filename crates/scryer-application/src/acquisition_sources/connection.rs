use std::time::Duration;

use chrono::{DateTime, Utc};
use scryer_domain::{IndexerCapsSnapshot, IndexerConfig, User};
use serde::{Deserialize, Serialize};
use tokio::time::Instant;

use super::refusal;
use crate::error_reasons::indexer_connection::{
    ACQUISITION_INDEXER_CAPS_CREDENTIAL_REJECTED, ACQUISITION_PROWLARR_AUTH_FAILED,
};
use crate::{AppResult, AppUseCase, IndexerAccountingContext};

const PROBE_TIMEOUT: Duration = Duration::from_secs(10);
const TEST_TIMEOUT: Duration = Duration::from_secs(15);

fn config_blocks_connection_test(config: &IndexerConfig, now: DateTime<Utc>) -> bool {
    config.disabled_until.is_some_and(|until| until > now)
        && !matches!(
            config.last_error_code.as_deref(),
            Some(ACQUISITION_INDEXER_CAPS_CREDENTIAL_REJECTED | ACQUISITION_PROWLARR_AUTH_FAILED)
        )
}

#[derive(Clone, Copy)]
pub enum SourceTestProjection {
    Omit,
    Summary,
    Capabilities,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SourceTestStatus {
    Reachable,
    CredentialRejected,
    Unreachable,
    InvalidResponse,
    RateLimited,
}

impl SourceTestStatus {
    pub fn code(self) -> &'static str {
        match self {
            Self::Reachable => "REACHABLE",
            Self::CredentialRejected => "CREDENTIAL_REJECTED",
            Self::Unreachable => "UNREACHABLE",
            Self::InvalidResponse => "INVALID_RESPONSE",
            Self::RateLimited => "RATE_LIMITED",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SourceSearchType {
    General,
    Tv,
    Movie,
    Music,
    Audio,
    Book,
}

#[derive(Debug)]
pub struct SourceTestResult {
    pub status: SourceTestStatus,
    pub duration_ms: i32,
    pub tested_at: DateTime<Utc>,
    pub capabilities: SourceTestCapabilities,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct SourceTestCapabilities {
    pub category_ids: Option<Vec<i32>>,
    pub search_types: Option<Vec<SourceSearchType>>,
}

impl SourceTestResult {
    fn from_caps(
        outcome: Result<IndexerCapsSnapshot, SourceTestStatus>,
        duration_ms: i32,
        tested_at: DateTime<Utc>,
    ) -> Self {
        let mut result = Self {
            status: SourceTestStatus::Reachable,
            duration_ms,
            tested_at,
            capabilities: SourceTestCapabilities::default(),
        };
        match outcome {
            Ok(caps) => {
                // Numeric protocol IDs and known search modes are safe to project.
                // Provider-supplied labels, parameters and other text stay private.
                if caps.categories.provider_category_metadata {
                    let mut ids: Vec<i32> = caps
                        .categories
                        .categories
                        .iter()
                        .filter_map(|category| category.value.parse().ok())
                        .filter(|&id| id > 0)
                        .collect();
                    ids.sort_unstable();
                    ids.dedup();
                    result.capabilities.category_ids = Some(ids);
                }
                if caps.searching_present {
                    result.capabilities.search_types = Some(
                        [
                            (SourceSearchType::General, caps.search),
                            (SourceSearchType::Tv, caps.tv_search),
                            (SourceSearchType::Movie, caps.movie_search),
                            (SourceSearchType::Music, caps.music_search),
                            (SourceSearchType::Audio, caps.audio_search),
                            (SourceSearchType::Book, caps.book_search),
                        ]
                        .into_iter()
                        .filter_map(|(kind, node)| {
                            node.is_some_and(|mode| mode.available).then_some(kind)
                        })
                        .collect(),
                    );
                }
            }
            Err(status) => result.status = status,
        }
        result
    }
}

impl AppUseCase {
    pub async fn test_acquisition_source(
        &self,
        actor: &User,
        id: &str,
    ) -> AppResult<SourceTestResult> {
        let started = Instant::now();
        tokio::time::timeout_at(started + TEST_TIMEOUT, async {
            let store = self.source_repository_for_write(actor).await?;
            let Some(_guard) = self
                .runtime
                .jobs
                .interactive_operation_guards
                .try_acquire(&format!("acquisition-source-test:{id}"))
                .await
            else {
                return Err(refusal::test_in_progress());
            };
            let target = store.test_target(id).await?;
            let configs = &self.services.integrations.indexer_configs;
            let config = configs
                .get_by_id(&target.native_ref)
                .await?
                .filter(|config| config.provider_type == target.kind.provider())
                .ok_or_else(refusal::missing_indexer)?;
            // Use the same parent snapshot for the request and the compare at save time.
            let parent = match config.managed_parent_config_id.as_deref() {
                Some(id) => configs.get_by_id(id).await?,
                None => None,
            };
            // Persisted system backoffs carry an expiry and escalation level, with no reason.
            let now = self.runtime.environment.now();
            let outcome = if config_blocks_connection_test(&config, now)
                || parent
                    .as_ref()
                    .is_some_and(|parent| config_blocks_connection_test(parent, now))
                || configs
                    .has_active_system_backoff(
                        &config.id,
                        config.managed_parent_config_id.as_deref(),
                        now,
                    )
                    .await?
            {
                Err(SourceTestStatus::RateLimited)
            } else {
                tokio::time::timeout_at(
                    started + PROBE_TIMEOUT,
                    self.probe_source_caps(&config, parent.as_ref()),
                )
                .await
                .unwrap_or(Err(SourceTestStatus::Unreachable))
            };
            let result = SourceTestResult::from_caps(
                outcome,
                i32::try_from(started.elapsed().as_millis()).unwrap_or(i32::MAX),
                self.runtime.environment.now(),
            );
            store
                .record_test(id, &config, parent.as_ref(), &result)
                .await?;
            Ok(result)
        })
        .await
        .map_err(|_| refusal::test_deadline())?
    }

    async fn probe_source_caps(
        &self,
        config: &IndexerConfig,
        parent: Option<&IndexerConfig>,
    ) -> Result<IndexerCapsSnapshot, SourceTestStatus> {
        let proxy = self
            .assigned_indexer_proxy(config)
            .await
            .map_err(|_| SourceTestStatus::Unreachable)?;
        let refresher = self
            .services
            .integrations
            .indexer_caps_refresher
            .available()
            .ok_or(SourceTestStatus::Unreachable)?;
        refresher
            .test_saved_connection(
                config,
                parent,
                proxy.as_ref(),
                IndexerAccountingContext::for_config(config).as_ref(),
            )
            .await
    }
}
