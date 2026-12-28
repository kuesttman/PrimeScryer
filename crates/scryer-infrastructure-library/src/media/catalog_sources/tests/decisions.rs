use chrono::{DateTime, Utc};
use scryer_application::TitleRepository;
use scryer_application::catalog_sources::comparison_ports::{
    BatchWriteOutcome, CatalogComparisonRepository, CatalogDecisionRepository, ClearOutcome,
    DecisionFields, DecisionOutcome, DecisionPageCursor, DecisionRequest,
};
use scryer_application::catalog_sources::ports::CatalogSourceRepository;
use scryer_application::catalog_sources::{
    CatalogReviewDecision, MatchVerdict, OfferKey, ReviewDecision, refusal,
};
use scryer_domain::{MediaFacet, Title};

use super::super::decisions::{DECISION_OFFER_SQL, DECISION_UPSERT_SQL, decision_page_statement};
use super::{Harness, activated_with, key, later, now, started_round, write_rows};
use crate::media::titles::store::TitleStore;
use crate::queries::sql_runtime::SqlArg;

on_both_engines_with_catalog!(
    the_three_decisions_replace_each_other_and_set_pending,
    refusals_follow_the_model_order,
    invariant_seven_is_refused_after_the_source_and_offer_guards,
);

on_both_engines!(
    a_decision_ends_the_running_round,
    clearing_a_decision_sets_pending_once,
    decisions_page_newest_first,
    the_decision_statements_are_served_by_their_indexes,
);

/// A title of the local catalog, written through the title repository.
async fn add_title(harness: &Harness, id: &str, facet: MediaFacet) {
    let library_id = scryer_domain::default_library_id_for_facet(&facet);
    let roots = harness
        .rows(
            "SELECT id FROM library_roots WHERE library_id = {} LIMIT 1",
            &[SqlArg::Text(library_id.clone())],
        )
        .await;
    let root_folder_id = roots
        .first()
        .expect("a fresh install has a root for each default library")
        .text("id")
        .expect("the root id");
    let title = Title {
        id: id.into(),
        library_id,
        name: format!("Fixture {id}"),
        facet,
        monitored: true,
        tags: vec![],
        external_ids: vec![],
        root_folder_id,
        created_by: None,
        created_at: now(),
        year: Some(2001),
        overview: None,
        poster_url: None,
        poster_source_url: None,
        background_url: None,
        background_source_url: None,
        sort_title: None,
        catalog_sort_key: String::new(),
        slug: None,
        imdb_id: None,
        runtime_minutes: None,
        popularity: None,
        canonical_tags: vec![],
        content_status: None,
        language: None,
        first_aired: None,
        network: None,
        studio: None,
        country: None,
        aliases: vec![],
        tagged_aliases: vec![],
        metadata_language: Some("eng".into()),
        metadata_fetched_at: None,
        min_availability: None,
        digital_release_date: None,
        automatic_naming: None,
        movie_release_dates: None,
        folder_path: None,
    };
    TitleRepository::create(&TitleStore::new(harness.datastore.clone()), title)
        .await
        .expect("the fixture title is created");
}

/// An episode of `title_id` in the local catalog.
async fn add_episode(harness: &Harness, id: &str, title_id: &str) {
    harness
        .exec(
            "INSERT INTO episodes (id, title_id, episode_type, season_number, episode_number,
                                   created_at)
             VALUES ({}, {}, 'standard', '1', '1', '2026-01-01T00:00:00Z')",
            vec![
                SqlArg::Text(id.to_owned()),
                SqlArg::Text(title_id.to_owned()),
            ],
        )
        .await;
}

/// The offers of a snapshot: `(offer_key, duplicate_ordinal,
/// title_normalized)` by ordinal.
async fn offers(harness: &Harness, snapshot_id: &str) -> Vec<(OfferKey, i64, String)> {
    harness
        .rows(
            "SELECT offer_key, duplicate_ordinal, title_normalized FROM ps_catalog_offers
              WHERE snapshot_id = {} ORDER BY ordinal",
            &[SqlArg::Text(snapshot_id.to_owned())],
        )
        .await
        .iter()
        .map(|row| {
            (
                OfferKey::parse(&row.text("offer_key").expect("key")).expect("a stored key"),
                row.i64("duplicate_ordinal").expect("duplicate ordinal"),
                row.text("title_normalized").expect("title"),
            )
        })
        .collect()
}

fn offer_key(offers: &[(OfferKey, i64, String)], index: usize) -> OfferKey {
    offers.get(index).expect("the offer").0.clone()
}

