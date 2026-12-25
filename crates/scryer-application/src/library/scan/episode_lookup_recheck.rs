//! Files parked as [`LIBRARY_SCAN_EPISODE_LOOKUP_FAILED`], judged again when
//! their title's episodes changed.
//!
//! The background refresh leaves a title folder alone while its listing is
//! unchanged, so a file whose episode reached the catalog after the scan would
//! stay parked until someone touched the folder. The names are already in the
//! pending rows and the rest is in the catalog, so the question is asked in
//! memory: only a file that now has an episode goes to the title walk, and no
//! folder is listed.
//!
//! What each file was judged against is kept in memory for the life of the
//! process. A title hydrated since is read again, and its files are judged
//! again only when the hydration changed its numbering. A file seen for the
//! first time is judged once, so a restart asks about every parked file one
//! time. A file whose walk failed keeps no judgement and is asked about again
//! by the next refresh. No pending row is written here: the walk removes the
//! rows of the files it placed.

use std::hash::{DefaultHasher, Hash, Hasher};

use super::scan_candidates::episodic_title_work;
use super::*;
use crate::library_filename_parser::{
    LibraryFilenameFallbackPolicy, LibraryFilenameParseInput, LibraryFilenameParseMode,
    LibraryFilenameTitleIndex, parse_library_filename_with_index,
};
use crate::library_scan_unmatched::LIBRARY_SCAN_EPISODE_LOOKUP_FAILED;
use crate::stored_paths::stored_path_to_path_buf;

const PENDING_PAGE_ROWS: i64 = 1_000;

/// Titles whose catalog is held in memory at once.
const TITLES_PER_READ: usize = 50;

/// The catalog a parked file was judged against.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Judgement {
    hydrated_at: chrono::DateTime<Utc>,
    numbering: u64,
}

/// Judgements by pending row id. Each refresh of a library root replaces its
/// entry with the rows it found, so a row that is gone leaves no trace.
type RootJudgements = HashMap<String, Judgement>;

/// The judgements of this process, by library id and root path.
#[derive(Clone, Default)]
pub(crate) struct JudgedEpisodeLookups(
    Arc<std::sync::Mutex<HashMap<(String, String), RootJudgements>>>,
);

impl JudgedEpisodeLookups {
    fn for_root(&self, root: &(String, String)) -> RootJudgements {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(root)
            .cloned()
            .unwrap_or_default()
    }

    /// Keep the judgements of one refresh. Call it after the queued files were
    /// walked: a refresh that stops before that has to ask again. `walked`
    /// tells, by title and path, whether a queued file's walk succeeded.
    pub(super) fn keep(
        &self,
        mut refreshed: RefreshedEpisodeLookups,
        walked: impl Fn(&str, &str) -> bool,
    ) {
        for queued in &refreshed.queued {
            if !walked(&queued.title_id, &queued.item_path) && queued.id.is_empty() {
                refreshed.judgements.remove(&queued.id);
            }
        }
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(refreshed.root, refreshed.judgements);
    }
}

/// The judgements one refresh of a library root ends with.
pub(super) struct RefreshedEpisodeLookups {
    root: (String, String),
    judgements: RootJudgements,
    /// The rows whose files were handed to the title walk.
    queued: Vec<PendingEpisodeLookup>,
}

