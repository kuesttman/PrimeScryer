//! Stable reasons for conditions raised at this infrastructure boundary.

/// database migration check failed; pending PostgreSQL migrations: {}
pub const DATASTORE_DATABASE_MIGRATION_CHECK_FAILED: &str =
    "DATASTORE_DATABASE_MIGRATION_CHECK_FAILED";

/// A migration ledger row no longer matches the released migration of the
/// same version: its checksum, checksum algorithm or description differ.
pub const DATASTORE_MIGRATION_CHECKSUM_MISMATCH: &str = "DATASTORE_MIGRATION_CHECKSUM_MISMATCH";

/// The migration ledger records a version at or below the newest one this
/// build knows that this build does not register.
pub const DATASTORE_MIGRATION_VERSION_UNKNOWN: &str = "DATASTORE_MIGRATION_VERSION_UNKNOWN";

/// The migration ledger records a version newer than any this build knows:
/// the database was migrated by a newer build.
pub const DATASTORE_MIGRATION_VERSION_TOO_NEW: &str = "DATASTORE_MIGRATION_VERSION_TOO_NEW";

/// The migration ledger skips a registered version below the newest one it
/// records, so the applied versions are not a contiguous prefix.
pub const DATASTORE_MIGRATION_LEDGER_GAP: &str = "DATASTORE_MIGRATION_LEDGER_GAP";

/// A migration failed while it was applied; its changes were rolled back.
pub const DATASTORE_MIGRATION_APPLY_FAILED: &str = "DATASTORE_MIGRATION_APPLY_FAILED";

/// A validate-only startup found a missing optional maintenance index.
pub const DATASTORE_MAINTENANCE_INDEX_MISSING: &str = "DATASTORE_MAINTENANCE_INDEX_MISSING";

#[cfg(test)]
const ALL: &[&str] = &[
    DATASTORE_DATABASE_MIGRATION_CHECK_FAILED,
    DATASTORE_MIGRATION_CHECKSUM_MISMATCH,
    DATASTORE_MIGRATION_VERSION_UNKNOWN,
    DATASTORE_MIGRATION_VERSION_TOO_NEW,
    DATASTORE_MIGRATION_LEDGER_GAP,
    DATASTORE_MIGRATION_APPLY_FAILED,
    DATASTORE_MAINTENANCE_INDEX_MISSING,
];

#[cfg(test)]
mod tests {
    #[test]
    fn reason_codes_are_distinct_and_stable_format() {
        let mut seen = std::collections::HashSet::new();
        for code in super::ALL {
            assert!(seen.insert(*code), "duplicate reason: {code}");
            assert!(["DATASTORE_"].iter().any(|prefix| code.starts_with(prefix)));
            assert!(
                code.bytes()
                    .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
            );
        }
    }
}
