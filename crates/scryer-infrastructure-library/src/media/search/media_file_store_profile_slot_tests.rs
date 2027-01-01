//! Role writes keep to the quality profile of the files they name: a file
//! kept for another quality profile of the same title neither loses nor
//! takes a role.

use super::*;

use scryer_application::{EpisodeFileReassignOutcome, EpisodeFileReassignRequest};
use scryer_infrastructure_datastore::SqliteServices;

const SERIES: &str = "title-dual-series";
const MOVIE: &str = "title-dual-movie";

/// A file in `file_episode_map` or `media_files`: id, role, quality profile.
type RoleRow = (String, String, String);

async fn services() -> (SqliteServices, MediaFileStore) {
    let services = SqliteServices::new(":memory:")
        .await
        .expect("db should initialize");
    for (id, facet, root) in [
        (SERIES, "series", "/data/series"),
        (MOVIE, "movie", "/data/movies"),
    ] {
        sqlx::query(
            "INSERT INTO titles (id, name, name_normalized, facet, monitored, status, tags,
                                 external_ids, created_at, library_id, root_folder_id)
             VALUES (?, ?, ?, ?, 1, 'active', '[]', '[]', '2026-01-01T00:00:00Z', ?, ?)",
        )
        .bind(id)
        .bind(format!("Dual Profile {facet}"))
        .bind(id)
        .bind(facet)
        .bind(format!("{facet}_default_library"))
        .bind(scryer_domain::root_folder_id_for_path(root))
        .execute(services.pool())
        .await
        .expect("title should insert");
    }
    for number in 1..=2 {
        sqlx::query(
            "INSERT INTO episodes (id, title_id, episode_type, episode_number, season_number,
                                   created_at)
             VALUES (?, ?, 'standard', ?, '1', '2026-01-01T00:00:00Z')",
        )
        .bind(episode(number))
        .bind(SERIES)
        .bind(number.to_string())
        .execute(services.pool())
        .await
        .expect("episode should insert");
    }
    let datastore = services.datastore();
    super::only_version_tests::define_the_setting(&datastore).await;
    super::only_version_tests::save_keep_setting(&datastore, "series_default_library", true).await;
    super::only_version_tests::save_keep_setting(&datastore, "movie_default_library", true).await;
    let store = MediaFileStore::new(services.datastore());
    (services, store)
}

fn episode(number: u32) -> String {
    format!("episode-dual-{number}")
}

fn uhd() -> ProfileSlot {
    ProfileSlot::parse_added("q00000000000000a1").expect("generated form")
}

fn path_of(name: &str) -> String {
    format!("/synthetic/Dual Profile/{name}.mkv")
}

async fn add_file(
    store: &MediaFileStore,
    title_id: &str,
    name: &str,
    profile_slot: &ProfileSlot,
) -> String {
    store
        .insert_media_file(&InsertMediaFileInput {
            title_id: title_id.to_string(),
            file_path: path_of(name),
            size_bytes: 1_000,
            profile_slot: profile_slot.clone(),
            ..Default::default()
        })
        .await
        .expect("media file should insert")
}

async fn add_episode_file(
    store: &MediaFileStore,
    name: &str,
    profile_slot: &ProfileSlot,
    episodes: &[u32],
) -> String {
    let file_id = add_file(store, SERIES, name, profile_slot).await;
    for number in episodes {
        store
            .link_file_to_episode(&file_id, &episode(*number))
            .await
            .expect("file should link");
    }
    file_id
}

#[tokio::test]
async fn psc180_sqlite_first_scan_links_respect_existing_links_and_profiles() {
    tokio::time::timeout(std::time::Duration::from_secs(120), async {
        let (services, store) = services().await;
        let main = ProfileSlot::main();
        let episode_id = episode(1);
        let first = add_file(&store, SERIES, "first-scan", &main).await;
        let second = add_file(&store, SERIES, "second-scan", &main).await;
        assert!(
            store
                .link_first_scan_file_to_episode(&first, &episode_id)
                .await
                .unwrap()
        );
        assert!(
            !store
                .link_first_scan_file_to_episode(&second, &episode_id)
                .await
                .unwrap()
        );
        assert!(
            !store
                .link_first_scan_file_to_episode(&first, &episode_id)
                .await
                .unwrap()
        );

        let uhd = uhd();
        let verified = store
            .insert_scanned_media_file_with_episode_links(
                &InsertMediaFileInput {
                    title_id: SERIES.into(),
                    file_path: path_of("verified-uhd"),
                    profile_slot: uhd.clone(),
                    ..Default::default()
                },
                &[episode_id],
                true,
            )
            .await
            .unwrap()
            .unwrap();
        let mut expected = [
            (first, "primary".to_string(), main.as_str().to_string()),
            (
                second.clone(),
                "additional".to_string(),
                main.as_str().to_string(),
            ),
            (verified.id, "primary".to_string(), uhd.as_str().to_string()),
        ];
        expected.sort_unstable();
        assert_eq!(episode_roles(&services, 1).await, expected);

        let additional = add_episode_file(&store, "stored-additional", &main, &[2]).await;
        assert!(
            !store
                .link_first_scan_file_to_episode(&second, &episode(2))
                .await
                .unwrap()
        );
        let rows = episode_roles(&services, 2).await;
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().any(|row| row.0 == additional));
        assert!(rows.iter().all(|row| row.1 == "additional"));
    })
    .await
    .expect("scan links should finish");
}

