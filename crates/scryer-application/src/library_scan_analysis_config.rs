use std::env::{self, VarError};

use tokio::sync::Semaphore;

use crate::{
    GLOBAL_LIBRARY_SCAN_ANALYSIS_CONCURRENCY,
    LIBRARY_SCAN_EPISODIC_FILE_ANALYSIS_CONCURRENCY_PER_WALK,
};

const GLOBAL_ENV: &str = "SCRYER_LIBRARY_SCAN_ANALYSIS_CONCURRENCY";
const EPISODIC_ENV: &str = "SCRYER_LIBRARY_SCAN_EPISODIC_ANALYSIS_CONCURRENCY";

#[derive(Clone, Copy, Debug)]
pub struct LibraryScanAnalysisConfig {
    pub(crate) global: usize,
    pub(crate) episodic: usize,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("{variable} must be an integer from 1 to {maximum}")]
pub struct LibraryScanAnalysisConfigError {
    variable: &'static str,
    maximum: usize,
}

impl Default for LibraryScanAnalysisConfig {
    fn default() -> Self {
        Self {
            global: GLOBAL_LIBRARY_SCAN_ANALYSIS_CONCURRENCY,
            episodic: LIBRARY_SCAN_EPISODIC_FILE_ANALYSIS_CONCURRENCY_PER_WALK,
        }
    }
}

impl LibraryScanAnalysisConfig {
    pub fn from_env() -> Result<Self, LibraryScanAnalysisConfigError> {
        Self::from_lookup(env::var)
    }

    pub(crate) fn from_lookup(
        lookup: impl Fn(&'static str) -> Result<String, VarError>,
    ) -> Result<Self, LibraryScanAnalysisConfigError> {
        let defaults = Self::default();
        Ok(Self {
            global: read_limit(GLOBAL_ENV, defaults.global, Semaphore::MAX_PERMITS, &lookup)?,
            episodic: read_limit(EPISODIC_ENV, defaults.episodic, usize::MAX, &lookup)?,
        })
    }
}

fn read_limit(
    variable: &'static str,
    default: usize,
    maximum: usize,
    lookup: impl FnOnce(&'static str) -> Result<String, VarError>,
) -> Result<usize, LibraryScanAnalysisConfigError> {
    match lookup(variable) {
        Err(VarError::NotPresent) => Ok(default),
        value => value
            .ok()
            .and_then(|raw| raw.trim().parse::<usize>().ok())
            .filter(|limit| (1..=maximum).contains(limit))
            .ok_or(LibraryScanAnalysisConfigError { variable, maximum }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_invalid_library_scan_analysis_limits() {
        for (variable, maximum) in [
            (GLOBAL_ENV, Semaphore::MAX_PERMITS),
            (EPISODIC_ENV, usize::MAX),
        ] {
            for invalid in ["0", "-1", "invalid", ""] {
                let error = LibraryScanAnalysisConfig::from_lookup(|name| {
                    if name == variable {
                        Ok(invalid.to_owned())
                    } else {
                        Err(VarError::NotPresent)
                    }
                })
                .unwrap_err();
                assert_eq!(error, LibraryScanAnalysisConfigError { variable, maximum });
            }
        }

        let too_many = (Semaphore::MAX_PERMITS + 1).to_string();
        let error = LibraryScanAnalysisConfig::from_lookup(|name| {
            if name == GLOBAL_ENV {
                Ok(too_many.clone())
            } else {
                Err(VarError::NotPresent)
            }
        })
        .unwrap_err();
        assert_eq!(
            error,
            LibraryScanAnalysisConfigError {
                variable: GLOBAL_ENV,
                maximum: Semaphore::MAX_PERMITS,
            }
        );
    }
}
