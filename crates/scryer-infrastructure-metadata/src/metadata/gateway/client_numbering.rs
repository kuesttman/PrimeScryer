use std::collections::{BTreeMap, HashMap, HashSet};

use scryer_application::{EpisodeMetadata, SeriesMetadata};
use scryer_domain::{
    AnimeCommunitySeason, AnimeCommunitySeasonRange, NumberingBridge, NumberingBridgeSource,
    TmdbReleaseNumbering,
};
use serde::Deserialize;

#[derive(Deserialize)]
pub(super) struct EpisodeNumberingItem {
    #[serde(rename = "source")]
    _source: String,
    ranges: Vec<NumberingRange>,
}

#[derive(Deserialize)]
struct NumberingRange {
    community_season: i32,
    community_start: i32,
    community_end: i32,
    tmdb_season: i32,
    tmdb_start: i32,
    tmdb_end: i32,
}

#[derive(Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub(super) enum NumberingIssue {
    NumberingGroupsUnavailable,
    #[serde(other)]
    Other,
}

pub(super) fn apply_numbering(
    metadata: &mut SeriesMetadata,
    item: Option<EpisodeNumberingItem>,
    issue: Option<NumberingIssue>,
) {
    let unavailable = matches!(issue, Some(NumberingIssue::NumberingGroupsUnavailable));
    let consulted = |bridge| {
        if unavailable {
            TmdbReleaseNumbering::Unavailable(bridge)
        } else {
            TmdbReleaseNumbering::Consulted(bridge)
        }
    };
    metadata.tmdb_release_numbering = if let Some(item) = item {
        let catalog = CatalogCoordinates::from_episodes(&metadata.episodes);
        let legacy = metadata
            .anime_numbering_bridge
            .as_ref()
            .filter(|bridge| bridge.source == NumberingBridgeSource::AnimeCommunity);
        match (validate(item, &catalog), legacy) {
            (Ok(map), None) => consulted(map),
            (Ok(None), Some(_)) => TmdbReleaseNumbering::LegacyOverride {
                bridge: None,
                unavailable,
            },
            (Ok(Some(tmdb)), Some(legacy)) => {
                let mut rebased = legacy.clone();
                if replace_legacy_ranges(&mut rebased, &tmdb) {
                    TmdbReleaseNumbering::LegacyOverride {
                        bridge: Some(rebased),
                        unavailable,
                    }
                } else if legacy_destinations_exist(legacy, &catalog) {
                    tracing::debug!(
                        "keeping an applicable anime bridge with a different season shape"
                    );
                    consulted(None)
                } else {
                    TmdbReleaseNumbering::LegacyOverride {
                        bridge: Some(tmdb),
                        unavailable,
                    }
                }
            }
            (Err(reason), _) => {
                tracing::debug!(title_id = ?metadata.smg_id, reason, "discarding TMDB release numbering");
                consulted(None)
            }
        }
    } else {
        consulted(None)
    };
}

struct CatalogCoordinates {
    episodes: HashSet<(i32, i32)>,
    last_episode: HashMap<i32, i32>,
}

impl CatalogCoordinates {
    fn from_episodes(episodes: &[EpisodeMetadata]) -> Self {
        let mut catalog = Self {
            episodes: HashSet::with_capacity(episodes.len()),
            last_episode: HashMap::new(),
        };
        for episode in episodes {
            let (season, number) = (episode.season_number, episode.episode_number);
            catalog.episodes.insert((season, number));
            let last = catalog.last_episode.entry(season).or_insert(number);
            *last = (*last).max(number);
        }
        catalog
    }
}

