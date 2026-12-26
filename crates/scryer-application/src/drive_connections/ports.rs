//! What the service needs from storage, the instance key and Google.

use async_trait::async_trait;
use chrono::{DateTime, Utc};

use super::domain::{
    DriveAccount, DriveFolder, DriveFolders, DriveRoot, ParsedKey, SealedSecret, SecretText,
    SharedDrives,
};
use crate::AppResult;

/// A refusal carried by its code.
pub type DriveResult<T> = Result<T, &'static str>;

#[derive(Clone, Debug)]
pub struct NewDriveAccount {
    pub account: DriveAccount,
    pub secret: SealedSecret,
    pub created_by_user_id: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccountWrite {
    Done,
    NotFound,
    /// The same key of the same account is already stored.
    Duplicate,
    LimitReached,
}

#[async_trait]
pub trait DriveRepository: Send + Sync {
    /// At most [`super::domain::MAX_ACCOUNTS`], oldest first.
    async fn list_accounts(&self) -> AppResult<Vec<DriveAccount>>;
    async fn account_secret(&self, id: &str) -> AppResult<Option<(DriveAccount, SealedSecret)>>;
    async fn primary_secret(&self) -> AppResult<Option<(DriveAccount, SealedSecret)>>;
    /// Inserts in one transaction, one outcome per account. The first account
    /// stored while there is no primary one becomes it.
    async fn insert_accounts(&self, accounts: Vec<NewDriveAccount>)
    -> AppResult<Vec<AccountWrite>>;
    async fn replace_key(
        &self,
        id: &str,
        key_id: &str,
        project_id: Option<&str>,
        secret: &SealedSecret,
        now: DateTime<Utc>,
    ) -> AppResult<AccountWrite>;
    async fn set_primary(&self, id: &str, now: DateTime<Utc>) -> AppResult<AccountWrite>;
    /// Removes the stored credential. Removing the primary account promotes
    /// the oldest one left.
    async fn remove_account(&self, id: &str) -> AppResult<AccountWrite>;
    async fn record_test(&self, id: &str, at: DateTime<Utc>, reason: Option<&str>)
    -> AppResult<()>;
    async fn list_roots(&self) -> AppResult<Vec<DriveRoot>>;
    /// Adds or replaces the root of a drive.
    async fn save_root(&self, root: DriveRoot, now: DateTime<Utc>) -> AppResult<AccountWrite>;
    async fn remove_root(&self, drive_id: &str) -> AppResult<()>;
}

/// Seals credentials with the instance key; refuses without one.
pub trait DriveSecretCipher: Send + Sync {
    fn seal(&self, secret: &SecretText) -> DriveResult<SealedSecret>;
    fn open(&self, secret: &SealedSecret) -> DriveResult<SecretText>;
}

/// Google, read only.
#[async_trait]
pub trait DriveGateway: Send + Sync {
    fn parse_key(&self, key_file: &str) -> DriveResult<ParsedKey>;
    async fn shared_drives(
        &self,
        key: &SecretText,
        page_token: Option<&str>,
    ) -> DriveResult<SharedDrives>;
    async fn shared_drive_name(&self, key: &SecretText, drive_id: &str) -> DriveResult<String>;
    /// A folder by id; anything else is refused.
    async fn folder(&self, key: &SecretText, folder_id: &str) -> DriveResult<DriveFolder>;
    /// One page of the folders directly inside `parent_id`.
    async fn folders(
        &self,
        key: &SecretText,
        parent_id: &str,
        page_token: Option<&str>,
    ) -> DriveResult<DriveFolders>;
}

pub trait DriveClock: Send + Sync {
    fn now(&self) -> DateTime<Utc>;
}

pub struct SystemDriveClock;

impl DriveClock for SystemDriveClock {
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }
}
