use std::env::{self, VarError};

use tokio::sync::Semaphore;

use crate::{
    GLOBAL_LIBRARY_SCAN_ANALYSIS_CONCURRENCY,
    LIBRARY_SCAN_EPISODIC_FILE_ANALYSIS_CONCURRENCY_PER_WALK,
    LIBRARY_SCAN_EPISODIC_TITLE_ANALYSIS_GROUP_CONCURRENCY,
};

const GLOBAL_ENV: &str = "SCRYER_LIBRARY_SCAN_ANALYSIS_CONCURRENCY";
const EPISODIC_ENV: &str = "SCRYER_LIBRARY_SCAN_EPISODIC_ANALYSIS_CONCURRENCY";
const EPISODIC_TITLE_GROUPS_ENV: &str = "SCRYER_LIBRARY_SCAN_EPISODIC_TITLE_GROUP_CONCURRENCY";

#[derive(Clone, Copy, Debug)]
pub struct LibraryScanAnalysisConfig {
    pub(crate) global: usize,
    pub(crate) episodic: usize,
    pub(crate) episodic_title_groups: usize,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum LibraryScanAnalysisConfigError {
    #[error("{GLOBAL_ENV}: expected an integer from 1 to {maximum}")]
    Global { maximum: usize },
    #[error("{EPISODIC_ENV}: expected a positive integer")]
    Episodic,
    #[error("{EPISODIC_TITLE_GROUPS_ENV}: expected a positive integer")]
    EpisodicTitleGroups,
}

impl Default for LibraryScanAnalysisConfig {
    fn default() -> Self {
        Self {
            global: GLOBAL_LIBRARY_SCAN_ANALYSIS_CONCURRENCY,
            episodic: LIBRARY_SCAN_EPISODIC_FILE_ANALYSIS_CONCURRENCY_PER_WALK,
            episodic_title_groups: LIBRARY_SCAN_EPISODIC_TITLE_ANALYSIS_GROUP_CONCURRENCY,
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
            global: read_limit(lookup(GLOBAL_ENV), defaults.global)
                .filter(|limit| *limit <= Semaphore::MAX_PERMITS)
                .ok_or(LibraryScanAnalysisConfigError::Global {
                    maximum: Semaphore::MAX_PERMITS,
                })?,
            episodic: read_limit(lookup(EPISODIC_ENV), defaults.episodic)
                .ok_or(LibraryScanAnalysisConfigError::Episodic)?,
            episodic_title_groups: read_limit(
                lookup(EPISODIC_TITLE_GROUPS_ENV),
                defaults.episodic_title_groups,
            )
            .ok_or(LibraryScanAnalysisConfigError::EpisodicTitleGroups)?,
        })
    }
}

fn read_limit(value: Result<String, VarError>, default: usize) -> Option<usize> {
    match value {
        Err(VarError::NotPresent) => Some(default),
        Err(VarError::NotUnicode(_)) => None,
        Ok(raw) => raw.trim().parse::<usize>().ok().filter(|limit| *limit > 0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_invalid_library_scan_analysis_limits() {
        for (variable, expected) in [
            (
                GLOBAL_ENV,
                LibraryScanAnalysisConfigError::Global {
                    maximum: Semaphore::MAX_PERMITS,
                },
            ),
            (EPISODIC_ENV, LibraryScanAnalysisConfigError::Episodic),
            (
                EPISODIC_TITLE_GROUPS_ENV,
                LibraryScanAnalysisConfigError::EpisodicTitleGroups,
            ),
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
                assert_eq!(error, expected);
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
            LibraryScanAnalysisConfigError::Global {
                maximum: Semaphore::MAX_PERMITS,
            }
        );
    }
}
