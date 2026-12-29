use super::*;
use crate::media::catalog_sources::tests::Harness;

const MD5_A: &str = "0123456789abcdef0123456789abcdef";
const MD5_B: &str = "fedcba9876543210fedcba9876543210";

fn route_fixture() -> PlanRoute {
    PlanRoute {
        selection: RouteSelection {
            kind: IntakeKind::Series,
            library_id: "library".into(),
            root_id: "library-root".into(),
            drive_id: "drive".into(),
        },
        root_path: "/library/shows".into(),
        drive_folder_id: "destination".into(),
        naming: serde_json::from_value(serde_json::json!({
            "template": "{title} {episode_code}", "folder_template": "{title}",
            "season_template": "Season {season}", "specials_template": "Specials",
            "colon_replacement": "remove", "missing_metadata": "skip"
        }))
        .unwrap(),
    }
}

fn candidate(file: ObservedFile, group: PlanGroup) -> PlannedItem {
    let destination = PlanDestination {
        library_id: "library".into(),
        root_id: "library-root".into(),
        drive_id: "drive".into(),
        drive_folder_id: "destination".into(),
        relative_path: group.label.clone(),
        name: "Episode 01.mkv".into(),
    };
    PlannedItem {
        file,
        group: group.clone(),
        decision: PlanDecision::NewEpisode,
        reason: refusal::PLAN_NEW_EPISODE.into(),
        details: PlanDetails {
            destination: Some(destination.clone()),
            season: Some(1),
            episode: Some(1),
            ..PlanDetails::default()
        },
        alternative: Some(PlanDestination {
            name: "Episode 01 [intake 3].mkv".into(),
            ..destination
        }),
        coverage_key: Some(group.id),
        catalog_pair: None,
    }
}

#[test]
fn a_season_correction_preserves_the_previously_selected_title() {
    let resolution = merge_resolution(
        GroupResolution {
            season: Some(2),
            ..Default::default()
        },
        GroupResolution {
            title_id: Some("manual-title".into()),
            kind: Some(IntakeKind::Anime),
            ..Default::default()
        },
        Some("automatic-title".into()),
    );
    assert_eq!(resolution.title_id.as_deref(), Some("manual-title"));
    assert_eq!(resolution.kind, Some(IntakeKind::Anime));
    assert_eq!(resolution.season, Some(2));
}

