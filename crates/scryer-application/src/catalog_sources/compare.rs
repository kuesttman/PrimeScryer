//! Compare: one offer + the local catalog facts gathered for it + the
//! operator's decision on its key → one comparison row. Pure, with no I/O,
//! clock or randomness, so every verdict and every branch of the decision
//! precedence is a unit test over synthetic facts. Policy
//! `catalog-compare-v3`, `docs/primescryer/DOMAIN-MODEL.md` sections 8.1 and
//! 12 (amendment 3.4) and ADR 0003; the model is `evaluate` in Lists.
//!
//! Precedence, first match wins:
//!
//! 1. `accept` → the decided title is the target with confidence 100, and the
//!    kind of that title, not the offer's, picks the branch: a film reads the
//!    film's possession, a series reads the decided episode or, without one,
//!    the offer's season and episode. A target that is gone is `uncertain`
//!    with [`refusal::COMPARE_TARGET_REMOVED`];
//! 2. `reject` → `not_in_catalog`;
//! 3. otherwise the heuristic. `ignore` keeps its verdict.
//!
//! The heuristic, in order:
//!
//! 1. candidates are scored by the evidence table; a hard conflict (year two
//!    or more apart, a title kind that does not fit the offer or its facet,
//!    for a film a different IMDb id) drops the title. The IMDb id never
//!    takes part in an episode or unknown-kind offer. The best five surviving
//!    candidates are kept in stable `(score DESC, title_id ASC)` order;
//! 2. `kind = unknown` → `uncertain` ([`refusal::COMPARE_KIND_UNKNOWN`]),
//!    keeping any surviving candidates under the lookup form; without
//!    candidates it stays out of the review queue because absence cannot be
//!    asserted;
//! 3. no local title under the offer's lookup form, and, for a film, none
//!    with the IMDb id of its `tvg-id` → `not_in_catalog`;
//! 4. six or more titles under the form, or, for a film, with the IMDb id,
//!    as the collector counted them → `uncertain`
//!    ([`refusal::COMPARE_TOO_MANY_CANDIDATES`]), keeping up to the five best
//!    surviving candidates in stable order so the operator can choose;
//! 5. no surviving candidate after hard conflicts → `not_in_catalog`;
//! 6. a film needs a best score of 95 or more, 5 above the second, and no
//!    other local title with the offer's IMDb id; an episode needs exactly
//!    one series under the form, and that series must have the episode;
//! 7. the target's possession gives `owned`, `version_differs` or `missing`.
//!    `missing` is only ever the asserted fact "no linked file now"; a fact
//!    the collector could not assert is `uncertain`
//!    ([`refusal::COMPARE_POSSESSION_UNKNOWN`]).
//!
//! `in_review` is set only for `uncertain` with no decision and at least one
//! persisted candidate, and `in_plan` only for `missing` or `version_differs`
//! with no `reject` or `ignore`. The facet does not enter `in_plan`: the plan
//! filters it when it reads.
//!
//! Cost per offer is proportional to the titles in [`LocalFacts`] (at most
//! six under the form, six with the IMDb id and an accepted target). Nothing
//! here iterates a hash map, and the output does not depend on the order of
//! the facts.

use std::fmt;

use chrono::{DateTime, Utc};
use scryer_domain::MediaFacet;

use super::domain::{
    CatalogMatch, CatalogOffer, CatalogReviewDecision, DomainViolation, MAX_CANDIDATES,
    MAX_CONFIDENCE, MatchCandidate, MatchVerdict, OfferKind, Resolution, ReviewDecision,
};
use super::key::canonical_tvg_id;
use super::refusal;

/// Version of the current comparison policy, stored on every row and snapshot.
pub const POLICY_VERSION: &str = "catalog-compare-v3";

/// Distinct titles the collector counts per lookup form and per IMDb id; a
/// count this high makes the offer `uncertain`.
pub const TITLES_PER_KEY_CAP: usize = 6;

/// A score or threshold from 0 to 100, checked where it is built.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Score(u8);

impl Score {
    const fn new(value: u8) -> Self {
        assert!(value <= 100, "a score is at most 100");
        Self(value)
    }

    fn get(self) -> i64 {
        i64::from(self.0)
    }
}