async fn episode_roles(services: &SqliteServices, number: u32) -> Vec<RoleRow> {
    sqlx::query_as::<_, RoleRow>(
        "SELECT file_id, role, profile_slot FROM file_episode_map
          WHERE episode_id = ? ORDER BY file_id",
    )
    .bind(episode(number))
    .fetch_all(services.pool())
    .await
    .expect("episode links should load")
}

async fn title_roles(services: &SqliteServices, title_id: &str) -> Vec<RoleRow> {
    sqlx::query_as::<_, RoleRow>(
        "SELECT id, role, profile_slot FROM media_files WHERE title_id = ? ORDER BY id",
    )
    .bind(title_id)
    .fetch_all(services.pool())
    .await
    .expect("media files should load")
}

fn row(file_id: &str, role: &str, profile_slot: &ProfileSlot) -> RoleRow {
    (
        file_id.to_string(),
        role.to_string(),
        profile_slot.as_str().to_string(),
    )
}

fn sorted(mut rows: Vec<RoleRow>) -> Vec<RoleRow> {
    rows.sort();
    rows
}

#[tokio::test]
async fn stale_episode_election_cannot_displace_a_manual_primary() {
    let election = async {
        let (services, store) = services().await;
        let main = ProfileSlot::main();
        let winner = add_episode_file(&store, "scan", &main, &[1, 2]).await;
        let chosen = add_episode_file(&store, "manual", &main, &[1, 2]).await;
        let other = add_episode_file(&store, "uhd", &uhd(), &[1]).await;
        // An operator commits their choice after ranking, before the scan writes.
        store
            .set_media_file_roles_for_episode(SERIES, &episode(1), &chosen, &[])
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO ps_manual_primaries
            (title_id, scope, profile_slot, file_id) VALUES (?, ?, ?, ?)",
        )
        .bind(SERIES)
        .bind(format!("episode:{}", episode(1)))
        .bind(main.as_str())
        .bind(&chosen)
        .execute(services.pool())
        .await
        .unwrap();
        let before = episode_roles(&services, 1).await;
        let result = store
            .set_media_file_roles_for_episode(
                SERIES,
                &episode(1),
                &winner,
                std::slice::from_ref(&chosen),
            )
            .await;
        assert_eq!(episode_roles(&services, 1).await, before);
        assert_eq!(
            result.unwrap_err().validation_reason(),
            Some(scryer_application::episode_file_reassign_refusal::PRIMARY_CONFLICT)
        );
        let second_before = episode_roles(&services, 2).await;
        let batch = store
            .set_primary_media_file_for_episodes(SERIES, &[episode(2), episode(1)], &winner)
            .await;
        assert_eq!(episode_roles(&services, 1).await, before);
        assert_eq!(episode_roles(&services, 2).await, second_before);
        assert_eq!(
            batch.unwrap_err().validation_reason(),
            Some(scryer_application::episode_file_reassign_refusal::PRIMARY_CONFLICT)
        );
        store
            .set_media_file_roles_for_episode(SERIES, &episode(2), &winner, &[])
            .await
            .unwrap();
        store
            .set_media_file_roles_for_episode(SERIES, &episode(1), &other, &[])
            .await
            .unwrap();
        assert_eq!(
            episode_roles(&services, 1).await,
            sorted(vec![
                row(&winner, "additional", &main),
                row(&chosen, "primary", &main),
                row(&other, "primary", &uhd())
            ])
        );
    };
    tokio::time::timeout(std::time::Duration::from_secs(120), election)
        .await
        .expect("episode election completes");
}