async fn comparison_status(harness: &Harness, snapshot_id: &str) -> String {
    harness
        .rows(
            "SELECT comparison_status FROM ps_catalog_source_snapshots WHERE id = {}",
            &[SqlArg::Text(snapshot_id.to_owned())],
        )
        .await
        .first()
        .expect("the snapshot")
        .text("comparison_status")
        .expect("the status")
}

async fn mark_complete(harness: &Harness, snapshot_id: &str) {
    harness
        .exec(
            "UPDATE ps_catalog_source_snapshots SET comparison_status = 'complete'
              WHERE id = {}",
            vec![SqlArg::Text(snapshot_id.to_owned())],
        )
        .await;
}

async fn decision_count(harness: &Harness, source_id: &str) -> i64 {
    harness
        .count(
            "SELECT COUNT(*) AS n FROM ps_catalog_review_decisions WHERE source_id = {}",
            &[SqlArg::Text(source_id.to_owned())],
        )
        .await
}

fn request(
    source_id: &str,
    offer_key: &OfferKey,
    decision: ReviewDecision,
    title: Option<&str>,
    episode: Option<&str>,
) -> DecisionRequest {
    DecisionRequest {
        source_id: source_id.to_owned(),
        offer_key: offer_key.clone(),
        decision,
        target_title_id: title.map(str::to_owned),
        target_episode_id: episode.map(str::to_owned),
        decided_by_user_id: "user".to_owned(),
    }
}

async fn decide(harness: &Harness, request: DecisionRequest, at: DateTime<Utc>) -> DecisionOutcome {
    harness
        .store
        .decide_offer(request, at)
        .await
        .expect("the decision runs")
}

fn decided(outcome: DecisionOutcome) -> CatalogReviewDecision {
    match outcome {
        DecisionOutcome::Decided(decision) => *decision,
        other => panic!("expected a decision, got {other:?}"),
    }
}

/// Every decision of the source, newest first.
async fn stored_decisions(harness: &Harness, source_id: &str) -> Vec<CatalogReviewDecision> {
    harness
        .store
        .decision_page(source_id, None, Some(100), DecisionFields::ALL)
        .await
        .expect("the decisions read")
        .decisions
}

async fn the_three_decisions_replace_each_other_and_set_pending(harness: &Harness) {
    harness.source("src-a", "Alpha").await;
    activated_with(harness, "src-a", "snap-a", &["Twin", "Twin", "Other"]).await;
    add_title(harness, "title-1", MediaFacet::Movie).await;
    // The two `Twin` entries share a key, told apart by their duplicate
    // ordinal; the decision takes the title of the first. The key hashes
    // the normalized title, so real duplicates read the same title: the
    // fixture renames each one to tell which row the decision read.
    for (duplicate_ordinal, title) in [(1, "twin first"), (2, "twin second")] {
        harness
            .exec(
                "UPDATE ps_catalog_offers SET title_normalized = {}
                  WHERE snapshot_id = 'snap-a' AND duplicate_ordinal = {} AND ordinal <= 2",
                vec![
                    SqlArg::Text(title.to_owned()),
                    SqlArg::I64(duplicate_ordinal),
                ],
            )
            .await;
    }
    let offers = offers(harness, "snap-a").await;
    let twin = offer_key(&offers, 0);
    assert_eq!(offer_key(&offers, 1), twin);
    assert_eq!(offers.get(1).expect("the second twin").1, 2);
    let twin_title = "twin first".to_owned();

    mark_complete(harness, "snap-a").await;
    let accepted = decided(
        decide(
            harness,
            request(
                "src-a",
                &twin,
                ReviewDecision::Accept,
                Some("title-1"),
                None,
            ),
            now(),
        )
        .await,
    );
    assert_eq!(
        accepted,
        CatalogReviewDecision {
            source_id: "src-a".to_owned(),
            offer_key: twin.clone(),
            key_version: 1,
            decision: ReviewDecision::Accept,
            target_title_id: Some("title-1".to_owned()),
            target_episode_id: None,
            offer_title: twin_title.clone(),
            decided_by_user_id: "user".to_owned(),
            decided_at: now(),
        }
    );
    assert_eq!(stored_decisions(harness, "src-a").await, [accepted]);
    assert_eq!(comparison_status(harness, "snap-a").await, "pending");

    // Each later decision replaces the earlier one in place.
    for (decision, at) in [
        (ReviewDecision::Reject, later(10)),
        (ReviewDecision::Ignore, later(20)),
    ] {
        mark_complete(harness, "snap-a").await;
        let replaced =
            decided(decide(harness, request("src-a", &twin, decision, None, None), at).await);
        assert_eq!(replaced.decision, decision);
        assert_eq!(replaced.target_title_id, None);
        assert_eq!(replaced.decided_at, at);
        assert_eq!(replaced.offer_title, twin_title);
        assert_eq!(stored_decisions(harness, "src-a").await, [replaced]);
        assert_eq!(comparison_status(harness, "snap-a").await, "pending");
    }
    assert_eq!(decision_count(harness, "src-a").await, 1);
}

