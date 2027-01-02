//! PrimeScryer's own schema migration track.
//!
//! The fork never edits the upstream manifest or its SQL. Its schema lives in
//! `crates/scryer/src/db/primescryer/{sqlite,postgres}/NNNN_*.sql`, is
//! registered here with `include_str!`, and is recorded in its own ledger,
//! `ps_schema_migrations`. The track runs right after the upstream runner, on
//! both engines, so upstream migrations always apply first.
//!
//! Rules every migration of this track follows:
//!
//! - It creates and changes only `ps_*` objects. It never alters, drops,
//!   indexes or references an upstream table; no foreign key leaves `ps_*`.
//! - Versions are contiguous from 1. A released migration is immutable: its
//!   version, description and both SQL files feed the checksum stored in the
//!   ledger.
//! - Each version ships one SQL file per engine with the same meaning.
//!
//! A ledger that does not match this build (an unknown version, a version
//! newer than this build, or a changed checksum) stops startup with a reason
//! code. The runner never repairs the ledger and never drops a table.

use std::collections::BTreeSet;

use scryer_application::{AppError, AppResult, RefusalFact};

pub mod postgres;
pub mod sqlite;

#[cfg(test)]
// disk-guard: test, example and build-script code may call the filesystem directly.
#[allow(clippy::disallowed_methods)]
mod tests;

/// The name of this track, carried as the `migrationTrack` fact of every
/// refusal the track raises.
pub const MIGRATION_TRACK: &str = "primescryer";

/// The table that records which migrations of this track are applied.
pub const LEDGER_TABLE: &str = "ps_schema_migrations";

/// Every object this track creates starts with this prefix. The backup
/// catalog owns the constant, so the two never diverge.
pub const OBJECT_PREFIX: &str = scryer_application::PRIMESCRYER_OBJECT_PREFIX;

/// The algorithm named in the ledger's `checksum_algo` column.
pub const CHECKSUM_ALGO: &str = "blake3";

/// Separates the checksum of this track from any other BLAKE3 use. Changing it
/// changes every released checksum, so it never changes.
const CHECKSUM_DOMAIN: &[u8] = b"primescryer-schema-migration-v1\0";

const MIGRATION_TRACK_FACT: &str = "migrationTrack";
const PENDING_MIGRATIONS_FACT: &str = "pendingMigrations";
const MIGRATIONS_FACT: &str = "migrations";
const MISSING_MIGRATIONS_FACT: &str = "missingMigrations";
const MIGRATION_VERSION_FACT: &str = "migrationVersion";

/// One migration of the track, with the SQL of each engine.
#[derive(Clone, Copy, Debug)]
pub struct PsMigration {
    pub version: i64,
    pub description: &'static str,
    pub sqlite: &'static str,
    pub postgres: &'static str,
}

impl PsMigration {
    /// The key used in messages and facts, `ps_NNNN_description`.
    pub fn key(&self) -> String {
        ledger_key(self.version, self.description)
    }

    /// BLAKE3 over a length-prefixed encoding of the version, the description
    /// and both SQL files. The encoding is fixed byte for byte, so the result
    /// does not depend on any serializer.
    pub fn checksum(&self) -> Vec<u8> {
        let mut hasher = blake3::Hasher::new();
        hasher.update(CHECKSUM_DOMAIN);
        hasher.update(&self.version.to_le_bytes());
        for part in [self.description, self.sqlite, self.postgres] {
            hasher.update(&(part.len() as u64).to_le_bytes());
            hasher.update(part.as_bytes());
        }
        hasher.finalize().as_bytes().to_vec()
    }
}

/// Seeds the computed tag definition, including after restoring a pre-0015 bundle.
pub const EPISODE_SEGMENTS_TAG_MIGRATION: PsMigration = PsMigration {
    version: 15,
    description: "episode_segments_tag",
    sqlite: include_str!("../../../scryer/src/db/primescryer/sqlite/0015_episode_segments_tag.sql"),
    postgres: include_str!(
        "../../../scryer/src/db/primescryer/postgres/0015_episode_segments_tag.sql"
    ),
};

