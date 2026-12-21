use crate::{
    AppResult, AppUseCase, RefusalFact, SETTINGS_SCOPE_SYSTEM, SETTINGS_SOURCE_TYPED_GRAPHQL,
    error_reasons::settings::{
        MAINTENANCE_FAILED_RETENTION_BELOW_COMPLETED, MAINTENANCE_IMAGE_STALE_BELOW_FRESH,
        MAINTENANCE_SETTING_OUT_OF_RANGE,
    },
    indexer_runtime_settings::AcquisitionIntegerSetting,
};
use scryer_domain::{AppPermission, ConfigurationChangeAction, User};

pub const PROWLARR_SYNC_INTERVAL_MINUTES: AcquisitionIntegerSetting = AcquisitionIntegerSetting {
    key: "maintenance.prowlarr_sync_interval_minutes",
    default: 5,
    minimum: 2,
    maximum: 60,
    reason: MAINTENANCE_SETTING_OUT_OF_RANGE,
};
pub const LIST_SYNC_INTERVAL_MINUTES: AcquisitionIntegerSetting = AcquisitionIntegerSetting {
    key: "maintenance.list_sync_interval_minutes",
    default: 15,
    minimum: 5,
    maximum: 60,
    reason: MAINTENANCE_SETTING_OUT_OF_RANGE,
};
pub const CATALOG_SOURCE_SYNC_INTERVAL_MINUTES: AcquisitionIntegerSetting =
    AcquisitionIntegerSetting {
        key: "maintenance.catalog_source_sync_interval_minutes",
        default: 15,
        minimum: 5,
        maximum: 60,
        reason: MAINTENANCE_SETTING_OUT_OF_RANGE,
    };
pub const WORKFLOW_COMPLETED_RETENTION_DAYS: AcquisitionIntegerSetting =
    AcquisitionIntegerSetting {
        key: "maintenance.workflow_completed_retention_days",
        default: 7,
        minimum: 7,
        maximum: 60,
        reason: MAINTENANCE_SETTING_OUT_OF_RANGE,
    };
pub const WORKFLOW_WARNING_FAILED_RETENTION_DAYS: AcquisitionIntegerSetting =
    AcquisitionIntegerSetting {
        key: "maintenance.workflow_warning_failed_retention_days",
        default: 30,
        minimum: 30,
        maximum: 180,
        reason: MAINTENANCE_SETTING_OUT_OF_RANGE,
    };
pub const OPERATIONAL_DOMAIN_EVENT_RETENTION_DAYS: AcquisitionIntegerSetting =
    AcquisitionIntegerSetting {
        key: "maintenance.operational_domain_event_retention_days",
        default: 3,
        minimum: 3,
        maximum: 30,
        reason: MAINTENANCE_SETTING_OUT_OF_RANGE,
    };
pub const ACQUISITION_TELEMETRY_RETENTION_DAYS: AcquisitionIntegerSetting =
    AcquisitionIntegerSetting {
        key: "maintenance.acquisition_telemetry_retention_days",
        default: 1,
        minimum: 1,
        maximum: 14,
        reason: MAINTENANCE_SETTING_OUT_OF_RANGE,
    };
pub const DOWNLOAD_ENRICHMENT_POSITIVE_TTL_SECONDS: AcquisitionIntegerSetting =
    AcquisitionIntegerSetting {
        key: "maintenance.download_enrichment_positive_ttl_seconds",
        default: 600,
        minimum: 300,
        maximum: 1800,
        reason: MAINTENANCE_SETTING_OUT_OF_RANGE,
    };
pub const DOWNLOAD_ENRICHMENT_NEGATIVE_TTL_SECONDS: AcquisitionIntegerSetting =
    AcquisitionIntegerSetting {
        key: "maintenance.download_enrichment_negative_ttl_seconds",
        default: 60,
        minimum: 15,
        maximum: 120,
        reason: MAINTENANCE_SETTING_OUT_OF_RANGE,
    };
