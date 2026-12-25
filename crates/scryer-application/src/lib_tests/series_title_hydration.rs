//! Series hydration through SMG's title surface (`titles` by SMG title id).
//! SMG always serves the title surface, so a series it cannot answer is a
//! clear hydration failure.

use super::catalog_source_sync_worker::FakeCatalogStore;
use super::*;

fn season(number: i32, tvdb_id: i64, tmdb_id: Option<i64>) -> SeasonMetadata {
    SeasonMetadata {
        tvdb_id,
        tmdb_id,
        number,
        label: format!("Season {number}"),
        episode_type: "default".to_string(),
    }
}

fn episode(
    season_number: i32,
    episode_number: i32,
    tvdb_id: i64,
    tmdb_id: Option<i64>,
) -> EpisodeMetadata {
    EpisodeMetadata {
        tvdb_id,
        tmdb_id,
        episode_number,
        name: format!("Episode {season_number}x{episode_number}"),
        aired: "2026-01-01".to_string(),
        runtime_minutes: 30,
        is_filler: false,
        is_recap: false,
        overview: String::new(),
        absolute_number: String::new(),
        contiguous_absolute_number: None,
        season_number,
        image_url: String::new(),
    }
}

/// A series TMDB owns: SMG serves it with `tvdb_id: null`.
fn tmdb_primary_series(smg_id: i64, tmdb_id: i64, name: &str) -> SeriesMetadata {
    SeriesMetadata {
        smg_id: Some(smg_id),
        primary_source: "tmdb".to_string(),
        tvdb_id: 0,
        tmdb_id: Some(tmdb_id),
        name: name.to_string(),
        sort_name: name.to_string(),
        slug: name.to_ascii_lowercase().replace(' ', "-"),
        year: Some(2026),
        content_status: "continuing".to_string(),
        first_aired: "2026-01-01".to_string(),
        seasons: vec![season(1, 0, Some(tmdb_id * 10 + 1))],
        episodes: vec![
            episode(1, 1, 0, Some(tmdb_id * 100 + 1)),
            episode(1, 2, 0, Some(tmdb_id * 100 + 2)),
        ],
        ..Default::default()
    }
}

/// A TVDB-backed series, as either surface serves it.
fn tvdb_series(tvdb_id: i64, smg_id: Option<i64>, name: &str) -> SeriesMetadata {
    SeriesMetadata {
        smg_id,
        primary_source: "tvdb".to_string(),
        tvdb_id,
        name: name.to_string(),
        sort_name: name.to_string(),
        slug: name.to_ascii_lowercase().replace(' ', "-"),
        year: Some(2026),
        content_status: "continuing".to_string(),
        first_aired: "2026-01-01".to_string(),
        seasons: vec![season(1, tvdb_id * 10 + 1, None)],
        episodes: vec![
            episode(1, 1, tvdb_id * 100 + 1, None),
            episode(1, 2, tvdb_id * 100 + 2, None),
        ],
        ..Default::default()
    }
}

#[derive(Default)]
struct SeriesTitleGateway {
    /// Answer `get_series_titles` with a gateway error.
    failing: bool,
    /// Series the title surface serves.
    titles: Vec<SeriesMetadata>,
    redirects: Vec<(i64, i64)>,
    title_calls: Mutex<Vec<(Vec<SeriesTitleRef>, bool, bool)>>,
    /// Series TVDB ids asked of the TVDB-keyed `metadataBulk` document.
    /// Series hydration never uses it, so every test expects this to stay empty.
    metadata_bulk_calls: Mutex<Vec<i64>>,
    /// When set, overrides the bridge in every served series, including
    /// explicitly serving no bridge.
    served_bridge: std::sync::Mutex<Option<Option<scryer_domain::AnimeNumberingBridge>>>,
    served_tmdb_numbering: std::sync::Mutex<scryer_domain::TmdbReleaseNumbering>,
}

#[async_trait]
impl MetadataGateway for SeriesTitleGateway {
    async fn search_tvdb(
        &self,
        _query: &str,
        _type_hint: &str,
        _year: Option<i32>,
    ) -> AppResult<Vec<MetadataSearchItem>> {
        Err(AppError::Repository(
            "not used by series hydration tests".into(),
        ))
    }

    async fn search_tvdb_batch(
        &self,
        _queries: &[MetadataSearchQuery],
        _language: &str,
    ) -> AppResult<HashMap<MetadataSearchQuery, Vec<MetadataSearchItem>>> {
        Err(AppError::Repository(
            "not used by series hydration tests".into(),
        ))
    }

    async fn search_tvdb_rich(
        &self,
        _query: &str,
        _type_hint: &str,
        _limit: i32,
        _language: &str,
        _year: Option<i32>,
    ) -> AppResult<Vec<RichMetadataSearchItem>> {
        Err(AppError::Repository(
            "not used by series hydration tests".into(),
        ))
    }

    async fn search_tvdb_multi(
        &self,
        _query: &str,
        _limit: i32,
        _language: &str,
    ) -> AppResult<MultiMetadataSearchResult> {
        Err(AppError::Repository(
            "not used by series hydration tests".into(),
        ))
    }

    async fn get_movie(&self, tvdb_id: i64, _language: &str) -> AppResult<MovieMetadata> {
        Err(AppError::NotFound(format!("movie {tvdb_id}")))
    }

    async fn get_metadata_bulk(
        &self,
        _movie_tvdb_ids: &[i64],
        series_tvdb_ids: &[i64],
        _language: &str,
    ) -> AppResult<BulkMetadataResult> {
        self.metadata_bulk_calls
            .lock()
            .await
            .extend(series_tvdb_ids.iter().copied());
        Ok(BulkMetadataResult::default())
    }

