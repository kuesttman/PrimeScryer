//! The store on both engines, and the mapping of the gateway. No network.

use std::sync::{Arc, RwLock};

use chrono::{TimeZone, Utc};
use scryer_application::drive_connections::ports::{
    AccountWrite, DriveGateway, DriveRepository, DriveSecretCipher, NewDriveAccount,
};
use scryer_application::drive_connections::{
    DriveAccount, DriveAccountKind, DriveRoot, SealedSecret, SecretText, refusal,
};

use super::{DriveConnectionStore, GoogleDriveGateway, KeyedDriveSecretCipher};
use crate::encryption::EncryptionKey;
use crate::media::catalog_sources::tests::Harness;

fn new_account(id: &str, email: &str, key_id: &str) -> NewDriveAccount {
    let at = Utc.with_ymd_and_hms(2026, 1, 2, 3, 4, 5).unwrap();
    NewDriveAccount {
        account: DriveAccount {
            id: id.into(),
            kind: DriveAccountKind::ServiceAccount,
            email: email.into(),
            project_id: Some("proj".into()),
            key_id: key_id.into(),
            is_primary: false,
            last_tested_at: None,
            last_test_reason: None,
            created_at: at,
            updated_at: at,
        },
        secret: SealedSecret::new(format!("sealed-{id}")),
        created_by_user_id: None,
    }
}

async fn accounts_and_roots(harness: &Harness) {
    let store = DriveConnectionStore::new(harness.datastore.clone());
    let now = Utc.with_ymd_and_hms(2026, 2, 1, 0, 0, 0).unwrap();

    let written = store
        .insert_accounts(vec![
            new_account("b", "a@x", "k1"),
            new_account("a", "b@x", "k2"),
            new_account("c", "a@x", "k1"),
        ])
        .await
        .unwrap();
    assert_eq!(
        written,
        [
            AccountWrite::Done,
            AccountWrite::Done,
            AccountWrite::Duplicate
        ]
    );
    // The first file of the upload, whatever the ids sort like.
    let (primary, secret) = store.primary_secret().await.unwrap().unwrap();
    assert_eq!((primary.id.as_str(), secret.stored()), ("b", "sealed-b"));

    assert_eq!(
        store.set_primary("a", now).await.unwrap(),
        AccountWrite::Done
    );
    assert_eq!(
        store.set_primary("zz", now).await.unwrap(),
        AccountWrite::NotFound
    );
    store
        .record_test("a", now, Some(refusal::AUTH_FAILED))
        .await
        .unwrap();
    let (tested, _) = store.account_secret("a").await.unwrap().unwrap();
    assert!(tested.is_primary);
    assert_eq!(tested.last_tested_at, Some(now));
    assert_eq!(
        tested.last_test_reason.as_deref(),
        Some(refusal::AUTH_FAILED)
    );

    let sealed = SealedSecret::new("sealed-new");
    assert_eq!(
        store
            .replace_key("a", "k3", None, &sealed, now)
            .await
            .unwrap(),
        AccountWrite::Done
    );
    let (replaced, secret) = store.account_secret("a").await.unwrap().unwrap();
    assert_eq!(
        (replaced.key_id.as_str(), secret.stored()),
        ("k3", "sealed-new")
    );
    assert_eq!(replaced.last_tested_at, None);

    assert_eq!(store.remove_account("a").await.unwrap(), AccountWrite::Done);
    let left = store.list_accounts().await.unwrap();
    assert_eq!(left.len(), 1);
    assert!(left[0].is_primary, "the oldest one left is promoted");
    assert_eq!(
        store.remove_account("a").await.unwrap(),
        AccountWrite::NotFound
    );

    let mut root = DriveRoot {
        drive_id: "d1".into(),
        drive_name: "Films".into(),
        folder_id: "f1".into(),
        folder_name: "Movies".into(),
    };
    store.save_root(root.clone(), now).await.unwrap();
    root.folder_id = "f2".into();
    store.save_root(root.clone(), now).await.unwrap();
    assert_eq!(store.list_roots().await.unwrap(), [root]);
    store.remove_root("d1").await.unwrap();
    assert!(store.list_roots().await.unwrap().is_empty());
}

#[tokio::test]
async fn sqlite_store() {
    let harness = Harness::sqlite_with_catalog().await;
    accounts_and_roots(&harness).await;
}

#[tokio::test]
async fn postgres_store() {
    let Some(harness) = Harness::postgres_with_catalog("drive_connections").await else {
        return;
    };
    accounts_and_roots(&harness).await;
    harness.finish().await;
}

#[test]
fn the_cipher_refuses_without_a_key_and_round_trips_with_one() {
    let secret = SecretText::new("FAKE-KEY");
    let none = KeyedDriveSecretCipher::new(Arc::new(RwLock::new(None)));
    assert_eq!(
        none.seal(&secret).unwrap_err(),
        refusal::ENCRYPTION_KEY_UNAVAILABLE
    );

    let keyed = KeyedDriveSecretCipher::new(Arc::new(RwLock::new(Some(EncryptionKey::generate()))));
    let sealed = keyed.seal(&secret).unwrap();
    assert!(!sealed.stored().contains("FAKE-KEY"));
    assert_eq!(keyed.open(&sealed).unwrap().expose(), "FAKE-KEY");
    let other = KeyedDriveSecretCipher::new(Arc::new(RwLock::new(Some(EncryptionKey::generate()))));
    assert_eq!(other.open(&sealed).unwrap_err(), refusal::SECRET_UNREADABLE);
}

/// Codes of the client reach clients of the API unchanged, so each one needs
/// its sentence in the application.
#[test]
fn every_client_code_is_known_to_the_application() {
    for code in scryer_google_drive::codes::ALL {
        assert!(
            refusal::ALL.iter().any(|(known, _)| known == code),
            "{code}"
        );
    }
}

#[test]
fn an_unusable_key_file_is_refused_without_quoting_it() {
    let gateway = GoogleDriveGateway::new();
    let error = gateway
        .parse_key(r#"{"client_email": "a@x", "private_key": "FAKE-KEY"}"#)
        .unwrap_err();
    assert_eq!(error, refusal::CREDENTIAL_INVALID);
}
