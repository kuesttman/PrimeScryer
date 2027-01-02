use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

use scryer_media_types::{Codec, ProbeStatus, StreamKind};
use scryer_rules::lifecycle_actions::scan_lifecycle_action_heads;
use scryer_rules::lifecycle_actions::{
    AudioTrackScope, FileTagThreshold, LibraryRuleList, LifecycleActionLiteral,
    LifecycleFileTagCheck, MediumVersionRange,
};
use scryer_rules::validation::ValidationDiagnostic;

use crate::error_reasons::lifecycle::FILE_TAG_FILE_OUTSIDE_SUBJECT;
use crate::file_tags::{
    COMPUTED_IMMUTABLE, DEFINITION_NOT_FOUND, FileTagDefinition, RuleFileTagFile,
    RuleFileTagVerdict, is_file_tag_read_only,
};
use crate::library_rules::{AudioScope, FormatRules};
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
    pub status: FileTagPreviewStatus,
    pub evidence: BTreeSet<FileTagPreviewEvidence>,
}

pub use crate::file_tags::RuleFileTagEvidence as FileTagPreviewEvidence;

#[derive(Debug, Clone)]
pub struct FileTagFilePreview {
    pub title_id: String,
    pub file_name: String,
    pub subject_ids: BTreeSet<String>,
    pub tags: BTreeMap<String, FileTagPreview>,
}

pub type FileTagPreviews = BTreeMap<String, FileTagFilePreview>;

pub(super) struct EvaluatedFileTagCheck<'a> {
    file: &'a TitleMediaFile,
    definition: &'a FileTagDefinition,
    evidence: FileTagPreviewEvidence,
    pub status: FileTagPreviewStatus,
}

/// The lists one library accepts, as the thresholds of the checks that
/// follow the library rules.
#[derive(Debug, serde::Serialize)]
pub(super) struct LibraryThresholds {
    containers: FileTagThreshold,
    video_codecs: FileTagThreshold,
    audio_codecs: FileTagThreshold,
}

impl LibraryThresholds {
    fn new(formats: &FormatRules) -> Option<Self> {
        let audio = formats.audio_codecs.value.join(",");
        let audio = match formats.audio_scope.value {
            AudioScope::Primary => format!("PRIMARY:{audio}"),
            AudioScope::Any => format!("ANY:{audio}"),
        };
        Some(Self {
            containers: FileTagThreshold::parse(
                "container_allowlist",
                &formats.containers.value.join(","),
            )?,
            video_codecs: FileTagThreshold::parse(
                "video_codec_allowlist",
                &formats.video_codecs.value.join(","),
            )?,
            audio_codecs: FileTagThreshold::parse("audio_codec_allowlist", &audio)?,
        })
    }

    fn list(&self, list: LibraryRuleList) -> &FileTagThreshold {
        match list {
            LibraryRuleList::Containers => &self.containers,
            LibraryRuleList::VideoCodecs => &self.video_codecs,
            LibraryRuleList::AudioCodecs => &self.audio_codecs,
        }
    }
}

/// What every library accepts, resolved once for a pass or a preview.
#[derive(Debug)]
pub(super) struct AcceptedFormats(BTreeMap<String, LibraryThresholds>);

impl AcceptedFormats {
    pub(super) fn of(&self, library_id: &str) -> Option<&LibraryThresholds> {
        self.0.get(library_id)
    }

    /// Digest of the lists in effect for a rule scoped to `library_ids`, where
    /// none means every library.
    pub(super) fn digest(&self, library_ids: &[String]) -> AppResult<String> {
        let scope: HashSet<&str> = library_ids.iter().map(String::as_str).collect();
        let lists: BTreeMap<_, _> = self
            .0
            .iter()
            .filter(|(id, _)| scope.is_empty() || scope.contains(id.as_str()))
            .collect();
        serde_json::to_vec(&lists)
            .map(|lists| blake3::hash(&lists).to_string())
            .map_err(|error| AppError::Repository(format!("accepted formats digest: {error}")))
    }
}

impl RuleFileTagVerdict {
    fn record(&mut self, tag_id: &str, mark: Option<FileTagPreviewEvidence>) {
        let stored = self.tags.entry(tag_id.to_owned()).or_default();
        // A positive check wins over both unknown and clear checks, and the
        // evidence chosen for persistence is stable across evaluation orders.
        if mark.is_some() && mark.as_ref() > stored.as_ref() {
            *stored = mark;
        }
    }
}

#[derive(Default)]
pub(super) struct RuleFileTagTitle {
    files: HashMap<String, RuleFileTagVerdict>,
}

