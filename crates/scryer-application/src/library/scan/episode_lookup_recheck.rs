//! Files parked as [`LIBRARY_SCAN_EPISODE_LOOKUP_FAILED`], judged again once
//! their title was hydrated.
//!
//! The background refresh leaves a title folder alone while its listing is
//! unchanged, so a file whose episode reached the catalog after the scan would
//! stay parked until someone touched the folder. The names are already in the
//! pending rows and the rest is in the catalog, so the question is asked in
//! memory: only a file that now has an episode goes to the title walk, and no
//! folder is listed.
//!
//! The row's own `updated_at` says when it was last judged. Every row judged
//! here is stamped with the hydration it was judged against, so each hydration
//! asks once and a refresh with nothing hydrated writes nothing.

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

/// The pending rows judged in one refresh, each with the hydration it was
/// judged against.
#[derive(Default)]
pub(super) struct RecheckedEpisodeLookups(Vec<(String, String)>);

impl RecheckedEpisodeLookups {
    /// Record the judgement. Call it after the queued files were walked: a
    /// refresh that stops before that has to judge the rows again.
    pub(super) async fn record(self, app: &AppUseCase) -> AppResult<()> {
        if self.0.is_empty() {
            return Ok(());
        }
        app.services
            .library
            .library_scan_unmatched_items
            .mark_pending_library_scan_items_rechecked(&self.0, LIBRARY_SCAN_EPISODE_LOOKUP_FAILED)
            .await
    }
}

/// Queue the files under `library_path` that were parked without an episode
/// and have one now that their title was hydrated.
///
/// `titles` are the library's titles as this refresh loaded them, so one
/// hydrated later is judged by the next refresh.
pub(super) async fn queue_hydrated_episode_lookups(
    app: &AppUseCase,
    facet: &MediaFacet,
    library_id: &str,
    library_path: &str,
    titles: &[Title],
    executor: &mut dyn LibraryScanTitleWorkQueue,
) -> AppResult<RecheckedEpisodeLookups> {
    let mut due = due_lookups(app, facet, library_id, library_path, titles).await?;
    due.clear();
    let mut rechecked = RecheckedEpisodeLookups::default();
    for batch in due.chunks(TITLES_PER_READ) {
        let title_ids = batch
            .iter()
            .map(|due| due.title.id.clone())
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

        for DueTitle {
            title,
            hydrated_at,
            lookups,
        } in batch
        {
            // One title at a time: the store answers this one from its cache.
            let bridge = shows.get_anime_numbering_bridge(&title.id).await?;
            let files = placeable_files(
                &app.title_for_naming(title).await,
                &collections.remove(&title.id).unwrap_or_default(),
                &links.remove(&title.id).unwrap_or_default(),
                &episodes.remove(&title.id).unwrap_or_default(),
                bridge.as_ref(),
                lookups,
            );
            let hydrated_at = hydrated_at.to_rfc3339();
            rechecked.0.extend(
                lookups
                    .iter()
                    .map(|lookup| (lookup.id.clone(), hydrated_at.clone())),
            );
            if !files.is_empty() {
                debug!(
                    title_id = %title.id,
                    parked = lookups.len(),
                    placeable = files.len(),
                    "background refresh: parked files have an episode after hydration"
                );
                executor.enqueue(episodic_title_work(
                    (*title).clone(),
                    files,
                    LibraryScanTitleWalkMode::Additive,
                    false,
                ));
            }
        }
    }
    Ok(rechecked)
}

/// A hydrated title with the parked files last judged before that hydration.
struct DueTitle<'a> {
    title: &'a Title,
    hydrated_at: chrono::DateTime<Utc>,
    lookups: Vec<PendingEpisodeLookup>,
}

async fn due_lookups<'a>(
    app: &AppUseCase,
    facet: &MediaFacet,
    library_id: &str,
    library_path: &str,
    titles: &'a [Title],
) -> AppResult<Vec<DueTitle<'a>>> {
    let hydrated = titles
        .iter()
        .filter_map(|title| Some((title.id.as_str(), (title, title.metadata_fetched_at?))))
        .collect::<HashMap<_, _>>();
    let mut due = Vec::<DueTitle<'a>>::new();
    let mut due_index = HashMap::<&str, usize>::new();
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
            if hydrated_at <= lookup.updated_at
                || !crate::catalog_workflow::library_path_is_under_root(
                    &lookup.item_path,
                    library_path,
                )
            {
                continue;
            }
            let index = *due_index.entry(title.id.as_str()).or_insert_with(|| {
                due.push(DueTitle {
                    title,
                    hydrated_at,
                    lookups: Vec::new(),
                });
                due.len() - 1
            });
            due[index].lookups.push(lookup);
        }
        if complete {
            return Ok(due);
        }
    }
}

/// The parked files whose name finds an episode or a series movie in the
/// catalog as it is now, read exactly as the title walk reads them.
fn placeable_files(
    title: &Title,
    collections: &[Collection],
    series_movie_links: &[scryer_domain::SeriesMovieLink],
    episodes: &[Episode],
    bridge: Option<&scryer_domain::AnimeNumberingBridge>,
    lookups: &[PendingEpisodeLookup],
) -> Vec<LibraryFile> {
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
        .map(|lookup| LibraryFile {
            path: lookup.item_path.clone(),
            display_name: lookup.display_name.clone(),
            nfo_path: None,
            size_bytes: None,
            source_signature_scheme: None,
            source_signature_value: None,
        })
        .collect()
}
