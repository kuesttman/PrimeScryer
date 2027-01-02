//! The Google Drive connection use cases. Callers check the permission.
//!
//! Nothing here writes to Drive. Listing accounts and roots reads the
//! database alone.

use crate::intake::execution::Execution;
use crate::intake::execution_review::{ExecutionReview, ReviewDrive};
use scryer_google_drive::{DriveItem, FolderPage};

use std::future::Future;
use std::sync::Arc;

use tokio_util::task::TaskTracker;

use super::domain::{
    AccountTest, DriveAccount, DriveAccountKind, DriveCredential, DriveFolders, DriveRoot,
    KeyUploadOutcome, MAX_KEY_FILE_BYTES, MAX_UPLOAD_FILES, ParsedKey, SealedSecret, SecretText,
    SharedDrives,
};
use super::oauth::PendingOAuthFlows;
use super::ports::{
    AccountWrite, DriveClock, DriveGateway, DriveRepository, DriveResult, DriveSecretCipher,
    KeyReplacement, NewDriveAccount,
};
use super::refusal::{self, refused};
use super::write_access::WriteClients;
use crate::{AppError, AppResult};
use scryer_domain::DomainEvent;

const MAX_ID_BYTES: usize = 128;

pub struct DriveConnections {
    pub(super) store: Arc<dyn DriveRepository>,
    pub(super) cipher: Arc<dyn DriveSecretCipher>,
    pub(super) gateway: Arc<dyn DriveGateway>,
    pub(super) clock: Arc<dyn DriveClock>,
    pub(super) pending_oauth: PendingOAuthFlows,
    /// Writes that end the use of a key, kept apart from the request.
    writes: TaskTracker,
    pub(super) write_clients: WriteClients,
    inventory: Option<crate::intake::Inventory>,
    identification: Option<crate::intake::identification::Identification>,
    execution_review: Option<ExecutionReview>,
    execution: Option<Execution>,
    intake_calls: tokio::sync::Semaphore,
    dispatch_reads: tokio::sync::Semaphore,
}

impl DriveConnections {
    pub fn new(
        store: Arc<dyn DriveRepository>,
        cipher: Arc<dyn DriveSecretCipher>,
        gateway: Arc<dyn DriveGateway>,
        clock: Arc<dyn DriveClock>,
    ) -> Self {
        Self {
            store,
            cipher,
            gateway,
            clock,
            writes: TaskTracker::new(),
            write_clients: WriteClients::default(),
            inventory: None,
            identification: None,
            execution_review: None,
            execution: None,
            intake_calls: tokio::sync::Semaphore::new(2),
            dispatch_reads: tokio::sync::Semaphore::new(
                crate::intake::execution::worker::MAX_EFFECTS_PER_ACCOUNT,
            ),
            pending_oauth: PendingOAuthFlows::default(),
        }
    }

    pub async fn accounts(&self) -> AppResult<Vec<DriveAccount>> {
        self.store.list_accounts().await
    }

    pub async fn roots(&self) -> AppResult<Vec<DriveRoot>> {
        self.store.list_roots().await
    }

    /// The archive path of each connected drive, by drive id.
    pub async fn discard_paths_by_drive(
        &self,
    ) -> AppResult<Vec<(String, crate::intake::archive_scope::DiscardPath)>> {
        self.store.list_discard_paths().await
    }

