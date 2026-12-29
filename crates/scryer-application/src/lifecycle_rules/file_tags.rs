use std::collections::{BTreeMap, HashMap};

use scryer_rules::lifecycle_actions::{
    FileTagThreshold, LifecycleActionLiteral, LifecycleFileTagCheck,
};
use scryer_rules::validation::ValidationDiagnostic;

use crate::error_reasons::lifecycle::{FILE_TAG_FILE_OUTSIDE_SUBJECT, FILE_TAG_PREVIEW_ONLY};
use crate::file_tags::{
    COMPUTED_IMMUTABLE, DEFINITION_NOT_FOUND, FileTagDefinition, is_file_tag_read_only,
};
use crate::{AppError, AppResult, AppUseCase, TitleMediaFile};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum FileTagPreviewStatus {
    Clear,
    Indeterminate,
    Marked,
}

#[derive(Debug, Clone)]
pub struct FileTagPreview {
    pub definition: FileTagDefinition,
    pub measure: &'static str,
    pub measured_value: Option<String>,
    pub threshold: String,
    pub status: FileTagPreviewStatus,
}

pub type FileTagPreviews = BTreeMap<String, BTreeMap<String, FileTagPreview>>;

pub(super) fn preview_only() -> AppError {
    super::service::stored_actions_refused(FILE_TAG_PREVIEW_ONLY)
}

impl AppUseCase {
    pub(super) async fn file_tag_check_definitions(
        &self,
        literals: &[LifecycleActionLiteral],
    ) -> AppResult<(
        HashMap<String, FileTagDefinition>,
        Vec<ValidationDiagnostic>,
    )> {
        if literals.is_empty() {
            return Ok(Default::default());
        }
        let codes: Vec<_> = literals
            .iter()
            .map(|literal| literal.value.clone())
            .collect();
        let definitions: HashMap<_, _> = self
            .file_tag_repository()?
            .definitions_by_code(&codes)
            .await?
            .into_iter()
            .map(|tag| (tag.code.clone(), tag))
            .collect();
        let diagnostics = literals
            .iter()
            .filter_map(|literal| {
                let (code, message) = match definitions.get(&literal.value) {
                    None => (
                        DEFINITION_NOT_FOUND,
                        "The rule names a file tag that does not exist.",
                    ),
                    Some(tag) if is_file_tag_read_only(&tag.id) => (
                        COMPUTED_IMMUTABLE,
                        "Computed file tags cannot be assigned by lifecycle rules.",
                    ),
                    Some(_) => return None,
                };
                let mut diagnostic = ValidationDiagnostic::new(code, message);
                diagnostic.line = Some(literal.line);
                diagnostic.column = Some(literal.column);
                Some(diagnostic)
            })
            .collect();
        Ok((definitions, diagnostics))
    }

    pub(super) async fn require_file_tag_check_definitions(
        &self,
        literals: &[LifecycleActionLiteral],
    ) -> AppResult<HashMap<String, FileTagDefinition>> {
        let (definitions, diagnostics) = self.file_tag_check_definitions(literals).await?;
        if let Some(refusal) = diagnostics
            .iter()
            .find(|diagnostic| diagnostic.code == COMPUTED_IMMUTABLE)
            .or_else(|| diagnostics.first())
        {
            return Err(AppError::validation_refused_with_diagnostics(
                refusal.code,
                refusal.message.clone(),
                diagnostics,
            ));
        }
        Ok(definitions)
    }
}

pub(super) fn preview_checks<'a>(
    checks: &'a [LifecycleFileTagCheck],
    files: &[TitleMediaFile],
    title_id: &str,
    definitions: &HashMap<String, FileTagDefinition>,
) -> AppResult<Vec<(&'a str, FileTagPreview)>> {
    if checks.is_empty() {
        return Ok(Vec::new());
    }
    let files: HashMap<_, _> = files
        .iter()
        .filter(|file| file.title_id == title_id)
        .map(|file| (file.id.as_str(), file))
        .collect();
    checks
        .iter()
        .map(|check| {
            let file = files.get(check.file_id.as_str()).ok_or_else(|| {
                AppError::validation_refused(
                    FILE_TAG_FILE_OUTSIDE_SUBJECT,
                    "A file tag check named a file outside the live subject inventory.",
                )
            })?;
            let definition = definitions.get(&check.tag_code).ok_or_else(|| {
                AppError::validation_refused(DEFINITION_NOT_FOUND, "The file tag does not exist.")
            })?;
            let (measure, measured_value, threshold, status) = evidence(file, &check.threshold);
            Ok((
                check.file_id.as_str(),
                FileTagPreview {
                    definition: definition.clone(),
                    measure,
                    measured_value,
                    threshold,
                    status,
                },
            ))
        })
        .collect()
}

fn evidence(
    file: &TitleMediaFile,
    threshold: &FileTagThreshold,
) -> (&'static str, Option<String>, String, FileTagPreviewStatus) {
    let numeric = |value: Option<i32>, threshold: i32| {
        value
            .filter(|value| *value > 0)
            .map(|value| (value.to_string(), value < threshold))
    };
    let (measure, measured, threshold) = match *threshold {
        FileTagThreshold::VideoHeight(pixels) => (
            "video_height",
            numeric(file.video_height, pixels),
            pixels.to_string(),
        ),
        FileTagThreshold::VideoBitrateKbps(kbps) => (
            "video_bitrate_kbps",
            numeric(file.video_bitrate_kbps, kbps),
            kbps.to_string(),
        ),
        FileTagThreshold::VideoCodec(codec) => (
            "video_codec",
            file.video_codec
                .map(|value| (value.to_string(), value != codec)),
            codec.to_string(),
        ),
    };
    let (measured_value, status) = match measured.filter(|_| file.has_published_local_analysis()) {
        Some((value, true)) => (Some(value), FileTagPreviewStatus::Marked),
        Some((value, false)) => (Some(value), FileTagPreviewStatus::Clear),
        None => (None, FileTagPreviewStatus::Indeterminate),
    };
    (measure, measured_value, threshold, status)
}

pub(super) fn merge_preview(previews: &mut FileTagPreviews, checks: Vec<(&str, FileTagPreview)>) {
    for (file, check) in checks {
        previews
            .entry(file.to_string())
            .or_default()
            .entry(check.definition.id.clone())
            .and_modify(|previous| {
                if check.status > previous.status {
                    *previous = check.clone();
                }
            })
            .or_insert(check);
    }
}