pub const HOUSEKEEPING_DELETE_BATCH: AcquisitionIntegerSetting = AcquisitionIntegerSetting {
    key: "maintenance.housekeeping_delete_batch",
    default: 5000,
    minimum: 500,
    maximum: 5000,
    reason: MAINTENANCE_SETTING_OUT_OF_RANGE,
};
pub const IMAGE_PROXY_FRESH_DAYS: AcquisitionIntegerSetting = AcquisitionIntegerSetting {
    key: "maintenance.image_proxy_fresh_days",
    default: 7,
    minimum: 1,
    maximum: 14,
    reason: MAINTENANCE_SETTING_OUT_OF_RANGE,
};
pub const IMAGE_PROXY_STALE_DAYS: AcquisitionIntegerSetting = AcquisitionIntegerSetting {
    key: "maintenance.image_proxy_stale_days",
    default: 30,
    minimum: 7,
    maximum: 60,
    reason: MAINTENANCE_SETTING_OUT_OF_RANGE,
};
pub const IMAGE_PROXY_HOST_RPS: AcquisitionIntegerSetting = AcquisitionIntegerSetting {
    key: "maintenance.image_proxy_host_rps",
    default: 100,
    minimum: 5,
    maximum: 100,
    reason: MAINTENANCE_SETTING_OUT_OF_RANGE,
};
pub const IMAGE_PROXY_HOST_BURST: AcquisitionIntegerSetting = AcquisitionIntegerSetting {
    key: "maintenance.image_proxy_host_burst",
    default: 100,
    minimum: 5,
    maximum: 100,
    reason: MAINTENANCE_SETTING_OUT_OF_RANGE,
};
pub const SEARCH_CANDIDATE_RETENTION_DAYS: AcquisitionIntegerSetting = AcquisitionIntegerSetting {
    key: "maintenance.search_candidate_retention_days",
    default: 1,
    minimum: 1,
    maximum: 7,
    reason: MAINTENANCE_SETTING_OUT_OF_RANGE,
};
pub const SEARCH_RUN_RETENTION_DAYS: AcquisitionIntegerSetting = AcquisitionIntegerSetting {
    key: "maintenance.search_run_retention_days",
    default: 90,
    minimum: 90,
    maximum: 180,
    reason: MAINTENANCE_SETTING_OUT_OF_RANGE,
};
pub const HOUSEKEEPING_INTERVAL_HOURS: AcquisitionIntegerSetting = AcquisitionIntegerSetting {
    key: "maintenance.housekeeping_interval_hours",
    default: 24,
    minimum: 6,
    maximum: 72,
    reason: MAINTENANCE_SETTING_OUT_OF_RANGE,
};
pub const LIFECYCLE_LEASE_RECONCILIATION_INTERVAL_HOURS: AcquisitionIntegerSetting =
    AcquisitionIntegerSetting {
        key: "maintenance.lifecycle_lease_reconciliation_interval_hours",
        default: 8,
        minimum: 1,
        maximum: 24,
        reason: MAINTENANCE_SETTING_OUT_OF_RANGE,
    };
pub const FULL_HASH_BACKFILL_PAGE_SIZE: AcquisitionIntegerSetting = AcquisitionIntegerSetting {
    key: "maintenance.full_hash_backfill_page_size",
    default: 32,
    minimum: 4,
    maximum: 64,
    reason: MAINTENANCE_SETTING_OUT_OF_RANGE,
};
pub const FULL_HASH_BACKFILL_FILES_PER_RUN: AcquisitionIntegerSetting = AcquisitionIntegerSetting {
    key: "maintenance.full_hash_backfill_files_per_run",
    default: 250,
    minimum: 50,
    maximum: 500,
    reason: MAINTENANCE_SETTING_OUT_OF_RANGE,
};
pub const FULL_HASH_BACKFILL_INTERVAL_MINUTES: AcquisitionIntegerSetting =
    AcquisitionIntegerSetting {
        key: "maintenance.full_hash_backfill_interval_minutes",
        default: 30,
        minimum: 15,
        maximum: 240,
        reason: MAINTENANCE_SETTING_OUT_OF_RANGE,
    };
