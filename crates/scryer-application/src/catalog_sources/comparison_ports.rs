//! Repository ports of the comparison: the round, the operator's decisions
//! and the review, verdict and plan reads (DOMAIN-MODEL sections 7, 8
//! "Comparar", "Recalcular a pedido", "Decidir" and 8.1, and 9).
//!
//! Every operation the model describes as a transaction is one method, run
//! whole in one transaction that starts with the source lock, in the order
//! source, snapshot, child rows, and that can run again on a busy retry. The
//! clock is an argument. The store computes no verdict: a round hands it the
//! rows the pure comparison produced and the store writes them, guarded by
//! the compare-and-set on `(comparison_status, comparison_run,
//! comparison_cursor)` of the snapshot.

use std::collections::BTreeMap;
use std::fmt;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use scryer_domain::MediaFacet;

use super::compare::{CompareOffer, ComparePolicy, MatchOutcome, OfferDecision};
use super::domain::{
    COMPARE_BATCH_SIZE, CatalogMatch, CatalogReviewDecision, ComparisonStatus, DomainViolation,
    MAX_SOURCES, MatchCandidate, MatchVerdict, OfferKey, OfferKind, Resolution, ReviewDecision,
    VideoCodec, check_id,
};
use super::refusal;
use crate::AppResult;

/// Most offers one comparison batch reads, and most rows one batch writes in
/// one statement.
pub const COMPARISON_BATCH: usize = COMPARE_BATCH_SIZE;
/// Most snapshots with a due comparison one listing returns: one per source.
pub const MAX_PENDING_COMPARISONS: i64 = MAX_SOURCES;

/// An active snapshot whose comparison is `pending` or `running`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingComparison {
    /// The source.
    pub source_id: String,
    /// Its active snapshot.
    pub snapshot_id: String,
    /// `pending` (a new round is due) or `running` (a round continues).
    pub status: ComparisonStatus,
}

/// A comparison round in progress: the round number and the ordinal of the
/// last offer it wrote. Every write of the round is a compare-and-set on
/// both.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComparisonRound {
    /// The source.
    pub source_id: String,
    /// The active snapshot being compared.
    pub snapshot_id: String,
    /// The round, from 1.
    pub run: i64,
    /// Ordinal of the last offer written; 0 before the first batch.
    pub cursor: i64,
}

/// What starting or continuing a round found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RoundStart {
    /// The comparison was `pending`: a new round started from the first
    /// offer, with its counts reset.
    Started(ComparisonRound),
    /// The comparison was `running`: the same round continues from its
    /// stored cursor.
    Continued(ComparisonRound),
    /// The snapshot is not the source's active one, or its comparison is
    /// `complete` or `failed`; nothing changed.
    NotDue,
}

/// One offer of a comparison batch: the columns the comparison and the
/// comparison row read, nothing more.
#[derive(Clone, PartialEq, Eq)]
pub struct ComparisonOffer {
    /// Offer id.
    pub id: String,
    /// Its snapshot.
    pub snapshot_id: String,
    /// Position among the accepted entries, from 1.
    pub ordinal: i64,
    /// Offer key.
    pub offer_key: OfferKey,
    /// What the offer is.
    pub kind: OfferKind,
    /// Lookup form of the cleaned title.
    pub title_normalized: String,
    /// Year.
    pub year: Option<i64>,
    /// Season of an episode.
    pub season_number: Option<i64>,
    /// Episode number of an episode.
    pub episode_number: Option<i64>,
    /// `tvg-id` as stored.
    pub tvg_id: Option<String>,
    /// Canonical resolution.
    pub resolution: Option<Resolution>,
}

impl ComparisonOffer {
    /// The fields the comparison reads, as
    /// [`CompareOffer::from_offer`] takes them from a stored offer.
    pub fn compare_offer(&self) -> CompareOffer<'_> {
        CompareOffer {
            kind: self.kind,
            title_normalized: &self.title_normalized,
            year: self.year,
            season_number: self.season_number,
            episode_number: self.episode_number,
            tvg_id: self.tvg_id.as_deref(),
            resolution: self.resolution,
        }
    }

    /// The comparison row of this offer for round `comparison_run`: the row
    /// [`MatchOutcome::into_row`] builds from the stored offer, checked by
    /// [`CatalogMatch::validate`].
    pub fn match_row(
        &self,
        outcome: MatchOutcome,
        comparison_run: i64,
        policy: &ComparePolicy,
        computed_at: DateTime<Utc>,
    ) -> Result<CatalogMatch, DomainViolation> {
        let row = CatalogMatch {
            offer_id: self.id.clone(),
            snapshot_id: self.snapshot_id.clone(),
            comparison_run,
            offer_key: self.offer_key.clone(),
            sort_key: self.title_normalized.clone(),
            verdict: outcome.verdict,
            reason_code: outcome.reason_code,
            confidence: outcome.confidence,
            target_title_id: outcome.target_title_id,
            target_episode_id: outcome.target_episode_id,
            target_facet: outcome.target_facet.map(|facet| facet.as_str().to_owned()),
            candidates: outcome.candidates,
            decision: outcome.decision,
            in_plan: outcome.in_plan,
            in_review: outcome.in_review,
            policy_version: policy.version().to_owned(),
            computed_at,
        };
        row.validate()?;
        Ok(row)
    }
}

