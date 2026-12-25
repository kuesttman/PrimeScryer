//! The sources a hydration pass's numbering changes make due again.
//!
//! A change is turned into the season and episode numbers whose offers it can
//! move, by the comparison's own rules (`catalog_local_facts`): a created
//! episode moves the offers of its number and, through a TMDB release bridge,
//! the offers of the release number it is known by; a changed bridge moves
//! the offers of the release numbers it translates and the ones it translated
//! before. A source is affected when its active snapshot has such an offer
//! under a name of the title, or accepted as the title by the operator.
//!
//! One read finds the comparable snapshots, and nothing else is read when
//! there is none. Then each batch of [`TITLES_PER_STATEMENT`] titles costs two
//! statements, whatever the number of episodes, offers or sources: the bridges
//! of its titles, and the affected sources. A source found is left out of the
//! batches after it. Nothing is written.

use std::collections::{BTreeMap, BTreeSet};

use scryer_application::AppResult;
use scryer_application::catalog_sources::{CatalogNumberingChanges, TitleNumberingChange};
use scryer_domain::NumberingBridge;
use serde_json::json;

use super::CatalogSourceStore;
use crate::media::catalog_local_facts::{non_standard_episode_types, release_bridges};
use crate::queries::sql_runtime::{SqlArg, SqlRuntime};

/// Titles one batch reads.
pub(super) const TITLES_PER_STATEMENT: usize = 500;

/// Past every season and episode number an offer may carry.
const LAST_NUMBER: i64 = 99_999;

/// The active snapshots whose comparison already read the numbering, served
/// by `ps_idx_catalog_snapshots_one_active`.
const COMPARED_SQL: &str = "SELECT id, source_id FROM ps_catalog_source_snapshots
     WHERE status = 'active' AND comparison_status IN ('complete', 'running')
     ORDER BY source_id";

/// Which offers of a number range a change can move.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Rule {
    /// Any offer with the number: an episode with it was created.
    Literal,
    /// Offers a bridge may translate: the catalog has neither the pair nor a
    /// regular episode in its season.
    Release,
    /// Offers that point at an episode with another number, so a bridge
    /// translated them: the pair itself is not in the catalog.
    Translated,
}

impl Rule {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Literal => "literal",
            Self::Release => "release",
            Self::Translated => "translated",
        }
    }
}

/// Offers of `season` numbered `first` to `last`, under `rule`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Numbers {
    rule: Rule,
    seasons: (i64, i64),
    episodes: (i64, i64),
}

/// The ranges of consecutive episodes in `pairs`.
fn runs(rule: Rule, pairs: &BTreeSet<(i64, i64)>) -> Vec<Numbers> {
    let mut runs = Vec::<Numbers>::new();
    for &(season, episode) in pairs {
        match runs.last_mut() {
            Some(run) if run.seasons.0 == season && run.episodes.1 + 1 == episode => {
                run.episodes.1 = episode;
            }
            _ => runs.push(Numbers {
                rule,
                seasons: (season, season),
                episodes: (episode, episode),
            }),
        }
    }
    runs
}

/// A run of episodes as a release numbers it and as the catalog does.
struct ReleaseRange {
    season: i64,
    first: i64,
    last: i64,
    catalog_season: i64,
    catalog_first: i64,
}

fn release_ranges(bridge: &NumberingBridge) -> Vec<ReleaseRange> {
    let mut ranges = Vec::new();
    for season in bridge.seasons.iter().filter(|season| season.index > 0) {
        for range in &season.ranges {
            let first = i64::from(range.community_episode_start);
            let catalog_first = i64::from(range.tvdb_episode_start);
            let by_release = range.community_episode_end.map(i64::from);
            let by_catalog = range
                .tvdb_episode_end
                .map(|end| first + i64::from(end) - catalog_first);
            ranges.push(ReleaseRange {
                season: i64::from(season.index),
                first,
                last: by_release
                    .into_iter()
                    .chain(by_catalog)
                    .min()
                    .unwrap_or(LAST_NUMBER),
                catalog_season: i64::from(range.tvdb_season),
                catalog_first,
            });
        }
    }
    ranges
}

