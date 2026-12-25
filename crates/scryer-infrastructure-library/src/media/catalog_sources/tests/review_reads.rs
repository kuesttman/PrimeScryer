use scryer_application::catalog_sources::comparison_ports::{
    BatchWriteOutcome, CatalogComparisonReadRepository, CatalogComparisonRepository,
    ComparisonBatchWrite, ComparisonCursor, ComparisonFields, ComparisonOffer, ComparisonPage,
    ComparisonPageRequest, ComparisonPageWarning, ComparisonRound, RecomputeOutcome, RoundFailure,
    SourceComparisonState, VerdictCounts,
};
use scryer_application::catalog_sources::{
    CATALOG_COMPARE_V3, CatalogMatch, ComparisonStatus, MatchCandidate, MatchVerdict,
    ReviewDecision, refusal,
};
use scryer_domain::MediaFacet;

use super::super::review_reads::{
    PageKind, comparison_page_statement, comparison_states_statement,
};
use super::{Harness, activated_with, compared, comparison_row, now, started_round, write_rows};
use crate::queries::sql_runtime::SqlArg;

on_both_engines!(
    the_queue_pages_undecided_rows_in_a_stable_order,
    a_cursor_of_another_round_or_snapshot_is_stale,
    rows_of_an_earlier_round_mark_the_page_partial,
    a_round_that_failed_midway_leaves_a_partial_page,
    an_empty_page_carries_the_state,
    the_verdict_list_holds_one_verdict,
    the_plan_waits_for_a_complete_comparison_and_writes_nothing,
    the_plan_follows_in_plan_and_leaves_out_disabled_facets,
    a_plan_row_without_a_facet_leaves_once_any_facet_is_disabled,
    the_page_reads_are_served_by_their_indexes,
    the_queue_probes_each_decision_by_its_key,
    a_page_without_candidates_neither_reads_nor_decodes_them,
    v1_review_rows_without_candidates_are_excluded_from_queue_during_transition,
    the_states_of_a_list_of_sources_match_one_page_read_per_source,
    the_states_read_is_served_by_the_active_snapshot_index,
);

fn request(source_id: &str, after: Option<ComparisonCursor>, limit: i64) -> ComparisonPageRequest {
    ComparisonPageRequest {
        source_id: source_id.to_owned(),
        after,
        limit: Some(limit),
        fields: ComparisonFields::ALL,
    }
}

async fn queue(
    harness: &Harness,
    source_id: &str,
    after: Option<ComparisonCursor>,
    limit: i64,
) -> ComparisonPage {
    harness
        .store
        .review_queue(request(source_id, after, limit))
        .await
        .expect("the queue reads")
}

async fn plan(harness: &Harness, source_id: &str, disabled: &[MediaFacet]) -> ComparisonPage {
    harness
        .store
        .acquisition_plan(request(source_id, None, 100), disabled)
        .await
        .expect("the plan reads")
}

fn ids(page: &ComparisonPage) -> Vec<String> {
    page.rows.iter().map(|row| row.offer_id.clone()).collect()
}

fn status(page: &ComparisonPage) -> ComparisonStatus {
    page.state.as_ref().expect("a state").comparison_status
}

fn counts(page: &ComparisonPage) -> Option<VerdictCounts> {
    page.state.as_ref().expect("a state").counts
}

/// The offer ids of the snapshot's rows matching the literal `predicate`,
/// in the order of the pages.
async fn listed(harness: &Harness, snapshot_id: &str, predicate: &str) -> Vec<String> {
    harness
        .rows(
            &format!(
                "SELECT offer_id FROM ps_catalog_matches
                  WHERE snapshot_id = {{}} AND {predicate} ORDER BY sort_key, offer_id"
            ),
            &[SqlArg::Text(snapshot_id.to_owned())],
        )
        .await
        .iter()
        .map(|row| row.text("offer_id").expect("offer id"))
        .collect()
}

/// Every page of the review queue at `limit` rows a page, the offer ids in
/// order and the number of pages.
async fn walk_queue(harness: &Harness, source_id: &str, limit: i64) -> (Vec<String>, usize) {
    let mut seen = Vec::new();
    let mut pages = 0;
    let mut after = None;
    loop {
        let page = queue(harness, source_id, after, limit).await;
        pages += 1;
        assert!(page.rows.len() <= usize::try_from(limit).expect("small"));
        seen.extend(ids(&page));
        match page.next {
            Some(next) => after = Some(next),
            None => return (seen, pages),
        }
        assert!(pages < 100, "the walk ends");
    }
}

async fn offers_of(harness: &Harness, round: &ComparisonRound) -> Vec<ComparisonOffer> {
    harness
        .store
        .read_comparison_batch(round)
        .await
        .expect("the batch reads")
        .offers
}

/// Writes `rows` as the batch of `round` ending at `last_ordinal`.
async fn write(
    harness: &Harness,
    round: &ComparisonRound,
    last_ordinal: i64,
    rows: Vec<CatalogMatch>,
) -> ComparisonRound {
    match harness
        .store
        .write_comparison_batch(ComparisonBatchWrite {
            round: round.clone(),
            last_ordinal,
            rows,
        })
        .await
        .expect("the batch write runs")
    {
        BatchWriteOutcome::Written(round) => round,
        BatchWriteOutcome::RoundEnded => panic!("the round ended"),
    }
}

async fn complete(harness: &Harness, round: &ComparisonRound) {
    harness
        .store
        .complete_comparison_round(round, &CATALOG_COMPARE_V3, now())
        .await
        .expect("the round completes");
}