/// Queue the files under `library_path` that were parked without an episode
/// and have one in the catalog as it is now.
///
/// `titles` are the library's titles as this refresh loaded them, so one
/// hydrated later is judged by the next refresh.
pub(super) async fn queue_placeable_episode_lookups(
    app: &AppUseCase,
    facet: &MediaFacet,
    library_id: &str,
    library_path: &str,
    titles: &[Title],
    executor: &mut dyn LibraryScanTitleWorkQueue,
) -> AppResult<RefreshedEpisodeLookups> {
    let root = (library_id.to_string(), library_path.to_string());
    let judged = app.runtime.library.judged_episode_lookups.for_root(&root);
    let parked = parked_lookups(app, facet, library_id, library_path, titles).await?;

    let mut judgements = RootJudgements::new();
    let mut queued = Vec::new();
    let mut due = Vec::new();
    for title in parked {
        let known = title.lookups.iter().all(|lookup| {
            judged
                .get(&lookup.id)
                .is_some_and(|judgement| judgement.hydrated_at == title.hydrated_at)
        });
        if known {
            judgements.extend(
                title
                    .lookups
                    .iter()
                    .map(|lookup| (lookup.id.clone(), judged[&lookup.id])),
            );
        } else {
            due.push(title);
        }
    }

    for batch in due.chunks(TITLES_PER_READ) {
        let title_ids = batch
            .iter()
            .map(|parked| parked.title.id.clone())
            .collect::<Vec<_>>();
        let shows = &app.services.catalog.shows;
        let mut collections = shows.list_collections_for_titles(&title_ids).await?;
        let mut episodes = HashMap::<String, Vec<Episode>>::new();
        for episode in shows.list_episodes_for_titles(&title_ids).await? {
            episodes
                .entry(episode.title_id.clone())
                .or_default()
                .push(episode);
        }
        let mut links = HashMap::<String, Vec<scryer_domain::SeriesMovieLink>>::new();
        for link in shows.list_series_movie_links_for_titles(&title_ids).await? {
            links
                .entry(link.series_title_id.clone())
                .or_default()
                .push(link);
        }
        let mut bridges = shows.list_anime_numbering_bridges(&title_ids).await?;
        let mut languages = app
            .resolve_metadata_languages_for_titles(
                &batch
                    .iter()
                    .filter(|parked| {
                        parked
                            .title
                            .metadata_language
                            .as_deref()
                            .is_none_or(|language| language.trim().is_empty())
                    })
                    .map(|parked| parked.title.clone())
                    .collect::<Vec<_>>(),
            )
            .await;

        for ParkedTitle {
            title,
            hydrated_at,
            lookups,
        } in batch
        {
            // Without its bridge a title's files would land on other episodes.
            let Some(bridge) = bridges.remove(&title.id) else {
                continue;
            };
            let episodes = episodes.remove(&title.id).unwrap_or_default();
            let links = links.remove(&title.id).unwrap_or_default();
            let judgement = Judgement {
                hydrated_at: *hydrated_at,
                numbering: numbering_fingerprint(title, &episodes, &links, bridge.as_ref()),
            };
            let unjudged = lookups
                .iter()
                .filter(|lookup| {
                    judged
                        .get(&lookup.id)
                        .is_none_or(|earlier| earlier.numbering != judgement.numbering)
                })
                .collect::<Vec<_>>();
            judgements.extend(lookups.iter().map(|lookup| (lookup.id.clone(), judgement)));
            if unjudged.is_empty() {
                continue;
            }
            let mut naming_title = (*title).clone();
            if let Some(language) = languages.remove(&title.id) {
                naming_title.metadata_language = Some(language);
            }
            let placeable = placeable_lookups(
                &naming_title,
                &collections.remove(&title.id).unwrap_or_default(),
                &links,
                &episodes,
                bridge.as_ref(),
                &unjudged,
            );
            if !placeable.is_empty() {
                debug!(
                    title_id = %title.id,
                    parked = unjudged.len(),
                    placeable = placeable.len(),
                    "background refresh: parked files have an episode now"
                );
                executor.enqueue(episodic_title_work(
                    (*title).clone(),
                    placeable.iter().map(library_file).collect(),
                    LibraryScanTitleWalkMode::Additive,
                    false,
                ));
                queued.extend(placeable);
            }
        }
    }
    Ok(RefreshedEpisodeLookups {
        root,
        judgements,
        queued,
    })
}

/// A hydrated title with its parked files.
struct ParkedTitle<'a> {
    title: &'a Title,
    hydrated_at: chrono::DateTime<Utc>,
    lookups: Vec<PendingEpisodeLookup>,
}

