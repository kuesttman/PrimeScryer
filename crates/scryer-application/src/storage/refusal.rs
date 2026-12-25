//! Stable names for the conditions a storage connection, a root binding, an
//! inventory run or a discrepancy decision is refused or closed on.
//!
//! Each refusal travels beside the English sentence as `extensions.reason` on
//! a `VALIDATION_ERROR`, so a client can say the same thing in its own
//! language instead of showing or matching the sentence. A name states the
//! condition, never the wording, and is API once released: reword a sentence
//! freely, but do not rename or reuse its reason.
//!
//! Two subsets are also stored, as a code in its own column and never as a
//! sentence:
//! - [`CONNECTION_ATTENTION`] are the `status_reason` of a connection whose
//!   status is `attention`;
//! - [`RUN_FAILURES`] are the `failure_reason` of an inventory run that
//!   closed as `failed` or `canceled`.

use crate::{AppError, RefusalFact};

// Connections.

/// The connection name is missing or blank.
pub const CONNECTION_NAME_REQUIRED: &str = "STORAGE_CONNECTION_NAME_REQUIRED";
/// The connection name is longer than 120 characters or carries a control
/// character.
pub const CONNECTION_NAME_INVALID: &str = "STORAGE_CONNECTION_NAME_INVALID";
/// Another connection already has this name.
pub const CONNECTION_NAME_TAKEN: &str = "STORAGE_CONNECTION_NAME_TAKEN";
/// The instance already has the most connections it may keep.
pub const CONNECTION_LIMIT_REACHED: &str = "STORAGE_CONNECTION_LIMIT_REACHED";
/// No connection has this id.
pub const CONNECTION_NOT_FOUND: &str = "STORAGE_CONNECTION_NOT_FOUND";
/// A library root is still bound through the connection.
pub const CONNECTION_IN_USE: &str = "STORAGE_CONNECTION_IN_USE";
/// The connection is disabled or has not passed its check yet.
pub const CONNECTION_NOT_READY: &str = "STORAGE_CONNECTION_NOT_READY";
/// The provider refused the credential, also after one renewal.
pub const CONNECTION_UNAUTHORIZED: &str = "STORAGE_CONNECTION_UNAUTHORIZED";
/// No encryption key is loaded to store or open the credential. A credential
/// is never stored in plain text.
pub const ENCRYPTION_KEY_REQUIRED: &str = "STORAGE_ENCRYPTION_KEY_REQUIRED";
/// The key is present, but the stored credential does not open with it.
pub const CREDENTIAL_UNREADABLE: &str = "STORAGE_CREDENTIAL_UNREADABLE";
/// This build has no client for the provider.
pub const PROVIDER_UNSUPPORTED: &str = "STORAGE_PROVIDER_UNSUPPORTED";

// Root bindings.

/// No binding has this id.
pub const BINDING_NOT_FOUND: &str = "STORAGE_BINDING_NOT_FOUND";
/// No library root has this id.
pub const LIBRARY_ROOT_NOT_FOUND: &str = "STORAGE_LIBRARY_ROOT_NOT_FOUND";
/// The library root is already bound to a remote folder.
pub const LIBRARY_ROOT_ALREADY_BOUND: &str = "STORAGE_LIBRARY_ROOT_ALREADY_BOUND";
/// The remote folder does not exist or the connection cannot see it.
pub const FOLDER_NOT_FOUND: &str = "STORAGE_FOLDER_NOT_FOUND";
/// The remote object of the binding is not a folder.
pub const FOLDER_NOT_A_FOLDER: &str = "STORAGE_FOLDER_NOT_A_FOLDER";

// Inventory runs.

/// The binding already has an inventory run in progress.
pub const INVENTORY_ALREADY_RUNNING: &str = "STORAGE_INVENTORY_ALREADY_RUNNING";
/// The provider said a listing was incomplete. A partial inventory never
/// becomes the active one.
pub const INVENTORY_INCOMPLETE: &str = "STORAGE_INVENTORY_INCOMPLETE";
/// The run was canceled before it finished.
pub const INVENTORY_CANCELED: &str = "STORAGE_INVENTORY_CANCELED";
/// The provider's quota stayed exhausted past the run's retry budget.
pub const QUOTA_EXHAUSTED: &str = "STORAGE_QUOTA_EXHAUSTED";
/// The provider did not answer or answered with a server failure.
pub const PROVIDER_UNAVAILABLE: &str = "STORAGE_PROVIDER_UNAVAILABLE";
/// The provider's answer could not be read as the documented response.
pub const PROVIDER_RESPONSE_INVALID: &str = "STORAGE_PROVIDER_RESPONSE_INVALID";

