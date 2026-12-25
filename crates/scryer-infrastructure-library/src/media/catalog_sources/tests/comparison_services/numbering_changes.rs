//! Which sources a hydration pass's numbering changes make due again, and
//! what the next round then says (PSC-107), on both engines.

use scryer_application::catalog_sources::CatalogNumberingChanges;
use scryer_application::{EpisodeWrite, ShowRepository};
use scryer_domain::{AnimeNumberingBridge, Episode, EpisodeType, NumberingBridgeSource};

use super::*;
use crate::media::catalog_sources::numbering_changes::{TITLES_PER_STATEMENT, affected_sql};
use crate::media::shows::store::ShowStore;

on_both_engines_with_catalog!(
    a_bridge_that_arrives_later_resolves_the_uncertain_offer,
    a_new_episode_recomputes_only_the_sources_that_offer_it,
    a_removed_bridge_recomputes_the_offers_it_translated,
    a_literal_season_recomputes_the_offers_translated_into_another,
    decisions_survive_and_settle_with_the_new_numbering,
    homonyms_the_comparison_drops_are_not_affected,
    only_complete_and_running_comparisons_are_asked_again,
    a_large_pass_asks_each_source_once,
    the_affected_read_is_served_by_indexes,
    a_change_outlives_the_process_that_wrote_it,
    a_running_round_restarts_for_offers_it_has_not_written,
    a_padded_season_number_still_writes_its_season,
);

const TITLE: &str = "series-signal";

/// The release season 2 of [`TITLE`] is catalog S01E14 to S01E28.
async fn set_bridge(harness: &Harness) {
    let seasons = [AnimeCommunitySeason {
        index: 2,
        episode_count: Some(15),
        ranges: vec![AnimeCommunitySeasonRange {
            community_episode_start: 1,
            community_episode_end: Some(15),
            tvdb_season: 1,
            tvdb_episode_start: 14,
            tvdb_episode_end: Some(28),
        }],
        ..Default::default()
    }];
    harness
        .exec(
            "INSERT INTO title_anime_numbering_bridges
             (title_id, generated_on, updated_at, source, seasons_json)
             VALUES ({}, 'fixture', '2026-01-01T00:00:00Z', 'tmdb_release', {})",
            vec![
                SqlArg::Text(TITLE.to_owned()),
                SqlArg::Text(serde_json::to_string(&seasons).expect("seasons")),
            ],
        )
        .await;
}

async fn seed_series(harness: &Harness, episodes: &[u32]) {
    add_title(
        harness,
        TITLE,
        "Signal Fire",
        MediaFacet::Series,
        Some(2010),
    )
    .await;
    for episode in episodes {
        add_series_episode(harness, 1, *episode).await;
    }
}

async fn add_series_episode(harness: &Harness, season: u32, episode: u32) {
    add_episode(
        harness,
        &format!("ep-{season}-{episode}"),
        TITLE,
        &season.to_string(),
        &episode.to_string(),
    )
    .await;
}

fn list_of(names: &[&str]) -> Vec<u8> {
    let mut list = String::from("#EXTM3U\n");
    for (n, name) in names.iter().enumerate() {
        let kind = if name.contains(" S0") {
            "series"
        } else {
            "movie"
        };
        let _ = write!(
            list,
            "#EXTINF:-1 group-title=\"{kind}\",{name}\n\
             https://example.invalid/{kind}/{USER}/{PASS}/{n}.mkv\n"
        );
    }
    list.into_bytes()
}

async fn area_over(harness: &Harness) -> Area {
    let collector = Arc::new(CatalogLocalFactsStore::new(harness.datastore.clone()));
    Area::with_collector(harness, collector).recovered().await
}

/// A source with `names` as its active snapshot: `(source id, snapshot id)`.
async fn source_of(area: &Area, name: &str, names: &[&str]) -> (String, String) {
    let source = area.source(name).await;
    let snapshot = snapshot_of(&area.sync(&source.id, list_of(names), false).await);
    (source.id, snapshot)
}

async fn tick(area: &Area) {
    let report = area.runtime.job.tick().await.expect("the tick runs");
    assert!(!report.has_failures(), "{report:?}");
}

fn bridge_changed() -> CatalogNumberingChanges {
    let mut changes = CatalogNumberingChanges::default();
    changes.bridge_changed(TITLE);
    changes
}

fn created(episodes: &[(i64, i64)]) -> CatalogNumberingChanges {
    let mut changes = CatalogNumberingChanges::default();
    changes.episodes_created(TITLE, episodes.iter().copied());
    changes
}

