//! Episode link repair, over the relink fixture: a title with one file on
//! disk whose stored links the tests re-point the way a metadata refresh that
//! reused an episode row for another episode leaves them.

use super::*;
use crate::episode_link_repair_refusal as refusal;

/// Make `links` the stored episode links of a tracked file.
async fn set_stored_links(
    fixture: &EpisodeRelinkFixture,
    file_id: &str,
    links: &[(&str, MediaFileRole)],
) {
    let mut store = fixture.media_files.store.lock().await;
    let template = store
        .iter()
        .find(|entry| entry.id == file_id)
        .cloned()
        .expect("tracked file");
    store.retain(|entry| entry.id != file_id);
    for (episode_id, role) in links {
        store.push(TitleMediaFile {
            episode_id: Some(episode_id.to_string()),
            role: *role,
            ..template.clone()
        });
    }
}

/// Every stored link of a tracked file with its role, by episode id.
async fn stored_links(
    fixture: &EpisodeRelinkFixture,
    file_id: &str,
) -> Vec<(String, MediaFileRole)> {
    let mut links = fixture
        .media_files
        .store
        .lock()
        .await
        .iter()
        .filter(|entry| entry.id == file_id)
        .filter_map(|entry| Some((entry.episode_id.clone()?, entry.role)))
        .collect::<Vec<_>>();
    links.sort_by(|left, right| left.0.cmp(&right.0));
    links
}

/// One more tracked file of the fixture's title, beside the fixture's file.
/// It has no file on disk: a repair reads none.
async fn seed_tracked_sibling(
    fixture: &EpisodeRelinkFixture,
    relative_path: &str,
    links: &[(&str, MediaFileRole)],
) -> String {
    let path = fixture
        .episode_path
        .parent()
        .expect("season folder")
        .join(relative_path);
    let file_id = fixture
        .media_files
        .insert_media_file(&InsertMediaFileInput {
            title_id: fixture.title_id.clone(),
            file_path: path.to_string_lossy().to_string(),
            size_bytes: 256,
            ..Default::default()
        })
        .await
        .expect("seed sibling file");
    set_stored_links(fixture, &file_id, links).await;
    file_id
}

/// One more episode row of the fixture's title.
async fn seed_episode_row(
    fixture: &EpisodeRelinkFixture,
    season: u32,
    number: u32,
    absolute_number: Option<u32>,
    tmdb_id: Option<&str>,
) -> String {
    fixture
        .app
        .services
        .catalog
        .shows
        .create_episode(Episode {
            layout: None,
            id: Id::new().0,
            title_id: fixture.title_id.clone(),
            collection_id: None,
            episode_type: scryer_domain::EpisodeType::Standard,
            episode_number: Some(number.to_string()),
            season_number: Some(season.to_string()),
            episode_label: Some(format!("S{season:02}E{number:02}")),
            title: Some(format!("Swell {season} {number}")),
            air_date: None,
            duration_seconds: Some(420),
            has_multi_audio: false,
            has_subtitle: false,
            is_filler: false,
            is_recap: false,
            absolute_number: absolute_number.map(|value| value.to_string()),
            contiguous_absolute_number: None,
            overview: None,
            tvdb_id: None,
            tmdb_id: tmdb_id.map(str::to_string),
            image_url: None,
            monitored: true,
            created_at: Utc::now(),
        })
        .await
        .expect("create episode row")
        .id
}

async fn stop_monitoring_the_title(fixture: &EpisodeRelinkFixture) {
    fixture
        .app
        .services
        .catalog
        .titles
        .update_monitored(&fixture.title_id, false)
        .await
        .expect("stop monitoring the title");
}

