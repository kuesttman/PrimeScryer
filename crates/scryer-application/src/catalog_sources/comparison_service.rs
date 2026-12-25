//! The comparison and decision service: recompute on request, decide on an
//! offer key, clear a decision, and read the review queue, the rows of one
//! verdict, the dry-run acquisition plan and the decisions (DOMAIN-MODEL
//! sections 7, 8 "Recalcular a pedido", "Decidir" and "Debounce", and 9).
//!
//! Everything a caller gives is checked here, before any store call: ids,
//! offer keys, cursors and page sizes outside their domain are refused with
//! a reason code, never passed on to fail as a repository error. The store's
//! typed outcomes become the same coded refusals. Nothing here computes a
//! verdict: deciding writes the decision and sets the active snapshot's
//! comparison to `pending`, and the job's next round applies it.
//! Permissions are the caller's (the GraphQL layer); the service receives
//! the actor where the model stores one.

use std::fmt;
use std::sync::Arc;

use scryer_domain::MediaFacet;

use super::comparison_ports::{
    CatalogComparisonReadRepository, CatalogComparisonRepository, CatalogDecisionRepository,
    ClearOutcome, ComparisonCursor, ComparisonFields, ComparisonPage, ComparisonPageRequest,
    DecisionFields, DecisionOutcome, DecisionPage, DecisionPageCursor, DecisionRequest,
    RecomputeOutcome,
};
use super::domain::{
    CatalogReviewDecision, DECISION_PAGE, MAX_TITLE_CHARS, MatchVerdict, OFFER_PAGE, OfferKey,
    PageLimits, ReviewDecision, check_id, check_text,
};
use super::numbering_changes::CatalogNumberingChanges;
use super::refusal::{self, CatalogRefusal};
use super::runtime_ports::{CatalogClock, CatalogSourceEvent, CatalogSourceEvents};
use crate::{AppError, AppResult, RefusalFact};

/// What an operator gives to decide on an offer key (`decideCatalogOffer`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecideInput {
    /// The source.
    pub source_id: String,
    /// The decided key, as the client sent it.
    pub offer_key: String,
    /// The decision.
    pub decision: ReviewDecision,
    /// Target title of an accept.
    pub target_title_id: Option<String>,
    /// Target episode of an accept, an episode of the target title.
    pub target_episode_id: Option<String>,
}

/// The ports the service needs.
#[derive(Clone)]
pub struct ComparisonServicePorts {
    /// The comparison round, for recompute.
    pub comparisons: Arc<dyn CatalogComparisonRepository>,
    /// Decisions.
    pub decisions: Arc<dyn CatalogDecisionRepository>,
    /// Review, verdict and plan reads.
    pub reads: Arc<dyn CatalogComparisonReadRepository>,
    /// Events.
    pub events: Arc<dyn CatalogSourceEvents>,
    /// Clock.
    pub clock: Arc<dyn CatalogClock>,
}

/// The comparison and decision use cases.
#[derive(Clone)]
pub struct CatalogComparisonService {
    ports: ComparisonServicePorts,
}

impl fmt::Debug for CatalogComparisonService {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CatalogComparisonService")
            .finish_non_exhaustive()
    }
}

fn refused(reason: &'static str) -> AppError {
    CatalogRefusal::new(reason).into_app_error()
}

fn not_found() -> AppError {
    AppError::not_found_reason(refusal::NOT_FOUND, refusal::describe(refusal::NOT_FOUND))
}

/// An id of the request, or `CATALOG_SOURCE_ID_INVALID`.
pub(super) fn checked_id(value: &str) -> AppResult<()> {
    check_id("id", value).map_err(|_| refused(refusal::ID_INVALID))
}

/// An offer key of the request, or `CATALOG_SOURCE_OFFER_KEY_INVALID`.
fn checked_key(value: &str) -> AppResult<OfferKey> {
    OfferKey::parse(value).map_err(|_| refused(refusal::OFFER_KEY_INVALID))
}

/// A page size within `limits`, or `CATALOG_SOURCE_PAGE_LIMIT_INVALID` with
/// the largest size as a fact. None keeps the list's default.
pub(super) fn checked_limit(limit: Option<i64>, limits: PageLimits) -> AppResult<Option<i64>> {
    match limit {
        Some(size) if !(1..=limits.max).contains(&size) => {
            Err(AppError::validation_refused_with_facts(
                refusal::PAGE_LIMIT_INVALID,
                refusal::describe(refusal::PAGE_LIMIT_INVALID),
                vec![RefusalFact::new(refusal::MAX_FACT, limits.max.to_string())],
            ))
        }
        other => Ok(other),
    }
}