async fn recompute(area: &Area, changes: &CatalogNumberingChanges) -> Vec<String> {
    let mut requested = area
        .runtime
        .comparison
        .recompute_affected(changes)
        .await
        .expect("the affected sources are asked again");
    requested.sort();
    requested
}

async fn a_bridge_that_arrives_later_resolves_the_uncertain_offer(harness: &Harness) {
    seed_series(harness, &[1, 18]).await;
    let area = area_over(harness).await;
    let (source, snapshot) = source_of(&area, "Uploaded", &["Signal Fire S02E05"]).await;
    let (_, literal) = source_of(&area, "Literal pairs", &["Signal Fire S01E01"]).await;
    let (_, outside) = source_of(&area, "Outside the bridge", &["Signal Fire S02E16"]).await;
    let (_, unrelated) = source_of(&area, "Unrelated", &["Other Show S02E05"]).await;
    tick(&area).await;
    let key = key_at(harness, &snapshot, 1).await;
    let before = match_of(harness, &snapshot, &key).await;
    assert_eq!(before.verdict, "uncertain");
    assert_eq!(
        before.reason_code.as_deref(),
        Some(refusal::COMPARE_EPISODE_UNKNOWN)
    );

    set_bridge(harness).await;
    assert_eq!(recompute(&area, &bridge_changed()).await, [source]);
    tick(&area).await;

    let after = match_of(harness, &snapshot, &key).await;
    assert_eq!(after.verdict, "missing");
    assert_eq!(after.target_episode_id.as_deref(), Some("ep-1-18"));
    assert_eq!(after.run, 2);
    for snapshot in [literal, outside, unrelated] {
        assert_eq!(comparison_of(harness, &snapshot).await.run, 1);
    }
}

async fn a_new_episode_recomputes_only_the_sources_that_offer_it(harness: &Harness) {
    seed_series(harness, &[1]).await;
    set_bridge(harness).await;
    let area = area_over(harness).await;
    let (literal, literal_snapshot) =
        source_of(&area, "Catalog pairs", &["Signal Fire S01E18"]).await;
    let (release, release_snapshot) =
        source_of(&area, "Release pairs", &["Signal Fire S02E05"]).await;
    let (_, other) = source_of(&area, "Other pairs", &["Signal Fire S01E19"]).await;
    tick(&area).await;

    // An episode no source offers asks for nothing.
    add_series_episode(harness, 1, 2).await;
    area.store.clear();
    assert!(recompute(&area, &created(&[(1, 2)])).await.is_empty());
    assert!(area.store.writes().is_empty(), "{:?}", area.store.calls());

    add_series_episode(harness, 1, 18).await;
    let mut both = vec![literal, release];
    both.sort();
    assert_eq!(recompute(&area, &created(&[(1, 18)])).await, both);
    tick(&area).await;
    for snapshot in [literal_snapshot, release_snapshot] {
        let key = key_at(harness, &snapshot, 1).await;
        let row = match_of(harness, &snapshot, &key).await;
        assert_eq!(row.target_episode_id.as_deref(), Some("ep-1-18"));
    }
    assert_eq!(comparison_of(harness, &other).await.run, 1);
}

async fn a_removed_bridge_recomputes_the_offers_it_translated(harness: &Harness) {
    seed_series(harness, &[1, 18]).await;
    set_bridge(harness).await;
    let area = area_over(harness).await;
    let (source, snapshot) = source_of(&area, "Translated", &["Signal Fire S02E05"]).await;
    source_of(&area, "Literal", &["Signal Fire S01E01"]).await;
    tick(&area).await;
    let key = key_at(harness, &snapshot, 1).await;
    assert_eq!(match_of(harness, &snapshot, &key).await.verdict, "missing");

    harness
        .exec("DELETE FROM title_anime_numbering_bridges", vec![])
        .await;
    assert_eq!(recompute(&area, &bridge_changed()).await, [source]);
    tick(&area).await;
    let after = match_of(harness, &snapshot, &key).await;
    assert_eq!(after.verdict, "uncertain");
    assert_eq!(after.target_episode_id, None);
}

/// Once the catalog writes season 2, the bridge no longer translates it, even
/// for an offer whose own episode is not there yet.
async fn a_literal_season_recomputes_the_offers_translated_into_another(harness: &Harness) {
    seed_series(harness, &[1, 18]).await;
    set_bridge(harness).await;
    let area = area_over(harness).await;
    let (source, snapshot) = source_of(&area, "Translated", &["Signal Fire S02E05"]).await;
    tick(&area).await;

    add_series_episode(harness, 2, 1).await;
    assert_eq!(recompute(&area, &created(&[(2, 1)])).await, [source]);
    tick(&area).await;
    let key = key_at(harness, &snapshot, 1).await;
    let after = match_of(harness, &snapshot, &key).await;
    assert_eq!(after.verdict, "uncertain");
    assert_eq!(after.target_episode_id, None);
}