async fn reassigned_events(
    fixture: &EpisodeRelinkFixture,
) -> Vec<scryer_domain::MediaFileReassignedEventData> {
    fixture
        .app
        .services
        .events
        .domain_events
        .list(&DomainEventFilter {
            event_types: Some(vec![DomainEventType::MediaFileReassigned]),
            limit: 0,
            ..DomainEventFilter::default()
        })
        .await
        .expect("list reassigned events")
        .into_iter()
        .filter_map(|event| match event.payload {
            scryer_domain::DomainEventPayload::MediaFileReassigned(data) => Some(data),
            _ => None,
        })
        .collect()
}

async fn preview(fixture: &EpisodeRelinkFixture) -> crate::EpisodeLinkRepairPreview {
    fixture
        .app
        .preview_episode_link_repair(&fixture.user, &fixture.title_id, None, 0)
        .await
        .expect("preview the repair")
}

/// Preview and apply a repair that must move nothing, and return why the
/// fixture's file is left alone. Proves no link and no history changed.
async fn refused_repair_reason(fixture: &EpisodeRelinkFixture) -> Option<&'static str> {
    let file_id = fixture.file_id().to_string();
    let before = stored_links(fixture, &file_id).await;
    let shown = preview(fixture).await;
    assert_eq!(shown.files_to_move, 0, "{:?}", shown.items);
    let run = fixture
        .app
        .apply_episode_link_repair(&fixture.user, &fixture.title_id, &shown.fingerprint)
        .await
        .expect("apply a repair with nothing to move");
    assert_eq!((run.files_moved, run.repair_id), (0, None));
    assert_eq!(stored_links(fixture, &file_id).await, before);
    assert!(reassigned_events(fixture).await.is_empty());
    shown
        .items
        .iter()
        .find(|item| item.file_id == file_id)
        .and_then(|item| item.refusal)
}

