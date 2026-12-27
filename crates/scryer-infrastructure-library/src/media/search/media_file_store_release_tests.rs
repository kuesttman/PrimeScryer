//! PrimeScryer: the release data kept for each file, on both databases.

use super::release::prune_orphan_releases;
use super::tests::make_test_series_title;
use super::*;

use crate::media::libraries::state_store::HousekeepingStore;
use crate::media::shows::store::ShowStore;
use crate::media::titles::store::TitleStore;
use chrono::Utc;
use scryer_application::{HousekeepingRepository, ShowRepository};
use scryer_application::{ReleaseNameSource, TitleRepository};
use scryer_domain::{Episode, EpisodeType};
use scryer_infrastructure_datastore::{MigrationMode, SqliteServices, postgres::PostgresServices};

const DOWNLOAD: &str = "Some.Show.S01E04.1080p.AMZN.WEB-DL.x265-GROUP.mkv";
const RENAMED: &str = "/library/Some Show (2024) S01E04.mkv";
const REPLACEMENT: &str = "Some.Show.S01E04.2160p.BluRay-NEW.mkv";

fn input(title_id: &str, path: &str) -> InsertMediaFileInput {
    InsertMediaFileInput {
        title_id: title_id.to_string(),
        file_path: path.to_string(),
        size_bytes: 4096,
        source_signature_scheme: Some("stat-v1".into()),
        source_signature_value: Some("one".into()),
        ..Default::default()
    }
}

async fn release(store: &MediaFileStore, id: &str) -> Option<MediaFileRelease> {
    store
        .list_media_file_releases(&[id.to_string()])
        .await
        .unwrap()
        .remove(id)
}

async fn run(datastore: &StoreDatastore, sql: &str, id: &str) {
    SqlRuntime::execute_write(
        datastore,
        "release_fixture",
        sql,
        vec![SqlArg::Text(id.to_string())],
    )
    .await
    .unwrap();
}

const DROP_ROW: &str = "DELETE FROM ps_media_file_release WHERE media_file_id = {}";
const DROP_MARKER: &str = "DELETE FROM ps_media_file_release_backfill WHERE name <> {}";

async fn resign(store: &MediaFileStore, id: &str, size: i64, signature: &str) {
    store
        .update_media_file_source_signature(
            id,
            size,
            Some("stat-v1".into()),
            Some(signature.into()),
        )
        .await
        .unwrap();
}

