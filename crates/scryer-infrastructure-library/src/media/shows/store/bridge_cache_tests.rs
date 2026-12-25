//! The bridge read cache against the real schema: reads are served from
//! memory, and every in-process path that changes or removes a bridge row
//! drops the cached value. Rows are changed behind the store's back with raw
//! SQL, so a read that still returns the old value proves it never reached the
//! database.

use std::sync::Arc;

use scryer_application::{ShowRepository, TitleRepository};
use scryer_domain::{AnimeCommunitySeason, AnimeNumberingBridge};
use sqlx::sqlite::SqlitePoolOptions;

use super::{ShowStore, get_anime_numbering_bridge_query};
use crate::media::titles::store::TitleStore;
use crate::queries::sql_runtime::{SqlArg, SqlRuntime, StoreDatastore};

const TITLE: &str = "title-synthetic-bridge";

async fn datastore() -> StoreDatastore {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .expect("in-memory sqlite should open");
    scryer_infrastructure_datastore::migrations::replay_source_catalog_for_fresh_install(
        &pool, None, true,
    )
    .await
    .expect("fresh migrations should apply");
    StoreDatastore::Sqlite {
        pool,
        writer_gate: Arc::new(tokio::sync::Mutex::new(())),
    }
}

async fn run(datastore: &StoreDatastore, sql: &str, args: Vec<SqlArg>) {
    SqlRuntime::execute_write(datastore, "bridge_cache_fixture", sql, args)
        .await
        .unwrap_or_else(|error| panic!("fixture statement failed: {error}\n{sql}"));
}

async fn insert_title(datastore: &StoreDatastore, id: &str) {
    run(
        datastore,
        "INSERT INTO titles (id, name, name_normalized, facet, monitored, status, tags,
                             external_ids, created_at, library_id, root_folder_id)
         VALUES ({}, {}, {}, 'anime', TRUE, 'active', '[]', '[]', '2026-01-01T00:00:00Z',
                 'library-synthetic', 'root-synthetic')",
        vec![
            SqlArg::Text(id.to_string()),
            SqlArg::Text(format!("Synthetic Show {id}")),
            SqlArg::Text(id.to_string()),
        ],
    )
    .await;
}

/// Overwrite (or create) the row without going through any store.
async fn write_row_behind_the_store(
    datastore: &StoreDatastore,
    id: &str,
    bridge: &AnimeNumberingBridge,
) {
    run(
        datastore,
        "DELETE FROM title_anime_numbering_bridges WHERE title_id = {}",
        vec![SqlArg::Text(id.to_string())],
    )
    .await;
    run(
        datastore,
        "INSERT INTO title_anime_numbering_bridges
             (title_id, generated_on, corroborating_order, source, seasons_json, updated_at)
         VALUES ({}, {}, NULL, 'anime_community', {}, '2026-01-01T00:00:00Z')",
        vec![
            SqlArg::Text(id.to_string()),
            SqlArg::Text(bridge.generated_on.clone()),
            SqlArg::Text(serde_json::to_string(&bridge.seasons).unwrap()),
        ],
    )
    .await;
}

fn bridge(tag: &str) -> AnimeNumberingBridge {
    AnimeNumberingBridge {
        generated_on: tag.to_string(),
        seasons: vec![AnimeCommunitySeason {
            season_number: None,
            display_title: None,
            index: 1,
            anidb_id: None,
            anilist_id: None,
            mal_id: None,
            titles: vec![format!("Synthetic Cour {tag}")],
            ranges: Vec::new(),
            absolute_start: Some(1),
            contiguous_absolute_start: None,
            episode_count: Some(12),
        }],
        ..Default::default()
    }
}

async fn read(shows: &ShowStore, id: &str) -> Option<AnimeNumberingBridge> {
    shows
        .get_anime_numbering_bridge(id)
        .await
        .expect("bridge read")
}

/// A show store and a title store wired to one cache, as the assembly does.
fn stores(datastore: &StoreDatastore) -> (ShowStore, TitleStore) {
    let shows = ShowStore::new(datastore.clone());
    let titles = TitleStore::new(datastore.clone())
        .with_anime_numbering_bridge_cache(shows.anime_numbering_bridge_cache());
    (shows, titles)
}

