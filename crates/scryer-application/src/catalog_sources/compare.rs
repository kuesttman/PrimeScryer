//! Compare: one offer + the local catalog facts gathered for it + the
//! operator's decision on its key → one comparison row. Pure, with no I/O,
//! clock or randomness, so every verdict and every branch of the decision
//! precedence is a unit test over synthetic facts. Policy
//! `catalog-compare-v1`, `docs/primescryer/DOMAIN-MODEL.md` sections 8.1 and
//! 12 and ADR 0003; the model is `evaluate` in Lists.
//!
//! Precedence, first match wins:
//!
//! 1. `accept` → the decided title is the target with confidence 100, and the
//!    verdict comes from what the local catalog holds for it now. A target
//!    that is gone is `uncertain` with [`refusal::COMPARE_TARGET_REMOVED`];
//! 2. `reject` → `not_in_catalog`;
//! 3. otherwise the heuristic. `ignore` keeps its verdict.
//!
//! The heuristic, in order:
//!
//! 1. `kind = unknown` → `uncertain` ([`refusal::COMPARE_KIND_UNKNOWN`]);
//! 2. no local title with the offer's lookup form or with the IMDb id of its
//!    `tvg-id` → `not_in_catalog`;
//! 3. candidates are scored by the evidence table; a hard conflict (year two
//!    or more apart, a title kind that does not fit the offer, a different
//!    IMDb id) drops the title;
//! 4. six titles under the lookup form → `uncertain`
//!    ([`refusal::COMPARE_TOO_MANY_CANDIDATES`]);
//! 5. an episode needs exactly one series under the form and that series
//!    must have the episode; a film needs a best score of 95 or more, 5 above
//!    the second;
//! 6. the target's possession gives `owned`, `version_differs` or `missing`.
//!    `missing` is only ever the asserted fact "no linked file now"; a fact
//!    the caller could not assert is `uncertain`.
//!
//! `in_review` is set only for `uncertain` with no decision, and `in_plan`
//! only for `missing` or `version_differs` with no `reject` or `ignore`. The
//! facet does not enter `in_plan`: the plan filters it when it reads.
//!
//! Cost per offer is proportional to the titles in [`LocalFacts`] (a handful:
//! up to six under the form, the IMDb match and an accepted target). Nothing
//! here iterates a hash map, and the output does not depend on the order of
//! the facts.

use chrono::{DateTime, Utc};
use scryer_domain::MediaFacet;

use super::domain::{
    CatalogMatch, CatalogOffer, CatalogReviewDecision, MAX_CANDIDATES, MAX_CONFIDENCE,
    MatchCandidate, MatchVerdict, OfferKind, Resolution, ReviewDecision,
};
use super::key::canonical_tvg_id;
use super::refusal;

/// Version of the comparison policy, stored on every row and snapshot.
pub const POLICY_VERSION: &str = "catalog-compare-v1";

/// Evidence codes of a candidate (`candidates_json.reason`). Stored, so a
/// released code is never renamed or reused.
pub mod evidence {
    /// The film's IMDb id is the one in the offer's `tvg-id`.
    pub const IMDB: &str = "CATALOG_COMPARE_IMDB";
    /// Same lookup form and same year.
    pub const TITLE_YEAR: &str = "CATALOG_COMPARE_TITLE_YEAR";
    /// Same lookup form; the offer or the title has no year.
    pub const TITLE_YEAR_MISSING: &str = "CATALOG_COMPARE_TITLE_YEAR_MISSING";
    /// Same lookup form; the years are one apart.
    pub const TITLE_YEAR_ADJACENT: &str = "CATALOG_COMPARE_TITLE_YEAR_ADJACENT";
    /// A series with the lookup form that has the offer's episode.
    pub const SERIES_EPISODE: &str = "CATALOG_COMPARE_SERIES_EPISODE";
    /// A series with the lookup form that does not have the offer's episode.
    pub const SERIES_WITHOUT_EPISODE: &str = "CATALOG_COMPARE_SERIES_WITHOUT_EPISODE";