/// Everything the reads could change: the snapshots' comparison columns,
/// the comparison rows and the decisions.
async fn fingerprint(harness: &Harness) -> Vec<String> {
    let mut state: Vec<String> = harness
        .rows(
            "SELECT id, status, comparison_status, comparison_run, comparison_cursor,
                    owned_count, missing_count, uncertain_count
               FROM ps_catalog_source_snapshots ORDER BY id",
            &[],
        )
        .await
        .iter()
        .map(|row| {
            format!(
                "{}|{}|{}|{}|{}|{}|{}|{}",
                row.text("id").expect("id"),
                row.text("status").expect("status"),
                row.text("comparison_status").expect("comparison status"),
                row.i64("comparison_run").expect("run"),
                row.i64("comparison_cursor").expect("cursor"),
                row.i64("owned_count").expect("owned"),
                row.i64("missing_count").expect("missing"),
                row.i64("uncertain_count").expect("uncertain"),
            )
        })
        .collect();
    state.extend(
        harness
            .rows(
                "SELECT offer_id, comparison_run, verdict, decision, in_plan, in_review
                   FROM ps_catalog_matches ORDER BY offer_id",
                &[],
            )
            .await
            .iter()
            .map(|row| {
                format!(
                    "{}|{}|{}|{:?}|{}|{}",
                    row.text("offer_id").expect("offer id"),
                    row.i64("comparison_run").expect("run"),
                    row.text("verdict").expect("verdict"),
                    row.opt_text("decision").expect("decision"),
                    row.i32("in_plan").expect("in plan"),
                    row.i32("in_review").expect("in review"),
                )
            }),
    );
    let decisions = harness
        .count("SELECT COUNT(*) AS n FROM ps_catalog_review_decisions", &[])
        .await;
    state.push(format!("decisions|{decisions}"));
    state
}

async fn the_queue_pages_undecided_rows_in_a_stable_order(harness: &Harness) {
    harness.source("src-a", "Alpha").await;
    activated_with(
        harness,
        "src-a",
        "snap-a",
        &["Echo", "Alpha", "Delta", "Bravo", "Charlie", "Foxtrot"],
    )
    .await;
    let round = started_round(harness, "src-a", "snap-a").await;
    let offers = offers_of(harness, &round).await;
    // The first two rows share a sort key, so their order is the offer id.
    let rows = offers
        .iter()
        .map(|offer| {
            let mut row =
                comparison_row(offer, round.run, MatchVerdict::Uncertain, MediaFacet::Movie);
            if offer.ordinal <= 2 {
                row.sort_key = "same title".to_owned();
            }
            row
        })
        .collect();
    let round = write(harness, &round, 6, rows).await;
    complete(harness, &round).await;
    let decided = offers
        .iter()
        .find(|offer| offer.ordinal == 3)
        .expect("a third offer");
    harness
        .seed_decision("src-a", decided.offer_key.as_str())
        .await;

    let expected: Vec<String> = listed(harness, "snap-a", "in_review = 1")
        .await
        .into_iter()
        .filter(|id| *id != decided.id)
        .collect();
    assert_eq!(expected.len(), 5);

    let page = queue(harness, "src-a", None, 100).await;
    assert_eq!(ids(&page), expected);
    assert!(
        page.rows
            .iter()
            .all(|row| row.verdict == MatchVerdict::Uncertain)
    );
    assert!(page.rows.windows(2).all(
        |pair| (&pair[0].sort_key, &pair[0].offer_id) < (&pair[1].sort_key, &pair[1].offer_id)
    ));
    let first = page.rows.first().expect("a row");
    assert_eq!(first.reason_code, Some(refusal::COMPARE_AMBIGUOUS));
    assert_eq!(first.row_run, 1);
    assert!(!first.title_raw.is_empty());
    assert_eq!(first.year, Some(2001));
    assert!(page.next.is_none());
    assert!(!page.partial);
    assert!(page.warning.is_none());
    assert_eq!(status(&page), ComparisonStatus::Complete);
    assert_eq!(counts(&page).map(|counts| counts.uncertain), Some(6));

    // Pages of two walk the same rows, each cursor naming the round.
    let (walked, pages) = walk_queue(harness, "src-a", 2).await;
    assert_eq!(walked, expected);
    assert_eq!(pages, 3);
    // The second page ends between the two rows that share a sort key.
    let first = queue(harness, "src-a", None, 2).await.next;
    let next = queue(harness, "src-a", first, 2)
        .await
        .next
        .expect("a third page");
    assert_eq!(next.snapshot_id, "snap-a");
    assert_eq!(next.comparison_run, 1);
    assert_eq!(next.sort_key, "same title");

    // The verdict list is not a queue: the decided offer stays in it.
    let uncertain = harness
        .store
        .verdict_page(request("src-a", None, 100), MatchVerdict::Uncertain)
        .await
        .expect("the list reads");
    assert_eq!(uncertain.rows.len(), 6);
}

