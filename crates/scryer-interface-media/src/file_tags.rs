use async_graphql::{Enum, ID, SimpleObject};
use chrono::{DateTime, Utc};
use scryer_application::file_tags::{FileTagAssignment, FileTagSource};

pub use scryer_interface_media_types::FileTagDefinitionPayload;

/// How a file acquired a tag.
#[derive(Enum, Copy, Clone, Eq, PartialEq)]
pub enum FileTagOrigin {
    /// An operator assigned the tag.
    Manual,
    /// A rule assigned the tag.
    Rule,
    /// Scryer derived the tag from an active episode segment record.
    Computed,
}

/// The evidence recorded when a rule assigns a tag.
#[derive(SimpleObject, Clone)]
pub struct FileTagReasonPayload {
    /// Name of the measure that led the rule to assign the tag.
    pub measure: String,
    /// Value observed by the rule, when recorded.
    pub measured_value: Option<String>,
    /// Threshold used by the rule, when recorded.
    pub threshold: Option<String>,
}

/// One source of a tag on a media file.
#[derive(SimpleObject, Clone)]
pub struct FileTagAssignmentPayload {
    /// The tag definition shared by all assignments of this tag.
    pub definition: FileTagDefinitionPayload,
    /// Whether the tag was assigned by an operator or a rule, or computed by Scryer.
    pub origin: FileTagOrigin,
    /// ID of the rule that assigned the tag, or null for manual and computed tags.
    pub rule_id: Option<ID>,
    /// Evidence recorded by the rule, or null for manual and computed tags.
    pub reason: Option<FileTagReasonPayload>,
    /// Timestamp when the assignment or the underlying episode segment decision was recorded.
    pub assigned_at: DateTime<Utc>,
}

impl From<FileTagAssignment> for FileTagAssignmentPayload {
    fn from(assignment: FileTagAssignment) -> Self {
        let (origin, rule_id, reason) = match assignment.source {
            FileTagSource::Manual => (FileTagOrigin::Manual, None, None),
            FileTagSource::Computed => (FileTagOrigin::Computed, None, None),
            FileTagSource::Rule {
                rule_id,
                measure,
                measured_value,
                threshold,
            } => (
                FileTagOrigin::Rule,
                Some(ID::from(rule_id)),
                Some(FileTagReasonPayload {
                    measure,
                    measured_value,
                    threshold,
                }),
            ),
        };
        Self {
            definition: assignment.definition.into(),
            origin,
            rule_id,
            reason,
            assigned_at: assignment.assigned_at,
        }
    }
}
