use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

use scryer_domain::{Title, is_standalone_video_file};

use crate::catalog_sources::{
    AcceptedTarget, CATALOG_COMPARE_V3, CompareOffer, LOCAL_FACTS_BATCH_MAX, LocalFacts,
    LocalFactsRequest, LocalTitle, LocalTitleKind, MatchVerdict, OfferKind, Possession, compare,
};
use crate::quality::release_parser::{neutral_release_analysis, project_analysis};
use crate::release_parser::{
    ParseDisposition, ParsedEpisodeMetadata, ParsedEpisodeReleaseType, ParsedReleaseMetadata,
    ReleaseParseAnalysis,
};

use super::*;

pub(super) struct NameFacts {
    parsed: ParsedReleaseMetadata,
    form: String,
    pub(super) season: Option<u32>,
    episode: Option<u32>,
    additional_episodes: Vec<u32>,
    pub(super) unsupported: bool,
}

pub(super) fn parse_name(name: &str) -> Result<NameFacts, &'static str> {
    if !is_standalone_video_file(Path::new(name)) {
        return Err(refusal::NOT_VIDEO);
    }
    let analysis = neutral_release_analysis(name);
    let parsed = project_analysis(name, &analysis);
    let form = scryer_domain::title_spelling::title_lookup_form(&parsed.normalized_title);
    if form.is_empty() {
        return Err(refusal::IDENTITY_UNCERTAIN);
    }
    // A literal same-season span can prove an archive survivor, but cannot
    // enter the single-episode publication path.
    let mut additional_episodes = Vec::new();
    let (season, episode, unsupported) = match &parsed.episode {
        None => (None, None, false),
        Some(ep) => match (ep.season, ep.episode_numbers.as_slice()) {
            (Some(season), [first, rest @ ..])
                if *first > 0
                    && rest.iter().all(|number| *number > 0)
                    && (!ep.is_split_episode || !rest.is_empty())
                    && !ep.is_multi_season
                    && !ep.is_season_extra
                    && !ep.full_season
                    && !ep.is_series_pack
                    && !ep.is_partial_season
                    && ep.air_date.is_none()
                    && ep.special_absolute_episode_numbers.is_empty()
                    && (rest.is_empty()
                        || (rest.len() < MAX_SPAN_EPISODES
                            && ep.season_part.is_none()
                            && (parsed.disposition == ParseDisposition::Parsed
                                || readings_name_the_same_episodes(&analysis)))) =>
            {
                additional_episodes.extend_from_slice(rest);
                (Some(season), Some(*first), !rest.is_empty())
            }
            _ => (ep.season, None, true),
        },
    };
    let unsupported = unsupported || parsed.disposition != ParseDisposition::Parsed;
    Ok(NameFacts {
        parsed,
        form,
        season,
        episode,
        additional_episodes,
        unsupported,
    })
}

/// Files hold a few episodes; `S10E19-720` is a misread name, not a span.
const MAX_SPAN_EPISODES: usize = 10;

/// The parser calls a reading ambiguous when a rival scores this close.
const RIVAL_MARGIN: i32 = 8;

/// `S10E19-20` always has two close readings, a multi-episode file and a range
/// pack, so the parser reports it as ambiguous. When every close reading has the
/// same title, year, season and episodes, that label is the only doubt left. The
/// label also shapes `raw`, which each reading spells its own way.
fn readings_name_the_same_episodes(analysis: &ReleaseParseAnalysis) -> bool {
    let Some(best) = analysis.best_candidate() else {
        return false;
    };
    let episodes = |parsed: &ParsedReleaseMetadata| {
        parsed
            .episode
            .as_ref()
            .map(|episode| ParsedEpisodeMetadata {
                release_type: ParsedEpisodeReleaseType::default(),
                is_split_episode: false,
                raw: None,
                ..episode.clone()
            })
    };
    let expected = episodes(&best.projected);
    expected.is_some()
        && analysis
            .candidates
            .iter()
            .filter(|rival| best.raw_score.saturating_sub(rival.raw_score) < RIVAL_MARGIN)
            .all(|rival| {
                rival.projected.normalized_title == best.projected.normalized_title
                    && rival.projected.year == best.projected.year
                    && episodes(&rival.projected) == expected
            })
}

impl NameFacts {
    fn explicit_lookup(&self) -> Option<(String, String)> {
        let [id] = self.parsed.external_ids.as_slice() else {
            return None;
        };
        let source = id.source.as_str();
        if (source == "imdb" && self.episode.is_none()) || source == "anidb_episode" {
            return None;
        }
        Some((source.to_owned(), id.value.clone()))
    }

    fn can_match_catalog(&self, season_override: Option<u32>) -> bool {
        !self.unsupported
            || (!self.additional_episodes.is_empty()
                && season_override.is_none_or(|season| self.season == Some(season)))
    }

