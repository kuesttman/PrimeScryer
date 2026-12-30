//! GraphQL types of the Google Drive connections. A credential is accepted on
//! input and never returned.

use async_graphql::{
    Enum, ID, InputValueError, InputValueResult, Scalar, ScalarType, SimpleObject, Value,
};
use chrono::{DateTime, Utc};
use scryer_application::drive_connections::{
    AccountTest, DriveAbilities, DriveAccount, DriveAccountKind, DriveFolder, DriveFolders,
    DriveRoot, DriveRootCapabilities, DriveRootDiagnostic, KeyUploadOutcome, OAuthStart,
    SharedDriveSummary, SharedDrives,
};
use scryer_application::intake::{
    InventoryList,
    archive_scope::{DiscardPath, LibraryDriveBinding, LibraryDriveBindingSummary},
};

use super::Long;

/// How much of a key id identifies it on screen.
const KEY_ID_SHOWN: usize = 8;

/// The configured archive path within a connected shared drive.
#[derive(SimpleObject)]
pub struct IntakeDiscardPathPayload {
    /// The path relative to the shared drive root.
    pub path: String,
    /// The version to pass back when saving the path.
    pub version: Long,
}

impl From<DiscardPath> for IntakeDiscardPathPayload {
    fn from(value: DiscardPath) -> Self {
        Self {
            path: value.path,
            version: Long(value.version),
        }
    }
}

/// Whether a library root has been verified against a shared drive.
#[derive(Clone, Copy, PartialEq, Eq, Enum)]
pub enum IntakeLibraryDriveBindingState {
    /// There is no binding for this library root in the drive.
    Missing,
    /// A sample from the catalog matched files under the bound folder.
    Folder,
    /// The chosen folder is protected by ancestry while the catalog has fewer than two files.
    FolderProtectionOnly,
    /// The catalog sample had no matching files in this drive.
    OutsideDrive,
    /// This root has zero catalog files or one file absent from this drive. Changes to that evidence require a new proof.
    OutsideDriveSparse,
    /// The saved binding needs a new proof before it may authorize writes.
    ReproofRequired,
}

/// The binding of one library root to the selected shared drive.
#[derive(SimpleObject)]
pub struct IntakeLibraryDriveBindingPayload {
    /// The library root ID.
    pub library_root_id: ID,
    /// The library that owns the root.
    pub library_id: ID,
    /// The local root path from the catalog.
    pub path: String,
    /// The chosen Drive folder, when the operator saved one.
    pub folder_id: Option<ID>,
    /// The current verification state.
    pub state: IntakeLibraryDriveBindingState,
    /// The version to pass back when saving, or zero for a missing binding.
    pub version: Long,
    /// Number of sampled files found in the current proof, or null if no files were checked.
    pub matched_sample_count: Option<Long>,
}

impl From<LibraryDriveBinding> for IntakeLibraryDriveBindingPayload {
    fn from(binding: LibraryDriveBinding) -> Self {
        use IntakeLibraryDriveBindingState::*;
        let state = match (
            binding.version,
            binding.verified,
            binding.folder_id.is_some(),
            binding.sparse_count.is_some(),
        ) {
            (0, _, _, _) => Missing,
            (_, false, _, _) => ReproofRequired,
            (_, true, true, false) => Folder,
            (_, true, true, true) => FolderProtectionOnly,
            (_, true, false, false) => OutsideDrive,
            (_, true, false, true) => OutsideDriveSparse,
        };
        Self {
            library_root_id: ID(binding.root_id),
            library_id: ID(binding.library_id),
            path: binding.path,
            folder_id: binding.folder_id.map(ID),
            state,
            version: Long(binding.version),
            matched_sample_count: binding.matched_sample_count.map(Long),
        }
    }
}

/// A page of library roots and their binding states.
#[derive(SimpleObject)]
pub struct IntakeLibraryDriveBindingsPayload {
    /// The library roots in this page, including any without a binding.
    pub items: Vec<IntakeLibraryDriveBindingPayload>,
    /// The cursor for the next page, if there is one.
    pub next_cursor: Option<String>,
    /// Readiness for all library roots on this drive, independent of pagination.
    pub summary: Option<IntakeLibraryDriveBindingSummaryPayload>,
}

impl IntakeLibraryDriveBindingsPayload {
    /// Maps the requested binding page and drive-wide readiness to GraphQL.
    pub fn from_page(
        page: InventoryList<LibraryDriveBinding>,
        summary: Option<LibraryDriveBindingSummary>,
    ) -> Self {
        Self {
            items: page.items.into_iter().map(Into::into).collect(),
            next_cursor: page.next_cursor,
            summary: summary.map(Into::into),
        }
    }
}

