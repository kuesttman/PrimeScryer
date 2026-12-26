//! PrimeScryer: the release data kept for each file, on both databases.

use super::tests::make_test_series_title;
use super::*;

use crate::media::titles::store::TitleStore;
use scryer_application::{ReleaseNameSource, TitleRepository};
use scryer_infrastructure_datastore::{MigrationMode, SqliteServices, postgres::PostgresServices};

const DOWNLOAD: &str = "Some.Show.S01E04.1080p.AMZN.WEB-DL.x265-GROUP.mkv";
const RENAMED: &str = "/library/Some Show (2024) S01E04.mkv";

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

async fn keeps_release_data_through_the_life_of_a_file(datastore: StoreDatastore) {
    let title = make_test_series_title("title-release");
    TitleStore::new(datastore.clone())
        .create(title.clone())
        .await
        .unwrap();
    let store = MediaFileStore::new(datastore.clone());

    // A scan keeps the name the file has.
    let scanned_path = format!("/library/{DOWNLOAD}");
    let id = store
        .insert_scanned_media_file_if_missing(&input(&title.id, &scanned_path), &[])
        .await
        .unwrap()
        .unwrap();
    let kept = release(&store, &id).await.unwrap();
    assert_eq!(kept.original_name, DOWNLOAD);
    assert_eq!(kept.name_source, ReleaseNameSource::Current);
    assert_eq!(kept.origin, ReleaseDataOrigin::Scan);
    assert_eq!(kept.release_group.as_deref(), Some("GROUP"));
    assert_eq!(kept.streaming_service.as_deref(), Some("AMZN"));

    // Renaming, a rescan and a new modification time lose nothing.
    store.update_media_file_path(&id, RENAMED).await.unwrap();
    store
        .insert_media_file(&input(&title.id, RENAMED))
        .await
        .unwrap();
    store
        .update_media_file_source_signature(&id, 4096, Some("stat-v1".into()), Some("two".into()))
        .await
        .unwrap();
    assert_eq!(release(&store, &id).await.unwrap(), kept);

    // A history of names fills the download name, keeping what it lacks.
    let changed = store
        .save_media_file_release_history(&[(
            id.clone(),
            "Some.Show.S01E04.Extended.720p.HDTV.x264-OLD.mkv".into(),
        )])
        .await
        .unwrap();
    assert_eq!(changed, 1);
    let history = release(&store, &id).await.unwrap();
    assert_eq!(history.origin, ReleaseDataOrigin::History);
    assert_eq!(history.name_source, ReleaseNameSource::Download);
    assert_eq!(history.release_group.as_deref(), Some("OLD"));
    assert_eq!(history.streaming_service.as_deref(), Some("AMZN"));

    // Another size is another file.
    store
        .update_media_file_source_signature(&id, 8192, Some("stat-v1".into()), Some("three".into()))
        .await
        .unwrap();
    let replaced = release(&store, &id).await.unwrap();
    assert_eq!(replaced.original_name, "Some Show (2024) S01E04.mkv");
    assert_eq!(replaced.streaming_service, None);
    assert_eq!(replaced.release_group, None);

    // An import over the same path brings the downloaded name. A file with no
    // episode is reclaimed only by the source it came from.
    run(
        &datastore,
        &format!(
            "UPDATE media_files SET original_file_path = '/incoming/{DOWNLOAD}' WHERE id = {{}}"
        ),
        &id,
    )
    .await;
    let mut imported = input(&title.id, RENAMED);
    imported.size_bytes = 8192;
    imported.source_signature_value = Some("four".into());
    imported.original_file_path = Some(format!("/incoming/{DOWNLOAD}"));
    store
        .claim_import_destination(&imported, &MediaFileAssociations::default(), None)
        .await
        .unwrap();
    let kept = release(&store, &id).await.unwrap();
    assert_eq!(kept.original_name, DOWNLOAD);
    assert_eq!(kept.origin, ReleaseDataOrigin::Import);
    assert_eq!(kept.streaming_service.as_deref(), Some("AMZN"));

    // A file cataloged before the table: the backfill reads it once.
    let drop_row = "DELETE FROM ps_media_file_release WHERE media_file_id = {}";
    run(&datastore, drop_row, &id).await;
    assert_eq!(
        store.backfill_media_file_releases(None, 10).await.unwrap(),
        Some(id.clone())
    );
    let filled = release(&store, &id).await.unwrap();
    assert_eq!(filled.origin, ReleaseDataOrigin::Backfill);
    assert_eq!(filled.name_source, ReleaseNameSource::Current);
    assert_eq!(filled.original_name, "Some Show (2024) S01E04.mkv");
    assert_eq!(
        store.backfill_media_file_releases(None, 10).await.unwrap(),
        None
    );

    // A rename before the backfill reaches a file keeps the name it had.
    run(&datastore, drop_row, &id).await;
    store
        .update_media_file_path(&id, "/library/Other.mkv")
        .await
        .unwrap();
    assert_eq!(
        release(&store, &id).await.unwrap().original_name,
        "Some Show (2024) S01E04.mkv"
    );

    // A cascade leaves a row the prune removes; a delete takes it at once.
    assert_eq!(store.prune_orphan_media_file_releases().await.unwrap(), 0);
    run(&datastore, "DELETE FROM media_files WHERE id = {}", &id).await;
    assert_eq!(store.prune_orphan_media_file_releases().await.unwrap(), 1);
    let second = store
        .insert_media_file(&input(&title.id, &scanned_path))
        .await
        .unwrap();
    assert!(release(&store, &second).await.is_some());
    store.delete_media_file(&second).await.unwrap();
    assert!(release(&store, &second).await.is_none());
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
    drop(services);
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "DROP DATABASE {name} WITH (FORCE)"
    )))
    .execute(&admin)
    .await
    .unwrap();
}
