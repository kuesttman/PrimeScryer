//! The order in which the stores lock several episodes on PostgreSQL: by the
//! bytes of the id, whatever order the caller or the plan would take them in,
//! and before a link to one of them goes.

use scryer_application::{
    EpisodeFileReassignOutcome, EpisodeFileReassignRequest, EpisodeLinkReplacement,
    EpisodeMergeUndoTarget, InsertMediaFileInput, MediaFileAnalysis, MediaFileRepository,
};
use scryer_domain::EpisodeSkipPolicy;

use super::*;
use crate::media::search::media_file_store::MediaFileStore;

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
async fn psc180_postgres_concurrent_first_scan_link_falls_back_to_additional() {
    tokio::time::timeout(RACE_BOUND, async {
        let Some(schema) = postgres_schema().await else {
            return;
        };
        let _catalog = catalog_stored_backwards(&schema, 1).await;
        let store = MediaFileStore::new(schema.datastore());
        let first = store
            .insert_media_file(&InsertMediaFileInput {
                title_id: WAITING.into(),
                file_path: "/synthetic/first-scan.mkv".into(),
                ..Default::default()
            })
            .await
            .unwrap();
        let second = store
            .insert_media_file(&InsertMediaFileInput {
                title_id: WAITING.into(),
                file_path: "/synthetic/second-scan.mkv".into(),
                ..Default::default()
            })
            .await
            .unwrap();
        let episode = episode_id(WAITING, 1);
        let (mut gate, gate_pid) = postgres_gate(&schema.pool).await;
        sqlx::query("SELECT id FROM titles WHERE id = $1 FOR NO KEY UPDATE")
            .bind(WAITING)
            .execute(&mut *gate)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO file_episode_map (file_id, episode_id, role) VALUES ($1, $2, 'primary')",
        )
        .bind(&first)
        .bind(&episode)
        .execute(&mut *gate)
        .await
        .unwrap();

        let pending = tokio::spawn({
            let episode = episode.clone();
            let second = second.clone();
            async move {
                store
                    .link_first_scan_file_to_episode(&second, &episode)
                    .await
            }
        });
        postgres_waiter(&schema.pool, &[gate_pid]).await;
        gate.commit().await.unwrap();
        assert!(!settled(pending).await.unwrap());

        let rows = sqlx::query_as::<_, (String, String)>(
            "SELECT file_id, role FROM file_episode_map WHERE episode_id = $1 ORDER BY role",
        )
        .bind(&episode)
        .fetch_all(&schema.pool)
        .await
        .unwrap();
        assert_eq!(
            rows,
            [
                (second, "additional".to_string()),
                (first, "primary".to_string()),
            ]
        );
        schema.drop_schema().await;
    })
    .await
    .expect("concurrent scan links should finish");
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

/// One file linked to episode 1, which a merge is about to retire into 2.
async fn linked_file(schema: &PostgresSchema) -> (MediaFileStore, String) {
    let catalog = catalog_stored_backwards(schema, 2).await;
    let files = MediaFileStore::new(schema.datastore());
    let file_id = files
        .insert_media_file(&InsertMediaFileInput {
            title_id: WAITING.to_string(),
            file_path: "/library/synthetic/disc.iso".to_string(),
            size_bytes: 1,
            ..Default::default()
        })
        .await
        .expect("store file");
    files
        .link_file_to_episode(&file_id, &episode_id(WAITING, 1))
        .await
        .expect("link file");
    drop(catalog);
    (files, file_id)
}

