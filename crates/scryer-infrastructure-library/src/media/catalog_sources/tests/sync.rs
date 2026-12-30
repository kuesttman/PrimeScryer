use chrono::{DateTime, Utc};
use scryer_application::RepositoryErrorKind;
use scryer_application::catalog_sources::ports::{
    ActivationOutcome, CatalogSnapshotSyncRepository, CatalogSourceEdit, CatalogSourceRepository,
    ClaimOutcome, EncryptedSourceUrl, FailureOutcome, MAX_OFFER_BATCH, OfferBatchOutcome,
    RecoveryReport, SnapshotActivation, SnapshotClaim, SnapshotFailure, SourceUrlChange,
};
use scryer_application::catalog_sources::{CatalogSource, SyncInterval, SyncTrigger, refusal};

use super::{
    Harness, counts, key, later, new_source, now, offer_writes, offer_writes_of, sealed, sealed_url,
};
use crate::queries::sql_runtime::{SqlArg, StoreDatastore};

on_both_engines!(
    a_claim_builds_and_a_second_claim_fails_the_orphan,
    a_claim_respects_archive_and_the_schedule_switch,
    a_claim_that_meets_a_used_generation_or_id_is_a_repository_error,
    activation_replaces_the_active_snapshot,
    activation_after_a_url_change_is_superseded,
    an_archived_source_does_not_activate,
    activation_schedules_only_an_enabled_source,
    failure_is_a_compare_and_set_on_building,
    failure_backoff_follows_the_recent_failures,
    failure_does_not_schedule_an_archived_disabled_or_moved_source,
    a_full_batch_is_one_statement_and_keeps_its_ordinals,
    a_batch_for_a_snapshot_no_longer_building_writes_nothing,
    a_repeated_ordinal_is_refused_by_the_table,
    recovery_fails_building_and_resets_running_comparisons,
    recovery_leaves_a_source_whose_lock_it_did_not_take,
);

/// One day, the interval the backoff tests run with.
const DAY: i64 = 86_400;

fn activation(source_id: &str, snapshot_id: &str, accepted: i64) -> SnapshotActivation {
    SnapshotActivation {
        source_id: source_id.to_owned(),
        snapshot_id: snapshot_id.to_owned(),
        counts: counts(accepted),
        key_fingerprint: key('f'),
    }
}

fn failure(source_id: &str, snapshot_id: &str, reason: &'static str) -> SnapshotFailure {
    SnapshotFailure {
        source_id: source_id.to_owned(),
        snapshot_id: snapshot_id.to_owned(),
        reason,
        counts: counts(0),
    }
}

async fn activate(harness: &Harness, source_id: &str, snapshot_id: &str) -> ActivationOutcome {
    harness
        .store
        .activate_snapshot(activation(source_id, snapshot_id, 0), now())
        .await
        .expect("the activation runs")
}

async fn fail(
    harness: &Harness,
    source_id: &str,
    snapshot_id: &str,
    reason: &'static str,
) -> FailureOutcome {
    harness
        .store
        .fail_snapshot(failure(source_id, snapshot_id, reason), now())
        .await
        .expect("the failure runs")
}

async fn stored(harness: &Harness, id: &str) -> CatalogSource {
    harness
        .store
        .get_source(id)
        .await
        .expect("read")
        .expect("the source exists")
}

/// Moves the source's URL, which bumps its revision.
async fn move_url(harness: &Harness, source: &CatalogSource) {
    harness
        .store
        .edit_source(
            CatalogSourceEdit {
                id: source.id.clone(),
                name: source.name.clone(),
                url: SourceUrlChange::Replace(sealed_url("moved")),
                network_policy: source.network_policy,
                sync_interval: source.sync_interval,
                enabled: source.enabled,
                expected_url_revision: None,
            },
            now(),
        )
        .await
        .expect("the edit runs");
}

/// Archives the source without the store, so a building snapshot stays
/// building: the state a crash between the two would leave.
async fn archive_behind_the_store(harness: &Harness, id: &str) {
    harness
        .exec(
            "UPDATE ps_catalog_sources SET archived_at = {}, enabled = 0, next_sync_at = NULL
              WHERE id = {}",
            vec![harness.at(now()), SqlArg::Text(id.to_owned())],
        )
        .await;
}

