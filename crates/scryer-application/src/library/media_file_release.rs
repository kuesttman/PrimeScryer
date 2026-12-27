//! PrimeScryer: what a media file's release name said, kept apart from the
//! file's current name so that a rename never loses it.

use std::collections::HashMap;

use scryer_domain::User;

use crate::quality::release_parser::parsed_release_source_type;
use crate::{
    AppResult, AppUseCase, InsertMediaFileInput, ParsedReleaseMetadata, parse_release_metadata,
};

/// Files read, parsed and written in one batch of the backfill.
const BACKFILL_BATCH: u32 = 200;

/// Keeps release data for the files cataloged before it was kept, batch by
/// batch, then ends. A restart reads only what still has none. New files get
/// theirs as they are cataloged.
pub async fn start_media_file_release_backfill_worker(
    app: AppUseCase,
    shutdown: tokio_util::sync::CancellationToken,
) {
    let media_files = &app.services.library.media_files;
    let mut after: Option<String> = None;
    let mut batches = 0u64;
    while !shutdown.is_cancelled() {
        match media_files
            .backfill_media_file_releases(after.as_deref(), BACKFILL_BATCH)
            .await
        {
            Ok(Some(last)) => {
                batches += 1;
                after = Some(last);
                tokio::task::yield_now().await;
            }
            Ok(None) => {
                if batches > 0 {
                    tracing::info!(batches, "media file release data backfill finished");
                }
                return;
            }
            Err(error) => {
                tracing::warn!(
                    error = %error,
                    "media file release data backfill stopped; the next start resumes it"
                );
                return;
            }
        }
    }
}

/// Where the kept name came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReleaseNameSource {
    /// The name the file was downloaded under, or one taken from a history
    /// of it.
    Download,
    /// The name the file had when its data was first read; an earlier name
    /// may be lost.
    Current,
}

impl ReleaseNameSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Download => "download",
            Self::Current => "current",
        }
    }

    pub fn parse(value: &str) -> Self {
        match value {
            "download" => Self::Download,
            _ => Self::Current,
        }
    }
}

/// What wrote the kept data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReleaseDataOrigin {
    Scan,
    Import,
    History,
    Backfill,
}

impl ReleaseDataOrigin {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Scan => "scan",
            Self::Import => "import",
            Self::History => "history",
            Self::Backfill => "backfill",
        }
    }

    pub fn parse(value: &str) -> Self {
        match value {
            "import" => Self::Import,
            "history" => Self::History,
            "backfill" => Self::Backfill,
            _ => Self::Scan,
        }
    }
}

/// The release data kept for one media file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MediaFileRelease {
    /// A file name without its directory.
    pub original_name: String,
    pub name_source: ReleaseNameSource,
    pub release_group: Option<String>,
    /// The service's short name, such as `AMZN`.
    pub streaming_service: Option<String>,
    /// As `media_files.source_type` spells it, `Remux` included.
    pub source: Option<String>,
    pub edition: Option<String>,
    /// The resolution a name spells, never one measured from the file.
    pub resolution: Option<String>,
    /// The audio a downloaded name declares, never the measured one.
    pub declared_audio: Option<String>,
    pub declared_audio_channels: Option<String>,
    /// Whether a name says the file is a remux.
    pub is_remux: bool,
    pub origin: ReleaseDataOrigin,
}

/// What is already known about a file, beside its original name.
#[derive(Clone, Copy, Debug, Default)]
pub struct ReleaseNameHints<'a> {
    pub release_group: Option<&'a str>,
    pub source: Option<&'a str>,
    pub edition: Option<&'a str>,
    /// Other names recorded for the file, read for what the original name
    /// does not say, in this order.
    pub other_names: [Option<&'a str>; 2],
    /// The name the file has now. A rename writes measured audio and
    /// resolution into names, so those are not read from it.
    pub current_name: Option<&'a str>,
}

