use super::*;
use scryer_application::disk::{Disk, Open};

fn mixed(prefix: &str) -> Box<dyn CatalogListBody> {
    let list = String::from_utf8(films(prefix, 2))
        .unwrap()
        .replacen(USER, "seconduser", 1);
    Box::new(ScriptedBody {
        chunks: chunked(list.as_bytes(), 17),
        end: None,
        hold: None,
        block_after_empty: None,
    })
}

pub(super) async fn exercise(harness: &Harness) {
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path().join("catalog-source-files");
    let clock = Arc::new(FixedClock(Mutex::new(later(0))));
    let cipher = Arc::new(
        KeyedSourceUrlCipher::new(Arc::new(RwLock::new(Some(EncryptionKey::generate()))))
            .with_data_dir(scratch.path()),
    );
    let fetcher = Arc::new(ScriptedFetcher::default());
    let store = Arc::new(harness.store.clone());
    let start = || {
        CatalogSourcesRuntime::new(
            store.clone(),
            cipher.clone(),
            fetcher.clone(),
            Arc::new(RecordedEvents::default()),
            clock.clone(),
            Arc::new(EmptyCatalog),
        )
        .with_file_store(store.clone())
    };
    let runtime = start();
    runtime.sync.recover().await.unwrap();
    let preview = runtime
        .files
        .stage("owner", None, mixed("First"))
        .await
        .unwrap();
    let json = serde_json::to_value(preview).unwrap();
    assert!(!json.to_string().contains(PASS));
    let id = json["analysisId"].as_str().unwrap();
    assert!(runtime.files.reservations("other").reserve(id).is_err());
    let mut reservations = runtime.files.reservations("owner");
    let address = reservations.reserve(id).unwrap();
    let AccountAddress::File(file) = &address else {
        panic!("expected a local file")
    };
    let account = file.identity.account_id.clone();
    let old = root.join(format!("{}.m3ue", file.identity.id));
    let disk = Disk::process();
    let bytes = disk.read_blocking(&old).unwrap();
    for needle in [USER, PASS, "seconduser", "https://"] {
        assert!(!bytes.windows(needle.len()).any(|s| s == needle.as_bytes()));
    }
    let input = AccountInput {
        label: "Local".into(),
        kind: AccountKind::File,
        address: Some(address),
        expires_at: None,
        connections: 1,
        enabled: true,
    };
    let wake = Arc::new(tokio::sync::Notify::new());
    runtime.files.bind_sync_wake(wake.clone());
    let source = runtime
        .sources
        .create_with_analyses(
            NewSourceInput {
                name: "Mixed".into(),
                origin: NewSourceOrigin::Accounts(vec![input]),
                sync_interval_seconds: None,
                enabled: true,
            },
            None,
            Some(reservations),
        )
        .await
        .unwrap();
    bounded("creation wakes the worker", wake.notified()).await;
    assert!(runtime.files.take_sync_request());
    assert!(runtime.files.reservations("owner").reserve(id).is_err());
    let outcome = runtime
        .sync
        .run(&source.id, SyncTrigger::Manual, SyncInput::fetch(false))
        .await
        .unwrap();
    assert_eq!(activated(&outcome), (1, 2));
    runtime
        .sources
        .configure_acquisition(&source.id, true, 1)
        .await
        .unwrap();
    let offer = store
        .active_offer_page(OfferPageRequest {
            source_id: source.id.clone(),
            after: None,
            title_prefix: None,
            limit: Some(1),
        })
        .await
        .unwrap()
        .offers
        .pop()
        .unwrap();
    let target = OfferDownloadTarget::new("synthetic-target".into(), Vec::new()).unwrap();
    let reservation = OfferDownloadReservation::new(offer, target).unwrap();
    let OfferDownloadAdmission::Created(download) = store
        .reserve_offer_download(reservation, clock.now())
        .await
        .unwrap()
    else {
        panic!("reservation refused")
    };
    let ticket = store
        .offer_transfer_ticket(download, &account, clock.now())
        .await
        .unwrap()
        .unwrap();
    let pending_keys = store
        .pending_offer_transfer_keys(&source.id, 50)
        .await
        .unwrap();
    let resolver = Arc::new(OfferUrlResolver::new(
        fetcher.clone(),
        cipher.clone(),
        SyncLimits::default(),
    ));
    let url = resolver
        .resolve(OfferUrlRequest {
            source_id: ticket.source_id,
            account_id: ticket.account_id,
            account_expires_at: ticket.account_expires_at,
            revision: ticket.revision,
            encrypted_playlist: ticket.encrypted_playlist,
            requested_key: ticket.offer_key,
            pending_keys,
            fresh: true,
        })
        .await
        .unwrap();
    assert!(url.expose_raw().contains(PASS));
    assert!(!format!("{url:?}").contains(PASS));
    assert!(fetcher.opened_urls().is_empty());
    store
        .finish_offer_download(download, None, clock.now())
        .await
        .unwrap();

    let stage = |prefix: &str| {
        runtime
            .files
            .stage("owner", Some(account.clone()), mixed(prefix))
    };
    let next = serde_json::to_value(stage("Other").await.unwrap()).unwrap();
    assert_eq!(next["added"], 2);
    assert_eq!(next["removed"], 2);
    let mut reservations = runtime.files.reservations("owner");
    let AccountAddress::File(new) = reservations
        .reserve(next["analysisId"].as_str().unwrap())
        .unwrap()
    else {
        panic!("expected replacement")
    };
    let path = root.join(format!("{}.m3ue", new.identity.id));
    let update = |file| {
        AccountEdit::Update(
            account.clone(),
            AccountInput {
                label: "Local".into(),
                kind: AccountKind::File,
                address: Some(AccountAddress::File(file)),
                expires_at: None,
                connections: 1,
                enabled: true,
            },
        )
    };
    // No matching journal row: the DB must roll back even the retirement
    // which has already executed in the same transaction.
    let mut bad = new.clone();
    bad.identity.id = uuid::Uuid::new_v4().to_string();
    assert!(
        runtime
            .sources
            .edit_accounts(&source.id, update(bad))
            .await
            .is_err()
    );
    assert!(!runtime.files.take_sync_request());
    let restarted = start();
    assert_eq!(restarted.files.cleanup_step(true).await.unwrap(), 0);
    assert_eq!(disk.read_blocking(&old).unwrap(), bytes);
    let saved = restarted
        .sources
        .accounts(std::slice::from_ref(&source.id))
        .await
        .unwrap();
    assert_eq!(
        saved[0].url.as_ref().unwrap().file().unwrap().identity.id,
        old.file_stem().unwrap().to_str().unwrap()
    );

    let held = disk
        .open_blocking(&old, Open::read().without_following_links())
        .unwrap();
    #[cfg(unix)]
    assert_eq!(disk.opened_file_mode_blocking(&held), Some(0o600));
    held.try_lock_shared().unwrap();
    let changed = runtime
        .sources
        .edit_accounts_with_analyses(&source.id, update(new), Some(reservations))
        .await
        .unwrap();
    assert_eq!(changed.next_sync_at, Some(clock.now()));
    bounded("replacement wakes the worker", wake.notified()).await;
    assert!(runtime.files.take_sync_request());
    assert!(!runtime.files.take_sync_request());
    assert_eq!(restarted.files.cleanup_step(false).await.unwrap(), 0);
    assert!(disk.read_blocking(&old).is_ok());
    drop(held);
    *clock.0.lock().unwrap() = later(121);
    assert_eq!(restarted.files.cleanup_step(false).await.unwrap(), 1);
    assert_eq!(disk.uncached_blocking(&old).exists(), Some(false));
    assert!(disk.read_blocking(&path).is_ok());

    // Unconfirmed uploads survive a restart until exactly their deadline.
    let unused = serde_json::to_value(stage("Unused").await.unwrap()).unwrap();
    let AccountAddress::File(orphan) = runtime
        .files
        .reservations("owner")
        .reserve(unused["analysisId"].as_str().unwrap())
        .unwrap()
    else {
        panic!("expected file")
    };
    let pending = root.join(format!("{}.m3ue", orphan.identity.id));
    let unknown = root.join("unrecognized");
    let mut neighbor = disk.open_blocking(&unknown, Open::create_new()).unwrap();
    std::io::Write::write_all(&mut neighbor, b"keep").unwrap();
    drop(neighbor);
    *clock.0.lock().unwrap() = later(3720);
    let logs = LogCapture::default();
    async {
        for _ in 0..2 {
            assert_eq!(restarted.files.cleanup_step(true).await.unwrap(), 0);
        }
        let stray = root.join(format!("{}.part", uuid::Uuid::new_v4()));
        let mut handle = disk.open_blocking(&stray, Open::create_new()).unwrap();
        std::io::Write::write_all(&mut handle, b"abc").unwrap();
        drop(handle);
        assert_eq!(restarted.files.cleanup_step(true).await.unwrap(), 0);
        assert_eq!(disk.read_blocking(&stray).unwrap(), b"abc");
        disk.move_exclusive_blocking(&stray, &root.join("different"))
            .unwrap();
        assert_eq!(restarted.files.cleanup_step(true).await.unwrap(), 0);
        assert_eq!(restarted.files.cleanup_step(true).await.unwrap(), 0);
    }
    .with_subscriber(logs.clone())
    .await;
    let log = logs.0.lock().unwrap().clone();
    assert_eq!(log.matches(refusal::FILE_UNKNOWN).count(), 3);
    assert!(log.contains("unknown_files=1") && log.contains("unknown_bytes=4"));
    assert!(log.contains("unknown_files=2") && log.contains("unknown_bytes=7"));
    assert!(!log.contains("unrecognized"));
    assert!(disk.read_blocking(&pending).is_ok());
    *clock.0.lock().unwrap() = later(3721);
    assert_eq!(restarted.files.cleanup_step(true).await.unwrap(), 1);
    assert_eq!(disk.uncached_blocking(&pending).exists(), Some(false));
    assert!(disk.read_blocking(&path).is_ok());
    if !harness.postgres_engine() {
        let before = harness.count("SELECT total_changes() AS n", &[]).await;
        assert_eq!(restarted.files.cleanup_step(false).await.unwrap(), 0);
        assert_eq!(
            before,
            harness.count("SELECT total_changes() AS n", &[]).await
        );
    }
    restarted
        .sources
        .edit_accounts(&source.id, AccountEdit::Remove(account.clone()))
        .await
        .unwrap();
    assert_eq!(restarted.files.cleanup_step(false).await.unwrap(), 1);
    assert_eq!(disk.uncached_blocking(&path).exists(), Some(false));
    assert_eq!(disk.read_blocking(&unknown).unwrap(), b"keep");
    assert_eq!(active_offers(harness, &source.id).await, 2);
    assert_eq!(snapshot_rows(harness).await, 1);
}