async fn keeps_release_data_through_the_life_of_a_file(datastore: StoreDatastore) {
    let title = make_test_series_title("title-release");
    let titles = TitleStore::new(datastore.clone());
    titles.create(title.clone()).await.unwrap();
    let store = MediaFileStore::new(datastore.clone());
    let scanned_path = format!("/library/{DOWNLOAD}");

    // A name that was only the one at the path follows a change of the file.
    let current = store
        .insert_scanned_media_file_if_missing(&input(&title.id, &scanned_path), &[])
        .await
        .unwrap()
        .unwrap();
    let kept = release(&store, &current).await.unwrap();
    assert_eq!(kept.name_source, ReleaseNameSource::Current);
    assert_eq!(kept.streaming_service.as_deref(), Some("AMZN"));
    store
        .update_media_file_path(&current, RENAMED)
        .await
        .unwrap();
    resign(&store, &current, 4096, "one").await;
    assert_eq!(release(&store, &current).await.unwrap(), kept);
    resign(&store, &current, 4096, "two").await;
    let redone = release(&store, &current).await.unwrap();
    assert_eq!(redone.original_name, "Some Show (2024) S01E04.mkv");
    assert_eq!(redone.streaming_service, None);
    store.delete_media_file(&current).await.unwrap();
    assert!(release(&store, &current).await.is_none());

    // A downloaded name survives a rename and every change a rescan sees.
    let mut downloaded = input(&title.id, &scanned_path);
    downloaded.original_file_path = Some(format!("/incoming/{DOWNLOAD}"));
    let id = store.insert_media_file(&downloaded).await.unwrap();
    let kept = release(&store, &id).await.unwrap();
    assert_eq!(kept.name_source, ReleaseNameSource::Download);
    store.update_media_file_path(&id, RENAMED).await.unwrap();
    resign(&store, &id, 8192, "three").await;
    let mut rescanned = input(&title.id, RENAMED);
    rescanned.size_bytes = 9000;
    rescanned.source_signature_value = Some("four".into());
    store.insert_media_file(&rescanned).await.unwrap();
    assert_eq!(release(&store, &id).await.unwrap(), kept);

    // Every scan insert records the row, from the path the catalog keeps.
    run(&datastore, DROP_ROW, &id).await;
    store.insert_media_file(&rescanned).await.unwrap();
    assert_eq!(release(&store, &id).await.unwrap().original_name, DOWNLOAD);
    let unlinked = input(&title.id, "/library/Unlinked.2024.NF.mkv");
    let scanned = store
        .insert_scanned_media_file(&unlinked)
        .await
        .unwrap()
        .unwrap();
    assert!(release(&store, &scanned).await.is_some());
    store.delete_media_file(&scanned).await.unwrap();
    let kept = release(&store, &id).await.unwrap();

    // Only the library that holds the file may read it.
    let ids = std::slice::from_ref(&id);
    let own = vec![title.library_id.clone()];
    let other = vec!["library-without-it".to_string()];
    assert_eq!(
        store
            .list_media_file_releases_in_libraries(ids, &own)
            .await
            .unwrap()
            .len(),
        1
    );
    assert!(
        store
            .list_media_file_releases_in_libraries(ids, &other)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        store
            .list_media_file_releases_for_titles(std::slice::from_ref(&title.id), false)
            .await
            .unwrap()
            .get(&id),
        Some(&kept)
    );

    // The importer's replacement is what redoes a downloaded name.
    run(
        &datastore,
        &format!(
            "UPDATE media_files SET original_file_path = '/incoming/{REPLACEMENT}' WHERE id = {{}}"
        ),
        &id,
    )
    .await;
    let mut imported = input(&title.id, RENAMED);
    imported.size_bytes = 12_000;
    imported.source_signature_value = Some("five".into());
    imported.original_file_path = Some(format!("/incoming/{REPLACEMENT}"));
    store
        .claim_import_destination(
            &imported,
            &MediaFileAssociations::default(),
            None,
            ReleaseContent::Replace,
        )
        .await
        .unwrap();
    let replaced = release(&store, &id).await.unwrap();
    assert_eq!(replaced.origin, ReleaseDataOrigin::Import);
    assert_eq!(replaced.original_name, REPLACEMENT);
    assert_eq!(replaced.release_group.as_deref(), Some("NEW"));
    assert_eq!(replaced.streaming_service, None);

    // A history of names never takes a downloaded name's place.
    let history = [(
        id.clone(),
        "Some.Show.S01E04.720p.NF.HDTV.x264-OLD.mkv".to_string(),
    )];
    assert_eq!(
        store
            .save_media_file_release_history(&history)
            .await
            .unwrap(),
        1
    );
    let filled_in = release(&store, &id).await.unwrap();
    assert_eq!(filled_in.original_name, REPLACEMENT);
    assert_eq!(filled_in.name_source, ReleaseNameSource::Download);
    assert_eq!(filled_in.release_group.as_deref(), Some("NEW"));
    assert_eq!(filled_in.streaming_service.as_deref(), Some("NF"));
    run(&datastore, DROP_ROW, &id).await;
    run(
        &datastore,
        "UPDATE media_files SET original_file_path = NULL WHERE id = {}",
        &id,
    )
    .await;
    store
        .save_media_file_release_history(&history)
        .await
        .unwrap();
    let promoted = release(&store, &id).await.unwrap();
    assert_eq!(promoted.name_source, ReleaseNameSource::History);
    assert_eq!(promoted.release_group.as_deref(), Some("OLD"));
    run(
        &datastore,
        &format!(
            "UPDATE media_files SET original_file_path = '/incoming/{DOWNLOAD}' WHERE id = {{}}"
        ),
        &id,
    )
    .await;

    // The backfill takes the downloaded name the catalog still has, records
    // that it ended, and reads nothing again until that record is cleared.
    run(&datastore, DROP_ROW, &id).await;
    assert_eq!(
        store.backfill_media_file_releases(None, 10).await.unwrap(),
        Some(id.clone())
    );
    let filled = release(&store, &id).await.unwrap();
    assert_eq!(filled.origin, ReleaseDataOrigin::Backfill);
    assert_eq!(filled.name_source, ReleaseNameSource::Download);
    assert_eq!(filled.original_name, DOWNLOAD);
    assert_eq!(
        store
            .backfill_media_file_releases(Some(&id), 10)
            .await
            .unwrap(),
        None
    );
    run(&datastore, DROP_ROW, &id).await;
    assert_eq!(
        store.backfill_media_file_releases(None, 10).await.unwrap(),
        None
    );
    assert!(release(&store, &id).await.is_none());
    run(&datastore, DROP_MARKER, "").await;
    assert_eq!(
        store.backfill_media_file_releases(None, 10).await.unwrap(),
        Some(id.clone())
    );

    // A rename before the data was kept keeps the downloaded name.
    run(&datastore, DROP_ROW, &id).await;
    store
        .update_media_file_path(&id, "/library/Other.mkv")
        .await
        .unwrap();
    assert_eq!(release(&store, &id).await.unwrap().original_name, DOWNLOAD);

    // The safety net reads a bounded slice and moves on.
    assert_eq!(store.prune_orphan_media_file_releases().await.unwrap(), 0);
    let second = store
        .insert_media_file(&input(&title.id, "/library/Second.mkv"))
        .await
        .unwrap();
    run(&datastore, "DELETE FROM media_files WHERE id = {}", &second).await;
    let mut after = String::new();
    let mut removed = 0;
    for _ in 0..3 {
        let (found, next) = prune_orphan_releases(&datastore, &after, 1).await.unwrap();
        removed += found;
        after = next;
    }
    assert_eq!(removed, 1);
    assert!(release(&store, &second).await.is_none());

    // A deleted title takes the rows of its files with it.
    titles.delete(&title.id).await.unwrap();
    assert!(release(&store, &id).await.is_none());
}

