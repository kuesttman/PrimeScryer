use async_graphql::{Enum, ID, SimpleObject};
use chrono::{DateTime, Utc};
use scryer_application::file_tags::{FileTagAssignment, FileTagDefinition, FileTagSource};

/// A label that can be assigned to media files.
#[derive(SimpleObject, Clone)]
pub struct FileTagDefinitionPayload {
    pub id: ID,
    /// Stable code used to translate system labels.
    pub code: String,
    /// The operator's label, or null for a system definition.
    pub name: Option<String>,
    pub color: String,
    pub symbol: String,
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
    Manual,
    Rule,
}

/// The evidence recorded when a rule assigns a tag.
#[derive(SimpleObject, Clone)]
pub struct FileTagReasonPayload {
    pub measure: String,
    pub measured_value: Option<String>,
    pub threshold: Option<String>,
}

/// One source of a tag on a media file.
#[derive(SimpleObject, Clone)]
pub struct FileTagAssignmentPayload {
    pub definition: FileTagDefinitionPayload,
    pub origin: FileTagOrigin,
    pub rule_id: Option<ID>,
    pub reason: Option<FileTagReasonPayload>,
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