    /// Every evidence code.
    pub const ALL: &[&str] = &[
        IMDB,
        TITLE_YEAR,
        TITLE_YEAR_MISSING,
        TITLE_YEAR_ADJACENT,
        SERIES_EPISODE,
        SERIES_WITHOUT_EPISODE,
    ];
}

/// Scores of the evidence table, from 0 to 100.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EvidenceScores {
    /// Film: the IMDb id of the `tvg-id` is the title's.
    pub imdb: i64,
    /// Film: same lookup form and same year.
    pub title_year: i64,
    /// Film: same lookup form, the year missing on one side.
    pub title_year_missing: i64,
    /// Film: same lookup form, years one apart.
    pub title_year_adjacent: i64,
    /// Episode: the only series under the form, and it has the episode.
    pub series_episode: i64,
}

/// The numbers of a comparison policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ComparePolicy {
    /// Stored on every row the policy computes.
    pub version: &'static str,
    /// Evidence scores.
    pub scores: EvidenceScores,
    /// Lowest best score that makes an automatic target.
    pub auto_target_min_score: i64,
    /// Smallest lead of the best score over the second for an automatic
    /// target.
    pub auto_target_min_lead: i64,
    /// Most candidates kept on a row; never more than [`MAX_CANDIDATES`].
    pub max_candidates: usize,
    /// Titles under one lookup form that make the offer `uncertain`.
    pub too_many_titles: usize,
}

/// Policy `catalog-compare-v1`.
pub const CATALOG_COMPARE_V1: ComparePolicy = ComparePolicy {
    version: POLICY_VERSION,
    scores: EvidenceScores {
        imdb: 100,
        title_year: 95,
        title_year_missing: 85,
        title_year_adjacent: 80,
        series_episode: 95,
    },
    auto_target_min_score: 95,
    auto_target_min_lead: 5,
    max_candidates: MAX_CANDIDATES,
    too_many_titles: 6,
};

impl Default for ComparePolicy {
    fn default() -> Self {
        CATALOG_COMPARE_V1
    }
}

/// The fields of an offer the comparison reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompareOffer<'a> {
    /// What the offer is.
    pub kind: OfferKind,
    /// Lookup form of the cleaned title (`title_normalized`).
    pub title_normalized: &'a str,
    /// Year.
    pub year: Option<i64>,
    /// Season of an episode.
    pub season_number: Option<i64>,
    /// Episode number of an episode.
    pub episode_number: Option<i64>,
    /// `tvg-id` as stored.
    pub tvg_id: Option<&'a str>,
    /// Canonical resolution.
    pub resolution: Option<Resolution>,
}

impl<'a> CompareOffer<'a> {
    /// The compared fields of a stored offer.
    pub fn from_offer(offer: &'a CatalogOffer) -> Self {
        Self {
            kind: offer.kind,
            title_normalized: &offer.title_normalized,
            year: offer.year,
            season_number: offer.season_number,
            episode_number: offer.episode_number,
            tvg_id: offer.tvg_id.as_deref(),
            resolution: offer.resolution,
        }
    }
}

/// What a local title is, as far as the comparison cares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalTitleKind {
    /// A film.
    Movie,
    /// A series with episodes.
    Series,
}

/// What the local catalog holds now for a film or an episode.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Possession {
    /// The caller could not assert the fact. Never read as missing.
    #[default]
    Unknown,
    /// Asserted: no file is linked now (film: no `media_files` row with the
    /// title; episode: no `file_episode_map` row with the episode).
    NoLinkedFile,
    /// At least one file is linked now.
    Linked {
        /// Largest `video_height` among the linked files, when any is known.
        max_video_height: Option<i64>,
    },
}