impl RuleFileTagTitle {
    pub(super) fn record_subject(
        &mut self,
        title: &scryer_domain::Title,
        files: &[TitleMediaFile],
        checks: Option<&[LifecycleFileTagCheck]>,
        definitions: &HashMap<String, FileTagDefinition>,
        accepted: Option<&LibraryThresholds>,
    ) -> AppResult<Option<FileTagPreviewStatus>> {
        let evaluated =
            checks.map(|checks| preview_checks(checks, files, &title.id, definitions, accepted));
        let complete = matches!(&evaluated, Some(Ok(_)));
        for file in files.iter().filter(|file| file.title_id == title.id) {
            self.files.entry(file.id.clone()).or_default().complete &=
                complete && file.has_published_local_analysis();
        }
        let mut status = None;
        for check in evaluated.transpose()?.into_iter().flatten() {
            status = status.max(Some(check.status));
            match check.status {
                FileTagPreviewStatus::Clear => {}
                FileTagPreviewStatus::Indeterminate => self
                    .files
                    .entry(check.file.id.clone())
                    .or_default()
                    .record(&check.definition.id, None),
                FileTagPreviewStatus::Marked => self
                    .files
                    .entry(check.file.id.clone())
                    .or_default()
                    .record(&check.definition.id, Some(check.evidence)),
            }
        }
        Ok(status)
    }

    pub(super) fn into_files<'a>(
        self,
        title: &'a scryer_domain::Title,
        inventory: &[TitleMediaFile],
        check_absence: bool,
    ) -> impl Iterator<Item = RuleFileTagFile> + use<'a> {
        let unreached = inventory
            .iter()
            .filter(|file| {
                check_absence && file.title_id == title.id && !self.files.contains_key(&file.id)
            })
            .map(|file| (file.id.clone(), None))
            .collect::<Vec<_>>();
        self.files
            .into_iter()
            .map(|(id, verdict)| (id, Some(verdict)))
            .chain(unreached)
            .map(move |(file_id, verdict)| RuleFileTagFile {
                file_id,
                title_id: title.id.clone(),
                library_id: title.library_id.clone(),
                facet: title.facet.clone(),
                verdict,
            })
    }
}

impl AppUseCase {
    pub(crate) fn wake_file_tag_retirement(&self) {
        self.runtime.jobs.lifecycle_evaluation_wake.notify_one();
    }

    pub(crate) async fn file_tag_retirement_has_work(&self) -> AppResult<bool> {
        let Ok(repo) = self.file_tag_repository() else {
            return Ok(false);
        };
        repo.has_rule_file_tag_retirement(&self.disabled_facets().await?)
            .await
    }

    pub(super) async fn run_file_tag_retirements(&self) -> AppResult<()> {
        let Ok(repo) = self.file_tag_repository() else {
            return Ok(());
        };
        const PAGE_BUDGET: i64 = 128;
        let disabled = self.disabled_facets().await?;
        let mut queue = VecDeque::from(
            repo.list_rule_file_tag_retirements(&disabled, PAGE_BUDGET)
                .await?,
        );
        let list_full = queue.len() == PAGE_BUDGET as usize;
        let mut codes_by_rule = HashMap::new();
        for work in &mut queue {
            let source = work.rego_source.take();
            codes_by_rule
                .entry(work.rule_id.clone())
                .or_insert_with(|| {
                    source.and_then(|source| {
                        match scan_lifecycle_action_heads(&source, &work.rule_id) {
                            Ok(scan) => Some(
                                scan.file_tag_codes
                                    .into_iter()
                                    .map(|literal| literal.value)
                                    .collect::<Vec<_>>(),
                            ),
                            Err(error) => {
                                tracing::warn!(rule_set_id = %work.rule_id, %error,
                                    "could not read file tag codes for withdrawal");
                                None
                            }
                        }
                    })
                });
        }
        let mut failed_rules = HashSet::new();
        let mut finished = false;
        // Each healthy rule can advance even if an earlier rule cannot commit
        // its page. Failure leaves the durable cursor for the next tick.
        for _ in 0..PAGE_BUDGET {
            if self.restore_coordinator().shutdown_workers.is_cancelled() {
                return Ok(());
            }
            let Some(work) = queue.pop_front() else {
                break;
            };
            if failed_rules.contains(&work.rule_id) {
                continue;
            }
            let codes = codes_by_rule[&work.rule_id].as_deref();
            match repo.retire_rule_file_tags(&work, codes, 1000).await {
                Ok(true) => queue.push_back(work),
                Ok(false) => finished = true,
                Err(error) => {
                    tracing::warn!(rule_set_id = %work.rule_id, facet = %work.facet, %error,
                        "lifecycle file tag withdrawal failed");
                    failed_rules.insert(work.rule_id);
                }
            }
        }
        if queue
            .iter()
            .any(|work| !failed_rules.contains(&work.rule_id))
            || list_full && finished
        {
            self.wake_file_tag_retirement();
        }
        Ok(())
    }