/// One snapshot column as text, for assertions.
async fn snapshot_text(harness: &Harness, snapshot_id: &str, column: &str) -> Option<String> {
    let rows = harness
        .rows(
            &format!("SELECT {column} FROM ps_catalog_source_snapshots WHERE id = {{}}"),
            &[SqlArg::Text(snapshot_id.to_owned())],
        )
        .await;
    rows.first()
        .expect("the snapshot exists")
        .opt_text(column)
        .expect("a text column")
}

async fn snapshot_time(
    harness: &Harness,
    snapshot_id: &str,
    column: &str,
) -> Option<DateTime<Utc>> {
    let rows = harness
        .rows(
            &format!("SELECT {column} FROM ps_catalog_source_snapshots WHERE id = {{}}"),
            &[SqlArg::Text(snapshot_id.to_owned())],
        )
        .await;
    rows.first()
        .expect("the snapshot exists")
        .opt_timestamp(column)
        .expect("a timestamp column")
}

async fn offer_count(harness: &Harness, snapshot_id: &str) -> i64 {
    harness
        .count(
            "SELECT COUNT(*) AS n FROM ps_catalog_offers WHERE snapshot_id = {}",
            &[SqlArg::Text(snapshot_id.to_owned())],
        )
        .await
}

async fn a_claim_builds_and_a_second_claim_fails_the_orphan(harness: &Harness) {
    harness.source("src-a", "Alpha").await;
    let claimed = harness.claimed("src-a", "snap-1").await;
    assert_eq!(claimed.source_id, "src-a");
    assert_eq!(claimed.snapshot_id, "snap-1");
    assert_eq!(claimed.generation, 1);
    assert_eq!(claimed.url_revision, 0);
    assert_eq!(
        claimed.accounts[0]
            .url
            .as_ref()
            .map(EncryptedSourceUrl::stored),
        Some(sealed("src-a").as_str())
    );
    assert_eq!(
        snapshot_text(harness, "snap-1", "trigger_source")
            .await
            .as_deref(),
        Some("manual")
    );
    assert_eq!(
        snapshot_time(harness, "snap-1", "started_at").await,
        Some(now())
    );

    assert_eq!(claimed.interrupted_snapshot_id, None);

    // The caller of a claim holds the source's sync lock, so a building
    // snapshot it meets was left behind: the claim fails it as interrupted,
    // in its own transaction, and takes the next generation.
    let second = harness.claimed("src-a", "snap-2").await;
    assert_eq!(second.generation, 2);
    assert_eq!(second.interrupted_snapshot_id.as_deref(), Some("snap-1"));
    assert_eq!(stored(harness, "src-a").await.last_generation, 2);
    assert_eq!(
        harness.statuses("src-a").await,
        [(1, "failed".to_owned()), (2, "building".to_owned())]
    );
    assert_eq!(
        snapshot_text(harness, "snap-1", "failure_reason")
            .await
            .as_deref(),
        Some(refusal::SYNC_INTERRUPTED)
    );
    assert_eq!(
        snapshot_time(harness, "snap-1", "completed_at").await,
        Some(now())
    );
    // The orphan's own terminal is a no-op now.
    assert_eq!(
        fail(harness, "src-a", "snap-1", refusal::FETCH_FAILED).await,
        FailureOutcome::NotBuilding
    );
    assert_eq!(
        activate(harness, "src-a", "snap-1").await,
        ActivationOutcome::NotBuilding
    );
}

async fn a_claim_respects_archive_and_the_schedule_switch(harness: &Harness) {
    assert_eq!(
        harness
            .claim("missing", "snap-0", SyncTrigger::Manual)
            .await,
        ClaimOutcome::NotFound
    );

    harness.source("src-a", "Alpha").await;
    harness
        .store
        .archive_source("src-a", Some("user".to_owned()), now())
        .await
        .expect("archive");
    let archived = harness.claim("src-a", "snap-1", SyncTrigger::Manual).await;
    assert_eq!(archived, ClaimOutcome::Archived);
    assert_eq!(archived.refusal(), Some(refusal::ARCHIVED));

    let mut off = new_source("src-b", "Beta");
    off.enabled = false;
    harness
        .store
        .create_source(off, now())
        .await
        .expect("create");
    // The scheduled job leaves a disabled source quietly; the operator's
    // button still syncs it.
    let disabled = harness
        .claim("src-b", "snap-2", SyncTrigger::Schedule)
        .await;
    assert_eq!(disabled, ClaimOutcome::Disabled);
    assert_eq!(disabled.refusal(), None);
    assert!(harness.statuses("src-b").await.is_empty());
    assert_eq!(harness.claimed("src-b", "snap-3").await.generation, 1);
    assert!(harness.statuses("src-a").await.is_empty());
}