    /// Stores each usable service account file; a bad one does not stop the
    /// others. The outcomes are in the order of the files. Without an
    /// encryption key the whole upload is refused and nothing is stored.
    pub async fn add_service_accounts(
        &self,
        key_files: Vec<SecretText>,
        actor_user_id: Option<String>,
    ) -> AppResult<Vec<KeyUploadOutcome>> {
        if key_files.len() > MAX_UPLOAD_FILES {
            return Err(refused(refusal::UPLOAD_TOO_MANY_FILES));
        }
        let now = self.clock.now();
        let mut outcomes = Vec::with_capacity(key_files.len());
        let mut accepted = Vec::new();
        // Where each account to insert sits among the outcomes.
        let mut positions = Vec::new();
        for file in &key_files {
            let key = match self.parse(file) {
                Ok(key) => key,
                Err(reason) => {
                    outcomes.push(KeyUploadOutcome::Invalid { reason });
                    continue;
                }
            };
            let id = uuid::Uuid::new_v4().to_string();
            let secret = self.cipher.seal(&id, 1, &key.secret).map_err(refused)?;
            let account = DriveAccount {
                id,
                kind: DriveAccountKind::ServiceAccount,
                email: key.email,
                project_id: key.project_id,
                key_id: key.key_id,
                credential_revision: 1,
                write_access: Default::default(),
                is_primary: false,
                last_tested_at: None,
                last_test_reason: None,
                created_at: now,
                updated_at: now,
            };
            positions.push(outcomes.len());
            outcomes.push(KeyUploadOutcome::Accepted {
                account_id: account.id.clone(),
                email: account.email.clone(),
            });
            accepted.push(NewDriveAccount {
                account,
                secret,
                created_by_user_id: actor_user_id.clone(),
            });
        }
        if accepted.is_empty() {
            return Ok(outcomes);
        }
        let written = self.store.insert_accounts(accepted).await?;
        for (position, write) in positions.into_iter().zip(written) {
            let KeyUploadOutcome::Accepted { email, .. } = &outcomes[position] else {
                continue;
            };
            let email = email.clone();
            match write {
                AccountWrite::Duplicate => {
                    outcomes[position] = KeyUploadOutcome::Duplicate { email };
                }
                AccountWrite::LimitReached => {
                    outcomes[position] = KeyUploadOutcome::Invalid {
                        reason: refusal::ACCOUNT_LIMIT_REACHED,
                    };
                }
                AccountWrite::Done
                | AccountWrite::NotFound
                | AccountWrite::InUse
                | AccountWrite::Changed
                | AccountWrite::WriteRevisionChanged
                | AccountWrite::WriteConsentRequired => {}
            }
        }
        Ok(outcomes)
    }

    /// Puts another key of the same account in place of the stored one, once
    /// Google has issued a token to it: the email in a file proves nothing
    /// about its key. For the primary account the new key must also open
    /// every chosen folder.
    pub async fn replace_key(
        &self,
        actor_id: &str,
        account_id: &str,
        key_file: SecretText,
    ) -> AppResult<Option<DomainEvent>> {
        let (account, _) = self.stored(account_id).await?;
        if account.kind != DriveAccountKind::ServiceAccount {
            return Err(refused(refusal::KEY_ACCOUNT_MISMATCH));
        }
        let key = self.parse(&key_file).map_err(refused)?;
        if key.email != account.email {
            return Err(refused(refusal::KEY_ACCOUNT_MISMATCH));
        }
        self.gateway.check_key(&key.secret).await.map_err(refused)?;
        self.replace_credential(actor_id, account, key, None).await
    }

    pub(super) async fn replace_credential(
        &self,
        actor_id: &str,
        account: DriveAccount,
        key: ParsedKey,
        write_access: Option<super::ports::WriteAccessChange>,
    ) -> AppResult<Option<DomainEvent>> {
        let checked_roots = if account.is_primary {
            self.roots_opened_by(account.kind, &key.secret).await?
        } else {
            Vec::new()
        };
        let secret = self
            .cipher
            .seal(&account.id, account.credential_revision + 1, &key.secret)
            .map_err(refused)?;
        let replacement = KeyReplacement {
            account_id: account.id,
            actor_id: actor_id.to_owned(),
            expected_revision: account.credential_revision,
            email: key.email,
            key_id: key.key_id,
            project_id: key.project_id,
            secret,
            checked_roots,
            at: self.clock.now(),
            write_access,
        };
        let (store, gateway) = (self.store.clone(), self.gateway.clone());
        let write_clients = self.write_clients.clone();
        self.to_the_end(async move {
            let mut clients = write_clients.lock().await;
            let id = replacement.account_id.clone();
            let revision = replacement.expected_revision;
            let result = store.replace_key(replacement).await;
            if matches!(&result, Ok((AccountWrite::Done, _)) | Err(_)) {
                clients.retire(&id);
            }
            let (outcome, event) = result?;
            written(outcome)?;
            gateway.retire(&id, revision);
            Ok(event)
        })
        .await
    }

