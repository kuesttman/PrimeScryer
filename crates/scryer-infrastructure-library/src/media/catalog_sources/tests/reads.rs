use scryer_application::catalog_sources::offer_downloads::{
    CatalogOfferDownloadRepository, CatalogOfferJobState, OfferDownloadAdmission,
    OfferDownloadReservation, OfferDownloadTarget,
};
use scryer_application::catalog_sources::ports::{
    ActivationOutcome, CatalogSnapshotSyncRepository, CatalogSourceReadRepository,
    CatalogSourceRepository, OfferPage, OfferPageCursor, OfferPageRequest, SnapshotActivation,
};
use scryer_application::catalog_sources::{
    CatalogSnapshot, ComparisonStatus, OfferKind, SnapshotStatus, SyncTrigger, refusal,
};
use scryer_application::{
    AppError, AppResult, CanonicalDownloadIdentityDisposition, DownloadSubmission,
    DownloadSubmissionIdentity, DownloadSubmissionPurpose, DownloadSubmissionRepository,
    EpisodeMerge, ShowRepository, SubmissionScope,
};
use scryer_domain::ProfileSlot;
use scryer_infrastructure_workflow::stores::DownloadSubmissionStore;

use super::super::reads::{HISTORY_BEFORE_SQL, HISTORY_SQL, offer_page_statement};
use super::{Harness, counts, key, later, now, offer_writes_of};
use crate::media::shows::store::ShowStore;
use crate::queries::sql_runtime::SqlArg;

on_both_engines!(
    active_entries_follow_the_active_snapshot,
    concurrent_offer_requests_reserve_one_download,
    history_prunes_only_old_closed_offer_requests,
    startup_reconciles_orphaned_and_terminal_offer_requests,
    the_history_pages_newest_first,
    the_offer_page_is_ordered_and_its_cursor_is_stable,
    an_offer_page_cursor_goes_stale_when_another_snapshot_activates,
    the_offer_page_filters_by_title_prefix,
    an_offer_page_without_offers_still_reads_the_state,
    the_history_is_served_by_the_generation_index,
    the_offer_page_is_served_by_the_title_index,
);

on_both_engines_with_catalog!(
    closed_offer_transfer_keeps_the_original_import_target,
    a_target_merged_after_it_was_checked_is_refused,
    a_merge_waits_until_the_reserved_submission_is_bound,
    a_merge_can_retry_after_an_orphaned_reservation_is_closed,
    a_merge_can_retry_after_an_unconfirmed_intent_is_released,
);

fn titles(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

/// Builds and activates a snapshot of `source_id` with one offer per title;
/// returns the titles as the store normalized them.
async fn active_with(
    harness: &Harness,
    source_id: &str,
    snapshot_id: &str,
    values: &[&str],
) -> Vec<String> {
    harness.claimed(source_id, snapshot_id).await;
    let writes = offer_writes_of(&titles(values));
    let normalized = writes
        .iter()
        .map(|offer| offer.title_normalized().to_owned())
        .collect();
    harness
        .store
        .write_offer_batch(source_id, snapshot_id, writes)
        .await
        .expect("the batch is written");
    let accepted = i64::try_from(values.len()).expect("small");
    let outcome = harness
        .store
        .activate_snapshot(
            SnapshotActivation {
                source_id: source_id.to_owned(),
                snapshot_id: snapshot_id.to_owned(),
                counts: counts(accepted),
                key_fingerprint: key('f'),
            },
            now(),
        )
        .await
        .expect("activate");
    assert!(matches!(outcome, ActivationOutcome::Activated { .. }));
    normalized
}

fn request(
    source_id: &str,
    after: Option<OfferPageCursor>,
    prefix: Option<&str>,
    limit: i64,
) -> OfferPageRequest {
    OfferPageRequest {
        source_id: source_id.to_owned(),
        after,
        title_prefix: prefix.map(str::to_owned),
        limit: Some(limit),
    }
}

async fn page(harness: &Harness, request: OfferPageRequest) -> AppResult<OfferPage> {
    harness.store.active_offer_page(request).await
}

async fn concurrent_offer_requests_reserve_one_download(harness: &Harness) {
    let source = harness.source("src-a", "Synthetic source").await;
    active_with(harness, &source.id, "snapshot-a", &["Example Film (2024)"]).await;
    let offer = page(harness, request(&source.id, None, None, 1))
        .await
        .unwrap()
        .offers
        .pop()
        .unwrap();
    let target = OfferDownloadTarget::new("title-a".into(), Vec::new()).unwrap();
    let reserve = || OfferDownloadReservation::new(offer.clone(), target.clone()).unwrap();
    let store = &harness.store;
    assert_eq!(
        store
            .reserve_offer_download(reserve(), now())
            .await
            .unwrap(),
        OfferDownloadAdmission::Unauthorized
    );
    store
        .configure_source_acquisition(&source.id, true, 1, now())
        .await
        .unwrap();

    let (a, b) = tokio::join!(
        store.reserve_offer_download(reserve(), now()),
        store.reserve_offer_download(reserve(), now()),
    );
    let download_id = match (a.unwrap(), b.unwrap()) {
        (OfferDownloadAdmission::Created(created), OfferDownloadAdmission::Existing(existing))
        | (OfferDownloadAdmission::Existing(existing), OfferDownloadAdmission::Created(created)) => {
            assert_eq!(created, existing);
            created
        }
        outcomes => panic!("expected one creation and one duplicate, got {outcomes:?}"),
    };
    active_with(harness, &source.id, "snapshot-b", &["Example Film (2024)"]).await;
    assert_eq!(
        store
            .reserve_offer_download(reserve(), now())
            .await
            .unwrap(),
        OfferDownloadAdmission::Withdrawn
    );
    let refreshed = page(harness, request(&source.id, None, None, 1))
        .await
        .unwrap()
        .offers
        .pop()
        .unwrap();
    assert_ne!(refreshed.id, offer.id);
    assert_eq!(refreshed.offer_key, offer.offer_key);
    assert_eq!(
        store
            .reserve_offer_download(
                OfferDownloadReservation::new(refreshed, target).unwrap(),
                now()
            )
            .await
            .unwrap(),
        OfferDownloadAdmission::Existing(download_id)
    );
}

/// `title-a`, a series with these episodes.
async fn series_with(harness: &Harness, episodes: &[&str]) {
    harness
        .exec(
            "INSERT INTO titles (id, name, name_normalized, facet, monitored, status, tags,
                                 external_ids, created_at, library_id, root_folder_id)
             VALUES ('title-a', 'Example Series', 'example series', 'series', TRUE, 'active',
                     '[]', '[]', '2026-01-01T00:00:00Z', 'library-synthetic', 'root-synthetic')",
            Vec::new(),
        )
        .await;
    for (number, id) in episodes.iter().enumerate() {
        harness
            .exec(
                "INSERT INTO episodes (id, title_id, episode_type, season_number, episode_number,
                                       monitored, created_at)
                 VALUES ({}, 'title-a', 'standard', '1', {}, TRUE, '2026-01-01T00:00:00Z')",
                vec![
                    SqlArg::Text((*id).to_owned()),
                    SqlArg::Text((number + 1).to_string()),
                ],
            )
            .await;
    }
}

