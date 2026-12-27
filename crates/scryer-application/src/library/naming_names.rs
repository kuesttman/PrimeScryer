use std::{
    collections::{HashMap, HashSet},
    ops::{Deref, DerefMut},
};

use chrono::Utc;
use scryer_domain::{LibraryPermission, MediaFacet, Title, User};

use crate::{
    AppError, AppResult, AppUseCase, TitleNamingTarget,
    error_reasons::{catalog::TITLE_NOT_FOUND, library::*},
    stored_paths::stored_path_to_path_buf,
};

use super::{
    filename_parser::recorded_folder_title_name,
    rename::{sanitize_filesystem_component, title_rename_guard_key, trailing_title_year_hint},
};

const MAX_NAMING_NAME_BYTES: usize = 255;
const MAX_NAMING_BATCH: usize = 100;

/// Naming helpers can render catalog titles and titles with an operator choice.
pub(crate) trait NamingTitle: Sync {
    fn metadata(&self) -> &Title;

    fn chosen_name(&self) -> Option<&str> {
        None
    }

    fn naming_name(&self) -> &str {
        self.chosen_name().unwrap_or(&self.metadata().name)
    }
}

impl NamingTitle for Title {
    fn metadata(&self) -> &Title {
        self
    }
}

#[derive(Clone)]
pub(crate) struct TitleForNaming {
    pub(super) title: Title,
    pub(super) chosen_name: Option<String>,
}

impl NamingTitle for TitleForNaming {
    fn metadata(&self) -> &Title {
        &self.title
    }

    fn chosen_name(&self) -> Option<&str> {
        self.chosen_name.as_deref()
    }
}

impl Deref for TitleForNaming {
    type Target = Title;

    fn deref(&self) -> &Title {
        &self.title
    }
}

impl DerefMut for TitleForNaming {
    fn deref_mut(&mut self) -> &mut Title {
        &mut self.title
    }
}

pub struct TitleNamingChoiceResult {
    pub title_id: String,
    pub chosen_name: Option<String>,
    pub reason_code: Option<&'static str>,
}

fn validate_chosen_name(value: &str) -> AppResult<&str> {
    let name = value.trim();
    if name.len() > MAX_NAMING_NAME_BYTES
        || value
            .chars()
            .any(|ch| ch.is_control() || matches!(ch, '/' | '\\'))
        || sanitize_filesystem_component(trailing_title_year_hint(name).unwrap_or(name)).is_empty()
    {
        return Err(AppError::validation_refused(
            RENAME_CHOSEN_NAME_INVALID,
            "chosen name must contain 1 to 255 bytes, with no path separators or control characters, and render a non-empty name",
        ));
    }
    Ok(name)
}

fn chosen_name_from_folder(folder: Option<&str>) -> Option<String> {
    let path = stored_path_to_path_buf(folder?);
    let name = recorded_folder_title_name(path.file_name()?.to_str()?)?;
    validate_chosen_name(&name).ok().map(str::to_owned)
}

fn naming_target_changed() -> AppError {
    AppError::validation_refused(
        RENAME_NAMING_TARGET_CHANGED,
        "title or recorded folder changed before the chosen name could be saved",
    )
}

impl AppUseCase {
    pub async fn load_title_naming_names(
        &self,
        ids: &[String],
    ) -> AppResult<HashMap<String, String>> {
        self.services.catalog.titles.title_naming_names(ids).await
    }

    pub async fn set_title_naming_name(
        &self,
        actor: &User,
        title_id: &str,
        facet: MediaFacet,
        name: Option<&str>,
    ) -> AppResult<Option<String>> {
        let ids = [title_id.to_owned()];
        let mut targets = self.naming_targets(actor, &ids, &facet).await?;
        let _guard = self
            .runtime
            .jobs
            .interactive_operation_guards
            .try_acquire(&title_rename_guard_key(title_id))
            .await
            .ok_or_else(|| {
                AppError::validation_refused(
                    RENAME_ALREADY_RUNNING,
                    "a rename is already running for this title",
                )
            })?;
        let name = name
            .map(validate_chosen_name)
            .transpose()?
            .map(str::to_owned);
        let written = self
            .services
            .catalog
            .titles
            .write_title_naming_names(
                &[(targets.remove(0), name.clone())],
                &actor.id,
                Utc::now(),
                false,
            )
            .await?;
        if !written.contains(title_id) {
            return Err(naming_target_changed());
        }
        Ok(name)
    }