pub(super) async fn neighbors(harness: &Harness) {
    use scryer_application::disk::{EntryKind, Link, LinkOutcome};
    let scratch = tempfile::tempdir().unwrap();
    let dir = scratch.path().join("catalog-source-files");
    let clock = Arc::new(FixedClock(Mutex::new(later(0))));
    let store = Arc::new(harness.store.clone());
    let runtime = CatalogSourcesRuntime::new(
        store.clone(),
        Arc::new(
            KeyedSourceUrlCipher::new(Arc::new(RwLock::new(Some(EncryptionKey::generate()))))
                .with_data_dir(scratch.path()),
        ),
        Arc::new(ScriptedFetcher::default()),
        Arc::new(RecordedEvents::default()),
        clock.clone(),
        Arc::new(EmptyCatalog),
    )
    .with_file_store(store);
    let disk = Disk::process();
    let mut paths = Vec::new();
    for title in ["Original", "Another", "Truncated"] {
        let preview = runtime
            .files
            .stage("owner", None, mixed(title))
            .await
            .unwrap();
        let json = serde_json::to_value(preview).unwrap();
        let AccountAddress::File(file) = runtime
            .files
            .reservations("owner")
            .reserve(json["analysisId"].as_str().unwrap())
            .unwrap()
        else {
            panic!("expected file")
        };
        paths.push(dir.join(format!("{}.m3ue", file.identity.id)));
    }
    disk.write_blocking(
        &paths[2],
        b"cut",
        scryer_application::disk::Replace::Allowed,
        scryer_application::disk::Access::OwnerOnly,
    )
    .unwrap();
    // Swap names under real pending rows. Neither frame authenticates as
    // the file/account pair which the cleanup was authorized to remove.
    let other = dir.join("neighbor");
    disk.move_exclusive_blocking(&paths[0], &other).unwrap();
    disk.move_exclusive_blocking(&paths[1], &paths[0]).unwrap();
    #[cfg(unix)]
    assert_eq!(
        disk.link_blocking(&other, &paths[1], Link::Symbolic)
            .unwrap(),
        LinkOutcome::Linked
    );
    #[cfg(not(unix))]
    disk.move_exclusive_blocking(&other, &paths[1]).unwrap();
    let logs = LogCapture::default();
    async {
        for at in [3600, 3720, 3840] {
            *clock.0.lock().unwrap() = later(at);
            assert_eq!(runtime.files.cleanup_step(false).await.unwrap(), 0);
        }
    }
    .with_subscriber(logs.clone())
    .await;
    assert_eq!(
        logs.0
            .lock()
            .unwrap()
            .matches("catalog file retained")
            .count(),
        3
    );
    assert_eq!(
        harness
            .count(
                "SELECT COUNT(*) AS n FROM ps_catalog_source_files WHERE discard_at = {}",
                &[harness.at(later(3960))],
            )
            .await,
        3
    );
    let mut due = 3960;
    for delay in [
        480, 960, 1920, 3840, 7680, 15360, 30720, 61440, 86400, 86400,
    ] {
        *clock.0.lock().unwrap() = later(due);
        assert_eq!(runtime.files.cleanup_step(false).await.unwrap(), 0);
        due += delay;
        assert_eq!(
            harness
                .count(
                    "SELECT COUNT(*) AS n FROM ps_catalog_source_files WHERE discard_at = {}",
                    &[harness.at(later(due))],
                )
                .await,
            3
        );
    }
    assert_eq!(disk.read_blocking(&paths[2]).unwrap(), b"cut");
    assert!(disk.uncached_blocking(&paths[0]).is(EntryKind::File));
    #[cfg(unix)]
    {
        assert!(disk.uncached_blocking(&paths[1]).is(EntryKind::Symlink));
        assert!(disk.uncached_blocking(&other).is(EntryKind::File));
    }
    assert_eq!(
        harness
            .count("SELECT COUNT(*) AS n FROM ps_catalog_source_files", &[])
            .await,
        3
    );
}

