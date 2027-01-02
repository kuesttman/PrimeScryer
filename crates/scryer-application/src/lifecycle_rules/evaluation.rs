//! Scheduled evaluation of stored lifecycle rules.
//!
//! # What this module may do
//!
//! Evaluate enabled rule sets on a schedule, reconcile durable lifecycle
//! candidates, honour exclusions, and record bounded per-rule evaluation runs.
//!
//! # What it must not do
//!
//! Mutate the media, its monitoring, or any external system. File tag
//! assignments are metadata reconciled in one batch during an acting fire.
//! The only candidate states evaluation writes are
//! [`LifecycleCandidateState::Observing`], [`LifecycleCandidateState::Canceled`],
//! and [`LifecycleCandidateState::Excluded`]. Execution writes the rest.
//!
//! # Fail-closed shape
//!
//! Every failure path holds rather than advances. An `unknown` decision, a
//! per-title evaluation error, and a matcher that no longer compiles all leave
//! the existing candidate exactly where it was; only a confirmed `no_match`
//! cancels one: a transient evaluation failure preserves membership and holds
//! the action.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use chrono::{DateTime, Duration, Utc};
use scryer_domain::{
    AppPermission, Id, LifecycleCandidate, LifecycleCandidateState, LifecycleEvaluationRun,
    LifecycleEvaluationRunStatus, LifecycleRuleExclusion, LifecycleRuleSet, Title, User,
};
use scryer_rules::lifecycle::{
    LifecycleOutcome, LifecyclePolicy, LifecycleRulesEngine, LifecycleRulesEvaluator,
    LifecycleSeriesMovieDoc,
};
use scryer_rules::lifecycle_actions::LifecycleFileTagCheck;
use serde::Serialize;
use tracing::{debug, warn};

use crate::jobs::JobRun;
use crate::lifecycle_rules::action_sequence::{ACTION_SEQUENCE_KIND, LifecycleActionSequence};
use crate::lifecycle_rules::cross_level::{LifecycleDecidedCandidate, LifecycleSubjectDecision};
use crate::lifecycle_rules::evaluation_run::LifecycleEvaluationFollow;
use crate::lifecycle_rules::facts::{
    LifecycleLibraryRef, LifecycleTitleClaims, LifecycleTitlePeople, LifecycleTitleWatch,
    LifecycleWatchContext, WatchSignalFreshness, build_subject_input,
    build_subject_input_with_episode_watch, narrow_subject_parts, nest_subject_input,
    unknown_reason, watch_signal_sweep_is_fresh,
};
use crate::lifecycle_rules::file_tags::FileTagPreviewStatus;
use crate::lifecycle_rules::poster_dates::LifecycleDeletionDateChanges;
use crate::lifecycle_rules::service::LifecycleRuleSetDetail;
use crate::lifecycle_rules::storage::{
    LifecycleStorageCapacityMemo, LifecycleStorageRead, LifecycleStorageRoots,
};
use crate::lifecycle_rules::subjects::{
    FilePresence, LifecycleListingInventories, LifecyclePassFilePresence,
    LifecycleTitleEpisodeInventory, rule_may_read_file_presence,
};
use crate::media_server_signals::SIGNAL_SYNC_PROVIDERS;
use crate::ports::{LifecycleCandidateQuery, LifecycleCandidateWrite};
use crate::settings::keys::{
    LIFECYCLE_GATE_DESTRUCTIVE_EFFECTS_KEY, LIFECYCLE_GATE_EVALUATION_KEY,
    LIFECYCLE_GATE_RESULT_DISPLAY_KEY, LIFECYCLE_GATE_REVERSIBLE_EFFECTS_KEY,
};
use crate::{AppError, AppResult, AppUseCase};

/// How many titles one batched media-file load covers. The evaluator is a
/// background job, not a latency path, so the chunk exists to bound peak memory
/// and query size rather than to go fast.
pub const LIFECYCLE_EVALUATION_TITLE_CHUNK: usize = 200;

/// Most candidate writes made in one transaction. A page of shows evaluated
/// by episode can decide thousands, and the database has one writer.
const LIFECYCLE_CANDIDATE_WRITE_BATCH: usize = 500;