#[tokio::test]
async fn an_episode_has_one_primary_per_quality_profile() {
    let (services, store) = services().await;
    let main = ProfileSlot::main();
    let main_a = add_episode_file(&store, "main-a", &main, &[1]).await;
    let uhd_a = add_episode_file(&store, "uhd-a", &uhd(), &[1]).await;
    // Links take their file's quality profile.
    assert_eq!(
        episode_roles(&services, 1).await,
        sorted(vec![
            row(&main_a, "additional", &main),
            row(&uhd_a, "additional", &uhd()),
        ])
    );

    for primary in [&main_a, &uhd_a] {
        store
            .set_media_file_roles_for_episode(SERIES, &episode(1), primary, &[])
            .await
            .expect("each quality profile takes its own primary");
    }
    assert_eq!(
        episode_roles(&services, 1).await,
        sorted(vec![
            row(&main_a, "primary", &main),
            row(&uhd_a, "primary", &uhd())
        ])
    );

    // A new main file takes over the main role only.
    let main_b = add_episode_file(&store, "main-b", &main, &[1]).await;
    store
        .set_media_file_roles_for_episode(
            SERIES,
            &episode(1),
            &main_b,
            std::slice::from_ref(&main_a),
        )
        .await
        .expect("main roles change");
    let settled = sorted(vec![
        row(&main_a, "additional", &main),
        row(&main_b, "primary", &main),
        row(&uhd_a, "primary", &uhd()),
    ]);
    assert_eq!(episode_roles(&services, 1).await, settled);

    // An id from another quality profile is refused and nothing changes.
    store
        .set_media_file_roles_for_episode(
            SERIES,
            &episode(1),
            &main_a,
            std::slice::from_ref(&uhd_a),
        )
        .await
        .expect_err("a file of another quality profile is refused");
    assert_eq!(episode_roles(&services, 1).await, settled);

    // A second primary in the same quality profile is still refused.
    sqlx::query("UPDATE file_episode_map SET role = 'primary' WHERE file_id = ?")
        .bind(&main_a)
        .execute(services.pool())
        .await
        .expect_err("one primary per episode and quality profile");
    assert_eq!(episode_roles(&services, 1).await, settled);
}

#[tokio::test]
async fn a_primary_for_several_episodes_keeps_to_its_quality_profile() {
    let (services, store) = services().await;
    let main = ProfileSlot::main();
    let main_a = add_episode_file(&store, "main-a", &main, &[1, 2]).await;
    let uhd_a = add_episode_file(&store, "uhd-a", &uhd(), &[1, 2]).await;
    let episodes = [episode(1), episode(2)];
    for primary in [&main_a, &uhd_a] {
        store
            .set_primary_media_file_for_episodes(SERIES, &episodes, primary)
            .await
            .expect("each quality profile takes its own primary");
    }
    let main_b = add_episode_file(&store, "main-b", &main, &[1, 2]).await;
    store
        .set_primary_media_file_for_episodes(SERIES, &episodes, &main_b)
        .await
        .expect("main roles change");
    for number in 1..=2 {
        assert_eq!(
            episode_roles(&services, number).await,
            sorted(vec![
                row(&main_a, "additional", &main),
                row(&main_b, "primary", &main),
                row(&uhd_a, "primary", &uhd()),
            ])
        );
    }
}

#[tokio::test]
async fn a_movie_has_one_primary_per_quality_profile() {
    let (services, store) = services().await;
    let main = ProfileSlot::main();
    let main_a = add_file(&store, MOVIE, "movie-main-a", &main).await;
    let main_b = add_file(&store, MOVIE, "movie-main-b", &main).await;
    let uhd_a = add_file(&store, MOVIE, "movie-uhd-a", &uhd()).await;

    store
        .set_media_file_roles_for_title(MOVIE, &uhd_a, &[])
        .await
        .expect("the added quality profile takes its primary");
    store
        .set_media_file_roles_for_title(MOVIE, &main_a, std::slice::from_ref(&main_b))
        .await
        .expect("the main quality profile takes its primary");
    let settled = sorted(vec![
        row(&main_a, "primary", &main),
        row(&main_b, "additional", &main),
        row(&uhd_a, "primary", &uhd()),
    ]);
    assert_eq!(title_roles(&services, MOVIE).await, settled);

    store
        .set_media_file_roles_for_title(MOVIE, &main_b, &[main_a.clone(), uhd_a.clone()])
        .await
        .expect_err("a file of another quality profile is refused");
    assert_eq!(title_roles(&services, MOVIE).await, settled);
}

