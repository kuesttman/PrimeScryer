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
use super::evidence::{FileFacts, file_evidence_from_parse, file_title};
use super::names::{
    FolderChains, FolderHints, KnownTitleNames, NameReading, read_folder, title_key,
};
use crate::anime_numbering::{
    FolderNumberingIndex, NumberingInput, NumberingResolution, resolve_numbering,
    title_admits_bridge,
};
use crate::library::workflow::scan_title_files::recognize_season_folder_name;
use crate::library_discovery::is_ignored_media_subdir_name;

#[cfg(test)]
thread_local! {
    // Parser builds and rows; bridge builds and rows; parsed files; parsed
    // folder names.
    pub(super) static FOLDER_INDEX_WORK: std::cell::Cell<[usize; 6]> = const {
        std::cell::Cell::new([0; 6])
    };
}

#[cfg(test)]
fn record_folder_work(counter: usize, count: usize) {
    let mut work = FOLDER_INDEX_WORK.get();
    work[counter] += count;
    FOLDER_INDEX_WORK.set(work);
}

/// One file of the folder, as a scan or an import already holds it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FolderFile<'a> {
    /// The file's path below the folder being mapped. Its last component is
    /// the name that gets parsed; every folder before it is read for the
    /// season it names and for what it says the files below it are.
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
    // A bridge the operator's numbering choice turned down says nothing here,
    // the names of its cours included.
    let bridge = bridge.filter(|bridge| title_admits_bridge(title, bridge));
    // Names the operator added count as much as the catalog's own.
    let named = title.with_custom_search_aliases();
    let known_names = KnownTitleNames::new(
        &named.name,
        named
            .aliases
            .iter()
            .map(String::as_str)
            .chain(named.tagged_aliases.iter().map(|alias| alias.name.as_str())),
        bridge.iter().flat_map(|bridge| {
            bridge
                .seasons
                .iter()
                .flat_map(|season| season.titles.iter().map(String::as_str))
        }),
    );
    // One parse context for the folder; every file name is parsed against it.
    let parse_context = crate::build_release_parse_context_for_title(title, episodes, None);
    #[cfg(test)]
    {
        record_folder_work(0, 1);
        record_folder_work(1, parse_context.episodes.len());
    }
    let context = scryer_release_parser::PreparedReleaseTarget::new(&parse_context);
    let bridge = bridge.map(|bridge| {
        #[cfg(test)]
        {
            record_folder_work(2, 1);
            record_folder_work(3, bridge.seasons.len());
        }
        (bridge, FolderNumberingIndex::new(title, episodes, bridge))
    });
    let forced_alternate_numbering = scryer_domain::ReleaseNumbering::from_title_tags(&title.tags)
        .forced_season_type()
        .is_some();

    let mut chains = FolderChains::default();
    let files = files
        .iter()
        .map(|file| {
            let (parents, name) = split_last_component(file.relative_path);
            let parents = without_own_folder(parents, name);
            let folders = chains.facts(parents, |folder| {
                #[cfg(test)]
                record_folder_work(5, 1);
                folder_reading(folder, &known_names, title.year)
            });
            #[cfg(test)]
            record_folder_work(4, 1);
            let text = parsed_text(name);
            let parsed = crate::release_parser::project_analysis(text, &context.analyze(text));
            let own_title = file_title(&parsed, &known_names);
            let bridge_reading = if let (Some((bridge, index)), Some(episode)) =
                (&bridge, &parsed.episode)
            {
                let variants = if parsed.normalized_title_variants.is_empty() {
                    std::slice::from_ref(&parsed.normalized_title)
                } else {
                    &parsed.normalized_title_variants
                };
                if parsed
                    .parse_hints
                    .iter()
                    .any(|hint| hint == "identity:unresolved_pack_scope")
                {
                    BridgeReading::Unplaceable
                } else {
                    let resolution = resolve_numbering(&NumberingInput {
                        bridge,
                        title,
                        episodes,
                        folder_index: Some(index),
                        catalog_map: None,
                        parsed: episode,
                        release_text: Some(&parsed.raw_title),
                        parsed_title_variants: variants,
                        reference_date: file.released_on,
                        forced_alternate_numbering,
                    });
                    match resolution {
                        _ if index.take_invalid_target() => BridgeReading::Unplaceable,
                        NumberingResolution::Resolved(candidate) => {
                            BridgeReading::Resolved(candidate.episode_ids)
                        }
                        NumberingResolution::Ambiguous(_) | NumberingResolution::UnresolvedPack => {
                            BridgeReading::Unplaceable
                        }
                        // The season stands apart from the number, in a
                        // folder or in the title, so the translator did
                        // not see it; the bridge still counts it elsewhere.
                        NumberingResolution::Unchanged
                            if episode.season.is_none()
                                && own_title.season.or(folders.season).is_some_and(|season| {
                                    index.moves(season, &episode.absolute_episode_numbers)
                                }) =>
                        {
                            BridgeReading::Unplaceable
                        }
                        NumberingResolution::Unchanged => BridgeReading::Silent,
                    }
                }
            } else {
                BridgeReading::Silent
            };
            file_evidence_from_parse(
                file.relative_path,
                &parsed,
                &known_names,
                &own_title,
                folders,
                FileFacts {
                    duration_seconds: file.duration_seconds,
                    dated: file.released_on.map(day_number),
                    bridge: bridge_reading,
                },
                title.year,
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

/// One folder's name, with what the scan and the parser already read in it.
/// The parser is given no title: one in mind would swallow the words that
/// follow it.
fn folder_reading(
    folder: &str,
    known_names: &KnownTitleNames,
    title_year: Option<i32>,
) -> NameReading {
    let parsed = crate::parse_release_metadata(folder);
    read_folder(
        folder,
        &FolderHints {
            title: &parsed.normalized_title,
            release_group: parsed.release_group.as_deref(),
            year: parsed.year,
            season: recognize_season_folder_name(folder),
            skipped_as_extra: is_ignored_media_subdir_name(folder),
        },
        known_names,
        title_year,
    )
}

/// The folders a file sits in, outermost first, and the file's own name.
fn split_last_component(relative_path: &str) -> (&str, &str) {
    let path = relative_path.trim_end_matches(['/', '\\']);
    path.rfind(['/', '\\'])
        .map_or(("", path), |cut| (&path[..cut], &path[cut + 1..]))
}

/// The folders that say more than the file: a release unpacked into a folder
/// of its own name repeats itself.
fn without_own_folder<'a>(parents: &'a str, name: &str) -> &'a str {
    let (outer, folder) = split_last_component(parents);
    let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
    if !folder.is_empty() && title_key(folder) == title_key(stem) {
        outer
    } else {
        parents
    }
}

/// The text the parser reads. A file named by its number alone (`05.mkv`)
/// would have its extension read as a title.
fn parsed_text(name: &str) -> &str {
    name.rsplit_once('.')
        .map(|(stem, _)| stem)
        .filter(|stem| !stem.is_empty() && stem.bytes().all(|byte| byte.is_ascii_digit()))
        .unwrap_or(name)
}
