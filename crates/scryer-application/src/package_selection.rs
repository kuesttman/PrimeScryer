//! Match a package manifest to catalog episodes without touching the filesystem.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use scryer_domain::{AbsoluteScale, Episode, MediaFacet, Title};
use scryer_release_parser::PreparedReleaseTarget;

use crate::error_reasons::package_selection as reasons;
use crate::import::workflow::{
    catalog_episode_number, catalog_episode_season, member_names_different_title,
    nearest_explicit_season_ancestor, parsed_absolute_numbers,
};
use crate::{AppError, AppResult, ParsedSpecialKind, build_release_parse_context_for_title};

pub use scryer_plugin_sdk::PluginDownloadFile as DownloadClientFile;

#[derive(Debug, PartialEq, Eq)]
pub enum PackageFileAction {
    Select {
        missing_episode_ids: Vec<String>,
        existing_episode_ids: Vec<String>,
    },
    Ignore {
        reason: &'static str,
    },
    Ambiguous {
        reason: &'static str,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub struct PackageFileDecision {
    pub index: u32,
    pub action: PackageFileAction,
}

#[derive(Debug, PartialEq, Eq)]
pub struct PackageSelection {
    /// In the manifest's input order.
    pub files: Vec<PackageFileDecision>,
    /// Sum of the selected file sizes, before protocol overhead and piece overlap.
    pub selected_bytes: u128,
    pub total_bytes: u128,
}

pub fn unsupported_download_file_selection() -> AppError {
    AppError::validation_refused(
        reasons::UNSUPPORTED,
        "this download client does not support the required file selection operation",
    )
}

pub(crate) fn safe_relative_path(path: &str) -> bool {
    path.len() <= 4096
        && !path.contains(['\\', ':'])
        && !path.chars().any(char::is_control)
        && path.split('/').all(|part| !matches!(part, "" | "." | ".."))
}

pub fn validate_file_manifest(files: &[DownloadClientFile]) -> AppResult<()> {
    let mut indices = HashSet::with_capacity(files.len());
    let mut paths = HashSet::with_capacity(files.len());
    if files.is_empty()
        || files.iter().any(|file| {
            !safe_relative_path(&file.relative_path)
                || !(0.0..=1.0).contains(&file.progress)
                || !indices.insert(file.index)
                || !paths.insert(file.relative_path.as_str())
        })
    {
        return Err(AppError::validation_refused(
            reasons::INVALID_MANIFEST,
            "the download file list is empty or contains invalid or duplicate entries",
        ));
    }
    Ok(())
}

pub(crate) fn verify_selection(
    files: &[DownloadClientFile],
    selected_indices: &[u32],
) -> AppResult<()> {
    let mut remaining: HashSet<u32> = selected_indices.iter().copied().collect();
    if files.is_empty()
        || files
            .iter()
            .any(|file| remaining.remove(&file.index) != file.selected)
        || !remaining.is_empty()
    {
        return Err(AppError::validation_refused(
            reasons::SELECTION_MISMATCH,
            "the download client's file selection differs from the requested selection",
        ));
    }
    Ok(())
}

#[derive(Default)]
struct EpisodeIndex<'a> {
    // None marks a catalog number shared by more than one episode.
    numbers: HashMap<(Option<u32>, u32), Option<&'a Episode>>,
}

impl<'a> EpisodeIndex<'a> {
    fn new(episodes: &'a [Episode], scale: AbsoluteScale) -> Self {
        let mut index = Self::default();
        for episode in episodes {
            let season = catalog_episode_season(episode);
            let seasonal = season
                .zip(catalog_episode_number(episode))
                .map(|(season, number)| (Some(season), number));
            let absolute = scale.episode_absolute(episode).map(|number| (None, number));
            for key in seasonal.into_iter().chain(absolute) {
                index
                    .numbers
                    .entry(key)
                    .and_modify(|slot| *slot = None)
                    .or_insert(Some(episode));
            }
        }
        index
    }