    /// What every library accepts, for the checks that follow the library
    /// rules. A stored value that cannot be read fails the caller, so marks
    /// stay as they are instead of falling back to the built-in lists.
    pub(super) async fn file_tag_accepted_formats(&self) -> AppResult<AcceptedFormats> {
        let libraries = self.services.catalog.libraries.list(None).await?;
        self.accepted_formats(libraries)
            .await?
            .into_iter()
            .map(|(id, formats)| {
                LibraryThresholds::new(&formats)
                    .map(|lists| (id, lists))
                    .ok_or_else(|| {
                        AppError::Repository("stored library rules are invalid".to_string())
                    })
            })
            .collect::<AppResult<_>>()
            .map(AcceptedFormats)
    }

    /// The tags a rule's checks name, and whether any of those checks follows
    /// the library rules.
    pub(super) async fn rule_file_tag_definitions(
        &self,
        detail: &super::service::LifecycleRuleSetDetail,
    ) -> AppResult<(HashMap<String, FileTagDefinition>, bool)> {
        let scan = scan_lifecycle_action_heads(&detail.revision.rego_source, &detail.rule_set.id)
            .map_err(|error| {
            AppError::validation_refused(
                crate::error_reasons::lifecycle::RULE_COMPILE_FAILED,
                error.to_string(),
            )
        })?;
        let definitions = self
            .require_file_tag_check_definitions(&scan.file_tag_codes)
            .await?;
        Ok((definitions, scan.follows_library_rules))
    }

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
    checks: &[LifecycleFileTagCheck],
    files: &'a [TitleMediaFile],
    title_id: &str,
    definitions: &'a HashMap<String, FileTagDefinition>,
    accepted: Option<&LibraryThresholds>,
) -> AppResult<Vec<EvaluatedFileTagCheck<'a>>> {
    if checks.is_empty() {
        return Ok(Vec::new());
    }
    let files: HashMap<_, _> = files
        .iter()
        .filter(|file| file.title_id == title_id)
        .map(|file| (file.id.as_str(), file))
        .collect();
    let mut medium_versions = HashMap::new();
    checks
        .iter()
        .map(|check| {
            let file = files.get(check.file_id.as_str()).copied().ok_or_else(|| {
                AppError::validation_refused(
                    FILE_TAG_FILE_OUTSIDE_SUBJECT,
                    "A file tag check named a file outside the live subject inventory.",
                )
            })?;
            let definition = definitions.get(&check.tag_code).ok_or_else(|| {
                AppError::validation_refused(DEFINITION_NOT_FOUND, "The file tag does not exist.")
            })?;
            // The resolved list is what the evidence, and so the stored tag,
            // records: readers of the tag never resolve the rules again.
            let threshold = match &check.threshold {
                FileTagThreshold::LibraryRules(list) => {
                    accepted.map(|lists| lists.list(*list)).ok_or_else(|| {
                        AppError::validation_refused(
                            crate::library_rules::refusal::SCOPE_NOT_FOUND,
                            "the library does not exist",
                        )
                    })?
                }
                own => own,
            };
            let (evidence, status) = match threshold {
                FileTagThreshold::MissingMedium(range) => {
                    // Every check for this range shares the same subject inventory.
                    let best = *medium_versions.entry(*range).or_insert_with(|| {
                        files
                            .values()
                            .map(|file| medium_version_fit(file, range))
                            .max()
                            .unwrap_or(MediumVersionFit::Outside)
                    });
                    missing_medium_evidence(file, range, best)
                }
                threshold => evidence(file, threshold, &check.tag_code),
            };
            Ok(EvaluatedFileTagCheck {
                file,
                definition,
                evidence,
                status,
            })
        })
        .collect()
}

fn video_evidence(file: &TitleMediaFile, codecs: &[crate::VideoCodec]) -> Option<(String, bool)> {
    if file.analysis_details.report.status == ProbeStatus::Unsupported {
        return None;
    }
    if let Some(codec) = file.video_codec {
        return Some((codec.to_string(), !codecs.contains(&codec)));
    }
    // A known probe format such as VP8 can be absent from the release enum.
    let codec = file.analysis_details.selected_video()?.codec.as_ref()?;
    if let Some(value) = crate::VideoCodec::parse_file(codec.as_str()) {
        return Some((value.to_string(), !codecs.contains(&value)));
    }
    (codec.kind() == Some(StreamKind::Video)).then(|| (codec.as_str().to_ascii_uppercase(), true))
}

