use std::sync::Mutex;

use async_trait::async_trait;
use chrono::{DateTime, Utc};

use super::*;
use crate::catalog_sources::compare::ComparePolicy;
use crate::catalog_sources::comparison_ports::{
    BatchWriteOutcome, ComparisonBatch, ComparisonBatchWrite, ComparisonRound, PendingComparison,
    RoundCompletion, RoundFailure, RoundStart,
};

/// A store that records every call and answers with a store error: the
/// refusals under test must come before any call.
#[derive(Default)]
struct Untouched {
    calls: Mutex<Vec<&'static str>>,
}

impl Untouched {
    fn note<T>(&self, call: &'static str) -> AppResult<T> {
        self.calls.lock().expect("lock").push(call);
        Err(AppError::Repository("synthetic store".to_owned()))
    }

    fn calls(&self) -> Vec<&'static str> {
        self.calls.lock().expect("lock").clone()
    }
}

#[async_trait]
impl CatalogComparisonRepository for Untouched {
    async fn pending_comparisons(&self) -> AppResult<Vec<PendingComparison>> {
        self.note("pending_comparisons")
    }

    async fn start_comparison_round(&self, _: &str, _: &str) -> AppResult<RoundStart> {
        self.note("start_comparison_round")
    }

    async fn read_comparison_batch(&self, _: &ComparisonRound) -> AppResult<ComparisonBatch> {
        self.note("read_comparison_batch")
    }

    async fn write_comparison_batch(
        &self,
        _: ComparisonBatchWrite,
    ) -> AppResult<BatchWriteOutcome> {
        self.note("write_comparison_batch")
    }

    async fn complete_comparison_round(
        &self,
        _: &ComparisonRound,
        _: &ComparePolicy,
        _: DateTime<Utc>,
    ) -> AppResult<RoundCompletion> {
        self.note("complete_comparison_round")
    }

    async fn fail_comparison_round(
        &self,
        _: &ComparisonRound,
        _: &'static str,
    ) -> AppResult<RoundFailure> {
        self.note("fail_comparison_round")
    }

    async fn request_recompute(&self, _: &str) -> AppResult<RecomputeOutcome> {
        self.note("request_recompute")
    }

    async fn has_numbering_changes(&self) -> AppResult<bool> {
        self.note("has_numbering_changes")
    }

    async fn settle_numbering_changes(&self) -> AppResult<Vec<String>> {
        self.note("settle_numbering_changes")
    }
}

#[async_trait]
impl CatalogDecisionRepository for Untouched {
    async fn decide_offer(
        &self,
        _: DecisionRequest,
        _: DateTime<Utc>,
    ) -> AppResult<DecisionOutcome> {
        self.note("decide_offer")
    }

    async fn clear_decision(&self, _: &str, _: &OfferKey) -> AppResult<ClearOutcome> {
        self.note("clear_decision")
    }

    async fn decision_page(
        &self,
        _: &str,
        _: Option<DecisionPageCursor>,
        _: Option<i64>,
        _: DecisionFields,
    ) -> AppResult<DecisionPage> {
        self.note("decision_page")
    }
}

#[async_trait]
impl CatalogComparisonReadRepository for Untouched {
    async fn review_queue(&self, _: ComparisonPageRequest) -> AppResult<ComparisonPage> {
        self.note("review_queue")
    }

    async fn verdict_page(
        &self,
        _: ComparisonPageRequest,
        _: MatchVerdict,
    ) -> AppResult<ComparisonPage> {
        self.note("verdict_page")
    }

    async fn acquisition_plan(
        &self,
        _: ComparisonPageRequest,
        _: &[MediaFacet],
    ) -> AppResult<ComparisonPage> {
        self.note("acquisition_plan")
    }

    async fn comparison_states(&self, _: &[String]) -> AppResult<Vec<SourceComparisonState>> {
        self.note("comparison_states")
    }
}

#[derive(Default)]
struct Events(Mutex<Vec<CatalogSourceEvent>>);