/// One episode of a local series.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalEpisode {
    /// Episode id.
    pub episode_id: String,
    /// Season.
    pub season_number: i64,
    /// Episode number in the season.
    pub episode_number: i64,
    /// Linked files now.
    pub possession: Possession,
}

/// One local title gathered for the offer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalTitle {
    /// Title id.
    pub title_id: String,
    /// Facet.
    pub facet: MediaFacet,
    /// Film or series.
    pub kind: LocalTitleKind,
    /// The lookup form under which the catalog found the title.
    pub lookup_form: String,
    /// Year.
    pub year: Option<i64>,
    /// IMDb id as stored.
    pub imdb_id: Option<String>,
    /// Linked files of a film now. Not read for a series.
    pub possession: Possession,
    /// Episodes of a series the caller gathered for this offer: the one with
    /// the offer's season and episode, when it exists, and the episode an
    /// `accept` names. An episode left out does not exist.
    pub episodes: Vec<LocalEpisode>,
}

/// The local catalog facts gathered for one offer, already in memory.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LocalFacts {
    /// The titles under the offer's lookup form, the title with the IMDb id
    /// of its `tvg-id`, and the target of an `accept`, each once. A title the
    /// catalog no longer has is left out.
    pub titles: Vec<LocalTitle>,
}

/// The operator's decision on the offer's key, as the comparison reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OfferDecision<'a> {
    /// The offer is this title, or this episode of it.
    Accept {
        /// Decided title.
        title_id: &'a str,
        /// Decided episode.
        episode_id: Option<&'a str>,
    },
    /// The offer is not in the catalog.
    Reject,
    /// Keep the heuristic verdict, out of plan and review.
    Ignore,
}

impl<'a> OfferDecision<'a> {
    /// The decision of a stored row; `None` for an `accept` without a target,
    /// which the write boundary never lets through.
    pub fn from_row(row: &'a CatalogReviewDecision) -> Option<Self> {
        match row.decision {
            ReviewDecision::Accept => row.target_title_id.as_deref().map(|title_id| Self::Accept {
                title_id,
                episode_id: row.target_episode_id.as_deref(),
            }),
            ReviewDecision::Reject => Some(Self::Reject),
            ReviewDecision::Ignore => Some(Self::Ignore),
        }
    }

    /// The stored decision.
    pub const fn kind(self) -> ReviewDecision {
        match self {
            Self::Accept { .. } => ReviewDecision::Accept,
            Self::Reject => ReviewDecision::Reject,
            Self::Ignore => ReviewDecision::Ignore,
        }
    }
}

/// Everything a `ps_catalog_matches` row takes from the comparison.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatchOutcome {
    /// Verdict.
    pub verdict: MatchVerdict,
    /// Why an `uncertain` verdict is uncertain, one of
    /// [`refusal::COMPARE_REASONS`].
    pub reason_code: Option<&'static str>,
    /// Confidence from 0 to 100.
    pub confidence: i64,
    /// Target title, when there is exactly one.
    pub target_title_id: Option<String>,
    /// Target episode of an episode offer.
    pub target_episode_id: Option<String>,
    /// Facet of the target title.
    pub target_facet: Option<MediaFacet>,
    /// Up to five candidates, by score and then by title id.
    pub candidates: Vec<MatchCandidate>,
    /// The decision the comparison applied.
    pub decision: Option<ReviewDecision>,
    /// In the acquisition plan.
    pub in_plan: bool,
    /// In the review queue.
    pub in_review: bool,
}

impl MatchOutcome {
    /// The comparison row of `offer` for round `comparison_run`.
    pub fn into_row(
        self,
        offer: &CatalogOffer,
        comparison_run: i64,
        policy: &ComparePolicy,
        computed_at: DateTime<Utc>,
    ) -> CatalogMatch {
        CatalogMatch {
            offer_id: offer.id.clone(),
            snapshot_id: offer.snapshot_id.clone(),
            comparison_run,
            offer_key: offer.offer_key.clone(),
            sort_key: offer.title_normalized.clone(),
            verdict: self.verdict,
            reason_code: self.reason_code,
            confidence: self.confidence,
            target_title_id: self.target_title_id,
            target_episode_id: self.target_episode_id,
            target_facet: self.target_facet.map(|facet| facet.as_str().to_owned()),
            candidates: self.candidates,
            decision: self.decision,
            in_plan: self.in_plan,
            in_review: self.in_review,
            policy_version: policy.version.to_owned(),
            computed_at,
        }
    }
}

