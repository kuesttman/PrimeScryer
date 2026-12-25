//! A metadata refresh after the provider renumbered a series.

use super::*;
use crate::EpisodeMerge;
use scryer_domain::{NumberingBridge, NumberingBridgeSource, TmdbReleaseNumbering};

fn season(number: i32) -> SeasonMetadata {
    SeasonMetadata {
        tvdb_id: 0,
        tmdb_id: None,
        number,
        label: format!("Season {number}"),
        episode_type: "official".into(),
    }
}

fn named(season_number: i32, episode_number: i32, tmdb_id: i64) -> EpisodeMetadata {
    EpisodeMetadata {
        tvdb_id: 0,
        tmdb_id: Some(tmdb_id),
        episode_number,
        name: format!("Lantern {tmdb_id}"),
        aired: "2026-02-01".into(),
        runtime_minutes: 24,
        is_filler: false,
        is_recap: false,
        overview: format!("Night {tmdb_id}."),
        absolute_number: String::new(),
        contiguous_absolute_number: None,
        season_number,
        image_url: String::new(),
    }
}

struct Series {
    app: AppUseCase,
    shows: Arc<MockShowRepo>,
    title: Title,
}

impl Series {
    async fn new(tags: &[&str]) -> Self {
        let (app, user) = bootstrap();
        let shows = Arc::new(MockShowRepo::default());
        let app = app.with_test_overrides(|services| services.with_shows(shows.clone()));
        let title = app
            .add_title(
                &user,
                NewTitle {
                    name: "Lantern Verge".into(),
                    facet: MediaFacet::Anime,
                    monitored: true,
                    tags: tags.iter().map(|tag| tag.to_string()).collect(),
                    ..Default::default()
                },
            )
            .await
            .expect("create title");
        Self { app, shows, title }
    }

    async fn refresh(&self, seasons: &[i32], episodes: &[EpisodeMetadata]) {
        let seasons = seasons.iter().copied().map(season).collect::<Vec<_>>();
        self.app
            .create_series_seasons_and_episodes(&self.title, &seasons, episodes, &[], &[])
            .await;
    }

    /// A leftover of an earlier refresh: the row of `tmdb_id` at a position
    /// the provider has since dropped.
    async fn leave_old_row(&self, id: &str, season: i32, number: i32, tmdb_id: i64) {
        let mut episodes = self.shows.episodes.lock().await;
        let mut row = episodes.first().expect("a refreshed series").clone();
        row.id = id.into();
        row.season_number = Some(season.to_string());
        row.episode_number = Some(number.to_string());
        row.tmdb_id = Some(tmdb_id.to_string());
        row.tvdb_id = Some((tmdb_id + 5_000).to_string());
        episodes.push(row);
    }

    async fn id_at(&self, season: i32, number: i32) -> Option<String> {
        let episodes = self.shows.episodes.lock().await;
        let mut at = episodes.iter().filter(|episode| {
            episode.season_number == Some(season.to_string())
                && episode.episode_number == Some(number.to_string())
        });
        let id = at.next().map(|episode| episode.id.clone());
        assert!(at.next().is_none(), "one row at {season}x{number}");
        id
    }

    async fn rows(&self) -> Vec<Episode> {
        self.shows.episodes.lock().await.clone()
    }

    /// The refresh as hydration runs it: the rows, then the provider's own
    /// release order.
    async fn hydrate(
        &self,
        seasons: &[i32],
        episodes: &[EpisodeMetadata],
        order: &TmdbReleaseNumbering,
    ) {
        self.hydrate_with(seasons, episodes, None, order).await;
    }

    async fn hydrate_with(
        &self,
        seasons: &[i32],
        episodes: &[EpisodeMetadata],
        community: Option<&NumberingBridge>,
        order: &TmdbReleaseNumbering,
    ) {
        self.refresh(seasons, episodes).await;
        self.app
            .replace_numbering_bridge_after_hydration(&self.title, community, &[], order)
            .await;
    }

    async fn bridge(&self) -> Option<NumberingBridge> {
        let bridges = self.shows.anime_numbering_bridges.lock().await;
        bridges.get(&self.title.id).cloned()
    }