/// The offer numbers `change` can move, given the title's stored bridge.
fn moved_numbers(change: &TitleNumberingChange, bridge: Option<&NumberingBridge>) -> Vec<Numbers> {
    let ranges = bridge.map(release_ranges).unwrap_or_default();
    let created = &change.created_episodes;
    let mut numbers = runs(Rule::Literal, created);
    let released = created
        .iter()
        .flat_map(|&(season, episode)| {
            ranges.iter().filter_map(move |range| {
                let release = range.first + (episode - range.catalog_first);
                (range.catalog_season == season && (range.first..=range.last).contains(&release))
                    .then_some((range.season, release))
            })
        })
        .collect::<BTreeSet<_>>();
    numbers.extend(runs(Rule::Release, &released));
    if change.bridge_changed {
        numbers.extend(ranges.iter().map(|range| Numbers {
            rule: Rule::Release,
            seasons: (range.season, range.season),
            episodes: (range.first, range.last),
        }));
        numbers.push(Numbers {
            rule: Rule::Translated,
            seasons: (0, LAST_NUMBER),
            episodes: (0, LAST_NUMBER),
        });
    } else {
        // A season the catalog now writes is no longer translated.
        let seasons = created.iter().map(|(season, _)| *season);
        numbers.extend(
            seasons
                .collect::<BTreeSet<_>>()
                .into_iter()
                .map(|season| Numbers {
                    rule: Rule::Translated,
                    seasons: (season, season),
                    episodes: (0, LAST_NUMBER),
                }),
        );
    }
    numbers
}

/// The affected sources among the watched ones. Binds, both as JSON, the
/// watched `[snapshot id, source id]` pairs and the moved numbers, each
/// `[title id, rule, first season, last season, first episode, last episode]`.
///
/// The names are the title's own, as the comparison looks them up: a stored
/// name whole, or cut before its final year. A film offer carries no episode
/// number, so none is read. An offer the operator decided is left out unless
/// the decision still leaves the episode to the comparison: an `ignore`, or
/// an `accept` of the title without an episode, which may name an offer the
/// title's names do not. The text casts keep `episodes` sought by
/// `idx_episodes_title`; the other indexes are
/// `idx_title_search_terms_title_kind_language`,
/// `ps_idx_catalog_offers_title`, `ps_idx_catalog_decisions_target` and the
/// primary keys. The cross joins fix SQLite's order, from the changed titles
/// to the offers, and each change is tied to its own title's names, so an
/// offer is never weighed against the changes of other titles.
pub(super) fn affected_sql(postgres: bool) -> String {
    let (expand, own_name) = if postgres {
        ("jsonb_array_elements", "NOT s.derived")
    } else {
        ("json_each", "s.derived = 0")
    };
    let non_standard = non_standard_episode_types();
    let pair = "ep.title_id = c.title_id \
         AND ep.season_number = CAST(o.season_number AS TEXT)";
    let number = "ep.episode_number = CAST(o.episode_number AS TEXT)";
    let moved = format!(
        "o.season_number BETWEEN c.first_season AND c.last_season \
         AND o.episode_number BETWEEN c.first_episode AND c.last_episode \
         AND (c.rule = 'literal' \
         OR (c.rule = 'release' AND o.kind = 'episode' \
             AND NOT EXISTS (SELECT 1 FROM episodes ep WHERE {pair} \
                 AND ({number} OR ep.episode_type NOT IN ({non_standard})))) \
         OR (c.rule = 'translated' AND o.kind = 'episode' \
             AND EXISTS (SELECT 1 FROM ps_catalog_matches m \
                 WHERE m.offer_id = o.id AND m.target_episode_id IS NOT NULL) \
             AND NOT EXISTS (SELECT 1 FROM episodes ep WHERE {pair} AND {number})))"
    );
    format!(
        "WITH watched AS (SELECT value ->> 0 AS snapshot_id, value ->> 1 AS source_id \
             FROM {expand}({{}})), \
         changed AS MATERIALIZED (SELECT value ->> 0 AS title_id, value ->> 1 AS rule, \
             CAST(value ->> 2 AS BIGINT) AS first_season, \
             CAST(value ->> 3 AS BIGINT) AS last_season, \
             CAST(value ->> 4 AS BIGINT) AS first_episode, \
             CAST(value ->> 5 AS BIGINT) AS last_episode \
             FROM {expand}({{}})), \
         own_names AS (SELECT c.*, s.match_term, s.match_year, s.literal_term \
             FROM changed c CROSS JOIN title_search_terms s \
             WHERE s.title_id = c.title_id \
             AND s.term_kind IN ('name', 'alias', 'tagged_alias') AND {own_name}), \
         named AS MATERIALIZED (SELECT title_id, rule, first_season, last_season, \
             first_episode, last_episode, match_term AS form FROM own_names \
             UNION SELECT title_id, rule, first_season, last_season, \
             first_episode, last_episode, literal_term FROM own_names \
             WHERE match_year IS NOT NULL) \
         SELECT w.source_id AS source_id FROM watched w \
         WHERE EXISTS (SELECT 1 FROM named c CROSS JOIN ps_catalog_offers o \
             CROSS JOIN titles t \
             WHERE o.snapshot_id = w.snapshot_id AND o.title_normalized = c.form \
             AND c.form <> '' AND o.kind = 'episode' AND t.id = c.title_id \
             AND (o.year IS NULL OR t.year IS NULL OR ABS(o.year - t.year) < 2) \
             AND NOT EXISTS (SELECT 1 FROM ps_catalog_review_decisions d \
                 WHERE d.source_id = w.source_id AND d.offer_key = o.offer_key \
                 AND d.decision <> 'ignore') \
             AND {moved}) \
         OR EXISTS (SELECT 1 FROM changed c CROSS JOIN ps_catalog_review_decisions d \
             CROSS JOIN ps_catalog_offers o \
             WHERE d.target_title_id = c.title_id AND d.source_id = w.source_id \
             AND d.decision = 'accept' AND d.target_episode_id IS NULL \
             AND o.snapshot_id = w.snapshot_id AND o.offer_key = d.offer_key \
             AND {moved})"
    )
}