    async fn get_series_titles(
        &self,
        refs: &[SeriesTitleRef],
        _language: &str,
        include_episodes: bool,
        include_episode_orders: bool,
    ) -> AppResult<SeriesTitleBulkResult> {
        self.title_calls.lock().await.push((
            refs.to_vec(),
            include_episodes,
            include_episode_orders,
        ));
        if self.failing {
            return Err(AppError::Repository("fixture title surface failure".into()));
        }
        let mut result = SeriesTitleBulkResult {
            redirects: self.redirects.clone(),
            ..Default::default()
        };
        for (ref_index, series_ref) in refs.iter().enumerate() {
            let target_smg_id = series_ref.smg_id.map(|smg_id| {
                self.redirects
                    .iter()
                    .find(|(from, _)| *from == smg_id)
                    .map_or(smg_id, |(_, to)| *to)
            });
            let series = self.titles.iter().find(|series| {
                target_smg_id.is_some_and(|smg_id| series.smg_id == Some(smg_id))
                    || series_ref
                        .tvdb_id
                        .is_some_and(|tvdb_id| series.tvdb_id == tvdb_id)
                    || series_ref
                        .tmdb_id
                        .is_some_and(|tmdb_id| series.tmdb_id == Some(tmdb_id))
            });
            match series {
                Some(series) => {
                    let mut series = series.clone();
                    if let Some(bridge) = self
                        .served_bridge
                        .lock()
                        .expect("served bridge lock")
                        .clone()
                    {
                        series.anime_numbering_bridge = bridge;
                    }
                    if include_episodes && include_episode_orders {
                        series.tmdb_release_numbering =
                            self.served_tmdb_numbering.lock().unwrap().clone();
                    }
                    result.by_ref_index.insert(ref_index, series);
                }
                None => result.missing_ref_indexes.push(ref_index),
            }
        }
        Ok(result)
    }
}

fn series_title(name: &str, external_ids: Vec<ExternalId>) -> NewTitle {
    NewTitle {
        name: name.to_string(),
        facet: MediaFacet::Series,
        monitored: true,
        tags: vec![],
        external_ids,
        min_availability: None,
        ..Default::default()
    }
}

fn target(title: &Title) -> crate::catalog_workflow::HydrationTarget {
    crate::catalog_workflow::HydrationTarget {
        title: title.clone(),
        requested_tvdb_id: None,
        requested_movie_ref: None,
        sync_wanted_after_completion: false,
        source: crate::catalog_workflow::HydrationSource::Interactive,
    }
}

fn external_id_values(title: &Title, source: &str) -> Vec<String> {
    title
        .external_ids
        .iter()
        .filter(|external_id| external_id.source == source)
        .map(|external_id| external_id.value.clone())
        .collect()
}

/// `(season, episode, tvdb_id, tmdb_id)` for every stored episode, sorted.
async fn stored_episodes(
    app: &AppUseCase,
    user: &User,
    title_id: &str,
) -> Vec<(String, String, Option<String>, Option<String>)> {
    let mut episodes = Vec::new();
    for collection in app
        .list_collections(user, title_id)
        .await
        .expect("collections should load")
    {
        for episode in app
            .list_episodes(user, &collection.id)
            .await
            .expect("episodes should load")
        {
            episodes.push((
                episode.season_number.unwrap_or_default(),
                episode.episode_number.unwrap_or_default(),
                episode.tvdb_id,
                episode.tmdb_id,
            ));
        }
    }
    episodes.sort();
    episodes
}

#[tokio::test]
async fn a_tmdb_primary_series_hydrates_by_its_smg_title_id() {
    let smg_id = 3_100_001;
    let tmdb_id = 71_001;
    let gateway = Arc::new(SeriesTitleGateway {
        titles: vec![tmdb_primary_series(smg_id, tmdb_id, "TMDB Only Show")],
        ..Default::default()
    });
    let (app, user, _) = bootstrap_with_metadata_gateway_and_titles(gateway.clone());
    let created = app
        .add_title_with_outcome(
            &user,
            series_title(
                "TMDB Only Show",
                vec![ExternalId::with_kind("smg", "title", smg_id.to_string())],
            ),
        )
        .await
        .expect("title should be created")
        .title;

    let hydrated = app
        .hydrate_title_single_apq_with_language(target(&created), "eng")
        .await
        .expect("a TMDB-primary series should hydrate by SMG title id");

    assert!(hydrated.metadata_fetched_at.is_some());
    assert_eq!(hydrated.name, "TMDB Only Show");
    assert_eq!(
        external_id_values(&hydrated, "smg"),
        vec![smg_id.to_string()]
    );
    assert_eq!(
        external_id_values(&hydrated, "tmdb"),
        vec![tmdb_id.to_string()]
    );
    assert!(external_id_values(&hydrated, "tvdb").is_empty());
    assert_eq!(
        stored_episodes(&app, &user, &hydrated.id).await,
        vec![
            (
                "1".to_string(),
                "1".to_string(),
                None,
                Some((tmdb_id * 100 + 1).to_string())
            ),
            (
                "1".to_string(),
                "2".to_string(),
                None,
                Some((tmdb_id * 100 + 2).to_string())
            ),
        ]
    );
    let title_calls = gateway.title_calls.lock().await;
    assert_eq!(title_calls.len(), 1);
    assert_eq!(title_calls[0].0[0].smg_id, Some(smg_id));
    assert!(
        title_calls[0].1 && title_calls[0].2,
        "single hydration asks for episodes and orders"
    );
    assert!(gateway.metadata_bulk_calls.lock().await.is_empty());
}