#[tokio::test]
async fn an_upgrade_hands_its_role_on_within_its_quality_profile() {
    let (services, store) = services().await;
    let main = ProfileSlot::main();
    let main_a = add_episode_file(&store, "main-a", &main, &[1]).await;
    let uhd_a = add_episode_file(&store, "uhd-a", &uhd(), &[1]).await;
    for primary in [&main_a, &uhd_a] {
        store
            .set_media_file_roles_for_episode(SERIES, &episode(1), primary, &[])
            .await
            .expect("each quality profile takes its own primary");
    }

    let uhd_b = add_episode_file(&store, "uhd-b-staged", &uhd(), &[1]).await;
    store
        .replace_media_file_for_upgrade(&uhd_a, &uhd_b, &path_of("uhd-a"), &[])
        .await
        .expect("the replacement takes over");
    let settled = sorted(vec![
        row(&main_a, "primary", &main),
        row(&uhd_b, "primary", &uhd()),
    ]);
    assert_eq!(episode_roles(&services, 1).await, settled);
    assert_eq!(
        store
            .get_media_file_by_id(&uhd_b)
            .await
            .expect("read the replacement")
            .map(|file| (file.file_path, file.profile_slot)),
        Some((path_of("uhd-a"), uhd()))
    );

    // A replacement from another quality profile is refused and the old row
    // stays.
    let main_c = add_episode_file(&store, "main-c-staged", &main, &[1]).await;
    store
        .replace_media_file_for_upgrade(&uhd_b, &main_c, &path_of("uhd-a"), &[])
        .await
        .expect_err("a replacement of another quality profile is refused");
    assert_eq!(
        episode_roles(&services, 1).await,
        sorted(vec![
            row(&main_a, "primary", &main),
            row(&main_c, "additional", &main),
            row(&uhd_b, "primary", &uhd()),
        ])
    );
}

/// A two-episode replacement for two single-episode primaries takes the
/// primary role of both episodes in the swap. The other replaced file steps
/// down; another quality profile's primary for the same episode keeps its
/// role even when it is named.
#[tokio::test]
async fn a_multi_episode_upgrade_inherits_the_role_of_every_file_it_replaces() {
    let (services, store) = services().await;
    let main = ProfileSlot::main();
    let main_a = add_episode_file(&store, "main-a", &main, &[1]).await;
    let main_b = add_episode_file(&store, "main-b", &main, &[2]).await;
    let uhd_b = add_episode_file(&store, "uhd-b", &uhd(), &[2]).await;
    for (number, primary) in [(1, &main_a), (2, &main_b), (2, &uhd_b)] {
        store
            .set_media_file_roles_for_episode(SERIES, &episode(number), primary, &[])
            .await
            .expect("each file is its episode's primary");
    }

    let replacement = add_episode_file(&store, "main-r-staged", &main, &[1, 2]).await;
    store
        .replace_media_file_for_upgrade(
            &main_a,
            &replacement,
            &path_of("main-r"),
            &[main_b.clone(), uhd_b.clone()],
        )
        .await
        .expect("the replacement takes over");
    assert_eq!(
        episode_roles(&services, 1).await,
        vec![row(&replacement, "primary", &main)]
    );
    assert_eq!(
        episode_roles(&services, 2).await,
        sorted(vec![
            row(&main_b, "additional", &main),
            row(&replacement, "primary", &main),
            row(&uhd_b, "primary", &uhd()),
        ])
    );
}

/// A replaced file keeps its role for an episode the replacement does not
/// hold.
#[tokio::test]
async fn a_replaced_file_keeps_its_role_where_the_replacement_has_no_link() {
    let (services, store) = services().await;
    let main = ProfileSlot::main();
    let main_a = add_episode_file(&store, "main-a", &main, &[1]).await;
    let main_b = add_episode_file(&store, "main-b", &main, &[2]).await;
    for (number, primary) in [(1, &main_a), (2, &main_b)] {
        store
            .set_media_file_roles_for_episode(SERIES, &episode(number), primary, &[])
            .await
            .expect("each file is its episode's primary");
    }

    let replacement = add_episode_file(&store, "main-r-staged", &main, &[1]).await;
    store
        .replace_media_file_for_upgrade(
            &main_a,
            &replacement,
            &path_of("main-r"),
            std::slice::from_ref(&main_b),
        )
        .await
        .expect("the replacement takes over");
    assert_eq!(
        episode_roles(&services, 1).await,
        vec![row(&replacement, "primary", &main)]
    );
    assert_eq!(
        episode_roles(&services, 2).await,
        vec![row(&main_b, "primary", &main)]
    );
}