/// Merges episode `from` into `into` while `write`, which moves the file's link the same
/// way, runs beside it: lock both episodes, let `write` start and wait, then
/// move the link and retire the episode. The link must be free for the merge.
async fn merge_beside<T: Send + 'static>(
    schema: &PostgresSchema,
    file_id: &str,
    (from, into): (u32, u32),
    write: impl Future<Output = AppResult<T>> + Send + 'static,
) -> T {
    let (mut merge, merge_pid) = postgres_gate(&schema.pool).await;
    sqlx::query("SELECT id FROM episodes WHERE title_id = $1 ORDER BY id COLLATE \"C\" FOR UPDATE")
        .bind(WAITING)
        .execute(&mut *merge)
        .await
        .unwrap();
    let write = tokio::spawn(write);
    postgres_waiter(&schema.pool, &[merge_pid]).await;
    sqlx::query("SELECT 1 FROM file_episode_map WHERE file_id = $1 FOR UPDATE NOWAIT")
        .bind(file_id)
        .execute(&mut *merge)
        .await
        .expect("the waiting write holds no link");
    sqlx::query("UPDATE file_episode_map SET episode_id = $1 WHERE file_id = $2")
        .bind(episode_id(WAITING, into))
        .bind(file_id)
        .execute(&mut *merge)
        .await
        .unwrap();
    sqlx::query("DELETE FROM episodes WHERE id = $1")
        .bind(episode_id(WAITING, from))
        .execute(&mut *merge)
        .await
        .unwrap();
    merge.commit().await.unwrap();
    let outcome = settled(write).await;
    let linked: Vec<String> =
        sqlx::query_scalar("SELECT episode_id FROM file_episode_map WHERE file_id = $1")
            .bind(file_id)
            .fetch_all(&schema.pool)
            .await
            .unwrap();
    assert_eq!(linked, [episode_id(WAITING, into)]);
    match outcome {
        Ok(outcome) => outcome,
        Err(error) => panic!("the write goes through: {error}"),
    }
}

#[tokio::test]
async fn postgres_a_link_repair_waits_for_a_merge_before_it_removes_a_link() {
    let Some(schema) = postgres_schema().await else {
        return;
    };
    let (files, file_id) = linked_file(&schema).await;
    let file = file_id.clone();
    let outcome = merge_beside(&schema, &file_id, (1, 2), async move {
        files
            .replace_file_episode_links(&file, &[episode_id(WAITING, 1)], &[episode_id(WAITING, 2)])
            .await
    })
    .await;
    // The merge moved the link first, so the repair's reading is out of date.
    assert_eq!(outcome, EpisodeLinkReplacement::Skipped);
    schema.drop_schema().await;
}

#[tokio::test]
async fn postgres_a_disc_map_waits_for_a_merge_before_it_removes_a_link() {
    let Some(schema) = postgres_schema().await else {
        return;
    };
    let (files, file_id) = linked_file(&schema).await;
    let stored = files
        .get_media_file_by_id(&file_id)
        .await
        .expect("read file")
        .expect("the file is stored");
    let mut analysis = MediaFileAnalysis::default();
    analysis.details.revision = 1;
    analysis.details.disc = Some(
        serde_json::from_value(serde_json::json!({
            "disc_type": "bluray", "selected_title_id": "00001",
            "titles": [
                {"id": "00001", "duration_seconds": 1800.0, "report": {"status": "complete"}}
            ],
            "selection": {"episode_mappings": [
                {"disc_title_id": "00001", "episode_ids": [episode_id(WAITING, 2)]}
            ]}
        }))
        .unwrap(),
    );
    let published = merge_beside(&schema, &file_id, (1, 2), async move {
        files
            .update_media_file_analysis_if_unchanged(&stored, analysis)
            .await
    })
    .await;
    assert!(published);
    schema.drop_schema().await;
}

fn move_file_to(file_id: &str, number: u32) -> EpisodeFileReassignRequest {
    EpisodeFileReassignRequest {
        file_id: file_id.to_string(),
        title_id: WAITING.to_string(),
        episode_ids: vec![episode_id(WAITING, number)],
        replace: false,
    }
}