    fn offer(&self) -> CompareOffer<'_> {
        CompareOffer {
            kind: if self.episode.is_some() {
                OfferKind::Episode
            } else {
                OfferKind::Movie
            },
            title_normalized: &self.form,
            year: self.parsed.year.map(i64::from),
            season_number: self.season.map(i64::from),
            episode_number: self.episode.map(i64::from),
            tvg_id: self.parsed.imdb_id.as_deref(),
            resolution: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ByteComparison {
    Identical,
    Different,
    Conflict,
    Unknown,
}

pub(in crate::intake) fn valid_md5(value: &str) -> bool {
    value.len() == 32 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn compare_bytes(
    left_md5: Option<&str>,
    left_size: Option<i64>,
    right_md5: Option<&str>,
    right_size: Option<i64>,
) -> ByteComparison {
    let (Some(left), Some(right)) = (
        left_size.filter(|size| *size > 0),
        right_size.filter(|size| *size > 0),
    ) else {
        return ByteComparison::Unknown;
    };
    let same = left_md5
        .filter(|md5| valid_md5(md5))
        .zip(right_md5.filter(|md5| valid_md5(md5)))
        .map(|(a, b)| a.eq_ignore_ascii_case(b));
    match (same, left == right) {
        (Some(true), true) => ByteComparison::Identical,
        (Some(true), false) => ByteComparison::Conflict,
        (Some(false), _) | (None, false) => ByteComparison::Different,
        (None, true) => ByteComparison::Unknown,
    }
}

pub(super) async fn classify_page(
    app: &AppUseCase,
    planner: &Identification,
    work: &PlanWork,
    disabled: &[MediaFacet],
    files: Vec<ObservedFile>,
) -> AppResult<Vec<PlannedItem>> {
    if files.is_empty() {
        return Ok(Vec::new());
    }
    let season = work.resolution.season;
    let inputs = tokio::task::spawn_blocking(move || {
        files
            .into_iter()
            .map(|file| {
                let name = parse_name(&file.name).map(|mut name| {
                    if name.episode.is_some() && name.additional_episodes.is_empty() {
                        name.season = season.or(name.season);
                    }
                    name
                });
                (file, name)
            })
            .collect::<Vec<_>>()
    })
    .await
    .map_err(super::super::worker_failed)?;

    let catalog_name = |name: &NameFacts| name.can_match_catalog(season);
    let names: Vec<_> = inputs
        .iter()
        .filter_map(|(_, name)| name.as_ref().ok().filter(|name| catalog_name(name)))
        .collect();
    let external_keys = if work.resolution.title_id.is_none() && !work.resolution.keep {
        names
            .iter()
            .filter_map(|name| name.explicit_lookup())
            .collect::<BTreeSet<_>>()
    } else {
        BTreeSet::new()
    };
    let mut external = HashMap::new();
    if !external_keys.is_empty() {
        let keys: Vec<_> = external_keys.into_iter().collect();
        let candidates = app
            .services
            .catalog
            .titles
            .find_titles_by_external_ids_batch(&keys)
            .await?;
        external.extend(keys.into_iter().zip(candidates));
    }
    let explicit = |name: &NameFacts| name.explicit_lookup().and_then(|key| external.get(&key));
    let requests: Vec<_> = names
        .iter()
        .map(|name| {
            let external_id = explicit(name).and_then(|titles| match titles.as_slice() {
                [title] => Some(title.id.as_str()),
                _ => None,
            });
            LocalFactsRequest {
                offer: name.offer(),
                accepted: work
                    .resolution
                    .title_id
                    .as_deref()
                    .or(external_id)
                    .map(|title_id| AcceptedTarget {
                        title_id,
                        episode_id: None,
                    }),
            }
        })
        .collect();
    let facts = if requests.is_empty() || work.resolution.keep {
        Vec::new()
    } else {
        planner
            .catalog
            .collect(&requests)
            .await
            .map_err(|err| AppError::Repository(err.to_string()))?
    };
    let mut facts = facts.iter();
    let resolved: Vec<_> = inputs
        .iter()
        .map(|(_, name)| {
            name.as_ref()
                .ok()
                .filter(|name| catalog_name(name))
                .map(|name| {
                    let Some(facts) = facts.next() else {
                        return Choice::Uncertain;
                    };
                    choose_title(
                        name,
                        facts,
                        work.resolution.title_id.as_deref(),
                        explicit(name).map(Vec::as_slice),
                    )
                })
        })
        .collect();

    let ids: Vec<_> = resolved
        .iter()
        .filter_map(|choice| match choice {
            Some(Choice::Match(title)) => Some(title.title_id.clone()),
            _ => None,
        })
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let (titles, naming_choices) = if ids.is_empty() {
        (Vec::new(), HashMap::new())
    } else {
        tokio::try_join!(
            app.services.catalog.titles.get_by_ids(&ids),
            app.load_title_naming_names(&ids)
        )?
    };
    let titles: HashMap<_, _> = titles
        .into_iter()
        .map(|title| (title.id.clone(), title))
        .collect();

    // Resolve each distinct remaining episode once for the page. A numbering
    // bridge or an ambiguous literal episode cannot prove coverage.
    let mut by_episode = BTreeMap::new();
    for ((file, name), choice) in inputs.iter().zip(&resolved) {
        let (Ok(name), Some(Choice::Match(hit))) = (name, choice) else {
            continue;
        };
        if name.additional_episodes.is_empty()
            || file.fingerprint().is_none()
            || literal_episode(hit, name).is_none()
        {
            continue;
        }
        let Some(title) = titles.get(&hit.title_id) else {
            continue;
        };
        if route_for(work, name, Some(title), disabled).is_err() {
            continue;
        }
        let title_id = hit.title_id.as_str();
        for &number in &name.additional_episodes {
            let key = (title_id, name.season, number);
            by_episode.entry(key).or_insert_with(|| LocalFactsRequest {
                offer: CompareOffer {
                    episode_number: Some(i64::from(number)),
                    ..name.offer()
                },
                accepted: Some(AcceptedTarget {
                    title_id,
                    episode_id: None,
                }),
            });
        }
    }
    let (keys, requests): (Vec<_>, Vec<_>) = by_episode.into_iter().unzip();
    let mut additional_ids = HashMap::new();
    for (keys, requests) in keys
        .chunks(LOCAL_FACTS_BATCH_MAX)
        .zip(requests.chunks(LOCAL_FACTS_BATCH_MAX))
    {
        let episodes = planner
            .catalog
            .collect(requests)
            .await
            .map_err(|err| AppError::Repository(err.to_string()))?;
        for (&key, facts) in keys.iter().zip(episodes) {
            let (title_id, season, number) = key;
            if let Some(episode) = facts
                .titles()
                .iter()
                .find(|title| title.title_id == title_id)
                .and_then(|title| {
                    literal_episode_number(title, season.map(i64::from), Some(i64::from(number)))
                })
            {
                additional_ids.insert(key, episode.episode_id.clone());
            }
        }
    }

    let targets: Vec<_> = inputs
        .iter()
        .zip(&resolved)
        .filter_map(|((file, name), choice)| {
            let Some(Choice::Match(hit)) = choice else {
                return None;
            };
            let name = name.as_ref().ok()?;
            let title = titles.get(&hit.title_id)?;
            route_for(work, name, Some(title), disabled).ok()?;
            let episode_id = literal_episode(hit, name).map(|episode| episode.episode_id.clone());
            let mut additional_episode_ids: Vec<_> = name
                .additional_episodes
                .iter()
                .map(|&number| {
                    additional_ids
                        .get(&(hit.title_id.as_str(), name.season, number))
                        .cloned()
                })
                .collect::<Option<_>>()?;
            additional_episode_ids.sort_unstable();
            additional_episode_ids.dedup();
            if additional_episode_ids.len() != name.additional_episodes.len()
                || additional_episode_ids
                    .iter()
                    .any(|id| Some(id) == episode_id.as_ref())
            {
                return None;
            }
            Some(CatalogTarget {
                sequence: file.sequence,
                title_id: hit.title_id.clone(),
                season: name.season,
                episode_id,
                size: file.fingerprint().map(|(_, size)| size),
                additional_episode_ids,
            })
        })
        .collect();
    let mut target_facts: HashMap<_, _> = planner
        .store
        .catalog_targets(&targets)
        .await?
        .into_iter()
        .map(|facts| (facts.sequence, facts))
        .collect();

    Ok(inputs
        .into_iter()
        .zip(resolved)
        .map(|((file, name), choice)| {
            let target = target_facts.remove(&file.sequence);
            let mut item = initial_item(work, file, name.as_ref().ok());
            if work.resolution.keep {
                return item.keep(refusal::GROUP_KEPT);
            }
            let name = match name {
                Ok(name) => name,
                Err(reason) => return item.keep(reason),
            };
            if !name.additional_episodes.is_empty() {
                let (Some(Choice::Match(hit)), Some(archive)) =
                    (choice, target.and_then(|facts| facts.archive_pairs))
                else {
                    return item.keep(refusal::IDENTITY_UNCERTAIN);
                };
                let Some(title) = titles.get(&hit.title_id) else {
                    return item.keep(refusal::IDENTITY_UNCERTAIN);
                };
                assign_title(work, &mut item, title);
                return item.keep_for_catalog_archive(Some(archive));
            }
            let title = match choice {
                Some(Choice::Match(hit)) => {
                    let Some(title) = titles.get(&hit.title_id) else {
                        return item.keep(refusal::IDENTITY_UNCERTAIN);
                    };
                    if let Err(reason) = route_for(work, &name, Some(title), disabled) {
                        return item.keep(reason);
                    }
                    if hit.episodes.len() > 1
                        || hit.episodes.iter().any(|ep| ep.release_numbers.is_some())
                    {
                        return item.keep(refusal::IDENTITY_UNCERTAIN);
                    }
                    let episode = literal_episode(hit, &name);
                    let possession = episode.map(|ep| ep.possession).unwrap_or(hit.possession);
                    if target.as_ref().is_none_or(|facts| {
                        (episode.is_some() && !facts.episode_still_exists)
                            || (matches!(possession, Possession::Linked { .. })
                                && facts.pair.is_none()
                                && !facts.multiple_files)
                    }) {
                        return item.keep(refusal::IDENTITY_UNCERTAIN);
                    }

                    assign_title(work, &mut item, title);
                    item.details.episode_id = episode.map(|ep| ep.episode_id.clone());
                    Some(title)
                }
                Some(Choice::New) => None,
                _ => return item.keep(refusal::IDENTITY_UNCERTAIN),
            };
            if let Some(pair) = target.as_ref().and_then(|facts| facts.pair.as_ref()) {
                item.details.pair = Some(ExistingPair {
                    media_file_id: Some(pair.id.clone()),
                    drive_file_id: None,
                    path: pair.path.clone(),
                });
            }
            let route = match route_for(work, &name, title, disabled) {
                Ok(route) => route,
                Err(code) => return item.keep(code),
            };
            if name.season == Some(0) && item.details.episode_id.is_none() {
                return item.keep(refusal::IDENTITY_UNCERTAIN);
            }
            if item.file.fingerprint().is_none() {
                return item.keep(refusal::EVIDENCE_MISSING);
            }
            let (decision, reason) = if title.is_none() {
                (PlanDecision::NewTitle, refusal::PLAN_NEW_TITLE)
            } else if name.season.is_some()
                && target.as_ref().is_some_and(|facts| !facts.season_exists)
                && item.details.episode_id.is_none()
            {
                (PlanDecision::NewSeason, refusal::PLAN_NEW_SEASON)
            } else {
                (PlanDecision::NewEpisode, refusal::PLAN_NEW_EPISODE)
            };

            let provisional;
            let naming_title = match title {
                Some(title) => title,
                None => {
                    provisional = provisional_title(&name, route.selection.kind.facet());
                    &provisional
                }
            };
            let naming = crate::library::naming_names::intake_naming_title(
                naming_title,
                naming_choices.get(&naming_title.id).cloned(),
            );
            let extension = Path::new(&item.file.name)
                .extension()
                .and_then(|ext| ext.to_str())
                .unwrap_or("");
            let Some((relative_path, filename)) = route.naming.render(
                &naming,
                &route.root_path,
                &name.parsed,
                extension,
                name.season.zip(name.episode),
                target.as_ref().map(|facts| &facts.naming),
            ) else {
                return item.keep(refusal::PLAN_DESTINATION_CONFLICT);
            };
            let dest = PlanDestination {
                library_id: route.selection.library_id.clone(),
                root_id: route.selection.root_id.clone(),
                drive_id: route.selection.drive_id.clone(),
                drive_folder_id: route.drive_folder_id.clone(),
                relative_path,
                name: filename,
            };
            let alternate = version_name(&dest.name, item.file.sequence);
            item.alternative = Some(PlanDestination {
                name: alternate,
                ..dest.clone()
            });
            item.details.destination = Some(dest);
            item.coverage_key = Some(coverage_key(
                title.map(|title| title.id.as_str()),
                &item.group.id,
                route.selection.kind,
                name.season,
                name.episode,
            ));
            item.decision = decision;
            item.reason = reason.into();
            if let Some(target) = target {
                if target.multiple_files {
                    return item.keep_for_catalog_archive(target.archive_pairs);
                }
                item.catalog_pair = target.pair;
            }
            item
        })
        .collect())
}

fn assign_title(work: &PlanWork, item: &mut PlannedItem, title: &Title) {
    item.details.title_id = Some(title.id.clone());
    item.details.title = Some(title.name.clone());
    item.details.year = title.year;
    if work.group.is_none() {
        item.group.id = group_key(("title", title.id.as_str()));
    }
    item.group.title_id = Some(title.id.clone());
    item.group.label = title.name.clone();
}

enum Choice<'a> {
    Match(&'a LocalTitle),
    New,
    Uncertain,
}

fn choose_title<'a>(
    name: &NameFacts,
    facts: &'a LocalFacts,
    manual: Option<&str>,
    external: Option<&[Title]>,
) -> Choice<'a> {
    let kind = if name.episode.is_some() {
        LocalTitleKind::Series
    } else {
        LocalTitleKind::Movie
    };
    let same_year = |title: &LocalTitle| {
        name.parsed
            .year
            .map(i64::from)
            .is_some_and(|year| title.year == Some(year))
    };
    if let Some(id) = manual {
        return facts
            .titles()
            .iter()
            .find(|title| title.title_id == id && title.kind == kind)
            .map_or(Choice::Uncertain, Choice::Match);
    }
    if let Some(candidates) = external {
        return match candidates {
            [candidate] => facts
                .titles()
                .iter()
                .find(|title| {
                    title.title_id == candidate.id
                        && title.kind == kind
                        && title.under_form
                        && (name.parsed.year.is_none() || title.year.is_none() || same_year(title))
                        && !(kind == LocalTitleKind::Movie
                            && title.possession == Possession::Unknown)
                })
                .map_or(Choice::Uncertain, Choice::Match),
            [] if facts.titles_under_form() == 0
                && facts.titles().is_empty()
                && name.parsed.year.is_some() =>
            {
                Choice::New
            }
            _ => Choice::Uncertain,
        };
    }
    if name.parsed.external_ids.len() > 1
        || name
            .parsed
            .external_ids
            .iter()
            .any(|id| id.source.as_str() != "imdb")
        || (name.episode.is_some() && name.parsed.imdb_id.is_some())
    {
        return Choice::Uncertain;
    }
    let outcome = compare(&name.offer(), facts, None, &CATALOG_COMPARE_V3);
    if outcome.verdict == MatchVerdict::Uncertain && outcome.target_title_id.is_some() {
        return Choice::Uncertain;
    }
    if let Some(id) = outcome.target_title_id {
        if let Some(title) = facts
            .titles()
            .iter()
            .find(|title| title.title_id == id && title.kind == kind)
            && (same_year(title)
                || title.imdb == crate::catalog_sources::ImdbRelation::Same
                || (name.parsed.year.is_none() && literal_episode(title, name).is_some()))
        {
            return Choice::Match(title);
        }
        return Choice::Uncertain;
    }
    if let [title] = facts.titles()
        && facts.titles_under_form() == 1
        && name.episode.is_some()
        && title.kind == kind
        && same_year(title)
        && title.episodes.is_empty()
    {
        return Choice::Match(title);
    }
    if facts.titles().is_empty()
        && facts.titles_under_form() == 0
        && facts.titles_with_imdb() == 0
        && (name.parsed.year.is_some() || name.parsed.imdb_id.is_some())
    {
        return Choice::New;
    }
    Choice::Uncertain
}

fn literal_episode<'a>(
    title: &'a LocalTitle,
    name: &NameFacts,
) -> Option<&'a crate::catalog_sources::LocalEpisode> {
    literal_episode_number(
        title,
        name.season.map(i64::from),
        name.episode.map(i64::from),
    )
}

