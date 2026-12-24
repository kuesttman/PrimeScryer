use std::collections::BTreeSet;

use scryer_application::catalog_sources::comparison_ports::{
    BatchWriteOutcome, COMPARISON_BATCH, CatalogComparisonRepository, ComparisonBatchWrite,
    ComparisonOffer, ComparisonRound, PendingComparison, RecomputeOutcome, RoundCompletion,
    RoundFailure, RoundStart, VerdictCounts,
};
use scryer_application::catalog_sources::ports::{
    CatalogSnapshotSyncRepository, CatalogSourceReadRepository, CatalogSourceRepository,
    RecoveryReport,
};
use scryer_application::catalog_sources::{
    CATALOG_COMPARE_V2, ComparisonStatus, MatchVerdict, OfferKind, POLICY_VERSION, refusal,
};
use scryer_domain::MediaFacet;

use super::super::comparison::{
    BATCH_OFFERS_SQL, PENDING_SQL, batch_decisions_statement, complete_round_sql,
};
use super::{
    Harness, activated_with, compared, comparison_row, key, later, now, started_round, write_rows,
};
use crate::queries::sql_runtime::SqlArg;

on_both_engines!(
    a_round_runs_from_pending_to_complete,
    a_running_round_continues_from_its_stored_cursor,
    a_recompute_ends_the_running_round_and_the_next_starts_over,
    a_stale_run_neither_writes_nor_closes,
    a_failed_round_keeps_its_reason_until_the_next_round,
    recovery_restarts_a_running_round_from_zero,
    a_later_round_replaces_the_rows_of_an_earlier_one,
    a_batch_outside_its_round_is_refused_before_any_write,
    recompute_needs_an_active_snapshot_of_a_live_source,
    a_round_completes_only_once_its_cursor_covers_every_offer,
    a_full_batch_is_written_in_one_round_trip,
    the_completion_probes_the_offers_after_the_cursor_by_ordinal,
    the_round_reads_are_served_by_their_indexes,
);

/// The comparison columns of a snapshot.
#[derive(Debug, PartialEq, Eq)]
struct Stored {
    status: String,
    run: i64,
    cursor: i64,
    counts: VerdictCounts,
    failure_reason: Option<String>,
    policy_version: Option<String>,
}

async fn stored(harness: &Harness, snapshot_id: &str) -> Stored {
    let rows = harness
        .rows(
            "SELECT comparison_status, comparison_run, comparison_cursor, owned_count,
                    missing_count, version_differs_count, not_in_catalog_count,
                    uncertain_count, comparison_failure_reason, comparison_policy_version
               FROM ps_catalog_source_snapshots WHERE id = {}",
            &[SqlArg::Text(snapshot_id.to_owned())],
        )
        .await;
    let row = rows.first().expect("the snapshot");
    Stored {
        status: row.text("comparison_status").expect("status"),
        run: row.i64("comparison_run").expect("run"),
        cursor: row.i64("comparison_cursor").expect("cursor"),
        counts: VerdictCounts {
            owned: row.i64("owned_count").expect("owned"),
            missing: row.i64("missing_count").expect("missing"),
            version_differs: row.i64("version_differs_count").expect("differs"),
            not_in_catalog: row.i64("not_in_catalog_count").expect("not in catalog"),
            uncertain: row.i64("uncertain_count").expect("uncertain"),
        },
        failure_reason: row
            .opt_text("comparison_failure_reason")
            .expect("failure reason"),
        policy_version: row
            .opt_text("comparison_policy_version")
            .expect("policy version"),
    }
}

/// The comparison rows of a snapshot: `(offer_id, comparison_run, verdict)`
/// by offer id.
async fn match_rows(harness: &Harness, snapshot_id: &str) -> Vec<(String, i64, String)> {
    harness
        .rows(
            "SELECT offer_id, comparison_run, verdict FROM ps_catalog_matches
              WHERE snapshot_id = {} ORDER BY offer_id",
            &[SqlArg::Text(snapshot_id.to_owned())],
        )
        .await
        .iter()
        .map(|row| {
            (
                row.text("offer_id").expect("offer id"),
                row.i64("comparison_run").expect("run"),
                row.text("verdict").expect("verdict"),
            )
        })
        .collect()
}