/// A comparison cursor whose parts are in their domain, or
/// `CATALOG_SOURCE_PAGE_CURSOR_INVALID`. The sort key has the domain of the
/// stored row it was copied from, which may be empty. Whether the cursor is
/// still current is the store's to say (`CATALOG_COMPARISON_CURSOR_STALE`).
fn checked_cursor(cursor: &ComparisonCursor) -> AppResult<()> {
    let valid = check_id("snapshot_id", &cursor.snapshot_id).is_ok()
        && check_id("offer_id", &cursor.offer_id).is_ok()
        && cursor.comparison_run >= 1
        && check_text("sort_key", &cursor.sort_key, 0, MAX_TITLE_CHARS).is_ok();
    if valid {
        Ok(())
    } else {
        Err(refused(refusal::PAGE_CURSOR_INVALID))
    }
}

impl CatalogComparisonService {
    /// The service over its ports.
    pub fn new(ports: ComparisonServicePorts) -> Self {
        Self { ports }
    }

    /// Sets the active snapshot's comparison to `pending`; the job's next
    /// tick starts a new round, and a running one ends at its next write.
    /// Answers [`RecomputeOutcome::Requested`], or
    /// [`RecomputeOutcome::NoActiveSnapshot`] when the source has nothing to
    /// compare. An unknown source is `CATALOG_SOURCE_NOT_FOUND`, an archived
    /// one `_ARCHIVED`.
    pub async fn request_recompute(&self, source_id: &str) -> AppResult<RecomputeOutcome> {
        checked_id(source_id)?;
        let outcome = self.ports.comparisons.request_recompute(source_id).await?;
        match outcome {
            RecomputeOutcome::Requested | RecomputeOutcome::NoActiveSnapshot => Ok(outcome),
            RecomputeOutcome::NotFound => Err(not_found()),
            RecomputeOutcome::Archived => Err(refused(refusal::ARCHIVED)),
        }
    }

    /// Requests one recompute of each source with an offer the numbering
    /// changes of a hydration pass can move, and answers their ids. Without
    /// changes nothing is read; without an affected source nothing is
    /// written. Decisions stay stored and the next round applies them again.
    /// A source whose request fails does not hold back the others; the first
    /// failure is returned after all were asked.
    pub async fn recompute_affected(
        &self,
        changes: &CatalogNumberingChanges,
    ) -> AppResult<Vec<String>> {
        if changes.is_empty() {
            return Ok(Vec::new());
        }
        let affected = self
            .ports
            .comparisons
            .sources_affected_by_numbering(changes)
            .await?;
        let mut requested = Vec::with_capacity(affected.len());
        let mut failure = None;
        for source_id in affected {
            match self.ports.comparisons.request_recompute(&source_id).await {
                Ok(RecomputeOutcome::Requested) => requested.push(source_id),
                // Archived or emptied since the read: nothing to compare.
                Ok(_) => {}
                Err(error) => failure = failure.or(Some(error)),
            }
        }
        failure.map_or(Ok(requested), Err)
    }

    /// Decides on an offer key, replacing any earlier decision on it, and
    /// sets the active snapshot's comparison to `pending`. Refusals, before
    /// any write: ids outside their domain (`_ID_INVALID`), a malformed key
    /// (`_OFFER_KEY_INVALID`); then the store's, in the model's order: an
    /// unknown source (`_NOT_FOUND`), an archived one (`_ARCHIVED`), no
    /// active offer with the key (`_DECISION_OFFER_NOT_ACTIVE`), and a
    /// target that breaks invariant 7, does not exist or is an episode of
    /// another title (`_DECISION_TARGET_INVALID`).
    /// `CatalogSourceDecisionChanged` goes out after the commit.
    pub async fn decide(
        &self,
        input: DecideInput,
        decided_by_user_id: &str,
    ) -> AppResult<CatalogReviewDecision> {
        checked_id(&input.source_id)?;
        checked_id(decided_by_user_id)?;
        let offer_key = checked_key(&input.offer_key)?;
        let request = DecisionRequest {
            source_id: input.source_id,
            offer_key,
            decision: input.decision,
            target_title_id: input.target_title_id,
            target_episode_id: input.target_episode_id,
            decided_by_user_id: decided_by_user_id.to_owned(),
        };
        let outcome = self
            .ports
            .decisions
            .decide_offer(request, self.ports.clock.now())
            .await?;
        let decision = match outcome {
            DecisionOutcome::Decided(decision) => *decision,
            DecisionOutcome::NotFound => return Err(not_found()),
            DecisionOutcome::Archived => return Err(refused(refusal::ARCHIVED)),
            DecisionOutcome::OfferNotActive => {
                return Err(refused(refusal::DECISION_OFFER_NOT_ACTIVE));
            }
            DecisionOutcome::TargetInvalid => {
                return Err(refused(refusal::DECISION_TARGET_INVALID));
            }
        };
        self.ports
            .events
            .publish(CatalogSourceEvent::DecisionChanged {
                source_id: decision.source_id.clone(),
                offer_key: decision.offer_key.clone(),
                decision: Some(decision.decision),
            })
            .await;
        Ok(decision)
    }