/// One chunk's live candidates of a rule, read together.
#[derive(Default)]
struct LifecycleChunkLiveCandidates {
    /// The subject kinds whose read succeeded.
    read_kinds: HashSet<&'static str>,
    /// Each subject's live candidate per evaluation key, the highest match
    /// generation when a store holds more than one.
    by_subject: HashMap<(&'static str, String, String), LifecycleCandidate>,
    /// The evaluation keys each subject has a live candidate under.
    keys_by_subject: HashMap<(&'static str, String), Vec<String>>,
    /// Every live candidate the reads returned.
    found: Vec<LifecycleCandidate>,
}

impl LifecycleChunkLiveCandidates {
    /// The subject's live candidate for one evaluation as the chunk read it,
    /// or `None` when its kind could not be read.
    fn active_for(
        &self,
        subject: &super::subjects::LifecycleSubject,
        evaluation_key: &str,
    ) -> Option<Option<LifecycleCandidate>> {
        let kind = subject.kind.as_storage_str();
        self.read_kinds.contains(kind).then(|| {
            self.by_subject
                .get(&(kind, subject.id.clone(), evaluation_key.to_string()))
                .cloned()
        })
    }

    /// The subject's live candidates under every evaluation key but
    /// `evaluation_key`, or `None` when its kind could not be read.
    fn others_for(
        &self,
        subject: &super::subjects::LifecycleSubject,
        evaluation_key: &str,
    ) -> Option<Vec<LifecycleCandidate>> {
        let kind = subject.kind.as_storage_str();
        self.read_kinds.contains(kind).then(|| {
            self.keys_by_subject
                .get(&(kind, subject.id.clone()))
                .into_iter()
                .flatten()
                .filter(|key| key.as_str() != evaluation_key)
                .filter_map(|key| {
                    self.by_subject
                        .get(&(kind, subject.id.clone(), key.clone()))
                        .cloned()
                })
                .collect()
        })
    }
}

/// One chunk's finished memberships of the rule's current revision, read
/// together for its subjects.
#[derive(Default)]
struct LifecycleChunkCompletions {
    /// The subject kinds whose read succeeded.
    read_kinds: HashSet<&'static str>,
    by_subject:
        HashMap<(&'static str, String), Vec<scryer_domain::LifecycleSequenceTerminalMembership>>,
    /// Subjects whose memberships this pass released or moved since the
    /// read: they read their own again.
    changed: HashSet<(&'static str, String)>,
}

impl LifecycleChunkCompletions {
    /// The subject's memberships under `keys` as the chunk read them, or
    /// `None` when they must be read on their own.
    fn for_subject(
        &self,
        subject: &super::subjects::LifecycleSubject,
        keys: &[&str],
    ) -> Option<Vec<scryer_domain::LifecycleSequenceTerminalMembership>> {
        let key = (subject.kind.as_storage_str(), subject.id.clone());
        if !self.read_kinds.contains(key.0) || self.changed.contains(&key) {
            return None;
        }
        Some(
            self.by_subject
                .get(&key)
                .into_iter()
                .flatten()
                .filter(|membership| keys.contains(&membership.profile_slot.as_str()))
                .cloned()
                .collect(),
        )
    }

    fn mark_changed(&mut self, subject: &super::subjects::LifecycleSubject) {
        self.changed
            .insert((subject.kind.as_storage_str(), subject.id.clone()));
    }
}

/// One evaluation of a title, ready to reconcile: its subjects and, for a
/// rule that acts below the title, the title's own input.
struct PreparedLifecycleEvaluation {
    evaluation: super::profile_evaluations::LifecycleTitleEvaluation,
    /// Set on the whole-title evaluation of a rule that declares no
    /// whole-title action: it is evaluated only so its verdict can hold the
    /// title's quality profile evaluations, and writes nothing.
    observe: bool,
    subjects: Vec<super::subjects::LifecycleSubject>,
    title_input: Option<scryer_rules::lifecycle::LifecycleInput>,
}

/// The subjects, by kind and id, the whole-title evaluation of a title
/// decided this pass: matched or not. A subject it could not decide (unknown,
/// an error, or a held or unreadable candidate) is missing.
type LifecycleWholeTitleDecided = HashSet<(&'static str, String)>;

/// The part one evaluation of a title plays toward the whole-title verdict.
enum LifecycleWholeTitleRole<'a> {
    /// The single evaluation of a title with one quality profile.
    Single,
    /// The whole-title evaluation of a title that adds a quality profile,
    /// recording which subjects it decided. With `observe` set it writes
    /// nothing and counts nothing.
    Whole {
        observe: bool,
        decided: &'a mut LifecycleWholeTitleDecided,
    },
    /// A quality profile's evaluation of such a title. A subject the
    /// whole-title evaluation did not decide holds, as unknown holds.
    QualityProfile {
        whole_decided: &'a LifecycleWholeTitleDecided,
    },
}

/// Which evaluation of a title a page entry's decisions came from, for
/// pairing them with the title's other evaluations.
#[derive(Clone, Copy, PartialEq, Eq)]
enum LifecyclePageEntryKind {
    Single,
    Whole,
    QualityProfile,
}

/// One evaluation of one title, as the page's cross-level markers read it.
struct LifecyclePageEntry<'t> {
    title: &'t Title,
    kind: LifecyclePageEntryKind,
    /// Whether the title's decisions are paired at all.
    track: bool,
    decisions: Vec<LifecycleSubjectDecision>,
    incomplete: bool,
    dropped: HashSet<usize>,
}

/// What one candidate write of a page counts once it landed.
#[derive(Clone, Copy, PartialEq, Eq)]
enum LifecycleWriteEffect {
    /// A repeat match, counted when it was decided.
    Matched,
    /// A new candidate, held from the start when the subject's kept versions
    /// protect it.
    Created { protected: bool },
    /// A hold; only the first takes the date off the poster.
    Held { first: bool },
    /// The subject stopped matching.
    Canceled,
    /// The candidate belonged to an older revision of the rule.
    Superseded,
    /// An exclusion covers the subject.
    Excluded,
}

/// One candidate write waiting for its page to end.
struct LifecyclePageWrite {
    /// Index into [`LifecyclePageWrites::subjects`].
    subject: usize,
    effect: LifecycleWriteEffect,
    write: LifecycleCandidateWrite,
}

/// The evaluation of one subject that writes of a page belong to.
struct LifecyclePageSubject {
    /// The page entry of the title's evaluation.
    entry: usize,
    /// Where that entry holds what was decided for the subject.
    decision: Option<usize>,
    /// Already counted as failed.
    failed: bool,
}

/// The candidate writes one page of titles decided, in the order its subjects
/// were reconciled. They are made together once every subject of the page
/// was, and before any title's cross-level markers. Each remembers its
/// subject, so a write that fails still counts against that subject alone.
#[derive(Default)]
struct LifecyclePageWrites {
    subjects: Vec<LifecyclePageSubject>,
    writes: Vec<LifecyclePageWrite>,
}

impl LifecyclePageWrites {
    /// The writes that follow belong to a subject of the page entry `entry`.
    fn begin_subject(&mut self, entry: usize) {
        self.subjects.push(LifecyclePageSubject {
            entry,
            decision: None,
            failed: false,
        });
    }

    /// The current subject was reconciled; `decision` is where its decision
    /// is kept.
    fn end_subject(&mut self, decision: Option<usize>) {
        if let Some(subject) = self.subjects.last_mut() {
            subject.decision = decision;
        }
    }

    /// The current subject failed and was counted.
    fn fail_subject(&mut self) {
        if let Some(subject) = self.subjects.last_mut() {
            subject.failed = true;
        }
    }

    fn push(&mut self, effect: LifecycleWriteEffect, write: LifecycleCandidateWrite) {
        self.writes.push(LifecyclePageWrite {
            subject: self.subjects.len().saturating_sub(1),
            effect,
            write,
        });
    }

    /// Hold `candidate`: unknown and failed evaluations never advance it.
    fn hold(&mut self, candidate: &LifecycleCandidate, evaluation_time: DateTime<Utc>) {
        self.push(
            LifecycleWriteEffect::Held {
                first: candidate.held_since.is_none(),
            },
            LifecycleCandidateWrite::Hold {
                id: candidate.id.clone(),
                held_since: evaluation_time,
                updated_at: evaluation_time,
            },
        );
    }

    /// Close `candidate`, unless another writer moved it first.
    fn close(
        &mut self,
        effect: LifecycleWriteEffect,
        candidate: &LifecycleCandidate,
        state: LifecycleCandidateState,
        state_reason: &str,
        evaluation_time: DateTime<Utc>,
    ) {
        self.push(
            effect,
            LifecycleCandidateWrite::Transition {
                id: candidate.id.clone(),
                state,
                state_reason: state_reason.to_string(),
                updated_at: evaluation_time,
            },
        );
    }
}

/// Per-pass read-through state. Inventories are capped to a title page so a
/// long evaluation cannot retain its entire catalog, while repeated rules can
/// reuse a consistent first-page snapshot. The configured roots are read once
/// per pass and capacity figures are kept by root for this pass only.
/// File presence is kept for the whole pass, by path only, so a second rule
/// past the first page does not probe the share again for the same file.
#[derive(Default)]
struct LifecycleEvaluationBatchCache {
    inventories: HashMap<String, Arc<LifecycleTitleEpisodeInventory>>,
    file_presence: LifecyclePassFilePresence,
    storage: LifecyclePassStorage,
    /// Whether any library adds a quality profile, and the quality profiles
    /// as evaluations describe them, each read once per pass.
    quality_profiles: Option<LifecyclePassQualityProfiles>,
    /// What every library accepts, read once per pass by the first rule with
    /// a file tag check that follows the library rules.
    accepted_formats: Option<Arc<super::file_tags::AcceptedFormats>>,
}

/// What a pass knows about quality profiles.
#[derive(Clone)]
struct LifecyclePassQualityProfiles {
    any_added: bool,
    profiles: Arc<super::profile_evaluations::LifecycleQualityProfiles>,
}

/// What a pass reads storage facts with: the configured roots, read once,
/// and each root's capacity, read once.
#[derive(Default)]
pub(crate) struct LifecyclePassStorage {
    roots: Option<LifecycleStorageRoots>,
    capacities: LifecycleStorageCapacityMemo,
}

impl AppUseCase {
    /// Set `facts.storage_roots` for `files`, reading the configured roots
    /// on the pass's first use. A configuration that cannot be read leaves
    /// storage unknown for the rest of the pass.
    pub(crate) async fn lifecycle_pass_storage_facts(
        &self,
        storage: &mut LifecyclePassStorage,
        facts: &mut scryer_rules::lifecycle::LifecycleFactsDoc,
        files: &[crate::types::TitleMediaFile],
        read: LifecycleStorageRead,
    ) {
        if storage.roots.is_none() {
            storage.roots = Some(match self.lifecycle_storage_roots_context().await {
                Ok(roots) => roots,
                Err(error) => {
                    warn!(error = %error, "could not read the configured roots; storage facts are unknown");
                    LifecycleStorageRoots::unavailable()
                }
            });
        }
        let roots = storage.roots.as_ref().expect("roots are read above");
        self.populate_lifecycle_storage_roots(facts, files, roots, &mut storage.capacities, read)
            .await;
    }
}

/// The level a stored candidate's subject kind names.
pub(crate) fn subject_level(
    subject_kind: &str,
) -> Option<scryer_rules::lifecycle::LifecycleSubjectKind> {
    use scryer_rules::lifecycle::LifecycleSubjectKind as Level;
    match subject_kind {
        "title" => Some(Level::Title),
        "season" => Some(Level::Season),
        "episode" => Some(Level::Episode),
        _ => None,
    }
}

/// What this evaluation decided for one subject, kept for pairing it with
/// the title's other subjects. `None` unless `track` is set, the actions are
/// known and the subject kind names a level.
fn tracked_decision(
    track: bool,
    subject: &super::subjects::LifecycleSubject,
    actions: Option<&scryer_rules::lifecycle_actions::LifecycleActions>,
    candidate: Option<&LifecycleCandidate>,
) -> Option<LifecycleSubjectDecision> {
    if !track {
        return None;
    }
    let actions = actions?;
    let level = subject_level(subject.kind.as_storage_str())?;
    Some(LifecycleSubjectDecision {
        level,
        subject_id: subject.id.clone(),
        season_id: match level {
            scryer_rules::lifecycle::LifecycleSubjectKind::Title => None,
            _ => subject
                .collection
                .as_ref()
                .map(|collection| collection.id.clone()),
        },
        heads: super::cross_level::heads_at_level(actions, level),
        candidate: candidate.map(|candidate| LifecycleDecidedCandidate {
            id: candidate.id.clone(),
            actions_conflict: candidate.actions_conflict.clone(),
        }),
    })
}

/// Count one candidate write of `entry`'s title. One that did not land lost
/// its row to another writer, so the title's pairings are incomplete.
fn count_lifecycle_write(
    effect: LifecycleWriteEffect,
    landed: bool,
    entry: &mut LifecyclePageEntry<'_>,
    counts: &mut RuleCounts,
) {
    if !landed {
        entry.incomplete = true;
        return;
    }
    let dates_moved = match effect {
        LifecycleWriteEffect::Matched => false,
        LifecycleWriteEffect::Created { protected } => {
            counts.created += 1;
            counts.held += i64::from(protected);
            true
        }
        LifecycleWriteEffect::Held { first } => {
            counts.held += 1;
            first
        }
        LifecycleWriteEffect::Canceled => {
            counts.canceled += 1;
            true
        }
        LifecycleWriteEffect::Superseded => {
            counts.superseded += 1;
            true
        }
        LifecycleWriteEffect::Excluded => {
            counts.excluded += 1;
            true
        }
    };
    if dates_moved {
        counts
            .changes
            .record(&entry.title.library_id, &entry.title.id);
    }
}

/// The marker each candidate of `group[index]` should carry, and whether a
/// marker may be cleared. `group` is every evaluation of one title.
///
/// Within one evaluation, subjects pair across levels as on a title with one
/// quality profile. On a title that adds a quality profile, the whole-title
/// evaluation's decisions also pair with every quality profile evaluation's:
/// a quality profile's candidate is marked by what the whole title decides,
/// and a whole-title candidate by what a quality profile acts on. A marker is
/// cleared only when every evaluation it pairs with is complete.
fn lifecycle_title_markers(
    group: &[LifecyclePageEntry<'_>],
    index: usize,
    cross_level: bool,
) -> (
    Vec<(usize, Option<scryer_domain::LifecycleActionsConflict>)>,
    bool,
) {
    let entry = &group[index];
    let mut desired = if cross_level {
        super::cross_level::cross_level_markers(&entry.decisions)
    } else {
        entry
            .decisions
            .iter()
            .enumerate()
            .filter(|(_, decision)| decision.candidate.is_some())
            .map(|(index, _)| (index, None))
            .collect()
    };
    let mut may_clear = !entry.incomplete;
    let partners_of =
        |kind: LifecyclePageEntryKind| group.iter().filter(move |other| other.kind == kind);
    let partner_desired = match entry.kind {
        LifecyclePageEntryKind::Single => None,
        LifecyclePageEntryKind::Whole => {
            let partners: Vec<LifecycleSubjectDecision> =
                partners_of(LifecyclePageEntryKind::QualityProfile)
                    .inspect(|other| may_clear &= !other.incomplete)
                    .flat_map(|other| &other.decisions)
                    .map(|decision| LifecycleSubjectDecision {
                        heads: decision
                            .heads
                            .iter()
                            .copied()
                            .filter(|head| head.acts_per_quality_profile())
                            .collect(),
                        candidate: None,
                        ..decision.clone()
                    })
                    .collect();
            Some(super::cross_level::partner_markers(
                &entry.decisions,
                |head| !head.acts_per_quality_profile(),
                &partners,
            ))
        }
        LifecyclePageEntryKind::QualityProfile => {
            let mut partners: Vec<LifecycleSubjectDecision> = Vec::new();
            for whole in partners_of(LifecyclePageEntryKind::Whole) {
                may_clear &= !whole.incomplete;
                partners.extend(whole.decisions.iter().cloned());
            }
            Some(super::cross_level::partner_markers(
                &entry.decisions,
                |head| head.acts_per_quality_profile(),
                &partners,
            ))
        }
    };
    if let Some(partner_desired) = partner_desired {
        // Both lists hold the same indexes in the same order.
        for ((_, own), (_, partner)) in desired.iter_mut().zip(partner_desired) {
            if own.is_none() {
                *own = partner;
            }
        }
    }
    (desired, may_clear)
}

/// The storage kind of a level.
pub(crate) fn level_scope(
    level: scryer_rules::lifecycle::LifecycleSubjectKind,
) -> scryer_domain::LifecycleRuleSubjectKind {
    use scryer_domain::LifecycleRuleSubjectKind as Scope;
    use scryer_rules::lifecycle::LifecycleSubjectKind as Level;
    match level {
        Level::Title => Scope::Title,
        Level::Season => Scope::Season,
        Level::Episode => Scope::Episode,
    }
}

/// The candidate states the evaluator is allowed to move a row out of.
///
/// [`LifecycleCandidateState::Executing`] is deliberately absent: that state
/// means the action handler holds a lease, and the two jobs are independently
/// schedulable. Every evaluator write is a compare-and-set against this set, so
/// an evaluation pass that runs while an action is executing can neither cancel
/// the row out from under the executor nor overwrite the terminal state the
/// executor just wrote.
const EVALUATOR_WRITABLE_STATES: &[LifecycleCandidateState] = &[
    LifecycleCandidateState::Observing,
    LifecycleCandidateState::PendingAction,
    LifecycleCandidateState::Due,
    LifecycleCandidateState::Blocked,
];

/// Stable `state_reason` values written by the evaluator. They are part of the
/// operator-visible contract: a UI filtering on "why did this cancel" compares
/// against exactly these strings.
///
/// A repeat match deliberately has no reason of its own: `state_reason` answers
/// "why is the candidate in this state", and a continuing membership has not
/// changed state. It stays [`FIRST_MATCH`] until something actually moves it.
pub mod candidate_reason {
    /// A subject started matching and a candidate was opened.
    pub const FIRST_MATCH: &str = "first_match";
    /// The subject stopped matching.
    pub const NO_MATCH: &str = "no_match";
    /// The rule's matcher changed, so the candidate's revision no longer
    /// describes what the rule means (RFC 7.1).
    pub const REVISION_SUPERSEDED: &str = "revision_superseded";
    /// A global or per-rule exclusion now covers the subject.
    pub const EXCLUDED: &str = "excluded";
    /// The rule's library scope no longer covers the subject — either the scope
    /// was re-pointed at other libraries, or the subject left the catalog.
    pub const OUT_OF_SCOPE: &str = "out_of_scope";
    /// The subject still matches but the rule now decides different actions
    /// for it. The old candidate closes with this reason, and the candidate
    /// that replaces it carries the reason too when it keeps the old grace
    /// clock.
    pub const ACTIONS_CHANGED: &str = "actions_changed";
    /// The subject is still in scope, but the evaluation the candidate
    /// belongs to is gone: the title no longer keeps files under that
    /// quality profile, or no longer has more than one. The execution code
    /// of the same name reads the same.
    pub const QUALITY_PROFILE_GONE: &str = "quality_profile_gone";
}

// ── Instance gates ──────────────────────────────────────────────────────────

/// The stored instance-wide gates.
///
/// All default off, and a missing settings row reads as off, so an instance
/// that has never been configured evaluates nothing and acts on nothing.
/// Operators drive them in pairs through [`LifecycleGatesUpdate`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LifecycleGates {
    pub evaluation_enabled: bool,
    pub result_display_enabled: bool,
    pub reversible_effects_enabled: bool,
    pub destructive_effects_enabled: bool,
}

impl LifecycleGates {
    /// Lifecycle is enabled when rules are evaluated and their candidates
    /// are shown.
    pub fn enabled(&self) -> bool {
        self.evaluation_enabled && self.result_display_enabled
    }

    /// Actions are paused only when no effect of either class may run.
    pub fn actions_paused(&self) -> bool {
        !self.reversible_effects_enabled && !self.destructive_effects_enabled
    }
}

/// The two operator switches. `None` leaves that switch's gates as stored.
#[derive(Clone, Copy, Debug, Default)]
pub struct LifecycleGatesUpdate {
    /// Writes both the evaluation and the result display gate.
    pub enabled: Option<bool>,
    /// Writes both effect gates: paused closes them, unpaused opens them.
    pub actions_paused: Option<bool>,
}

// ── Read models ─────────────────────────────────────────────────────────────

/// A candidate with the two names a reader needs, both batch-resolved.
///
/// `title_name` falls back to the stored `title_id` when the title is gone: a
/// deleted subject must not fail the whole listing, and the id is still the
/// honest answer to "what was this".
#[derive(Clone, Debug)]
pub struct LifecycleCandidateView {
    pub subject_label: String,
    pub file_count: Option<i64>,
    pub total_size_bytes: Option<i64>,
    pub candidate: LifecycleCandidate,
    pub rule_name: String,
    pub title_name: String,
    /// The steps this candidate runs, built from the actions its rule decided
    /// for it. `None` when no decision is recorded or a decided target no
    /// longer resolves; such a candidate cannot run.
    pub action_sequence: Option<LifecycleActionSequence>,
    /// Ordered v2 step evidence for this candidate generation.
    pub sequence_steps:
        Vec<crate::lifecycle_rules::action_execution::LifecycleActionStepProgressView>,
}

#[derive(Clone, Debug)]
pub struct LifecycleExclusionView {
    pub subject_label: String,
    pub exclusion: LifecycleRuleExclusion,
    pub title_name: String,
}

/// Which candidates a reader wants.
#[derive(Clone, Debug, Default)]
pub struct LifecycleCandidateFilter {
    pub rule_set_id: Option<String>,
    pub states: Vec<LifecycleCandidateState>,
    pub library_id: Option<String>,
    /// Only candidates whose decided actions include one of these heads; empty
    /// means any decided actions.
    pub action_heads: Vec<scryer_rules::lifecycle_actions::LifecycleActionHead>,
    /// Only candidates of rules whose state, as the rule list reports it, is
    /// one of these; empty means rules in any state.
    pub rule_states: Vec<scryer_domain::LifecycleRuleState>,
    /// Leaves out each candidate's step sequence and step progress, for a
    /// reader that shows neither.
    pub skip_sequence_projection: bool,

    pub limit: Option<usize>,
}

/// Answer to a manual run request.
#[derive(Clone, Debug)]
pub struct LifecycleEvaluationTrigger {
    pub started: bool,
    pub message: Option<String>,
    /// The background run that evaluates: the one just started, or the one
    /// already doing what was asked for.
    pub job_run: Option<JobRun>,
    /// Why nothing was started, as a reason code.
    pub reason: Option<&'static str>,
}

/// A rule whose evaluation failed.
#[derive(Clone, Debug)]
pub struct LifecycleEvaluationFailure {
    /// The error's reason code, when it names one.
    pub reason: Option<&'static str>,
    pub message: String,
}

/// What one whole evaluation pass did, across every rule it considered.
#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LifecycleEvaluationReport {
    /// False when the instance evaluation gate is off, in which case every
    /// other number is zero and nothing at all was written.
    pub gate_enabled: bool,
    pub rules_considered: usize,
    pub rules_evaluated: usize,
    pub rules_failed: usize,
    pub titles_evaluated: i64,
    pub candidates_created: i64,
    pub candidates_matched: i64,
    pub candidates_canceled: i64,
    pub candidates_superseded: i64,
    pub candidates_excluded: i64,
    pub candidates_held: i64,
    /// Subjects whose evaluation or write failed. Each was skipped on its
    /// own; the rules they belong to still count as evaluated.
    pub subject_errors: i64,
    /// The titles those failed subjects belong to.
    #[serde(skip)]
    pub failed_title_ids: HashSet<String>,
    /// Lease bookkeeping (spec 0003 FR-041). Both counts are produced before
    /// the evaluation gate is even read, because a lease's clock is not an
    /// opinion the operator armed: it runs whether or not any rule is allowed
    /// to look at it.
    pub leases_expired: u64,
    pub leases_activated: u64,
    /// The pass was asked to stop before it evaluated every title. What it
    /// had decided by then is recorded.
    #[serde(skip)]
    pub stopped: bool,
    /// The first rule that failed.
    #[serde(skip)]
    pub first_failure: Option<LifecycleEvaluationFailure>,
}

/// Per-rule tallies, kept separate from the report so one rule's failure cannot
/// corrupt another rule's counts.
#[derive(Clone, Debug, Default)]
struct RuleCounts {
    /// The titles whose candidates this pass wrote in a way that can move a
    /// poster's deletion date.
    changes: LifecycleDeletionDateChanges,
    evaluated: i64,
    matched: i64,
    no_match: i64,
    unknown: i64,
    errors: i64,
    created: i64,
    canceled: i64,
    superseded: i64,
    excluded: i64,
    held: i64,
    /// Titles with a subject counted in `errors`.
    failed_titles: HashSet<String>,
    /// The pass was asked to stop before every title was evaluated.
    stopped: bool,
}

// ── Gates ───────────────────────────────────────────────────────────────────

impl AppUseCase {
    /// Read the gates with no permission check. The job reads them at the start
    /// of every run, which is what makes a gate change take effect on the next
    /// run without a restart.
    pub(crate) async fn load_lifecycle_gates(&self) -> AppResult<LifecycleGates> {
        Ok(LifecycleGates {
            evaluation_enabled: self.lifecycle_gate(LIFECYCLE_GATE_EVALUATION_KEY).await?,
            result_display_enabled: self
                .lifecycle_gate(LIFECYCLE_GATE_RESULT_DISPLAY_KEY)
                .await?,
            reversible_effects_enabled: self
                .lifecycle_gate(LIFECYCLE_GATE_REVERSIBLE_EFFECTS_KEY)
                .await?,
            destructive_effects_enabled: self
                .lifecycle_gate(LIFECYCLE_GATE_DESTRUCTIVE_EFFECTS_KEY)
                .await?,
        })
    }

    /// A missing or unparseable row is off. Losing the settings table disarms
    /// lifecycle; it never arms it.
    async fn lifecycle_gate(&self, key: &str) -> AppResult<bool> {
        Ok(self
            .read_setting_bool_value(key, None)
            .await?
            .unwrap_or(false))
    }

    /// Read the gates. Instance-wide arming is a system setting, so it is
    /// gated like one.
    pub async fn lifecycle_instance_gates(&self, actor: &User) -> AppResult<LifecycleGates> {
        self.require_app_permission(actor, AppPermission::ManageSystemSettings)
            .await?;
        self.load_lifecycle_gates().await
    }

    /// Flip either switch. An omitted switch leaves its gates exactly as stored.
    pub async fn set_lifecycle_instance_gates(
        &self,
        actor: &User,
        update: LifecycleGatesUpdate,
    ) -> AppResult<LifecycleGates> {
        self.require_app_permission(actor, AppPermission::ManageSystemSettings)
            .await?;

        let enabled = update.enabled.map(|enabled| {
            [
                LIFECYCLE_GATE_EVALUATION_KEY,
                LIFECYCLE_GATE_RESULT_DISPLAY_KEY,
            ]
            .map(|key| (key, enabled))
        });
        let effects = update.actions_paused.map(|paused| {
            [
                LIFECYCLE_GATE_REVERSIBLE_EFFECTS_KEY,
                LIFECYCLE_GATE_DESTRUCTIVE_EFFECTS_KEY,
            ]
            .map(|key| (key, !paused))
        });
        let values: Vec<_> = enabled
            .into_iter()
            .chain(effects)
            .flatten()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect();
        if !values.is_empty() {
            self.services
                .config
                .settings
                .upsert_global_settings_json(
                    crate::SETTINGS_SCOPE_SYSTEM,
                    &values,
                    crate::settings::keys::SETTINGS_SOURCE_TYPED_GRAPHQL,
                    Some(actor.id.clone()),
                )
                .await?;
        }

        self.load_lifecycle_gates().await
    }
}

// ── Exclusions ──────────────────────────────────────────────────────────────

impl AppUseCase {
    /// Exclusions, optionally narrowed to those that apply to one rule: that
    /// rule's own rows plus every global row, because both are what actually
    /// stop it acting.
    pub async fn list_lifecycle_exclusions(
        &self,
        actor: &User,
        rule_set_id: Option<&str>,
    ) -> AppResult<Vec<LifecycleExclusionView>> {
        self.require_app_permission(actor, AppPermission::ManageSystemSettings)
            .await?;

        let exclusions = self
            .services
            .customization
            .lifecycle_evaluation
            .list_exclusions(rule_set_id)
            .await?;
        let names = self
            .lifecycle_title_names(exclusions.iter().map(|row| row.title_id.clone()))
            .await?;

        let summaries = self
            .lifecycle_subject_summaries(exclusions.iter().map(|row| {
                (
                    row.subject_kind.as_storage_str().to_string(),
                    row.title_id.clone(),
                )
            }))
            .await?;
        Ok(exclusions
            .into_iter()
            .map(|exclusion| LifecycleExclusionView {
                subject_label: summaries
                    .get(&(
                        exclusion.subject_kind.as_storage_str().to_string(),
                        exclusion.subject_id.clone(),
                    ))
                    .map(|summary| summary.0.clone())
                    .unwrap_or_else(|| exclusion.subject_id.clone()),
                title_name: lifecycle_title_name(&names, &exclusion.title_id),
                exclusion,
            })
            .collect())
    }

    /// Exclude a subject globally (`rule_set_id` omitted) or for one rule.
    ///
    /// The row takes effect at the next evaluation, which is also where an
    /// existing candidate for the subject is moved to `Excluded`. Writing that
    /// transition here would mean the mutation reached into candidate state it
    /// does not own.
    pub async fn exclude_lifecycle_subject(
        &self,
        actor: &User,
        title_id: &str,
        rule_set_id: Option<String>,
        reason: Option<String>,
    ) -> AppResult<LifecycleExclusionView> {
        self.exclude_lifecycle_scoped_subject(
            actor,
            title_id,
            scryer_domain::LifecycleRuleSubjectKind::Title,
            title_id,
            rule_set_id,
            reason,
        )
        .await
    }

    pub async fn exclude_lifecycle_scoped_subject(
        &self,
        actor: &User,
        title_id: &str,
        subject_kind: scryer_domain::LifecycleRuleSubjectKind,
        subject_id: &str,
        rule_set_id: Option<String>,
        reason: Option<String>,
    ) -> AppResult<LifecycleExclusionView> {
        self.require_app_permission(actor, AppPermission::ManageSystemSettings)
            .await?;

        let title = self
            .services
            .catalog
            .titles
            .get_by_id(title_id)
            .await?
            .ok_or_else(|| {
                AppError::not_found_reason(
                    crate::error_reasons::catalog::TITLE_NOT_FOUND,
                    format!("title {title_id} not found"),
                )
            })?;
        let rule_set = match rule_set_id.as_deref() {
            Some(rule_set_id) => Some(self.require_lifecycle_rule_set(rule_set_id).await?),
            None => None,
        };

        let subject = self
            .lifecycle_resolve_subject(subject_kind.as_storage_str(), subject_id, &title, &[])
            .await?;
        let exclusion = LifecycleRuleExclusion {
            id: Id::new().0,
            rule_set_id,
            title_id: title.id.clone(),
            subject_kind,
            subject_id: subject_id.to_string(),
            reason: reason.unwrap_or_default(),
            created_by: Some(actor.id.clone()),
            created_at: Utc::now(),
        };
        self.services
            .customization
            .lifecycle_evaluation
            .create_exclusion(&exclusion)
            .await?;
        // Posters stop counting an excluded subject at once, before the next
        // evaluation moves its candidate.
        if self.lifecycle_exclusion_moves_posters(rule_set).await {
            self.announce_lifecycle_exclusion_changed(actor, &title.library_id, &title.id)
                .await;
        }

        Ok(LifecycleExclusionView {
            subject_label: subject.label,
            exclusion,
            title_name: title.name,
        })
    }

    pub async fn remove_lifecycle_exclusion(&self, actor: &User, id: &str) -> AppResult<String> {
        self.require_app_permission(actor, AppPermission::ManageSystemSettings)
            .await?;

        let exclusion = self
            .services
            .customization
            .lifecycle_evaluation
            .get_exclusion(id)
            .await?
            .ok_or_else(|| {
                AppError::not_found_reason(
                    crate::error_reasons::lifecycle::EXCLUSION_NOT_FOUND,
                    format!("lifecycle exclusion {id} not found"),
                )
            })?;
        self.services
            .customization
            .lifecycle_evaluation
            .delete_exclusion(id)
            .await?;
        self.announce_removed_lifecycle_exclusion(actor, &exclusion)
            .await;
        Ok(id.to_string())
    }

    /// A removed exclusion puts a still-live candidate's date back on its
    /// poster. The removal is already stored, so nothing here fails it.
    async fn announce_removed_lifecycle_exclusion(
        &self,
        actor: &User,
        exclusion: &LifecycleRuleExclusion,
    ) {
        let rule_set = match exclusion.rule_set_id.as_deref() {
            Some(rule_set_id) => match self.require_lifecycle_rule_set(rule_set_id).await {
                Ok(rule_set) => Some(rule_set),
                // A rule that is gone shows nothing.
                Err(_) => return,
            },
            None => None,
        };
        if !self.lifecycle_exclusion_moves_posters(rule_set).await {
            return;
        }
        match self
            .services
            .catalog
            .titles
            .get_by_id(&exclusion.title_id)
            .await
        {
            Ok(Some(title)) => {
                self.announce_lifecycle_exclusion_changed(actor, &title.library_id, &title.id)
                    .await;
            }
            // A title that is gone has no poster.
            Ok(None) => {}
            Err(error) => warn!(
                error = %error,
                "could not read the title of a removed lifecycle exclusion"
            ),
        }
    }

    /// Whether an exclusion for `rule_set` (every rule when `None`) can
    /// change a poster: some rule it covers has candidates posters count.
    async fn lifecycle_exclusion_moves_posters(&self, rule_set: Option<LifecycleRuleSet>) -> bool {
        if rule_set.is_some_and(|rule_set| !rule_set.destructive_confirmed()) {
            return false;
        }
        self.poster_settings_show_deletion_dates()
            .await
            // Saying so once too often is harmless; missing it is not.
            .unwrap_or(true)
    }
}

// ── Candidate and run reads ─────────────────────────────────────────────────

impl AppUseCase {
    /// Candidates, with rule and title names resolved in two batched lookups.
    /// The instance `result_display` gate hides every row.
    pub async fn list_lifecycle_candidates(
        &self,
        actor: &User,
        filter: LifecycleCandidateFilter,
    ) -> AppResult<Vec<LifecycleCandidateView>> {
        self.require_app_permission(actor, AppPermission::ManageSystemSettings)
            .await?;

        let gates = self.load_lifecycle_gates().await?;
        if !gates.result_display_enabled {
            return Ok(Vec::new());
        }

        // A rule's reported state depends on its current revision, so a
        // rule-state filter reads the rule details and narrows the candidate
        // read to the rules in those states.
        let (rule_sets, rule_set_ids) = if filter.rule_states.is_empty() {
            let rule_sets = self
                .services
                .customization
                .lifecycle_rule_sets
                .list_rule_sets()
                .await?;
            (rule_sets, None)
        } else {
            let details = self.list_lifecycle_rule_set_details(actor).await?;
            let ids = details
                .iter()
                .filter(|detail| {
                    filter
                        .rule_states
                        .contains(&crate::lifecycle_rules::lifecycle_rule_state(detail))
                })
                .map(|detail| detail.rule_set.id.clone())
                .collect::<Vec<_>>();
            let rule_sets = details.into_iter().map(|detail| detail.rule_set).collect();
            (rule_sets, Some(ids))
        };
        let rules_by_id: HashMap<String, LifecycleRuleSet> = rule_sets
            .into_iter()
            .map(|rule_set| (rule_set.id.clone(), rule_set))
            .collect();

        let candidates = self
            .services
            .customization
            .lifecycle_evaluation
            .list_candidates(&LifecycleCandidateQuery {
                rule_set_id: filter.rule_set_id.clone(),
                rule_set_ids,
                states: filter.states.clone(),
                library_id: filter.library_id.clone(),
                action_heads: filter.action_heads.clone(),
                limit: filter.limit,
            })
            .await?;

        let visible: Vec<LifecycleCandidate> = candidates
            .into_iter()
            // The FK cascades, so a missing rule is only reachable for one
            // deleted between the two reads. Hiding the row is the
            // conservative answer.
            .filter(|candidate| rules_by_id.contains_key(&candidate.rule_set_id))
            .collect();

        let names = self
            .lifecycle_title_names(visible.iter().map(|candidate| candidate.title_id.clone()))
            .await?;

        let mut inventories = LifecycleListingInventories::default();
        let summaries = self
            .lifecycle_listing_subject_summaries(
                visible
                    .iter()
                    .map(|row| (row.subject_kind.clone(), row.title_id.clone())),
                &mut inventories,
            )
            .await?;
        let (sequences, sequence_steps) = if filter.skip_sequence_projection {
            Default::default()
        } else {
            self.lifecycle_sequence_projection(&visible).await?
        };
        Ok(visible
            .into_iter()
            .map(|candidate| LifecycleCandidateView {
                subject_label: summaries
                    .get(&(candidate.subject_kind.clone(), candidate.subject_id.clone()))
                    .map(|summary| summary.0.clone())
                    .unwrap_or_else(|| candidate.subject_id.clone()),
                file_count: summaries
                    .get(&(candidate.subject_kind.clone(), candidate.subject_id.clone()))
                    .map(|summary| summary.1),
                total_size_bytes: summaries
                    .get(&(candidate.subject_kind.clone(), candidate.subject_id.clone()))
                    .map(|summary| summary.2),
                rule_name: rules_by_id
                    .get(&candidate.rule_set_id)
                    .map(|rule_set| rule_set.name.clone())
                    .unwrap_or_default(),
                title_name: lifecycle_title_name(&names, &candidate.title_id),
                action_sequence: sequences.get(&candidate.id).cloned(),
                sequence_steps: sequence_steps
                    .get(&candidate.id)
                    .cloned()
                    .unwrap_or_default(),
                candidate,
            })
            .collect())
    }

    /// Evaluation runs carry counts and timing, never subjects, so they are not
    /// hidden by the result-display gate: they are how an operator sees that
    /// evaluation is working at all.
    pub async fn list_lifecycle_evaluation_runs(
        &self,
        actor: &User,
        rule_set_id: Option<&str>,
        limit: Option<usize>,
    ) -> AppResult<Vec<LifecycleEvaluationRun>> {
        self.require_app_permission(actor, AppPermission::ManageSystemSettings)
            .await?;
        self.services
            .customization
            .lifecycle_evaluation
            .list_evaluation_runs(rule_set_id, limit)
            .await
    }

    pub(crate) async fn lifecycle_title_names(
        &self,
        title_ids: impl Iterator<Item = String>,
    ) -> AppResult<HashMap<String, String>> {
        let ids: Vec<String> = title_ids.collect::<HashSet<String>>().into_iter().collect();
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        Ok(self
            .services
            .catalog
            .titles
            .get_by_ids(&ids)
            .await?
            .into_iter()
            .map(|title| (title.id, title.name))
            .collect())
    }
}

/// A subject whose title is gone renders as its stored id rather than blank.
pub(crate) fn lifecycle_title_name(names: &HashMap<String, String>, title_id: &str) -> String {
    names
        .get(title_id)
        .cloned()
        .unwrap_or_else(|| title_id.to_string())
}

/// Whether a changed decision deletes something the stored one did not.
/// Deleting files and deleting the title are compared one by one: a decision
/// that moves from deleting files to deleting the title is a new delete and
/// waits out its own grace. A candidate without a stored decision counts as
/// deleting nothing.
fn decision_deletes_more(
    stored: Option<&scryer_rules::lifecycle_actions::LifecycleActions>,
    decided: &scryer_rules::lifecycle_actions::LifecycleActions,
) -> bool {
    let (stored_files, stored_title) = stored.map_or((false, false), |stored| {
        (stored.delete_files, stored.delete_title)
    });
    (decided.delete_files && !stored_files) || (decided.delete_title && !stored_title)
}

/// The high-risk attempts a superseded candidate spent: the most any of its
/// high-risk steps spent, or what it carried itself. A failed or running
/// (possibly dispatched) attempt is spent; a held one is not yet.
fn carried_high_risk_attempts(
    candidate: &LifecycleCandidate,
    steps: &[scryer_domain::LifecycleActionStepRun],
) -> i64 {
    let high_risk = super::action_execution::high_risk_step_kinds();
    steps
        .iter()
        .filter(|step| high_risk.contains(&step.step_kind.as_str()))
        .map(|step| match step.state {
            scryer_domain::LifecycleActionStepState::Failed
            | scryer_domain::LifecycleActionStepState::Running => step.attempt,
            _ => step.attempt - 1,
        })
        .fold(candidate.action_attempts.max(0), i64::max)
}

// ── The evaluator ───────────────────────────────────────────────────────────

/// Which titles one evaluation of a rule walks.
#[derive(Clone, Copy)]
pub(crate) enum LifecycleEvaluationScope<'a> {
    /// Every title in the rule's libraries; subjects not seen leave scope.
    Library,
    /// Only these titles; nothing else is touched.
    Titles(&'a [Title]),
}

/// What a rule's evaluation row says of a pass that was stopped.
const EVALUATION_STOPPED_ERROR: &str =
    "the evaluation was stopped before every title was evaluated";

/// What one reconciliation of a rule walks, whether it may write file tags,
/// and the background run it reports to and stops for.
struct LifecycleRulePass<'a> {
    scope: LifecycleEvaluationScope<'a>,
    apply_file_tags: bool,
    follow: Option<&'a mut LifecycleEvaluationFollow>,
}

/// Activating a dormant claim can expose an already expired lease to a rule.
fn scheduled_lease_recovery_due(last: Option<DateTime<Utc>>, now: DateTime<Utc>) -> bool {
    last.is_none_or(|previous| now.signed_duration_since(previous) >= chrono::Duration::hours(8))
}

fn claim_scheduled_dormant_lease_activation(
    last: &mut Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> bool {
    if !scheduled_lease_recovery_due(*last, now) {
        return false;
    }
    *last = Some(now);
    true
}

#[cfg(test)]
#[test]
fn frequent_lease_ticks_preserve_the_dormant_activation_floor() {
    let first = DateTime::<Utc>::from_timestamp(1_800_000_000, 0).unwrap();
    let mut last = None;
    assert!(claim_scheduled_dormant_lease_activation(&mut last, first));
    for hours in 1..8 {
        assert!(!claim_scheduled_dormant_lease_activation(
            &mut last,
            first + chrono::Duration::hours(hours),
        ));
    }
    assert!(claim_scheduled_dormant_lease_activation(
        &mut last,
        first + chrono::Duration::hours(8),
    ));
}

impl AppUseCase {
    /// Job body for [`crate::JobKey::LifecycleRuleEvaluation`].
    ///
    /// Lease bookkeeping runs first and unconditionally. Expiring a lapsed
    /// lease and starting a dormant one are not evaluation — they are the clock
    /// the requester was promised — so they must not be hostage to the
    /// instance's evaluation gate, which an operator turns off to stop *rules*
    /// from deciding things.
    pub(crate) async fn run_lifecycle_rule_evaluation_job(
        &self,
    ) -> AppResult<LifecycleEvaluationReport> {
        self.run_lifecycle_rule_evaluation_job_following(None).await
    }

    /// [`Self::run_lifecycle_rule_evaluation_job`], reporting to and stopping
    /// for a background run.
    pub(super) async fn run_lifecycle_rule_evaluation_job_following(
        &self,
        follow: Option<&mut LifecycleEvaluationFollow>,
    ) -> AppResult<LifecycleEvaluationReport> {
        let (leases_expired, leases_activated) =
            self.reconcile_lifecycle_claims(Utc::now(), true).await;
        let mut report = self.evaluate_lifecycle_rules(None, false, follow).await?;
        report.leases_expired = leases_expired;
        report.leases_activated = leases_activated;
        Ok(report)
    }

    /// Claim one rule's run for as long as the returned guard lives. `None`
    /// while a scheduled fire, a manual run, or an all-rules pass is working
    /// on that rule.
    pub(crate) fn claim_lifecycle_rule_run(
        &self,
        rule_set_id: &str,
    ) -> Option<crate::scripts::scheduler::LifecycleRuleFireGuard> {
        self.runtime
            .jobs
            .custom_job_scheduler
            .begin_lifecycle_rule_fire(rule_set_id)
    }

    pub(crate) async fn lifecycle_lease_tick_has_work(&self) -> bool {
        let state = &self.runtime.jobs.last_scheduled_dormant_lease_activation;
        let now = self.runtime.environment.now();
        let recover = scheduled_lease_recovery_due(*state.lock().await, now);
        let tag_work = self.file_tag_retirement_has_work().await;
        if !matches!(tag_work, Ok(false)) {
            return true;
        }
        let has_work = self
            .services
            .catalog
            .lifecycle_claims
            .has_scheduled_reconciliation_work(
                now,
                recover,
                crate::lifecycle_claims::LIFECYCLE_CLAIM_DORMANT_SWEEP_LIMIT,
            )
            .await
            .unwrap_or(true);
        if recover && !has_work {
            // Keep the legacy phase even when there is nothing to record.
            let mut last = state.lock().await;
            claim_scheduled_dormant_lease_activation(&mut last, now);
        }
        has_work
    }

    /// The scheduled pass of [`crate::JobKey::LifecycleRuleEvaluation`]. Rules run
    /// on their own schedules. The instance-wide tick advances the lease
    /// clock and pending file tag withdrawals.
    pub(crate) async fn run_lifecycle_lease_reconciliation_job(&self) -> LifecycleEvaluationReport {
        let now = self.runtime.environment.now();
        let activate_dormant = {
            let mut last = self
                .runtime
                .jobs
                .last_scheduled_dormant_lease_activation
                .lock()
                .await;
            claim_scheduled_dormant_lease_activation(&mut last, now)
        };
        let (leases_expired, leases_activated) =
            self.reconcile_lifecycle_claims(now, activate_dormant).await;
        if let Err(error) = self.run_file_tag_retirements().await {
            warn!(%error, "lifecycle file tag retirement did not finish its page");
        }
        LifecycleEvaluationReport {
            leases_expired,
            leases_activated,
            ..LifecycleEvaluationReport::default()
        }
    }

    /// One fire of one rule, on its schedule or by its manual trigger:
    /// evaluate it, then act on what it decided. The caller holds the rule's
    /// claim. Both halves keep every gate, hold and re-check of the
    /// instance-wide passes; neither touches another rule's candidates.
    pub(crate) async fn run_scheduled_lifecycle_rule(
        &self,
        rule_set_id: &str,
    ) -> AppResult<(
        LifecycleEvaluationReport,
        super::action_execution::LifecycleActionHandlingReport,
    )> {
        let evaluation = self
            .evaluate_lifecycle_rules(Some(rule_set_id), true, None)
            .await?;
        // A drain that began while this rule was evaluating waits for the
        // fire; it should not also wait for actions nobody started yet.
        if self.restore_coordinator().shutdown_workers.is_cancelled() {
            return Ok((evaluation, Default::default()));
        }
        let actions = self
            .run_lifecycle_action_handling(Some(rule_set_id))
            .await?;
        Ok((evaluation, actions))
    }

    /// One evaluation pass over every enabled rule, or over one named rule.
    ///
    /// The evaluation time is captured once for the whole pass so every subject
    /// in it sees the same clock (RFC 7.2). A single rule's failure is counted
    /// and logged; it never aborts the pass.
    ///
    /// With `follow` set, the pass reports the titles it finished to that
    /// background run and, once the run is asked to stop, ends before the
    /// next page of titles.
    pub(super) async fn evaluate_lifecycle_rules(
        &self,
        only_rule_set_id: Option<&str>,
        acting_fire: bool,
        mut follow: Option<&mut LifecycleEvaluationFollow>,
    ) -> AppResult<LifecycleEvaluationReport> {
        let mut report = LifecycleEvaluationReport::default();

        // Read at run start, not at registration: flipping a gate has to take
        // effect on the next run without a restart.
        let gates = self.load_lifecycle_gates().await?;
        if !gates.evaluation_enabled {
            return Ok(report);
        }
        report.gate_enabled = true;

        let evaluation_time = Utc::now();
        let rule_sets = self
            .services
            .customization
            .lifecycle_rule_sets
            .list_rule_sets()
            .await?;
        let libraries = self.lifecycle_library_refs().await?;
        let mut batch_cache = LifecycleEvaluationBatchCache::default();
        if let Some(follow) = follow.as_deref_mut() {
            let planned: Vec<&LifecycleRuleSet> = rule_sets
                .iter()
                .filter(|rule_set| {
                    only_rule_set_id.is_none_or(|id| id == rule_set.id) && rule_set.evaluates()
                })
                .collect();
            follow.plan(self, &planned).await;
        }

        for rule_set in rule_sets {
            if only_rule_set_id.is_some_and(|id| id != rule_set.id) {
                continue;
            }
            if follow
                .as_deref()
                .is_some_and(LifecycleEvaluationFollow::stop_requested)
            {
                report.stopped = true;
                break;
            }
            report.rules_considered += 1;

            // A disabled rule is skipped whole: its candidates are left exactly
            // as they are, so flipping a rule off and on again does not destroy
            // the membership and clocks it already established.
            if !rule_set.evaluates() {
                continue;
            }
            // A rule never evaluates beside itself. Scoped, the caller holds
            // the rule's claim already; across every rule, a rule whose own
            // fire is running is left to that fire.
            let _claim = match only_rule_set_id {
                Some(_) => None,
                None => match self.claim_lifecycle_rule_run(&rule_set.id) {
                    Some(claim) => Some(claim),
                    None => {
                        tracing::info!(
                            rule_set_id = rule_set.id.as_str(),
                            "lifecycle rule is already running; leaving it to that run"
                        );
                        if let Some(follow) = follow.as_deref_mut() {
                            follow.end_rule(&rule_set).await;
                        }
                        continue;
                    }
                },
            };

            let evaluated = self
                .evaluate_one_lifecycle_rule(
                    &rule_set,
                    evaluation_time,
                    &libraries,
                    &mut batch_cache,
                    LifecycleRulePass {
                        scope: LifecycleEvaluationScope::Library,
                        apply_file_tags: acting_fire && gates.reversible_effects_enabled,
                        follow: follow.as_deref_mut(),
                    },
                )
                .await;
            let stopped = evaluated.as_ref().is_ok_and(|counts| counts.stopped);
            if !stopped && let Some(follow) = follow.as_deref_mut() {
                follow.end_rule(&rule_set).await;
            }
            match evaluated {
                Ok(counts) => {
                    report.stopped |= counts.stopped;
                    report.rules_evaluated += usize::from(!counts.stopped);
                    report.titles_evaluated += counts.evaluated;
                    report.candidates_created += counts.created;
                    report.candidates_matched += counts.matched;
                    report.candidates_canceled += counts.canceled;
                    report.candidates_superseded += counts.superseded;
                    report.candidates_excluded += counts.excluded;
                    report.candidates_held += counts.held;
                    report.subject_errors += counts.errors;
                    report.failed_title_ids.extend(counts.failed_titles);
                }
                Err(error) => {
                    report.rules_failed += 1;
                    warn!(
                        rule_set_id = rule_set.id.as_str(),
                        error = %error,
                        "lifecycle rule evaluation failed; its candidates are held"
                    );
                    report
                        .first_failure
                        .get_or_insert_with(|| LifecycleEvaluationFailure {
                            reason: error.reason(),
                            message: error.to_string(),
                        });
                }
            }
            if stopped {
                break;
            }
        }

        Ok(report)
    }

    /// Evaluate one rule for only `titles`, the titles some live reach moved
    /// on. The caller holds the rule's claim. Every gate of a full pass
    /// applies; titles outside the rule's libraries are left out, and no
    /// other title's candidate is touched, so nothing is canceled as out of
    /// scope.
    pub(crate) async fn evaluate_lifecycle_rule_for_titles(
        &self,
        rule_set_id: &str,
        titles: &[Title],
    ) -> AppResult<LifecycleEvaluationReport> {
        let mut report = LifecycleEvaluationReport::default();
        if titles.is_empty() || !self.load_lifecycle_gates().await?.evaluation_enabled {
            return Ok(report);
        }
        report.gate_enabled = true;
        let rule_set = self.require_lifecycle_rule_set(rule_set_id).await?;
        report.rules_considered = 1;
        if !rule_set.evaluates() {
            return Ok(report);
        }
        let libraries = self.lifecycle_library_refs().await?;
        let mut batch_cache = LifecycleEvaluationBatchCache::default();
        let counts = self
            .evaluate_one_lifecycle_rule(
                &rule_set,
                Utc::now(),
                &libraries,
                &mut batch_cache,
                LifecycleRulePass {
                    scope: LifecycleEvaluationScope::Titles(titles),
                    apply_file_tags: false,
                    follow: None,
                },
            )
            .await?;
        report.rules_evaluated = 1;
        report.titles_evaluated = counts.evaluated;
        report.candidates_created = counts.created;
        report.candidates_matched = counts.matched;
        report.candidates_canceled = counts.canceled;
        report.candidates_superseded = counts.superseded;
        report.candidates_excluded = counts.excluded;
        report.candidates_held = counts.held;
        report.subject_errors = counts.errors;
        report.failed_title_ids = counts.failed_titles;
        Ok(report)
    }

    /// Evaluate one rule set, recording a run row around the work.
    ///
    /// The run row is inserted before evaluation begins so an interrupted pass
    /// leaves a `running` row rather than no evidence at all.
    async fn evaluate_one_lifecycle_rule(
        &self,
        rule_set: &LifecycleRuleSet,
        evaluation_time: DateTime<Utc>,
        libraries: &HashMap<String, LifecycleLibraryRef>,
        batch_cache: &mut LifecycleEvaluationBatchCache,
        pass: LifecycleRulePass<'_>,
    ) -> AppResult<RuleCounts> {
        let detail = self
            .load_lifecycle_rule_detail(rule_set.clone())
            .await
            .map_err(|error| {
                AppError::Repository(format!(
                    "lifecycle rule {} has no usable revision: {error}",
                    rule_set.id
                ))
            })?;
        // A revision that does not declare its actions never matches anything:
        // it is refused before any candidate is written, so its open
        // candidates keep their state and the executor holds them.
        if let Some(reason) = detail.load_refusal {
            return Err(crate::lifecycle_rules::service::stored_actions_refused(
                reason,
            ));
        }

        let mut run = LifecycleEvaluationRun {
            id: Id::new().0,
            rule_set_id: rule_set.id.clone(),
            revision_number: detail.revision.revision_number,
            source_content_hash: detail.revision.source_content_hash.clone(),
            started_at: evaluation_time,
            finished_at: None,
            status: LifecycleEvaluationRunStatus::Running,
            evaluated_count: 0,
            matched_count: 0,
            no_match_count: 0,
            unknown_count: 0,
            error_count: 0,
            canceled_candidates: 0,
            superseded_candidates: 0,
            duration_ms: None,
            error: None,
        };
        self.services
            .customization
            .lifecycle_evaluation
            .start_evaluation_run(&run)
            .await?;

        let mut counts = RuleCounts::default();
        let outcome = self
            .reconcile_lifecycle_rule(
                &detail,
                evaluation_time,
                libraries,
                batch_cache,
                pass,
                &mut counts,
            )
            .await;
        // What was written before a failure is stored all the same, so it is
        // announced either way.
        self.announce_lifecycle_deletion_date_changes(&detail, std::mem::take(&mut counts.changes))
            .await;
        let outcome = outcome.map(|()| counts);

        let finished_at = Utc::now();
        run.finished_at = Some(finished_at);
        run.duration_ms = Some((finished_at - evaluation_time).num_milliseconds().max(0));
        match &outcome {
            Ok(counts) => {
                // A stopped pass did not evaluate the rule: its row keeps
                // what was counted and says why it is not a whole pass.
                if counts.stopped {
                    run.status = LifecycleEvaluationRunStatus::Failed;
                    run.error = Some(EVALUATION_STOPPED_ERROR.to_string());
                } else {
                    run.status = LifecycleEvaluationRunStatus::Succeeded;
                }
                run.evaluated_count = counts.evaluated;
                run.matched_count = counts.matched;
                run.no_match_count = counts.no_match;
                run.unknown_count = counts.unknown;
                run.error_count = counts.errors;
                run.canceled_candidates = counts.canceled;
                run.superseded_candidates = counts.superseded;
            }
            Err(error) => {
                run.status = LifecycleEvaluationRunStatus::Failed;
                run.error = Some(error.to_string());
            }
        }
        if let Err(error) = self
            .services
            .customization
            .lifecycle_evaluation
            .finish_evaluation_run(&run)
            .await
        {
            warn!(
                rule_set_id = rule_set.id.as_str(),
                error = %error,
                "could not record the lifecycle evaluation run"
            );
        }

        outcome
    }

    /// Compile the current revision once, then reconcile every scoped title
    /// against it.
    ///
    /// A compile failure returns before a single candidate is touched. That is
    /// the hold the RFC asks for: a rule that cannot be evaluated must preserve
    /// the membership it already established rather than cancel it.
    async fn reconcile_lifecycle_rule(
        &self,
        detail: &LifecycleRuleSetDetail,
        evaluation_time: DateTime<Utc>,
        libraries: &HashMap<String, LifecycleLibraryRef>,
        batch_cache: &mut LifecycleEvaluationBatchCache,
        pass: LifecycleRulePass<'_>,
        counts: &mut RuleCounts,
    ) -> AppResult<()> {
        let LifecycleRulePass {
            scope,
            apply_file_tags,
            mut follow,
        } = pass;
        let rule_set = &detail.rule_set;
        let engine = LifecycleRulesEngine::build(&[LifecyclePolicy {
            id: rule_set.id.clone(),
            name: rule_set.name.clone(),
            rego_source: detail.revision.rego_source.clone(),
        }])
        .map_err(|error| {
            AppError::validation_refused(
                crate::error_reasons::lifecycle::RULE_COMPILE_FAILED,
                format!("lifecycle rule {} failed to compile: {error}", rule_set.id),
            )
        })?;
        let mut evaluator = engine.evaluator();

        let excluded = self
            .services
            .customization
            .lifecycle_evaluation
            .list_exclusions(Some(&rule_set.id))
            .await?;

        // Each (subject, evaluation key) this walk evaluated.
        let mut in_scope: HashSet<(String, String)> = HashSet::new();
        // Users are read once for the whole rule, not per chunk: the roster is
        // small and bounded, and one snapshot keeps every subject in the run
        // resolving names against the same view, exactly like the clock.
        let usernames = self.lifecycle_usernames_by_id().await?;
        // The watch gate is whole-instance and, like the roster, is read once
        // per rule rather than per chunk.
        let watch_context = self.lifecycle_watch_context().await?;
        // The fact groups with a read of their own are read only for a rule
        // that names one of their facts.
        let fact_loads = super::list_facts::LifecycleFactLoads::for_rule(
            &detail.revision.rego_source,
            &rule_set.id,
        );
        // A rule that reads no presence fact is evaluated from inventories
        // that never probe a file; one that may read one gets probed ones.
        let probes_presence =
            rule_may_read_file_presence(&detail.revision.rego_source, &rule_set.id);
        // A cached inventory serves this rule unless the rule needs presence
        // and that inventory was read without it.
        let serves = |inventory: &Arc<LifecycleTitleEpisodeInventory>| {
            !probes_presence || inventory.presence_probed()
        };

        // The levels the rule acts at, read off the heads it defines. A rule
        // with title heads alone never loads a season or an episode.
        let levels = detail.declared_actions.levels();
        let narrow_levels: Vec<_> = levels
            .iter()
            .copied()
            .filter(|level| *level != scryer_rules::lifecycle::LifecycleSubjectKind::Title)
            .collect();
        let evaluates_titles =
            levels.contains(&scryer_rules::lifecycle::LifecycleSubjectKind::Title);
        // Whether two of the rule's declared heads at different levels can
        // conflict. A rule where none can keeps no decisions and writes no
        // conflict marker.
        let cross_level =
            super::cross_level::cross_level_conflict_possible(&detail.declared_actions);
        // Whether any two of the rule's declared heads can conflict. The
        // evaluations of a title that adds a quality profile decide parts of
        // one decision, so their decisions pair whenever two heads can.
        let heads_can_conflict = detail.declared_actions.heads.iter().any(|head| {
            detail
                .declared_actions
                .heads
                .iter()
                .any(|other| head.conflicts(*other))
        });
        // Read once per rule pass for every candidate's started delete.
        let mut started_reads = super::action_execution::StartedDeleteReads::default();
        // A facet turned off for the instance is frozen: its titles are not
        // evaluated and its candidates are left as they are. Read once per
        // rule pass.
        let disabled_facets = self.disabled_facets().await?;
        // Read once per pass. A title has more than one evaluation only when
        // some library adds a quality profile.
        let quality_profiles = match batch_cache.quality_profiles.clone() {
            Some(known) => known,
            None => {
                let known = LifecyclePassQualityProfiles {
                    any_added: !self.added_profile_keys().await?.is_empty(),
                    profiles: Arc::new(self.lifecycle_quality_profiles().await?),
                };
                batch_cache.quality_profiles = Some(known.clone());
                known
            }
        };
        let (tag_definitions, follows_library_rules) = if detail.declared_actions.marks_file_tags()
        {
            let (definitions, follows) = self.rule_file_tag_definitions(detail).await?;
            (Some(definitions), follows)
        } else {
            (None, false)
        };
        let accepted_formats = match (follows_library_rules, &batch_cache.accepted_formats) {
            (false, _) => None,
            (true, Some(known)) => Some(known.clone()),
            (true, None) => {
                let known = Arc::new(self.file_tag_accepted_formats().await?);
                batch_cache.accepted_formats = Some(known.clone());
                Some(known)
            }
        };
        let tag_repo = if tag_definitions.is_some()
            && apply_file_tags
            && rule_set.state == scryer_domain::LifecycleRuleState::Enabled
            && detail.action_refusal.is_none()
        {
            Some(self.file_tag_repository()?)
        } else {
            None
        };
        let checkpoint_tags =
            tag_repo.is_some() && matches!(scope, LifecycleEvaluationScope::Library);
        // The revision, frozen facets and exclusions determine which
        // subjects the saved pages could have reached.
        let mut exclusion_ids: Vec<_> = excluded.iter().map(|entry| entry.id.as_str()).collect();
        exclusion_ids.sort_unstable();
        let exclusions_hash = blake3::hash(exclusion_ids.join(",").as_bytes());
        // Pages judged by other lists are judged again. A rule with lists of
        // its own keeps the cursor it had.
        let formats_hash = match &accepted_formats {
            Some(accepted) => format!(":{}", accepted.digest(&rule_set.library_ids)?),
            None => String::new(),
        };
        let checkpoint_prefix = format!(
            "{}:{}:{exclusions_hash}{formats_hash}|",
            rule_set.current_revision_number,
            disabled_facets
                .iter()
                .map(|facet| facet.as_str())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect::<Vec<_>>()
                .join(",")
        );
        let resume_tags_after = if let (true, Some(repo)) = (checkpoint_tags, tag_repo) {
            match repo.rule_file_tag_cursor(&rule_set.id).await? {
                Some(cursor) => match cursor
                    .strip_prefix(&checkpoint_prefix)
                    .filter(|after| !after.is_empty())
                {
                    Some(after) => Some(after.to_owned()),
                    None => {
                        if !repo
                            .reconcile_rule_file_tags(rule_set, &[], Some(""), evaluation_time)
                            .await?
                        {
                            return Ok(());
                        }
                        None
                    }
                },
                // Staged absences reference the checkpoint row and are
                // deleted with it, so there is nothing to clear here.
                None => None,
            }
        } else {
            None
        };
        let fresh_tag_walk = checkpoint_tags && resume_tags_after.is_none();
        // Mixed rules still walk every title for their candidate membership.
        let tag_only = tag_definitions.is_some()
            && detail
                .declared_actions
                .heads
                .iter()
                .all(|head| head.marks_file_tags());
        let mut after_id = resume_tags_after.clone().filter(|_| tag_only);
        // A targeted run walks only its titles in the rule's libraries.
        let mut targeted = match scope {
            LifecycleEvaluationScope::Library => None,
            LifecycleEvaluationScope::Titles(titles) => Some(
                titles
                    .iter()
                    .filter(|title| {
                        rule_set.library_ids.is_empty()
                            || rule_set.library_ids.contains(&title.library_id)
                    })
                    .cloned()
                    .collect::<Vec<_>>(),
            ),
        };
        let shutdown = &self.restore_coordinator().shutdown_workers;
        let mut tag_walk_clean = true;
        loop {
            if checkpoint_tags && shutdown.is_cancelled() {
                return Ok(());
            }
            // Between pages only: every page that began is recorded whole. The
            // walk did not see every subject, so nothing is closed as out of
            // scope.
            if follow
                .as_deref()
                .is_some_and(LifecycleEvaluationFollow::stop_requested)
            {
                counts.stopped = true;
                return Ok(());
            }
            let mut selected = match targeted.as_mut() {
                Some(titles) => {
                    let take = titles.len().min(LIFECYCLE_EVALUATION_TITLE_CHUNK);
                    titles.drain(..take).collect::<Vec<_>>()
                }
                // The rule's libraries filter in the page read (none means all).
                None => {
                    self.services
                        .catalog
                        .titles
                        .list_page_after_id_in_libraries(
                            after_id.clone(),
                            &rule_set.library_ids,
                            &disabled_facets,
                            LIFECYCLE_EVALUATION_TITLE_CHUNK,
                        )
                        .await?
                }
            };
            if selected.is_empty() {
                break;
            }
            after_id = selected.last().map(|title| title.id.clone());
            if !disabled_facets.is_empty() {
                selected.retain(|title| !disabled_facets.contains(&title.facet));
                if selected.is_empty() {
                    continue;
                }
            }
            let chunk = selected.as_slice();
            let files_by_title = self.lifecycle_files_for_titles(chunk).await?;
            let series_movies_by_title = self.lifecycle_series_movies_for_titles(chunk).await?;
            let requesters_by_title = self.lifecycle_requesters_for_titles(chunk).await?;
            let signals_by_title = self
                .lifecycle_watch_signals_for_titles(&watch_context, chunk)
                .await?;
            let (chunk_watch_context, audience_by_title) = self
                .lifecycle_audience_plays_for_titles(&watch_context, chunk)
                .await;
            // A claim store that cannot be read poisons the claim facts for the
            // whole chunk rather than failing the rule: the facts then read
            // unknown, and any rule that touches one is held. Failing the pass
            // instead would stop every *other* rule too, including the ones
            // that never mention a lease.
            let claims_by_title = match self.lifecycle_claims_for_titles(chunk).await {
                Ok(claims) => Some(claims),
                Err(error) => {
                    tag_walk_clean = false;
                    warn!(
                        rule_set_id = rule_set.id.as_str(),
                        error = %error,
                        "could not read lifecycle claims; claim facts are unknown for this chunk"
                    );
                    None
                }
            };
            let lists_by_title = self
                .lifecycle_list_facts_loading(chunk, fact_loads, &watch_context, evaluation_time)
                .await;
            // The chunk's shows the pass has not read yet are read together. A
            // show the batch could not build loads on its own below, as before.
            let uncached: Vec<Title> = chunk
                .iter()
                .filter(|title| !batch_cache.inventories.get(&title.id).is_some_and(serves))
                .cloned()
                .collect();
            let mut chunk_inventories = self
                .lifecycle_load_title_episode_inventories(
                    &uncached,
                    if probes_presence {
                        FilePresence::Probe(Some(&mut batch_cache.file_presence))
                    } else {
                        FilePresence::Skip
                    },
                )
                .await;
            // The chunk's quality profiles, in one read, only when some
            // library adds one.
            let effective_by_title = if quality_profiles.any_added {
                let title_ids: Vec<String> = chunk.iter().map(|title| title.id.clone()).collect();
                self.services
                    .library
                    .quality_profile_slots
                    .effective_profile_slots_for_titles(&title_ids)
                    .await?
            } else {
                HashMap::new()
            };
            // Every title of the chunk has its subjects built first, so the
            // step rows of the chunk's candidates are read together before
            // any subject is reconciled.
            let mut prepared = Vec::with_capacity(chunk.len());
            for title in chunk {
                // The whole-title evaluation of a title that adds a quality
                // profile is evaluated even for a rule it may not decide: when
                // it is unknown or conflicts for a subject, every quality
                // profile's evaluation of that subject holds.
                let evaluations: Vec<_> = super::profile_evaluations::title_evaluations(
                    quality_profiles.profiles.main_id_of(title).as_deref(),
                    effective_by_title.get(&title.id).map(Vec::as_slice),
                    &quality_profiles.profiles,
                )
                .into_iter()
                .filter_map(|evaluation| {
                    if evaluation.may_decide(&detail.declared_actions) {
                        Some((evaluation, false))
                    } else if evaluation.heads
                        == super::profile_evaluations::LifecycleEvaluationHeads::WholeTitle
                    {
                        Some((evaluation, true))
                    } else {
                        None
                    }
                })
                .collect();
                let files = files_by_title
                    .get(&title.id)
                    .map(Vec::as_slice)
                    .unwrap_or_default();
                let people = LifecycleTitlePeople::from_requesters(
                    requesters_by_title.get(&title.id),
                    &usernames,
                );
                let watch = LifecycleTitleWatch {
                    context: &chunk_watch_context,
                    signals: signals_by_title.get(&title.id).map(Vec::as_slice),
                    audience: audience_by_title.get(&title.id).map(Vec::as_slice),
                };
                let claims = LifecycleTitleClaims {
                    claims: claims_by_title
                        .as_ref()
                        .and_then(|claims| claims.get(&title.id))
                        .map(Vec::as_slice),
                    store_readable: claims_by_title.is_some(),
                };
                // A movie has no seasons or episodes: only its title is a
                // subject. A show's subjects come from one episode inventory,
                // read once for every evaluation of the title.
                let inventory = if title.facet == scryer_domain::MediaFacet::Movie {
                    None
                } else if let Some(inventory) = batch_cache
                    .inventories
                    .get(&title.id)
                    .filter(|inventory| serves(inventory))
                {
                    Some(inventory.clone())
                } else {
                    let inventory = match chunk_inventories.remove(&title.id) {
                        Some(inventory) => inventory,
                        None if probes_presence => {
                            self.lifecycle_load_title_episode_inventory_for_pass(
                                title,
                                &mut batch_cache.file_presence,
                            )
                            .await?
                        }
                        None => {
                            self.load_title_episode_inventory(title, FilePresence::Skip)
                                .await?
                        }
                    };
                    // A probed inventory replaces an unprobed one in
                    // place: it serves every later rule.
                    if batch_cache.inventories.contains_key(&title.id)
                        || batch_cache.inventories.len() < LIFECYCLE_EVALUATION_TITLE_CHUNK
                    {
                        batch_cache
                            .inventories
                            .insert(title.id.clone(), inventory.clone());
                    }
                    Some(inventory)
                };
                let series_movies = series_movies_by_title
                    .get(&title.id)
                    .map(Vec::as_slice)
                    .unwrap_or_default();
                let library = libraries
                    .get(&title.library_id)
                    .cloned()
                    .unwrap_or_else(|| LifecycleLibraryRef {
                        keep_replaced_files: false,
                        id: title.library_id.clone(),
                        name: String::new(),
                    });
                let mut prepared_evaluations = Vec::with_capacity(evaluations.len());
                for (evaluation, observe) in evaluations {
                    // Each evaluation sees its own files: every file of the
                    // title, or one quality profile's, grouped in memory.
                    let evaluation_files = evaluation.files_of(files);
                    let files = evaluation_files.as_ref();
                    let mut subjects = Vec::new();
                    match &inventory {
                        None => {
                            if evaluates_titles {
                                subjects = self
                                    .lifecycle_subjects_for_title(
                                        scryer_domain::LifecycleRuleSubjectKind::Title,
                                        title,
                                        files,
                                    )
                                    .await?;
                            }
                        }
                        Some(inventory) => {
                            let inventory = match &evaluation.files {
                                None => inventory.clone(),
                                Some(profile) => inventory.for_profile(profile),
                            };
                            // The title subject is built whenever the rule acts
                            // at any level: a season or episode is evaluated
                            // beside it.
                            let needs_title = evaluates_titles || !narrow_levels.is_empty();
                            if needs_title {
                                subjects.extend(self.lifecycle_subjects_from_episode_inventory(
                                    scryer_domain::LifecycleRuleSubjectKind::Title,
                                    title,
                                    files,
                                    &inventory,
                                )?);
                            }
                            for level in &narrow_levels {
                                subjects.extend(self.lifecycle_subjects_from_episode_inventory(
                                    level_scope(*level),
                                    title,
                                    files,
                                    &inventory,
                                )?);
                            }
                        }
                    }
                    // The title's own input, beside which its seasons and
                    // episodes are evaluated. Built once per evaluation, and
                    // only for a rule that acts below the title.
                    let mut title_input = None;
                    if !narrow_levels.is_empty()
                        && let Some(title_subject) = subjects.iter().find(|subject| {
                            subject.kind == scryer_domain::LifecycleRuleSubjectKind::Title
                        })
                    {
                        let mut input = build_subject_input(
                            evaluation_time,
                            title,
                            &library,
                            title_subject,
                            people,
                            watch,
                            claims,
                            series_movies,
                        );
                        input.quality_profile = evaluation.quality_profile.clone();
                        super::list_facts::apply_list_facts(&mut input, &lists_by_title, &title.id);
                        super::list_facts::apply_watchlist_and_metadata_facts(
                            &mut input,
                            &lists_by_title,
                            &title.id,
                            people,
                        );
                        self.lifecycle_pass_storage_facts(
                            &mut batch_cache.storage,
                            &mut input.facts,
                            &title_subject.files,
                            LifecycleStorageRead::Sampled(evaluation_time),
                        )
                        .await;
                        title_input = Some(input);
                    }
                    if !evaluates_titles {
                        subjects.retain(|subject| {
                            subject.kind != scryer_domain::LifecycleRuleSubjectKind::Title
                        });
                    }
                    prepared_evaluations.push(PreparedLifecycleEvaluation {
                        evaluation,
                        observe,
                        subjects,
                        title_input,
                    });
                }
                prepared.push((
                    title,
                    prepared_evaluations,
                    people,
                    watch,
                    claims,
                    series_movies,
                ));
            }
            // The chunk's live candidates, read together rather than once per
            // subject as each is reconciled.
            let chunk_subjects: Vec<&super::subjects::LifecycleSubject> = prepared
                .iter()
                .flat_map(|(_, evaluations, ..)| evaluations)
                .flat_map(|evaluation| &evaluation.subjects)
                .collect();
            let chunk_live = self
                .lifecycle_chunk_live_candidates(&rule_set.id, chunk_subjects.into_iter())
                .await;
            // Only a rule that deletes media can have a delete under way.
            if detail.declared_actions.destructive {
                let revision_number = detail.rule_set.current_revision_number;
                let candidates = chunk_live
                    .found
                    .iter()
                    .filter(|candidate| candidate.revision_number == revision_number)
                    .cloned()
                    .collect();
                self.lifecycle_read_ahead_started_delete_steps(candidates, &mut started_reads)
                    .await;
            }
            // The finished memberships of the chunk's subjects, read together
            // rather than once per subject and evaluation. A revision that
            // only tags files finishes no sequence on a title with one
            // quality profile.
            let mut chunk_completions = self
                .lifecycle_chunk_completions(
                    &rule_set.id,
                    detail.rule_set.current_revision_number,
                    prepared
                        .iter()
                        .flat_map(|(_, evaluations, ..)| evaluations)
                        .filter(|evaluation| {
                            !tag_only
                                || evaluation.evaluation.heads
                                    != super::profile_evaluations::LifecycleEvaluationHeads::All
                        })
                        .flat_map(|evaluation| &evaluation.subjects),
                )
                .await;
            let mut page_writes = LifecyclePageWrites::default();
            // One entry per evaluation of each title: cross-level markers
            // pair the subjects one evaluation decided.
            let mut tag_page = Vec::new();
            let mut page_titles: Vec<LifecyclePageEntry<'_>> = Vec::with_capacity(prepared.len());
            for (title, evaluations, people, watch, claims, series_movies) in prepared {
                // A title that adds a quality profile lists its whole-title
                // evaluation first, so its verdict is known before any
                // quality profile's evaluation of the title is reconciled.
                let multi = evaluations.iter().any(|prepared| {
                    prepared.evaluation.heads
                        != super::profile_evaluations::LifecycleEvaluationHeads::All
                });
                let track = cross_level || (multi && heads_can_conflict);
                let tag_definitions = tag_definitions.as_ref().filter(|_| {
                    resume_tags_after
                        .as_ref()
                        .is_none_or(|cursor| &title.id > cursor)
                });
                let mut tag_title = super::file_tags::RuleFileTagTitle::default();
                let mut whole_decided = LifecycleWholeTitleDecided::new();
                for PreparedLifecycleEvaluation {
                    evaluation,
                    observe,
                    subjects,
                    title_input,
                } in evaluations
                {
                    let kind = match evaluation.heads {
                        super::profile_evaluations::LifecycleEvaluationHeads::All => {
                            LifecyclePageEntryKind::Single
                        }
                        super::profile_evaluations::LifecycleEvaluationHeads::WholeTitle => {
                            LifecyclePageEntryKind::Whole
                        }
                        super::profile_evaluations::LifecycleEvaluationHeads::QualityProfile => {
                            LifecyclePageEntryKind::QualityProfile
                        }
                    };
                    let title_index = page_titles.len();
                    // The title's plays, grouped by episode once for a show's
                    // many subjects. A movie has one subject and no episodes.
                    let episode_watch = (subjects.len() > 1)
                        .then(|| super::facts::LifecycleEpisodeWatchIndex::new(watch));
                    // The title's own document, prepared once for all of its
                    // seasons and episodes, and dropped with the title rather
                    // than held for the chunk.
                    let title_document = title_input
                        .as_ref()
                        .and_then(scryer_rules::lifecycle::LifecycleTitleDocument::prepare);
                    let mut decisions: Vec<LifecycleSubjectDecision> = Vec::new();
                    // A subject that failed or lost a write this pass is missing
                    // from `decisions`, so its partners cannot be judged free of
                    // it: markers may then be set but never cleared.
                    let mut incomplete = false;
                    for subject in subjects {
                        if !observe {
                            in_scope
                                .insert((subject.id.clone(), evaluation.stored_key().to_string()));
                        }
                        let live = chunk_live.active_for(&subject, evaluation.stored_key());
                        // The whole title is judged as it was before a
                        // delete one of its quality profiles began.
                        let siblings = (kind == LifecyclePageEntryKind::Whole
                            && detail.declared_actions.destructive)
                            .then(|| chunk_live.others_for(&subject, evaluation.stored_key()));
                        let role = match kind {
                            LifecyclePageEntryKind::Single => LifecycleWholeTitleRole::Single,
                            LifecyclePageEntryKind::Whole => LifecycleWholeTitleRole::Whole {
                                observe,
                                decided: &mut whole_decided,
                            },
                            LifecyclePageEntryKind::QualityProfile => {
                                LifecycleWholeTitleRole::QualityProfile {
                                    whole_decided: &whole_decided,
                                }
                            }
                        };
                        let excluded_subject = subject.excluded_by(&title.id, &excluded);
                        page_writes.begin_subject(title_index);
                        let mut file_tag_checks = None;
                        let result = self
                            .reconcile_lifecycle_title(
                                track,
                                role,
                                detail,
                                &mut evaluator,
                                title,
                                &evaluation,
                                &quality_profiles.profiles,
                                &subject,
                                live,
                                siblings,
                                title_input.as_ref(),
                                title_document.as_ref(),
                                people,
                                watch,
                                episode_watch.as_ref(),
                                claims,
                                &lists_by_title,
                                series_movies,
                                libraries,
                                excluded_subject,
                                evaluation_time,
                                &mut batch_cache.storage,
                                &mut started_reads,
                                &mut chunk_completions,
                                counts,
                                &mut incomplete,
                                &mut page_writes,
                                &mut file_tag_checks,
                                tag_only,
                            )
                            .await;
                        if let Some(definitions) = tag_definitions
                            && !observe
                            && kind != LifecyclePageEntryKind::QualityProfile
                            && !excluded_subject
                            && detail.declared_actions.heads.iter().any(|head| {
                                head.marks_file_tags() && level_scope(head.level()) == subject.kind
                            })
                        {
                            match tag_title.record_subject(
                                title,
                                &subject.files,
                                result.as_ref().ok().and(file_tag_checks.as_deref()),
                                definitions,
                                accepted_formats
                                    .as_deref()
                                    .and_then(|accepted| accepted.of(&title.library_id)),
                            ) {
                                Ok(Some(FileTagPreviewStatus::Marked)) if tag_only => {
                                    counts.no_match -= 1;
                                    counts.matched += 1;
                                }
                                Ok(Some(FileTagPreviewStatus::Indeterminate)) if tag_only => {
                                    counts.no_match -= 1;
                                    counts.unknown += 1;
                                }
                                Ok(_) => {}
                                Err(error) => {
                                    if tag_only {
                                        counts.no_match -= 1;
                                    }
                                    counts.errors += 1;
                                    counts.failed_titles.insert(title.id.clone());
                                    warn!(rule_set_id = %rule_set.id, title_id = %title.id, %error,
                                        "could not decide lifecycle file tags for one subject");
                                }
                            }
                        }
                        match result {
                            Ok(decision) => {
                                page_writes.end_subject(decision.as_ref().map(|_| decisions.len()));
                                decisions.extend(decision);
                            }
                            Err(error) => {
                                // One subject's write or evaluation failing is
                                // bounded to that subject: the rule keeps going
                                // and the count carries the failure into the run
                                // row.
                                incomplete = true;
                                page_writes.fail_subject();
                                counts.errors += 1;
                                counts.failed_titles.insert(title.id.clone());
                                warn!(
                                    rule_set_id = rule_set.id.as_str(),
                                    title_id = title.id.as_str(),
                                    error = %error,
                                    "lifecycle evaluation failed for one subject"
                                );
                            }
                        }
                    }
                    page_titles.push(LifecyclePageEntry {
                        title,
                        kind,
                        track,
                        decisions,
                        incomplete,
                        dropped: HashSet::new(),
                    });
                }
                if tag_repo.is_some() && tag_definitions.is_some() {
                    let inventory = files_by_title.get(&title.id).map_or(&[][..], Vec::as_slice);
                    tag_page.extend(tag_title.into_files(title, inventory, fresh_tag_walk));
                }
            }
            self.apply_lifecycle_page_writes(&rule_set.id, page_writes, &mut page_titles, counts)
                .await;
            for entry in &mut page_titles {
                if !entry.dropped.is_empty() {
                    let dropped = std::mem::take(&mut entry.dropped);
                    let mut index = 0;
                    entry.decisions.retain(|_| {
                        let keep = !dropped.contains(&index);
                        index += 1;
                        keep
                    });
                }
            }
            // The evaluations of one title are consecutive entries.
            let mut start = 0;
            while start < page_titles.len() {
                let title_id = page_titles[start].title.id.as_str();
                let end = page_titles[start..]
                    .iter()
                    .position(|entry| entry.title.id != title_id)
                    .map_or(page_titles.len(), |offset| start + offset);
                let group = &page_titles[start..end];
                start = end;
                for (index, entry) in group.iter().enumerate() {
                    if !entry.track {
                        continue;
                    }
                    let (desired, may_clear) = lifecycle_title_markers(group, index, cross_level);
                    if let Err(error) = self
                        .mark_cross_level_conflicts(
                            &entry.decisions,
                            desired,
                            may_clear,
                            evaluation_time,
                            entry.title,
                            &mut counts.changes,
                        )
                        .await
                    {
                        counts.errors += 1;
                        counts.failed_titles.insert(entry.title.id.clone());
                        warn!(
                            rule_set_id = rule_set.id.as_str(),
                            title_id = entry.title.id.as_str(),
                            error = %error,
                            "could not record a lifecycle cross-level conflict"
                        );
                    }
                }
            }
            tag_walk_clean &= counts.errors == 0;
            let checkpoint = after_id
                .as_deref()
                .filter(|_| checkpoint_tags && tag_walk_clean)
                .map(|id| format!("{checkpoint_prefix}{id}"));
            if let Some(repo) = tag_repo
                && !repo
                    .reconcile_rule_file_tags(
                        rule_set,
                        &tag_page,
                        checkpoint.as_deref(),
                        evaluation_time,
                    )
                    .await?
            {
                // A concurrent edit owns the next pass, including cleanup.
                return Ok(());
            }
            if let Some(follow) = follow.as_deref_mut() {
                follow.advance(chunk.len()).await;
            }
        }

        // Only a walk of the whole scope knows which subjects left it.
        if matches!(scope, LifecycleEvaluationScope::Library) {
            self.cancel_out_of_scope_lifecycle_candidates(
                &rule_set.id,
                detail.rule_set.current_revision_number,
                &in_scope,
                &disabled_facets,
                evaluation_time,
                counts,
            )
            .await?;
        }

        if let (true, Some(repo)) = (checkpoint_tags, tag_repo) {
            // Only a clean walk that began here can retire an unreached
            // mark. An earlier page may have changed while a walk was paused.
            if fresh_tag_walk && tag_walk_clean && counts.errors == 0 {
                let mut after = String::new();
                loop {
                    if shutdown.is_cancelled() {
                        return Ok(());
                    }
                    let Some(cursor) = repo
                        .sweep_unreached_rule_file_tags(rule_set, &disabled_facets, &after)
                        .await?
                    else {
                        break;
                    };
                    after = cursor;
                }
            }
            // A completed walk always starts over next time, even if some
            // subjects failed. Early returns keep the interruption checkpoint.
            repo.reconcile_rule_file_tags(rule_set, &[], Some(""), evaluation_time)
                .await?;
        }

        Ok(())
    }

    /// The live candidates of the rule for a chunk's subjects, one read per
    /// subject kind. A kind whose read failed is left out: its subjects then
    /// read their own candidate, and their own step rows, when reconciled.
    async fn lifecycle_chunk_live_candidates<'s>(
        &self,
        rule_set_id: &str,
        subjects: impl Iterator<Item = &'s super::subjects::LifecycleSubject>,
    ) -> LifecycleChunkLiveCandidates {
        // A subject evaluated once per quality profile is read once.
        let mut ids_by_kind: HashMap<&'static str, Vec<String>> = HashMap::new();
        let mut seen: HashSet<(&'static str, &str)> = HashSet::new();
        for subject in subjects {
            let kind = subject.kind.as_storage_str();
            if seen.insert((kind, subject.id.as_str())) {
                ids_by_kind
                    .entry(kind)
                    .or_default()
                    .push(subject.id.clone());
            }
        }
        let mut live = LifecycleChunkLiveCandidates::default();
        for (kind, ids) in ids_by_kind {
            match self
                .services
                .customization
                .lifecycle_evaluation
                .list_active_subject_candidates(rule_set_id, kind, &ids)
                .await
            {
                Ok(found) => {
                    live.read_kinds.insert(kind);
                    for candidate in found {
                        // The single-subject read answers with the highest
                        // match generation; so does this.
                        match live.by_subject.entry((
                            kind,
                            candidate.subject_id.clone(),
                            candidate.profile_slot.clone(),
                        )) {
                            std::collections::hash_map::Entry::Occupied(mut held) => {
                                if candidate.match_generation > held.get().match_generation {
                                    held.insert(candidate.clone());
                                }
                            }
                            std::collections::hash_map::Entry::Vacant(slot) => {
                                live.keys_by_subject
                                    .entry((kind, candidate.subject_id.clone()))
                                    .or_default()
                                    .push(candidate.profile_slot.clone());
                                slot.insert(candidate.clone());
                            }
                        }
                        live.found.push(candidate);
                    }
                }
                Err(error) => debug!(
                    rule_set_id,
                    error = %error,
                    "could not read a chunk's lifecycle candidates ahead; each reads its own"
                ),
            }
        }
        live
    }

    /// The finished memberships of the rule's current revision for a
    /// chunk's subjects, one read per subject kind. A kind whose read failed
    /// is left out: its subjects then read their own when reconciled.
    async fn lifecycle_chunk_completions<'s>(
        &self,
        rule_set_id: &str,
        revision_number: i64,
        subjects: impl Iterator<Item = &'s super::subjects::LifecycleSubject>,
    ) -> LifecycleChunkCompletions {
        let mut ids_by_kind: HashMap<&'static str, Vec<String>> = HashMap::new();
        let mut seen: HashSet<(&'static str, &str)> = HashSet::new();
        for subject in subjects {
            let kind = subject.kind.as_storage_str();
            if seen.insert((kind, subject.id.as_str())) {
                ids_by_kind
                    .entry(kind)
                    .or_default()
                    .push(subject.id.clone());
            }
        }
        let mut completions = LifecycleChunkCompletions::default();
        for (kind, ids) in ids_by_kind {
            match self
                .services
                .customization
                .lifecycle_evaluation
                .list_active_sequence_completions_for_subjects(
                    rule_set_id,
                    revision_number,
                    kind,
                    &ids,
                )
                .await
            {
                Ok(found) => {
                    completions.read_kinds.insert(kind);
                    for membership in found {
                        completions
                            .by_subject
                            .entry((kind, membership.subject_id.clone()))
                            .or_default()
                            .push(membership);
                    }
                }
                Err(error) => debug!(
                    rule_set_id,
                    error = %error,
                    "could not read a chunk's finished lifecycle memberships ahead; each reads its own"
                ),
            }
        }
        completions
    }

    /// Record on each of one title's live candidates whether the rule decided
    /// a conflicting action for a subject that encloses it or that it
    /// encloses, from the decisions this evaluation already made.
    ///
    /// The marker only ever holds: the executor blocks a marked candidate with
    /// [`super::execution_reason::ACTIONS_CONFLICT`] before building any step,
    /// and an evaluation that finds the conflict gone clears it, after which
    /// the candidate runs through the full execution recheck as any other. A
    /// row is written only when its marker changes, with the same
    /// compare-and-set every other evaluator write uses, and one title's
    /// changes land together in one transaction. With `may_clear` unset, some
    /// subject of the title is missing from `decisions`, and no marker is
    /// cleared.
    async fn mark_cross_level_conflicts(
        &self,
        decisions: &[LifecycleSubjectDecision],
        desired: Vec<(usize, Option<scryer_domain::LifecycleActionsConflict>)>,
        may_clear: bool,
        evaluation_time: DateTime<Utc>,
        title: &Title,
        date_changes: &mut LifecycleDeletionDateChanges,
    ) -> AppResult<()> {
        let changes: Vec<(String, Option<scryer_domain::LifecycleActionsConflict>)> = desired
            .into_iter()
            .filter_map(|(index, desired)| {
                let candidate = decisions[index].candidate.as_ref()?;
                let changed =
                    candidate.actions_conflict != desired && (desired.is_some() || may_clear);
                changed.then(|| (candidate.id.clone(), desired))
            })
            .collect();
        if changes.is_empty() {
            return Ok(());
        }
        self.services
            .customization
            .lifecycle_evaluation
            .set_candidate_actions_conflicts(&changes, EVALUATOR_WRITABLE_STATES, evaluation_time)
            .await?;
        // A conflicting candidate is held, so its date leaves the poster or
        // returns to it.
        date_changes.record(&title.library_id, &title.id);
        Ok(())
    }

    /// Close the rule's live candidates whose subject is no longer in its
    /// selection.
    ///
    /// Reconciliation above only ever visits titles the rule is *currently*
    /// scoped to, so a candidate whose title fell out of that selection — the
    /// rule was re-scoped away from its library, or the title left the catalog
    /// — is never looked at again: it stays live forever, keeps inflating the
    /// count destructive arming makes an operator acknowledge, and (before the
    /// executor's own scope recheck) was still executable. This is the sweep
    /// that closes it, with a reason that says why.
    ///
    /// The read is bounded by [`EVALUATOR_WRITABLE_STATES`], so a leased
    /// (`executing`) candidate is not even listed, and each cancel is the same
    /// compare-and-set every other evaluator write uses: a row another writer
    /// moved in the meantime is left alone and re-examined next pass. Out-of-
    /// scope cancels are counted with the rule's other cancels — that is what
    /// they are.
    async fn cancel_out_of_scope_lifecycle_candidates(
        &self,
        rule_set_id: &str,
        revision_number: i64,
        in_scope: &HashSet<(String, String)>,
        disabled_facets: &[scryer_domain::MediaFacet],
        evaluation_time: DateTime<Utc>,
        counts: &mut RuleCounts,
    ) -> AppResult<()> {
        let candidates = &self.services.customization.lifecycle_evaluation;
        let live = candidates
            .list_candidates(&LifecycleCandidateQuery {
                rule_set_id: Some(rule_set_id.to_string()),
                states: EVALUATOR_WRITABLE_STATES.to_vec(),
                ..Default::default()
            })
            .await?;
        let subjects_in_scope: HashSet<&str> = in_scope
            .iter()
            .map(|(subject_id, _)| subject_id.as_str())
            .collect();
        // An added quality profile's delete switches the profile off before
        // it deletes the files, so its evaluation is gone while the delete is
        // under way. Such a candidate is left to its own execution, which
        // goes on only while the profile stays switched off. Its steps are
        // read for every such candidate at once. A candidate of an earlier
        // revision of the rule can no longer run, so it closes like any other.
        let switching_off: Vec<&scryer_domain::LifecycleCandidate> = live
            .iter()
            .filter(|candidate| {
                candidate.revision_number == revision_number
                    && scryer_domain::ProfileSlot::parse_added(&candidate.profile_slot).is_some()
                    && subjects_in_scope.contains(candidate.subject_id.as_str())
                    && !in_scope
                        .contains(&(candidate.subject_id.clone(), candidate.profile_slot.clone()))
            })
            .collect();
        let mut switched_off_by_own_step: HashSet<&str> = HashSet::new();
        for page in switching_off.chunks(100) {
            let keys: Vec<crate::ports::LifecycleActionStepCandidateKey> = page
                .iter()
                .map(|candidate| crate::ports::LifecycleActionStepCandidateKey {
                    candidate_id: candidate.id.clone(),
                    match_generation: candidate.match_generation,
                    revision_number: candidate.revision_number,
                })
                .collect();
            let steps = candidates.list_action_steps_for_candidates(&keys).await?;
            for candidate in page {
                let Some(profile) =
                    scryer_domain::ProfileSlot::parse_added(&candidate.profile_slot)
                else {
                    continue;
                };
                if steps.iter().any(|run| {
                    run.key.candidate_id == candidate.id
                        && run.key.match_generation == candidate.match_generation
                        && run.key.revision_number == candidate.revision_number
                        && super::profile_evaluations::own_profile_switch_off(run, &profile)
                            .is_some()
                }) {
                    switched_off_by_own_step.insert(candidate.id.as_str());
                }
            }
        }

        let mut closing: Vec<(&LifecycleCandidate, &'static str)> = Vec::new();
        for candidate in &live {
            if in_scope.contains(&(candidate.subject_id.clone(), candidate.profile_slot.clone())) {
                continue;
            }
            if switched_off_by_own_step.contains(candidate.id.as_str()) {
                continue;
            }
            // A candidate of an evaluation the title no longer has (a
            // quality profile switched off or removed, or the title back to
            // its main profile alone) closes like a subject that left scope,
            // with a reason that says so.
            let reason = if subjects_in_scope.contains(candidate.subject_id.as_str()) {
                candidate_reason::QUALITY_PROFILE_GONE
            } else {
                candidate_reason::OUT_OF_SCOPE
            };
            // Not walked because its facet is turned off, not because it left
            // the rule's scope: it keeps its state and clocks.
            if disabled_facets
                .iter()
                .any(|facet| facet.as_str() == candidate.facet)
            {
                continue;
            }
            closing.push((candidate, reason));
        }
        for page in closing.chunks(LIFECYCLE_CANDIDATE_WRITE_BATCH) {
            let writes: Vec<LifecycleCandidateWrite> = page
                .iter()
                .map(|(candidate, reason)| LifecycleCandidateWrite::Transition {
                    id: candidate.id.clone(),
                    state: LifecycleCandidateState::Canceled,
                    state_reason: (*reason).to_string(),
                    updated_at: evaluation_time,
                })
                .collect();
            let mut record = |candidate: &LifecycleCandidate| {
                counts.canceled += 1;
                counts
                    .changes
                    .record(&candidate.library_id, &candidate.title_id);
            };
            match candidates
                .apply_candidate_writes(&writes, EVALUATOR_WRITABLE_STATES)
                .await
            {
                Ok(landed) => {
                    for (&(candidate, _), landed) in page.iter().zip(landed) {
                        if landed {
                            record(candidate);
                        }
                    }
                }
                Err(error) => {
                    debug!(
                        rule_set_id,
                        error = %error,
                        rows = writes.len(),
                        "could not close a page of lifecycle candidates together; closing them one at a time"
                    );
                    for (&(candidate, _), write) in page.iter().zip(&writes) {
                        if self.make_lifecycle_candidate_write(write).await? {
                            record(candidate);
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Make one page's candidate writes, a bounded batch per transaction, and
    /// count each that landed. A batch never splits one subject's writes.
    /// When a batch fails, its rows are written one at a time; each that
    /// still fails counts against its own subject, whose later writes are
    /// skipped and whose decision is dropped from `entries`.
    async fn apply_lifecycle_page_writes(
        &self,
        rule_set_id: &str,
        mut page: LifecyclePageWrites,
        entries: &mut [LifecyclePageEntry<'_>],
        counts: &mut RuleCounts,
    ) {
        if page.writes.is_empty() {
            return;
        }
        let store = &self.services.customization.lifecycle_evaluation;
        let numbered = match self
            .number_lifecycle_page_creates(rule_set_id, &mut page.writes)
            .await
        {
            Ok(()) => true,
            Err(error) => {
                debug!(
                    rule_set_id,
                    error = %error,
                    "could not read a page's match generations together; each candidate reads its own"
                );
                false
            }
        };
        let mut start = 0;
        while start < page.writes.len() {
            let mut end = (start + LIFECYCLE_CANDIDATE_WRITE_BATCH).min(page.writes.len());
            while end < page.writes.len()
                && page.writes[end].subject == page.writes[end - 1].subject
            {
                end += 1;
            }
            let batch = &page.writes[start..end];
            start = end;
            let together = if numbered {
                let writes: Vec<LifecycleCandidateWrite> =
                    batch.iter().map(|write| write.write.clone()).collect();
                match store
                    .apply_candidate_writes(&writes, EVALUATOR_WRITABLE_STATES)
                    .await
                {
                    Ok(landed) => Some(landed),
                    Err(error) => {
                        debug!(
                            rule_set_id,
                            error = %error,
                            rows = batch.len(),
                            "could not write a page of lifecycle candidates together; writing them one at a time"
                        );
                        None
                    }
                }
            } else {
                None
            };
            if let Some(landed) = together {
                for (write, landed) in batch.iter().zip(landed) {
                    let entry = &mut entries[page.subjects[write.subject].entry];
                    count_lifecycle_write(write.effect, landed, entry, counts);
                }
                continue;
            }
            // Only a write of this replay stops the ones after it: a subject
            // that failed while it was reconciled had already decided these.
            let mut failed: Option<usize> = None;
            for write in batch {
                if failed == Some(write.subject) {
                    continue;
                }
                let subject = &mut page.subjects[write.subject];
                let entry = &mut entries[subject.entry];
                match self.make_lifecycle_candidate_write(&write.write).await {
                    Ok(landed) => count_lifecycle_write(write.effect, landed, entry, counts),
                    Err(error) => {
                        failed = Some(write.subject);
                        if let Some(decision) = subject.decision {
                            entry.dropped.insert(decision);
                        }
                        entry.incomplete = true;
                        if !std::mem::replace(&mut subject.failed, true) {
                            counts.errors += 1;
                            counts.failed_titles.insert(entry.title.id.clone());
                        }
                        warn!(
                            rule_set_id,
                            title_id = entry.title.id.as_str(),
                            error = %error,
                            "lifecycle evaluation failed for one subject"
                        );
                    }
                }
            }
        }
    }

    /// Give each candidate a page creates its subject's next match
    /// generation, read together. Terminal candidates count, so a subject's
    /// generations never repeat.
    async fn number_lifecycle_page_creates(
        &self,
        rule_set_id: &str,
        writes: &mut [LifecyclePageWrite],
    ) -> AppResult<()> {
        let mut ids_by_kind: HashMap<String, BTreeSet<String>> = HashMap::new();
        for write in writes.iter() {
            if let LifecycleCandidateWrite::Create(candidate) = &write.write {
                ids_by_kind
                    .entry(candidate.subject_kind.clone())
                    .or_default()
                    .insert(candidate.subject_id.clone());
            }
        }
        let mut latest: HashMap<(String, String), i64> = HashMap::new();
        for (kind, ids) in ids_by_kind {
            let ids: Vec<String> = ids.into_iter().collect();
            for (subject_id, generation) in self
                .services
                .customization
                .lifecycle_evaluation
                .max_subject_match_generations(rule_set_id, &kind, &ids)
                .await?
            {
                latest.insert((kind.clone(), subject_id), generation);
            }
        }
        for write in writes {
            if let LifecycleCandidateWrite::Create(candidate) = &mut write.write {
                let generation = latest
                    .entry((candidate.subject_kind.clone(), candidate.subject_id.clone()))
                    .or_insert(0);
                *generation += 1;
                candidate.match_generation = *generation;
            }
        }
        Ok(())
    }

    /// Make one candidate write on its own, and say whether it landed. A new
    /// candidate takes its subject's next match generation as it is now.
    async fn make_lifecycle_candidate_write(
        &self,
        write: &LifecycleCandidateWrite,
    ) -> AppResult<bool> {
        let store = &self.services.customization.lifecycle_evaluation;
        match write {
            LifecycleCandidateWrite::Create(candidate) => {
                let mut candidate = candidate.as_ref().clone();
                candidate.match_generation = store
                    .max_subject_match_generation(
                        &candidate.rule_set_id,
                        &candidate.subject_kind,
                        &candidate.subject_id,
                    )
                    .await?
                    + 1;
                store.create_candidate(&candidate).await?;
                Ok(true)
            }
            LifecycleCandidateWrite::Match(candidate_match) => {
                store
                    .record_candidate_match(
                        &candidate_match.id,
                        candidate_match.last_matched_at,
                        &candidate_match.reason_codes,
                        candidate_match.updated_at,
                    )
                    .await?;
                Ok(true)
            }
            LifecycleCandidateWrite::Hold {
                id,
                held_since,
                updated_at,
            } => {
                store.hold_candidate(id, *held_since, *updated_at).await?;
                Ok(true)
            }
            LifecycleCandidateWrite::Transition {
                id,
                state,
                state_reason,
                updated_at,
            } => {
                store
                    .transition_candidate_state(
                        id,
                        *state,
                        state_reason,
                        EVALUATOR_WRITABLE_STATES,
                        *updated_at,
                    )
                    .await
            }
        }
    }

    /// Reconcile one subject. Every branch is RFC 7.5 stated literally.
    ///
    /// A write whose outcome decides nothing further for the subject joins
    /// `writes`, made when the page ends; its tally is counted then.
    ///
    /// With `track` set, returns what was decided for the subject and its
    /// live candidate, for [`Self::mark_cross_level_conflicts`]. A subject
    /// this pass cannot decide (unknown, an error, or a leased candidate) is
    /// paired on the actions its candidate stored, so a conflict it took part
    /// in keeps holding the other side. `incomplete` is set when the subject
    /// errored or another writer won one of its writes, since its partners
    /// then cannot be judged free of it.
    #[allow(clippy::too_many_arguments)]
    async fn reconcile_lifecycle_title(
        &self,
        track: bool,
        mut role: LifecycleWholeTitleRole<'_>,
        detail: &LifecycleRuleSetDetail,
        evaluator: &mut LifecycleRulesEvaluator,
        title: &Title,
        evaluation_of: &super::profile_evaluations::LifecycleTitleEvaluation,
        quality_profiles: &super::profile_evaluations::LifecycleQualityProfiles,
        subject: &super::subjects::LifecycleSubject,
        live: Option<Option<LifecycleCandidate>>,
        siblings: Option<Option<Vec<LifecycleCandidate>>>,
        title_input: Option<&scryer_rules::lifecycle::LifecycleInput>,
        title_document: Option<&scryer_rules::lifecycle::LifecycleTitleDocument>,
        people: LifecycleTitlePeople<'_>,
        watch: LifecycleTitleWatch<'_>,
        episode_watch: Option<&super::facts::LifecycleEpisodeWatchIndex<'_>>,
        claims: LifecycleTitleClaims<'_>,
        lists: &super::list_facts::LifecycleListFacts,
        series_movies: &[LifecycleSeriesMovieDoc],
        libraries: &HashMap<String, LifecycleLibraryRef>,
        excluded: bool,
        evaluation_time: DateTime<Utc>,
        storage: &mut LifecyclePassStorage,
        started_reads: &mut super::action_execution::StartedDeleteReads,
        completions: &mut LifecycleChunkCompletions,
        counts: &mut RuleCounts,
        incomplete: &mut bool,
        writes: &mut LifecyclePageWrites,
        file_tag_checks: &mut Option<Vec<LifecycleFileTagCheck>>,
        tag_only: bool,
    ) -> AppResult<Option<LifecycleSubjectDecision>> {
        let rule_set_id = detail.rule_set.id.as_str();
        let evaluation_key = evaluation_of.stored_key();
        let candidates = &self.services.customization.lifecycle_evaluation;
        let observe = matches!(role, LifecycleWholeTitleRole::Whole { observe: true, .. });
        let subject_key = (subject.kind.as_storage_str(), subject.id.clone());

        // The chunk's read answers for the subject when it could be made; a
        // subject whose kind it could not read reads its own candidate. An
        // evaluation that only observes has no candidate of its own.
        let mut active = match live {
            _ if observe => None,
            Some(active) => active,
            None => {
                candidates
                    .get_active_subject_candidate(
                        rule_set_id,
                        subject.kind.as_storage_str(),
                        &subject.id,
                        evaluation_key,
                    )
                    .await?
            }
        };
        // The pairing a subject gets when this pass cannot decide it: the
        // actions its live candidate stored. With `as_candidate` unset the
        // candidate pairs but is not itself marked.
        let stored_decision = |candidate: &LifecycleCandidate, as_candidate: bool| {
            if !track {
                return None;
            }
            let stored = super::declared_actions::decided_actions_from_json(
                candidate.decided_actions_json.as_deref(),
            );
            tracked_decision(
                track,
                subject,
                stored.as_ref(),
                as_candidate.then_some(candidate),
            )
        };

        // A candidate under an execution lease belongs to the action handler for
        // the length of that lease, so this pass leaves it entirely alone — no
        // advance, no cancel, no hold, not even an evaluated tally. The executor
        // re-evaluates the subject on fresh facts immediately before it acts, so
        // nothing is lost by not deciding here; deciding anyway is how a cancel
        // lands on top of a succeeded row, or a succeeded row on top of a
        // cancel.
        if let Some(candidate) = active.as_ref()
            && candidate.state == LifecycleCandidateState::Executing
        {
            debug!(
                rule_set_id,
                title_id = title.id.as_str(),
                candidate_id = candidate.id.as_str(),
                "skipping a candidate the action handler holds a lease on"
            );
            // A leased row cannot be marked; its stored actions still pair,
            // and the executor judges the whole title again before it acts.
            if let LifecycleWholeTitleRole::Whole { decided, .. } = &mut role {
                decided.insert(subject_key);
            }
            return Ok(stored_decision(candidate, false));
        }

        // Exclusions are honoured from the first evaluation:
        // an excluded subject is never evaluated, and an existing candidate for
        // it becomes terminal rather than lingering as live membership.
        if excluded {
            if let Some(candidate) = active {
                writes.close(
                    LifecycleWriteEffect::Excluded,
                    &candidate,
                    LifecycleCandidateState::Excluded,
                    candidate_reason::EXCLUDED,
                    evaluation_time,
                );
            }
            return Ok(None);
        }

        // A candidate recorded against an older revision no longer describes
        // what the rule means, so it is closed before this pass decides
        // anything (RFC 7.1). A fresh match then opens a new candidate with a
        // new generation and a new clock.
        if let Some(candidate) = active.as_ref()
            && candidate.revision_number != detail.rule_set.current_revision_number
        {
            writes.close(
                LifecycleWriteEffect::Superseded,
                candidate,
                LifecycleCandidateState::Canceled,
                candidate_reason::REVISION_SUPERSEDED,
                evaluation_time,
            );
            // The row is no longer this pass's to continue either way: it either
            // closes here, or another writer moved it and owns what happens next.
            active = None;
        }

        // A quality profile's evaluation of a subject the whole-title
        // evaluation could not decide holds, as unknown holds: what the rule
        // decides for the whole title is part of this subject's decision.
        if let LifecycleWholeTitleRole::QualityProfile { whole_decided } = &role
            && !whole_decided.contains(&subject_key)
        {
            counts.unknown += 1;
            if let Some(candidate) = active {
                writes.hold(&candidate, evaluation_time);
                return Ok(stored_decision(&candidate, true));
            }
            return Ok(None);
        }

        let library = libraries
            .get(&title.library_id)
            .cloned()
            .unwrap_or_else(|| LifecycleLibraryRef {
                keep_replaced_files: false,
                id: title.library_id.clone(),
                name: String::new(),
            });
        // A delete this candidate's own sequence already began changed the
        // subject's monitoring and files itself. The rule is judged on the
        // subject as it was before that work, so a half-finished delete does
        // not cancel itself; any outside change still reads live.
        let started_delete = match active.as_ref() {
            Some(candidate) => match self
                .lifecycle_started_sequence_delete(candidate, started_reads)
                .await
            {
                Ok(started) => started,
                Err(error) => {
                    warn!(
                        rule_set_id,
                        candidate_id = candidate.id.as_str(),
                        error = %error,
                        "could not read a started lifecycle delete; holding its candidate"
                    );
                    counts.errors += 1;
                    counts.failed_titles.insert(title.id.clone());
                    *incomplete = true;
                    writes.hold(candidate, evaluation_time);
                    return Ok(stored_decision(candidate, true));
                }
            },
            None => None,
        };
        // A delete one of the title's quality profiles already began changed
        // the subject's monitoring and files too. The whole title is judged
        // on the subject as it was before that work, as a title with one
        // quality profile judges its own half-finished delete; otherwise it
        // could decide to remove the title on the strength of a delete that
        // only meant to remove one profile's files.
        let mut started_siblings: Vec<LifecycleCandidate> = Vec::new();
        if let Some(siblings) = siblings {
            let read = match siblings {
                Some(siblings) => Ok(siblings),
                None => candidates
                    .list_active_subject_candidates(
                        rule_set_id,
                        subject.kind.as_storage_str(),
                        std::slice::from_ref(&subject.id),
                    )
                    .await
                    .map(|found| {
                        found
                            .into_iter()
                            .filter(|candidate| candidate.profile_slot != evaluation_key)
                            .collect()
                    }),
            };
            let mut failed = read.as_ref().err().map(ToString::to_string);
            for sibling in read.unwrap_or_default() {
                if sibling.revision_number != detail.rule_set.current_revision_number {
                    continue;
                }
                match self
                    .lifecycle_sibling_started_delete(&sibling, started_reads)
                    .await
                {
                    Ok(Some(_)) => started_siblings.push(sibling),
                    Ok(None) => {}
                    Err(error) => failed = Some(error.to_string()),
                }
            }
            if let Some(error) = failed {
                warn!(
                    rule_set_id,
                    title_id = title.id.as_str(),
                    error,
                    "could not read a quality profile's started lifecycle delete; the whole title waits"
                );
                counts.errors += 1;
                counts.failed_titles.insert(title.id.clone());
                *incomplete = true;
                if let Some(candidate) = active.as_ref() {
                    writes.hold(candidate, evaluation_time);
                    return Ok(stored_decision(candidate, true));
                }
                return Ok(None);
            }
        }
        let deletion_checkpoint = started_delete
            .as_ref()
            .and_then(|started| started.checkpoint.as_ref());
        let mut completed_retention_episode_ids = deletion_checkpoint
            .as_ref()
            .map(|checkpoint| checkpoint.completed_retention_episode_ids());
        for sibling in &started_siblings {
            if let Ok(Some(started)) = self
                .lifecycle_sibling_started_delete(sibling, started_reads)
                .await
                && let Some(checkpoint) = started.checkpoint.as_ref()
            {
                completed_retention_episode_ids
                    .get_or_insert_with(Default::default)
                    .extend(checkpoint.completed_retention_episode_ids());
            }
        }
        let mut input = build_subject_input_with_episode_watch(
            evaluation_time,
            title,
            &library,
            subject,
            people,
            watch,
            episode_watch,
            claims,
            series_movies,
            completed_retention_episode_ids.as_ref(),
        );
        input.quality_profile = evaluation_of.quality_profile.clone();
        super::list_facts::apply_list_facts(&mut input, lists, &title.id);
        super::list_facts::apply_watchlist_and_metadata_facts(&mut input, lists, &title.id, people);
        // An evaluation pass samples each configured root once. A deletion
        // checkpoint may restore the action's own monitoring/file facts below,
        // but it must never restore or overwrite the capacity figures.
        self.lifecycle_pass_storage_facts(
            storage,
            &mut input.facts,
            &subject.files,
            LifecycleStorageRead::Sampled(evaluation_time),
        )
        .await;
        // A season or episode is evaluated beside its title's own facts. The
        // title's prepared document is shared by all of them. A started
        // delete puts its own effects back into the whole input first, so
        // that one subject is nested into a copy of the title's input.
        let nests_beside =
            title_input.filter(|_| subject.kind != scryer_domain::LifecycleRuleSubjectKind::Title);
        let restores_own_effects =
            (active.is_some() && started_delete.is_some()) || !started_siblings.is_empty();
        let evaluation = if let (Some(_), Some(title_document), false) =
            (nests_beside, title_document, restores_own_effects)
        {
            let (subject_doc, narrow) = narrow_subject_parts(input, subject);
            evaluator.evaluate_beside_title(title_document, &subject_doc, &narrow)
        } else {
            if let Some(title_input) = nests_beside {
                input = nest_subject_input(title_input.clone(), input, subject);
            }
            if let (Some(candidate), Some(started)) = (active.as_ref(), started_delete.as_ref())
                && let Err(reason) = self
                    .restore_sequence_own_effects(
                        candidate,
                        title,
                        quality_profiles,
                        &started.sequence,
                        &started.steps,
                        started.checkpoint.as_ref(),
                        &mut input,
                        super::action_execution::SequenceOwnEffects::MonitoringAndFiles,
                        super::action_execution::OwnMonitoringEvidence::Pass(subject),
                    )
                    .await
            {
                debug!(
                    rule_set_id,
                    candidate_id = candidate.id.as_str(),
                    reason,
                    "could not restore a started lifecycle delete's own effects; holding its candidate"
                );
                writes.hold(candidate, evaluation_time);
                return Ok(stored_decision(candidate, true));
            }
            for sibling in &started_siblings {
                let restored = match self
                    .lifecycle_sibling_started_delete(sibling, started_reads)
                    .await
                {
                    Ok(Some(started)) => {
                        if let Some(checkpoint) = started.checkpoint.as_ref() {
                            checkpoint
                                .restore_completed_targets_absent_from(&mut input, &subject.files);
                        }
                        self.restore_sequence_own_effects(
                            sibling,
                            title,
                            quality_profiles,
                            &started.sequence,
                            &started.steps,
                            None,
                            &mut input,
                            super::action_execution::SequenceOwnEffects::MonitoringAndFiles,
                            super::action_execution::OwnMonitoringEvidence::Pass(subject),
                        )
                        .await
                    }
                    Ok(None) => Ok(()),
                    Err(_) => Err(super::execution_reason::UNKNOWN_AT_EXECUTION),
                };
                if let Err(reason) = restored {
                    debug!(
                        rule_set_id,
                        sibling_id = sibling.id.as_str(),
                        reason,
                        "could not restore a quality profile's started delete for the whole title"
                    );
                    *incomplete = true;
                    if let Some(candidate) = active.as_ref() {
                        writes.hold(candidate, evaluation_time);
                        return Ok(stored_decision(candidate, true));
                    }
                    return Ok(None);
                }
            }
            evaluator.evaluate(&input)
        };
        if !observe {
            counts.evaluated += 1;
        }

        // An evaluation decides only the actions it owns: the whole title's,
        // or one quality profile's. A match left with none is no match.
        // What the rule decided before that split is kept: it pairs with the
        // title's other subjects as the single evaluation of a main-only title
        // would pair it, and a match moved to another evaluation is not a
        // confirmed non-match.
        let raw_match = match &evaluation {
            Ok(result) => result
                .records
                .first()
                .filter(|record| record.decision.outcome == LifecycleOutcome::Match)
                .map(|record| &record.decision.actions),
            Err(_) => None,
        };
        // The single evaluation of a title owns every action, so it decides
        // what the rule decided, borrowed.
        let decision = match &evaluation {
            Ok(result) => result.records.first().map(|record| {
                if evaluation_of.heads == super::profile_evaluations::LifecycleEvaluationHeads::All
                {
                    return std::borrow::Cow::Borrowed(&record.decision);
                }
                let mut decision = record.decision.clone();
                evaluation_of.retain_heads(&mut decision.actions);
                if decision.outcome == LifecycleOutcome::Match && decision.actions.is_empty() {
                    decision.outcome = LifecycleOutcome::NoMatch;
                }
                std::borrow::Cow::Owned(decision)
            }),
            Err(_) => None,
        };
        if let LifecycleWholeTitleRole::Whole { decided, .. } = &mut role
            && decision
                .as_ref()
                .is_some_and(|decision| decision.outcome != LifecycleOutcome::Unknown)
        {
            decided.insert(subject_key);
        }
        if observe {
            // Only what it decided is kept, for the quality profiles'
            // evaluations to pair with. A subject it could not decide holds
            // them.
            if decision.is_none() {
                *incomplete = true;
            }
            return Ok(tracked_decision(track, subject, raw_match, None));
        }

        let Some(decision) = decision else {
            // No record means the rule errored for this subject. An error is
            // never rendered as a no-match, so it holds exactly like unknown.
            counts.errors += 1;
            counts.failed_titles.insert(title.id.clone());
            *incomplete = true;
            if let Some(candidate) = active {
                writes.hold(&candidate, evaluation_time);
                return Ok(stored_decision(&candidate, true));
            }
            return Ok(None);
        };

        let mut decision = decision;
        if decision.outcome != LifecycleOutcome::Unknown {
            *file_tag_checks = Some(if decision.actions.mark_file_tags.is_empty() {
                Vec::new()
            } else {
                let decision = decision.to_mut();
                let checks = std::mem::take(&mut decision.actions.mark_file_tags);
                if decision.actions.is_empty() {
                    decision.outcome = LifecycleOutcome::NoMatch;
                }
                checks
            });
        }

        // A tag-only revision never creates sequence memberships. Old
        // candidates were checked above, but this revision has no latch to read.
        if tag_only && active.is_none() {
            match decision.outcome {
                LifecycleOutcome::NoMatch => counts.no_match += 1,
                LifecycleOutcome::Unknown => counts.unknown += 1,
                LifecycleOutcome::Match => counts.matched += 1,
            }
            return Ok(None);
        }

        match decision.outcome {
            LifecycleOutcome::Match => {
                counts.matched += 1;
                // What the rule decided for this subject now. A continuing
                // match that decides different actions is a different intent:
                // the old candidate closes and a new one carries the new
                // actions. The grace clock and the attempt count carry over,
                // except when the decision deletes something the stored one
                // did not, which restarts both so every delete waits out the
                // full grace. Releasing a kept-version hold also restarts
                // grace, while preserving the attempt budget.
                let decided_json = Some(super::declared_actions::decided_actions_to_json(
                    &decision.actions,
                ));
                let protected_versions = library.keep_replaced_files
                    && (decision.actions.delete_files
                        || decision.actions.delete_title
                        || decision.actions.transcode_replace.is_some())
                    && subject.has_kept_versions(
                        decision.actions.delete_title
                            || decision.actions.transcode_replace.is_some(),
                    );
                let protected_reason = super::execution_reason::KEPT_VERSIONS_PROTECTED;
                let mut carried_clock = None;
                let mut carried_attempts = 0;
                if let Some(candidate) = active.as_ref() {
                    let stored = super::declared_actions::decided_actions_from_json(
                        candidate.decided_actions_json.as_deref(),
                    );
                    let restart_grace = !protected_versions
                        && candidate.state == LifecycleCandidateState::Blocked
                        && candidate.state_reason == protected_reason;
                    if restart_grace && stored.as_ref() == Some(&decision.actions) {
                        let mut resumed = candidate.clone();
                        resumed.state = LifecycleCandidateState::Observing;
                        resumed.state_reason = candidate_reason::FIRST_MATCH.to_string();
                        resumed.state_cause_code = None;
                        resumed.first_matched_at = evaluation_time;
                        resumed.last_matched_at = evaluation_time;
                        resumed.last_evaluated_at = evaluation_time;
                        resumed.updated_at = evaluation_time;
                        resumed.held_since = None;
                        resumed.due_at =
                            evaluation_time + chrono::Duration::days(candidate.grace_days);
                        if !candidates
                            .resume_candidate_with_fresh_grace(
                                candidate,
                                candidate_reason::FIRST_MATCH,
                                evaluation_time,
                                resumed.due_at,
                            )
                            .await?
                        {
                            *incomplete = true;
                            return Ok(None);
                        }
                        counts.changes.record(&title.library_id, &title.id);
                        active = Some(resumed);
                    } else if stored.as_ref() != Some(&decision.actions) {
                        let newly_destructive =
                            decision_deletes_more(stored.as_ref(), &decision.actions);
                        if candidates
                            .transition_candidate_state(
                                &candidate.id,
                                LifecycleCandidateState::Canceled,
                                if restart_grace {
                                    protected_reason
                                } else {
                                    candidate_reason::ACTIONS_CHANGED
                                },
                                EVALUATOR_WRITABLE_STATES,
                                evaluation_time,
                            )
                            .await?
                        {
                            counts.superseded += 1;
                            counts.changes.record(&title.library_id, &title.id);
                            if !newly_destructive {
                                if !restart_grace {
                                    carried_clock =
                                        Some((candidate.first_matched_at, candidate.due_at));
                                }
                                // The budget the executor charges lives on
                                // the step rows, keyed by candidate; carry
                                // what the high-risk steps already spent.
                                // Read only on this rare recreate.
                                let steps = candidates
                                    .list_action_steps(
                                        &candidate.id,
                                        candidate.match_generation,
                                        candidate.revision_number,
                                    )
                                    .await?;
                                carried_attempts = carried_high_risk_attempts(candidate, &steps);
                            }
                            active = None;
                        } else {
                            // Another writer owns the row now; the next pass
                            // decides again.
                            *incomplete = true;
                            return Ok(None);
                        }
                    }
                }
                match active {
                    Some(candidate) => {
                        if protected_versions {
                            if candidate.state != LifecycleCandidateState::Blocked
                                || candidate.state_reason != protected_reason
                            {
                                if !candidates
                                    .transition_candidate_state(
                                        &candidate.id,
                                        LifecycleCandidateState::Blocked,
                                        protected_reason,
                                        EVALUATOR_WRITABLE_STATES,
                                        evaluation_time,
                                    )
                                    .await?
                                {
                                    *incomplete = true;
                                    return Ok(None);
                                }
                                counts.changes.record(&title.library_id, &title.id);
                            }
                            counts.held += 1;
                            return Ok(tracked_decision(
                                track,
                                subject,
                                raw_match,
                                Some(&candidate),
                            ));
                        }
                        // Continuing membership: the clock keeps running from
                        // the original first match, which is why
                        // `first_matched_at` is not a parameter here. The
                        // write joins the page's batch, recorded before the
                        // title's cross-level markers; a row that already
                        // holds these exact values is not written again.
                        let unchanged = candidate.last_matched_at == evaluation_time
                            && candidate.last_evaluated_at == evaluation_time
                            && candidate.updated_at == evaluation_time
                            && candidate.held_since.is_none()
                            && candidate.reason_codes == decision.reason_codes;
                        if !unchanged {
                            // A match lifts a hold, which puts the date back
                            // on the poster.
                            if candidate.held_since.is_some() {
                                counts.changes.record(&title.library_id, &title.id);
                            }
                            writes.push(
                                LifecycleWriteEffect::Matched,
                                LifecycleCandidateWrite::Match(crate::LifecycleCandidateMatch {
                                    id: candidate.id.clone(),
                                    last_matched_at: evaluation_time,
                                    reason_codes: decision.reason_codes.clone(),
                                    updated_at: evaluation_time,
                                }),
                            );
                        }
                        return Ok(tracked_decision(
                            track,
                            subject,
                            raw_match,
                            Some(&candidate),
                        ));
                    }
                    None => {
                        // A terminal sequence membership is distinct from an
                        // active candidate: a completed or exhausted sequence
                        // has no live candidate row, but a continuous match
                        // must never manufacture a new generation and reset
                        // its step budgets. Only the confirmed no-match arm
                        // below releases this marker.
                        // Declared actions build their steps per subject:
                        // a decision that would now run different steps
                        // is new work, not the finished membership.
                        let steps = super::declared_actions::declared_step_ids(&decision.actions);
                        if evaluation_of.heads
                            == super::profile_evaluations::LifecycleEvaluationHeads::All
                        {
                            let latch = match completions.for_subject(subject, &[evaluation_key]) {
                                Some(latches) => latches.into_iter().next(),
                                None => {
                                    candidates
                                        .get_active_sequence_completion(
                                            rule_set_id,
                                            detail.rule_set.current_revision_number,
                                            subject.kind.as_storage_str(),
                                            &subject.id,
                                            evaluation_key,
                                        )
                                        .await?
                                }
                            };
                            let same_steps = latch
                                .as_ref()
                                .is_some_and(|latch| latch.expected_step_ids == steps);
                            if same_steps
                                || self
                                    .lifecycle_steps_ran_in_other_form(
                                        rule_set_id,
                                        detail.rule_set.current_revision_number,
                                        subject,
                                        completions,
                                        latch.as_ref(),
                                        &steps,
                                    )
                                    .await?
                            {
                                // A finished membership has no row to mark,
                                // but what it decided still pairs.
                                return Ok(tracked_decision(track, subject, raw_match, None));
                            }
                            if latch.is_some() {
                                completions.mark_changed(subject);
                                candidates
                                    .release_sequence_completion_on_confirmed_non_match(
                                        rule_set_id,
                                        detail.rule_set.current_revision_number,
                                        subject.kind.as_storage_str(),
                                        &subject.id,
                                        &[evaluation_key],
                                        evaluation_time,
                                    )
                                    .await?;
                            }
                        } else {
                            // On a title that adds a quality profile, each
                            // evaluation owns the finished steps of the
                            // actions it decides, wherever they were
                            // recorded: see `lifecycle_release_owned_completion`.
                            let owned = evaluation_of.owned_completion_keys();
                            let latches = match completions.for_subject(subject, &owned) {
                                Some(latches) => latches,
                                None => {
                                    candidates
                                        .list_active_sequence_completions(
                                            rule_set_id,
                                            detail.rule_set.current_revision_number,
                                            subject.kind.as_storage_str(),
                                            &subject.id,
                                            &owned,
                                        )
                                        .await?
                                }
                            };
                            let own_ran = latches.iter().any(|latch| {
                                latch.profile_slot == evaluation_key
                                    && latch.expected_step_ids == steps
                            });
                            // The main key also holds what the single
                            // evaluation ran while the title was main-only;
                            // only the whole-title and main evaluations read
                            // it, and each reads only its own steps there.
                            let covered_by_main = latches.iter().any(|latch| {
                                latch.profile_slot.is_empty()
                                    && steps
                                        .iter()
                                        .all(|step| latch.expected_step_ids.contains(step))
                            });
                            if own_ran || covered_by_main {
                                return Ok(tracked_decision(track, subject, raw_match, None));
                            }
                            if !latches.is_empty() {
                                completions.mark_changed(subject);
                            }
                            self.lifecycle_release_owned_completion(
                                subject,
                                evaluation_of,
                                &latches,
                                evaluation_time,
                                true,
                            )
                            .await?;
                        }
                        let grace_days = detail.revision.grace_days.max(0);
                        let (first_matched_at, due_at) = carried_clock.unwrap_or((
                            evaluation_time,
                            // Materialized, so a zero-day grace is due the
                            // instant it matches.
                            evaluation_time + Duration::days(grace_days),
                        ));
                        let created = LifecycleCandidate {
                            id: Id::new().0,
                            rule_set_id: rule_set_id.to_string(),
                            revision_number: detail.rule_set.current_revision_number,
                            source_content_hash: detail.revision.source_content_hash.clone(),
                            title_id: title.id.clone(),
                            subject_id: subject.id.clone(),
                            library_id: title.library_id.clone(),
                            facet: title.facet.as_str().to_string(),
                            subject_kind: subject.kind.as_storage_str().to_string(),
                            profile_slot: evaluation_key.to_string(),
                            // Numbered when the page's writes are made.
                            match_generation: 0,
                            state: if protected_versions {
                                LifecycleCandidateState::Blocked
                            } else {
                                LifecycleCandidateState::Observing
                            },
                            state_reason: if protected_versions {
                                protected_reason
                            } else if carried_clock.is_some() {
                                candidate_reason::ACTIONS_CHANGED
                            } else {
                                candidate_reason::FIRST_MATCH
                            }
                            .to_string(),
                            state_cause_code: None,
                            reason_codes: decision.reason_codes.clone(),
                            action_kind: ACTION_SEQUENCE_KIND.to_string(),
                            decided_actions_json: decided_json,
                            actions_conflict: None,
                            grace_days,
                            first_matched_at,
                            last_matched_at: evaluation_time,
                            due_at,
                            last_evaluated_at: evaluation_time,
                            held_since: None,
                            action_attempts: carried_attempts,
                            created_at: evaluation_time,
                            updated_at: evaluation_time,
                        };
                        let decided = tracked_decision(track, subject, raw_match, Some(&created));
                        writes.push(
                            LifecycleWriteEffect::Created {
                                protected: protected_versions,
                            },
                            LifecycleCandidateWrite::Create(Box::new(created)),
                        );
                        return Ok(decided);
                    }
                }
            }
            LifecycleOutcome::NoMatch => {
                counts.no_match += 1;
                // The latch represents continuous membership, not a permanent
                // ban. A raw confirmed no-match is the only evidence that
                // starts a fresh generation; unknown and hold paths never
                // reach this branch. The single evaluation of a main-only
                // title also ends what the whole-title evaluation latched
                // while the title kept an added quality profile. On a title
                // that adds one, each evaluation confirms only its own
                // actions: a match left with none of them ends what it owns,
                // and never what another evaluation owns.
                if evaluation_of.heads == super::profile_evaluations::LifecycleEvaluationHeads::All
                {
                    let released = evaluation_of.released_on_no_match();
                    // Nothing is released, or asked of the store, for a
                    // subject the chunk's read found no finished membership
                    // of.
                    if raw_match.is_none()
                        && completions
                            .for_subject(subject, &released)
                            .is_none_or(|latches| !latches.is_empty())
                    {
                        completions.mark_changed(subject);
                        candidates
                            .release_sequence_completion_on_confirmed_non_match(
                                rule_set_id,
                                detail.rule_set.current_revision_number,
                                subject.kind.as_storage_str(),
                                &subject.id,
                                &released,
                                evaluation_time,
                            )
                            .await?;
                    }
                } else {
                    let owned = evaluation_of.owned_completion_keys();
                    let latches = match completions.for_subject(subject, &owned) {
                        Some(latches) => latches,
                        None => {
                            candidates
                                .list_active_sequence_completions(
                                    rule_set_id,
                                    detail.rule_set.current_revision_number,
                                    subject.kind.as_storage_str(),
                                    &subject.id,
                                    &owned,
                                )
                                .await?
                        }
                    };
                    if !latches.is_empty() {
                        completions.mark_changed(subject);
                        self.lifecycle_release_owned_completion(
                            subject,
                            evaluation_of,
                            &latches,
                            evaluation_time,
                            false,
                        )
                        .await?;
                    }
                }
                if let Some(candidate) = active {
                    writes.close(
                        LifecycleWriteEffect::Canceled,
                        &candidate,
                        LifecycleCandidateState::Canceled,
                        candidate_reason::NO_MATCH,
                        evaluation_time,
                    );
                }
                // What it decided for the other evaluations still pairs.
                return Ok(tracked_decision(track, subject, raw_match, None));
            }
            LifecycleOutcome::Unknown => {
                // Unknown holds: never advance, never cancel (RFC 7.5).
                counts.unknown += 1;
                if let Some(candidate) = active {
                    writes.hold(&candidate, evaluation_time);
                    return Ok(stored_decision(&candidate, true));
                }
            }
        }

        Ok(None)
    }

    /// Whether the finished sequences of a title that added a quality profile
    /// since already ran every one of `steps` for the single evaluation of
    /// the title, now main-only again, so the rule's continuing match is the
    /// same membership and not new work: the whole-title evaluation's for
    /// the whole-title steps, and the main key's own for main's share.
    async fn lifecycle_steps_ran_in_other_form(
        &self,
        rule_set_id: &str,
        revision_number: i64,
        subject: &super::subjects::LifecycleSubject,
        completions: &LifecycleChunkCompletions,
        own: Option<&scryer_domain::LifecycleSequenceTerminalMembership>,
        steps: &[String],
    ) -> AppResult<bool> {
        let whole_title = scryer_domain::LifecycleEvaluationKey::WHOLE_TITLE_STORED;
        let whole = match completions.for_subject(subject, &[whole_title]) {
            Some(memberships) => memberships.into_iter().next(),
            None => {
                self.services
                    .customization
                    .lifecycle_evaluation
                    .get_active_sequence_completion(
                        rule_set_id,
                        revision_number,
                        subject.kind.as_storage_str(),
                        &subject.id,
                        whole_title,
                    )
                    .await?
            }
        };
        let Some(whole) = whole else {
            return Ok(false);
        };
        Ok(steps.iter().all(|step| {
            whole.expected_step_ids.contains(step)
                || own.is_some_and(|own| own.expected_step_ids.contains(step))
        }))
    }

    /// Release what one evaluation of a title that adds a quality profile
    /// owns of the subject's finished sequences, because its own actions no
    /// longer hold as they ran (`creating` is whether it is about to record a
    /// new sequence under its own key).
    ///
    /// Each kind of action finishes once however the title's quality
    /// profiles change, and only the evaluation that decides it ends it.
    /// While the title was main-only its single evaluation recorded both
    /// kinds under the main key. The whole-title evaluation owns the
    /// whole-title steps there and under its own key: it releases its own
    /// and narrows main's to the per-profile steps. The main quality
    /// profile's evaluation owns main's per-profile steps: it moves the
    /// whole-title ones to the whole-title key, which owns them, before
    /// releasing its own. An added quality profile's evaluation owns its own.
    /// `latches` is the subject's active memberships under the evaluation's
    /// owned keys, read once.
    async fn lifecycle_release_owned_completion(
        &self,
        subject: &super::subjects::LifecycleSubject,
        evaluation_of: &super::profile_evaluations::LifecycleTitleEvaluation,
        latches: &[scryer_domain::LifecycleSequenceTerminalMembership],
        released_at: chrono::DateTime<chrono::Utc>,
        creating: bool,
    ) -> AppResult<()> {
        use super::profile_evaluations::LifecycleEvaluationHeads as Heads;
        let store = &self.services.customization.lifecycle_evaluation;
        for latch in latches {
            let (whole, per_profile) =
                super::profile_evaluations::completed_steps_by_class(&latch.expected_step_ids);
            let completed = |kept: &[String]| -> Vec<String> {
                latch
                    .completed_step_ids
                    .iter()
                    .filter(|step| kept.contains(step))
                    .cloned()
                    .collect()
            };
            let slot = [latch.profile_slot.as_str()];
            let release = || {
                store.release_sequence_completion_on_confirmed_non_match(
                    &latch.rule_set_id,
                    latch.revision_number,
                    subject.kind.as_storage_str(),
                    &subject.id,
                    &slot,
                    released_at,
                )
            };
            let main = latch.profile_slot.is_empty();
            match evaluation_of.heads {
                Heads::WholeTitle if main => {
                    if whole.is_empty() {
                        continue;
                    }
                    if per_profile.is_empty() {
                        release().await?;
                    } else {
                        store
                            .rehome_sequence_completion(
                                latch,
                                "",
                                &per_profile,
                                &completed(&per_profile),
                            )
                            .await?;
                    }
                }
                Heads::QualityProfile if main => {
                    if per_profile.is_empty() && !creating {
                        continue;
                    }
                    if whole.is_empty()
                        || !store
                            .rehome_sequence_completion(
                                latch,
                                scryer_domain::LifecycleEvaluationKey::WHOLE_TITLE_STORED,
                                &whole,
                                &completed(&whole),
                            )
                            .await?
                    {
                        release().await?;
                    }
                }
                _ => {
                    release().await?;
                }
            }
        }
        Ok(())
    }

    /// One batched media-file load per chunk, grouped by title, exactly as
    /// preview does. A per-title query here would make the job's cost scale
    /// with the library.
    pub(crate) async fn lifecycle_files_for_titles(
        &self,
        titles: &[Title],
    ) -> AppResult<HashMap<String, Vec<crate::types::TitleMediaFile>>> {
        let title_ids: Vec<String> = titles.iter().map(|title| title.id.clone()).collect();
        let mut files_by_title: HashMap<String, Vec<crate::types::TitleMediaFile>> = HashMap::new();
        if title_ids.is_empty() {
            return Ok(files_by_title);
        }
        for file in self
            .services
            .library
            .media_files
            .list_media_files_for_titles(&title_ids)
            .await?
        {
            files_by_title
                .entry(file.title_id.clone())
                .or_default()
                .push(file);
        }
        Ok(files_by_title)
    }

    /// One batched series-movie load per chunk, grouped by series title.
    ///
    /// Two reads, mirroring how `files` is built: every link for the chunk in
    /// one query, then the "which links have a file" answer per show. The
    /// second is per title because that is the shape the port has, and it is
    /// only asked for shows that actually carry links — a movie-only chunk
    /// issues neither query.
    pub(crate) async fn lifecycle_series_movies_for_titles(
        &self,
        titles: &[Title],
    ) -> AppResult<HashMap<String, Vec<LifecycleSeriesMovieDoc>>> {
        let series_title_ids: Vec<String> = titles
            .iter()
            .filter(|title| !matches!(title.facet, scryer_domain::MediaFacet::Movie))
            .map(|title| title.id.clone())
            .collect();
        if series_title_ids.is_empty() {
            return Ok(HashMap::new());
        }

        let links = self
            .services
            .catalog
            .shows
            .list_series_movie_links_for_titles(&series_title_ids)
            .await?;
        if links.is_empty() {
            return Ok(HashMap::new());
        }

        let mut linked_titles: Vec<String> = links
            .iter()
            .map(|link| link.series_title_id.clone())
            .collect();
        linked_titles.sort();
        linked_titles.dedup();
        let with_files: HashSet<String> = self
            .services
            .library
            .media_files
            .list_series_movie_link_ids_with_files_for_titles(&linked_titles)
            .await?
            .into_iter()
            .collect();

        let mut by_title: HashMap<String, Vec<LifecycleSeriesMovieDoc>> = HashMap::new();
        for link in links {
            by_title
                .entry(link.series_title_id.clone())
                .or_default()
                .push(LifecycleSeriesMovieDoc {
                    has_file: with_files.contains(&link.id),
                    link_id: link.id,
                    name: link.movie.title,
                    year: link.movie.year,
                    monitored: link.monitored,
                    tags: link
                        .tags
                        .into_iter()
                        .filter(|tag| !crate::is_reserved_title_tag(tag))
                        .collect(),
                });
        }
        Ok(by_title)
    }

    /// One batched media-request load per chunk, keyed by title. A title is a
    /// key only when a request created it, which is what the `requested` fact
    /// reads.
    pub(crate) async fn lifecycle_requesters_for_titles(
        &self,
        titles: &[Title],
    ) -> AppResult<HashMap<String, crate::types::TitleRequesters>> {
        let title_ids: Vec<String> = titles.iter().map(|title| title.id.clone()).collect();
        if title_ids.is_empty() {
            return Ok(HashMap::new());
        }
        self.services
            .catalog
            .media_requests
            .requester_user_ids_by_title_ids(&title_ids)
            .await
    }

    /// One batched lifecycle-claim load per chunk, keyed by title.
    ///
    /// Two reads, merged: the live claims of every kind (which is what a keep
    /// claim and a running lease look like) and the retention history (which is
    /// what a *lapsed* lease looks like — the live read cannot see it, and
    /// without it "expired" and "never had one" are the same answer). Merged
    /// rather than handed over separately because the fact builder asks one
    /// question of them — is anything holding this title, and if not, did
    /// something used to.
    pub(crate) async fn lifecycle_claims_for_titles(
        &self,
        titles: &[Title],
    ) -> AppResult<HashMap<String, Vec<scryer_domain::LifecycleClaim>>> {
        let title_ids: Vec<String> = titles.iter().map(|title| title.id.clone()).collect();
        if title_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let claims = &self.services.catalog.lifecycle_claims;
        let mut by_title = claims.list_live_for_titles(&title_ids).await?;
        for (title_id, history) in claims.list_retention_history_for_titles(&title_ids).await? {
            let entry = by_title.entry(title_id).or_default();
            for claim in history {
                if !entry.iter().any(|stored| stored.id == claim.id) {
                    entry.push(claim);
                }
            }
        }
        Ok(by_title)
    }

    /// The watch-signal gate and participant roster, read once per rule.
    ///
    /// Both halves are whole-instance answers, so resolving them per title
    /// would be both wasteful and wrong: two subjects in one run must never
    /// disagree about whether the watch picture is fresh, exactly as they never
    /// disagree about the clock.
    ///
    /// The gate is deliberately unanimous. Every *enabled* connection of a
    /// signal-sync provider has to have swept cleanly inside
    /// [`WATCH_SIGNAL_FRESHNESS_HOURS`]; one that has not poisons watch facts
    /// for the whole run, because Scryer would otherwise be reporting a partial
    /// watch picture as a complete one. A disabled connection is skipped: an
    /// operator turning a server off is a decision, not a gap.
    ///
    /// The roster is part of the gate, not just its payload: a clean sweep with
    /// nobody linked observes nobody, so it reports unavailable rather than an
    /// empty — and therefore decisive — watch picture.
    pub(crate) async fn lifecycle_watch_context(&self) -> AppResult<LifecycleWatchContext> {
        let mut connections = Vec::new();
        for provider in SIGNAL_SYNC_PROVIDERS {
            connections.extend(
                self.services
                    .integrations
                    .media_server_connections
                    .list(Some(provider))
                    .await?,
            );
        }
        connections.retain(|connection| connection.enabled);
        // The roster the *facts* answer from, too: a signal row written by a
        // connection that is no longer enabled is not part of this run's watch
        // picture, and the gate below already drops those connections.
        let enabled_connection_ids: HashSet<String> = connections
            .iter()
            .map(|connection| connection.id.clone())
            .collect();
        let favorite_connection_ids: HashSet<String> = connections
            .iter()
            .filter(|connection| connection.provider.has_favorites())
            .map(|connection| connection.id.clone())
            .collect();
        let plex_connected = connections
            .iter()
            .any(|connection| !connection.provider.has_favorites());
        if connections.is_empty() {
            return Ok(LifecycleWatchContext {
                freshness: WatchSignalFreshness::Unavailable(
                    unknown_reason::NO_MEDIA_SERVER_CONNECTION,
                ),
                linked_user_ids: HashSet::new(),
                unswept_user_ids: HashSet::new(),
                enabled_connection_ids: HashSet::new(),
                audience: WatchSignalFreshness::Unavailable(unknown_reason::AUDIENCE_NOT_READ),
                favorite_connection_ids: HashSet::new(),
                favorite_user_ids: HashSet::new(),
                favorite_accounts: HashMap::new(),
                favorite_unread_user_ids: HashSet::new(),
                audience_favorites: WatchSignalFreshness::Unavailable(
                    unknown_reason::AUDIENCE_FAVORITES_NOT_READ,
                ),
                plex_connected,
                linked_accounts: HashMap::new(),
                live_reach: Default::default(),
            });
        }

        let sync_states = self
            .services
            .integrations
            .media_server_signals
            .signal_sync_states()
            .await?;
        if sync_states.iter().any(|state| {
            state.last_error.is_some()
                && connections
                    .iter()
                    .any(|connection| connection.id == state.connection_id)
        }) {
            return Ok(LifecycleWatchContext {
                freshness: WatchSignalFreshness::Unavailable(
                    unknown_reason::SIGNAL_SYNC_INCOMPLETE,
                ),
                linked_user_ids: HashSet::new(),
                unswept_user_ids: HashSet::new(),
                enabled_connection_ids: enabled_connection_ids.clone(),
                audience: WatchSignalFreshness::Unavailable(unknown_reason::AUDIENCE_NOT_READ),
                favorite_connection_ids: favorite_connection_ids.clone(),
                favorite_user_ids: HashSet::new(),
                favorite_accounts: HashMap::new(),
                favorite_unread_user_ids: HashSet::new(),
                audience_favorites: WatchSignalFreshness::Unavailable(
                    unknown_reason::AUDIENCE_FAVORITES_NOT_READ,
                ),
                plex_connected,
                linked_accounts: HashMap::new(),
                live_reach: Default::default(),
            });
        }
        // The stored `enabled` is the connection's state *as of that sweep*, so
        // a state row that says disabled describes a picture built while the
        // connection was off. A re-enabled connection therefore has no usable
        // success timestamp until its first post-re-enable sweep lands: taking
        // the pre-disable one would report a watch picture up to
        // `WATCH_SIGNAL_FRESHNESS_HOURS` older than the gate believes, and
        // those facts gate destructive lifecycle actions.
        let states: HashMap<String, DateTime<Utc>> = sync_states
            .into_iter()
            .filter(|state| state.enabled)
            .filter_map(|state| Some((state.connection_id, state.last_success_at?)))
            .collect();

        // Never-swept is reported ahead of stale: it is the more specific
        // answer, and the one an operator can actually act on.
        if connections
            .iter()
            .any(|connection| !states.contains_key(&connection.id))
        {
            return Ok(LifecycleWatchContext {
                freshness: WatchSignalFreshness::Unavailable(
                    unknown_reason::SIGNAL_SYNC_NEVER_SUCCEEDED,
                ),
                linked_user_ids: HashSet::new(),
                unswept_user_ids: HashSet::new(),
                enabled_connection_ids: enabled_connection_ids.clone(),
                audience: WatchSignalFreshness::Unavailable(unknown_reason::AUDIENCE_NOT_READ),
                favorite_connection_ids: favorite_connection_ids.clone(),
                favorite_user_ids: HashSet::new(),
                favorite_accounts: HashMap::new(),
                favorite_unread_user_ids: HashSet::new(),
                audience_favorites: WatchSignalFreshness::Unavailable(
                    unknown_reason::AUDIENCE_FAVORITES_NOT_READ,
                ),
                plex_connected,
                linked_accounts: HashMap::new(),
                live_reach: Default::default(),
            });
        }
        let now = Utc::now();
        if connections
            .iter()
            .filter_map(|connection| states.get(&connection.id))
            .any(|last_success_at| !watch_signal_sweep_is_fresh(*last_success_at, now))
        {
            return Ok(LifecycleWatchContext {
                freshness: WatchSignalFreshness::Unavailable(unknown_reason::SIGNALS_STALE),
                linked_user_ids: HashSet::new(),
                unswept_user_ids: HashSet::new(),
                enabled_connection_ids: enabled_connection_ids.clone(),
                audience: WatchSignalFreshness::Unavailable(unknown_reason::AUDIENCE_NOT_READ),
                favorite_connection_ids: favorite_connection_ids.clone(),
                favorite_user_ids: HashSet::new(),
                favorite_accounts: HashMap::new(),
                favorite_unread_user_ids: HashSet::new(),
                audience_favorites: WatchSignalFreshness::Unavailable(
                    unknown_reason::AUDIENCE_FAVORITES_NOT_READ,
                ),
                plex_connected,
                linked_accounts: HashMap::new(),
                live_reach: Default::default(),
            });
        }

        // Only resolved once the gate has passed: with watch facts already
        // unknown, the roster would answer a question nothing is going to ask.
        //
        // A link counts as observed only when the signal roster says a sweep
        // read it: that row is written in the same transaction as the signals
        // read through it, and retired with them. A link made after the last
        // sweep listed its participants has no row however its timestamps
        // fall, so "this requester did not watch it" is never a known answer
        // about someone whose plays Scryer has not read. The match is on the
        // link and the identity it reads, not on `verified_at`: a login
        // refreshes that without changing whose plays are read, while a link
        // re-pointed at another server account no longer matches its row.
        let read_links: HashSet<(String, String, String, String)> = self
            .services
            .integrations
            .media_server_signals
            .signal_roster()
            .await?
            .into_iter()
            .map(|entry| {
                (
                    entry.connection_id,
                    entry.link.link_id,
                    entry.external_user_id,
                    entry.link.scryer_user_id,
                )
            })
            .collect();
        let mut linked_user_ids = HashSet::new();
        let mut unswept_user_ids = HashSet::new();
        let mut favorite_user_ids = HashSet::new();
        let mut favorite_accounts: HashMap<(String, String), BTreeSet<String>> = HashMap::new();
        let mut linked_accounts: HashMap<(String, String), BTreeSet<String>> = HashMap::new();
        for connection in &connections {
            let Some(provider) = connection.provider.external_account_provider() else {
                continue;
            };
            for account in self
                .services
                .identity
                .external_accounts
                .list_verified_by_connection(provider, &connection.id)
                .await?
            {
                let read_account =
                    account
                        .external_user_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|external_user_id| {
                            read_links.contains(&(
                                connection.id.clone(),
                                account.id.clone(),
                                (*external_user_id).to_string(),
                                account.user_id.clone(),
                            ))
                        });
                if let Some(external_user_id) = read_account {
                    linked_accounts
                        .entry((connection.id.clone(), external_user_id.to_string()))
                        .or_default()
                        .insert(account.user_id.clone());
                }
                match read_account {
                    None => {
                        unswept_user_ids.insert(account.user_id.clone());
                    }
                    Some(external_user_id) if favorite_connection_ids.contains(&connection.id) => {
                        favorite_user_ids.insert(account.user_id.clone());
                        favorite_accounts
                            .entry((connection.id.clone(), external_user_id.to_string()))
                            .or_default()
                            .insert(account.user_id.clone());
                    }
                    Some(_) => {}
                }
                linked_user_ids.insert(account.user_id);
            }
        }
        // A user is observed only when every one of their links was read.
        linked_user_ids.retain(|user_id| !unswept_user_ids.contains(user_id));
        favorite_user_ids.retain(|user_id| linked_user_ids.contains(user_id));

        // The audience read is every account's, linked or not, so it is
        // judged on its own and stands whatever the links' state.
        let audience = self.lifecycle_audience_freshness(&connections, now).await;
        let (audience_favorites, fresh_favorite_accounts) = self
            .lifecycle_audience_favorite_freshness(&favorite_connection_ids, now)
            .await;
        // A member's favourites are known only while every account they
        // linked on a favourite server had its favourites read in full.
        let favorite_unread_user_ids: HashSet<String> = favorite_accounts
            .iter()
            .filter(|(account, _)| !fresh_favorite_accounts.contains(*account))
            .flat_map(|(_, user_ids)| user_ids.iter().cloned())
            .collect();

        // A fresh sweep over nobody is not a watch picture. With no verified
        // link on any enabled connection, every subject would come back "no
        // plays recorded" — which reads as "nobody watched it" while Scryer is
        // in fact observing nobody at all.
        //
        // A link no sweep has read yet is the same gap with a different
        // remedy (wait for the next sweep). It closes the per-user facts even
        // beside links that were read: that person's plays have never been
        // seen, so "nobody watched it" and every watcher list would leave
        // them out while reading as complete.
        if linked_user_ids.is_empty() || !unswept_user_ids.is_empty() {
            let reason = if unswept_user_ids.is_empty() {
                unknown_reason::NO_LINKED_PARTICIPANTS
            } else {
                unknown_reason::PARTICIPANTS_NOT_YET_SWEPT
            };
            return Ok(LifecycleWatchContext {
                freshness: WatchSignalFreshness::Unavailable(reason),
                linked_user_ids,
                unswept_user_ids,
                enabled_connection_ids,
                audience,
                favorite_connection_ids,
                favorite_user_ids,
                favorite_accounts,
                favorite_unread_user_ids,
                audience_favorites,
                plex_connected,
                linked_accounts,
                live_reach: Default::default(),
            });
        }

        Ok(LifecycleWatchContext {
            freshness: WatchSignalFreshness::Fresh,
            linked_user_ids,
            unswept_user_ids,
            audience,
            favorite_connection_ids,
            favorite_user_ids,
            favorite_accounts,
            favorite_unread_user_ids,
            audience_favorites,
            plex_connected,
            live_reach: Arc::new(
                self.runtime
                    .integrations
                    .lifecycle_live_reach
                    .snapshot(&enabled_connection_ids, now),
            ),
            linked_accounts,
            enabled_connection_ids,
        })
    }

    /// One batched movie-signal load per chunk, keyed by owning title.
    ///
    /// Only movie-facet titles are asked about, for the same reason only they
    /// get a watch answer: episode signals roll up to nothing this wave can
    /// report, so fetching them would be work whose result is discarded. A
    /// closed gate skips the query entirely — every watch fact is already
    /// unknown, so the rows could not change a decision.
    pub(crate) async fn lifecycle_watch_signals_for_titles(
        &self,
        context: &LifecycleWatchContext,
        titles: &[Title],
    ) -> AppResult<HashMap<String, Vec<scryer_domain::UserMediaSignal>>> {
        if context.freshness != WatchSignalFreshness::Fresh {
            return Ok(HashMap::new());
        }
        self.lifecycle_stored_watch_signals_for_titles(titles).await
    }

    /// Every stored watch row for `titles`, whatever the watch gate says.
    /// Only the live re-check reads these past a closed gate, as the baseline
    /// a live answer is compared against; facts never come from them then.
    pub(crate) async fn lifecycle_stored_watch_signals_for_titles(
        &self,
        titles: &[Title],
    ) -> AppResult<HashMap<String, Vec<scryer_domain::UserMediaSignal>>> {
        let title_ids: Vec<String> = titles
            .iter()
            .filter(|title| title.facet == scryer_domain::MediaFacet::Movie)
            .map(|title| title.id.clone())
            .collect();
        let series_ids: Vec<String> = titles
            .iter()
            .filter(|title| title.facet != scryer_domain::MediaFacet::Movie)
            .map(|title| title.id.clone())
            .collect();
        let mut signals = if title_ids.is_empty() {
            HashMap::new()
        } else {
            self.services
                .integrations
                .media_server_signals
                .movie_signals_for_titles(&title_ids)
                .await?
        };
        if !series_ids.is_empty() {
            signals.extend(
                self.services
                    .integrations
                    .media_server_signals
                    .episode_signals_for_titles(&series_ids)
                    .await?,
            );
        }
        Ok(signals)
    }

    /// Whether every enabled connection's full audience was read recently.
    ///
    /// A store that cannot answer leaves only the anonymous facts unknown;
    /// the rest of the watch picture does not depend on it.
    async fn lifecycle_audience_freshness(
        &self,
        connections: &[scryer_domain::MediaServerConnection],
        now: DateTime<Utc>,
    ) -> WatchSignalFreshness {
        let reads = match self
            .services
            .integrations
            .media_server_signals
            .audience_reads()
            .await
        {
            Ok(reads) => reads,
            Err(error) => {
                tracing::warn!(
                    error = %error,
                    "audience reads could not be loaded; the anonymous watch facts are unknown"
                );
                return WatchSignalFreshness::Unavailable(unknown_reason::AUDIENCE_NOT_READ);
            }
        };
        let read_at: HashMap<&str, DateTime<Utc>> = reads
            .iter()
            .map(|read| (read.connection_id.as_str(), read.read_at))
            .collect();
        let every_connection_read = connections.iter().all(|connection| {
            read_at
                .get(connection.id.as_str())
                .is_some_and(|read_at| watch_signal_sweep_is_fresh(*read_at, now))
        });
        if every_connection_read {
            WatchSignalFreshness::Fresh
        } else {
            WatchSignalFreshness::Unavailable(unknown_reason::AUDIENCE_NOT_READ)
        }
    }

    /// Whether every account on every favourite connection had its
    /// favourites read in full recently, and which accounts did. One read
    /// of the stored read states, nothing when no enabled server has
    /// favourites.
    ///
    /// A connection with no account row has not had its favourites read, so
    /// it holds the anonymous fact unknown rather than reading as nobody's.
    async fn lifecycle_audience_favorite_freshness(
        &self,
        favorite_connection_ids: &HashSet<String>,
        now: DateTime<Utc>,
    ) -> (WatchSignalFreshness, HashSet<(String, String)>) {
        let not_read =
            WatchSignalFreshness::Unavailable(unknown_reason::AUDIENCE_FAVORITES_NOT_READ);
        if favorite_connection_ids.is_empty() {
            return (not_read, HashSet::new());
        }
        let reads = match self
            .services
            .integrations
            .media_server_signals
            .audience_favorite_reads()
            .await
        {
            Ok(reads) => reads,
            Err(error) => {
                tracing::warn!(
                    error = %error,
                    "audience favourite reads could not be loaded; the favourite facts are unknown"
                );
                return (not_read, HashSet::new());
            }
        };
        let mut listed: HashSet<&str> = HashSet::new();
        let mut every_account_read = true;
        let mut fresh = HashSet::new();
        for read in reads
            .iter()
            .filter(|read| favorite_connection_ids.contains(&read.connection_id))
        {
            listed.insert(read.connection_id.as_str());
            if read
                .read_at
                .is_some_and(|read_at| watch_signal_sweep_is_fresh(read_at, now))
            {
                fresh.insert((read.connection_id.clone(), read.external_account_id.clone()));
            } else {
                every_account_read = false;
            }
        }
        let freshness = if every_account_read && listed.len() == favorite_connection_ids.len() {
            WatchSignalFreshness::Fresh
        } else {
            not_read
        };
        (freshness, fresh)
    }

    /// One batched audience load per chunk, keyed by owning title. Skipped
    /// when the anonymous facts are already unknown.
    ///
    /// A load that fails does not fail the pass: the returned context has the
    /// audience gate closed, so the anonymous facts read unknown for this
    /// chunk rather than "nobody watched it".
    pub(crate) async fn lifecycle_audience_plays_for_titles<'c>(
        &self,
        context: &'c LifecycleWatchContext,
        titles: &[Title],
    ) -> (
        std::borrow::Cow<'c, LifecycleWatchContext>,
        HashMap<String, Vec<crate::ports::AudiencePlay>>,
    ) {
        let unread = || {
            std::borrow::Cow::Owned(LifecycleWatchContext {
                audience: WatchSignalFreshness::Unavailable(unknown_reason::AUDIENCE_NOT_READ),
                ..context.clone()
            })
        };
        if context.audience_unavailable_reason().is_some() {
            return (std::borrow::Cow::Borrowed(context), HashMap::new());
        }
        let title_ids: Vec<String> = titles.iter().map(|title| title.id.clone()).collect();
        if title_ids.is_empty() {
            return (std::borrow::Cow::Borrowed(context), HashMap::new());
        }
        match self
            .services
            .integrations
            .media_server_signals
            .audience_plays_for_titles(&title_ids)
            .await
        {
            Ok(plays) => (std::borrow::Cow::Borrowed(context), plays),
            Err(error) => {
                tracing::warn!(
                    error = %error,
                    "audience plays could not be loaded; the anonymous watch facts are unknown"
                );
                (unread(), HashMap::new())
            }
        }
    }

    /// Username by user id, read once per evaluation run.
    ///
    /// A user that no longer exists is simply missing from the map, which the
    /// facts builder turns into an unknown name rather than a wrong one.
    pub(crate) async fn lifecycle_usernames_by_id(&self) -> AppResult<HashMap<String, String>> {
        Ok(self
            .services
            .identity
            .users
            .list_all()
            .await?
            .into_iter()
            .map(|user| (user.id, user.username))
            .collect())
    }
}

#[cfg(test)]
mod decision_change_tests {
    use super::decision_deletes_more;
    use scryer_rules::lifecycle_actions::LifecycleActions;

    fn actions(delete_files: bool, delete_title: bool, search: bool) -> LifecycleActions {
        LifecycleActions {
            delete_files,
            delete_title,
            search,
            ..LifecycleActions::default()
        }
    }

    #[test]
    fn each_delete_head_is_compared_on_its_own() {
        let files = actions(true, false, false);
        let title = actions(false, true, false);
        let both = actions(true, true, false);
        let none = actions(false, false, true);

        assert!(decision_deletes_more(Some(&files), &title));
        assert!(decision_deletes_more(Some(&title), &files));
        assert!(decision_deletes_more(Some(&files), &both));
        assert!(decision_deletes_more(Some(&none), &files));
        assert!(decision_deletes_more(None, &title));

        assert!(!decision_deletes_more(Some(&both), &files));
        assert!(!decision_deletes_more(Some(&both), &title));
        assert!(!decision_deletes_more(
            Some(&files),
            &actions(true, false, true)
        ));
        assert!(!decision_deletes_more(Some(&files), &none));
        assert!(!decision_deletes_more(None, &none));
    }
}