async fn batch(harness: &Harness, round: &ComparisonRound) -> Vec<ComparisonOffer> {
    harness
        .store
        .read_comparison_batch(round)
        .await
        .expect("the batch reads")
        .offers
}

fn written(outcome: BatchWriteOutcome) -> ComparisonRound {
    match outcome {
        BatchWriteOutcome::Written(round) => round,
        BatchWriteOutcome::RoundEnded => panic!("the round ended"),
    }
}

/// Verdicts by ordinal: owned, missing, uncertain, not in catalog, and
/// version differs from the fifth on.
fn by_ordinal(offer: &ComparisonOffer) -> MatchVerdict {
    match offer.ordinal {
        1 => MatchVerdict::Owned,
        2 => MatchVerdict::Missing,
        3 => MatchVerdict::Uncertain,
        4 => MatchVerdict::NotInCatalog,
        _ => MatchVerdict::VersionDiffers,
    }
}

async fn a_round_runs_from_pending_to_complete(harness: &Harness) {
    harness.source("src-a", "Alpha").await;
    harness.source("src-b", "Beta").await;
    activated_with(
        harness,
        "src-a",
        "snap-a",
        &["One", "Two", "Three", "Four", "Five"],
    )
    .await;
    activated_with(harness, "src-b", "snap-b", &["Other"]).await;
    let store = &harness.store;
    assert_eq!(
        store.pending_comparisons().await.expect("pending"),
        [
            PendingComparison {
                source_id: "src-a".to_owned(),
                snapshot_id: "snap-a".to_owned(),
                status: ComparisonStatus::Pending,
            },
            PendingComparison {
                source_id: "src-b".to_owned(),
                snapshot_id: "snap-b".to_owned(),
                status: ComparisonStatus::Pending,
            },
        ]
    );

    let round = started_round(harness, "src-a", "snap-a").await;
    assert_eq!(
        round,
        ComparisonRound {
            source_id: "src-a".to_owned(),
            snapshot_id: "snap-a".to_owned(),
            run: 1,
            cursor: 0,
        }
    );
    let offers = batch(harness, &round).await;
    assert_eq!(
        offers.iter().map(|offer| offer.ordinal).collect::<Vec<_>>(),
        [1, 2, 3, 4, 5]
    );
    let first = offers.first().expect("an offer");
    assert_eq!(first.snapshot_id, "snap-a");
    assert_eq!(first.kind, OfferKind::Movie);
    assert_eq!(first.year, Some(2001));

    // Two batches: the counts are summed and the cursor moves.
    let (head, tail) = offers.split_at(3);
    let round = written(write_rows(harness, &round, head, by_ordinal).await);
    assert_eq!(round.cursor, 3);
    let after_first = stored(harness, "snap-a").await;
    assert_eq!(after_first.status, "running");
    assert_eq!(after_first.cursor, 3);
    assert_eq!(after_first.counts.total(), 3);
    let round = written(write_rows(harness, &round, tail, by_ordinal).await);
    assert_eq!(round.cursor, 5);
    assert!(batch(harness, &round).await.is_empty());

    let completed = store
        .complete_comparison_round(&round, &CATALOG_COMPARE_V2, later(60))
        .await
        .expect("the round completes");
    let counts = VerdictCounts {
        owned: 1,
        missing: 1,
        version_differs: 1,
        not_in_catalog: 1,
        uncertain: 1,
    };
    assert_eq!(completed, RoundCompletion::Completed(counts));
    let done = stored(harness, "snap-a").await;
    assert_eq!(
        done,
        Stored {
            status: "complete".to_owned(),
            run: 1,
            cursor: 5,
            counts,
            failure_reason: None,
            policy_version: Some(POLICY_VERSION.to_owned()),
        }
    );
    let snapshot = store
        .snapshot_history("src-a", None, Some(1))
        .await
        .expect("history")
        .into_iter()
        .next()
        .expect("the active snapshot");
    assert_eq!(snapshot.comparison_status, ComparisonStatus::Complete);
    assert_eq!(snapshot.comparison_completed_at, Some(later(60)));
    assert_eq!(match_rows(harness, "snap-a").await.len(), 5);

    // Only the other source is still due; a completed round is not.
    assert_eq!(
        store
            .pending_comparisons()
            .await
            .expect("pending")
            .iter()
            .map(|pending| pending.source_id.as_str())
            .collect::<Vec<_>>(),
        ["src-b"]
    );
    assert_eq!(
        store
            .start_comparison_round("src-a", "snap-a")
            .await
            .expect("start"),
        RoundStart::NotDue
    );
}

