use async_graphql::{ID, SimpleObject};
use scryer_application::file_tags::{FileTagDefinition, is_file_tag_read_only};

/// A label that can appear on media files.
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
    /// Whether Scryer computes the tag and refuses changes to its definition and assignments.
    pub read_only: bool,
}

impl From<FileTagDefinition> for FileTagDefinitionPayload {
    fn from(tag: FileTagDefinition) -> Self {
        let read_only = is_file_tag_read_only(&tag.id);
        Self {
            id: ID::from(tag.id),
            code: tag.code,
            name: tag.name,
            color: tag.color,
            symbol: tag.symbol,
            system: tag.created_by.is_none(),
            read_only,
        }
    }
}