    /// Makes an account the main one. It must open every chosen folder.
    pub async fn set_primary(&self, account_id: &str) -> AppResult<()> {
        let (account, sealed) = self.stored(account_id).await?;
        require_live(&account)?;
        let mut checked_roots = Vec::new();
        if !account.is_primary {
            checked_roots = self.store.list_roots().await?;
        }
        if !checked_roots.is_empty() {
            let credential = self.credential(&account, &sealed)?;
            let result = self
                .gateway
                .open_stored_folders(&credential, &checked_roots)
                .await;
            self.used(&credential, result).await?;
        }
        let write_clients = self.write_clients.clone();
        let store = self.store.clone();
        let id = account_id.to_owned();
        let now = self.clock.now();
        self.to_the_end(async move {
            let mut clients = write_clients.lock().await;
            let result = store
                .set_primary(&id, account.credential_revision, checked_roots, now)
                .await;
            clients.retire_all();
            written(result?)
        })
        .await
    }

    /// Removes the stored credential. Nothing in Drive changes.
    pub async fn remove_account(
        &self,
        actor_id: &str,
        account_id: &str,
    ) -> AppResult<Option<DomainEvent>> {
        checked_id(account_id)?;
        let (store, gateway) = (self.store.clone(), self.gateway.clone());
        let id = account_id.to_owned();
        let actor_id = actor_id.to_owned();
        let now = self.clock.now();
        let write_clients = self.write_clients.clone();
        self.to_the_end(async move {
            let mut clients = write_clients.lock().await;
            let result = store.remove_account(&id, &actor_id, now).await;
            if matches!(&result, Ok((AccountWrite::Done, _)) | Err(_)) {
                clients.retire(&id);
            }
            let (outcome, event) = result?;
            written(outcome)?;
            gateway.retire(&id, i64::MAX);
            Ok(event)
        })
        .await
    }

    /// Authenticates and lists the drives of one account, and records how it
    /// went.
    pub async fn test_account(&self, account_id: &str) -> AppResult<AccountTest> {
        let (account, sealed) = self.stored(account_id).await?;
        let listed = match self.open(&account, &sealed) {
            Ok(credential) => self.gateway.check_account(&credential).await,
            Err(reason) => Err(reason),
        };
        let test = match listed {
            Ok(page) => AccountTest {
                reason: None,
                more_drives: page.next_page_token.is_some(),
                drives: page.drives,
            },
            Err(reason) => AccountTest {
                reason: Some(reason),
                drives: Vec::new(),
                more_drives: false,
            },
        };
        written(
            self.store
                .record_test(
                    account_id,
                    account.credential_revision,
                    self.clock.now(),
                    test.reason,
                )
                .await?,
        )?;
        Ok(test)
    }

    /// One page of the shared drives of the primary account.
    pub async fn shared_drives(&self, page_token: Option<&str>) -> AppResult<SharedDrives> {
        let credential = self.primary_credential().await?;
        let result = self.gateway.shared_drives(&credential, page_token).await;
        self.used(&credential, result).await
    }

    /// One page of the folders inside a folder; a shared drive's id names its
    /// top folder.
    pub async fn folders(
        &self,
        parent_id: &str,
        page_token: Option<&str>,
    ) -> AppResult<DriveFolders> {
        let credential = self.primary_credential().await?;
        let result = self
            .gateway
            .folders(&credential, parent_id, page_token)
            .await;
        self.used(&credential, result).await
    }