/// The IMDb id an offer's `tvg-id` names, as `tt` and at least seven digits,
/// for looking the title up. Only a canonical `tvg-id` that is exactly an
/// IMDb id counts: a channel id or a bare number never does.
pub fn offer_imdb_id(tvg_id: Option<&str>) -> Option<String> {
    offer_imdb_number(tvg_id).map(|number| format!("tt{number:07}"))
}

fn offer_imdb_number(tvg_id: Option<&str>) -> Option<u64> {
    let canonical = canonical_tvg_id(tvg_id)?;
    let digits = canonical.strip_prefix("tt")?;
    if !(7..=10).contains(&digits.len()) {
        return None;
    }
    imdb_digits(digits)
}

/// A stored IMDb id of a local title, with or without `tt`, as a number, so
/// zero padding does not make two spellings differ.
fn local_imdb_number(imdb_id: Option<&str>) -> Option<u64> {
    let trimmed = imdb_id?.trim();
    let digits = trimmed
        .strip_prefix("tt")
        .or_else(|| trimmed.strip_prefix("TT"))
        .unwrap_or(trimmed);
    if !(1..=10).contains(&digits.len()) {
        return None;
    }
    imdb_digits(digits)
}

fn imdb_digits(digits: &str) -> Option<u64> {
    if !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse::<u64>().ok().filter(|number| *number > 0)
}

/// Compares one offer with the local facts gathered for it.
pub fn compare(
    offer: &CompareOffer<'_>,
    facts: &LocalFacts,
    decision: Option<OfferDecision<'_>>,
    policy: &ComparePolicy,
) -> MatchOutcome {
    let assessment = assess(offer, facts, policy);
    let applied = decision.map(OfferDecision::kind);
    let mut outcome = match decision {
        Some(OfferDecision::Accept {
            title_id,
            episode_id,
        }) => accepted(offer, facts, title_id, episode_id, assessment.candidates),
        Some(OfferDecision::Reject) => Verdict {
            verdict: MatchVerdict::NotInCatalog,
            reason_code: None,
            confidence: MAX_CONFIDENCE,
            target: None,
            candidates: assessment.candidates,
        },
        Some(OfferDecision::Ignore) | None => assessment.into_verdict(offer),
    }
    .into_outcome(applied);
    outcome.in_review = outcome.verdict == MatchVerdict::Uncertain && applied.is_none();
    outcome.in_plan = matches!(
        outcome.verdict,
        MatchVerdict::Missing | MatchVerdict::VersionDiffers
    ) && !matches!(
        applied,
        Some(ReviewDecision::Reject | ReviewDecision::Ignore)
    );
    outcome
}

/// The target a verdict points at.
struct Target<'f> {
    title: &'f LocalTitle,
    episode_id: Option<&'f str>,
}

/// A verdict before the decision flags are set.
struct Verdict<'f> {
    verdict: MatchVerdict,
    reason_code: Option<&'static str>,
    confidence: i64,
    target: Option<Target<'f>>,
    candidates: Vec<MatchCandidate>,
}