// The analyzer chooses the primary stream, which need not be the first.
fn audio_evidence(
    file: &TitleMediaFile,
    scope: AudioTrackScope,
    codecs: &[crate::AudioCodec],
) -> Option<(String, bool)> {
    if file.analysis_details.report.status == ProbeStatus::Unsupported {
        return None;
    }
    let mut accepted = None;
    let mut unknown = false;
    let streams = match scope {
        AudioTrackScope::Primary => &[][..],
        AudioTrackScope::Any => file.audio_streams.as_slice(),
    };
    let primary = (file.audio_codec.as_deref(), file.audio_profile.as_deref());
    let streams = streams
        .iter()
        .map(|stream| (stream.codec.as_deref(), stream.profile.as_deref()));
    for (raw, profile) in std::iter::once(primary).chain(streams) {
        match raw.and_then(|codec| crate::AudioCodec::from_analysis(codec, profile)) {
            Some(codec) if !codecs.contains(&codec) => return Some((codec.to_string(), true)),
            Some(codec) => accepted = Some(codec),
            None => {
                // The probe also recognizes codecs outside the release vocabulary.
                if let Some(raw) = raw {
                    let codec = Codec::from(raw.trim().to_ascii_lowercase());
                    if codec.kind() == Some(StreamKind::Audio) {
                        return Some((codec.as_str().to_ascii_uppercase(), true));
                    }
                }
                unknown = true;
            }
        }
    }
    if unknown {
        None
    } else {
        accepted.map(|codec| (codec.to_string(), false))
    }
}

