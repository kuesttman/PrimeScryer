//! The numbering changes of the catalog, and the sources they make due again.
//!
//! The store of the shows records here, in the transaction of its own write,
//! every episode it creates, renumbers or folds into another and every
//! numbering bridge it changes, so a change is on record exactly when it is in
//! the catalog. Without a source to compare nothing is recorded.
//!
//! Settling turns the records into the season and episode numbers whose offers
//! they can move, by the comparison's own rules (`catalog_local_facts`): a
//! created episode moves the offers of its number and, through a TMDB release
//! bridge, the offers of the release number it is known by; a changed bridge
//! moves the offers of the release numbers it translates and the ones it
//! translated before. An episode that left its number moves the offers of the
//! old and the new one, and what the bridge translates with them: a number
//! nothing carries any more is the bridge's to answer. A source is affected when its active snapshot has such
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
    /// Season and episode of the episodes created, and the numbers episodes
    /// left or moved to.
    created_episodes: BTreeSet<(i64, i64)>,
    /// The stored bridge was written, replaced or cleared, or an episode left
    /// its number, which changes what the bridge translates.
    bridge_changed: bool,
}

/// Records that the title's stored numbering bridge changed, in the
/// transaction that changes it.
pub(in crate::media) async fn record_bridge_change_tx(
    tx: &mut SqlTx<'_>,
    title_id: &str,
) -> AppResult<()> {
    record_change_tx(tx, title_id, true, &BTreeSet::new()).await
}

/// Records the episodes created, in the transaction that creates them: one
/// row per title. An episode without a number moves no offer.
pub(in crate::media) async fn record_created_episodes_tx<'a>(
    tx: &mut SqlTx<'_>,
    episodes: impl IntoIterator<Item = &'a Episode>,
) -> AppResult<()> {
    let mut created = BTreeMap::<&str, BTreeSet<(i64, i64)>>::new();
    for episode in episodes {
        if let Some(number) = number_of(
            episode.season_number.as_deref(),
            episode.episode_number.as_deref(),
        ) {
            created
                .entry(episode.title_id.as_str())
                .or_default()
                .insert(number);
        }
    }
    for (title_id, numbers) in created {
        record_change_tx(tx, title_id, false, &numbers).await?;
    }
    Ok(())
}

/// The season and episode an offer can name; none without both numbers.
fn number_of(season: Option<&str>, episode: Option<&str>) -> Option<(i64, i64)> {
    Some((
        season.and_then(stored_number)?,
        episode.and_then(stored_number)?,
    ))
}

/// The numbers one transaction takes from or gives to episodes that already
/// existed, by title.
#[derive(Debug, Default)]
pub(in crate::media) struct MovedNumbers(BTreeMap<String, BTreeSet<(i64, i64)>>);

impl MovedNumbers {
    /// Adds the old and the new number of an episode, when they differ: the
    /// same number spelled another way moves no offer.
    pub(in crate::media) fn renumbered(&mut self, before: &Episode, after: &Episode) {
        let number = |episode: &Episode| {
            number_of(
                episode.season_number.as_deref(),
                episode.episode_number.as_deref(),
            )
        };
        if number(before) != number(after) {
            self.add(&after.title_id, [number(before), number(after)]);
        }
    }

    /// Adds the numbers of a row that goes and of the row that takes it in,
    /// each as stored `(season, episode)`.
    pub(in crate::media) fn folded(
        &mut self,
        title_id: &str,
        rows: [&(Option<String>, Option<String>); 2],
    ) {
        self.add(
            title_id,
            rows.map(|(season, episode)| number_of(season.as_deref(), episode.as_deref())),
        );
    }

    fn add(&mut self, title_id: &str, numbers: [Option<(i64, i64)>; 2]) {
        let mut numbers = numbers.into_iter().flatten().peekable();
        if numbers.peek().is_some() {
            self.0
                .entry(title_id.to_owned())
                .or_default()
                .extend(numbers);
        }
    }
}

/// Records the numbers moved, in the transaction that moves them: one row per
/// title, and none when nothing moved.
pub(in crate::media) async fn record_moved_numbers_tx(
    tx: &mut SqlTx<'_>,
    moved: &MovedNumbers,
) -> AppResult<()> {
    for (title_id, numbers) in &moved.0 {
        record_change_tx(tx, title_id, true, numbers).await?;
    }
    Ok(())
}

async fn record_change_tx(
    tx: &mut SqlTx<'_>,
    title_id: &str,
    bridge_changed: bool,
    created_episodes: &BTreeSet<(i64, i64)>,
) -> AppResult<()> {
    tx.execute(
        "INSERT INTO ps_catalog_numbering_changes
             (id, title_id, bridge_changed, created_episodes)
         SELECT {}, {}, {}, {}
          WHERE EXISTS (SELECT 1 FROM ps_catalog_sources WHERE archived_at IS NULL)",
        &[
            SqlArg::Text(uuid::Uuid::new_v4().to_string()),
            SqlArg::Text(title_id.to_owned()),
            SqlArg::I64(i64::from(bridge_changed)),
            SqlArg::Text(serde_json::to_string(created_episodes).map_err(repo_err)?),
        ],
    )
    .await?;
    Ok(())
}

/// Which offers of a number range a change can move.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Rule {
    /// Any offer with the number: an episode with it was created.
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
                change.created_episodes.extend(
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