/// Binding readiness for all library roots on a connected drive.
#[derive(SimpleObject)]
pub struct IntakeLibraryDriveBindingSummaryPayload {
    /// The number of library roots.
    total: Long,
    /// The number of roots with current binding evidence.
    ready: Long,
    /// The number of roots that still need a binding or a new proof.
    pending: Long,
}

impl From<LibraryDriveBindingSummary> for IntakeLibraryDriveBindingSummaryPayload {
    fn from(summary: LibraryDriveBindingSummary) -> Self {
        Self {
            total: Long(summary.total),
            ready: Long(summary.ready),
            pending: Long(summary.pending),
        }
    }
}

/// How an account is connected.
#[derive(Clone, Copy, PartialEq, Eq, Enum)]
pub enum DriveAccountKindValue {
    /// A service account key file.
    ServiceAccount,
    /// A Google sign-in.
    OauthUser,
}

/// A connected Google account. Its credential is never returned.
#[derive(SimpleObject)]
pub struct DriveAccountPayload {
    /// ID of the stored account.
    pub id: ID,
    /// How the account is connected.
    pub kind: DriveAccountKindValue,
    /// Email address of the account.
    pub email: String,
    /// Google project of the key, when the key file names one.
    pub project_id: Option<String>,
    /// The first characters of the key id.
    pub short_key_id: String,
    /// Whether this is the account the instance uses.
    pub is_primary: bool,
    /// Whether the current credential is authorized for restricted writes.
    pub write_enabled: bool,
    /// Revision to use when changing write access.
    pub write_revision: Long,
    /// Operator who authorized writes for the current credential.
    pub write_enabled_by: Option<ID>,
    /// When writes were authorized for the current credential.
    pub write_enabled_at: Option<DateTime<Utc>>,
    /// When the account was last tested.
    pub last_tested_at: Option<DateTime<Utc>>,
    /// Stable reason code of the last test when it failed.
    pub last_test_reason: Option<String>,
}

impl From<DriveAccount> for DriveAccountPayload {
    fn from(account: DriveAccount) -> Self {
        let grant = account.current_write_grant();
        let (write_enabled, write_enabled_by, write_enabled_at) = (
            grant.is_some(),
            grant.map(|grant| ID(grant.enabled_by.clone())),
            grant.map(|grant| grant.enabled_at),
        );
        Self {
            id: ID(account.id),
            kind: match account.kind {
                DriveAccountKind::ServiceAccount => DriveAccountKindValue::ServiceAccount,
                DriveAccountKind::OauthUser => DriveAccountKindValue::OauthUser,
            },
            email: account.email,
            project_id: account.project_id,
            short_key_id: match account.kind {
                DriveAccountKind::ServiceAccount => {
                    account.key_id.chars().take(KEY_ID_SHOWN).collect()
                }
                DriveAccountKind::OauthUser => String::new(),
            },
            is_primary: account.is_primary,
            write_enabled,
            write_revision: Long(account.write_access.revision),
            write_enabled_by,
            write_enabled_at,
            last_tested_at: account.last_tested_at,
            last_test_reason: account.last_test_reason,
        }
    }
}

/// Provider capabilities of the configured folder for the selected account.
#[derive(SimpleObject)]
pub struct DriveRootCapabilitiesPayload {
    /// Add files and folders to this folder.
    pub can_add_children: bool,
    /// Move children within the shared drive.
    pub can_move_children_within_drive: bool,
    /// Move children outside the shared drive.
    pub can_move_children_out_of_drive: bool,
    /// Rename this folder.
    pub can_rename: bool,
    /// Copy this folder.
    pub can_copy: bool,
    /// Drive reports permanent deletion rights for this folder or its contents.
    /// Null when those rights cannot be determined.
    pub can_delete: Option<bool>,
    /// Stable codes for deletion rights or unavailable shared drive details.
    pub warnings: Vec<String>,
}

impl From<DriveRootCapabilities> for DriveRootCapabilitiesPayload {
    fn from(caps: DriveRootCapabilities) -> Self {
        Self {
            can_add_children: caps.can_add_children,
            can_move_children_within_drive: caps.can_move_children_within_drive,
            can_move_children_out_of_drive: caps.can_move_children_out_of_drive,
            can_rename: caps.can_rename,
            can_copy: caps.can_copy,
            can_delete: caps.can_delete,
            warnings: caps.warnings.into_iter().map(str::to_owned).collect(),
        }
    }
}

