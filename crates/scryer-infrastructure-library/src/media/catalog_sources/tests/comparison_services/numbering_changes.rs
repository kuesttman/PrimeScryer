//! Which numbering changes the show store records, which sources they make due
//! again and what the next round then says (PSC-107), on both engines.

use scryer_application::{EpisodeMerge, EpisodeUpdate, EpisodeWrite, ShowRepository};
use scryer_domain::{AnimeNumberingBridge, Episode, EpisodeType, NumberingBridgeSource};

use super::*;
use crate::media::catalog_sources::numbering_changes::{CHANGES_PER_BATCH, affected_sql};
use crate::media::shows::store::ShowStore;
use crate::queries::sql_runtime::StoreDatastore;

on_both_engines_with_catalog!(
    a_bridge_that_arrives_later_resolves_the_uncertain_offer,
    a_change_outlives_the_process_that_wrote_it,
    only_real_changes_are_recorded,
    a_refused_episode_write_records_only_what_landed,
    a_new_episode_recomputes_only_the_sources_that_offer_it,
    a_renumbered_episode_recomputes_the_offers_of_both_numbers,
    a_season_left_without_episodes_is_translated_again,
    retiring_the_last_episode_recomputes_release_offers,
    one_batch_records_each_title_once,
    a_removed_bridge_recomputes_the_offers_it_translated,
    a_literal_season_recomputes_the_offers_translated_into_another,
    decisions_survive_and_settle_with_the_new_numbering,
    homonyms_the_comparison_drops_are_not_affected,
    only_complete_and_running_comparisons_are_asked_again,
    a_running_round_restarts_for_offers_it_has_not_written,
    a_padded_season_number_still_writes_its_season,
    a_large_pass_asks_each_source_once,
    the_affected_read_is_served_by_indexes,
);

const TITLE: &str = "series-signal";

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