async fn a_running_round_continues_from_its_stored_cursor(harness: &Harness) {
    harness.source("src-a", "Alpha").await;
    activated_with(harness, "src-a", "snap-a", &["One", "Two", "Three"]).await;
    let round = started_round(harness, "src-a", "snap-a").await;
    let offers = batch(harness, &round).await;
    let (head, _) = offers.split_at(2);
    written(write_rows(harness, &round, head, by_ordinal).await);

    // A later tick finds the round running and continues it.
    assert_eq!(
        harness
            .store
            .pending_comparisons()
            .await
            .expect("pending")
            .first()
            .map(|pending| pending.status),
        Some(ComparisonStatus::Running)
    );
    let continued = harness
        .store
        .start_comparison_round("src-a", "snap-a")
        .await
        .expect("start");
    let round = match continued {
        RoundStart::Continued(round) => round,
        other => panic!("expected the same round, got {other:?}"),
    };
    assert_eq!((round.run, round.cursor), (1, 2));
    let rest = batch(harness, &round).await;
    assert_eq!(
        rest.iter().map(|offer| offer.ordinal).collect::<Vec<_>>(),
        [3]
    );
    let round = written(write_rows(harness, &round, &rest, by_ordinal).await);
    assert!(matches!(
        harness
            .store
            .complete_comparison_round(&round, &CATALOG_COMPARE_V2, now())
            .await
            .expect("complete"),
        RoundCompletion::Completed(counts) if counts.total() == 3
    ));
    assert_eq!(stored(harness, "snap-a").await.run, 1);
}

async fn a_recompute_ends_the_running_round_and_the_next_starts_over(harness: &Harness) {
    harness.source("src-a", "Alpha").await;
    activated_with(harness, "src-a", "snap-a", &["One", "Two", "Three"]).await;
    let round = started_round(harness, "src-a", "snap-a").await;
    let offers = batch(harness, &round).await;
    let (head, tail) = offers.split_at(1);
    let round = written(write_rows(harness, &round, head, by_ordinal).await);

    // Anything that sets the snapshot back to pending, as a decision does,
    // ends the round at its next compare-and-set.
    assert_eq!(
        harness
            .store
            .request_recompute("src-a")
            .await
            .expect("recompute"),
        RecomputeOutcome::Requested
    );
    assert_eq!(
        write_rows(harness, &round, tail, by_ordinal).await,
        BatchWriteOutcome::RoundEnded
    );
    assert_eq!(
        harness
            .store
            .complete_comparison_round(&round, &CATALOG_COMPARE_V2, now())
            .await
            .expect("complete"),
        RoundCompletion::RoundEnded
    );
    let pending = stored(harness, "snap-a").await;
    assert_eq!(pending.status, "pending");
    assert_eq!((pending.run, pending.cursor), (1, 1));
    assert_eq!(match_rows(harness, "snap-a").await.len(), 1);

    // The next round starts from the first offer with its counts reset.
    let next = started_round(harness, "src-a", "snap-a").await;
    assert_eq!((next.run, next.cursor), (2, 0));
    let restarted = stored(harness, "snap-a").await;
    assert_eq!(restarted.status, "running");
    assert_eq!(restarted.counts, VerdictCounts::default());
    assert_eq!(batch(harness, &next).await.len(), 3);
}