#[tokio::test]
async fn reassigning_a_file_settles_roles_within_its_quality_profile() {
    let (services, store) = services().await;
    let main = ProfileSlot::main();
    let moving = add_episode_file(&store, "moving", &main, &[1]).await;
    let uhd_left = add_episode_file(&store, "uhd-left", &uhd(), &[1]).await;
    let uhd_holder = add_episode_file(&store, "uhd-holder", &uhd(), &[2]).await;
    store
        .set_media_file_roles_for_episode(SERIES, &episode(1), &moving, &[])
        .await
        .expect("moving is the main primary");
    store
        .set_media_file_roles_for_episode(SERIES, &episode(2), &uhd_holder, &[])
        .await
        .expect("the holder is the added primary");

    let outcome = store
        .reassign_file_episode_links(&EpisodeFileReassignRequest {
            file_id: moving.clone(),
            title_id: SERIES.to_string(),
            episode_ids: vec![episode(2)],
            replace: false,
        })
        .await
        .expect("reassignment should commit");
    let EpisodeFileReassignOutcome::Reassigned(reassignment) = outcome else {
        panic!("another quality profile's primary is no conflict: {outcome:?}");
    };
    assert!(reassignment.demoted_links.is_empty());
    assert_eq!(
        episode_roles(&services, 1).await,
        vec![row(&uhd_left, "additional", &uhd())]
    );
    assert_eq!(
        episode_roles(&services, 2).await,
        sorted(vec![
            row(&moving, "primary", &main),
            row(&uhd_holder, "primary", &uhd())
        ])
    );

    store
        .restore_file_episode_links(&reassignment)
        .await
        .expect("restore should commit");
    assert_eq!(
        episode_roles(&services, 1).await,
        sorted(vec![
            row(&moving, "primary", &main),
            row(&uhd_left, "additional", &uhd())
        ])
    );
    assert_eq!(
        episode_roles(&services, 2).await,
        vec![row(&uhd_holder, "primary", &uhd())]
    );
}

#[tokio::test]
async fn scanned_and_claimed_files_keep_their_quality_profile() {
    let (services, store) = services().await;
    let scanned = InsertMediaFileInput {
        title_id: SERIES.to_string(),
        file_path: path_of("scanned-uhd"),
        size_bytes: 1_000,
        profile_slot: uhd(),
        ..Default::default()
    };
    let scanned_id = store
        .insert_scanned_media_file_if_missing(&scanned, &[episode(1)])
        .await
        .expect("scan insert")
        .expect("the file was new");
    assert_eq!(
        episode_roles(&services, 1).await,
        vec![row(&scanned_id, "additional", &uhd())]
    );

    let associations = MediaFileAssociations {
        episode_ids: vec![episode(1)],
        series_movie_link_ids: Vec::new(),
    };
    store
        .claim_import_destination(
            &InsertMediaFileInput {
                profile_slot: ProfileSlot::main(),
                ..scanned.clone()
            },
            &associations,
            None,
            scryer_application::ReleaseContent::Keep,
        )
        .await
        .expect_err("a row of another quality profile is not reclaimed");
    let claimed = store
        .claim_import_destination(
            &scanned,
            &associations,
            None,
            scryer_application::ReleaseContent::Keep,
        )
        .await
        .expect("a row of the same quality profile is reused");
    assert_eq!(claimed.media_file_id, scanned_id);
    assert_eq!(claimed.disposition, MediaFileCatalogDisposition::Reused);
    assert_eq!(
        title_roles(&services, SERIES)
            .await
            .into_iter()
            .map(|(id, _, profile_slot)| (id, profile_slot))
            .collect::<Vec<_>>(),
        vec![(scanned_id, uhd().as_str().to_string())]
    );
}

