use async_graphql::{Enum, ID, SimpleObject};
use chrono::{DateTime, Utc};
use scryer_application::file_tags::{
    FileTagAssignment, FileTagDefinition, FileTagSource, is_file_tag_read_only,
};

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

/// Optional filters for the tagged media file listing.
#[derive(async_graphql::InputObject)]
pub struct TaggedMediaFileFilterInput {
    /// Only files carrying this tag. Omit to include every tagged file.
    pub tag_id: Option<ID>,
    /// Only files in this library. The caller must have privileged access to it.
    pub library_id: Option<ID>,
    /// Only files in these media facets. Null includes all permitted facets. An empty list matches no files.
    pub facets: Option<Vec<crate::types::MediaFacetValue>>,
}

impl From<TaggedMediaFileFilterInput> for scryer_application::file_tags::TaggedMediaFileFilter {
    fn from(input: TaggedMediaFileFilterInput) -> Self {
        Self {
            tag_id: input.tag_id.map(|id| id.to_string()),
            library_id: input.library_id.map(|id| id.to_string()),
            facets: input.facets.map(|facets| {
                facets
                    .into_iter()
                    .map(crate::types::MediaFacetValue::into_domain)
                    .collect()
            }),
        }
    }
}

/// A page of live tagged media files in libraries the caller may inspect.
#[derive(SimpleObject)]
pub struct TaggedMediaFilePagePayload {
    /// Matching files in ascending file ID order, with one entry per file.
    pub nodes: Vec<TaggedMediaFilePayload>,
    /// Cursor and continuation state for this page.
    pub page_info: TaggedMediaFilePageInfo,
}

/// Pagination information for tagged media files.
#[derive(SimpleObject)]
pub struct TaggedMediaFilePageInfo {
    /// Opaque cursor for the final file, or null for an empty page.
    pub end_cursor: Option<String>,
    /// Whether another matching file follows this page.
    pub has_next_page: bool,
}

/// A live media file carrying one or more tags.
#[derive(SimpleObject)]
pub struct TaggedMediaFilePayload {
    /// Catalog ID of the media file.
    pub file_id: ID,
    /// Title that owns the file.
    pub title: TaggedMediaFileTitlePayload,
    /// Library that owns the title.
    pub library: TaggedMediaFileLibraryPayload,
    /// Media facet of the title.
    pub facet: crate::types::MediaFacetValue,
    /// Full catalog path of the file.
    pub file_path: String,
    /// Display resolution from the catalog, or null when unknown.
    pub resolution: Option<String>,
    /// Video bitrate in kilobits per second, or null when unknown.
    pub video_bitrate_kbps: Option<i32>,
    /// Display video codec from the catalog, or null when unknown.
    pub video_codec: Option<String>,
    /// Active tag assignments for the file, including computed tags.
    pub tags: Vec<FileTagAssignmentPayload>,
    /// A bounded preview of the episodes mapped to this file. Empty for movies.
    pub episode_preview: TaggedMediaFileEpisodePreviewPayload,
}

/// The title identity used to navigate from a tagged file.
#[derive(SimpleObject)]
pub struct TaggedMediaFileTitlePayload {
    /// Catalog ID of the title.
    pub id: ID,
    /// Display name of the title.
    pub name: String,
    /// Route slug of the title, when one is available.
    pub slug: Option<String>,
}

/// The library identity used to navigate from a tagged file.
#[derive(SimpleObject)]
pub struct TaggedMediaFileLibraryPayload {
    /// Catalog ID of the library.
    pub id: ID,
    /// Route slug of the library, when one is available.
    pub slug: Option<String>,
}

/// A short preview of the episodes covered by a tagged file.
#[derive(SimpleObject)]
pub struct TaggedMediaFileEpisodePreviewPayload {
    /// Up to three episodes, ordered numerically by season and episode number.
    pub episodes: Vec<TaggedMediaFileEpisodePayload>,
    /// Whether the file covers more episodes than are shown here.
    pub has_more: bool,
}

/// An episode covered by the tagged file.
#[derive(SimpleObject)]
pub struct TaggedMediaFileEpisodePayload {
    /// Catalog ID of the episode.
    pub id: ID,
    /// Season number as stored in the catalog, when available.
    pub season_number: Option<String>,
    /// Episode number as stored in the catalog, when available.
    pub episode_number: Option<String>,
    /// Display label of the episode, when available.
    pub label: Option<String>,
}

impl From<scryer_application::file_tags::TaggedMediaFilePage> for TaggedMediaFilePagePayload {
    fn from(page: scryer_application::file_tags::TaggedMediaFilePage) -> Self {
        Self {
            nodes: page
                .nodes
                .into_iter()
                .map(|file| TaggedMediaFilePayload {
                    file_id: file.file_id.into(),
                    title: TaggedMediaFileTitlePayload {
                        id: file.title_id.into(),
                        name: file.title_name,
                        slug: file.title_slug,
                    },
                    library: TaggedMediaFileLibraryPayload {
                        id: file.library_id.into(),
                        slug: file.library_slug,
                    },
                    facet: crate::types::MediaFacetValue::from_domain(file.facet),
                    file_path: file.file_path,
                    resolution: file.resolution,
                    video_bitrate_kbps: file.video_bitrate_kbps,
                    video_codec: file.video_codec,
                    tags: file.tags.into_iter().map(Into::into).collect(),
                    episode_preview: TaggedMediaFileEpisodePreviewPayload {
                        episodes: file
                            .episode_preview
                            .episodes
                            .into_iter()
                            .map(|episode| TaggedMediaFileEpisodePayload {
                                id: episode.id.into(),
                                season_number: episode.season_number,
                                episode_number: episode.episode_number,
                                label: episode.label,
                            })
                            .collect(),
                        has_more: file.episode_preview.has_more,
                    },
                })
                .collect(),
            page_info: TaggedMediaFilePageInfo {
                end_cursor: page.end_cursor,
                has_next_page: page.has_next_page,
            },
        }
    }
}