async fn a_stale_run_neither_writes_nor_closes(harness: &Harness) {
    harness.source("src-a", "Alpha").await;
    activated_with(harness, "src-a", "snap-a", &["One", "Two"]).await;
    let old = started_round(harness, "src-a", "snap-a").await;
    let offers = batch(harness, &old).await;
    harness
        .store
        .request_recompute("src-a")
        .await
        .expect("recompute");
    let current = started_round(harness, "src-a", "snap-a").await;
    assert_eq!(current.run, 2);

    // The old round sits at the same cursor, 0, so only its run is stale.
    assert_eq!(old.cursor, current.cursor);
    assert_eq!(
        write_rows(harness, &old, &offers, by_ordinal).await,
        BatchWriteOutcome::RoundEnded
    );
    assert_eq!(
        harness
            .store
            .complete_comparison_round(&old, &CATALOG_COMPARE_V2, now())
            .await
            .expect("complete"),
        RoundCompletion::RoundEnded
    );
    assert_eq!(
        harness
            .store
            .fail_comparison_round(&old, refusal::COMPARISON_LOCAL_READ_FAILED)
            .await
            .expect("fail"),
        RoundFailure::RoundEnded
    );
    // A cursor behind the stored one is just as stale.
    let current = written(write_rows(harness, &current, &offers[..1], by_ordinal).await);
    let behind = ComparisonRound {
        cursor: 0,
        ..current.clone()
    };
    assert_eq!(
        write_rows(harness, &behind, &offers[1..], by_ordinal).await,
        BatchWriteOutcome::RoundEnded
    );
    assert!(
        match_rows(harness, "snap-a")
            .await
            .iter()
            .all(|row| row.1 == 2)
    );
    let state = stored(harness, "snap-a").await;
    assert_eq!(
        (state.status.as_str(), state.run, state.cursor),
        ("running", 2, 1)
    );
    assert_eq!(state.counts.total(), 1);
}

async fn a_failed_round_keeps_its_reason_until_the_next_round(harness: &Harness) {
    harness.source("src-a", "Alpha").await;
    activated_with(harness, "src-a", "snap-a", &["One", "Two"]).await;
    let round = started_round(harness, "src-a", "snap-a").await;
    let offers = batch(harness, &round).await;
    let round = written(write_rows(harness, &round, &offers[..1], by_ordinal).await);

    // Only a comparison failure code is stored, never another reason.
    assert!(
        harness
            .store
            .fail_comparison_round(&round, refusal::NAME_TAKEN)
            .await
            .is_err()
    );
    assert_eq!(
        harness
            .store
            .fail_comparison_round(&round, refusal::COMPARISON_LOCAL_FACTS_INCONSISTENT)
            .await
            .expect("fail"),
        RoundFailure::Failed
    );
    let failed = stored(harness, "snap-a").await;
    assert_eq!(failed.status, "failed");
    assert_eq!(
        failed.failure_reason.as_deref(),
        Some(refusal::COMPARISON_LOCAL_FACTS_INCONSISTENT)
    );
    let snapshot = harness
        .store
        .snapshot_history("src-a", None, Some(1))
        .await
        .expect("history")
        .into_iter()
        .next()
        .expect("the snapshot");
    assert_eq!(snapshot.comparison_status, ComparisonStatus::Failed);
    assert_eq!(
        snapshot.comparison_failure_reason,
        Some(refusal::COMPARISON_LOCAL_FACTS_INCONSISTENT)
    );
    // A failed comparison is not due, and a closed round cannot write.
    assert!(
        harness
            .store
            .pending_comparisons()
            .await
            .expect("pending")
            .is_empty()
    );
    assert_eq!(
        harness
            .store
            .start_comparison_round("src-a", "snap-a")
            .await
            .expect("start"),
        RoundStart::NotDue
    );
    assert_eq!(
        write_rows(harness, &round, &offers[1..], by_ordinal).await,
        BatchWriteOutcome::RoundEnded
    );

    // A recompute reopens it, and the new round clears the reason.
    harness
        .store
        .request_recompute("src-a")
        .await
        .expect("recompute");
    let next = started_round(harness, "src-a", "snap-a").await;
    assert_eq!(next.run, 2);
    assert_eq!(stored(harness, "snap-a").await.failure_reason, None);
}