#[tokio::test]
async fn a_tvdb_series_hydrates_identically_by_tvdb_ref_or_smg_id() {
    let tvdb_id = 81_001;
    let smg_id = 3_200_001;

    let mut outcomes = Vec::new();
    for external_ids in [
        // Not yet linked to SMG: resolved by its TVDB ref on the title surface.
        vec![ExternalId::new("tvdb".to_string(), tvdb_id.to_string())],
        // Already linked: addressed by SMG title id.
        vec![
            ExternalId::new("tvdb".to_string(), tvdb_id.to_string()),
            ExternalId::with_kind("smg", "title", smg_id.to_string()),
        ],
    ] {
        let gateway = Arc::new(SeriesTitleGateway {
            titles: vec![tvdb_series(tvdb_id, Some(smg_id), "TVDB Show")],
            ..Default::default()
        });
        let (app, user, _) = bootstrap_with_metadata_gateway_and_titles(gateway.clone());
        let created = app
            .add_title_with_outcome(&user, series_title("TVDB Show", external_ids))
            .await
            .expect("title should be created")
            .title;
        let hydrated = app
            .hydrate_title_single_apq_with_language(target(&created), "eng")
            .await
            .expect("a TVDB series should hydrate through the title surface");
        let title_calls = gateway.title_calls.lock().await;
        assert_eq!(title_calls.len(), 1);
        assert_eq!(title_calls[0].0[0].tvdb_id, Some(tvdb_id));
        assert!(gateway.metadata_bulk_calls.lock().await.is_empty());
        outcomes.push((
            hydrated.name.clone(),
            external_id_values(&hydrated, "tvdb"),
            external_id_values(&hydrated, "tmdb"),
            external_id_values(&hydrated, "smg"),
            stored_episodes(&app, &user, &hydrated.id).await,
        ));
    }

    assert_eq!(outcomes[0], outcomes[1]);
    let outcome = &outcomes[0];
    assert_eq!(outcome.0, "TVDB Show");
    assert_eq!(outcome.1, vec![tvdb_id.to_string()]);
    assert_eq!(outcome.3, vec![smg_id.to_string()]);
    assert_eq!(
        outcome.4,
        vec![
            (
                "1".to_string(),
                "1".to_string(),
                Some((tvdb_id * 100 + 1).to_string()),
                None
            ),
            (
                "1".to_string(),
                "2".to_string(),
                Some((tvdb_id * 100 + 2).to_string()),
                None
            ),
        ]
    );
}

#[tokio::test]
async fn a_tvdb_series_the_title_surface_cannot_resolve_fails_clearly() {
    let tvdb_id = 81_002;
    let gateway = Arc::new(SeriesTitleGateway::default());
    let (app, user, _) = bootstrap_with_metadata_gateway_and_titles(gateway.clone());
    let created = app
        .add_title_with_outcome(
            &user,
            series_title(
                "Unseeded Show",
                vec![ExternalId::new("tvdb".to_string(), tvdb_id.to_string())],
            ),
        )
        .await
        .expect("title should be created")
        .title;

    let error = app
        .hydrate_title_single_apq_with_language(target(&created), "eng")
        .await
        .expect_err("a series SMG cannot resolve has no fallback");
    assert!(
        error
            .to_string()
            .contains("SMG could not resolve the series from its external ids"),
        "unexpected error: {error}"
    );
    assert!(gateway.metadata_bulk_calls.lock().await.is_empty());
}

#[tokio::test]
async fn a_redirected_series_smg_id_is_persisted() {
    let old_smg_id = 3_300_001;
    let new_smg_id = 3_300_002;
    let tmdb_id = 71_003;
    let gateway = Arc::new(SeriesTitleGateway {
        titles: vec![tmdb_primary_series(new_smg_id, tmdb_id, "Merged Show")],
        redirects: vec![(old_smg_id, new_smg_id)],
        ..Default::default()
    });
    let (app, user, _) = bootstrap_with_metadata_gateway_and_titles(gateway);
    let created = app
        .add_title_with_outcome(
            &user,
            series_title(
                "Merged Show",
                vec![ExternalId::with_kind(
                    "smg",
                    "title",
                    old_smg_id.to_string(),
                )],
            ),
        )
        .await
        .expect("title should be created")
        .title;

    let outcome = app
        .hydrate_titles_bulk(vec![target(&created)])
        .await
        .expect("the batch should run");
    let hydrated = outcome
        .hydrated_titles
        .get(&created.id)
        .expect("the redirected series should hydrate");
    assert_eq!(
        external_id_values(hydrated, "smg"),
        vec![new_smg_id.to_string()]
    );

    let stored = app
        .get_title(&user, &created.id)
        .await
        .expect("title should load")
        .expect("title should exist");
    assert_eq!(
        external_id_values(&stored, "smg"),
        vec![new_smg_id.to_string()]
    );
}

#[tokio::test]
async fn a_series_missing_from_smg_without_a_tvdb_id_fails_clearly() {
    let smg_id = 3_400_001;
    let gateway = Arc::new(SeriesTitleGateway::default());
    let (app, user, _) = bootstrap_with_metadata_gateway_and_titles(gateway.clone());
    let created = app
        .add_title_with_outcome(
            &user,
            series_title(
                "Vanished Show",
                vec![ExternalId::with_kind("smg", "title", smg_id.to_string())],
            ),
        )
        .await
        .expect("title should be created")
        .title;

    let error = app
        .hydrate_title_single_apq_with_language(target(&created), "eng")
        .await
        .expect_err("a series SMG no longer has cannot hydrate");
    assert!(
        error
            .to_string()
            .contains(&format!("SMG has no series for title id {smg_id}")),
        "unexpected error: {error}"
    );

    let outcome = app
        .hydrate_titles_bulk(vec![target(&created)])
        .await
        .expect("the batch should run");
    assert_eq!(
        outcome
            .failed_titles
            .get(&created.id)
            .map(|failure| failure.message.as_str()),
        Some("bulk metadata response missing title")
    );
    assert!(gateway.metadata_bulk_calls.lock().await.is_empty());
}