/// Requests for `episode-old` and `episode-live` of `title-a`, checked while
/// both are in the catalog.
async fn checked_episode_requests(harness: &Harness) -> Vec<OfferDownloadReservation> {
    series_with(harness, &["episode-old", "episode-live"]).await;
    let source = harness.source("src-a", "Synthetic source").await;
    active_with(
        harness,
        &source.id,
        "snapshot-a",
        &["Example Series S01E03"],
    )
    .await;
    harness
        .store
        .configure_source_acquisition(&source.id, true, 1, now())
        .await
        .unwrap();
    let offer = page(harness, request(&source.id, None, None, 1))
        .await
        .unwrap()
        .offers
        .pop()
        .unwrap();
    ["episode-old", "episode-live"]
        .map(|episode| {
            let target =
                OfferDownloadTarget::new("title-a".to_owned(), vec![episode.to_owned()]).unwrap();
            OfferDownloadReservation::new(offer.clone(), target).unwrap()
        })
        .into()
}

/// The episodes of every reservation.
async fn reserved_episodes(harness: &Harness) -> Vec<String> {
    harness
        .rows(
            "SELECT target_episode_ids FROM ps_catalog_offer_downloads ORDER BY target_episode_ids",
            &[],
        )
        .await
        .iter()
        .map(|row| row.text("target_episode_ids").unwrap())
        .collect()
}