/// The numbers of a comparison policy. Outside this module only
/// [`CATALOG_COMPARE_V3`] (current), [`CATALOG_COMPARE_V2`] and [`CATALOG_COMPARE_V1`]
/// exist.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ComparePolicy {
    version: &'static str,
    tmdb_release_fallback: bool,
    /// Film: the IMDb id of the `tvg-id` is the title's.
    imdb: Score,
    /// Film: same lookup form and same year.
    title_year: Score,
    /// Film: same lookup form, the year missing on at least one side.
    title_year_missing: Score,
    /// Film: same lookup form, years one apart.
    title_year_adjacent: Score,
    /// Episode: the only series under the form, and it has the episode.
    series_episode: Score,
    /// Episode: one of several series under the form, and it has the episode.
    series_episode_shared: Score,
    /// Lowest best score that makes an automatic target.
    auto_target_min_score: Score,
    /// Smallest lead of the best score over the second for an automatic
    /// target.
    auto_target_min_lead: Score,
    /// Most candidates kept on a row; never more than [`MAX_CANDIDATES`].
    max_candidates: usize,
    /// Titles under one form or with one IMDb id that make the offer
    /// `uncertain`.
    too_many_titles: usize,
}

impl ComparePolicy {
    /// Stored on every row the policy computes.
    pub const fn version(&self) -> &'static str {
        self.version
    }

    /// Score for a film matching the offer's IMDb id.
    pub fn imdb_score(&self) -> i64 {
        self.imdb.get()
    }

    /// Score for a film with the same lookup form and exact year.
    pub fn title_year_score(&self) -> i64 {
        self.title_year.get()
    }

    /// Score for a film with the same lookup form and year absent on either side.
    pub fn title_year_missing_score(&self) -> i64 {
        self.title_year_missing.get()
    }

    /// Score for a film with the same lookup form and years one apart.
    pub fn title_year_adjacent_score(&self) -> i64 {
        self.title_year_adjacent.get()
    }

    /// Score for a series matching the offer's episode.
    pub fn series_episode_score(&self) -> i64 {
        self.series_episode.get()
    }
}

/// Policy `catalog-compare-v1` (superseded by [`CATALOG_COMPARE_V2`]).
pub const CATALOG_COMPARE_V1: ComparePolicy = ComparePolicy {
    version: "catalog-compare-v1",
    tmdb_release_fallback: false,
    imdb: Score::new(100),
    title_year: Score::new(95),
    title_year_missing: Score::new(85),
    title_year_adjacent: Score::new(80),
    series_episode: Score::new(95),
    series_episode_shared: Score::new(80),
    auto_target_min_score: Score::new(95),
    auto_target_min_lead: Score::new(5),
    max_candidates: MAX_CANDIDATES,
    too_many_titles: TITLES_PER_KEY_CAP,
};

/// Policy `catalog-compare-v2` (superseded by [`CATALOG_COMPARE_V3`]).
pub const CATALOG_COMPARE_V2: ComparePolicy = ComparePolicy {
    version: "catalog-compare-v2",
    ..CATALOG_COMPARE_V1
};

/// Current policy, with TMDB release numbering as a fallback for episodes.
pub const CATALOG_COMPARE_V3: ComparePolicy = ComparePolicy {
    version: POLICY_VERSION,
    tmdb_release_fallback: true,
    ..CATALOG_COMPARE_V2
};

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

/// The IMDb id an offer's `tvg-id` names, and the keys that find it.
///
/// This is the one identity rule for IMDb ids, shared by the collector and
/// the comparison: the collector looks titles up by exactly
/// [`lookup_keys`](Self::lookup_keys) and classifies each title's stored id
/// with [`relation`](Self::relation).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImdbKeys {
    prefixed: String,
    bare: String,
}