pub const TITLE_HYDRATION_IDLE_POLL_SECONDS: AcquisitionIntegerSetting =
    AcquisitionIntegerSetting {
        key: "maintenance.title_hydration_idle_poll_seconds",
        default: 30,
        minimum: 15,
        maximum: 120,
        reason: MAINTENANCE_SETTING_OUT_OF_RANGE,
    };
pub const DISCOVERY_SECTION_CACHE_TTL_MINUTES: AcquisitionIntegerSetting =
    AcquisitionIntegerSetting {
        key: "maintenance.discovery_section_cache_ttl_minutes",
        default: 5,
        minimum: 2,
        maximum: 30,
        reason: MAINTENANCE_SETTING_OUT_OF_RANGE,
    };

/// In-memory policy for image cache reads and upstream fetches.
#[derive(Clone, Copy)]
pub struct ImageProxyPolicy {
    pub fresh_days: i64,
    pub stale_days: i64,
    pub requests_per_second: u32,
    pub burst: u32,
}

impl Default for ImageProxyPolicy {
    fn default() -> Self {
        Self {
            fresh_days: i64::from(IMAGE_PROXY_FRESH_DAYS.default),
            stale_days: i64::from(IMAGE_PROXY_STALE_DAYS.default),
            requests_per_second: IMAGE_PROXY_HOST_RPS.default as u32,
            burst: IMAGE_PROXY_HOST_BURST.default as u32,
        }
    }
}

impl ImageProxyPolicy {
    async fn load(repository: Option<&dyn crate::SettingsRepository>) -> AppResult<Self> {
        let fresh_days = i64::from(IMAGE_PROXY_FRESH_DAYS.load(repository).await?);
        Ok(Self {
            fresh_days,
            stale_days: i64::from(IMAGE_PROXY_STALE_DAYS.load(repository).await?).max(fresh_days),
            requests_per_second: IMAGE_PROXY_HOST_RPS.load(repository).await? as u32,
            burst: IMAGE_PROXY_HOST_BURST.load(repository).await? as u32,
        })
    }
}

#[derive(Clone, Debug)]
pub struct MaintenanceSettings {
    pub prowlarr_sync_interval_minutes: i32,
    pub list_sync_interval_minutes: i32,
    pub catalog_source_sync_interval_minutes: i32,
    pub workflow_completed_retention_days: i32,
    pub workflow_warning_failed_retention_days: i32,
    pub operational_domain_event_retention_days: i32,
    pub acquisition_telemetry_retention_days: i32,
    pub download_enrichment_positive_ttl_seconds: i32,
    pub download_enrichment_negative_ttl_seconds: i32,
    pub housekeeping_delete_batch: i32,
    pub image_proxy_fresh_days: i32,
    pub image_proxy_stale_days: i32,
    pub image_proxy_host_rps: i32,
    pub image_proxy_host_burst: i32,
    pub search_candidate_retention_days: i32,
    pub search_run_retention_days: i32,
    pub housekeeping_interval_hours: i32,
    pub lifecycle_lease_reconciliation_interval_hours: i32,
    pub full_hash_backfill_page_size: i32,
    pub full_hash_backfill_files_per_run: i32,
    pub full_hash_backfill_interval_minutes: i32,
    pub title_hydration_idle_poll_seconds: i32,
    pub discovery_section_cache_ttl_minutes: i32,
}

