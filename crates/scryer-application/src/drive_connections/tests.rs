//! The service over an in-memory store and a scripted Google: no network, no
//! real key.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use chrono::{DateTime, TimeZone, Utc};
use scryer_domain::DomainEvent;

use super::domain::*;
use super::ports::*;
use super::{DriveConnections, refusal};
use crate::{AppError, AppResult};

const SECRET: &str = "FAKE-PRIVATE-KEY-MATERIAL";

#[derive(Default)]
struct Store {
    accounts: Mutex<Vec<(DriveAccount, SealedSecret)>>,
    roots: Mutex<Vec<DriveRoot>>,
}

#[async_trait]
impl DriveRepository for Store {
    async fn list_accounts(&self) -> AppResult<Vec<DriveAccount>> {
        Ok(self
            .accounts
            .lock()
            .unwrap()
            .iter()
            .map(|a| a.0.clone())
            .collect())
    }

    async fn account_secret(&self, id: &str) -> AppResult<Option<(DriveAccount, SealedSecret)>> {
        Ok(self
            .accounts
            .lock()
            .unwrap()
            .iter()
            .find(|a| a.0.id == id)
            .cloned())
    }

    async fn primary_secret(&self) -> AppResult<Option<(DriveAccount, SealedSecret)>> {
        Ok(self
            .accounts
            .lock()
            .unwrap()
            .iter()
            .find(|a| a.0.is_primary)
            .cloned())
    }

    async fn insert_accounts(&self, new: Vec<NewDriveAccount>) -> AppResult<Vec<AccountWrite>> {
        let mut accounts = self.accounts.lock().unwrap();
        Ok(new
            .into_iter()
            .map(|mut new| {
                let held = accounts
                    .iter()
                    .any(|(a, _)| a.email == new.account.email && a.key_id == new.account.key_id);
                if held {
                    return AccountWrite::Duplicate;
                }
                new.account.is_primary = !accounts.iter().any(|a| a.0.is_primary);
                accounts.push((new.account, new.secret));
                AccountWrite::Done
            })
            .collect())
    }

    async fn replace_key(
        &self,
        new: KeyReplacement,
    ) -> AppResult<(AccountWrite, Option<DomainEvent>)> {
        let mut accounts = self.accounts.lock().unwrap();
        let Some(entry) = accounts.iter_mut().find(|a| a.0.id == new.account_id) else {
            return Ok((AccountWrite::NotFound, None));
        };
        if entry.0.credential_revision != new.expected_revision {
            return Ok((AccountWrite::Changed, None));
        }
        if let Some(change) = &new.write_access
            && change.expected_revision != entry.0.write_access.revision
        {
            return Ok((AccountWrite::WriteRevisionChanged, None));
        }
        entry.0.email = new.email;
        entry.0.key_id = new.key_id;
        entry.0.last_tested_at = None;
        entry.0.last_test_reason = None;
        entry.0.credential_revision = new.expected_revision + 1;
        entry.0.write_access.revision += 1;
        entry.0.write_access.grant = new.write_access.map(|change| DriveWriteGrant {
            credential_revision: entry.0.credential_revision,
            enabled_by: change.actor_id,
            enabled_at: change.event.occurred_at,
        });
        entry.1 = new.secret;
        Ok((AccountWrite::Done, None))
    }

    async fn set_write_access(
        &self,
        id: &str,
        change: WriteAccessChange,
    ) -> AppResult<(AccountWrite, Option<DomainEvent>)> {
        let mut accounts = self.accounts.lock().unwrap();
        let Some((account, _)) = accounts.iter_mut().find(|(account, _)| account.id == id) else {
            return Ok((AccountWrite::NotFound, None));
        };
        if account.write_access.revision != change.expected_revision {
            return Ok((AccountWrite::WriteRevisionChanged, None));
        }
        if change.enabled && account.kind == DriveAccountKind::OauthUser {
            return Ok((AccountWrite::WriteConsentRequired, None));
        }
        account.write_access.revision += 1;
        account.write_access.grant = change.enabled.then_some(DriveWriteGrant {
            credential_revision: account.credential_revision,
            enabled_by: change.actor_id,
            enabled_at: change.event.occurred_at,
        });
        Ok((AccountWrite::Done, None))
    }

    async fn set_primary(
        &self,
        id: &str,
        _expected_revision: i64,
        _checked_roots: Vec<DriveRoot>,
        _now: DateTime<Utc>,
    ) -> AppResult<AccountWrite> {
        let mut accounts = self.accounts.lock().unwrap();
        if !accounts.iter().any(|a| a.0.id == id) {
            return Ok(AccountWrite::NotFound);
        }
        for entry in accounts.iter_mut() {
            entry.0.is_primary = entry.0.id == id;
        }
        Ok(AccountWrite::Done)
    }

    async fn remove_account(
        &self,
        id: &str,
        _actor_id: &str,
        _now: DateTime<Utc>,
    ) -> AppResult<(AccountWrite, Option<DomainEvent>)> {
        self.accounts.lock().unwrap().retain(|a| a.0.id != id);
        Ok((AccountWrite::Done, None))
    }

    async fn record_test(
        &self,
        id: &str,
        revision: i64,
        at: DateTime<Utc>,
        reason: Option<&str>,
    ) -> AppResult<AccountWrite> {
        for entry in self.accounts.lock().unwrap().iter_mut() {
            if entry.0.id == id {
                if entry.0.credential_revision != revision {
                    return Ok(AccountWrite::Changed);
                }
                entry.0.last_tested_at = Some(at);
                entry.0.last_test_reason = reason.map(str::to_owned);
            }
        }
        Ok(AccountWrite::Done)
    }

