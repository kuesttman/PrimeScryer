use std::collections::HashMap;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
pub use scryer_domain::file_tags::{FileTagAssignment, FileTagDefinition, FileTagSource};
use scryer_domain::{AppPermission, ConfigurationChangeAction, Id, LibraryPermission, User};

use crate::{AppError, AppResult, AppUseCase, authorization::effective_library_permission};

#[cfg(test)]
mod tests;

/// A code is not an uppercase ASCII identifier.
pub const INVALID_CODE: &str = "FILE_TAG_INVALID_CODE";
/// A custom name is blank or too long.
pub const INVALID_NAME: &str = "FILE_TAG_INVALID_NAME";
/// A color or symbol is outside the supported palette.
pub const INVALID_STYLE: &str = "FILE_TAG_INVALID_STYLE";
/// A definition already owns this code.
pub const CODE_TAKEN: &str = "FILE_TAG_CODE_TAKEN";
/// No definition has this id.
pub const DEFINITION_NOT_FOUND: &str = "FILE_TAG_DEFINITION_NOT_FOUND";
/// A system definition cannot be deleted or given a custom name.
pub const SYSTEM_IMMUTABLE: &str = "FILE_TAG_SYSTEM_IMMUTABLE";
/// Computed tags and their definitions cannot be changed by operators or rules.
pub const COMPUTED_IMMUTABLE: &str = "FILE_TAG_COMPUTED_IMMUTABLE";
/// An assignment request has no files or exceeds the batch limit.
pub const BATCH_SIZE: &str = "FILE_TAG_BATCH_SIZE";
/// A file is no longer in the live catalog.
pub const FILE_NOT_FOUND: &str = "FILE_TAG_FILE_NOT_FOUND";

pub const ALL: &[&str] = &[
    INVALID_CODE,
    INVALID_NAME,
    INVALID_STYLE,
    CODE_TAKEN,
    DEFINITION_NOT_FOUND,
    SYSTEM_IMMUTABLE,
    COMPUTED_IMMUTABLE,
    BATCH_SIZE,
    FILE_NOT_FOUND,
];

pub const MAX_FILE_TAG_BATCH: usize = 5000;
/// Stable definition id for the tag derived from active episode segments.
pub const EPISODE_SEGMENTS_TAG_ID: &str = "system:episode_segments";

/// Whether a file tag's definition and assignments are managed by Scryer.
pub fn is_file_tag_read_only(id: &str) -> bool {
    id == EPISODE_SEGMENTS_TAG_ID
}

/// Refusal shared by definition and assignment writes for computed tags.
pub fn computed_tag_immutable() -> AppError {
    AppError::validation_refused(
        COMPUTED_IMMUTABLE,
        "Computed file tags and their definitions cannot be changed",
    )
}

const COLORS: &[&str] = &["gray", "red", "orange", "yellow", "green", "blue", "purple"];
const SYMBOLS: &[&str] = &[
    "tag",
    "warning",
    "quality",
    "codec",
    "subtitles",
    "language",
];

pub struct FileTagRow {
    pub file_id: String,
    pub library_id: String,
    pub assignment: FileTagAssignment,
}

#[derive(Clone)]
pub struct FileTagChange {
    pub tag_id: String,
    pub file_ids: Vec<String>,
    pub source: FileTagSource,
    pub apply: bool,
    pub assigned_at: DateTime<Utc>,
    /// Libraries the operator may manage, or the configured scope of a rule.
    pub allowed_libraries: Vec<String>,
}

#[async_trait]
pub trait FileTagRepository: Send + Sync {
    async fn list_definitions(&self, after: &str, limit: i64) -> AppResult<Vec<FileTagDefinition>>;
    async fn definitions_by_code(&self, codes: &[String]) -> AppResult<Vec<FileTagDefinition>>;
    async fn create_definition(
        &self,
        definition: &FileTagDefinition,
    ) -> AppResult<FileTagDefinition>;
    async fn update_definition(
        &self,
        id: &str,
        name: Option<&str>,
        color: Option<&str>,
        symbol: Option<&str>,
    ) -> AppResult<FileTagDefinition>;
    async fn delete_definition(&self, id: &str) -> AppResult<i64>;
    async fn change_assignments(&self, change: &FileTagChange) -> AppResult<u64>;
    async fn list_assignments(&self, file_ids: &[String]) -> AppResult<Vec<FileTagRow>>;
    async fn count_tagged_files(&self, tag_id: &str, libraries: &[String]) -> AppResult<i64>;
    async fn tagged_file_ids(
        &self,
        tag_id: &str,
        libraries: &[String],
        after: &str,
        limit: i64,
    ) -> AppResult<Vec<String>>;
}

fn validate_code(code: &str) -> AppResult<()> {
    if code.len() <= 64
        && code.as_bytes().first().is_some_and(u8::is_ascii_uppercase)
        && code
            .bytes()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_')
    {
        return Ok(());
    }
    Err(AppError::validation_refused(
        INVALID_CODE,
        "Use an uppercase ASCII identifier",
    ))
}

fn normalize_name(name: &str) -> AppResult<String> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 120 || name.chars().any(char::is_control) {
        return Err(AppError::validation_refused(
            INVALID_NAME,
            "Use a name of 1 to 120 characters without control characters",
        ));
    }
    Ok(name.to_owned())
}

