use crate::{
    AppResult, SettingsRepository,
    error_reasons::settings::ACQUISITION_DOWNLOAD_CLIENT_SETTING_OUT_OF_RANGE,
    indexer_runtime_settings::AcquisitionIntegerSetting,
};

pub const DOWNLOAD_CLIENT_FEEDBACK_POLL_CONCURRENCY: AcquisitionIntegerSetting =
    AcquisitionIntegerSetting {
        key: "acquisition.download_client_feedback_poll_concurrency",
        default: 4,
        minimum: 1,
        maximum: 12,
        reason: ACQUISITION_DOWNLOAD_CLIENT_SETTING_OUT_OF_RANGE,
    };

pub const DOWNLOAD_CLIENT_FEEDBACK_BACKOFF_INITIAL_SECONDS: AcquisitionIntegerSetting =
    AcquisitionIntegerSetting {
        key: "acquisition.download_client_feedback_backoff_initial_seconds",
        default: 15,
        minimum: 10,
        maximum: 60,
        reason: ACQUISITION_DOWNLOAD_CLIENT_SETTING_OUT_OF_RANGE,
    };

pub const DOWNLOAD_CLIENT_FEEDBACK_BACKOFF_MAX_SECONDS: AcquisitionIntegerSetting =
    AcquisitionIntegerSetting {
        key: "acquisition.download_client_feedback_backoff_max_seconds",
        default: 120,
        minimum: 60,
        maximum: 600,
        reason: ACQUISITION_DOWNLOAD_CLIENT_SETTING_OUT_OF_RANGE,
    };

pub const HTTP_DOWNLOAD_RESPONSE_HEADERS_TIMEOUT_SECONDS: AcquisitionIntegerSetting =
    AcquisitionIntegerSetting {
        key: "acquisition.http_download_response_headers_timeout_seconds",
        default: 60,
        minimum: 15,
        maximum: 180,
        reason: ACQUISITION_DOWNLOAD_CLIENT_SETTING_OUT_OF_RANGE,
    };

pub const HTTP_DOWNLOAD_BODY_IDLE_TIMEOUT_SECONDS: AcquisitionIntegerSetting =
    AcquisitionIntegerSetting {
        key: "acquisition.http_download_body_idle_timeout_seconds",
        default: 60,
        minimum: 15,
        maximum: 180,
        reason: ACQUISITION_DOWNLOAD_CLIENT_SETTING_OUT_OF_RANGE,
    };

pub const SABNZBD_HISTORY_PAGE_SIZE: AcquisitionIntegerSetting = AcquisitionIntegerSetting {
    key: "acquisition.sabnzbd_history_page_size",
    default: 100,
    minimum: 25,
    maximum: 200,
    reason: ACQUISITION_DOWNLOAD_CLIENT_SETTING_OUT_OF_RANGE,
};

#[derive(Clone, Copy)]
pub struct DownloadFeedbackSettings {
    pub poll_concurrency: usize,
    pub backoff_initial: std::time::Duration,
    pub backoff_max: std::time::Duration,
    pub sabnzbd_history_page_size: usize,
}

impl Default for DownloadFeedbackSettings {
    fn default() -> Self {
        Self {
            poll_concurrency: DOWNLOAD_CLIENT_FEEDBACK_POLL_CONCURRENCY.default as usize,
            backoff_initial: std::time::Duration::from_secs(
                DOWNLOAD_CLIENT_FEEDBACK_BACKOFF_INITIAL_SECONDS.default as u64,
            ),
            backoff_max: std::time::Duration::from_secs(
                DOWNLOAD_CLIENT_FEEDBACK_BACKOFF_MAX_SECONDS.default as u64,
            ),
            sabnzbd_history_page_size: SABNZBD_HISTORY_PAGE_SIZE.default as usize,
        }
    }
}

impl DownloadFeedbackSettings {
    pub async fn load(repository: &dyn SettingsRepository) -> AppResult<Self> {
        let repository = Some(repository);
        let (concurrency, initial, max, page_size) = tokio::try_join!(
            DOWNLOAD_CLIENT_FEEDBACK_POLL_CONCURRENCY.load(repository),
            DOWNLOAD_CLIENT_FEEDBACK_BACKOFF_INITIAL_SECONDS.load(repository),
            DOWNLOAD_CLIENT_FEEDBACK_BACKOFF_MAX_SECONDS.load(repository),
            SABNZBD_HISTORY_PAGE_SIZE.load(repository),
        )?;
        // The ranges meet at 60, so every valid initial value is <= every valid maximum.
        Ok(Self {
            poll_concurrency: concurrency as usize,
            backoff_initial: std::time::Duration::from_secs(initial as u64),
            backoff_max: std::time::Duration::from_secs(max as u64),
            sabnzbd_history_page_size: page_size as usize,
        })
    }
}