    fn lookup(&self, season: Option<u32>, numbers: &[u32]) -> Option<Vec<&'a Episode>> {
        if numbers.is_empty() {
            return None;
        }
        let mut seen = HashSet::new();
        numbers
            .iter()
            .map(|&number| {
                let episode = self.numbers.get(&(season, number)).copied().flatten()?;
                seen.insert(episode.id.as_str()).then_some(episode)
            })
            .collect()
    }

    fn resolve(
        &self,
        identity: &crate::ParsedEpisodeMetadata,
        folder_season: Option<u32>,
        is_anime: bool,
    ) -> Option<Vec<&'a Episode>> {
        let absolutes = parsed_absolute_numbers(identity);
        if let Some(season) = identity.season {
            if folder_season.is_some_and(|folder| folder != season) {
                return None;
            }
            let seasonal = self.lookup(Some(season), &identity.episode_numbers)?;
            // A companion absolute may be stated on the catalog's raw or
            // contiguous scale even when the explicit season is definitive.
            let agrees_on_scale = |scale: AbsoluteScale| {
                let mut numbers: HashSet<_> = seasonal
                    .iter()
                    .filter_map(|episode| scale.episode_absolute(episode))
                    .collect();
                numbers.len() == seasonal.len()
                    && absolutes.iter().all(|number| numbers.remove(number))
                    && numbers.is_empty()
            };
            return (absolutes.is_empty()
                || agrees_on_scale(AbsoluteScale::Raw)
                || agrees_on_scale(AbsoluteScale::Contiguous))
            .then_some(seasonal);
        }
        if !identity.special_absolute_episode_numbers.is_empty() {
            return self.lookup(Some(0), &identity.special_absolute_episode_numbers);
        }

        let local = folder_season.and_then(|season| self.lookup(Some(season), &absolutes));
        let absolute = is_anime
            .then(|| self.lookup(None, &absolutes))
            .flatten()
            .filter(|episodes| {
                episodes.iter().all(|episode| {
                    folder_season
                        .is_none_or(|season| catalog_episode_season(episode) == Some(season))
                })
            });
        if let (Some(local), Some(absolute)) = (&local, &absolute)
            && !local
                .iter()
                .map(|episode| &episode.id)
                .eq(absolute.iter().map(|episode| &episode.id))
        {
            return None;
        }
        local.or(absolute)
    }
}

enum Member<'a> {
    Video(Vec<&'a Episode>),
    Subtitle(Vec<&'a Episode>),
    Decided(PackageFileAction),
}

fn classify_member<'a>(
    file: &DownloadClientFile,
    title: &Title,
    target: &PreparedReleaseTarget,
    catalog: &EpisodeIndex<'a>,
) -> Member<'a> {
    let unresolved = Member::Decided(ambiguous(reasons::UNRESOLVED_EPISODE));
    if !safe_relative_path(&file.relative_path) {
        return Member::Decided(ambiguous(reasons::INVALID_MANIFEST));
    }
    let path = Path::new(&file.relative_path);
    let subtitle = scryer_domain::is_subtitle_file(path);
    if !subtitle && !scryer_domain::is_standalone_video_file(path) {
        return Member::Decided(ignore(reasons::NON_MEDIA_FILE));
    }

    let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
        return unresolved;
    };
    let sample_name = stem
        .rsplit(['.', '-', '_', ' '])
        .next()
        .is_some_and(|token| token.eq_ignore_ascii_case("sample"));
    let auxiliary_dir = file
        .relative_path
        .rsplit_once('/')
        .is_some_and(|(dirs, _)| {
            dirs.split('/').any(|dir| {
                ["sample", "samples", "extra", "extras"]
                    .iter()
                    .any(|aux| dir.eq_ignore_ascii_case(aux))
            })
        });
    let auxiliary = Member::Decided(ignore(reasons::AUXILIARY_FILE));
    if sample_name || auxiliary_dir {
        return auxiliary;
    }

    // Keep the extension for parsing sidecar language suffixes.
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(stem);
    let analysis = target.analyze(if subtitle { name } else { stem });
    let Some(parsed) = analysis
        .best_candidate()
        .map(|candidate| &candidate.projected)
    else {
        return unresolved;
    };
    let Some(identity) = parsed.episode.as_ref() else {
        return unresolved;
    };
    if identity.is_season_extra
        || matches!(
            identity.special_kind,
            Some(ParsedSpecialKind::Ncop | ParsedSpecialKind::Nced | ParsedSpecialKind::Extra)
        )
    {
        return auxiliary;
    }
    let root = Path::new("");
    if analysis.is_ambiguous || member_names_different_title(title, root, path, parsed) {
        return unresolved;
    }
    let Ok(season) = nearest_explicit_season_ancestor(root, path) else {
        return unresolved;
    };
    match catalog.resolve(identity, season, title.facet == MediaFacet::Anime) {
        Some(episodes) if subtitle => Member::Subtitle(episodes),
        Some(episodes) => Member::Video(episodes),
        None => unresolved,
    }
}