impl ImdbKeys {
    /// The keys of an offer whose canonical `tvg-id` is exactly `tt` and 7
    /// to 10 digits; `None` for anything else, a channel id or a bare number
    /// included.
    pub fn from_tvg_id(tvg_id: Option<&str>) -> Option<Self> {
        let prefixed = canonical_tvg_id(tvg_id)?;
        let digits = prefixed.strip_prefix("tt")?;
        let valid = (7..=10).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit());
        if !valid {
            return None;
        }
        let bare = digits.to_owned();
        Some(Self { prefixed, bare })
    }

    /// The lookup keys, lowercase: the id with `tt` as the offer wrote it,
    /// and the same digits without the prefix. Zeros are kept.
    pub fn lookup_keys(&self) -> [&str; 2] {
        [&self.prefixed, &self.bare]
    }

    /// How a title's stored IMDb id relates to the offer's: lowercased and
    /// equal to one of the lookup keys or not, as the indexed
    /// `LOWER(external_id) IN (keys)` lookup reads it. Spaces are not
    /// trimmed, so a stored value with a trailing space or tab matches on
    /// neither side. A value of only whitespace carries no id.
    pub fn relation(&self, stored: Option<&str>) -> ImdbRelation {
        let Some(stored) = stored else {
            return ImdbRelation::Absent;
        };
        let stored = stored.to_ascii_lowercase();
        if stored.trim().is_empty() {
            ImdbRelation::Absent
        } else if stored == self.prefixed || stored == self.bare {
            ImdbRelation::Same
        } else {
            ImdbRelation::Different
        }
    }
}

/// How a local title's IMDb id relates to the offer's.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ImdbRelation {
    /// The title or the offer has no IMDb id.
    #[default]
    Absent,
    /// Same id.
    Same,
    /// Both have one, and they differ.
    Different,
}

/// The resolution class of a file from its frame size, as the upstream
/// labels it (`media::release_labels::quality_from_video_dimensions`, by
/// width or height, so a 1920x800 film is 1080p). The upstream's 1440p
/// folds into 1080p and 4320p into 2160p: no offer class lies between
/// them, so every comparison with an offer stays the same.
pub fn resolution_class(width: Option<i32>, height: Option<i32>) -> Option<Resolution> {
    // The labels are the upstream's own closed set, not text from outside.
    match crate::media::release_labels::quality_from_video_dimensions(width, height)? {
        "4320p" | "2160p" => Some(Resolution::P2160),
        "1440p" | "1080p" => Some(Resolution::P1080),
        "720p" => Some(Resolution::P720),
        "576p" => Some(Resolution::P576),
        "480p" => Some(Resolution::P480),
        _ => None,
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
    /// The collector could not assert the fact. Never read as missing.
    #[default]
    Unknown,
    /// Asserted: no file is linked now (film: no `media_files` row with the
    /// title; episode: no `file_episode_map` row with the episode).
    NoLinkedFile,
    /// At least one file is linked now.
    Linked {
        /// Highest resolution class among the linked files
        /// ([`resolution_class`]), when any is known.
        max_resolution: Option<Resolution>,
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
    /// The offer's release pair when a TMDB bridge resolved it to this episode.
    pub release_numbers: Option<(i64, i64)>,
    /// Linked files now.
    pub possession: Possession,
}

/// One local title gathered for the offer. A title found under the form and
/// by the IMDb id is one entry with both facts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalTitle {
    /// Title id.
    pub title_id: String,
    /// Facet.
    pub facet: MediaFacet,
    /// Film or series.
    pub kind: LocalTitleKind,
    /// The catalog found the title under the offer's lookup form (any facet).
    pub under_form: bool,
    /// The title's IMDb id against the offer's ([`ImdbKeys::relation`]).
    pub imdb: ImdbRelation,
    /// Year.
    pub year: Option<i64>,
    /// Linked files of a film now. Not read for a series.
    pub possession: Possession,
    /// Episodes of a series the collector gathered for this offer: the one
    /// with the offer's season and episode, when it exists, and the episode
    /// an `accept` names. An episode left out does not exist.
    pub episodes: Vec<LocalEpisode>,
}

/// Why [`LocalFacts::new`] refused the facts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalFactsError {
    /// Two entries carry the same title id.
    DuplicateTitle {
        /// The repeated id.
        title_id: String,
    },
    /// Below the cap, the titles marked under the form are not the ones
    /// counted.
    UnderFormCountMismatch {
        /// Titles marked `under_form`.
        listed: usize,
        /// The collector's count.
        counted: usize,
    },
    /// Below the cap, the titles with the offer's IMDb id are not the ones
    /// counted.
    ImdbCountMismatch {
        /// Titles with [`ImdbRelation::Same`].
        listed: usize,
        /// The collector's count.
        counted: usize,
    },
}