/// Seeds the legacy container tag, including after restoring a pre-0031 bundle.
pub const LEGACY_CONTAINER_TAG_MIGRATION: PsMigration = PsMigration {
    version: 31,
    description: "legacy_container_tag",
    sqlite: include_str!("../../../scryer/src/db/primescryer/sqlite/0031_legacy_container_tag.sql"),
    postgres: include_str!(
        "../../../scryer/src/db/primescryer/postgres/0031_legacy_container_tag.sql"
    ),
};

/// Seed both codec definitions, also after restoring an older tag vocabulary.
pub const UNSUPPORTED_CODEC_TAGS_MIGRATION: PsMigration = PsMigration {
    version: 32,
    description: "unsupported_codec_tags",
    sqlite: include_str!(
        "../../../scryer/src/db/primescryer/sqlite/0032_unsupported_codec_tags.sql"
    ),
    postgres: include_str!(
        "../../../scryer/src/db/primescryer/postgres/0032_unsupported_codec_tags.sql"
    ),
};

/// The migrations of this track, in version order. Append only.
pub const PS_MIGRATIONS: &[PsMigration] = &[
    PsMigration {
        version: 1,
        description: "catalog_sources",
        sqlite: include_str!("../../../scryer/src/db/primescryer/sqlite/0001_catalog_sources.sql"),
        postgres: include_str!(
            "../../../scryer/src/db/primescryer/postgres/0001_catalog_sources.sql"
        ),
    },
    PsMigration {
        version: 2,
        description: "assisted_identification",
        sqlite: include_str!(
            "../../../scryer/src/db/primescryer/sqlite/0002_assisted_identification.sql"
        ),
        postgres: include_str!(
            "../../../scryer/src/db/primescryer/postgres/0002_assisted_identification.sql"
        ),
    },
    PsMigration {
        version: 3,
        description: "catalog_offer_downloads",
        sqlite: include_str!(
            "../../../scryer/src/db/primescryer/sqlite/0003_catalog_offer_downloads.sql"
        ),
        postgres: include_str!(
            "../../../scryer/src/db/primescryer/postgres/0003_catalog_offer_downloads.sql"
        ),
    },
    PsMigration {
        version: 4,
        description: "catalog_decision_targets",
        sqlite: include_str!(
            "../../../scryer/src/db/primescryer/sqlite/0004_catalog_decision_targets.sql"
        ),
        postgres: include_str!(
            "../../../scryer/src/db/primescryer/postgres/0004_catalog_decision_targets.sql"
        ),
    },
    PsMigration {
        version: 5,
        description: "catalog_numbering_changes",
        sqlite: include_str!(
            "../../../scryer/src/db/primescryer/sqlite/0005_catalog_numbering_changes.sql"
        ),
        postgres: include_str!(
            "../../../scryer/src/db/primescryer/postgres/0005_catalog_numbering_changes.sql"
        ),
    },
    PsMigration {
        version: 6,
        description: "catalog_decision_episodes",
        sqlite: include_str!(
            "../../../scryer/src/db/primescryer/sqlite/0006_catalog_decision_episodes.sql"
        ),
        postgres: include_str!(
            "../../../scryer/src/db/primescryer/postgres/0006_catalog_decision_episodes.sql"
        ),
    },
    PsMigration {
        version: 7,
        description: "file_journal",
        sqlite: include_str!("../../../scryer/src/db/primescryer/sqlite/0007_file_journal.sql"),
        postgres: include_str!("../../../scryer/src/db/primescryer/postgres/0007_file_journal.sql"),
    },
    PsMigration {
        version: 8,
        description: "drive_connections",
        sqlite: include_str!(
            "../../../scryer/src/db/primescryer/sqlite/0008_drive_connections.sql"
        ),
        postgres: include_str!(
            "../../../scryer/src/db/primescryer/postgres/0008_drive_connections.sql"
        ),
    },
    PsMigration {
        version: 9,
        description: "title_naming_names",
        sqlite: include_str!(
            "../../../scryer/src/db/primescryer/sqlite/0009_title_naming_names.sql"
        ),
        postgres: include_str!(
            "../../../scryer/src/db/primescryer/postgres/0009_title_naming_names.sql"
        ),
    },
    PsMigration {
        version: 10,
        description: "media_file_release",
        sqlite: include_str!(
            "../../../scryer/src/db/primescryer/sqlite/0010_media_file_release.sql"
        ),
        postgres: include_str!(
            "../../../scryer/src/db/primescryer/postgres/0010_media_file_release.sql"
        ),
    },
    PsMigration {
        version: 11,
        description: "file_tags",
        sqlite: include_str!("../../../scryer/src/db/primescryer/sqlite/0011_file_tags.sql"),
        postgres: include_str!("../../../scryer/src/db/primescryer/postgres/0011_file_tags.sql"),
    },
    PsMigration {
        version: 12,
        description: "episode_merges",
        sqlite: include_str!("../../../scryer/src/db/primescryer/sqlite/0012_episode_merges.sql"),
        postgres: include_str!(
            "../../../scryer/src/db/primescryer/postgres/0012_episode_merges.sql"
        ),
    },
    PsMigration {
        version: 13,
        description: "episode_file_segments",
        sqlite: include_str!(
            "../../../scryer/src/db/primescryer/sqlite/0013_episode_file_segments.sql"
        ),
        postgres: include_str!(
            "../../../scryer/src/db/primescryer/postgres/0013_episode_file_segments.sql"
        ),
    },
    PsMigration {
        version: 14,
        description: "episode_segment_recatalog",
        sqlite: include_str!(
            "../../../scryer/src/db/primescryer/sqlite/0014_episode_segment_recatalog.sql"
        ),
        postgres: include_str!(
            "../../../scryer/src/db/primescryer/postgres/0014_episode_segment_recatalog.sql"
        ),
    },
    EPISODE_SEGMENTS_TAG_MIGRATION,
    PsMigration {
        version: 16,
        description: "intake_inventory",
        sqlite: include_str!("../../../scryer/src/db/primescryer/sqlite/0016_intake_inventory.sql"),
        postgres: include_str!(
            "../../../scryer/src/db/primescryer/postgres/0016_intake_inventory.sql"
        ),
    },
    PsMigration {
        version: 17,
        description: "intake_identification",
        sqlite: include_str!(
            "../../../scryer/src/db/primescryer/sqlite/0017_intake_identification.sql"
        ),
        postgres: include_str!(
            "../../../scryer/src/db/primescryer/postgres/0017_intake_identification.sql"
        ),
    },
    PsMigration {
        version: 18,
        description: "acquisition_sources",
        sqlite: include_str!(
            "../../../scryer/src/db/primescryer/sqlite/0018_acquisition_sources.sql"
        ),
        postgres: include_str!(
            "../../../scryer/src/db/primescryer/postgres/0018_acquisition_sources.sql"
        ),
    },
    PsMigration {
        version: 19,
        description: "file_tag_rule_work",
        sqlite: include_str!(
            "../../../scryer/src/db/primescryer/sqlite/0019_file_tag_rule_work.sql"
        ),
        postgres: include_str!(
            "../../../scryer/src/db/primescryer/postgres/0019_file_tag_rule_work.sql"
        ),
    },
    PsMigration {
        version: 20,
        description: "missing_inventory_editorial",
        sqlite: include_str!(
            "../../../scryer/src/db/primescryer/sqlite/0020_missing_inventory_editorial.sql"
        ),
        postgres: include_str!(
            "../../../scryer/src/db/primescryer/postgres/0020_missing_inventory_editorial.sql"
        ),
    },
    PsMigration {
        version: 21,
        description: "acquisition_source_tests",
        sqlite: include_str!(
            "../../../scryer/src/db/primescryer/sqlite/0021_acquisition_source_tests.sql"
        ),
        postgres: include_str!(
            "../../../scryer/src/db/primescryer/postgres/0021_acquisition_source_tests.sql"
        ),
    },
    PsMigration {
        version: 22,
        description: "drive_write_access",
        sqlite: include_str!(
            "../../../scryer/src/db/primescryer/sqlite/0022_drive_write_access.sql"
        ),
        postgres: include_str!(
            "../../../scryer/src/db/primescryer/postgres/0022_drive_write_access.sql"
        ),
    },
    PsMigration {
        version: 23,
        description: "intake_execution_review",
        sqlite: include_str!(
            "../../../scryer/src/db/primescryer/sqlite/0023_intake_execution_review.sql"
        ),
        postgres: include_str!(
            "../../../scryer/src/db/primescryer/postgres/0023_intake_execution_review.sql"
        ),
    },
    PsMigration {
        version: 24,
        description: "intake_drive_journal",
        sqlite: include_str!(
            "../../../scryer/src/db/primescryer/sqlite/0024_intake_drive_journal.sql"
        ),
        postgres: include_str!(
            "../../../scryer/src/db/primescryer/postgres/0024_intake_drive_journal.sql"
        ),
    },
    PsMigration {
        version: 25,
        description: "intake_archive_scope",
        sqlite: include_str!(
            "../../../scryer/src/db/primescryer/sqlite/0025_intake_archive_scope.sql"
        ),
        postgres: include_str!(
            "../../../scryer/src/db/primescryer/postgres/0025_intake_archive_scope.sql"
        ),
    },
    PsMigration {
        version: 26,
        description: "catalog_source_accounts",
        sqlite: include_str!(
            "../../../scryer/src/db/primescryer/sqlite/0026_catalog_source_accounts.sql"
        ),
        postgres: include_str!(
            "../../../scryer/src/db/primescryer/postgres/0026_catalog_source_accounts.sql"
        ),
    },
    PsMigration {
        version: 27,
        description: "catalog_account_checks",
        sqlite: include_str!(
            "../../../scryer/src/db/primescryer/sqlite/0027_catalog_account_checks.sql"
        ),
        postgres: include_str!(
            "../../../scryer/src/db/primescryer/postgres/0027_catalog_account_checks.sql"
        ),
    },
    PsMigration {
        version: 28,
        description: "telegram",
        sqlite: include_str!("../../../scryer/src/db/primescryer/sqlite/0028_telegram.sql"),
        postgres: include_str!("../../../scryer/src/db/primescryer/postgres/0028_telegram.sql"),
    },
    PsMigration {
        version: 29,
        description: "download_services",
        sqlite: include_str!(
            "../../../scryer/src/db/primescryer/sqlite/0029_download_services.sql"
        ),
        postgres: include_str!(
            "../../../scryer/src/db/primescryer/postgres/0029_download_services.sql"
        ),
    },
    PsMigration {
        version: 30,
        description: "catalog_source_files",
        sqlite: include_str!(
            "../../../scryer/src/db/primescryer/sqlite/0030_catalog_source_files.sql"
        ),
        postgres: include_str!(
            "../../../scryer/src/db/primescryer/postgres/0030_catalog_source_files.sql"
        ),
    },
    LEGACY_CONTAINER_TAG_MIGRATION,
    UNSUPPORTED_CODEC_TAGS_MIGRATION,
    PsMigration {
        version: 33,
        description: "telegram_history",
        sqlite: include_str!("../../../scryer/src/db/primescryer/sqlite/0033_telegram_history.sql"),
        postgres: include_str!(
            "../../../scryer/src/db/primescryer/postgres/0033_telegram_history.sql"
        ),
    },
    PsMigration {
        version: 34,
        description: "telegram_comparison",
        sqlite: include_str!(
            "../../../scryer/src/db/primescryer/sqlite/0034_telegram_comparison.sql"
        ),
        postgres: include_str!(
            "../../../scryer/src/db/primescryer/postgres/0034_telegram_comparison.sql"
        ),
    },
    PsMigration {
        version: 35,
        description: "telegram_archive",
        sqlite: include_str!("../../../scryer/src/db/primescryer/sqlite/0035_telegram_archive.sql"),
        postgres: include_str!(
            "../../../scryer/src/db/primescryer/postgres/0035_telegram_archive.sql"
        ),
    },
    PsMigration {
        version: 36,
        description: "manual_primaries",
        sqlite: include_str!("../../../scryer/src/db/primescryer/sqlite/0036_manual_primaries.sql"),
        postgres: include_str!(
            "../../../scryer/src/db/primescryer/postgres/0036_manual_primaries.sql"
        ),
    },
    PsMigration {
        version: 37,
        description: "telegram_item_order",
        sqlite: include_str!(
            "../../../scryer/src/db/primescryer/sqlite/0037_telegram_item_order.sql"
        ),
        postgres: include_str!(
            "../../../scryer/src/db/primescryer/postgres/0037_telegram_item_order.sql"
        ),
    },
    PsMigration {
        version: 38,
        description: "telegram_media_cursors",
        sqlite: include_str!(
            "../../../scryer/src/db/primescryer/sqlite/0038_telegram_media_cursors.sql"
        ),
        postgres: include_str!(
            "../../../scryer/src/db/primescryer/postgres/0038_telegram_media_cursors.sql"
        ),
    },
    PsMigration {
        version: 39,
        description: "operations_limits",
        sqlite: include_str!(
            "../../../scryer/src/db/primescryer/sqlite/0039_operations_limits.sql"
        ),
        postgres: include_str!(
            "../../../scryer/src/db/primescryer/postgres/0039_operations_limits.sql"
        ),
    },
    PsMigration {
        version: 40,
        description: "agent",
        sqlite: include_str!("../../../scryer/src/db/primescryer/sqlite/0040_agent.sql"),
        postgres: include_str!("../../../scryer/src/db/primescryer/postgres/0040_agent.sql"),
    },
    PsMigration {
        version: 41,
        description: "source_list",
        sqlite: include_str!("../../../scryer/src/db/primescryer/sqlite/0041_source_list.sql"),
        postgres: include_str!("../../../scryer/src/db/primescryer/postgres/0041_source_list.sql"),
    },
    PsMigration {
        version: 42,
        description: "missing_offers",
        sqlite: include_str!("../../../scryer/src/db/primescryer/sqlite/0042_missing_offers.sql"),
        postgres: include_str!(
            "../../../scryer/src/db/primescryer/postgres/0042_missing_offers.sql"
        ),
    },
];