    /// The row that a release named with nothing but this number lands on.
    async fn row_for_release(&self, season: u32, number: u32) -> Option<String> {
        let rows = self.rows().await;
        let mut parsed = crate::release_parser::parse_release_metadata(&format!(
            "{} S{season:02}E{number:02} 1080p WEB-DL H264-GROUP",
            self.title.name
        ));
        crate::anime_numbering::translate_release_numbering(
            self.bridge().await.as_ref(),
            &self.title,
            &rows,
            &mut parsed,
            None,
        );
        let episode = parsed.episode.expect("an episode release");
        let season = episode.season.map(|season| season.to_string());
        let number = episode.episode_numbers.first().map(ToString::to_string);
        rows.into_iter()
            .find(|row| row.season_number == season && row.episode_number == number)
            .map(|row| row.id)
    }

    async fn forget_writes(&self) {
        self.shows.episode_updates.lock().await.clear();
        self.shows.episode_merges.lock().await.clear();
    }

    async fn assert_no_writes(&self) {
        assert!(self.shows.episode_updates.lock().await.is_empty());
        assert!(self.shows.episode_merges.lock().await.is_empty());
    }
}

/// The catalog as production has it: both numberings side by side.
#[tokio::test]
async fn a_refresh_folds_doubled_rows_into_the_live_ones_and_then_writes_nothing() {
    let series = Series::new(&[]).await;
    let answer = [named(1, 1, 11), named(1, 2, 12), named(1, 3, 13)];
    series.refresh(&[1], &answer).await;
    series.leave_old_row("old-12", 2, 1, 12).await;
    series.leave_old_row("old-13", 2, 2, 13).await;
    series.leave_old_row("special", 0, 7, 77).await;
    let live_12 = series.id_at(1, 2).await.expect("live row");
    let live_13 = series.id_at(1, 3).await.expect("live row");
    series.forget_writes().await;

    series.refresh(&[1], &answer).await;
    assert_eq!(
        *series.shows.episode_merges.lock().await,
        vec![
            EpisodeMerge {
                from: "old-12".into(),
                into: live_12.clone(),
            },
            EpisodeMerge {
                from: "old-13".into(),
                into: live_13,
            },
        ]
    );
    assert_eq!(series.id_at(2, 1).await, None);
    assert_eq!(series.id_at(1, 2).await, Some(live_12));
    assert_eq!(
        series.id_at(0, 7).await.as_deref(),
        Some("special"),
        "a row without a twin stays"
    );

    let converged = series.rows().await;
    series.forget_writes().await;
    series.refresh(&[1], &answer).await;
    series.assert_no_writes().await;
    assert_eq!(series.rows().await, converged);
}

/// The store leaves out a row that a conflict holds: it stays in the catalog,
/// and folds once the conflict is over.
#[tokio::test]
async fn a_contested_double_stays_until_the_conflict_is_over() {
    let series = Series::new(&[]).await;
    let answer = [named(1, 1, 11), named(1, 2, 12), named(1, 3, 13)];
    series.refresh(&[1], &answer).await;
    series.leave_old_row("old-12", 2, 1, 12).await;
    series.leave_old_row("old-13", 2, 2, 13).await;
    let contested = &series.shows.contested_episode_ids;
    contested.lock().await.insert("old-12".into());

    series.refresh(&[1], &answer).await;
    assert_eq!(series.id_at(2, 1).await.as_deref(), Some("old-12"));
    assert_eq!(series.id_at(2, 2).await, None);
    let held = series.rows().await;
    series.refresh(&[1], &answer).await;
    assert_eq!(series.rows().await, held);

    contested.lock().await.clear();
    series.refresh(&[1], &answer).await;
    assert_eq!(series.id_at(2, 1).await, None);
}

#[tokio::test]
async fn a_double_stays_while_its_title_has_a_submission_in_flight() {
    let series = Series::new(&[]).await;
    let answer = [named(1, 1, 11), named(1, 2, 12)];
    series.refresh(&[1], &answer).await;
    series.leave_old_row("old-12", 2, 1, 12).await;

    let guard = series
        .app
        .runtime
        .acquisition
        .download_submission_guards
        .acquire_title(&series.title.id)
        .await;
    tokio::time::timeout(
        std::time::Duration::from_secs(30),
        series.refresh(&[1], &answer),
    )
    .await
    .expect("the hydration defers the merge without waiting for the submission");
    assert_eq!(series.id_at(2, 1).await.as_deref(), Some("old-12"));
    assert!(series.shows.episode_merges.lock().await.is_empty());

    drop(guard);
    series.refresh(&[1], &answer).await;
    assert_eq!(series.id_at(2, 1).await, None);
}