async fn decisions_survive_and_settle_with_the_new_numbering(harness: &Harness) {
    seed_series(harness, &[1, 18]).await;
    add_title(
        harness,
        "series-other",
        "Harbor Watch",
        MediaFacet::Series,
        None,
    )
    .await;
    add_episode(harness, "ep-other", "series-other", "1", "1").await;
    let area = area_over(harness).await;
    // Accepted as the series, under a name the catalog does not know.
    let (accepted, accepted_snapshot) =
        source_of(&area, "Accepted title", &["Beacon Night S02E05"]).await;
    let (_, pinned_snapshot) = source_of(&area, "Accepted episode", &["Signal Fire S02E05"]).await;
    let (_, rejected_snapshot) = source_of(&area, "Rejected", &["Signal Fire S02E05"]).await;
    let (ignored, ignored_snapshot) = source_of(&area, "Ignored", &["Signal Fire S02E05"]).await;
    let mut decided = Vec::new();
    for (snapshot, target, decision) in [
        (
            &accepted_snapshot,
            Some((TITLE, None)),
            ReviewDecision::Accept,
        ),
        (
            &pinned_snapshot,
            Some(("series-other", Some("ep-other"))),
            ReviewDecision::Accept,
        ),
        (&rejected_snapshot, None, ReviewDecision::Reject),
        (&ignored_snapshot, None, ReviewDecision::Ignore),
    ] {
        let source_id = harness
            .rows(
                "SELECT source_id FROM ps_catalog_source_snapshots WHERE id = {}",
                &[SqlArg::Text(snapshot.clone())],
            )
            .await[0]
            .text("source_id")
            .expect("source id");
        let key = key_at(harness, snapshot, 1).await;
        let input = DecideInput {
            target_title_id: target.map(|(title, _)| title.to_owned()),
            target_episode_id: target.and_then(|(_, episode)| episode.map(str::to_owned)),
            ..decide(&source_id, &key, decision)
        };
        area.runtime
            .comparison
            .decide(input, "user")
            .await
            .expect("the decision is stored");
        decided.push((snapshot.clone(), key));
    }
    tick(&area).await;
    let stored = "SELECT source_id, offer_key, decision, target_title_id, target_episode_id
                    FROM ps_catalog_review_decisions ORDER BY source_id";
    let decisions = |rows: Vec<SqlRow>| {
        rows.iter()
            .map(|row| {
                (
                    row.text("offer_key").expect("key"),
                    row.text("decision").expect("decision"),
                    row.opt_text("target_title_id").expect("title"),
                    row.opt_text("target_episode_id").expect("episode"),
                )
            })
            .collect::<Vec<_>>()
    };
    let before = decisions(harness.rows(stored, &[]).await);

    set_bridge(harness).await;
    let mut expected = vec![accepted, ignored];
    expected.sort();
    assert_eq!(recompute(&area, &bridge_changed()).await, expected);
    tick(&area).await;

    assert_eq!(decisions(harness.rows(stored, &[]).await), before);
    let mut rows = Vec::new();
    for (snapshot, key) in &decided {
        let row = match_of(harness, snapshot, key).await;
        rows.push((
            row.decision.expect("applied"),
            row.verdict,
            row.target_episode_id,
            row.in_plan,
        ));
    }
    let row = |decision: &str, verdict: &str, episode: Option<&str>, in_plan| {
        (
            decision.to_owned(),
            verdict.to_owned(),
            episode.map(str::to_owned),
            in_plan,
        )
    };
    assert_eq!(
        rows,
        [
            row("accept", "missing", Some("ep-1-18"), 1),
            row("accept", "missing", Some("ep-other"), 1),
            row("reject", "not_in_catalog", None, 0),
            row("ignore", "missing", Some("ep-1-18"), 0),
        ]
    );
}

async fn homonyms_the_comparison_drops_are_not_affected(harness: &Harness) {
    seed_series(harness, &[1]).await;
    let area = area_over(harness).await;
    source_of(
        &area,
        "Homonyms",
        &["Signal Fire (2010)", "Signal Fire (1985) S01E02"],
    )
    .await;
    tick(&area).await;
    let years = harness
        .rows(
            "SELECT CAST(year AS BIGINT) AS year FROM ps_catalog_offers
              WHERE season_number IS NOT NULL",
            &[],
        )
        .await;
    assert_eq!(years[0].opt_i64("year").expect("year"), Some(1985));

    add_series_episode(harness, 1, 2).await;
    assert!(recompute(&area, &created(&[(1, 2)])).await.is_empty());
}