async fn a_claim_that_meets_a_used_generation_or_id_is_a_repository_error(harness: &Harness) {
    harness.source("src-a", "Alpha").await;
    harness.claimed("src-a", "snap-1").await;
    fail(harness, "src-a", "snap-1", refusal::FETCH_FAILED).await;

    // A generation counter behind the snapshots, as a restore or a manual
    // fix could leave it: the next generation is already used.
    harness
        .exec(
            "UPDATE ps_catalog_sources SET last_generation = 0 WHERE id = 'src-a'",
            Vec::new(),
        )
        .await;
    let error = harness
        .store
        .claim_snapshot(
            SnapshotClaim {
                source_id: "src-a".to_owned(),
                snapshot_id: "snap-2".to_owned(),
                trigger: SyncTrigger::Manual,
            },
            now(),
        )
        .await
        .expect_err("the generation is used");
    assert_eq!(error.validation_reason(), None);
    assert_eq!(
        error.repository_kind(),
        Some(RepositoryErrorKind::UniqueViolation)
    );
    assert_eq!(stored(harness, "src-a").await.last_generation, 0);

    // A snapshot id already used is not a sync in progress either.
    harness
        .exec(
            "UPDATE ps_catalog_sources SET last_generation = 1 WHERE id = 'src-a'",
            Vec::new(),
        )
        .await;
    let error = harness
        .store
        .claim_snapshot(
            SnapshotClaim {
                source_id: "src-a".to_owned(),
                snapshot_id: "snap-1".to_owned(),
                trigger: SyncTrigger::Manual,
            },
            now(),
        )
        .await
        .expect_err("the id is used");
    assert_eq!(error.validation_reason(), None);
    assert_eq!(
        error.repository_kind(),
        Some(RepositoryErrorKind::UniqueViolation)
    );
    assert_eq!(harness.statuses("src-a").await, [(1, "failed".to_owned())]);
    assert_eq!(harness.claimed("src-a", "snap-2").await.generation, 2);
}

async fn activation_replaces_the_active_snapshot(harness: &Harness) {
    harness.source("src-a", "Alpha").await;
    harness.claimed("src-a", "snap-1").await;
    let first = harness
        .store
        .activate_snapshot(activation("src-a", "snap-1", 3), now())
        .await
        .expect("activate");
    let next = Some(later(SyncInterval::default().seconds()));
    assert_eq!(
        first,
        ActivationOutcome::Activated {
            generation: 1,
            next_sync_at: next,
        }
    );
    assert_eq!(harness.statuses("src-a").await, [(1, "active".to_owned())]);
    assert_eq!(
        snapshot_time(harness, "snap-1", "activated_at").await,
        Some(now())
    );
    assert_eq!(
        snapshot_time(harness, "snap-1", "completed_at").await,
        Some(now())
    );
    assert_eq!(
        snapshot_text(harness, "snap-1", "key_fingerprint").await,
        Some(key('f'))
    );
    assert_eq!(
        snapshot_text(harness, "snap-1", "comparison_status")
            .await
            .as_deref(),
        Some("pending")
    );
    let source = stored(harness, "src-a").await;
    assert_eq!(source.next_sync_at, next);
    assert_eq!(source.last_sync_at, Some(now()));
    assert_eq!(source.last_sync_generation, Some(1));
    assert_eq!(source.last_sync_entries_accepted, Some(3));
    assert_eq!(source.last_sync_reason, None);
    source.validate().expect("the stored row is in the domain");

    harness.claimed("src-a", "snap-2").await;
    assert!(matches!(
        activate(harness, "src-a", "snap-2").await,
        ActivationOutcome::Activated { generation: 2, .. }
    ));
    assert_eq!(
        harness.statuses("src-a").await,
        [(1, "superseded".to_owned()), (2, "active".to_owned())]
    );
    assert_eq!(
        snapshot_time(harness, "snap-1", "superseded_at").await,
        Some(now())
    );
    assert_eq!(stored(harness, "src-a").await.last_sync_generation, Some(2));

    // An active snapshot is not building any more.
    assert_eq!(
        activate(harness, "src-a", "snap-2").await,
        ActivationOutcome::NotBuilding
    );
    assert_eq!(
        activate(harness, "src-a", "missing").await,
        ActivationOutcome::NotBuilding
    );
}

