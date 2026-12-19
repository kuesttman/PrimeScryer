use scryer_application::catalog_sources::comparison_ports::{
    BatchWriteOutcome, CatalogComparisonReadRepository, CatalogComparisonRepository,
    ComparisonBatchWrite, ComparisonCursor, ComparisonOffer, ComparisonPage, ComparisonPageRequest,
    ComparisonPageWarning, ComparisonRound, RecomputeOutcome, RoundFailure, VerdictCounts,
};
use scryer_application::catalog_sources::{
    CATALOG_COMPARE_V1, CatalogMatch, ComparisonStatus, MatchVerdict, ReviewDecision, refusal,
};
use scryer_domain::MediaFacet;

use super::super::review_reads::{PageKind, comparison_page_statement};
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
);

fn request(source_id: &str, after: Option<ComparisonCursor>, limit: i64) -> ComparisonPageRequest {
    ComparisonPageRequest {
        source_id: source_id.to_owned(),
        after,
        limit: Some(limit),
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
        .complete_comparison_round(round, &CATALOG_COMPARE_V1, now())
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
    let decisions = harness
        .primary_key_index("ps_catalog_review_decisions")
        .await;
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
            let (sql, args) = comparison_page_statement(kind, &request("src-a", after, 100), 101);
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
            if matches!(kind, PageKind::Review) {
                // The anti-join probes the decisions by their primary key.
                // PostgreSQL may also take the other index that leads with
                // `source_id` while the tables are empty; either way the
                // decisions are read through an index, never scanned.
                let served = |step: &String| {
                    step.contains(&decisions)
                        || (harness.postgres_engine()
                            && step.contains("ps_idx_catalog_decisions_recent"))
                };
                assert!(
                    plan.iter().any(served),
                    "plan: {plan:?}, index: {decisions}"
                );
                assert!(
                    !plan
                        .iter()
                        .any(|step| step.contains("Seq Scan on ps_catalog_review_decisions")),
                    "plan: {plan:?}"
                );
            }
        }
    }
}