/// The result of reading one configured root with the selected account.
#[derive(SimpleObject)]
pub struct DriveRootDiagnosticPayload {
    /// Shared drive of the configured root.
    pub drive_id: ID,
    /// Name of the shared drive.
    pub drive_name: String,
    /// Name of the configured root folder.
    pub folder_name: String,
    /// Folder capabilities when Google returned the root.
    pub capabilities: Option<DriveRootCapabilitiesPayload>,
    /// Stable reason code when the root could not be read.
    pub reason: Option<String>,
}

impl From<DriveRootDiagnostic> for DriveRootDiagnosticPayload {
    fn from(root: DriveRootDiagnostic) -> Self {
        let (capabilities, reason) = match root.access {
            Ok(caps) => (Some(caps.into()), None),
            Err(reason) => (None, Some(reason.to_owned())),
        };
        Self {
            drive_id: ID(root.drive_id),
            drive_name: root.drive_name,
            folder_name: root.folder_name,
            capabilities,
            reason,
        }
    }
}

/// What an account may do in a shared drive or folder.
#[derive(SimpleObject)]
pub struct DriveAbilitiesPayload {
    /// List what is inside.
    pub read: bool,
    /// Add files and folders.
    pub create: bool,
    /// Rename and move items.
    pub rename_and_move: bool,
    /// Send items to the Drive trash.
    pub trash: bool,
    /// Delete items for good, which the instance never needs.
    pub delete_permanently: bool,
}

impl From<DriveAbilities> for DriveAbilitiesPayload {
    fn from(abilities: DriveAbilities) -> Self {
        Self {
            read: abilities.read,
            create: abilities.create,
            rename_and_move: abilities.rename_and_move,
            trash: abilities.trash,
            delete_permanently: abilities.delete_permanently,
        }
    }
}

/// A shared drive the account is a member of.
#[derive(SimpleObject)]
pub struct DriveSharedDrivePayload {
    /// Drive ID.
    pub id: ID,
    /// Drive name.
    pub name: String,
    /// What the account may do there.
    pub abilities: DriveAbilitiesPayload,
}

impl From<SharedDriveSummary> for DriveSharedDrivePayload {
    fn from(drive: SharedDriveSummary) -> Self {
        Self {
            id: ID(drive.id),
            name: drive.name,
            abilities: drive.abilities.into(),
        }
    }
}

/// One page of shared drives.
#[derive(SimpleObject)]
pub struct DriveSharedDrivePagePayload {
    /// The drives of this page.
    pub drives: Vec<DriveSharedDrivePayload>,
    /// Token of the next page, when there is one.
    pub next_page_token: Option<String>,
}

impl From<SharedDrives> for DriveSharedDrivePagePayload {
    fn from(page: SharedDrives) -> Self {
        Self {
            drives: page.drives.into_iter().map(Into::into).collect(),
            next_page_token: page.next_page_token,
        }
    }
}

/// A Drive folder.
#[derive(SimpleObject)]
pub struct DriveFolderPayload {
    /// Folder ID.
    pub id: ID,
    /// Folder name.
    pub name: String,
    /// What the account may do with it.
    pub abilities: DriveAbilitiesPayload,
}

impl From<DriveFolder> for DriveFolderPayload {
    fn from(folder: DriveFolder) -> Self {
        Self {
            id: ID(folder.id),
            name: folder.name,
            abilities: folder.abilities.into(),
        }
    }
}

/// One page of the folders inside a folder.
#[derive(SimpleObject)]
pub struct DriveFolderPagePayload {
    /// The folders of this page.
    pub folders: Vec<DriveFolderPayload>,
    /// Token of the next page, when there is one.
    pub next_page_token: Option<String>,
}

impl From<DriveFolders> for DriveFolderPagePayload {
    fn from(page: DriveFolders) -> Self {
        Self {
            folders: page.folders.into_iter().map(Into::into).collect(),
            next_page_token: page.next_page_token,
        }
    }
}

/// The folder chosen in one shared drive.
#[derive(SimpleObject)]
pub struct DriveRootPayload {
    /// Drive ID.
    pub drive_id: ID,
    /// Drive name when the folder was chosen.
    pub drive_name: String,
    /// ID of the chosen folder.
    pub folder_id: ID,
    /// Folder name when it was chosen.
    pub folder_name: String,
}

