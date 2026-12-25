//! The numbering changes of the catalog, and the sources they make due again.
//!
//! The store of the shows records here, in the transaction of its own write,
//! every episode it creates, gives another number or folds into another row
//! and every numbering bridge it changes, so a change is on record exactly when
//! it is in the catalog. Without a source to compare nothing is recorded.
//!
//! Settling turns the records into the season and episode numbers whose offers
//! they can move, by the comparison's own rules (`catalog_local_facts`): a
//! created episode moves the offers of its number and, through a TMDB release
//! bridge, the offers of the release number it is known by; a renumbered one
//! does so for its old and its new number; a changed bridge
//! moves the offers of the release numbers it translates and the ones it
//! translated before. A source is affected when its active snapshot has such
//! an offer under a name of the title, or accepted as the title by the
//! operator.
//!
//! Records are settled in batches of [`CHANGES_PER_BATCH`]. Each costs the
//! same few statements, whatever the number of episodes, offers or sources,
//! and one transaction that sets the affected comparisons to `pending` and
//! deletes the records. A source already pending is not looked at again, so
//! no batch asks it twice. Without records, one read is all there is.

use std::collections::{BTreeMap, BTreeSet};

use scryer_application::AppResult;
use scryer_application::catalog_sources::domain::MAX_SOURCES;
use scryer_domain::{Episode, NumberingBridge};
use serde_json::json;

use super::CatalogSourceStore;
use crate::media::catalog_local_facts::{
    non_standard_episode_types, number_spellings_sql, release_bridges, stored_number,
};
use crate::queries::sql_runtime::{SqlArg, SqlExec, SqlRuntime, SqlTx, repo_err};

/// Records one batch settles.
pub(super) const CHANGES_PER_BATCH: usize = 500;

/// Past every season and episode number an offer may carry.
const LAST_NUMBER: i64 = 99_999;

/// The active snapshots whose comparison already read the numbering, at most
/// one for each of the [`MAX_SOURCES`] an instance may have, served by
/// `ps_idx_catalog_snapshots_one_active`.
fn compared_sql() -> String {
    format!(
        "SELECT id, source_id, comparison_status = 'running' AS running
           FROM ps_catalog_source_snapshots
          WHERE status = 'active' AND comparison_status IN ('complete', 'running')
          ORDER BY source_id LIMIT {MAX_SOURCES}"
    )
}

/// The numbering changes recorded for one title.
#[derive(Debug, Default)]
struct TitleChange {
    /// Season and episode of the episodes created, and of the renumbered ones
    /// before and after.
    episodes: BTreeSet<(i64, i64)>,
    /// The stored bridge was written, replaced or cleared.
    bridge_changed: bool,
}

/// Records that the title's stored numbering bridge changed, in the
/// transaction that changes it.
pub(in crate::media) async fn record_bridge_change_tx(
    tx: &mut SqlTx<'_>,
    title_id: &str,
) -> AppResult<()> {
    record_changes_tx(tx, std::iter::once((title_id, true, &BTreeSet::new()))).await
}

/// A season and an episode number as the catalog stores them.
type StoredNumbers<'a> = (Option<&'a str>, Option<&'a str>);

/// The season and episode numbers that entered or left the catalog in one
/// transaction, by title: collected with the writes and recorded before the
/// transaction ends, all titles in one statement.
#[derive(Debug, Default)]
pub(in crate::media) struct EpisodeNumberChanges(BTreeMap<String, BTreeSet<(i64, i64)>>);

impl EpisodeNumberChanges {
    /// An episode was created. Without a number it moves no offer.
    pub(in crate::media) fn created(&mut self, episode: &Episode) {
        self.renumbered(
            &episode.title_id,
            (None, None),
            (
                episode.season_number.as_deref(),
                episode.episode_number.as_deref(),
            ),
        );
    }

    /// An episode of the title went from one number to another. The offers of
    /// both move: those of the old one lost their episode, those of the new
    /// one gained it. Another spelling of the same number is no change.
    pub(in crate::media) fn renumbered(
        &mut self,
        title_id: &str,
        before: StoredNumbers<'_>,
        after: StoredNumbers<'_>,
    ) {
        let pair = |(season, episode): StoredNumbers<'_>| {
            Some((stored_number(season?)?, stored_number(episode?)?))
        };
        let (before, after) = (pair(before), pair(after));
        if before != after {
            self.0
                .entry(title_id.to_owned())
                .or_default()
                .extend(before.into_iter().chain(after));
        }
    }

    /// Records the changes, in the transaction that wrote them. Without
    /// changes no statement runs.
    pub(in crate::media) async fn record_tx(self, tx: &mut SqlTx<'_>) -> AppResult<()> {
        let changes = self
            .0
            .iter()
            .map(|(title_id, numbers)| (title_id.as_str(), false, numbers));
        record_changes_tx(tx, changes).await
    }
}