async fn activation_after_a_url_change_is_superseded(harness: &Harness) {
    let source = harness.source("src-a", "Alpha").await;
    harness.claimed("src-a", "snap-1").await;
    move_url(harness, &source).await;
    assert_eq!(
        activate(harness, "src-a", "snap-1").await,
        ActivationOutcome::Superseded
    );
    // Nothing moved: the caller fails the snapshot with the code.
    assert_eq!(
        harness.statuses("src-a").await,
        [(1, "building".to_owned())]
    );
    assert_eq!(
        fail(harness, "src-a", "snap-1", refusal::SYNC_SUPERSEDED).await,
        FailureOutcome::Failed {
            generation: 1,
            next_sync_at: None,
        }
    );
    assert_eq!(
        snapshot_text(harness, "snap-1", "failure_reason")
            .await
            .as_deref(),
        Some(refusal::SYNC_SUPERSEDED)
    );
}

async fn an_archived_source_does_not_activate(harness: &Harness) {
    // Through the store, archiving fails the building snapshot.
    harness.source("src-a", "Alpha").await;
    harness.claimed("src-a", "snap-1").await;
    harness
        .store
        .archive_source("src-a", None, now())
        .await
        .expect("archive");
    assert_eq!(
        activate(harness, "src-a", "snap-1").await,
        ActivationOutcome::NotBuilding
    );
    assert_eq!(harness.statuses("src-a").await, [(1, "failed".to_owned())]);

    // An archive that left a snapshot building still never activates it.
    harness.source("src-b", "Beta").await;
    harness.claimed("src-b", "snap-2").await;
    archive_behind_the_store(harness, "src-b").await;
    assert_eq!(
        activate(harness, "src-b", "snap-2").await,
        ActivationOutcome::Archived
    );
    assert_eq!(
        harness.statuses("src-b").await,
        [(1, "building".to_owned())]
    );
    assert_eq!(stored(harness, "src-b").await.next_sync_at, None);
}

async fn activation_schedules_only_an_enabled_source(harness: &Harness) {
    let mut off = new_source("src-a", "Alpha");
    off.enabled = false;
    harness
        .store
        .create_source(off, now())
        .await
        .expect("create");
    harness.claimed("src-a", "snap-1").await;
    assert_eq!(
        activate(harness, "src-a", "snap-1").await,
        ActivationOutcome::Activated {
            generation: 1,
            next_sync_at: None,
        }
    );
    let source = stored(harness, "src-a").await;
    assert_eq!(source.next_sync_at, None);
    assert_eq!(source.last_sync_generation, Some(1));
}