fn literal_episode_number(
    title: &LocalTitle,
    season: Option<i64>,
    number: Option<i64>,
) -> Option<&crate::catalog_sources::LocalEpisode> {
    let [episode] = title.episodes.as_slice() else {
        return None;
    };
    (episode.release_numbers.is_none()
        && Some(episode.season_number) == season
        && Some(episode.episode_number) == number)
        .then_some(episode)
}

fn route_for<'a>(
    work: &'a PlanWork,
    name: &NameFacts,
    title: Option<&Title>,
    disabled: &[MediaFacet],
) -> Result<&'a PlanRoute, &'static str> {
    let mut routes = work.routes.iter().filter(|route| {
        let selection = &route.selection;
        work.resolution
            .kind
            .is_none_or(|kind| kind == selection.kind)
            && match title {
                Some(title) => {
                    title.facet == selection.kind.facet()
                        && title.library_id == selection.library_id
                        && title.root_folder_id == selection.root_id
                }
                None => match selection.kind {
                    IntakeKind::Anime => true,
                    IntakeKind::Series | IntakeKind::Cartoon => name.episode.is_some(),
                    IntakeKind::Movie => name.episode.is_none(),
                },
            }
    });
    let route = routes.next().ok_or(refusal::PLAN_ROUTE)?;
    if title.is_none() && routes.next().is_some() {
        return Err(refusal::PLAN_KIND_REQUIRED);
    }
    if disabled.contains(&route.selection.kind.facet()) {
        return Err(refusal::PLAN_FACET_DISABLED);
    }
    if routes.any(|other| other.selection.drive_id != route.selection.drive_id) {
        return Err(refusal::PLAN_ROUTE);
    }
    Ok(route)
}