/// One row per title, in one statement.
async fn record_changes_tx<'a>(
    tx: &mut SqlTx<'_>,
    changes: impl Iterator<Item = (&'a str, bool, &'a BTreeSet<(i64, i64)>)>,
) -> AppResult<()> {
    let mut rows = Vec::new();
    for (title_id, bridge_changed, numbers) in changes {
        rows.push(json!([
            uuid::Uuid::new_v4().to_string(),
            title_id,
            i64::from(bridge_changed),
            serde_json::to_string(numbers).map_err(repo_err)?,
        ]));
    }
    if rows.is_empty() {
        return Ok(());
    }
    let expand = match tx {
        SqlTx::Sqlite(_) => "json_each",
        SqlTx::Postgres(_) => "jsonb_array_elements",
    };
    tx.execute(
        &format!(
            "INSERT INTO ps_catalog_numbering_changes
                 (id, title_id, bridge_changed, created_episodes)
             SELECT value ->> 0, value ->> 1, CAST(value ->> 2 AS INTEGER), value ->> 3
               FROM {expand}({{}})
              WHERE EXISTS (SELECT 1 FROM ps_catalog_sources WHERE archived_at IS NULL)"
        ),
        &[SqlArg::Json(rows.into())],
    )
    .await?;
    Ok(())
}

/// Which offers of a number range a change can move.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Rule {
    /// Any offer with the number: an episode took it or left it.
    Literal,
    /// Offers a bridge may translate: the catalog has neither the pair nor a
    /// regular episode in its season.
    Release,
    /// Offers that point at an episode with another number, so a bridge
    /// translated them: the pair itself is not in the catalog. While a round
    /// runs, its rows are not all written yet, so any offer of the range
    /// without the pair counts.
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
fn moved_numbers(change: &TitleChange, bridge: Option<&NumberingBridge>) -> Vec<Numbers> {
    let ranges = bridge.map(release_ranges).unwrap_or_default();
    let episodes = &change.episodes;
    let mut numbers = runs(Rule::Literal, episodes);
    let released = episodes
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
        // A season the catalog now writes is no longer translated, and one
        // that lost its last regular episode is translated again.
        let seasons = episodes.iter().map(|(season, _)| *season);
        for season in seasons.collect::<BTreeSet<_>>() {
            numbers.push(Numbers {
                rule: Rule::Translated,
                seasons: (season, season),
                episodes: (0, LAST_NUMBER),
            });
            numbers.extend(
                ranges
                    .iter()
                    .filter(|range| range.season == season)
                    .map(|range| Numbers {
                        rule: Rule::Release,
                        seasons: (season, season),
                        episodes: (range.first, range.last),
                    }),
            );
        }
    }
    numbers
}

/// Ends a correlated `EXISTS`, so PostgreSQL answers it row by row through an
/// index. Without statistics, as after a restore, it would rather hash the
/// whole table once.
const EACH: &str = "LIMIT 1 OFFSET 0";

/// The affected sources among the watched ones. Binds, both as JSON, the
/// watched, each `[snapshot id, source id, 1 while its round runs]`, and the
/// moved numbers, each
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
        // The planner guesses a hundred changed titles and would read every
        // term to join them; given their ids, it seeks each title.
        (
            "jsonb_array_elements",
            "NOT s.derived AND s.title_id = ANY (ARRAY(SELECT title_id FROM changed))",
        )
    } else {
        ("json_each", "s.derived = 0")
    };
    let non_standard = non_standard_episode_types();
    let pair = format!(
        "ep.title_id = c.title_id AND ep.season_number IN ({})",
        number_spellings_sql("o.season_number")
    );
    let number = format!(
        "ep.episode_number IN ({})",
        number_spellings_sql("o.episode_number")
    );
    let moved = format!(
        "o.season_number BETWEEN c.first_season AND c.last_season \
         AND o.episode_number BETWEEN c.first_episode AND c.last_episode \
         AND (c.rule = 'literal' \
         OR (c.rule = 'release' AND o.kind = 'episode' \
             AND NOT EXISTS (SELECT 1 FROM episodes ep WHERE {pair} \
                 AND ({number} OR ep.episode_type NOT IN ({non_standard})) {EACH})) \
         OR (c.rule = 'translated' AND o.kind = 'episode' \
             AND (w.running = 1 OR EXISTS (SELECT 1 FROM ps_catalog_matches m \
                 WHERE m.offer_id = o.id AND m.target_episode_id IS NOT NULL {EACH})) \
             AND NOT EXISTS (SELECT 1 FROM episodes ep WHERE {pair} AND {number} {EACH})))"
    );
    format!(
        "WITH watched AS (SELECT value ->> 0 AS snapshot_id, value ->> 1 AS source_id, \
             CAST(value ->> 2 AS BIGINT) AS running \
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
                 AND d.decision <> 'ignore' {EACH}) \
             AND {moved} {EACH}) \
         OR EXISTS (SELECT 1 FROM changed c CROSS JOIN ps_catalog_review_decisions d \
             CROSS JOIN ps_catalog_offers o \
             WHERE d.target_title_id = c.title_id AND d.source_id = w.source_id \
             AND d.decision = 'accept' AND d.target_episode_id IS NULL \
             AND o.snapshot_id = w.snapshot_id AND o.offer_key = d.offer_key \
             AND {moved} {EACH})"
    )
}

