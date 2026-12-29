use async_graphql::{Enum, ID, SimpleObject};
use scryer_application::intake::InventoryList;
use scryer_application::intake::execution::{Effect, EffectState, Mode, Run, RunState};
use scryer_application::intake::execution_review::Proof;

use super::Long;

/// Which eligible groups in the exact review to approve.
#[derive(Enum, Clone, Copy, Eq, PartialEq)]
#[graphql(remote = "Mode")]
pub enum IntakeExecutionApprovalMode {
    /// Include all eligible groups regardless of their selection.
    AllEligible,
    /// Include only eligible groups selected in the specified version.
    Selected,
}

/// State of an intake execution approval.
#[derive(Enum, Clone, Copy, Eq, PartialEq)]
#[graphql(remote = "RunState")]
pub enum IntakeExecutionRunState {
    /// The approved intent is being copied into the journal.
    Copying,
    /// All approved effects are recorded and await explicit execution.
    Approved,
    /// The source review is unavailable and copying cannot resume.
    Interrupted,
}

/// Durable protocol for an intake execution approval.
#[derive(SimpleObject)]
pub struct IntakeExecutionPayload {
    /// The execution ID.
    id: ID,
    /// The batch that produced the review.
    batch_id: ID,
    /// The sealed review, when this execution was based on a review.
    review_id: Option<ID>,
    /// Current approval state.
    state: IntakeExecutionRunState,
    /// Number of effects durably recorded so far.
    effect_count: Long,
    /// Stable reason code, if any.
    reason: Option<String>,
    /// When the approval was first recorded, as an RFC 3339 instant.
    created_at: String,
}

impl From<Run> for IntakeExecutionPayload {
    fn from(run: Run) -> Self {
        Self {
            id: ID(run.id),
            batch_id: ID(run.batch_id),
            review_id: run.review_id.map(ID),
            state: run.state.into(),
            effect_count: Long(run.effect_count),
            reason: run.reason,
            created_at: run.created_at.to_rfc3339(),
        }
    }
}

/// The state of one journaled effect.
#[derive(Enum, Clone, Copy, Eq, PartialEq)]
#[graphql(remote = "EffectState")]
pub enum IntakeExecutionEffectState {
    /// Intent is recorded and has not been dispatched.
    Pending,
}

/// Abbreviated file evidence recorded in the review.
#[derive(SimpleObject)]
pub struct IntakeExecutionEvidence {
    /// The stable Drive file ID.
    id: ID,
    /// The path shown in the execution review.
    path: String,
    /// The observed Drive version.
    version: Option<String>,
    /// The observed file size in bytes.
    size_bytes: Option<Long>,
    /// The observed MD5 checksum.
    md5: Option<String>,
}

impl From<Proof> for IntakeExecutionEvidence {
    fn from(proof: Proof) -> Self {
        Self {
            id: ID(proof.id),
            path: proof.path,
            version: proof.version,
            size_bytes: proof.size.map(Long),
            md5: proof.md5,
        }
    }
}

/// One archival effect in the durable approval journal.
#[derive(SimpleObject)]
pub struct IntakeExecutionEffectPayload {
    /// The stable sequence within this execution.
    sequence: Long,
    /// The group ID from the sealed review.
    group_id: ID,
    /// Current effect state.
    state: IntakeExecutionEffectState,
    /// The archived file's evidence before execution.
    before: IntakeExecutionEvidence,
    /// The retained equal file's evidence.
    survivor: Option<IntakeExecutionEvidence>,
    /// The exact archive path shown at approval.
    destination_path: Option<String>,
    /// Stable reason code, if any.
    reason: Option<String>,
}

impl From<Effect> for IntakeExecutionEffectPayload {
    fn from(effect: Effect) -> Self {
        let snapshot = effect.intent.snapshot;
        Self {
            sequence: Long(effect.sequence),
            group_id: ID(effect.group_id),
            state: effect.state.into(),
            before: snapshot.before.into(),
            survivor: snapshot.survivor.map(Into::into),
            destination_path: snapshot.destination_path,
            reason: effect.reason,
        }
    }
}

/// One page of intake execution approvals.
#[derive(SimpleObject)]
pub struct IntakeExecutionHistoryPayload {
    /// Approvals from newest to oldest.
    items: Vec<IntakeExecutionPayload>,
    /// Cursor for the next page, if any.
    next_cursor: Option<String>,
}

/// One page of journaled effects.
#[derive(SimpleObject)]
pub struct IntakeExecutionEffectsPayload {
    /// Approved effects in their review order.
    items: Vec<IntakeExecutionEffectPayload>,
    /// Cursor for the next page, if any.
    next_cursor: Option<String>,
}

impl From<InventoryList<Run>> for IntakeExecutionHistoryPayload {
    fn from(page: InventoryList<Run>) -> Self {
        Self {
            items: page.items.into_iter().map(Into::into).collect(),
            next_cursor: page.next_cursor,
        }
    }
}

impl From<InventoryList<Effect>> for IntakeExecutionEffectsPayload {
    fn from(page: InventoryList<Effect>) -> Self {
        Self {
            items: page.items.into_iter().map(Into::into).collect(),
            next_cursor: page.next_cursor,
        }
    }
}