/// Prints ids and structured fields, never list text.
impl fmt::Debug for ComparisonOffer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ComparisonOffer")
            .field("id", &self.id)
            .field("snapshot_id", &self.snapshot_id)
            .field("ordinal", &self.ordinal)
            .field("offer_key", &self.offer_key)
            .field("kind", &self.kind)
            .field("year", &self.year)
            .field("season_number", &self.season_number)
            .field("episode_number", &self.episode_number)
            .field("has_tvg_id", &self.tvg_id.is_some())
            .field("resolution", &self.resolution)
            .finish_non_exhaustive()
    }
}

/// The stored decision on one key of a batch: the columns the comparison
/// reads, nothing more.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchDecision {
    /// Decided key.
    pub offer_key: OfferKey,
    /// The decision.
    pub decision: ReviewDecision,
    /// Target title of an accept.
    pub target_title_id: Option<String>,
    /// Target episode of an accept.
    pub target_episode_id: Option<String>,
}

impl BatchDecision {
    /// The decision as the comparison applies it. A row that breaks
    /// invariant 7 (an `accept` without a target, a `reject` or `ignore`
    /// with one, an episode without its title) is an error, never "no
    /// decision": the round fails with
    /// [`refusal::COMPARISON_DECISION_INVALID`].
    pub fn offer_decision(&self) -> Result<OfferDecision<'_>, DomainViolation> {
        check_targets(
            self.decision,
            self.target_title_id.as_deref(),
            self.target_episode_id.as_deref(),
        )?;
        match (self.decision, self.target_title_id.as_deref()) {
            (ReviewDecision::Accept, Some(title_id)) => Ok(OfferDecision::Accept {
                title_id,
                episode_id: self.target_episode_id.as_deref(),
            }),
            (ReviewDecision::Accept, None) => Err(DomainViolation::Invariant {
                rule: "accept_requires_target",
            }),
            (ReviewDecision::Reject, _) => Ok(OfferDecision::Reject),
            (ReviewDecision::Ignore, _) => Ok(OfferDecision::Ignore),
        }
    }
}

/// Invariant 7 and the target columns' domain: an `accept` has a title and
/// may have an episode of it; a `reject` or `ignore` has neither.
fn check_targets(
    decision: ReviewDecision,
    title_id: Option<&str>,
    episode_id: Option<&str>,
) -> Result<(), DomainViolation> {
    if let Some(title_id) = title_id {
        check_id("target_title_id", title_id)?;
    }
    if let Some(episode_id) = episode_id {
        check_id("target_episode_id", episode_id)?;
    }
    if episode_id.is_some() && title_id.is_none() {
        return Err(DomainViolation::Invariant {
            rule: "episode_target_requires_title_target",
        });
    }
    match decision {
        ReviewDecision::Accept if title_id.is_none() => Err(DomainViolation::Invariant {
            rule: "accept_requires_target",
        }),
        ReviewDecision::Reject | ReviewDecision::Ignore if title_id.is_some() => {
            Err(DomainViolation::Invariant {
                rule: "reject_and_ignore_have_no_target",
            })
        }
        _ => Ok(()),
    }
}

/// One batch of a round: up to [`COMPARISON_BATCH`] offers after the
/// round's cursor, by ordinal, and the stored decisions on their keys.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ComparisonBatch {
    /// The offers, by ordinal. Empty when the round has compared every offer.
    pub offers: Vec<ComparisonOffer>,
    /// The decisions on the batch's keys, by key.
    pub decisions: BTreeMap<OfferKey, BatchDecision>,
}

impl ComparisonBatch {
    /// The stored decision on `key`, if any.
    pub fn decision(&self, key: &OfferKey) -> Option<&BatchDecision> {
        self.decisions.get(key)
    }