/// An import that puts other content at a row's path leaves nothing of what
/// the catalog recorded of the old one.
async fn replaced_content_leaves_no_old_provenance(datastore: StoreDatastore) {
    let title = make_test_series_title("title-replaced");
    TitleStore::new(datastore.clone())
        .create(title.clone())
        .await
        .unwrap();
    let episode = ShowStore::new(datastore.clone())
        .create_episode(Episode {
            id: "episode-replaced".into(),
            title_id: title.id.clone(),
            collection_id: None,
            episode_type: EpisodeType::Standard,
            episode_number: Some("4".into()),
            season_number: Some("1".into()),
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
            created_at: Utc::now(),
            layout: None,
        })
        .await
        .unwrap();
    let associations = MediaFileAssociations {
        episode_ids: vec![episode.id],
        series_movie_link_ids: Vec::new(),
    };
    let store = MediaFileStore::new(datastore.clone());
    let mut first = input(&title.id, RENAMED);
    first.original_file_path = Some(format!("/incoming/{DOWNLOAD}"));
    first.scene_name = Some(DOWNLOAD.into());
    first.grabbed_release_title = Some(DOWNLOAD.into());
    first.release_group = Some("GROUP".into());
    first.source_type = Some("WEB-DL".into());
    first.edition = Some("Extended".into());
    let claim = |input: InsertMediaFileInput, content| {
        let (store, associations) = (store.clone(), associations.clone());
        async move {
            store
                .claim_import_destination(&input, &associations, None, content)
                .await
                .unwrap()
                .media_file_id
        }
    };
    let id = claim(first, ReleaseContent::Keep).await;

    let mut second = input(&title.id, RENAMED);
    second.size_bytes = 12_000;
    second.source_signature_value = Some("two".into());
    assert_eq!(claim(second, ReleaseContent::Replace).await, id);
    let file = store.get_media_file_by_id(&id).await.unwrap().unwrap();
    assert_eq!(file.original_file_path, None);
    assert_eq!(file.scene_name, None);
    assert_eq!(file.grabbed_release_title, None);
    assert_eq!(file.release_group, None);
    assert_eq!(file.source_type, None);
    assert_eq!(file.edition, None);
    let replaced = release(&store, &id).await.unwrap();
    assert_eq!(replaced.name_source, ReleaseNameSource::Current);
    assert_eq!(replaced.release_group, None);
    assert_eq!(replaced.streaming_service, None);
    assert_eq!(replaced.source, None);

    // Nothing read again from the catalog brings the old content back.
    run(&datastore, DROP_ROW, &id).await;
    store
        .update_media_file_path(&id, "/library/Moved.mkv")
        .await
        .unwrap();
    let again = release(&store, &id).await.unwrap();
    assert_eq!(again.original_name, "Some Show (2024) S01E04.mkv");
    assert_eq!(again.streaming_service, None);
}