async fn parked_lookups<'a>(
    app: &AppUseCase,
    facet: &MediaFacet,
    library_id: &str,
    library_path: &str,
    titles: &'a [Title],
) -> AppResult<Vec<ParkedTitle<'a>>> {
    let hydrated = titles
        .iter()
        .filter_map(|title| Some((title.id.as_str(), (title, title.metadata_fetched_at?))))
        .collect::<HashMap<_, _>>();
    let mut parked = Vec::<ParkedTitle<'a>>::new();
    let mut parked_index = HashMap::<&str, usize>::new();
    let mut after = None::<String>;
    loop {
        let page = app
            .services
            .library
            .library_scan_unmatched_items
            .list_pending_episode_lookups(
                library_id,
                facet.clone(),
                LIBRARY_SCAN_EPISODE_LOOKUP_FAILED,
                after.as_deref(),
                PENDING_PAGE_ROWS,
            )
            .await?;
        let complete = (page.len() as i64) < PENDING_PAGE_ROWS;
        after = page.last().map(|lookup| lookup.item_path.clone());
        for lookup in page {
            let Some((title, hydrated_at)) = hydrated.get(lookup.title_id.as_str()).copied() else {
                continue;
            };
            if !crate::catalog_workflow::library_path_is_under_root(&lookup.item_path, library_path)
            {
                continue;
            }
            let index = *parked_index.entry(title.id.as_str()).or_insert_with(|| {
                parked.push(ParkedTitle {
                    title,
                    hydrated_at,
                    lookups: Vec::new(),
                });
                parked.len() - 1
            });
            parked[index].lookups.push(lookup);
        }
        if complete {
            return Ok(parked);
        }
    }
}

/// A digest of what decides which episode a file name finds: the episodes'
/// identity and numbering, the linked movies, the numbering bridge and whether
/// the title ended, which closes its newest season. It leaves out what a
/// hydration refreshes without moving a file, such as an overview, an image or
/// the monitored flag.
fn numbering_fingerprint(
    title: &Title,
    episodes: &[Episode],
    links: &[scryer_domain::SeriesMovieLink],
    bridge: Option<&scryer_domain::AnimeNumberingBridge>,
) -> u64 {
    let mut hasher = DefaultHasher::new();
    crate::ports::title_has_ended(title).hash(&mut hasher);
    let mut episodes = episodes.iter().collect::<Vec<_>>();
    episodes.sort_unstable_by(|left, right| left.id.cmp(&right.id));
    for episode in episodes {
        (
            &episode.id,
            &episode.collection_id,
            episode.episode_type.as_str(),
            &episode.season_number,
            &episode.episode_number,
            &episode.absolute_number,
            episode.contiguous_absolute_number,
            &episode.air_date,
            &episode.title,
        )
            .hash(&mut hasher);
        episode
            .layout
            .as_ref()
            .map(|layout| (layout.season_number, layout.episode_number))
            .hash(&mut hasher);
    }
    let mut links = links
        .iter()
        .map(|link| (&link.id, &link.linked_episode_id, &link.movie.id))
        .collect::<Vec<_>>();
    links.sort_unstable();
    links.hash(&mut hasher);
    bridge
        .map(|bridge| {
            format!(
                "{:?} {:?} {:?}",
                bridge.source, bridge.corroborating_order, bridge.seasons
            )
        })
        .hash(&mut hasher);
    hasher.finish()
}

fn library_file(lookup: &PendingEpisodeLookup) -> LibraryFile {
    LibraryFile {
        path: lookup.item_path.clone(),
        display_name: lookup.display_name.clone(),
        nfo_path: None,
        size_bytes: None,
        source_signature_scheme: None,
        source_signature_value: None,
    }
}

/// The parked files whose name finds an episode or a series movie in the
/// catalog as it is now, read exactly as the title walk reads them.
fn placeable_lookups(
    title: &Title,
    collections: &[Collection],
    series_movie_links: &[scryer_domain::SeriesMovieLink],
    episodes: &[Episode],
    bridge: Option<&scryer_domain::AnimeNumberingBridge>,
    lookups: &[&PendingEpisodeLookup],
) -> Vec<PendingEpisodeLookup> {
    let index = LibraryFilenameTitleIndex::default();
    lookups
        .iter()
        .filter(|lookup| {
            let path = stored_path_to_path_buf(&lookup.item_path);
            // The walk never places a disc image by its name.
            if scryer_domain::is_disc_image(&path) {
                return false;
            }
            let parse = parse_library_filename_with_index(
                &LibraryFilenameParseInput {
                    path: &path,
                    display_name: Some(lookup.display_name.as_str()),
                    library_root: None,
                    title: Some(title),
                    facet: Some(&title.facet),
                    collections,
                    series_movie_links,
                    episodes,
                    existing_record: None,
                    mode: LibraryFilenameParseMode::TitleScan,
                    fallback_policy: LibraryFilenameFallbackPolicy::NeedReleaseMetadata,
                    anime_numbering_bridge: bridge,
                },
                Some(&index),
            );
            !parse.target_episodes().is_empty() || parse.target_series_movie_link_id().is_some()
        })
        .map(|lookup| (*lookup).clone())
        .collect()
}