    /// Tests a draft against the direct children of the selected intake folder.
    pub async fn preview_intake_filter_page(
        &self,
        root_id: &str,
        folder_id: &str,
        rules: Vec<crate::intake::FilterRule>,
        first: u32,
        after: Option<String>,
    ) -> AppResult<crate::intake::IntakeFilterPage> {
        use crate::intake::{IntakeScope, PAGE_BUDGET, Preview};
        checked_id(root_id)?;
        checked_id(folder_id)?;
        let preview = Preview::prepare(rules, first).await?;
        let root = self.intake_root(root_id).await?;
        let credential = self.primary_credential().await?;
        let cursor = preview.cursor(&root, folder_id, &credential, first)?;
        let token = after
            .as_deref()
            .map(|after| cursor.decode(after))
            .transpose()?;
        let deadline = tokio::time::Instant::now() + PAGE_BUDGET;
        let children = self
            .read_intake_page(
                &credential,
                IntakeScope {
                    root: &root,
                    entry: None,
                    ancestors: None,
                },
                folder_id,
                first,
                token.as_deref(),
                deadline,
            )
            .await?;
        preview.finish(children, cursor, deadline).await
    }

    pub fn with_inventory(mut self, inventory: crate::intake::Inventory) -> Self {
        self.inventory = Some(inventory);
        self
    }

    pub fn inventory(&self) -> AppResult<&crate::intake::Inventory> {
        self.inventory.as_ref().ok_or_else(|| {
            crate::intake::refusal::refused(crate::intake::refusal::SCAN_FAILED, None, None)
        })
    }

    pub fn with_intake_identification(
        mut self,
        identification: crate::intake::identification::Identification,
    ) -> Self {
        self.identification = Some(identification);
        self
    }

    pub fn intake_identification(
        &self,
    ) -> AppResult<&crate::intake::identification::Identification> {
        self.identification.as_ref().ok_or_else(|| {
            crate::intake::refusal::refused(crate::intake::refusal::PLAN_FAILED, None, None)
        })
    }

    pub fn with_intake_execution_review(mut self, review: ExecutionReview) -> Self {
        self.execution_review = Some(review);
        self
    }

    pub fn intake_execution_review(&self) -> AppResult<&ExecutionReview> {
        self.execution_review.as_ref().ok_or_else(|| {
            crate::intake::refusal::refused(crate::intake::refusal::EXEC_REVIEW_STATE, None, None)
        })
    }

    pub fn with_intake_execution(mut self, execution: Execution) -> Self {
        self.execution = Some(execution);
        self
    }

    pub fn intake_execution(&self) -> AppResult<&Execution> {
        self.execution.as_ref().ok_or_else(|| {
            crate::intake::refusal::refused(crate::intake::refusal::EXEC_NOT_FOUND, None, None)
        })
    }