    async fn list_roots(&self) -> AppResult<Vec<DriveRoot>> {
        Ok(self.roots.lock().unwrap().clone())
    }

    async fn discard_path(&self, _drive_id: &str) -> AppResult<Option<String>> {
        unreachable!("only an inventory reads it")
    }

    async fn save_root(
        &self,
        root: DriveRoot,
        _checked_with: (&str, i64),
        _now: DateTime<Utc>,
    ) -> AppResult<AccountWrite> {
        let mut roots = self.roots.lock().unwrap();
        roots.retain(|r| r.drive_id != root.drive_id);
        roots.push(root);
        Ok(AccountWrite::Done)
    }

    async fn remove_root(&self, drive_id: &str) -> AppResult<()> {
        self.roots
            .lock()
            .unwrap()
            .retain(|r| r.drive_id != drive_id);
        Ok(())
    }

    async fn list_discard_paths(
        &self,
    ) -> AppResult<Vec<(String, crate::intake::archive_scope::DiscardPath)>> {
        Ok(self
            .roots
            .lock()
            .unwrap()
            .iter()
            .map(|root| (root.drive_id.clone(), Default::default()))
            .collect())
    }
}

struct Cipher {
    has_key: bool,
}

impl DriveSecretCipher for Cipher {
    fn seal(
        &self,
        account_id: &str,
        revision: i64,
        secret: &SecretText,
    ) -> DriveResult<SealedSecret> {
        if !self.has_key {
            return Err(refusal::ENCRYPTION_KEY_UNAVAILABLE);
        }
        Ok(SealedSecret::new(format!(
            "{account_id}/{revision}/{}",
            secret.expose()
        )))
    }

    fn open(
        &self,
        account_id: &str,
        revision: i64,
        secret: &SealedSecret,
    ) -> DriveResult<SecretText> {
        if !self.has_key {
            return Err(refusal::ENCRYPTION_KEY_UNAVAILABLE);
        }
        secret
            .stored()
            .strip_prefix(&format!("{account_id}/{revision}/"))
            .map(SecretText::new)
            .ok_or(refusal::SECRET_UNREADABLE)
    }
}

/// A key file here is `email key_id`; anything else is invalid.
#[derive(Default)]
struct Gateway {
    calls: Mutex<u32>,
    intake_calls: Mutex<Vec<String>>,
    fresh_tokens: Mutex<u32>,
    failure: Mutex<Option<&'static str>>,
    /// Folder checks refuse keys holding this text.
    locked_out: Mutex<Option<&'static str>>,
    retired: Mutex<Vec<(String, i64)>>,
    /// Run while a test listing is in flight.
    meanwhile: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    oauth_exchange_barrier: Option<tokio::sync::Barrier>,
}

impl Gateway {
    fn call(&self) -> DriveResult<()> {
        *self.calls.lock().unwrap() += 1;
        self.failure.lock().unwrap().map_or(Ok(()), Err)
    }
}

#[async_trait]
impl DriveGateway for Gateway {
    fn parse_key(&self, key_file: &str) -> DriveResult<ParsedKey> {
        let (email, key_id) = key_file
            .split_once(' ')
            .ok_or(refusal::CREDENTIAL_INVALID)?;
        Ok(ParsedKey {
            email: email.to_owned(),
            project_id: None,
            key_id: key_id.to_owned(),
            secret: SecretText::new(format!("{SECRET} {key_file}")),
        })
    }

    fn begin_oauth(
        &self,
        input: Option<&SecretText>,
        stored: Option<&SecretText>,
        state: &str,
        login_hint: Option<&str>,
        scope: OAuthScope,
    ) -> DriveResult<PendingAuthorization> {
        let mut url = format!("https://example.invalid/?state={state}&scope={scope:?}");
        if let Some(email) = login_hint {
            url.push_str(&format!("&login_hint={email}"));
        }
        Ok(PendingAuthorization {
            url,
            continuation: input
                .or(stored)
                .ok_or(refusal::OAUTH_CLIENT_INVALID)?
                .clone(),
        })
    }

    async fn finish_oauth(
        &self,
        _continuation: &SecretText,
        _state: &str,
        response: &SecretText,
    ) -> DriveResult<ParsedKey> {
        self.call()?;
        if let Some(barrier) = &self.oauth_exchange_barrier {
            barrier.wait().await;
        }
        Ok(ParsedKey {
            email: if response.expose() == "other" {
                "other@example.invalid".into()
            } else {
                "user@example.invalid".into()
            },
            project_id: None,
            key_id: match response.expose() {
                "other" | "different-id" => "other-id",
                _ => "user-id",
            }
            .to_owned(),
            secret: SecretText::new(format!("refresh-secret {}", response.expose())),
        })
    }

    fn build_writer(&self, _: AuthorizedDriveWrite) -> DriveResult<DriveWriter> {
        panic!("writer construction is covered with the real adapter")
    }

    async fn diagnose_root(
        &self,
        _: &DriveCredential,
        _: &DriveRoot,
        _: tokio::time::Instant,
    ) -> DriveResult<DriveRootCapabilities> {
        panic!("diagnostic is covered with the real adapter")
    }

    async fn check_account(&self, credential: &DriveCredential) -> DriveResult<SharedDrives> {
        *self.fresh_tokens.lock().unwrap() += 1;
        self.shared_drives(credential, None).await
    }

    async fn shared_drives(
        &self,
        _credential: &DriveCredential,
        _page_token: Option<&str>,
    ) -> DriveResult<SharedDrives> {
        self.call()?;
        if let Some(change) = self.meanwhile.lock().unwrap().take() {
            change();
        }
        Ok(SharedDrives {
            drives: vec![SharedDriveSummary {
                id: "d1".into(),
                name: "Films".into(),
                abilities: DriveAbilities {
                    read: true,
                    ..DriveAbilities::default()
                },
            }],
            next_page_token: Some("more".into()),
        })
    }