async fn recovery_restarts_a_running_round_from_zero(harness: &Harness) {
    harness.source("src-a", "Alpha").await;
    activated_with(harness, "src-a", "snap-a", &["One", "Two"]).await;
    let round = started_round(harness, "src-a", "snap-a").await;
    let offers = batch(harness, &round).await;
    let round = written(write_rows(harness, &round, &offers[..1], by_ordinal).await);

    assert_eq!(
        harness
            .store
            .recover_interrupted(later(5))
            .await
            .expect("recovery"),
        RecoveryReport {
            interrupted_snapshots: 0,
            reset_comparisons: 1,
        }
    );
    assert_eq!(stored(harness, "snap-a").await.status, "pending");
    assert_eq!(
        write_rows(harness, &round, &offers[1..], by_ordinal).await,
        BatchWriteOutcome::RoundEnded
    );
    let next = started_round(harness, "src-a", "snap-a").await;
    assert_eq!((next.run, next.cursor), (2, 0));
    assert_eq!(batch(harness, &next).await.len(), 2);
}

async fn a_later_round_replaces_the_rows_of_an_earlier_one(harness: &Harness) {
    harness.source("src-a", "Alpha").await;
    activated_with(harness, "src-a", "snap-a", &["One", "Two", "Three"]).await;
    compared(harness, "src-a", "snap-a", |_| MatchVerdict::Uncertain).await;
    let first = match_rows(harness, "snap-a").await;
    assert!(
        first
            .iter()
            .all(|(_, run, verdict)| *run == 1 && verdict == "uncertain")
    );

    harness
        .store
        .request_recompute("src-a")
        .await
        .expect("recompute");
    let round = started_round(harness, "src-a", "snap-a").await;
    let offers = batch(harness, &round).await;
    let one = offers.first().expect("the first offer");
    written(
        write_rows(harness, &round, std::slice::from_ref(one), |_| {
            MatchVerdict::Missing
        })
        .await,
    );

    // One row per offer: the rewritten one carries the new round and
    // verdict, the others are still the earlier round's.
    let rows = match_rows(harness, "snap-a").await;
    assert_eq!(rows.len(), 3);
    for (offer_id, run, verdict) in &rows {
        if *offer_id == one.id {
            assert_eq!((*run, verdict.as_str()), (2, "missing"));
        } else {
            assert_eq!((*run, verdict.as_str()), (1, "uncertain"));
        }
    }
    let state = stored(harness, "snap-a").await;
    assert_eq!(state.counts.missing, 1);
    assert_eq!(state.counts.uncertain, 0);
}

async fn a_batch_outside_its_round_is_refused_before_any_write(harness: &Harness) {
    harness.source("src-a", "Alpha").await;
    harness.source("src-b", "Beta").await;
    activated_with(harness, "src-a", "snap-a", &["One", "Two"]).await;
    activated_with(harness, "src-b", "snap-b", &["Other"]).await;
    let round = started_round(harness, "src-a", "snap-a").await;
    let offers = batch(harness, &round).await;
    let other_round = started_round(harness, "src-b", "snap-b").await;
    let other = batch(harness, &other_round).await;
    let row = |offer: &ComparisonOffer, run: i64| {
        comparison_row(offer, run, MatchVerdict::Missing, MediaFacet::Movie)
    };
    let first = offers.first().expect("an offer");
    let second = offers.get(1).expect("a second offer");
    let refused = [
        // No rows.
        (Vec::new(), 2),
        // A row of another round.
        (vec![row(first, 2)], 1),
        // A row of another snapshot.
        (vec![row(other.first().expect("an offer"), 1)], 1),
        // The same offer twice.
        (vec![row(first, 1), row(first, 1)], 1),
        // A cursor that does not move.
        (vec![row(first, 1)], 0),
    ];
    for (rows, last_ordinal) in refused {
        assert!(
            harness
                .store
                .write_comparison_batch(ComparisonBatchWrite {
                    round: round.clone(),
                    last_ordinal,
                    rows,
                })
                .await
                .is_err()
        );
    }
    let state = stored(harness, "snap-a").await;
    assert_eq!((state.run, state.cursor), (1, 0));
    assert!(match_rows(harness, "snap-a").await.is_empty());
    // The same round still writes once the batch is its own.
    let round = written(
        harness
            .store
            .write_comparison_batch(ComparisonBatchWrite {
                round,
                last_ordinal: 2,
                rows: vec![row(first, 1), row(second, 1)],
            })
            .await
            .expect("the batch writes"),
    );
    assert_eq!(round.cursor, 2);
}