#[tokio::test]
async fn postgres_a_file_reassignment_waits_for_a_merge_before_it_removes_a_link() {
    let Some(schema) = postgres_schema().await else {
        return;
    };
    let (files, file_id) = linked_file(&schema).await;
    let request = move_file_to(&file_id, 2);
    let outcome = merge_beside(&schema, &file_id, (1, 2), async move {
        files.reassign_file_episode_links(&request).await
    })
    .await;
    assert!(
        matches!(outcome, EpisodeFileReassignOutcome::Reassigned(_)),
        "{outcome:?}"
    );
    schema.drop_schema().await;
}

#[tokio::test]
async fn postgres_undoing_a_reassignment_waits_for_a_merge_before_it_removes_a_link() {
    let Some(schema) = postgres_schema().await else {
        return;
    };
    let (files, file_id) = linked_file(&schema).await;
    let EpisodeFileReassignOutcome::Reassigned(reassignment) = files
        .reassign_file_episode_links(&move_file_to(&file_id, 2))
        .await
        .expect("reassign file")
    else {
        panic!("the file moves to episode 2");
    };
    merge_beside(&schema, &file_id, (2, 1), async move {
        files.restore_file_episode_links(&reassignment).await
    })
    .await;
    schema.drop_schema().await;
}

/// Which deletion of a title runs.
#[derive(Clone, Copy)]
enum Deletion {
    /// `WAITING` and `IGNORED` in one batch.
    Batch,
    /// `WAITING` alone.
    Single,
}

impl Deletion {
    fn titles(self) -> Vec<String> {
        match self {
            Self::Batch => [WAITING, IGNORED].map(str::to_string).to_vec(),
            Self::Single => vec![WAITING.to_string()],
        }
    }
}

/// Runs `deletion` while another transaction holds `held`, a row of one of its
/// titles. It waits for the row with `free`, a row it takes later, and every
/// signature and search term of theirs still free, and then deletes those
/// titles only.
async fn expect_delete_waits_for(deletion: Deletion, held: &str, free: Option<&str>) {
    let Some(schema) = postgres_schema().await else {
        return;
    };
    let catalog = Catalog::new(schema.datastore()).await;
    for id in TITLES {
        sqlx::query(
            "INSERT INTO collections (id, title_id, collection_type, collection_index, created_at)
             VALUES ($1 || '-season', $1, 'season', '1', now())",
        )
        .bind(id)
        .execute(&schema.pool)
        .await
        .unwrap();
        catalog
            .shows
            .create_episode(Episode {
                collection_id: Some(format!("{id}-season")),
                ..episode(id, 1)
            })
            .await
            .expect("create episode");
    }
    catalog.hydrate_every("continuing").await;
    catalog.sign_all().await;

    let (mut gate, gate_pid) = postgres_gate(&schema.pool).await;
    sqlx::query(sqlx::AssertSqlSafe(held))
        .execute(&mut *gate)
        .await
        .unwrap();
    let titles = catalog.titles.clone();
    let doomed = deletion.titles();
    let deleting = tokio::spawn(async move {
        match deletion {
            Deletion::Batch => {
                titles
                    .delete_titles_with_records(&deletion.titles(), None)
                    .await
            }
            Deletion::Single => titles.delete(WAITING).await.map(|()| true),
        }
    });
    postgres_waiter(&schema.pool, &[gate_pid]).await;
    if let Some(later) = free {
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!("{later} FOR UPDATE NOWAIT")))
            .fetch_all(&mut *gate)
            .await
            .expect("the waiting deletion holds no later row");
        assert_eq!(rows.len(), 1, "{later}");
    }
    for table in ["library_probe_signatures", "title_search_terms"] {
        let free = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT 1 FROM {table} WHERE title_id = ANY ($1) FOR UPDATE NOWAIT"
        )))
        .bind(doomed.clone())
        .fetch_all(&mut *gate)
        .await
        .unwrap_or_else(|error| panic!("the waiting deletion holds {table}: {error}"));
        assert!(free.len() >= doomed.len(), "{table}: {}", free.len());
    }
    gate.commit().await.unwrap();

    assert!(settled(deleting).await.expect("delete titles"));
    let mut left: Vec<String> = sqlx::query_scalar("SELECT id FROM titles")
        .fetch_all(&schema.pool)
        .await
        .unwrap();
    left.sort_unstable();
    let mut kept = TITLES.map(str::to_string).to_vec();
    kept.retain(|id| !doomed.contains(id));
    kept.sort_unstable();
    assert_eq!(left, kept);
    schema.drop_schema().await;
}