async fn refusals_follow_the_model_order(harness: &Harness) {
    harness.source("src-a", "Alpha").await;
    harness.source("src-b", "Beta").await;
    activated_with(harness, "src-a", "snap-a", &["Film"]).await;
    activated_with(harness, "src-b", "snap-b", &["Film"]).await;
    add_title(harness, "title-1", MediaFacet::Movie).await;
    add_title(harness, "title-2", MediaFacet::Series).await;
    add_episode(harness, "episode-2", "title-2").await;
    let film = offer_key(&offers(harness, "snap-a").await, 0);
    harness
        .store
        .archive_source("src-b", None, now())
        .await
        .expect("archive");
    mark_complete(harness, "snap-a").await;

    let bad_target = |source: &str, key: &OfferKey| {
        request(
            source,
            key,
            ReviewDecision::Accept,
            Some("title-gone"),
            None,
        )
    };
    // Archived before anything else, then no active offer before the target.
    let refused = [
        (bad_target("src-b", &film), DecisionOutcome::Archived),
        (
            bad_target("src-a", &OfferKey::parse(&key('9')).expect("a key")),
            DecisionOutcome::OfferNotActive,
        ),
        (bad_target("src-a", &film), DecisionOutcome::TargetInvalid),
        (
            request(
                "src-a",
                &film,
                ReviewDecision::Accept,
                Some("title-1"),
                Some("episode-2"),
            ),
            DecisionOutcome::TargetInvalid,
        ),
        (
            request(
                "src-a",
                &film,
                ReviewDecision::Accept,
                Some("title-2"),
                None,
            ),
            DecisionOutcome::TargetInvalid,
        ),
        (
            request(
                "src-a",
                &film,
                ReviewDecision::Accept,
                Some("title-2"),
                Some("episode-gone"),
            ),
            DecisionOutcome::TargetInvalid,
        ),
        (
            request("missing", &film, ReviewDecision::Ignore, None, None),
            DecisionOutcome::NotFound,
        ),
    ];
    for (request, expected) in refused {
        let outcome = decide(harness, request, now()).await;
        assert_eq!(outcome.refusal(), expected.refusal());
        assert_eq!(outcome, expected);
    }
    assert_eq!(
        DecisionOutcome::TargetInvalid.refusal(),
        Some(refusal::DECISION_TARGET_INVALID)
    );
    // Nothing was written, and the comparison was left alone.
    assert_eq!(decision_count(harness, "src-a").await, 0);
    assert_eq!(decision_count(harness, "src-b").await, 0);
    assert_eq!(comparison_status(harness, "snap-a").await, "complete");

    // An episode of the decided series is a valid target.
    let episode = decided(
        decide(
            harness,
            request(
                "src-a",
                &film,
                ReviewDecision::Accept,
                Some("title-2"),
                Some("episode-2"),
            ),
            now(),
        )
        .await,
    );
    assert_eq!(episode.target_episode_id.as_deref(), Some("episode-2"));
}

async fn invariant_seven_is_refused_after_the_source_and_offer_guards(harness: &Harness) {
    harness.source("src-a", "Alpha").await;
    harness.source("src-b", "Beta").await;
    activated_with(harness, "src-a", "snap-a", &["Film"]).await;
    activated_with(harness, "src-b", "snap-b", &["Film"]).await;
    add_title(harness, "title-1", MediaFacet::Movie).await;
    let film = offer_key(&offers(harness, "snap-a").await, 0);
    let inactive = OfferKey::parse(&key('9')).expect("a key");
    harness
        .store
        .archive_source("src-b", None, now())
        .await
        .expect("archive");
    let shapes = [
        (ReviewDecision::Accept, None, None),
        (ReviewDecision::Accept, None, Some("episode-1")),
        (ReviewDecision::Reject, Some("title-1"), None),
        (ReviewDecision::Ignore, None, Some("episode-1")),
    ];
    // Section 8: the source, then the offer, then the target. A target of
    // the wrong shape loses to each earlier refusal.
    for (source, offer, expected) in [
        ("missing", &film, DecisionOutcome::NotFound),
        ("src-b", &film, DecisionOutcome::Archived),
        ("src-a", &inactive, DecisionOutcome::OfferNotActive),
        ("src-a", &film, DecisionOutcome::TargetInvalid),
    ] {
        for (decision, title, episode) in shapes {
            assert_eq!(
                decide(
                    harness,
                    request(source, offer, decision, title, episode),
                    now()
                )
                .await,
                expected
            );
        }
    }
    assert_eq!(decision_count(harness, "src-a").await, 0);
    assert_eq!(decision_count(harness, "src-b").await, 0);
    assert_eq!(comparison_status(harness, "snap-a").await, "pending");
}