fn validate(
    item: EpisodeNumberingItem,
    catalog: &CatalogCoordinates,
) -> Result<Option<NumberingBridge>, &'static str> {
    if item.ranges.is_empty() {
        return Err("empty_ranges");
    }
    let mut seasons = BTreeMap::new();
    let mut community = HashSet::new();
    let mut destinations = HashSet::new();
    let mut changed = false;
    for range in item.ranges {
        if range.community_season <= 0
            || range.tmdb_season <= 0
            || range.community_start <= 0
            || range.tmdb_start <= 0
            || range.community_end < range.community_start
            || range.tmdb_end < range.tmdb_start
            || range.community_end - range.community_start != range.tmdb_end - range.tmdb_start
        {
            return Err("invalid_range");
        }
        for (episode, tmdb_episode) in
            (range.community_start..=range.community_end).zip(range.tmdb_start..=range.tmdb_end)
        {
            let target = (range.tmdb_season, tmdb_episode);
            if !catalog.episodes.contains(&target) {
                return Err("missing_tmdb_episode");
            }
            if !destinations.insert(target) || !community.insert((range.community_season, episode))
            {
                return Err("overlapping_ranges");
            }
        }
        changed |= range.community_season != range.tmdb_season
            || range.community_start != range.tmdb_start;
        let season =
            seasons
                .entry(range.community_season)
                .or_insert_with(|| AnimeCommunitySeason {
                    index: range.community_season,
                    ..Default::default()
                });
        season.ranges.push(AnimeCommunitySeasonRange {
            community_episode_start: range.community_start,
            community_episode_end: Some(range.community_end),
            tvdb_season: range.tmdb_season,
            tvdb_episode_start: range.tmdb_start,
            tvdb_episode_end: Some(range.tmdb_end),
        });
    }
    Ok(changed.then(|| NumberingBridge {
        source: NumberingBridgeSource::TmdbRelease,
        seasons: seasons
            .into_values()
            .map(|mut season| {
                season
                    .ranges
                    .sort_unstable_by_key(|range| range.community_episode_start);
                season.episode_count = contiguous_closed_end(&season.ranges);
                season
            })
            .collect(),
        ..Default::default()
    }))
}

fn contiguous_closed_end(ranges: &[AnimeCommunitySeasonRange]) -> Option<i32> {
    ranges.iter().try_fold(0i32, |previous_end, range| {
        let end = range.community_episode_end?;
        if previous_end.checked_add(1)? != range.community_episode_start
            || end < range.community_episode_start
            || range.tvdb_episode_end.is_none()
        {
            return None;
        }
        Some(end)
    })
}

fn replace_legacy_ranges(legacy: &mut NumberingBridge, tmdb: &NumberingBridge) -> bool {
    let by_season: HashMap<_, _> = tmdb
        .seasons
        .iter()
        .map(|entry| (entry.index, entry))
        .collect();
    let mut matched = HashSet::new();
    let replacements = legacy
        .seasons
        .iter()
        .map(|entry| {
            // The release reader keys by index. The optional layout season
            // must not make differently numbered entries look interchangeable.
            let season = entry.index;
            let target = by_season.get(&season)?;
            (matched.insert(season) && legacy_season_matches(entry, target.episode_count?))
                .then_some(target)
        })
        .collect::<Option<Vec<_>>>();
    if let Some(replacements) = replacements
        && replacements.len() == by_season.len()
    {
        for (entry, target) in legacy.seasons.iter_mut().zip(replacements) {
            if entry.ranges.last().is_some_and(legacy_range_is_open) {
                entry.episode_count = target.episode_count;
            }
            entry.ranges.clone_from(&target.ranges);
        }
        return true;
    }
    false
}

fn legacy_range_is_open(range: &AnimeCommunitySeasonRange) -> bool {
    range.community_episode_end.is_none() && range.tvdb_episode_end.is_none()
}

fn legacy_season_matches(entry: &AnimeCommunitySeason, tmdb_count: i32) -> bool {
    let Some((last, preceding)) = entry.ranges.split_last() else {
        return false;
    };
    if legacy_range_is_open(last) {
        return entry.episode_count.is_none()
            && contiguous_closed_end(preceding).is_some_and(|end| {
                end <= tmdb_count && end.checked_add(1) == Some(last.community_episode_start)
            });
    }

    let count = entry.ranges.iter().try_fold(0i32, |sum, range| {
        let _ = range.tvdb_episode_end?;
        let width = range
            .community_episode_end?
            .checked_sub(range.community_episode_start)?
            .checked_add(1)?;
        (width > 0).then_some(())?;
        sum.checked_add(width)
    });
    count.is_some_and(|count| entry.episode_count.unwrap_or(count) == tmdb_count)
}