// Discrepancies.

/// No discrepancy has this id.
pub const DISCREPANCY_NOT_FOUND: &str = "STORAGE_DISCREPANCY_NOT_FOUND";
/// The decision is not one a discrepancy accepts.
pub const DISCREPANCY_DECISION_INVALID: &str = "STORAGE_DISCREPANCY_DECISION_INVALID";

/// Every storage reason, for the test that keeps them distinct and for a
/// client that wants the whole vocabulary.
pub const ALL: &[&str] = &[
    CONNECTION_NAME_REQUIRED,
    CONNECTION_NAME_INVALID,
    CONNECTION_NAME_TAKEN,
    CONNECTION_LIMIT_REACHED,
    CONNECTION_NOT_FOUND,
    CONNECTION_IN_USE,
    CONNECTION_NOT_READY,
    CONNECTION_UNAUTHORIZED,
    ENCRYPTION_KEY_REQUIRED,
    CREDENTIAL_UNREADABLE,
    PROVIDER_UNSUPPORTED,
    BINDING_NOT_FOUND,
    LIBRARY_ROOT_NOT_FOUND,
    LIBRARY_ROOT_ALREADY_BOUND,
    FOLDER_NOT_FOUND,
    FOLDER_NOT_A_FOLDER,
    INVENTORY_ALREADY_RUNNING,
    INVENTORY_INCOMPLETE,
    INVENTORY_CANCELED,
    QUOTA_EXHAUSTED,
    PROVIDER_UNAVAILABLE,
    PROVIDER_RESPONSE_INVALID,
    DISCREPANCY_NOT_FOUND,
    DISCREPANCY_DECISION_INVALID,
];

/// The `status_reason` values of a connection whose status is `attention`.
pub const CONNECTION_ATTENTION: &[&str] = &[
    CONNECTION_UNAUTHORIZED,
    ENCRYPTION_KEY_REQUIRED,
    CREDENTIAL_UNREADABLE,
    PROVIDER_UNSUPPORTED,
];

/// The `failure_reason` values of an inventory run that closed as `failed`
/// or `canceled`.
pub const RUN_FAILURES: &[&str] = &[
    CONNECTION_NOT_READY,
    CONNECTION_UNAUTHORIZED,
    ENCRYPTION_KEY_REQUIRED,
    CREDENTIAL_UNREADABLE,
    PROVIDER_UNSUPPORTED,
    FOLDER_NOT_FOUND,
    FOLDER_NOT_A_FOLDER,
    INVENTORY_INCOMPLETE,
    INVENTORY_CANCELED,
    QUOTA_EXHAUSTED,
    PROVIDER_UNAVAILABLE,
    PROVIDER_RESPONSE_INVALID,
];

/// The reason a stored code names; `None` for text this build does not know,
/// which is shown as unknown rather than interpreted.
pub fn known_reason(stored: &str) -> Option<&'static str> {
    ALL.iter().copied().find(|reason| *reason == stored)
}

/// A storage validation failure naming `reason`, with its fixed sentence.
pub fn refused(reason: &'static str) -> AppError {
    AppError::validation_refused(reason, describe(reason))
}

/// Like [`refused`], with the values a client needs beside the sentence.
pub fn refused_with_facts(reason: &'static str, facts: Vec<RefusalFact>) -> AppError {
    AppError::validation_refused_with_facts(reason, describe(reason), facts)
}

