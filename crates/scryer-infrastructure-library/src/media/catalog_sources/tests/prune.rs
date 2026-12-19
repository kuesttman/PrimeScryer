use scryer_application::catalog_sources::domain::PURGE_BATCH_SIZE;
use scryer_application::catalog_sources::ports::{
    ActivationOutcome, CatalogSnapshotPruneRepository, CatalogSnapshotSyncRepository,
    FailureOutcome, MAX_OFFER_BATCH, OfferBatchOutcome, PurgeOutcome, PurgeTarget,
    SnapshotActivation, SnapshotFailure,
};
use scryer_application::catalog_sources::{CatalogOfferWrite, refusal};

use super::super::prune::{
    NEXT_SOURCE_WITH_PRUNABLE_SUMMARIES_SQL, NEXT_TO_PURGE_AFTER_SQL, NEXT_TO_PURGE_SQL,
    PRUNABLE_SUMMARIES_SQL, PURGE_BATCH_SQL,
};
use super::{Harness, counts, key, now, offer_writes};
use crate::queries::sql_runtime::SqlArg;

on_both_engines!(
    purging_touches_only_terminal_snapshots_and_keeps_decisions,
    an_empty_terminal_snapshot_is_marked_purged,
    a_full_batch_leaves_the_snapshot_to_the_next_pass,
    purging_rotates_between_sources,
    summaries_beyond_the_retained_thirty_are_pruned_oldest_first,
    the_next_snapshot_to_purge_is_served_by_its_partial_index,
    a_purge_batch_is_served_by_the_ordinal_index,
    summary_pruning_is_served_by_its_indexes,
    sources_with_prunable_summaries_rotate_whatever_offers_are_left,
    the_next_source_with_prunable_summaries_is_served_by_its_indexes,
);

/// `count` failed snapshots of the source, generations 1 onwards, their
/// offers marked purged or not.
async fn seed_failed(harness: &Harness, source_id: &str, count: i64, purged: bool) {
    harness
        .source(source_id, &format!("Source {source_id}"))
        .await;
    for generation in 1..=count {
        harness
            .seed_snapshot(
                source_id,
                &format!("{source_id}-{generation}"),
                generation,
                "failed",
            )
            .await;
    }
    if purged {
        harness
            .exec(
                "UPDATE ps_catalog_source_snapshots SET offers_purged_at = {}
                  WHERE source_id = {}",
                vec![harness.at(now()), SqlArg::Text(source_id.to_owned())],
            )
            .await;
    }
}

async fn next_with_summaries(harness: &Harness, after: Option<&str>) -> Option<String> {
    harness
        .store
        .next_source_with_prunable_summaries(after.map(str::to_owned))
        .await
        .expect("the read runs")
}

async fn sources_with_prunable_summaries_rotate_whatever_offers_are_left(harness: &Harness) {
    // Every snapshot of src-a and src-d is marked purged, as a pass that
    // then failed before pruning the summaries leaves them: no offer is left
    // to purge, but more than 30 summaries are. src-b keeps fewer than 30;
    // src-c has more, but its offers are not purged yet.
    seed_failed(harness, "src-a", 35, true).await;
    seed_failed(harness, "src-b", 10, true).await;
    seed_failed(harness, "src-c", 40, false).await;
    seed_failed(harness, "src-d", 32, true).await;
    assert_eq!(
        harness
            .store
            .next_snapshot_to_purge(None)
            .await
            .expect("read"),
        Some(target("src-c", "src-c-1")),
        "only src-c has offers to purge"
    );

    assert_eq!(
        next_with_summaries(harness, None).await.as_deref(),
        Some("src-a")
    );
    assert_eq!(
        next_with_summaries(harness, Some("src-a")).await.as_deref(),
        Some("src-d")
    );
    assert_eq!(next_with_summaries(harness, Some("src-d")).await, None);

    assert_eq!(
        harness
            .store
            .prune_snapshot_summaries("src-a")
            .await
            .expect("prune"),
        5
    );
    assert_eq!(
        next_with_summaries(harness, None).await.as_deref(),
        Some("src-d")
    );
    assert_eq!(
        harness
            .store
            .prune_snapshot_summaries("src-d")
            .await
            .expect("prune"),
        2
    );
    assert_eq!(next_with_summaries(harness, None).await, None);
}