async fn a_decision_ends_the_running_round(harness: &Harness) {
    harness.source("src-a", "Alpha").await;
    activated_with(harness, "src-a", "snap-a", &["One", "Two"]).await;
    let round = started_round(harness, "src-a", "snap-a").await;
    let batch = harness
        .store
        .read_comparison_batch(&round)
        .await
        .expect("the batch reads");
    let (head, tail) = batch.offers.split_at(1);
    let round = match write_rows(harness, &round, head, |_| MatchVerdict::Uncertain).await {
        BatchWriteOutcome::Written(round) => round,
        BatchWriteOutcome::RoundEnded => panic!("the round ended"),
    };

    let second = &tail.first().expect("a second offer").offer_key;
    decided(
        decide(
            harness,
            request("src-a", second, ReviewDecision::Ignore, None, None),
            now(),
        )
        .await,
    );
    assert_eq!(comparison_status(harness, "snap-a").await, "pending");
    assert_eq!(
        write_rows(harness, &round, tail, |_| MatchVerdict::Uncertain).await,
        BatchWriteOutcome::RoundEnded
    );
    // The next round starts over and reads the decision with its batch.
    let next = started_round(harness, "src-a", "snap-a").await;
    assert_eq!((next.run, next.cursor), (2, 0));
    let batch = harness
        .store
        .read_comparison_batch(&next)
        .await
        .expect("the batch reads");
    assert_eq!(batch.offers.len(), 2);
    assert_eq!(batch.decisions.len(), 1);
    let read = batch.decision(second).expect("the decision on the key");
    assert_eq!(read.decision, ReviewDecision::Ignore);
    assert_eq!(read.target_title_id, None);
}

async fn clearing_a_decision_sets_pending_once(harness: &Harness) {
    harness.source("src-a", "Alpha").await;
    activated_with(harness, "src-a", "snap-a", &["Film", "Other"]).await;
    let offers = offers(harness, "snap-a").await;
    let film = offer_key(&offers, 0);
    let other = offer_key(&offers, 1);
    decided(
        decide(
            harness,
            request("src-a", &film, ReviewDecision::Reject, None, None),
            now(),
        )
        .await,
    );
    decided(
        decide(
            harness,
            request("src-a", &other, ReviewDecision::Ignore, None, None),
            now(),
        )
        .await,
    );

    mark_complete(harness, "snap-a").await;
    let store = &harness.store;
    assert_eq!(
        store.clear_decision("src-a", &film).await.expect("clear"),
        ClearOutcome::Cleared
    );
    assert_eq!(comparison_status(harness, "snap-a").await, "pending");
    assert_eq!(decision_count(harness, "src-a").await, 1);

    // Nothing to clear: nothing changes, not even the comparison.
    mark_complete(harness, "snap-a").await;
    assert_eq!(
        store.clear_decision("src-a", &film).await.expect("clear"),
        ClearOutcome::NoDecision
    );
    assert_eq!(comparison_status(harness, "snap-a").await, "complete");
    assert_eq!(
        store.clear_decision("missing", &film).await.expect("clear"),
        ClearOutcome::NotFound
    );

    // Archiving keeps the decisions and refuses to clear them.
    store
        .archive_source("src-a", None, now())
        .await
        .expect("archive");
    let outcome = store.clear_decision("src-a", &other).await.expect("clear");
    assert_eq!(outcome, ClearOutcome::Archived);
    assert_eq!(outcome.refusal(), Some(refusal::ARCHIVED));
    assert_eq!(decision_count(harness, "src-a").await, 1);
}