async fn durable_identification(harness: &Harness) {
    let datastore = &harness.datastore;
    let store = IntakeStore::new(datastore.clone());
    let now = Utc::now();
    let snapshot = InventorySnapshot {
        source: InventorySource {
            drive_id: "drive".into(),
            root_id: "drive-root".into(),
            folder_id: "entry".into(),
            folder_name: None,
        },
        account_id: "catalogue-account".into(),
        credential_revision: 1,
        rules: vec![],
    };
    let inventory = InventoryRepository::start(&store, "owner", "request", snapshot, now)
        .await
        .unwrap();
    assert_eq!(
        IdentificationRepository::start(
            &store,
            "owner",
            &inventory.id,
            inventory.revision,
            None,
            vec![route_fixture()]
        )
        .await
        .unwrap_err()
        .validation_reason(),
        Some(refusal::BATCH_STATE)
    );
    let active = InventoryRepository::work(&store, now)
        .await
        .unwrap()
        .unwrap();
    let folder = store.next_folder(&active, now).await.unwrap().unwrap();
    let files = (1..=6)
        .map(|n| {
            let name = match n {
                1 => "Show.S01E01.720p.mkv".into(),
                3 => "Show.2020.S01E01.1080p.WEB-DL.mkv".into(),
                4 => "Show.2020.S01E01.1080p.mkv".into(),
                _ => format!("Sample {n}.mkv"),
            };
            InventoryObservation {
                id: format!("file-{n}"),
                name: name.clone(),
                path: Some(name),
                decision: InventoryDecision::Included,
                target: FilterTarget::File,
                rule_index: None,
                reason: None,
                size_bytes: Some(if n == 5 { 11 } else { 10 }),
                md5: match n {
                    3 => Some(MD5_B.into()),
                    6 => None,
                    _ => Some(MD5_A.into()),
                },
            }
        })
        .collect();
    store
        .accept(
            &active,
            &folder,
            InventoryPage {
                observed: 6,
                skipped_ids: vec![],
                items: files,
                next_token: None,
            },
            now,
        )
        .await
        .unwrap();
    store
        .finish(&active, InventoryState::Ready, None, now)
        .await
        .unwrap();

    let inventory = store.batch("owner", &inventory.id, now).await.unwrap();
    let id = &inventory.id;
    IdentificationRepository::start(
        &store,
        "owner",
        id,
        inventory.revision,
        None,
        vec![route_fixture()],
    )
    .await
    .unwrap();
    assert_eq!(
        store
            .status("another-operator", id)
            .await
            .unwrap_err()
            .validation_reason(),
        Some(refusal::BATCH_NOT_FOUND)
    );
    let first = IdentificationRepository::work(&store, &[])
        .await
        .unwrap()
        .unwrap();
    let mut files = store.observed(&first).await.unwrap().into_iter();
    let show = PlanGroup {
        id: "show".into(),
        sequence: 1,
        label: "Sample Show".into(),
        title_id: None,
        version: 1,
    };
    let other = PlanGroup {
        id: "other".into(),
        sequence: 4,
        label: "Other Show".into(),
        title_id: None,
        version: 1,
    };
    store
        .save(&first, vec![candidate(files.next().unwrap(), show.clone())])
        .await
        .unwrap();
    // Restart with the same database and then replay an already committed checkpoint.
    let restarted = IntakeStore::new(datastore.clone());
    let second = IdentificationRepository::work(&restarted, &[])
        .await
        .unwrap()
        .unwrap();
    assert_eq!(second.cursor, 1);
    let duplicate = candidate(files.next().unwrap(), show.clone());
    restarted
        .save(&first, vec![duplicate.clone()])
        .await
        .unwrap();
    assert_eq!(
        IdentificationRepository::work(&restarted, &[])
            .await
            .unwrap()
            .unwrap()
            .cursor,
        1
    );
    restarted
        .save(
            &second,
            vec![
                duplicate,
                candidate(files.next().unwrap(), show.clone()),
                candidate(files.next().unwrap(), other.clone()),
                candidate(files.next().unwrap(), show.clone()),
                candidate(files.next().unwrap(), show.clone()).keep(refusal::EVIDENCE_MISSING),
            ],
        )
        .await
        .unwrap();
    let last = IdentificationRepository::work(&restarted, &[])
        .await
        .unwrap()
        .unwrap();
    assert!(restarted.observed(&last).await.unwrap().is_empty());
    restarted.save(&last, vec![]).await.unwrap();

    let items = IdentificationRepository::items(&restarted, id, &show.id, 0, 6)
        .await
        .unwrap();
    assert_eq!(
        items.iter().map(|item| item.decision).collect::<Vec<_>>(),
        [
            PlanDecision::NewEpisode,
            PlanDecision::Identical,
            PlanDecision::AdditionalVersion,
            PlanDecision::Keep,
            PlanDecision::Keep,
        ]
    );
    assert_eq!(
        items[1]
            .details
            .pair
            .as_ref()
            .unwrap()
            .drive_file_id
            .as_deref(),
        Some("file-1")
    );
    assert_eq!(
        items[2].details.destination.as_ref().unwrap().name,
        "Episode 01 [intake 3].mkv"
    );
    assert_eq!(items[3].reason, refusal::PLAN_EVIDENCE_CONFLICT);

    let keep = GroupResolution {
        keep: true,
        ..Default::default()
    };
    restarted
        .resolve("owner", id, &show.id, 1, keep.clone())
        .await
        .unwrap();
    assert_eq!(
        restarted
            .resolve("owner", id, &show.id, 1, keep)
            .await
            .unwrap_err()
            .validation_reason(),
        Some(refusal::GROUP_VERSION)
    );
    let correction = IdentificationRepository::work(&restarted, &[])
        .await
        .unwrap()
        .unwrap();
    assert_eq!(correction.group.as_ref().unwrap().version, 2);
    assert!(correction.resolution.keep);
    let observed = restarted.observed(&correction).await.unwrap();
    assert_eq!(
        observed
            .iter()
            .map(|file| file.sequence)
            .collect::<Vec<_>>(),
        [1, 2, 3, 5, 6]
    );
    let rows = observed
        .into_iter()
        .map(|file| candidate(file, show.clone()).keep(refusal::GROUP_KEPT))
        .collect();
    restarted.save(&correction, rows).await.unwrap();
    let last = IdentificationRepository::work(&restarted, &[])
        .await
        .unwrap()
        .unwrap();
    restarted.save(&last, vec![]).await.unwrap();
    finish_replay(&restarted).await;
    assert_eq!(restarted.groups(id, 0, 1).await.unwrap()[0].version, 2);
    assert_eq!(restarted.groups(id, 1, 1).await.unwrap()[0].version, 1);
    assert_eq!(
        IdentificationRepository::items(&restarted, id, &other.id, 0, 1)
            .await
            .unwrap()[0]
            .decision,
        PlanDecision::NewEpisode
    );
    assert_eq!(
        restarted.counts(id).await.unwrap(),
        [(PlanDecision::Keep, 5), (PlanDecision::NewEpisode, 1)]
    );

    // The earlier inventory row is corrected onto the title already used by
    // the later row. Its place in the listing must not determine the pair.
    for (existing_index, expected) in [
        (3, PlanDecision::Identical),
        (2, PlanDecision::AdditionalVersion),
    ] {
        let status = restarted.status("owner", id).await.unwrap().unwrap();
        let mut route = route_fixture();
        route.drive_folder_id = "updated-destination".into();
        assert_eq!(
            IdentificationRepository::start(
                &restarted,
                "owner",
                id,
                inventory.revision,
                Some(status.version - 1),
                vec![route.clone()],
            )
            .await
            .unwrap_err()
            .validation_reason(),
            Some(refusal::PLAN_VERSION)
        );
        IdentificationRepository::start(
            &restarted,
            "owner",
            id,
            inventory.revision,
            Some(status.version),
            vec![route],
        )
        .await
        .unwrap();

        let cleanup = IdentificationRepository::work(&restarted, &[])
            .await
            .unwrap()
            .unwrap();
        assert_eq!(cleanup.phase, PlanPhase::Reset);
        restarted.reset_page(&cleanup).await.unwrap();
        let resumed = IntakeStore::new(datastore.clone());
        let fresh = loop {
            let work = IdentificationRepository::work(&resumed, &[])
                .await
                .unwrap()
                .unwrap();
            if work.phase != PlanPhase::Reset {
                break work;
            }
            resumed.reset_page(&work).await.unwrap();
        };
        assert!(fresh.version > status.version);
        resumed.save(&first, vec![]).await.unwrap();
        let current = IdentificationRepository::work(&resumed, &[])
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            (current.version, current.phase, current.cursor),
            (fresh.version, PlanPhase::Classify, 0)
        );
        let observed = resumed.observed(&fresh).await.unwrap();
        assert_eq!(observed.len(), 6);
        let first = observed[0].clone();
        let existing = observed[existing_index].clone();
        let existing_drive_id = existing.drive_file_id.clone();
        let mut existing_group = other.clone();
        existing_group.sequence = existing.sequence;
        let mut known = candidate(existing, existing_group);
        known.coverage_key = Some("catalog-title/1/1".into());
        known.details.destination.as_mut().unwrap().drive_folder_id = "updated-destination".into();
        let mut unknown = candidate(first.clone(), show.clone());
        unknown
            .details
            .destination
            .as_mut()
            .unwrap()
            .drive_folder_id = "updated-destination".into();
        resumed.save(&fresh, vec![unknown, known]).await.unwrap();
        let last = IdentificationRepository::work(&resumed, &[])
            .await
            .unwrap()
            .unwrap();
        resumed.save(&last, vec![]).await.unwrap();

        let group = resumed.groups(id, 0, 1).await.unwrap().remove(0);
        resumed
            .resolve(
                "owner",
                id,
                &show.id,
                group.version,
                GroupResolution {
                    title_id: Some("catalog-title".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let job = IdentificationRepository::work(&resumed, &[])
            .await
            .unwrap()
            .unwrap();
        let mut corrected = candidate(first, group);
        corrected.coverage_key = Some("catalog-title/1/1".into());
        corrected
            .details
            .destination
            .as_mut()
            .unwrap()
            .drive_folder_id = "updated-destination".into();
        corrected.alternative = corrected.details.destination.clone().map(|mut dest| {
            dest.name = "Episode 01 [intake 1].mkv".into();
            dest
        });
        resumed.save(&job, vec![corrected]).await.unwrap();
        let last = IdentificationRepository::work(&resumed, &[])
            .await
            .unwrap()
            .unwrap();
        resumed.save(&last, vec![]).await.unwrap();
        finish_replay(&resumed).await;
        let items = IdentificationRepository::items(&resumed, id, &show.id, 0, 1)
            .await
            .unwrap();
        assert_eq!(items[0].decision, expected);
        assert_eq!(
            items[0]
                .details
                .pair
                .as_ref()
                .unwrap()
                .drive_file_id
                .as_deref(),
            Some(existing_drive_id.as_str())
        );

        let known_group = resumed.groups(id, 1, 1).await.unwrap().remove(0);
        resumed
            .resolve(
                "owner",
                id,
                &other.id,
                known_group.version,
                GroupResolution {
                    keep: true,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let job = IdentificationRepository::work(&resumed, &[])
            .await
            .unwrap()
            .unwrap();
        let observed = resumed.observed(&job).await.unwrap();
        let rows = observed
            .into_iter()
            .map(|file| candidate(file, known_group.clone()).keep(refusal::GROUP_KEPT))
            .collect();
        resumed.save(&job, rows).await.unwrap();
        let last = IdentificationRepository::work(&resumed, &[])
            .await
            .unwrap()
            .unwrap();
        resumed.save(&last, vec![]).await.unwrap();
        finish_replay(&resumed).await;
        assert_eq!(
            IdentificationRepository::items(&resumed, id, &show.id, 0, 1)
                .await
                .unwrap()[0]
                .decision,
            PlanDecision::NewEpisode
        );
    }
}

async fn replay_destination_conflict(harness: &Harness, same_bytes: bool) {
    let store = IntakeStore::new(harness.datastore.clone());
    let now = Utc::now();
    let inventory = InventoryRepository::start(
        &store,
        "owner",
        if same_bytes { "same" } else { "different" },
        InventorySnapshot {
            source: InventorySource {
                drive_id: "drive".into(),
                root_id: "drive-root".into(),
                folder_id: "entry".into(),
                folder_name: None,
            },
            account_id: "catalogue-account".into(),
            credential_revision: 1,
            rules: vec![],
        },
        now,
    )
    .await
    .unwrap();
    let active = InventoryRepository::work(&store, now)
        .await
        .unwrap()
        .unwrap();
    let extra_affected = if same_bytes { 0 } else { BLOCK + 1 };
    let count = BLOCK + 3 + extra_affected;
    for start in (1..=count).step_by(BLOCK as usize) {
        let end = (start + BLOCK - 1).min(count);
        let items: Vec<_> = (start..=end)
            .map(|n| {
                let name = format!("Fixture {n}.mkv");
                let md5 = if n == 3 && !same_bytes { MD5_B } else { MD5_A };
                InventoryObservation {
                    id: format!("file-{n}"),
                    name: name.clone(),
                    path: Some(name),
                    decision: InventoryDecision::Included,
                    target: FilterTarget::File,
                    rule_index: None,
                    reason: None,
                    size_bytes: Some(10),
                    md5: Some(md5.into()),
                }
            })
            .collect();
        let folder = store.next_folder(&active, now).await.unwrap().unwrap();
        store
            .accept(
                &active,
                &folder,
                InventoryPage {
                    observed: items.len(),
                    skipped_ids: vec![],
                    items,
                    next_token: (end < count).then(|| end.to_string()),
                },
                now,
            )
            .await
            .unwrap();
    }
    store
        .finish(&active, InventoryState::Ready, None, now)
        .await
        .unwrap();
    let id = &inventory.id;
    let inventory = store.batch("owner", id, now).await.unwrap();
    IdentificationRepository::start(
        &store,
        "owner",
        id,
        inventory.revision,
        None,
        vec![route_fixture()],
    )
    .await
    .unwrap();

    let by_name = PlanGroup {
        id: "by-name".into(),
        sequence: 1,
        label: "Sample Show".into(),
        title_id: None,
        version: 1,
    };
    let by_tmdb = PlanGroup {
        id: "tmdb-4321".into(),
        sequence: 2,
        ..by_name.clone()
    };
    while let Some(work) = IdentificationRepository::work(&store, &[]).await.unwrap() {
        let items = store
            .observed(&work)
            .await
            .unwrap()
            .into_iter()
            .map(|file| {
                let group = match file.sequence {
                    1 => by_name.clone(),
                    2 | 3 => by_tmdb.clone(),
                    n => PlanGroup {
                        id: format!("group-{n}"),
                        sequence: n,
                        label: format!("Show {n}"),
                        ..by_name.clone()
                    },
                };
                let mut item = candidate(file, group);
                if item.file.sequence <= 3 {
                    item.decision = PlanDecision::NewTitle;
                    item.reason = refusal::PLAN_NEW_TITLE.into();
                }
                if (4..4 + extra_affected).contains(&item.file.sequence) {
                    item.coverage_key = Some(by_name.id.clone());
                }
                if item.file.sequence == 3 {
                    item.details.destination.as_mut().unwrap().name = "Alternate source.mkv".into();
                }
                item
            })
            .collect();
        store.save(&work, items).await.unwrap();
    }
    let before = IdentificationRepository::items(&store, id, &by_tmdb.id, 0, 2)
        .await
        .unwrap();
    assert_eq!(before[0].reason, refusal::PLAN_DESTINATION_CONFLICT);
    assert_eq!(before[1].decision, PlanDecision::NewTitle);

    store
        .resolve(
            "owner",
            id,
            &by_name.id,
            1,
            GroupResolution {
                keep: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let correction = IdentificationRepository::work(&store, &[])
        .await
        .unwrap()
        .unwrap();
    let rows = store
        .observed(&correction)
        .await
        .unwrap()
        .into_iter()
        .map(|file| candidate(file, by_name.clone()).keep(refusal::GROUP_KEPT))
        .collect();
    store.save(&correction, rows).await.unwrap();
    let last = IdentificationRepository::work(&store, &[])
        .await
        .unwrap()
        .unwrap();
    store.save(&last, vec![]).await.unwrap();
    let pending = IdentificationRepository::work(&store, &[])
        .await
        .unwrap()
        .unwrap();
    assert_eq!(pending.phase, PlanPhase::Discover);
    assert!(
        IdentificationRepository::work(&store, std::slice::from_ref(id))
            .await
            .unwrap()
            .is_none()
    );
    if same_bytes {
        explain_replay(&harness.datastore, id, correction.version).await;
    }
    store.discover_page(&pending).await.unwrap();
    if extra_affected > 0 {
        let marked = SqlRuntime::fetch_optional(
            harness.datastore.read_exec(),
            "SELECT COUNT(*) AS marked FROM ps_intake_plan_items
             WHERE batch_id = {} AND replay_version = {} AND replay_version > 0",
            &[text(id), SqlArg::I64(correction.version)],
        )
        .await
        .unwrap()
        .unwrap();
        // One staged correction and at most one full block of discovered hits.
        assert_eq!(marked.i64("marked").unwrap(), BLOCK + 1);
    }

    // Restart while the discovery cursor is persisted, including a key that spans many blocks.
    let resumed = IntakeStore::new(harness.datastore.clone());
    resumed.discover_page(&pending).await.unwrap();
    let resumed_work = IdentificationRepository::work(&resumed, &[])
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (resumed_work.phase, resumed_work.cursor),
        (PlanPhase::Discover, 1)
    );
    let replay = loop {
        let work = IdentificationRepository::work(&resumed, &[])
            .await
            .unwrap()
            .unwrap();
        if work.phase == PlanPhase::Replay {
            break work;
        }
        assert_eq!(work.phase, PlanPhase::Discover);
        resumed.discover_page(&work).await.unwrap();
    };
    resumed.replay_page(&replay, &[]).await.unwrap();
    let after_page = IdentificationRepository::work(&resumed, &[])
        .await
        .unwrap()
        .unwrap();
    let corrected_position = position(&correction, 1);
    if extra_affected == 0 {
        // The first page reaches the corrected row after all unrelated rows.
        assert_eq!(after_page.cursor, corrected_position);
    } else {
        assert!(after_page.cursor < corrected_position);
    }

    let resumed = IntakeStore::new(harness.datastore.clone());
    resumed.replay_page(&replay, &[]).await.unwrap();
    let checkpoint = IdentificationRepository::work(&resumed, &[])
        .await
        .unwrap()
        .unwrap();
    assert_eq!(checkpoint.cursor, after_page.cursor);
    resumed
        .fail(&checkpoint, refusal::PLAN_FAILED)
        .await
        .unwrap();
    for (owner, version, reason) in [
        (
            "another-operator",
            checkpoint.version,
            refusal::BATCH_NOT_FOUND,
        ),
        ("owner", checkpoint.version - 1, refusal::PLAN_VERSION),
    ] {
        assert_eq!(
            resumed
                .resume(owner, id, version)
                .await
                .unwrap_err()
                .validation_reason(),
            Some(reason)
        );
    }
    resumed
        .resume("owner", id, checkpoint.version)
        .await
        .unwrap();
    assert_eq!(
        resumed.status("owner", id).await.unwrap().unwrap().reason,
        None
    );
    assert_eq!(
        resumed
            .resume("owner", id, checkpoint.version)
            .await
            .unwrap_err()
            .validation_reason(),
        Some(refusal::PLAN_STATE)
    );
    let continued = IdentificationRepository::work(&resumed, &[])
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (continued.phase, continued.cursor, continued.version),
        (checkpoint.phase, checkpoint.cursor, checkpoint.version)
    );
    assert_eq!(continued.group.unwrap().id, by_name.id);
    assert!(continued.resolution.keep);
    finish_replay(&resumed).await;
    let items = IdentificationRepository::items(&resumed, id, &by_tmdb.id, 0, 2)
        .await
        .unwrap();
    let expected = if same_bytes {
        PlanDecision::Identical
    } else {
        PlanDecision::AdditionalVersion
    };
    assert_eq!(items[0].decision, expected);
    assert_eq!(
        items[0]
            .details
            .pair
            .as_ref()
            .unwrap()
            .drive_file_id
            .as_deref(),
        Some("file-3")
    );
    assert_eq!(items[1].decision, PlanDecision::NewTitle);
    assert!(items[1].details.pair.is_none());

    let replayed = SqlRuntime::fetch_all(
        harness.datastore.read_exec(),
        "SELECT sequence FROM ps_intake_groups WHERE batch_id = {} AND version = {} ORDER BY sequence",
        &[text(id), SqlArg::I64(correction.version)],
    )
    .await
    .unwrap();
    let affected_groups: Vec<_> = [1, 2].into_iter().chain(4..4 + extra_affected).collect();
    assert_eq!(
        replayed
            .iter()
            .map(|row| row.i64("sequence").unwrap())
            .collect::<Vec<_>>(),
        affected_groups
    );
}

async fn identification_fixture(store: &IntakeStore, request: &str, hashes: &[&str]) -> String {
    let now = Utc::now();
    let batch = InventoryRepository::start(
        store,
        "owner",
        request,
        InventorySnapshot {
            source: InventorySource {
                drive_id: "drive".into(),
                root_id: "drive-root".into(),
                folder_id: "entry".into(),
                folder_name: None,
            },
            account_id: "catalogue-account".into(),
            credential_revision: 1,
            rules: vec![],
        },
        now,
    )
    .await
    .unwrap();
    let active = InventoryRepository::work(store, now)
        .await
        .unwrap()
        .unwrap();
    if !hashes.is_empty() {
        let folder = store.next_folder(&active, now).await.unwrap().unwrap();
        let items = hashes
            .iter()
            .enumerate()
            .map(|(index, md5)| {
                let n = index + 1;
                let name = format!("Fixture {n}.mkv");
                InventoryObservation {
                    id: format!("file-{n}"),
                    name: name.clone(),
                    path: Some(name),
                    decision: InventoryDecision::Included,
                    target: FilterTarget::File,
                    rule_index: None,
                    reason: None,
                    size_bytes: Some(10),
                    md5: Some((*md5).into()),
                }
            })
            .collect();
        store
            .accept(
                &active,
                &folder,
                InventoryPage {
                    observed: hashes.len(),
                    skipped_ids: vec![],
                    items,
                    next_token: None,
                },
                now,
            )
            .await
            .unwrap();
    }
    store
        .finish(&active, InventoryState::Ready, None, now)
        .await
        .unwrap();
    let batch = store.batch("owner", &batch.id, now).await.unwrap();
    IdentificationRepository::start(
        store,
        "owner",
        &batch.id,
        batch.revision,
        None,
        vec![route_fixture()],
    )
    .await
    .unwrap();
    batch.id
}

async fn correct_as_kept(store: &IntakeStore, batch: &str, group: &PlanGroup) {
    store
        .resolve(
            "owner",
            batch,
            &group.id,
            group.version,
            GroupResolution {
                keep: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let work = IdentificationRepository::work(store, &[])
        .await
        .unwrap()
        .unwrap();
    let rows = store
        .observed(&work)
        .await
        .unwrap()
        .into_iter()
        .map(|file| candidate(file, group.clone()).keep(refusal::GROUP_KEPT))
        .collect();
    store.save(&work, rows).await.unwrap();
    let work = IdentificationRepository::work(store, &[])
        .await
        .unwrap()
        .unwrap();
    store.save(&work, vec![]).await.unwrap();
}

async fn replay_reference_fixture(
    harness: &Harness,
    request: &str,
    conflict_first: bool,
    hashes: &[&str],
) -> Vec<PlannedItem> {
    let store = IntakeStore::new(harness.datastore.clone());
    let batch = identification_fixture(&store, request, hashes).await;
    let (conflict_seq, reference_seq) = if conflict_first { (1, 2) } else { (2, 1) };
    let show = PlanGroup {
        id: "show-reference".into(),
        sequence: reference_seq,
        label: "Show".into(),
        title_id: None,
        version: 1,
    };
    let conflict = PlanGroup {
        id: "conflict".into(),
        sequence: conflict_seq,
        ..show.clone()
    };
    let work = IdentificationRepository::work(&store, &[])
        .await
        .unwrap()
        .unwrap();
    let rows = store
        .observed(&work)
        .await
        .unwrap()
        .into_iter()
        .map(|file| {
            let group = if file.sequence == conflict_seq {
                &conflict
            } else {
                &show
            };
            let mut item = candidate(file, group.clone());
            item.decision = PlanDecision::NewTitle;
            item.reason = refusal::PLAN_NEW_TITLE.into();
            if item.file.sequence > 2 {
                item.details.destination.as_mut().unwrap().name =
                    format!("Episode {}.mkv", item.file.sequence);
            }
            item
        })
        .collect();
    store.save(&work, rows).await.unwrap();
    let work = IdentificationRepository::work(&store, &[])
        .await
        .unwrap()
        .unwrap();
    store.save(&work, vec![]).await.unwrap();

    let initial = IdentificationRepository::items(&store, &batch, &show.id, 0, 10)
        .await
        .unwrap();
    if !conflict_first && hashes[2] != hashes[0] {
        assert_eq!(initial[0].decision, PlanDecision::NewTitle);
        assert_eq!(initial[1].decision, PlanDecision::AdditionalVersion);
        assert_eq!(
            initial[1]
                .details
                .pair
                .as_ref()
                .unwrap()
                .drive_file_id
                .as_deref(),
            Some("file-1")
        );
    }
    correct_as_kept(&store, &batch, &conflict).await;
    finish_replay(&store).await;

    IdentificationRepository::items(&store, &batch, &show.id, 0, 10)
        .await
        .unwrap()
}

async fn replay_destination_conflict_cannot_make_a_circular_pair(harness: &Harness) {
    let items =
        replay_reference_fixture(harness, "circular-pair", false, &[MD5_A, MD5_A, MD5_B]).await;
    assert_eq!(items[0].decision, PlanDecision::NewTitle);
    assert!(items[0].details.pair.is_none());
    assert_eq!(items[1].decision, PlanDecision::AdditionalVersion);
    assert_eq!(
        items[1]
            .details
            .pair
            .as_ref()
            .unwrap()
            .drive_file_id
            .as_deref(),
        Some("file-1")
    );
}

fn assert_one_episode_reference(items: &[PlannedItem], reference: usize, request: &str) {
    let new_items = items
        .iter()
        .filter(|item| {
            matches!(
                item.decision,
                PlanDecision::NewTitle | PlanDecision::NewSeason | PlanDecision::NewEpisode
            )
        })
        .count();
    assert_eq!(new_items, 1, "reference count for {request}");
    assert_eq!(items[reference].decision, PlanDecision::NewTitle);
    assert!(items[reference].details.pair.is_none());
    let by_id: HashMap<_, _> = items
        .iter()
        .map(|item| (item.file.drive_file_id.as_str(), item))
        .collect();
    for item in items {
        let mut visited = HashSet::new();
        let mut current = item;
        while let Some(pair) = &current.details.pair {
            assert!(
                visited.insert(current.file.drive_file_id.as_str()),
                "circular pair for {request}"
            );
            current = by_id[pair.drive_file_id.as_deref().unwrap()];
            assert!(!matches!(
                current.decision,
                PlanDecision::Keep | PlanDecision::Identical
            ));
        }
        assert_eq!(
            current.file.drive_file_id,
            items[reference].file.drive_file_id
        );
    }
}

async fn replay_episode_reference_invariants(harness: &Harness) {
    for conflict_first in [false, true] {
        for (index, hashes) in [
            &[MD5_A, MD5_A, MD5_B][..],
            &[MD5_A, MD5_A, MD5_A][..],
            &[MD5_A, MD5_A, MD5_A, MD5_B][..],
            &[MD5_A, MD5_B, MD5_A, MD5_A][..],
        ]
        .into_iter()
        .enumerate()
        {
            let request = format!("reference-{conflict_first}-{index}");
            let items = replay_reference_fixture(harness, &request, conflict_first, hashes).await;
            let reference = if conflict_first { 1 } else { 0 };
            assert_one_episode_reference(&items, reference, &request);
        }
    }
}

async fn replay_keeps_the_reference_across_successive_corrections(harness: &Harness) {
    let store = IntakeStore::new(harness.datastore.clone());
    let batch = identification_fixture(
        &store,
        "successive-corrections",
        &[MD5_A, MD5_A, MD5_B, MD5_A],
    )
    .await;
    let first = PlanGroup {
        id: "first-conflict".into(),
        sequence: 1,
        label: "Show".into(),
        title_id: None,
        version: 1,
    };
    let show = PlanGroup {
        id: "show".into(),
        sequence: 2,
        ..first.clone()
    };
    let second = PlanGroup {
        id: "second-conflict".into(),
        sequence: 4,
        ..first.clone()
    };
    let work = IdentificationRepository::work(&store, &[])
        .await
        .unwrap()
        .unwrap();
    let rows = store
        .observed(&work)
        .await
        .unwrap()
        .into_iter()
        .map(|file| {
            let group = match file.sequence {
                1 => &first,
                4 => &second,
                _ => &show,
            };
            let mut item = candidate(file, group.clone());
            if item.file.sequence == 3 {
                item.details.destination.as_mut().unwrap().name = "Other version.mkv".into();
            }
            item
        })
        .collect();
    store.save(&work, rows).await.unwrap();
    let work = IdentificationRepository::work(&store, &[])
        .await
        .unwrap()
        .unwrap();
    store.save(&work, vec![]).await.unwrap();

    correct_as_kept(&store, &batch, &first).await;
    finish_replay(&store).await;
    let second = store.groups(&batch, 3, 1).await.unwrap().remove(0);
    for round in 0..2 {
        if round == 1 {
            correct_as_kept(&store, &batch, &second).await;
            finish_replay(&store).await;
        }
        let items = IdentificationRepository::items(&store, &batch, &show.id, 0, 2)
            .await
            .unwrap();
        assert_eq!(items[0].decision, PlanDecision::AdditionalVersion);
        assert_eq!(
            items[0]
                .details
                .pair
                .as_ref()
                .unwrap()
                .drive_file_id
                .as_deref(),
            Some("file-3")
        );
        assert_eq!(items[1].decision, PlanDecision::NewEpisode);
        assert!(items[1].details.pair.is_none());
    }
}

async fn discovers_up_to_two_hundred_keys_in_one_page(harness: &Harness) {
    let store = IntakeStore::new(harness.datastore.clone());
    let batch = identification_fixture(&store, "wide-discovery", &[]).await;
    let id = batch.clone();
    SqlRuntime::run_in_transaction(&harness.datastore, "seed_wide_discovery", move |tx| {
        let id = id.clone();
        Box::pin(async move {
            SqlRuntime::execute(
                SqlExec::Tx(tx),
                "UPDATE ps_intake_plans SET phase = 'DISCOVER' WHERE batch_id = {}",
                &[text(&id)],
            )
            .await?;
            let keys = (0..=BLOCK)
                .map(|n| replay_key_row(&id, 0, format!("key-{n:03}"), 0))
                .collect();
            SqlRuntime::execute_batch_insert(tx, INSERT_REPLAY_KEYS, 4, keys, "").await?;
            Ok(())
        })
    })
    .await
    .unwrap();
    let work = IdentificationRepository::work(&store, &[])
        .await
        .unwrap()
        .unwrap();
    store.discover_page(&work).await.unwrap();
    let remaining = SqlRuntime::fetch_all(
        harness.datastore.read_exec(),
        "SELECT key FROM ps_intake_replay_keys WHERE batch_id = {} ORDER BY key LIMIT 2",
        &[text(batch)],
    )
    .await
    .unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].text("key").unwrap(), "key-200");
    finish_replay(&store).await;
}

async fn unreadable_plans_do_not_block_the_queue(harness: &Harness) {
    let store = IntakeStore::new(harness.datastore.clone());
    let mut batches = [
        identification_fixture(&store, "queue-a", &[]).await,
        identification_fixture(&store, "queue-b", &[]).await,
        identification_fixture(&store, "queue-c", &[]).await,
    ];
    batches.sort();
    let [routes, snapshot, healthy] = batches;
    SqlRuntime::execute_write(
        &harness.datastore,
        "corrupt_routes_fixture",
        "UPDATE ps_intake_plans SET routes = 'null' WHERE batch_id = {}",
        vec![text(&routes)],
    )
    .await
    .unwrap();
    SqlRuntime::execute_write(
        &harness.datastore,
        "corrupt_snapshot_fixture",
        "UPDATE ps_intake_batches SET snapshot = '[' WHERE id = {}",
        vec![text(&snapshot)],
    )
    .await
    .unwrap();

    let work = IdentificationRepository::work(&store, &[])
        .await
        .unwrap()
        .unwrap();
    assert_eq!(work.batch_id, healthy);
    store.save(&work, vec![]).await.unwrap();
    for (batch, reason) in [
        (&routes, refusal::PLAN_ROUTE),
        (&snapshot, refusal::PLAN_FAILED),
    ] {
        let status = store.status("owner", batch).await.unwrap().unwrap();
        assert_eq!(status.state, PlanState::Failed);
        assert_eq!(status.reason.as_deref(), Some(reason));
    }
    assert_eq!(
        store
            .resume("owner", &routes, 1)
            .await
            .unwrap_err()
            .validation_reason(),
        Some(refusal::PLAN_STATE)
    );
    assert_eq!(
        store
            .status("owner", &healthy)
            .await
            .unwrap()
            .unwrap()
            .state,
        PlanState::Ready
    );
    assert!(
        IdentificationRepository::work(&store, &[])
            .await
            .unwrap()
            .is_none()
    );
}

async fn finish_replay(store: &IntakeStore) {
    while let Some(work) = IdentificationRepository::work(store, &[]).await.unwrap() {
        match work.phase {
            PlanPhase::Discover => store.discover_page(&work).await.unwrap(),
            PlanPhase::Replay => store.replay_page(&work, &[]).await.unwrap(),
            phase => panic!("unexpected phase {phase:?}"),
        }
    }
}

async fn explain_catalog(datastore: &StoreDatastore) {
    let path = catalog_paths_sql(2);
    let path_binds = [
        text("/library/shows/Sample.mkv"),
        text("/library/shows/Other.mkv"),
    ];
    let catalog = catalog_sql(2);
    let catalog_binds = [
        SqlArg::I64(1),
        text("movie"),
        SqlArg::OptText(None),
        SqlArg::OptText(None),
        SqlArg::OptText(None),
        SqlArg::OptText(None),
        SqlArg::I64(1),
        SqlArg::I64(2),
        text("series"),
        text("2"),
        text("02"),
        text("002"),
        text("episode"),
        SqlArg::I64(0),
    ];
    let (plan, path_plan) = match datastore {
        StoreDatastore::Sqlite { .. } => {
            let explain = |sql: &str| format!("EXPLAIN QUERY PLAN {sql}");
            let plan =
                SqlRuntime::fetch_all(datastore.read_exec(), &explain(&catalog), &catalog_binds)
                    .await
                    .unwrap()
                    .iter()
                    .map(|row| row.text("detail").unwrap())
                    .collect::<Vec<_>>()
                    .join("\n");
            let paths = SqlRuntime::fetch_all(datastore.read_exec(), &explain(&path), &path_binds)
                .await
                .unwrap()
                .iter()
                .map(|row| row.text("detail").unwrap())
                .collect::<Vec<_>>()
                .join("\n");
            (plan, paths)
        }
        StoreDatastore::Postgres { pool } => {
            let mut tx = SqlTx::Postgres(pool.begin().await.unwrap());
            SqlRuntime::execute(SqlExec::Tx(&mut tx), "SET LOCAL enable_seqscan = off", &[])
                .await
                .unwrap();
            let plan = SqlRuntime::fetch_all(
                SqlExec::Tx(&mut tx),
                &format!("EXPLAIN {catalog}"),
                &catalog_binds,
            )
            .await
            .unwrap()
            .iter()
            .map(|row| row.text("QUERY PLAN").unwrap())
            .collect::<Vec<_>>()
            .join("\n");
            let paths = SqlRuntime::fetch_all(
                SqlExec::Tx(&mut tx),
                &format!("EXPLAIN {path}"),
                &path_binds,
            )
            .await
            .unwrap()
            .iter()
            .map(|row| row.text("QUERY PLAN").unwrap())
            .collect::<Vec<_>>()
            .join("\n");
            (plan, paths)
        }
    };
    for index in [
        "idx_episodes_title",
        "idx_collections_title",
        "idx_media_files_title",
        "idx_file_episode_map_episode",
    ] {
        assert!(plan.contains(index), "{index}\n{plan}");
    }
    assert!(
        path_plan.contains("file_path") && !path_plan.contains("Seq Scan"),
        "{path_plan}"
    );
    assert!(
        !plan
            .lines()
            .any(|line| line.contains("Seq Scan on media_files")
                || line.contains("SCAN m")
                || line.contains("SCAN l")),
        "{plan}"
    );
}

async fn explain_replay(datastore: &StoreDatastore, batch: &str, version: i64) {
    let postgres = matches!(datastore, StoreDatastore::Postgres { .. });
    let probes = [
        (0, "ps_intake_plan_items_base_coverage"),
        (1, "ps_intake_plan_items_base_destination"),
        (2, "ps_intake_plan_items_destination"),
    ]
    .into_iter()
    .map(|(kind, index)| {
        (
            index,
            replay_hits_sql(kind, postgres).unwrap(),
            vec![text(batch), SqlArg::I64(kind)],
        )
    })
    .chain([(
        "ps_intake_plan_items_replay",
        affected_page_sql(postgres),
        vec![text(batch), SqlArg::I64(version), SqlArg::I64(0)],
    )]);
    let mut pg_tx = match datastore {
        StoreDatastore::Postgres { pool } => {
            let mut tx = SqlTx::Postgres(pool.begin().await.unwrap());
            SqlRuntime::execute(
                SqlExec::Tx(&mut tx),
                "ANALYZE ps_intake_plan_items, ps_intake_replay_keys, ps_intake_items, ps_intake_groups",
                &[],
            )
            .await
            .unwrap();
            Some(tx)
        }
        StoreDatastore::Sqlite { .. } => None,
    };
    for (index, sql, args) in probes {
        let (rows, column) = if let Some(tx) = pg_tx.as_mut() {
            (
                SqlRuntime::fetch_all(SqlExec::Tx(tx), &format!("EXPLAIN {sql}"), &args)
                    .await
                    .unwrap(),
                "QUERY PLAN",
            )
        } else {
            (
                SqlRuntime::fetch_all(
                    datastore.read_exec(),
                    &format!("EXPLAIN QUERY PLAN {sql}"),
                    &args,
                )
                .await
                .unwrap(),
                "detail",
            )
        };
        let plan = rows
            .iter()
            .map(|row| row.text(column).unwrap())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(plan.contains(index), "{index}\n{plan}");
        assert!(
            !plan.contains("Seq Scan on ps_intake_plan_items") && !plan.contains("SCAN d"),
            "{plan}"
        );
        if index == "ps_intake_plan_items_replay" {
            if postgres {
                assert!(plan.contains("ps_intake_items_sequence"), "{plan}");
                assert!(plan.contains("ps_intake_groups_pkey"), "{plan}");
            } else {
                assert!(
                    plan.contains("SEARCH i") && plan.contains("(batch_id=? AND sequence=?)"),
                    "{plan}"
                );
                assert!(
                    plan.contains("SEARCH g") && plan.contains("(batch_id=? AND id=?)"),
                    "{plan}"
                );
            }
        }
    }
}

#[tokio::test]
async fn sqlite_intake_identification_checkpoints_and_catalog_plans() {
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        let harness = Harness::sqlite_with_catalog().await;
        durable_identification(&harness).await;
        replay_destination_conflict(&harness, true).await;
        replay_destination_conflict(&harness, false).await;
        replay_destination_conflict_cannot_make_a_circular_pair(&harness).await;
        replay_episode_reference_invariants(&harness).await;
        replay_keeps_the_reference_across_successive_corrections(&harness).await;
        discovers_up_to_two_hundred_keys_in_one_page(&harness).await;
        unreadable_plans_do_not_block_the_queue(&harness).await;
        explain_catalog(&harness.datastore).await;
    })
    .await
    .expect("SQLite intake fixture finishes");
}

#[tokio::test]
async fn postgres_intake_identification_checkpoints_and_catalog_plans() {
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        let Some(harness) = Harness::postgres_with_catalog("intake_identification").await else {
            return;
        };
        durable_identification(&harness).await;
        replay_destination_conflict(&harness, true).await;
        replay_destination_conflict(&harness, false).await;
        replay_destination_conflict_cannot_make_a_circular_pair(&harness).await;
        replay_episode_reference_invariants(&harness).await;
        replay_keeps_the_reference_across_successive_corrections(&harness).await;
        discovers_up_to_two_hundred_keys_in_one_page(&harness).await;
        unreadable_plans_do_not_block_the_queue(&harness).await;
        explain_catalog(&harness.datastore).await;
        harness.finish().await;
    })
    .await
    .expect("Postgres intake fixture finishes");
}
