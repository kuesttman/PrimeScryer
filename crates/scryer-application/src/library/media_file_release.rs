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

/// How long the backfill leaves the files another write held before it looks
/// for them again.
const BACKFILL_RETRY: std::time::Duration = std::time::Duration::from_secs(60);

/// Where one batch of the backfill left off.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReleaseBackfill {
    /// The next batch starts after this file.
    Next(String),
    /// The pass ended with files still without a row, held by other writes.
    Waiting,
    /// Every file has its row.
    Done,
}

/// Keeps release data for the files cataloged before it was kept, batch by
/// batch, then ends. A file another write holds is taken in a later pass. A
/// restart reads only what still has none. New files get theirs as they are
/// cataloged.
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
            Ok(ReleaseBackfill::Next(last)) => {
                batches += 1;
                after = Some(last);
                tokio::task::yield_now().await;
            }
            Ok(ReleaseBackfill::Waiting) => {
                after = None;
                tokio::select! {
                    () = shutdown.cancelled() => {}
                    () = tokio::time::sleep(BACKFILL_RETRY) => {}
                }
            }
            Ok(ReleaseBackfill::Done) => {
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
    /// The name the file was downloaded under.
    Download,
    /// A name taken from a history of the file's names.
    History,
    /// The name the file had when its data was first read; an earlier name
    /// may be lost.
    Current,
}

impl ReleaseNameSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Download => "download",
            Self::History => "history",
            Self::Current => "current",
        }
    }

    pub fn parse(value: &str) -> Self {
        match value {
            "download" => Self::Download,
            "history" => Self::History,
            _ => Self::Current,
        }
    }
}

impl ReleaseNameSource {
    /// A name is replaced only by one of a stronger source.
    fn strength(self) -> u8 {
        match self {
            Self::Download => 2,
            Self::History => 1,
            Self::Current => 0,
        }
    }
}

/// What an import says about the file it leaves at a path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReleaseContent {
    /// The file the catalog already describes, or one that adds to what is
    /// known of it.
    Keep,
    /// Other content took its place: the kept data is read anew.
    Replace,
    /// The path is a link to the file of `source_file_id`: it takes that
    /// file's kept data, whatever its own name says.
    Linked { source_file_id: String },
}

/// A kept row, with the size and signature of the file it was read for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MediaFileReleaseRow {
    pub release: MediaFileRelease,
    pub size_bytes: i64,
    pub signature_scheme: Option<String>,
    pub signature_value: Option<String>,
}

/// The one rule for what a file's row becomes when `incoming` is read for it.
/// Returns the row to write, or `None` when the kept one already says it.
///
/// A name is replaced only by one of a stronger source, except when the
/// importer says other content took the file's place. A name that was only
/// ever the one at the path is read again when a rescan finds the file
/// changed.
pub fn decide_media_file_release(
    kept: Option<&MediaFileReleaseRow>,
    incoming: MediaFileReleaseRow,
    content: ReleaseContent,
) -> Option<MediaFileReleaseRow> {
    let Some(kept) = kept else {
        return Some(incoming);
    };
    let changed = kept.size_bytes != incoming.size_bytes
        || (kept.signature_value.is_some()
            && incoming.signature_value.is_some()
            && (kept.signature_value != incoming.signature_value
                || kept.signature_scheme != incoming.signature_scheme));
    let read_anew = changed
        && kept.release.name_source == ReleaseNameSource::Current
        && incoming.release.name_source == ReleaseNameSource::Current;
    let next = if content == ReleaseContent::Replace {
        // Nothing of the replaced content, its signature included.
        incoming
    } else if read_anew {
        MediaFileReleaseRow {
            signature_scheme: incoming
                .signature_scheme
                .or_else(|| kept.signature_scheme.clone()),
            signature_value: incoming
                .signature_value
                .or_else(|| kept.signature_value.clone()),
            ..incoming
        }
    } else {
        let promotes =
            incoming.release.name_source.strength() > kept.release.name_source.strength();
        let (first, other) = if promotes {
            (incoming.release.clone(), kept.release.clone())
        } else {
            (kept.release.clone(), incoming.release.clone())
        };
        MediaFileReleaseRow {
            release: filled(first, other),
            size_bytes: incoming.size_bytes,
            signature_scheme: incoming
                .signature_scheme
                .or_else(|| kept.signature_scheme.clone()),
            signature_value: incoming
                .signature_value
                .or_else(|| kept.signature_value.clone()),
        }
    };
    (next != *kept).then_some(next)
}

/// `first` with what it lacks taken from `other`. A current name may carry
/// measured audio and resolution that a rename wrote, so a kept row never
/// takes those from one. A remux is a statement about the source, so it comes
/// from `other` only when `first` does not know its source.
fn filled(first: MediaFileRelease, other: MediaFileRelease) -> MediaFileRelease {
    let declares = other.name_source != ReleaseNameSource::Current;
    let declared = |value: Option<String>| value.filter(|_| declares);
    let is_remux = first.is_remux || (first.source.is_none() && other.is_remux);
    MediaFileRelease {
        release_group: first.release_group.or(other.release_group),
        streaming_service: first.streaming_service.or(other.streaming_service),
        source: first.source.or(other.source),
        edition: first.edition.or(other.edition),
        resolution: first.resolution.or(declared(other.resolution)),
        declared_audio: first.declared_audio.or(declared(other.declared_audio)),
        declared_audio_channels: first
            .declared_audio_channels
            .or(declared(other.declared_audio_channels)),
        is_remux,
        ..first
    }
}

/// What the catalog, or an import, says about a file.
#[derive(Clone, Copy, Debug, Default)]
pub struct ReleaseFileFacts<'a> {
    pub file_path: &'a str,
    pub original_file_path: Option<&'a str>,
    pub release_group: Option<&'a str>,
    pub source_type: Option<&'a str>,
    pub edition: Option<&'a str>,
    pub grabbed_release_title: Option<&'a str>,
    pub scene_name: Option<&'a str>,
}

/// The release data of a file from what is recorded about it.
pub fn release_of_file(facts: ReleaseFileFacts<'_>, origin: ReleaseDataOrigin) -> MediaFileRelease {
    let (name, name_source) = release_original_name(facts.file_path, facts.original_file_path);
    derive_media_file_release(
        name,
        name_source,
        origin,
        ReleaseNameHints {
            release_group: facts.release_group,
            source: facts.source_type,
            edition: facts.edition,
            other_names: [facts.grabbed_release_title, facts.scene_name],
            current_name: Some(release_file_name(facts.file_path)),
        },
    )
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
        // The current name speaks of a remux only for a source not yet known.
        release.is_remux |= parsed.is_remux && (downloaded || release.source.is_none());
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
        release_of_file(
            ReleaseFileFacts {
                file_path: &self.file_path,
                original_file_path: self.original_file_path.as_deref(),
                release_group: self.release_group.as_deref(),
                source_type: self.source_type.as_deref(),
                edition: self.edition.as_deref(),
                grabbed_release_title: self.grabbed_release_title.as_deref(),
                scene_name: self.scene_name.as_deref(),
            },
            origin,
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