#[tokio::test]
async fn an_incomplete_answer_neither_folds_nor_doubles_rows() {
    let series = Series::new(&[]).await;
    let full = [
        named(1, 1, 11),
        named(1, 2, 12),
        named(1, 3, 13),
        named(1, 4, 14),
    ];
    series.refresh(&[1], &full).await;
    series.leave_old_row("old-12", 2, 1, 12).await;
    series.forget_writes().await;
    let before = series.rows().await;

    series.refresh(&[1], &full[..1]).await;
    series.refresh(&[1], &[]).await;
    assert_eq!(series.rows().await, before);
    series.assert_no_writes().await;
}

#[tokio::test]
async fn a_renumbered_episode_keeps_its_row() {
    let series = Series::new(&[]).await;
    series
        .refresh(&[1, 2], &[named(1, 1, 11), named(2, 1, 12)])
        .await;
    let moved = series.id_at(2, 1).await.expect("row");

    let answer = [named(1, 1, 11), named(1, 2, 12)];
    series.refresh(&[1], &answer).await;
    assert_eq!(series.id_at(1, 2).await.as_ref(), Some(&moved));
    assert_eq!(series.rows().await.len(), 2, "nothing is doubled");
    let first = series.rows().await;
    assert_eq!(
        first[0].collection_id, first[1].collection_id,
        "the row joins its new season"
    );

    series.forget_writes().await;
    series.refresh(&[1], &answer).await;
    series.assert_no_writes().await;
}

/// S02E01 is given to a new episode and the old one becomes S01E21.
#[tokio::test]
async fn a_number_given_to_another_episode_does_not_take_the_old_rows_files() {
    let series = Series::new(&[]).await;
    series
        .refresh(&[1, 2], &[named(1, 1, 1), named(2, 1, 21)])
        .await;
    let arc = series.id_at(2, 1).await.expect("row");
    series
        .shows
        .episode_ids_in_use
        .lock()
        .await
        .insert(arc.clone());

    let answer = [named(1, 1, 1), named(1, 21, 21), named(2, 1, 367)];
    series.refresh(&[1, 2], &answer).await;
    assert_eq!(series.id_at(1, 21).await.as_ref(), Some(&arc));
    let new_saga = series.id_at(2, 1).await.expect("the new episode");
    assert_ne!(new_saga, arc);

    series.forget_writes().await;
    series.refresh(&[1, 2], &answer).await;
    series.assert_no_writes().await;
}

/// The old S01E21 already has a row of its own, and S02E01 now names another
/// episode. A release called S02E01 may mean either: nothing is reassigned.
#[tokio::test]
async fn a_doubled_row_whose_number_is_taken_waits_for_review() {
    let series = Series::new(&[]).await;
    let first = [named(1, 1, 1), named(1, 21, 21)];
    series.refresh(&[1], &first).await;
    series.leave_old_row("arc", 2, 1, 21).await;
    let before = series.rows().await;
    series.forget_writes().await;

    let answer = [named(1, 1, 1), named(1, 21, 21), named(2, 1, 367)];
    series.refresh(&[1, 2], &answer).await;
    assert_eq!(series.rows().await, before);
    series.assert_no_writes().await;
    assert_eq!(series.bridge().await, None);
}

/// TMDB says S01E01 and TVDB says S01E02. The row and its file stay put, with
/// the ids they had.
#[tokio::test]
async fn a_row_with_contradictory_ids_waits_for_review() {
    let both = |number: i32, tmdb: i64, tvdb: i64| EpisodeMetadata {
        tvdb_id: tvdb,
        ..named(1, number, tmdb)
    };
    let series = Series::new(&[]).await;
    series.refresh(&[1], &[both(1, 10, 20)]).await;
    let before = series.rows().await;
    series.forget_writes().await;

    let answer = [both(1, 10, 30), both(2, 11, 20)];
    series.refresh(&[1], &answer).await;
    let after = series.rows().await;
    assert_eq!(after[0], before[0]);
    series.assert_no_writes().await;
}