async fn a_cursor_of_another_round_or_snapshot_is_stale(harness: &Harness) {
    harness.source("src-a", "Alpha").await;
    activated_with(harness, "src-a", "snap-a", &["One", "Two", "Three"]).await;
    compared(harness, "src-a", "snap-a", |_| MatchVerdict::Uncertain).await;
    let first_run = queue(harness, "src-a", None, 1)
        .await
        .next
        .expect("a next page");

    // A new round of the same snapshot.
    assert_eq!(
        harness
            .store
            .request_recompute("src-a")
            .await
            .expect("recompute"),
        RecomputeOutcome::Requested
    );
    started_round(harness, "src-a", "snap-a").await;
    for error in [
        harness
            .store
            .review_queue(request("src-a", Some(first_run.clone()), 1))
            .await
            .expect_err("a stale cursor"),
        harness
            .store
            .verdict_page(
                request("src-a", Some(first_run.clone()), 1),
                MatchVerdict::Uncertain,
            )
            .await
            .expect_err("a stale cursor"),
    ] {
        assert_eq!(
            error.validation_reason(),
            Some(refusal::COMPARISON_CURSOR_STALE)
        );
    }
    let second_run = queue(harness, "src-a", None, 1)
        .await
        .next
        .expect("a next page");
    assert_eq!(second_run.comparison_run, 2);
    assert_eq!(
        queue(harness, "src-a", Some(second_run.clone()), 1)
            .await
            .rows
            .len(),
        1
    );

    // Another snapshot of the source becomes active.
    activated_with(harness, "src-a", "snap-b", &["One", "Two", "Three"]).await;
    let error = harness
        .store
        .review_queue(request("src-a", Some(second_run), 1))
        .await
        .expect_err("a stale cursor");
    assert_eq!(
        error.validation_reason(),
        Some(refusal::COMPARISON_CURSOR_STALE)
    );

    // A source with no active snapshot has no cursor that is current.
    harness.source("src-b", "Beta").await;
    let error = harness
        .store
        .review_queue(request("src-b", Some(first_run), 1))
        .await
        .expect_err("a stale cursor");
    assert_eq!(
        error.validation_reason(),
        Some(refusal::COMPARISON_CURSOR_STALE)
    );
}

async fn rows_of_an_earlier_round_mark_the_page_partial(harness: &Harness) {
    harness.source("src-a", "Alpha").await;
    activated_with(harness, "src-a", "snap-a", &["One", "Two"]).await;
    compared(harness, "src-a", "snap-a", |_| MatchVerdict::Uncertain).await;
    let page = queue(harness, "src-a", None, 100).await;
    assert!(!page.partial);
    assert_eq!(counts(&page).map(|counts| counts.uncertain), Some(2));

    // Pending keeps the run, so its rows are not of an earlier round.
    assert_eq!(
        harness
            .store
            .request_recompute("src-a")
            .await
            .expect("recompute"),
        RecomputeOutcome::Requested
    );
    let page = queue(harness, "src-a", None, 100).await;
    assert_eq!(status(&page), ComparisonStatus::Pending);
    assert_eq!(page.rows.len(), 2);
    assert!(!page.partial);
    assert_eq!(counts(&page), None);

    // Running, before and after the round replaced every row.
    let round = started_round(harness, "src-a", "snap-a").await;
    let page = queue(harness, "src-a", None, 100).await;
    assert_eq!(status(&page), ComparisonStatus::Running);
    assert!(page.partial);
    assert_eq!(counts(&page), None);
    let offers = offers_of(harness, &round).await;
    let round = match write_rows(harness, &round, &offers, |_| MatchVerdict::Uncertain).await {
        BatchWriteOutcome::Written(round) => round,
        BatchWriteOutcome::RoundEnded => panic!("the round ended"),
    };
    let page = queue(harness, "src-a", None, 100).await;
    assert!(page.rows.iter().all(|row| row.row_run == 2));
    assert!(!page.partial);
    assert_eq!(counts(&page), None);

    complete(harness, &round).await;
    let page = queue(harness, "src-a", None, 100).await;
    assert_eq!(status(&page), ComparisonStatus::Complete);
    assert_eq!(counts(&page).map(|counts| counts.uncertain), Some(2));
}

async fn a_round_that_failed_midway_leaves_a_partial_page(harness: &Harness) {
    harness.source("src-a", "Alpha").await;
    activated_with(harness, "src-a", "snap-a", &["One", "Two", "Three"]).await;
    compared(harness, "src-a", "snap-a", |_| MatchVerdict::Uncertain).await;
    assert_eq!(
        harness
            .store
            .request_recompute("src-a")
            .await
            .expect("recompute"),
        RecomputeOutcome::Requested
    );
    let round = started_round(harness, "src-a", "snap-a").await;
    let offers = offers_of(harness, &round).await;
    let (head, _) = offers.split_at(1);
    let round = match write_rows(harness, &round, head, |_| MatchVerdict::Uncertain).await {
        BatchWriteOutcome::Written(round) => round,
        BatchWriteOutcome::RoundEnded => panic!("the round ended"),
    };
    assert_eq!(
        harness
            .store
            .fail_comparison_round(&round, refusal::COMPARISON_LOCAL_READ_FAILED)
            .await
            .expect("the round fails"),
        RoundFailure::Failed
    );
    let page = queue(harness, "src-a", None, 100).await;
    assert_eq!(status(&page), ComparisonStatus::Failed);
    let mut runs: Vec<i64> = page.rows.iter().map(|row| row.row_run).collect();
    runs.sort_unstable();
    assert_eq!(runs, vec![1, 1, 2]);
    assert!(page.partial);
    assert_eq!(counts(&page), None);
    assert_eq!(
        page.state
            .as_ref()
            .expect("a state")
            .comparison_failure_reason,
        Some(refusal::COMPARISON_LOCAL_READ_FAILED)
    );
    // A recompute reopens it: pending again, the old reason no longer listed.
    assert_eq!(
        harness
            .store
            .request_recompute("src-a")
            .await
            .expect("recompute"),
        RecomputeOutcome::Requested
    );
    let page = queue(harness, "src-a", None, 100).await;
    assert_eq!(status(&page), ComparisonStatus::Pending);
    assert_eq!(
        page.state
            .as_ref()
            .expect("a state")
            .comparison_failure_reason,
        None
    );
}