#[tokio::test]
async fn bulk_series_hydration_requests_episode_orders_for_both_surfaces() {
    let tmdb_smg_id = 3_500_001;
    let tmdb_id = 71_005;
    let tvdb_id = 81_005;
    let tvdb_smg_id = 3_500_002;
    let gateway = Arc::new(SeriesTitleGateway {
        titles: vec![
            tmdb_primary_series(tmdb_smg_id, tmdb_id, "Bulk TMDB Show"),
            tvdb_series(tvdb_id, Some(tvdb_smg_id), "Bulk TVDB Show"),
        ],
        ..Default::default()
    });
    let (app, user, _) = bootstrap_with_metadata_gateway_and_titles(gateway.clone());
    let tmdb_title = app
        .add_title_with_outcome(
            &user,
            series_title(
                "Bulk TMDB Show",
                vec![ExternalId::with_kind(
                    "smg",
                    "title",
                    tmdb_smg_id.to_string(),
                )],
            ),
        )
        .await
        .expect("title should be created")
        .title;
    let tvdb_title = app
        .add_title_with_outcome(
            &user,
            series_title(
                "Bulk TVDB Show",
                vec![ExternalId::new("tvdb".to_string(), tvdb_id.to_string())],
            ),
        )
        .await
        .expect("title should be created")
        .title;

    let outcome = app
        .hydrate_titles_bulk(vec![target(&tmdb_title), target(&tvdb_title)])
        .await
        .expect("the batch should run");
    assert!(
        outcome.failed_titles.is_empty(),
        "{:?}",
        outcome.failed_titles
    );
    let hydrated_tmdb = outcome
        .hydrated_titles
        .get(&tmdb_title.id)
        .expect("TMDB series hydrates");
    let hydrated_tvdb = outcome
        .hydrated_titles
        .get(&tvdb_title.id)
        .expect("TVDB series hydrates");
    assert_eq!(
        external_id_values(hydrated_tmdb, "tmdb"),
        vec![tmdb_id.to_string()]
    );
    assert_eq!(
        external_id_values(hydrated_tvdb, "tvdb"),
        vec![tvdb_id.to_string()]
    );
    assert_eq!(stored_episodes(&app, &user, &tmdb_title.id).await.len(), 2);
    assert_eq!(stored_episodes(&app, &user, &tvdb_title.id).await.len(), 2);

    let title_calls = gateway.title_calls.lock().await;
    assert_eq!(title_calls.len(), 1, "one titles request for the chunk");
    assert!(title_calls[0].1, "bulk hydration asks for episodes");
    assert!(title_calls[0].2, "bulk hydration asks for episode orders");
    assert!(gateway.metadata_bulk_calls.lock().await.is_empty());
}

#[tokio::test]
async fn series_hydration_fails_clearly_when_the_title_surface_errors() {
    let tvdb_id = 81_006;
    let smg_id = 3_600_001;
    let gateway = Arc::new(SeriesTitleGateway {
        failing: true,
        ..Default::default()
    });
    let (app, user, _) = bootstrap_with_metadata_gateway_and_titles(gateway.clone());
    let tvdb_title = app
        .add_title_with_outcome(
            &user,
            series_title(
                "TVDB Bulk Show",
                vec![ExternalId::new("tvdb".to_string(), tvdb_id.to_string())],
            ),
        )
        .await
        .expect("title should be created")
        .title;
    let tmdb_title = app
        .add_title_with_outcome(
            &user,
            series_title(
                "TMDB Bulk Show",
                vec![ExternalId::with_kind("smg", "title", smg_id.to_string())],
            ),
        )
        .await
        .expect("title should be created")
        .title;

    let error = app
        .hydrate_title_single_apq_with_language(target(&tvdb_title), "eng")
        .await
        .expect_err("a TVDB series surfaces the title-surface error");
    assert!(
        error.to_string().contains("fixture title surface failure"),
        "unexpected error: {error}"
    );

    let outcome = app
        .hydrate_titles_bulk(vec![target(&tvdb_title), target(&tmdb_title)])
        .await
        .expect("a gateway error fails the titles, not the batch");
    assert!(outcome.hydrated_titles.is_empty());
    for title in [&tvdb_title, &tmdb_title] {
        let reason = outcome
            .failed_titles
            .get(&title.id)
            .expect("every series in the chunk fails");
        assert!(reason.contains("fixture title surface failure"), "{reason}");
    }
    assert!(gateway.metadata_bulk_calls.lock().await.is_empty());
}

// Library numbering through real hydration: the availability tag follows
// what SMG numbers (or what the title froze), and a Community title is laid
// out from the bridge the hydration carried, single or bulk.

const LAYOUT_AVAILABLE_TAG: &str = "scryer:community-layout:available";
const COMMUNITY_NUMBERING_TAG: &str = "scryer:library-numbering:community";

fn split_cour_bridge(second_season: Option<i32>) -> scryer_domain::AnimeNumberingBridge {
    let cour =
        |anidb_id: i64, season_number, start: i32, end: i32| scryer_domain::AnimeCommunitySeason {
            index: 1,
            anidb_id: Some(anidb_id),
            ranges: vec![scryer_domain::AnimeCommunitySeasonRange {
                community_episode_start: 1,
                community_episode_end: Some(end - start + 1),
                tvdb_season: 1,
                tvdb_episode_start: start,
                tvdb_episode_end: Some(end),
            }],
            season_number,
            display_title: Some("Fixture Cour".into()),
            ..Default::default()
        };
    scryer_domain::AnimeNumberingBridge {
        generated_on: "2026-01-01".into(),
        seasons: vec![cour(62_001, None, 1, 2), cour(62_002, second_season, 3, 4)],
        ..Default::default()
    }
}

/// An anime TVDB season of four episodes the community splits in two.
fn split_cour_series(tvdb_id: i64) -> SeriesMetadata {
    let mut series = tvdb_series(tvdb_id, Some(tvdb_id + 1_000_000), "Fixture Cour Show");
    series.episodes = (1..=4)
        .map(|number| episode(1, number, tvdb_id * 100 + i64::from(number), None))
        .collect();
    series.anime_numbering_bridge = Some(split_cour_bridge(Some(2)));
    series
}

async fn layout_hydration_fixture(
    tvdb_id: i64,
    tags: Vec<String>,
) -> (
    AppUseCase,
    Arc<SeriesTitleGateway>,
    Arc<MockShowRepo>,
    Title,
) {
    let gateway = Arc::new(SeriesTitleGateway {
        titles: vec![split_cour_series(tvdb_id)],
        ..Default::default()
    });
    let (app, user, titles) = bootstrap_with_metadata_gateway_and_titles(gateway.clone());
    let shows = Arc::new(MockShowRepo {
        titles: Some(titles),
        ..MockShowRepo::default()
    });
    let app = app.with_test_overrides(|services| services.with_shows(shows.clone()));
    let mut request = series_title(
        "Fixture Cour Show",
        vec![ExternalId::new("tvdb".to_string(), tvdb_id.to_string())],
    );
    request.facet = MediaFacet::Anime;
    request.tags = tags;
    let created = app
        .add_title_with_outcome(&user, request)
        .await
        .expect("title should be created")
        .title;
    (app, gateway, shows, created)
}