/// Select missing catalog episodes from one title's package and report
/// existing coverage for any multi-episode file that is selected. Pass a
/// complete, validated manifest and the catalog of the given title.
pub fn match_package_files(
    files: &[DownloadClientFile],
    title: &Title,
    episodes: &[Episode],
    missing: &HashSet<String>,
) -> PackageSelection {
    let scale = AbsoluteScale::for_catalog(episodes);
    let mut context = build_release_parse_context_for_title(title, episodes, None);
    for (hint, episode) in context.episodes.iter_mut().zip(episodes) {
        hint.absolute_number = scale.episode_absolute(episode);
    }
    let target = PreparedReleaseTarget::new(&context);
    let catalog = EpisodeIndex::new(episodes, scale);
    let members: Vec<_> = files
        .iter()
        .map(|file| classify_member(file, title, &target, &catalog))
        .collect();
    let mut seen = HashSet::new();
    let mut duplicates = HashSet::new();
    for member in &members {
        if let Member::Video(episodes) = member {
            for episode in episodes {
                if !seen.insert(episode.id.as_str()) {
                    duplicates.insert(episode.id.as_str());
                }
            }
        }
    }
    let chosen_video = |episodes: &[&Episode]| {
        episodes.iter().any(|episode| missing.contains(&episode.id))
            && episodes
                .iter()
                .all(|episode| !duplicates.contains(episode.id.as_str()))
    };
    let selected_episodes: HashSet<_> = members
        .iter()
        .filter_map(|member| match member {
            Member::Video(episodes) if chosen_video(episodes) => Some(episodes),
            _ => None,
        })
        .flatten()
        .map(|episode| episode.id.as_str())
        .collect();

    let mut plan = PackageSelection {
        files: Vec::with_capacity(files.len()),
        selected_bytes: 0,
        total_bytes: 0,
    };
    for (file, member) in files.iter().zip(members) {
        let action = match member {
            Member::Video(episodes) if chosen_video(&episodes) => select(episodes, missing),
            Member::Video(episodes)
                if episodes
                    .iter()
                    .any(|episode| duplicates.contains(episode.id.as_str())) =>
            {
                ambiguous(reasons::DUPLICATE_EPISODE)
            }
            Member::Video(_) => ignore(reasons::EPISODES_ALREADY_PRESENT),
            Member::Subtitle(episodes)
                if episodes
                    .iter()
                    .all(|episode| selected_episodes.contains(episode.id.as_str())) =>
            {
                select(episodes, missing)
            }
            Member::Subtitle(_) => ignore(reasons::NO_SELECTED_VIDEO),
            Member::Decided(action) => action,
        };
        plan.total_bytes += u128::from(file.size_bytes);
        if matches!(action, PackageFileAction::Select { .. }) {
            plan.selected_bytes += u128::from(file.size_bytes);
        }
        plan.files.push(PackageFileDecision {
            index: file.index,
            action,
        });
    }
    plan
}

fn ambiguous(reason: &'static str) -> PackageFileAction {
    PackageFileAction::Ambiguous { reason }
}

fn ignore(reason: &'static str) -> PackageFileAction {
    PackageFileAction::Ignore { reason }
}

fn select(episodes: Vec<&Episode>, missing: &HashSet<String>) -> PackageFileAction {
    let (missing_episode_ids, existing_episode_ids) = episodes
        .into_iter()
        .map(|episode| episode.id.clone())
        .partition(|id| missing.contains(id));
    PackageFileAction::Select {
        missing_episode_ids,
        existing_episode_ids,
    }
}

#[cfg(test)]
mod tests;