    pub(crate) async fn review_reader<'a>(
        &'a self,
        inventory: &crate::intake::InventorySnapshot,
    ) -> AppResult<ReviewReader<'a>> {
        self.reader_with_budget(inventory, &self.intake_calls).await
    }

    // A proof owns its own deadline, not an HTTP slot. Dispatch has a separate
    // bounded pool so parallel proofs neither starve inventory nor fail at two.
    pub(crate) async fn dispatch_reader<'a>(
        &'a self,
        inventory: &crate::intake::InventorySnapshot,
    ) -> AppResult<ReviewReader<'a>> {
        self.reader_with_budget(inventory, &self.dispatch_reads)
            .await
    }

    async fn reader_with_budget<'a>(
        &'a self,
        inventory: &crate::intake::InventorySnapshot,
        budget: &'a tokio::sync::Semaphore,
    ) -> AppResult<ReviewReader<'a>> {
        self.inventory_root(inventory).await?;
        let credential = self.inventory_credential(inventory).await?;
        let permit = budget
            .try_acquire()
            .map_err(|_| refused(refusal::UNAVAILABLE))?;
        let deadline = tokio::time::Instant::now() + crate::intake::PAGE_BUDGET;
        Ok(ReviewReader {
            drive: self,
            credential,
            deadline,
            _permit: permit,
        })
    }

    pub(crate) fn intake_now(&self) -> chrono::DateTime<chrono::Utc> {
        self.clock.now()
    }

    async fn intake_root(&self, root_id: &str) -> AppResult<DriveRoot> {
        use crate::intake::refusal as intake;
        checked_id(root_id)?;
        self.roots()
            .await?
            .into_iter()
            .find(|root| root.folder_id == root_id)
            .ok_or_else(|| intake::refused(intake::FOLDER_OUTSIDE_ROOT, None, None))
    }

    pub(crate) async fn inventory_snapshot(
        &self,
        root_id: &str,
        folder_id: &str,
        folder_name: Option<String>,
        folder_path: Option<String>,
        rules: Vec<crate::intake::FilterRule>,
    ) -> AppResult<crate::intake::InventorySnapshot> {
        checked_id(folder_id)?;
        let root = self.intake_root(root_id).await?;
        let credential = self.primary_credential().await?;
        let folder_path = if folder_id == root.drive_id.as_str() {
            Some(String::new())
        } else {
            folder_path.filter(|path| !path.is_empty())
        };
        Ok(crate::intake::InventorySnapshot {
            source: crate::intake::InventorySource {
                drive_id: root.drive_id,
                root_id: root.folder_id,
                folder_id: folder_id.into(),
                folder_name,
                folder_path,
            },
            account_id: credential.account_id,
            credential_revision: credential.revision,
            rules,
        })
    }

    pub(crate) async fn inventory_page(
        &self,
        snapshot: &crate::intake::InventorySnapshot,
        folder: &crate::intake::InventoryFolder,
        ancestors: &mut crate::intake::IntakeAncestorCache,
    ) -> AppResult<crate::intake::IntakeChildren> {
        use crate::intake::{IntakePath, IntakeScope, PAGE_BUDGET};
        let root = self.inventory_root(snapshot).await?;
        let discards = self.discard_paths(&root).await?;
        let credential = self.inventory_credential(snapshot).await?;
        let result = self
            .read_intake_page(
                &credential,
                IntakeScope {
                    root: &root,
                    entry: Some(IntakePath {
                        folder_id: &snapshot.source.folder_id,
                        relative_path: &folder.path,
                        discards: &discards,
                    }),
                    ancestors: Some((ancestors, self.intake_now())),
                },
                &folder.id,
                folder.page_size,
                folder.token.as_deref(),
                tokio::time::Instant::now() + PAGE_BUDGET,
            )
            .await;
        self.check_inventory_binding(snapshot).await?;
        result
    }

    pub(crate) async fn check_inventory_anchor(
        &self,
        snapshot: &crate::intake::InventorySnapshot,
    ) -> AppResult<()> {
        use crate::intake::{PAGE_BUDGET, refusal as intake};
        let root = self.inventory_root(snapshot).await?;
        let discards = self.discard_paths(&root).await?;
        let credential = self.inventory_credential(snapshot).await?;
        let deadline = tokio::time::Instant::now() + PAGE_BUDGET;
        let _permit = tokio::time::timeout_at(deadline, self.intake_calls.acquire())
            .await
            .map_err(|_| refused(refusal::UNAVAILABLE))?
            .map_err(|_| refused(refusal::UNAVAILABLE))?;
        let result = self
            .gateway
            .check_intake_anchor(
                &credential,
                &root,
                &snapshot.source.folder_id,
                &discards,
                deadline,
            )
            .await;
        self.check_inventory_binding(snapshot).await?;
        match result {
            Err(intake::ANCHOR_UNUSABLE) => {
                Err(intake::refused(intake::ANCHOR_UNUSABLE, None, None))
            }
            result => self.used(&credential, result).await,
        }
    }

    async fn discard_paths(&self, root: &DriveRoot) -> AppResult<crate::intake::DiscardPaths> {
        use crate::intake::refusal as intake;
        let configured = self
            .store
            .discard_path(&root.drive_id)
            .await?
            .ok_or_else(|| intake::refused(intake::ANCHOR_UNUSABLE, None, None))?;
        crate::intake::DiscardPaths::protecting(&configured)
    }

    async fn inventory_credential(
        &self,
        snapshot: &crate::intake::InventorySnapshot,
    ) -> AppResult<DriveCredential> {
        let credential = self.primary_credential().await?;
        if credential.account_id != snapshot.account_id
            || credential.revision != snapshot.credential_revision
        {
            return Err(refused(refusal::CREDENTIAL_CHANGED));
        }
        Ok(credential)
    }

    pub(crate) async fn check_inventory_binding(
        &self,
        snapshot: &crate::intake::InventorySnapshot,
    ) -> AppResult<()> {
        // Switching the primary account need not retire the previous client.
        // Recheck bindings before using the answer, even on an item failure.
        self.inventory_root(snapshot).await?;
        let primary = self.store.primary_secret().await?;
        if !primary.is_some_and(|(account, _)| {
            account.id == snapshot.account_id
                && account.credential_revision == snapshot.credential_revision
        }) {
            return Err(refused(refusal::CREDENTIAL_CHANGED));
        }
        Ok(())
    }

    async fn inventory_root(
        &self,
        snapshot: &crate::intake::InventorySnapshot,
    ) -> AppResult<DriveRoot> {
        use crate::intake::refusal as intake;
        let root = self
            .intake_root(&snapshot.source.root_id)
            .await
            .map_err(|error| {
                if error.validation_reason() == Some(intake::FOLDER_OUTSIDE_ROOT) {
                    intake::refused(intake::ANCHOR_UNUSABLE, None, None)
                } else {
                    error
                }
            })?;
        if root.drive_id != snapshot.source.drive_id {
            return Err(intake::refused(intake::ANCHOR_UNUSABLE, None, None));
        }
        Ok(root)
    }

    async fn read_intake_page(
        &self,
        credential: &DriveCredential,
        scope: crate::intake::IntakeScope<'_>,
        folder: &str,
        first: u32,
        token: Option<&str>,
        deadline: tokio::time::Instant,
    ) -> AppResult<crate::intake::IntakeChildren> {
        use crate::intake::{MAX_DEPTH, refusal as intake};
        let _permit = tokio::time::timeout_at(deadline, self.intake_calls.acquire())
            .await
            .map_err(|_| refused(refusal::UNAVAILABLE))?
            .map_err(|_| refused(refusal::UNAVAILABLE))?;
        let result = self
            .gateway
            .intake_page(credential, scope, folder, first, token, deadline)
            .await;
        match result {
            Err(intake::FILTER_LIMIT) => Err(intake::refused(
                intake::FILTER_LIMIT,
                None,
                Some(("depth", MAX_DEPTH)),
            )),
            Err(reason @ (intake::FOLDER_OUTSIDE_ROOT | intake::ANCHOR_UNUSABLE)) => {
                Err(intake::refused(reason, None, None))
            }
            result => self.used(credential, result).await,
        }
    }

    /// Chooses the folder to work in for one shared drive, after checking
    /// that the folder is there.
    pub async fn save_root(&self, drive_id: &str, folder_id: &str) -> AppResult<DriveRoot> {
        checked_id(drive_id)?;
        checked_id(folder_id)?;
        let credential = self.primary_credential().await?;
        let result = self.gateway.folder(&credential, folder_id).await;
        let folder = self.used(&credential, result).await?;
        if folder.drive_id.as_deref() != Some(drive_id) {
            return Err(refused(refusal::ROOT_NOT_IN_DRIVE));
        }
        if !folder.abilities.read {
            return Err(refused(refusal::FOLDER_NOT_LISTABLE));
        }
        let result = self.gateway.shared_drive_name(&credential, drive_id).await;
        let drive_name = self.used(&credential, result).await?;
        // The top folder of a drive is named after nothing useful.
        let folder_name = if folder.id == drive_id {
            drive_name.clone()
        } else {
            folder.name
        };
        let root = DriveRoot {
            drive_id: drive_id.to_owned(),
            drive_name,
            folder_id: folder.id,
            folder_name,
        };
        let write_clients = self.write_clients.clone();
        let store = self.store.clone();
        let now = self.clock.now();
        self.to_the_end(async move {
            let mut clients = write_clients.lock().await;
            let checked_with = (credential.account_id.as_str(), credential.revision);
            let result = store.save_root(root.clone(), checked_with, now).await;
            if matches!(&result, Ok(AccountWrite::Done) | Err(_)) {
                clients.retire_all();
            }
            written(result?)?;
            Ok(root)
        })
        .await
    }

    pub async fn remove_root(&self, drive_id: &str) -> AppResult<()> {
        checked_id(drive_id)?;
        let write_clients = self.write_clients.clone();
        let store = self.store.clone();
        let drive_id = drive_id.to_owned();
        self.to_the_end(async move {
            let mut clients = write_clients.lock().await;
            let result = store.remove_root(&drive_id).await;
            clients.retire_all();
            result
        })
        .await
    }

    /// Waits for the writes still running, at shutdown.
    pub async fn finish_writes(&self) {
        self.writes.close();
        self.writes.wait().await;
        if let Some(inventory) = &self.inventory {
            inventory.finish_writes().await;
        }
    }

    /// Runs a write and what must follow it in a task of its own: a request
    /// dropped after the commit still ends the use of the old key.
    pub(super) async fn to_the_end<T: Send + 'static>(
        &self,
        write: impl Future<Output = AppResult<T>> + Send + 'static,
    ) -> AppResult<T> {
        self.writes
            .spawn(write)
            .await
            .map_err(|_| AppError::Repository("drive connections: write failed".to_owned()))?
    }

    fn parse(&self, file: &SecretText) -> Result<ParsedKey, &'static str> {
        if file.expose().len() > MAX_KEY_FILE_BYTES {
            return Err(refusal::KEY_FILE_TOO_LARGE);
        }
        self.gateway.parse_key(file.expose())
    }

    pub(super) async fn stored(&self, account_id: &str) -> AppResult<(DriveAccount, SealedSecret)> {
        checked_id(account_id)?;
        self.store
            .account_secret(account_id)
            .await?
            .ok_or_else(|| refused(refusal::ACCOUNT_NOT_FOUND))
    }

    pub(super) fn credential(
        &self,
        account: &DriveAccount,
        sealed: &SealedSecret,
    ) -> AppResult<DriveCredential> {
        self.open(account, sealed).map_err(refused)
    }

    fn open(&self, account: &DriveAccount, sealed: &SealedSecret) -> DriveResult<DriveCredential> {
        let key = self
            .cipher
            .open(&account.id, account.credential_revision, sealed)?;
        Ok(DriveCredential {
            account_id: account.id.clone(),
            kind: account.kind,
            revision: account.credential_revision,
            key,
        })
    }

    async fn primary_credential(&self) -> AppResult<DriveCredential> {
        let (account, sealed) = self
            .store
            .primary_secret()
            .await?
            .ok_or_else(|| refused(refusal::NO_PRIMARY_ACCOUNT))?;
        require_live(&account)?;
        self.credential(&account, &sealed)
    }

    async fn used<T>(&self, credential: &DriveCredential, result: DriveResult<T>) -> AppResult<T> {
        if matches!(&result, Err(refusal::OAUTH_REVOKED)) {
            self.record_revoked(credential).await?;
        }
        result.map_err(refused)
    }

    pub(super) async fn record_revoked(&self, credential: &DriveCredential) -> AppResult<()> {
        written(
            self.store
                .record_test(
                    &credential.account_id,
                    credential.revision,
                    self.clock.now(),
                    Some(refusal::OAUTH_REVOKED),
                )
                .await?,
        )
    }

    /// The chosen folders, once the key is shown to open all of them.
    async fn roots_opened_by(
        &self,
        kind: DriveAccountKind,
        key: &SecretText,
    ) -> AppResult<Vec<DriveRoot>> {
        let roots = self.store.list_roots().await?;
        if !roots.is_empty() {
            self.gateway
                .open_folders(kind, key, &roots)
                .await
                .map_err(refused)?;
        }
        Ok(roots)
    }
}