    async fn shared_drive_name(
        &self,
        _credential: &DriveCredential,
        _id: &str,
    ) -> DriveResult<String> {
        self.call()?;
        Ok("Films".into())
    }

    async fn folder(
        &self,
        _credential: &DriveCredential,
        folder_id: &str,
    ) -> DriveResult<DriveFolder> {
        self.call()?;
        Ok(DriveFolder {
            id: folder_id.to_owned(),
            name: "Movies".into(),
            drive_id: Some("d1".into()),
            abilities: DriveAbilities {
                read: folder_id != "hidden",
                ..DriveAbilities::default()
            },
        })
    }

    async fn intake_page(
        &self,
        _credential: &DriveCredential,
        scope: crate::intake::IntakeScope<'_>,
        folder_id: &str,
        first: u32,
        page_token: Option<&str>,
        _deadline: tokio::time::Instant,
    ) -> DriveResult<crate::intake::IntakeChildren> {
        use crate::intake::{FilterTarget, IntakeChildren, IntakeItem};
        assert_eq!(
            (scope.root.folder_id.as_str(), folder_id, first),
            ("root", "entry", 4)
        );
        let mut calls = self.intake_calls.lock().unwrap();
        match page_token {
            None => {
                calls.push(format!("list {folder_id}"));
                Ok(IntakeChildren {
                    observed: 0,
                    skipped_ids: vec![],
                    items: vec![],
                    next_page_token: Some("more".into()),
                })
            }
            Some("more") => {
                calls.push(format!("list {folder_id} more"));
                Ok(IntakeChildren {
                    observed: 4,
                    skipped_ids: vec![],
                    items: vec![
                        IntakeItem {
                            id: "slash".into(),
                            name: "Fate/Zero".into(),
                            target: FilterTarget::Directory,
                            size_bytes: None,
                            md5: None,
                            mime_type: None,
                            version: None,
                            can_list_children: true,
                        },
                        IntakeItem {
                            id: "long".into(),
                            name: "x".repeat(4097),
                            target: FilterTarget::File,
                            size_bytes: Some(100),
                            md5: None,
                            mime_type: None,
                            version: None,
                            can_list_children: true,
                        },
                        IntakeItem {
                            id: "skip-id".into(),
                            name: "skip".into(),
                            target: FilterTarget::Directory,
                            size_bytes: None,
                            md5: None,
                            mime_type: None,
                            version: None,
                            can_list_children: true,
                        },
                        IntakeItem {
                            id: "movie".into(),
                            name: "movie.mkv".into(),
                            target: FilterTarget::File,
                            size_bytes: Some(42),
                            md5: None,
                            mime_type: None,
                            version: None,
                            can_list_children: true,
                        },
                    ],
                    next_page_token: Some("another".into()),
                })
            }
            Some(_) => unreachable!("unscripted page token"),
        }
    }

    async fn check_intake_anchor(
        &self,
        _credential: &DriveCredential,
        _root: &DriveRoot,
        _entry_id: &str,
        _discards: &crate::intake::DiscardPaths,
        _deadline: tokio::time::Instant,
    ) -> DriveResult<()> {
        unreachable!("not part of previewing one page")
    }

    async fn check_key(&self, key: &SecretText) -> DriveResult<()> {
        // A file claiming this account with a key that is another's.
        if key.expose().contains("foreign") {
            return Err(refusal::AUTH_FAILED);
        }
        Ok(())
    }

    async fn open_folders(
        &self,
        _kind: DriveAccountKind,
        key: &SecretText,
        _roots: &[DriveRoot],
    ) -> DriveResult<()> {
        match *self.locked_out.lock().unwrap() {
            Some(marker) if key.expose().contains(marker) => Err(refusal::ROOT_NOT_ACCESSIBLE),
            _ => self.failure.lock().unwrap().map_or(Ok(()), Err),
        }
    }

    async fn open_stored_folders(
        &self,
        credential: &DriveCredential,
        roots: &[DriveRoot],
    ) -> DriveResult<()> {
        self.open_folders(credential.kind, &credential.key, roots)
            .await
    }

    fn retire(&self, account_id: &str, revisions_up_to: i64) {
        self.retired
            .lock()
            .unwrap()
            .push((account_id.to_owned(), revisions_up_to));
    }

    async fn folders(
        &self,
        _credential: &DriveCredential,
        _parent_id: &str,
        _page_token: Option<&str>,
    ) -> DriveResult<DriveFolders> {
        self.call()?;
        Ok(DriveFolders {
            folders: Vec::new(),
            next_page_token: None,
        })
    }
}

struct Clock;

impl DriveClock for Clock {
    fn now(&self) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 1, 2, 3, 4, 5).unwrap()
    }
}

struct Fixture {
    service: DriveConnections,
    store: Arc<Store>,
    gateway: Arc<Gateway>,
}

fn fixture_with(has_key: bool) -> Fixture {
    let store = Arc::new(Store::default());
    let gateway = Arc::new(Gateway::default());
    Fixture {
        service: DriveConnections::new(
            store.clone(),
            Arc::new(Cipher { has_key }),
            gateway.clone(),
            Arc::new(Clock),
        ),
        store,
        gateway,
    }
}

fn files(contents: &[&str]) -> Vec<SecretText> {
    contents.iter().map(|c| SecretText::new(*c)).collect()
}

