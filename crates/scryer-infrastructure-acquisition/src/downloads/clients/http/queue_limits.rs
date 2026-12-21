use std::{env::VarError, fmt, sync::OnceLock};

use super::engine::{MAX_ACTIVE_JOBS, MAX_RETAINED_FINISHED_JOBS};

const ACTIVE: &str = "SCRYER_HTTP_MAX_ACTIVE_JOBS";
const RETAINED: &str = "SCRYER_HTTP_MAX_RETAINED_FINISHED_JOBS";

#[derive(Clone, Copy)]
pub(super) struct QueueLimits {
    pub(super) active: usize,
    pub(super) retained: usize,
}

const DEFAULTS: QueueLimits = QueueLimits {
    active: MAX_ACTIVE_JOBS,
    retained: MAX_RETAINED_FINISHED_JOBS,
};
static LIMITS: OnceLock<QueueLimits> = OnceLock::new();

#[derive(Debug)]
pub enum HttpQueueLimitsConfigError {
    InvalidValue {
        key: &'static str,
        min: usize,
        max: usize,
    },
    AlreadySelected,
}

impl fmt::Display for HttpQueueLimitsConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidValue { key, min, max } => {
                write!(f, "{key}: expected an integer from {min} to {max}")
            }
            Self::AlreadySelected => f.write_str("HTTP queue limits have already been selected"),
        }
    }
}

impl std::error::Error for HttpQueueLimitsConfigError {}

fn parse_limits(
    read: impl Fn(&str) -> Result<String, VarError>,
) -> Result<QueueLimits, HttpQueueLimitsConfigError> {
    let parse = |key, default, min, max| match read(key) {
        Err(VarError::NotPresent) => Ok(default),
        value => value
            .ok()
            .and_then(|raw| raw.trim().parse::<usize>().ok())
            .filter(|value| (min..=max).contains(value))
            .ok_or(HttpQueueLimitsConfigError::InvalidValue { key, min, max }),
    };
    Ok(QueueLimits {
        active: parse(ACTIVE, DEFAULTS.active, 100, 2000)?,
        retained: parse(
            RETAINED,
            DEFAULTS.retained,
            MAX_RETAINED_FINISHED_JOBS,
            5000,
        )?,
    })
}

pub fn initialize_http_queue_limits() -> Result<(), HttpQueueLimitsConfigError> {
    LIMITS
        .set(parse_limits(|key| std::env::var(key))?)
        .map_err(|_| HttpQueueLimitsConfigError::AlreadySelected)
}

pub(super) fn queue_limits() -> QueueLimits {
    *LIMITS.get().unwrap_or(&DEFAULTS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_queue_limits_enforce_the_retention_floor() {
        let defaults = parse_limits(|_| Err(VarError::NotPresent)).unwrap();
        assert_eq!((defaults.active, defaults.retained), (1000, 2000));
        let limits =
            parse_limits(|key| Ok(if key == ACTIVE { "100" } else { "3000" }.into())).unwrap();
        assert_eq!((limits.active, limits.retained), (100, 3000));
        assert!(matches!(
            parse_limits(|key| {
                if key == RETAINED {
                    Ok("1999".into())
                } else {
                    Err(VarError::NotPresent)
                }
            }),
            Err(HttpQueueLimitsConfigError::InvalidValue { key: RETAINED, .. })
        ));
    }
}