    /// Ordinal of the last offer of the batch, the round's next cursor.
    pub fn last_ordinal(&self) -> Option<i64> {
        self.offers.last().map(|offer| offer.ordinal)
    }
}

/// Offers per verdict.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VerdictCounts {
    /// `owned`.
    pub owned: i64,
    /// `missing`.
    pub missing: i64,
    /// `version_differs`.
    pub version_differs: i64,
    /// `not_in_catalog`.
    pub not_in_catalog: i64,
    /// `uncertain`.
    pub uncertain: i64,
}

impl VerdictCounts {
    /// The counts of `rows`, one per row.
    pub fn of_rows(rows: &[CatalogMatch]) -> Self {
        let mut counts = Self::default();
        for row in rows {
            let count = match row.verdict {
                MatchVerdict::Owned => &mut counts.owned,
                MatchVerdict::Missing => &mut counts.missing,
                MatchVerdict::VersionDiffers => &mut counts.version_differs,
                MatchVerdict::NotInCatalog => &mut counts.not_in_catalog,
                MatchVerdict::Uncertain => &mut counts.uncertain,
            };
            *count = count.saturating_add(1);
        }
        counts
    }

    /// Every counted offer.
    pub fn total(&self) -> i64 {
        self.owned
            .saturating_add(self.missing)
            .saturating_add(self.version_differs)
            .saturating_add(self.not_in_catalog)
            .saturating_add(self.uncertain)
    }
}

/// Step 3 of a round: the rows of one batch and the batch's last ordinal.
#[derive(Debug, Clone, PartialEq)]
pub struct ComparisonBatchWrite {
    /// The round, with the cursor the batch was read after.
    pub round: ComparisonRound,
    /// Ordinal of the last offer of the batch, the round's next cursor.
    pub last_ordinal: i64,
    /// One row per offer of the batch, each of the round and its snapshot.
    /// The verdict counts are summed from them.
    pub rows: Vec<CatalogMatch>,
}

/// What writing a batch did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BatchWriteOutcome {
    /// The round was still where the batch was read: the cursor moved, the
    /// counts were summed and the rows written. The round to continue with.
    Written(ComparisonRound),
    /// The round is over (a decision, a recompute, a new activation or the
    /// startup recovery moved the snapshot); nothing was written.
    RoundEnded,
}

/// What closing a round as `complete` did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoundCompletion {
    /// The comparison is `complete`, with these counts.
    Completed(VerdictCounts),
    /// Offers of the snapshot remain after the round's cursor; nothing
    /// changed and the round goes on.
    OffersRemain,
    /// The round is over; nothing changed.
    RoundEnded,
}

/// What closing a round as `failed` did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoundFailure {
    /// The comparison is `failed`, with the reason.
    Failed,
    /// The round is over; nothing changed.
    RoundEnded,
}

/// What a request to recompute did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecomputeOutcome {
    /// The active snapshot's comparison is `pending`.
    Requested,
    /// The source has no active snapshot; nothing changed.
    NoActiveSnapshot,
    /// No source has the id.
    NotFound,
    /// The source is archived (`CATALOG_SOURCE_ARCHIVED`); nothing changed.
    Archived,
}

impl RecomputeOutcome {
    /// The reason code of a refused request.
    pub fn refusal(&self) -> Option<&'static str> {
        match self {
            Self::Archived => Some(refusal::ARCHIVED),
            Self::Requested | Self::NoActiveSnapshot | Self::NotFound => None,
        }
    }
}

/// The operator's decision on an offer key (`decideCatalogOffer`).
#[derive(Clone, PartialEq, Eq)]
pub struct DecisionRequest {
    /// The source.
    pub source_id: String,
    /// The decided key.
    pub offer_key: OfferKey,
    /// The decision.
    pub decision: ReviewDecision,
    /// Target title of an accept.
    pub target_title_id: Option<String>,
    /// Target episode of an accept, an episode of the target title.
    pub target_episode_id: Option<String>,
    /// Who decides.
    pub decided_by_user_id: String,
}

impl DecisionRequest {
    /// Invariant 7 and the id columns' domain, checked before the target is
    /// bound anywhere.
    pub fn check(&self) -> Result<(), DomainViolation> {
        check_id("source_id", &self.source_id)?;
        check_id("decided_by_user_id", &self.decided_by_user_id)?;
        check_targets(
            self.decision,
            self.target_title_id.as_deref(),
            self.target_episode_id.as_deref(),
        )
    }
}