async fn the_next_source_with_prunable_summaries_is_served_by_its_indexes(harness: &Harness) {
    let generations = harness
        .unique_index("ps_catalog_source_snapshots", &["source_id", "generation"])
        .await;
    let plan = harness
        .plan(
            NEXT_SOURCE_WITH_PRUNABLE_SUMMARIES_SQL,
            vec![SqlArg::Text(String::new()), SqlArg::I64(29)],
        )
        .await;
    assert!(
        plan.iter().any(|step| step.contains(&generations)),
        "plan: {plan:?}, index: {generations}"
    );
}

fn target(source_id: &str, snapshot_id: &str) -> PurgeTarget {
    PurgeTarget {
        source_id: source_id.to_owned(),
        snapshot_id: snapshot_id.to_owned(),
    }
}

async fn purge(harness: &Harness, source_id: &str, snapshot_id: &str) -> PurgeOutcome {
    harness
        .store
        .purge_offer_batch(&target(source_id, snapshot_id), now())
        .await
        .expect("the purge runs")
}

async fn next(harness: &Harness, after: Option<&str>) -> Option<PurgeTarget> {
    harness
        .store
        .next_snapshot_to_purge(after.map(str::to_owned))
        .await
        .expect("the read runs")
}

/// Writes `offers` to a building snapshot, a batch at a time.
async fn write_all(
    harness: &Harness,
    source_id: &str,
    snapshot_id: &str,
    mut offers: Vec<CatalogOfferWrite>,
) {
    while !offers.is_empty() {
        let rest = offers.split_off(offers.len().min(MAX_OFFER_BATCH));
        let outcome = harness
            .store
            .write_offer_batch(source_id, snapshot_id, offers)
            .await
            .expect("the batch is written");
        assert!(matches!(outcome, OfferBatchOutcome::Written { .. }));
        offers = rest;
    }
}

/// A snapshot of `source_id` with `offers` offers, left `building`.
async fn built(harness: &Harness, source_id: &str, snapshot_id: &str, offers: usize) {
    harness.claimed(source_id, snapshot_id).await;
    write_all(harness, source_id, snapshot_id, offer_writes(offers)).await;
}

async fn activated(harness: &Harness, source_id: &str, snapshot_id: &str) {
    let outcome = harness
        .store
        .activate_snapshot(
            SnapshotActivation {
                source_id: source_id.to_owned(),
                snapshot_id: snapshot_id.to_owned(),
                counts: counts(3),
                key_fingerprint: key('f'),
            },
            now(),
        )
        .await
        .expect("activate");
    assert!(matches!(outcome, ActivationOutcome::Activated { .. }));
}

async fn failed(harness: &Harness, source_id: &str, snapshot_id: &str) {
    let outcome = harness
        .store
        .fail_snapshot(
            SnapshotFailure {
                source_id: source_id.to_owned(),
                snapshot_id: snapshot_id.to_owned(),
                reason: refusal::FETCH_FAILED,
                counts: counts(0),
            },
            now(),
        )
        .await
        .expect("fail");
    assert!(matches!(outcome, FailureOutcome::Failed { .. }));
}

/// Inserts one offer of `snapshot_id` directly, whatever the snapshot's state.
async fn seed_offer(harness: &Harness, source_id: &str, snapshot_id: &str, ordinal: i64) {
    harness
        .exec(
            "INSERT INTO ps_catalog_offers (id, snapshot_id, source_id, ordinal, offer_key,
                 key_version, duplicate_ordinal, kind, title_raw, title_normalized)
             VALUES ({}, {}, {}, {}, {}, 1, 1, 'movie', 'Title', 'title')",
            vec![
                SqlArg::Text(format!("{snapshot_id}-offer-{ordinal}")),
                SqlArg::Text(snapshot_id.to_owned()),
                SqlArg::Text(source_id.to_owned()),
                SqlArg::I64(ordinal),
                SqlArg::Text(format!("{ordinal:064}")),
            ],
        )
        .await;
}