impl fmt::Display for LocalFactsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicateTitle { .. } => f.write_str("a local title is listed twice"),
            Self::UnderFormCountMismatch { listed, counted } => write!(
                f,
                "{listed} titles are marked under the form, but {counted} were counted"
            ),
            Self::ImdbCountMismatch { listed, counted } => write!(
                f,
                "{listed} titles have the IMDb id, but {counted} were counted"
            ),
        }
    }
}

impl std::error::Error for LocalFactsError {}

/// The local catalog facts gathered for one offer, already in memory.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LocalFacts {
    titles: Vec<LocalTitle>,
    titles_under_form: usize,
    titles_with_imdb: usize,
}

impl LocalFacts {
    /// The facts of one offer.
    ///
    /// `titles` holds the titles under the offer's lookup form, the titles
    /// with its IMDb id and the target of an `accept`, each once.
    /// `titles_under_form` and `titles_with_imdb` are the collector's counts
    /// of distinct titles, cut at [`TITLES_PER_KEY_CAP`]; at the cap the
    /// offer is `uncertain` whatever the list holds. Below the cap the list
    /// must hold exactly the counted titles, so a partial read is refused
    /// instead of making a title look unique. An episode offer has no IMDb
    /// facts: its count is 0 and every relation [`ImdbRelation::Absent`].
    pub fn new(
        mut titles: Vec<LocalTitle>,
        titles_under_form: usize,
        titles_with_imdb: usize,
    ) -> Result<Self, LocalFactsError> {
        titles.sort_by(|a, b| a.title_id.as_str().cmp(b.title_id.as_str()));
        let repeated = titles.windows(2).find_map(|pair| match pair {
            [a, b] if a.title_id == b.title_id => Some(a.title_id.clone()),
            _ => None,
        });
        if let Some(title_id) = repeated {
            return Err(LocalFactsError::DuplicateTitle { title_id });
        }
        let listed = titles.iter().filter(|title| title.under_form).count();
        if titles_under_form < TITLES_PER_KEY_CAP && listed != titles_under_form {
            return Err(LocalFactsError::UnderFormCountMismatch {
                listed,
                counted: titles_under_form,
            });
        }
        let listed = titles
            .iter()
            .filter(|title| title.imdb == ImdbRelation::Same)
            .count();
        if titles_with_imdb < TITLES_PER_KEY_CAP && listed != titles_with_imdb {
            return Err(LocalFactsError::ImdbCountMismatch {
                listed,
                counted: titles_with_imdb,
            });
        }
        Ok(Self {
            titles,
            titles_under_form,
            titles_with_imdb,
        })
    }

    /// The titles, by title id.
    pub fn titles(&self) -> &[LocalTitle] {
        &self.titles
    }

    /// Distinct titles under the lookup form, as counted.
    pub fn titles_under_form(&self) -> usize {
        self.titles_under_form
    }

    /// Distinct titles with the offer's IMDb id, as counted.
    pub fn titles_with_imdb(&self) -> usize {
        self.titles_with_imdb
    }