async fn decisions_page_newest_first(harness: &Harness) {
    harness.source("src-a", "Alpha").await;
    harness.source("src-b", "Beta").await;
    activated_with(harness, "src-a", "snap-a", &["One", "Two", "Three"]).await;
    activated_with(harness, "src-b", "snap-b", &["One"]).await;
    let offers = offers(harness, "snap-a").await;
    let keys: Vec<OfferKey> = (0..3).map(|index| offer_key(&offers, index)).collect();
    // Two decisions at the same instant: the key breaks the tie.
    for (key, at) in keys.iter().zip([now(), later(5), later(5)]) {
        decided(
            decide(
                harness,
                request("src-a", key, ReviewDecision::Ignore, None, None),
                at,
            )
            .await,
        );
    }
    let other = offer_key(&self::offers(harness, "snap-b").await, 0);
    decided(
        decide(
            harness,
            request("src-b", &other, ReviewDecision::Ignore, None, None),
            now(),
        )
        .await,
    );

    let mut tied = [keys.get(1).expect("key"), keys.get(2).expect("key")];
    tied.sort();
    let expected = vec![
        (later(5), (*tied.get(1).expect("key")).clone()),
        (later(5), (*tied.first().expect("key")).clone()),
        (now(), keys.first().expect("key").clone()),
    ];
    let mut seen = Vec::new();
    let mut cursors = Vec::new();
    let mut after = None;
    loop {
        let page = harness
            .store
            .decision_page("src-a", after, Some(2), DecisionFields::ALL)
            .await
            .expect("the page reads");
        assert!(page.decisions.len() <= 2);
        seen.extend(
            page.decisions
                .iter()
                .map(|decision| (decision.decided_at, decision.offer_key.clone())),
        );
        cursors.push(page.next.clone());
        match page.next {
            Some(next) => after = Some(next),
            None => break,
        }
    }
    assert_eq!(seen, expected);
    assert_eq!(cursors.len(), 2);

    // A page that shows only its cursor reads no decision and gives the
    // same cursors, page after page.
    let mut cursor_only = Vec::new();
    let mut after = None;
    loop {
        let page = harness
            .store
            .decision_page("src-a", after, Some(2), DecisionFields::CURSOR)
            .await
            .expect("the cursor page reads");
        assert!(page.decisions.is_empty());
        cursor_only.push(page.next.clone());
        match page.next {
            Some(next) => after = Some(next),
            None => break,
        }
    }
    assert_eq!(cursor_only, cursors);
    for fields in [DecisionFields::ALL, DecisionFields::CURSOR] {
        let page = harness
            .store
            .decision_page("missing", None, None, fields)
            .await
            .expect("the page reads");
        assert!(page.decisions.is_empty() && page.next.is_none());
    }
    let (sql, _) = decision_page_statement(
        "src-a",
        None,
        DecisionFields::CURSOR,
        harness.postgres_engine(),
        3,
    );
    assert!(
        sql.starts_with("SELECT offer_key, decided_at FROM"),
        "{sql}"
    );
}

async fn the_decision_statements_are_served_by_their_indexes(harness: &Harness) {
    let unique = harness
        .unique_index(
            "ps_catalog_offers",
            &["snapshot_id", "offer_key", "duplicate_ordinal"],
        )
        .await;
    let lookup = harness
        .plan(
            DECISION_OFFER_SQL,
            vec![SqlArg::Text("src-a".to_owned()), SqlArg::Text(key('a'))],
        )
        .await;
    assert!(
        lookup.iter().any(|step| step.contains(&unique)),
        "plan: {lookup:?}, index: {unique}"
    );

    let cursor = DecisionPageCursor {
        decided_at: now(),
        offer_key: OfferKey::parse(&key('a')).expect("a key"),
    };
    for after in [None, Some(&cursor)] {
        for fields in [DecisionFields::ALL, DecisionFields::CURSOR] {
            let (sql, args) =
                decision_page_statement("src-a", after, fields, harness.postgres_engine(), 51);
            let plan = harness.plan(&sql, args).await;
            assert!(
                plan.iter()
                    .any(|step| step.contains("ps_idx_catalog_decisions_recent")),
                "plan: {plan:?}"
            );
        }
    }

    // PostgreSQL names the index an upsert resolves conflicts on; SQLite's
    // query plan does not cover an INSERT, and its conflict target can only
    // be the primary key the statement names.
    if harness.postgres_engine() {
        let primary = harness
            .primary_key_index("ps_catalog_review_decisions")
            .await;
        let upsert = harness
            .plan(
                DECISION_UPSERT_SQL,
                vec![
                    SqlArg::Text("src-a".to_owned()),
                    SqlArg::Text(key('a')),
                    SqlArg::I64(1),
                    SqlArg::Text("ignore".to_owned()),
                    SqlArg::OptText(None),
                    SqlArg::OptText(None),
                    SqlArg::Text("title".to_owned()),
                    SqlArg::Text("user".to_owned()),
                    harness.at(now()),
                ],
            )
            .await;
        assert!(
            upsert
                .iter()
                .any(|step| step.contains("Conflict Arbiter Indexes") && step.contains(&primary)),
            "plan: {upsert:?}, index: {primary}"
        );
    }
}