fn reason(error: AppError) -> &'static str {
    match error {
        AppError::ValidationRefused { reason, .. } | AppError::NotFoundReason { reason, .. } => {
            reason
        }
        other => panic!("not a coded refusal: {other:?}"),
    }
}

#[tokio::test]
async fn a_bad_file_does_not_stop_the_others() {
    let fixture = fixture_with(true);
    let huge = "x".repeat(MAX_KEY_FILE_BYTES + 1);

    let outcomes = fixture
        .service
        .add_service_accounts(
            files(&["a@x k1", "broken", "a@x k1", &huge, "b@x k2"]),
            Some("admin".into()),
        )
        .await
        .unwrap();

    assert!(matches!(outcomes[0], KeyUploadOutcome::Accepted { .. }));
    assert_eq!(
        outcomes[1],
        KeyUploadOutcome::Invalid {
            reason: refusal::CREDENTIAL_INVALID
        }
    );
    assert_eq!(
        outcomes[2],
        KeyUploadOutcome::Duplicate {
            email: "a@x".into()
        }
    );
    assert_eq!(
        outcomes[3],
        KeyUploadOutcome::Invalid {
            reason: refusal::KEY_FILE_TOO_LARGE
        }
    );
    assert!(matches!(outcomes[4], KeyUploadOutcome::Accepted { .. }));
    let accounts = fixture.service.accounts().await.unwrap();
    assert_eq!(accounts.len(), 2);
    assert!(accounts[0].is_primary && !accounts[1].is_primary);
    // Both were created now: the order is the store's, not an invented time.
    assert_eq!(accounts[0].created_at, accounts[1].created_at);
    assert_eq!(*fixture.gateway.calls.lock().unwrap(), 0);
    let shown = format!("{outcomes:?} {accounts:?}");
    assert!(!shown.contains(SECRET), "{shown}");
}