impl Verdict<'_> {
    fn uncertain(reason: &'static str, confidence: i64, candidates: Vec<MatchCandidate>) -> Self {
        Self {
            verdict: MatchVerdict::Uncertain,
            reason_code: Some(reason),
            confidence,
            target: None,
            candidates,
        }
    }

    fn into_outcome(self, decision: Option<ReviewDecision>) -> MatchOutcome {
        let (target_title_id, target_episode_id, target_facet) = match self.target {
            Some(target) => (
                Some(target.title.title_id.clone()),
                target.episode_id.map(str::to_owned),
                Some(target.title.facet.clone()),
            ),
            None => (None, None, None),
        };
        MatchOutcome {
            verdict: self.verdict,
            reason_code: self.reason_code,
            confidence: self.confidence.clamp(0, MAX_CONFIDENCE),
            target_title_id,
            target_episode_id,
            target_facet,
            candidates: self.candidates,
            decision,
            in_plan: false,
            in_review: false,
        }
    }
}

/// What the heuristic found before it chose a verdict.
struct Assessment<'f> {
    /// The offer's kind is unknown.
    kind_unknown: bool,
    /// Some local title has the offer's lookup form or its IMDb id.
    any_title: bool,
    /// Distinct titles under the offer's lookup form.
    titles_under_form: usize,
    /// Surviving candidates, by score and then by title id, with their
    /// episode for an episode offer.
    scored: Vec<Scored<'f>>,
    /// The kept candidates, the first `max_candidates` of `scored`.
    candidates: Vec<MatchCandidate>,
    policy: ComparePolicy,
}

struct Scored<'f> {
    title: &'f LocalTitle,
    score: i64,
    evidence: &'static str,
    episode: Option<&'f LocalEpisode>,
}

fn assess<'f>(
    offer: &CompareOffer<'_>,
    facts: &'f LocalFacts,
    policy: &ComparePolicy,
) -> Assessment<'f> {
    let offer_imdb = offer_imdb_number(offer.tvg_id);
    let mut titles: Vec<&LocalTitle> = facts.titles.iter().collect();
    titles.sort_by(|a, b| a.title_id.as_str().cmp(b.title_id.as_str()));
    titles.dedup_by(|a, b| a.title_id == b.title_id);

    let mut any_title = false;
    let mut titles_under_form = 0;
    let mut scored = Vec::new();
    for title in titles {
        let same_form = title.lookup_form == offer.title_normalized;
        let title_imdb = local_imdb_number(title.imdb_id.as_deref());
        let same_imdb = offer_imdb.is_some() && offer_imdb == title_imdb;
        if !same_form && !same_imdb {
            continue;
        }
        any_title = true;
        if same_form {
            titles_under_form += 1;
        }
        if offer.kind == OfferKind::Unknown || conflicts(offer, title, offer_imdb, title_imdb) {
            continue;
        }
        if let Some(entry) = score(offer, title, same_form, same_imdb, &policy.scores) {
            scored.push(entry);
        }
    }
    scored.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| a.title.title_id.cmp(&b.title.title_id))
    });
    let candidates = scored
        .iter()
        .take(policy.max_candidates.min(MAX_CANDIDATES))
        .map(|entry| MatchCandidate {
            title_id: entry.title.title_id.clone(),
            score: entry.score,
            reason: entry.evidence.to_owned(),
        })
        .collect();
    Assessment {
        kind_unknown: offer.kind == OfferKind::Unknown,
        any_title,
        titles_under_form,
        scored,
        candidates,
        policy: *policy,
    }
}

/// A hard conflict drops the title: years two or more apart, a title kind
/// that does not fit the offer or its own facet, or a different IMDb id.
fn conflicts(
    offer: &CompareOffer<'_>,
    title: &LocalTitle,
    offer_imdb: Option<u64>,
    title_imdb: Option<u64>,
) -> bool {
    let years_apart = matches!(
        (offer.year, title.year),
        (Some(a), Some(b)) if a.abs_diff(b) >= 2
    );
    let imdb_differs = matches!((offer_imdb, title_imdb), (Some(a), Some(b)) if a != b);
    years_apart || imdb_differs || !fits(offer.kind, title)
}