async fn only_complete_and_running_comparisons_are_asked_again(harness: &Harness) {
    seed_series(harness, &[1, 18]).await;
    let area = area_over(harness).await;
    let (source, snapshot) = source_of(&area, "States", &["Signal Fire S02E05"]).await;
    tick(&area).await;
    set_bridge(harness).await;

    for (status, asked) in [
        ("complete", true),
        ("running", true),
        ("pending", false),
        ("failed", false),
    ] {
        harness
            .exec(
                "UPDATE ps_catalog_source_snapshots SET comparison_status = {} WHERE id = {}",
                vec![
                    SqlArg::Text(status.to_owned()),
                    SqlArg::Text(snapshot.clone()),
                ],
            )
            .await;
        area.store.clear();
        let requested = recompute(&area, &bridge_changed()).await;
        let expected = if asked { vec![source.clone()] } else { vec![] };
        assert_eq!(requested, expected, "{status}");
        assert_eq!(area.store.writes().len(), usize::from(asked), "{status}");
    }
}

async fn a_large_pass_asks_each_source_once(harness: &Harness) {
    seed_series(harness, &[1, 2, 18]).await;
    let area = area_over(harness).await;
    let (first, _) = source_of(
        &area,
        "First",
        &[
            "Signal Fire S01E02",
            "Signal Fire S01E18",
            "Tide Line S01E01",
        ],
    )
    .await;
    let (second, _) = source_of(&area, "Second", &["Tide Line S01E01"]).await;
    add_title(harness, "zz-tide", "Tide Line", MediaFacet::Series, None).await;
    tick(&area).await;

    let mut changes = created(&[(1, 2), (1, 18)]);
    changes.episodes_created("zz-tide", [(1, 1)]);
    for number in 0..TITLES_PER_STATEMENT * 2 {
        changes.episodes_created(&format!("title-{number}"), [(1, 1)]);
    }
    area.store.clear();
    let mut both = vec![first, second];
    both.sort();
    assert_eq!(recompute(&area, &changes).await, both);
    assert_eq!(
        area.store.writes(),
        ["request_recompute", "request_recompute"]
    );
    // Both are pending now, so another pass before the job's tick asks nothing.
    area.store.clear();
    assert!(recompute(&area, &changes).await.is_empty());
    assert!(area.store.writes().is_empty(), "{:?}", area.store.calls());
}

async fn the_affected_read_is_served_by_indexes(harness: &Harness) {
    let json = |value: serde_json::Value| SqlArg::Json(value);
    let plan = harness
        .plan(
            &affected_sql(harness.postgres_engine()),
            vec![
                json(serde_json::json!([["snap", "src"]])),
                json(serde_json::json!([[TITLE, "literal", 1, 1, 1, 1]])),
            ],
        )
        .await
        .join("\n");
    for index in [
        "idx_title_search_terms_title_kind_language",
        "ps_idx_catalog_offers_title",
        "ps_idx_catalog_decisions_target",
        "idx_episodes_title",
    ] {
        assert!(plan.contains(index), "{index} serves the read:\n{plan}");
    }
    for table in [
        "ps_catalog_offers",
        "ps_catalog_review_decisions",
        "episodes",
    ] {
        assert!(
            !plan.contains(&format!("Seq Scan on {table}")),
            "{table} is never scanned:\n{plan}"
        );
    }
}

fn shows(harness: &Harness) -> ShowStore {
    ShowStore::new(harness.datastore.clone())
}

/// Stores or clears the bridge as a hydration does; answers whether it changed.
async fn write_bridge(harness: &Harness, bridge: Option<&AnimeNumberingBridge>) -> bool {
    shows(harness)
        .replace_numbering_bridge_unless(TITLE, bridge, &[])
        .await
        .expect("the bridge is written")
}

/// The release season 2 of [`TITLE`] is catalog S01E14 to S01E28.
fn bridge() -> AnimeNumberingBridge {
    AnimeNumberingBridge {
        source: NumberingBridgeSource::TmdbRelease,
        generated_on: "fixture".to_owned(),
        seasons: vec![AnimeCommunitySeason {
            index: 2,
            episode_count: Some(15),
            ranges: vec![AnimeCommunitySeasonRange {
                community_episode_start: 1,
                community_episode_end: Some(15),
                tvdb_season: 1,
                tvdb_episode_start: 14,
                tvdb_episode_end: Some(28),
            }],
            ..Default::default()
        }],
        ..Default::default()
    }
}

