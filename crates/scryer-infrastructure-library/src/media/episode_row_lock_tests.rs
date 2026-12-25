//! The order in which the stores lock several episodes on PostgreSQL: by the
//! bytes of the id, whatever order the caller or the plan would take them in.

use scryer_domain::EpisodeSkipPolicy;

use super::*;

/// Has episodes 1 to `episodes`, stored last to first in one season, so a
/// statement that reads the table as it lies meets the first id last.
async fn catalog_stored_backwards(schema: &PostgresSchema, episodes: u32) -> Catalog {
    let as_it_lies = (*schema.pool.connect_options()).clone().options([
        ("enable_indexscan", "off"),
        ("enable_indexonlyscan", "off"),
        ("enable_bitmapscan", "off"),
    ]);
    let pool = sqlx::postgres::PgPoolOptions::new()
        .connect_with(as_it_lies)
        .await
        .unwrap();
    let catalog = Catalog::new(StoreDatastore::Postgres { pool }).await;
    sqlx::query(
        "INSERT INTO collections (id, title_id, collection_type, collection_index, created_at)
         VALUES ('synthetic-season', $1, 'season', '1', now())",
    )
    .bind(WAITING)
    .execute(&schema.pool)
    .await
    .unwrap();
    catalog
        .apply(
            (1..=episodes)
                .rev()
                .map(|number| {
                    EpisodeWrite::Create(Episode {
                        collection_id: Some("synthetic-season".to_string()),
                        ..episode(WAITING, number)
                    })
                })
                .collect(),
        )
        .await;
    catalog
}

fn layout_of(number: u32) -> EpisodeLayoutWrite {
    EpisodeLayoutWrite {
        episode_id: episode_id(WAITING, number),
        layout: Some(EpisodeLayout {
            season_number: 2,
            episode_number: i32::try_from(number).unwrap(),
            season_name: None,
        }),
        entry_key: None,
    }
}

/// `write` writes every episode of the title. While another transaction holds
/// the first one, `write` waits for it and holds none of the others.
async fn expect_first_episode_first<T: Send + 'static>(
    schema: &PostgresSchema,
    write: impl Future<Output = AppResult<T>> + Send + 'static,
) {
    let first = episode_id(WAITING, 1);
    let (mut gate, gate_pid) = postgres_gate(&schema.pool).await;
    sqlx::query("SELECT id FROM episodes WHERE id = $1 FOR UPDATE")
        .bind(&first)
        .execute(&mut *gate)
        .await
        .unwrap();
    let write = tokio::spawn(write);
    postgres_waiter(&schema.pool, &[gate_pid]).await;
    sqlx::query("SELECT id FROM episodes WHERE title_id = $1 AND id <> $2 FOR UPDATE NOWAIT")
        .bind(WAITING)
        .bind(&first)
        .execute(&mut *gate)
        .await
        .expect("the waiting write holds no later episode");
    gate.commit().await.unwrap();
    if let Err(error) = settled(write).await {
        panic!("the write goes through: {error}");
    }
}

#[tokio::test]
async fn postgres_a_layout_of_several_statements_locks_every_episode_in_order() {
    let Some(schema) = postgres_schema().await else {
        return;
    };
    // One episode more than a statement takes, and the first id in the last.
    let catalog = catalog_stored_backwards(&schema, 501).await;
    let shows = catalog.shows.clone();
    let layouts = (2..=501).chain([1]).map(layout_of).collect::<Vec<_>>();
    expect_first_episode_first(&schema, async move {
        shows
            .apply_episode_layouts(WAITING, "community", &[], &[], &layouts)
            .await
    })
    .await;
    schema.drop_schema().await;
}

#[tokio::test]
async fn postgres_monitoring_a_list_locks_its_episodes_in_order() {
    let Some(schema) = postgres_schema().await else {
        return;
    };
    let catalog = catalog_stored_backwards(&schema, 3).await;
    let shows = catalog.shows.clone();
    expect_first_episode_first(&schema, async move {
        shows
            .set_episodes_monitored(&[3, 1, 2].map(|n| episode_id(WAITING, n)), false)
            .await
    })
    .await;
    schema.drop_schema().await;
}

#[tokio::test]
async fn postgres_monitoring_a_collection_locks_its_episodes_in_order() {
    let Some(schema) = postgres_schema().await else {
        return;
    };
    let catalog = catalog_stored_backwards(&schema, 3).await;
    let shows = catalog.shows.clone();
    expect_first_episode_first(&schema, async move {
        shows
            .set_collection_episodes_monitored(
                "synthetic-season",
                false,
                EpisodeSkipPolicy::default(),
            )
            .await
    })
    .await;
    schema.drop_schema().await;
}

#[tokio::test]
async fn postgres_leaving_community_locks_the_episodes_in_order() {
    let Some(schema) = postgres_schema().await else {
        return;
    };
    let catalog = catalog_stored_backwards(&schema, 3).await;
    catalog
        .tag_every(&["scryer:library-numbering:community"])
        .await;
    catalog
        .shows
        .apply_episode_layouts(WAITING, "community", &[], &[], &[3, 2, 1].map(layout_of))
        .await
        .expect("lay out episodes");
    let titles = catalog.titles.clone();
    expect_first_episode_first(&schema, async move {
        titles
            .update_metadata(WAITING, None, None, Some(Vec::new()), None)
            .await
    })
    .await;
    schema.drop_schema().await;
}