/// Prints ids and the decision only.
impl fmt::Debug for DecisionRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DecisionRequest")
            .field("source_id", &self.source_id)
            .field("offer_key", &self.offer_key)
            .field("decision", &self.decision)
            .field("target_title_id", &self.target_title_id)
            .field("target_episode_id", &self.target_episode_id)
            .field("decided_by_user_id", &self.decided_by_user_id)
            .finish()
    }
}

/// What a decision did. Refusals come in the model's order: archived, no
/// active offer with the key, invalid target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecisionOutcome {
    /// The decision is stored, replacing any earlier one on the key, and the
    /// active snapshot's comparison is `pending`.
    Decided(Box<CatalogReviewDecision>),
    /// No source has the id.
    NotFound,
    /// The source is archived (`CATALOG_SOURCE_ARCHIVED`).
    Archived,
    /// No offer of the active snapshot has the key
    /// (`CATALOG_SOURCE_DECISION_OFFER_NOT_ACTIVE`).
    OfferNotActive,
    /// The request breaks invariant 7, the target title does not exist, or
    /// the target episode does not exist or belongs to another title
    /// (`CATALOG_SOURCE_DECISION_TARGET_INVALID`).
    TargetInvalid,
}

impl DecisionOutcome {
    /// The reason code of a refused decision.
    pub fn refusal(&self) -> Option<&'static str> {
        match self {
            Self::Archived => Some(refusal::ARCHIVED),
            Self::OfferNotActive => Some(refusal::DECISION_OFFER_NOT_ACTIVE),
            Self::TargetInvalid => Some(refusal::DECISION_TARGET_INVALID),
            Self::Decided(_) | Self::NotFound => None,
        }
    }
}

/// What clearing a decision did (`clearCatalogOfferDecision`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClearOutcome {
    /// The decision is gone, and the active snapshot's comparison, if there
    /// is one, is `pending`.
    Cleared,
    /// The key had no decision; nothing changed.
    NoDecision,
    /// No source has the id.
    NotFound,
    /// The source is archived (`CATALOG_SOURCE_ARCHIVED`); nothing changed.
    Archived,
}

impl ClearOutcome {
    /// The reason code of a refused request.
    pub fn refusal(&self) -> Option<&'static str> {
        match self {
            Self::Archived => Some(refusal::ARCHIVED),
            Self::Cleared | Self::NoDecision | Self::NotFound => None,
        }
    }
}

/// Where the next page of a source's decisions starts: after this decision,
/// newest first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionPageCursor {
    /// When the last decision of the page was made.
    pub decided_at: DateTime<Utc>,
    /// Its key.
    pub offer_key: OfferKey,
}

/// What a decision page reads. A caller that shows only the page's cursor
/// reads no decision: the store then selects only the key and time and
/// decodes them only for the page's last row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecisionFields {
    /// The decisions; without, a page's `decisions` is empty and only its
    /// `next` is set.
    pub decisions: bool,
}

impl DecisionFields {
    /// The decisions and the cursor.
    pub const ALL: Self = Self { decisions: true };
    /// Only the cursor.
    pub const CURSOR: Self = Self { decisions: false };
}

/// A page of a source's decisions, newest first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionPage {
    /// The decisions.
    pub decisions: Vec<CatalogReviewDecision>,
    /// The cursor of the next page, when there is one.
    pub next: Option<DecisionPageCursor>,
}

/// Where the next page of comparison rows starts: after this row of this
/// round of this snapshot.
#[derive(Clone, PartialEq, Eq)]
pub struct ComparisonCursor {
    /// The snapshot the page was read from.
    pub snapshot_id: String,
    /// The round the page was read at.
    pub comparison_run: i64,
    /// The last row's sort key (the offer's normalized title).
    pub sort_key: String,
    /// The last row's offer id.
    pub offer_id: String,
}

/// Prints the ids and the round, not the sort key, which is list text.
impl fmt::Debug for ComparisonCursor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ComparisonCursor")
            .field("snapshot_id", &self.snapshot_id)
            .field("comparison_run", &self.comparison_run)
            .field("offer_id", &self.offer_id)
            .finish_non_exhaustive()
    }
}

/// A page of comparison rows of a source's active snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComparisonPageRequest {
    /// The source.
    pub source_id: String,
    /// Where the page starts; none for the first page.
    pub after: Option<ComparisonCursor>,
    /// Page size; clamped to the comparison page limits.
    pub limit: Option<i64>,
    /// The optional parts of a row the caller uses.
    pub fields: ComparisonFields,
}

/// The optional parts of a comparison row a page reads. A caller that does
/// not show one leaves it out, and the store neither reads nor decodes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ComparisonFields {
    /// The row's candidates (`candidates_json`); without, a row's
    /// `candidates` is empty.
    pub candidates: bool,
}