/// One row of `ps_schema_migrations`.
#[derive(Clone, Debug)]
pub(crate) struct LedgerRow {
    pub(crate) version: i64,
    pub(crate) description: String,
    pub(crate) checksum: Vec<u8>,
    pub(crate) checksum_algo: String,
}

fn ledger_key(version: i64, description: &str) -> String {
    format!("{OBJECT_PREFIX}{version:04}_{description}")
}

/// Checks the shape of a registry: versions contiguous from 1 and a
/// description made of lowercase letters, digits and underscores. A failure is
/// a defect of this build, not of the database.
pub(crate) fn validate_registry(registry: &[PsMigration]) -> AppResult<()> {
    for (index, migration) in registry.iter().enumerate() {
        let expected = index as i64 + 1;
        if migration.version != expected {
            return Err(AppError::Repository(format!(
                "PrimeScryer migration registry must be contiguous from 1: expected version {expected}, found {}",
                migration.version
            )));
        }
        if migration.description.is_empty()
            || !migration
                .description
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
        {
            return Err(AppError::Repository(format!(
                "PrimeScryer migration {} needs a snake_case description",
                migration.version
            )));
        }
    }
    Ok(())
}

/// Compares the ledger with the registry. Any row that the registry does not
/// explain stops the run, and so does a gap: the applied versions must be a
/// contiguous prefix of the registry. Nothing is changed.
pub(crate) fn validate_ledger(applied: &[LedgerRow], registry: &[PsMigration]) -> AppResult<()> {
    let max_version = registry.last().map_or(0, |migration| migration.version);
    let mut mismatched = Vec::new();
    let mut unknown = Vec::new();
    let mut too_new = Vec::new();

    for row in applied {
        let key = ledger_key(row.version, &row.description);
        // The registry is contiguous from 1, so a version maps to its index.
        let registered = row
            .version
            .checked_sub(1)
            .and_then(|index| usize::try_from(index).ok())
            .and_then(|index| registry.get(index))
            .filter(|migration| migration.version == row.version);
        match registered {
            None if row.version > max_version => too_new.push(key),
            None => unknown.push(key),
            Some(migration) => {
                if row.checksum_algo != CHECKSUM_ALGO
                    || row.description != migration.description
                    || row.checksum != migration.checksum()
                {
                    mismatched.push(key);
                }
            }
        }
    }

    let mut problems = Vec::new();
    if !mismatched.is_empty() {
        problems.push(format!(
            "ledger rows differ from the released migrations: {}",
            mismatched.join(", ")
        ));
    }
    if !unknown.is_empty() {
        problems.push(format!("unsupported migrations: {}", unknown.join(", ")));
    }
    if !too_new.is_empty() {
        problems.push(format!(
            "migrations newer than supported ({max_version}): {}",
            too_new.join(", ")
        ));
    }
    let (reason, keys) = if !mismatched.is_empty() {
        (
            crate::error_reasons::DATASTORE_MIGRATION_CHECKSUM_MISMATCH,
            mismatched,
        )
    } else if !unknown.is_empty() {
        (
            crate::error_reasons::DATASTORE_MIGRATION_VERSION_UNKNOWN,
            unknown,
        )
    } else if !too_new.is_empty() {
        (
            crate::error_reasons::DATASTORE_MIGRATION_VERSION_TOO_NEW,
            too_new,
        )
    } else {
        return validate_contiguous(applied, registry);
    };

    Err(AppError::RepositoryFailedWithFacts {
        message: format!(
            "PrimeScryer migration ledger does not match this build; {}. Update PrimeScryer or restore a compatible database snapshot.",
            problems.join("; ")
        ),
        reason,
        facts: vec![
            RefusalFact::new(MIGRATION_TRACK_FACT, MIGRATION_TRACK),
            RefusalFact::list(MIGRATIONS_FACT, keys),
        ],
    })
}