impl CatalogSourceStore {
    /// See `CatalogComparisonRepository::sources_affected_by_numbering`.
    pub(super) async fn affected_by_numbering(
        &self,
        changes: &CatalogNumberingChanges,
    ) -> AppResult<Vec<String>> {
        if changes.is_empty() {
            return Ok(Vec::new());
        }
        // Source id to active snapshot id: one active snapshot per source.
        let mut watched = BTreeMap::new();
        for row in &SqlRuntime::fetch_all(self.datastore.read_exec(), COMPARED_SQL, &[]).await? {
            watched.insert(row.text("source_id")?, row.text("id")?);
        }
        let sql = affected_sql(self.postgres());
        let titles = changes.titles().iter().collect::<Vec<_>>();
        let mut affected = Vec::new();
        for batch in titles.chunks(TITLES_PER_STATEMENT) {
            if watched.is_empty() {
                break;
            }
            let ids = batch
                .iter()
                .map(|(id, _)| (*id).clone())
                .collect::<Vec<_>>();
            let bridges = release_bridges(&self.datastore, &ids).await?;
            let moved = batch
                .iter()
                .flat_map(|(id, change)| {
                    moved_numbers(change, bridges.get(*id))
                        .into_iter()
                        .map(move |numbers| {
                            json!([
                                id,
                                numbers.rule.as_str(),
                                numbers.seasons.0,
                                numbers.seasons.1,
                                numbers.episodes.0,
                                numbers.episodes.1,
                            ])
                        })
                })
                .collect::<Vec<_>>();
            let snapshots = watched
                .iter()
                .map(|(source, snapshot)| json!([snapshot, source]))
                .collect::<Vec<_>>();
            let rows = SqlRuntime::fetch_all(
                self.datastore.read_exec(),
                &sql,
                &[SqlArg::Json(snapshots.into()), SqlArg::Json(moved.into())],
            )
            .await?;
            for row in &rows {
                let source_id = row.text("source_id")?;
                watched.remove(&source_id);
                affected.push(source_id);
            }
        }
        affected.sort();
        Ok(affected)
    }
}