impl ComparisonFields {
    /// Every part of a row.
    pub const ALL: Self = Self { candidates: true };
}

/// The comparison state of the active snapshot a page was read from, read in
/// the same statement as the rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComparisonState {
    /// The snapshot.
    pub snapshot_id: String,
    /// State of its comparison.
    pub comparison_status: ComparisonStatus,
    /// Its round.
    pub comparison_run: i64,
    /// When its last round completed.
    pub comparison_completed_at: Option<DateTime<Utc>>,
    /// Why its comparison failed, one of [`refusal::COMPARISON_FAILURES`],
    /// only with `failed`.
    pub comparison_failure_reason: Option<&'static str>,
    /// The verdict counts, only with `complete`: otherwise they are being
    /// recomputed.
    pub counts: Option<VerdictCounts>,
}

/// The comparison state of one source's active snapshot, read for a list of
/// sources at once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceComparisonState {
    /// The source.
    pub source_id: String,
    /// The state of its active snapshot's comparison.
    pub state: ComparisonState,
}

/// One comparison row of a page, with the offer's text fields.
#[derive(Clone, PartialEq, Eq)]
pub struct ComparisonRow {
    /// Offer id.
    pub offer_id: String,
    /// Offer key, to decide on.
    pub offer_key: OfferKey,
    /// What the offer is.
    pub kind: OfferKind,
    /// The offer's normalized title.
    pub sort_key: String,
    /// Verdict.
    pub verdict: MatchVerdict,
    /// Why an `uncertain` verdict is uncertain.
    pub reason_code: Option<&'static str>,
    /// Confidence from 0 to 100.
    pub confidence: i64,
    /// Target title.
    pub target_title_id: Option<String>,
    /// Target episode.
    pub target_episode_id: Option<String>,
    /// Facet of the target title.
    pub target_facet: Option<MediaFacet>,
    /// Up to five candidates.
    pub candidates: Vec<MatchCandidate>,
    /// Decision the round applied.
    pub decision: Option<ReviewDecision>,
    /// Round that wrote the row; a row of an earlier round than the state's
    /// is from the previous round.
    pub row_run: i64,
    /// The offer's title as listed.
    pub title_raw: String,
    /// Year.
    pub year: Option<i64>,
    /// Season of an episode.
    pub season_number: Option<i64>,
    /// Episode number of an episode.
    pub episode_number: Option<i64>,
    /// Canonical resolution.
    pub resolution: Option<Resolution>,
    /// Canonical video codec.
    pub video_codec: Option<VideoCodec>,
}

/// Prints ids and structured fields, never list text.
impl fmt::Debug for ComparisonRow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ComparisonRow")
            .field("offer_id", &self.offer_id)
            .field("offer_key", &self.offer_key)
            .field("kind", &self.kind)
            .field("verdict", &self.verdict)
            .field("reason_code", &self.reason_code)
            .field("confidence", &self.confidence)
            .field("target_title_id", &self.target_title_id)
            .field("target_episode_id", &self.target_episode_id)
            .field("target_facet", &self.target_facet)
            .field("candidates", &self.candidates)
            .field("decision", &self.decision)
            .field("row_run", &self.row_run)
            .field("year", &self.year)
            .field("season_number", &self.season_number)
            .field("episode_number", &self.episode_number)
            .field("resolution", &self.resolution)
            .field("video_codec", &self.video_codec)
            .finish_non_exhaustive()
    }
}

/// Why a page holds fewer rows than its state suggests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComparisonPageWarning {
    /// The plan lists items only once the comparison is `complete`; it is
    /// `pending`, `running` or `failed`.
    ComparisonIncomplete,
}

impl ComparisonPageWarning {
    /// The stable name of the warning.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ComparisonIncomplete => "COMPARISON_INCOMPLETE",
        }
    }
}

/// A page of comparison rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComparisonPage {
    /// The active snapshot's comparison state, or none when the source has
    /// no active snapshot.
    pub state: Option<ComparisonState>,
    /// The rows, by sort key then offer id.
    pub rows: Vec<ComparisonRow>,
    /// Whether some rows are from an earlier round: a row's round differs
    /// from the state's, whatever the comparison status.
    pub partial: bool,
    /// The cursor of the next page, when there is one.
    pub next: Option<ComparisonCursor>,
    /// Why the page is empty, when it is empty for a reason.
    pub warning: Option<ComparisonPageWarning>,
}