#[tokio::test]
async fn episode_link_repair_moves_files_off_a_row_that_became_another_episode_and_reverts() {
    // What a metadata refresh that matched episode rows by position leaves
    // behind: the row both `S01E02` files were linked to is `S02E01` now, and
    // `S01E02` is a row of its own with no file.
    let fixture = episode_relink_fixture_in(
        RelinkCatalog::AnimeTwoSeasonsWithoutBridge,
        "Season 01",
        "Relink Harbor - S01E02 - Tide 2.mkv",
        None,
        RelinkRow::Current,
    )
    .await;
    stop_monitoring_the_title(&fixture).await;
    let named_row = fixture.episode_ids[1].clone();
    let wrong_row = fixture.episode_ids[3].clone();
    let first = fixture.file_id().to_string();
    set_stored_links(
        &fixture,
        &first,
        &[(wrong_row.as_str(), MediaFileRole::Primary)],
    )
    .await;
    // The second version carries the name shape a library rename writes.
    let second = seed_tracked_sibling(
        &fixture,
        "Relink Harbor (2004) S01E02 - [Dual] [1080p, 10bit, x265, FLAC 2.0, 4.3 Mbps].mkv",
        &[(wrong_row.as_str(), MediaFileRole::Additional)],
    )
    .await;
    let other_saga = seed_tracked_sibling(
        &fixture,
        "Relink Harbor - S02E01 - Tide 4.mkv",
        &[(wrong_row.as_str(), MediaFileRole::Additional)],
    )
    .await;
    let bytes = std::fs::read(&fixture.episode_path).expect("read episode file");
    let on_wrong_row = |role| vec![(wrong_row.clone(), role)];
    let on_named_row = |role| vec![(named_row.clone(), role)];

    let shown = preview(&fixture).await;
    assert_eq!(shown.files_to_move, 2, "{:?}", shown.items);
    let moving = shown
        .items
        .iter()
        .filter(|item| item.refusal.is_none())
        .collect::<Vec<_>>();
    let mut moving_ids = moving
        .iter()
        .map(|item| item.file_id.clone())
        .collect::<Vec<_>>();
    moving_ids.sort();
    let mut expected_ids = vec![first.clone(), second.clone()];
    expected_ids.sort();
    assert_eq!(moving_ids, expected_ids);
    for item in &moving {
        assert_eq!(item.named_season, 1);
        assert_eq!(item.named_episodes, vec![2]);
        assert_eq!(item.linked_episode_ids, vec![wrong_row.clone()]);
        assert_eq!(item.target_episode_ids, vec![named_row.clone()]);
    }
    // The episode the files leave keeps its own file, which nothing promotes.
    assert_eq!(shown.episodes_left_without_primary, vec![wrong_row.clone()]);
    // A preview writes nothing.
    assert_eq!(
        stored_links(&fixture, &first).await,
        on_wrong_row(MediaFileRole::Primary)
    );
    assert!(reassigned_events(&fixture).await.is_empty());

    // Applying needs the preview the operator was shown.
    let stale = fixture
        .app
        .apply_episode_link_repair(&fixture.user, &fixture.title_id, "not-the-preview")
        .await
        .expect_err("another preview is refused");
    assert_eq!(stale.validation_reason(), Some(refusal::PREVIEW_STALE));
    assert_eq!(
        stored_links(&fixture, &first).await,
        on_wrong_row(MediaFileRole::Primary)
    );

    let run = fixture
        .app
        .apply_episode_link_repair(&fixture.user, &fixture.title_id, &shown.fingerprint)
        .await
        .expect("apply the repair");
    assert_eq!(run.files_moved, 2);
    assert_eq!(run.episodes_left_without_primary, vec![wrong_row.clone()]);
    let repair_id = run.repair_id.expect("a run that moved files has an id");
    // Each file keeps the role it had, and the file that is `S02E01` stays.
    assert_eq!(
        stored_links(&fixture, &first).await,
        on_named_row(MediaFileRole::Primary)
    );
    assert_eq!(
        stored_links(&fixture, &second).await,
        on_named_row(MediaFileRole::Additional)
    );
    assert_eq!(
        stored_links(&fixture, &other_saga).await,
        on_wrong_row(MediaFileRole::Additional)
    );
    // Only links changed: the file is where it was, as it was.
    assert_eq!(
        std::fs::read(&fixture.episode_path).expect("read episode file"),
        bytes
    );
    assert_eq!(
        fixture.tracked_row().await.file_path,
        fixture.episode_path.to_string_lossy()
    );
    let events = reassigned_events(&fixture).await;
    assert_eq!(events.len(), 2);
    for event in &events {
        assert_eq!(event.previous_path, event.file_path);
        assert_eq!(event.previous_episode_ids, vec![wrong_row.clone()]);
        assert_eq!(event.episode_ids, vec![named_row.clone()]);
        assert!(event.demoted_file_ids.is_empty());
    }

    // Applied once: the same preview is stale, and a new one moves nothing.
    let stale = fixture
        .app
        .apply_episode_link_repair(&fixture.user, &fixture.title_id, &shown.fingerprint)
        .await
        .expect_err("an applied preview is stale");
    assert_eq!(stale.validation_reason(), Some(refusal::PREVIEW_STALE));
    let settled = preview(&fixture).await;
    assert_eq!(settled.files_to_move, 0, "{:?}", settled.items);
    let nothing = fixture
        .app
        .apply_episode_link_repair(&fixture.user, &fixture.title_id, &settled.fingerprint)
        .await
        .expect("apply a repair with nothing to move");
    assert_eq!((nothing.files_moved, nothing.repair_id), (0, None));
    assert_eq!(reassigned_events(&fixture).await.len(), 2);

    // Reverting puts every link and role back, once.
    let reverted = fixture
        .app
        .revert_episode_link_repair(&fixture.user, &fixture.title_id, &repair_id)
        .await
        .expect("revert the repair");
    assert_eq!(reverted.files_moved, 2);
    assert!(reverted.repair_id.is_some());
    assert_eq!(
        stored_links(&fixture, &first).await,
        on_wrong_row(MediaFileRole::Primary)
    );
    assert_eq!(
        stored_links(&fixture, &second).await,
        on_wrong_row(MediaFileRole::Additional)
    );
    let twice = fixture
        .app
        .revert_episode_link_repair(&fixture.user, &fixture.title_id, &repair_id)
        .await
        .expect("revert the repair again");
    assert_eq!((twice.files_moved, twice.repair_id), (0, None));
    assert_eq!(
        twice.refusals,
        vec![crate::EpisodeLinkRepairRefusalCount {
            reason: refusal::LINKS_CHANGED,
            files: 2,
        }]
    );
    assert_eq!(
        stored_links(&fixture, &first).await,
        on_wrong_row(MediaFileRole::Primary)
    );
    let unknown = fixture
        .app
        .revert_episode_link_repair(&fixture.user, &fixture.title_id, "no-such-repair")
        .await
        .expect_err("an unknown repair is refused");
    assert_eq!(unknown.validation_reason(), Some(refusal::RUN_NOT_FOUND));
}

