use crate::{
    AppError, AppResult, RefusalFact, SETTINGS_SCOPE_SYSTEM, SettingsRepository,
    error_reasons::settings::ACQUISITION_INDEXER_SETTING_OUT_OF_RANGE,
};

/// A bounded integer setting used by runtime operations.
pub struct AcquisitionIntegerSetting {
    pub key: &'static str,
    pub default: i32,
    pub(crate) minimum: i32,
    pub(crate) maximum: i32,
    pub(crate) reason: &'static str,
}

impl AcquisitionIntegerSetting {
    pub async fn load(&self, repository: Option<&dyn SettingsRepository>) -> AppResult<i32> {
        let Some(repository) = repository else {
            return Ok(self.default);
        };
        let value = repository
            .get_setting_json(SETTINGS_SCOPE_SYSTEM, self.key, None)
            .await?;
        let Some(raw) = value else {
            return Ok(self.default);
        };
        let parsed = crate::catalog::release_search::normalize_setting_string_value(&raw)
            .and_then(|value| value.parse::<i32>().ok())
            .filter(|value| (self.minimum..=self.maximum).contains(value));
        if let Some(value) = parsed {
            return Ok(value);
        }
        tracing::warn!(
            setting = self.key,
            default = self.default,
            "invalid persisted runtime setting; using its default"
        );
        Ok(self.default)
    }

    pub(crate) fn validate(&self, value: i32) -> AppResult<()> {
        if (self.minimum..=self.maximum).contains(&value) {
            Ok(())
        } else {
            Err(self.refusal())
        }
    }

    fn refusal(&self) -> AppError {
        AppError::validation_refused_with_facts(
            self.reason,
            format!(
                "{} must be an integer from {} to {}",
                self.key, self.minimum, self.maximum
            ),
            vec![
                RefusalFact::new("setting", self.key),
                RefusalFact::new("minimum", self.minimum.to_string()),
                RefusalFact::new("maximum", self.maximum.to_string()),
            ],
        )
    }
}

pub const BACKGROUND_INDEXER_REQUEST_INTERVAL_SECONDS: AcquisitionIntegerSetting =
    AcquisitionIntegerSetting {
        key: "acquisition.background_indexer_request_interval_seconds",
        default: 2,
        minimum: 1,
        maximum: 60,
        reason: ACQUISITION_INDEXER_SETTING_OUT_OF_RANGE,
    };

pub const INTERACTIVE_PACING_MAX_WAIT_SECONDS: AcquisitionIntegerSetting =
    AcquisitionIntegerSetting {
        key: "acquisition.interactive_pacing_max_wait_seconds",
        default: 30,
        minimum: 5,
        maximum: 60,
        reason: ACQUISITION_INDEXER_SETTING_OUT_OF_RANGE,
    };

pub const LOW_QUOTA_RSS_TARGET_INTERVAL_SECONDS: AcquisitionIntegerSetting =
    AcquisitionIntegerSetting {
        key: "acquisition.low_quota_rss_target_interval_seconds",
        default: 3600,
        minimum: 1800,
        maximum: 21600,
        reason: ACQUISITION_INDEXER_SETTING_OUT_OF_RANGE,
    };

pub const PROWLARR_CHILD_CAPS_FETCH_CONCURRENCY: AcquisitionIntegerSetting =
    AcquisitionIntegerSetting {
        key: "acquisition.prowlarr_child_caps_fetch_concurrency",
        default: 8,
        minimum: 1,
        maximum: 16,
        reason: ACQUISITION_INDEXER_SETTING_OUT_OF_RANGE,
    };

pub const INDEXER_CAPS_TTL_DAYS: AcquisitionIntegerSetting = AcquisitionIntegerSetting {
    key: "acquisition.indexer_caps_ttl_days",
    default: 7,
    minimum: 1,
    maximum: 14,
    reason: ACQUISITION_INDEXER_SETTING_OUT_OF_RANGE,
};