#[tokio::test]
async fn a_changed_number_whose_old_episode_is_nowhere_waits_for_review() {
    let series = Series::new(&[]).await;
    series
        .refresh(&[1], &[named(1, 1, 11), named(1, 2, 12)])
        .await;
    let kept = series.id_at(1, 2).await.expect("row");
    series
        .shows
        .episode_ids_in_use
        .lock()
        .await
        .insert(kept.clone());
    let before = series.rows().await;
    series.forget_writes().await;

    let answer = [named(1, 1, 11), named(1, 2, 99)];
    series.refresh(&[1], &answer).await;
    assert_eq!(series.rows().await, before, "no guess is made");
    series.assert_no_writes().await;

    // With nothing attached there is nothing to misplace.
    series.shows.episode_ids_in_use.lock().await.clear();
    series.refresh(&[1], &answer).await;
    assert_eq!(series.id_at(1, 2).await, Some(kept));
    assert_eq!(series.rows().await[1].tmdb_id.as_deref(), Some("99"));
}

#[tokio::test]
async fn a_pinned_numbering_keeps_its_rows() {
    let series = Series::new(&["scryer:release-numbering:dvd"]).await;
    let answer = [named(1, 1, 11), named(1, 2, 12)];
    series.refresh(&[1], &answer).await;
    series.leave_old_row("old-12", 2, 1, 12).await;
    let before = series.rows().await;
    series.forget_writes().await;

    series.refresh(&[1], &answer).await;
    assert_eq!(series.rows().await, before);
    series.assert_no_writes().await;
}

/// Unreadable rows are not missing rows.
#[tokio::test]
async fn a_failed_episode_read_creates_no_second_copy() {
    let series = Series::new(&[]).await;
    let answer = [named(1, 1, 11), named(1, 2, 12)];
    series.refresh(&[1], &answer).await;
    *series.shows.fail_title_episodes.lock().await = true;

    series.refresh(&[1], &answer).await;
    assert_eq!(series.rows().await.len(), 2);
}

/// Adds up the `episodes` field of the warnings that carry one.
#[derive(Clone, Default)]
struct LostEpisodes(Arc<std::sync::atomic::AtomicU64>);

impl tracing::Subscriber for LostEpisodes {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        *metadata.level() == tracing::Level::WARN
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        event.record(&mut self.clone());
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

impl tracing::field::Visit for LostEpisodes {
    fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
        if field.name() == "episodes" {
            self.0.fetch_add(value, std::sync::atomic::Ordering::SeqCst);
        }
    }
    fn record_debug(&mut self, _: &tracing::field::Field, _: &dyn std::fmt::Debug) {}
}

/// Neither moving a row nor folding one turns on what the operator turned
/// off: that would start a search. The log says how many are left unfollowed.
#[tokio::test]
async fn renumbering_monitors_nothing_the_operator_turned_off() {
    let series = Series::new(&["scryer:monitor-type:allepisodes"]).await;
    let first = [named(1, 1, 11), named(1, 2, 12), named(2, 1, 13)];
    series.refresh(&[1, 2], &first).await;
    series.leave_old_row("old-12", 3, 1, 12).await;
    for collection in series.shows.collections.lock().await.iter_mut() {
        collection.monitored = collection.collection_index != "1";
    }
    let live = series.id_at(1, 2).await.expect("row");
    for episode in series.shows.episodes.lock().await.iter_mut() {
        episode.monitored = episode.id != live;
        if episode.id == "old-12" {
            episode.collection_id = None;
        }
    }

    let answer = [named(1, 1, 11), named(1, 2, 12), named(1, 3, 13)];
    let lost = LostEpisodes::default();
    let logged = tracing::subscriber::set_default(lost.clone());
    series.refresh(&[1], &answer).await;
    drop(logged);
    assert_eq!(
        lost.0.load(std::sync::atomic::Ordering::SeqCst),
        2,
        "the moved episode and the folded one"
    );
    assert_eq!(series.shows.episode_merges.lock().await.len(), 1);
    let monitored = series
        .rows()
        .await
        .into_iter()
        .map(|row| (row.tmdb_id.expect("an id"), row.monitored))
        .collect::<HashMap<_, _>>();
    assert_eq!(
        monitored,
        HashMap::from([
            ("11".to_string(), true),
            ("12".to_string(), false),
            ("13".to_string(), true),
        ])
    );
    let collections = series.shows.collections.lock().await;
    assert!(
        collections
            .iter()
            .filter(|collection| collection.collection_index == "1")
            .all(|collection| !collection.monitored)
    );
}