#[tokio::test]
async fn episode_link_repair_leaves_an_imported_file_alone() {
    // An import or a bind by hand may disagree with the name on purpose.
    let fixture = episode_relink_fixture(
        "Relink Harbor - S01E02 - Tide 2.mkv",
        Some("/synthetic/downloads/Relink.Harbor.S01E02.mkv"),
    )
    .await;

    assert_eq!(
        refused_repair_reason(&fixture).await,
        Some(refusal::IMPORTED_FILE)
    );
}

#[tokio::test]
async fn episode_link_repair_refuses_a_name_the_catalog_has_no_episode_for() {
    let fixture = episode_relink_fixture("Relink Harbor - S01E09 - Tide 9.mkv", None).await;

    assert_eq!(
        refused_repair_reason(&fixture).await,
        Some(refusal::LITERAL_EPISODE_MISSING)
    );
}

#[tokio::test]
async fn episode_link_repair_refuses_an_anime_season_it_cannot_prove() {
    // Without a bridge, `S02E02` may be release numbering for an episode the
    // catalog files under season one.
    let fixture = episode_relink_fixture_in(
        RelinkCatalog::AnimeTwoSeasonsWithoutBridge,
        "Season 02",
        "Relink Harbor - S02E02 - Tide 5.mkv",
        None,
        RelinkRow::Current,
    )
    .await;

    assert_eq!(
        refused_repair_reason(&fixture).await,
        Some(refusal::SEASON_NUMBERING_UNPROVEN)
    );
}

#[tokio::test]
async fn episode_link_repair_refuses_an_anime_episode_whose_absolute_number_disagrees() {
    let fixture = episode_relink_fixture_in(
        RelinkCatalog::AnimeTwoSeasonsWithoutBridge,
        "Season 01",
        "Relink Harbor - S01E04.mkv",
        None,
        RelinkRow::Current,
    )
    .await;
    seed_episode_row(&fixture, 1, 4, Some(9), None).await;

    assert_eq!(
        refused_repair_reason(&fixture).await,
        Some(refusal::ABSOLUTE_NUMBER_DISAGREES)
    );
}

#[tokio::test]
async fn episode_link_repair_leaves_doubled_episode_rows_to_the_metadata_refresh() {
    // Two rows of one episode: the file is not on a wrong episode, and which
    // row survives is the refresh's decision.
    let fixture = episode_relink_fixture("Relink Harbor - S01E04.mkv", None).await;
    seed_episode_row(&fixture, 1, 4, None, Some("9004")).await;
    let twin = seed_episode_row(&fixture, 9, 1, None, Some("9004")).await;
    set_stored_links(
        &fixture,
        fixture.file_id(),
        &[(twin.as_str(), MediaFileRole::Additional)],
    )
    .await;

    assert_eq!(
        refused_repair_reason(&fixture).await,
        Some(refusal::DUPLICATE_EPISODE_ROW)
    );
}

