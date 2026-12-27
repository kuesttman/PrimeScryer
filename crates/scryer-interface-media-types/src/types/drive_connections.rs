//! GraphQL types of the Google Drive connections. A credential is accepted on
//! input and never returned.

use async_graphql::{
    Enum, ID, InputValueError, InputValueResult, Scalar, ScalarType, SimpleObject, Value,
};
use chrono::{DateTime, Utc};
use scryer_application::drive_connections::{
    AccountTest, DriveAbilities, DriveAccount, DriveAccountKind, DriveFolder, DriveFolders,
    DriveRoot, KeyUploadOutcome, OAuthStart, SharedDriveSummary, SharedDrives,
};

/// How much of a key id identifies it on screen.
const KEY_ID_SHOWN: usize = 8;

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
    /// When the account was last tested.
    pub last_tested_at: Option<DateTime<Utc>>,
    /// Stable reason code of the last test when it failed.
    pub last_test_reason: Option<String>,
}

impl From<DriveAccount> for DriveAccountPayload {
    fn from(account: DriveAccount) -> Self {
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
            last_tested_at: account.last_tested_at,
            last_test_reason: account.last_test_reason,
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