async fn recompute_needs_an_active_snapshot_of_a_live_source(harness: &Harness) {
    harness.source("src-a", "Alpha").await;
    let store = &harness.store;
    assert_eq!(
        store.request_recompute("src-a").await.expect("recompute"),
        RecomputeOutcome::NoActiveSnapshot
    );
    assert_eq!(
        store.request_recompute("missing").await.expect("recompute"),
        RecomputeOutcome::NotFound
    );
    activated_with(harness, "src-a", "snap-a", &["One"]).await;
    compared(harness, "src-a", "snap-a", |_| MatchVerdict::Owned).await;
    assert_eq!(
        store.request_recompute("src-a").await.expect("recompute"),
        RecomputeOutcome::Requested
    );
    assert_eq!(stored(harness, "snap-a").await.status, "pending");
    store
        .archive_source("src-a", None, now())
        .await
        .expect("archive");
    let outcome = store.request_recompute("src-a").await.expect("recompute");
    assert_eq!(outcome, RecomputeOutcome::Archived);
    assert_eq!(outcome.refusal(), Some(refusal::ARCHIVED));
}

async fn completion(harness: &Harness, round: &ComparisonRound) -> RoundCompletion {
    harness
        .store
        .complete_comparison_round(round, &CATALOG_COMPARE_V2, now())
        .await
        .expect("complete")
}

async fn a_round_completes_only_once_its_cursor_covers_every_offer(harness: &Harness) {
    harness.source("src-a", "Alpha").await;
    activated_with(harness, "src-a", "snap-a", &["One", "Two", "Three"]).await;
    let round = started_round(harness, "src-a", "snap-a").await;
    // Before any batch, and after a batch that stops short of the last
    // offer, the round goes on and nothing is written.
    assert_eq!(
        completion(harness, &round).await,
        RoundCompletion::OffersRemain
    );
    let offers = batch(harness, &round).await;
    let (head, tail) = offers.split_at(2);
    let round = written(write_rows(harness, &round, head, |_| MatchVerdict::Owned).await);
    let before = stored(harness, "snap-a").await;
    assert_eq!(
        completion(harness, &round).await,
        RoundCompletion::OffersRemain
    );
    let after = stored(harness, "snap-a").await;
    assert_eq!(after, before);
    assert_eq!((after.status.as_str(), after.cursor), ("running", 2));
    assert_eq!(after.policy_version, None);

    let round = written(write_rows(harness, &round, tail, |_| MatchVerdict::Missing).await);
    assert_eq!(
        completion(harness, &round).await,
        RoundCompletion::Completed(VerdictCounts {
            owned: 2,
            missing: 1,
            ..VerdictCounts::default()
        })
    );
    assert_eq!(stored(harness, "snap-a").await.status, "complete");
}

async fn a_full_batch_is_written_in_one_round_trip(harness: &Harness) {
    harness.source("src-a", "Alpha").await;
    let titles: Vec<String> = (1..=COMPARISON_BATCH)
        .map(|n| format!("Fake Film {n}"))
        .collect();
    let titles: Vec<&str> = titles.iter().map(String::as_str).collect();
    activated_with(harness, "src-a", "snap-a", &titles).await;
    let round = started_round(harness, "src-a", "snap-a").await;
    let offers = batch(harness, &round).await;
    assert_eq!(offers.len(), COMPARISON_BATCH);
    // The largest upsert: a thousand rows of seventeen binds each.
    let round = written(write_rows(harness, &round, &offers, by_ordinal).await);
    assert_eq!(round.cursor, 1_000);
    let expected = VerdictCounts {
        owned: 1,
        missing: 1,
        uncertain: 1,
        not_in_catalog: 1,
        version_differs: 996,
    };
    assert_eq!(stored(harness, "snap-a").await.counts, expected);
    assert_eq!(
        completion(harness, &round).await,
        RoundCompletion::Completed(expected)
    );
    assert_eq!(match_rows(harness, "snap-a").await.len(), COMPARISON_BATCH);
}