#[tokio::test]
async fn links_written_for_a_new_import_or_a_link_replacement_take_the_file_quality_profile() {
    let (services, store) = services().await;
    let main = ProfileSlot::main();
    let associations = MediaFileAssociations {
        episode_ids: vec![episode(1)],
        series_movie_link_ids: Vec::new(),
    };
    let mut claimed = Vec::new();
    for (name, profile_slot) in [("quiet-harbor-main", &main), ("quiet-harbor-uhd", &uhd())] {
        let file = store
            .claim_import_destination(
                &InsertMediaFileInput {
                    title_id: SERIES.to_string(),
                    file_path: path_of(name),
                    size_bytes: 1_000,
                    profile_slot: profile_slot.clone(),
                    ..Default::default()
                },
                &associations,
                None,
                scryer_application::ReleaseContent::Keep,
            )
            .await
            .expect("a new import destination is claimed");
        assert_eq!(file.disposition, MediaFileCatalogDisposition::Created);
        claimed.push(file.media_file_id);
    }
    let (main_file, uhd_file) = (&claimed[0], &claimed[1]);
    assert_eq!(
        episode_roles(&services, 1).await,
        sorted(vec![
            row(main_file, "additional", &main),
            row(uhd_file, "additional", &uhd()),
        ])
    );

    for file_id in [main_file, uhd_file] {
        let replaced = store
            .replace_file_episode_links(file_id, &[episode(1)], &[episode(1), episode(2)])
            .await
            .expect("links are replaced");
        assert_eq!(replaced, EpisodeLinkReplacement::Replaced);
    }
    assert_eq!(
        episode_roles(&services, 2).await,
        sorted(vec![
            row(main_file, "additional", &main),
            row(uhd_file, "additional", &uhd()),
        ])
    );
}

#[tokio::test]
async fn an_upgrade_never_replaces_a_file_of_another_quality_profile() {
    let (services, store) = services().await;
    let main = ProfileSlot::main();
    let main_a = add_episode_file(&store, "main-a", &main, &[1]).await;
    let uhd_a = add_episode_file(&store, "uhd-a", &uhd(), &[1]).await;
    for primary in [&main_a, &uhd_a] {
        store
            .set_media_file_roles_for_episode(SERIES, &episode(1), primary, &[])
            .await
            .expect("each quality profile takes its own primary");
    }
    let paths = || async {
        sqlx::query_as::<_, (String, String)>(
            "SELECT id, file_path FROM media_files WHERE title_id = ? ORDER BY id",
        )
        .bind(SERIES)
        .fetch_all(services.pool())
        .await
        .expect("paths should load")
    };
    let links_before = episode_roles(&services, 1).await;
    let files_before = title_roles(&services, SERIES).await;
    let paths_before = paths().await;

    let error = store
        .replace_media_file_for_upgrade(&main_a, &uhd_a, &path_of("renamed"), &[])
        .await
        .expect_err("a file of another quality profile never replaces the main one");
    assert_eq!(
        error.validation_reason(),
        Some(scryer_application::error_reasons::profile_slots::REPLACEMENT_OTHER_PROFILE)
    );
    assert_eq!(episode_roles(&services, 1).await, links_before);
    assert_eq!(title_roles(&services, SERIES).await, files_before);
    assert_eq!(paths().await, paths_before);
}

async fn move_to(
    store: &MediaFileStore,
    title_id: &str,
    file_id: &str,
    from: &ProfileSlot,
    to: &ProfileSlot,
) -> scryer_application::MediaFileProfileMove {
    match store
        .move_media_file_profile_slot(&scryer_application::MediaFileProfileMoveRequest {
            file_id: file_id.to_string(),
            title_id: title_id.to_string(),
            from_profile_slot: from.clone(),
            to_profile_slot: to.clone(),
        })
        .await
        .expect("move")
    {
        scryer_application::MediaFileProfileMoveOutcome::Moved(moved) => moved,
        stale => panic!("the move went stale: {stale:?}"),
    }
}

#[tokio::test]
async fn a_restored_movie_file_comes_back_additional_beside_a_new_primary() {
    let (services, store) = services().await;
    let main = ProfileSlot::main();
    let main_a = add_file(&store, MOVIE, "movie-main-a", &main).await;
    store
        .set_media_file_roles_for_title(MOVIE, &main_a, &[])
        .await
        .expect("main takes its primary");

    // Nothing changed while the file was away: it comes back as it was.
    let moved = move_to(&store, MOVIE, &main_a, &main, &uhd()).await;
    let restore = store
        .restore_media_file_profile_slot(&moved)
        .await
        .expect("restore");
    assert!(!restore.returned_as_additional);
    assert_eq!(
        title_roles(&services, MOVIE).await,
        vec![row(&main_a, "primary", &main)]
    );

    // Main gains a primary while the file is away; the file comes back
    // additional and the newcomer keeps its role.
    let moved = move_to(&store, MOVIE, &main_a, &main, &uhd()).await;
    let main_b = add_file(&store, MOVIE, "movie-main-b", &main).await;
    store
        .set_media_file_roles_for_title(MOVIE, &main_b, &[])
        .await
        .expect("main takes a new primary");
    let restore = store
        .restore_media_file_profile_slot(&moved)
        .await
        .expect("restore");
    assert!(restore.returned_as_additional);
    assert_eq!(
        title_roles(&services, MOVIE).await,
        sorted(vec![
            row(&main_a, "additional", &main),
            row(&main_b, "primary", &main),
        ])
    );
}