async fn failure_is_a_compare_and_set_on_building(harness: &Harness) {
    harness.source("src-a", "Alpha").await;
    harness.claimed("src-a", "snap-1").await;
    let mut ended = failure("src-a", "snap-1", refusal::FETCH_FAILED);
    ended.counts = counts(2);
    ended.counts.entries_rejected = 1;
    ended.counts.entries_read = 3;
    let outcome = harness
        .store
        .fail_snapshot(ended, now())
        .await
        .expect("the failure runs");
    assert!(matches!(
        outcome,
        FailureOutcome::Failed { generation: 1, .. }
    ));
    assert_eq!(
        snapshot_text(harness, "snap-1", "failure_reason")
            .await
            .as_deref(),
        Some(refusal::FETCH_FAILED)
    );
    assert_eq!(
        snapshot_time(harness, "snap-1", "completed_at").await,
        Some(now())
    );
    let row = harness
        .rows(
            "SELECT entries_read, entries_accepted, entries_rejected, bytes_read
               FROM ps_catalog_source_snapshots WHERE id = 'snap-1'",
            &[],
        )
        .await;
    let row = row.first().expect("the snapshot");
    assert_eq!(row.i64("entries_read").expect("read"), 3);
    assert_eq!(row.i64("entries_accepted").expect("accepted"), 2);
    assert_eq!(row.i64("entries_rejected").expect("rejected"), 1);
    assert_eq!(row.i64("bytes_read").expect("bytes"), 4096);
    let source = stored(harness, "src-a").await;
    assert_eq!(source.last_sync_reason, Some(refusal::FETCH_FAILED));
    assert_eq!(source.last_sync_generation, Some(1));
    assert_eq!(source.last_sync_entries_accepted, Some(2));
    source.validate().expect("the stored row is in the domain");

    // Only a building snapshot fails, once.
    assert_eq!(
        fail(harness, "src-a", "snap-1", refusal::FETCH_FAILED).await,
        FailureOutcome::NotBuilding
    );
    assert_eq!(
        activate(harness, "src-a", "snap-1").await,
        ActivationOutcome::NotBuilding
    );
    harness.claimed("src-a", "snap-2").await;
    activate(harness, "src-a", "snap-2").await;
    assert_eq!(
        fail(harness, "src-a", "snap-2", refusal::FETCH_FAILED).await,
        FailureOutcome::NotBuilding
    );
    assert_eq!(
        harness.statuses("src-a").await,
        [(1, "failed".to_owned()), (2, "active".to_owned())]
    );

    // A code outside the catalog is refused before any write.
    harness.claimed("src-a", "snap-3").await;
    harness
        .store
        .fail_snapshot(failure("src-a", "snap-3", "NOT_A_CATALOG_CODE"), now())
        .await
        .expect_err("an unknown reason is refused");
    assert_eq!(
        snapshot_text(harness, "snap-3", "status").await.as_deref(),
        Some("building")
    );
}

async fn failure_backoff_follows_the_recent_failures(harness: &Harness) {
    assert_eq!(
        SyncInterval::default().seconds(),
        DAY,
        "the cases below assume the default daily interval"
    );
    // (earlier snapshots, oldest first; expected backoff in seconds)
    let cases: [(&[&str], i64); 6] = [
        (&[], 900),
        (&["failed"], 1_800),
        (&["failed", "failed", "failed"], 7_200),
        (&["failed"; 6], 57_600),
        // The window is the six snapshots before this one.
        (&["failed"; 8], 57_600),
        // A success ends the run of failures.
        (&["failed", "active", "failed", "failed"], 3_600),
    ];
    for (case, (earlier, backoff)) in cases.iter().enumerate() {
        let source_id = format!("src-{case}");
        harness.source(&source_id, &format!("Source {case}")).await;
        for (index, status) in earlier.iter().enumerate() {
            let generation = i64::try_from(index).expect("small") + 1;
            harness
                .seed_snapshot(
                    &source_id,
                    &format!("seed-{case}-{generation}"),
                    generation,
                    status,
                )
                .await;
        }
        let snapshot_id = format!("snap-{case}");
        let claimed = harness.claimed(&source_id, &snapshot_id).await;
        assert_eq!(
            claimed.generation,
            i64::try_from(earlier.len()).expect("small") + 1
        );
        let outcome = fail(harness, &source_id, &snapshot_id, refusal::FETCH_FAILED).await;
        assert_eq!(
            outcome,
            FailureOutcome::Failed {
                generation: claimed.generation,
                next_sync_at: Some(later(*backoff)),
            },
            "case {case}"
        );
        assert_eq!(
            stored(harness, &source_id).await.next_sync_at,
            Some(later(*backoff))
        );
    }

    // The backoff never passes the source's own interval.
    let mut hourly = new_source("src-hourly", "Hourly");
    hourly.sync_interval = SyncInterval::new(3_600).expect("an hour");
    harness
        .store
        .create_source(hourly, now())
        .await
        .expect("create");
    for generation in 1..=6 {
        harness
            .seed_snapshot(
                "src-hourly",
                &format!("seed-h-{generation}"),
                generation,
                "failed",
            )
            .await;
    }
    harness.claimed("src-hourly", "snap-h").await;
    assert!(matches!(
        fail(harness, "src-hourly", "snap-h", refusal::FETCH_FAILED).await,
        FailureOutcome::Failed { next_sync_at: Some(next), .. } if next == later(3_600)
    ));
}

