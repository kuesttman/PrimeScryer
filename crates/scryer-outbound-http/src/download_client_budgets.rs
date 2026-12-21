use std::{env::VarError, sync::OnceLock, time::Duration};

use thiserror::Error;

const HTTP: &str = "SCRYER_DOWNLOAD_CLIENT_HTTP_TIMEOUT_SECONDS";
const PLUGIN: &str = "SCRYER_DOWNLOAD_CLIENT_PLUGIN_TIMEOUT_SECONDS";
const FEEDBACK: &str = "SCRYER_DEFAULT_DOWNLOAD_CLIENT_FEEDBACK_TIMEOUT_SECONDS";
const LEGACY_FEEDBACK: &str = "SCRYER_DOWNLOAD_CLIENT_FEEDBACK_TIMEOUT_SECS";

#[derive(Clone, Copy)]
struct Budgets {
    http: Duration,
    plugin: Duration,
    feedback: Duration,
}

const DEFAULTS: Budgets = Budgets {
    http: super::DOWNLOAD_CLIENT_HTTP_TIMEOUT,
    plugin: super::DOWNLOAD_CLIENT_PLUGIN_TIMEOUT,
    feedback: super::DEFAULT_DOWNLOAD_CLIENT_FEEDBACK_TIMEOUT,
};

static BUDGETS: OnceLock<Budgets> = OnceLock::new();

#[derive(Debug, Error, PartialEq, Eq)]
pub enum DownloadClientBudgetError {
    #[error("{key}: expected an integer from {min} to {max}")]
    OutOfRange {
        key: &'static str,
        min: u64,
        max: u64,
    },
    #[error("download client timeouts must satisfy HTTP < plugin < feedback")]
    InvalidOrder,
    #[error("download client timeouts have already been selected")]
    AlreadySelected,
}

fn parse_budgets(
    read: impl Fn(&str) -> Result<String, VarError>,
) -> Result<Budgets, DownloadClientBudgetError> {
    let seconds = |key, default: Duration, min, max| match read(key) {
        Err(VarError::NotPresent) => Ok(default),
        value => value
            .ok()
            .and_then(|raw| raw.trim().parse::<u64>().ok())
            .filter(|seconds| (min..=max).contains(seconds))
            .map(Duration::from_secs)
            .ok_or(DownloadClientBudgetError::OutOfRange { key, min, max }),
    };
    let http = seconds(HTTP, DEFAULTS.http, 30, 120)?;
    let plugin = seconds(PLUGIN, DEFAULTS.plugin, 120, 300)?;
    let feedback_default = seconds(FEEDBACK, DEFAULTS.feedback, 180, 480)?;
    if http >= plugin || plugin >= feedback_default {
        return Err(DownloadClientBudgetError::InvalidOrder);
    }

    let feedback = read(LEGACY_FEEDBACK)
        .ok()
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .filter(|seconds| *seconds > 0)
        .map_or(feedback_default, Duration::from_secs);
    if feedback <= plugin {
        tracing::warn!(
            variable = LEGACY_FEEDBACK,
            feedback_seconds = feedback.as_secs(),
            plugin_seconds = plugin.as_secs(),
            "legacy download feedback timeout can expire before the plugin budget"
        );
    }
    Ok(Budgets {
        http,
        plugin,
        feedback,
    })
}

pub fn initialize_download_client_budgets() -> Result<(), DownloadClientBudgetError> {
    BUDGETS
        .set(parse_budgets(|key| std::env::var(key))?)
        .map_err(|_| DownloadClientBudgetError::AlreadySelected)
}

pub fn download_client_http_timeout() -> Duration {
    BUDGETS.get().unwrap_or(&DEFAULTS).http
}

pub fn download_client_plugin_timeout() -> Duration {
    BUDGETS.get().unwrap_or(&DEFAULTS).plugin
}

pub fn download_client_feedback_timeout() -> Duration {
    BUDGETS.get().unwrap_or(&DEFAULTS).feedback
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn download_client_budgets_validate_ranges_and_legacy_precedence() {
        let defaults = parse_budgets(|_| Err(VarError::NotPresent)).unwrap();
        assert_eq!(defaults.http, Duration::from_secs(90));
        assert_eq!(defaults.plugin, Duration::from_secs(240));
        assert_eq!(defaults.feedback, Duration::from_secs(300));

        let configured = parse_budgets(|key| match key {
            HTTP => Ok("40".into()),
            PLUGIN => Ok("200".into()),
            FEEDBACK => Ok("400".into()),
            LEGACY_FEEDBACK => Ok("600".into()),
            _ => Err(VarError::NotPresent),
        })
        .unwrap();
        assert_eq!(configured.http, Duration::from_secs(40));
        assert_eq!(configured.plugin, Duration::from_secs(200));
        assert_eq!(configured.feedback, Duration::from_secs(600));

        let short_legacy = parse_budgets(|key| match key {
            LEGACY_FEEDBACK => Ok("200".into()),
            _ => Err(VarError::NotPresent),
        })
        .unwrap();
        assert_eq!(short_legacy.feedback, Duration::from_secs(200));

        assert!(matches!(
            parse_budgets(|key| if key == HTTP {
                Ok("29".into())
            } else {
                Err(VarError::NotPresent)
            }),
            Err(DownloadClientBudgetError::OutOfRange { key: HTTP, .. })
        ));
        assert!(matches!(
            parse_budgets(|key| match key {
                FEEDBACK => Ok("240".into()),
                LEGACY_FEEDBACK => Ok("600".into()),
                _ => Err(VarError::NotPresent),
            }),
            Err(DownloadClientBudgetError::InvalidOrder)
        ));
    }
    #[test]
    fn download_client_budgets_apply_the_standalone_feedback_timeout() {
        let parse_feedback = |value: &str| {
            parse_budgets(|key| match key {
                FEEDBACK => Ok(value.into()),
                _ => Err(VarError::NotPresent),
            })
        };

        assert_eq!(
            parse_feedback("400").unwrap().feedback,
            Duration::from_secs(400)
        );
        assert!(matches!(
            parse_feedback("170"),
            Err(DownloadClientBudgetError::OutOfRange { key: FEEDBACK, .. })
        ));
    }
}