async fn set_bridge(harness: &Harness) {
    assert!(write_bridge(harness, Some(&bridge())).await);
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

/// The recorded changes: title, whether the bridge changed, episodes.
async fn recorded(harness: &Harness) -> Vec<(String, bool, String)> {
    harness
        .rows(
            "SELECT title_id, bridge_changed = 1 AS bridge_changed, created_episodes
               FROM ps_catalog_numbering_changes ORDER BY title_id, bridge_changed",
            &[],
        )
        .await
        .iter()
        .map(|row| {
            (
                row.text("title_id").expect("title"),
                row.bool("bridge_changed").expect("flag"),
                row.text("created_episodes").expect("episodes"),
            )
        })
        .collect()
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

/// Ends a pass: settles the recorded changes and leaves none.
async fn settle(harness: &Harness, area: &Area) -> Vec<String> {
    let mut asked = area
        .store
        .settle_numbering_changes()
        .await
        .expect("the changes are settled");
    asked.sort();
    assert!(recorded(harness).await.is_empty());
    asked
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
    assert_eq!(settle(harness, &area).await, [source]);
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
    create_episodes(harness, &[(1, 2)]).await;
    assert!(settle(harness, &area).await.is_empty());

    create_episodes(harness, &[(1, 18)]).await;
    let mut both = vec![literal, release];
    both.sort();
    assert_eq!(settle(harness, &area).await, both);
    tick(&area).await;
    for snapshot in [literal_snapshot, release_snapshot] {
        let key = key_at(harness, &snapshot, 1).await;
        let row = match_of(harness, &snapshot, &key).await;
        assert_eq!(row.target_episode_id.as_deref(), Some("ep-1-18"));
    }
    assert_eq!(comparison_of(harness, &other).await.run, 1);
}

fn renumbering(season: &str, number: &str) -> EpisodeUpdate {
    EpisodeUpdate {
        season_number: Some(season.to_owned()),
        episode_number: Some(number.to_owned()),
        ..Default::default()
    }
}

/// The episode keeps its id, so the offer of its old number would keep the
/// link, and the offer of the new one would stay without an episode.
async fn a_renumbered_episode_recomputes_the_offers_of_both_numbers(harness: &Harness) {
    seed_series(harness, &[1, 3]).await;
    let area = area_over(harness).await;
    let (old, old_snapshot) = source_of(&area, "Old number", &["Signal Fire S01E03"]).await;
    let (new, new_snapshot) = source_of(&area, "New number", &["Signal Fire S01E04"]).await;
    let (_, other) = source_of(&area, "Other number", &["Signal Fire S01E01"]).await;
    tick(&area).await;
    let targets = async || {
        let mut targets = Vec::new();
        for snapshot in [&old_snapshot, &new_snapshot] {
            let key = key_at(harness, snapshot, 1).await;
            targets.push(match_of(harness, snapshot, &key).await.target_episode_id);
        }
        targets
    };
    let linked = Some("ep-1-3".to_owned());
    assert_eq!(targets().await, [linked.clone(), None]);
    let mut both = vec![old, new];
    both.sort();

    // The edit of one episode.
    shows(harness)
        .update_episode("ep-1-3", renumbering("1", "4"))
        .await
        .expect("the episode is renumbered");
    assert_eq!(settle(harness, &area).await, both);
    for snapshot in [&old_snapshot, &new_snapshot] {
        assert_eq!(comparison_of(harness, snapshot).await.status, "pending");
    }
    tick(&area).await;
    assert_eq!(targets().await, [None, linked.clone()]);

    // The same in a batch, back to where it was.
    let written = shows(harness)
        .apply_episode_writes(vec![EpisodeWrite::Update {
            episode_id: "ep-1-3".to_owned(),
            update: renumbering("1", "3"),
        }])
        .await;
    assert!(written[0].is_ok());
    assert_eq!(settle(harness, &area).await, both);
    tick(&area).await;
    assert_eq!(targets().await, [linked, None]);
    assert_eq!(comparison_of(harness, &other).await.run, 1);
}

/// While the catalog writes season 2 the bridge does not translate it. The
/// renumbering of its last episode ends that, for every offer of the season.
async fn a_season_left_without_episodes_is_translated_again(harness: &Harness) {
    seed_series(harness, &[1, 18]).await;
    add_series_episode(harness, 2, 1).await;
    set_bridge(harness).await;
    let area = area_over(harness).await;
    let (source, snapshot) = source_of(&area, "Release pairs", &["Signal Fire S02E05"]).await;
    tick(&area).await;
    let key = key_at(harness, &snapshot, 1).await;
    let before = match_of(harness, &snapshot, &key).await;
    assert_eq!(before.target_episode_id, None);

    shows(harness)
        .update_episode("ep-2-1", renumbering("1", "2"))
        .await
        .expect("the episode is renumbered");
    assert_eq!(settle(harness, &area).await, [source]);
    tick(&area).await;
    let after = match_of(harness, &snapshot, &key).await;
    assert_eq!(after.target_episode_id.as_deref(), Some("ep-1-18"));
}

async fn retiring_the_last_episode_recomputes_release_offers(harness: &Harness) {
    seed_series(harness, &[18]).await;
    add_series_episode(harness, 2, 1).await;
    set_bridge(harness).await;
    let area = area_over(harness).await;
    let (source, snapshot) = source_of(&area, "Release pairs", &["Signal Fire S02E05"]).await;
    tick(&area).await;
    let key = key_at(harness, &snapshot, 1).await;
    assert_eq!(
        match_of(harness, &snapshot, &key).await.target_episode_id,
        None
    );

    let retired = shows(harness)
        .merge_episodes(
            TITLE,
            &[EpisodeMerge {
                from: "ep-2-1".to_owned(),
                into: "ep-1-18".to_owned(),
            }],
        )
        .await
        .expect("the merge commits");
    assert_eq!(retired, ["ep-2-1"]);
    assert_eq!(
        recorded(harness).await,
        [(TITLE.to_owned(), false, "[[2,1]]".to_owned())]
    );
    assert_eq!(settle(harness, &area).await, [source]);
    tick(&area).await;
    let after = match_of(harness, &snapshot, &key).await;
    assert_eq!(after.target_episode_id.as_deref(), Some("ep-1-18"));
}

async fn one_batch_records_each_title_once(harness: &Harness) {
    seed_series(harness, &[1]).await;
    add_title(
        harness,
        "series-other",
        "Harbor Watch",
        MediaFacet::Series,
        None,
    )
    .await;
    let area = area_over(harness).await;
    area.source("Any").await;
    let other = |number: &str| Episode {
        title_id: "series-other".to_owned(),
        ..episode(&format!("other-{number}"), "1", number)
    };

    for written in shows(harness)
        .apply_episode_writes(vec![
            EpisodeWrite::Create(other("1")),
            EpisodeWrite::Create(episode("ep-1-2", "1", "2")),
            EpisodeWrite::Update {
                episode_id: "ep-1-1".to_owned(),
                update: renumbering("2", "7"),
            },
            EpisodeWrite::Create(other("2")),
        ])
        .await
    {
        written.expect("the write lands");
    }

    assert_eq!(
        recorded(harness).await,
        [
            ("series-other".to_owned(), false, "[[1,1],[1,2]]".to_owned()),
            (TITLE.to_owned(), false, "[[1,1],[1,2],[2,7]]".to_owned()),
        ]
    );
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

    assert!(write_bridge(harness, None).await);
    assert_eq!(settle(harness, &area).await, [source]);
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

    create_episodes(harness, &[(2, 1)]).await;
    assert_eq!(settle(harness, &area).await, [source]);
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
    assert_eq!(settle(harness, &area).await, expected);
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

    create_episodes(harness, &[(1, 2)]).await;
    assert!(settle(harness, &area).await.is_empty());
}

async fn set_status(harness: &Harness, snapshot: &str, status: &str) {
    harness
        .exec(
            "UPDATE ps_catalog_source_snapshots SET comparison_status = {} WHERE id = {}",
            vec![
                SqlArg::Text(status.to_owned()),
                SqlArg::Text(snapshot.to_owned()),
            ],
        )
        .await;
}

async fn only_complete_and_running_comparisons_are_asked_again(harness: &Harness) {
    seed_series(harness, &[1, 18]).await;
    let area = area_over(harness).await;
    let (source, snapshot) = source_of(&area, "States", &["Signal Fire S02E05"]).await;
    tick(&area).await;

    for (status, asked) in [
        ("complete", true),
        ("running", true),
        ("pending", false),
        ("failed", false),
    ] {
        write_bridge(harness, None).await;
        set_bridge(harness).await;
        set_status(harness, &snapshot, status).await;
        let expected = if asked { vec![source.clone()] } else { vec![] };
        assert_eq!(settle(harness, &area).await, expected, "{status}");
        let after = if asked { "pending" } else { status };
        assert_eq!(
            comparison_of(harness, &snapshot).await.status,
            after,
            "{status}"
        );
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
    settle(harness, &area).await;
    harness.exec("DELETE FROM ps_catalog_matches", vec![]).await;

    set_status(harness, &snapshot, "running").await;
    assert!(write_bridge(harness, None).await);
    assert_eq!(settle(harness, &area).await, [source]);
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
    assert!(settle(harness, &area).await.is_empty());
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
    assert!(recorded(harness).await.is_empty());
    assert!(
        !restarted
            .runtime
            .job
            .has_work()
            .await
            .expect("the job reads its work")
    );
}

/// Without a source nothing is recorded, and neither is a write that leaves
/// the bridge or the number of an episode as it was.
async fn only_real_changes_are_recorded(harness: &Harness) {
    seed_series(harness, &[1]).await;
    set_bridge(harness).await;
    create_episodes(harness, &[(1, 2)]).await;
    assert!(recorded(harness).await.is_empty(), "no source to compare");

    let area = area_over(harness).await;
    let (_, snapshot) = source_of(&area, "Any", &["Signal Fire S02E05"]).await;
    tick(&area).await;
    let mut same = bridge();
    same.generated_on = "another day".to_owned();
    assert!(!write_bridge(harness, Some(&same)).await);
    assert!(recorded(harness).await.is_empty(), "the same numbering");
    for update in [
        EpisodeUpdate {
            title: Some(Some("Another name".to_owned())),
            air_date: Some(Some("2010-01-02".to_owned())),
            monitored: Some(false),
            ..Default::default()
        },
        renumbering("01", "1"),
    ] {
        shows(harness)
            .update_episode("ep-1-1", update.clone())
            .await
            .expect("the edit lands");
        let update = EpisodeWrite::Update {
            episode_id: "ep-1-1".to_owned(),
            update,
        };
        assert!(shows(harness).apply_episode_writes(vec![update]).await[0].is_ok());
    }
    assert!(
        recorded(harness).await.is_empty(),
        "the same episode number"
    );
    assert!(settle(harness, &area).await.is_empty());
    assert_eq!(comparison_of(harness, &snapshot).await.status, "complete");

    create_episodes(harness, &[(1, 3), (1, 4)]).await;
    assert!(write_bridge(harness, None).await);
    assert!(!write_bridge(harness, None).await, "already cleared");
    assert_eq!(
        recorded(harness).await,
        [
            (TITLE.to_owned(), false, "[[1,3],[1,4]]".to_owned()),
            (TITLE.to_owned(), true, "[]".to_owned()),
        ]
    );
}

/// A refused write rolls its chunk back, records included, and the replay
/// records the writes that landed.
async fn a_refused_episode_write_records_only_what_landed(harness: &Harness) {
    seed_series(harness, &[1]).await;
    let area = area_over(harness).await;
    area.source("Any").await;

    let written = shows(harness)
        .apply_episode_writes(vec![
            EpisodeWrite::Create(episode("ep-1-2", "1", "2")),
            EpisodeWrite::Create(episode("ep-1-1", "1", "3")),
        ])
        .await;

    assert!(written[0].is_ok());
    assert!(written[1].is_err(), "the id is taken");
    assert_eq!(
        recorded(harness).await,
        [(TITLE.to_owned(), false, "[[1,2]]".to_owned())]
    );
}

async fn a_large_pass_asks_each_source_once(harness: &Harness) {
    seed_series(harness, &[1]).await;
    let area = area_over(harness).await;
    let (first, first_snapshot) = source_of(
        &area,
        "First",
        &["Signal Fire S01E02", "Signal Fire S01E18"],
    )
    .await;
    let (second, second_snapshot) = source_of(&area, "Second", &["Signal Fire S01E18"]).await;
    tick(&area).await;
    let record = |id: String, title: String, episodes: &str| {
        let args = vec![
            SqlArg::Text(id),
            SqlArg::Text(title),
            SqlArg::Text(episodes.to_owned()),
        ];
        harness.exec(
            "INSERT INTO ps_catalog_numbering_changes
                 (id, title_id, bridge_changed, created_episodes) VALUES ({}, {}, 0, {})",
            args,
        )
    };
    // The same title on both sides of the batch boundary, unknown titles
    // between.
    record("a".to_owned(), TITLE.to_owned(), "[[1,2]]").await;
    for number in 0..CHANGES_PER_BATCH {
        record(format!("b-{number}"), format!("title-{number}"), "[[1,1]]").await;
    }
    record("c".to_owned(), TITLE.to_owned(), "[[1,2],[1,18]]").await;

    let mut both = vec![first, second];
    both.sort();
    assert_eq!(settle(harness, &area).await, both);
    for snapshot in [&first_snapshot, &second_snapshot] {
        assert_eq!(comparison_of(harness, snapshot).await.status, "pending");
    }
    // Both are pending now, so another pass before the job's tick asks nothing.
    record("d".to_owned(), TITLE.to_owned(), "[[1,2],[1,18]]").await;
    assert!(settle(harness, &area).await.is_empty());
}

async fn the_affected_read_is_served_by_indexes(harness: &Harness) {
    let json = |value: serde_json::Value| SqlArg::Json(value);
    let plan = harness
        .plan(
            &affected_sql(harness.postgres_engine()),
            vec![
                json(serde_json::json!([["snap", "src", 0]])),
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
    // PostgreSQL names the table, SQLite the alias the statement gives it.
    for (table, alias) in [
        ("title_search_terms", "s"),
        ("titles", "t"),
        ("episodes", "ep"),
        ("ps_catalog_offers", "o"),
        ("ps_catalog_matches", "m"),
        ("ps_catalog_review_decisions", "d"),
    ] {
        assert!(
            plan.contains(&format!("SEARCH {alias} ")) || harness.postgres_engine(),
            "the statement reads {table} as {alias}:\n{plan}"
        );
        assert!(
            !plan.contains(&format!("Seq Scan on {table}"))
                && !plan.lines().any(|step| step
                    .trim_start()
                    .starts_with(&format!("SCAN {alias} "))
                    || step.trim() == format!("SCAN {alias}")),
            "{table} is never scanned:\n{plan}"
        );
    }
}

/// Another transaction that holds rows, and proof that a write waits for it.
struct Holder {
    pool: sqlx::PgPool,
    tx: sqlx::Transaction<'static, sqlx::Postgres>,
    pid: i32,
}

impl Holder {
    async fn begin(harness: &Harness) -> Self {
        let StoreDatastore::Postgres { pool } = &harness.datastore else {
            panic!("only PostgreSQL has concurrent writers");
        };
        let mut tx = pool.begin().await.expect("the holder begins");
        let pid = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *tx)
            .await
            .expect("the holder has a backend");
        Self {
            pool: pool.clone(),
            tx,
            pid,
        }
    }

    async fn run(&mut self, sql: &'static str) -> u64 {
        sqlx::query(sql)
            .execute(&mut *self.tx)
            .await
            .expect("the holder's statement runs")
            .rows_affected()
    }

    /// Returns once PostgreSQL reports a backend blocked by this transaction.
    async fn blocks_another(&self) {
        tokio::time::timeout(std::time::Duration::from_secs(120), async {
            loop {
                let blocked: bool = sqlx::query_scalar(
                    "SELECT EXISTS (SELECT 1 FROM pg_stat_activity
                                     WHERE $1 = ANY(pg_blocking_pids(pid)))",
                )
                .bind(self.pid)
                .fetch_one(&self.pool)
                .await
                .expect("the activity reads");
                if blocked {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the write waits for the holder");
    }
}

fn synopsis(text: &str) -> EpisodeUpdate {
    EpisodeUpdate {
        overview: Some(Some(text.to_owned())),
        ..Default::default()
    }
}

/// An edit that starts while a renumbering is uncommitted keeps the new
/// number: writing back the number it had read would undo the renumbering with
/// nothing recorded, and leave the comparisons on a number no episode has.
async fn an_edit_keeps_a_concurrent_renumbering(harness: &Harness, batched: bool) {
    seed_series(harness, &[1, 3]).await;
    let area = area_over(harness).await;
    let (source, snapshot) = source_of(&area, "New number", &["Signal Fire S01E04"]).await;
    tick(&area).await;
    let key = key_at(harness, &snapshot, 1).await;
    let before = match_of(harness, &snapshot, &key).await;
    assert_eq!(before.target_episode_id, None);

    let mut renumbering = Holder::begin(harness).await;
    let renumbered = renumbering
        .run("UPDATE episodes SET episode_number = '4' WHERE id = 'ep-1-3'")
        .await;
    assert_eq!(renumbered, 1);
    renumbering
        .run(
            "INSERT INTO ps_catalog_numbering_changes
                 (id, title_id, bridge_changed, created_episodes)
             VALUES ('renumbering', 'series-signal', 0, '[[1,3],[1,4]]')",
        )
        .await;
    let store = shows(harness);
    let edit = tokio::spawn(async move {
        let update = synopsis("Edited meanwhile");
        if batched {
            let episode_id = "ep-1-3".to_owned();
            store
                .apply_episode_writes(vec![EpisodeWrite::Update { episode_id, update }])
                .await
                .remove(0)
        } else {
            store.update_episode("ep-1-3", update).await
        }
    });
    renumbering.blocks_another().await;
    renumbering.tx.commit().await.expect("the number commits");

    let edited = edit.await.expect("the edit ends").expect("the edit lands");
    assert_eq!(edited.episode_number.as_deref(), Some("4"));
    let stored = shows(harness)
        .get_episode_by_id("ep-1-3")
        .await
        .expect("the episode reads")
        .expect("the episode exists");
    assert_eq!(stored.episode_number.as_deref(), Some("4"));
    assert_eq!(stored.overview.as_deref(), Some("Edited meanwhile"));
    assert_eq!(settle(harness, &area).await, [source]);
    tick(&area).await;
    let after = match_of(harness, &snapshot, &key).await;
    assert_eq!(after.target_episode_id.as_deref(), Some("ep-1-3"));
}

#[tokio::test]
async fn postgres_an_edit_keeps_a_concurrent_renumbering() {
    let Some(harness) = Harness::postgres_with_catalog("edit_keeps_renumbering").await else {
        return;
    };
    an_edit_keeps_a_concurrent_renumbering(&harness, false).await;
    harness.finish().await;
}

#[tokio::test]
async fn postgres_a_batched_edit_keeps_a_concurrent_renumbering() {
    let Some(harness) = Harness::postgres_with_catalog("batch_keeps_renumbering").await else {
        return;
    };
    an_edit_keeps_a_concurrent_renumbering(&harness, true).await;
    harness.finish().await;
}

/// A batch takes its episodes in id order whatever order it lists them in, so
/// two batches that share episodes cannot deadlock. While it waits for the
/// first id it holds none of the others.
#[tokio::test]
async fn postgres_a_batch_locks_its_episodes_in_id_order() {
    let Some(harness) = Harness::postgres_with_catalog("batch_lock_order").await else {
        return;
    };
    seed_series(&harness, &[1, 2, 3]).await;
    let mut first = Holder::begin(&harness).await;
    first
        .run("SELECT id FROM episodes WHERE id = 'ep-1-1' FOR UPDATE")
        .await;
    let store = shows(&harness);
    let ids = ["ep-1-3", "ep-1-1", "ep-1-2", "ep-1-3"];
    let batch = tokio::spawn(async move {
        let writes = ids
            .iter()
            .enumerate()
            .map(|(n, id)| EpisodeWrite::Update {
                episode_id: (*id).to_owned(),
                update: synopsis(&format!("Write {n}")),
            })
            .collect();
        store.apply_episode_writes(writes).await
    });
    first.blocks_another().await;
    let free = first
        .run(
            "SELECT id FROM episodes WHERE id IN ('ep-1-2', 'ep-1-3')
                FOR UPDATE SKIP LOCKED",
        )
        .await;
    assert_eq!(free, 2, "the batch holds no later episode while it waits");
    first.tx.commit().await.expect("the holder ends");

    let written: Vec<_> = batch
        .await
        .expect("the batch ends")
        .into_iter()
        .map(|written| written.expect("the write lands"))
        .map(|episode| (episode.id, episode.overview.unwrap_or_default()))
        .collect();
    let expected: Vec<_> = ids
        .iter()
        .enumerate()
        .map(|(n, id)| ((*id).to_owned(), format!("Write {n}")))
        .collect();
    assert_eq!(written, expected, "results follow the order of the writes");
    harness.finish().await;
}

#[tokio::test]
async fn postgres_a_merge_uses_the_number_committed_before_its_ordered_locks() {
    let Some(harness) = Harness::postgres_with_catalog("merge_lock_order").await else {
        return;
    };
    seed_series(&harness, &[1, 3]).await;
    let area = area_over(&harness).await;
    area.source("Any").await;

    // Hold the smaller id with the lock a numbering edit takes. Start the
    // merge with the larger id as its source, then wait for it to block.
    let mut edit = Holder::begin(&harness).await;
    edit.run("SELECT id FROM episodes WHERE id = 'ep-1-1' FOR NO KEY UPDATE")
        .await;
    let store = shows(&harness);
    let merge = tokio::spawn(async move {
        store
            .merge_episodes(
                TITLE,
                &[EpisodeMerge {
                    from: "ep-1-3".to_owned(),
                    into: "ep-1-1".to_owned(),
                }],
            )
            .await
    });
    edit.blocks_another().await;
    let free = edit
        .run("SELECT id FROM episodes WHERE id = 'ep-1-3' FOR UPDATE SKIP LOCKED")
        .await;
    assert_eq!(free, 1, "the merge has not locked the later episode");
    assert_eq!(
        edit.run("UPDATE episodes SET episode_number = '4' WHERE id = 'ep-1-3'")
            .await,
        1
    );
    edit.tx.commit().await.expect("the edit commits");

    let retired = tokio::time::timeout(std::time::Duration::from_secs(120), merge)
        .await
        .expect("the merge finishes after the edit commits")
        .expect("the merge task ends")
        .expect("the merge commits");
    assert_eq!(retired, ["ep-1-3"]);
    assert_eq!(
        recorded(&harness).await,
        [(TITLE.to_owned(), false, "[[1,4]]".to_owned())]
    );
    harness.finish().await;
}