/// The submission reads the episode before the transaction that reserves it,
/// and a hydration merges the row in between.
async fn a_target_merged_after_it_was_checked_is_refused(harness: &Harness) {
    let requests = checked_episode_requests(harness).await;
    let live = requests[1].download_id();
    let merge = EpisodeMerge {
        from: "episode-old".to_owned(),
        into: "episode-live".to_owned(),
    };
    let retired = ShowStore::new(harness.datastore.clone())
        .merge_episodes("title-a", &[merge])
        .await
        .unwrap();
    assert_eq!(retired, ["episode-old"]);

    let admissions = harness
        .store
        .reserve_offer_downloads(requests, now())
        .await
        .unwrap();
    assert_eq!(
        admissions,
        [
            OfferDownloadAdmission::TargetGone,
            OfferDownloadAdmission::Created(live),
        ]
    );
    assert_eq!(reserved_episodes(harness).await, [r#"["episode-live"]"#]);
}

async fn a_merge_waits_until_the_reserved_submission_is_bound(harness: &Harness) {
    let request = checked_episode_requests(harness).await.remove(0);
    let download_id = request.download_id();
    assert_eq!(
        harness
            .store
            .reserve_offer_download(request, now())
            .await
            .unwrap(),
        OfferDownloadAdmission::Created(download_id)
    );

    let shows = ShowStore::new(harness.datastore.clone());
    let merge = [EpisodeMerge {
        from: "episode-old".into(),
        into: "episode-live".into(),
    }];
    assert!(
        shows
            .merge_episodes("title-a", &merge)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(reserved_episodes(harness).await, [r#"["episode-old"]"#]);

    let submissions = DownloadSubmissionStore::new(harness.datastore.clone());
    let mut submission = pending_submission(download_id);
    submissions
        .record_pending_submission(submission.clone())
        .await
        .unwrap();
    assert!(
        shows
            .merge_episodes("title-a", &merge)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(reserved_episodes(harness).await, [r#"["episode-old"]"#]);

    // The downloader can finish before its acceptance reaches the caller.
    harness
        .store
        .finish_offer_download(download_id, None, later(1))
        .await
        .unwrap();
    assert!(
        shows
            .merge_episodes("title-a", &merge)
            .await
            .unwrap()
            .is_empty()
    );

    // An observer can bind the client job without persisting acceptance.
    assert_eq!(
        harness
            .exec(
                "UPDATE download_client_bindings SET native_item_id = {} WHERE download_id = {}",
                vec![
                    SqlArg::Text("job-a".into()),
                    SqlArg::Text(download_id.to_string())
                ],
            )
            .await,
        1
    );
    assert!(
        shows
            .merge_episodes("title-a", &merge)
            .await
            .unwrap()
            .is_empty()
    );

    submission.download_client_item_id = "job-a".into();
    let identity = DownloadSubmissionIdentity {
        download_id: Some(download_id.to_wire()),
    };
    assert_eq!(
        submissions
            .record_submission_with_identity(submission, identity, None)
            .await
            .unwrap(),
        CanonicalDownloadIdentityDisposition::Requested
    );
    assert_eq!(
        shows.merge_episodes("title-a", &merge).await.unwrap(),
        ["episode-old"]
    );
    assert_eq!(reserved_episodes(harness).await, [r#"["episode-live"]"#]);
    let stored = submissions
        .find_by_canonical_download_id(&download_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        stored.scope,
        SubmissionScope::Episode {
            episode_id: "episode-live".into()
        }
    );
}

async fn a_merge_can_retry_after_an_orphaned_reservation_is_closed(harness: &Harness) {
    let request = checked_episode_requests(harness).await.remove(0);
    let download_id = request.download_id();
    assert_eq!(
        harness
            .store
            .reserve_offer_download(request, now())
            .await
            .unwrap(),
        OfferDownloadAdmission::Created(download_id)
    );
    let shows = ShowStore::new(harness.datastore.clone());
    let merge = [EpisodeMerge {
        from: "episode-old".into(),
        into: "episode-live".into(),
    }];
    assert!(
        shows
            .merge_episodes("title-a", &merge)
            .await
            .unwrap()
            .is_empty()
    );
    harness
        .store
        .reconcile_offer_downloads(&Default::default(), later(1), &|_| {})
        .await
        .unwrap();
    assert_eq!(
        shows.merge_episodes("title-a", &merge).await.unwrap(),
        ["episode-old"]
    );
}

fn pending_submission(
    download_id: scryer_domain::download_identity::DownloadId,
) -> DownloadSubmission {
    DownloadSubmission {
        download_id,
        title_id: "title-a".into(),
        facet: "series".into(),
        download_client_id: Some("client-a".into()),
        download_client_type: "synthetic".into(),
        download_client_item_id: String::new(),
        source_hint: None,
        source_provider_id: None,
        source_provider_name: None,
        source_kind: None,
        source_title: None,
        info_hash: None,
        release_size_bytes: None,
        release_listing_json: None,
        request_signature: None,
        purpose: DownloadSubmissionPurpose::OperatorQueued,
        scope: SubmissionScope::Episode {
            episode_id: "episode-old".into(),
        },
        profile_slot: ProfileSlot::main(),
    }
}

async fn a_merge_can_retry_after_an_unconfirmed_intent_is_released(harness: &Harness) {
    let request = checked_episode_requests(harness).await.remove(0);
    let download_id = request.download_id();
    assert_eq!(
        harness
            .store
            .reserve_offer_download(request, now())
            .await
            .unwrap(),
        OfferDownloadAdmission::Created(download_id)
    );
    let shows = ShowStore::new(harness.datastore.clone());
    let merge = [EpisodeMerge {
        from: "episode-old".into(),
        into: "episode-live".into(),
    }];
    let submissions = DownloadSubmissionStore::new(harness.datastore.clone());
    submissions
        .record_pending_submission(pending_submission(download_id))
        .await
        .unwrap();
    assert!(
        shows
            .merge_episodes("title-a", &merge)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        submissions
            .release_unconfirmed_submission(&download_id)
            .await
            .unwrap()
    );
    assert_eq!(
        shows.merge_episodes("title-a", &merge).await.unwrap(),
        ["episode-old"]
    );
    assert_eq!(reserved_episodes(harness).await, [r#"["episode-live"]"#]);
}

async fn closed_offer_transfer_keeps_the_original_import_target(harness: &Harness) {
    series_with(harness, &["episode-a", "episode-b"]).await;
    let store = &harness.store;
    let source = harness.source("src-a", "Synthetic source").await;
    active_with(
        harness,
        &source.id,
        "snapshot-a",
        &["Example Series S01E03"],
    )
    .await;
    store
        .configure_source_acquisition(&source.id, true, 1, now())
        .await
        .unwrap();
    let offer = page(harness, request(&source.id, None, None, 1))
        .await
        .unwrap()
        .offers
        .pop()
        .unwrap();
    let target = OfferDownloadTarget::new(
        "title-a".to_owned(),
        vec!["episode-b".to_owned(), "episode-a".to_owned()],
    )
    .unwrap();
    let reservation = OfferDownloadReservation::new(offer, target.clone()).unwrap();
    let download_id = reservation.download_id();
    assert_eq!(store.offer_import_target(download_id).await.unwrap(), None);
    assert_eq!(
        store
            .reserve_offer_download(reservation, now())
            .await
            .unwrap(),
        OfferDownloadAdmission::Created(download_id)
    );
    store
        .finish_offer_download(download_id, None, later(20))
        .await
        .unwrap()
        .expect("close the transfer reservation");
    active_with(
        harness,
        &source.id,
        "snapshot-b",
        &["Another Series S02E04"],
    )
    .await;

    assert_eq!(
        store.offer_import_target(download_id).await.unwrap(),
        Some(target)
    );
}

async fn offer_import_lock_excludes_another_store(
    first: &super::super::CatalogSourceStore,
    second: &super::super::CatalogSourceStore,
) {
    let id = scryer_domain::download_identity::DownloadId::new();
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        let guard = first
            .try_lock_offer_import(id)
            .await
            .unwrap()
            .expect("first claim");
        assert!(second.try_lock_offer_import(id).await.unwrap().is_none());
        guard.release().await;
        let next_id = scryer_domain::download_identity::DownloadId::new();
        let next = second
            .try_lock_offer_import(next_id)
            .await
            .unwrap()
            .expect("the next offer can acquire immediately after release");
        next.release().await;
    })
    .await
    .expect("the first guard released its claim");
}

#[tokio::test]
async fn sqlite_file_offer_import_lock_excludes_another_store() {
    let directory = tempfile::tempdir().unwrap();
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(directory.path().join("fixture.db"))
        .create_if_missing(true);
    let first = sqlx::SqlitePool::connect_with(options.clone())
        .await
        .unwrap();
    let second = sqlx::SqlitePool::connect_with(options).await.unwrap();
    let store = |pool| {
        super::super::CatalogSourceStore::new(super::super::StoreDatastore::sqlite(
            pool,
            std::sync::Arc::new(tokio::sync::Mutex::new(())),
        ))
    };
    offer_import_lock_excludes_another_store(&store(first), &store(second)).await;
}

#[tokio::test]
#[ignore = "requires SCRYER_TEST_POSTGRES_URL pointing to an isolated PostgreSQL test database"]
async fn postgres_offer_import_lock_excludes_another_store() {
    let Some(harness) = Harness::postgres("offer_import_lock").await else {
        return;
    };
    let other = super::super::CatalogSourceStore::new(harness.datastore.clone());
    offer_import_lock_excludes_another_store(&harness.store, &other).await;
    harness.finish().await;
}

async fn history_prunes_only_old_closed_offer_requests(harness: &Harness) {
    let source = harness.source("src-a", "Synthetic source").await;
    active_with(harness, &source.id, "snapshot-a", &["Example Film (2024)"]).await;
    let offer = page(harness, request(&source.id, None, None, 1))
        .await
        .unwrap()
        .offers
        .pop()
        .unwrap();
    harness
        .store
        .configure_source_acquisition(&source.id, true, 1, now())
        .await
        .unwrap();
    for (title, closed_at) in [
        ("closed-old", Some(later(10))),
        ("closed-recent", Some(later(30))),
        ("open", None),
    ] {
        let target = OfferDownloadTarget::new(title.into(), Vec::new()).unwrap();
        let reservation = OfferDownloadReservation::new(offer.clone(), target).unwrap();
        let OfferDownloadAdmission::Created(id) = harness
            .store
            .reserve_offer_download(reservation, now())
            .await
            .unwrap()
        else {
            panic!("expected an isolated request")
        };
        if let Some(closed_at) = closed_at {
            harness
                .exec(
                    "UPDATE ps_catalog_offer_downloads SET closed_at = {} WHERE download_id = {}",
                    vec![
                        super::super::time_arg(harness.store.postgres(), closed_at),
                        SqlArg::Text(id.as_str()),
                    ],
                )
                .await;
        }
    }
    assert_eq!(
        harness
            .store
            .prune_closed_offer_downloads(later(20))
            .await
            .unwrap(),
        1
    );
    let rows = harness
        .rows(
            "SELECT target_title_id FROM ps_catalog_offer_downloads ORDER BY target_title_id",
            &[],
        )
        .await;
    assert_eq!(
        rows.iter()
            .map(|row| row.text("target_title_id").unwrap())
            .collect::<Vec<_>>(),
        ["closed-recent", "open"]
    );
    assert_eq!(
        harness
            .store
            .prune_closed_offer_downloads(later(20))
            .await
            .unwrap(),
        0
    );
}

async fn startup_reconciles_orphaned_and_terminal_offer_requests(harness: &Harness) {
    let store = &harness.store;
    let source = harness.source("src-a", "Synthetic source").await;
    active_with(harness, &source.id, "snapshot-a", &["Example Film"]).await;
    store
        .configure_source_acquisition(&source.id, true, 1, now())
        .await
        .unwrap();
    let offer = page(harness, request(&source.id, None, None, 1))
        .await
        .unwrap()
        .offers
        .pop()
        .unwrap();
    let mut jobs = std::collections::HashMap::new();
    for (title, state) in [
        ("open", Some(CatalogOfferJobState::Active)),
        ("finished", Some(CatalogOfferJobState::Completed)),
        ("failed", Some(CatalogOfferJobState::Failed)),
        ("orphan", None),
    ] {
        let target = OfferDownloadTarget::new(title.into(), Vec::new()).unwrap();
        let reservation = OfferDownloadReservation::new(offer.clone(), target).unwrap();
        let OfferDownloadAdmission::Created(id) = store
            .reserve_offer_download(reservation, now())
            .await
            .unwrap()
        else {
            panic!("expected independent reservation");
        };
        if let Some(state) = state {
            jobs.insert(id, state);
        }
    }
    store
        .reconcile_offer_downloads(&jobs, later(20), &|keys| {
            assert_eq!(keys.len(), 3);
            assert!(
                keys.iter()
                    .all(|(id, key)| id == &source.id && key == &offer.offer_key)
            );
        })
        .await
        .unwrap();
    let rows = harness
        .rows(
            "SELECT target_title_id FROM ps_catalog_offer_downloads WHERE closed_at IS NULL",
            &[],
        )
        .await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].text("target_title_id").unwrap(), "open");
    store
        .reconcile_offer_downloads(&jobs, later(21), &|_| panic!("no new closures"))
        .await
        .unwrap();
}

/// SQLite has one writer at a time. PostgreSQL would read the row a merge in
/// progress is about to remove, so the reservation waits for its end.
#[tokio::test]
async fn postgres_a_reservation_waits_for_the_merge_of_its_episode() {
    use crate::queries::sql_runtime::StoreDatastore;

    const BOUND: std::time::Duration = std::time::Duration::from_secs(120);
    let Some(harness) = Harness::postgres_with_catalog("offer_reserve_merge").await else {
        return;
    };
    let StoreDatastore::Postgres { pool } = &harness.datastore else {
        unreachable!("PostgreSQL fixture");
    };
    let mut requests = checked_episode_requests(&harness).await;
    requests.truncate(1);

    let mut merge_tx = pool.begin().await.unwrap();
    let holder_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *merge_tx)
        .await
        .unwrap();
    sqlx::query("SELECT id FROM episodes WHERE title_id = 'title-a' ORDER BY id FOR UPDATE")
        .execute(&mut *merge_tx)
        .await
        .unwrap();
    sqlx::query("DELETE FROM episodes WHERE id = 'episode-old'")
        .execute(&mut *merge_tx)
        .await
        .unwrap();

    let store = harness.store.clone();
    let reserving =
        tokio::spawn(async move { store.reserve_offer_downloads(requests, now()).await });
    tokio::time::timeout(BOUND, async {
        loop {
            assert!(!reserving.is_finished(), "the reservation ignored the merge");
            let blocked: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM pg_stat_activity WHERE $1 = ANY(pg_blocking_pids(pid)))",
            )
            .bind(holder_pid)
            .fetch_one(pool)
            .await
            .unwrap();
            if blocked {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the reservation waits on the episode");
    merge_tx.commit().await.unwrap();
    let admissions = tokio::time::timeout(BOUND, reserving)
        .await
        .expect("the reservation resumes after the merge")
        .unwrap()
        .unwrap();
    assert_eq!(admissions, [OfferDownloadAdmission::TargetGone]);
    assert!(reserved_episodes(&harness).await.is_empty());
    harness.finish().await;
}

#[tokio::test]
async fn postgres_offer_download_closing_waits_for_the_reservation_source_lock() {
    use crate::queries::sql_runtime::StoreDatastore;
    use std::time::Duration;

    const BOUND: Duration = Duration::from_secs(120);
    let Some(harness) = Harness::postgres("offer_close_source_lock").await else {
        return;
    };
    let StoreDatastore::Postgres { pool } = &harness.datastore else {
        unreachable!("PostgreSQL fixture");
    };
    let source = harness.source("src-a", "Synthetic source").await;
    active_with(&harness, &source.id, "snapshot-a", &["Example Film"]).await;
    harness
        .store
        .configure_source_acquisition(&source.id, true, 1, now())
        .await
        .unwrap();
    let offer = page(&harness, request(&source.id, None, None, 1))
        .await
        .unwrap()
        .offers
        .pop()
        .unwrap();

    for close_mode in ["single", "batch", "reconcile"] {
        let reserve = || {
            OfferDownloadReservation::new(
                offer.clone(),
                OfferDownloadTarget::new("fixture-target".into(), Vec::new()).unwrap(),
            )
            .unwrap()
        };
        let OfferDownloadAdmission::Created(id) = harness
            .store
            .reserve_offer_download(reserve(), now())
            .await
            .unwrap()
        else {
            panic!("expected a new reservation");
        };

        let mut reservation_tx = pool.begin().await.unwrap();
        let holder_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *reservation_tx)
            .await
            .unwrap();
        sqlx::query("SELECT id FROM ps_catalog_sources WHERE id = $1 FOR UPDATE")
            .bind(&source.id)
            .execute(&mut *reservation_tx)
            .await
            .unwrap();

        let store = harness.store.clone();
        let source_id = source.id.clone();
        let offer_key = offer.offer_key.clone();
        let close = tokio::spawn(async move {
            let on_closed = |keys| assert_eq!(keys, vec![(source_id.clone(), offer_key.clone())]);
            match close_mode {
                "reconcile" => {
                    store
                        .reconcile_offer_downloads(&Default::default(), later(20), &on_closed)
                        .await
                }
                "batch" => {
                    store
                        .finish_offer_download_batch(
                            vec![(id, Some(refusal::SYNC_ABORTED))],
                            later(20),
                            &on_closed,
                        )
                        .await
                }
                _ => store
                    .finish_offer_download(id, None, later(20))
                    .await
                    .map(drop),
            }
        });
        tokio::time::timeout(BOUND, async {
            loop {
                assert!(!close.is_finished(), "closing bypassed the reservation lock");
                let blocked: bool = sqlx::query_scalar(
                    "SELECT EXISTS (SELECT 1 FROM pg_stat_activity WHERE $1 = ANY(pg_blocking_pids(pid)))",
                )
                .bind(holder_pid)
                .fetch_one(pool)
                .await
                .unwrap();
                if blocked {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("closing waits on the source lock");
        let open: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM ps_catalog_offer_downloads WHERE source_id = $1 AND closed_at IS NULL",
        )
        .bind(&source.id)
        .fetch_one(&mut *reservation_tx)
        .await
        .unwrap();
        assert_eq!(open, 1);
        reservation_tx.commit().await.unwrap();
        tokio::time::timeout(BOUND, close)
            .await
            .expect("closing resumes after the source lock is released")
            .unwrap()
            .unwrap();
        let open: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM ps_catalog_offer_downloads WHERE source_id = $1 AND closed_at IS NULL",
        )
        .bind(&source.id)
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(open, 0);
    }
    harness.finish().await;
}

/// Every offer of the active snapshot, a page of `limit` at a time:
/// `(title_normalized, id)` in page order.
async fn all_pages(
    harness: &Harness,
    source_id: &str,
    prefix: Option<&str>,
    limit: i64,
) -> Vec<(String, String)> {
    let mut seen = Vec::new();
    let mut after = None;
    loop {
        let page = page(harness, request(source_id, after, prefix, limit))
            .await
            .expect("the page reads");
        assert!(page.offers.len() <= usize::try_from(limit).expect("small"));
        for offer in &page.offers {
            offer.validate().expect("the stored offer is in the domain");
            seen.push((offer.title_normalized.clone(), offer.id.clone()));
        }
        match page.next {
            Some(next) => after = Some(next),
            None => return seen,
        }
    }
}

fn generations(snapshots: &[CatalogSnapshot]) -> Vec<i64> {
    snapshots
        .iter()
        .map(|snapshot| snapshot.generation)
        .collect()
}

fn stale(error: &AppError) -> bool {
    error.validation_reason() == Some(refusal::PAGE_CURSOR_STALE)
}

async fn active_entries_follow_the_active_snapshot(harness: &Harness) {
    harness.source("src-a", "Alpha").await;
    let store = &harness.store;
    assert_eq!(
        store.active_entries_accepted("src-a").await.expect("read"),
        None
    );
    active_with(harness, "src-a", "snap-1", &["One", "Two", "Three"]).await;
    assert_eq!(
        store.active_entries_accepted("src-a").await.expect("read"),
        Some(3)
    );
    // A building snapshot does not count until it activates.
    harness.claimed("src-a", "snap-2").await;
    assert_eq!(
        store.active_entries_accepted("src-a").await.expect("read"),
        Some(3)
    );
    assert_eq!(
        store
            .active_entries_accepted("missing")
            .await
            .expect("read"),
        None
    );
}

async fn the_history_pages_newest_first(harness: &Harness) {
    harness.source("src-a", "Alpha").await;
    for generation in 1..=4 {
        let status = if generation % 2 == 0 {
            "superseded"
        } else {
            "failed"
        };
        harness
            .seed_snapshot("src-a", &format!("snap-{generation}"), generation, status)
            .await;
    }
    active_with(harness, "src-a", "snap-5", &["One", "Two"]).await;
    harness.source("src-b", "Beta").await;
    harness.seed_snapshot("src-b", "other-1", 1, "failed").await;

    let store = &harness.store;
    let first = store
        .snapshot_history("src-a", None, Some(2))
        .await
        .expect("history");
    assert_eq!(generations(&first), [5, 4]);
    let newest = first.first().expect("the newest");
    assert_eq!(newest.id, "snap-5");
    assert_eq!(newest.source_id, "src-a");
    assert_eq!(newest.status, SnapshotStatus::Active);
    assert_eq!(newest.trigger, SyncTrigger::Manual);
    assert_eq!(newest.entries_accepted, 2);
    assert_eq!(newest.bytes_read, 4096);
    assert_eq!(newest.key_fingerprint, Some(key('f')));
    assert_eq!(newest.comparison_status, ComparisonStatus::Pending);
    assert_eq!(newest.started_at, now());
    assert_eq!(newest.activated_at, Some(now()));
    assert_eq!(newest.failure_reason, None);

    let second = store
        .snapshot_history("src-a", Some(4), Some(2))
        .await
        .expect("history");
    assert_eq!(generations(&second), [3, 2]);
    let failed = second.first().expect("generation 3");
    assert_eq!(failed.status, SnapshotStatus::Failed);
    assert_eq!(failed.failure_reason, Some(refusal::FETCH_FAILED));
    assert_eq!(
        generations(
            &store
                .snapshot_history("src-a", Some(2), None)
                .await
                .expect("history")
        ),
        [1]
    );
    for snapshot in first.iter().chain(&second) {
        snapshot
            .validate()
            .expect("the stored row is in the domain");
    }

    // The page size is clamped to at least one row and the maximum.
    assert_eq!(
        generations(
            &store
                .snapshot_history("src-a", None, Some(0))
                .await
                .expect("history")
        ),
        [5]
    );
    assert_eq!(
        generations(
            &store
                .snapshot_history("src-a", None, Some(1_000))
                .await
                .expect("history")
        ),
        [5, 4, 3, 2, 1]
    );
    assert!(
        store
            .snapshot_history("missing", None, None)
            .await
            .expect("history")
            .is_empty()
    );
}

async fn the_offer_page_is_ordered_and_its_cursor_is_stable(harness: &Harness) {
    harness.source("src-a", "Alpha").await;
    let normalized = active_with(
        harness,
        "src-a",
        "snap-1",
        &[
            "Delta", "Alpha", "Charlie", "Bravo", "Echo", "Alpha", "Foxtrot", "Golf",
        ],
    )
    .await;
    let mut expected = normalized.clone();
    expected.sort();

    let first = page(harness, request("src-a", None, None, 3))
        .await
        .expect("the first page");
    let state = first.snapshot.clone().expect("the active snapshot");
    assert_eq!(state.snapshot_id, "snap-1");
    assert_eq!(state.generation, 1);
    assert_eq!(state.entries_accepted, 8);
    assert_eq!(state.activated_at, Some(now()));
    assert_eq!(first.offers.len(), 3);
    let cursor = first.next.clone().expect("more pages");
    let last = first.offers.last().expect("an offer");
    assert_eq!(cursor.snapshot_id, "snap-1");
    assert_eq!(cursor.title_normalized, last.title_normalized);
    assert_eq!(cursor.offer_id, last.id);
    let offer = first.offers.first().expect("an offer");
    assert_eq!(offer.snapshot_id, "snap-1");
    assert_eq!(offer.source_id, "src-a");
    assert_eq!(offer.kind, OfferKind::Movie);
    assert_eq!(offer.year, Some(2001));

    // The same cursor reads the same page again, while a new snapshot
    // builds next to the active one.
    harness.claimed("src-a", "snap-2").await;
    let again = page(harness, request("src-a", Some(cursor.clone()), None, 3))
        .await
        .expect("the second page");
    let repeat = page(harness, request("src-a", Some(cursor), None, 3))
        .await
        .expect("the second page again");
    assert_eq!(again, repeat);

    let seen = all_pages(harness, "src-a", None, 3).await;
    let titles: Vec<String> = seen.iter().map(|(title, _)| title.clone()).collect();
    assert_eq!(titles, expected);
    // Ties on the title are broken by id, and no offer repeats.
    for pair in seen.windows(2) {
        if let [before, after] = pair {
            assert!(before < after, "pages advance strictly");
        }
    }
    // A page size that divides the offers exactly ends without an empty page.
    assert_eq!(all_pages(harness, "src-a", None, 4).await, seen);
    assert_eq!(all_pages(harness, "src-a", None, 200).await, seen);
}

async fn an_offer_page_cursor_goes_stale_when_another_snapshot_activates(harness: &Harness) {
    harness.source("src-a", "Alpha").await;
    active_with(harness, "src-a", "snap-1", &["Alpha", "Bravo", "Charlie"]).await;
    let first = page(harness, request("src-a", None, None, 1))
        .await
        .expect("the first page");
    let cursor = first.next.expect("more pages");
    active_with(harness, "src-a", "snap-2", &["Delta", "Echo"]).await;
    let error = page(harness, request("src-a", Some(cursor.clone()), None, 1))
        .await
        .expect_err("the cursor's snapshot is no longer active");
    assert!(stale(&error), "{error:?}");
    // A cursor of another source is stale too.
    harness.source("src-b", "Beta").await;
    let error = page(harness, request("src-b", Some(cursor), None, 1))
        .await
        .expect_err("not this source's snapshot");
    assert!(stale(&error), "{error:?}");
    // The new active snapshot pages from the start.
    let fresh = page(harness, request("src-a", None, None, 10))
        .await
        .expect("the page");
    assert_eq!(
        fresh.snapshot.map(|state| state.snapshot_id).as_deref(),
        Some("snap-2")
    );
    assert_eq!(fresh.offers.len(), 2);
}

async fn the_offer_page_filters_by_title_prefix(harness: &Harness) {
    harness.source("src-a", "Alpha").await;
    let normalized = active_with(
        harness,
        "src-a",
        "snap-1",
        &[
            "Matrix",
            "Matrix Reloaded",
            "Mask",
            "Mat",
            "Zorro",
            "Amatrix",
        ],
    )
    .await;
    let matrix = normalized.first().expect("the first title");
    let prefix: String = matrix.chars().take(3).collect();
    let mut expected: Vec<String> = normalized
        .iter()
        .filter(|title| title.starts_with(&prefix))
        .cloned()
        .collect();
    expected.sort();
    assert!(expected.len() >= 3, "the fixture shares the prefix");
    let seen: Vec<String> = all_pages(harness, "src-a", Some(&prefix), 2)
        .await
        .into_iter()
        .map(|(title, _)| title)
        .collect();
    assert_eq!(seen, expected);

    // A whole title as the prefix keeps that title and the longer ones.
    let whole: Vec<String> = all_pages(harness, "src-a", Some(matrix), 10)
        .await
        .into_iter()
        .map(|(title, _)| title)
        .collect();
    assert!(whole.iter().all(|title| title.starts_with(matrix.as_str())));
    assert!(whole.contains(matrix));

    // An empty prefix filters nothing; a prefix no title can carry, or one
    // that matches no title, gives an empty page with the state.
    assert_eq!(all_pages(harness, "src-a", Some(""), 10).await.len(), 6);
    for prefix in ["\u{0}", "\u{1b}x", "zzzz-no-such-title", "\u{10FFFF}"] {
        let empty = page(harness, request("src-a", None, Some(prefix), 10))
            .await
            .expect("the page reads");
        assert!(empty.offers.is_empty());
        assert!(empty.next.is_none());
        assert_eq!(
            empty.snapshot.map(|state| state.snapshot_id).as_deref(),
            Some("snap-1")
        );
    }
    let long = "a".repeat(513);
    let empty = page(harness, request("src-a", None, Some(&long), 10))
        .await
        .expect("the page reads");
    assert!(empty.offers.is_empty());
}

async fn an_offer_page_without_offers_still_reads_the_state(harness: &Harness) {
    harness.source("src-a", "Alpha").await;
    // No active snapshot: no state and no offers on the first page, and
    // any cursor is stale.
    let none = page(harness, request("src-a", None, None, 10))
        .await
        .expect("the page reads");
    assert_eq!(
        none,
        OfferPage {
            snapshot: None,
            offers: Vec::new(),
            next: None,
        }
    );
    let error = page(
        harness,
        request(
            "src-a",
            Some(OfferPageCursor {
                snapshot_id: "snap-0".to_owned(),
                title_normalized: "a".to_owned(),
                offer_id: "offer-0".to_owned(),
            }),
            None,
            10,
        ),
    )
    .await
    .expect_err("no snapshot is active");
    assert!(stale(&error), "{error:?}");

    // An active snapshot without offers: its state and an empty page.
    active_with(harness, "src-a", "snap-1", &[]).await;
    let empty = page(harness, request("src-a", None, None, 10))
        .await
        .expect("the page reads");
    let state = empty.snapshot.expect("the active snapshot");
    assert_eq!(state.snapshot_id, "snap-1");
    assert_eq!(state.entries_accepted, 0);
    assert_eq!(state.comparison_status, ComparisonStatus::Pending);
    assert_eq!(state.comparison_run, 0);
    assert_eq!(state.comparison_completed_at, None);
    assert!(empty.offers.is_empty());
    assert!(empty.next.is_none());

    // The page carries the comparison's state as stored.
    harness
        .exec(
            "UPDATE ps_catalog_source_snapshots SET comparison_status = 'complete',
                 comparison_run = 3, comparison_completed_at = {}
              WHERE id = 'snap-1'",
            vec![harness.at(later(30))],
        )
        .await;
    let state = page(harness, request("src-a", None, None, 10))
        .await
        .expect("the page reads")
        .snapshot
        .expect("the active snapshot");
    assert_eq!(state.comparison_status, ComparisonStatus::Complete);
    assert_eq!(state.comparison_run, 3);
    assert_eq!(state.comparison_completed_at, Some(later(30)));
}

async fn the_history_is_served_by_the_generation_index(harness: &Harness) {
    let index = harness
        .unique_index("ps_catalog_source_snapshots", &["source_id", "generation"])
        .await;
    for (sql, args) in [
        (
            HISTORY_SQL,
            vec![SqlArg::Text("src-a".to_owned()), SqlArg::I64(20)],
        ),
        (
            HISTORY_BEFORE_SQL,
            vec![
                SqlArg::Text("src-a".to_owned()),
                SqlArg::I64(10),
                SqlArg::I64(20),
            ],
        ),
    ] {
        let plan = harness.plan(sql, args).await;
        assert!(
            plan.iter().any(|step| step.contains(&index)),
            "plan: {plan:?}, index: {index}"
        );
    }
}

async fn the_offer_page_is_served_by_the_title_index(harness: &Harness) {
    let cursor = |title: &str| OfferPageCursor {
        snapshot_id: "snap-1".to_owned(),
        title_normalized: title.to_owned(),
        offer_id: "offer-1".to_owned(),
    };
    // How the index must start: by the row value after the cursor, or by
    // the prefix's lower bound when the cursor lies below the prefix.
    for (shape, start) in [
        (request("src-a", None, None, 100), None),
        (request("src-a", None, Some("ma"), 100), None),
        (
            request("src-a", Some(cursor("m")), None, 100),
            Some(Start::RowValue),
        ),
        // The cursor inside the prefix, as on every page after the first:
        // the index must seek to (title, id), not to the prefix.
        (
            request("src-a", Some(cursor("matrix")), Some("ma"), 100),
            Some(Start::RowValue),
        ),
        (
            request("src-a", Some(cursor("ma")), Some("ma"), 100),
            Some(Start::RowValue),
        ),
        (
            request("src-a", Some(cursor("alpha")), Some("ma"), 100),
            Some(Start::Prefix),
        ),
    ] {
        let (sql, args) = offer_page_statement(&shape, 101);
        let plan = harness.plan(&sql, args).await;
        assert!(
            plan.iter()
                .any(|step| step.contains("ps_idx_catalog_offers_title")),
            "plan: {plan:?}"
        );
        if let Some(start) = start {
            assert!(
                plan.iter().any(|step| start.seeks(step)),
                "plan: {plan:?}, start: {start:?}"
            );
            assert!(
                !plan.iter().any(|step| start.other().seeks(step)),
                "plan: {plan:?}, start: {start:?}"
            );
        }
    }

    // Many equal titles inside the prefix: every page starts right after
    // the previous one, and the pages cover the prefix exactly once.
    harness.source("src-a", "Alpha").await;
    let mut values = vec!["Matrix"; 9];
    values.extend(["Mask", "Zorro", "Amatrix", "Matrix Reloaded"]);
    let normalized = active_with(harness, "src-a", "snap-1", &values).await;
    let prefix: String = normalized
        .first()
        .expect("a title")
        .chars()
        .take(3)
        .collect();
    let mut expected: Vec<String> = normalized
        .iter()
        .filter(|title| title.starts_with(&prefix))
        .cloned()
        .collect();
    expected.sort();
    let seen = all_pages(harness, "src-a", Some(&prefix), 2).await;
    let mut ids: Vec<&String> = seen.iter().map(|(_, id)| id).collect();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), seen.len(), "no offer is read twice");
    assert_eq!(
        seen.into_iter().map(|(title, _)| title).collect::<Vec<_>>(),
        expected
    );
}

/// Where a page's index range starts.
#[derive(Debug, Clone, Copy)]
enum Start {
    /// After the cursor's `(title_normalized, id)`.
    RowValue,
    /// At the prefix's lower bound on the title alone.
    Prefix,
}

impl Start {
    fn other(self) -> Self {
        match self {
            Self::RowValue => Self::Prefix,
            Self::Prefix => Self::RowValue,
        }
    }

    /// Whether a plan step seeks `ps_idx_catalog_offers_title` this way:
    /// SQLite's `SEARCH` range or PostgreSQL's `Index Cond`.
    fn seeks(self, step: &str) -> bool {
        match self {
            Self::RowValue => {
                step.contains("(title_normalized,id)>(?,?)")
                    || (step.contains("Index Cond")
                        && step.contains("title_normalized, ")
                        && step.contains(") > ROW("))
            }
            Self::Prefix => {
                step.contains("snapshot_id=? AND title_normalized>?")
                    || (step.contains("Index Cond") && step.contains("title_normalized >="))
            }
        }
    }
}