#[tokio::test]
async fn episode_link_repair_never_displaces_or_promotes_a_primary_file() {
    let fixture = episode_relink_fixture("Relink Harbor - S01E02 - Tide 2.mkv", None).await;
    stop_monitoring_the_title(&fixture).await;
    let first_row = fixture.episode_ids[0].clone();
    let named_row = fixture.episode_ids[1].clone();
    let file_id = fixture.file_id().to_string();
    set_stored_links(
        &fixture,
        &file_id,
        &[(first_row.as_str(), MediaFileRole::Primary)],
    )
    .await;
    let holder = seed_tracked_sibling(
        &fixture,
        "alt/Relink Harbor - S01E02 - Tide 2.mkv",
        &[(named_row.as_str(), MediaFileRole::Primary)],
    )
    .await;

    // A primary file does not take an episode another primary file holds.
    assert_eq!(
        refused_repair_reason(&fixture).await,
        Some(refusal::PRIMARY_CONFLICT)
    );
    let shown = preview(&fixture).await;
    let item = shown
        .items
        .iter()
        .find(|item| item.file_id == file_id)
        .expect("the refused file is listed");
    assert_eq!(item.conflicting_file_id.as_deref(), Some(holder.as_str()));

    // An additional file joins it, and stays additional.
    set_stored_links(
        &fixture,
        &file_id,
        &[(first_row.as_str(), MediaFileRole::Additional)],
    )
    .await;
    let shown = preview(&fixture).await;
    assert_eq!(shown.files_to_move, 1, "{:?}", shown.items);
    fixture
        .app
        .apply_episode_link_repair(&fixture.user, &fixture.title_id, &shown.fingerprint)
        .await
        .expect("apply the repair");
    assert_eq!(
        stored_links(&fixture, &file_id).await,
        vec![(named_row.clone(), MediaFileRole::Additional)]
    );
    assert_eq!(
        stored_links(&fixture, &holder).await,
        vec![(named_row, MediaFileRole::Primary)]
    );
}

#[tokio::test]
async fn episode_link_repair_keeps_the_primary_file_of_a_monitored_episode() {
    // The title and its episodes are monitored. Taking the only primary file
    // of one would make acquisition fetch that episode again.
    let fixture = episode_relink_fixture("Relink Harbor - S01E02 - Tide 2.mkv", None).await;
    let first_row = fixture.episode_ids[0].clone();
    set_stored_links(
        &fixture,
        fixture.file_id(),
        &[(first_row.as_str(), MediaFileRole::Primary)],
    )
    .await;

    assert_eq!(
        refused_repair_reason(&fixture).await,
        Some(refusal::SOURCE_NEEDS_PRIMARY)
    );
}

#[tokio::test]
async fn a_rescan_keeps_the_links_an_episode_link_repair_wrote() {
    let fixture = episode_relink_fixture("Relink Harbor - S01E02 - Tide 2.mkv", None).await;
    // The scan alone leaves the contradicted link where it is.
    assert_eq!(fixture.rescan().await.relinked, 0);
    assert_eq!(fixture.linked_episode_ids().await, fixture.episodes(&[1]));

    let shown = preview(&fixture).await;
    assert_eq!(shown.files_to_move, 1, "{:?}", shown.items);
    fixture
        .app
        .apply_episode_link_repair(&fixture.user, &fixture.title_id, &shown.fingerprint)
        .await
        .expect("apply the repair");
    assert_eq!(fixture.linked_episode_ids().await, fixture.episodes(&[2]));

    assert_eq!(fixture.rescan().await.relinked, 0);
    assert_eq!(fixture.linked_episode_ids().await, fixture.episodes(&[2]));
}