async fn an_empty_page_carries_the_state(harness: &Harness) {
    harness.source("src-a", "Alpha").await;
    let page = queue(harness, "src-a", None, 100).await;
    assert!(page.state.is_none());
    assert!(page.rows.is_empty());
    assert!(page.next.is_none());
    assert!(!page.partial);

    activated_with(harness, "src-a", "snap-a", &["One", "Two"]).await;
    let page = queue(harness, "src-a", None, 100).await;
    let state = page.state.as_ref().expect("a state");
    assert_eq!(state.snapshot_id, "snap-a");
    assert_eq!(state.comparison_status, ComparisonStatus::Pending);
    assert_eq!(state.counts, None);
    assert_eq!(state.comparison_failure_reason, None);
    assert!(page.rows.is_empty());
    assert!(!page.partial);

    compared(harness, "src-a", "snap-a", |_| MatchVerdict::Owned).await;
    let page = queue(harness, "src-a", None, 100).await;
    assert!(page.rows.is_empty());
    assert!(page.next.is_none());
    let state = page.state.expect("a state");
    assert_eq!(state.comparison_status, ComparisonStatus::Complete);
    assert_eq!(state.comparison_run, 1);
    assert_eq!(state.comparison_completed_at, Some(now()));
    assert_eq!(state.counts.map(|counts| counts.owned), Some(2));
}

async fn the_verdict_list_holds_one_verdict(harness: &Harness) {
    harness.source("src-a", "Alpha").await;
    activated_with(
        harness,
        "src-a",
        "snap-a",
        &["One", "Two", "Three", "Four", "Five", "Six"],
    )
    .await;
    compared(harness, "src-a", "snap-a", |offer| match offer.ordinal {
        1 => MatchVerdict::Owned,
        2 => MatchVerdict::Missing,
        3 => MatchVerdict::Uncertain,
        4 => MatchVerdict::NotInCatalog,
        _ => MatchVerdict::VersionDiffers,
    })
    .await;
    for (verdict, rows) in [
        (MatchVerdict::Owned, 1),
        (MatchVerdict::Missing, 1),
        (MatchVerdict::Uncertain, 1),
        (MatchVerdict::NotInCatalog, 1),
        (MatchVerdict::VersionDiffers, 2),
    ] {
        let expected = listed(
            harness,
            "snap-a",
            &format!("verdict = '{}'", verdict.as_str()),
        )
        .await;
        assert_eq!(expected.len(), rows);
        let mut seen = Vec::new();
        let mut after = None;
        loop {
            let page = harness
                .store
                .verdict_page(request("src-a", after, 1), verdict)
                .await
                .expect("the list reads");
            assert!(page.rows.iter().all(|row| row.verdict == verdict));
            assert!(page.warning.is_none());
            seen.extend(ids(&page));
            match page.next {
                Some(next) => after = Some(next),
                None => break,
            }
        }
        assert_eq!(seen, expected);
    }
    let owned = harness
        .store
        .verdict_page(request("src-a", None, 100), MatchVerdict::Owned)
        .await
        .expect("the list reads");
    let row = owned.rows.first().expect("an owned row");
    assert_eq!(row.target_title_id.as_deref(), Some("title-1"));
    assert_eq!(row.target_facet, Some(MediaFacet::Movie));
    assert_eq!(row.confidence, 95);
}

async fn the_plan_waits_for_a_complete_comparison_and_writes_nothing(harness: &Harness) {
    harness.source("src-a", "Alpha").await;
    let page = plan(harness, "src-a", &[]).await;
    assert!(page.state.is_none());
    assert_eq!(
        page.warning,
        Some(ComparisonPageWarning::ComparisonIncomplete)
    );

    activated_with(harness, "src-a", "snap-a", &["One", "Two", "Three"]).await;
    let before = fingerprint(harness).await;
    let page = plan(harness, "src-a", &[]).await;
    assert_eq!(status(&page), ComparisonStatus::Pending);
    assert!(page.rows.is_empty());
    assert_eq!(
        page.warning,
        Some(ComparisonPageWarning::ComparisonIncomplete)
    );
    assert_eq!(fingerprint(harness).await, before);

    // Running with every row already in the plan: still nothing listed.
    let round = started_round(harness, "src-a", "snap-a").await;
    let offers = offers_of(harness, &round).await;
    let round = match write_rows(harness, &round, &offers, |_| MatchVerdict::Missing).await {
        BatchWriteOutcome::Written(round) => round,
        BatchWriteOutcome::RoundEnded => panic!("the round ended"),
    };
    let before = fingerprint(harness).await;
    let page = plan(harness, "src-a", &[]).await;
    assert_eq!(status(&page), ComparisonStatus::Running);
    assert!(page.rows.is_empty());
    assert!(page.next.is_none());
    assert_eq!(
        page.warning,
        Some(ComparisonPageWarning::ComparisonIncomplete)
    );
    assert_eq!(fingerprint(harness).await, before);

    complete(harness, &round).await;
    let before = fingerprint(harness).await;
    let page = plan(harness, "src-a", &[]).await;
    assert_eq!(page.rows.len(), 3);
    assert!(page.warning.is_none());
    assert_eq!(counts(&page).map(|counts| counts.missing), Some(3));
    queue(harness, "src-a", None, 100).await;
    harness
        .store
        .verdict_page(request("src-a", None, 100), MatchVerdict::Missing)
        .await
        .expect("the list reads");
    assert_eq!(fingerprint(harness).await, before);
}

