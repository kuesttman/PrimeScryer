//! Domain types of the six `ps_storage_*` tables.
//!
//! The stored text of every enum is fixed here, in one place: the migration's
//! partial indexes and the queries that use them spell these same values as
//! literals. Text is UTF-8 with no NUL; limits count characters, the JSON
//! limit counts bytes; every integer is an `i64` when bound.

use std::fmt;

use chrono::{DateTime, Utc};

/// Most connections per instance.
pub const MAX_CONNECTIONS: i64 = 10;
/// Longest connection name, in characters.
pub const MAX_CONNECTION_NAME_CHARS: usize = 120;
/// Longest remote object id, in characters.
pub const MAX_REMOTE_ID_CHARS: usize = 256;
/// Length of a path key and of a discrepancy subject key: lowercase hex.
pub const KEY_HEX_CHARS: usize = 64;
/// Length of a provider MD5, in lowercase hex.
pub const MD5_HEX_CHARS: usize = 32;
/// Length of a provider SHA-256, in lowercase hex.
pub const SHA256_HEX_CHARS: usize = 64;
/// Largest `detail_json` of a discrepancy, in bytes.
pub const MAX_DISCREPANCY_DETAIL_BYTES: usize = 2_048;
/// Closed inventory runs kept per binding. An older one leaves only after its
/// objects are purged.
pub const INVENTORY_RUNS_RETAINED_PER_BINDING: i64 = 30;