#[tokio::test]
async fn too_many_files_and_a_missing_key_store_nothing() {
    let fixture = fixture_with(true);
    let many = vec![SecretText::new("a@x k1"); MAX_UPLOAD_FILES + 1];
    let error = fixture.service.add_service_accounts(many, None).await;
    assert_eq!(reason(error.unwrap_err()), refusal::UPLOAD_TOO_MANY_FILES);

    let without_key = fixture_with(false);
    let error = without_key
        .service
        .add_service_accounts(files(&["a@x k1"]), None)
        .await
        .unwrap_err();
    assert!(!format!("{error:?}").contains(SECRET));
    assert_eq!(reason(error), refusal::ENCRYPTION_KEY_UNAVAILABLE);
    assert!(without_key.store.accounts.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_failed_test_is_reported_and_recorded() {
    let fixture = fixture_with(true);
    fixture
        .service
        .add_service_accounts(files(&["a@x k1"]), None)
        .await
        .unwrap();
    let id = fixture.service.accounts().await.unwrap()[0].id.clone();

    let passed = fixture.service.test_account(&id).await.unwrap();
    assert_eq!(passed.reason, None);
    assert!(passed.more_drives && passed.drives[0].abilities.read);
    // The explicit test does not ride on a token browsing left behind.
    assert_eq!(*fixture.gateway.fresh_tokens.lock().unwrap(), 1);
    fixture.service.shared_drives(None).await.unwrap();
    assert_eq!(*fixture.gateway.fresh_tokens.lock().unwrap(), 1);

    *fixture.gateway.failure.lock().unwrap() = Some(refusal::AUTH_FAILED);
    let failed = fixture.service.test_account(&id).await.unwrap();
    assert_eq!(failed.reason, Some(refusal::AUTH_FAILED));
    let account = &fixture.service.accounts().await.unwrap()[0];
    assert_eq!(
        account.last_test_reason.as_deref(),
        Some(refusal::AUTH_FAILED)
    );
    assert!(account.last_tested_at.is_some());

    let missing = fixture.service.test_account("nope").await.unwrap_err();
    assert_eq!(reason(missing), refusal::ACCOUNT_NOT_FOUND);
}

#[tokio::test]
async fn a_new_key_must_belong_to_the_same_account() {
    let fixture = fixture_with(true);
    fixture
        .service
        .add_service_accounts(files(&["a@x k1"]), None)
        .await
        .unwrap();
    let id = fixture.service.accounts().await.unwrap()[0].id.clone();

    let error = fixture
        .service
        .replace_key("operator", &id, SecretText::new("b@x k9"))
        .await
        .unwrap_err();
    assert_eq!(reason(error), refusal::KEY_ACCOUNT_MISMATCH);

    fixture
        .service
        .replace_key("operator", &id, SecretText::new("a@x k2"))
        .await
        .unwrap();
    assert_eq!(fixture.service.accounts().await.unwrap()[0].key_id, "k2");
}

#[tokio::test]
async fn a_root_is_checked_in_drive_before_it_is_saved() {
    let fixture = fixture_with(true);
    let none = fixture.service.save_root("d1", "f1").await.unwrap_err();
    assert_eq!(reason(none), refusal::NO_PRIMARY_ACCOUNT);
    fixture
        .service
        .add_service_accounts(files(&["a@x k1"]), None)
        .await
        .unwrap();

    let elsewhere = fixture.service.save_root("d2", "f1").await.unwrap_err();
    assert_eq!(reason(elsewhere), refusal::ROOT_NOT_IN_DRIVE);
    let hidden = fixture.service.save_root("d1", "hidden").await.unwrap_err();
    assert_eq!(reason(hidden), refusal::FOLDER_NOT_LISTABLE);

    let top = fixture.service.save_root("d1", "d1").await.unwrap();
    assert_eq!(top.folder_name, "Films");
    fixture.service.save_root("d1", "f1").await.unwrap();
    let roots = fixture.service.roots().await.unwrap();
    assert_eq!(roots.len(), 1);
    assert_eq!(roots[0].folder_name, "Movies");
}

#[tokio::test]
async fn a_new_credential_must_open_every_chosen_folder() {
    let fixture = fixture_with(true);
    fixture
        .service
        .add_service_accounts(files(&["a@x k1", "b@x k2"]), None)
        .await
        .unwrap();
    let accounts = fixture.service.accounts().await.unwrap();
    let (main, other) = (accounts[0].id.clone(), accounts[1].id.clone());
    fixture.service.save_root("d1", "f1").await.unwrap();

    *fixture.gateway.locked_out.lock().unwrap() = Some("b@x");
    let refused = fixture.service.set_primary(&other).await.unwrap_err();
    assert_eq!(reason(refused), refusal::ROOT_NOT_ACCESSIBLE);
    *fixture.gateway.locked_out.lock().unwrap() = Some("k9");
    let refused = fixture
        .service
        .replace_key("operator", &main, SecretText::new("a@x k9"))
        .await
        .unwrap_err();
    assert_eq!(reason(refused), refusal::ROOT_NOT_ACCESSIBLE);
    let accounts = fixture.service.accounts().await.unwrap();
    assert!(accounts[0].is_primary && accounts[0].key_id == "k1");
    assert!(fixture.gateway.retired.lock().unwrap().is_empty());

    // An account that is not the main one needs no access to replace its key.
    fixture
        .service
        .replace_key("operator", &other, SecretText::new("b@x k9"))
        .await
        .unwrap();
    assert_eq!(*fixture.gateway.retired.lock().unwrap(), [(other, 1)]);
}

#[tokio::test]
async fn an_outage_or_a_missing_instance_key_keeps_its_own_code() {
    let fixture = fixture_with(true);
    fixture
        .service
        .add_service_accounts(files(&["a@x k1", "b@x k2"]), None)
        .await
        .unwrap();
    let accounts = fixture.service.accounts().await.unwrap();
    let (main, other) = (accounts[0].id.clone(), accounts[1].id.clone());
    fixture.service.save_root("d1", "f1").await.unwrap();

    *fixture.gateway.failure.lock().unwrap() = Some(refusal::RATE_LIMITED);
    let refused = fixture.service.set_primary(&other).await.unwrap_err();
    assert_eq!(reason(refused), refusal::RATE_LIMITED);

    let keyless = DriveConnections::new(
        fixture.store.clone(),
        Arc::new(Cipher { has_key: false }),
        fixture.gateway.clone(),
        Arc::new(Clock),
    );
    let test = keyless.test_account(&main).await.unwrap();
    assert_eq!(test.reason, Some(refusal::ENCRYPTION_KEY_UNAVAILABLE));
}

#[tokio::test]
async fn a_key_google_does_not_accept_for_the_account_replaces_nothing() {
    let fixture = fixture_with(true);
    fixture
        .service
        .add_service_accounts(files(&["a@x k1", "b@x k2"]), None)
        .await
        .unwrap();
    // The main account without folders, and a secondary one.
    for account in fixture.service.accounts().await.unwrap() {
        let file = SecretText::new(format!("{} foreign", account.email));
        let refused = fixture
            .service
            .replace_key("operator", &account.id, file)
            .await
            .unwrap_err();
        assert_eq!(reason(refused), refusal::AUTH_FAILED);
    }
    let accounts = fixture.service.accounts().await.unwrap();
    assert_eq!(accounts[0].key_id, "k1");
    assert_eq!(accounts[1].key_id, "k2");
    assert!(fixture.gateway.retired.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_test_of_a_replaced_key_is_not_recorded() {
    let fixture = fixture_with(true);
    fixture
        .service
        .add_service_accounts(files(&["a@x k1"]), None)
        .await
        .unwrap();
    let id = fixture.service.accounts().await.unwrap()[0].id.clone();
    let store = fixture.store.clone();
    *fixture.gateway.meanwhile.lock().unwrap() = Some(Box::new(move || {
        store.accounts.lock().unwrap()[0].0.credential_revision = 2;
    }));

    let error = fixture.service.test_account(&id).await.unwrap_err();

    assert_eq!(reason(error), refusal::CREDENTIAL_CHANGED);
    let account = &fixture.service.accounts().await.unwrap()[0];
    assert_eq!(account.last_tested_at, None);
}

#[test]
fn codes_are_distinct_screaming_snake_and_prefixed() {
    let mut seen = std::collections::HashSet::new();
    for (code, sentence) in refusal::ALL {
        assert!(seen.insert(code), "{code}");
        assert!(code.starts_with("DRIVE_"), "{code}");
        assert!(code.bytes().all(|b| b.is_ascii_uppercase() || b == b'_'));
        assert!(!sentence.is_empty());
    }
}

#[tokio::test]
async fn intake_filter_rejects_invalid_input_and_only_lists_the_selected_folder() {
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        use crate::intake::{FilterAction::*, FilterRule, FilterSyntax::*, FilterTarget::*};

        let fixture = fixture_with(true);
        let service = &fixture.service;
        service
            .add_service_accounts(files(&["a@x k1"]), None)
            .await
            .unwrap();
        service.save_root("d1", "root").await.unwrap();
        let calls = &fixture.gateway.intake_calls;
        let prior_calls = *fixture.gateway.calls.lock().unwrap();
        let rule = |action, target, syntax, pattern: &str| FilterRule {
            action,
            target,
            syntax,
            pattern: pattern.into(),
        };
        for (pattern, expected) in [
            ("[", "INTAKE_REGEX_INVALID"),
            ("(?:[a-z][0-9]){100000}", "INTAKE_REGEX_TOO_LARGE"),
        ] {
            let err = service
                .preview_intake_filter_page(
                    "root",
                    "entry",
                    vec![rule(Include, File, Regex, pattern)],
                    4,
                    None,
                )
                .await
                .unwrap_err();
            assert_eq!(err.validation_reason(), Some(expected));
        }
        assert!(calls.lock().unwrap().is_empty());
        assert_eq!(*fixture.gateway.calls.lock().unwrap(), prior_calls);
        let rules = vec![
            rule(Exclude, Directory, Glob, "/skip/"),
            rule(Include, File, Glob, "/skip/**/wanted.mkv"),
            rule(Exclude, Directory, Glob, "Fate/Zero/"),
            rule(Include, File, Glob, "x*"),
        ];
        let page = service
            .preview_intake_filter_page("root", "entry", rules.clone(), 4, None)
            .await
            .unwrap();
        assert!(page.items.is_empty());
        let cursor = page.next_cursor.unwrap();
        let mut tampered = cursor.clone().into_bytes();
        tampered[0] = if tampered[0] == b'0' { b'1' } else { b'0' };
        let tampered = String::from_utf8(tampered).unwrap();
        for (folder, draft, first, after) in [
            ("other", rules.clone(), 4, cursor.clone()),
            ("entry", rules[..1].to_vec(), 4, cursor.clone()),
            ("entry", rules.clone(), 3, cursor.clone()),
            ("entry", rules.clone(), 4, tampered),
        ] {
            let err = service
                .preview_intake_filter_page("root", folder, draft, first, Some(after))
                .await
                .unwrap_err();
            assert_eq!(err.validation_reason(), Some("INTAKE_CURSOR_INVALID"));
        }
        let page = service
            .preview_intake_filter_page("root", "entry", rules.clone(), 4, Some(cursor.clone()))
            .await
            .unwrap();
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].id, "movie");
        assert_eq!(page.rule_matches, [1, 0, 0, 0]);
        assert_eq!(page.default_matches, 1);
        assert_eq!(page.pruned_directories, 1);
        assert_eq!(page.admitted_bytes, 42);
        assert!(page.next_cursor.is_some());
        assert_eq!(page.unusable_items.len(), 2);
        let slash = &page.unusable_items[0];
        assert_eq!(slash.id, "slash");
        assert_eq!(slash.name, "Fate/Zero");
        assert_eq!(slash.code, "INTAKE_PATH_INVALID");
        let long = &page.unusable_items[1];
        assert_eq!(long.id, "long");
        assert_eq!(long.name, "x".repeat(4097));
        assert_eq!(long.code, "INTAKE_FILTER_LIMIT");

        let id = service.accounts().await.unwrap()[0].id.clone();
        service
            .replace_key("operator", &id, SecretText::new("a@x k2"))
            .await
            .unwrap();
        let err = service
            .preview_intake_filter_page("root", "entry", rules, 4, Some(cursor))
            .await
            .unwrap_err();
        assert_eq!(err.validation_reason(), Some("INTAKE_CURSOR_INVALID"));
        assert_eq!(*calls.lock().unwrap(), ["list entry", "list entry more"]);
        assert_eq!(*fixture.gateway.calls.lock().unwrap(), prior_calls);
    })
    .await
    .expect("intake preview test completes");
}