    pub async fn fix_title_naming_names_from_folders(
        &self,
        actor: &User,
        ids: &[String],
        facet: MediaFacet,
    ) -> AppResult<Vec<TitleNamingChoiceResult>> {
        if ids.len() > MAX_NAMING_BATCH {
            return Err(AppError::validation_refused(
                RENAME_NAMING_BATCH_TOO_LARGE,
                "at most 100 titles may be submitted in one naming request",
            ));
        }
        let targets = self.naming_targets(actor, ids, &facet).await?;
        let mut choices = Vec::new();
        let mut guards = Vec::new();
        let mut results = Vec::with_capacity(targets.len());
        for title in targets {
            let mut result = TitleNamingChoiceResult {
                title_id: title.id.clone(),
                chosen_name: None,
                reason_code: Some(RENAME_FOLDER_NAME_UNCLEAR),
            };
            if let Some(name) = chosen_name_from_folder(title.folder_path.as_deref()) {
                if let Some(guard) = self
                    .runtime
                    .jobs
                    .interactive_operation_guards
                    .try_acquire(&title_rename_guard_key(&title.id))
                    .await
                {
                    guards.push(guard);
                    result.chosen_name = Some(name.clone());
                    result.reason_code = None;
                    choices.push((title, Some(name)));
                } else {
                    result.reason_code = Some(RENAME_ALREADY_RUNNING);
                }
            }
            results.push(result);
        }
        if choices.is_empty() {
            return Ok(results);
        }
        let written = self
            .services
            .catalog
            .titles
            .write_title_naming_names(&choices, &actor.id, Utc::now(), true)
            .await?;
        for result in &mut results {
            if result.chosen_name.is_some() && !written.contains(&result.title_id) {
                result.chosen_name = None;
                result.reason_code = Some(RENAME_NAMING_TARGET_CHANGED);
            }
        }
        Ok(results)
    }

    async fn naming_targets(
        &self,
        actor: &User,
        ids: &[String],
        facet: &MediaFacet,
    ) -> AppResult<Vec<TitleNamingTarget>> {
        if ids.is_empty() {
            return Err(AppError::validation_refused(
                TITLE_REQUIRED,
                "at least one title is required",
            ));
        }
        let distinct = ids.iter().collect::<HashSet<&String>>();
        if distinct.len() != ids.len() {
            return Err(AppError::validation_refused(
                TITLE_ID_RENAME_REQUEST_DUPLICATED,
                "duplicate title id in naming request",
            ));
        }
        let mut loaded = self
            .services
            .catalog
            .titles
            .title_naming_targets(ids)
            .await?
            .into_iter()
            .map(|title| (title.id.clone(), title))
            .collect::<HashMap<String, TitleNamingTarget>>();
        let permissions = self.library_permission_context(actor, None).await?;
        let mut targets = Vec::with_capacity(ids.len());
        for id in ids {
            let title = loaded.remove(id).ok_or_else(|| {
                AppError::not_found_reason(TITLE_NOT_FOUND, format!("title {id}"))
            })?;
            if !permissions.allows(&title.library_id, LibraryPermission::ManageTitles) {
                return Err(AppError::unauthorized_reason(
                    crate::error_reasons::authorization::LIBRARY_ACCESS_DENIED,
                    "You do not have access to this library",
                ));
            }
            if &title.facet != facet {
                return Err(AppError::validation_refused(
                    REQUESTED_FACET_DOES_NOT_MATCH_TITLE_FACET,
                    "requested facet does not match title facet",
                ));
            }
            targets.push(title);
        }
        if !self.resolve_rename_enabled(facet).await? {
            return Err(AppError::validation_refused(
                RENAMER_DISABLED,
                "renamer_disabled",
            ));
        }
        Ok(targets)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_title_naming_names() {
        let oversized = "é".repeat(128);
        for invalid in [
            "", "  ", ".", " . . ", "a/b", "a\\b", "a\0b", " name\n", "???", ":", ": (2020)",
            &oversized,
        ] {
            assert_eq!(
                validate_chosen_name(invalid)
                    .unwrap_err()
                    .validation_reason(),
                Some(RENAME_CHOSEN_NAME_INVALID),
                "{invalid:?}",
            );
        }
        assert_eq!(
            validate_chosen_name("  O Nome: Parte II  ").unwrap(),
            "O Nome: Parte II"
        );
        assert!(validate_chosen_name(&"a".repeat(255)).is_ok());
    }

    #[test]
    fn reads_title_naming_names_from_folder_spelling() {
        assert_eq!(
            chosen_name_from_folder(Some("/library/The A.B Show (2024) [tvdbid=1234]")).as_deref(),
            Some("The A.B Show"),
        );
        assert_eq!(
            chosen_name_from_folder(Some("/library/The A.B Show (2024) [tt12345 391]")).as_deref(),
            Some("The A.B Show"),
        );
        assert_eq!(
            chosen_name_from_folder(Some("/library/The A.B Show [anidb-1234]")).as_deref(),
            Some("The A.B Show"),
        );
        assert_eq!(
            chosen_name_from_folder(Some("/library/1917")).as_deref(),
            Some("1917"),
        );
        for folder in [
            "/library/[tvdbid=1234]",
            "/library/(2024)",
            "/library/___",
            "/library/Synthetic Show (2024) 93077",
            "/library/Name (2020) [1080p]",
            "/library/Synthetic Show [ 2024 ] 93077 (2025)",
        ] {
            assert!(chosen_name_from_folder(Some(folder)).is_none(), "{folder}");
        }
    }
}