async fn episode_layouts(shows: &MockShowRepo) -> Vec<(String, Option<(i32, i32)>)> {
    let mut rows = shows
        .episodes
        .lock()
        .await
        .iter()
        .map(|episode| {
            (
                episode.episode_number.clone().unwrap_or_default(),
                episode
                    .layout
                    .as_ref()
                    .map(|layout| (layout.season_number, layout.episode_number)),
            )
        })
        .collect::<Vec<_>>();
    rows.sort();
    rows
}

fn has_tag(title: &Title, tag: &str) -> bool {
    title.tags.iter().any(|candidate| candidate == tag)
}

#[tokio::test]
async fn single_hydration_lays_out_a_community_title_and_marks_it_available() {
    let (app, _gateway, shows, created) =
        layout_hydration_fixture(82_001, vec![COMMUNITY_NUMBERING_TAG.into()]).await;

    let hydrated = app
        .hydrate_title_single_apq_with_language(target(&created), "eng")
        .await
        .expect("hydrate");

    assert!(has_tag(&hydrated, LAYOUT_AVAILABLE_TAG));
    assert_eq!(
        episode_layouts(&shows).await,
        vec![
            ("1".into(), None),
            ("2".into(), None),
            ("3".into(), Some((2, 1))),
            ("4".into(), Some((2, 2))),
        ]
    );
}

#[tokio::test]
async fn bulk_hydration_lays_out_a_community_title() {
    let (app, _gateway, shows, created) =
        layout_hydration_fixture(82_002, vec![COMMUNITY_NUMBERING_TAG.into()]).await;

    let outcome = app
        .hydrate_titles_bulk(vec![target(&created)])
        .await
        .expect("hydrate");

    assert!(has_tag(
        &outcome.hydrated_titles[&created.id],
        LAYOUT_AVAILABLE_TAG
    ));
    assert_eq!(
        episode_layouts(&shows).await,
        vec![
            ("1".into(), None),
            ("2".into(), None),
            ("3".into(), Some((2, 1))),
            ("4".into(), Some((2, 2))),
        ]
    );
}

#[tokio::test]
async fn bulk_and_single_hydration_store_the_corrected_bridge_and_write_the_corrected_layout() {
    use scryer_domain::TmdbReleaseNumbering;

    for (id, preference) in [
        (82_021, "auto"),
        (82_023, "official"),
        (82_027, "alternate"),
        (82_028, "dvd"),
    ] {
        let (app, gateway, shows, created) = layout_hydration_fixture(
            id,
            vec![
                COMMUNITY_NUMBERING_TAG.into(),
                format!(
                    "{}{preference}",
                    scryer_domain::RELEASE_NUMBERING_TAG_PREFIX
                ),
            ],
        )
        .await;
        let mut corrected = split_cour_bridge(Some(2));
        corrected.seasons[0].episode_count = Some(2);
        corrected.seasons[1].index = 2;
        corrected.seasons[1].episode_count = Some(2);
        *gateway.served_bridge.lock().unwrap() = Some(Some(corrected.clone()));
        *gateway.served_tmdb_numbering.lock().unwrap() = TmdbReleaseNumbering::Consulted(None);

        let hydrated = app
            .hydrate_title_single_apq_with_language(target(&created), "eng")
            .await
            .unwrap();
        let single = shows.get_anime_numbering_bridge(&created.id).await.unwrap();
        assert_eq!(single, (preference == "auto").then_some(corrected));
        assert!(has_tag(&hydrated, LAYOUT_AVAILABLE_TAG));

        let bulk = app
            .hydrate_titles_bulk(vec![target(&hydrated)])
            .await
            .unwrap();
        assert!(has_tag(
            &bulk.hydrated_titles[&created.id],
            LAYOUT_AVAILABLE_TAG
        ));
        assert_eq!(
            shows.get_anime_numbering_bridge(&created.id).await.unwrap(),
            single
        );
        assert_eq!(
            episode_layouts(&shows).await,
            vec![
                ("1".into(), None),
                ("2".into(), None),
                ("3".into(), Some((2, 1))),
                ("4".into(), Some((2, 2))),
            ]
        );
    }
}

#[tokio::test]
async fn bulk_unavailable_preserves_a_corrected_community_bridge() {
    use scryer_domain::TmdbReleaseNumbering;

    let (app, gateway, shows, created) = layout_hydration_fixture(82_022, vec![]).await;
    let hydrated = app
        .hydrate_title_single_apq_with_language(target(&created), "eng")
        .await
        .unwrap();
    assert!(has_tag(&hydrated, LAYOUT_AVAILABLE_TAG));
    assert!(
        shows
            .list_layout_season_assignments(
                &created.id,
                scryer_domain::LibraryNumbering::Community.as_str()
            )
            .await
            .unwrap()
            .is_empty()
    );
    let corrected = split_cour_bridge(Some(2));
    shows
        .replace_anime_numbering_bridge(&created.id, Some(&corrected))
        .await
        .unwrap();
    *gateway.served_bridge.lock().unwrap() = Some(None);
    *gateway.served_tmdb_numbering.lock().unwrap() = TmdbReleaseNumbering::Unavailable(None);

    let bulk = app
        .hydrate_titles_bulk(vec![target(&hydrated)])
        .await
        .unwrap();
    assert!(has_tag(
        &bulk.hydrated_titles[&created.id],
        LAYOUT_AVAILABLE_TAG
    ));
    assert_eq!(
        shows.get_anime_numbering_bridge(&created.id).await.unwrap(),
        Some(corrected)
    );
}

