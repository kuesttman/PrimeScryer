//! Match a package manifest to catalog episodes without touching the filesystem.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use scryer_domain::{
    AbsoluteScale, AnimeNumberingBridge, Episode, MediaFacet, ReleaseNumbering, Title,
};
use scryer_release_parser::{
    ParsedEpisodeReleaseType, PreparedReleaseTarget, ReleaseParseAnalysis, ReleaseParseCandidate,
};

use crate::anime_numbering::{
    FolderNumberingIndex, NumberingInput, NumberingResolution, resolve_numbering,
    title_admits_bridge, translate_release_numbering,
};
use crate::error_reasons::package_selection as reasons;
use crate::import::workflow::{
    PackDirectoryKind, PlannedMemberDraft, catalog_episode_number, catalog_episode_season,
    is_sample_named_file, member_names_different_title, nearest_explicit_season_ancestor,
    pack_directory_kind, pack_member_episode_identity, parse_import_release_for_title,
    parsed_absolute_numbers, proven_pack_numbering,
};
use crate::{AppError, AppResult, ParsedSpecialKind, build_release_parse_context_for_title};

pub use scryer_plugin_sdk::PluginPrimeDownloadFile as DownloadClientFile;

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
    /// Missing episodes with no selected video, sorted by ID.
    pub uncovered_missing_episode_ids: Vec<String>,
}

/// Release numbering evidence available before payload transfer.
#[derive(Clone, Copy, Default)]
pub struct PackageRelease<'a> {
    pub name: &'a str,
    pub declared_season: Option<u32>,
    pub anime_numbering_bridge: Option<&'a AnimeNumberingBridge>,
    pub reference_date: Option<chrono::NaiveDate>,
}

pub fn unsupported_download_file_selection() -> AppError {
    AppError::validation_refused(
        reasons::UNSUPPORTED,
        "this download client does not support the required file selection operation",
    )
}

pub(crate) fn safe_relative_path(path: &str) -> bool {
    path.len() <= 4096
        && !path.contains('\\')
        && !path.chars().any(char::is_control)
        && path.split('/').all(|part| {
            !matches!(part, "" | "." | "..")
                && !matches!(part.as_bytes(), [letter, b':', ..] if letter.is_ascii_alphabetic())
        })
}

fn is_padding_file(file: &DownloadClientFile) -> bool {
    file.relative_path
        .rsplit_once('/')
        .is_some_and(|(parents, name)| {
            parents.rsplit('/').next() == Some(".pad")
                && name.bytes().all(|byte| byte.is_ascii_digit())
                && name.parse::<u64>() == Ok(file.size_bytes)
        })
}