#[tokio::test]
async fn oauth_flow_is_bound_to_its_actor_and_consumed_once() {
    let fixture = fixture_with(true);
    let service = &fixture.service;
    let start = service
        .begin_oauth("admin", None, Some(SecretText::new("client-secret")), false)
        .await
        .unwrap();
    for (actor, flow_id) in [
        ("another-admin", start.flow_id.as_str()),
        ("admin", "wrong"),
    ] {
        let error = service
            .finish_oauth(actor, flow_id, SecretText::new("return-code"))
            .await
            .unwrap_err();
        assert_eq!(reason(error), refusal::OAUTH_STATE_INVALID);
    }
    assert_eq!(*fixture.gateway.calls.lock().unwrap(), 0);
    service
        .finish_oauth("admin", &start.flow_id, SecretText::new("return-code"))
        .await
        .unwrap();
    let error = service
        .finish_oauth("admin", &start.flow_id, SecretText::new("return-code"))
        .await
        .unwrap_err();
    assert_eq!(reason(error), refusal::OAUTH_STATE_INVALID);
    assert_eq!(*fixture.gateway.calls.lock().unwrap(), 1);
    let accounts = service.accounts().await.unwrap();
    assert_eq!(accounts[0].kind, DriveAccountKind::OauthUser);
    let visible = format!("{accounts:?}");
    for secret in ["client-secret", "return-code", "refresh-secret"] {
        assert!(!visible.contains(secret));
    }
}

#[tokio::test]
async fn oauth_flow_expires_on_the_injected_clock() {
    let mut fixture = fixture_with(true);
    let clock = Arc::new(TestClock(Mutex::new(Clock.now())));
    fixture.service = DriveConnections::new(
        fixture.store.clone(),
        Arc::new(Cipher { has_key: true }),
        fixture.gateway.clone(),
        clock.clone(),
    );
    let start = fixture
        .service
        .begin_oauth("admin", None, Some(SecretText::new("client-secret")), false)
        .await
        .unwrap();
    *clock.0.lock().unwrap() += chrono::TimeDelta::minutes(10);
    let error = fixture
        .service
        .finish_oauth("admin", &start.flow_id, SecretText::new("return-code"))
        .await
        .unwrap_err();
    assert_eq!(reason(error), refusal::OAUTH_STATE_INVALID);
    assert_eq!(*fixture.gateway.calls.lock().unwrap(), 0);
}