async fn the_plan_follows_in_plan_and_leaves_out_disabled_facets(harness: &Harness) {
    harness.source("src-a", "Alpha").await;
    activated_with(
        harness,
        "src-a",
        "snap-a",
        &["One", "Two", "Three", "Four", "Five"],
    )
    .await;
    let round = started_round(harness, "src-a", "snap-a").await;
    let offers = offers_of(harness, &round).await;
    let rows = offers
        .iter()
        .map(|offer| {
            let (verdict, facet) = match offer.ordinal {
                1 => (MatchVerdict::Missing, MediaFacet::Movie),
                2 => (MatchVerdict::Missing, MediaFacet::Anime),
                3 => (MatchVerdict::VersionDiffers, MediaFacet::Series),
                4 => (MatchVerdict::NotInCatalog, MediaFacet::Movie),
                _ => (MatchVerdict::Missing, MediaFacet::Movie),
            };
            let mut row = comparison_row(offer, round.run, verdict, facet);
            // Rows the comparison left out of the plan, as it does for a
            // rejected or an ignored offer: the store follows `in_plan` and
            // reads no decision (section 9).
            match offer.ordinal {
                4 => row.decision = Some(ReviewDecision::Reject),
                5 => {
                    row.decision = Some(ReviewDecision::Ignore);
                    row.in_plan = false;
                }
                _ => {}
            }
            row
        })
        .collect();
    let round = write(harness, &round, 5, rows).await;
    complete(harness, &round).await;
    let id = |ordinal: i64| {
        offers
            .iter()
            .find(|offer| offer.ordinal == ordinal)
            .expect("an offer")
            .id
            .clone()
    };
    let sorted = |mut values: Vec<String>| {
        values.sort();
        values
    };

    let all = plan(harness, "src-a", &[]).await;
    assert_eq!(ids(&all), listed(harness, "snap-a", "in_plan = 1").await);
    assert_eq!(sorted(ids(&all)), sorted(vec![id(1), id(2), id(3)]));
    let no_anime = plan(harness, "src-a", &[MediaFacet::Anime]).await;
    assert_eq!(sorted(ids(&no_anime)), sorted(vec![id(1), id(3)]));
    assert!(
        no_anime
            .rows
            .iter()
            .all(|row| row.target_facet != Some(MediaFacet::Anime))
    );
    let movies_only = plan(harness, "src-a", &[MediaFacet::Series, MediaFacet::Anime]).await;
    assert_eq!(ids(&movies_only), vec![id(1)]);
    let nothing = plan(
        harness,
        "src-a",
        &[MediaFacet::Movie, MediaFacet::Series, MediaFacet::Anime],
    )
    .await;
    assert!(nothing.rows.is_empty());
    assert!(nothing.warning.is_none());
    assert_eq!(status(&nothing), ComparisonStatus::Complete);
}

async fn a_plan_row_without_a_facet_leaves_once_any_facet_is_disabled(harness: &Harness) {
    harness.source("src-a", "Alpha").await;
    activated_with(harness, "src-a", "snap-a", &["One", "Two"]).await;
    let round = started_round(harness, "src-a", "snap-a").await;
    let offers = offers_of(harness, &round).await;
    let rows = offers
        .iter()
        .map(|offer| {
            let mut row =
                comparison_row(offer, round.run, MatchVerdict::Missing, MediaFacet::Movie);
            if offer.ordinal == 2 {
                row.target_facet = None;
            }
            row
        })
        .collect();
    let round = write(harness, &round, 2, rows).await;
    complete(harness, &round).await;
    let with_facet = offers
        .iter()
        .find(|offer| offer.ordinal == 1)
        .expect("an offer")
        .id
        .clone();

    let all = plan(harness, "src-a", &[]).await;
    assert_eq!(all.rows.len(), 2);
    assert!(all.rows.iter().any(|row| row.target_facet.is_none()));
    for disabled in [
        &[MediaFacet::Anime][..],
        &[MediaFacet::Series, MediaFacet::Anime][..],
    ] {
        let page = plan(harness, "src-a", disabled).await;
        assert_eq!(ids(&page), vec![with_facet.clone()]);
    }
    let none = plan(
        harness,
        "src-a",
        &[MediaFacet::Movie, MediaFacet::Series, MediaFacet::Anime],
    )
    .await;
    assert!(none.rows.is_empty());
}

async fn the_page_reads_are_served_by_their_indexes(harness: &Harness) {
    let cursor = ComparisonCursor {
        snapshot_id: "snap-a".to_owned(),
        comparison_run: 1,
        sort_key: "title".to_owned(),
        offer_id: "offer-1".to_owned(),
    };
    let disabled = [MediaFacet::Anime];
    let kinds = [
        (PageKind::Review, "ps_idx_catalog_matches_review"),
        (
            PageKind::Verdict(MatchVerdict::Missing),
            "ps_idx_catalog_matches_verdict",
        ),
        (PageKind::Plan(&disabled), "ps_idx_catalog_matches_plan"),
        (PageKind::Plan(&[]), "ps_idx_catalog_matches_plan"),
    ];
    for (kind, index) in kinds {
        for after in [None, Some(cursor.clone())] {
            let (sql, args) = comparison_page_statement(
                kind,
                &request("src-a", after, 100),
                harness.postgres_engine(),
                101,
            );
            let plan = harness.plan(&sql, args).await;
            assert!(
                plan.iter().any(|step| step.contains(index)),
                "plan: {plan:?}, index: {index}"
            );
            assert!(
                plan.iter()
                    .any(|step| step.contains("ps_idx_catalog_snapshots_one_active")
                        || step.contains("ps_catalog_source_snapshots_pkey")
                        || step.contains("sqlite_autoindex_ps_catalog_source_snapshots")),
                "plan: {plan:?}"
            );
            assert!(
                !plan
                    .iter()
                    .any(|step| step.contains("Seq Scan on ps_catalog_matches")
                        || step.trim_end() == "SCAN m"),
                "plan: {plan:?}"
            );
        }
    }
}