/// A batch reads the titles the cache does not hold, caches them, absent ones
/// included, and leaves out the one whose row does not parse.
#[tokio::test]
async fn a_batch_read_fills_the_cache_and_leaves_out_an_unreadable_row() {
    let datastore = datastore().await;
    for id in ["cached", "stored", "none", "broken"] {
        insert_title(&datastore, id).await;
    }
    write_row_behind_the_store(&datastore, "cached", &bridge("cached")).await;
    write_row_behind_the_store(&datastore, "stored", &bridge("stored")).await;
    write_row_behind_the_store(&datastore, "broken", &bridge("broken")).await;
    run(
        &datastore,
        "UPDATE title_anime_numbering_bridges SET seasons_json = {} WHERE title_id = {}",
        vec![
            SqlArg::Text("{".to_string()),
            SqlArg::Text("broken".to_string()),
        ],
    )
    .await;
    let (shows, _) = stores(&datastore);
    assert_eq!(read(&shows, "cached").await, Some(bridge("cached")));
    write_row_behind_the_store(&datastore, "cached", &bridge("behind")).await;

    let ids = ["cached", "stored", "none", "broken"].map(str::to_string);
    let bridges = shows
        .list_anime_numbering_bridges(&ids)
        .await
        .expect("batch bridge read");
    assert_eq!(
        bridges,
        std::collections::HashMap::from([
            ("cached".to_string(), Some(bridge("cached"))),
            ("stored".to_string(), Some(bridge("stored"))),
            ("none".to_string(), None),
        ])
    );

    write_row_behind_the_store(&datastore, "stored", &bridge("behind")).await;
    write_row_behind_the_store(&datastore, "none", &bridge("behind")).await;
    assert_eq!(read(&shows, "stored").await, Some(bridge("stored")));
    assert_eq!(read(&shows, "none").await, None);
}

#[tokio::test]
async fn repeated_reads_are_served_without_the_database() {
    let datastore = datastore().await;
    insert_title(&datastore, TITLE).await;
    let (shows, _) = stores(&datastore);
    shows
        .replace_anime_numbering_bridge(TITLE, Some(&bridge("first")))
        .await
        .unwrap();

    assert_eq!(read(&shows, TITLE).await, Some(bridge("first")));
    write_row_behind_the_store(&datastore, TITLE, &bridge("behind")).await;
    for _ in 0..3 {
        assert_eq!(
            read(&shows, TITLE).await,
            Some(bridge("first")),
            "a cached read must not reach the database"
        );
    }
}

#[tokio::test]
async fn an_absent_bridge_is_cached_until_a_bridge_is_written() {
    let datastore = datastore().await;
    insert_title(&datastore, TITLE).await;
    let (shows, _) = stores(&datastore);

    assert_eq!(read(&shows, TITLE).await, None);
    write_row_behind_the_store(&datastore, TITLE, &bridge("behind")).await;
    assert_eq!(
        read(&shows, TITLE).await,
        None,
        "the absence is cached, so the row written behind the store stays unseen"
    );

    shows
        .replace_anime_numbering_bridge(TITLE, Some(&bridge("hydrated")))
        .await
        .unwrap();
    assert_eq!(read(&shows, TITLE).await, Some(bridge("hydrated")));
}

#[tokio::test]
async fn replacing_or_removing_a_bridge_invalidates_it() {
    let datastore = datastore().await;
    insert_title(&datastore, TITLE).await;
    let (shows, _) = stores(&datastore);

    shows
        .replace_anime_numbering_bridge(TITLE, Some(&bridge("one")))
        .await
        .unwrap();
    assert_eq!(read(&shows, TITLE).await, Some(bridge("one")));
    shows
        .replace_anime_numbering_bridge(TITLE, Some(&bridge("two")))
        .await
        .unwrap();
    assert_eq!(read(&shows, TITLE).await, Some(bridge("two")));
    shows
        .replace_anime_numbering_bridge(TITLE, None)
        .await
        .unwrap();
    assert_eq!(read(&shows, TITLE).await, None);
}

#[tokio::test]
async fn a_failed_replace_still_drops_the_cached_value() {
    let datastore = datastore().await;
    insert_title(&datastore, TITLE).await;
    let (shows, _) = stores(&datastore);
    shows
        .replace_anime_numbering_bridge(TITLE, Some(&bridge("cached")))
        .await
        .unwrap();
    assert_eq!(read(&shows, TITLE).await, Some(bridge("cached")));

    write_row_behind_the_store(&datastore, TITLE, &bridge("behind")).await;
    run(
        &datastore,
        "CREATE TRIGGER fail_bridge_write BEFORE INSERT ON title_anime_numbering_bridges
         BEGIN SELECT RAISE(ABORT, 'injected bridge write failure'); END",
        vec![],
    )
    .await;
    shows
        .replace_anime_numbering_bridge(TITLE, Some(&bridge("rejected")))
        .await
        .unwrap_err();
    assert_eq!(
        read(&shows, TITLE).await,
        Some(bridge("behind")),
        "a write that failed must not leave the pre-write value cached"
    );
}