/// Every row is a registered version here. A registered version below the
/// newest applied one that the ledger lacks would run after its successors,
/// so the run stops instead.
fn validate_contiguous(applied: &[LedgerRow], registry: &[PsMigration]) -> AppResult<()> {
    let applied_versions = applied
        .iter()
        .map(|row| row.version)
        .collect::<BTreeSet<_>>();
    let Some(newest) = applied_versions.last().copied() else {
        return Ok(());
    };
    let missing = registry
        .iter()
        .filter(|migration| {
            migration.version < newest && !applied_versions.contains(&migration.version)
        })
        .map(PsMigration::key)
        .collect::<Vec<_>>();
    if missing.is_empty() {
        return Ok(());
    }
    Err(AppError::RepositoryFailedWithFacts {
        message: format!(
            "PrimeScryer migration ledger skips migrations older than the newest one it records: {}. Restore a compatible database snapshot.",
            missing.join(", ")
        ),
        reason: crate::error_reasons::DATASTORE_MIGRATION_LEDGER_GAP,
        facts: vec![
            RefusalFact::new(MIGRATION_TRACK_FACT, MIGRATION_TRACK),
            RefusalFact::list(MISSING_MIGRATIONS_FACT, missing),
        ],
    })
}

/// The registered migrations the ledger does not list, in version order.
pub(crate) fn pending_migrations<'a>(
    applied: &[LedgerRow],
    registry: &'a [PsMigration],
) -> Vec<&'a PsMigration> {
    let applied_versions = applied
        .iter()
        .map(|row| row.version)
        .collect::<BTreeSet<_>>();
    registry
        .iter()
        .filter(|migration| !applied_versions.contains(&migration.version))
        .collect()
}