fn fits(kind: OfferKind, title: &LocalTitle) -> bool {
    let kind_fits_facet = matches!(
        (&title.facet, title.kind),
        (MediaFacet::Movie, LocalTitleKind::Movie)
            | (MediaFacet::Series, LocalTitleKind::Series)
            | (MediaFacet::Anime, _)
    );
    let kind_fits_offer = matches!(
        (kind, title.kind),
        (OfferKind::Movie, LocalTitleKind::Movie) | (OfferKind::Episode, LocalTitleKind::Series)
    );
    kind_fits_facet && kind_fits_offer
}

fn score<'f>(
    offer: &CompareOffer<'_>,
    title: &'f LocalTitle,
    same_form: bool,
    same_imdb: bool,
    scores: &EvidenceScores,
) -> Option<Scored<'f>> {
    let entry = |score: i64, evidence: &'static str, episode: Option<&'f LocalEpisode>| Scored {
        title,
        score,
        evidence,
        episode,
    };
    match offer.kind {
        OfferKind::Movie if same_imdb => Some(entry(scores.imdb, evidence::IMDB, None)),
        OfferKind::Movie if same_form => Some(match (offer.year, title.year) {
            (Some(a), Some(b)) if a == b => entry(scores.title_year, evidence::TITLE_YEAR, None),
            (Some(_), Some(_)) => entry(
                scores.title_year_adjacent,
                evidence::TITLE_YEAR_ADJACENT,
                None,
            ),
            _ => entry(
                scores.title_year_missing,
                evidence::TITLE_YEAR_MISSING,
                None,
            ),
        }),
        OfferKind::Episode if same_form => Some(
            match episode_by_number(title, offer.season_number, offer.episode_number) {
                Some(episode) => entry(
                    scores.series_episode,
                    evidence::SERIES_EPISODE,
                    Some(episode),
                ),
                None => entry(0, evidence::SERIES_WITHOUT_EPISODE, None),
            },
        ),
        // An episode is never matched by IMDb, and an unknown kind is never
        // scored.
        _ => None,
    }
}

/// The one episode of `title` with the season and episode numbers; none when
/// a number is missing or the facts hold no such episode or more than one.
fn episode_by_number(
    title: &LocalTitle,
    season: Option<i64>,
    episode: Option<i64>,
) -> Option<&LocalEpisode> {
    let (season, episode) = (season?, episode?);
    let mut found = title
        .episodes
        .iter()
        .filter(|e| e.season_number == season && e.episode_number == episode);
    let first = found.next()?;
    found.next().is_none().then_some(first)
}

/// The episode of `title` with `episode_id`, when the facts hold it once.
fn episode_by_id<'f>(title: &'f LocalTitle, episode_id: &str) -> Option<&'f LocalEpisode> {
    let mut found = title.episodes.iter().filter(|e| e.episode_id == episode_id);
    let first = found.next()?;
    found.next().is_none().then_some(first)
}

impl<'f> Assessment<'f> {
    fn best_score(&self) -> i64 {
        self.scored.first().map_or(0, |entry| entry.score)
    }

