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
    pub(crate) title_walk: usize,
    pub(crate) movie_title_groups: usize,
    pub(crate) movie_files: usize,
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
    #[error(transparent)]
    Bounded(#[from] OperationalConcurrencyEnvError),
}

impl Default for LibraryScanAnalysisConfig {
    fn default() -> Self {
        Self {
            title_walk: 4,
            movie_title_groups: 24,
            movie_files: 1,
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
            title_walk: bounded_env(
                &lookup,
                "SCRYER_LIBRARY_SCAN_GLOBAL_TITLE_WALK_CONCURRENCY",
                defaults.title_walk,
                16,
            )?,
            movie_title_groups: bounded_env(
                &lookup,
                "SCRYER_LIBRARY_SCAN_MOVIE_TITLE_ANALYSIS_GROUP_CONCURRENCY",
                defaults.movie_title_groups,
                48,
            )?,
            movie_files: bounded_env(
                &lookup,
                "SCRYER_LIBRARY_SCAN_MOVIE_FILE_ANALYSIS_CONCURRENCY_PER_WALK",
                defaults.movie_files,
                4,
            )?,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{name}: expected an integer from 1 to {maximum}")]
pub struct OperationalConcurrencyEnvError {
    name: &'static str,
    maximum: usize,
}

fn bounded_env(
    lookup: &impl Fn(&'static str) -> Result<String, VarError>,
    name: &'static str,
    default: usize,
    maximum: usize,
) -> Result<usize, OperationalConcurrencyEnvError> {
    read_limit(lookup(name), default)
        .filter(|value| *value <= maximum)
        .ok_or(OperationalConcurrencyEnvError { name, maximum })
}

const COPY_ENV: &str = "SCRYER_IMPORT_COPY_WORKERS_PER_VOLUME";
const TRANSFER_ENV: &str = "SCRYER_FILE_TRANSFER_WORKERS_PER_VOLUME";
const FAST_ENV: &str = "SCRYER_IMPORT_FAST_WORKERS_PER_CLIENT";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImportWorkerConfig {
    pub copy_workers_per_volume: usize,
    pub fast_workers_per_client: usize,
}

impl ImportWorkerConfig {
    pub fn from_env() -> Result<Self, OperationalConcurrencyEnvError> {
        static CONFIG: std::sync::OnceLock<
            Result<ImportWorkerConfig, OperationalConcurrencyEnvError>,
        > = std::sync::OnceLock::new();
        *CONFIG.get_or_init(|| Self::from_lookup(env::var))
    }

    fn from_lookup(
        lookup: impl Fn(&'static str) -> Result<String, VarError>,
    ) -> Result<Self, OperationalConcurrencyEnvError> {
        let import_copy = bounded_env(&lookup, COPY_ENV, 2, 8)?;
        let transfer = lookup(TRANSFER_ENV);
        let copy_workers_per_volume = if matches!(transfer, Err(VarError::NotPresent)) {
            import_copy
        } else {
            bounded_env(&|_| transfer.clone(), TRANSFER_ENV, 2, 8)?
        };
        Ok(Self {
            copy_workers_per_volume,
            fast_workers_per_client: bounded_env(&lookup, FAST_ENV, 1, 8)?,
        })
    }
}

const MEDIA_SLOTS_ENV: &str = "SCRYER_MEDIA_ANALYSIS_SLOTS";
const FOREGROUND_RESERVE_ENV: &str = "SCRYER_MEDIA_ANALYSIS_FOREGROUND_RESERVE";

#[derive(Clone, Copy, Debug)]
pub struct MediaAnalysisConfig {
    slots: usize,
    foreground_reserve: usize,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum MediaAnalysisConfigError {
    #[error("{MEDIA_SLOTS_ENV}: expected an integer from 1 to {maximum}")]
    Slots { maximum: usize },
    #[error("{FOREGROUND_RESERVE_ENV}: expected an integer from 0 to {maximum}")]
    ForegroundReserve { maximum: usize },
    #[error("native media analysis was already initialized")]
    AlreadyInitialized,
}

impl MediaAnalysisConfigError {
    pub fn reason(&self) -> &'static str {
        use crate::error_reasons::media;
        match self {
            Self::Slots { .. } => media::ANALYSIS_SLOTS_INVALID,
            Self::ForegroundReserve { .. } => media::ANALYSIS_FOREGROUND_RESERVE_INVALID,
            Self::AlreadyInitialized => media::ANALYSIS_ALREADY_INITIALIZED,
        }
    }
}

impl Default for MediaAnalysisConfig {
    fn default() -> Self {
        Self {
            slots: 4,
            foreground_reserve: 1,
        }
    }
}

impl MediaAnalysisConfig {
    /// Set the process-wide limits at runtime startup, before any native probe.
    pub fn install(self) -> Result<(), MediaAnalysisConfigError> {
        #[cfg(feature = "runtime-media-analysis")]
        crate::media::analyzer::install_native_probe_config(self)?;
        Ok(())
    }

    pub fn from_env() -> Result<Self, MediaAnalysisConfigError> {
        Self::from_lookup(env::var)
    }

    pub(crate) fn from_lookup(
        lookup: impl Fn(&'static str) -> Result<String, VarError>,
    ) -> Result<Self, MediaAnalysisConfigError> {
        let defaults = Self::default();
        let slots = read_limit(lookup(MEDIA_SLOTS_ENV), defaults.slots)
            .filter(|limit| *limit <= Semaphore::MAX_PERMITS)
            .ok_or(MediaAnalysisConfigError::Slots {
                maximum: Semaphore::MAX_PERMITS,
            })?;
        let foreground_reserve =
            read_unsigned(lookup(FOREGROUND_RESERVE_ENV), defaults.foreground_reserve)
                .filter(|reserve| *reserve < slots)
                .ok_or(MediaAnalysisConfigError::ForegroundReserve { maximum: slots - 1 })?;
        Ok(Self {
            slots,
            foreground_reserve,
        })
    }

    #[cfg(any(feature = "runtime-media-analysis", test))]
    pub(crate) fn slots(self) -> usize {
        self.slots
    }

    #[cfg(any(feature = "runtime-media-analysis", test))]
    pub(crate) fn catalog_slots(self) -> usize {
        self.slots - self.foreground_reserve
    }
}

fn read_limit(value: Result<String, VarError>, default: usize) -> Option<usize> {
    read_unsigned(value, default).filter(|limit| *limit > 0)
}

fn read_unsigned(value: Result<String, VarError>, default: usize) -> Option<usize> {
    match value {
        Err(VarError::NotPresent) => Some(default),
        Err(VarError::NotUnicode(_)) => None,
        Ok(raw) => raw.trim().parse().ok(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_scan_env_rejects_limits_outside_their_ranges() {
        for (key, maximum) in [
            ("SCRYER_LIBRARY_SCAN_GLOBAL_TITLE_WALK_CONCURRENCY", 16),
            (
                "SCRYER_LIBRARY_SCAN_MOVIE_TITLE_ANALYSIS_GROUP_CONCURRENCY",
                48,
            ),
            (
                "SCRYER_LIBRARY_SCAN_MOVIE_FILE_ANALYSIS_CONCURRENCY_PER_WALK",
                4,
            ),
        ] {
            for value in ["0".to_string(), (maximum + 1).to_string(), "bad".into()] {
                let result = LibraryScanAnalysisConfig::from_lookup(|name| {
                    if name == key {
                        Ok(value.clone())
                    } else {
                        Err(VarError::NotPresent)
                    }
                });
                assert_eq!(
                    result.unwrap_err(),
                    LibraryScanAnalysisConfigError::Bounded(OperationalConcurrencyEnvError {
                        name: key,
                        maximum,
                    })
                );
            }
        }
    }

    #[test]
    fn import_worker_limits_default_validate_and_respect_transfer_precedence() {
        let defaults = ImportWorkerConfig::from_lookup(|_| Err(VarError::NotPresent)).unwrap();
        assert_eq!(defaults.copy_workers_per_volume, 2);
        assert_eq!(defaults.fast_workers_per_client, 1);

        let configured = ImportWorkerConfig::from_lookup(|name| match name {
            FAST_ENV => Ok("8".into()),
            TRANSFER_ENV => Ok("3".into()),
            COPY_ENV => Ok("7".into()),
            _ => Err(VarError::NotPresent),
        })
        .unwrap();
        assert_eq!(configured.copy_workers_per_volume, 3);
        assert_eq!(configured.fast_workers_per_client, 8);

        let invalid_shadowed_limit = ImportWorkerConfig::from_lookup(|name| match name {
            TRANSFER_ENV => Ok("3".into()),
            COPY_ENV => Ok("0".into()),
            _ => Err(VarError::NotPresent),
        })
        .unwrap_err();
        assert_eq!(
            invalid_shadowed_limit,
            OperationalConcurrencyEnvError {
                name: COPY_ENV,
                maximum: 8
            }
        );

        for key in [FAST_ENV, COPY_ENV, TRANSFER_ENV] {
            let error = ImportWorkerConfig::from_lookup(|name| {
                if name == key {
                    Ok("9".into())
                } else {
                    Err(VarError::NotPresent)
                }
            })
            .unwrap_err();
            assert_eq!(
                error,
                OperationalConcurrencyEnvError {
                    name: key,
                    maximum: 8
                }
            );
        }
    }

    fn media_config(
        slots: Option<&str>,
        reserve: Option<&str>,
    ) -> Result<MediaAnalysisConfig, MediaAnalysisConfigError> {
        MediaAnalysisConfig::from_lookup(|name| {
            match name {
                MEDIA_SLOTS_ENV => slots,
                FOREGROUND_RESERVE_ENV => reserve,
                _ => unreachable!(),
            }
            .map(str::to_owned)
            .ok_or(VarError::NotPresent)
        })
    }

    #[test]
    fn media_analysis_limits_default_to_four_total_and_three_catalog() {
        let limits = media_config(None, None).unwrap();
        assert_eq!(limits.slots(), 4);
        assert_eq!(limits.catalog_slots(), 3);
    }

    #[test]
    fn rejects_invalid_media_analysis_limits() {
        let too_many = (Semaphore::MAX_PERMITS + 1).to_string();
        for invalid in ["0", "-1", "invalid", "", &too_many] {
            assert_eq!(
                media_config(Some(invalid), None).unwrap_err(),
                MediaAnalysisConfigError::Slots {
                    maximum: Semaphore::MAX_PERMITS
                },
            );
        }
        for invalid in ["4", "5", "-1", "invalid", ""] {
            assert_eq!(
                media_config(Some("4"), Some(invalid)).unwrap_err(),
                MediaAnalysisConfigError::ForegroundReserve { maximum: 3 },
            );
        }
        assert_eq!(
            media_config(Some("1"), None).unwrap_err(),
            MediaAnalysisConfigError::ForegroundReserve { maximum: 0 },
        );
        let max = Semaphore::MAX_PERMITS.to_string();
        assert_eq!(
            media_config(Some(&max), Some("0")).unwrap().catalog_slots(),
            Semaphore::MAX_PERMITS
        );
        assert_eq!(
            media_config(Some("1"), Some("0")).unwrap().catalog_slots(),
            1
        );
    }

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