async fn offer_count(harness: &Harness, snapshot_id: &str) -> i64 {
    harness
        .count(
            "SELECT COUNT(*) AS n FROM ps_catalog_offers WHERE snapshot_id = {}",
            &[SqlArg::Text(snapshot_id.to_owned())],
        )
        .await
}

async fn match_count(harness: &Harness, snapshot_id: &str) -> i64 {
    harness
        .count(
            "SELECT COUNT(*) AS n FROM ps_catalog_matches WHERE snapshot_id = {}",
            &[SqlArg::Text(snapshot_id.to_owned())],
        )
        .await
}

async fn purged(harness: &Harness, snapshot_id: &str) -> bool {
    harness
        .rows(
            "SELECT offers_purged_at FROM ps_catalog_source_snapshots WHERE id = {}",
            &[SqlArg::Text(snapshot_id.to_owned())],
        )
        .await
        .first()
        .expect("the snapshot exists")
        .opt_timestamp("offers_purged_at")
        .expect("a timestamp")
        .is_some()
}

async fn purging_touches_only_terminal_snapshots_and_keeps_decisions(harness: &Harness) {
    harness.source("src-a", "Alpha").await;
    built(harness, "src-a", "snap-1", 3).await;
    activated(harness, "src-a", "snap-1").await;
    built(harness, "src-a", "snap-2", 3).await;
    failed(harness, "src-a", "snap-2").await;
    built(harness, "src-a", "snap-3", 3).await;
    activated(harness, "src-a", "snap-3").await;
    built(harness, "src-a", "snap-4", 3).await;
    assert_eq!(
        harness.statuses("src-a").await,
        [
            (1, "superseded".to_owned()),
            (2, "failed".to_owned()),
            (3, "active".to_owned()),
            (4, "building".to_owned()),
        ]
    );
    // Comparison rows on a superseded and on the active snapshot, and two
    // review decisions.
    harness
        .exec(
            "INSERT INTO ps_catalog_matches (offer_id, snapshot_id, comparison_run, offer_key,
                 sort_key, verdict, confidence, in_plan, in_review, policy_version, computed_at)
             SELECT id, snapshot_id, 1, offer_key, title_normalized, 'missing', 50, 0, 0,
                    'policy-1', {}
               FROM ps_catalog_offers WHERE snapshot_id IN ('snap-1', 'snap-3')",
            vec![harness.at(now())],
        )
        .await;
    harness.seed_decision("src-a", &key('1')).await;
    harness.seed_decision("src-a", &key('2')).await;

    let first = next(harness, None).await;
    assert_eq!(first, Some(target("src-a", "snap-1")));
    assert_eq!(
        purge(harness, "src-a", "snap-1").await,
        PurgeOutcome::Deleted {
            offers: 3,
            finished: true,
        }
    );
    assert_eq!(match_count(harness, "snap-1").await, 0);
    assert!(purged(harness, "snap-1").await);

    assert_eq!(next(harness, None).await, Some(target("src-a", "snap-2")));
    assert_eq!(
        purge(harness, "src-a", "snap-2").await,
        PurgeOutcome::Deleted {
            offers: 3,
            finished: true,
        }
    );
    assert_eq!(next(harness, None).await, None);

    // The active and the building snapshot are never purged, and a purged
    // snapshot is not purged twice.
    for snapshot_id in ["snap-3", "snap-4", "snap-1"] {
        assert_eq!(
            purge(harness, "src-a", snapshot_id).await,
            PurgeOutcome::Skipped
        );
    }
    assert_eq!(
        purge(harness, "missing", "snap-2").await,
        PurgeOutcome::Skipped
    );
    assert_eq!(
        purge(harness, "src-a", "missing").await,
        PurgeOutcome::Skipped
    );
    assert_eq!(offer_count(harness, "snap-3").await, 3);
    assert_eq!(match_count(harness, "snap-3").await, 3);
    assert_eq!(offer_count(harness, "snap-4").await, 3);
    assert!(!purged(harness, "snap-3").await);
    assert!(!purged(harness, "snap-4").await);
    assert_eq!(
        harness
            .count(
                "SELECT COUNT(*) AS n FROM ps_catalog_review_decisions WHERE source_id = 'src-a'",
                &[],
            )
            .await,
        2
    );
}

