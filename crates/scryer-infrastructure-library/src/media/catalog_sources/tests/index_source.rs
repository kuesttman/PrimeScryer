use super::*;
use crate::encryption::EncryptionKey;
use crate::media::index_source::IndexSourceStore;
use scryer_application::index_source::{PasswordChange, Secret, Settings, Store, refusal};
use std::sync::{Arc, RwLock};

on_both_engines!(index_source_roundtrip);

fn settings(name: &str, base_url: &str) -> Settings {
    Settings {
        name: name.into(),
        base_url: base_url.into(),
    }
}

async fn index_source_roundtrip(harness: &Harness) {
    let key = Arc::new(RwLock::new(Some(EncryptionKey::generate())));
    let store = IndexSourceStore::new(harness.datastore.clone(), key.clone());
    let password = "fixture-password";
    let address = "https://index.example/0:/";
    let id = store
        .insert(settings("B", address), Some(Secret(password.into())))
        .await
        .unwrap();
    store
        .insert(settings("A", "https://index.example/1:/"), None)
        .await
        .unwrap();
    let names: Vec<_> = store.list().await.unwrap();
    let names: Vec<_> = names.iter().map(|site| site.name.as_str()).collect();
    assert_eq!(names, ["A", "B"]);

    let saved = store.load(&id).await.unwrap().unwrap();
    assert!(!saved.encrypted.as_ref().unwrap().0.contains(password));
    assert_eq!(store.open(&saved).unwrap().unwrap().0, password);
    // A row edited by hand does not send the password elsewhere.
    let mut swapped = store.load(&id).await.unwrap().unwrap();
    swapped.base_url = "https://other.example/".into();
    let refused = store.open(&swapped).unwrap_err();
    assert_eq!(refused.validation_reason(), Some(refusal::VAULT));

    assert!(store.record(&saved, refusal::READ, Some(3)).await.unwrap());
    let read = store.load(&id).await.unwrap().unwrap();
    assert!(read.checked_at.is_some());
    assert_eq!(read.result_code.as_deref(), Some(refusal::READ));
    assert_eq!(read.item_count, Some(3));

    // A new name keeps the password and the last result.
    let renamed = store.update(&read, settings("C", address), PasswordChange::Keep);
    assert!(renamed.await.unwrap());
    let renamed = store.load(&id).await.unwrap().unwrap();
    assert_eq!(store.open(&renamed).unwrap().unwrap().0, password);
    assert_eq!(renamed.item_count, Some(3));
    // The previous revision writes nothing.
    assert!(!store.record(&read, refusal::TIMEOUT, None).await.unwrap());
    let stale = store.update(&read, settings("D", address), PasswordChange::Keep);
    assert!(!stale.await.unwrap());

    let moved = settings("C", "https://index.example/2:/");
    let moved = store.update(&renamed, moved, PasswordChange::Remove);
    assert!(moved.await.unwrap());
    let moved = store.load(&id).await.unwrap().unwrap();
    assert!(moved.encrypted.is_none() && store.open(&moved).unwrap().is_none());
    assert!(moved.checked_at.is_none() && moved.result_code.is_none());

    // Without a key no password is accepted.
    *key.write().unwrap() = None;
    let sealed = store.insert(
        settings("E", "https://index.example/3:/"),
        Some(Secret(password.into())),
    );
    let refused = sealed.await.unwrap_err();
    assert_eq!(refused.validation_reason(), Some(refusal::VAULT));

    assert!(store.remove(&id).await.unwrap());
    assert!(!store.remove(&id).await.unwrap());
    assert!(store.load(&id).await.unwrap().is_none());
}