fn validate_style(color: Option<&str>, symbol: Option<&str>) -> AppResult<()> {
    if color.is_some_and(|value| !COLORS.contains(&value))
        || symbol.is_some_and(|value| !SYMBOLS.contains(&value))
    {
        return Err(AppError::validation_refused(
            INVALID_STYLE,
            "Choose a supported color and symbol",
        ));
    }
    Ok(())
}

fn validate_batch(ids: &[String]) -> AppResult<()> {
    if ids.is_empty() || ids.len() > MAX_FILE_TAG_BATCH {
        return Err(AppError::validation_refused(
            BATCH_SIZE,
            "Supply between 1 and 5000 file ids",
        ));
    }
    Ok(())
}

impl AppUseCase {
    pub(crate) fn file_tag_repository(&self) -> AppResult<&dyn FileTagRepository> {
        self.services.library.media_files.file_tags()
    }

    pub async fn file_tag_definitions(
        &self,
        _actor: &User,
        after: &str,
        limit: i32,
    ) -> AppResult<Vec<FileTagDefinition>> {
        self.file_tag_repository()?
            .list_definitions(after, i64::from(limit.clamp(1, 200)))
            .await
    }

    pub async fn create_file_tag_definition(
        &self,
        actor: &User,
        code: String,
        name: &str,
        color: String,
        symbol: String,
    ) -> AppResult<FileTagDefinition> {
        self.require_app_permission(actor, AppPermission::ManageCatalogSettings)
            .await?;
        validate_code(&code)?;
        validate_style(Some(&color), Some(&symbol))?;
        let definition = FileTagDefinition {
            id: Id::new().0,
            code,
            name: Some(normalize_name(name)?),
            color,
            symbol,
            created_by: Some(actor.id.clone()),
        };
        let created = self
            .file_tag_repository()?
            .create_definition(&definition)
            .await?;
        self.emit_configuration_changed_event(
            actor,
            "file_tag",
            Some(created.id.clone()),
            ConfigurationChangeAction::Saved,
        )
        .await;
        Ok(created)
    }

    pub async fn update_file_tag_definition(
        &self,
        actor: &User,
        id: &str,
        name: Option<&str>,
        color: Option<&str>,
        symbol: Option<&str>,
    ) -> AppResult<FileTagDefinition> {
        self.require_app_permission(actor, AppPermission::ManageCatalogSettings)
            .await?;
        if is_file_tag_read_only(id) {
            return Err(computed_tag_immutable());
        }
        validate_style(color, symbol)?;
        let name = name.map(normalize_name).transpose()?;
        let updated = self
            .file_tag_repository()?
            .update_definition(id, name.as_deref(), color, symbol)
            .await?;
        self.emit_configuration_changed_event(
            actor,
            "file_tag",
            Some(updated.id.clone()),
            ConfigurationChangeAction::Saved,
        )
        .await;
        Ok(updated)
    }

    pub async fn delete_file_tag_definition(&self, actor: &User, id: &str) -> AppResult<i64> {
        self.require_app_permission(actor, AppPermission::ManageCatalogSettings)
            .await?;
        let affected = self.file_tag_repository()?.delete_definition(id).await?;
        self.emit_configuration_changed_event(
            actor,
            "file_tag",
            Some(id.to_owned()),
            ConfigurationChangeAction::Deleted,
        )
        .await;
        Ok(affected)
    }

    pub async fn set_manual_file_tag(
        &self,
        actor: &User,
        tag_id: &str,
        file_ids: &[String],
        apply: bool,
    ) -> AppResult<u64> {
        validate_batch(file_ids)?;
        let libraries = self
            .authorized_library_ids(actor, None, LibraryPermission::ManageTitles)
            .await?;
        self.file_tag_repository()?
            .change_assignments(&FileTagChange {
                tag_id: tag_id.to_owned(),
                file_ids: file_ids.to_vec(),
                source: FileTagSource::Manual,
                apply,
                assigned_at: Utc::now(),
                allowed_libraries: libraries,
            })
            .await
    }

    pub async fn media_file_tags(
        &self,
        actor: &User,
        ids: &[String],
    ) -> AppResult<HashMap<String, Vec<FileTagAssignment>>> {
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        let authorization = self.authorization_for_actor(actor).await?;
        let rows = self
            .services
            .library
            .media_files
            .list_file_tag_assignments(ids)
            .await?;
        let mut tags = HashMap::<_, Vec<_>>::new();
        for row in rows {
            if effective_library_permission(
                &authorization,
                &row.library_id,
                LibraryPermission::View,
            ) {
                tags.entry(row.file_id).or_default().push(row.assignment);
            }
        }
        Ok(tags)
    }

    pub async fn file_tag_file_count(&self, actor: &User, tag_id: &str) -> AppResult<i64> {
        let libraries = self
            .authorized_library_ids(actor, None, LibraryPermission::View)
            .await?;
        self.file_tag_repository()?
            .count_tagged_files(tag_id, &libraries)
            .await
    }

    pub async fn tagged_media_file_ids(
        &self,
        actor: &User,
        tag_id: &str,
        after: &str,
        limit: i32,
    ) -> AppResult<Vec<String>> {
        let libraries = self
            .authorized_library_ids(actor, None, LibraryPermission::View)
            .await?;
        self.file_tag_repository()?
            .tagged_file_ids(tag_id, &libraries, after, i64::from(limit.clamp(1, 200)))
            .await
    }
}