fn coverage_key(
    title_id: Option<&str>,
    group_id: &str,
    kind: IntakeKind,
    season: Option<u32>,
    episode: Option<u32>,
) -> String {
    match title_id {
        Some(id) => group_key(("title", id, season, episode)),
        None => group_key(("provisional", group_id, kind, season, episode)),
    }
}

fn initial_item(work: &PlanWork, file: ObservedFile, name: Option<&NameFacts>) -> PlannedItem {
    let label = name
        .map_or(&file.name, |name| &name.parsed.normalized_title)
        .clone();
    let details = PlanDetails {
        title: name.map(|name| name.parsed.normalized_title.clone()),
        year: name.and_then(|name| name.parsed.year),
        season: name.and_then(|name| name.season),
        episode: name
            .filter(|name| name.additional_episodes.is_empty())
            .and_then(|name| name.episode),
        ..PlanDetails::default()
    };
    let group = work.group.clone().unwrap_or_else(|| PlanGroup {
        id: name.map_or_else(
            || group_key(("file", &file.drive_file_id)),
            |name| {
                if let [external] = name.parsed.external_ids.as_slice() {
                    group_key((
                        "external",
                        external.source.as_str(),
                        &external.value,
                        name.parsed.episode.is_some(),
                    ))
                } else if let Some(imdb) = &name.parsed.imdb_id {
                    group_key(("imdb", imdb, name.parsed.episode.is_some()))
                } else {
                    group_key((
                        "name",
                        &name.form,
                        name.parsed.year,
                        name.parsed.episode.is_some(),
                    ))
                }
            },
        ),
        sequence: file.sequence,
        label,
        title_id: None,
        version: work.version,
    });
    PlannedItem {
        file,
        group,
        decision: PlanDecision::Keep,
        reason: refusal::IDENTITY_UNCERTAIN.into(),
        details,
        coverage_key: None,
        alternative: None,
        catalog_pair: None,
    }
}