async fn failure_does_not_schedule_an_archived_disabled_or_moved_source(harness: &Harness) {
    let mut off = new_source("src-off", "Off");
    off.enabled = false;
    harness
        .store
        .create_source(off, now())
        .await
        .expect("create");
    harness.claimed("src-off", "snap-off").await;
    assert_eq!(
        fail(harness, "src-off", "snap-off", refusal::FETCH_FAILED).await,
        FailureOutcome::Failed {
            generation: 1,
            next_sync_at: None,
        }
    );
    assert_eq!(stored(harness, "src-off").await.next_sync_at, None);

    let moved = harness.source("src-moved", "Moved").await;
    harness.claimed("src-moved", "snap-moved").await;
    move_url(harness, &moved).await;
    let scheduled_by_edit = stored(harness, "src-moved").await.next_sync_at;
    assert_eq!(
        fail(harness, "src-moved", "snap-moved", refusal::FETCH_FAILED).await,
        FailureOutcome::Failed {
            generation: 1,
            next_sync_at: None,
        }
    );
    assert_eq!(
        stored(harness, "src-moved").await.next_sync_at,
        scheduled_by_edit
    );

    harness.source("src-gone", "Gone").await;
    harness.claimed("src-gone", "snap-gone").await;
    archive_behind_the_store(harness, "src-gone").await;
    assert_eq!(
        fail(harness, "src-gone", "snap-gone", refusal::FETCH_FAILED).await,
        FailureOutcome::Failed {
            generation: 1,
            next_sync_at: None,
        }
    );
    let gone = stored(harness, "src-gone").await;
    assert_eq!(gone.next_sync_at, None);
    gone.validate()
        .expect("the archived row stays in the domain");
}

async fn a_full_batch_is_one_statement_and_keeps_its_ordinals(harness: &Harness) {
    harness.source("src-a", "Alpha").await;
    harness.claimed("src-a", "snap-1").await;
    // Every title three times: duplicate ordinals 1, 2 and 3 under one key.
    let titles: Vec<String> = (1..=MAX_OFFER_BATCH)
        .map(|n| format!("Fake Film {}", n.div_ceil(3)))
        .collect();
    let writes = offer_writes_of(&titles);
    let expected: Vec<(i64, String, i64)> = writes
        .iter()
        .map(|offer| {
            (
                offer.ordinal(),
                offer.offer_key().as_str().to_owned(),
                offer.duplicate_ordinal(),
            )
        })
        .collect();
    assert_eq!(
        expected
            .iter()
            .filter(|(_, _, duplicate)| *duplicate == 3)
            .count(),
        MAX_OFFER_BATCH / 3
    );
    // One statement: the rows it reports are the whole batch.
    assert_eq!(
        harness
            .store
            .write_offer_batch("src-a", "snap-1", writes)
            .await
            .expect("the batch is written"),
        OfferBatchOutcome::Written {
            rows: u64::try_from(MAX_OFFER_BATCH).expect("small"),
        }
    );
    let stored: Vec<(i64, String, i64)> = harness
        .rows(
            "SELECT ordinal, offer_key, duplicate_ordinal FROM ps_catalog_offers
              WHERE snapshot_id = 'snap-1' ORDER BY ordinal",
            &[],
        )
        .await
        .iter()
        .map(|row| {
            (
                row.i64("ordinal").expect("ordinal"),
                row.text("offer_key").expect("offer_key"),
                row.i64("duplicate_ordinal").expect("duplicate_ordinal"),
            )
        })
        .collect();
    assert_eq!(stored, expected);
    assert_eq!(
        harness
            .count(
                "SELECT COUNT(*) AS n FROM ps_catalog_offers
                  WHERE snapshot_id = 'snap-1' AND source_id = 'src-a' AND kind = 'movie'",
                &[],
            )
            .await,
        i64::try_from(MAX_OFFER_BATCH).expect("small")
    );

    // One more than a batch is refused whole.
    harness
        .store
        .write_offer_batch("src-a", "snap-1", offer_writes(MAX_OFFER_BATCH + 1))
        .await
        .expect_err("a batch holds at most a thousand offers");
    assert_eq!(
        harness
            .store
            .write_offer_batch("src-a", "snap-1", Vec::new())
            .await
            .expect("an empty batch"),
        OfferBatchOutcome::Written { rows: 0 }
    );
    assert_eq!(
        offer_count(harness, "snap-1").await,
        i64::try_from(MAX_OFFER_BATCH).expect("small")
    );
}