#[tokio::test]
async fn episode_link_repair_reverts_mixed_roles_and_refuses_later_role_changes() {
    let fixture = episode_relink_fixture("Relink Harbor - S01E03.mkv", None).await;
    stop_monitoring_the_title(&fixture).await;
    let file = fixture.file_id();
    let [first, second, third] = fixture.episode_ids.as_slice() else {
        panic!("three fixture episodes");
    };
    set_stored_links(
        &fixture,
        file,
        &[
            (first, MediaFileRole::Primary),
            (second, MediaFileRole::Additional),
        ],
    )
    .await;
    let before = stored_links(&fixture, file).await;
    let apply = async || {
        let shown = preview(&fixture).await;
        fixture
            .app
            .apply_episode_link_repair(&fixture.user, &fixture.title_id, &shown.fingerprint)
            .await
            .expect("apply repair")
            .repair_id
            .expect("repair moved file")
    };
    let run = apply().await;
    assert_eq!(
        stored_links(&fixture, file).await,
        vec![(third.clone(), MediaFileRole::Additional)]
    );
    fixture
        .app
        .revert_episode_link_repair(&fixture.user, &fixture.title_id, &run)
        .await
        .expect("revert repair");
    assert_eq!(stored_links(&fixture, file).await, before);

    let run = apply().await;
    set_stored_links(&fixture, file, &[(third, MediaFileRole::Primary)]).await;
    let result = fixture
        .app
        .revert_episode_link_repair(&fixture.user, &fixture.title_id, &run)
        .await
        .expect("refuse changed role");
    assert_eq!(result.files_moved, 0);
    assert_eq!(result.refusals[0].reason, refusal::LINKS_CHANGED);
    assert_eq!(
        stored_links(&fixture, file).await,
        vec![(third.clone(), MediaFileRole::Primary)]
    );
}

#[tokio::test]
async fn episode_link_repair_accepts_an_explicit_double_episode() {
    let fixture = episode_relink_fixture("Relink Harbor - S01E02E03.mkv", None).await;
    stop_monitoring_the_title(&fixture).await;
    let shown = preview(&fixture).await;
    assert_eq!(shown.files_to_move, 1, "{:?}", shown.items);
    assert_eq!(shown.items[0].target_episode_ids, fixture.episodes(&[2, 3]));
}

#[tokio::test]
async fn episode_link_repair_refuses_season_zero_in_series() {
    let fixture = episode_relink_fixture("Relink Harbor - S00E02.mkv", None).await;
    stop_monitoring_the_title(&fixture).await;
    seed_episode_row(&fixture, 0, 2, None, None).await;
    assert_eq!(
        refused_repair_reason(&fixture).await,
        Some("EPISODE_LINK_REPAIR_SERIES_SPECIAL")
    );
}

#[tokio::test]
async fn episode_link_repair_refuses_preview_after_the_path_changes() {
    let fixture = episode_relink_fixture("Relink Harbor - S01E02.mkv", None).await;
    stop_monitoring_the_title(&fixture).await;
    let shown = preview(&fixture).await;
    let file_id = fixture.file_id();
    for row in fixture
        .media_files
        .store
        .lock()
        .await
        .iter_mut()
        .filter(|row| row.id == file_id)
    {
        row.file_path = "/synthetic/Other Folder/Relink Harbor - S01E02.mkv".into();
    }
    let error = fixture
        .app
        .apply_episode_link_repair(&fixture.user, &fixture.title_id, &shown.fingerprint)
        .await
        .expect_err("the displayed path changed");
    assert_eq!(error.validation_reason(), Some(refusal::PREVIEW_STALE));
}

#[tokio::test]
async fn episode_link_repair_refuses_preview_after_source_coordinates_change() {
    let fixture = episode_relink_fixture("Relink Harbor - S01E02.mkv", None).await;
    stop_monitoring_the_title(&fixture).await;
    let shown = preview(&fixture).await;
    let source = &fixture.episode_ids[0];
    for episode in fixture
        .shows
        .episodes
        .lock()
        .await
        .iter_mut()
        .filter(|ep| &ep.id == source)
    {
        episode.episode_number = Some("10".into());
    }
    let error = fixture
        .app
        .apply_episode_link_repair(&fixture.user, &fixture.title_id, &shown.fingerprint)
        .await
        .expect_err("the source episode changed coordinates");
    assert_eq!(error.validation_reason(), Some(refusal::PREVIEW_STALE));
}