#[tokio::test]
async fn a_restored_episode_file_comes_back_additional_only_where_main_gained_a_primary() {
    let (services, store) = services().await;
    let main = ProfileSlot::main();
    let episodes = [episode(1), episode(2)];
    let main_a = add_episode_file(&store, "main-a", &main, &[1, 2]).await;
    store
        .set_primary_media_file_for_episodes(SERIES, &episodes, &main_a)
        .await
        .expect("main takes its primary");

    let moved = move_to(&store, SERIES, &main_a, &main, &uhd()).await;
    let main_b = add_episode_file(&store, "main-b", &main, &[1]).await;
    store
        .set_media_file_roles_for_episode(SERIES, &episode(1), &main_b, &[])
        .await
        .expect("main takes a new primary for episode 1");
    let restore = store
        .restore_media_file_profile_slot(&moved)
        .await
        .expect("restore");
    assert!(restore.returned_as_additional);
    assert_eq!(
        episode_roles(&services, 1).await,
        sorted(vec![
            row(&main_a, "additional", &main),
            row(&main_b, "primary", &main),
        ])
    );
    assert_eq!(
        episode_roles(&services, 2).await,
        vec![row(&main_a, "primary", &main)]
    );
}

async fn media_file_count(services: &SqliteServices, title_id: &str) -> i64 {
    sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM media_files WHERE title_id = ?")
        .bind(title_id)
        .fetch_one(services.pool())
        .await
        .expect("media files should count")
}

/// An upgrade that keeps the replaced file hands the episode's primary role
/// to the replacement and leaves the old row, its path and its link in place
/// as an additional file. Another quality profile's primary is not touched.
#[tokio::test]
async fn a_kept_upgrade_hands_the_role_on_and_keeps_the_old_episode_file() {
    let (services, store) = services().await;
    let main = ProfileSlot::main();
    let main_a = add_episode_file(&store, "main-a", &main, &[1]).await;
    let uhd_a = add_episode_file(&store, "uhd-a", &uhd(), &[1]).await;
    for primary in [&main_a, &uhd_a] {
        store
            .set_media_file_roles_for_episode(SERIES, &episode(1), primary, &[])
            .await
            .expect("each quality profile takes its own primary");
    }
    let main_b = add_episode_file(&store, "main-b", &main, &[1]).await;

    store
        .keep_replaced_media_file_for_upgrade(&main_a, &main_b, &[], false)
        .await
        .expect("the replacement takes over and the old file stays");

    assert_eq!(
        episode_roles(&services, 1).await,
        sorted(vec![
            row(&main_a, "additional", &main),
            row(&main_b, "primary", &main),
            row(&uhd_a, "primary", &uhd()),
        ])
    );
    assert_eq!(media_file_count(&services, SERIES).await, 3);
    for (file_id, name) in [(&main_a, "main-a"), (&main_b, "main-b"), (&uhd_a, "uhd-a")] {
        assert_eq!(
            store
                .get_media_file_by_id(file_id)
                .await
                .expect("read the file")
                .map(|file| file.file_path),
            Some(path_of(name)),
            "no path changes in a kept upgrade"
        );
    }
}

/// A movie has no episode links: the role is the title's. The replacement
/// takes it, the old file steps down, and files of another quality profile
/// keep theirs.
#[tokio::test]
async fn a_kept_upgrade_of_a_movie_leaves_one_primary_and_both_files() {
    let (services, store) = services().await;
    let main = ProfileSlot::main();
    let main_a = add_file(&store, MOVIE, "movie-main-a", &main).await;
    let uhd_a = add_file(&store, MOVIE, "movie-uhd-a", &uhd()).await;
    let main_b = store
        .insert_media_file(&InsertMediaFileInput {
            title_id: MOVIE.to_string(),
            file_path: path_of("movie-main-b"),
            size_bytes: 2_000,
            profile_slot: main.clone(),
            role: scryer_application::MediaFileRole::Additional,
            ..Default::default()
        })
        .await
        .expect("the replacement is recorded as additional");

    store
        .keep_replaced_media_file_for_upgrade(&main_a, &main_b, &[], false)
        .await
        .expect("the replacement takes over and the old file stays");

    assert_eq!(
        title_roles(&services, MOVIE).await,
        sorted(vec![
            row(&main_a, "additional", &main),
            row(&main_b, "primary", &main),
            row(&uhd_a, "primary", &uhd()),
        ])
    );
}