async fn a_batch_for_a_snapshot_no_longer_building_writes_nothing(harness: &Harness) {
    harness.source("src-a", "Alpha").await;
    harness.claimed("src-a", "snap-1").await;
    fail(harness, "src-a", "snap-1", refusal::FETCH_FAILED).await;
    assert_eq!(
        harness
            .store
            .write_offer_batch("src-a", "snap-1", offer_writes(3))
            .await
            .expect("the batch runs"),
        OfferBatchOutcome::NotBuilding
    );
    assert_eq!(offer_count(harness, "snap-1").await, 0);

    for (source_id, snapshot_id) in [("src-a", "missing"), ("missing", "snap-1")] {
        assert_eq!(
            harness
                .store
                .write_offer_batch(source_id, snapshot_id, offer_writes(1))
                .await
                .expect("the batch runs"),
            OfferBatchOutcome::NotBuilding
        );
    }
    assert_eq!(
        harness
            .count("SELECT COUNT(*) AS n FROM ps_catalog_offers", &[])
            .await,
        0
    );
}

async fn a_repeated_ordinal_is_refused_by_the_table(harness: &Harness) {
    harness.source("src-a", "Alpha").await;
    harness.claimed("src-a", "snap-1").await;
    harness
        .store
        .write_offer_batch("src-a", "snap-1", offer_writes(3))
        .await
        .expect("the first batch");
    // Other titles, so other keys, but the same ordinals 1 to 3.
    let others: Vec<String> = ["Other A", "Other B", "Other C"]
        .iter()
        .map(|title| (*title).to_owned())
        .collect();
    let error = harness
        .store
        .write_offer_batch("src-a", "snap-1", offer_writes_of(&others))
        .await
        .expect_err("an ordinal is written once per snapshot");
    assert_eq!(
        error.repository_kind(),
        Some(RepositoryErrorKind::UniqueViolation)
    );
    assert_eq!(error.validation_reason(), None);
    assert_eq!(offer_count(harness, "snap-1").await, 3);
}

async fn recovery_fails_building_and_resets_running_comparisons(harness: &Harness) {
    harness.source("src-a", "Alpha").await;
    harness.source("src-b", "Beta").await;
    harness.source("src-c", "Gamma").await;
    harness.seed_snapshot("src-c", "snap-c", 1, "active").await;
    harness
        .exec(
            "UPDATE ps_catalog_source_snapshots SET comparison_status = 'complete'
              WHERE id = 'snap-c'",
            Vec::new(),
        )
        .await;

    // Nothing to recover: no write at all.
    let marks_before = write_marks(harness).await;
    assert_eq!(
        harness
            .store
            .recover_interrupted(now())
            .await
            .expect("recovery"),
        RecoveryReport::default()
    );
    assert_eq!(write_marks(harness).await, marks_before);

    harness.claimed("src-a", "snap-a").await;
    harness.seed_snapshot("src-b", "snap-b", 1, "active").await;
    harness
        .exec(
            "UPDATE ps_catalog_source_snapshots SET comparison_status = 'running'
              WHERE id = 'snap-b'",
            Vec::new(),
        )
        .await;

    assert_eq!(
        harness
            .store
            .recover_interrupted(later(5))
            .await
            .expect("recovery"),
        RecoveryReport {
            interrupted_snapshots: 1,
            reset_comparisons: 1,
        }
    );
    assert_eq!(harness.statuses("src-a").await, [(1, "failed".to_owned())]);
    assert_eq!(
        snapshot_text(harness, "snap-a", "failure_reason")
            .await
            .as_deref(),
        Some(refusal::SYNC_INTERRUPTED)
    );
    assert_eq!(
        snapshot_time(harness, "snap-a", "completed_at").await,
        Some(later(5))
    );
    assert_eq!(
        snapshot_text(harness, "snap-b", "comparison_status")
            .await
            .as_deref(),
        Some("pending")
    );
    assert_eq!(
        snapshot_text(harness, "snap-c", "comparison_status")
            .await
            .as_deref(),
        Some("complete")
    );

    // A second pass finds nothing and writes nothing.
    let marks_before = write_marks(harness).await;
    assert_eq!(
        harness
            .store
            .recover_interrupted(later(10))
            .await
            .expect("recovery"),
        RecoveryReport::default()
    );
    assert_eq!(write_marks(harness).await, marks_before);
    // The source can sync again.
    assert_eq!(harness.claimed("src-a", "snap-a2").await.generation, 2);
}

