use crate::{
    AppError, AppResult, SETTINGS_SCOPE_SYSTEM, SettingsRepository,
    error_reasons::settings::ACQUISITION_INDEXER_SETTING_OUT_OF_RANGE,
};

/// A bounded integer setting used by acquisition operations.
pub struct IndexerSetting {
    pub key: &'static str,
    pub default: i32,
    minimum: i32,
    maximum: i32,
}

impl IndexerSetting {
    pub async fn load(&self, repository: Option<&dyn SettingsRepository>) -> AppResult<i32> {
        let Some(repository) = repository else {
            return Ok(self.default);
        };
        let value = repository
            .get_setting_json(SETTINGS_SCOPE_SYSTEM, self.key, None)
            .await?;
        match value
            .as_deref()
            .and_then(crate::catalog::release_search::normalize_setting_string_value)
        {
            None => Ok(self.default),
            Some(raw) => {
                let value = raw.parse::<i32>().map_err(|_| self.refusal())?;
                self.validate(value)?;
                Ok(value)
            }
        }
    }

    pub(crate) fn validate(&self, value: i32) -> AppResult<()> {
        if (self.minimum..=self.maximum).contains(&value) {
            Ok(())
        } else {
            Err(self.refusal())
        }
    }

    fn refusal(&self) -> AppError {
        AppError::validation_refused(
            ACQUISITION_INDEXER_SETTING_OUT_OF_RANGE,
            format!(
                "{} must be an integer from {} to {}",
                self.key, self.minimum, self.maximum
            ),
        )
    }
}

pub const BACKGROUND_INDEXER_REQUEST_INTERVAL_SECONDS: IndexerSetting = IndexerSetting {
    key: "acquisition.background_indexer_request_interval_seconds",
    default: 2,
    minimum: 1,
    maximum: 60,
};

pub const INTERACTIVE_PACING_MAX_WAIT_SECONDS: IndexerSetting = IndexerSetting {
    key: "acquisition.interactive_pacing_max_wait_seconds",
    default: 30,
    minimum: 5,
    maximum: 60,
};

pub const LOW_QUOTA_RSS_TARGET_INTERVAL_SECONDS: IndexerSetting = IndexerSetting {
    key: "acquisition.low_quota_rss_target_interval_seconds",
    default: 3600,
    minimum: 1800,
    maximum: 21600,
};

pub const PROWLARR_CHILD_CAPS_FETCH_CONCURRENCY: IndexerSetting = IndexerSetting {
    key: "acquisition.prowlarr_child_caps_fetch_concurrency",
    default: 8,
    minimum: 1,
    maximum: 16,
};

pub const INDEXER_CAPS_TTL_DAYS: IndexerSetting = IndexerSetting {
    key: "acquisition.indexer_caps_ttl_days",
    default: 7,
    minimum: 1,
    maximum: 14,
};
