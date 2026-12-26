//! PrimeScryer: what a media file's release name said, kept apart from the
//! file's current name so that a rename never loses it.

use std::collections::{HashMap, HashSet};

use scryer_domain::User;

use crate::quality::release_parser::parsed_release_source_type;
use crate::{AppResult, AppUseCase, InsertMediaFileInput, parse_release_metadata};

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
    pub other_names: [Option<&'a str>; 3],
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
        origin,
    };
    for name in std::iter::once(Some(original_name))
        .chain(hints.other_names)
        .flatten()
    {
        let parsed = parse_release_metadata(name);
        let source = parsed_release_source_type(&parsed);
        release.release_group = release.release_group.or(parsed.release_group);
        release.source = release.source.or(source);
        release.edition = release.edition.or(known(parsed.edition.as_deref()));
        release.resolution = release.resolution.or(parsed.quality);
        release.streaming_service = release.streaming_service.or_else(|| {
            parsed.streaming_service.map(|service| {
                crate::library::rename::rename_labels::streaming_service_label(service).to_string()
            })
        });
    }
    release
}

impl InsertMediaFileInput {
    /// The release data of the file this input describes. An input with the
    /// path the file was downloaded to names it; any other has only the name
    /// the file has now.
    pub fn media_file_release(&self, origin: ReleaseDataOrigin) -> MediaFileRelease {
        let downloaded = self
            .original_file_path
            .as_deref()
            .map(release_file_name)
            .filter(|name| !name.is_empty());
        let (name, name_source) = match downloaded {
            Some(name) => (name, ReleaseNameSource::Download),
            None => (
                release_file_name(&self.file_path),
                ReleaseNameSource::Current,
            ),
        };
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
                    None,
                ],
            },
        )
    }
}

impl AppUseCase {
    /// The kept release data of `file_ids` the actor may see: like the other
    /// release names of a file, only with privileged access to its library.
    /// Three reads for any number of files.
    pub async fn list_media_file_releases_for_actor(
        &self,
        actor: &User,
        file_ids: &[String],
    ) -> AppResult<HashMap<String, MediaFileRelease>> {
        let owners = self
            .services
            .library
            .media_files
            .list_media_file_title_ids(file_ids)
            .await?;
        let title_ids = owners
            .iter()
            .map(|(_, title_id)| title_id.clone())
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        let libraries = self
            .services
            .catalog
            .titles
            .list_library_ids_for_titles(&title_ids)
            .await?
            .into_iter()
            .collect::<HashMap<_, _>>();
        let privileged = self
            .privileged_library_ids(actor, None)
            .await?
            .into_iter()
            .collect::<HashSet<_>>();
        let visible = owners
            .into_iter()
            .filter(|(_, title_id)| {
                libraries
                    .get(title_id)
                    .is_some_and(|library| privileged.contains(library))
            })
            .map(|(file_id, _)| file_id)
            .collect::<Vec<_>>();
        self.services
            .library
            .media_files
            .list_media_file_releases(&visible)
            .await
    }
}

#[cfg(test)]
#[path = "media_file_release_tests.rs"]
mod tests;