/// The provider's map of a series it now numbers S01E01-E13, as release
/// seasons of the given sizes.
fn provider_order(season_sizes: &[i32]) -> NumberingBridge {
    let mut next = 1;
    let mut pairs = scryer_domain::ReleasePairs::new();
    for (season, size) in (1..).zip(season_sizes) {
        for number in 1..=*size {
            pairs.insert((season, number), (1, next));
            next += 1;
        }
    }
    NumberingBridge {
        corroborating_order: None,
        ..NumberingBridge::from_proven_pairs(&pairs).expect("a provider map")
    }
}

/// Files stay reachable by the name their release has: before the refresh the
/// old S03E02 row answers, after it the live S01E11 that is the same episode.
#[tokio::test]
async fn an_old_release_number_finds_the_same_episode_after_the_rows_are_folded() {
    // The series was S01E01-E05, S02E01-E04 and S03E01-E04.
    let agreeing = provider_order(&[5, 4, 4]);
    let by_cour = provider_order(&[3, 3, 3, 4]);
    for order in [
        TmdbReleaseNumbering::Consulted(None),
        TmdbReleaseNumbering::Consulted(Some(by_cour)),
        TmdbReleaseNumbering::Consulted(Some(agreeing)),
        TmdbReleaseNumbering::Unavailable(None),
        TmdbReleaseNumbering::Canonical,
    ] {
        // Rows of the old season that the provider never matched stay behind.
        for unmatched in [0, 2] {
            let series = Series::new(&[]).await;
            let answer = (1..=13)
                .map(|number| named(1, number, 100 + i64::from(number)))
                .collect::<Vec<_>>();
            series.refresh(&[1], &answer).await;
            for (season, count, before) in [(2, 4, 5), (3, 4, 9)] {
                for number in 1..=count {
                    let id = format!("old-{season}-{number}");
                    let tmdb_id = 100 + i64::from(before + number);
                    series.leave_old_row(&id, season, number, tmdb_id).await;
                }
            }
            for number in 5..5 + unmatched {
                let id = format!("unmatched-{number}");
                series.leave_old_row(&id, 3, number, 0).await;
            }
            let live = series.id_at(1, 11).await.expect("the live row");
            assert_eq!(
                series.row_for_release(3, 2).await.as_deref(),
                Some("old-3-2")
            );

            series.hydrate(&[1], &answer, &order).await;
            assert_eq!(series.id_at(3, 2).await, None, "{order:?}");
            assert_eq!(series.shows.episode_merges.lock().await.len(), 8);
            assert_eq!(
                series.row_for_release(3, 2).await.as_ref(),
                Some(&live),
                "{order:?} with {unmatched} unmatched"
            );
            assert_eq!(
                series.row_for_release(3, 9).await,
                None,
                "a number nothing proves is not guessed"
            );

            let settled = (series.rows().await, series.bridge().await);
            series.forget_writes().await;
            series.hydrate(&[1], &answer, &order).await;
            series.assert_no_writes().await;
            assert_eq!((series.rows().await, series.bridge().await), settled);
        }
    }
}