fn runtime_for(harness: &Harness, root: &std::path::Path) -> CatalogSourcesRuntime {
    let store = Arc::new(harness.store.clone());
    CatalogSourcesRuntime::new(
        store.clone(),
        Arc::new(
            KeyedSourceUrlCipher::new(Arc::new(RwLock::new(Some(EncryptionKey::generate()))))
                .with_data_dir(root),
        ),
        Arc::new(ScriptedFetcher::default()),
        Arc::new(RecordedEvents::default()),
        Arc::new(FixedClock(Mutex::new(later(0)))),
        Arc::new(EmptyCatalog),
    )
    .with_file_store(store)
}

pub(super) async fn recovery(harness: &Harness) {
    use scryer_application::disk::{Access, Replace};

    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path().join("catalog-source-files");
    let runtime = runtime_for(harness, scratch.path());
    runtime.sync.recover().await.unwrap();
    let disk = Disk::process();
    fn input<E>(label: &str, address: AccountAddress) -> AccountInput<Option<E>> {
        AccountInput {
            label: label.to_owned(),
            kind: AccountKind::File,
            address: Some(address),
            expires_at: None,
            connections: 1,
            enabled: true,
        }
    }
    let mut accounts = Vec::new();
    let mut paths = Vec::new();
    let mut reservations = runtime.files.reservations("owner");
    for (name, count) in [("Broken", 1500), ("Good", 2)] {
        let mut list = String::from_utf8(films(name, count))
            .unwrap()
            .replacen(USER, "other", 1);
        list.push_str("#EXTINF:-1,Private Film (2001)\nhttps://127.0.0.1/movie/a/b/3.mkv\n");
        let body = Box::new(ScriptedBody {
            chunks: chunked(list.as_bytes(), 8192),
            end: None,
            hold: None,
            block_after_empty: None,
        });
        let preview = runtime.files.stage("owner", None, body).await.unwrap();
        let json = serde_json::to_value(preview).unwrap();
        assert_eq!(json["rejected"], 1);
        assert!(!json.to_string().contains("127.0.0.1"));
        let address = reservations
            .reserve(json["analysisId"].as_str().unwrap())
            .unwrap();
        let AccountAddress::File(file) = &address else {
            panic!("missing file")
        };
        paths.push(root.join(format!("{}.m3ue", file.identity.id)));
        accounts.push(input(name, address));
    }
    let source = runtime
        .sources
        .create_with_analyses(
            NewSourceInput {
                name: "Recovery".into(),
                origin: NewSourceOrigin::Accounts(accounts),
                sync_interval_seconds: None,
                enabled: true,
            },
            None,
            Some(reservations),
        )
        .await
        .unwrap();
    let ids = std::slice::from_ref(&source.id);
    let account = runtime.sources.accounts(ids).await.unwrap()[0].id.clone();

    // Corrupt only the terminal frame, after a batch has reached the store.
    let mut bytes = disk.read_blocking(&paths[0]).unwrap();
    bytes.pop();
    disk.write_blocking(&paths[0], &bytes, Replace::Allowed, Access::OwnerOnly)
        .unwrap();
    let outcome = runtime
        .sync
        .run(&source.id, SyncTrigger::Manual, SyncInput::fetch(false))
        .await
        .unwrap();
    assert_eq!(activated(&outcome), (1, 2));
    assert!(matches!(
        harness
            .store
            .reset_building_offers(&source.id, &snapshot_of(&outcome))
            .await
            .unwrap(),
        OfferBatchOutcome::NotBuilding
    ));
    assert_eq!(active_offers(harness, &source.id).await, 2);
    assert!(matches!(
        outcome,
        SyncRunOutcome::Activated {
            entries_rejected: 1,
            ..
        }
    ));
    assert!(
        runtime
            .sources
            .get(&source.id)
            .await
            .unwrap()
            .next_sync_at
            .is_some()
    );

    let absent = root.join("retained");
    disk.move_exclusive_blocking(&paths[0], &absent).unwrap();
    for restore in [false, true] {
        if restore {
            // ResetOnRestore removes the journal but keeps the FILE accounts.
            harness
                .exec("DELETE FROM ps_catalog_source_files", vec![])
                .await;
            assert!(
                runtime.sources.accounts(ids).await.unwrap()[0]
                    .url
                    .is_none()
            );
            let outcome = runtime
                .sync
                .run(&source.id, SyncTrigger::Manual, SyncInput::fetch(false))
                .await
                .unwrap();
            assert_eq!(failed(&outcome), refusal::FILE_UPLOAD_REQUIRED);
            assert!(
                runtime
                    .sources
                    .get(&source.id)
                    .await
                    .unwrap()
                    .next_sync_at
                    .is_none()
            );
        }
        let preview = runtime
            .files
            .stage("owner", Some(account.clone()), mixed("Recovered"))
            .await
            .unwrap();
        let json = serde_json::to_value(preview).unwrap();
        assert!(json.get("added").is_none() && json.get("removed").is_none());
        let mut reservations = runtime.files.reservations("owner");
        let address = reservations
            .reserve(json["analysisId"].as_str().unwrap())
            .unwrap();
        let AccountAddress::File(file) = &address else {
            panic!("missing replacement")
        };
        let path = root.join(format!("{}.m3ue", file.identity.id));
        runtime
            .sources
            .edit_accounts_with_analyses(
                &source.id,
                AccountEdit::Update(account.clone(), input("Recovered", address)),
                Some(reservations),
            )
            .await
            .unwrap();
        assert!(
            runtime.sources.accounts(ids).await.unwrap()[0]
                .url
                .is_some()
        );
        assert_eq!(
            runtime.sources.get(&source.id).await.unwrap().next_sync_at,
            Some(later(0))
        );
        paths.push(path);
    }
    let recovered = runtime
        .sync
        .run(&source.id, SyncTrigger::Schedule, SyncInput::fetch(false))
        .await
        .unwrap();
    assert_eq!(activated(&recovered).1, 2);
    assert_eq!(
        harness
            .exec(
                "DELETE FROM ps_catalog_sources WHERE id = {}",
                vec![SqlArg::Text(source.id)]
            )
            .await,
        1
    );
    assert_eq!(runtime.files.cleanup_step(true).await.unwrap(), 1);
    assert_eq!(
        disk.uncached_blocking(paths.last().unwrap()).exists(),
        Some(false)
    );
    for neighbor in [&absent, &paths[1], &paths[2]] {
        assert!(disk.read_blocking(neighbor).is_ok());
    }
}