async fn the_states_of_a_list_of_sources_match_one_page_read_per_source(harness: &Harness) {
    // A complete comparison.
    harness.source("src-a", "Alpha").await;
    activated_with(harness, "src-a", "snap-a", &["One", "Two", "Three"]).await;
    compared(harness, "src-a", "snap-a", |offer| match offer.ordinal {
        1 => MatchVerdict::Owned,
        2 => MatchVerdict::Missing,
        _ => MatchVerdict::Uncertain,
    })
    .await;
    // Activated and not compared yet.
    harness.source("src-b", "Beta").await;
    activated_with(harness, "src-b", "snap-b", &["One"]).await;
    // No snapshot at all.
    harness.source("src-c", "Gamma").await;
    // A comparison that failed.
    harness.source("src-d", "Delta").await;
    activated_with(harness, "src-d", "snap-d", &["One", "Two"]).await;
    let round = started_round(harness, "src-d", "snap-d").await;
    assert_eq!(
        harness
            .store
            .fail_comparison_round(&round, refusal::COMPARISON_LOCAL_READ_FAILED)
            .await
            .expect("the round fails"),
        RoundFailure::Failed
    );
    // A compared snapshot that a newer one replaced.
    harness.source("src-e", "Epsilon").await;
    activated_with(harness, "src-e", "snap-e-old", &["One"]).await;
    compared(harness, "src-e", "snap-e-old", |_| MatchVerdict::Uncertain).await;
    activated_with(harness, "src-e", "snap-e-new", &["One", "Two"]).await;
    compared(harness, "src-e", "snap-e-new", |_| {
        MatchVerdict::NotInCatalog
    })
    .await;

    // Out of order, with a source that has no snapshot and one that does
    // not exist.
    let listed = ["src-e", "src-c", "src-a", "src-nowhere", "src-d", "src-b"].map(str::to_owned);
    let by_source = |states: &mut Vec<SourceComparisonState>| {
        states.sort_by(|left, right| left.source_id.cmp(&right.source_id));
    };
    let mut batched = harness
        .store
        .comparison_states(&listed)
        .await
        .expect("the states read");
    by_source(&mut batched);

    // The state every page of a source carries, read one source at a time.
    let mut one_by_one = Vec::new();
    for source_id in &listed {
        let page = harness
            .store
            .verdict_page(request(source_id, None, 1), MatchVerdict::Uncertain)
            .await
            .expect("the page reads");
        if let Some(state) = page.state {
            one_by_one.push(SourceComparisonState {
                source_id: source_id.clone(),
                state,
            });
        }
    }
    by_source(&mut one_by_one);
    assert_eq!(batched, one_by_one);

    assert_eq!(
        batched
            .iter()
            .map(|entry| {
                (
                    entry.source_id.as_str(),
                    entry.state.snapshot_id.as_str(),
                    entry.state.comparison_status,
                )
            })
            .collect::<Vec<_>>(),
        vec![
            ("src-a", "snap-a", ComparisonStatus::Complete),
            ("src-b", "snap-b", ComparisonStatus::Pending),
            ("src-d", "snap-d", ComparisonStatus::Failed),
            ("src-e", "snap-e-new", ComparisonStatus::Complete),
        ]
    );
    assert_eq!(
        batched[0].state.counts,
        Some(VerdictCounts {
            owned: 1,
            missing: 1,
            version_differs: 0,
            not_in_catalog: 0,
            uncertain: 1,
        })
    );
    assert_eq!(batched[1].state.counts, None);
    assert_eq!(batched[2].state.counts, None);
    assert_eq!(
        batched[2].state.comparison_failure_reason,
        Some(refusal::COMPARISON_LOCAL_READ_FAILED)
    );
    assert_eq!(
        batched[3].state.counts.map(|counts| counts.total()),
        Some(2)
    );
    assert_eq!(
        batched[3].state.counts.map(|counts| counts.uncertain),
        Some(0)
    );

    // Only the listed sources come back, and no list reads nothing.
    let only = harness
        .store
        .comparison_states(&["src-b".to_owned()])
        .await
        .expect("the states read");
    assert_eq!(
        only.iter()
            .map(|entry| entry.source_id.as_str())
            .collect::<Vec<_>>(),
        vec!["src-b"]
    );
    assert!(
        harness
            .store
            .comparison_states(&[])
            .await
            .expect("the states read")
            .is_empty()
    );
}

async fn the_states_read_is_served_by_the_active_snapshot_index(harness: &Harness) {
    for listed in [
        vec!["src-a".to_owned()],
        ["src-a", "src-b", "src-c"].map(str::to_owned).to_vec(),
    ] {
        let (sql, args) = comparison_states_statement(&listed);
        let plan = harness.plan(&sql, args).await;
        assert!(
            plan.iter()
                .any(|step| step.contains("ps_idx_catalog_snapshots_one_active")),
            "plan: {plan:?}"
        );
        // The snapshots alone: no comparison row and no offer is read.
        assert!(
            !plan.iter().any(|step| step.contains("ps_catalog_matches")
                || step.contains("ps_catalog_offers")
                || step.contains("Seq Scan")
                || step.trim_end() == "SCAN s"),
            "plan: {plan:?}"
        );
    }
}

