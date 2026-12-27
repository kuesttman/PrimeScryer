mod refusal;

pub(super) use refusal::{MAJORITY_OUTSIDE_RECORDED_FOLDER, SOURCE_OUTSIDE_RECORDED_FOLDER};

use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use scryer_domain::{MediaFacet, Title};
use serde::{Deserialize, Serialize};

use crate::stored_paths::stored_path_to_path_buf;
use crate::{AppError, AppResult, AppUseCase, MOVIE_PLACEMENT_KEY, SETTINGS_SCOPE_SYSTEM};

#[derive(Debug, Clone, Default)]
pub(crate) struct MoviePlacement {
    all_libraries: bool,
    libraries: Arc<BTreeSet<String>>,
}

#[derive(Deserialize, Serialize)]
struct PlacementSetting {
    version: u32,
    mode: String,
    /// Covers every movie library, including ones created after the save.
    #[serde(default)]
    all_libraries: bool,
    library_ids: Vec<String>,
}

impl MoviePlacement {
    pub(super) fn parse(raw: &str) -> AppResult<Self> {
        let invalid_config = || {
            AppError::validation_refused(
                refusal::INVALID_CONFIG,
                "Invalid movie placement configuration.",
            )
        };
        if !raw.trim_start().starts_with('{') {
            return Err(invalid_config());
        }
        let setting: PlacementSetting = serde_json::from_str(raw).map_err(|_| invalid_config())?;
        if setting.version != 1 {
            return Err(AppError::validation_refused(
                refusal::UNSUPPORTED_VERSION,
                "Unsupported movie placement configuration version.",
            ));
        }
        if setting.mode != "keep" {
            return Err(AppError::validation_refused(
                refusal::UNSUPPORTED_MODE,
                "Unsupported movie placement mode.",
            ));
        }
        let mut libraries = BTreeSet::new();
        for id in setting.library_ids {
            if id.trim().is_empty() || id.trim() != id || !libraries.insert(id) {
                return Err(AppError::validation_refused(
                    refusal::INVALID_LIBRARY_IDS,
                    "Movie placement requires distinct, non-empty library IDs.",
                ));
            }
        }
        Ok(Self {
            all_libraries: setting.all_libraries,
            libraries: Arc::new(libraries),
        })
    }

    pub(crate) fn library_ids(&self) -> &BTreeSet<String> {
        &self.libraries
    }

    pub(crate) fn covers_all_libraries(&self) -> bool {
        self.all_libraries
    }

    /// Whether any movie library keeps its categories.
    pub(crate) fn is_active(&self) -> bool {
        self.all_libraries || !self.libraries.is_empty()
    }

    /// A kept destination also protects its source from folder cleanup:
    /// changing the destination can bypass a collision that prevented the old move.
    pub(crate) fn kept_destination(
        &self,
        title: &Title,
        source_root: &Path,
        destination_root: &Path,
        rendered: &Path,
    ) -> Option<PathBuf> {
        if title.facet != MediaFacet::Movie
            || !(self.all_libraries || self.libraries.contains(&title.library_id))
        {
            return None;
        }
        let recorded = title.folder_path.as_deref()?.trim();
        if recorded.is_empty() {
            return None;
        }
        let recorded = stored_path_to_path_buf(recorded);
        let relative = recorded.strip_prefix(source_root).ok()?;
        if relative
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
        {
            return None;
        }
        let parent = relative.parent()?;
        // The recorded parent owns the category. With a multi-level template,
        // only the rendered leaf participates, so no new categories are created.
        Some(destination_root.join(parent).join(rendered.file_name()?))
    }
}

/// A kept move only uses sources strictly inside the recorded title folder.
pub(crate) fn source_inside_recorded_folder(source: &Path, recorded: &Path) -> bool {
    source.strip_prefix(recorded).is_ok_and(|relative| {
        !relative.as_os_str().is_empty()
            && relative
                .components()
                .all(|component| matches!(component, Component::Normal(_)))
    })
}

impl AppUseCase {
    pub(crate) async fn prepare_movie_category_setting(
        &self,
        facet: &MediaFacet,
        keep: bool,
    ) -> AppResult<String> {
        if *facet != MediaFacet::Movie {
            return Err(AppError::validation_refused(
                refusal::MOVIE_SCOPE_REQUIRED,
                "The movie category setting requires the Movie scope.",
            ));
        }
        // Refuse unsupported data before writing any part of the media settings update.
        self.read_movie_placement().await?;
        let mut library_ids = Vec::new();
        if keep {
            library_ids = self
                .services
                .catalog
                .libraries
                .list(Some(MediaFacet::Movie))
                .await?
                .into_iter()
                .map(|library| library.id)
                .collect();
            library_ids.sort_unstable();
        }
        serde_json::to_string(&PlacementSetting {
            version: 1,
            mode: "keep".into(),
            all_libraries: keep,
            library_ids,
        })
        .map_err(|error| AppError::Repository(error.to_string()))
    }

    /// Whether the category preservation setting covers any library.
    pub async fn movie_category_setting(&self) -> AppResult<Option<bool>> {
        match self.read_movie_placement().await {
            Ok(placement) => Ok(Some(placement.is_active())),
            // An older server can still show and save unrelated settings.
            Err(error) if error.validation_reason().is_some() => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub(crate) async fn read_movie_placement(&self) -> AppResult<MoviePlacement> {
        match self
            .services
            .config
            .settings
            .get_setting_json_explicit(SETTINGS_SCOPE_SYSTEM, MOVIE_PLACEMENT_KEY, None)
            .await?
        {
            Some(raw) if raw.trim() != "null" => MoviePlacement::parse(&raw),
            _ => Ok(MoviePlacement::default()),
        }
    }
}

#[test]
fn movie_placement_rejects_invalid_settings_with_stable_reasons() {
    for (raw, reason) in [
        (r#"[1,"keep",["library"]]"#, refusal::INVALID_CONFIG),
        (
            r#"{"version":2,"mode":"keep","library_ids":[]}"#,
            refusal::UNSUPPORTED_VERSION,
        ),
        (
            r#"{"version":1,"mode":"rules","library_ids":[]}"#,
            refusal::UNSUPPORTED_MODE,
        ),
        (
            r#"{"version":1,"mode":"keep","library_ids":[" "]}"#,
            refusal::INVALID_LIBRARY_IDS,
        ),
        (
            r#"{"version":1,"mode":"keep","library_ids":["a","a"]}"#,
            refusal::INVALID_LIBRARY_IDS,
        ),
    ] {
        assert_eq!(
            MoviePlacement::parse(raw).unwrap_err().validation_reason(),
            Some(reason)
        );
    }
}