fn known(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

/// The last component of a stored path, whichever separator it uses.
pub fn release_file_name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

/// The name kept for a file and where it came from: the path it was
/// downloaded to when the catalog has it, otherwise the path it has now.
pub fn release_original_name<'a>(
    file_path: &'a str,
    original_file_path: Option<&'a str>,
) -> (&'a str, ReleaseNameSource) {
    match original_file_path
        .map(release_file_name)
        .filter(|name| !name.is_empty())
    {
        Some(name) => (name, ReleaseNameSource::Download),
        None => (release_file_name(file_path), ReleaseNameSource::Current),
    }
}

/// Reads the release data of a file from its names. Recorded values in
/// `hints` come before what the names say.
pub fn derive_media_file_release(
    original_name: &str,
    name_source: ReleaseNameSource,
    origin: ReleaseDataOrigin,
    hints: ReleaseNameHints<'_>,
) -> MediaFileRelease {
    let mut release = MediaFileRelease {
        original_name: original_name.to_string(),
        name_source,
        release_group: known(hints.release_group),
        streaming_service: None,
        source: known(hints.source),
        edition: known(hints.edition),
        resolution: None,
        declared_audio: None,
        declared_audio_channels: None,
        is_remux: false,
        origin,
    };
    let names = std::iter::once(Some(original_name))
        .chain(hints.other_names)
        .flatten()
        .map(|name| (name, true));
    for (name, downloaded) in names.chain(hints.current_name.map(|name| (name, false))) {
        let parsed = parse_release_metadata(name);
        let source = parsed_release_source_type(&parsed);
        release.is_remux |= parsed.is_remux;
        if downloaded {
            release.resolution = release.resolution.or_else(|| parsed.quality.clone());
            release.declared_audio = release.declared_audio.or_else(|| declared_audio(&parsed));
            release.declared_audio_channels = release
                .declared_audio_channels
                .or_else(|| parsed.audio_channels.clone());
        }
        release.release_group = release.release_group.or(parsed.release_group);
        release.source = release.source.or(source);
        release.edition = release.edition.or(known(parsed.edition.as_deref()));
        release.streaming_service = release.streaming_service.or_else(|| {
            parsed.streaming_service.map(|service| {
                crate::library::rename::rename_labels::streaming_service_label(service).to_string()
            })
        });
    }
    release
}

/// The audio formats a name spells, `Atmos` included.
fn declared_audio(parsed: &ParsedReleaseMetadata) -> Option<String> {
    let mut codecs = parsed
        .audio_codecs
        .iter()
        .map(|codec| codec.as_str())
        .collect::<Vec<_>>();
    if codecs.is_empty() {
        codecs.extend(parsed.audio.as_ref().map(|codec| codec.as_str()));
    }
    if parsed.is_atmos {
        codecs.push("Atmos");
    }
    (!codecs.is_empty()).then(|| codecs.join(" "))
}

impl InsertMediaFileInput {
    /// The release data of the file this input describes. An input with the
    /// path the file was downloaded to names it; any other has only the name
    /// the file has now.
    pub fn media_file_release(&self, origin: ReleaseDataOrigin) -> MediaFileRelease {
        let (name, name_source) =
            release_original_name(&self.file_path, self.original_file_path.as_deref());
        derive_media_file_release(
            name,
            name_source,
            origin,
            ReleaseNameHints {
                release_group: self.release_group.as_deref(),
                source: self.source_type.as_deref(),
                edition: self.edition.as_deref(),
                other_names: [
                    self.grabbed_release_title.as_deref(),
                    self.scene_name.as_deref(),
                ],
                current_name: Some(release_file_name(&self.file_path)),
            },
        )
    }
}

impl AppUseCase {
    /// The kept release data of `file_ids` the actor may see: like the other
    /// release names of a file, only with privileged access to its library.
    /// The read itself filters by library, so a file moved to another title
    /// meanwhile is judged by where it is when its data is read.
    pub async fn list_media_file_releases_for_actor(
        &self,
        actor: &User,
        file_ids: &[String],
    ) -> AppResult<HashMap<String, MediaFileRelease>> {
        let libraries = self.privileged_library_ids(actor, None).await?;
        self.services
            .library
            .media_files
            .list_media_file_releases_in_libraries(
                file_ids,
                &libraries.into_iter().collect::<Vec<_>>(),
            )
            .await
    }
}

#[cfg(test)]
#[path = "media_file_release_tests.rs"]
mod tests;