/// A name a rename wrote never declares audio or resolution for a row the
/// file already has.
async fn a_later_name_declares_no_audio(datastore: StoreDatastore) {
    let title = make_test_series_title("title-later-name");
    TitleStore::new(datastore.clone())
        .create(title.clone())
        .await
        .unwrap();
    let store = MediaFileStore::new(datastore.clone());
    let id = store
        .insert_media_file(&input(&title.id, "/library/Later S01E04.mkv"))
        .await
        .unwrap();
    run(&datastore, DROP_ROW, &id).await;
    store
        .update_media_file_path(&id, "/library/Later S01E04 1080p DTS 5.1.mkv")
        .await
        .unwrap();
    let kept = release(&store, &id).await.unwrap();
    assert_eq!(kept.declared_audio, None);
    store
        .update_media_file_path(&id, "/library/Later 1x04.mkv")
        .await
        .unwrap();
    assert_eq!(release(&store, &id).await.unwrap(), kept);
}

/// A batch deletion takes its files in id order, so it never holds one a
/// release write that came first still needs.
async fn a_batch_deletion_locks_files_in_id_order(datastore: StoreDatastore, pool: sqlx::PgPool) {
    let title = make_test_series_title("title-batch-delete");
    TitleStore::new(datastore.clone())
        .create(title.clone())
        .await
        .unwrap();
    let store = MediaFileStore::new(datastore.clone());
    let mut ids = Vec::new();
    for name in ["/library/Batch.A.mkv", "/library/Batch.B.mkv"] {
        ids.push(
            store
                .insert_media_file(&input(&title.id, name))
                .await
                .unwrap(),
        );
    }
    ids.sort();
    // The lower id is now the later tuple, so a scan meets the other first.
    run(
        &datastore,
        "UPDATE media_files SET scene_name = 'moved' WHERE id = {}",
        &ids[0],
    )
    .await;
    let stored: Vec<String> =
        sqlx::query_scalar("SELECT id FROM media_files WHERE id = ANY($1) ORDER BY ctid")
            .bind(&ids)
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(stored, [ids[1].clone(), ids[0].clone()]);
    let (mut writer, writer_pid) = gate(&pool).await;
    sqlx::query("SELECT id FROM media_files WHERE id = $1 FOR NO KEY UPDATE")
        .bind(&ids[0])
        .execute(&mut *writer)
        .await
        .unwrap();
    let deletion = {
        let (housekeeping, ids) = (HousekeepingStore::new(datastore.clone()), ids.clone());
        tokio::spawn(async move { housekeeping.delete_media_files_by_ids(&ids).await })
    };
    waits_for(&pool, writer_pid).await;
    sqlx::query("SELECT id FROM media_files WHERE id = $1 FOR NO KEY UPDATE NOWAIT")
        .bind(&ids[1])
        .execute(&mut *writer)
        .await
        .expect("the waiting deletion holds no later file");
    writer.commit().await.unwrap();
    assert_eq!(settled(deletion).await.unwrap(), 2);
    for id in &ids {
        assert!(release(&store, id).await.is_none());
    }
}