pub(super) async fn failed_upload_size(harness: &Harness) {
    let scratch = tempfile::tempdir().unwrap();
    let runtime = runtime_for(harness, scratch.path());
    let body = Box::new(ScriptedBody {
        chunks: chunked(&films("Partial", 1500), 8192),
        end: Some(CatalogRefusal::new(refusal::SYNC_INTERRUPTED)),
        hold: None,
        block_after_empty: None,
    });
    let error = runtime
        .files
        .stage("owner", None, body)
        .await
        .err()
        .unwrap();
    assert_eq!(error.reason(), Some(refusal::SYNC_INTERRUPTED));
    let rows = harness
        .rows(
            "SELECT id, size_bytes, discard_at FROM ps_catalog_source_files WHERE pending = 1",
            &[],
        )
        .await;
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    let id = row.text("id").unwrap();
    let part = scratch
        .path()
        .join("catalog-source-files")
        .join(format!("{id}.part"));
    let bytes = Disk::process().read_blocking(&part).unwrap();
    assert!(!bytes.is_empty());
    assert_eq!(row.i64("size_bytes").unwrap(), bytes.len() as i64);
    assert_eq!(row.timestamp("discard_at").unwrap(), later(3600));
}

pub(super) async fn capacity(harness: &Harness) {
    let scratch = tempfile::tempdir().unwrap();
    let runtime = runtime_for(harness, scratch.path());
    let stage = |target| runtime.files.stage("owner", target, mixed("Pending"));
    let missing = stage(Some("absent".to_owned())).await.err().unwrap();
    assert_eq!(missing.reason(), Some(refusal::ACCOUNT_NOT_FOUND));
    let mut tickets = Vec::new();
    for _ in 0..4 {
        let json = serde_json::to_value(stage(None).await.unwrap()).unwrap();
        tickets.push(json["analysisId"].as_str().unwrap().to_owned());
    }
    // A convertible preview writes no file and must leave all four tickets intact.
    let body = Box::new(ScriptedBody {
        chunks: chunked(&films("Xtream", 1), 17),
        end: None,
        hold: None,
        block_after_empty: None,
    });
    let preview = runtime.files.analyze("owner", body).await.unwrap();
    let json = serde_json::to_value(preview).unwrap();
    assert_eq!(json["convertible"], true);
    let xtream = json["analysisId"].as_str().unwrap();
    assert_eq!(
        stage(None).await.err().unwrap().reason(),
        Some(refusal::FILE_PENDING_LIMIT)
    );
    assert!(runtime.files.reservations("owner").reserve(xtream).is_ok());
    for id in &tickets {
        assert!(runtime.files.reservations("owner").reserve(id).is_ok());
    }
    // Simulate four maximum-size pending files after a restart.
    harness
        .exec(
            "UPDATE ps_catalog_source_files SET size_bytes = 536870912",
            vec![],
        )
        .await;
    let restarted = runtime_for(harness, scratch.path());
    let error = restarted
        .files
        .stage("owner", None, mixed("Overflow"))
        .await
        .err()
        .unwrap();
    assert_eq!(error.reason(), Some(refusal::FILE_PENDING_LIMIT));
    assert_eq!(
        harness
            .count(
                "SELECT COUNT(*) AS n FROM ps_catalog_source_files WHERE pending = 1",
                &[]
            )
            .await,
        4
    );
    assert_eq!(restarted.files.cleanup_step(false).await.unwrap(), 0);

    // A failed lookup must not tell the operator the account disappeared.
    harness
        .exec(
            "ALTER TABLE ps_catalog_source_files RENAME TO unavailable_files",
            vec![],
        )
        .await;
    let failure = restarted
        .files
        .stage("other", Some("absent".to_owned()), mixed("Lookup"))
        .await
        .err()
        .unwrap();
    assert_eq!(
        failure.repository_kind(),
        Some(scryer_application::RepositoryErrorKind::MissingTable)
    );
}