#[tokio::test]
async fn deleting_the_title_drops_its_cascaded_bridge() {
    let datastore = datastore().await;
    insert_title(&datastore, TITLE).await;
    let (shows, titles) = stores(&datastore);
    shows
        .replace_anime_numbering_bridge(TITLE, Some(&bridge("doomed")))
        .await
        .unwrap();
    assert_eq!(read(&shows, TITLE).await, Some(bridge("doomed")));

    TitleRepository::delete(&titles, TITLE).await.unwrap();
    assert_eq!(
        read(&shows, TITLE).await,
        None,
        "the row cascaded away with the title, and the cache must follow"
    );
}

#[tokio::test]
async fn editing_the_title_picks_up_a_bridge_written_outside_the_process() {
    let datastore = datastore().await;
    insert_title(&datastore, TITLE).await;
    let (shows, titles) = stores(&datastore);
    assert_eq!(read(&shows, TITLE).await, None);

    write_row_behind_the_store(&datastore, TITLE, &bridge("external")).await;
    TitleRepository::update_metadata(
        &titles,
        TITLE,
        Some(format!("Synthetic Show {TITLE}")),
        None,
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(read(&shows, TITLE).await, Some(bridge("external")));
}

/// A read that fetched the old row, then lost the race to a write that
/// committed and invalidated before the read installed, must not install.
/// The interleaving is driven inside the loader, so it is exact.
#[tokio::test]
async fn a_read_racing_a_write_never_installs_the_stale_value() {
    let datastore = datastore().await;
    insert_title(&datastore, TITLE).await;
    let (shows, _) = stores(&datastore);
    shows
        .replace_anime_numbering_bridge(TITLE, Some(&bridge("old")))
        .await
        .unwrap();
    let cache = shows.anime_numbering_bridge_cache();
    cache.clear();

    let raced = cache
        .get_or_load(TITLE, || async {
            let stale = get_anime_numbering_bridge_query(shows.read_target(), TITLE).await?;
            shows
                .replace_anime_numbering_bridge(TITLE, Some(&bridge("new")))
                .await?;
            Ok(stale)
        })
        .await
        .unwrap();
    assert_eq!(
        raced,
        Some(bridge("old")),
        "the racing reader itself saw the pre-write row"
    );
    assert_eq!(cache.lookup(TITLE), None, "but it must not have cached it");
    assert_eq!(read(&shows, TITLE).await, Some(bridge("new")));
}

async fn claimed_titles(datastore: &StoreDatastore) -> Vec<String> {
    let StoreDatastore::Sqlite { pool, .. } = datastore else {
        panic!("SQLite fixture required")
    };
    sqlx::query_scalar("SELECT title_id FROM title_search_index_queue ORDER BY seq")
        .fetch_all(pool)
        .await
        .expect("queue should load")
}

/// The same cour names under a different generation stamp, which is what a
/// routine bridge refresh from the gateway looks like.
fn bridge_with_cours(generated_on: &str, cours: &[&str]) -> AnimeNumberingBridge {
    AnimeNumberingBridge {
        generated_on: generated_on.to_string(),
        seasons: vec![AnimeCommunitySeason {
            season_number: None,
            display_title: None,
            index: 1,
            anidb_id: None,
            anilist_id: None,
            mal_id: None,
            titles: cours.iter().map(|cour| cour.to_string()).collect(),
            ranges: Vec::new(),
            absolute_start: Some(1),
            contiguous_absolute_start: None,
            episode_count: Some(12),
        }],
        ..Default::default()
    }
}

#[tokio::test]
async fn numbering_bridge_replace_with_the_same_cour_names_does_not_claim_the_title() {
    let datastore = datastore().await;
    insert_title(&datastore, TITLE).await;
    let (shows, _) = stores(&datastore);

    shows
        .replace_anime_numbering_bridge(
            TITLE,
            Some(&bridge_with_cours("first", &["Synthetic Cour Alpha"])),
        )
        .await
        .unwrap();
    assert_eq!(
        claimed_titles(&datastore).await,
        vec![TITLE.to_string()],
        "the first bridge adds cour names, so the title is claimed"
    );

    shows
        .replace_anime_numbering_bridge(
            TITLE,
            Some(&bridge_with_cours("second", &["Synthetic Cour Alpha"])),
        )
        .await
        .unwrap();
    assert_eq!(
        claimed_titles(&datastore).await,
        vec![TITLE.to_string()],
        "a bridge naming the same cours leaves the projection and the queue alone"
    );

    shows
        .replace_anime_numbering_bridge(
            TITLE,
            Some(&bridge_with_cours("third", &["Synthetic Cour Bravo"])),
        )
        .await
        .unwrap();
    assert_eq!(
        claimed_titles(&datastore).await,
        vec![TITLE.to_string(), TITLE.to_string()],
        "a changed cour name is claimed again"
    );
}

async fn tmdb_release_bridge_round_trip(datastore: StoreDatastore) {
    insert_title(&datastore, TITLE).await;
    let mut tmdb = scryer_domain::NumberingBridge {
        source: scryer_domain::NumberingBridgeSource::TmdbRelease,
        seasons: vec![AnimeCommunitySeason {
            index: 2,
            episode_count: Some(15),
            ranges: vec![scryer_domain::AnimeCommunitySeasonRange {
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
    let shows = ShowStore::new(datastore.clone());
    assert!(
        shows
            .replace_numbering_bridge_unless(TITLE, Some(&tmdb), &[])
            .await
            .unwrap()
    );
    assert!(
        !shows
            .replace_numbering_bridge_unless(TITLE, Some(&tmdb), &[])
            .await
            .unwrap()
    );
    let mut regenerated = tmdb.clone();
    regenerated.generated_on = "new timestamp only".into();
    assert!(
        !shows
            .replace_numbering_bridge_unless(TITLE, Some(&regenerated), &[])
            .await
            .unwrap()
    );
    // A new store forces a database read, independent of the writer's cache.
    let reader = ShowStore::new(datastore.clone());
    assert_eq!(read(&reader, TITLE).await, Some(tmdb.clone()));
    let preserve = [scryer_domain::NumberingBridgeSource::TmdbRelease];
    assert!(
        !shows
            .replace_numbering_bridge_unless(TITLE, None, &preserve)
            .await
            .unwrap()
    );
    let mut fallback = tmdb.clone();
    fallback.generated_on = "incomplete response".into();
    fallback.seasons[0].ranges[0].tvdb_season = 2;
    assert!(
        !shows
            .replace_numbering_bridge_unless(TITLE, Some(&fallback), &preserve)
            .await
            .unwrap()
    );
    assert_eq!(
        read(&ShowStore::new(datastore.clone()), TITLE).await,
        Some(tmdb.clone())
    );
    tmdb.seasons[0].ranges[0].tvdb_episode_start = 13;
    tmdb.seasons[0].ranges[0].tvdb_episode_end = Some(27);
    assert!(
        shows
            .replace_numbering_bridge_unless(TITLE, Some(&tmdb), &[])
            .await
            .unwrap()
    );
    for order in [Some("alternate".into()), None] {
        tmdb.corroborating_order = order;
        assert!(
            shows
                .replace_numbering_bridge_unless(TITLE, Some(&tmdb), &[])
                .await
                .unwrap()
        );
    }
    assert_eq!(
        read(&ShowStore::new(datastore.clone()), TITLE).await,
        Some(tmdb)
    );
    shows
        .replace_anime_numbering_bridge(TITLE, None)
        .await
        .unwrap();
    assert_eq!(read(&shows, TITLE).await, None);
    assert_eq!(read(&ShowStore::new(datastore.clone()), TITLE).await, None);
    assert!(
        shows
            .replace_numbering_bridge_unless(TITLE, Some(&fallback), &preserve)
            .await
            .unwrap()
    );
    assert_eq!(
        read(&ShowStore::new(datastore), TITLE).await,
        Some(fallback)
    );
}

#[tokio::test]
async fn tmdb_release_bridge_round_trips_on_sqlite() {
    tmdb_release_bridge_round_trip(datastore().await).await;
}

#[tokio::test]
async fn tmdb_release_bridge_round_trips_on_postgres() {
    use scryer_infrastructure_datastore::{MigrationMode, postgres::PostgresServices};
    let Some(admin_url) = std::env::var("SCRYER_TEST_POSTGRES_URL")
        .ok()
        .filter(|url| !url.trim().is_empty())
    else {
        eprintln!("skipping PostgreSQL bridge test without SCRYER_TEST_POSTGRES_URL");
        return;
    };
    let database = format!("scryer_bridge_{}", uuid::Uuid::new_v4().simple());
    let admin = sqlx::PgPool::connect(&admin_url)
        .await
        .expect("postgres admin");
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {database}")))
        .execute(&admin)
        .await
        .expect("create test database");
    let mut url = url::Url::parse(&admin_url).expect("postgres url");
    url.set_path(&format!("/{database}"));
    {
        let services = PostgresServices::new_with_mode(url.as_str(), MigrationMode::Apply)
            .await
            .expect("postgres services");
        tmdb_release_bridge_round_trip(services.datastore()).await;
    }
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "DROP DATABASE {database} WITH (FORCE)"
    )))
    .execute(&admin)
    .await
    .expect("drop test database");
}
