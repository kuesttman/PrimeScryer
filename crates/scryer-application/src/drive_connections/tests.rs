//! The service over an in-memory store and a scripted Google: no network, no
//! real key.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use chrono::{DateTime, TimeZone, Utc};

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
        id: &str,
        key_id: &str,
        _project_id: Option<&str>,
        secret: &SealedSecret,
        _now: DateTime<Utc>,
    ) -> AppResult<AccountWrite> {
        let mut accounts = self.accounts.lock().unwrap();
        let Some(entry) = accounts.iter_mut().find(|a| a.0.id == id) else {
            return Ok(AccountWrite::NotFound);
        };
        entry.0.key_id = key_id.to_owned();
        entry.1 = secret.clone();
        Ok(AccountWrite::Done)
    }

    async fn set_primary(&self, id: &str, _now: DateTime<Utc>) -> AppResult<AccountWrite> {
        let mut accounts = self.accounts.lock().unwrap();
        if !accounts.iter().any(|a| a.0.id == id) {
            return Ok(AccountWrite::NotFound);
        }
        for entry in accounts.iter_mut() {
            entry.0.is_primary = entry.0.id == id;
        }
        Ok(AccountWrite::Done)
    }

    async fn remove_account(&self, id: &str) -> AppResult<AccountWrite> {
        self.accounts.lock().unwrap().retain(|a| a.0.id != id);
        Ok(AccountWrite::Done)
    }

    async fn record_test(
        &self,
        id: &str,
        at: DateTime<Utc>,
        reason: Option<&str>,
    ) -> AppResult<()> {
        for entry in self.accounts.lock().unwrap().iter_mut() {
            if entry.0.id == id {
                entry.0.last_tested_at = Some(at);
                entry.0.last_test_reason = reason.map(str::to_owned);
            }
        }
        Ok(())
    }

    async fn list_roots(&self) -> AppResult<Vec<DriveRoot>> {
        Ok(self.roots.lock().unwrap().clone())
    }

    async fn save_root(&self, root: DriveRoot, _now: DateTime<Utc>) -> AppResult<AccountWrite> {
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
}

struct Cipher {
    has_key: bool,
}

impl DriveSecretCipher for Cipher {
    fn seal(&self, secret: &SecretText) -> DriveResult<SealedSecret> {
        if !self.has_key {
            return Err(refusal::ENCRYPTION_KEY_UNAVAILABLE);
        }
        Ok(SealedSecret::new(format!("sealed:{}", secret.expose())))
    }

    fn open(&self, secret: &SealedSecret) -> DriveResult<SecretText> {
        secret
            .stored()
            .strip_prefix("sealed:")
            .map(SecretText::new)
            .ok_or(refusal::SECRET_UNREADABLE)
    }
}

/// A key file here is `email key_id`; anything else is invalid.
#[derive(Default)]
struct Gateway {
    calls: Mutex<u32>,
    failure: Mutex<Option<&'static str>>,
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

    async fn shared_drives(
        &self,
        _key: &SecretText,
        _page_token: Option<&str>,
    ) -> DriveResult<SharedDrives> {
        self.call()?;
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

    async fn shared_drive_name(&self, _key: &SecretText, _id: &str) -> DriveResult<String> {
        self.call()?;
        Ok("Films".into())
    }

    async fn folder(&self, _key: &SecretText, folder_id: &str) -> DriveResult<DriveFolder> {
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

    async fn folders(
        &self,
        _key: &SecretText,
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
    // The store lists by creation time, so the upload order must be in it.
    assert!(accounts[0].created_at < accounts[1].created_at);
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
        .replace_key(&id, SecretText::new("b@x k9"))
        .await
        .unwrap_err();
    assert_eq!(reason(error), refusal::KEY_ACCOUNT_MISMATCH);

    fixture
        .service
        .replace_key(&id, SecretText::new("a@x k2"))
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