impl CatalogSourceStore {
    /// See `CatalogComparisonRepository::has_numbering_changes`.
    pub(super) async fn numbering_changes_recorded(&self) -> AppResult<bool> {
        let recorded = SqlRuntime::fetch_optional(
            self.datastore.read_exec(),
            "SELECT id FROM ps_catalog_numbering_changes LIMIT 1",
            &[],
        )
        .await?;
        Ok(recorded.is_some())
    }

    /// See `CatalogComparisonRepository::settle_numbering_changes`.
    pub(super) async fn settle_recorded_changes(&self) -> AppResult<Vec<String>> {
        let sql = format!(
            "SELECT id, title_id, bridge_changed = 1 AS bridge_changed, created_episodes
               FROM ps_catalog_numbering_changes ORDER BY id LIMIT {CHANGES_PER_BATCH}"
        );
        let mut settled = Vec::new();
        loop {
            let rows = SqlRuntime::fetch_all(self.datastore.read_exec(), &sql, &[]).await?;
            let mut ids = Vec::with_capacity(rows.len());
            let mut changes = BTreeMap::<String, TitleChange>::new();
            for row in &rows {
                ids.push(row.text("id")?);
                let change = changes.entry(row.text("title_id")?).or_default();
                change.bridge_changed |= row.bool("bridge_changed")?;
                change.episodes.extend(
                    serde_json::from_str::<Vec<(i64, i64)>>(&row.text("created_episodes")?)
                        .map_err(repo_err)?,
                );
            }
            if !ids.is_empty() {
                let affected = self.affected_sources(&changes).await?;
                self.settle_batch(ids, affected.clone()).await?;
                settled.extend(affected);
            }
            // Records written meanwhile settle with the pass that wrote them.
            if rows.len() < CHANGES_PER_BATCH {
                return Ok(settled);
            }
        }
    }

    /// Sets the comparisons of `sources` to `pending` and deletes the records
    /// `ids`, together. A comparison that left `complete` and `running` since
    /// the read is left as it is.
    async fn settle_batch(&self, ids: Vec<String>, sources: Vec<String>) -> AppResult<()> {
        SqlRuntime::run_in_transaction(&self.datastore, "settle_numbering_changes", move |tx| {
            let (ids, sources) = (ids.clone(), sources.clone());
            Box::pin(async move {
                if !sources.is_empty() {
                    execute_listed(
                        tx,
                        "UPDATE ps_catalog_source_snapshots SET comparison_status = 'pending'
                          WHERE status = 'active'
                            AND comparison_status IN ('complete', 'running') AND source_id",
                        &sources,
                    )
                    .await?;
                }
                execute_listed(
                    tx,
                    "DELETE FROM ps_catalog_numbering_changes WHERE id",
                    &ids,
                )
                .await
            })
        })
        .await
    }

    /// The sources, by id, with an offer `changes` can move. The caller
    /// bounds the titles.
    async fn affected_sources(
        &self,
        changes: &BTreeMap<String, TitleChange>,
    ) -> AppResult<Vec<String>> {
        let mut watched = Vec::new();
        for row in &SqlRuntime::fetch_all(self.datastore.read_exec(), &compared_sql(), &[]).await? {
            watched.push(json!([
                row.text("id")?,
                row.text("source_id")?,
                i64::from(row.bool("running")?),
            ]));
        }
        if watched.is_empty() {
            return Ok(Vec::new());
        }
        let titles = changes.keys().cloned().collect::<Vec<_>>();
        let bridges = release_bridges(&self.datastore, &titles).await?;
        let moved = changes
            .iter()
            .flat_map(|(id, change)| {
                moved_numbers(change, bridges.get(id))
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
        SqlRuntime::fetch_all(
            self.datastore.read_exec(),
            &affected_sql(self.postgres()),
            &[SqlArg::Json(watched.into()), SqlArg::Json(moved.into())],
        )
        .await?
        .iter()
        .map(|row| row.text("source_id"))
        .collect()
    }
}

/// Runs `sql` followed by `IN (ids)`. The caller bounds the list.
async fn execute_listed(tx: &mut SqlTx<'_>, sql: &str, ids: &[String]) -> AppResult<()> {
    let placeholders = vec!["{}"; ids.len()].join(", ");
    let args = ids.iter().cloned().map(SqlArg::Text).collect::<Vec<_>>();
    SqlRuntime::execute(
        SqlExec::Tx(tx),
        &format!("{sql} IN ({placeholders})"),
        &args,
    )
    .await?;
    Ok(())
}