async fn the_completion_probes_the_offers_after_the_cursor_by_ordinal(harness: &Harness) {
    harness.source("src-a", "Alpha").await;
    let titles: Vec<String> = (1..=300).map(|n| format!("Fake Film {n}")).collect();
    let titles: Vec<&str> = titles.iter().map(String::as_str).collect();
    activated_with(harness, "src-a", "snap-a", &titles).await;
    let analyze = if harness.postgres_engine() {
        "ANALYZE ps_catalog_offers, ps_catalog_source_snapshots"
    } else {
        "ANALYZE"
    };
    harness.exec(analyze, Vec::new()).await;
    let ordinal = harness
        .unique_index("ps_catalog_offers", &["snapshot_id", "ordinal"])
        .await;
    // A round completes at the last ordinal, where nothing is left to find:
    // probed by any other index, the check would read the whole snapshot.
    for cursor in [300, 290] {
        let plan = harness
            .plan(
                &complete_round_sql(),
                vec![
                    harness.at(now()),
                    SqlArg::Text(POLICY_VERSION.to_owned()),
                    SqlArg::Text("snap-a".to_owned()),
                    SqlArg::Text("src-a".to_owned()),
                    SqlArg::I64(1),
                    SqlArg::I64(cursor),
                    SqlArg::Text("snap-a".to_owned()),
                    SqlArg::I64(cursor),
                ],
            )
            .await;
        let probed = if harness.postgres_engine() {
            plan.iter().enumerate().any(|(at, step)| {
                step.contains(&ordinal)
                    && plan
                        .iter()
                        .skip(at + 1)
                        .take_while(|detail| !detail.contains("->"))
                        .any(|detail| {
                            detail.contains("Index Cond:") && detail.contains("ordinal >")
                        })
            })
        } else {
            plan.iter()
                .any(|step| step.contains(&ordinal) && step.contains("ordinal>?"))
        };
        assert!(probed, "plan: {plan:?}, index: {ordinal}");
    }
}

async fn the_round_reads_are_served_by_their_indexes(harness: &Harness) {
    let pending = harness
        .plan(
            PENDING_SQL,
            vec![SqlArg::Text(POLICY_VERSION.to_owned()), SqlArg::I64(100)],
        )
        .await;
    assert!(
        pending
            .iter()
            .any(|step| step.contains("ps_idx_catalog_snapshots_one_active")),
        "plan: {pending:?}"
    );

    let ordinal = harness
        .unique_index("ps_catalog_offers", &["snapshot_id", "ordinal"])
        .await;
    let offers = harness
        .plan(
            BATCH_OFFERS_SQL,
            vec![
                SqlArg::Text("snap-a".to_owned()),
                SqlArg::I64(0),
                SqlArg::I64(1_000),
            ],
        )
        .await;
    assert!(
        offers.iter().any(|step| step.contains(&ordinal)),
        "plan: {offers:?}, index: {ordinal}"
    );

    let primary = harness
        .primary_key_index("ps_catalog_review_decisions")
        .await;
    let keys = [key('a'), key('b'), key('c')];
    let keys = keys
        .iter()
        .map(|value| scryer_application::catalog_sources::OfferKey::parse(value).expect("a key"))
        .collect::<Vec<_>>();
    let keys: BTreeSet<_> = keys.iter().collect();
    let (sql, args) = batch_decisions_statement("src-a", &keys);
    let decisions = harness.plan(&sql, args).await;
    assert!(
        decisions.iter().any(|step| step.contains(&primary)),
        "plan: {decisions:?}, index: {primary}"
    );
}