/// The comparison round (DOMAIN-MODEL section 8, "Comparar" and "Recalcular
/// a pedido").
#[async_trait]
pub trait CatalogComparisonRepository: Send + Sync {
    /// Active snapshots whose comparison is `pending` or `running`, by
    /// source, at most [`MAX_PENDING_COMPARISONS`].
    async fn pending_comparisons(&self) -> AppResult<Vec<PendingComparison>>;

    /// Step 1: from `pending`, starts a new round (`running`, the next round
    /// number, cursor 0, counts reset); from `running`, continues the same
    /// round from its stored cursor.
    async fn start_comparison_round(
        &self,
        source_id: &str,
        snapshot_id: &str,
    ) -> AppResult<RoundStart>;

    /// Step 2, outside any write transaction: up to [`COMPARISON_BATCH`]
    /// offers after the round's cursor, by ordinal, in one statement, and
    /// the decisions on their keys, in another.
    async fn read_comparison_batch(&self, round: &ComparisonRound) -> AppResult<ComparisonBatch>;

    /// Step 3: moves the cursor and sums the counts, a compare-and-set on
    /// the round that must change one row, then upserts the batch's rows in
    /// one statement.
    async fn write_comparison_batch(
        &self,
        batch: ComparisonBatchWrite,
    ) -> AppResult<BatchWriteOutcome>;

    /// Step 4: closes the round as `complete` under the same
    /// compare-and-set, only once its cursor has passed every offer of the
    /// snapshot.
    async fn complete_comparison_round(
        &self,
        round: &ComparisonRound,
        policy: &ComparePolicy,
        now: DateTime<Utc>,
    ) -> AppResult<RoundCompletion>;

    /// Step 5: closes the round as `failed` with `reason`, one of
    /// [`refusal::COMPARISON_FAILURES`], under the same compare-and-set.
    async fn fail_comparison_round(
        &self,
        round: &ComparisonRound,
        reason: &'static str,
    ) -> AppResult<RoundFailure>;

    /// Sets the active snapshot's comparison to `pending`; a running round
    /// ends at its next compare-and-set.
    async fn request_recompute(&self, source_id: &str) -> AppResult<RecomputeOutcome>;

    /// Whether the catalog recorded numbering changes not yet settled: an
    /// episode created or a numbering bridge changed. Reads only.
    async fn has_numbering_changes(&self) -> AppResult<bool>;

    /// Settles the recorded numbering changes in batches, each in one
    /// transaction: sets to `pending` the comparison of every active snapshot
    /// with an offer the changes can move, and forgets the changes. Only
    /// comparisons that are `complete` or `running` are written: a `pending`
    /// one reads the new numbering anyway, and a `failed` one waits for the
    /// operator or a new snapshot. Decisions stay stored and the next round
    /// applies them again. Answers the ids of the sources asked again.
    async fn settle_numbering_changes(&self) -> AppResult<Vec<String>>;
}

/// The operator's decisions (DOMAIN-MODEL section 8, "Decidir").
#[async_trait]
pub trait CatalogDecisionRepository: Send + Sync {
    /// Stores the decision on the key, replacing any earlier one, and sets
    /// the active snapshot's comparison to `pending`. The target title and
    /// episode are read from the local catalog by primary key, never
    /// written. Refusals follow DOMAIN-MODEL section 8: an unknown source,
    /// then an archived one, then a key with no active offer, then the
    /// target, whose shape (invariant 7) is checked before it is bound.
    async fn decide_offer(
        &self,
        request: DecisionRequest,
        now: DateTime<Utc>,
    ) -> AppResult<DecisionOutcome>;

    /// Deletes the decision on the key and sets the active snapshot's
    /// comparison to `pending`.
    async fn clear_decision(
        &self,
        source_id: &str,
        offer_key: &OfferKey,
    ) -> AppResult<ClearOutcome>;

    /// The source's decisions, newest first, after `after`, at most `limit`
    /// (default 50, at most 100).
    async fn decision_page(
        &self,
        source_id: &str,
        after: Option<DecisionPageCursor>,
        limit: Option<i64>,
        fields: DecisionFields,
    ) -> AppResult<DecisionPage>;
}

/// Reads of comparison rows (DOMAIN-MODEL sections 7 and 9). Each page is
/// one statement that reads the active snapshot's comparison state with its
/// rows. A cursor whose snapshot is no longer active, or whose round is not
/// the state's, is `CATALOG_COMPARISON_CURSOR_STALE`.
#[async_trait]
pub trait CatalogComparisonReadRepository: Send + Sync {
    /// The review queue: `uncertain` rows with no decision on their key.
    async fn review_queue(&self, request: ComparisonPageRequest) -> AppResult<ComparisonPage>;