    fn title(&self, title_id: &str) -> Option<&LocalTitle> {
        self.titles.iter().find(|title| title.title_id == title_id)
    }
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
    /// The decision of a stored row. A row the write boundary would refuse,
    /// such as an `accept` without a target, is an error, never "no
    /// decision".
    pub fn from_row(row: &'a CatalogReviewDecision) -> Result<Self, DomainViolation> {
        row.validate()?;
        match row.decision {
            ReviewDecision::Accept => row
                .target_title_id
                .as_deref()
                .map(|title_id| Self::Accept {
                    title_id,
                    episode_id: row.target_episode_id.as_deref(),
                })
                .ok_or(DomainViolation::Invariant {
                    rule: "accept_requires_target",
                }),
            ReviewDecision::Reject => Ok(Self::Reject),
            ReviewDecision::Ignore => Ok(Self::Ignore),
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
    /// Target episode of a series target.
    pub target_episode_id: Option<String>,
    /// Facet of the target title.
    pub target_facet: Option<MediaFacet>,
    /// Up to five candidates, by score and then by title id, each with one
    /// of [`refusal::EVIDENCE`].
    pub candidates: Vec<MatchCandidate>,
    /// The decision the comparison applied.
    pub decision: Option<ReviewDecision>,
    /// In the acquisition plan.
    pub in_plan: bool,
    /// In the review queue.
    pub in_review: bool,
}

impl MatchOutcome {
    /// The comparison row of `offer` for round `comparison_run`, checked by
    /// [`CatalogMatch::validate`].
    pub fn into_row(
        self,
        offer: &CatalogOffer,
        comparison_run: i64,
        policy: &ComparePolicy,
        computed_at: DateTime<Utc>,
    ) -> Result<CatalogMatch, DomainViolation> {
        let row = CatalogMatch {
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
        };
        row.validate()?;
        Ok(row)
    }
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
        }) => accepted(
            offer,
            facts,
            title_id,
            episode_id,
            assessment.candidates,
            policy,
        ),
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
    outcome.in_review = outcome.verdict == MatchVerdict::Uncertain
        && applied.is_none()
        && !outcome.candidates.is_empty();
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
    /// Some local title is under the form or, for a film, has the IMDb id.
    any_title: bool,
    /// A count reached the cap.
    saturated: bool,
    /// Surviving candidates, by score and then by title id.
    scored: Vec<Scored<'f>>,
    /// The kept candidates, the first `max_candidates` of `scored`.
    candidates: Vec<MatchCandidate>,
    /// Film offer: every listed title with the offer's IMDb id, kept or
    /// dropped.
    imdb_titles: Vec<&'f str>,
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
    let film = offer.kind == OfferKind::Movie;
    let titles_with_imdb = if film { facts.titles_with_imdb } else { 0 };
    let any_title = facts.titles_under_form > 0 || titles_with_imdb > 0;
    let saturated = facts.titles_under_form >= policy.too_many_titles
        || titles_with_imdb >= policy.too_many_titles;

