use crate::acquisition::convergence::{
    ACQUISITION_LONG_TAIL_BACKFILL_MAX_SCOPES_PER_CYCLE_KEY,
    ACQUISITION_LONG_TAIL_RECONVERGE_DAYS_KEY, DEFAULT_LONG_TAIL_BACKFILL_MAX_SCOPES_PER_CYCLE,
};

pub(crate) const ACQUISITION_ENABLED_KEY: &str = "acquisition.enabled";

const ACQUISITION_POLL_INTERVAL_SECONDS_KEY: &str = "acquisition.poll_interval_seconds";
pub(crate) const ACQUISITION_WALK_INTERVAL_SECONDS_KEY: &str = "acquisition.walk_interval_seconds";
pub(crate) const ACQUISITION_WALK_INTENSITY_KEY: &str = "acquisition.walk_intensity";
/// Download-client failure check cadence when nothing is stored.
pub(crate) const DEFAULT_ACQUISITION_POLL_INTERVAL_SECONDS: i32 = 60;
/// Catalog walk cadence when nothing is stored.
pub(crate) const DEFAULT_ACQUISITION_WALK_INTERVAL_SECONDS: i32 = 300;

#[derive(Debug, Clone)]
pub struct AcquisitionSettings {
    /// Minimum background indexer request spacing, in seconds.
    pub background_indexer_request_interval_seconds: i32,
    /// Maximum wait for an interactive indexer pacing slot, in seconds.
    pub interactive_pacing_max_wait_seconds: i32,
    /// RSS interval in seconds under low quota, floored at the normal RSS interval.
    pub low_quota_rss_target_interval_seconds: i32,
    /// Maximum concurrent Prowlarr child capability requests per sync.
    pub prowlarr_child_caps_fetch_concurrency: i32,
    /// Number of days an indexer capability snapshot stays fresh.
    pub indexer_caps_ttl_days: i32,
    pub download_client_feedback_poll_concurrency: i32,
    pub download_client_feedback_backoff_initial_seconds: i32,
    pub download_client_feedback_backoff_max_seconds: i32,
    pub http_download_response_headers_timeout_seconds: i32,
    pub http_download_body_idle_timeout_seconds: i32,
    pub sabnzbd_history_page_size: i32,

    pub enabled: bool,
    /// How often the download clients are read and failed grabs are handled.
    pub poll_interval_seconds: i32,
    /// How often the catalog is scanned for missing and upgradable scopes and
    /// a batch of titles is walked. Wakes still walk at once.
    pub walk_interval_seconds: i32,
    /// How much of the machine the walk may take: its share of wall time,
    /// titles at once and indexer pages per cold scope.
    pub walk_intensity: crate::acquisition::walk_intensity::AcquisitionWalkIntensity,
    /// Per-cycle evaluation cost ceiling for the convergence cursor — how many scopes may be evaluated per tick, not a rate limiter.
    pub long_tail_backfill_max_scopes_per_cycle: i32,
    /// Dormant slow re-converge backstop: coverage older than
    /// this many days re-converges. `0` = off, the intended steady state.
    pub long_tail_reconverge_days: i32,
}
/// Optional runtime settings supplied in an acquisition settings update.
#[derive(Debug, Default)]
pub struct AcquisitionSettingsPatch {
    pub background_indexer_request_interval_seconds: Option<i32>,
    pub interactive_pacing_max_wait_seconds: Option<i32>,
    pub low_quota_rss_target_interval_seconds: Option<i32>,
    pub prowlarr_child_caps_fetch_concurrency: Option<i32>,
    pub indexer_caps_ttl_days: Option<i32>,
    pub download_client_feedback_poll_concurrency: Option<i32>,
    pub download_client_feedback_backoff_initial_seconds: Option<i32>,
    pub download_client_feedback_backoff_max_seconds: Option<i32>,
    pub http_download_response_headers_timeout_seconds: Option<i32>,
    pub http_download_body_idle_timeout_seconds: Option<i32>,
    pub sabnzbd_history_page_size: Option<i32>,
}

// Rows left behind by earlier releases under
// `acquisition.upgrade_cooldown_hours`, `acquisition.cross_tier_min_delta`,
// `acquisition.forced_upgrade_delta_bypass` and `acquisition.same_tier_min_delta`
// are never loaded. The first three no longer mean anything; the same-tier
// delta moved to `QualityProfileCriteria::min_upgrade_score_delta`, and the
// migration that introduced it carried any non-default value into the profiles.
impl AppUseCase {
    pub(crate) async fn indexer_caps_ttl(&self) -> AppResult<chrono::Duration> {
        let days = crate::INDEXER_CAPS_TTL_DAYS
            .load(Some(self.services.config.settings.as_ref()))
            .await?;
        Ok(chrono::Duration::days(i64::from(days)))
    }

