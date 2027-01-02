//! The name a hydration shows, against the real schema, on both engines. The
//! choice itself is tested beside `TitleMetadataUpdate::settle_shown_name`.

use scryer_application::{
    MetadataFieldUpdate, ShowRepository, TitleMetadataUpdate, TitleRepository,
};
use scryer_domain::{
    Id, MovieEntity, SeriesMovieLink, TaggedAlias, Title, title_naming::AutomaticNaming,
};

use super::{TitleStore, catalog_order_tests::fixture_title, release_day_tests::root_for};
use crate::media::{
    catalog_sources::tests::{Harness, on_both_engines_with_catalog},
    shows::store::ShowStore,
};

on_both_engines_with_catalog!(
    a_refused_provider_name_stays_findable,
    a_rematch_does_not_keep_the_name_of_the_old_work,
    a_linked_movie_keeps_its_latin_title,
    a_blank_provider_name_erases_nothing,
);

const NATIVE: &str = "灯台の旅人";

async fn create(harness: &Harness, name: &str) -> (TitleStore, Title) {
    let store = TitleStore::new(harness.datastore.clone());
    let mut title = fixture_title("subject", name, Some(2024));
    title.root_folder_id = root_for(&harness.datastore, &title.library_id).await;
    title.automatic_naming = Some(AutomaticNaming::Pending);
    let title = store.create(title).await.unwrap();
    (store, title)
}

fn native_update(candidate: Option<(&str, &str)>) -> TitleMetadataUpdate {
    TitleMetadataUpdate {
        name: Some(NATIVE.into()),
        sort_title: Some(NATIVE.into()),
        language: MetadataFieldUpdate::Set("jpn".into()),
        automatic_naming_candidate: candidate
            .map(|(language, name)| (language.to_owned(), name.to_owned())),
        metadata_language: Some("por".into()),
        metadata_fetched_at: Some("2026-10-06T00:00:00Z".into()),
        ..Default::default()
    }
}

async fn a_refused_provider_name_stays_findable(harness: &Harness) {
    let (store, _) = create(harness, NATIVE).await;
    let update = native_update(Some(("por", "O Viajante do Farol")));
    for _ in 0..2 {
        let title = store
            .update_title_hydrated_metadata("subject", update.clone())
            .await
            .unwrap();
        assert_eq!(title.name, "O Viajante do Farol");
        assert_eq!(title.sort_title, None);
        assert_eq!(
            title.catalog_sort_key,
            scryer_domain::title_catalog_sort_key("O Viajante do Farol", Some("por")),
        );
        assert_eq!(
            title.tagged_aliases,
            [TaggedAlias {
                name: NATIVE.into(),
                language: "jpn".into(),
                country: None,
            }],
            "a second hydration must not repeat the alias",
        );
    }

    let form = scryer_domain::title_spelling::title_lookup_form(NATIVE);
    let found = store.find_titles_by_lookup_keys(&[form]).await.unwrap();
    assert!(found.iter().any(|title| title.id == "subject"));
}

async fn a_rematch_does_not_keep_the_name_of_the_old_work(harness: &Harness) {
    let (store, _) = create(harness, "Harbor Kiln").await;
    store
        .update_title_hydrated_metadata(
            "subject",
            TitleMetadataUpdate {
                name: Some("Harbor Kiln".into()),
                automatic_naming_candidate: Some(("eng".into(), "Harbor Kiln".into())),
                metadata_language: Some("eng".into()),
                metadata_fetched_at: Some("2026-10-05T00:00:00Z".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    store
        .replace_match_state("subject", vec![], vec![])
        .await
        .unwrap();
    let title = store
        .update_title_hydrated_metadata(
            "subject",
            native_update(Some(("por", "O Viajante do Farol"))),
        )
        .await
        .unwrap();
    assert_eq!(title.name, "O Viajante do Farol");
    assert_eq!(
        title.automatic_naming(),
        Some(("eng", "Harbor Kiln")),
        "the pinned disk name never moves",
    );
}

async fn a_blank_provider_name_erases_nothing(harness: &Harness) {
    let (store, _) = create(harness, "Harbor Kiln").await;
    for name in [None, Some(""), Some(" ")] {
        let title = store
            .update_title_hydrated_metadata(
                "subject",
                TitleMetadataUpdate {
                    name: name.map(str::to_owned),
                    metadata_language: Some("por".into()),
                    metadata_fetched_at: Some("2026-10-06T00:00:00Z".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(title.name, "Harbor Kiln");
        assert!(title.tagged_aliases.is_empty());
        assert!(title.aliases.is_empty());
    }
}

async fn a_linked_movie_keeps_its_latin_title(harness: &Harness) {
    create(harness, "Harbor Kiln").await;
    let shows = ShowStore::new(harness.datastore.clone());
    let link = |name: &str| {
        let now = chrono::Utc::now();
        SeriesMovieLink {
            id: Id::new().0,
            series_title_id: "subject".into(),
            movie: MovieEntity {
                id: Id::new().0,
                title: name.into(),
                sort_title: Some(name.to_owned()).filter(|name| !name.is_empty()),
                slug: None,
                year: Some(2024),
                overview: None,
                poster_url: None,
                background_url: None,
                language: None,
                runtime_minutes: None,
                content_status: None,
                studio: None,
                digital_release_date: None,
                imdb_id: None,
                tvdb_id: Some("881001".into()),
                tmdb_id: None,
                mal_id: None,
                anidb_id: None,
                ratings: None,
                credits: None,
                created_at: now,
                updated_at: now,
            },
            placement: None,
            narrative_order: None,
            after_season: None,
            before_season: None,
            linked_episode_id: None,
            association_confidence: None,
            continuity_status: None,
            movie_form: None,
            confidence: None,
            signal_summary: None,
            source: None,
            monitoring_override: None,
            metadata_active: true,
            monitored: true,
            legacy_collection_id: None,
            tags: Vec::new(),
            created_at: now,
            updated_at: now,
        }
    };
    for (incoming, shown, sorted) in [
        (NATIVE, NATIVE, Some(NATIVE)),
        ("Lantern Keeper", "Lantern Keeper", Some("Lantern Keeper")),
        (NATIVE, "Lantern Keeper", None),
        ("", "Lantern Keeper", None),
        ("O Faroleiro", "O Faroleiro", Some("O Faroleiro")),
    ] {
        let saved = shows
            .upsert_series_movie_link(link(incoming))
            .await
            .unwrap();
        assert_eq!(saved.movie.title, shown);
        assert_eq!(saved.movie.sort_title.as_deref(), sorted);
    }
}