fn legacy_destinations_exist(legacy: &NumberingBridge, catalog: &CatalogCoordinates) -> bool {
    let mut coordinates = catalog.episodes.iter().copied().collect::<Vec<_>>();
    coordinates.sort_unstable();
    legacy
        .seasons
        .iter()
        .flat_map(|entry| &entry.ranges)
        .all(|range| {
            let season = range.tvdb_season;
            let start = range.tvdb_episode_start;
            let community_end = if let Some(end) = range.community_episode_end {
                let Some(end) = end
                    .checked_sub(range.community_episode_start)
                    .and_then(|length| start.checked_add(length))
                else {
                    return false;
                };
                Some(end)
            } else {
                None
            };
            let end = match (community_end, range.tvdb_episode_end) {
                (Some(left), Some(right)) => left.min(right),
                (Some(end), None) | (None, Some(end)) => end,
                (None, None) => catalog.last_episode.get(&season).copied().unwrap_or(0),
            };
            let (Ok(first), Ok(last)) = (
                coordinates.binary_search(&(season, start)),
                coordinates.binary_search(&(season, end)),
            ) else {
                return false;
            };
            usize::try_from(i64::from(end) - i64::from(start))
                .is_ok_and(|span| last.checked_sub(first) == Some(span))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn series() -> SeriesMetadata {
        SeriesMetadata {
            episodes: (1..=28)
                .map(|episode_number| EpisodeMetadata {
                    tvdb_id: 0,
                    tmdb_id: Some(i64::from(episode_number)),
                    season_number: 1,
                    episode_number,
                    name: String::new(),
                    aired: String::new(),
                    runtime_minutes: 0,
                    is_filler: false,
                    is_recap: false,
                    overview: String::new(),
                    absolute_number: String::new(),
                    contiguous_absolute_number: None,
                    image_url: String::new(),
                })
                .collect(),
            ..Default::default()
        }
    }

    fn payload() -> serde_json::Value {
        json!({
            "source": "new_pmdb_source",
            "ranges": [
                { "community_season": 1, "community_start": 1, "community_end": 13,
                  "tmdb_season": 1, "tmdb_start": 1, "tmdb_end": 13 },
                { "community_season": 2, "community_start": 1, "community_end": 15,
                  "tmdb_season": 1, "tmdb_start": 14, "tmdb_end": 28 }
            ]
        })
    }

    fn read(value: serde_json::Value, series: &SeriesMetadata) -> Option<NumberingBridge> {
        validate(
            serde_json::from_value(value).unwrap(),
            &CatalogCoordinates::from_episodes(&series.episodes),
        )
        .ok()
        .flatten()
    }

    #[test]
    fn tmdb_numbering_covers_all_28_coordinates_and_has_no_anime_layout() {
        let bridge = read(payload(), &series()).expect("release ranges");
        assert_eq!(bridge.source, NumberingBridgeSource::TmdbRelease);
        assert!(!bridge.has_community_layout());
        for (season, last, offset) in [(1, 13, 0), (2, 15, 13)] {
            let entry = bridge.season(season).unwrap();
            assert_eq!(entry.episode_count, Some(last));
            assert_eq!(entry.anidb_id, None);
            assert!(entry.titles.is_empty());
            for episode in 1..=last {
                let canonical = (1, offset + episode);
                assert_eq!(entry.tvdb_for_community_episode(episode), Some(canonical));
                assert_eq!(
                    entry.community_for_tvdb_episode(canonical.0, canonical.1),
                    Some(episode)
                );
            }
        }
        assert_eq!(
            bridge.season(2).unwrap().tvdb_for_community_episode(5),
            Some((1, 18))
        );
    }

    #[test]
    fn a_single_bad_range_rejects_the_entire_map_and_identity_is_inert() {
        for changes in [
            json!({"community_season": 0}),
            json!({"tmdb_season": 0}),
            json!({"community_start": 0}),
            json!({"tmdb_start": 0}),
            json!({"community_end": 0}),
            json!({"tmdb_end": 13}),
            json!({"community_end": 16}),
            json!({"community_season": 1}),
            json!({"tmdb_start": 13, "tmdb_end": 27}),
            json!({"tmdb_start": 15, "tmdb_end": 29}),
            json!({"community_season": 1, "community_start": 14, "community_end": 28}),
        ] {
            let mut value = payload();
            for (field, change) in changes.as_object().unwrap() {
                value["ranges"][1][field] = change.clone();
            }
            assert!(read(value, &series()).is_none(), "{changes}");
        }
    }

    #[test]
    fn legacy_shapes_rebase_keep_or_yield_to_tmdb() {
        for (same_shape, legacy_exists) in [(true, false), (false, true), (false, false)] {
            let mut series = series();
            let mut old = read(payload(), &series).unwrap();
            old.source = NumberingBridgeSource::AnimeCommunity;
            let entry = &mut old.seasons[1];
            entry.titles.push("Harbor Lights Second Cour".into());
            entry.anidb_id = Some(24);
            entry.absolute_start = Some(14);
            if !same_shape {
                entry.episode_count = Some(16);
            }
            if !legacy_exists {
                entry.ranges[0].tvdb_season = 2;
            }
            series.anime_numbering_bridge = Some(old.clone());
            apply_numbering(
                &mut series,
                serde_json::from_value(payload()).unwrap(),
                None,
            );
            assert_eq!(series.anime_numbering_bridge.as_ref(), Some(&old));
            if same_shape {
                old.seasons[1].ranges[0].tvdb_season = 1;
                assert!(matches!(
                    series.tmdb_release_numbering,
                    TmdbReleaseNumbering::LegacyOverride {
                        bridge: Some(rebased),
                        unavailable: false,
                    } if rebased == old
                ));
            } else if legacy_exists {
                assert!(matches!(
                    series.tmdb_release_numbering,
                    TmdbReleaseNumbering::Consulted(None)
                ));
            } else {
                let TmdbReleaseNumbering::LegacyOverride {
                    bridge: Some(map),
                    unavailable: false,
                } = series.tmdb_release_numbering
                else {
                    panic!("expected TMDB ranges to supersede the legacy bridge in Auto");
                };
                assert_eq!(map.source, NumberingBridgeSource::TmdbRelease);
                assert_eq!(
                    map.season(2).unwrap().tvdb_for_community_episode(5),
                    Some((1, 18))
                );
            }
        }
    }

    #[test]
    fn legacy_open_last_range_rebases_and_gains_the_tmdb_episode_count() {
        let mut series = series();
        let mut expected = read(payload(), &series).unwrap();
        expected.source = NumberingBridgeSource::AnimeCommunity;
        expected.seasons[1]
            .titles
            .push("Harbor Lights Second Cour".into());
        let mut legacy = expected.clone();
        legacy.seasons[1].episode_count = None;
        let range = legacy.seasons[1].ranges.last_mut().unwrap();
        range.community_episode_end = None;
        range.tvdb_season = 2;
        range.tvdb_episode_start = 1;
        range.tvdb_episode_end = None;
        series.anime_numbering_bridge = Some(legacy);
        apply_numbering(
            &mut series,
            serde_json::from_value(payload()).unwrap(),
            None,
        );
        assert!(matches!(
            series.tmdb_release_numbering,
            TmdbReleaseNumbering::LegacyOverride { bridge: Some(rebased), unavailable: false }
                if rebased == expected
        ));
    }

    #[test]
    fn a_legacy_open_tail_must_follow_closed_ranges_that_fit_the_tmdb_season() {
        let tmdb = read(payload(), &series()).unwrap();
        let mut legacy = tmdb.clone();
        legacy.source = NumberingBridgeSource::AnimeCommunity;
        legacy.seasons[1].episode_count = None;
        legacy.seasons[1].ranges = vec![
            AnimeCommunitySeasonRange {
                community_episode_start: 1,
                community_episode_end: Some(16),
                tvdb_season: 2,
                tvdb_episode_start: 1,
                tvdb_episode_end: Some(16),
            },
            AnimeCommunitySeasonRange {
                community_episode_start: 17,
                community_episode_end: None,
                tvdb_season: 2,
                tvdb_episode_start: 17,
                tvdb_episode_end: None,
            },
        ];
        let original = legacy.clone();
        assert!(!replace_legacy_ranges(&mut legacy, &tmdb));
        assert_eq!(legacy, original);

        let ranges = &mut legacy.seasons[1].ranges;
        ranges[0].community_episode_end = Some(4);
        ranges[0].tvdb_episode_end = Some(4);
        ranges[1].community_episode_start = 5;
        ranges[1].tvdb_episode_start = 5;
        ranges.swap(0, 1);
        let original = legacy.clone();
        assert!(!replace_legacy_ranges(&mut legacy, &tmdb));
        assert_eq!(legacy, original);

        legacy.seasons[1].ranges.swap(0, 1);
        assert!(replace_legacy_ranges(&mut legacy, &tmdb));
        assert_eq!(legacy.seasons[1].episode_count, Some(15));
        assert_eq!(legacy.seasons[1].ranges, tmdb.seasons[1].ranges);
    }

    #[test]
    fn a_contiguous_open_tail_can_start_after_the_last_tmdb_episode() {
        let mut entry = read(payload(), &series()).unwrap().seasons.remove(1);
        entry.episode_count = None;
        let mut closed = entry.ranges[0].clone();
        let mut tail = closed.clone();
        tail.community_episode_start = 16;
        tail.community_episode_end = None;
        tail.tvdb_episode_end = None;
        entry.ranges.push(tail.clone());
        assert!(legacy_season_matches(&entry, 15));

        entry.ranges[1].community_episode_start = 17;
        assert!(!legacy_season_matches(&entry, 15));
        entry.ranges[1] = tail.clone();
        closed.community_episode_start = 2;
        entry.ranges[0] = closed;
        assert!(!legacy_season_matches(&entry, 15));

        entry.ranges[0].community_episode_start = 1;
        entry.ranges[0].community_episode_end = Some(14);
        entry.ranges[0].tvdb_episode_end = Some(27);
        assert!(!legacy_season_matches(&entry, 15));
        entry.ranges[1].community_episode_start = 14;
        assert!(!legacy_season_matches(&entry, 15));
        entry.ranges[1].community_episode_start = 15;
        assert!(legacy_season_matches(&entry, 15));
    }

    #[test]
    fn a_semi_open_legacy_range_never_matches() {
        let mut entry = read(payload(), &series()).unwrap().seasons.remove(1);
        entry.episode_count = None;
        for (community_end, tvdb_end) in [(None, Some(28)), (Some(15), None)] {
            entry.ranges[0].community_episode_end = community_end;
            entry.ranges[0].tvdb_episode_end = tvdb_end;
            assert!(!legacy_season_matches(&entry, 15));
        }
    }

    #[test]
    fn only_contiguous_release_ranges_have_an_episode_count() {
        let mut value = payload();
        value["ranges"] = json!([
            { "community_season": 2, "community_start": 4, "community_end": 5,
              "tmdb_season": 1, "tmdb_start": 17, "tmdb_end": 18 },
            { "community_season": 2, "community_start": 1, "community_end": 2,
              "tmdb_season": 1, "tmdb_start": 14, "tmdb_end": 15 }
        ]);
        let bridge = read(value.clone(), &series()).unwrap();
        let entry = bridge.season(2).unwrap();
        assert_eq!(entry.episode_count, None);
        assert_eq!(entry.tvdb_for_community_episode(4), Some((1, 17)));
        assert_eq!(entry.tvdb_for_community_episode(3), None);

        value["ranges"][0]["community_start"] = json!(3);
        value["ranges"][0]["tmdb_start"] = json!(16);
        let bridge = read(value.clone(), &series()).unwrap();
        assert_eq!(bridge.season(2).unwrap().episode_count, Some(5));

        value["ranges"].as_array_mut().unwrap().pop();
        let bridge = read(value, &series()).unwrap();
        assert_eq!(bridge.season(2).unwrap().episode_count, None);
    }

    #[test]
    fn identity_supersedes_legacy_while_a_rejected_map_leaves_it_applicable() {
        let mut series = series();
        let mut legacy = read(payload(), &series).unwrap();
        legacy.source = NumberingBridgeSource::AnimeCommunity;
        legacy.seasons[1].ranges[0].tvdb_season = 2;
        series.anime_numbering_bridge = Some(legacy.clone());

        let mut identity = payload();
        identity["ranges"].as_array_mut().unwrap().truncate(1);
        apply_numbering(
            &mut series,
            serde_json::from_value(identity.clone()).unwrap(),
            None,
        );
        assert!(matches!(
            series.tmdb_release_numbering,
            TmdbReleaseNumbering::LegacyOverride {
                bridge: None,
                unavailable: false
            }
        ));
        assert_eq!(series.anime_numbering_bridge.as_ref(), Some(&legacy));

        identity["ranges"][0]["tmdb_season"] = json!(2);
        apply_numbering(&mut series, serde_json::from_value(identity).unwrap(), None);
        assert!(matches!(
            series.tmdb_release_numbering,
            TmdbReleaseNumbering::Consulted(None)
        ));
        assert_eq!(series.anime_numbering_bridge, Some(legacy));
    }

    #[test]
    fn validation_distinguishes_identity_from_a_rejected_map() {
        let catalog = CatalogCoordinates::from_episodes(&series().episodes);
        let mut value = payload();
        value["ranges"].as_array_mut().unwrap().truncate(1);
        let item = || serde_json::from_value(value.clone()).unwrap();
        assert_eq!(validate(item(), &catalog), Ok(None));
        let mut rejected: EpisodeNumberingItem = item();
        rejected.ranges[0].tmdb_season = 2;
        assert_eq!(validate(rejected, &catalog), Err("missing_tmdb_episode"));
    }

    #[test]
    fn numbering_issue_controls_whether_absence_is_authoritative() {
        let mut series = series();
        apply_numbering(&mut series, None, None);
        assert!(matches!(
            series.tmdb_release_numbering,
            TmdbReleaseNumbering::Consulted(None)
        ));
        for (raw, is_unavailable) in [
            ("NUMBERING_GROUPS_UNAVAILABLE", true),
            ("NUMBERING_ORDER_AMBIGUOUS", false),
        ] {
            apply_numbering(
                &mut series,
                None,
                serde_json::from_value(json!(raw)).unwrap(),
            );
            assert_eq!(
                matches!(
                    series.tmdb_release_numbering,
                    TmdbReleaseNumbering::Unavailable(None)
                ),
                is_unavailable
            );
        }
    }
}