fn evidence(
    file: &TitleMediaFile,
    threshold: &FileTagThreshold,
    tag_code: &str,
) -> (FileTagPreviewEvidence, FileTagPreviewStatus) {
    let numeric = |value: Option<i32>, threshold: i32| {
        positive_measure(value).map(|value| (value.to_string(), value < threshold))
    };
    let (measure, measured, threshold) = match threshold {
        FileTagThreshold::VideoHeight(pixels) => (
            "video_height",
            numeric(file.video_height, *pixels),
            pixels.to_string(),
        ),
        FileTagThreshold::VideoResolution(minimum) => (
            "video_resolution",
            video_resolution(file)
                .map(|class| (resolution_evidence(file, class), class < *minimum)),
            minimum.to_string(),
        ),
        FileTagThreshold::VideoBitrateKbps(kbps) => (
            "video_bitrate_kbps",
            numeric(file.video_bitrate_kbps, *kbps),
            kbps.to_string(),
        ),
        FileTagThreshold::VideoCodec(codec) => (
            "video_codec",
            file.video_codec
                .map(|value| (value.to_string(), value != *codec)),
            codec.to_string(),
        ),
        FileTagThreshold::VideoCodecAllowlist(codecs) => (
            "video_codec_allowlist",
            if tag_code == "UNSUPPORTED_VIDEO_CODEC" {
                video_evidence(file, codecs)
            } else {
                file.video_codec
                    .map(|value| (value.to_string(), !codecs.contains(&value)))
            },
            codecs
                .iter()
                .map(|codec| codec.as_str())
                .collect::<Vec<_>>()
                .join(","),
        ),
        FileTagThreshold::AudioCodecAllowlist(scope, codecs) => {
            let mode = match scope {
                AudioTrackScope::Primary => "PRIMARY",
                AudioTrackScope::Any => "ANY",
            };
            let list = codecs
                .iter()
                .map(|codec| codec.as_str())
                .collect::<Vec<_>>()
                .join(",");
            (
                "audio_codec_allowlist",
                audio_evidence(file, *scope, codecs),
                format!("{mode}:{list}"),
            )
        }
        FileTagThreshold::ContainerAllowlist(containers) => (
            "container_allowlist",
            file.container_format
                .as_deref()
                // An unsupported probe can publish the suffix without recognizing the content.
                .filter(|_| file.analysis_details.report.status != ProbeStatus::Unsupported)
                .and_then(scryer_domain::file_tags::analyzed_container)
                .map(|value| {
                    let outside = !containers.contains(&value);
                    (value, outside)
                }),
            containers.join(","),
        ),
        FileTagThreshold::LibraryRules(_) => unreachable!("resolved to the library's list"),
        FileTagThreshold::MissingMedium(_) => unreachable!("requires a subject inventory"),
    };
    let (measured_value, status) = match measured.filter(|_| file.has_published_local_analysis()) {
        Some((value, true)) => (Some(value), FileTagPreviewStatus::Marked),
        Some((value, false)) => (Some(value), FileTagPreviewStatus::Clear),
        None => (None, FileTagPreviewStatus::Indeterminate),
    };
    (
        FileTagPreviewEvidence {
            measure,
            measured_value,
            threshold,
        },
        status,
    )
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum MediumVersionFit {
    Outside,
    Unknown,
    Inside,
}

fn positive_measure(value: Option<i32>) -> Option<i32> {
    value.filter(|value| *value > 0)
}

fn video_resolution(file: &TitleMediaFile) -> Option<i32> {
    crate::media::release_labels::quality_from_video_dimensions(
        file.video_width,
        file.video_height,
    )?
    .strip_suffix('p')?
    .parse()
    .ok()
}

fn resolution_evidence(file: &TitleMediaFile, class: i32) -> String {
    let dimension =
        |value| positive_measure(value).map_or_else(|| "?".to_string(), |value| value.to_string());
    let width = dimension(file.video_width);
    let height = dimension(file.video_height);
    format!("{width}x{height} ({class}p)")
}

fn medium_version_fit(file: &TitleMediaFile, range: &MediumVersionRange) -> MediumVersionFit {
    if !file.has_published_local_analysis() {
        return MediumVersionFit::Unknown;
    }
    let within =
        |value, (min, max)| positive_measure(value).map(|value| (min..=max).contains(&value));
    let (min, max) = range.resolution;
    let resolution = video_resolution(file).map(|class| (min..=max).contains(&class));
    let bitrate = range
        .bitrate_kbps
        .map_or(Some(true), |bounds| within(file.video_bitrate_kbps, bounds));
    match (resolution, bitrate) {
        (Some(false), _) | (_, Some(false)) => MediumVersionFit::Outside,
        (Some(true), Some(true)) => MediumVersionFit::Inside,
        _ => MediumVersionFit::Unknown,
    }
}

fn missing_medium_evidence(
    file: &TitleMediaFile,
    range: &MediumVersionRange,
    best: MediumVersionFit,
) -> (FileTagPreviewEvidence, FileTagPreviewStatus) {
    let status = match best {
        MediumVersionFit::Outside => FileTagPreviewStatus::Marked,
        MediumVersionFit::Unknown => FileTagPreviewStatus::Indeterminate,
        MediumVersionFit::Inside => FileTagPreviewStatus::Clear,
    };
    let measured_value = if file.has_published_local_analysis() {
        let resolution = video_resolution(file).map(|class| resolution_evidence(file, class));
        let bitrate = range
            .bitrate_kbps
            .and(positive_measure(file.video_bitrate_kbps));
        match (resolution, bitrate) {
            (Some(resolution), Some(kbps)) => Some(format!("{resolution}, {kbps} kbps")),
            (Some(resolution), None) => Some(resolution),
            (None, Some(kbps)) => Some(format!("{kbps} kbps")),
            (None, None) => None,
        }
    } else {
        None
    };
    (
        FileTagPreviewEvidence {
            measure: "missing_medium",
            measured_value,
            threshold: range.to_string(),
        },
        status,
    )
}

pub(super) fn merge_preview(
    previews: &mut FileTagPreviews,
    checks: Vec<EvaluatedFileTagCheck<'_>>,
) {
    for check in checks {
        let file = previews.entry(check.file.id.clone()).or_insert_with(|| {
            let path = crate::stored_paths::stored_path_to_path_buf(&check.file.file_path);
            FileTagFilePreview {
                title_id: check.file.title_id.clone(),
                file_name: path
                    .file_name()
                    .map_or_else(String::new, |name| name.to_string_lossy().into_owned()),
                subject_ids: BTreeSet::new(),
                tags: BTreeMap::new(),
            }
        });
        let tag = file
            .tags
            .entry(check.definition.id.clone())
            .or_insert_with(|| FileTagPreview {
                definition: check.definition.clone(),
                status: check.status,
                evidence: BTreeSet::new(),
            });
        tag.status = tag.status.max(check.status);
        tag.evidence.insert(check.evidence);
    }
}

#[cfg(test)]
#[test]
fn codec_checks_distinguish_probe_only_formats_from_unknown_streams() {
    use crate::{AudioCodec, VideoCodec};
    use FileTagPreviewStatus::{Indeterminate, Marked};
    use scryer_media_types::{StreamDetail, StreamMetadata};

    let mut file = TitleMediaFile {
        scan_status: "scanned".into(),
        ..Default::default()
    };
    let audio =
        FileTagThreshold::AudioCodecAllowlist(AudioTrackScope::Primary, vec![AudioCodec::Aac]);
    let video = FileTagThreshold::VideoCodecAllowlist(vec![VideoCodec::H264]);
    file.analysis_details.selected_video_id = Some("v".into());
    file.analysis_details.streams.push(StreamDetail {
        kind: StreamKind::Video,
        metadata: StreamMetadata {
            id: Some("v".into()),
            ..Default::default()
        },
        ..Default::default()
    });
    file.analysis_details.streams[0].codec = Some(Codec::from("mpeg2video"));
    let mpeg2 = FileTagThreshold::VideoCodecAllowlist(vec![VideoCodec::Mpeg2]);
    assert_eq!(
        evidence(&file, &mpeg2, "UNSUPPORTED_VIDEO_CODEC").1,
        FileTagPreviewStatus::Clear
    );
    for (video_label, audio_label, expected) in [
        ("vp8", "mp2", Marked),
        ("unknown", "unknown", Indeterminate),
        ("future", "future", Indeterminate),
    ] {
        file.analysis_details.streams[0].codec = Some(Codec::from(video_label));
        file.audio_codec = Some(audio_label.into());
        assert_eq!(
            evidence(&file, &video, "NONSTANDARD_CODEC").1,
            Indeterminate
        );
        assert_eq!(
            evidence(&file, &video, "UNSUPPORTED_VIDEO_CODEC").1,
            expected
        );
        assert_eq!(
            evidence(&file, &audio, "UNSUPPORTED_AUDIO_CODEC").1,
            expected
        );
    }
}

#[cfg(test)]
#[test]
fn codec_checks_require_published_known_codecs_and_respect_audio_scope() {
    use crate::{AudioCodec, VideoCodec};
    use FileTagPreviewStatus::{Clear, Indeterminate, Marked};
    let video = FileTagThreshold::VideoCodecAllowlist(vec![VideoCodec::H264, VideoCodec::H265]);
    let audio = |scope| {
        FileTagThreshold::AudioCodecAllowlist(
            scope,
            vec![
                AudioCodec::Aac,
                AudioCodec::Ac3,
                AudioCodec::Eac3,
                AudioCodec::Flac,
            ],
        )
    };
    let primary = audio(AudioTrackScope::Primary);
    let any = audio(AudioTrackScope::Any);
    let checks = [
        (&video, "UNSUPPORTED_VIDEO_CODEC"),
        (&primary, "UNSUPPORTED_AUDIO_CODEC"),
        (&any, "UNSUPPORTED_AUDIO_CODEC"),
    ];
    let mut file = TitleMediaFile {
        video_codec: Some(VideoCodec::Vp9),
        audio_codec: Some("dts".into()),
        ..Default::default()
    };
    for (check, code) in checks {
        assert_eq!(evidence(&file, check, code).1, Indeterminate);
    }
    file.scan_status = "scanned".into();
    for (check, code) in checks {
        assert_eq!(evidence(&file, check, code).1, Marked);
    }
    for alias in ["avc", "x264", "h.264", "hevc", "x265"] {
        file.video_codec = VideoCodec::parse(alias);
        assert_eq!(evidence(&file, &video, "UNSUPPORTED_VIDEO_CODEC").1, Clear);
    }
    file.video_codec = None;
    assert_eq!(
        evidence(&file, &video, "UNSUPPORTED_VIDEO_CODEC").1,
        Indeterminate
    );
    for alias in [
        "e-ac-3",
        "ddp",
        "EAC3 Atmos",
        "DD+",
        "mp4a",
        "aac",
        "ac-3",
        "flac",
    ] {
        file.audio_codec = Some(alias.into());
        assert_eq!(
            evidence(&file, &primary, "UNSUPPORTED_AUDIO_CODEC").1,
            Clear,
            "{alias}"
        );
    }
    file.audio_codec = Some("dts".into());
    file.audio_profile = Some("DTS-HD MA".into());
    file.audio_streams =
        vec![serde_json::from_str(r#"{"codec":"dts","profile":"DTS-HD MA + DTS:X"}"#).unwrap()];
    assert_eq!(
        audio_evidence(&file, AudioTrackScope::Primary, &[AudioCodec::DtsMa]),
        Some(("DTSMA".into(), false))
    );
    assert_eq!(
        audio_evidence(&file, AudioTrackScope::Any, &[AudioCodec::DtsMa]),
        Some(("DTSX".into(), true))
    );
    file.audio_codec = Some("flac".into());
    file.audio_profile = None;
    file.audio_streams = vec![
        serde_json::from_str(r#"{"codec":"opus"}"#).unwrap(),
        serde_json::from_str(r#"{"codec":"flac"}"#).unwrap(),
    ];
    assert_eq!(
        evidence(&file, &primary, "UNSUPPORTED_AUDIO_CODEC").1,
        Clear
    );
    let (proof, status) = evidence(&file, &any, "UNSUPPORTED_AUDIO_CODEC");
    assert_eq!(status, Marked);
    assert_eq!(proof.measured_value.as_deref(), Some("OPUS"));
    assert_eq!(proof.threshold, "ANY:AAC,AC3,EAC3,FLAC");
    file.audio_codec = Some("unidentified".into());
    assert_eq!(
        evidence(&file, &primary, "UNSUPPORTED_AUDIO_CODEC").1,
        Indeterminate
    );
    assert_eq!(evidence(&file, &any, "UNSUPPORTED_AUDIO_CODEC").1, Marked);
    file.audio_streams.clear();
    assert_eq!(
        evidence(&file, &any, "UNSUPPORTED_AUDIO_CODEC").1,
        Indeterminate
    );
    file.analysis_details.report.status = ProbeStatus::Unsupported;
    file.audio_codec = Some("mp3".into());
    file.video_codec = Some(VideoCodec::Av1);
    for (check, code) in checks {
        assert_eq!(evidence(&file, check, code).1, Indeterminate);
    }
}

#[cfg(test)]
#[test]
fn container_checks_use_only_published_analysis() {
    use FileTagPreviewStatus::{Clear, Indeterminate, Marked};

    let threshold = FileTagThreshold::ContainerAllowlist(
        scryer_domain::file_tags::DEFAULT_CONTAINER_ALLOWLIST
            .split(',')
            .map(str::to_owned)
            .collect(),
    );
    let mut file = TitleMediaFile {
        file_path: "/fixture/wrong.mkv".into(),
        scan_status: "scanned".into(),
        ..Default::default()
    };
    for (raw, expected, value) in [
        ("matroska", Clear, Some("MKV")),
        ("matroska,webm", Clear, Some("MKV")),
        (" MKV ", Clear, Some("MKV")),
        ("mp4", Clear, Some("MP4")),
        ("mov", Clear, Some("MP4")),
        ("mov,mp4,m4a,3gp,3g2,mj2", Clear, Some("MP4")),
        ("M4V", Marked, Some("M4V")),
        ("webm", Marked, Some("WEBM")),
        ("strm", Indeterminate, None),
        (" ISO ", Indeterminate, None),
        ("img", Indeterminate, None),
        ("bin", Indeterminate, None),
        ("nrg", Indeterminate, None),
        ("m3u", Indeterminate, None),
        ("asx", Indeterminate, None),
        ("wpl", Indeterminate, None),
        ("unknown", Indeterminate, None),
        ("avi", Marked, Some("AVI")),
        ("flv", Marked, Some("FLV")),
        (" ", Indeterminate, None),
    ] {
        file.container_format = Some(raw.into());
        let (proof, status) = evidence(&file, &threshold, "LEGACY_CONTAINER");
        assert_eq!(status, expected, "{raw}");
        assert_eq!(proof.measured_value.as_deref(), value);
        assert_eq!(proof.threshold, "MKV,MP4");
    }
    file.file_path = "/fixture/wrong.avi".into();
    assert_eq!(
        evidence(&file, &threshold, "LEGACY_CONTAINER").1,
        Indeterminate
    );
    file.container_format = Some("avi".into());
    file.scan_status = "pending".into();
    assert_eq!(
        evidence(&file, &threshold, "LEGACY_CONTAINER").1,
        Indeterminate
    );
    file.analysis_details.revision = 1;
    assert_eq!(evidence(&file, &threshold, "LEGACY_CONTAINER").1, Marked);
    let allow_avi = FileTagThreshold::ContainerAllowlist(vec!["AVI".into()]);
    assert_eq!(evidence(&file, &allow_avi, "LEGACY_CONTAINER").1, Clear);

    file.analysis_details.report.status = ProbeStatus::Unsupported;
    for check in [&threshold, &allow_avi] {
        let (proof, status) = evidence(&file, check, "LEGACY_CONTAINER");
        assert_eq!(status, Indeterminate);
        assert_eq!(proof.measured_value, None);
    }
}

#[cfg(test)]
#[test]
fn checks_that_follow_the_library_rules_record_the_library_list() {
    use crate::library_rules::{RuleSource, SeasonContainer, Sourced};
    use FileTagPreviewStatus::{Clear, Marked};
    use scryer_domain::file_tags::{
        DEFAULT_AUDIO_CODEC_ALLOWLIST, DEFAULT_CONTAINER_ALLOWLIST, DEFAULT_VIDEO_CODEC_ALLOWLIST,
    };

    fn sourced<T>(value: T) -> Sourced<T> {
        Sourced {
            value,
            source: RuleSource::Default,
        }
    }
    let codes = |list: &str| sourced(list.split(',').map(str::to_owned).collect::<Vec<_>>());
    let built_in = FormatRules {
        containers: codes(DEFAULT_CONTAINER_ALLOWLIST),
        video_codecs: codes(DEFAULT_VIDEO_CODEC_ALLOWLIST),
        audio_codecs: codes(DEFAULT_AUDIO_CODEC_ALLOWLIST),
        audio_scope: sourced(AudioScope::Primary),
        preferred_container: sourced("MP4".to_owned()),
        season_container: sourced(SeasonContainer::Majority),
        tie_container: sourced("MP4".to_owned()),
    };
    let narrowed = FormatRules {
        containers: codes("MKV"),
        audio_scope: sourced(AudioScope::Any),
        ..built_in.clone()
    };
    let accepted = |films: &FormatRules, shows: &FormatRules| {
        AcceptedFormats(BTreeMap::from([
            ("films".to_owned(), LibraryThresholds::new(films).unwrap()),
            ("shows".to_owned(), LibraryThresholds::new(shows).unwrap()),
        ]))
    };

    let file = TitleMediaFile {
        id: "file".into(),
        title_id: "title".into(),
        scan_status: "scanned".into(),
        container_format: Some("mp4".into()),
        audio_codec: Some("aac".into()),
        video_codec: Some(crate::VideoCodec::H264),
        ..Default::default()
    };
    let definitions: HashMap<_, _> = [(
        "TAG".to_owned(),
        FileTagDefinition {
            id: "tag".into(),
            code: "TAG".into(),
            name: None,
            color: String::new(),
            symbol: String::new(),
            created_by: None,
        },
    )]
    .into();
    let checks = [
        LibraryRuleList::Containers,
        LibraryRuleList::VideoCodecs,
        LibraryRuleList::AudioCodecs,
    ]
    .map(|list| LifecycleFileTagCheck {
        file_id: "file".into(),
        tag_code: "TAG".into(),
        threshold: FileTagThreshold::LibraryRules(list),
    });
    let evaluate = |lists: Option<&LibraryThresholds>| {
        preview_checks(
            &checks,
            std::slice::from_ref(&file),
            "title",
            &definitions,
            lists,
        )
        .map(|checks| {
            checks
                .into_iter()
                .map(|check| {
                    (
                        check.evidence.measure,
                        check.evidence.threshold,
                        check.status,
                    )
                })
                .collect::<Vec<_>>()
        })
    };

    let lists = accepted(&built_in, &narrowed);
    let default_audio = format!("PRIMARY:{DEFAULT_AUDIO_CODEC_ALLOWLIST}");
    assert_eq!(
        evaluate(lists.of("films")).unwrap(),
        [
            (
                "container_allowlist",
                DEFAULT_CONTAINER_ALLOWLIST.to_owned(),
                Clear
            ),
            (
                "video_codec_allowlist",
                DEFAULT_VIDEO_CODEC_ALLOWLIST.to_owned(),
                Clear
            ),
            ("audio_codec_allowlist", default_audio, Clear),
        ]
    );
    let shows = evaluate(lists.of("shows")).unwrap();
    assert_eq!(shows[0], ("container_allowlist", "MKV".to_owned(), Marked));
    assert_eq!(shows[2].1, format!("ANY:{DEFAULT_AUDIO_CODEC_ALLOWLIST}"));
    let refused = evaluate(lists.of("gone")).unwrap_err();
    assert_eq!(
        refused.validation_reason(),
        Some(crate::library_rules::refusal::SCOPE_NOT_FOUND)
    );

    // A rule scoped to one library is not sent back to its first page by
    // another library's change.
    let same = accepted(&built_in, &built_in);
    let films = ["films".to_owned()];
    assert_eq!(lists.digest(&films).unwrap(), same.digest(&films).unwrap());
    assert_ne!(lists.digest(&[]).unwrap(), same.digest(&[]).unwrap());
}

#[cfg(test)]
#[test]
fn a_positive_check_takes_precedence_over_indeterminate_evidence() {
    let mark = FileTagPreviewEvidence {
        measure: "video_height",
        measured_value: Some("719".into()),
        threshold: "720".into(),
    };
    for mark_first in [true, false] {
        let mut verdict = RuleFileTagVerdict::default();
        let checks = if mark_first {
            [Some(mark.clone()), None]
        } else {
            [None, Some(mark.clone())]
        };
        for check in checks {
            verdict.record("tag", check);
        }
        assert_eq!(verdict.tags["tag"], Some(mark.clone()));
    }
}