#[tokio::test]
async fn bulk_canonical_removes_obsolete_bridges_but_keeps_a_pinned_alternate() {
    use scryer_domain::{NumberingBridgeSource, TmdbReleaseNumbering};

    for (id, source, pinned) in [
        (82_024, NumberingBridgeSource::AnimeCommunity, false),
        (82_025, NumberingBridgeSource::TvdbAlternate, false),
        (82_026, NumberingBridgeSource::TvdbAlternate, true),
    ] {
        let tags = if pinned {
            vec![format!(
                "{}alternate",
                scryer_domain::RELEASE_NUMBERING_TAG_PREFIX
            )]
        } else {
            vec![]
        };
        let (app, gateway, shows, created) = layout_hydration_fixture(id, tags).await;
        let hydrated = app
            .hydrate_title_single_apq_with_language(target(&created), "eng")
            .await
            .unwrap();
        assert!(has_tag(&hydrated, LAYOUT_AVAILABLE_TAG));
        let mut stored = split_cour_bridge(Some(2));
        stored.source = source;
        shows
            .replace_anime_numbering_bridge(&created.id, Some(&stored))
            .await
            .unwrap();
        *gateway.served_bridge.lock().unwrap() = Some(None);
        *gateway.served_tmdb_numbering.lock().unwrap() = TmdbReleaseNumbering::Canonical;

        let bulk = app
            .hydrate_titles_bulk(vec![target(&hydrated)])
            .await
            .unwrap();
        assert!(!has_tag(
            &bulk.hydrated_titles[&created.id],
            LAYOUT_AVAILABLE_TAG
        ));
        assert_eq!(
            shows.get_anime_numbering_bridge(&created.id).await.unwrap(),
            pinned.then_some(stored)
        );
    }
}

#[tokio::test]
async fn an_official_title_is_marked_available_and_never_laid_out() {
    let (app, gateway, shows, created) = layout_hydration_fixture(82_003, vec![]).await;

    let hydrated = app
        .hydrate_title_single_apq_with_language(target(&created), "eng")
        .await
        .expect("hydrate");
    assert!(has_tag(&hydrated, LAYOUT_AVAILABLE_TAG));
    assert_eq!(
        shows
            .layout_writes
            .load(std::sync::atomic::Ordering::SeqCst),
        0
    );

    // SMG stops numbering every entry and nothing is frozen: no longer
    // available.
    *gateway.served_bridge.lock().expect("served bridge lock") =
        Some(Some(split_cour_bridge(None)));
    let hydrated = app
        .hydrate_title_single_apq_with_language(target(&hydrated), "eng")
        .await
        .expect("hydrate again");
    assert!(!has_tag(&hydrated, LAYOUT_AVAILABLE_TAG));
    assert!(
        episode_layouts(&shows)
            .await
            .iter()
            .all(|(_, layout)| layout.is_none())
    );
}

#[tokio::test]
async fn a_withdrawn_numbering_keeps_the_frozen_layout_and_its_availability() {
    let (app, gateway, shows, created) =
        layout_hydration_fixture(82_004, vec![COMMUNITY_NUMBERING_TAG.into()]).await;
    let hydrated = app
        .hydrate_title_single_apq_with_language(target(&created), "eng")
        .await
        .expect("hydrate");
    let laid_out = episode_layouts(&shows).await;

    *gateway.served_bridge.lock().expect("served bridge lock") =
        Some(Some(split_cour_bridge(None)));
    let hydrated = app
        .hydrate_title_single_apq_with_language(target(&hydrated), "eng")
        .await
        .expect("hydrate again");

    assert!(has_tag(&hydrated, LAYOUT_AVAILABLE_TAG));
    assert_eq!(episode_layouts(&shows).await, laid_out);
}

#[tokio::test]
async fn canonical_numbering_keeps_the_frozen_layout_and_its_availability() {
    let (app, gateway, shows, created) =
        layout_hydration_fixture(82_029, vec![COMMUNITY_NUMBERING_TAG.into()]).await;
    let hydrated = app
        .hydrate_title_single_apq_with_language(target(&created), "eng")
        .await
        .expect("hydrate");
    let laid_out = episode_layouts(&shows).await;

    *gateway.served_bridge.lock().expect("served bridge lock") = Some(None);
    *gateway.served_tmdb_numbering.lock().unwrap() = scryer_domain::TmdbReleaseNumbering::Canonical;
    let hydrated = app
        .hydrate_title_single_apq_with_language(target(&hydrated), "eng")
        .await
        .expect("hydrate again");

    assert!(has_tag(&hydrated, LAYOUT_AVAILABLE_TAG));
    assert_eq!(episode_layouts(&shows).await, laid_out);
}

#[tokio::test]
async fn a_first_still_from_the_image_refresh_asks_for_the_titles_masters() {
    use super::overlay_settings_store::{
        SettingsOnlyOverlayStore, settings_only_overlays_keeping_masters,
    };
    let tvdb_id = 83_001;
    let mut served = tvdb_series(tvdb_id, None, "Refreshed Stills");
    served.episodes[0].image_url = "https://image.tmdb.org/t/p/original/refreshed.jpg".into();
    let gateway = Arc::new(SeriesTitleGateway {
        titles: vec![served.clone()],
        ..Default::default()
    });
    let (app, user, _) = bootstrap_with_metadata_gateway_and_titles(gateway);
    let overlays =
        settings_only_overlays_keeping_masters(Arc::new(SettingsOnlyOverlayStore::default()));
    let app = app.with_test_overrides(|services| services.with_poster_overlays(Some(overlays)));
    let asked = || {
        app.poster_overlays()
            .expect("overlays")
            .take_episode_master_request()
    };
    let created = app
        .add_title_with_outcome(
            &user,
            series_title(
                "Refreshed Stills",
                vec![ExternalId::new("tvdb".to_string(), tvdb_id.to_string())],
            ),
        )
        .await
        .expect("title should be created")
        .title;
    // The episodes exist without stills.
    let mut stillless = served.episodes.clone();
    for episode in &mut stillless {
        episode.image_url = String::new();
    }
    app.create_series_seasons_and_episodes(&created, &served.seasons, &stillless, &[], &[])
        .await;
    assert!(asked().is_empty());

    // The refresh brings the first still: the title's masters are asked for.
    app.run_title_image_cache_refresh()
        .await
        .expect("image refresh");
    let request = asked();
    assert_eq!(
        request.titles.into_iter().collect::<Vec<_>>(),
        vec![created.id.clone()]
    );

    // A second refresh changes nothing: nothing asked.
    app.run_title_image_cache_refresh()
        .await
        .expect("image refresh again");
    assert!(asked().is_empty());
}