/// An import that writes a file's row while the backfill waits for that file
/// is not overwritten by what the backfill read.
async fn backfill_leaves_a_concurrent_write(
    datastore: StoreDatastore,
    pool: sqlx::PgPool,
    id: String,
) {
    let store = MediaFileStore::new(datastore.clone());
    run(&datastore, DROP_ROW, &id).await;
    run(&datastore, DROP_MARKER, "").await;
    let (mut writer, writer_pid) = gate(&pool).await;
    sqlx::query("UPDATE media_files SET size_bytes = 8192 WHERE id = $1")
        .bind(&id)
        .execute(&mut *writer)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO ps_media_file_release
             (media_file_id, original_name, name_source, is_remux, origin, size_bytes)
         VALUES ($1, 'Written.Meanwhile.mkv', 'download', 0, 'import', 8192)",
    )
    .bind(&id)
    .execute(&mut *writer)
    .await
    .unwrap();
    let backfill = {
        let store = store.clone();
        tokio::spawn(async move { store.backfill_media_file_releases(None, 10).await })
    };
    waits_for(&pool, writer_pid).await;
    writer.commit().await.unwrap();
    settled(backfill).await.unwrap();
    let kept = release(&store, &id).await.unwrap();
    assert_eq!(kept.original_name, "Written.Meanwhile.mkv");
}

/// A rescan's signature write waits for the file before it touches the kept
/// row, so it cannot deadlock with a write that holds the file.
async fn signature_write_locks_the_file_first(
    datastore: StoreDatastore,
    pool: sqlx::PgPool,
    id: String,
) {
    let store = MediaFileStore::new(datastore);
    let (mut writer, writer_pid) = gate(&pool).await;
    sqlx::query("SELECT id FROM media_files WHERE id = $1 FOR NO KEY UPDATE")
        .bind(&id)
        .execute(&mut *writer)
        .await
        .unwrap();
    let rescan = {
        let (store, id) = (store.clone(), id.clone());
        tokio::spawn(async move {
            store
                .update_media_file_source_signature(
                    &id,
                    16_384,
                    Some("stat-v1".into()),
                    Some("later".into()),
                )
                .await
        })
    };
    waits_for(&pool, writer_pid).await;
    sqlx::query("SELECT 1 FROM ps_media_file_release WHERE media_file_id = $1 FOR UPDATE NOWAIT")
        .bind(&id)
        .execute(&mut *writer)
        .await
        .expect("the waiting rescan holds no release row");
    writer.commit().await.unwrap();
    settled(rescan).await.unwrap();
}

/// A file that leaves a title while the title's deletion waits for it keeps
/// its row.
async fn a_deletion_keeps_the_row_of_a_file_that_moved(
    datastore: StoreDatastore,
    pool: sqlx::PgPool,
    id: String,
    from: String,
) {
    let titles = TitleStore::new(datastore.clone());
    let store = MediaFileStore::new(datastore);
    let to = make_test_series_title("title-release-target");
    titles.create(to.clone()).await.unwrap();
    let (mut writer, writer_pid) = gate(&pool).await;
    sqlx::query("UPDATE media_files SET title_id = $1 WHERE id = $2")
        .bind(&to.id)
        .bind(&id)
        .execute(&mut *writer)
        .await
        .unwrap();
    let deletion = {
        let titles = titles.clone();
        tokio::spawn(async move { titles.delete(&from).await })
    };
    waits_for(&pool, writer_pid).await;
    writer.commit().await.unwrap();
    settled(deletion).await.unwrap();
    assert!(release(&store, &id).await.is_some());
}