#[tokio::test]
async fn episode_link_repair_protects_the_primary_in_each_profile() {
    let fixture = episode_relink_fixture("Relink Harbor - S01E02.mkv", None).await;
    let episode = &fixture.episode_ids[0];
    set_stored_links(
        &fixture,
        fixture.file_id(),
        &[(episode, MediaFileRole::Primary)],
    )
    .await;
    let sibling = seed_tracked_sibling(
        &fixture,
        "alternate/Relink Harbor - S01E01.mkv",
        &[(episode, MediaFileRole::Primary)],
    )
    .await;
    for row in fixture
        .media_files
        .store
        .lock()
        .await
        .iter_mut()
        .filter(|row| row.id == sibling)
    {
        row.profile_slot = scryer_domain::ProfileSlot::new_added();
    }
    assert_eq!(
        refused_repair_reason(&fixture).await,
        Some(refusal::SOURCE_NEEDS_PRIMARY)
    );
}

#[tokio::test]
async fn episode_link_repair_swaps_monitored_primaries() {
    let fixture = episode_relink_fixture("Relink Harbor - S01E02 - Tide 2.mkv", None).await;
    let first = &fixture.episode_ids[0];
    let second = &fixture.episode_ids[1];
    set_stored_links(
        &fixture,
        fixture.file_id(),
        &[(first, MediaFileRole::Primary)],
    )
    .await;
    let sibling = seed_tracked_sibling(
        &fixture,
        "Relink Harbor - S01E01 - Tide 1.mkv",
        &[(second, MediaFileRole::Primary)],
    )
    .await;
    let shown = preview(&fixture).await;
    assert_eq!(shown.files_to_move, 2, "{:?}", shown.items);
    let run = fixture
        .app
        .apply_episode_link_repair(&fixture.user, &fixture.title_id, &shown.fingerprint)
        .await
        .expect("swap both files");
    assert_eq!(
        stored_links(&fixture, fixture.file_id()).await,
        vec![(second.clone(), MediaFileRole::Primary)]
    );
    assert_eq!(
        stored_links(&fixture, &sibling).await,
        vec![(first.clone(), MediaFileRole::Primary)]
    );
    let reverted = fixture
        .app
        .revert_episode_link_repair(&fixture.user, &fixture.title_id, &run.repair_id.unwrap())
        .await
        .expect("reverse the swap");
    assert_eq!(reverted.files_moved, 2);
}

#[tokio::test]
async fn episode_link_repair_moves_a_chain_and_reverts_to_an_empty_monitored_destination() {
    let fixture = episode_relink_fixture("Relink Harbor - S01E02 - Tide 2.mkv", None).await;
    stop_monitoring_the_title(&fixture).await;
    let mut episodes = fixture.episode_ids.clone();
    for number in 4..=12 {
        episodes.push(seed_episode_row(&fixture, 1, number, None, None).await);
    }
    set_stored_links(
        &fixture,
        fixture.file_id(),
        &[(&episodes[0], MediaFileRole::Primary)],
    )
    .await;
    for (index, source) in episodes[..11].iter().enumerate().skip(1) {
        let number = index + 2;
        seed_tracked_sibling(
            &fixture,
            &format!("Relink Harbor - S01E{number:02}.mkv"),
            &[(source, MediaFileRole::Primary)],
        )
        .await;
    }
    let shown = preview(&fixture).await;
    assert_eq!(shown.files_to_move, 11, "{:?}", shown.items);
    let run = fixture
        .app
        .apply_episode_link_repair(&fixture.user, &fixture.title_id, &shown.fingerprint)
        .await
        .expect("move the chain in one run");
    fixture
        .app
        .services
        .catalog
        .titles
        .update_monitored(&fixture.title_id, true)
        .await
        .unwrap();

    let reverted = fixture
        .app
        .revert_episode_link_repair(&fixture.user, &fixture.title_id, &run.repair_id.unwrap())
        .await
        .expect("restore the chain's prior coverage");
    assert_eq!(reverted.files_moved, 11, "{:?}", reverted.refusals);
}

