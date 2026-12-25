//! Release numbering a title's own catalog has proven.
//!
//! When a provider renumbers a series, the rows under the old numbers show
//! which episode each release number meant: the old S03E02 and the new S01E50
//! carry the same provider episode id. That map is kept as an ordinary
//! [`NumberingBridgeSource::TmdbRelease`] bridge, or inside another bridge that
//! reads those numbers the same way. The proven release numbers are listed in
//! `corroborating_order`, as in `catalog_rows:2x1-24,3x1-13`. A provider's own
//! order may split the series differently, so it neither replaces them nor
//! counts as proof of a number that is not listed.

use std::collections::BTreeMap;

use crate::{
    AnimeCommunitySeason, AnimeCommunitySeasonRange, AnimeNumberingBridge, NumberingBridgeSource,
};

/// Season and episode a release names, to season and episode in the catalog.
pub type ReleasePairs = BTreeMap<(i32, i32), (i32, i32)>;

const PROVEN_NUMBERS_PREFIX: &str = "catalog_rows:";

impl AnimeNumberingBridge {
    /// A bridge holding exactly `pairs`, all proven. `None` without any.
    #[must_use]
    pub fn from_proven_pairs(pairs: &ReleasePairs) -> Option<Self> {
        let mut seasons: Vec<AnimeCommunitySeason> = Vec::new();
        for (&(season, episode), &(catalog_season, catalog_episode)) in pairs {
            if seasons.last().is_none_or(|entry| entry.index != season) {
                seasons.push(AnimeCommunitySeason {
                    index: season,
                    ..Default::default()
                });
            }
            let Some(entry) = seasons.last_mut() else {
                continue;
            };
            if let Some(range) = entry.ranges.last_mut()
                && range.tvdb_season == catalog_season
                && range.community_episode_end == Some(episode - 1)
                && range.tvdb_episode_end == Some(catalog_episode - 1)
            {
                range.community_episode_end = Some(episode);
                range.tvdb_episode_end = Some(catalog_episode);
            } else {
                entry.ranges.push(AnimeCommunitySeasonRange {
                    community_episode_start: episode,
                    community_episode_end: Some(episode),
                    tvdb_season: catalog_season,
                    tvdb_episode_start: catalog_episode,
                    tvdb_episode_end: Some(catalog_episode),
                });
            }
        }
        for entry in &mut seasons {
            // A count says the season is whole from its first episode on.
            let numbers = pairs
                .range((entry.index, i32::MIN)..=(entry.index, i32::MAX))
                .map(|((_, episode), _)| *episode);
            entry.episode_count = (1..).zip(numbers).try_fold(0, |_, (expected, number)| {
                (expected == number).then_some(number)
            });
        }
        (!seasons.is_empty()).then(|| {
            Self {
                source: NumberingBridgeSource::TmdbRelease,
                seasons,
                ..Default::default()
            }
            .proven_by(pairs)
        })
    }

    /// The same bridge with exactly the release numbers of `pairs` marked as
    /// proven.
    #[must_use]
    pub fn proven_by(mut self, pairs: &ReleasePairs) -> Self {
        let mut spans: Vec<(i32, i32, i32)> = Vec::new();
        for &(season, episode) in pairs.keys() {
            match spans.last_mut() {
                Some((last, _, end)) if *last == season && *end == episode - 1 => *end = episode,
                _ => spans.push((season, episode, episode)),
            }
        }
        self.corroborating_order = (!spans.is_empty()).then(|| {
            let spans = spans
                .iter()
                .map(|(season, start, end)| format!("{season}x{start}-{end}"))
                .collect::<Vec<_>>();
            format!("{PROVEN_NUMBERS_PREFIX}{}", spans.join(","))
        });
        self
    }