#[derive(Default)]
pub struct MaintenanceSettingsPatch {
    pub prowlarr_sync_interval_minutes: Option<i32>,
    pub list_sync_interval_minutes: Option<i32>,
    pub catalog_source_sync_interval_minutes: Option<i32>,
    pub workflow_completed_retention_days: Option<i32>,
    pub workflow_warning_failed_retention_days: Option<i32>,
    pub operational_domain_event_retention_days: Option<i32>,
    pub acquisition_telemetry_retention_days: Option<i32>,
    pub download_enrichment_positive_ttl_seconds: Option<i32>,
    pub download_enrichment_negative_ttl_seconds: Option<i32>,
    pub housekeeping_delete_batch: Option<i32>,
    pub image_proxy_fresh_days: Option<i32>,
    pub image_proxy_stale_days: Option<i32>,
    pub image_proxy_host_rps: Option<i32>,
    pub image_proxy_host_burst: Option<i32>,
    pub search_candidate_retention_days: Option<i32>,
    pub search_run_retention_days: Option<i32>,
    pub housekeeping_interval_hours: Option<i32>,
    pub lifecycle_lease_reconciliation_interval_hours: Option<i32>,
    pub full_hash_backfill_page_size: Option<i32>,
    pub full_hash_backfill_files_per_run: Option<i32>,
    pub full_hash_backfill_interval_minutes: Option<i32>,
    pub title_hydration_idle_poll_seconds: Option<i32>,
    pub discovery_section_cache_ttl_minutes: Option<i32>,
}

impl AppUseCase {
    pub(crate) async fn sync_image_proxy_policy(&self) -> AppResult<()> {
        let policy = ImageProxyPolicy::load(Some(self.services.config.settings.as_ref())).await?;
        self.services
            .library
            .image_proxy_cache_control
            .set_runtime_policy(policy);
        Ok(())
    }

    pub async fn get_maintenance_settings(&self, actor: &User) -> AppResult<MaintenanceSettings> {
        self.require_app_permission(actor, AppPermission::ManageSystemSettings)
            .await?;
        self.load_maintenance_settings().await
    }

    async fn load_maintenance_settings(&self) -> AppResult<MaintenanceSettings> {
        let repository = Some(self.services.config.settings.as_ref());
        Ok(MaintenanceSettings {
            prowlarr_sync_interval_minutes: PROWLARR_SYNC_INTERVAL_MINUTES.load(repository).await?,
            list_sync_interval_minutes: LIST_SYNC_INTERVAL_MINUTES.load(repository).await?,
            catalog_source_sync_interval_minutes: CATALOG_SOURCE_SYNC_INTERVAL_MINUTES
                .load(repository)
                .await?,
            workflow_completed_retention_days: WORKFLOW_COMPLETED_RETENTION_DAYS
                .load(repository)
                .await?,
            workflow_warning_failed_retention_days: WORKFLOW_WARNING_FAILED_RETENTION_DAYS
                .load(repository)
                .await?,
            operational_domain_event_retention_days: OPERATIONAL_DOMAIN_EVENT_RETENTION_DAYS
                .load(repository)
                .await?,
            acquisition_telemetry_retention_days: ACQUISITION_TELEMETRY_RETENTION_DAYS
                .load(repository)
                .await?,
            download_enrichment_positive_ttl_seconds: DOWNLOAD_ENRICHMENT_POSITIVE_TTL_SECONDS
                .load(repository)
                .await?,
            download_enrichment_negative_ttl_seconds: DOWNLOAD_ENRICHMENT_NEGATIVE_TTL_SECONDS
                .load(repository)
                .await?,
            housekeeping_delete_batch: HOUSEKEEPING_DELETE_BATCH.load(repository).await?,
            image_proxy_fresh_days: IMAGE_PROXY_FRESH_DAYS.load(repository).await?,
            image_proxy_stale_days: IMAGE_PROXY_STALE_DAYS.load(repository).await?,
            image_proxy_host_rps: IMAGE_PROXY_HOST_RPS.load(repository).await?,
            image_proxy_host_burst: IMAGE_PROXY_HOST_BURST.load(repository).await?,
            search_candidate_retention_days: SEARCH_CANDIDATE_RETENTION_DAYS
                .load(repository)
                .await?,
            search_run_retention_days: SEARCH_RUN_RETENTION_DAYS.load(repository).await?,
            housekeeping_interval_hours: HOUSEKEEPING_INTERVAL_HOURS.load(repository).await?,
            lifecycle_lease_reconciliation_interval_hours:
                LIFECYCLE_LEASE_RECONCILIATION_INTERVAL_HOURS
                    .load(repository)
                    .await?,
            full_hash_backfill_page_size: FULL_HASH_BACKFILL_PAGE_SIZE.load(repository).await?,
            full_hash_backfill_files_per_run: FULL_HASH_BACKFILL_FILES_PER_RUN
                .load(repository)
                .await?,
            full_hash_backfill_interval_minutes: FULL_HASH_BACKFILL_INTERVAL_MINUTES
                .load(repository)
                .await?,
            title_hydration_idle_poll_seconds: TITLE_HYDRATION_IDLE_POLL_SECONDS
                .load(repository)
                .await?,
            discovery_section_cache_ttl_minutes: DISCOVERY_SECTION_CACHE_TTL_MINUTES
                .load(repository)
                .await?,
        })
    }