    /// The rows with one verdict.
    async fn verdict_page(
        &self,
        request: ComparisonPageRequest,
        verdict: MatchVerdict,
    ) -> AppResult<ComparisonPage>;

    /// The dry-run acquisition plan: rows in the plan whose target facet is
    /// not disabled, only once the comparison is `complete`; otherwise an
    /// empty page with [`ComparisonPageWarning::ComparisonIncomplete`]. Never
    /// writes.
    async fn acquisition_plan(
        &self,
        request: ComparisonPageRequest,
        disabled_facets: &[MediaFacet],
    ) -> AppResult<ComparisonPage>;

    /// The comparison state of each listed source's active snapshot: one
    /// statement for the list, read from the snapshots alone, with no
    /// comparison row. A source with no active snapshot, or that does not
    /// exist, is absent, and the order is not part of the contract.
    async fn comparison_states(
        &self,
        source_ids: &[String],
    ) -> AppResult<Vec<SourceComparisonState>>;
}

#[cfg(test)]
mod tests {
    use super::super::compare::CATALOG_COMPARE_V2;
    use super::super::domain::{AudioHints, CatalogOffer};
    use super::*;

    fn key(digit: char) -> OfferKey {
        OfferKey::parse(&std::iter::repeat_n(digit, 64).collect::<String>()).expect("a key")
    }

    fn stored_offer() -> CatalogOffer {
        CatalogOffer {
            id: "offer-1".into(),
            snapshot_id: "snap-1".into(),
            source_id: "src-1".into(),
            ordinal: 7,
            offer_key: key('a'),
            key_version: 1,
            duplicate_ordinal: 2,
            kind: OfferKind::Movie,
            title_raw: "Private Title (2001)".into(),
            title_normalized: "private title".into(),
            year: Some(2001),
            season_number: None,
            episode_number: None,
            group_title: Some("Movies".into()),
            tvg_id: Some("tt0000001".into()),
            tvg_name: None,
            resolution: Some(Resolution::P1080),
            video_codec: None,
            audio_hints: AudioHints::new(),
        }
    }

    fn comparison_offer(offer: &CatalogOffer) -> ComparisonOffer {
        ComparisonOffer {
            id: offer.id.clone(),
            snapshot_id: offer.snapshot_id.clone(),
            ordinal: offer.ordinal,
            offer_key: offer.offer_key.clone(),
            kind: offer.kind,
            title_normalized: offer.title_normalized.clone(),
            year: offer.year,
            season_number: offer.season_number,
            episode_number: offer.episode_number,
            tvg_id: offer.tvg_id.clone(),
            resolution: offer.resolution,
        }
    }

    fn outcome() -> MatchOutcome {
        MatchOutcome {
            verdict: MatchVerdict::Missing,
            reason_code: None,
            confidence: 95,
            target_title_id: Some("title-1".into()),
            target_episode_id: None,
            target_facet: Some(MediaFacet::Movie),
            candidates: vec![MatchCandidate {
                title_id: "title-1".into(),
                score: 95,
                reason: refusal::EVIDENCE_TITLE_YEAR.into(),
            }],
            decision: None,
            in_plan: true,
            in_review: false,
        }
    }

    #[test]
    fn the_batch_offer_compares_and_writes_like_the_stored_offer() {
        let stored = stored_offer();
        let offer = comparison_offer(&stored);
        assert_eq!(offer.compare_offer(), CompareOffer::from_offer(&stored));
        let computed_at = DateTime::from_timestamp(1_767_225_600, 0).expect("an instant");
        assert_eq!(
            offer.match_row(outcome(), 3, &CATALOG_COMPARE_V2, computed_at),
            outcome().into_row(&stored, 3, &CATALOG_COMPARE_V2, computed_at)
        );
        let mut invalid = outcome();
        invalid.in_review = true;
        assert_eq!(
            offer.match_row(invalid.clone(), 3, &CATALOG_COMPARE_V2, computed_at),
            invalid.into_row(&stored, 3, &CATALOG_COMPARE_V2, computed_at)
        );
        assert!(
            offer
                .match_row(outcome(), 0, &CATALOG_COMPARE_V2, computed_at)
                .is_err()
        );
        assert!(!format!("{offer:?}").contains("private"));
    }

    fn batch_decision(
        decision: ReviewDecision,
        title: Option<&str>,
        episode: Option<&str>,
    ) -> BatchDecision {
        BatchDecision {
            offer_key: key('b'),
            decision,
            target_title_id: title.map(str::to_owned),
            target_episode_id: episode.map(str::to_owned),
        }
    }