struct TestClock(Mutex<DateTime<Utc>>);

impl DriveClock for TestClock {
    fn now(&self) -> DateTime<Utc> {
        *self.0.lock().unwrap()
    }
}

#[tokio::test]
async fn oauth_reconnection_refuses_a_different_permission_id_without_writing() {
    let fixture = fixture_with(true);
    let service = &fixture.service;
    let first = service
        .begin_oauth("admin", None, Some(SecretText::new("client-secret")), false)
        .await
        .unwrap();
    service
        .finish_oauth("admin", &first.flow_id, SecretText::new("first"))
        .await
        .unwrap();
    let id = service.accounts().await.unwrap()[0].id.clone();
    fixture
        .store
        .record_test(&id, 1, Clock.now(), Some(refusal::OAUTH_REVOKED))
        .await
        .unwrap();
    let before = fixture.store.account_secret(&id).await.unwrap().unwrap();
    let reconnect = service
        .begin_oauth("admin", Some(&id), None, false)
        .await
        .unwrap();
    assert!(
        reconnect
            .authorization_url
            .ends_with("&login_hint=user@example.invalid")
    );

    // Google reports the same email but a different permission id.
    let error = service
        .finish_oauth("admin", &reconnect.flow_id, SecretText::new("different-id"))
        .await
        .unwrap_err();

    assert_eq!(reason(error), "DRIVE_OAUTH_ACCOUNT_CHANGED");
    assert_eq!(
        fixture.store.account_secret(&id).await.unwrap(),
        Some(before)
    );
    assert!(fixture.gateway.retired.lock().unwrap().is_empty());
}

#[tokio::test]
async fn oauth_cannot_reconnect_a_service_account() {
    let fixture = fixture_with(true);
    let service = &fixture.service;
    service
        .add_service_accounts(files(&["service@example.invalid key"]), None)
        .await
        .unwrap();
    let id = service.accounts().await.unwrap()[0].id.clone();
    let error = service
        .begin_oauth("admin", Some(&id), None, false)
        .await
        .unwrap_err();
    assert_eq!(reason(error), "DRIVE_OAUTH_ACCOUNT_KIND");
}

#[tokio::test]
async fn competing_oauth_reconnections_commit_only_one_credential() {
    let fixture = fixture_with(true);
    let first = fixture
        .service
        .begin_oauth("admin", None, Some(SecretText::new("client-secret")), false)
        .await
        .unwrap();
    fixture
        .service
        .finish_oauth("admin", &first.flow_id, SecretText::new("first"))
        .await
        .unwrap();
    let id = fixture.service.accounts().await.unwrap()[0].id.clone();
    let gateway = Arc::new(Gateway {
        oauth_exchange_barrier: Some(tokio::sync::Barrier::new(2)),
        ..Gateway::default()
    });
    let service = DriveConnections::new(
        fixture.store.clone(),
        Arc::new(Cipher { has_key: true }),
        gateway.clone(),
        Arc::new(Clock),
    );

    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        let a = service
            .begin_oauth("admin", Some(&id), None, false)
            .await
            .unwrap();
        let b = service
            .begin_oauth("admin", Some(&id), None, false)
            .await
            .unwrap();
        let (a, b) = tokio::join!(
            service.finish_oauth("admin", &a.flow_id, SecretText::new("a")),
            service.finish_oauth("admin", &b.flow_id, SecretText::new("b")),
        );
        let (error, winner) = match (a, b) {
            (Ok(None), Err(error)) => (error, "a"),
            (Err(error), Ok(None)) => (error, "b"),
            results => panic!("expected exactly one successful reconnection: {results:?}"),
        };
        assert_eq!(reason(error), refusal::CREDENTIAL_CHANGED);
        let (account, sealed) = fixture.store.account_secret(&id).await.unwrap().unwrap();
        assert_eq!(account.credential_revision, 2);
        assert_eq!(sealed.stored(), format!("{id}/2/refresh-secret {winner}"));
        assert_eq!(*gateway.retired.lock().unwrap(), [(id, 1)]);
    })
    .await
    .expect("both reconnections finish");
}

#[tokio::test]
async fn oauth_replacement_checks_and_preserves_primary_folders() {
    let fixture = fixture_with(true);
    let service = &fixture.service;
    let first = service
        .begin_oauth("admin", None, Some(SecretText::new("client-secret")), false)
        .await
        .unwrap();
    service
        .finish_oauth("admin", &first.flow_id, SecretText::new("first"))
        .await
        .unwrap();
    let id = service.accounts().await.unwrap()[0].id.clone();
    service.save_root("d1", "folder1").await.unwrap();
    let roots = service.roots().await.unwrap();

    *fixture.gateway.locked_out.lock().unwrap() = Some("other");
    let blocked = service
        .begin_oauth("admin", Some(&id), None, true)
        .await
        .unwrap();
    let error = service
        .finish_oauth("admin", &blocked.flow_id, SecretText::new("other"))
        .await
        .unwrap_err();
    assert_eq!(reason(error), refusal::ROOT_NOT_ACCESSIBLE);
    assert_eq!(service.accounts().await.unwrap()[0].credential_revision, 1);

    *fixture.gateway.locked_out.lock().unwrap() = None;
    let start = service
        .begin_oauth("admin", Some(&id), None, true)
        .await
        .unwrap();
    assert!(!start.authorization_url.contains("login_hint"));
    service
        .finish_oauth("admin", &start.flow_id, SecretText::new("other"))
        .await
        .unwrap();

    let accounts = service.accounts().await.unwrap();
    assert_eq!(accounts[0].id, id);
    assert_eq!(accounts[0].email, "other@example.invalid");
    assert!(accounts[0].is_primary);
    assert_eq!(accounts[0].credential_revision, 2);
    assert_eq!(service.roots().await.unwrap(), roots);
}