async fn an_empty_terminal_snapshot_is_marked_purged(harness: &Harness) {
    harness.source("src-a", "Alpha").await;
    harness.seed_snapshot("src-a", "snap-1", 1, "failed").await;
    assert_eq!(next(harness, None).await, Some(target("src-a", "snap-1")));
    assert_eq!(
        purge(harness, "src-a", "snap-1").await,
        PurgeOutcome::Deleted {
            offers: 0,
            finished: true,
        }
    );
    let marked = harness
        .rows(
            "SELECT offers_purged_at FROM ps_catalog_source_snapshots WHERE id = 'snap-1'",
            &[],
        )
        .await;
    assert_eq!(
        marked
            .first()
            .expect("the snapshot")
            .opt_timestamp("offers_purged_at")
            .expect("a timestamp"),
        Some(now())
    );
    assert_eq!(next(harness, None).await, None);
}

async fn a_full_batch_leaves_the_snapshot_to_the_next_pass(harness: &Harness) {
    harness.source("src-a", "Alpha").await;
    built(harness, "src-a", "snap-1", PURGE_BATCH_SIZE + 2).await;
    failed(harness, "src-a", "snap-1").await;
    let full = u64::try_from(PURGE_BATCH_SIZE).expect("small");
    assert_eq!(
        purge(harness, "src-a", "snap-1").await,
        PurgeOutcome::Deleted {
            offers: full,
            finished: false,
        }
    );
    assert!(!purged(harness, "snap-1").await);
    assert_eq!(offer_count(harness, "snap-1").await, 2);
    // The batch takes the lowest ordinals first.
    assert_eq!(
        harness
            .count(
                "SELECT MIN(ordinal) AS n FROM ps_catalog_offers WHERE snapshot_id = 'snap-1'",
                &[],
            )
            .await,
        i64::try_from(PURGE_BATCH_SIZE).expect("small") + 1
    );
    assert_eq!(next(harness, None).await, Some(target("src-a", "snap-1")));
    assert_eq!(
        purge(harness, "src-a", "snap-1").await,
        PurgeOutcome::Deleted {
            offers: 2,
            finished: true,
        }
    );
    assert!(purged(harness, "snap-1").await);
    assert_eq!(next(harness, None).await, None);
}

async fn purging_rotates_between_sources(harness: &Harness) {
    for (source_id, name) in [("src-a", "Alpha"), ("src-b", "Beta"), ("src-c", "Gamma")] {
        harness.source(source_id, name).await;
    }
    harness.seed_snapshot("src-a", "snap-a1", 1, "failed").await;
    harness
        .seed_snapshot("src-a", "snap-a2", 2, "superseded")
        .await;
    harness.seed_snapshot("src-c", "snap-c1", 1, "failed").await;
    // src-b only has an active snapshot: nothing to purge there.
    harness.seed_snapshot("src-b", "snap-b1", 1, "active").await;

    assert_eq!(next(harness, None).await, Some(target("src-a", "snap-a1")));
    assert_eq!(
        next(harness, Some("src-a")).await,
        Some(target("src-c", "snap-c1"))
    );
    assert_eq!(next(harness, Some("src-c")).await, None);
}