    pub async fn update_maintenance_settings(
        &self,
        actor: &User,
        patch: MaintenanceSettingsPatch,
    ) -> AppResult<MaintenanceSettings> {
        self.require_app_permission(actor, AppPermission::ManageSystemSettings)
            .await?;
        let mut values = Vec::new();
        for (definition, value) in [
            (
                &PROWLARR_SYNC_INTERVAL_MINUTES,
                patch.prowlarr_sync_interval_minutes,
            ),
            (
                &LIST_SYNC_INTERVAL_MINUTES,
                patch.list_sync_interval_minutes,
            ),
            (
                &CATALOG_SOURCE_SYNC_INTERVAL_MINUTES,
                patch.catalog_source_sync_interval_minutes,
            ),
            (
                &WORKFLOW_COMPLETED_RETENTION_DAYS,
                patch.workflow_completed_retention_days,
            ),
            (
                &WORKFLOW_WARNING_FAILED_RETENTION_DAYS,
                patch.workflow_warning_failed_retention_days,
            ),
            (
                &OPERATIONAL_DOMAIN_EVENT_RETENTION_DAYS,
                patch.operational_domain_event_retention_days,
            ),
            (
                &ACQUISITION_TELEMETRY_RETENTION_DAYS,
                patch.acquisition_telemetry_retention_days,
            ),
            (
                &DOWNLOAD_ENRICHMENT_POSITIVE_TTL_SECONDS,
                patch.download_enrichment_positive_ttl_seconds,
            ),
            (
                &DOWNLOAD_ENRICHMENT_NEGATIVE_TTL_SECONDS,
                patch.download_enrichment_negative_ttl_seconds,
            ),
            (&HOUSEKEEPING_DELETE_BATCH, patch.housekeeping_delete_batch),
            (&IMAGE_PROXY_FRESH_DAYS, patch.image_proxy_fresh_days),
            (&IMAGE_PROXY_STALE_DAYS, patch.image_proxy_stale_days),
            (&IMAGE_PROXY_HOST_RPS, patch.image_proxy_host_rps),
            (&IMAGE_PROXY_HOST_BURST, patch.image_proxy_host_burst),
            (
                &SEARCH_CANDIDATE_RETENTION_DAYS,
                patch.search_candidate_retention_days,
            ),
            (&SEARCH_RUN_RETENTION_DAYS, patch.search_run_retention_days),
            (
                &HOUSEKEEPING_INTERVAL_HOURS,
                patch.housekeeping_interval_hours,
            ),
            (
                &LIFECYCLE_LEASE_RECONCILIATION_INTERVAL_HOURS,
                patch.lifecycle_lease_reconciliation_interval_hours,
            ),
            (
                &FULL_HASH_BACKFILL_PAGE_SIZE,
                patch.full_hash_backfill_page_size,
            ),
            (
                &FULL_HASH_BACKFILL_FILES_PER_RUN,
                patch.full_hash_backfill_files_per_run,
            ),
            (
                &FULL_HASH_BACKFILL_INTERVAL_MINUTES,
                patch.full_hash_backfill_interval_minutes,
            ),
            (
                &TITLE_HYDRATION_IDLE_POLL_SECONDS,
                patch.title_hydration_idle_poll_seconds,
            ),
            (
                &DISCOVERY_SECTION_CACHE_TTL_MINUTES,
                patch.discovery_section_cache_ttl_minutes,
            ),
        ] {
            if let Some(value) = value {
                definition.validate(value)?;
                values.push((definition.key.to_owned(), value.to_string()));
            }
        }
        let _guard = self
            .runtime
            .events
            .maintenance_settings_write_lock
            .lock()
            .await;
        if patch.workflow_completed_retention_days.is_some()
            || patch.workflow_warning_failed_retention_days.is_some()
        {
            let repository = Some(self.services.config.settings.as_ref());
            let completed = match patch.workflow_completed_retention_days {
                Some(value) => value,
                None => WORKFLOW_COMPLETED_RETENTION_DAYS.load(repository).await?,
            };
            let failed = match patch.workflow_warning_failed_retention_days {
                Some(value) => value,
                None => {
                    WORKFLOW_WARNING_FAILED_RETENTION_DAYS
                        .load(repository)
                        .await?
                }
            };
            if failed < completed {
                return Err(crate::AppError::validation_refused_with_facts(
                    MAINTENANCE_FAILED_RETENTION_BELOW_COMPLETED,
                    "Failed workflow retention must cover completed workflow retention",
                    vec![
                        RefusalFact::new("completedRetentionDays", completed.to_string()),
                        RefusalFact::new("failedRetentionDays", failed.to_string()),
                    ],
                ));
            }
        }
        let image_settings_changed = patch.image_proxy_fresh_days.is_some()
            || patch.image_proxy_stale_days.is_some()
            || patch.image_proxy_host_rps.is_some()
            || patch.image_proxy_host_burst.is_some();
        let image_policy = if image_settings_changed {
            let current =
                ImageProxyPolicy::load(Some(self.services.config.settings.as_ref())).await?;
            let policy = ImageProxyPolicy {
                fresh_days: patch
                    .image_proxy_fresh_days
                    .map_or(current.fresh_days, i64::from),
                stale_days: patch
                    .image_proxy_stale_days
                    .map_or(current.stale_days, i64::from),
                requests_per_second: patch
                    .image_proxy_host_rps
                    .map_or(current.requests_per_second, |value| value as u32),
                burst: patch
                    .image_proxy_host_burst
                    .map_or(current.burst, |value| value as u32),
            };
            if policy.stale_days < policy.fresh_days {
                return Err(crate::AppError::validation_refused_with_facts(
                    MAINTENANCE_IMAGE_STALE_BELOW_FRESH,
                    "Stale image lifetime must cover fresh image lifetime",
                    vec![
                        RefusalFact::new("freshDays", policy.fresh_days.to_string()),
                        RefusalFact::new("staleDays", policy.stale_days.to_string()),
                    ],
                ));
            }
            Some(policy)
        } else {
            None
        };
        if !values.is_empty() {
            self.services
                .config
                .settings
                .upsert_global_settings_json(
                    SETTINGS_SCOPE_SYSTEM,
                    &values,
                    SETTINGS_SOURCE_TYPED_GRAPHQL,
                    Some(actor.id.clone()),
                )
                .await?;
            if let Some(policy) = image_policy {
                self.services
                    .library
                    .image_proxy_cache_control
                    .set_runtime_policy(policy);
            }
            self.emit_configuration_changed_event(
                actor,
                "maintenance_settings",
                None,
                ConfigurationChangeAction::Updated,
            )
            .await;
            if patch.title_hydration_idle_poll_seconds.is_some() {
                self.runtime.catalog.title_hydration_wake.notify_one();
            }
            let _ = self
                .runtime
                .events
                .settings_changed_broadcast
                .send(values.into_iter().map(|(key, _)| key).collect());
        }
        self.load_maintenance_settings().await
    }
}

/// An empty notification requests a full refresh. A lagged subscriber must
/// also reload since the missed notifications may include this setting.
pub(crate) fn setting_changed(
    result: Result<Vec<String>, tokio::sync::broadcast::error::RecvError>,
    key: &str,
) -> bool {
    use tokio::sync::broadcast::error::RecvError;
    match result {
        Ok(keys) => keys.is_empty() || keys.iter().any(|changed| changed == key),
        Err(RecvError::Lagged(_)) => true,
        Err(RecvError::Closed) => false,
    }
}