#[tokio::test]
async fn oauth_start_requires_encryption_and_a_revoked_refresh_is_recorded() {
    let unkeyed = fixture_with(false);
    let result = unkeyed
        .service
        .begin_oauth("admin", None, Some(SecretText::new("client-secret")), false)
        .await;
    assert_eq!(
        reason(result.unwrap_err()),
        refusal::ENCRYPTION_KEY_UNAVAILABLE
    );

    let fixture = fixture_with(true);
    let start = fixture
        .service
        .begin_oauth("admin", None, Some(SecretText::new("client-secret")), false)
        .await
        .unwrap();
    fixture
        .service
        .finish_oauth("admin", &start.flow_id, SecretText::new("return-code"))
        .await
        .unwrap();
    *fixture.gateway.failure.lock().unwrap() = Some(refusal::OAUTH_REVOKED);
    let error = fixture.service.shared_drives(None).await.unwrap_err();
    assert_eq!(reason(error), refusal::OAUTH_REVOKED);
    assert_eq!(
        fixture.service.accounts().await.unwrap()[0]
            .last_test_reason
            .as_deref(),
        Some(refusal::OAUTH_REVOKED)
    );
}

#[tokio::test]
async fn pending_oauth_flows_are_bounded_and_expiry_frees_the_slots() {
    let mut fixture = fixture_with(true);
    let clock = Arc::new(TestClock(Mutex::new(Clock.now())));
    fixture.service = DriveConnections::new(
        fixture.store.clone(),
        Arc::new(Cipher { has_key: true }),
        fixture.gateway.clone(),
        clock.clone(),
    );
    let begin = || {
        fixture
            .service
            .begin_oauth("admin", None, Some(SecretText::new("client")), false)
    };
    for _ in 0..32 {
        begin().await.unwrap();
    }
    assert_eq!(
        reason(begin().await.unwrap_err()),
        refusal::OAUTH_LIMIT_REACHED
    );
    *clock.0.lock().unwrap() += chrono::TimeDelta::minutes(10);
    begin().await.unwrap();
}

#[tokio::test]
async fn oauth_write_consent_is_explicit_and_a_readonly_reconnection_revokes_it() {
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        let fixture = fixture_with(true);
        let service = &fixture.service;
        let readonly = service
            .begin_oauth("admin", None, Some(SecretText::new("client-secret")), false)
            .await
            .unwrap();
        assert!(readonly.authorization_url.contains("scope=Readonly"));
        service
            .finish_oauth("admin", &readonly.flow_id, SecretText::new("readonly"))
            .await
            .unwrap();
        let before = service.accounts().await.unwrap().pop().unwrap();
        let id = &before.id;
        assert_eq!(before.write_access, DriveWriteAccess::default());

        let (pending, event) = service
            .set_write_access("admin", id, 0, true)
            .await
            .unwrap();
        let pending = pending.unwrap();
        assert!(event.is_none());
        assert!(pending.authorization_url.contains("scope=Write"));
        assert_eq!(service.accounts().await.unwrap()[0], before);
        *fixture.gateway.failure.lock().unwrap() = Some(refusal::OAUTH_SCOPE_MISMATCH);
        assert_eq!(
            reason(
                service
                    .finish_oauth("admin", &pending.flow_id, SecretText::new("scope-refused"))
                    .await
                    .unwrap_err()
            ),
            refusal::OAUTH_SCOPE_MISMATCH,
        );
        assert_eq!(service.accounts().await.unwrap()[0], before);
        assert_eq!(
            reason(
                service
                    .finish_oauth("admin", &pending.flow_id, SecretText::new("replayed"))
                    .await
                    .unwrap_err()
            ),
            refusal::OAUTH_STATE_INVALID,
        );
        *fixture.gateway.failure.lock().unwrap() = None;

        let (cancelled, _) = service
            .set_write_access("admin", id, 0, true)
            .await
            .unwrap();
        service
            .set_write_access("admin", id, 0, false)
            .await
            .unwrap();
        assert_eq!(
            reason(
                service
                    .finish_oauth(
                        "admin",
                        &cancelled.unwrap().flow_id,
                        SecretText::new("full")
                    )
                    .await
                    .unwrap_err()
            ),
            refusal::WRITE_REVISION_CONFLICT,
        );
        let (pending, _) = service
            .set_write_access("admin", id, 1, true)
            .await
            .unwrap();
        service
            .finish_oauth("admin", &pending.unwrap().flow_id, SecretText::new("full"))
            .await
            .unwrap();
        let granted = service.accounts().await.unwrap().pop().unwrap();
        assert_eq!(granted.credential_revision, 2);
        assert_eq!(granted.write_access.revision, 2);
        assert_eq!(granted.current_write_grant().unwrap().enabled_by, "admin");

        let reconnect = service
            .begin_oauth("admin", Some(id), None, false)
            .await
            .unwrap();
        assert!(reconnect.authorization_url.contains("scope=Readonly"));
        service
            .finish_oauth(
                "admin",
                &reconnect.flow_id,
                SecretText::new("readonly-again"),
            )
            .await
            .unwrap();
        let reconnected = service.accounts().await.unwrap().pop().unwrap();
        assert_eq!(reconnected.credential_revision, 3);
        assert_eq!(reconnected.write_access.revision, 3);
        assert!(reconnected.current_write_grant().is_none());
    })
    .await
    .expect("Drive consent handling completes");
}