#[async_trait]
impl CatalogSourceEvents for Events {
    async fn publish(&self, event: CatalogSourceEvent) {
        self.0.lock().expect("lock").push(event);
    }
}

struct Clock;

impl CatalogClock for Clock {
    fn now(&self) -> DateTime<Utc> {
        DateTime::from_timestamp(1_767_225_600, 0).expect("an instant")
    }
}

fn service() -> (CatalogComparisonService, Arc<Untouched>, Arc<Events>) {
    let store = Arc::new(Untouched::default());
    let events = Arc::new(Events::default());
    let service = CatalogComparisonService::new(ComparisonServicePorts {
        comparisons: store.clone(),
        decisions: store.clone(),
        reads: store.clone(),
        events: events.clone(),
        clock: Arc::new(Clock),
    });
    (service, store, events)
}

const SOURCE: &str = "3f2b8c1e-0000-4000-8000-000000000001";

fn key() -> String {
    "a".repeat(64)
}

fn decide_input(source_id: &str, offer_key: &str) -> DecideInput {
    DecideInput {
        source_id: source_id.to_owned(),
        offer_key: offer_key.to_owned(),
        decision: ReviewDecision::Ignore,
        target_title_id: None,
        target_episode_id: None,
    }
}

fn cursor() -> ComparisonCursor {
    ComparisonCursor {
        snapshot_id: "snap-1".to_owned(),
        comparison_run: 1,
        sort_key: "fixture title".to_owned(),
        offer_id: "offer-1".to_owned(),
    }
}

#[tokio::test]
async fn ids_and_keys_outside_their_domain_are_refused_before_the_store() {
    let (service, store, events) = service();
    let long_id = "x".repeat(65);
    for bad_id in ["", "has space", "slash/inside", long_id.as_str()] {
        let error = service
            .request_recompute(bad_id)
            .await
            .expect_err("refused");
        assert_eq!(error.validation_reason(), Some(refusal::ID_INVALID));
        let error = service
            .decide(decide_input(bad_id, &key()), "user")
            .await
            .expect_err("refused");
        assert_eq!(error.validation_reason(), Some(refusal::ID_INVALID));
        let error = service
            .decide(decide_input(SOURCE, &key()), bad_id)
            .await
            .expect_err("refused");
        assert_eq!(error.validation_reason(), Some(refusal::ID_INVALID));
        let error = service
            .clear_decision(bad_id, &key())
            .await
            .expect_err("refused");
        assert_eq!(error.validation_reason(), Some(refusal::ID_INVALID));
        let error = service
            .review_queue(bad_id, None, None, ComparisonFields::ALL)
            .await
            .expect_err("refused");
        assert_eq!(error.validation_reason(), Some(refusal::ID_INVALID));
        let error = service
            .decisions(bad_id, None, None, DecisionFields::ALL)
            .await
            .expect_err("refused");
        assert_eq!(error.validation_reason(), Some(refusal::ID_INVALID));
    }
    let (upper, not_hex, long_key) = ("A".repeat(64), "g".repeat(64), "a".repeat(65));
    for bad_key in [
        "",
        "abc",
        upper.as_str(),
        not_hex.as_str(),
        long_key.as_str(),
    ] {
        let error = service
            .decide(decide_input(SOURCE, bad_key), "user")
            .await
            .expect_err("refused");
        assert_eq!(error.validation_reason(), Some(refusal::OFFER_KEY_INVALID));
        let error = service
            .clear_decision(SOURCE, bad_key)
            .await
            .expect_err("refused");
        assert_eq!(error.validation_reason(), Some(refusal::OFFER_KEY_INVALID));
    }
    assert!(store.calls().is_empty(), "{:?}", store.calls());
    assert!(events.0.lock().expect("lock").is_empty());
}