const RACE_BOUND: std::time::Duration = std::time::Duration::from_secs(60);

async fn gate(pool: &sqlx::PgPool) -> (sqlx::Transaction<'static, sqlx::Postgres>, i32) {
    let mut writer = pool.begin().await.unwrap();
    let pid = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *writer)
        .await
        .unwrap();
    (writer, pid)
}

async fn waits_for(pool: &sqlx::PgPool, holder: i32) {
    tokio::time::timeout(RACE_BOUND, async {
        loop {
            let waiting: Option<i32> = sqlx::query_scalar(
                "SELECT pid FROM pg_stat_activity
                  WHERE pg_blocking_pids(pid) && $1 LIMIT 1",
            )
            .bind(vec![holder])
            .fetch_optional(pool)
            .await
            .unwrap();
            if waiting.is_some() {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the write waits for the open transaction");
}

async fn settled<T>(write: tokio::task::JoinHandle<T>) -> T {
    tokio::time::timeout(RACE_BOUND, write)
        .await
        .expect("the write ends")
        .expect("the write does not panic")
}

/// A link to a renamed file, under a staging name, keeps what the source
/// file's row says and as strongly as it says it.
#[tokio::test]
async fn a_linked_name_keeps_the_data_of_its_source() {
    let services = SqliteServices::new(":memory:").await.unwrap();
    let datastore = services.datastore();
    let titles = TitleStore::new(datastore.clone());
    let store = MediaFileStore::new(datastore.clone());
    let source = make_test_series_title("title-link-source");
    let target = make_test_series_title("title-link-target");
    titles.create(source.clone()).await.unwrap();
    titles.create(target.clone()).await.unwrap();
    let source_id = store
        .insert_media_file(&input(&source.id, &format!("/library/{DOWNLOAD}")))
        .await
        .unwrap();
    store
        .update_media_file_path(&source_id, RENAMED)
        .await
        .unwrap();
    let kept = release(&store, &source_id).await.unwrap();
    for (path, drop_row) in [("/other/.upgrade-1.mkv", false), ("/other/Two.mkv", true)] {
        if drop_row {
            run(&datastore, DROP_ROW, &source_id).await;
        }
        let claimed = store
            .claim_import_destination(
                &input(&target.id, path),
                &MediaFileAssociations::default(),
                None,
                ReleaseContent::Linked {
                    source_file_id: source_id.clone(),
                },
            )
            .await
            .unwrap();
        let linked = release(&store, &claimed.media_file_id).await.unwrap();
        if drop_row {
            // With no row, the source's catalog row is what is read.
            assert_eq!(linked.original_name, "Some Show (2024) S01E04.mkv");
        } else {
            assert_eq!(linked, kept);
        }
    }
}

/// More ids than one statement may bind are still one deletion.
#[tokio::test]
async fn a_batch_delete_takes_more_ids_than_a_statement_binds() {
    let services = SqliteServices::new(":memory:").await.unwrap();
    let ids = (0..40_000).map(|n| format!("gone-{n}")).collect::<Vec<_>>();
    let housekeeping = HousekeepingStore::new(services.datastore());
    assert_eq!(
        housekeeping.delete_media_files_by_ids(&ids).await.unwrap(),
        0
    );
}

#[tokio::test]
async fn replaced_content_keeps_no_old_provenance() {
    let services = SqliteServices::new(":memory:").await.unwrap();
    replaced_content_leaves_no_old_provenance(services.datastore()).await;
}

#[tokio::test]
async fn a_renamed_name_declares_no_audio_for_a_kept_row() {
    let services = SqliteServices::new(":memory:").await.unwrap();
    a_later_name_declares_no_audio(services.datastore()).await;
}

#[tokio::test]
async fn release_data_survives_the_life_of_a_file() {
    let services = SqliteServices::new(":memory:").await.unwrap();
    keeps_release_data_through_the_life_of_a_file(services.datastore()).await;
}

#[tokio::test]
async fn release_data_survives_the_life_of_a_file_on_postgres() {
    let Some(admin_url) = std::env::var("SCRYER_TEST_POSTGRES_URL")
        .ok()
        .filter(|url| !url.trim().is_empty())
    else {
        eprintln!("skipping PostgreSQL release test without SCRYER_TEST_POSTGRES_URL");
        return;
    };
    let name = format!("scryer_release_{}", uuid::Uuid::new_v4().simple());
    let admin = sqlx::PgPool::connect(&admin_url).await.unwrap();
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}")))
        .execute(&admin)
        .await
        .unwrap();
    let mut url = url::Url::parse(&admin_url).unwrap();
    url.set_path(&format!("/{name}"));
    let services = PostgresServices::new_with_mode(url.as_str(), MigrationMode::Apply)
        .await
        .unwrap();
    keeps_release_data_through_the_life_of_a_file(services.datastore()).await;
    let pool = sqlx::PgPool::connect(url.as_str()).await.unwrap();
    let title = make_test_series_title("title-race");
    TitleStore::new(services.datastore())
        .create(title.clone())
        .await
        .unwrap();
    let id = MediaFileStore::new(services.datastore())
        .insert_media_file(&input(&title.id, "/library/Race.mkv"))
        .await
        .unwrap();
    backfill_leaves_a_concurrent_write(services.datastore(), pool.clone(), id.clone()).await;
    signature_write_locks_the_file_first(services.datastore(), pool.clone(), id.clone()).await;
    a_deletion_keeps_the_row_of_a_file_that_moved(services.datastore(), pool.clone(), id, title.id)
        .await;
    replaced_content_leaves_no_old_provenance(services.datastore()).await;
    a_later_name_declares_no_audio(services.datastore()).await;
    pool.close().await;
    drop(services);
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "DROP DATABASE {name} WITH (FORCE)"
    )))
    .execute(&admin)
    .await
    .unwrap();
}