/// The rows that proved the old numbers are gone, so no later answer may take
/// the proof away or read those numbers otherwise, in whatever order they come.
#[tokio::test]
async fn no_later_answer_takes_the_proof_away() {
    // The series was S01E01-E05, S02E01-E04 and S03E01-E04.
    let agreeing = provider_order(&[5, 4, 4]);
    let by_cour = provider_order(&[3, 3, 3, 4]);
    let community = |order: &NumberingBridge| NumberingBridge {
        source: NumberingBridgeSource::AnimeCommunity,
        ..order.clone()
    };
    let agreeing_community = community(&agreeing);
    let other_community = community(&by_cour);
    let nothing = TmdbReleaseNumbering::Consulted(None);
    // The provider cannot vouch for a number by calling it proven.
    let claimed = by_cour
        .clone()
        .proven_by(&scryer_domain::ReleasePairs::from([((3, 2), (1, 8))]));
    let answers = [
        (None, TmdbReleaseNumbering::Consulted(Some(agreeing))),
        (None, nothing.clone()),
        (Some(&agreeing_community), nothing.clone()),
        (None, TmdbReleaseNumbering::Unavailable(None)),
        (Some(&agreeing_community), nothing.clone()),
        (None, nothing.clone()),
        (Some(&other_community), nothing.clone()),
        (None, TmdbReleaseNumbering::Consulted(Some(by_cour.clone()))),
        (None, TmdbReleaseNumbering::Unavailable(Some(by_cour))),
        (None, TmdbReleaseNumbering::Consulted(Some(claimed))),
        (None, TmdbReleaseNumbering::Canonical),
        (None, TmdbReleaseNumbering::NotRequested),
    ];

    let series = Series::new(&[]).await;
    let episodes = (1..=13)
        .map(|number| named(1, number, 100 + i64::from(number)))
        .collect::<Vec<_>>();
    series.refresh(&[1], &episodes).await;
    for (season, before) in [(2, 5), (3, 9)] {
        for number in 1..=4 {
            let id = format!("old-{season}-{number}");
            let tmdb_id = 100 + i64::from(before + number);
            series.leave_old_row(&id, season, number, tmdb_id).await;
        }
    }
    let live = series.id_at(1, 11).await.expect("the live row");
    series.hydrate(&[1], &episodes, &nothing).await;
    let proven = series.bridge().await.expect("the proof").proven_pairs();
    assert_eq!(proven.len(), 8);

    for (community, order) in &answers {
        series
            .hydrate_with(&[1], &episodes, *community, order)
            .await;
        let bridge = series.bridge().await.expect("the proof");
        assert_eq!(bridge.proven_pairs(), proven, "{community:?} {order:?}");
        assert_eq!(
            series.row_for_release(3, 2).await.as_ref(),
            Some(&live),
            "{community:?} {order:?}"
        );
    }
    // With the last answer silent, nothing but the proof is left.
    series.hydrate(&[1], &episodes, &nothing).await;
    assert_eq!(
        series.bridge().await,
        NumberingBridge::from_proven_pairs(&proven)
    );
}

/// Without rows that proved anything, a claim in the answer proves nothing.
#[tokio::test]
async fn an_answer_cannot_claim_its_own_numbers_are_proven() {
    let series = Series::new(&[]).await;
    let order = provider_order(&[1, 1]);
    let claimed = order
        .clone()
        .proven_by(&scryer_domain::ReleasePairs::from([((2, 1), (1, 2))]));
    let answer = [named(1, 1, 11), named(1, 2, 12)];
    series
        .hydrate(
            &[1],
            &answer,
            &TmdbReleaseNumbering::Consulted(Some(claimed)),
        )
        .await;
    assert_eq!(series.bridge().await, Some(order));
}

/// A community order that already reads the old numbers right stays in charge
/// and carries the proof.
#[tokio::test]
async fn an_agreeing_community_order_is_not_replaced() {
    let series = Series::new(&[]).await;
    let answer = [named(1, 1, 11), named(1, 2, 12)];
    series.refresh(&[1], &answer).await;
    series.leave_old_row("old-12", 2, 1, 12).await;
    let community = NumberingBridge {
        source: NumberingBridgeSource::AnimeCommunity,
        ..provider_order(&[1, 1])
    };
    series
        .shows
        .anime_numbering_bridges
        .lock()
        .await
        .insert(series.title.id.clone(), community.clone());

    series.refresh(&[1], &answer).await;
    assert_eq!(series.shows.episode_merges.lock().await.len(), 1);
    let proven = scryer_domain::ReleasePairs::from([((2, 1), (1, 2))]);
    assert_eq!(series.bridge().await, Some(community.proven_by(&proven)));
}

