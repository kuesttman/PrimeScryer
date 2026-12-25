//! Building the engine's input, in one pass, from what a scan already holds.
//!
//! A title scan has the title, its catalog episodes, its stored numbering
//! bridge and the folder's file list in memory before it looks at any single
//! file. This layer turns exactly that into evidence: it reads no disk, issues
//! no query, and parses each file name once. A fact the scan does not already
//! hold (a release date, a duration nobody analysed) is simply absent, and the
//! engine decides less.

use chrono::{Datelike, NaiveDate};
use scryer_domain::{AbsoluteScale, AnimeNumberingBridge, Episode, Title};

use super::engine::{
    BridgeReading, CatalogEpisodeEntry, FolderEpisodeMap, FolderEpisodeMapInput,
    propose_folder_episode_map,
};
use super::evidence::{FileFacts, KnownTitleNames, file_evidence_from_parse};
use crate::anime_numbering::{NumberingResolution, translate_release_numbering};
use crate::library::workflow::scan_title_files::recognize_season_folder_name;

/// One file of the folder, as a scan or an import already holds it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FolderFile<'a> {
    /// The file's path below the folder being mapped. Its last component is
    /// the name that gets parsed; the one before it may name a season.
    pub relative_path: &'a str,
    /// The duration a stored analysis found, when the file has one.
    pub duration_seconds: Option<u32>,
    /// The day the release appeared, for a caller that knows it (an import).
    /// A scan passes `None` rather than probe the file for a date.
    pub released_on: Option<NaiveDate>,
}

/// Propose the whole file-to-episode map of one of a title's folders.
///
/// Pure: the same title, catalog, bridge, files and day always give the same
/// proposal, and nothing is linked, moved or renamed. `today` comes from the
/// caller so the engine never reads a clock.
pub fn propose_title_folder_episode_map(
    title: &Title,
    episodes: &[Episode],
    bridge: Option<&AnimeNumberingBridge>,
    files: &[FolderFile<'_>],
    today: NaiveDate,
) -> FolderEpisodeMap {
    let catalog = catalog_entries(episodes);
    // Names the operator added count as much as the catalog's own.
    let named = title.with_custom_search_aliases();
    let known_names = KnownTitleNames::new(
        &named.name,
        named
            .aliases
            .iter()
            .map(String::as_str)
            .chain(named.tagged_aliases.iter().map(|alias| alias.name.as_str()))
            .chain(bridge.iter().flat_map(|bridge| {
                bridge
                    .seasons
                    .iter()
                    .flat_map(|season| season.titles.iter().map(String::as_str))
            })),
    );
    // One parse context for the folder; every file name is parsed against it.
    let context = crate::build_release_parse_context_for_title(title, episodes, None);

    let files = files
        .iter()
        .map(|file| {
            let (folder, name) = split_last_component(file.relative_path);
            let parsed = crate::parse_release_metadata_for_target(name, &context);
            let bridge_reading = match bridge {
                Some(bridge) => {
                    // The translator rewrites the parse it is given; the
                    // engine reads the numbering as written, so it gets a copy.
                    let mut translated = parsed.clone();
                    match translate_release_numbering(
                        Some(bridge),
                        title,
                        episodes,
                        &mut translated,
                        file.released_on,
                    ) {
                        NumberingResolution::Resolved(candidate) => {
                            BridgeReading::Resolved(candidate.episode_ids)
                        }
                        NumberingResolution::Ambiguous(_) | NumberingResolution::UnresolvedPack => {
                            BridgeReading::Unplaceable
                        }
                        NumberingResolution::Unchanged => BridgeReading::Silent,
                    }
                }
                None => BridgeReading::Silent,
            };
            file_evidence_from_parse(
                file.relative_path,
                &parsed,
                &known_names,
                FileFacts {
                    folder_season: folder.and_then(recognize_season_folder_name),
                    duration_seconds: file.duration_seconds,
                    dated: file.released_on.map(day_number),
                    bridge: bridge_reading,
                },
            )
        })
        .collect();

    propose_folder_episode_map(&FolderEpisodeMapInput {
        files,
        catalog,
        today: Some(day_number(today)),
    })
}

/// The engine's day scale.
fn day_number(date: NaiveDate) -> i32 {
    date.num_days_from_ce()
}

/// The catalog as the engine reads it. Absolute numbers are taken on the one
/// scale the title is matched on; an episode with no season or number has no
/// coordinate a file could be written under and is left out.
fn catalog_entries(episodes: &[Episode]) -> Vec<CatalogEpisodeEntry> {
    let scale = AbsoluteScale::for_catalog(episodes);
    episodes
        .iter()
        .filter_map(|episode| {
            Some(CatalogEpisodeEntry {
                season: episode.season_number.as_deref()?.trim().parse().ok()?,
                episode: episode.episode_number.as_deref()?.trim().parse().ok()?,
                id: episode.id.clone(),
                absolute: scale.episode_absolute(episode),
                air_day: episode
                    .air_date
                    .as_deref()
                    .and_then(|date| date.get(..10))
                    .and_then(|date| NaiveDate::parse_from_str(date, "%Y-%m-%d").ok())
                    .map(day_number),
                duration_seconds: episode
                    .duration_seconds
                    .and_then(|seconds| u32::try_from(seconds).ok()),
            })
        })
        .collect()
}

/// The folder a file sits in, if the path names one, and the file's own name.
fn split_last_component(relative_path: &str) -> (Option<&str>, &str) {
    let mut components = relative_path
        .rsplit(['/', '\\'])
        .filter(|component| !component.is_empty());
    let name = components.next().unwrap_or(relative_path);
    (components.next(), name)
}