    #[test]
    fn a_stored_decision_applies_only_within_invariant_seven() {
        let accept = batch_decision(ReviewDecision::Accept, Some("title-1"), Some("ep-1"));
        assert_eq!(
            accept.offer_decision(),
            Ok(OfferDecision::Accept {
                title_id: "title-1",
                episode_id: Some("ep-1"),
            })
        );
        assert_eq!(
            batch_decision(ReviewDecision::Reject, None, None).offer_decision(),
            Ok(OfferDecision::Reject)
        );
        assert_eq!(
            batch_decision(ReviewDecision::Ignore, None, None).offer_decision(),
            Ok(OfferDecision::Ignore)
        );
        for (decision, title, episode, rule) in [
            (ReviewDecision::Accept, None, None, "accept_requires_target"),
            (
                ReviewDecision::Accept,
                None,
                Some("ep-1"),
                "episode_target_requires_title_target",
            ),
            (
                ReviewDecision::Reject,
                Some("title-1"),
                None,
                "reject_and_ignore_have_no_target",
            ),
            (
                ReviewDecision::Ignore,
                Some("title-1"),
                None,
                "reject_and_ignore_have_no_target",
            ),
        ] {
            assert_eq!(
                batch_decision(decision, title, episode).offer_decision(),
                Err(DomainViolation::Invariant { rule })
            );
        }
        assert_eq!(
            batch_decision(ReviewDecision::Accept, Some("bad id"), None).offer_decision(),
            Err(DomainViolation::Id {
                field: "target_title_id"
            })
        );
    }

    #[test]
    fn a_decision_request_is_checked_before_any_bind() {
        let request = |decision, title: Option<&str>, episode: Option<&str>| DecisionRequest {
            source_id: "src-1".into(),
            offer_key: key('c'),
            decision,
            target_title_id: title.map(str::to_owned),
            target_episode_id: episode.map(str::to_owned),
            decided_by_user_id: "user".into(),
        };
        assert_eq!(
            request(ReviewDecision::Accept, Some("title-1"), None).check(),
            Ok(())
        );
        assert_eq!(request(ReviewDecision::Ignore, None, None).check(), Ok(()));
        assert!(request(ReviewDecision::Accept, None, None).check().is_err());
        assert!(
            request(ReviewDecision::Reject, Some("title-1"), None)
                .check()
                .is_err()
        );
        let mut bad_user = request(ReviewDecision::Reject, None, None);
        bad_user.decided_by_user_id = String::new();
        assert!(bad_user.check().is_err());
    }

    #[test]
    fn outcomes_name_the_model_refusals() {
        assert_eq!(DecisionOutcome::Archived.refusal(), Some(refusal::ARCHIVED));
        assert_eq!(
            DecisionOutcome::OfferNotActive.refusal(),
            Some(refusal::DECISION_OFFER_NOT_ACTIVE)
        );
        assert_eq!(
            DecisionOutcome::TargetInvalid.refusal(),
            Some(refusal::DECISION_TARGET_INVALID)
        );
        assert_eq!(DecisionOutcome::NotFound.refusal(), None);
        assert_eq!(ClearOutcome::Archived.refusal(), Some(refusal::ARCHIVED));
        assert_eq!(ClearOutcome::NoDecision.refusal(), None);
        assert_eq!(
            RecomputeOutcome::Archived.refusal(),
            Some(refusal::ARCHIVED)
        );
        assert_eq!(RecomputeOutcome::Requested.refusal(), None);
    }

    #[test]
    fn counts_sum_one_per_row_and_the_cursor_hides_the_title() {
        let stored = stored_offer();
        let offer = comparison_offer(&stored);
        let computed_at = DateTime::from_timestamp(1_767_225_600, 0).expect("an instant");
        let missing = offer
            .match_row(outcome(), 1, &CATALOG_COMPARE_V2, computed_at)
            .expect("a row");
        let mut owned = missing.clone();
        owned.verdict = MatchVerdict::Owned;
        let counts = VerdictCounts::of_rows(&[missing.clone(), owned, missing]);
        assert_eq!(counts.missing, 2);
        assert_eq!(counts.owned, 1);
        assert_eq!(counts.total(), 3);

        let cursor = ComparisonCursor {
            snapshot_id: "snap-1".into(),
            comparison_run: 2,
            sort_key: "private title".into(),
            offer_id: "offer-1".into(),
        };
        assert!(!format!("{cursor:?}").contains("private"));
        assert_eq!(
            ComparisonPageWarning::ComparisonIncomplete.as_str(),
            "COMPARISON_INCOMPLETE"
        );
    }
}