async fn summaries_beyond_the_retained_thirty_are_pruned_oldest_first(harness: &Harness) {
    harness.source("src-a", "Alpha").await;
    // The active snapshot is the oldest; 139 failed ones follow it.
    harness.seed_snapshot("src-a", "snap-1", 1, "active").await;
    for generation in 2..=140 {
        harness
            .seed_snapshot("src-a", &format!("snap-{generation}"), generation, "failed")
            .await;
    }
    // Every failed snapshot has its offers purged but the third, which still
    // has offers. The fourth is marked purged yet still has an offer: the
    // marker alone never lets its summary, and so its offers, go.
    harness
        .exec(
            "UPDATE ps_catalog_source_snapshots SET offers_purged_at = {}
              WHERE source_id = 'src-a' AND status = 'failed' AND generation <> 3",
            vec![harness.at(now())],
        )
        .await;
    seed_offer(harness, "src-a", "snap-3", 1).await;
    seed_offer(harness, "src-a", "snap-4", 1).await;
    // Another source is left alone.
    harness.source("src-b", "Beta").await;
    harness.seed_snapshot("src-b", "other-1", 1, "failed").await;

    // Retained: generations 111 to 140. Prunable: 2 to 110 but 3 and 4,
    // oldest first and a hundred at a time.
    assert_eq!(
        harness
            .store
            .prune_snapshot_summaries("src-a")
            .await
            .expect("prune"),
        100
    );
    let left: Vec<i64> = harness
        .statuses("src-a")
        .await
        .into_iter()
        .map(|(generation, _)| generation)
        .collect();
    let mut expected = vec![1, 3, 4];
    expected.extend(104..=140);
    assert_eq!(left, expected);

    assert_eq!(
        harness
            .store
            .prune_snapshot_summaries("src-a")
            .await
            .expect("prune"),
        7
    );
    let left: Vec<i64> = harness
        .statuses("src-a")
        .await
        .into_iter()
        .map(|(generation, _)| generation)
        .collect();
    let mut expected = vec![1, 3, 4];
    expected.extend(111..=140);
    assert_eq!(left, expected);
    assert_eq!(offer_count(harness, "snap-3").await, 1);
    assert_eq!(offer_count(harness, "snap-4").await, 1);

    // Nothing left to prune: nothing written.
    assert_eq!(
        harness
            .store
            .prune_snapshot_summaries("src-a")
            .await
            .expect("prune"),
        0
    );
    assert_eq!(
        harness
            .store
            .prune_snapshot_summaries("src-b")
            .await
            .expect("prune"),
        0
    );
    assert_eq!(harness.statuses("src-b").await, [(1, "failed".to_owned())]);
}

async fn the_next_snapshot_to_purge_is_served_by_its_partial_index(harness: &Harness) {
    let first = harness.plan(NEXT_TO_PURGE_SQL, Vec::new()).await;
    assert!(
        first
            .iter()
            .any(|step| step.contains("ps_idx_catalog_snapshots_to_purge")),
        "plan: {first:?}"
    );
    let after = harness
        .plan(
            NEXT_TO_PURGE_AFTER_SQL,
            vec![SqlArg::Text("src-a".to_owned())],
        )
        .await;
    assert!(
        after
            .iter()
            .any(|step| step.contains("ps_idx_catalog_snapshots_to_purge")),
        "plan: {after:?}"
    );
}

async fn a_purge_batch_is_served_by_the_ordinal_index(harness: &Harness) {
    let index = harness
        .unique_index("ps_catalog_offers", &["snapshot_id", "ordinal"])
        .await;
    let plan = harness
        .plan(
            PURGE_BATCH_SQL,
            vec![SqlArg::Text("snap-1".to_owned()), SqlArg::I64(5_000)],
        )
        .await;
    assert!(
        plan.iter().any(|step| step.contains(&index)),
        "plan: {plan:?}, index: {index}"
    );
}

async fn summary_pruning_is_served_by_its_indexes(harness: &Harness) {
    let generations = harness
        .unique_index("ps_catalog_source_snapshots", &["source_id", "generation"])
        .await;
    let offer_indexes = [
        harness
            .unique_index("ps_catalog_offers", &["snapshot_id", "ordinal"])
            .await,
        harness
            .unique_index(
                "ps_catalog_offers",
                &["snapshot_id", "offer_key", "duplicate_ordinal"],
            )
            .await,
        "ps_idx_catalog_offers_title".to_owned(),
    ];
    let plan = harness
        .plan(
            PRUNABLE_SUMMARIES_SQL,
            vec![
                SqlArg::Text("src-a".to_owned()),
                SqlArg::Text("src-a".to_owned()),
                SqlArg::I64(29),
                SqlArg::I64(100),
            ],
        )
        .await;
    assert!(
        plan.iter().any(|step| step.contains(&generations)),
        "plan: {plan:?}, index: {generations}"
    );
    // The offer check is an index probe per summary, never a scan.
    assert!(
        plan.iter()
            .any(|step| offer_indexes.iter().any(|index| step.contains(index))),
        "plan: {plan:?}, indexes: {offer_indexes:?}"
    );
    assert!(
        !plan
            .iter()
            .any(|step| step.contains("Seq Scan") || step.trim_start().starts_with("SCAN ")),
        "plan: {plan:?}"
    );
}