/// The first title by id, which the batch names last.
#[tokio::test]
async fn postgres_a_batch_deletion_takes_the_titles_first() {
    expect_delete_waits_for(
        Deletion::Batch,
        &format!("SELECT id FROM titles WHERE id = '{IGNORED}' FOR NO KEY UPDATE"),
        Some(&format!("SELECT id FROM titles WHERE id = '{WAITING}'")),
    )
    .await;
}

#[tokio::test]
async fn postgres_a_batch_deletion_takes_the_episodes_before_the_signature() {
    expect_delete_waits_for(
        Deletion::Batch,
        &format!("SELECT id FROM episodes WHERE title_id = '{WAITING}' FOR NO KEY UPDATE"),
        None,
    )
    .await;
}

/// A batch takes the title before its search terms. A deletion of that title
/// alone that took the terms first would deadlock with it.
#[tokio::test]
async fn postgres_a_single_deletion_takes_the_title_first() {
    expect_delete_waits_for(
        Deletion::Single,
        &format!("SELECT id FROM titles WHERE id = '{WAITING}' FOR NO KEY UPDATE"),
        None,
    )
    .await;
}

#[tokio::test]
async fn postgres_a_single_deletion_takes_the_episodes_before_the_signature() {
    expect_delete_waits_for(
        Deletion::Single,
        &format!("SELECT id FROM episodes WHERE title_id = '{WAITING}' FOR NO KEY UPDATE"),
        None,
    )
    .await;
}

/// Deleting a season holds it and then detaches its episodes, so a deletion of
/// the title that held the episodes first would deadlock with it.
#[tokio::test]
async fn postgres_a_single_deletion_takes_the_season_before_the_episodes() {
    expect_delete_waits_for(
        Deletion::Single,
        &format!("SELECT id FROM collections WHERE title_id = '{WAITING}' FOR NO KEY UPDATE"),
        Some(&format!(
            "SELECT id FROM episodes WHERE title_id = '{WAITING}'"
        )),
    )
    .await;
}

#[tokio::test]
async fn postgres_a_batch_deletion_takes_the_seasons_before_the_episodes() {
    expect_delete_waits_for(
        Deletion::Batch,
        &format!("SELECT id FROM collections WHERE title_id = '{WAITING}' FOR NO KEY UPDATE"),
        Some(&format!(
            "SELECT id FROM episodes WHERE title_id = '{WAITING}'"
        )),
    )
    .await;
}

