use async_graphql::{Enum, ID, SimpleObject};
use chrono::{DateTime, Utc};
use scryer_application::file_tags::{FileTagAssignment, FileTagDefinition, FileTagSource};

/// A label that can be assigned to media files.
#[derive(SimpleObject, Clone)]
pub struct FileTagDefinitionPayload {
    /// Unique ID of the file tag definition.
    pub id: ID,
    /// Stable code used to translate system labels.
    pub code: String,
    /// The operator's label, or null for a system definition.
    pub name: Option<String>,
    /// Palette color used to display the tag.
    pub color: String,
    /// Icon name used to display the tag.
    pub symbol: String,
    /// Whether the tag is built into Scryer.
    pub system: bool,
}

impl From<FileTagDefinition> for FileTagDefinitionPayload {
    fn from(tag: FileTagDefinition) -> Self {
        Self {
            id: ID::from(tag.id),
            code: tag.code,
            name: tag.name,
            color: tag.color,
            symbol: tag.symbol,
            system: tag.created_by.is_none(),
        }
    }
}

/// How a file acquired a tag.
#[derive(Enum, Copy, Clone, Eq, PartialEq)]
pub enum FileTagOrigin {
    /// An operator assigned the tag.
    Manual,
    /// A rule assigned the tag.
    Rule,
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
    /// Whether an operator or a rule assigned the tag.
    pub origin: FileTagOrigin,
    /// ID of the rule that assigned the tag, or null for a manual assignment.
    pub rule_id: Option<ID>,
    /// Evidence recorded by the rule, or null for a manual assignment.
    pub reason: Option<FileTagReasonPayload>,
    /// Timestamp when this assignment was recorded.
    pub assigned_at: DateTime<Utc>,
}

impl From<FileTagAssignment> for FileTagAssignmentPayload {
    fn from(assignment: FileTagAssignment) -> Self {
        let (origin, rule_id, reason) = match assignment.source {
            FileTagSource::Manual => (FileTagOrigin::Manual, None, None),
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