    let mut scored = Vec::new();
    let mut imdb_titles = Vec::new();
    for title in facts.titles() {
        let same_imdb = film && title.imdb == ImdbRelation::Same;
        if same_imdb {
            imdb_titles.push(title.title_id.as_str());
        }
        if !title.under_form && !same_imdb {
            continue;
        }
        if conflicts(offer, title) {
            continue;
        }
        if let Some(entry) = score(offer, title, same_imdb, policy) {
            scored.push(entry);
        }
    }
    if offer.kind == OfferKind::Episode && scored.len() > 1 {
        for entry in &mut scored {
            if entry.episode.is_some() {
                entry.score = policy.series_episode_shared.get();
            }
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
        any_title,
        saturated,
        scored,
        candidates,
        imdb_titles,
        policy: *policy,
    }
}

/// Whether `title` is an anime title whose kind could not be told from the
/// local catalog (no episodes and no typed external id). Such a title is held
/// as a film with unknown possession, and is not a hard kind conflict against
/// an episode offer.
fn is_anime_shape_unknown(title: &LocalTitle) -> bool {
    title.facet == MediaFacet::Anime
        && title.kind == LocalTitleKind::Movie
        && title.possession == Possession::Unknown
}

/// A hard conflict drops the title: years two or more apart, a title kind
/// that does not fit the offer or its own facet, or, for a film, a different
/// IMDb id.
fn conflicts(offer: &CompareOffer<'_>, title: &LocalTitle) -> bool {
    let years_apart = matches!(
        (offer.year, title.year),
        (Some(a), Some(b)) if a.abs_diff(b) >= 2
    );
    let imdb_differs = offer.kind == OfferKind::Movie && title.imdb == ImdbRelation::Different;
    years_apart || imdb_differs || !fits(offer, title)
}

fn fits(offer: &CompareOffer<'_>, title: &LocalTitle) -> bool {
    let kind_fits_facet = matches!(
        (&title.facet, title.kind),
        (MediaFacet::Movie, LocalTitleKind::Movie)
            | (MediaFacet::Series, LocalTitleKind::Series)
            | (MediaFacet::Anime, _)
    );
    let kind_fits_offer = match (offer.kind, title.kind) {
        (OfferKind::Movie, LocalTitleKind::Movie) => true,
        (OfferKind::Episode, LocalTitleKind::Series) => true,
        (OfferKind::Episode, LocalTitleKind::Movie) if is_anime_shape_unknown(title) => true,
        (OfferKind::Unknown, LocalTitleKind::Movie) => true,
        // Accepting a series title without naming an episode can only settle
        // when the offer itself carries both season and episode numbers.
        (OfferKind::Unknown, LocalTitleKind::Series) => {
            offer.season_number.is_some() && offer.episode_number.is_some()
        }
        _ => false,
    };
    kind_fits_facet && kind_fits_offer
}

fn score<'f>(
    offer: &CompareOffer<'_>,
    title: &'f LocalTitle,
    same_imdb: bool,
    policy: &ComparePolicy,
) -> Option<Scored<'f>> {
    let entry = |score: Score, evidence: &'static str, episode: Option<&'f LocalEpisode>| Scored {
        title,
        score: score.get(),
        evidence,
        episode,
    };
    match offer.kind {
        OfferKind::Movie if same_imdb => Some(entry(policy.imdb, refusal::EVIDENCE_IMDB, None)),
        OfferKind::Movie | OfferKind::Unknown if title.under_form => {
            Some(match (offer.year, title.year) {
                (Some(a), Some(b)) if a == b => {
                    entry(policy.title_year, refusal::EVIDENCE_TITLE_YEAR, None)
                }
                (Some(_), Some(_)) => entry(
                    policy.title_year_adjacent,
                    refusal::EVIDENCE_TITLE_YEAR_ADJACENT,
                    None,
                ),
                _ => entry(
                    policy.title_year_missing,
                    refusal::EVIDENCE_TITLE_YEAR_MISSING,
                    None,
                ),
            })
        }
        OfferKind::Episode if title.under_form => Some(
            match episode_by_number(title, offer.season_number, offer.episode_number, policy) {
                Some(episode) => entry(
                    policy.series_episode,
                    refusal::EVIDENCE_SERIES_EPISODE,
                    Some(episode),
                ),
                None => entry(
                    Score::new(0),
                    refusal::EVIDENCE_SERIES_WITHOUT_EPISODE,
                    None,
                ),
            },
        ),
        _ => None,
    }
}

/// The one episode of `title` with the season and episode numbers; none when
/// a number is missing or the facts hold no such episode or more than one.
fn episode_by_number<'f>(
    title: &'f LocalTitle,
    season: Option<i64>,
    episode: Option<i64>,
    policy: &ComparePolicy,
) -> Option<&'f LocalEpisode> {
    let (season, episode) = (season?, episode?);
    let mut literal = title
        .episodes
        .iter()
        .filter(|e| e.season_number == season && e.episode_number == episode);
    if let Some(first) = literal.next() {
        return literal.next().is_none().then_some(first);
    }

    if !policy.tmdb_release_fallback {
        return None;
    }
    let mut translated = title
        .episodes
        .iter()
        .filter(|e| e.release_numbers == Some((season, episode)));
    let first = translated.next()?;
    translated.next().is_none().then_some(first)
}

/// The episode of `title` with `episode_id`, when the facts hold it once.
fn episode_by_id<'f>(title: &'f LocalTitle, episode_id: &str) -> Option<&'f LocalEpisode> {
    let mut found = title.episodes.iter().filter(|e| e.episode_id == episode_id);
    let first = found.next()?;
    found.next().is_none().then_some(first)
}