pub(super) fn require_live(account: &DriveAccount) -> AppResult<()> {
    if account.last_test_reason.as_deref() == Some(refusal::OAUTH_REVOKED) {
        return Err(refused(refusal::OAUTH_REVOKED));
    }
    Ok(())
}

/// The shape of the ids of Drive and of this instance. Anything else is
/// refused before a query: PostgreSQL rejects U+0000 where SQLite would only
/// find nothing.
pub(super) fn checked_id(id: &str) -> AppResult<()> {
    let valid = !id.is_empty()
        && id.len() <= MAX_ID_BYTES
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if !valid {
        return Err(refused(refusal::REQUEST_INVALID));
    }
    Ok(())
}

pub(super) fn written(write: AccountWrite) -> AppResult<()> {
    match write {
        AccountWrite::Done => Ok(()),
        AccountWrite::NotFound => Err(refused(refusal::ACCOUNT_NOT_FOUND)),
        AccountWrite::Duplicate => Err(refused(refusal::ACCOUNT_DUPLICATE)),
        AccountWrite::LimitReached => Err(refused(refusal::ROOT_LIMIT_REACHED)),
        AccountWrite::InUse => Err(refused(refusal::ACCOUNT_IN_USE)),
        AccountWrite::Changed => Err(refused(refusal::CREDENTIAL_CHANGED)),
        AccountWrite::WriteRevisionChanged => Err(refused(refusal::WRITE_REVISION_CONFLICT)),
        AccountWrite::WriteConsentRequired => Err(refused(refusal::OAUTH_SCOPE_MISMATCH)),
    }
}

