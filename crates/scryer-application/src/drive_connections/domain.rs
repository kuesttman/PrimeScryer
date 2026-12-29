//! What is stored and shown about Google Drive connections.

use std::fmt;

use chrono::{DateTime, Utc};

/// The most accounts an instance keeps.
pub const MAX_ACCOUNTS: usize = 100;
/// The most key files accepted in one upload.
pub const MAX_UPLOAD_FILES: usize = 20;
/// A key file is about 2.5 KiB.
pub const MAX_KEY_FILE_BYTES: usize = 64 * 1024;
/// The most shared drives with a chosen folder.
pub const MAX_ROOTS: usize = 50;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DriveAccountKind {
    ServiceAccount,
    /// A Google sign-in.
    OauthUser,
}

impl DriveAccountKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ServiceAccount => "service_account",
            Self::OauthUser => "oauth_user",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "service_account" => Some(Self::ServiceAccount),
            "oauth_user" => Some(Self::OauthUser),
            _ => None,
        }
    }
}

/// A stored account, without its credential.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DriveAccount {
    pub id: String,
    pub kind: DriveAccountKind,
    pub email: String,
    pub project_id: Option<String>,
    pub key_id: String,
    /// Starts at 1 and grows with each replaced key.
    pub credential_revision: i64,
    pub write_access: DriveWriteAccess,
    pub is_primary: bool,
    pub last_tested_at: Option<DateTime<Utc>>,
    /// The code the last test failed with; `None` when it passed.
    pub last_test_reason: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Local approval, versioned independently of the credential.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DriveWriteAccess {
    pub revision: i64,
    pub grant: Option<DriveWriteGrant>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DriveWriteGrant {
    pub credential_revision: i64,
    pub enabled_by: String,
    pub enabled_at: DateTime<Utc>,
}

impl DriveAccount {
    pub fn current_write_grant(&self) -> Option<&DriveWriteGrant> {
        self.write_access
            .grant
            .as_ref()
            .filter(|grant| grant.credential_revision == self.credential_revision)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DriveRootCapabilities {
    pub can_add_children: bool,
    pub can_move_children_within_drive: bool,
    pub can_move_children_out_of_drive: bool,
    pub can_rename: bool,
    pub can_copy: bool,
    pub can_delete: Option<bool>,
    pub warnings: Vec<&'static str>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DriveRootDiagnostic {
    pub drive_id: String,
    pub drive_name: String,
    pub folder_name: String,
    pub access: Result<DriveRootCapabilities, &'static str>,
}

/// A credential in clear. No `Display`, and `Debug` shows nothing.
#[derive(Clone)]
pub struct SecretText(String);

impl SecretText {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SecretText {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("SecretText")
    }
}

/// A credential sealed with the instance key.
#[derive(Clone, PartialEq, Eq)]
pub struct SealedSecret(String);

impl SealedSecret {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn stored(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SealedSecret {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("SealedSecret")
    }
}

/// The credential of one stored account, as one revision of it.
#[derive(Clone, Debug)]
pub struct DriveCredential {
    pub account_id: String,
    pub kind: DriveAccountKind,
    pub revision: i64,
    pub key: SecretText,
}

/// What a key file says, reduced to what is kept.
#[derive(Clone, Debug)]
pub struct ParsedKey {
    pub email: String,
    pub project_id: Option<String>,
    pub key_id: String,
    pub secret: SecretText,
}

/// What an account may do in a shared drive or folder.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DriveAbilities {
    pub read: bool,
    pub create: bool,
    pub rename_and_move: bool,
    pub trash: bool,
    pub delete_permanently: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SharedDriveSummary {
    pub id: String,
    pub name: String,
    pub abilities: DriveAbilities,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SharedDrives {
    pub drives: Vec<SharedDriveSummary>,
    pub next_page_token: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DriveFolder {
    pub id: String,
    pub name: String,
    /// `None` outside a shared drive.
    pub drive_id: Option<String>,
    pub abilities: DriveAbilities,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DriveFolders {
    pub folders: Vec<DriveFolder>,
    pub next_page_token: Option<String>,
}

/// The folder chosen in one shared drive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DriveRoot {
    pub drive_id: String,
    pub drive_name: String,
    pub folder_id: String,
    pub folder_name: String,
}

/// How one uploaded file ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeyUploadOutcome {
    Accepted { account_id: String, email: String },
    Duplicate { email: String },
    Invalid { reason: &'static str },
}

/// The result of testing one account. A failed test carries its code.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountTest {
    pub reason: Option<&'static str>,
    pub drives: Vec<SharedDriveSummary>,
    /// The account is a member of more drives than these.
    pub more_drives: bool,
}

/// The two public values needed to continue authorization.
pub struct OAuthStart {
    pub flow_id: String,
    pub authorization_url: String,
}

impl fmt::Debug for OAuthStart {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("OAuthStart").finish_non_exhaustive()
    }
}