/// The refusal `ValidateOnly` raises while migrations of this track are
/// pending. Same condition as the upstream runner, so the same reason; the
/// track travels as its own fact.
pub(crate) fn pending_refusal(pending: &[&PsMigration]) -> AppError {
    let keys = pending
        .iter()
        .map(|migration| migration.key())
        .collect::<Vec<_>>();
    AppError::validation_refused_with_facts(
        crate::error_reasons::DATASTORE_DATABASE_MIGRATION_CHECK_FAILED,
        format!(
            "database migration check failed; pending PrimeScryer migrations: {}",
            keys.join(", ")
        ),
        vec![
            RefusalFact::new(MIGRATION_TRACK_FACT, MIGRATION_TRACK),
            RefusalFact::list(PENDING_MIGRATIONS_FACT, keys),
        ],
    )
}

/// A failure while one migration ran, committed or wrote its ledger row.
pub(crate) fn apply_error(migration: &PsMigration, error: impl std::fmt::Display) -> AppError {
    AppError::RepositoryFailedWithFacts {
        message: format!(
            "failed to apply PrimeScryer migration {}: {error}",
            migration.key()
        ),
        reason: crate::error_reasons::DATASTORE_MIGRATION_APPLY_FAILED,
        facts: vec![
            RefusalFact::new(MIGRATION_TRACK_FACT, MIGRATION_TRACK),
            RefusalFact::new(MIGRATION_VERSION_FACT, migration.version.to_string()),
            RefusalFact::list(MIGRATIONS_FACT, vec![migration.key()]),
        ],
    }
}

/// Execution time in nanoseconds, as the upstream ledger records it.
pub(crate) fn elapsed_nanos(start: std::time::Instant) -> i64 {
    start.elapsed().as_nanos().min(i64::MAX as u128) as i64
}
