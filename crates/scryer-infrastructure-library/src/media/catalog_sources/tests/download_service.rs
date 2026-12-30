use super::*;
use crate::encryption::EncryptionKey;
use crate::media::download_service::DownloadServiceStore;
use scryer_application::download_service::{Secret, Settings, Store};
use std::sync::{Arc, RwLock};

on_both_engines!(download_service_roundtrip);

async fn download_service_roundtrip(harness: &Harness) {
    let store = DownloadServiceStore::new(
        harness.datastore.clone(),
        Arc::new(RwLock::new(Some(EncryptionKey::generate()))),
    );
    let settings = Settings {
        name: "Fixture".into(),
        base_url: "http://service.example".into(),
        enabled: true,
    };
    let token = "fixture-key";
    store
        .save(settings.clone(), Some(Secret(token.into())), None)
        .await
        .unwrap();
    let connection = store.load().await.unwrap().unwrap();
    assert!(!format!("{connection:?}").contains(token));
    assert!(!connection.encrypted.as_ref().unwrap().0.contains(token));
    assert_eq!(store.open(&connection).unwrap().0, token);
    let mut swapped = store.load().await.unwrap().unwrap();
    swapped.settings.base_url.push_str("/other");
    assert!(store.open(&swapped).is_err());
    let revision = &connection.revision;
    assert!(
        store
            .save(swapped.settings, None, Some(revision))
            .await
            .is_err()
    );
    store.record(revision, "SERVICE_OK").await.unwrap();
    let checked = store.load().await.unwrap().unwrap();
    assert!(checked.checked_at.is_some());
    assert_eq!(checked.result_code.as_deref(), Some("SERVICE_OK"));
    store.save(settings, None, Some(revision)).await.unwrap();
    let edited = store.load().await.unwrap().unwrap();
    assert_eq!(store.open(&edited).unwrap().0, token);
    assert!(store.record(revision, "SERVICE_STOPPED").await.is_err());
    store.remove().await.unwrap();
    assert!(store.load().await.unwrap().is_none());
}