pub fn validate_file_manifest(files: &[DownloadClientFile]) -> AppResult<()> {
    let mut indices = HashSet::with_capacity(files.len());
    let mut paths = HashSet::with_capacity(files.len());
    if files.is_empty()
        || files.iter().any(|file| {
            !safe_relative_path(&file.relative_path)
                || !(0.0..=1.0).contains(&file.progress)
                || !indices.insert(file.index)
                || (!is_padding_file(file) && !paths.insert(file.relative_path.as_str()))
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
    validate_file_manifest(files)?;
    let mut remaining: HashSet<u32> = selected_indices.iter().copied().collect();
    if files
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
    ) -> Option<PlannedMemberDraft<&'a Episode>> {
        let absolutes = parsed_absolute_numbers(identity);
        if let Some(season) = identity.season {
            if folder_season.is_some_and(|folder| folder != season) {
                return None;
            }
            let seasonal = self.lookup(Some(season), &identity.episode_numbers)?;
            // Companion absolutes may cover only part of a proven seasonal range.
            // They must all agree on the same catalog scale.
            let agrees_on_scale = |scale: AbsoluteScale| {
                let mut counts = HashMap::new();
                for number in seasonal
                    .iter()
                    .filter_map(|episode| scale.episode_absolute(episode))
                {
                    *counts.entry(number).or_insert(0) += 1;
                }
                absolutes
                    .iter()
                    .all(|number| counts.remove(number) == Some(1))
            };
            return (absolutes.is_empty()
                || agrees_on_scale(AbsoluteScale::Raw)
                || agrees_on_scale(AbsoluteScale::Contiguous))
            .then_some(PlannedMemberDraft::Resolved(seasonal));
        }
        if !identity.special_absolute_episode_numbers.is_empty() {
            return self
                .lookup(Some(0), &identity.special_absolute_episode_numbers)
                .map(PlannedMemberDraft::Resolved);
        }

        let absolute = self.lookup(None, &absolutes);
        let Some(season) = folder_season else {
            return absolute
                .filter(|_| is_anime)
                .map(PlannedMemberDraft::Resolved);
        };
        Some(Self::bare_numbering(
            season,
            self.lookup(Some(season), &absolutes),
            absolute,
        ))
    }

    fn bare_numbering(
        season: u32,
        local: Option<Vec<&'a Episode>>,
        absolute: Option<Vec<&'a Episode>>,
    ) -> PlannedMemberDraft<&'a Episode> {
        let absolute = absolute.filter(|episodes| {
            episodes
                .iter()
                .all(|episode| catalog_episode_season(episode) == Some(season))
        });
        if let (Some(local), Some(absolute)) = (&local, &absolute)
            && local
                .iter()
                .map(|episode| &episode.id)
                .eq(absolute.iter().map(|episode| &episode.id))
        {
            return PlannedMemberDraft::Resolved(local.clone());
        }
        PlannedMemberDraft::AmbiguousNumbering {
            season,
            season_local: local,
            absolute,
        }
    }
}

enum Member<'a> {
    Video(Vec<&'a Episode>),
    Subtitle(Vec<&'a Episode>),
    Decided(PackageFileAction),
}

struct PackageScope {
    written_season: Option<u32>,
    translated_season: Option<u32>,
    exact_episode_ids: Option<HashSet<String>>,
}

impl PackageScope {
    fn resolve(
        release: PackageRelease<'_>,
        title: &Title,
        episodes: &[Episode],
        catalog: &EpisodeIndex<'_>,
    ) -> Option<Self> {
        let mut parsed = parse_import_release_for_title(release.name, title);
        if parsed
            .parse_hints
            .iter()
            .any(|hint| hint == "identity:unresolved_pack_scope")
        {
            return None;
        }
        let identity = parsed.episode.as_ref();
        let written_season = release.declared_season.or_else(|| {
            let identity = identity?;
            identity.season.filter(|season| {
                identity
                    .season_numbers
                    .iter()
                    .all(|number| number == season)
            })
        });
        if let Some(season) = written_season
            && identity.is_some_and(|identity| {
                identity.is_season_extra
                    || identity.season.is_some_and(|number| number != season)
                    || identity
                        .season_numbers
                        .iter()
                        .any(|number| *number != season)
            })
        {
            return None;
        }
        let (translated_season, exact_episode_ids) = match translate_release_numbering(
            release.anime_numbering_bridge,
            title,
            episodes,
            &mut parsed,
            release.reference_date,
        ) {
            NumberingResolution::Resolved(candidate) => (
                Some(candidate.season),
                Some(candidate.episode_ids.into_iter().collect()),
            ),
            NumberingResolution::Unchanged => {
                if member_names_different_title(title, Path::new(""), Path::new(""), &parsed) {
                    return None;
                }
                let exact = if let (Some(season), Some(identity)) =
                    (written_season, parsed.episode.as_ref())
                    && identity.episode_numbers.len() > 1
                    && parsed_absolute_numbers(identity).is_empty()
                {
                    Some(
                        catalog
                            .lookup(Some(season), &identity.episode_numbers)?
                            .into_iter()
                            .map(|episode| episode.id.clone())
                            .collect(),
                    )
                } else {
                    None
                };
                (None, exact)
            }
            NumberingResolution::Ambiguous(_) | NumberingResolution::UnresolvedPack => return None,
        };
        Some(Self {
            written_season,
            translated_season,
            exact_episode_ids,
        })
    }

    fn contains(&self, episodes: &[&Episode]) -> bool {
        self.exact_episode_ids
            .as_ref()
            .is_none_or(|ids| episodes.iter().all(|episode| ids.contains(&episode.id)))
    }
}

struct PackageMatcher<'a, 'r> {
    title: &'a Title,
    episodes: &'a [Episode],
    catalog: EpisodeIndex<'a>,
    target: PreparedReleaseTarget,
    scope: Option<PackageScope>,
    root: &'r Path,
    bridge: Option<(&'a AnimeNumberingBridge, FolderNumberingIndex<'a>)>,
    reference_date: Option<chrono::NaiveDate>,
}

type ParsedMember<'a> = Result<(bool, PlannedMemberDraft<&'a Episode>), PackageFileAction>;

