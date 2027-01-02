//! What the service needs from storage, the instance key and Google.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use scryer_domain::{DomainEvent, NewDomainEvent};
pub use scryer_google_drive::{DriveWriter, OAuthScope};
use tokio::time::Instant;

use super::domain::{
    DriveAccount, DriveAccountKind, DriveCredential, DriveFolder, DriveFolders, DriveRoot,
    DriveRootCapabilities, ParsedKey, SealedSecret, SecretText, SharedDrives,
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
    /// The main account, while folders are chosen.
    InUse,
    /// The primary account, a credential or the chosen folders are no longer
    /// what the caller checked.
    Changed,
    /// The write approval was changed since the caller read it.
    WriteRevisionChanged,
    /// A connected Google user must grant write scope before approval.
    WriteConsentRequired,
}

/// A new key for a stored account, and what it was checked against.
#[derive(Clone, Debug)]
pub struct KeyReplacement {
    pub account_id: String,
    pub actor_id: String,
    /// The revision being replaced; the new one is the next.
    pub expected_revision: i64,
    pub email: String,
    pub key_id: String,
    pub project_id: Option<String>,
    pub secret: SealedSecret,
    /// The folders the new key opened.
    pub checked_roots: Vec<DriveRoot>,
    pub at: DateTime<Utc>,
    /// Present only when Google returned the exact scope requested to enable writes.
    pub write_access: Option<WriteAccessChange>,
}

#[derive(Clone, Debug)]
pub struct WriteAccessChange {
    pub expected_revision: i64,
    pub enabled: bool,
    pub actor_id: String,
    pub event: NewDomainEvent,
}

/// Every write is serialized against every other one, so limits, duplicates
/// and the primary mark are decided on the state they change.
#[async_trait]
pub trait DriveRepository: Send + Sync {
    /// At most [`super::domain::MAX_ACCOUNTS`], in the order they were added.
    /// Reads no credential.
    async fn list_accounts(&self) -> AppResult<Vec<DriveAccount>>;
    async fn account_secret(&self, id: &str) -> AppResult<Option<(DriveAccount, SealedSecret)>>;
    async fn primary_secret(&self) -> AppResult<Option<(DriveAccount, SealedSecret)>>;
    /// Inserts in one transaction, one outcome per account. The first account
    /// stored while there is no primary one becomes it.
    async fn insert_accounts(&self, accounts: Vec<NewDriveAccount>)
    -> AppResult<Vec<AccountWrite>>;
    /// For the primary account, every chosen folder must be among the checked
    /// ones. Returns the stored audit event for a change in write access.
    async fn replace_key(
        &self,
        replacement: KeyReplacement,
    ) -> AppResult<(AccountWrite, Option<DomainEvent>)>;
    /// Records the approval and audit event together. OAuth enable requests
    /// require a credential replacement checked against the same approval revision.
    async fn set_write_access(
        &self,
        id: &str,
        change: WriteAccessChange,
    ) -> AppResult<(AccountWrite, Option<DomainEvent>)>;
    /// When the mark moves, every chosen folder must be among the checked
    /// ones.
    async fn set_primary(
        &self,
        id: &str,
        expected_revision: i64,
        checked_roots: Vec<DriveRoot>,
        now: DateTime<Utc>,
    ) -> AppResult<AccountWrite>;
    /// Removes the stored credential. Removing the primary account promotes
    /// the first one left, and is refused while folders are chosen.
    /// Returns the stored audit event if removal ends an active grant.
    async fn remove_account(
        &self,
        id: &str,
        actor_id: &str,
        now: DateTime<Utc>,
    ) -> AppResult<(AccountWrite, Option<DomainEvent>)>;
    /// Recorded only if `revision` is still the stored one.
    async fn record_test(
        &self,
        id: &str,
        revision: i64,
        at: DateTime<Utc>,
        reason: Option<&str>,
    ) -> AppResult<AccountWrite>;
    async fn list_roots(&self) -> AppResult<Vec<DriveRoot>>;
    /// The discards folder configured for a drive, as a path from its top.
    /// `None` when no folder of the drive is chosen.
    async fn discard_path(&self, drive_id: &str) -> AppResult<Option<String>>;
    /// Adds or replaces the root of a drive, if the primary account and its
    /// revision are still `checked_with`.
    async fn save_root(
        &self,
        root: DriveRoot,
        checked_with: (&str, i64),
        now: DateTime<Utc>,
    ) -> AppResult<AccountWrite>;
    async fn remove_root(&self, drive_id: &str) -> AppResult<()>;
    /// The archive path of each connected drive, by drive id, at most
    /// [`super::domain::MAX_ROOTS`].
    async fn list_discard_paths(
        &self,
    ) -> AppResult<Vec<(String, crate::intake::archive_scope::DiscardPath)>>;
}

/// Seals credentials with the instance key; refuses without one.
/// What is sealed is bound to its account and revision, and opens for no
/// other.
pub trait DriveSecretCipher: Send + Sync {
    fn seal(
        &self,
        account_id: &str,
        revision: i64,
        secret: &SecretText,
    ) -> DriveResult<SealedSecret>;
    fn open(
        &self,
        account_id: &str,
        revision: i64,
        secret: &SealedSecret,
    ) -> DriveResult<SecretText>;
}