/// A two-episode replacement for two single-episode primaries takes both
/// roles; both replaced files stay as additional files. A replaced file still
/// primary for an episode the replacement does not hold keeps that role.
#[tokio::test]
async fn a_kept_multi_episode_upgrade_demotes_every_file_it_replaces() {
    let (services, store) = services().await;
    let main = ProfileSlot::main();
    let main_a = add_episode_file(&store, "main-a", &main, &[1]).await;
    let main_b = add_episode_file(&store, "main-b", &main, &[2]).await;
    for (number, primary) in [(1, &main_a), (2, &main_b)] {
        store
            .set_media_file_roles_for_episode(SERIES, &episode(number), primary, &[])
            .await
            .expect("each file is its episode's primary");
    }
    let replacement = add_episode_file(&store, "main-r", &main, &[1, 2]).await;

    store
        .keep_replaced_media_file_for_upgrade(
            &main_a,
            &replacement,
            std::slice::from_ref(&main_b),
            false,
        )
        .await
        .expect("the replacement takes over");
    assert_eq!(
        episode_roles(&services, 1).await,
        sorted(vec![
            row(&main_a, "additional", &main),
            row(&replacement, "primary", &main),
        ])
    );
    assert_eq!(
        episode_roles(&services, 2).await,
        sorted(vec![
            row(&main_b, "additional", &main),
            row(&replacement, "primary", &main),
        ])
    );
    assert_eq!(media_file_count(&services, SERIES).await, 3);

    // A later one-episode replacement leaves the two-episode file primary
    // for the episode it still holds.
    let later = add_episode_file(&store, "main-later", &main, &[1]).await;
    store
        .keep_replaced_media_file_for_upgrade(&replacement, &later, &[], false)
        .await
        .expect("the later replacement takes episode 1");
    assert_eq!(
        episode_roles(&services, 1).await,
        sorted(vec![
            row(&main_a, "additional", &main),
            row(&later, "primary", &main),
            row(&replacement, "additional", &main),
        ])
    );
    assert_eq!(
        episode_roles(&services, 2).await,
        sorted(vec![
            row(&main_b, "additional", &main),
            row(&replacement, "primary", &main),
        ])
    );
    let title_level = title_roles(&services, SERIES).await;
    assert!(
        title_level.contains(&row(&replacement, "primary", &main)),
        "a file still primary for an episode keeps its role: {title_level:?}"
    );
    assert!(
        title_level.contains(&row(&main_a, "additional", &main)),
        "a file primary for no episode is additional: {title_level:?}"
    );
}

/// A replacement kept for another quality profile is refused, and a missing
/// row fails the swap; either way no role moves.
#[tokio::test]
async fn a_kept_upgrade_is_refused_across_quality_profiles_or_without_both_rows() {
    let (services, store) = services().await;
    let main = ProfileSlot::main();
    let main_a = add_episode_file(&store, "main-a", &main, &[1]).await;
    store
        .set_media_file_roles_for_episode(SERIES, &episode(1), &main_a, &[])
        .await
        .expect("main takes its primary");
    let uhd_b = add_episode_file(&store, "uhd-b", &uhd(), &[1]).await;
    let settled = sorted(vec![
        row(&main_a, "primary", &main),
        row(&uhd_b, "additional", &uhd()),
    ]);

    let refused = store
        .keep_replaced_media_file_for_upgrade(&main_a, &uhd_b, &[], false)
        .await
        .expect_err("a replacement of another quality profile is refused");
    assert_eq!(
        refused.validation_reason(),
        Some(scryer_application::error_reasons::profile_slots::REPLACEMENT_OTHER_PROFILE)
    );
    assert_eq!(episode_roles(&services, 1).await, settled);

    store
        .keep_replaced_media_file_for_upgrade(&main_a, "no-such-file", &[], false)
        .await
        .expect_err("a missing replacement fails the swap");
    store
        .keep_replaced_media_file_for_upgrade("no-such-file", &main_a, &[], false)
        .await
        .expect_err("a missing old file fails the swap");
    assert_eq!(episode_roles(&services, 1).await, settled);
    assert_eq!(media_file_count(&services, SERIES).await, 2);
}