impl<'f> Assessment<'f> {
    fn into_verdict(self, offer: &CompareOffer<'_>) -> Verdict<'f> {
        if offer.kind == OfferKind::Unknown {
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
        let Some(top) = self.scored.first() else {
            // Titles exist under the form or with the IMDb id, and every one
            // was dropped by a hard conflict or carries no evidence — even
            // when six or more titles share the key, because the collector
            // already selected eligible candidates before capping.
            return Verdict {
                verdict: MatchVerdict::NotInCatalog,
                reason_code: None,
                confidence: 0,
                target: None,
                candidates: Vec::new(),
            };
        };
        if self.saturated {
            return Verdict::uncertain(refusal::COMPARE_TOO_MANY_CANDIDATES, 0, self.candidates);
        }
        let best = top.score;
        let min_score = self.policy.auto_target_min_score.get();
        if offer.kind == OfferKind::Episode {
            if self.scored.len() > 1 {
                return Verdict::uncertain(refusal::COMPARE_AMBIGUOUS, best, self.candidates);
            }
            let Some(episode) = top.episode else {
                return Verdict::uncertain(refusal::COMPARE_EPISODE_UNKNOWN, best, self.candidates);
            };
            if best < min_score {
                return Verdict::uncertain(refusal::COMPARE_LOW_CONFIDENCE, best, self.candidates);
            }
            return possessed(
                Target {
                    title: top.title,
                    episode_id: Some(&episode.episode_id),
                },
                episode.possession,
                offer.resolution,
                best,
                self.candidates,
            );
        }
        if best < min_score {
            return Verdict::uncertain(refusal::COMPARE_LOW_CONFIDENCE, best, self.candidates);
        }
        if let Some(second) = self.scored.get(1)
            && best - second.score < self.policy.auto_target_min_lead.get()
        {
            return Verdict::uncertain(refusal::COMPARE_AMBIGUOUS, best, self.candidates);
        }
        let winner = top.title.title_id.as_str();
        if self.imdb_titles.iter().any(|title_id| *title_id != winner) {
            // The offer's IMDb id names another local title.
            return Verdict::uncertain(refusal::COMPARE_LOW_CONFIDENCE, best, self.candidates);
        }
        possessed(
            Target {
                title: top.title,
                episode_id: None,
            },
            top.title.possession,
            offer.resolution,
            best,
            self.candidates,
        )
    }
}

/// The verdict of an `accept`: the decided title, confidence 100. The kind
/// of the decided title picks the branch, whatever the offer's kind.
fn accepted<'f>(
    offer: &CompareOffer<'_>,
    facts: &'f LocalFacts,
    title_id: &str,
    episode_id: Option<&str>,
    candidates: Vec<MatchCandidate>,
    policy: &ComparePolicy,
) -> Verdict<'f> {
    let Some(title) = facts.title(title_id) else {
        return Verdict::uncertain(refusal::COMPARE_TARGET_REMOVED, MAX_CONFIDENCE, candidates);
    };
    let episode = match (title.kind, episode_id) {
        (LocalTitleKind::Movie, None) => None,
        // A decided episode that is not an episode of the decided title is a
        // target that no longer exists as decided.
        (LocalTitleKind::Movie, Some(_)) => {
            return Verdict::uncertain(refusal::COMPARE_TARGET_REMOVED, MAX_CONFIDENCE, candidates);
        }
        (LocalTitleKind::Series, Some(episode_id)) => match episode_by_id(title, episode_id) {
            Some(episode) => Some(episode),
            None => {
                return Verdict::uncertain(
                    refusal::COMPARE_TARGET_REMOVED,
                    MAX_CONFIDENCE,
                    candidates,
                );
            }
        },
        (LocalTitleKind::Series, None) => {
            match episode_by_number(title, offer.season_number, offer.episode_number, policy) {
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
            }
        }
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
/// Resolutions are compared as classes; without one on either side the
/// target is `owned`.
fn possessed(
    target: Target<'_>,
    possession: Possession,
    offer_resolution: Option<Resolution>,
    confidence: i64,
    candidates: Vec<MatchCandidate>,
) -> Verdict<'_> {
    let (verdict, reason_code) = match possession {
        Possession::Unknown => (
            MatchVerdict::Uncertain,
            Some(refusal::COMPARE_POSSESSION_UNKNOWN),
        ),
        Possession::NoLinkedFile => (MatchVerdict::Missing, None),
        Possession::Linked { max_resolution } => match (offer_resolution, max_resolution) {
            (Some(offered), Some(held)) if offered.height() > held.height() => {
                (MatchVerdict::VersionDiffers, None)
            }
            _ => (MatchVerdict::Owned, None),
        },
    };
    Verdict {
        verdict,
        reason_code,
        confidence,
        target: Some(target),
        candidates,
    }
}

#[cfg(test)]
#[path = "compare_tests.rs"]
mod tests;