/// True when the plan reads the decisions through `primary` with a lookup
/// on both `source_id` and `offer_key`: on SQLite the search step names
/// both columns, on PostgreSQL the `Index Cond` under the decisions scan.
fn probes_decisions_by_key(plan: &[String], primary: &str, postgres: bool) -> bool {
    if !postgres {
        return plan.iter().any(|step| {
            step.contains(primary) && step.contains("source_id=?") && step.contains("offer_key=")
        });
    }
    plan.iter().enumerate().any(|(at, step)| {
        step.contains("on ps_catalog_review_decisions d")
            && step.contains(primary)
            && plan
                .iter()
                .skip(at + 1)
                .take_while(|detail| !detail.contains("->"))
                .any(|detail| {
                    detail.contains("Index Cond:")
                        && detail.contains("source_id")
                        && detail.contains("offer_key =")
                })
    })
}

/// True when the plan reads the queue's rows through
/// `ps_idx_catalog_matches_review` in its order, with no sort under the
/// page's limit: on PostgreSQL no Sort node below the inner Limit (the outer
/// Sort orders at most one page), on SQLite at most the outer temporary
/// B-tree.
fn reads_the_queue_in_index_order(plan: &[String], postgres: bool) -> bool {
    if !postgres {
        let ordered = plan
            .iter()
            .filter(|step| step.contains("USE TEMP B-TREE FOR ORDER BY"))
            .count();
        return ordered <= 1
            && plan.iter().any(|step| {
                step.contains("SEARCH m") && step.contains("ps_idx_catalog_matches_review")
            });
    }
    let reads_review = plan
        .iter()
        .any(|step| step.contains("using ps_idx_catalog_matches_review on ps_catalog_matches m"));
    let sorted_under_limit = plan
        .iter()
        .skip_while(|step| !step.contains("Limit  ("))
        .any(|step| step.contains("Sort  ("));
    reads_review && !sorted_under_limit
}

async fn the_queue_probes_each_decision_by_its_key(harness: &Harness) {
    harness.source("src-a", "Alpha").await;
    // The queue must stay far longer than a page after the first cursor, or
    // PostgreSQL rightly sorts the few rows left instead of walking the index.
    let titles: Vec<String> = (1..=900).map(|n| format!("Fake Film {n}")).collect();
    let titles: Vec<&str> = titles.iter().map(String::as_str).collect();
    activated_with(harness, "src-a", "snap-a", &titles).await;
    compared(harness, "src-a", "snap-a", |_| MatchVerdict::Uncertain).await;
    // Decisions on every other offer, and many more on keys of no offer, so
    // the source holds far more decisions than a page has rows.
    harness
        .exec(
            "INSERT INTO ps_catalog_review_decisions (source_id, offer_key, key_version,
                 decision, offer_title, decided_by_user_id, decided_at)
             SELECT source_id, offer_key, key_version, 'ignore', 'fixture title', 'user', {}
               FROM ps_catalog_offers WHERE snapshot_id = 'snap-a' AND ordinal % 2 = 0",
            vec![harness.at(now())],
        )
        .await;
    let synthetic = if harness.postgres_engine() {
        "INSERT INTO ps_catalog_review_decisions (source_id, offer_key, key_version, decision,
             offer_title, decided_by_user_id, decided_at)
         SELECT 'src-a', lpad(to_hex(n), 64, '0'), 1, 'ignore', 'fixture title', 'user', {}
           FROM generate_series(1, 3000) AS n"
    } else {
        "WITH RECURSIVE numbers (n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM numbers WHERE n < 3000)
         INSERT INTO ps_catalog_review_decisions (source_id, offer_key, key_version, decision,
             offer_title, decided_by_user_id, decided_at)
         SELECT 'src-a', printf('%064x', n), 1, 'ignore', 'fixture title', 'user', {}
           FROM numbers"
    };
    harness.exec(synthetic, vec![harness.at(now())]).await;
    let analyze = if harness.postgres_engine() {
        "ANALYZE ps_catalog_review_decisions, ps_catalog_matches, ps_catalog_offers,
                 ps_catalog_source_snapshots"
    } else {
        "ANALYZE"
    };
    harness.exec(analyze, Vec::new()).await;

    // The queue is the undecided half, a page at a time.
    let first = queue(harness, "src-a", None, 100).await;
    assert_eq!(first.rows.len(), 100);
    let next = first.next.clone().expect("a next page");
    let (walked, _) = walk_queue(harness, "src-a", 100).await;
    assert_eq!(walked.len(), 450);

    let primary = harness
        .primary_key_index("ps_catalog_review_decisions")
        .await;
    for after in [None, Some(next)] {
        let (sql, args) = comparison_page_statement(
            PageKind::Review,
            &request("src-a", after, 100),
            harness.postgres_engine(),
            101,
        );
        let plan = harness.plan(&sql, args).await;
        assert!(
            probes_decisions_by_key(&plan, &primary, harness.postgres_engine()),
            "plan: {plan:?}, index: {primary}"
        );
        assert!(
            reads_the_queue_in_index_order(&plan, harness.postgres_engine()),
            "plan: {plan:?}"
        );
    }
}