#[tokio::test]
async fn episode_link_repair_revert_skips_only_the_file_with_new_import_provenance() {
    let fixture = episode_relink_fixture("Relink Harbor - S01E02 - Tide 2.mkv", None).await;
    stop_monitoring_the_title(&fixture).await;
    let first = &fixture.episode_ids[0];
    set_stored_links(
        &fixture,
        fixture.file_id(),
        &[(first, MediaFileRole::Primary)],
    )
    .await;
    let imported = seed_tracked_sibling(
        &fixture,
        "alt/Relink Harbor - S01E02 - Tide 2.mkv",
        &[(first, MediaFileRole::Additional)],
    )
    .await;
    let shown = preview(&fixture).await;
    let run = fixture
        .app
        .apply_episode_link_repair(&fixture.user, &fixture.title_id, &shown.fingerprint)
        .await
        .expect("apply both repairs");
    for row in fixture
        .media_files
        .store
        .lock()
        .await
        .iter_mut()
        .filter(|row| row.id == imported)
    {
        row.original_file_path = Some("/synthetic/import.mkv".into());
    }
    let reverted = fixture
        .app
        .revert_episode_link_repair(&fixture.user, &fixture.title_id, &run.repair_id.unwrap())
        .await
        .expect("revert the independent file");
    assert_eq!((reverted.files_moved, reverted.files_refused), (1, 1));
    assert_eq!(reverted.refusals[0].reason, refusal::LINKS_CHANGED);
    assert_eq!(
        stored_links(&fixture, fixture.file_id()).await,
        vec![(first.clone(), MediaFileRole::Primary)]
    );
    assert_eq!(
        stored_links(&fixture, &imported).await,
        vec![(fixture.episode_ids[1].clone(), MediaFileRole::Additional)]
    );
}

#[tokio::test]
async fn episode_link_repair_rejects_incomplete_history() {
    let fixture = episode_relink_fixture("Relink Harbor - S01E02 - Tide 2.mkv", None).await;
    stop_monitoring_the_title(&fixture).await;
    let first = &fixture.episode_ids[0];
    set_stored_links(
        &fixture,
        fixture.file_id(),
        &[(first, MediaFileRole::Primary)],
    )
    .await;
    let sibling = seed_tracked_sibling(
        &fixture,
        "alt/Relink Harbor - S01E02 - Tide 2.mkv",
        &[(first, MediaFileRole::Additional)],
    )
    .await;
    let shown = preview(&fixture).await;
    let run = fixture
        .app
        .apply_episode_link_repair(&fixture.user, &fixture.title_id, &shown.fingerprint)
        .await
        .expect("apply both repairs");
    let repair_id = run.repair_id.unwrap();
    let root = format!("episode-link-repair:{repair_id}");
    fixture
        .media_files
        .episode_link_repair_events
        .as_ref()
        .unwrap()
        .events
        .lock()
        .await
        .retain(|event| {
            event.correlation_id.as_deref() != Some(root.as_str()) || event.event_id == root
        });
    let error = fixture
        .app
        .revert_episode_link_repair(&fixture.user, &fixture.title_id, &repair_id)
        .await
        .expect_err("missing history must abort the revert");
    assert_eq!(error.validation_reason(), Some(refusal::RUN_NOT_FOUND));
    assert_eq!(
        stored_links(&fixture, &sibling).await,
        vec![(fixture.episode_ids[1].clone(), MediaFileRole::Additional)]
    );
}