fn agrees_on_seasonal_range(analysis: &ReleaseParseAnalysis, best: &ReleaseParseCandidate) -> bool {
    let Some(episode) = best.projected.episode.as_ref() else {
        return false;
    };
    let is_range = |release_type| {
        matches!(
            release_type,
            ParsedEpisodeReleaseType::RangePack | ParsedEpisodeReleaseType::MultiEpisode
        )
    };
    // S01E01-E02 can have both a range and a multi-episode reading. Only
    // disregard the format difference when every reading proves the same identity.
    episode
        .season
        .is_some_and(|season| episode.season_numbers == [season])
        && episode.episode_numbers.len() > 1
        && is_range(episode.release_type)
        && analysis.candidates.len() > 1
        && analysis.candidates.iter().all(|candidate| {
            let Some(other) = candidate.projected.episode.as_ref() else {
                return false;
            };
            candidate.projected.normalized_title == best.projected.normalized_title
                && candidate.projected.year == best.projected.year
                && is_range(other.release_type)
                && *episode
                    == crate::ParsedEpisodeMetadata {
                        release_type: episode.release_type,
                        is_split_episode: episode.is_split_episode,
                        raw: episode.raw.clone(),
                        ..other.clone()
                    }
        })
}

impl<'a> PackageMatcher<'a, '_> {
    fn classify(&self, file: &DownloadClientFile) -> ParsedMember<'a> {
        let unresolved = || ambiguous(reasons::UNRESOLVED_EPISODE);
        if !safe_relative_path(&file.relative_path) {
            return Err(ambiguous(reasons::INVALID_MANIFEST));
        }
        let path = Path::new(&file.relative_path);
        let subtitle = scryer_domain::is_subtitle_file(path);
        if !subtitle && !scryer_domain::is_standalone_video_file(path) {
            return Err(ignore(reasons::NON_MEDIA_FILE));
        }
        let auxiliary = ignore(reasons::AUXILIARY_FILE);
        let relative_path = path.strip_prefix(self.root).unwrap_or(path);
        let directory = pack_directory_kind(relative_path);
        if is_sample_named_file(path) || directory == PackDirectoryKind::Auxiliary {
            return Err(auxiliary);
        }

        // Keep the extension for parsing sidecar language suffixes.
        let name = if subtitle {
            path.file_name()
        } else {
            path.file_stem()
        };
        let name = name.and_then(|name| name.to_str()).ok_or_else(unresolved)?;
        let analysis = self.target.analyze(name);
        let best = analysis.best_candidate();
        if directory == PackDirectoryKind::Specials
            && !(best
                .and_then(|candidate| candidate.projected.episode.as_ref())
                .is_some_and(|identity| {
                    identity.season == Some(0) && !identity.episode_numbers.is_empty()
                })
                && analysis.tokens.iter().any(|token| {
                    token.normalized == "S00"
                        || token.normalized.strip_prefix("S00E").is_some_and(|suffix| {
                            suffix.starts_with(|ch: char| ch.is_ascii_digit())
                        })
                }))
        {
            return Err(auxiliary);
        }
        let best = best.ok_or_else(unresolved)?;
        let parsed = &best.projected;
        if parsed.episode.as_ref().is_some_and(|identity| {
            identity.is_season_extra
                || matches!(
                    identity.special_kind,
                    Some(
                        ParsedSpecialKind::Ncop
                            | ParsedSpecialKind::Nced
                            | ParsedSpecialKind::Extra
                    )
                )
        }) {
            return Err(auxiliary);
        }
        if (analysis.is_ambiguous && !agrees_on_seasonal_range(&analysis, best))
            || member_names_different_title(self.title, self.root, path, parsed)
        {
            return Err(unresolved());
        }
        let identity =
            pack_member_episode_identity(self.title, path, parsed, false).ok_or_else(unresolved)?;
        let scope = self.scope.as_ref().ok_or_else(unresolved)?;
        let folder_season =
            nearest_explicit_season_ancestor(Path::new(""), path).map_err(|()| unresolved())?;
        let season = folder_season.or(scope.written_season);
        if scope
            .written_season
            .zip(folder_season)
            .is_some_and(|(a, b)| a != b)
            || identity.season.zip(season).is_some_and(|(a, b)| a != b)
        {
            return Err(unresolved());
        }

        let draft = match self.bridge_reading(parsed, &identity) {
            Ok(Some(episodes)) => PlannedMemberDraft::Resolved(episodes),
            Ok(None) => {
                if let (Some(catalog_season), Some(written_season)) =
                    (scope.translated_season, season)
                    && identity.season.is_none()
                {
                    // A translated pack may number its files within the cour
                    // or absolutely. Let the same pack proof choose the lane.
                    let numbers = parsed_absolute_numbers(&identity);
                    let local_identity = crate::ParsedEpisodeMetadata {
                        season: Some(written_season),
                        season_numbers: vec![written_season],
                        episode_numbers: numbers.clone(),
                        absolute_episode: None,
                        absolute_episode_numbers: Vec::new(),
                        ..identity
                    };
                    let local = self
                        .bridge_reading(parsed, &local_identity)
                        .map_err(|()| unresolved())?;
                    EpisodeIndex::bare_numbering(
                        catalog_season,
                        local,
                        self.catalog.lookup(None, &numbers),
                    )
                } else if scope.translated_season.is_some() {
                    return Err(unresolved());
                } else {
                    self.catalog
                        .resolve(&identity, season, self.title.facet == MediaFacet::Anime)
                        .ok_or_else(unresolved)?
                }
            }
            Err(()) => return Err(unresolved()),
        };
        let draft = match draft {
            PlannedMemberDraft::Resolved(episodes) if scope.contains(&episodes) => {
                PlannedMemberDraft::Resolved(episodes)
            }
            PlannedMemberDraft::AmbiguousNumbering {
                season,
                season_local,
                absolute,
            } => PlannedMemberDraft::AmbiguousNumbering {
                season,
                season_local: season_local.filter(|episodes| scope.contains(episodes)),
                absolute: absolute.filter(|episodes| scope.contains(episodes)),
            },
            _ => return Err(unresolved()),
        };
        Ok((subtitle, draft))
    }

    fn bridge_reading(
        &self,
        parsed: &crate::ParsedReleaseMetadata,
        identity: &crate::ParsedEpisodeMetadata,
    ) -> Result<Option<Vec<&'a Episode>>, ()> {
        let Some((bridge, index)) = &self.bridge else {
            return Ok(None);
        };
        let variants = if parsed.normalized_title_variants.is_empty() {
            std::slice::from_ref(&parsed.normalized_title)
        } else {
            &parsed.normalized_title_variants
        };
        let resolution = resolve_numbering(&NumberingInput {
            bridge,
            title: self.title,
            episodes: self.episodes,
            folder_index: Some(index),
            parsed: identity,
            release_text: Some(&parsed.raw_title),
            parsed_title_variants: variants,
            reference_date: self.reference_date,
            forced_alternate_numbering: ReleaseNumbering::from_title_tags(&self.title.tags)
                .forced_season_type()
                .is_some(),
            catalog_map: None,
        });
        if index.take_invalid_target() {
            return Err(());
        }
        match resolution {
            NumberingResolution::Resolved(candidate) => {
                let episodes = self
                    .catalog
                    .lookup(Some(candidate.season), &candidate.episode_numbers)
                    .ok_or(())?;
                episodes
                    .iter()
                    .map(|episode| &episode.id)
                    .eq(candidate.episode_ids.iter())
                    .then_some(Some(episodes))
                    .ok_or(())
            }
            NumberingResolution::Unchanged => Ok(None),
            NumberingResolution::Ambiguous(_) | NumberingResolution::UnresolvedPack => Err(()),
        }
    }
}