impl From<DriveRoot> for DriveRootPayload {
    fn from(root: DriveRoot) -> Self {
        Self {
            drive_id: ID(root.drive_id),
            drive_name: root.drive_name,
            folder_id: ID(root.folder_id),
            folder_name: root.folder_name,
        }
    }
}

/// How one uploaded key file ended.
#[derive(Clone, Copy, PartialEq, Eq, Enum)]
pub enum DriveKeyUploadStatus {
    /// The account was stored.
    Accepted,
    /// This key is already connected.
    Duplicate,
    /// The file was refused.
    Invalid,
}

/// Result for one file of a key upload, in the order sent.
#[derive(SimpleObject)]
pub struct DriveKeyUploadPayload {
    /// Whether the file was stored, repeated or refused.
    pub status: DriveKeyUploadStatus,
    /// ID of the stored account.
    pub account_id: Option<ID>,
    /// Email address, when the file could be read.
    pub email: Option<String>,
    /// Stable reason code when the file was refused.
    pub reason: Option<String>,
}

impl From<KeyUploadOutcome> for DriveKeyUploadPayload {
    fn from(outcome: KeyUploadOutcome) -> Self {
        match outcome {
            KeyUploadOutcome::Accepted { account_id, email } => Self {
                status: DriveKeyUploadStatus::Accepted,
                account_id: Some(ID(account_id)),
                email: Some(email),
                reason: None,
            },
            KeyUploadOutcome::Duplicate { email } => Self {
                status: DriveKeyUploadStatus::Duplicate,
                account_id: None,
                email: Some(email),
                reason: None,
            },
            KeyUploadOutcome::Invalid { reason } => Self {
                status: DriveKeyUploadStatus::Invalid,
                account_id: None,
                email: None,
                reason: Some(reason.to_owned()),
            },
        }
    }
}

/// The result of testing one account.
#[derive(SimpleObject)]
pub struct DriveAccountTestPayload {
    /// Whether Google accepted the account and listed its drives.
    pub passed: bool,
    /// Stable reason code when the test failed.
    pub reason: Option<String>,
    /// The first shared drives of the account.
    pub drives: Vec<DriveSharedDrivePayload>,
    /// Whether the account has more drives than these.
    pub more_drives: bool,
}

impl From<AccountTest> for DriveAccountTestPayload {
    fn from(test: AccountTest) -> Self {
        Self {
            passed: test.reason.is_none(),
            reason: test.reason.map(str::to_owned),
            drives: test.drives.into_iter().map(Into::into).collect(),
            more_drives: test.more_drives,
        }
    }
}

/// The text of a key file, on input only. Any value is accepted here and
/// judged by the operation: a type error from GraphQL would quote what was
/// sent, and that may hold the key.
pub struct DriveKeyFile(Option<String>);

/// The text of a service account JSON key file. Input only.
#[Scalar(name = "DriveKeyFile")]
impl ScalarType for DriveKeyFile {
    fn parse(value: Value) -> InputValueResult<Self> {
        Ok(Self(match value {
            Value::String(text) => Some(text),
            _ => None,
        }))
    }

    fn to_value(&self) -> Value {
        Value::Null
    }
}

impl DriveKeyFile {
    /// The text sent; empty, which no operation accepts, for anything else.
    pub fn into_text(self) -> String {
        self.0.unwrap_or_default()
    }
}

/// A pending Google authorization.
#[derive(SimpleObject)]
pub struct DriveOAuthStartPayload {
    /// ID of the pending authorization, for the return submission.
    pub flow_id: ID,
    /// Google URL to open in the browser.
    pub authorization_url: String,
}

impl From<OAuthStart> for DriveOAuthStartPayload {
    fn from(start: OAuthStart) -> Self {
        Self {
            flow_id: ID(start.flow_id),
            authorization_url: start.authorization_url,
        }
    }
}

/// Sensitive OAuth client JSON or returned URL or code. Input only.
pub struct DriveOAuthSecret(DriveKeyFile);

/// Sensitive OAuth client JSON or returned URL or code. Input only.
#[Scalar(name = "DriveOAuthSecret")]
impl ScalarType for DriveOAuthSecret {
    fn parse(value: Value) -> InputValueResult<Self> {
        DriveKeyFile::parse(value)
            .map(Self)
            .map_err(InputValueError::propagate)
    }

    fn to_value(&self) -> Value {
        Value::Null
    }
}

impl DriveOAuthSecret {
    pub fn into_text(self) -> String {
        self.0.into_text()
    }
}