/// The fixed English sentence for a reason. It names the condition and never
/// repeats input, a remote name or a credential.
pub fn describe(reason: &str) -> &'static str {
    match reason {
        CONNECTION_NAME_REQUIRED => "the storage connection needs a name",
        CONNECTION_NAME_INVALID => {
            "the storage connection name is too long or contains a control character"
        }
        CONNECTION_NAME_TAKEN => "another storage connection already has this name",
        CONNECTION_LIMIT_REACHED => {
            "the instance already has the most storage connections it keeps"
        }
        CONNECTION_NOT_FOUND => "the storage connection does not exist",
        CONNECTION_IN_USE => "a library root is still bound through this storage connection",
        CONNECTION_NOT_READY => "the storage connection is disabled or not verified yet",
        CONNECTION_UNAUTHORIZED => "the storage provider refused the connection's credential",
        ENCRYPTION_KEY_REQUIRED => {
            "an encryption key is required to keep a storage connection's credential"
        }
        CREDENTIAL_UNREADABLE => {
            "the stored storage credential does not open with the current encryption key"
        }
        PROVIDER_UNSUPPORTED => "this build has no client for the storage provider",
        BINDING_NOT_FOUND => "the storage binding does not exist",
        LIBRARY_ROOT_NOT_FOUND => "the library root does not exist",
        LIBRARY_ROOT_ALREADY_BOUND => "the library root is already bound to a remote folder",
        FOLDER_NOT_FOUND => "the remote folder does not exist or is not visible to the connection",
        FOLDER_NOT_A_FOLDER => "the remote object of the binding is not a folder",
        INVENTORY_ALREADY_RUNNING => "an inventory of this binding is already running",
        INVENTORY_INCOMPLETE => "the storage provider returned an incomplete listing",
        INVENTORY_CANCELED => "the inventory was canceled before it finished",
        QUOTA_EXHAUSTED => "the storage provider's quota stayed exhausted",
        PROVIDER_UNAVAILABLE => "the storage provider did not answer",
        PROVIDER_RESPONSE_INVALID => "the storage provider's answer could not be read",
        DISCREPANCY_NOT_FOUND => "the storage discrepancy does not exist",
        DISCREPANCY_DECISION_INVALID => "the decision is not one a storage discrepancy accepts",
        _ => "the storage request was refused",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn every_reason_is_a_distinct_area_name_in_screaming_snake() {
        let distinct = ALL.iter().collect::<BTreeSet<_>>();
        assert_eq!(distinct.len(), ALL.len(), "a reason is listed twice");
        for reason in ALL {
            assert!(reason.starts_with("STORAGE_"), "{reason}");
            assert!(
                reason
                    .chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_'),
                "{reason}"
            );
            assert!(!reason.ends_with('_') && !reason.contains("__"), "{reason}");
        }
    }

    #[test]
    fn every_stored_subset_is_listed_in_all() {
        for subset in [CONNECTION_ATTENTION, RUN_FAILURES] {
            let distinct = subset.iter().collect::<BTreeSet<_>>();
            assert_eq!(distinct.len(), subset.len());
            for reason in subset {
                assert!(ALL.contains(reason), "{reason}");
            }
        }
    }

    #[test]
    fn every_reason_has_its_own_sentence() {
        let fallback = describe("NOT_A_REASON");
        let mut sentences = BTreeSet::new();
        for reason in ALL {
            let sentence = describe(reason);
            assert_ne!(sentence, fallback, "{reason}");
            assert!(sentences.insert(sentence), "{reason} shares a sentence");
        }
    }

    #[test]
    fn a_stored_code_is_read_back_only_when_this_build_knows_it() {
        for reason in ALL {
            assert_eq!(known_reason(reason), Some(*reason));
        }
        assert_eq!(known_reason("STORAGE_NOT_A_REASON"), None);
        assert_eq!(known_reason(describe(FOLDER_NOT_FOUND)), None);
    }

    #[test]
    fn a_refusal_is_a_coded_validation_failure_with_its_facts() {
        let error = refused(CONNECTION_NAME_TAKEN);
        assert_eq!(error.validation_reason(), Some(CONNECTION_NAME_TAKEN));
        assert!(error.refusal_facts().is_empty());

        let error = refused_with_facts(
            CONNECTION_LIMIT_REACHED,
            vec![RefusalFact::new("limit", "10")],
        );
        assert_eq!(error.validation_reason(), Some(CONNECTION_LIMIT_REACHED));
        assert_eq!(error.refusal_facts().len(), 1);
        assert_eq!(error.refusal_facts()[0].key, "limit");
    }
}