#[tokio::test]
async fn tmdb_release_numbering_hydrates_an_existing_title_and_handles_partial_answers() {
    use scryer_domain::{
        AnimeCommunitySeason, AnimeCommunitySeasonRange, NumberingBridge, NumberingBridgeSource,
        TmdbReleaseNumbering,
    };

    let mut series = tmdb_primary_series(3_100_031, 71_031, "Harbor Lights");
    series.episodes = (1..=28)
        .map(|number| episode(1, number, 0, Some(7_103_100 + i64::from(number))))
        .collect();
    let bridge = NumberingBridge {
        source: NumberingBridgeSource::TmdbRelease,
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
    };

    let gateway = Arc::new(SeriesTitleGateway {
        titles: vec![series],
        ..Default::default()
    });
    let (app, user, _) = bootstrap_with_metadata_gateway_and_titles(gateway.clone());
    let title = app
        .add_title_with_outcome(
            &user,
            series_title(
                "Harbor Lights",
                vec![ExternalId::with_kind("smg", "title", "3100031")],
            ),
        )
        .await
        .unwrap()
        .title;
    let old = app
        .hydrate_title_single_apq_with_language(target(&title), "eng")
        .await
        .unwrap();
    let episodes = stored_episodes(&app, &user, &old.id).await;
    assert_eq!(episodes.len(), 28);
    let shows = &app.services.catalog.shows;
    assert_eq!(
        shows.get_anime_numbering_bridge(&old.id).await.unwrap(),
        None
    );

    *gateway.served_tmdb_numbering.lock().unwrap() =
        TmdbReleaseNumbering::Consulted(Some(bridge.clone()));
    let hydrated = app
        .hydrate_title_single_apq_with_language(target(&old), "eng")
        .await
        .unwrap();
    assert_eq!(stored_episodes(&app, &user, &hydrated.id).await, episodes);
    assert!(!scryer_domain::title_has_community_layout(&hydrated.tags));
    assert_eq!(
        shows.get_anime_numbering_bridge(&old.id).await.unwrap(),
        Some(bridge.clone())
    );

    app.hydrate_titles_bulk(vec![target(&hydrated)])
        .await
        .unwrap();
    let mut fallback = bridge.clone();
    fallback.generated_on = "different payload".into();
    *gateway.served_tmdb_numbering.lock().unwrap() =
        TmdbReleaseNumbering::Unavailable(Some(fallback.clone()));
    let outcome = app
        .hydrate_titles_bulk(vec![target(&hydrated)])
        .await
        .unwrap();
    assert!(outcome.hydrated_titles.contains_key(&old.id));
    assert_eq!(
        shows.get_anime_numbering_bridge(&old.id).await.unwrap(),
        Some(bridge.clone())
    );
    for state in [
        TmdbReleaseNumbering::NotRequested,
        TmdbReleaseNumbering::Unavailable(None),
        TmdbReleaseNumbering::Unavailable(Some(fallback.clone())),
    ] {
        app.replace_numbering_bridge_after_hydration(&hydrated, None, &[], &state)
            .await;
        assert_eq!(
            shows.get_anime_numbering_bridge(&old.id).await.unwrap(),
            Some(bridge.clone())
        );
    }
    for state in [
        TmdbReleaseNumbering::Consulted(None),
        TmdbReleaseNumbering::Unavailable(Some(fallback.clone())),
        TmdbReleaseNumbering::Consulted(None),
    ] {
        app.replace_numbering_bridge_after_hydration(&hydrated, None, &[], &state)
            .await;
        let expected = match state {
            TmdbReleaseNumbering::Unavailable(map) => map,
            _ => None,
        };
        assert_eq!(
            shows.get_anime_numbering_bridge(&old.id).await.unwrap(),
            expected
        );
    }
}

// --- recomputing catalog comparisons after a pass (PSC-107) -------------------

/// A TMDB map whose release season 2 is catalog S01E03 and S01E04.
fn second_release_season() -> scryer_domain::NumberingBridge {
    scryer_domain::NumberingBridge {
        source: scryer_domain::NumberingBridgeSource::TmdbRelease,
        seasons: vec![scryer_domain::AnimeCommunitySeason {
            index: 2,
            episode_count: Some(2),
            ranges: vec![scryer_domain::AnimeCommunitySeasonRange {
                community_episode_start: 1,
                community_episode_end: Some(2),
                tvdb_season: 1,
                tvdb_episode_start: 3,
                tvdb_episode_end: Some(4),
            }],
            ..Default::default()
        }],
        ..Default::default()
    }
}

/// `count` series of two episodes, unhydrated, over a store with two compared
/// catalog sources.
async fn recompute_fixture(
    count: i64,
) -> (
    AppUseCase,
    Arc<SeriesTitleGateway>,
    Arc<FakeCatalogStore>,
    Vec<Title>,
) {
    let name = |number: i64| format!("Recompute Fixture {number}");
    let gateway = Arc::new(SeriesTitleGateway {
        titles: (0..count)
            .map(|number| tvdb_series(83_000 + number, Some(1_083_000 + number), &name(number)))
            .collect(),
        ..Default::default()
    });
    let (app, user, _) = bootstrap_with_metadata_gateway_and_titles(gateway.clone());
    let store = FakeCatalogStore::two_compared();
    let app = store.installed_in(app);
    let mut titles = Vec::new();
    for number in 0..count {
        let external_id = ExternalId::new("tvdb".to_string(), (83_000 + number).to_string());
        titles.push(
            app.add_title_with_outcome(&user, series_title(&name(number), vec![external_id]))
                .await
                .expect("title should be created")
                .title,
        );
    }
    store.take_recomputes();
    (app, gateway, store, titles)
}