fn episode(id: &str, season: &str, number: &str) -> Episode {
    Episode {
        id: id.to_owned(),
        title_id: TITLE.to_owned(),
        collection_id: None,
        episode_type: EpisodeType::Standard,
        episode_number: Some(number.to_owned()),
        season_number: Some(season.to_owned()),
        episode_label: None,
        title: None,
        air_date: None,
        duration_seconds: None,
        has_multi_audio: false,
        has_subtitle: false,
        is_filler: false,
        is_recap: false,
        absolute_number: None,
        contiguous_absolute_number: None,
        overview: None,
        tvdb_id: None,
        tmdb_id: None,
        image_url: None,
        monitored: true,
        layout: None,
        created_at: chrono::DateTime::from_timestamp(1_767_225_600, 0).expect("fixture instant"),
    }
}

/// Creates episodes as a hydration does.
async fn create_episodes(harness: &Harness, episodes: &[(u32, u32)]) {
    let writes = episodes
        .iter()
        .map(|(season, number)| {
            EpisodeWrite::Create(episode(
                &format!("ep-{season}-{number}"),
                &season.to_string(),
                &number.to_string(),
            ))
        })
        .collect();
    for written in shows(harness).apply_episode_writes(writes).await {
        written.expect("the episode is created");
    }
}

/// A round reads its facts before it writes its rows, so while it runs a
/// missing row does not mean the offer was not translated.
async fn a_running_round_restarts_for_offers_it_has_not_written(harness: &Harness) {
    seed_series(harness, &[1, 18]).await;
    set_bridge(harness).await;
    let area = area_over(harness).await;
    let (source, snapshot) = source_of(&area, "Translated", &["Signal Fire S02E05"]).await;
    tick(&area).await;
    harness.exec("DELETE FROM ps_catalog_matches", vec![]).await;
    harness
        .exec(
            "UPDATE ps_catalog_source_snapshots SET comparison_status = 'running' WHERE id = {}",
            vec![SqlArg::Text(snapshot)],
        )
        .await;
    assert!(write_bridge(harness, None).await);
    assert_eq!(recompute(&area, &bridge_changed()).await, [source]);
}

/// The comparison reads a season stored as `02` as season 2, so a bridge does
/// not translate it and its arrival moves nothing.
async fn a_padded_season_number_still_writes_its_season(harness: &Harness) {
    seed_series(harness, &[1, 18]).await;
    add_episode(harness, "ep-padded", TITLE, "02", "01").await;
    let area = area_over(harness).await;
    source_of(&area, "Literal season", &["Signal Fire S02E05"]).await;
    tick(&area).await;

    set_bridge(harness).await;
    assert!(recompute(&area, &bridge_changed()).await.is_empty());
}

/// The process stops between the catalog's write and the end of the pass, or
/// the pass is cancelled: nothing settles, and hydrating the same metadata
/// again changes nothing. The next tick picks the changes up.
async fn a_change_outlives_the_process_that_wrote_it(harness: &Harness) {
    seed_series(harness, &[1]).await;
    let area = area_over(harness).await;
    let (_, episode_snapshot) = source_of(&area, "Episode", &["Signal Fire S01E18"]).await;
    let (_, bridge_snapshot) = source_of(&area, "Bridge", &["Signal Fire S02E05"]).await;
    let (_, untouched) = source_of(&area, "Untouched", &["Signal Fire S01E01"]).await;
    tick(&area).await;

    create_episodes(harness, &[(1, 18)]).await;
    set_bridge(harness).await;
    drop(area);

    let restarted = area_over(harness).await;
    assert!(!write_bridge(harness, Some(&bridge())).await);
    assert!(
        restarted
            .runtime
            .job
            .has_work()
            .await
            .expect("the job reads its work")
    );
    tick(&restarted).await;
    for snapshot in [episode_snapshot, bridge_snapshot] {
        let key = key_at(harness, &snapshot, 1).await;
        let row = match_of(harness, &snapshot, &key).await;
        assert_eq!(row.target_episode_id.as_deref(), Some("ep-1-18"));
    }
    assert_eq!(comparison_of(harness, &untouched).await.run, 1);
    assert!(
        !restarted
            .runtime
            .job
            .has_work()
            .await
            .expect("the job reads its work")
    );
}