async fn a_page_without_candidates_neither_reads_nor_decodes_them(harness: &Harness) {
    harness.source("src-a", "Alpha").await;
    activated_with(harness, "src-a", "snap-a", &["Alpha", "Bravo"]).await;
    let round = started_round(harness, "src-a", "snap-a").await;
    let offers = offers_of(harness, &round).await;
    let rows = offers
        .iter()
        .map(|offer| {
            let mut row =
                comparison_row(offer, round.run, MatchVerdict::Uncertain, MediaFacet::Movie);
            row.candidates = vec![MatchCandidate {
                title_id: format!("title-{}", offer.ordinal),
                score: 60,
                reason: refusal::EVIDENCE_TITLE_YEAR.to_owned(),
            }];
            row
        })
        .collect();
    let round = write(harness, &round, 2, rows).await;
    complete(harness, &round).await;
    let without = ComparisonPageRequest {
        fields: ComparisonFields { candidates: false },
        ..request("src-a", None, 100)
    };

    // The statement leaves the column out of the projection.
    let (with_sql, _) = comparison_page_statement(
        PageKind::Review,
        &request("src-a", None, 100),
        harness.postgres_engine(),
        101,
    );
    assert!(with_sql.contains("AS candidates_json"));
    let (without_sql, _) =
        comparison_page_statement(PageKind::Review, &without, harness.postgres_engine(), 101);
    assert!(!without_sql.contains("AS candidates_json"));
    let (without_verdict_sql, _) = comparison_page_statement(
        PageKind::Verdict(MatchVerdict::Uncertain),
        &without,
        harness.postgres_engine(),
        101,
    );
    assert!(!without_verdict_sql.contains("candidates_json"));

    // The same rows, with no candidates.
    let full = queue(harness, "src-a", None, 100).await;
    assert_eq!(full.rows.len(), 2);
    assert!(full.rows.iter().all(|row| row.candidates.len() == 1));
    let lean = harness
        .store
        .review_queue(without.clone())
        .await
        .expect("the queue reads");
    let mut expected = full.clone();
    for row in &mut expected.rows {
        row.candidates.clear();
    }
    assert_eq!(lean, expected);

    // Unreadable candidates fail only the read that decodes them.
    harness
        .exec(
            "UPDATE ps_catalog_matches SET candidates_json = 'not json' WHERE snapshot_id = {}",
            vec![SqlArg::Text("snap-a".to_owned())],
        )
        .await;
    assert!(
        harness
            .store
            .review_queue(request("src-a", None, 100))
            .await
            .is_err()
    );
    let lean = harness
        .store
        .verdict_page(without, MatchVerdict::Uncertain)
        .await
        .expect("the verdict page reads without candidates");
    assert_eq!(lean.rows.len(), 2);
}

async fn v1_review_rows_without_candidates_are_excluded_from_queue_during_transition(
    harness: &Harness,
) {
    harness.source("src-a", "Alpha").await;
    activated_with(
        harness,
        "src-a",
        "snap-a",
        &[
            "Alpha One",
            "Beta Two",
            "Gamma Three",
            "Delta Four",
            "Epsilon Five",
        ],
    )
    .await;
    compared(harness, "src-a", "snap-a", |_| MatchVerdict::Uncertain).await;
    let all_uncertain = listed(harness, "snap-a", "verdict = 'uncertain'").await;
    assert_eq!(all_uncertain.len(), 5);

    // Mark the snapshot as a completed v1 comparison where two rows carried
    // `in_review = 1` with empty `candidates_json` (as v1 produced).
    let legacy_empty = [&all_uncertain[1], &all_uncertain[3]];
    for offer_id in legacy_empty {
        harness
            .exec(
                "UPDATE ps_catalog_matches
                    SET candidates_json = '[]', policy_version = 'catalog-compare-v1', in_review = 1
                  WHERE snapshot_id = 'snap-a' AND offer_id = {}",
                vec![SqlArg::Text(offer_id.clone())],
            )
            .await;
    }
    harness
        .exec(
            "UPDATE ps_catalog_source_snapshots
                SET comparison_policy_version = 'catalog-compare-v1'
              WHERE id = 'snap-a'",
            Vec::new(),
        )
        .await;

    // Even before v2 recomputes, the review queue hides empty-candidate v1
    // rows while verdict counts still report all five uncertain rows.
    let (walked, pages) = walk_queue(harness, "src-a", 1).await;
    let expected = vec![
        all_uncertain[0].clone(),
        all_uncertain[2].clone(),
        all_uncertain[4].clone(),
    ];
    assert_eq!(walked, expected);
    assert_eq!(pages, 3);
    let first = queue(harness, "src-a", None, 10).await;
    assert_eq!(
        counts(&first).expect("completed v1 counts").uncertain,
        5,
        "uncertain verdict count stays distinct from the review queue"
    );

    // Mid-transition: start the v2 round and write only the first offer before
    // the remaining v1 rows are overwritten.
    let round = started_round(harness, "src-a", "snap-a").await;
    let first_offer = offers_of(harness, &round).await.remove(0);
    let first_row = comparison_row(
        &first_offer,
        round.run,
        MatchVerdict::Uncertain,
        MediaFacet::Movie,
    );
    let _ = write(harness, &round, first_offer.ordinal, vec![first_row]).await;

    let (mid_walked, _) = walk_queue(harness, "src-a", 1).await;
    assert_eq!(mid_walked, expected);
    let verdict_rows = harness
        .store
        .verdict_page(request("src-a", None, 100), MatchVerdict::Uncertain)
        .await
        .expect("verdict page reads");
    assert_eq!(verdict_rows.rows.len(), 5);

    // Plan stays indexed and ordered under the partial review index.
    let (sql, args) = comparison_page_statement(
        PageKind::Review,
        &request("src-a", None, 2),
        harness.postgres_engine(),
        3,
    );
    let plan = harness.plan(&sql, args).await;
    assert!(
        reads_the_queue_in_index_order(&plan, harness.postgres_engine()),
        "review queue must keep index-ordered pagination: {plan:?}"
    );
}