    fn into_verdict(self, offer: &CompareOffer<'_>) -> Verdict<'f> {
        if self.kind_unknown {
            return Verdict::uncertain(refusal::COMPARE_KIND_UNKNOWN, 0, self.candidates);
        }
        if !self.any_title {
            return Verdict {
                verdict: MatchVerdict::NotInCatalog,
                reason_code: None,
                confidence: 0,
                target: None,
                candidates: self.candidates,
            };
        }
        let best = self.best_score();
        if self.titles_under_form >= self.policy.too_many_titles {
            return Verdict::uncertain(refusal::COMPARE_TOO_MANY_CANDIDATES, best, self.candidates);
        }
        let Some(top) = self.scored.first() else {
            // Titles exist under the form or the IMDb id, and every one was
            // dropped by a hard conflict or carries no evidence.
            return Verdict::uncertain(refusal::COMPARE_LOW_CONFIDENCE, 0, self.candidates);
        };
        if offer.kind == OfferKind::Episode {
            if self.scored.len() > 1 {
                return Verdict::uncertain(refusal::COMPARE_AMBIGUOUS, best, self.candidates);
            }
            let Some(episode) = top.episode else {
                return Verdict::uncertain(refusal::COMPARE_EPISODE_UNKNOWN, best, self.candidates);
            };
            if top.score < self.policy.auto_target_min_score {
                return Verdict::uncertain(refusal::COMPARE_LOW_CONFIDENCE, best, self.candidates);
            }
            return possessed(
                Target {
                    title: top.title,
                    episode_id: Some(&episode.episode_id),
                },
                episode.possession,
                offer.resolution,
                top.score,
                self.candidates,
            );
        }
        if top.score < self.policy.auto_target_min_score {
            return Verdict::uncertain(refusal::COMPARE_LOW_CONFIDENCE, best, self.candidates);
        }
        if let Some(second) = self.scored.get(1)
            && top.score - second.score < self.policy.auto_target_min_lead
        {
            return Verdict::uncertain(refusal::COMPARE_AMBIGUOUS, best, self.candidates);
        }
        possessed(
            Target {
                title: top.title,
                episode_id: None,
            },
            top.title.possession,
            offer.resolution,
            top.score,
            self.candidates,
        )
    }
}

/// The verdict of an `accept`: the decided title, confidence 100.
fn accepted<'f>(
    offer: &CompareOffer<'_>,
    facts: &'f LocalFacts,
    title_id: &str,
    episode_id: Option<&str>,
    candidates: Vec<MatchCandidate>,
) -> Verdict<'f> {
    let mut matching = facts
        .titles
        .iter()
        .filter(|title| title.title_id == title_id);
    let (Some(title), None) = (matching.next(), matching.next()) else {
        return Verdict::uncertain(refusal::COMPARE_TARGET_REMOVED, 0, candidates);
    };
    let episode = match episode_id {
        Some(episode_id) => match episode_by_id(title, episode_id) {
            Some(episode) => Some(episode),
            None => return Verdict::uncertain(refusal::COMPARE_TARGET_REMOVED, 0, candidates),
        },
        None if title.kind == LocalTitleKind::Movie => None,
        None => match episode_by_number(title, offer.season_number, offer.episode_number) {
            Some(episode) => Some(episode),
            None => {
                return Verdict {
                    verdict: MatchVerdict::Uncertain,
                    reason_code: Some(refusal::COMPARE_EPISODE_UNKNOWN),
                    confidence: MAX_CONFIDENCE,
                    target: Some(Target {
                        title,
                        episode_id: None,
                    }),
                    candidates,
                };
            }
        },
    };
    let possession = episode.map_or(title.possession, |episode| episode.possession);
    possessed(
        Target {
            title,
            episode_id: episode.map(|episode| episode.episode_id.as_str()),
        },
        possession,
        offer.resolution,
        MAX_CONFIDENCE,
        candidates,
    )
}

/// The verdict of a single target from what the catalog holds for it now.
/// `missing` only on the asserted fact; an unknown one is `uncertain`.
fn possessed(
    target: Target<'_>,
    possession: Possession,
    offer_resolution: Option<Resolution>,
    confidence: i64,
    candidates: Vec<MatchCandidate>,
) -> Verdict<'_> {
    let verdict = match possession {
        Possession::Unknown => MatchVerdict::Uncertain,
        Possession::NoLinkedFile => MatchVerdict::Missing,
        Possession::Linked { max_video_height } => match (offer_resolution, max_video_height) {
            (Some(resolution), Some(height)) if resolution.height() > height => {
                MatchVerdict::VersionDiffers
            }
            _ => MatchVerdict::Owned,
        },
    };
    Verdict {
        verdict,
        reason_code: None,
        confidence,
        target: Some(target),
        candidates,
    }
}

#[cfg(test)]
#[path = "compare_tests.rs"]
mod tests;
