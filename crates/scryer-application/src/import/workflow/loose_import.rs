//! Importing episode files that lie loose in one folder outside the library.
//!
//! An administrator names the folder; only the files directly inside it are
//! read. A preview says, for each file, the title, the episodes, where it
//! would go and why it would be refused, and writes nothing. An execution
//! takes files with an explicit title and episodes, plans them again, and
//! hands the ready ones to the manual import, which places each by one rename.
//!
//! Three things never happen here: a file is not copied or removed, a file
//! already in the library or on its disk is not replaced, and an episode is
//! not guessed. Where a name could mean more than one episode the file is
//! refused with the candidates, and the operator maps it.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Component, Path, PathBuf};

use scryer_domain::{AppPermission, Episode, MediaFacet, Title, User};

use super::{
    ManualImportFileMapping, ManualImportFileResult, ReleaseEvidence,
    build_augmented_episode_import_metadata_for_title, catalog_episode_number,
    catalog_episode_season, episode_import_dest_path, execute_manual_import, is_video_file,
    manual_import_episode_label, parsed_release_from_file_stem, resolve_episode_file_naming,
    resolve_import_paths, resolve_import_quality_profile,
};
use crate::disk::{Disk, EntryKind};
use crate::error_reasons::loose_import as reason;
use crate::import_title_resolution::MonitoredTitleMatcher;
use crate::stored_paths::{path_to_stored_string, stored_path_to_path_buf};
use crate::{
    AppError, AppResult, AppUseCase, ParsedReleaseMetadata, effective_title_folder_path,
    parse_release_metadata,
};

/// Names the one folder loose files may be imported from. Unset turns the
/// feature off.
pub const LOOSE_IMPORT_ROOT_ENV: &str = "SCRYER_LOOSE_IMPORT_ROOT";
/// The most files one preview reports.
pub const LOOSE_IMPORT_PREVIEW_MAX_FILES: usize = 500;
/// The most files one execution takes.
pub const LOOSE_IMPORT_EXECUTE_MAX_FILES: usize = 50;

tokio::task_local! {
    static LOOSE_IMPORT: ();
}

/// One execution at a time: the free name a rename needs is read just before
/// it, so two executions must not aim at the same folder together.
static LOOSE_IMPORT_TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Whether the import running on this task places loose files, which are
/// renamed into place and never replace anything.
pub(crate) fn loose_import_active() -> bool {
    LOOSE_IMPORT.try_with(|()| ()).is_ok()
}