    fn proven_spans(&self) -> impl Iterator<Item = (i32, i32, i32)> + '_ {
        self.corroborating_order
            .as_deref()
            .and_then(|order| order.strip_prefix(PROVEN_NUMBERS_PREFIX))
            .into_iter()
            .flat_map(|spans| spans.split(','))
            .filter_map(|span| {
                let (season, episodes) = span.split_once('x')?;
                let (start, end) = episodes.split_once('-')?;
                Some((season.parse().ok()?, start.parse().ok()?, end.parse().ok()?))
            })
    }

    /// Whether the catalog's own rows proved what this release number means.
    #[must_use]
    pub fn proves_release_number(&self, season: i32, episode: i32) -> bool {
        self.proven_spans()
            .any(|(proven, start, end)| proven == season && (start..=end).contains(&episode))
    }

    /// Every release number the catalog has proven, with what it means.
    #[must_use]
    pub fn proven_pairs(&self) -> ReleasePairs {
        self.proven_spans()
            .flat_map(|(season, start, end)| (start..=end).map(move |episode| (season, episode)))
            .filter_map(|(season, episode)| {
                Some(((season, episode), self.release_pair(season, episode)?))
            })
            .collect()
    }

    /// Whether this bridge reads every release number in `pairs` the same way.
    #[must_use]
    pub fn agrees_with_all(&self, pairs: &ReleasePairs) -> bool {
        pairs.iter().all(|((season, episode), target)| {
            self.release_pair(*season, *episode) == Some(*target)
        })
    }

    /// What this bridge reads a release number as, when its ranges agree.
    fn release_pair(&self, season: i32, episode: i32) -> Option<(i32, i32)> {
        let mut found = self
            .seasons
            .iter()
            .filter(|entry| entry.index == season)
            .flat_map(|entry| entry.catalog_pairs_for_community_episode(episode));
        let pair = found.next()?;
        found.all(|other| other == pair).then_some(pair)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pairs(ranges: &[(i32, i32, i32, i32, i32)]) -> ReleasePairs {
        ranges
            .iter()
            .flat_map(|&(season, start, end, catalog_season, catalog_start)| {
                (start..=end).map(move |episode| {
                    (
                        (season, episode),
                        (catalog_season, catalog_start + episode - start),
                    )
                })
            })
            .collect()
    }

    #[test]
    fn proven_pairs_survive_the_round_trip_through_a_bridge() {
        let proven = pairs(&[(2, 1, 24, 1, 25), (3, 1, 13, 1, 49), (4, 3, 5, 1, 70)]);
        let bridge = AnimeNumberingBridge::from_proven_pairs(&proven).expect("a bridge");
        assert_eq!(bridge.proven_pairs(), proven);
        assert_eq!(bridge.tmdb_release_catalog_pair(3, 2), Some((1, 50)));
        assert_eq!(
            bridge
                .seasons
                .iter()
                .map(|entry| (entry.index, entry.ranges.len(), entry.episode_count))
                .collect::<Vec<_>>(),
            [(2, 1, Some(24)), (3, 1, Some(13)), (4, 1, None)]
        );
        assert_eq!(
            bridge.corroborating_order.as_deref(),
            Some("catalog_rows:2x1-24,3x1-13,4x3-5")
        );
        assert!(bridge.proves_release_number(3, 13));
        assert!(!bridge.proves_release_number(3, 14) && !bridge.proves_release_number(1, 1));
        assert_eq!(
            AnimeNumberingBridge::from_proven_pairs(&ReleasePairs::new()),
            None
        );
    }

    #[test]
    fn a_split_into_other_cours_does_not_agree_with_the_proven_map() {
        let proven = pairs(&[(3, 1, 13, 1, 49)]);
        let cours = pairs(&[(1, 1, 12, 1, 1), (2, 1, 12, 1, 13), (3, 1, 13, 1, 25)]);
        let cours = AnimeNumberingBridge::from_proven_pairs(&cours).expect("a bridge");
        assert!(!cours.agrees_with_all(&proven));
        // The provider also reads S03E14: that is its word, not proof.
        let longer = pairs(&[(3, 1, 14, 1, 49), (4, 1, 12, 1, 63)]);
        let longer = AnimeNumberingBridge::from_proven_pairs(&longer).expect("a bridge");
        assert!(longer.agrees_with_all(&proven));
        assert!(
            !AnimeNumberingBridge::from_proven_pairs(&proven)
                .expect("a bridge")
                .agrees_with_all(&longer.proven_pairs())
        );
        let marked = longer.proven_by(&proven);
        assert_eq!(marked.proven_pairs(), proven);
        assert_eq!(marked.tmdb_release_catalog_pair(4, 1), Some((1, 63)));
        assert_eq!(marked.tmdb_release_catalog_pair(3, 14), Some((1, 62)));
        assert!(!marked.proves_release_number(3, 14));
    }
}