fn group_key(value: impl Serialize) -> String {
    blake3::hash(&serde_json::to_vec(&value).expect("intake identity serializes"))
        .to_hex()
        .to_string()
}

pub(crate) fn version_name(name: &str, sequence: i64) -> String {
    let suffix = format!(" [intake {sequence}]");
    let path = Path::new(name);
    let stem = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or(name);
    let extension = path.extension().and_then(|ext| ext.to_str()).unwrap_or("");
    let limit = 255_usize.saturating_sub(suffix.len() + extension.len() + 1);
    let end = stem
        .char_indices()
        .map(|(index, _)| index)
        .take_while(|index| *index <= limit)
        .last()
        .unwrap_or(0);
    let stem = if stem.len() <= limit {
        stem
    } else {
        &stem[..end]
    };
    if extension.is_empty() {
        format!("{stem}{suffix}")
    } else {
        format!("{stem}{suffix}.{extension}")
    }
}

fn provisional_title(name: &NameFacts, facet: MediaFacet) -> Title {
    Title {
        id: String::new(),
        library_id: String::new(),
        root_folder_id: String::new(),
        name: name.parsed.normalized_title.clone(),
        facet,
        year: name.parsed.year,
        imdb_id: name.parsed.imdb_id.clone(),
        external_ids: vec![],
        created_at: DateTime::<Utc>::UNIX_EPOCH,
        monitored: false,
        tags: vec![],
        automatic_naming: None,
        created_by: None,
        overview: None,
        poster_url: None,
        poster_source_url: None,
        background_url: None,
        background_source_url: None,
        sort_title: None,
        catalog_sort_key: String::new(),
        slug: None,
        runtime_minutes: None,
        popularity: None,
        canonical_tags: vec![],
        content_status: None,
        language: None,
        first_aired: None,
        network: None,
        studio: None,
        country: None,
        aliases: vec![],
        tagged_aliases: vec![],
        metadata_language: None,
        metadata_fetched_at: None,
        min_availability: None,
        digital_release_date: None,
        movie_release_dates: None,
        folder_path: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn route_fixture(kind: IntakeKind) -> PlanRoute {
        PlanRoute {
            selection: RouteSelection {
                kind,
                library_id: format!("{kind:?}"),
                root_id: "root".into(),
                drive_id: "drive".into(),
            },
            root_path: "/library".into(),
            drive_folder_id: "destination".into(),
            naming: serde_json::from_value(serde_json::json!({
                "template": "{title} {episode_code}", "folder_template": "{title}",
                "season_template": "Season {season}", "specials_template": "Specials",
                "colon_replacement": "remove", "missing_metadata": "skip"
            }))
            .unwrap(),
        }
    }

    fn work_fixture(routes: Vec<PlanRoute>) -> PlanWork {
        PlanWork {
            batch_id: "batch".into(),
            owner_id: "operator".into(),
            cursor: 0,
            source: InventorySource {
                drive_id: "drive".into(),
                root_id: "drive-root".into(),
                folder_id: "intake".into(),
                folder_name: None,
                folder_path: None,
            },
            routes,
            group: None,
            resolution: GroupResolution::default(),
            version: 1,
            phase: PlanPhase::Classify,
        }
    }

    #[test]
    fn a_literal_episode_span_can_only_match_for_archiving() {
        for raw in [
            "Example Show (2020) S10E19-20.mkv",
            "Example Show (2020) S10E19-E20.mkv",
            "Example Show (2020) - S10E19E20 - [1080p, 8.3 Mbps] [AMZN.WEB-DL] [Dual, x264].mkv",
            "Example.Show.2020.S10E19E20.1080p.WEB-DL.x264-GRP.mkv",
        ] {
            let name = parse_name(raw).unwrap();
            assert!(name.can_match_catalog(None), "{raw}");
            assert!(name.can_match_catalog(Some(10)), "{raw}");
            assert!(!name.can_match_catalog(Some(11)), "{raw}");
            assert!(name.unsupported, "{raw}");
            assert_eq!(name.season, Some(10), "{raw}");
            assert_eq!(name.episode, Some(19), "{raw}");
            assert_eq!(name.additional_episodes, [20], "{raw}");
        }
    }

    #[test]
    fn a_spaced_second_number_or_a_long_range_does_not_prove_an_episode_span() {
        for raw in [
            "Example Show (2020) S10E19 - 20.mkv",
            "Example Show (2020) S10E19-29.mkv",
            "Example Show S10E19-720.mkv",
        ] {
            let name = parse_name(raw).unwrap();
            assert!(name.additional_episodes.is_empty(), "{raw}");
            assert!(!name.can_match_catalog(None), "{raw}");
        }
    }

    #[test]
    fn close_readings_must_name_the_same_episodes() {
        let analysis = neutral_release_analysis("Example Show (2020) S10E19-20.mkv");
        assert!(readings_name_the_same_episodes(&analysis));
        let best = analysis.best_candidate_index.unwrap();
        let rival = (0..analysis.candidates.len())
            .find(|index| *index != best)
            .unwrap();
        let score = analysis.candidates[best].raw_score;
        for (gap, agrees) in [(RIVAL_MARGIN - 1, false), (RIVAL_MARGIN, true)] {
            let mut analysis = analysis.clone();
            let candidate = &mut analysis.candidates[rival];
            candidate.raw_score = score - gap;
            let episode = candidate.projected.episode.as_mut().unwrap();
            episode.episode_numbers = vec![19];
            assert_eq!(readings_name_the_same_episodes(&analysis), agrees, "{gap}");
        }
    }

    #[derive(Default)]
    struct ArchiveCatalogFixture {
        episodes_requested: std::sync::Mutex<Vec<i64>>,
    }

    #[async_trait]
    impl LocalFactsCollector for ArchiveCatalogFixture {
        async fn collect<'a>(
            &self,
            requests: &[LocalFactsRequest<'a>],
        ) -> Result<Vec<LocalFacts>, crate::catalog_sources::LocalFactsCollectError> {
            use crate::catalog_sources::{ImdbRelation, LocalEpisode};

            Ok(requests
                .iter()
                .map(|request| {
                    assert_eq!(request.offer.season_number, Some(10));
                    let number = request.offer.episode_number.unwrap();
                    self.episodes_requested.lock().unwrap().push(number);
                    let episodes = match number {
                        19 | 20 => vec![LocalEpisode {
                            episode_id: format!("episode-{number}"),
                            season_number: 10,
                            episode_number: number,
                            release_numbers: None,
                            possession: Possession::Linked {
                                max_resolution: None,
                            },
                        }],
                        21 => vec![],
                        _ => panic!("unexpected episode {number}"),
                    };
                    LocalFacts::new(
                        vec![LocalTitle {
                            title_id: "show".into(),
                            facet: MediaFacet::Series,
                            kind: LocalTitleKind::Series,
                            under_form: true,
                            imdb: ImdbRelation::Absent,
                            year: Some(2020),
                            possession: Possession::Unknown,
                            episodes,
                        }],
                        1,
                        0,
                    )
                    .unwrap()
                })
                .collect())
        }
    }

    #[async_trait]
    impl IdentificationRepository for ArchiveCatalogFixture {
        async fn catalog_targets(&self, targets: &[CatalogTarget]) -> AppResult<Vec<TargetFacts>> {
            let observed: Vec<_> = targets
                .iter()
                .map(|target| {
                    assert_eq!(target.title_id, "show");
                    assert_eq!(target.season, Some(10));
                    assert_eq!(target.episode_id.as_deref(), Some("episode-19"));
                    (
                        target.sequence,
                        target.size,
                        target
                            .additional_episode_ids
                            .iter()
                            .map(String::as_str)
                            .collect::<Vec<_>>(),
                    )
                })
                .collect();
            assert_eq!(
                observed,
                [(1, Some(10), vec![]), (2, Some(20), vec!["episode-20"])]
            );
            Ok(targets
                .iter()
                .zip([&["version-a", "version-b"][..], &["double"][..]])
                .map(|(target, files)| TargetFacts {
                    sequence: target.sequence,
                    season_exists: true,
                    episode_still_exists: true,
                    pair: None,
                    multiple_files: files.len() > 1,
                    archive_pairs: Some(CatalogArchivePairs {
                        pairs: files
                            .iter()
                            .map(|id| ExistingPair {
                                media_file_id: Some((*id).into()),
                                drive_file_id: None,
                                path: format!("/library/Example Show/{id}.mkv"),
                            })
                            .collect(),
                        episode_ids: std::iter::once("episode-19".to_owned())
                            .chain(target.additional_episode_ids.iter().cloned())
                            .collect(),
                    }),
                    naming: Default::default(),
                })
                .collect())
        }

        async fn start(
            &self,
            _: &str,
            _: &str,
            _: i64,
            _: Option<i64>,
            _: Vec<PlanRoute>,
        ) -> AppResult<()> {
            unreachable!()
        }

        async fn status(&self, _: &str, _: &str) -> AppResult<Option<PlanStatus>> {
            unreachable!()
        }

        async fn resume(&self, _: &str, _: &str, _: i64) -> AppResult<()> {
            unreachable!()
        }

        async fn resolve(
            &self,
            _: &str,
            _: &str,
            _: &str,
            _: i64,
            _: GroupResolution,
        ) -> AppResult<()> {
            unreachable!()
        }

        async fn work(&self, _: &[String]) -> AppResult<Option<PlanWork>> {
            unreachable!()
        }

        async fn reset_page(&self, _: &PlanWork) -> AppResult<()> {
            unreachable!()
        }

        async fn discover_page(&self, _: &PlanWork) -> AppResult<()> {
            unreachable!()
        }

        async fn replay_page(&self, _: &PlanWork, _: &[MediaFacet]) -> AppResult<()> {
            unreachable!()
        }

        async fn observed(&self, _: &PlanWork) -> AppResult<Vec<ObservedFile>> {
            unreachable!()
        }

        async fn save(&self, _: &PlanWork, _: Vec<PlannedItem>) -> AppResult<()> {
            unreachable!()
        }

        async fn fail(&self, _: &PlanWork, _: &'static str) -> AppResult<()> {
            unreachable!()
        }

        async fn counts(&self, _: &str) -> AppResult<Vec<(PlanDecision, i64)>> {
            unreachable!()
        }

        async fn groups(&self, _: &str, _: i64, _: u32) -> AppResult<Vec<PlanGroup>> {
            unreachable!()
        }

        async fn items(&self, _: &str, _: &str, _: i64, _: u32) -> AppResult<Vec<PlannedItem>> {
            unreachable!()
        }
    }

    #[tokio::test]
    async fn classify_page_preserves_sizes_and_resolves_all_literal_episodes_for_archiving() {
        tokio::time::timeout(std::time::Duration::from_secs(20), async {
            let (app, _, titles) = crate::lib_tests::bootstrap_with_title_repo();
            let route = route_fixture(IntakeKind::Series);
            let mut title = provisional_title(
                &parse_name("Example Show (2020) S10E19.mkv").unwrap(),
                MediaFacet::Series,
            );
            title.id = "show".into();
            title.library_id = route.selection.library_id.clone();
            title.root_folder_id = route.selection.root_id.clone();
            title.folder_path = Some("/library/Example Show".into());
            titles.store.lock().await.push(title);

            let work = work_fixture(vec![route]);
            let fixture = Arc::new(ArchiveCatalogFixture::default());
            let planner = Identification::new(fixture.clone(), fixture.clone());
            let files = [
                (1, "Example Show (2020) S10E19.mkv", 10),
                (2, "Example Show (2020) S10E19-20.mkv", 20),
                (3, "Example Show (2020) S10E20-21.mkv", 20),
            ]
            .into_iter()
            .map(|(sequence, name, size)| ObservedFile {
                sequence,
                drive_file_id: format!("incoming-{sequence}"),
                name: name.into(),
                path: name.into(),
                size: Some(size),
                md5: Some("0123456789abcdef0123456789abcdef".into()),
            })
            .collect();

            let items = classify_page(&app, &planner, &work, &[], files)
                .await
                .unwrap();
            assert!(fixture.episodes_requested.lock().unwrap().contains(&21));
            assert_eq!(items.len(), 3);
            for (item, ids, episodes) in [
                (
                    &items[0],
                    &["version-a", "version-b"][..],
                    &["episode-19"][..],
                ),
                (
                    &items[1],
                    &["double"][..],
                    &["episode-19", "episode-20"][..],
                ),
            ] {
                assert_eq!(item.decision, PlanDecision::Keep);
                assert_eq!(item.reason, refusal::EVIDENCE_MISSING);
                assert!(item.details.destination.is_none());
                let archive = item.details.archive_pairs.as_ref().unwrap();
                assert_eq!(
                    archive
                        .episode_ids
                        .iter()
                        .map(String::as_str)
                        .collect::<Vec<_>>()
                        .as_slice(),
                    episodes,
                );
                assert_eq!(
                    archive
                        .pairs
                        .iter()
                        .map(|pair| pair.media_file_id.as_deref().unwrap())
                        .collect::<Vec<_>>()
                        .as_slice(),
                    ids,
                );
            }
            assert_eq!(items[2].decision, PlanDecision::Keep);
            assert_eq!(items[2].reason, refusal::IDENTITY_UNCERTAIN);
            assert!(items[2].details.archive_pairs.is_none());
            assert!(items[2].details.pair.is_none());
            assert!(items[2].details.destination.is_none());
        })
        .await
        .expect("classification completes");
    }

    #[test]
    fn intake_routes_cover_all_category_combinations() {
        use IntakeKind::*;
        let kinds = [Movie, Series, Anime, Cartoon];
        for mask in 0..(1 << kinds.len()) {
            let mut work = work_fixture(
                kinds
                    .into_iter()
                    .enumerate()
                    .filter(|(index, _)| (mask & (1 << index)) != 0)
                    .map(|(_, kind)| route_fixture(kind))
                    .collect(),
            );
            for (filename, compatible) in [
                ("Sample.2020.S01E01.720p.mkv", &[Series, Anime, Cartoon][..]),
                ("Sample.2020.720p.mkv", &[Movie, Anime][..]),
            ] {
                let name = parse_name(filename).unwrap();
                let allowed: Vec<_> = work
                    .routes
                    .iter()
                    .map(|r| r.selection.kind)
                    .filter(|kind| compatible.contains(kind))
                    .collect();
                let expected = match allowed.as_slice() {
                    [] => Err(refusal::PLAN_ROUTE),
                    [kind] => Ok(*kind),
                    _ => Err(refusal::PLAN_KIND_REQUIRED),
                };
                let route = |work: &PlanWork| {
                    route_for(work, &name, None, &[]).map(|route| route.selection.kind)
                };
                assert_eq!(route(&work), expected, "{filename} mask {mask}");
                for kind in kinds {
                    work.resolution.kind = Some(kind);
                    assert_eq!(
                        route(&work),
                        if allowed.contains(&kind) {
                            Ok(kind)
                        } else {
                            Err(refusal::PLAN_ROUTE)
                        }
                    );
                }
                work.resolution.kind = None;
            }
        }
    }

    #[test]
    fn intake_coverage_uses_the_catalog_title_across_groups() {
        let episode = |title, group, number| {
            coverage_key(title, group, IntakeKind::Series, Some(1), Some(number))
        };
        assert_eq!(
            episode(Some("title"), "parsed", 1),
            episode(Some("title"), "corrected", 1),
        );
        assert_ne!(
            episode(Some("title"), "parsed", 1),
            episode(Some("title"), "parsed", 2),
        );
        assert_ne!(
            episode(Some("title"), "parsed", 1),
            episode(Some("other"), "parsed", 1),
        );
        assert_ne!(episode(None, "parsed", 1), episode(None, "corrected", 1));
    }

    #[test]
    fn intake_routes_preserve_the_disabled_facet_reason() {
        let name = parse_name("Sample.2020.S01E01.720p.mkv").unwrap();
        let work = work_fixture(vec![route_fixture(IntakeKind::Anime)]);
        let mut title = provisional_title(&name, MediaFacet::Anime);
        title.library_id = "Anime".into();
        title.root_folder_id = "root".into();
        for title in [Some(&title), None] {
            assert_eq!(
                route_for(&work, &name, title, &[MediaFacet::Anime]).unwrap_err(),
                refusal::PLAN_FACET_DISABLED,
            );
        }
    }

    #[test]
    fn intake_season_folder_omits_redundant_catalog_label() {
        let route = route_fixture(IntakeKind::Series);
        let mut configuration = serde_json::to_value(&route.naming).unwrap();
        configuration["season_template"] =
            "Temporada {season:2}{?season_name: - {season_name}}".into();
        let naming: IntakeNaming = serde_json::from_value(configuration).unwrap();
        let name = parse_name("Sample.2020.S10E01.720p.mkv").unwrap();
        let title = provisional_title(&name, MediaFacet::Series);
        let title = crate::library::naming_names::intake_naming_title(&title, None);
        let render = |season_name: &str| {
            naming
                .render(
                    &title,
                    &route.root_path,
                    &name.parsed,
                    "mkv",
                    name.season.zip(name.episode),
                    Some(&IntakeEpisodeNaming {
                        season_name: Some(season_name.into()),
                        ..Default::default()
                    }),
                )
                .unwrap()
        };

        let (generic_folder, generic_filename) = render("Temporada 10");
        let (named_folder, named_filename) = render("Costa Rica");
        assert_eq!(generic_folder.rsplit('/').next(), Some("Temporada 10"));
        assert_eq!(
            named_folder.rsplit('/').next(),
            Some("Temporada 10 - Costa Rica"),
        );
        assert_eq!(generic_filename, named_filename);
    }

    #[test]
    fn intake_naming_rejects_unsafe_catalog_paths_and_sanitizes_generated_components() {
        let route = route_fixture(IntakeKind::Series);
        let name = parse_name("Sample.2020.S01E01.720p.mkv").unwrap();
        let mut title = provisional_title(&name, MediaFacet::Series);
        let render = |title: &Title| {
            let naming = crate::library::naming_names::intake_naming_title(title, None);
            route.naming.render(
                &naming,
                &route.root_path,
                &name.parsed,
                "mkv",
                Some((1, 1)),
                None,
            )
        };
        for path in ["/other/Sample", "/library/../other", "/library/Show?"] {
            title.folder_path = Some(path.into());
            assert_eq!(render(&title), None, "{path}");
        }
        #[cfg(unix)]
        {
            title.folder_path = Some("/library/Show\\escape".into());
            assert_eq!(render(&title), None);
        }
        title.folder_path = None;
        title.name = "Sample/Show?*".into();
        let (folder, filename) = render(&title).unwrap();
        assert_eq!(folder, "Sample Show/Season 1");
        assert!(!filename.contains(['/', '\\', '?', '*']));
        assert!(filename.ends_with(".mkv"));

        let mut configuration = serde_json::to_value(&route.naming).unwrap();
        configuration["season_template"] = "Season {season}/unexpected".into();
        let naming: IntakeNaming = serde_json::from_value(configuration).unwrap();
        let title = crate::library::naming_names::intake_naming_title(&title, None);
        assert_eq!(
            naming.render(
                &title,
                &route.root_path,
                &name.parsed,
                "mkv",
                Some((1, 1)),
                None
            ),
            None,
        );
    }

    fn series(id: &str, year: i64) -> LocalTitle {
        LocalTitle {
            title_id: id.to_owned(),
            facet: MediaFacet::Series,
            kind: LocalTitleKind::Series,
            under_form: true,
            imdb: crate::catalog_sources::ImdbRelation::Absent,
            year: Some(year),
            possession: Possession::Unknown,
            episodes: vec![],
        }
    }

    #[test]
    fn intake_identification_requires_an_unambiguous_title_for_new_coverage() {
        let mut name = parse_name("Sample.Show.S02E03.1080p.WEB-DL.mkv").unwrap();
        name.parsed.year = Some(2020);

        let catalog = LocalFacts::new(vec![series("original", 2020)], 1, 0).unwrap();
        assert!(
            matches!(choose_title(&name, &catalog, None, None), Choice::Match(title)
            if title.title_id == "original")
        );

        let ambiguous =
            LocalFacts::new(vec![series("original", 2020), series("other", 2020)], 2, 0).unwrap();
        assert!(matches!(
            choose_title(&name, &ambiguous, None, None),
            Choice::Uncertain
        ));
        assert!(
            matches!(choose_title(&name, &ambiguous, Some("other"), None), Choice::Match(title)
            if title.title_id == "other")
        );
        assert!(matches!(
            choose_title(&name, &ambiguous, Some("missing"), None),
            Choice::Uncertain
        ));
    }
}