/// The scan order is what the lock order must not depend on, so this database
/// reads its files in the order they are stored, not through the index.
#[tokio::test]
async fn a_batch_delete_takes_files_in_id_order_on_postgres() {
    let Some(admin_url) = std::env::var("SCRYER_TEST_POSTGRES_URL")
        .ok()
        .filter(|url| !url.trim().is_empty())
    else {
        eprintln!("skipping PostgreSQL lock order test without SCRYER_TEST_POSTGRES_URL");
        return;
    };
    let name = format!("scryer_release_{}", uuid::Uuid::new_v4().simple());
    let admin = sqlx::PgPool::connect(&admin_url).await.unwrap();
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}")))
        .execute(&admin)
        .await
        .unwrap();
    for setting in [
        "enable_indexscan",
        "enable_indexonlyscan",
        "enable_bitmapscan",
    ] {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "ALTER DATABASE {name} SET {setting} = off"
        )))
        .execute(&admin)
        .await
        .unwrap();
    }
    let mut url = url::Url::parse(&admin_url).unwrap();
    url.set_path(&format!("/{name}"));
    let services = PostgresServices::new_with_mode(url.as_str(), MigrationMode::Apply)
        .await
        .unwrap();
    let pool = sqlx::PgPool::connect(url.as_str()).await.unwrap();
    a_batch_deletion_locks_files_in_id_order(services.datastore(), pool.clone()).await;
    pool.close().await;
    drop(services);
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "DROP DATABASE {name} WITH (FORCE)"
    )))
    .execute(&admin)
    .await
    .unwrap();
}