/// A community order holds the names and ranges of every cour. One that reads
/// an old number otherwise is not traded for a single proven pair.
#[tokio::test]
async fn a_conflicting_community_order_is_kept_and_the_rows_wait() {
    let series = Series::new(&[]).await;
    let answer = [named(1, 1, 11), named(1, 2, 12), named(1, 3, 13)];
    series.refresh(&[1], &answer).await;
    series.leave_old_row("old-13", 2, 1, 13).await;
    let community = NumberingBridge {
        source: NumberingBridgeSource::AnimeCommunity,
        ..provider_order(&[1, 2])
    };
    series
        .shows
        .anime_numbering_bridges
        .lock()
        .await
        .insert(series.title.id.clone(), community.clone());
    let before = series.rows().await;
    series.forget_writes().await;

    series.refresh(&[1], &answer).await;
    assert_eq!(series.rows().await, before);
    assert_eq!(series.bridge().await, Some(community));
    series.assert_no_writes().await;
}

/// The provider names season 2 again, so what its old number meant no longer
/// counts. The community order that carried the proof stays, unmarked, and a
/// later answer that contradicts a proof does not evict the order either.
#[tokio::test]
async fn a_community_order_outlives_the_proof_it_carries() {
    let series = Series::new(&[]).await;
    let answer = [named(1, 1, 11), named(1, 2, 12)];
    series.refresh(&[1], &answer).await;
    series.leave_old_row("old-12", 2, 1, 12).await;
    let community = NumberingBridge {
        source: NumberingBridgeSource::AnimeCommunity,
        ..provider_order(&[1, 1])
    };
    let nothing = TmdbReleaseNumbering::Unavailable(None);
    series
        .shows
        .anime_numbering_bridges
        .lock()
        .await
        .insert(series.title.id.clone(), community.clone());
    series.hydrate(&[1], &answer, &nothing).await;
    let proven = scryer_domain::ReleasePairs::from([((2, 1), (1, 2))]);
    let marked = community.clone().proven_by(&proven);
    assert_eq!(series.bridge().await.as_ref(), Some(&marked));

    let other = NumberingBridge {
        source: NumberingBridgeSource::AnimeCommunity,
        ..provider_order(&[2])
    };
    series
        .hydrate_with(&[1], &answer, Some(&other), &nothing)
        .await;
    assert_eq!(series.bridge().await, Some(marked));

    let again = [named(1, 1, 11), named(1, 2, 12), named(2, 1, 367)];
    series.refresh(&[1, 2], &again).await;
    assert_eq!(series.bridge().await, Some(community));
}

/// Without a place for the proof, the rows that carry it stay.
#[tokio::test]
async fn rows_stay_while_the_release_numbering_cannot_be_read() {
    let series = Series::new(&[]).await;
    let answer = [named(1, 1, 11), named(1, 2, 12), named(1, 3, 13)];
    series.refresh(&[1], &answer[..2]).await;
    series.leave_old_row("old-12", 2, 1, 12).await;
    series.leave_old_row("moves", 2, 2, 13).await;
    *series.shows.fail_anime_bridge.lock().await = true;

    series.refresh(&[1], &answer).await;
    assert_eq!(series.id_at(2, 1).await.as_deref(), Some("old-12"));
    assert_eq!(series.id_at(2, 2).await.as_deref(), Some("moves"));
    assert_eq!(series.id_at(1, 3).await, None, "nothing is doubled");

    *series.shows.fail_anime_bridge.lock().await = false;
    series.refresh(&[1], &answer).await;
    assert_eq!(series.id_at(2, 1).await, None);
    assert_eq!(series.id_at(1, 3).await.as_deref(), Some("moves"));
}

/// The old season is still in use for other episodes, so its numbers do not
/// say which one a release means: the doubled row stays.
#[tokio::test]
async fn a_doubled_row_in_a_season_the_provider_still_names_stays() {
    let series = Series::new(&[]).await;
    let answer = [named(1, 1, 11), named(1, 2, 12), named(2, 1, 21)];
    series.refresh(&[1, 2], &answer).await;
    series.leave_old_row("old-12", 2, 2, 12).await;
    series.forget_writes().await;
    let before = series.rows().await;

    series.refresh(&[1, 2], &answer).await;
    assert_eq!(series.rows().await, before);
    series.assert_no_writes().await;
}