/// The operator's word on one loose file.
#[derive(Clone, Debug, Default)]
pub struct LooseImportMapping {
    /// The file's own name in the loose folder, never a path.
    pub file_name: String,
    /// The title it belongs to; `None` identifies it from the name.
    pub title_id: Option<String>,
    /// The episodes it holds; empty reads them from the name.
    pub episode_ids: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LooseImportEpisode {
    pub id: String,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LooseImportRefusal {
    pub reason: &'static str,
    pub message: String,
}

/// What would happen to one loose file.
#[derive(Clone, Debug)]
pub struct LooseImportItem {
    pub file_name: String,
    pub title_id: Option<String>,
    pub title_name: Option<String>,
    pub episodes: Vec<LooseImportEpisode>,
    /// Episodes the name could also mean, offered when it alone does not
    /// decide.
    pub candidates: Vec<LooseImportEpisode>,
    pub is_dual_audio: bool,
    /// Where the file would go. The final name may differ in the parts read
    /// from the video itself, which a preview does not open.
    pub destination_path: Option<String>,
    /// The title has no folder on disk yet, so the import would create one.
    pub creates_title_folder: bool,
    /// The library file that already holds one of the episodes.
    pub existing_path: Option<String>,
    /// Why the file would not be imported; `None` when it is ready.
    pub refusal: Option<LooseImportRefusal>,
}

#[derive(Clone, Debug)]
pub struct LooseImportPreview {
    pub items: Vec<LooseImportItem>,
    /// Video files found in the folder, including those past the limit.
    pub file_count: usize,
    pub truncated: bool,
}

/// What happened to one loose file.
#[derive(Clone, Debug)]
pub struct LooseImportResult {
    pub file_name: String,
    pub imported: bool,
    pub destination_path: Option<String>,
    pub existing_path: Option<String>,
    pub reason: Option<String>,
    pub message: Option<String>,
}

/// The loose folder the administrator configured, or `None`.
pub fn configured_loose_import_root() -> Option<PathBuf> {
    std::env::var_os(LOOSE_IMPORT_ROOT_ENV)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

/// What importing the loose folder's files would do. Reads names and listings
/// only; no file is opened and nothing is written.
pub async fn preview_loose_import(
    app: &AppUseCase,
    actor: &User,
    root: Option<&Path>,
    mappings: Vec<LooseImportMapping>,
) -> AppResult<LooseImportPreview> {
    app.require_app_permission(actor, AppPermission::ManageSystemSettings)
        .await?;
    if mappings.len() > LOOSE_IMPORT_PREVIEW_MAX_FILES {
        return Err(too_many_files(LOOSE_IMPORT_PREVIEW_MAX_FILES));
    }
    let mappings = mappings_by_name(mappings)?;
    let root = verified_root(app, root).await?;
    let mut files = list_loose_files(&root).await?;
    let file_count = files.len();
    let truncated = file_count > LOOSE_IMPORT_PREVIEW_MAX_FILES;
    files.truncate(LOOSE_IMPORT_PREVIEW_MAX_FILES);
    let mut items = plan(app, &root, files, &mappings).await?;
    items.extend(missing_items(&items, &mappings));
    Ok(LooseImportPreview {
        items,
        file_count,
        truncated,
    })
}

/// Import loose files whose title and episodes the operator confirmed. Every
/// file is planned again from the folder and the library as they are now, and
/// one that is not ready stays where it is with the reason.
pub async fn import_loose_files(
    app: &AppUseCase,
    actor: &User,
    root: Option<&Path>,
    mappings: Vec<LooseImportMapping>,
) -> AppResult<Vec<LooseImportResult>> {
    app.require_app_permission(actor, AppPermission::ManageSystemSettings)
        .await?;
    if mappings.len() > LOOSE_IMPORT_EXECUTE_MAX_FILES {
        return Err(too_many_files(LOOSE_IMPORT_EXECUTE_MAX_FILES));
    }
    if mappings
        .iter()
        .any(|mapping| mapping.title_id.is_none() || mapping.episode_ids.is_empty())
    {
        return Err(AppError::validation_refused(
            reason::MAPPING_REQUIRED,
            "every loose file needs its title and episodes named",
        ));
    }
    let mappings = mappings_by_name(mappings)?;
    let turn = LOOSE_IMPORT_TURN.try_lock().map_err(|_| {
        AppError::validation_refused(
            reason::ALREADY_RUNNING,
            "another import of loose files is running",
        )
    })?;
    let root = verified_root(app, root).await?;
    let app = app.clone();
    let actor = actor.clone();
    // A caller that goes away must not leave a file moved but not cataloged,
    // so the work runs to its end on its own task.
    tokio::spawn(LOOSE_IMPORT.scope((), async move {
        let _turn = turn;
        execute(&app, &actor, &root, &mappings).await
    }))
    .await
    .map_err(|error| AppError::Repository(format!("loose import task failed: {error}")))?
}

async fn execute(
    app: &AppUseCase,
    actor: &User,
    root: &Path,
    mappings: &BTreeMap<String, LooseImportMapping>,
) -> AppResult<Vec<LooseImportResult>> {
    let files = list_loose_files(root)
        .await?
        .into_iter()
        .filter(|file| mappings.contains_key(&file.name))
        .collect();
    let mut items = plan(app, root, files, mappings).await?;
    items.extend(missing_items(&items, mappings));

    let mut results = Vec::with_capacity(items.len());
    let mut ready = BTreeMap::<String, Vec<LooseImportItem>>::new();
    for item in items {
        match (&item.refusal, &item.title_id) {
            (None, Some(title_id)) => ready.entry(title_id.clone()).or_default().push(item),
            _ => results.push(refused_result(item)),
        }
    }
    let mut stopped = false;
    for (title_id, items) in ready {
        if stopped {
            results.extend(items.into_iter().map(not_attempted));
            continue;
        }
        let files = items.iter().map(|item| file_mapping(root, item)).collect();
        // No import record is queued: these files have no download behind
        // them, and the title's history records the import.
        let import_id = scryer_domain::Id::new().0;
        let imported = Box::pin(execute_manual_import(
            app,
            actor,
            &import_id,
            &title_id,
            None,
            files,
            Some(root.to_path_buf()),
        ))
        .await;
        match imported {
            Ok(outcomes) => results.extend(
                items
                    .into_iter()
                    .zip(outcomes)
                    .map(|(item, outcome)| imported_result(item, outcome)),
            ),
            // The title's other files may have landed before the failure, so
            // each is reported with it, and no further title is started.
            Err(error) => {
                tracing::warn!(%error, title_id, "loose import stopped");
                stopped = true;
                let failure = LooseImportRefusal {
                    reason: error.reason().unwrap_or(reason::IMPORT_FAILED),
                    message: error.to_string(),
                };
                results.extend(items.into_iter().map(|mut item| {
                    item.refusal = Some(failure.clone());
                    refused_result(item)
                }));
            }
        }
    }
    results.sort_by(|left, right| left.file_name.cmp(&right.file_name));
    Ok(results)
}

fn file_mapping(root: &Path, item: &LooseImportItem) -> ManualImportFileMapping {
    ManualImportFileMapping {
        file_path: path_to_stored_string(&root.join(&item.file_name)),
        episode_id: None,
        episode_ids: item
            .episodes
            .iter()
            .map(|episode| episode.id.clone())
            .collect(),
        series_movie_link_id: None,
        disc_selection: None,
        profile_slot: None,
    }
}

fn imported_result(item: LooseImportItem, outcome: ManualImportFileResult) -> LooseImportResult {
    let reason = outcome
        .reason_code
        .or_else(|| (!outcome.success).then(|| reason::IMPORT_FAILED.to_string()));
    LooseImportResult {
        file_name: item.file_name,
        imported: outcome.success,
        destination_path: outcome.dest_path,
        existing_path: None,
        reason,
        message: outcome.error_message,
    }
}

fn refused_result(item: LooseImportItem) -> LooseImportResult {
    let (reason, message) = item
        .refusal
        .map(|refusal| (refusal.reason.to_string(), refusal.message))
        .unzip();
    LooseImportResult {
        file_name: item.file_name,
        imported: false,
        destination_path: None,
        existing_path: item.existing_path,
        reason,
        message,
    }
}

fn not_attempted(mut item: LooseImportItem) -> LooseImportResult {
    item.refusal = Some(LooseImportRefusal {
        reason: reason::NOT_ATTEMPTED,
        message: "an earlier title failed, so this file was not attempted".to_string(),
    });
    refused_result(item)
}

fn too_many_files(limit: usize) -> AppError {
    AppError::validation_refused(
        reason::TOO_MANY_FILES,
        format!("at most {limit} loose files may be named at once"),
    )
}

/// The mappings by file name. A name is one plain component, so it can only
/// ever mean an entry of the loose folder itself.
fn mappings_by_name(
    mappings: Vec<LooseImportMapping>,
) -> AppResult<BTreeMap<String, LooseImportMapping>> {
    let mut by_name = BTreeMap::new();
    for mapping in mappings {
        let mut components = Path::new(&mapping.file_name).components();
        let plain = matches!(
            (components.next(), components.next()),
            (Some(Component::Normal(name)), None) if name == mapping.file_name.as_str()
        ) && !mapping.file_name.contains(['/', '\\', '\0']);
        if !plain {
            return Err(AppError::validation_refused(
                reason::FILE_NAME_INVALID,
                "a loose file is named by its file name alone",
            ));
        }
        if by_name.insert(mapping.file_name.clone(), mapping).is_some() {
            return Err(AppError::validation_refused(
                reason::MAPPING_DUPLICATED,
                "a loose file is mapped more than once",
            ));
        }
    }
    Ok(by_name)
}

/// The configured folder, held to being an absolute path without `..`, with
/// no link anywhere in it, that is not inside a library.
async fn verified_root(app: &AppUseCase, root: Option<&Path>) -> AppResult<PathBuf> {
    let root = root.ok_or_else(|| {
        AppError::validation_refused(
            reason::NOT_CONFIGURED,
            "no folder for loose files is configured",
        )
    })?;
    if !root.is_absolute()
        || root
            .components()
            .any(|component| matches!(component, Component::ParentDir | Component::CurDir))
    {
        return Err(AppError::validation_refused(
            reason::ROOT_INVALID,
            "the folder for loose files must be an absolute path without .. in it",
        ));
    }
    let resolved = Disk::process().canonicalize(root).await.map_err(|error| {
        tracing::warn!(%error, "the folder for loose files could not be read");
        AppError::validation_refused(
            reason::ROOT_UNAVAILABLE,
            "the folder for loose files could not be read",
        )
    })?;
    if resolved != root.components().collect::<PathBuf>() {
        return Err(AppError::validation_refused(
            reason::ROOT_INVALID,
            "the folder for loose files must not be, or lie behind, a link",
        ));
    }
    let libraries = app.services.catalog.libraries.list(None).await?;
    if libraries
        .iter()
        .flat_map(|library| &library.roots)
        .any(|library_root| resolved.starts_with(stored_path_to_path_buf(&library_root.path)))
    {
        return Err(AppError::validation_refused(
            reason::ROOT_INSIDE_LIBRARY,
            "the folder for loose files must be outside every library",
        ));
    }
    Ok(resolved)
}

struct LooseFile {
    name: String,
    regular: bool,
}

/// The video-named entries directly in the loose folder, by name.
async fn list_loose_files(root: &Path) -> AppResult<Vec<LooseFile>> {
    let dir = root.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let entries =
            Disk::process().entries_blocking(&dir, |entry| is_video_file(entry.path()))?;
        let mut files = entries
            .into_iter()
            .filter_map(|entry| {
                let name = entry.name().to_str()?.to_string();
                match entry.kind().ok()? {
                    EntryKind::Directory => None,
                    kind => Some(LooseFile {
                        name,
                        regular: kind == EntryKind::File,
                    }),
                }
            })
            .collect::<Vec<_>>();
        files.sort_by(|left, right| left.name.cmp(&right.name));
        Ok::<_, crate::disk::DiskError>(files)
    })
    .await
    .map_err(|error| AppError::Repository(format!("loose folder listing failed: {error}")))?
    .map_err(|error| {
        tracing::warn!(%error, "the folder for loose files could not be listed");
        AppError::validation_refused(
            reason::ROOT_UNAVAILABLE,
            "the folder for loose files could not be read",
        )
    })
}

fn blank_item(file_name: String) -> LooseImportItem {
    LooseImportItem {
        file_name,
        title_id: None,
        title_name: None,
        episodes: Vec::new(),
        candidates: Vec::new(),
        is_dual_audio: false,
        destination_path: None,
        creates_title_folder: false,
        existing_path: None,
        refusal: None,
    }
}

fn missing_items(
    items: &[LooseImportItem],
    mappings: &BTreeMap<String, LooseImportMapping>,
) -> Vec<LooseImportItem> {
    let present = items
        .iter()
        .map(|item| item.file_name.as_str())
        .collect::<HashSet<_>>();
    mappings
        .keys()
        .filter(|name| !present.contains(name.as_str()))
        .map(|name| {
            let mut item = blank_item(name.clone());
            item.refuse(
                reason::FILE_NOT_FOUND,
                "the file is not in the loose folder",
            );
            item
        })
        .collect()
}

impl LooseImportItem {
    /// Record the first reason the file is refused; later ones add nothing.
    fn refuse(&mut self, reason: &'static str, message: impl Into<String>) {
        self.refusal.get_or_insert_with(|| LooseImportRefusal {
            reason,
            message: message.into(),
        });
    }
}

/// One file on its way to a plan.
struct Draft {
    item: LooseImportItem,
    parsed: ParsedReleaseMetadata,
    title: Option<Title>,
    episodes: Vec<Episode>,
}

async fn plan(
    app: &AppUseCase,
    root: &Path,
    files: Vec<LooseFile>,
    mappings: &BTreeMap<String, LooseImportMapping>,
) -> AppResult<Vec<LooseImportItem>> {
    let mut drafts = identify_titles(app, files, mappings).await?;
    let title_ids = drafts
        .iter()
        .filter_map(|draft| draft.title.as_ref())
        .map(|title| title.id.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let mut catalog = HashMap::<String, Vec<Episode>>::new();
    if !title_ids.is_empty() {
        for episode in app
            .services
            .catalog
            .shows
            .list_episodes_for_titles(&title_ids)
            .await?
        {
            catalog
                .entry(episode.title_id.clone())
                .or_default()
                .push(episode);
        }
    }
    for draft in &mut drafts {
        let Some(title) = draft.title.as_ref() else {
            continue;
        };
        let episodes = catalog.get(&title.id).map_or(&[][..], Vec::as_slice);
        let mapped = mappings
            .get(&draft.item.file_name)
            .map_or(&[][..], |mapping| mapping.episode_ids.as_slice());
        choose_episodes(draft, episodes, mapped);
    }
    refuse_cataloged_episodes(app, &mut drafts).await?;
    place_in_title_folders(app, root, &mut drafts).await?;
    settle_duplicates(&mut drafts);
    Ok(drafts.into_iter().map(|draft| draft.item).collect())
}

/// Read each name and find its title: the one the operator named, else the
/// one the name identifies, monitored or not. Files that read as the same
/// title share one lookup.
async fn identify_titles(
    app: &AppUseCase,
    files: Vec<LooseFile>,
    mappings: &BTreeMap<String, LooseImportMapping>,
) -> AppResult<Vec<Draft>> {
    let titles = &app.services.catalog.titles;
    let named_ids = files
        .iter()
        .filter_map(|file| mappings.get(&file.name)?.title_id.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let named = if named_ids.is_empty() {
        HashMap::new()
    } else {
        titles
            .get_by_ids(&named_ids)
            .await?
            .into_iter()
            .map(|title| (title.id.clone(), title))
            .collect::<HashMap<_, _>>()
    };
    let disabled_facets = app.disabled_facets().await?;
    let matcher = MonitoredTitleMatcher::new(titles.clone()).including_unmonitored();
    let mut identified = HashMap::<(String, Option<i32>), Option<Title>>::new();
    let mut drafts = Vec::with_capacity(files.len());
    for file in files {
        let parsed = parsed_release_from_file_stem(Path::new(&file.name));
        let mut item = blank_item(file.name);
        item.is_dual_audio = parsed.is_dual_audio;
        let title = if !file.regular {
            item.refuse(
                reason::FILE_NOT_REGULAR,
                "only a regular file is imported, never a link",
            );
            None
        } else if let Some(title_id) = mappings
            .get(&item.file_name)
            .and_then(|mapping| mapping.title_id.as_ref())
        {
            let title = named.get(title_id).cloned();
            if title.is_none() {
                item.refuse(reason::TITLE_NOT_FOUND, "the named title does not exist");
            }
            title
        } else {
            let key = (parsed.normalized_title.clone(), parsed.year);
            let title = match identified.get(&key) {
                Some(title) => title.clone(),
                None => {
                    let title = matcher
                        .resolve_episode(&parsed, None)
                        .await?
                        .map(|resolved| resolved.title);
                    identified.insert(key, title.clone());
                    title
                }
            };
            if title.is_none() {
                item.refuse(
                    reason::TITLE_NOT_IDENTIFIED,
                    "the file name matches no single title in the library",
                );
            }
            title
        };
        if let Some(title) = title.as_ref() {
            item.title_id = Some(title.id.clone());
            item.title_name = Some(title.name.clone());
            if title.facet == MediaFacet::Movie {
                item.refuse(
                    reason::TITLE_NOT_EPISODIC,
                    "only episodes are imported from loose files",
                );
            } else if disabled_facets.contains(&title.facet) {
                item.refuse(
                    crate::error_reasons::settings::FACET_DISABLED,
                    "the title's facet is turned off",
                );
            }
        }
        drafts.push(Draft {
            item,
            parsed,
            title,
            episodes: Vec::new(),
        });
    }
    Ok(drafts)
}

fn absolute_number(value: Option<&str>) -> Option<u32> {
    value?.trim().parse().ok()
}

/// The catalog episodes that carry `number` as an absolute number, on either
/// scale the catalog keeps.
fn episodes_with_absolute(episodes: &[Episode], number: u32) -> impl Iterator<Item = &Episode> {
    episodes.iter().filter(move |episode| {
        let contiguous = episode
            .contiguous_absolute_number
            .and_then(|value| u32::try_from(value).ok());
        absolute_number(episode.absolute_number.as_deref()) == Some(number)
            || contiguous == Some(number)
    })
}

fn labeled(episode: &Episode) -> LooseImportEpisode {
    LooseImportEpisode {
        id: episode.id.clone(),
        label: manual_import_episode_label(episode),
    }
}

/// The episodes a file holds: the ones the operator named, else the season and
/// numbers the name states, when the catalog has them and nothing contradicts
/// them. An absolute number is never read as an answer, only offered as a
/// candidate.
fn choose_episodes(draft: &mut Draft, catalog: &[Episode], mapped: &[String]) {
    if draft.item.refusal.is_some() {
        return;
    }
    let item = &mut draft.item;
    let chosen =
        if mapped.is_empty() {
            let Some(named) = draft.parsed.episode.as_ref().filter(|named| {
                !named.episode_numbers.is_empty() || named.absolute_episode.is_some()
            }) else {
                item.refuse(
                    reason::EPISODE_NOT_IDENTIFIED,
                    "the file name states no episode",
                );
                return;
            };
            let literal = named
                .episode_numbers
                .iter()
                .filter_map(|number| {
                    catalog.iter().find(|episode| {
                        named.season.is_some()
                            && catalog_episode_season(episode) == named.season
                            && catalog_episode_number(episode) == Some(*number)
                    })
                })
                .collect::<Vec<_>>();
            if literal.is_empty() || literal.len() != named.episode_numbers.len() {
                let numbers = named
                    .episode_numbers
                    .iter()
                    .copied()
                    .chain(named.absolute_episode)
                    .collect::<BTreeSet<_>>();
                item.candidates = numbers
                    .into_iter()
                    .flat_map(|number| episodes_with_absolute(catalog, number))
                    .map(labeled)
                    .collect();
                item.refuse(
                    reason::EPISODE_NOT_FOUND,
                    "the title has no episode with the season and number the file name states",
                );
                return;
            }
            // A catalog may hold one run twice, once per season and once as a
            // single long season, under the same absolute numbers. Which of the
            // two the library uses is not something the name can say.
            let twins = literal
                .iter()
                .filter_map(|episode| absolute_number(episode.absolute_number.as_deref()))
                .flat_map(|number| {
                    catalog.iter().filter(move |other| {
                        absolute_number(other.absolute_number.as_deref()) == Some(number)
                    })
                })
                .collect::<Vec<_>>();
            if twins
                .iter()
                .any(|twin| !literal.iter().any(|episode| episode.id == twin.id))
            {
                item.candidates = twins.into_iter().map(labeled).collect();
                item.refuse(
                    reason::NUMBERING_AMBIGUOUS,
                    "the title lists this episode under more than one season",
                );
                return;
            }
            literal
        } else {
            let found = mapped
                .iter()
                .filter_map(|id| catalog.iter().find(|episode| episode.id == *id))
                .collect::<Vec<_>>();
            if found.len() != mapped.len() {
                item.refuse(
                    reason::EPISODE_NOT_ON_TITLE,
                    "a named episode does not belong to the title",
                );
                return;
            }
            found
        };
    if chosen
        .iter()
        .map(|episode| catalog_episode_season(episode))
        .collect::<BTreeSet<_>>()
        .len()
        > 1
    {
        item.refuse(
            reason::EPISODES_SPAN_SEASONS,
            "one file cannot hold episodes of different seasons",
        );
        return;
    }
    item.episodes = chosen.iter().copied().map(labeled).collect();
    draft.episodes = chosen.into_iter().cloned().collect();
}

async fn refuse_cataloged_episodes(app: &AppUseCase, drafts: &mut [Draft]) -> AppResult<()> {
    let mut requests = BTreeMap::<String, BTreeSet<String>>::new();
    for draft in drafts.iter() {
        if let Some(title) = draft.title.as_ref() {
            requests
                .entry(title.id.clone())
                .or_default()
                .extend(draft.episodes.iter().map(|episode| episode.id.clone()));
        }
    }
    let requests = requests
        .into_iter()
        .filter(|(_, episode_ids)| !episode_ids.is_empty())
        .map(|(title_id, episode_ids)| (title_id, episode_ids.into_iter().collect()))
        .collect::<Vec<(String, Vec<String>)>>();
    if requests.is_empty() {
        return Ok(());
    }
    let mut held = HashMap::<String, String>::new();
    for (_, files) in app
        .services
        .library
        .media_files
        .list_live_media_files_for_titles_episode_ids(&requests)
        .await?
    {
        for file in files {
            for episode_id in file.episode_ids {
                held.insert(episode_id, file.media_file.file_path.clone());
            }
        }
    }
    for draft in drafts {
        if let Some(path) = draft
            .episodes
            .iter()
            .find_map(|episode| held.get(&episode.id))
        {
            draft.item.existing_path = Some(path.clone());
            draft.item.refuse(
                reason::EPISODE_IN_LIBRARY,
                "the library already has a file for this episode",
            );
        }
    }
    Ok(())
}

/// The episode files one title's folder holds now: the paths by season and
/// episode, and the folders each season's files sit in.
#[derive(Default)]
struct TitleFolder {
    exists: bool,
    episodes: HashMap<(u32, u32), PathBuf>,
    season_folders: HashMap<u32, BTreeSet<PathBuf>>,
}

/// One listing of the title folder and one of each folder directly in it.
/// The catalog can lag behind the disk, so the disk is what says an episode
/// is there; names are enough and no file is probed.
fn read_title_folder(folder: &Path) -> std::io::Result<TitleFolder> {
    fn listing(dir: &Path) -> std::io::Result<Option<Vec<crate::disk::Visited>>> {
        match Disk::process()
            .entries_blocking(dir, |_| true)
            .map_err(std::io::Error::from)
        {
            Ok(entries) => Ok(Some(entries)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }
    fn record(found: &mut TitleFolder, dir: &Path, path: &Path) {
        if !is_video_file(path) {
            return;
        }
        let Some(named) = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .and_then(|stem| parse_release_metadata(stem).episode)
        else {
            return;
        };
        let Some(season) = named.season else { return };
        for number in named.episode_numbers {
            found
                .episodes
                .entry((season, number))
                .or_insert_with(|| path.to_path_buf());
            found
                .season_folders
                .entry(season)
                .or_default()
                .insert(dir.to_path_buf());
        }
    }
    let mut found = TitleFolder::default();
    let Some(entries) = listing(folder)? else {
        return Ok(found);
    };
    found.exists = true;
    for entry in entries {
        // A link to a folder is listed like one: what it leads to is still
        // something this title already has.
        if is_video_file(entry.path()) {
            record(&mut found, folder, entry.path());
        } else if matches!(entry.kind()?, EntryKind::Directory | EntryKind::Symlink) {
            match listing(entry.path()) {
                Ok(children) => {
                    for child in children.into_iter().flatten() {
                        record(&mut found, entry.path(), child.path());
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotADirectory => {}
                Err(error) => return Err(error),
            }
        }
    }
    Ok(found)
}

/// Work out where each file would go and refuse one whose episode is already
/// on disk, or whose season already lives in another folder of the title.
async fn place_in_title_folders(
    app: &AppUseCase,
    root: &Path,
    drafts: &mut [Draft],
) -> AppResult<()> {
    let mut by_title = BTreeMap::<String, Vec<usize>>::new();
    for (index, draft) in drafts.iter().enumerate() {
        if let Some(title) = draft.title.as_ref()
            && draft.item.refusal.is_none()
        {
            by_title.entry(title.id.clone()).or_default().push(index);
        }
    }
    let evidence = ReleaseEvidence::DownloaderObservation {
        release_name: None,
        profile_slot: scryer_domain::ProfileSlot::main(),
    };
    for indexes in by_title.into_values() {
        let Some(title) = indexes
            .first()
            .and_then(|index| drafts[*index].title.clone())
        else {
            continue;
        };
        let title = app.title_for_naming(&title).await;
        let paths = resolve_import_paths(app, &title).await?;
        let folder =
            effective_title_folder_path(&paths.media_root, &title, &paths.folder_template, None);
        let use_season_folders = app.resolve_use_season_folders(&title).await?;
        let main_slot = scryer_domain::ProfileSlot::main();
        let quality_profile = resolve_import_quality_profile(app, &title, &main_slot).await?;
        let quality_profile_token =
            crate::library::rename::quality_profile_rename_token(&main_slot, &quality_profile.name);
        let listed = folder.clone();
        let on_disk = tokio::task::spawn_blocking(move || read_title_folder(&listed))
            .await
            .map_err(|error| {
                AppError::Repository(format!("title folder listing failed: {error}"))
            })?;
        let on_disk = match on_disk {
            Ok(on_disk) => on_disk,
            Err(error) => {
                tracing::warn!(%error, title_id = %title.id, "title folder could not be listed");
                for index in indexes {
                    drafts[index].item.refuse(
                        reason::TITLE_FOLDER_UNREADABLE,
                        "the title's folder could not be read",
                    );
                }
                continue;
            }
        };
        let several = indexes.len() > 1;
        for index in indexes {
            let draft = &mut drafts[index];
            let Some(first) = draft.episodes.first() else {
                continue;
            };
            let source = root.join(&draft.item.file_name);
            let parsed = build_augmented_episode_import_metadata_for_title(
                &source, &evidence, &title, several,
            );
            let naming = resolve_episode_file_naming(
                app,
                &title,
                &draft.episodes,
                catalog_episode_season(first).unwrap_or(1),
                first.episode_number.as_deref().unwrap_or_default(),
                first.absolute_number.as_deref(),
                first.title.as_deref(),
            )
            .await?;
            let extension = scryer_domain::canonical_video_extension(&source).unwrap_or("mkv");
            let destination = episode_import_dest_path(
                &title,
                use_season_folders,
                &parsed,
                None,
                extension,
                &source,
                &folder,
                paths.rename_enabled,
                &paths.rename_template,
                &paths.season_folder_template,
                &paths.specials_folder_template,
                naming.season,
                &naming.episode,
                naming.absolute_episode.as_deref(),
                naming.episode_title.as_deref(),
                parsed.quality.as_deref(),
                naming.season_name.as_deref(),
                &quality_profile_token,
            );
            draft.item.creates_title_folder = !on_disk.exists;
            draft.item.destination_path = Some(path_to_stored_string(&destination));
            let existing = draft.episodes.iter().find_map(|episode| {
                let official = (
                    catalog_episode_season(episode)?,
                    catalog_episode_number(episode)?,
                );
                let laid_out = naming
                    .episode
                    .parse()
                    .ok()
                    .map(|number| (naming.season, number));
                on_disk
                    .episodes
                    .get(&official)
                    .or_else(|| on_disk.episodes.get(&laid_out?))
            });
            if let Some(existing) = existing {
                draft.item.existing_path = Some(path_to_stored_string(existing));
                draft.item.refuse(
                    reason::EPISODE_ON_DISK,
                    "the title's folder already has a file for this episode",
                );
            } else if let Some(folders) = on_disk.season_folders.get(&naming.season)
                && let Some(parent) = destination.parent()
                && !folders.contains(parent)
            {
                draft.item.refuse(
                    reason::SEASON_FOLDER_DIFFERS,
                    "this season's files are in another folder of the title; set the season folder name to match",
                );
            }
        }
    }
    Ok(())
}

/// Of the files that hold the same episode, the only one with dual audio goes
/// ahead and the others are refused; with none or several, all are refused and
/// the operator chooses.
fn settle_duplicates(drafts: &mut [Draft]) {
    let mut by_episode = HashMap::<&str, Vec<usize>>::new();
    for (index, draft) in drafts.iter().enumerate() {
        if draft.item.refusal.is_none() {
            for episode in &draft.episodes {
                by_episode.entry(&episode.id).or_default().push(index);
            }
        }
    }
    let mut refused = BTreeMap::<usize, bool>::new();
    for indexes in by_episode.values().filter(|indexes| indexes.len() > 1) {
        let dual = indexes
            .iter()
            .filter(|index| drafts[**index].item.is_dual_audio)
            .collect::<Vec<_>>();
        let preferred = match dual.as_slice() {
            [only] => Some(**only),
            _ => None,
        };
        for index in indexes {
            if Some(*index) != preferred {
                *refused.entry(*index).or_default() |= preferred.is_none();
            }
        }
    }
    for (index, undecided) in refused {
        if undecided {
            drafts[index].item.refuse(
                reason::DUPLICATE_UNDECIDED,
                "more than one loose file holds this episode",
            );
        } else {
            drafts[index].item.refuse(
                reason::DUPLICATE_OF_DUAL_AUDIO,
                "another loose file holds this episode with dual audio",
            );
        }
    }
}