    /// Clears the decision on an offer key and sets the active snapshot's
    /// comparison to `pending`. Answers [`ClearOutcome::Cleared`], or
    /// [`ClearOutcome::NoDecision`] when the key had none (nothing changed).
    /// Refusals: `_ID_INVALID`, `_OFFER_KEY_INVALID`, `_NOT_FOUND` and
    /// `_ARCHIVED`. `CatalogSourceDecisionChanged` goes out after the commit
    /// of a clear that deleted a decision.
    pub async fn clear_decision(
        &self,
        source_id: &str,
        offer_key: &str,
    ) -> AppResult<ClearOutcome> {
        checked_id(source_id)?;
        let offer_key = checked_key(offer_key)?;
        let outcome = self
            .ports
            .decisions
            .clear_decision(source_id, &offer_key)
            .await?;
        match outcome {
            ClearOutcome::Cleared => {
                self.ports
                    .events
                    .publish(CatalogSourceEvent::DecisionChanged {
                        source_id: source_id.to_owned(),
                        offer_key,
                        decision: None,
                    })
                    .await;
                Ok(outcome)
            }
            ClearOutcome::NoDecision => Ok(outcome),
            ClearOutcome::NotFound => Err(not_found()),
            ClearOutcome::Archived => Err(refused(refusal::ARCHIVED)),
        }
    }

    /// The review queue: `uncertain` rows with no decision on their key, by
    /// title, 100 by default and at most 200.
    pub async fn review_queue(
        &self,
        source_id: &str,
        after: Option<ComparisonCursor>,
        limit: Option<i64>,
        fields: ComparisonFields,
    ) -> AppResult<ComparisonPage> {
        let request = Self::page_request(source_id, after, limit, fields)?;
        self.ports.reads.review_queue(request).await
    }

    /// The rows with one verdict, by title, 100 by default and at most 200.
    pub async fn verdict_page(
        &self,
        source_id: &str,
        verdict: MatchVerdict,
        after: Option<ComparisonCursor>,
        limit: Option<i64>,
        fields: ComparisonFields,
    ) -> AppResult<ComparisonPage> {
        let request = Self::page_request(source_id, after, limit, fields)?;
        self.ports.reads.verdict_page(request, verdict).await
    }

    /// The dry-run acquisition plan, only once the comparison is `complete`;
    /// rows whose target facet is in `disabled_facets` never come out. The
    /// caller reads the disabled facets once per request
    /// (`AppUseCase::disabled_facets`), after [`check_page`](Self::check_page).
    /// Never writes.
    pub async fn acquisition_plan(
        &self,
        source_id: &str,
        after: Option<ComparisonCursor>,
        limit: Option<i64>,
        fields: ComparisonFields,
        disabled_facets: &[MediaFacet],
    ) -> AppResult<ComparisonPage> {
        let request = Self::page_request(source_id, after, limit, fields)?;
        self.ports
            .reads
            .acquisition_plan(request, disabled_facets)
            .await
    }

    /// The source's decisions, newest first, 50 by default and at most 100.
    pub async fn decisions(
        &self,
        source_id: &str,
        after: Option<DecisionPageCursor>,
        limit: Option<i64>,
        fields: DecisionFields,
    ) -> AppResult<DecisionPage> {
        checked_id(source_id)?;
        let limit = checked_limit(limit, DECISION_PAGE)?;
        self.ports
            .decisions
            .decision_page(source_id, after, limit, fields)
            .await
    }

    /// Checks a source id with the code of every read and write on it, so a
    /// caller can refuse a malformed id before it reads anything else of the
    /// request, such as a cursor.
    pub fn check_source_id(&self, source_id: &str) -> AppResult<()> {
        checked_id(source_id)
    }

    /// Checks a comparison page's source id, cursor and size, with the codes
    /// of the page reads, so a caller can refuse a request before reading
    /// anything else for it.
    pub fn check_page(
        &self,
        source_id: &str,
        after: Option<&ComparisonCursor>,
        limit: Option<i64>,
    ) -> AppResult<()> {
        checked_id(source_id)?;
        if let Some(cursor) = after {
            checked_cursor(cursor)?;
        }
        checked_limit(limit, OFFER_PAGE)?;
        Ok(())
    }

    fn page_request(
        source_id: &str,
        after: Option<ComparisonCursor>,
        limit: Option<i64>,
        fields: ComparisonFields,
    ) -> AppResult<ComparisonPageRequest> {
        checked_id(source_id)?;
        if let Some(cursor) = &after {
            checked_cursor(cursor)?;
        }
        Ok(ComparisonPageRequest {
            source_id: source_id.to_owned(),
            after,
            limit: checked_limit(limit, OFFER_PAGE)?,
            fields,
        })
    }
}

#[cfg(test)]
#[path = "comparison_service_tests.rs"]
mod tests;