/// A Google authorization URL and the private continuation to seal.
pub struct PendingAuthorization {
    pub url: String,
    pub continuation: SecretText,
}

/// The credential and roots approved by the application's writer port.
pub struct AuthorizedDriveWrite {
    pub(super) credential: DriveCredential,
    pub(super) roots: Vec<DriveRoot>,
}

impl AuthorizedDriveWrite {
    pub fn into_parts(self) -> (DriveCredential, Vec<DriveRoot>) {
        (self.credential, self.roots)
    }
}

/// Google connections and construction of the restricted writer.
#[async_trait]
pub trait DriveGateway: Send + Sync {
    fn parse_key(&self, key_file: &str) -> DriveResult<ParsedKey>;
    fn begin_oauth(
        &self,
        input: Option<&SecretText>,
        stored: Option<&SecretText>,
        state: &str,
        login_hint: Option<&str>,
        scope: OAuthScope,
    ) -> DriveResult<PendingAuthorization>;
    async fn finish_oauth(
        &self,
        continuation: &SecretText,
        state: &str,
        response: &SecretText,
    ) -> DriveResult<ParsedKey>;
    fn build_writer(&self, approval: AuthorizedDriveWrite) -> DriveResult<DriveWriter>;
    async fn diagnose_root(
        &self,
        credential: &DriveCredential,
        root: &DriveRoot,
        deadline: Instant,
    ) -> DriveResult<DriveRootCapabilities>;
    /// The first page of shared drives, with a token asked for now: a held
    /// one would pass a key that was revoked since.
    async fn check_account(&self, credential: &DriveCredential) -> DriveResult<SharedDrives>;
    async fn shared_drives(
        &self,
        credential: &DriveCredential,
        page_token: Option<&str>,
    ) -> DriveResult<SharedDrives>;
    async fn shared_drive_name(
        &self,
        credential: &DriveCredential,
        drive_id: &str,
    ) -> DriveResult<String>;
    /// A folder by id; anything else is refused.
    async fn folder(
        &self,
        credential: &DriveCredential,
        folder_id: &str,
    ) -> DriveResult<DriveFolder>;
    /// Lists one page after proving the selected folder is inside the root.
    async fn intake_page(
        &self,
        credential: &DriveCredential,
        scope: crate::intake::IntakeScope<'_>,
        folder_id: &str,
        first: u32,
        page_token: Option<&str>,
        deadline: Instant,
    ) -> DriveResult<crate::intake::IntakeChildren>;
    /// Reads exact Drive metadata for an execution review.
    async fn review_item(
        &self,
        _credential: &DriveCredential,
        _id: &str,
        _deadline: Instant,
    ) -> DriveResult<scryer_google_drive::DriveItem> {
        Err(super::refusal::UNAVAILABLE)
    }
    /// Lists a page for collision detection in an execution review.
    async fn review_children(
        &self,
        _credential: &DriveCredential,
        _parent: &scryer_google_drive::DriveItem,
        _after: Option<&str>,
        _deadline: Instant,
    ) -> DriveResult<scryer_google_drive::FolderPage> {
        Err(super::refusal::UNAVAILABLE)
    }
    /// Searches by literal name in the shared drive for a catalog binding proof.
    async fn review_named(
        &self,
        _credential: &DriveCredential,
        _drive_id: &str,
        _name: &str,
        _after: Option<&str>,
        _deadline: Instant,
    ) -> DriveResult<scryer_google_drive::FolderPage> {
        Err(super::refusal::UNAVAILABLE)
    }
    /// Checks the intake folder and its configured root without a metadata cache.
    /// A discards folder, or one inside it, is refused.
    async fn check_intake_anchor(
        &self,
        credential: &DriveCredential,
        root: &DriveRoot,
        entry_id: &str,
        discards: &crate::intake::DiscardPaths,
        deadline: Instant,
    ) -> DriveResult<()>;
    /// Fails unless Google issues a token to this key, which may not be
    /// stored yet: nothing of it is kept.
    async fn check_key(&self, key: &SecretText) -> DriveResult<()>;
    /// Fails unless the key can list every chosen folder:
    /// `DRIVE_ROOT_NOT_ACCESSIBLE` when it cannot, and the code of the
    /// failure when Google could not be asked. For a key that is not stored
    /// yet: nothing of it is kept.
    async fn open_folders(
        &self,
        kind: DriveAccountKind,
        key: &SecretText,
        roots: &[DriveRoot],
    ) -> DriveResult<()>;
    /// The same for a stored credential, which `retire` also ends: nothing
    /// more is asked with it and the answer is `DRIVE_CREDENTIAL_CHANGED`.
    async fn open_stored_folders(
        &self,
        credential: &DriveCredential,
        roots: &[DriveRoot],
    ) -> DriveResult<()>;
    /// Ends every use of an account's credential up to this revision: what is
    /// held is dropped, and a late caller gets `DRIVE_CREDENTIAL_CHANGED`
    /// without anything being asked of Google.
    fn retire(&self, account_id: &str, revisions_up_to: i64);
    /// One page of the folders directly inside `parent_id`.
    async fn folders(
        &self,
        credential: &DriveCredential,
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