/// Declares an enum stored as text, with its stored values.
macro_rules! stored_enum {
    (
        $(#[$meta:meta])*
        $name:ident {
            $( $(#[$vmeta:meta])* $variant:ident => $text:literal ),+ $(,)?
        }
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub enum $name {
            $( $(#[$vmeta])* $variant ),+
        }

        impl $name {
            /// Every value, in declaration order.
            pub const ALL: &'static [$name] = &[$($name::$variant),+];

            /// The stored text.
            pub const fn as_str(self) -> &'static str {
                match self {
                    $( $name::$variant => $text ),+
                }
            }

            /// Reads a stored value; `None` for one this build does not know.
            pub fn parse(value: &str) -> Option<Self> {
                match value {
                    $( $text => Some($name::$variant), )+
                    _ => None,
                }
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }
    };
}

stored_enum! {
    /// The service a connection talks to (`ps_storage_connections.provider`).
    StorageProvider {
        /// Google Drive, a personal drive or a shared drive.
        GoogleDrive => "google_drive",
    }
}

stored_enum! {
    /// How a connection authenticates (`auth_kind`).
    StorageAuthKind {
        /// The owner's own consent, with a renewable token.
        OauthUser => "oauth_user",
        /// A service account the owner shared the folder with.
        ServiceAccount => "service_account",
    }
}

stored_enum! {
    /// What a connection may do at the provider (`access_scope`). There is no
    /// value that writes.
    StorageAccessScope {
        /// Reads names, ids, sizes and checksums. Reads no content.
        MetadataRead => "metadata_read",
    }
}

stored_enum! {
    /// Whether a connection can be used (`ps_storage_connections.status`).
    ConnectionStatus {
        /// Created, not verified against the provider yet.
        Pending => "pending",
        /// The last check passed.
        Ready => "ready",
        /// The last check failed; `status_reason` holds the code.
        Attention => "attention",
    }
}

stored_enum! {
    /// How the mount of a library root spells remote names (`name_encoding`).
    NameEncoding {
        /// The mount shows the remote name unchanged.
        Identity => "identity",
    }
}

stored_enum! {
    /// What started an inventory run (`trigger_source`).
    InventoryTrigger {
        /// The operator asked for it.
        Manual => "manual",
        /// The schedule, off by default.
        Schedule => "schedule",
    }
}

stored_enum! {
    /// Life cycle of an inventory run (`ps_storage_inventory_runs.status`).
    ///
    /// A binding has at most one `building` and one `active` run. A run
    /// becomes `active` only when its listing completes, in the transaction
    /// that turns the previous active run into `superseded`.
    InventoryRunStatus {
        /// The listing is in progress or interrupted and resumable.
        Building => "building",
        /// The inventory in use.
        Active => "active",
        /// A newer run replaced it.
        Superseded => "superseded",
        /// The listing failed; `failure_reason` holds the code.
        Failed => "failed",
        /// The operator or a shutdown canceled it.
        Canceled => "canceled",
    }
}

impl InventoryRunStatus {
    /// Whether the run is over and is not the inventory in use. Only then may
    /// its object rows be purged, and only then does it count for retention.
    pub const fn is_closed(self) -> bool {
        matches!(self, Self::Superseded | Self::Failed | Self::Canceled)
    }

    /// Whether a run in this state carries a `failure_reason`.
    pub const fn carries_failure_reason(self) -> bool {
        matches!(self, Self::Failed | Self::Canceled)
    }
}

stored_enum! {
    /// What a remote object is (`ps_storage_objects.kind`).
    RemoteObjectKind {
        /// A folder; `children_listed` says whether the run read it.
        Folder => "folder",
        /// A video file, by the provider's media type.
        Video => "video",
        /// A shortcut to another object. Never followed.
        Shortcut => "shortcut",
        /// Anything else: subtitles, images, documents.
        Other => "other",
    }
}

stored_enum! {
    /// What the comparison could not settle alone
    /// (`ps_storage_discrepancies.kind`).
    DiscrepancyKind {
        /// A remote video no catalog file points at.
        RemoteOnly => "remote_only",
        /// A catalog file with no remote object at its path.
        LocalOnly => "local_only",
        /// Two or more remote objects at the path of one catalog file.
        PathAmbiguous => "path_ambiguous",
        /// One remote object at the path, with another size.
        SizeMismatch => "size_mismatch",
        /// A shortcut where a file was expected.
        Shortcut => "shortcut",
    }
}

stored_enum! {
    /// The owner's decision on a discrepancy (`decision`). None changes a
    /// link, a catalog row or a file.
    DiscrepancyDecision {
        /// Known and expected.
        Explained => "explained",
        /// Not worth acting on.
        Ignored => "ignored",
        /// To be corrected by the owner.
        ToFix => "to_fix",
    }
}

/// A row of `ps_storage_connections`.
#[derive(Clone, PartialEq)]
pub struct StorageConnection {
    /// Id.
    pub id: String,
    /// Operator's name, unique in the instance.
    pub name: String,
    /// The service.
    pub provider: StorageProvider,
    /// How it authenticates.
    pub auth_kind: StorageAuthKind,
    /// What it may do at the provider.
    pub access_scope: StorageAccessScope,
    /// The encrypted credential envelope. Never plain text.
    pub credential_encrypted: Option<String>,
    /// Bumped whenever the credential changes.
    pub credential_revision: i64,
    /// Whether inventories may use it.
    pub enabled: bool,
    /// Outcome of the last check.
    pub status: ConnectionStatus,
    /// Reason code of a connection that needs attention.
    pub status_reason: Option<&'static str>,
    /// When the last check passed.
    pub last_verified_at: Option<DateTime<Utc>>,
    /// Who created it.
    pub created_by_user_id: Option<String>,
    /// Creation time.
    pub created_at: DateTime<Utc>,
    /// Last update time.
    pub updated_at: DateTime<Utc>,
}

impl fmt::Debug for StorageConnection {
    /// Leaves the credential envelope out, so it never reaches a log.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StorageConnection")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("provider", &self.provider)
            .field("auth_kind", &self.auth_kind)
            .field("access_scope", &self.access_scope)
            .field("has_credential", &self.credential_encrypted.is_some())
            .field("credential_revision", &self.credential_revision)
            .field("enabled", &self.enabled)
            .field("status", &self.status)
            .field("status_reason", &self.status_reason)
            .field("last_verified_at", &self.last_verified_at)
            .field("created_by_user_id", &self.created_by_user_id)
            .field("created_at", &self.created_at)
            .field("updated_at", &self.updated_at)
            .finish()
    }
}

/// A row of `ps_storage_root_bindings`: one library root kept in one remote
/// folder.
#[derive(Debug, Clone, PartialEq)]
pub struct RootBinding {
    /// Id.
    pub id: String,
    /// Connection id.
    pub connection_id: String,
    /// The upstream library root. Checked by the application, not by a
    /// foreign key.
    pub library_root_id: String,
    /// The shared drive; `None` outside one.
    pub remote_drive_id: Option<String>,
    /// The remote folder the root is kept in.
    pub remote_folder_id: String,
    /// How the mount spells remote names.
    pub name_encoding: NameEncoding,
    /// Last generation handed out.
    pub last_generation: i64,
    /// Who created it.
    pub created_by_user_id: Option<String>,
    /// Creation time.
    pub created_at: DateTime<Utc>,
    /// Last update time.
    pub updated_at: DateTime<Utc>,
}

/// A row of `ps_storage_inventory_runs`.
#[derive(Debug, Clone, PartialEq)]
pub struct InventoryRun {
    /// Id.
    pub id: String,
    /// Binding id.
    pub binding_id: String,
    /// Generation, from 1. Part of the key of every object the run lists.
    pub generation: i64,
    /// What started it.
    pub trigger: InventoryTrigger,
    /// Life-cycle state.
    pub status: InventoryRunStatus,
    /// Reason code of a failed or canceled run.
    pub failure_reason: Option<&'static str>,
    /// Folders read.
    pub folders_listed: i64,
    /// Objects seen.
    pub objects_seen: i64,
    /// Provider quota spent, in the provider's units.
    pub quota_units: i64,
    /// When the object rows of a closed run were purged.
    pub objects_purged_at: Option<DateTime<Utc>>,
    /// Start time.
    pub started_at: DateTime<Utc>,
    /// When the listing ended, either way.
    pub completed_at: Option<DateTime<Utc>>,
    /// When it became the active inventory.
    pub activated_at: Option<DateTime<Utc>>,
    /// When a newer run replaced it.
    pub superseded_at: Option<DateTime<Utc>>,
}

/// A row of `ps_storage_objects`: one remote object as one generation saw it.
#[derive(Debug, Clone, PartialEq)]
pub struct RemoteObject {
    /// Binding id.
    pub binding_id: String,
    /// Generation of the run that listed it.
    pub generation: i64,
    /// The provider's id.
    pub remote_id: String,
    /// The provider's id of the parent folder.
    pub parent_remote_id: Option<String>,
    /// Name at the provider.
    pub name: String,
    /// Path below the bound folder, with `/` between names.
    pub relative_path: String,
    /// Key of the normalized relative path, in lowercase hex.
    pub path_key: String,
    /// What it is.
    pub kind: RemoteObjectKind,
    /// The provider's media type.
    pub mime_type: Option<String>,
    /// Size in bytes; `None` for a folder or a shortcut.
    pub size_bytes: Option<i64>,
    /// The provider's MD5, in lowercase hex.
    pub md5: Option<String>,
    /// The provider's SHA-256, in lowercase hex.
    pub sha256: Option<String>,
    /// The provider's id of the current content revision.
    pub head_revision_id: Option<String>,
    /// The provider's change counter.
    pub remote_version: Option<i64>,
    /// When the provider says it last changed.
    pub remote_modified_at: Option<DateTime<Utc>>,
    /// Target of a shortcut. Recorded, never followed.
    pub shortcut_target_id: Option<String>,
    /// Whether the run read this folder's children.
    pub children_listed: bool,
}

/// A row of `ps_storage_file_links`: a catalog file tied to the one remote
/// object at its path.
#[derive(Debug, Clone, PartialEq)]
pub struct StorageFileLink {
    /// The upstream media file. Checked by the application, not by a foreign
    /// key.
    pub media_file_id: String,
    /// Binding id.
    pub binding_id: String,
    /// The provider's id.
    pub remote_id: String,
    /// Content revision when the link was verified.
    pub head_revision_id: Option<String>,
    /// Change counter when the link was verified.
    pub remote_version: Option<i64>,
    /// Size in bytes when the link was verified.
    pub size_bytes: i64,
    /// The provider's MD5, in lowercase hex.
    pub md5: Option<String>,
    /// The provider's SHA-256, in lowercase hex.
    pub sha256: Option<String>,
    /// Generation that verified the link.
    pub generation: i64,
    /// When the link was verified.
    pub verified_at: DateTime<Utc>,
}

/// A row of `ps_storage_discrepancies`: a case that waits for the owner.
#[derive(Debug, Clone, PartialEq)]
pub struct StorageDiscrepancy {
    /// Id.
    pub id: String,
    /// Binding id.
    pub binding_id: String,
    /// What the comparison found.
    pub kind: DiscrepancyKind,
    /// Stable key of the case within its binding and kind, in lowercase hex,
    /// so the same case is found again instead of opened twice.
    pub subject_key: String,
    /// The remote object, when the case has one.
    pub remote_id: Option<String>,
    /// The upstream media file, when the case has one.
    pub media_file_id: Option<String>,
    /// Key of the path the case is about.
    pub path_key: Option<String>,
    /// Counts and ids the client shows, as a JSON object.
    pub detail_json: String,
    /// Generation that last saw the case.
    pub generation: i64,
    /// The owner's decision.
    pub decision: Option<DiscrepancyDecision>,
    /// Who decided.
    pub decided_by_user_id: Option<String>,
    /// When it was decided.
    pub decided_at: Option<DateTime<Utc>>,
    /// When a later comparison no longer found the case.
    pub resolved_at: Option<DateTime<Utc>>,
    /// Creation time.
    pub created_at: DateTime<Utc>,
    /// Last update time.
    pub updated_at: DateTime<Utc>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn assert_stored_values(values: &[&str]) {
        let distinct = values.iter().collect::<BTreeSet<_>>();
        assert_eq!(distinct.len(), values.len(), "{values:?}");
        for value in values {
            assert!(
                !value.is_empty()
                    && value
                        .chars()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'),
                "{value}"
            );
        }
    }

    macro_rules! assert_round_trip {
        ($($name:ident),+ $(,)?) => {
            $(
                let values = $name::ALL.iter().map(|value| value.as_str()).collect::<Vec<_>>();
                assert_stored_values(&values);
                for value in $name::ALL {
                    assert_eq!($name::parse(value.as_str()), Some(*value));
                    assert_eq!(value.to_string(), value.as_str());
                }
                assert_eq!($name::parse("not_a_value"), None);
                assert_eq!($name::parse(""), None);
            )+
        };
    }

    #[test]
    fn every_stored_enum_reads_back_its_own_text_and_nothing_else() {
        assert_round_trip!(
            StorageProvider,
            StorageAuthKind,
            StorageAccessScope,
            ConnectionStatus,
            NameEncoding,
            InventoryTrigger,
            InventoryRunStatus,
            RemoteObjectKind,
            DiscrepancyKind,
            DiscrepancyDecision,
        );
    }

    #[test]
    fn stored_values_are_frozen() {
        // Released values are data in installed databases and in the
        // migration's partial indexes. Add a value; never change one.
        assert_eq!(StorageProvider::GoogleDrive.as_str(), "google_drive");
        assert_eq!(StorageAccessScope::MetadataRead.as_str(), "metadata_read");
        assert_eq!(
            InventoryRunStatus::ALL
                .iter()
                .map(|status| status.as_str())
                .collect::<Vec<_>>(),
            ["building", "active", "superseded", "failed", "canceled"]
        );
        assert_eq!(RemoteObjectKind::Folder.as_str(), "folder");
        assert_eq!(
            DiscrepancyKind::ALL
                .iter()
                .map(|kind| kind.as_str())
                .collect::<Vec<_>>(),
            [
                "remote_only",
                "local_only",
                "path_ambiguous",
                "size_mismatch",
                "shortcut"
            ]
        );
    }

    #[test]
    fn only_a_closed_run_may_lose_its_objects() {
        let closed = InventoryRunStatus::ALL
            .iter()
            .filter(|status| status.is_closed())
            .collect::<Vec<_>>();
        assert_eq!(
            closed,
            [
                &InventoryRunStatus::Superseded,
                &InventoryRunStatus::Failed,
                &InventoryRunStatus::Canceled
            ]
        );
        assert!(!InventoryRunStatus::Building.is_closed());
        assert!(!InventoryRunStatus::Active.is_closed());
        for status in InventoryRunStatus::ALL {
            assert!(
                !status.carries_failure_reason() || status.is_closed(),
                "{status}"
            );
        }
        assert!(!InventoryRunStatus::Superseded.carries_failure_reason());
    }

    #[test]
    fn a_connection_never_prints_its_credential() {
        let at = "2026-01-01T00:00:00Z".parse::<DateTime<Utc>>().unwrap();
        let connection = StorageConnection {
            id: "conn-a".into(),
            name: "Conta A".into(),
            provider: StorageProvider::GoogleDrive,
            auth_kind: StorageAuthKind::OauthUser,
            access_scope: StorageAccessScope::MetadataRead,
            credential_encrypted: Some("synthetic-envelope".into()),
            credential_revision: 1,
            enabled: true,
            status: ConnectionStatus::Ready,
            status_reason: None,
            last_verified_at: Some(at),
            created_by_user_id: None,
            created_at: at,
            updated_at: at,
        };
        let printed = format!("{connection:?}");
        assert!(!printed.contains("synthetic-envelope"), "{printed}");
        assert!(printed.contains("has_credential: true"), "{printed}");
    }
}