/// A snapshot that starts building while the recovery waits for another
/// source's lock is not the recovery's: it stays `building`. PostgreSQL only;
/// SQLite runs one writer at a time, so the interleaving cannot occur.
async fn recovery_leaves_a_source_whose_lock_it_did_not_take(harness: &Harness) {
    let StoreDatastore::Postgres { pool } = &harness.datastore else {
        return;
    };
    harness.source("src-a", "Alpha").await;
    harness.claimed("src-a", "snap-a").await;
    harness.source("src-b", "Beta").await;

    // Another connection holds src-a's lock.
    let mut holder = pool.begin().await.expect("the holder begins");
    let holder_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *holder)
        .await
        .expect("the holder's backend");
    sqlx::query("SELECT id FROM ps_catalog_sources WHERE id = 'src-a' FOR UPDATE")
        .execute(&mut *holder)
        .await
        .expect("the holder takes src-a's lock");

    // The recovery picks src-a and waits for its lock.
    let store = harness.store.clone();
    let recovery = tokio::spawn(async move { store.recover_interrupted(later(5)).await });
    let waiting = async {
        loop {
            let blocked: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM pg_stat_activity WHERE $1 = ANY(pg_blocking_pids(pid))",
            )
            .bind(holder_pid)
            .fetch_one(pool)
            .await
            .expect("read the lock waits");
            if blocked > 0 {
                break;
            }
            tokio::task::yield_now().await;
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(120), waiting)
        .await
        .expect("the recovery waits on src-a's lock");

    // src-b starts building meanwhile, under its own lock.
    harness.claimed("src-b", "snap-b").await;
    holder.commit().await.expect("the holder releases src-a");

    let report = tokio::time::timeout(std::time::Duration::from_secs(120), recovery)
        .await
        .expect("the recovery finishes")
        .expect("the recovery task joins")
        .expect("recovery");
    assert_eq!(
        report,
        RecoveryReport {
            interrupted_snapshots: 1,
            reset_comparisons: 0,
        }
    );
    assert_eq!(harness.statuses("src-a").await, [(1, "failed".to_owned())]);
    assert_eq!(
        harness.statuses("src-b").await,
        [(1, "building".to_owned())]
    );
}

/// What moves with any write: on SQLite, the count of rows changed on the
/// test pool's one connection; on PostgreSQL, the row version (`xmin`) of
/// every source and snapshot row. Never empty.
async fn write_marks(harness: &Harness) -> Vec<String> {
    let marks: Vec<String> = if harness.postgres_engine() {
        harness
            .rows(
                "SELECT 'source ' || id || ' ' || xmin::text AS mark FROM ps_catalog_sources
                 UNION ALL
                 SELECT 'snapshot ' || id || ' ' || xmin::text FROM ps_catalog_source_snapshots
                 ORDER BY 1",
                &[],
            )
            .await
            .iter()
            .map(|row| row.text("mark").expect("a mark"))
            .collect()
    } else {
        harness
            .rows("SELECT total_changes() AS n", &[])
            .await
            .iter()
            .map(|row| row.i64("n").expect("a count").to_string())
            .collect()
    };
    assert!(!marks.is_empty(), "the marks see the stored rows");
    marks
}