#[tokio::test]
async fn the_states_of_a_list_are_one_store_read_and_none_for_an_empty_list() {
    let (service, store, _) = service();
    assert!(service.states(&[]).await.expect("no states").is_empty());
    assert!(store.calls().is_empty());

    let listed = [SOURCE.to_owned(), "source-2".to_owned()];
    service
        .states(&listed)
        .await
        .expect_err("the synthetic store answers with an error");
    assert_eq!(store.calls(), vec!["comparison_states"]);
}

#[tokio::test]
async fn page_sizes_outside_the_limits_are_refused_with_the_largest_size() {
    let (service, store, _) = service();
    for (limit, max) in [(0, "200"), (-1, "200"), (201, "200")] {
        let error = service
            .verdict_page(
                SOURCE,
                MatchVerdict::Missing,
                None,
                Some(limit),
                ComparisonFields::ALL,
            )
            .await
            .expect_err("refused");
        assert_eq!(error.validation_reason(), Some(refusal::PAGE_LIMIT_INVALID));
        assert_eq!(
            error.refusal_facts(),
            &[RefusalFact::new(refusal::MAX_FACT, max)][..]
        );
        let error = service
            .acquisition_plan(SOURCE, None, Some(limit), ComparisonFields::ALL, &[])
            .await
            .expect_err("refused");
        assert_eq!(error.validation_reason(), Some(refusal::PAGE_LIMIT_INVALID));
    }
    for limit in [0, 101] {
        let error = service
            .decisions(SOURCE, None, Some(limit), DecisionFields::ALL)
            .await
            .expect_err("refused");
        assert_eq!(error.validation_reason(), Some(refusal::PAGE_LIMIT_INVALID));
        assert_eq!(
            error.refusal_facts(),
            &[RefusalFact::new(refusal::MAX_FACT, "100")][..]
        );
    }
    assert!(store.calls().is_empty(), "{:?}", store.calls());

    // Within the limits, the request reaches the store.
    for limit in [None, Some(1), Some(200)] {
        assert!(
            service
                .review_queue(SOURCE, None, limit, ComparisonFields::ALL)
                .await
                .is_err()
        );
    }
    assert_eq!(store.calls(), vec!["review_queue"; 3]);
}

#[tokio::test]
async fn cursors_outside_their_domain_are_refused_before_the_store() {
    let (service, store, _) = service();
    let mut cursors = Vec::new();
    for change in 0..5 {
        let mut bad = cursor();
        match change {
            0 => bad.snapshot_id = String::new(),
            1 => bad.offer_id = "with space".to_owned(),
            2 => bad.comparison_run = 0,
            3 => bad.sort_key = "line\nbreak".to_owned(),
            _ => bad.sort_key = "x".repeat(MAX_TITLE_CHARS + 1),
        }
        cursors.push(bad);
    }
    for bad in cursors {
        let error = service
            .review_queue(SOURCE, Some(bad), None, ComparisonFields::ALL)
            .await
            .expect_err("refused");
        assert_eq!(
            error.validation_reason(),
            Some(refusal::PAGE_CURSOR_INVALID)
        );
    }
    assert!(store.calls().is_empty(), "{:?}", store.calls());
    // An empty sort key is in the stored row's domain, so the store may hand
    // it out in a cursor: it reaches the store like any other.
    let empty_sort_key = ComparisonCursor {
        sort_key: String::new(),
        ..cursor()
    };
    for cursor in [cursor(), empty_sort_key] {
        assert!(
            service
                .review_queue(SOURCE, Some(cursor), None, ComparisonFields::ALL)
                .await
                .is_err()
        );
    }
    assert_eq!(store.calls(), vec!["review_queue"; 2]);
}

#[tokio::test]
async fn a_store_error_is_passed_on_without_an_event() {
    let (service, store, events) = service();
    let error = service
        .decide(decide_input(SOURCE, &key()), "user")
        .await
        .expect_err("the store fails");
    assert_eq!(error.validation_reason(), None);
    assert_eq!(store.calls(), vec!["decide_offer"]);
    assert!(events.0.lock().expect("lock").is_empty());
}