#[tokio::test]
async fn a_hydration_asks_for_a_recompute_only_when_episodes_or_the_bridge_changed() {
    let (app, gateway, store, titles) = recompute_fixture(1).await;
    let hydrated = app
        .hydrate_title_single_apq(target(&titles[0]))
        .await
        .expect("first hydration");
    let (reads, requested) = store.take_recomputes();
    let [created] = reads.as_slice() else {
        panic!("one read per pass, got {reads:?}");
    };
    let change = &created.titles()[&hydrated.id];
    assert_eq!(
        change.created_episodes.iter().copied().collect::<Vec<_>>(),
        [(1, 1), (1, 2)]
    );
    assert!(!change.bridge_changed);
    assert_eq!(requested.len(), 2, "one request per source: {requested:?}");

    // The same metadata again, on both surfaces: nothing read or written.
    let writes = store.write_calls();
    app.hydrate_title_single_apq_with_language(target(&hydrated), "eng")
        .await
        .expect("unchanged single hydration");
    app.hydrate_titles_bulk(vec![target(&hydrated)])
        .await
        .expect("unchanged bulk hydration");
    let (reads, requested) = store.take_recomputes();
    assert!(reads.is_empty(), "{reads:?}");
    assert!(requested.is_empty(), "{requested:?}");
    assert_eq!(store.write_calls(), writes);

    // The numbering arrives later, with no new episode.
    *gateway.served_tmdb_numbering.lock().unwrap() =
        scryer_domain::TmdbReleaseNumbering::Consulted(Some(second_release_season()));
    app.hydrate_titles_bulk(vec![target(&hydrated)])
        .await
        .expect("hydration with a bridge");
    let (reads, requested) = store.take_recomputes();
    let [bridged] = reads.as_slice() else {
        panic!("one read per pass, got {reads:?}");
    };
    let change = &bridged.titles()[&hydrated.id];
    assert!(change.bridge_changed);
    assert!(change.created_episodes.is_empty());
    assert_eq!(requested.len(), 2, "{requested:?}");
}

#[tokio::test]
async fn a_pass_over_many_titles_asks_once_per_source() {
    // More titles than one hydration chunk holds.
    let count = crate::catalog_workflow::HYDRATION_BULK_BATCH_SIZE + 5;
    let (app, _, store, titles) = recompute_fixture(count as i64).await;

    let outcome = app
        .hydrate_titles_bulk(titles.iter().map(target).collect())
        .await
        .expect("bulk hydration");

    assert_eq!(outcome.hydrated_titles.len(), count);
    let (reads, requested) = store.take_recomputes();
    assert_eq!(reads.len(), 1, "one read for the whole pass");
    assert_eq!(reads[0].titles().len(), count);
    assert_eq!(requested.len(), 2, "one request per source: {requested:?}");
}

#[tokio::test]
async fn a_catalog_wide_pass_asks_once_across_its_batches() {
    // One title more than a page of the catalog-wide rehydration.
    let (app, _, store, titles) = recompute_fixture(101).await;

    let refreshed = app
        .hydrate_all_titles_for_current_language()
        .await
        .expect("catalog-wide hydration");

    assert_eq!(refreshed, 101);
    let (reads, requested) = store.take_recomputes();
    assert_eq!(reads.len(), 1, "one read for the whole pass");
    assert_eq!(reads[0].titles().len(), titles.len());
    assert_eq!(requested.len(), 2, "one request per source: {requested:?}");
}

/// The background loop hydrates in batches; a burst of them is one pass.
#[tokio::test]
async fn a_background_hydration_burst_is_one_numbering_pass() {
    let count = crate::catalog_workflow::HYDRATION_BULK_BATCH_SIZE + 5;
    let (app, _, store, _) = recompute_fixture(count as i64).await;
    let mut changes = app.runtime.jobs.service_tracker.subscribe();
    let token = tokio_util::sync::CancellationToken::new();
    let handle = tokio::spawn(crate::start_background_title_hydration_loop(
        app.clone(),
        token.clone(),
    ));
    // The service goes idle only once the burst has ended.
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        let mut worked = false;
        loop {
            let status = changes.recv().await.expect("service changes");
            if status.key != crate::ServiceKey::TitleHydration {
                continue;
            }
            match status.state {
                crate::ServiceState::Working => worked = true,
                crate::ServiceState::Idle if worked => break,
                _ => {}
            }
        }
    })
    .await
    .expect("the burst ends");
    token.cancel();
    tokio::time::timeout(std::time::Duration::from_secs(60), handle)
        .await
        .expect("the loop stops")
        .expect("the loop does not panic");
    let (reads, requested) = store.take_recomputes();
    assert_eq!(reads.len(), 1, "one read for the whole burst");
    assert_eq!(requested.len(), 2, "one request per source: {requested:?}");
}

/// Clearing the stored bridge moves the offers it translated, whether or not a
/// hydration follows.
#[tokio::test]
async fn a_release_numbering_change_asks_for_a_recompute() {
    for numbering in ["official", "dvd"] {
        let (app, _, store, titles) = recompute_fixture(1).await;
        let mut title = titles[0].clone();
        app.services
            .catalog
            .shows
            .replace_anime_numbering_bridge(&title.id, Some(&second_release_season()))
            .await
            .expect("the stored bridge");
        // No provider id: no hydration can follow.
        title.external_ids.clear();
        title.tags = vec![format!(
            "{}{numbering}",
            scryer_domain::RELEASE_NUMBERING_TAG_PREFIX
        )];

        app.reconcile_numbering_bridge_after_setting_change(&title)
            .await;

        let (_, requested) = store.take_recomputes();
        assert_eq!(requested.len(), 2, "{numbering}: {requested:?}");
    }
}