impl crate::AppUseCase {
    /// The Drive connections, when the assembly installed them.
    pub fn drive_connections(&self) -> AppResult<&Arc<DriveConnections>> {
        self.services
            .drive_connections
            .as_ref()
            .ok_or_else(|| AppError::Repository("drive connections are not configured".to_owned()))
    }
}

pub(crate) struct ReviewReader<'a> {
    drive: &'a DriveConnections,
    credential: DriveCredential,
    deadline: tokio::time::Instant,
    _permit: tokio::sync::SemaphorePermit<'a>,
}

#[async_trait::async_trait]
impl ReviewDrive for ReviewReader<'_> {
    async fn item(&self, id: &str) -> DriveResult<DriveItem> {
        let result = self
            .drive
            .gateway
            .review_item(&self.credential, id, self.deadline)
            .await;
        self.record_revocation(result).await
    }

    async fn children(&self, parent: &DriveItem, after: Option<&str>) -> DriveResult<FolderPage> {
        let result = self
            .drive
            .gateway
            .review_children(&self.credential, parent, after, self.deadline)
            .await;
        self.record_revocation(result).await
    }

    async fn named(&self, drive: &str, name: &str, after: Option<&str>) -> DriveResult<FolderPage> {
        let result = self
            .drive
            .gateway
            .review_named(&self.credential, drive, name, after, self.deadline)
            .await;
        self.record_revocation(result).await
    }
}

impl ReviewReader<'_> {
    pub(crate) fn limit_deadline(&mut self, deadline: tokio::time::Instant) {
        self.deadline = self.deadline.min(deadline);
    }

    async fn record_revocation<T>(&self, result: DriveResult<T>) -> DriveResult<T> {
        if matches!(&result, Err(refusal::OAUTH_REVOKED)) {
            self.drive
                .record_revoked(&self.credential)
                .await
                .map_err(|error| error.validation_reason().unwrap_or(refusal::UNAVAILABLE))?;
        }
        result
    }
}