#[tokio::test]
async fn postgres_an_automatic_merge_takes_the_season_before_its_episodes() {
    let Some(schema) = postgres_schema().await else {
        return;
    };
    tokio::time::timeout(RACE_BOUND, async {
        let catalog = catalog_stored_backwards(&schema, 2).await;
        let (mut gate, gate_pid) = postgres_gate(&schema.pool).await;
        sqlx::query("SELECT id FROM collections WHERE id = 'synthetic-season' FOR UPDATE")
            .execute(&mut *gate)
            .await
            .unwrap();
        let shows = catalog.shows.clone();
        let merge = tokio::spawn(async move {
            shows
                .merge_episodes(WAITING, &[merge_of_second(WAITING)])
                .await
        });
        postgres_waiter(&schema.pool, &[gate_pid]).await;

        // A deletion holds the season before detaching its episodes.
        let episodes = sqlx::query("SELECT id FROM episodes WHERE title_id = $1 FOR UPDATE NOWAIT")
            .bind(WAITING)
            .fetch_all(&mut *gate)
            .await
            .expect("the waiting merge holds no episodes");
        assert_eq!(episodes.len(), 2);
        gate.rollback().await.unwrap();
        assert_eq!(settled(merge).await.unwrap(), [episode_id(WAITING, 2)]);
        schema.drop_schema().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn postgres_an_automatic_merge_never_reaches_for_a_new_season_after_its_episodes() {
    let Some(schema) = postgres_schema().await else {
        return;
    };
    tokio::time::timeout(RACE_BOUND, async {
        let catalog = catalog_stored_backwards(&schema, 2).await;
        let pair = merge_of_second(WAITING);
        sqlx::query(
            "INSERT INTO wanted_items (id, title_id, episode_id, collection_id, media_type)
             VALUES ('synthetic-wanted', $1, $2, 'synthetic-season', 'episode')",
        )
        .bind(WAITING)
        .bind(&pair.from)
        .execute(&schema.pool)
        .await
        .unwrap();

        let (mut gate, gate_pid) = postgres_gate(&schema.pool).await;
        sqlx::query("SELECT id FROM episodes WHERE id = $1 FOR UPDATE")
            .bind(&pair.into)
            .execute(&mut *gate)
            .await
            .unwrap();
        let shows = catalog.shows.clone();
        let merge = tokio::spawn(async move {
            shows
                .merge_episodes(WAITING, &[merge_of_second(WAITING)])
                .await
        });
        postgres_waiter(&schema.pool, &[gate_pid]).await;
        // A season added after the merge's season locks is absent from that
        // set. Moving a wanted item would later take its FK lock.
        sqlx::query(
            "INSERT INTO collections (id, title_id, collection_type, collection_index, created_at)
             VALUES ('new-season', $1, 'season', '2', now())",
        )
        .bind(WAITING)
        .execute(&mut *gate)
        .await
        .unwrap();
        sqlx::query("UPDATE episodes SET collection_id = 'new-season' WHERE id = $1")
            .bind(&pair.into)
            .execute(&mut *gate)
            .await
            .unwrap();
        gate.commit().await.unwrap();

        assert!(settled(merge).await.unwrap().is_empty());
        assert!(
            catalog
                .shows
                .get_episode_by_id(&pair.from)
                .await
                .unwrap()
                .is_some()
        );
        assert_eq!(
            catalog
                .shows
                .merge_episodes(WAITING, &[pair])
                .await
                .unwrap(),
            [episode_id(WAITING, 2)],
        );
        schema.drop_schema().await;
    })
    .await
    .unwrap();
}

/// A title edit that leaves Community takes the title, its episodes and then
/// the signature. A merge takes the episodes and then the signature: while the
/// two wait for the same episode, the signature is free, and both go through.
#[tokio::test]
async fn postgres_a_merge_and_a_title_edit_do_not_deadlock() {
    let Some(schema) = postgres_schema().await else {
        return;
    };
    let catalog = catalog_stored_backwards(&schema, 2).await;
    catalog
        .tag_every(&["scryer:library-numbering:community"])
        .await;
    catalog
        .shows
        .apply_episode_layouts(WAITING, "community", &[], &[], &[2, 1].map(layout_of))
        .await
        .expect("lay out episodes");
    catalog.sign(WAITING).await;

    let (mut gate, gate_pid) = postgres_gate(&schema.pool).await;
    sqlx::query("SELECT id FROM episodes WHERE id = $1 FOR UPDATE")
        .bind(episode_id(WAITING, 1))
        .execute(&mut *gate)
        .await
        .unwrap();
    let titles = catalog.titles.clone();
    let edit = tokio::spawn(async move {
        titles
            .update_metadata(
                WAITING,
                Some("Synthetic Renamed Show".to_string()),
                None,
                Some(Vec::new()),
                None,
            )
            .await
    });
    let edit_pid = postgres_waiter(&schema.pool, &[gate_pid]).await;
    let shows = catalog.shows.clone();
    let merge = tokio::spawn(async move {
        shows
            .merge_episodes(WAITING, &[merge_of_second(WAITING)])
            .await
    });
    postgres_waiter(&schema.pool, &[gate_pid, edit_pid]).await;
    let signatures =
        sqlx::query("SELECT 1 FROM library_probe_signatures WHERE title_id = $1 FOR UPDATE NOWAIT")
            .bind(WAITING)
            .fetch_all(&mut *gate)
            .await
            .expect("neither waiting write holds the signature");
    assert_eq!(signatures.len(), 1);
    gate.commit().await.unwrap();

    let (edited, merged) = (settled(edit).await, settled(merge).await);
    assert_eq!(edited.expect("edit title").name, "Synthetic Renamed Show");
    assert_eq!(merged.expect("merge episodes"), [episode_id(WAITING, 2)]);
    assert!(!catalog.signed(WAITING).await);
    schema.drop_schema().await;
}

#[tokio::test]
async fn postgres_undo_allows_a_wanted_insert_and_holds_the_run_anchor() {
    let Some(schema) = postgres_schema().await else {
        return;
    };
    let catalog = catalog_stored_backwards(&schema, 4).await;
    let restored = episode_id(WAITING, 4);
    let kept = episode_id(WAITING, 3);
    catalog
        .shows
        .merge_episodes(
            WAITING,
            &[
                merge_of_second(WAITING),
                EpisodeMerge {
                    from: restored.clone(),
                    into: kept.clone(),
                },
            ],
        )
        .await
        .unwrap();
    let pair = catalog
        .shows
        .list_episode_merges(WAITING, 2, 0, Default::default())
        .await
        .unwrap()
        .into_iter()
        .find(|pair| pair.from_episode_id == restored)
        .unwrap();
    let (mut gate, gate_pid) = postgres_gate(&schema.pool).await;
    sqlx::query("SELECT id FROM episodes WHERE id = $1 FOR NO KEY UPDATE")
        .bind(&kept)
        .execute(&mut *gate)
        .await
        .unwrap();
    let shows = catalog.shows.clone();
    let undo = tokio::spawn(async move {
        shows
            .undo_episode_merge(WAITING, EpisodeMergeUndoTarget::Pair(pair.id))
            .await
    });
    postgres_waiter(&schema.pool, &[gate_pid]).await;

    let mut wanted = tokio::time::timeout(RACE_BOUND, async {
        let mut wanted = schema.pool.begin().await.unwrap();
        sqlx::query(
            "INSERT INTO wanted_items (id, title_id, episode_id, media_type)
             VALUES ('wanted-during-undo', $1, $2, 'episode')",
        )
        .bind(WAITING)
        .bind(&kept)
        .execute(&mut *wanted)
        .await
        .expect("the undo's title lock allows the foreign key check");
        wanted
    })
    .await
    .expect("inserting a wanted item does not wait for the undo");

    tokio::time::timeout(
        RACE_BOUND,
        catalog
            .shows
            .prune_episode_merges(chrono::Utc::now() + chrono::Duration::days(1)),
    )
    .await
    .unwrap()
    .unwrap();
    let anchor: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM ps_episode_merges WHERE title_id = $1 AND pair_order = 0)",
    )
    .bind(WAITING)
    .fetch_one(&schema.pool)
    .await
    .unwrap();
    assert!(anchor, "pruning skips the anchor of the run being undone");

    gate.commit().await.unwrap();
    // Keep the INSERT's episode KEY SHARE lock until the undo finishes.
    assert_eq!(settled(undo).await.unwrap(), 1);
    assert_eq!(
        sqlx::query_scalar::<_, String>(
            "SELECT episode_id FROM wanted_items WHERE id = 'wanted-during-undo'"
        )
        .fetch_one(&mut *wanted)
        .await
        .unwrap(),
        kept
    );
    wanted.commit().await.unwrap();
    assert!(
        catalog
            .shows
            .get_episode_by_id(&restored)
            .await
            .unwrap()
            .is_some()
    );
    schema.drop_schema().await;
}
