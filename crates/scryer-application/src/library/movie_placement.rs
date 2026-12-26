mod refusal;

pub(super) use refusal::{MAJORITY_OUTSIDE_RECORDED_FOLDER, SOURCE_OUTSIDE_RECORDED_FOLDER};

use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use scryer_domain::{MediaFacet, Title};
use serde::Deserialize;

use crate::stored_paths::stored_path_to_path_buf;
use crate::{AppError, AppResult, AppUseCase, MOVIE_PLACEMENT_KEY, SETTINGS_SCOPE_SYSTEM};

#[derive(Debug, Clone, Default)]
pub(crate) struct MoviePlacement(Arc<BTreeSet<String>>);

#[derive(Deserialize)]
struct PlacementSetting {
    version: u32,
    mode: String,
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
        Ok(Self(Arc::new(libraries)))
    }

    pub(crate) fn library_ids(&self) -> &BTreeSet<String> {
        &self.0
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
        if title.facet != MediaFacet::Movie || !self.0.contains(&title.library_id) {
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