fn common_package_root(files: &[DownloadClientFile]) -> &Path {
    let mut paths = files.iter().filter(|file| !is_padding_file(file));
    if let Some((first, _)) = paths
        .next()
        .and_then(|file| file.relative_path.split_once('/'))
        && paths.all(|file| {
            file.relative_path
                .split_once('/')
                .is_some_and(|(root, _)| root == first)
        })
    {
        Path::new(first)
    } else {
        Path::new("")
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
    release: PackageRelease<'_>,
) -> PackageSelection {
    let scale = AbsoluteScale::for_catalog(episodes);
    let mut context = build_release_parse_context_for_title(title, episodes, None);
    for (hint, episode) in context.episodes.iter_mut().zip(episodes) {
        hint.absolute_number = scale.episode_absolute(episode);
    }
    let catalog = EpisodeIndex::new(episodes, scale);
    let scope = PackageScope::resolve(release, title, episodes, &catalog);
    let bridge = release
        .anime_numbering_bridge
        .filter(|bridge| title_admits_bridge(title, bridge))
        .map(|bridge| (bridge, FolderNumberingIndex::new(title, episodes, bridge)));
    let matcher = PackageMatcher {
        title,
        episodes,
        target: PreparedReleaseTarget::new(&context),
        catalog,
        scope,
        root: common_package_root(files),
        bridge,
        reference_date: release.reference_date,
    };
    let parsed: Vec<_> = files.iter().map(|file| matcher.classify(file)).collect();
    let lanes = proven_pack_numbering(
        parsed.iter().filter_map(|member| match member {
            Ok((false, draft)) => Some(draft),
            _ => None,
        }),
        episodes,
        matcher
            .scope
            .as_ref()
            .and_then(|scope| scope.exact_episode_ids.as_ref()),
        false,
    );
    let members: Vec<_> = parsed
        .into_iter()
        .map(|member| {
            let (subtitle, draft) = match member {
                Ok(member) => member,
                Err(action) => return Member::Decided(action),
            };
            let episodes = match draft {
                PlannedMemberDraft::Resolved(episodes) => Some(episodes),
                PlannedMemberDraft::AmbiguousNumbering {
                    season,
                    season_local,
                    absolute,
                } => {
                    match lanes.get(&season) {
                        Some(true) => season_local,
                        Some(false) => absolute,
                        // An explicit video did not need a lane. Its sidecar may
                        // still have exactly one catalog reading of its own.
                        None if subtitle => match (season_local, absolute) {
                            (Some(episodes), None) | (None, Some(episodes)) => Some(episodes),
                            _ => None,
                        },
                        None => None,
                    }
                }
                _ => None,
            };
            match episodes {
                Some(episodes) if subtitle => Member::Subtitle(episodes),
                Some(episodes) => Member::Video(episodes),
                None => Member::Decided(ambiguous(reasons::UNRESOLVED_EPISODE)),
            }
        })
        .collect();
    let mut seen = HashSet::new();
    let mut duplicates = HashSet::new();
    for member in &members {
        if let Member::Video(episodes) = member {
            for episode in episodes {
                if missing.contains(&episode.id) && !seen.insert(episode.id.as_str()) {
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

    let mut uncovered_missing_episode_ids: Vec<_> = missing
        .iter()
        .filter(|id| !selected_episodes.contains(id.as_str()))
        .cloned()
        .collect();
    uncovered_missing_episode_ids.sort_unstable();

    let mut plan = PackageSelection {
        files: Vec::with_capacity(files.len()),
        selected_bytes: 0,
        total_bytes: 0,
        uncovered_missing_episode_ids,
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