    async fn load_acquisition_settings(&self) -> AppResult<AcquisitionSettings> {
        let settings = self.services.config.settings.as_ref();
        Ok(AcquisitionSettings {
            background_indexer_request_interval_seconds:
                crate::BACKGROUND_INDEXER_REQUEST_INTERVAL_SECONDS
                    .load(Some(settings))
                    .await?,
            interactive_pacing_max_wait_seconds: crate::INTERACTIVE_PACING_MAX_WAIT_SECONDS
                .load(Some(settings))
                .await?,
            low_quota_rss_target_interval_seconds: crate::LOW_QUOTA_RSS_TARGET_INTERVAL_SECONDS
                .load(Some(settings))
                .await?,
            prowlarr_child_caps_fetch_concurrency: crate::PROWLARR_CHILD_CAPS_FETCH_CONCURRENCY
                .load(Some(settings))
                .await?,
            indexer_caps_ttl_days: crate::INDEXER_CAPS_TTL_DAYS.load(Some(settings)).await?,
            download_client_feedback_poll_concurrency: crate::DOWNLOAD_CLIENT_FEEDBACK_POLL_CONCURRENCY.load(Some(settings)).await?,
            download_client_feedback_backoff_initial_seconds: crate::DOWNLOAD_CLIENT_FEEDBACK_BACKOFF_INITIAL_SECONDS.load(Some(settings)).await?,
            download_client_feedback_backoff_max_seconds: crate::DOWNLOAD_CLIENT_FEEDBACK_BACKOFF_MAX_SECONDS.load(Some(settings)).await?,
            http_download_response_headers_timeout_seconds: crate::HTTP_DOWNLOAD_RESPONSE_HEADERS_TIMEOUT_SECONDS.load(Some(settings)).await?,
            http_download_body_idle_timeout_seconds: crate::HTTP_DOWNLOAD_BODY_IDLE_TIMEOUT_SECONDS.load(Some(settings)).await?,
            sabnzbd_history_page_size: crate::SABNZBD_HISTORY_PAGE_SIZE.load(Some(settings)).await?,

            enabled: self
                .read_setting_bool_value(ACQUISITION_ENABLED_KEY, None)
                .await?
                .unwrap_or(true),
            poll_interval_seconds: self
                .read_setting_i64_value(ACQUISITION_POLL_INTERVAL_SECONDS_KEY, None)
                .await?
                .unwrap_or(DEFAULT_ACQUISITION_POLL_INTERVAL_SECONDS as i64)
                as i32,
            walk_interval_seconds: self
                .read_setting_i64_value(ACQUISITION_WALK_INTERVAL_SECONDS_KEY, None)
                .await?
                .unwrap_or(DEFAULT_ACQUISITION_WALK_INTERVAL_SECONDS as i64)
                as i32,
            walk_intensity: self.acquisition_walk_intensity().await?,
            long_tail_backfill_max_scopes_per_cycle: self
                .read_setting_i64_value(
                    ACQUISITION_LONG_TAIL_BACKFILL_MAX_SCOPES_PER_CYCLE_KEY,
                    None,
                )
                .await?
                .unwrap_or(DEFAULT_LONG_TAIL_BACKFILL_MAX_SCOPES_PER_CYCLE)
                as i32,
            long_tail_reconverge_days: self
                .read_setting_i64_value(ACQUISITION_LONG_TAIL_RECONVERGE_DAYS_KEY, None)
                .await?
                .unwrap_or(0) as i32,
        })
    }
}
impl AppUseCase {
    /// The stored walk intensity; a missing or unrecognised row reads as the
    /// default.
    pub(crate) async fn acquisition_walk_intensity(
        &self,
    ) -> AppResult<crate::acquisition::walk_intensity::AcquisitionWalkIntensity> {
        Ok(self
            .read_setting_string_value(ACQUISITION_WALK_INTENSITY_KEY, None)
            .await?
            .as_deref()
            .and_then(crate::acquisition::walk_intensity::AcquisitionWalkIntensity::parse)
            .unwrap_or_default())
    }
}
impl AppUseCase {
    pub(crate) async fn acquisition_settings(&self) -> AppResult<AcquisitionSettings> {
        self.load_acquisition_settings().await
    }
}
impl AppUseCase {
    pub async fn get_acquisition_settings(&self, actor: &User) -> AppResult<AcquisitionSettings> {
        self.require_app_permission(actor, scryer_domain::AppPermission::ManageCatalogSettings)
            .await?;
        self.load_acquisition_settings().await
    }
}
impl AppUseCase {
    pub async fn update_acquisition_settings(
        &self,
        actor: &User,
        settings: AcquisitionSettings,
        runtime_patch: AcquisitionSettingsPatch,
    ) -> AppResult<AcquisitionSettings> {
        self.require_app_permission(actor, scryer_domain::AppPermission::ManageCatalogSettings)
            .await?;

        if settings.poll_interval_seconds < 1 {
            return Err(AppError::validation_refused(
                crate::error_reasons::settings::ACQUISITION_POLL_INTERVAL_OUT_OF_RANGE,
                "acquisition poll interval must be at least 1 second".to_string(),
            ));
        }
        if settings.walk_interval_seconds < 1 {
            return Err(AppError::validation_refused(
                crate::error_reasons::settings::ACQUISITION_WALK_INTERVAL_OUT_OF_RANGE,
                "acquisition walk interval must be at least 1 second".to_string(),
            ));
        }
        if settings.long_tail_backfill_max_scopes_per_cycle < 1 {
            return Err(AppError::validation_refused(
                crate::error_reasons::settings::CONVERGENCE_PER_CYCLE_SCOPE_CEILING_OUT_OF_RANGE,
                "convergence per-cycle scope ceiling must be at least 1".to_string(),
            ));
        }
        if settings.long_tail_reconverge_days < 0 {
            return Err(AppError::validation_refused(
                crate::error_reasons::settings::RE_CONVERGE_BACKSTOP_CANNOT_NEGATIVE,
                "re-converge backstop cannot be negative".to_string(),
            ));
        }

        let runtime_settings = [
            (
                &crate::BACKGROUND_INDEXER_REQUEST_INTERVAL_SECONDS,
                runtime_patch.background_indexer_request_interval_seconds,
            ),
            (
                &crate::INTERACTIVE_PACING_MAX_WAIT_SECONDS,
                runtime_patch.interactive_pacing_max_wait_seconds,
            ),
            (
                &crate::LOW_QUOTA_RSS_TARGET_INTERVAL_SECONDS,
                runtime_patch.low_quota_rss_target_interval_seconds,
            ),
            (
                &crate::PROWLARR_CHILD_CAPS_FETCH_CONCURRENCY,
                runtime_patch.prowlarr_child_caps_fetch_concurrency,
            ),
            (
                &crate::INDEXER_CAPS_TTL_DAYS,
                runtime_patch.indexer_caps_ttl_days,
            ),
            (&crate::DOWNLOAD_CLIENT_FEEDBACK_POLL_CONCURRENCY, runtime_patch.download_client_feedback_poll_concurrency),
            (&crate::DOWNLOAD_CLIENT_FEEDBACK_BACKOFF_INITIAL_SECONDS, runtime_patch.download_client_feedback_backoff_initial_seconds),
            (&crate::DOWNLOAD_CLIENT_FEEDBACK_BACKOFF_MAX_SECONDS, runtime_patch.download_client_feedback_backoff_max_seconds),
            (&crate::HTTP_DOWNLOAD_RESPONSE_HEADERS_TIMEOUT_SECONDS, runtime_patch.http_download_response_headers_timeout_seconds),
            (&crate::HTTP_DOWNLOAD_BODY_IDLE_TIMEOUT_SECONDS, runtime_patch.http_download_body_idle_timeout_seconds),
            (&crate::SABNZBD_HISTORY_PAGE_SIZE, runtime_patch.sabnzbd_history_page_size),
        ];
        for (definition, value) in runtime_settings {
            if let Some(value) = value {
                definition.validate(value)?;
            }
        }
        let mut values = vec![
            (ACQUISITION_ENABLED_KEY.into(), settings.enabled.to_string()),
            (
                ACQUISITION_POLL_INTERVAL_SECONDS_KEY.into(),
                settings.poll_interval_seconds.to_string(),
            ),
            (
                ACQUISITION_WALK_INTERVAL_SECONDS_KEY.into(),
                settings.walk_interval_seconds.to_string(),
            ),
            (
                ACQUISITION_WALK_INTENSITY_KEY.into(),
                serde_json::Value::from(settings.walk_intensity.as_str()).to_string(),
            ),
            (
                ACQUISITION_LONG_TAIL_BACKFILL_MAX_SCOPES_PER_CYCLE_KEY.into(),
                settings.long_tail_backfill_max_scopes_per_cycle.to_string(),
            ),
            (
                ACQUISITION_LONG_TAIL_RECONVERGE_DAYS_KEY.into(),
                settings.long_tail_reconverge_days.to_string(),
            ),
        ];
        values.extend(
            runtime_settings
                .into_iter()
                .filter_map(|(definition, value)| {
                    value.map(|value| (definition.key.to_string(), value.to_string()))
                }),
        );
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

        self.emit_configuration_changed_event(
            actor,
            "acquisition_settings",
            None,
            scryer_domain::ConfigurationChangeAction::Updated,
        )
        .await;
        let _ = self
            .runtime
            .events
            .settings_changed_broadcast
            .send(values.into_iter().map(|(key, _)| key).collect());
        self.runtime.acquisition.acquisition_wake.notify_one();

        self.load_acquisition_settings().await
    }
}
