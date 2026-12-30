use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use super::super::super::DriveConnectionStore;
use super::super::super::tests::{ReviewClock, ReviewDriveFixture, review_drive};
use super::*;
use crate::media::catalog_sources::tests::{Harness, on_both_engines_with_catalog};
use scryer_application::drive_connections::{
    DriveConnections, ports::DriveRepository, refusal as drive,
};
use scryer_application::intake::InventorySource;
use scryer_application::intake::execution_review::{
    self as review_port, Action, ExecutionReview, Request, Review, Selection, State,
};

const MD5_A: &str = "0123456789abcdef0123456789abcdef";
const MD5_B: &str = "fedcba9876543210fedcba9876543210";
const MD5_C: &str = "cccccccccccccccccccccccccccccccc";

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
            folder_path: None,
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
                mime_type: None,
                version: None,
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
                folder_path: None,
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
                    mime_type: None,
                    version: None,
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
                    item.details.destination.as_mut().unwrap().relative_path =
                        by_name.label.clone();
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
    let failure = if same_bytes {
        refusal::PLAN_FAILED
    } else {
        refusal::PLAN_ROUTE
    };
    resumed.fail(&checkpoint, failure).await.unwrap();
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
    assert_eq!(items[1].decision, expected);
    assert_one_episode_reference(&items, 0, "paged destination conflict");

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
    let evidence: Vec<_> = hashes.iter().map(|&md5| (Some(md5), Some(10))).collect();
    identification_fixture_with_evidence(store, request, &evidence, route_fixture()).await
}

async fn identification_fixture_with_evidence(
    store: &IntakeStore,
    request: &str,
    evidence: &[(Option<&str>, Option<i64>)],
    route: PlanRoute,
) -> String {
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
                folder_path: None,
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
    if !evidence.is_empty() {
        let folder = store.next_folder(&active, now).await.unwrap().unwrap();
        let items = evidence
            .iter()
            .enumerate()
            .map(|(index, &(md5, size_bytes))| {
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
                    size_bytes,
                    md5: md5.map(str::to_owned),
                    mime_type: Some("video/x-matroska".into()),
                    version: Some(7),
                }
            })
            .collect();
        store
            .accept(
                &active,
                &folder,
                InventoryPage {
                    observed: evidence.len(),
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
    IdentificationRepository::start(store, "owner", &batch.id, batch.revision, None, vec![route])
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
    assert_one_episode_reference(&items, 0, "circular-pair");
    assert_eq!(items[1].decision, PlanDecision::AdditionalVersion);
}

async fn identical_points_to_the_retained_version_with_the_same_bytes(harness: &Harness) {
    let request = "identical-points-to-matching-version";
    let items =
        replay_reference_fixture(harness, request, false, &[MD5_A, MD5_A, MD5_B, MD5_B]).await;
    assert_eq!(items.len(), 3);
    assert_eq!(items[0].decision, PlanDecision::NewTitle);
    assert_eq!(items[1].decision, PlanDecision::AdditionalVersion);
    assert_eq!(pair_file(&items[1]), Some("file-1"));
    assert_eq!(items[2].decision, PlanDecision::Identical);
    assert_eq!(items[2].reason, refusal::PLAN_EQUAL_BYTES);
    assert_eq!(pair_file(&items[2]), Some("file-3"));
    assert_plan_invariants(&items, request);
}

fn is_principal(decision: PlanDecision) -> bool {
    matches!(
        decision,
        PlanDecision::NewTitle | PlanDecision::NewSeason | PlanDecision::NewEpisode
    )
}

fn target_identity(item: &PlannedItem) -> (Option<&str>, Option<&str>, Option<u32>, Option<u32>) {
    let title = item.details.title_id.as_deref();
    (
        title,
        title.is_none().then_some(item.group.id.as_str()),
        item.details.season,
        item.details.episode,
    )
}

fn assert_plan_invariants(items: &[PlannedItem], request: &str) {
    let by_id: HashMap<_, _> = items
        .iter()
        .map(|item| (item.file.drive_file_id.as_str(), item))
        .collect();
    let mut principals = HashSet::new();
    let mut fingerprints = HashSet::new();
    for item in items {
        let target = target_identity(item);
        if is_principal(item.decision) {
            assert!(
                principals.insert(target),
                "multiple principals for {request}"
            );
            assert!(
                item.details.pair.is_none(),
                "principal has a pair for {request}"
            );
        }
        if (is_principal(item.decision) || item.decision == PlanDecision::AdditionalVersion)
            && let (Some(md5), Some(size)) = (item.file.md5.as_deref(), item.file.size)
        {
            assert!(
                fingerprints.insert((target, md5.to_ascii_lowercase(), size)),
                "duplicate retained bytes for {request}"
            );
        }
        if matches!(
            item.decision,
            PlanDecision::AdditionalVersion | PlanDecision::Identical
        ) {
            assert!(item.details.pair.is_some(), "missing pair for {request}");
        }
        if let Some(pair) = &item.details.pair
            && pair.media_file_id.is_none()
        {
            let id = pair_file(item).expect("plan pair names an intake file");
            assert_ne!(
                id,
                item.file.drive_file_id.as_str(),
                "self-reference for {request}"
            );
            let reference = by_id[id];
            assert_eq!(
                target_identity(reference),
                target,
                "wrong target for {request}"
            );
            if item.decision == PlanDecision::Identical {
                assert!(
                    is_principal(reference.decision)
                        || reference.decision == PlanDecision::AdditionalVersion,
                    "identical pair must point to a retained file for {request}"
                );
                assert_eq!(
                    compare_bytes(
                        item.file.md5.as_deref(),
                        item.file.size,
                        reference.file.md5.as_deref(),
                        reference.file.size,
                    ),
                    ByteComparison::Identical,
                    "the retained version must have the same bytes for {request}"
                );
            } else if item.decision == PlanDecision::AdditionalVersion {
                assert!(
                    is_principal(reference.decision),
                    "additional version must point to a principal or the catalog for {request}"
                );
            }
        }
    }
}

fn assert_one_episode_reference(items: &[PlannedItem], reference: usize, request: &str) {
    assert_plan_invariants(items, request);
    assert_eq!(
        items
            .iter()
            .filter(|item| is_principal(item.decision))
            .count(),
        1,
        "reference count for {request}"
    );
    assert_eq!(items[reference].decision, PlanDecision::NewTitle);
    let id = items[reference].file.drive_file_id.as_str();
    for item in items
        .iter()
        .filter(|item| item.decision == PlanDecision::AdditionalVersion)
    {
        assert_eq!(pair_file(item), Some(id), "reference for {request}");
    }
}

fn pair_file(item: &PlannedItem) -> Option<&str> {
    item.details.pair.as_ref()?.drive_file_id.as_deref()
}

on_both_engines_with_catalog!(catalog_archive_candidates_match_size_and_episode_set);

async fn catalog_archive_candidates_match_size_and_episode_set(harness: &Harness) {
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        for (title, facet, library) in [
            ("candidate-film", "movie", "movie_default_library"),
            ("candidate-film-cap", "movie", "movie_default_library"),
            ("candidate-show", "series", "series_default_library"),
        ] {
            harness.exec(
                "INSERT INTO titles (id, library_id, root_folder_id, name, facet, created_at)
                 SELECT {}, library_id, id, {}, {}, '2026-01-01T00:00:00Z' FROM library_roots
                 WHERE library_id = {} ORDER BY id LIMIT 1",
                vec![text(title), text(title), text(facet), text(library)],
            ).await;
        }
        for (id, number) in [("e19", "19"), ("e20", "20"), ("e21", "21")] {
            harness.exec(
                "INSERT INTO episodes (id, title_id, episode_type, season_number, episode_number, created_at)
                 VALUES ({}, 'candidate-show', 'standard', '10', {}, '2026-01-01T00:00:00Z')",
                vec![text(id), text(number)],
            ).await;
        }
        for (id, title, size, episodes) in [
            ("show-720", "candidate-show", 10, &["e19"][..]),
            ("show-1080", "candidate-show", 20, &["e19"][..]),
            ("show-1080-copy", "candidate-show", 20, &["e19"][..]),
            ("double", "candidate-show", 20, &["e19", "e20"][..]),
            ("triple", "candidate-show", 20, &["e19", "e20", "e21"][..]),
            ("film-720", "candidate-film", 10, &[][..]),
            ("film-1080", "candidate-film", 20, &[][..]),
            ("film-b", "candidate-film-cap", 40, &[][..]),
            ("film-c", "candidate-film-cap", 40, &[][..]),
            ("film-d", "candidate-film-cap", 40, &[][..]),
            ("film-e", "candidate-film-cap", 40, &[][..]),
            ("film-f", "candidate-film-cap", 40, &[][..]),
        ] {
            harness.exec(
                "INSERT INTO media_files (id, title_id, file_path, size_bytes, created_at)
                 VALUES ({}, {}, {}, {}, '2026-01-01T00:00:00Z')",
                vec![text(id), text(title), text(format!("/synthetic/{id}.mkv")), SqlArg::I64(size)],
            ).await;
            for episode in episodes {
                harness.exec(
                    "INSERT INTO file_episode_map (file_id, episode_id) VALUES ({}, {})",
                    vec![text(id), text(*episode)],
                ).await;
            }
        }
        type Case<'a> = (Option<&'a str>, &'a [&'a str], i64, &'a [&'a str]);
        let cases: &[Case<'_>] = &[
            (Some("e19"), &[], 10, &["show-720"]),
            (Some("e19"), &[], 20, &["show-1080", "show-1080-copy"]),
            (Some("e19"), &[], 30, &[]),
            (Some("e19"), &["e20"], 20, &["double"]),
            (Some("e19"), &["e21"], 20, &[]),
            (None, &[], 20, &["film-1080"]),
            (None, &[], 40, &["film-b", "film-c", "film-d", "film-e"]),
        ];
        let targets: Vec<_> = cases.iter().enumerate().map(|(i, (episode, extra, size, _))| {
            CatalogTarget {
                sequence: i as i64 + 1,
                title_id: match (episode, size) {
                    (Some(_), _) => "candidate-show",
                    (None, 40) => "candidate-film-cap",
                    (None, _) => "candidate-film",
                }.into(),
                season: episode.map(|_| 10),
                episode_id: episode.map(str::to_owned),
                size: Some(*size),
                additional_episode_ids: extra.iter().map(|id| (*id).to_owned()).collect(),
            }
        }).collect();
        let store = IntakeStore::new(harness.datastore.clone());
        let facts = store.catalog_targets(&targets).await.unwrap();
        assert_eq!(facts.len(), cases.len());
        for fact in facts {
            assert!(fact.multiple_files);
            assert!(fact.pair.is_none(), "an archive candidate must never become a publication pair");
            let expected = cases[(fact.sequence - 1) as usize].3;
            let ids: Vec<_> = fact.archive_pairs.iter().flat_map(|archive| &archive.pairs)
                .map(|pair| pair.media_file_id.as_deref().unwrap())
                .collect();
            assert_eq!(ids, expected);
        }
    }).await.expect("catalog candidate fixture finishes");
}

async fn catalog_versions_deduplicate_retained_bytes(harness: &Harness, facet: MediaFacet) {
    let movie = facet == MediaFacet::Movie;
    let title = if movie { "owned-movie" } else { "owned-series" };
    let library = scryer_domain::default_library_id_for_facet(&facet);
    harness
        .exec(
            "INSERT INTO titles (id, library_id, root_folder_id, name, facet, created_at)
             SELECT {}, library_id, id, {}, {}, '2026-01-01T00:00:00Z' FROM library_roots
             WHERE library_id = {} ORDER BY id LIMIT 1",
            vec![
                text(title),
                text(title),
                text(facet.as_str()),
                text(library),
            ],
        )
        .await;
    for season in if movie { 1..=1 } else { 1..=2 } {
        let id = format!("{title}-{season}");
        harness.exec(
            "INSERT INTO media_files (id, title_id, file_path, size_bytes, scan_status, created_at)
             VALUES ({}, {}, {}, 100, 'scanned', '2026-01-01T00:00:00Z')",
            vec![text(&id), text(title), text(format!("/synthetic/{id}.mkv"))],
        ).await;
        if !movie {
            harness.exec(
                "INSERT INTO episodes (id, title_id, episode_type, season_number, episode_number, created_at)
                 VALUES ({}, {}, 'standard', {}, '1', '2026-01-01T00:00:00Z')",
                vec![text(&id), text(title), text(season.to_string())],
            ).await;
            harness
                .exec(
                    "INSERT INTO file_episode_map (file_id, episode_id) VALUES ({}, {})",
                    vec![text(&id), text(&id)],
                )
                .await;
        }
    }
    let store = IntakeStore::new(harness.datastore.clone());
    let mut route = route_fixture();
    if movie {
        route.selection.kind = IntakeKind::Movie;
    }
    let batch = identification_fixture_with_evidence(
        &store,
        title,
        &[
            (Some(MD5_A), Some(10)),
            (Some(MD5_A), Some(10)),
            (Some(MD5_A), Some(10)),
            (Some(MD5_A), Some(10)),
            (None, Some(100)),
            (Some(MD5_A), None),
            (Some(MD5_A), Some(11)),
            (Some(MD5_A), Some(11)),
        ],
        route.clone(),
    )
    .await;
    let work = IdentificationRepository::work(&store, &[])
        .await
        .unwrap()
        .unwrap();
    let files = store.observed(&work).await.unwrap();
    let targets: Vec<_> = files
        .iter()
        .map(|file| {
            let season = if file.sequence == 4 { 2 } else { 1 };
            CatalogTarget {
                sequence: file.sequence,
                title_id: title.into(),
                season: (!movie).then_some(season),
                episode_id: (!movie).then(|| format!("{title}-{season}")),
                size: file.size,
                additional_episode_ids: Vec::new(),
            }
        })
        .collect();
    let facts: HashMap<_, _> = store
        .catalog_targets(&targets)
        .await
        .unwrap()
        .into_iter()
        .map(|fact| (fact.sequence, fact))
        .collect();
    let group = |id, sequence| PlanGroup {
        title_id: Some(title.into()),
        ..collision_group(id, sequence)
    };
    let (first, rest) = (group("first", 1), group("rest", 2));
    let rows: Vec<_> = files
        .into_iter()
        .zip(targets)
        .map(|(file, target)| {
            let group = if file.sequence == 1 { &first } else { &rest };
            let mut item = candidate(file, group.clone());
            item.details.title_id = Some(target.title_id);
            item.details.season = target.season;
            item.details.episode = (!movie).then_some(1);
            item.details.episode_id = target.episode_id;
            item.details.destination.as_mut().unwrap().name = item.file.name.clone();
            item.coverage_key = Some(format!("{title}/{:?}", item.details.season));
            item.catalog_pair = Some(facts[&item.file.sequence].pair.clone().unwrap());
            item
        })
        .collect();

    store.save(&work, rows[..1].to_vec()).await.unwrap();
    let next = IdentificationRepository::work(&store, &[])
        .await
        .unwrap()
        .unwrap();
    assert_eq!(next.cursor, 1);
    store.fail(&next, refusal::PLAN_FAILED).await.unwrap();
    let restarted = IntakeStore::new(harness.datastore.clone());
    restarted
        .resume("owner", &batch, next.version)
        .await
        .unwrap();
    restarted.save(&next, rows[1..].to_vec()).await.unwrap();
    let end = IdentificationRepository::work(&restarted, &[])
        .await
        .unwrap()
        .unwrap();
    restarted.save(&end, vec![]).await.unwrap();

    let read = |first_group| {
        let group = if first_group { &first.id } else { &rest.id };
        IdentificationRepository::items(&restarted, &batch, group, 0, 8)
    };
    let mut items = read(true).await.unwrap();
    items.extend(read(false).await.unwrap());
    assert_eq!(items.len(), rows.len());
    assert_eq!(items[0].decision, PlanDecision::AdditionalVersion);
    assert_eq!(
        items[0]
            .details
            .pair
            .as_ref()
            .unwrap()
            .media_file_id
            .as_deref(),
        rows[0].catalog_pair.as_ref().map(|pair| pair.id.as_str())
    );
    for copy in &items[1..=2] {
        assert_eq!(copy.decision, PlanDecision::Identical);
        assert_eq!(pair_file(copy), Some("file-1"));
        assert_eq!(copy.reason, refusal::PLAN_EQUAL_BYTES);
        assert!(copy.details.destination.is_none());
    }
    assert_eq!(
        items[3].decision,
        if movie {
            PlanDecision::Identical
        } else {
            PlanDecision::AdditionalVersion
        }
    );
    // Without a checksum or a size nothing proves these are another version.
    for unproven in &items[4..=5] {
        assert_eq!(unproven.decision, PlanDecision::Keep);
        assert_eq!(unproven.reason, refusal::EVIDENCE_MISSING);
    }
    assert_eq!(items[6].decision, PlanDecision::AdditionalVersion);
    assert_eq!(items[7].decision, PlanDecision::Identical);
    assert_eq!(pair_file(&items[7]), Some("file-7"));
    assert_plan_invariants(&items, title);

    if movie {
        correct_as_kept(&restarted, &batch, &first).await;
    } else {
        restarted
            .resolve(
                "owner",
                &batch,
                &first.id,
                first.version,
                GroupResolution {
                    season: Some(2),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let work = IdentificationRepository::work(&restarted, &[])
            .await
            .unwrap()
            .unwrap();
        let mut moved = rows[0].clone();
        moved.details.season = rows[3].details.season;
        moved.details.episode_id = rows[3].details.episode_id.clone();
        moved.coverage_key = rows[3].coverage_key.clone();
        moved.catalog_pair = rows[3].catalog_pair.clone();
        restarted.save(&work, vec![moved]).await.unwrap();
        let end = IdentificationRepository::work(&restarted, &[])
            .await
            .unwrap()
            .unwrap();
        restarted.save(&end, vec![]).await.unwrap();
    }
    finish_replay(&restarted).await;
    let mut replayed = read(true).await.unwrap();
    replayed.extend(read(false).await.unwrap());
    if movie {
        assert_eq!(replayed[0].decision, PlanDecision::Keep);
    } else {
        assert_eq!(replayed[0].decision, PlanDecision::Identical);
        assert_eq!(pair_file(&replayed[0]), Some("file-4"));
    }
    assert_eq!(replayed[1].decision, PlanDecision::AdditionalVersion);
    assert_eq!(replayed[2].decision, PlanDecision::Identical);
    assert_eq!(pair_file(&replayed[2]), Some("file-2"));
    assert_plan_invariants(&replayed, title);

    let status = restarted.status("owner", &batch).await.unwrap().unwrap();
    let inventory = restarted.batch("owner", &batch, Utc::now()).await.unwrap();
    IdentificationRepository::start(
        &restarted,
        "owner",
        &batch,
        inventory.revision,
        Some(status.version),
        vec![route],
    )
    .await
    .unwrap();
    let mut reset = false;
    while let Some(work) = IdentificationRepository::work(&restarted, &[])
        .await
        .unwrap()
    {
        if work.phase == PlanPhase::Reset {
            reset = true;
            restarted.reset_page(&work).await.unwrap();
        } else {
            assert_eq!(work.phase, PlanPhase::Classify);
            let page = if work.cursor == 0 {
                rows.clone()
            } else {
                vec![]
            };
            restarted.save(&work, page).await.unwrap();
        }
    }
    assert!(reset);
    let mut rebuilt = read(true).await.unwrap();
    rebuilt.extend(read(false).await.unwrap());
    assert_eq!(rebuilt.len(), items.len());
    for (before, after) in items.iter().zip(&rebuilt) {
        assert_eq!(after.decision, before.decision);
        assert_eq!(pair_file(after), pair_file(before));
    }
    assert_plan_invariants(&rebuilt, title);
}

async fn correction_deduplicates_after_catalog_pair_changes(harness: &Harness, remove_pair: bool) {
    let request = if remove_pair {
        "pair-removed"
    } else {
        "pair-added"
    };
    let library = scryer_domain::default_library_id_for_facet(&MediaFacet::Series);
    harness
        .exec(
            "INSERT INTO titles (id, library_id, root_folder_id, name, facet, created_at)
             SELECT {}, library_id, id, {}, 'series', '2026-01-01T00:00:00Z' FROM library_roots
             WHERE library_id = {} ORDER BY id LIMIT 1",
            vec![text(request), text(request), text(library)],
        )
        .await;
    harness
        .exec(
            "INSERT INTO episodes (id, title_id, episode_type, season_number, episode_number, created_at)
             VALUES ({}, {}, 'standard', '1', '1', '2026-01-01T00:00:00Z')",
            vec![text(request), text(request)],
        )
        .await;
    let catalog_file = format!("{request}-catalog");
    harness
        .exec(
            "INSERT INTO media_files (id, title_id, file_path, size_bytes, scan_status, created_at)
             VALUES ({}, {}, {}, 100, 'scanned', '2026-01-01T00:00:00Z')",
            vec![
                text(&catalog_file),
                text(request),
                text(format!("/synthetic/{catalog_file}.mkv")),
            ],
        )
        .await;
    let attach = || {
        harness.exec(
            "INSERT INTO file_episode_map (file_id, episode_id) VALUES ({}, {})",
            vec![text(&catalog_file), text(request)],
        )
    };
    if remove_pair {
        assert_eq!(attach().await, 1);
    }

    // Fill one replay page with the established group. The corrected copies
    // then look up the retained version from the preceding page.
    let mut evidence = vec![(Some(MD5_A), Some(10)); BLOCK as usize + 1];
    if remove_pair {
        evidence[0].0 = Some(MD5_B);
        evidence.push((Some("1123456789abcdef0123456789abcdef"), Some(10)));
    } else {
        // The legacy MD5-only key must not match a file with a different size.
        evidence.push((Some(MD5_A), Some(11)));
    }
    let store = IntakeStore::new(harness.datastore.clone());
    let batch =
        identification_fixture_with_evidence(&store, request, &evidence, route_fixture()).await;
    let next_work = || async {
        IdentificationRepository::work(&store, &[])
            .await
            .unwrap()
            .unwrap()
    };
    let established = PlanGroup {
        title_id: Some(request.into()),
        ..collision_group("established", 1)
    };
    let corrected = collision_group("corrected", BLOCK + 1);
    let make_item = |file: ObservedFile, group: &PlanGroup| {
        let mut item = candidate(file, group.clone());
        item.details.destination.as_mut().unwrap().name = item.file.name.clone();
        item
    };
    let target = CatalogTarget {
        sequence: 1,
        title_id: request.into(),
        season: Some(1),
        episode_id: Some(request.into()),
        size: None,
        additional_episode_ids: Vec::new(),
    };
    let assign_target = |mut item: PlannedItem, pair: Option<CatalogPair>| {
        item.details.title_id = Some(target.title_id.clone());
        item.details.episode_id = target.episode_id.clone();
        item.coverage_key = Some(request.into());
        item.catalog_pair = pair;
        item
    };

    let before = store
        .catalog_targets(std::slice::from_ref(&target))
        .await
        .unwrap()
        .remove(0);
    assert_eq!(before.pair.is_some(), remove_pair);
    for group in [&established, &corrected] {
        let work = next_work().await;
        let rows = store
            .observed(&work)
            .await
            .unwrap()
            .into_iter()
            .map(|file| {
                let item = make_item(file, group);
                if group.id == established.id {
                    assign_target(item, before.pair.clone())
                } else {
                    item
                }
            })
            .collect();
        store.save(&work, rows).await.unwrap();
    }
    store.save(&next_work().await, vec![]).await.unwrap();

    if remove_pair {
        assert_eq!(
            harness
                .exec(
                    "DELETE FROM file_episode_map WHERE file_id = {} AND episode_id = {}",
                    vec![text(&catalog_file), text(request)],
                )
                .await,
            1
        );
    } else {
        assert_eq!(attach().await, 1);
    }
    let after = store
        .catalog_targets(std::slice::from_ref(&target))
        .await
        .unwrap()
        .remove(0);
    assert_eq!(after.pair.is_some(), !remove_pair);
    store
        .resolve(
            "owner",
            &batch,
            &corrected.id,
            corrected.version,
            GroupResolution {
                title_id: Some(request.into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let work = next_work().await;
    let rows = store
        .observed(&work)
        .await
        .unwrap()
        .into_iter()
        .map(|file| assign_target(make_item(file, &corrected), after.pair.clone()))
        .collect();
    store.save(&work, rows).await.unwrap();
    store.save(&next_work().await, vec![]).await.unwrap();
    finish_replay(&store).await;

    let mut retained = IdentificationRepository::items(&store, &batch, &established.id, 0, 2)
        .await
        .unwrap();
    let changed = IdentificationRepository::items(&store, &batch, &corrected.id, 0, 2)
        .await
        .unwrap();
    assert_eq!(changed.len(), 2);
    assert_eq!(changed[0].decision, PlanDecision::Identical, "{request}");
    assert_eq!(changed[0].reason, refusal::PLAN_EQUAL_BYTES);
    assert!(
        changed[0]
            .details
            .pair
            .as_ref()
            .unwrap()
            .media_file_id
            .is_none()
    );
    assert_eq!(
        pair_file(&changed[0]),
        Some(if remove_pair { "file-2" } else { "file-1" })
    );
    if remove_pair {
        assert_eq!(retained[0].decision, PlanDecision::AdditionalVersion);
        assert_eq!(retained[1].decision, PlanDecision::AdditionalVersion);
    } else {
        assert_eq!(retained[0].decision, PlanDecision::NewEpisode);
    }
    assert_eq!(changed[1].decision, PlanDecision::AdditionalVersion);
    assert_eq!(
        changed[1]
            .details
            .pair
            .as_ref()
            .unwrap()
            .media_file_id
            .as_deref(),
        Some(catalog_file.as_str())
    );
    retained.extend(changed);
    assert_plan_invariants(&retained, request);
}

async fn classify_destination_fixture(
    store: &IntakeStore,
    batch: &str,
    files: &[(&PlanGroup, &str, Option<&str>)],
) {
    let work = IdentificationRepository::work(store, &[])
        .await
        .unwrap()
        .unwrap();
    assert_eq!(work.batch_id, batch);
    let observed = store.observed(&work).await.unwrap();
    assert_eq!(observed.len(), files.len());
    let rows = observed
        .into_iter()
        .zip(files)
        .map(|(file, &(group, destination, alternative))| {
            let mut item = candidate(file, group.clone());
            let dest = item.details.destination.as_mut().unwrap();
            dest.name = destination.into();
            item.alternative = alternative.map(|name| PlanDestination {
                name: name.into(),
                ..dest.clone()
            });
            item
        })
        .collect();
    store.save(&work, rows).await.unwrap();
    let last = IdentificationRepository::work(store, &[])
        .await
        .unwrap()
        .unwrap();
    store.save(&last, vec![]).await.unwrap();
}

fn collision_group(id: &str, sequence: i64) -> PlanGroup {
    PlanGroup {
        id: id.into(),
        sequence,
        label: "Shared folder".into(),
        title_id: None,
        version: 1,
    }
}

async fn destination_replay_deduplicates_kept_bytes(harness: &Harness) {
    let store = IntakeStore::new(harness.datastore.clone());
    let request = "destination-duplicate";
    let batch = identification_fixture(&store, request, &[MD5_A, MD5_A, MD5_B, MD5_A]).await;
    let c = collision_group("c", 1);
    let d = collision_group("d", 2);
    classify_destination_fixture(
        &store,
        &batch,
        &[
            (&c, "P.mkv", None),
            (&d, "P.mkv", None),
            (&d, "Q.mkv", None),
            (&d, "P.mkv", Some("D4.mkv")),
        ],
    )
    .await;
    let before = IdentificationRepository::items(&store, &batch, &d.id, 0, 3)
        .await
        .unwrap();
    assert_eq!(before[0].decision, PlanDecision::Keep);
    assert_eq!(before[0].reason, refusal::PLAN_DESTINATION_CONFLICT);
    assert_eq!(before[1].decision, PlanDecision::NewEpisode);
    assert_eq!(before[2].decision, PlanDecision::AdditionalVersion);
    assert_eq!(pair_file(&before[2]), Some("file-3"));
    assert_eq!(
        before[2].details.destination.as_ref().unwrap().name,
        "D4.mkv"
    );

    correct_as_kept(&store, &batch, &c).await;
    finish_replay(&store).await;
    let after = IdentificationRepository::items(&store, &batch, &d.id, 0, 3)
        .await
        .unwrap();
    assert_plan_invariants(&after, request);
    assert_eq!(after[0].decision, PlanDecision::NewEpisode);
    assert_eq!(after[1].decision, PlanDecision::AdditionalVersion);
    assert_eq!(after[2].decision, PlanDecision::Identical);
    assert_eq!(pair_file(&after[2]), Some("file-2"));
}

async fn destination_replay_repoints_identical_items_off_both_destinations(harness: &Harness) {
    let store = IntakeStore::new(harness.datastore.clone());
    let request = "destination-indirect-pair";
    let batch = identification_fixture(&store, request, &[MD5_A, MD5_A, MD5_A, MD5_A, MD5_B]).await;
    let c = collision_group("c", 1);
    let d = collision_group("d", 2);
    classify_destination_fixture(
        &store,
        &batch,
        &[
            (&c, "P.mkv", None),
            (&d, "P.mkv", None),
            (&d, "Q.mkv", None),
            (&d, "R.mkv", None),
            (&c, "Q.mkv", None),
        ],
    )
    .await;
    let before = IdentificationRepository::items(&store, &batch, &d.id, 0, 3)
        .await
        .unwrap();
    assert_eq!(before[0].decision, PlanDecision::Keep);
    assert_eq!(before[0].reason, refusal::PLAN_DESTINATION_CONFLICT);
    assert_eq!(before[1].decision, PlanDecision::NewEpisode);
    assert_eq!(before[2].decision, PlanDecision::Identical);
    assert_eq!(pair_file(&before[2]), Some("file-3"));
    assert_eq!(
        IdentificationRepository::items(&store, &batch, &c.id, 1, 1)
            .await
            .unwrap()[0]
            .reason,
        refusal::PLAN_DESTINATION_CONFLICT
    );

    correct_as_kept(&store, &batch, &c).await;
    finish_replay(&store).await;
    let after = IdentificationRepository::items(&store, &batch, &d.id, 0, 3)
        .await
        .unwrap();
    assert_plan_invariants(&after, request);
    assert_eq!(after[0].decision, PlanDecision::NewEpisode);
    assert_eq!(after[1].decision, PlanDecision::Identical);
    assert_eq!(after[2].decision, PlanDecision::Identical);
    assert_eq!(pair_file(&after[2]), Some("file-2"));
}

async fn destination_replay_small_combinations(harness: &Harness) {
    let store = IntakeStore::new(harness.datastore.clone());
    let c = collision_group("c", 1);
    let d = collision_group("d", 2);
    let e = collision_group("e", 5);
    // 64 plans: four destination layouts, eight hash patterns for D, and two
    // correction orders. Each plan is checked twice, once per correction.
    for (layout, destinations) in [
        ["P.mkv", "P.mkv", "Q.mkv", "P.mkv", "Q.mkv"],
        ["P.mkv", "P.mkv", "P.mkv", "P.mkv", "Q.mkv"],
        ["P.mkv", "Q.mkv", "R.mkv", "P.mkv", "R.mkv"],
        ["P.mkv", "Q.mkv", "P.mkv", "R.mkv", "R.mkv"],
    ]
    .into_iter()
    .enumerate()
    {
        for mask in 0..8 {
            let hash = |bit| if mask & (1 << bit) == 0 { MD5_A } else { MD5_B };
            let hashes = [MD5_A, hash(0), hash(1), hash(2), MD5_B];
            for (order, corrections) in [[&c, &e], [&e, &c]].into_iter().enumerate() {
                let request = format!("destinations-{layout}-{mask}-{order}");
                let batch = identification_fixture(&store, &request, &hashes).await;
                let [p1, p2, p3, p4, p5] = destinations;
                classify_destination_fixture(
                    &store,
                    &batch,
                    &[
                        (&c, p1, None),
                        (&d, p2, Some("Alternate 2.mkv")),
                        (&d, p3, Some("Alternate 3.mkv")),
                        (&d, p4, Some("Alternate 4.mkv")),
                        (&e, p5, None),
                    ],
                )
                .await;
                for (round, group) in corrections.into_iter().enumerate() {
                    let current = store
                        .groups(&batch, group.sequence - 1, 1)
                        .await
                        .unwrap()
                        .remove(0);
                    assert_eq!(current.id, group.id);
                    correct_as_kept(&store, &batch, &current).await;
                    finish_replay(&store).await;
                    let mut items = Vec::new();
                    for group in [&c, &d, &e] {
                        items.extend(
                            IdentificationRepository::items(&store, &batch, &group.id, 0, 3)
                                .await
                                .unwrap(),
                        );
                    }
                    assert_eq!(items.len(), 5);
                    assert_plan_invariants(&items, &format!("{request}, correction {round}"));
                }
            }
        }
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
            assert_one_episode_reference(&items, 0, &request);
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
        assert_plan_invariants(&items, "successive corrections");
        assert_eq!(items[0].decision, PlanDecision::NewEpisode);
        assert_eq!(items[1].decision, PlanDecision::AdditionalVersion);
        assert_eq!(pair_file(&items[1]), Some("file-2"));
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
    let archive_binds = [
        SqlArg::I64(1),
        text("movie"),
        text(""),
        SqlArg::I64(10),
        text("[]"),
        SqlArg::I64(2),
        text("series"),
        text("episode"),
        SqlArg::I64(10),
        text(r#"["episode"]"#),
    ];
    let (plan, path_plan, archive_plan) = match datastore {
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
            let archive = SqlRuntime::fetch_all(
                datastore.read_exec(),
                &explain(&archive_catalog_sql(false, 2)),
                &archive_binds,
            )
            .await
            .unwrap()
            .iter()
            .map(|row| row.text("detail").unwrap())
            .collect::<Vec<_>>()
            .join("\n");
            assert!(
                archive.contains(
                    "SEARCH f USING COVERING INDEX idx_media_files_title_path_size (title_id=?)"
                ),
                "{archive}"
            );
            assert!(
                archive
                    .lines()
                    .any(|line| line.contains("SEARCH l ") && line.contains("(episode_id=?)")),
                "{archive}"
            );
            assert!(
                archive.contains("(file_id=? AND episode_id=?)"),
                "{archive}"
            );
            (plan, paths, archive)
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
            let archive = SqlRuntime::fetch_all(
                SqlExec::Tx(&mut tx),
                &format!("EXPLAIN {}", archive_catalog_sql(true, 2)),
                &archive_binds,
            )
            .await
            .unwrap()
            .iter()
            .map(|row| row.text("QUERY PLAN").unwrap())
            .collect::<Vec<_>>()
            .join("\n");
            for (index_prefix, bound_column) in [
                ("idx_media_files_title", "title_id"),
                ("idx_file_episode_map_episode", "episode_id"),
            ] {
                assert!(archive.contains(index_prefix), "{archive}");
                assert!(
                    archive.lines().any(|line| line.contains("Index Cond:")
                        && line.matches(bound_column).count() >= 2),
                    "{archive}"
                );
            }
            assert!(archive.contains("file_episode_map_pkey"), "{archive}");
            (plan, paths, archive)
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
    assert!(
        !archive_plan
            .lines()
            .any(|line| line.contains("Seq Scan on media_files")
                || line.contains("Seq Scan on file_episode_map")
                || line.contains("SCAN l")),
        "{archive_plan}"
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
        // The fixture's items and groups fit in one block, where reading the
        // whole table is the cheaper choice. Rule it out to see whether the
        // indexes serve the page.
        if index == "ps_intake_plan_items_replay"
            && let Some(tx) = pg_tx.as_mut()
        {
            SqlRuntime::execute(SqlExec::Tx(tx), "SET LOCAL enable_seqscan = off", &[])
                .await
                .unwrap();
        }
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
    // Without statistics, and for a full page of keys, each key is looked up:
    // none of these may start from the items of the batch.
    if let Some(tx) = pg_tx.as_mut() {
        SqlRuntime::execute(SqlExec::Tx(tx), "SET LOCAL enable_seqscan = off", &[])
            .await
            .unwrap();
    }
    let page = BLOCK as usize;
    let mut coverage_keys: Vec<_> = (0..page)
        .flat_map(|key| [text(format!("key-{key}")), SqlArg::OptText(None)])
        .collect();
    coverage_keys.extend([text(batch), text(batch), text(batch), SqlArg::I64(1)]);
    let mut fingerprint_keys: Vec<_> = (0..page)
        .flat_map(|key| {
            [
                text(format!("key-{key}")),
                text(MD5_A),
                text(format!("key-{key}")),
                text(format!("{MD5_A}:10")),
            ]
        })
        .collect();
    fingerprint_keys.extend([text(batch), text(batch), SqlArg::I64(1)]);
    let mut paths: Vec<_> = (0..page).map(|path| text(format!("path-{path}"))).collect();
    paths.extend([text(batch), text(batch), text(batch)]);
    for (index, sql, args) in [
        (
            "ps_intake_plan_items_coverage",
            earlier_coverage_sql(postgres, page, false),
            coverage_keys,
        ),
        (
            "ps_intake_plan_items_fingerprint",
            earlier_coverage_sql(postgres, page * 2, true),
            fingerprint_keys,
        ),
        (
            "ps_intake_items_plan_path",
            catalog_observations_sql(postgres, page),
            paths,
        ),
    ] {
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
        if postgres {
            assert!(
                plan.contains("ps_intake_items_sequence") && !plan.contains("Seq Scan on ps_"),
                "{plan}"
            );
        } else {
            assert!(
                plan.contains("SEARCH i ") && plan.contains("(batch_id=? AND sequence=?)"),
                "{plan}"
            );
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
        identical_points_to_the_retained_version_with_the_same_bytes(&harness).await;
        correction_deduplicates_after_catalog_pair_changes(&harness, true).await;
        correction_deduplicates_after_catalog_pair_changes(&harness, false).await;
        catalog_versions_deduplicate_retained_bytes(&harness, MediaFacet::Series).await;
        catalog_versions_deduplicate_retained_bytes(&harness, MediaFacet::Movie).await;
        replay_keeps_the_reference_across_successive_corrections(&harness).await;
        destination_replay_deduplicates_kept_bytes(&harness).await;
        destination_replay_repoints_identical_items_off_both_destinations(&harness).await;
        destination_replay_small_combinations(&harness).await;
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
        identical_points_to_the_retained_version_with_the_same_bytes(&harness).await;
        correction_deduplicates_after_catalog_pair_changes(&harness, true).await;
        correction_deduplicates_after_catalog_pair_changes(&harness, false).await;
        catalog_versions_deduplicate_retained_bytes(&harness, MediaFacet::Series).await;
        catalog_versions_deduplicate_retained_bytes(&harness, MediaFacet::Movie).await;
        replay_keeps_the_reference_across_successive_corrections(&harness).await;
        destination_replay_deduplicates_kept_bytes(&harness).await;
        destination_replay_repoints_identical_items_off_both_destinations(&harness).await;
        discovers_up_to_two_hundred_keys_in_one_page(&harness).await;
        unreadable_plans_do_not_block_the_queue(&harness).await;
        explain_catalog(&harness.datastore).await;
        harness.finish().await;
    })
    .await
    .expect("Postgres intake fixture finishes");
}

async fn execution_review_plan(
    store: &IntakeStore,
    fixture: &str,
    files: &[&str],
    same_group: bool,
    destination_drive: &str,
) -> String {
    let mut route = route_fixture();
    route.selection.drive_id = destination_drive.into();
    let evidence: Vec<_> = files.iter().map(|&md5| (Some(md5), Some(10))).collect();
    let id = identification_fixture_with_evidence(store, fixture, &evidence, route).await;
    let work = IdentificationRepository::work(store, &[])
        .await
        .unwrap()
        .unwrap();
    assert_eq!(work.batch_id, id);
    let items = store
        .observed(&work)
        .await
        .unwrap()
        .into_iter()
        .map(|file| {
            let sequence = if same_group { 1 } else { file.sequence };
            let group = PlanGroup {
                id: format!("group-{sequence}"),
                sequence,
                label: format!("Folder {sequence}"),
                title_id: None,
                version: 1,
            };
            let mut item = candidate(file, group);
            item.details.destination.as_mut().unwrap().drive_id = destination_drive.into();
            item.details.title = Some("Fixture Show".into());
            item.coverage_key = Some("fixture-show:s01e01".into());
            item
        })
        .collect();
    store.save(&work, items).await.unwrap();
    if !files.is_empty() {
        let work = IdentificationRepository::work(store, &[])
            .await
            .unwrap()
            .unwrap();
        store.save(&work, vec![]).await.unwrap();
    }
    id
}

struct ExecutionReviewFixture {
    store: Arc<IntakeStore>,
    worker: ExecutionReview,
    drive: DriveConnections,
    accounts: Arc<DriveConnectionStore>,
    gateway: Arc<ReviewDriveFixture>,
    clock: Arc<ReviewClock>,
}

impl ExecutionReviewFixture {
    async fn new(harness: &Harness) -> Self {
        Self::with_drive_files(harness, false, |_| {}).await
    }

    async fn with_drive_files(
        harness: &Harness,
        published: bool,
        customize: impl FnOnce(&mut Vec<scryer_google_drive::DriveItem>),
    ) -> Self {
        let store = Arc::new(IntakeStore::new(harness.datastore.clone()));
        let worker = ExecutionReview::new(store.clone());
        let remote = |id: &str, parent: &str, name: &str, folder: bool| {
            serde_json::from_value(serde_json::json!({
                "id": id, "parents": if parent.is_empty() { vec![] } else { vec![parent] },
                "name": name, "driveId": "drive",
                "mimeType": if folder { "application/vnd.google-apps.folder" } else { "video/x-matroska" },
                "version": "7", "size": "10", "md5Checksum": MD5_A
            })).unwrap()
        };
        let mut files = vec![
            remote("drive", "", "Shared", true),
            remote("drive-root", "drive", "Downloads", true),
            remote("entry", "drive-root", "Incoming", true),
            remote("file-1", "entry", "Fixture 1.mkv", false),
            remote("file-2", "entry", "Fixture 2.mkv", false),
            remote("file-3", "entry", "Fixture 3.mkv", false),
            remote("file-4", "entry", "Fixture 4.mkv", false),
        ];
        if published {
            files.extend([
                remote("published", "drive", "Published", true),
                remote("show", "published", "Fixture Show (2020) [tmdbid-42]", true),
                remote("season", "show", "Season 01", true),
                remote("catalog-copy", "season", "Episode.mkv", false),
                remote("catalog-neighbor", "season", "Neighbor.mkv", false),
            ]);
        }
        customize(&mut files);
        let gateway = Arc::new(ReviewDriveFixture {
            files,
            next_error: Mutex::new(None),
            outage: Default::default(),
            reads: Default::default(),
            writer_builds: Default::default(),
        });
        let clock = Arc::new(ReviewClock(Mutex::new(Utc::now())));
        let (drive, accounts) =
            review_drive(harness.datastore.clone(), gateway.clone(), clock.clone()).await;
        Self {
            store,
            worker,
            drive,
            accounts,
            gateway,
            clock,
        }
    }

    fn set_time(&self, now: DateTime<Utc>) {
        *self.clock.0.lock().unwrap() = now;
    }

    async fn start(&self, batch: &str, name: &str, now: DateTime<Utc>) -> Review {
        let inventory = self.store.batch("owner", batch, now).await.unwrap();
        review_port::ReviewRepository::start(
            &*self.store,
            Request {
                owner: "owner".into(),
                batch: batch.into(),
                request_id: name.into(),
                inventory_revision: inventory.revision,
                plan_version: 1,
            },
            now,
        )
        .await
        .unwrap()
    }
}

async fn execution_review_repairs(harness: &Harness) {
    let ExecutionReviewFixture {
        store,
        worker,
        drive,
        accounts,
        gateway: fixture,
        clock,
    } = ExecutionReviewFixture::new(harness).await;
    let request = |batch: String, name: &str, inventory_revision| Request {
        owner: "owner".into(),
        batch,
        request_id: name.into(),
        inventory_revision,
        plan_version: 1,
    };
    let review_at = |now| {
        *clock.0.lock().unwrap() = now;
    };

    for (fixture_name, same_group) in [("same-group", true), ("different-groups", false)] {
        let batch =
            execution_review_plan(&store, fixture_name, &[MD5_A, MD5_A], same_group, "drive").await;
        let now = Utc::now();
        review_at(now);
        let inventory = store.batch("owner", &batch, now).await.unwrap();
        let review = review_port::ReviewRepository::start(
            &*store,
            request(batch.clone(), fixture_name, inventory.revision),
            now,
        )
        .await
        .unwrap();
        let group = if same_group { "group-1" } else { "group-2" };
        let planned = IdentificationRepository::items(&*store, &batch, group, 0, 2)
            .await
            .unwrap();
        assert_eq!(planned.last().unwrap().decision, PlanDecision::Identical);
        assert_eq!(
            planned
                .last()
                .unwrap()
                .details
                .pair
                .as_ref()
                .unwrap()
                .drive_file_id
                .as_deref(),
            Some("file-1")
        );

        if fixture_name == "same-group" {
            *fixture.next_error.lock().unwrap() = Some(("file-2", drive::RATE_LIMITED));
            assert!(worker.step(&drive).await.unwrap());
            let pending = review_port::ReviewRepository::get(&*store, "owner", &review.id, now)
                .await
                .unwrap();
            assert_eq!(pending.cursor, 1);
            assert_eq!(pending.attempts, 0);
            assert_eq!(pending.review.state, State::Building);
            assert_eq!(pending.review.reason.as_deref(), Some(drive::RATE_LIMITED));
            assert!(
                review_port::ReviewRepository::next_due(&*store, now)
                    .await
                    .unwrap()
                    .unwrap()
                    > now
            );
            let independent =
                execution_review_plan(&store, "review-independent", &[], true, "drive").await;
            let version = store
                .batch("owner", &independent, now)
                .await
                .unwrap()
                .revision;
            let other = review_port::ReviewRepository::start(
                &*store,
                request(independent, "independent", version),
                now,
            )
            .await
            .unwrap();
            assert!(worker.step(&drive).await.unwrap());
            assert_eq!(
                review_port::ReviewRepository::get(&*store, "owner", &other.id, now)
                    .await
                    .unwrap()
                    .review
                    .state,
                State::Ready
            );
            assert!(!worker.step(&drive).await.unwrap());
            review_at(now + chrono::Duration::seconds(10));
        }
        assert!(worker.step(&drive).await.unwrap());
        // READY is another checkpoint. Its clock governs the new expiry.
        let ready_at = now + chrono::Duration::minutes(1);
        review_at(ready_at);
        while worker.step(&drive).await.unwrap() {}
        let ready = review_port::ReviewRepository::get(&*store, "owner", &review.id, ready_at)
            .await
            .unwrap()
            .review;
        assert_eq!(ready.state, State::Ready);
        assert_eq!(ready.reason, None);
        assert_eq!(
            ready.expires_at.timestamp_millis(),
            (ready_at + PREVIEW_TTL).timestamp_millis()
        );
        let groups = review_port::ReviewRepository::groups(&*store, &review.id, 0, 10)
            .await
            .unwrap();
        assert_eq!(
            groups
                .iter()
                .filter(|g| g.eligible)
                .map(|g| g.id.as_str())
                .collect::<Vec<_>>(),
            [group]
        );
        let archived = review_port::ReviewRepository::items(&*store, &review.id, group, 0, 10)
            .await
            .unwrap()
            .into_iter()
            .find(|row| row.action == Action::ArchiveIdentical)
            .unwrap();
        assert_eq!(archived.reason, None);
        assert_eq!(
            archived.snapshot.survivor.unwrap().parent_id.as_deref(),
            Some("entry")
        );
        let replacement = review_port::ReviewRepository::start(
            &*store,
            request(batch, &format!("{fixture_name}-new"), inventory.revision),
            ready_at,
        )
        .await
        .unwrap();
        assert_ne!(replacement.id, review.id);
        assert_eq!(
            review_port::ReviewRepository::get(&*store, "owner", &review.id, ready_at)
                .await
                .unwrap_err()
                .validation_reason(),
            Some(refusal::EXEC_REVIEW_NOT_FOUND)
        );
        assert!(
            review_port::ReviewRepository::prune_chunk(&*store, ready_at)
                .await
                .unwrap()
        );
        assert!(
            !InventoryRepository::prune_chunk(&*store, ready_at)
                .await
                .unwrap()
        );
        while review_port::ReviewRepository::prune_chunk(&*store, ready_at)
            .await
            .unwrap()
        {}
        assert!(worker.step(&drive).await.unwrap());
        assert!(worker.step(&drive).await.unwrap());
    }

    let corrupt_batch = execution_review_plan(&store, "review-corrupt", &[], true, "drive").await;
    let healthy_batch =
        execution_review_plan(&store, "review-healthy", &[MD5_A], true, "drive").await;
    let now = Utc::now();
    review_at(now + chrono::Duration::seconds(2));
    let mut jobs = vec![];
    for (index, (batch, name)) in [(corrupt_batch, "corrupt"), (healthy_batch, "healthy")]
        .into_iter()
        .enumerate()
    {
        let inventory = store.batch("owner", &batch, now).await.unwrap();
        let job = review_port::ReviewRepository::start(
            &*store,
            request(batch, name, inventory.revision),
            now + chrono::Duration::seconds(index as i64),
        )
        .await
        .unwrap();
        jobs.push(job);
    }
    SqlRuntime::execute_write(
        &harness.datastore,
        "corrupt_review_fixture",
        "UPDATE ps_intake_exec_reviews SET context = '[' WHERE id = {}",
        vec![text(&jobs[0].id)],
    )
    .await
    .unwrap();
    let pre_reads = fixture.reads.load(Ordering::SeqCst);
    assert!(worker.step(&drive).await.unwrap());
    let ready_at = now + chrono::Duration::seconds(2);
    let failed = review_port::ReviewRepository::get(&*store, "owner", &jobs[0].id, ready_at)
        .await
        .unwrap()
        .review;
    assert_eq!(failed.state, State::Failed);
    assert_eq!(failed.reason.as_deref(), Some(refusal::EXEC_REVIEW_FAILED));
    assert!(worker.step(&drive).await.unwrap()); // no IDENTICAL
    assert!(worker.step(&drive).await.unwrap()); // ready
    assert_eq!(fixture.reads.load(Ordering::SeqCst), pre_reads);

    let roots = accounts.list_roots().await.unwrap();
    accounts
        .set_primary("other-account", 1, roots.clone(), ready_at)
        .await
        .unwrap();
    let changed = review_port::ReviewRepository::get(&*store, "owner", &jobs[1].id, ready_at)
        .await
        .unwrap()
        .review;
    assert_eq!(changed.state, State::Stale);
    assert_eq!(
        review_port::ReviewRepository::select(
            &*store,
            "owner",
            &jobs[1].id,
            1,
            Selection::AllEligible,
            true,
            ready_at
        )
        .await
        .unwrap_err()
        .validation_reason(),
        Some(refusal::EXEC_REVIEW_STALE)
    );
    accounts
        .set_primary("catalogue-account", 1, roots, ready_at)
        .await
        .unwrap();
    assert_eq!(
        review_port::ReviewRepository::get(&*store, "owner", &jobs[1].id, ready_at)
            .await
            .unwrap()
            .review
            .state,
        State::Stale
    );
    let job = review_port::ReviewRepository::start(
        &*store,
        request(
            jobs[1].batch.clone(),
            "oauth-revoked",
            jobs[1].inventory_revision,
        ),
        ready_at,
    )
    .await
    .unwrap();
    assert!(worker.step(&drive).await.unwrap()); // cursor advances without reading Drive
    accounts
        .record_test("catalogue-account", 1, ready_at, Some(drive::OAUTH_REVOKED))
        .await
        .unwrap();
    assert!(!worker.step(&drive).await.unwrap()); // the revocation already removed it from the queue
    assert_eq!(
        review_port::ReviewRepository::get(&*store, "owner", &job.id, ready_at)
            .await
            .unwrap()
            .review
            .state,
        State::Stale
    );
    assert_eq!(fixture.reads.load(Ordering::SeqCst), pre_reads);
    accounts
        .record_test("catalogue-account", 1, ready_at, None)
        .await
        .unwrap();

    for (name, change) in [
        (
            "credential-replaced",
            "UPDATE ps_drive_accounts SET credential_revision = 2 WHERE id = 'catalogue-account'",
        ),
        (
            "primary-removed",
            "DELETE FROM ps_drive_accounts WHERE id = 'catalogue-account'",
        ),
    ] {
        let fresh = review_port::ReviewRepository::start(
            &*store,
            request(jobs[1].batch.clone(), name, jobs[1].inventory_revision),
            ready_at,
        )
        .await
        .unwrap();
        assert!(worker.step(&drive).await.unwrap());
        SqlRuntime::execute_write(
            &harness.datastore,
            "change_review_binding_fixture",
            change,
            vec![],
        )
        .await
        .unwrap();
        assert!(worker.step(&drive).await.unwrap());
        let stale = review_port::ReviewRepository::get(&*store, "owner", &fresh.id, ready_at)
            .await
            .unwrap();
        assert_eq!(stale.review.state, State::Stale);
        if name == "credential-replaced" {
            SqlRuntime::execute_write(
                &harness.datastore, "restore_review_binding_fixture",
                "UPDATE ps_drive_accounts SET credential_revision = 1 WHERE id = 'catalogue-account'", vec![],
            ).await.unwrap();
        }
    }
    assert_eq!(fixture.reads.load(Ordering::SeqCst), pre_reads);
}

#[tokio::test]
async fn sqlite_intake_execution_review_repairs() {
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        let harness = Harness::sqlite_with_catalog().await;
        execution_review_repairs(&harness).await;
    })
    .await
    .expect("SQLite execution review fixture finishes");
}

#[tokio::test]
async fn postgres_intake_execution_review_repairs() {
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        let Some(harness) = Harness::postgres_with_catalog("intake_execution_review").await else {
            return;
        };
        execution_review_repairs(&harness).await;
        harness.finish().await;
    })
    .await
    .expect("PostgreSQL execution review fixture finishes");
}

on_both_engines_with_catalog!(
    execution_review_archives_a_copy_of_a_published_catalog_file,
    execution_review_resolves_only_identical_archive_collisions,
    execution_review_archives_with_a_cross_drive_publication,
    execution_review_persists_prefix_and_limits_item_attempts,
    execution_review_renews_both_deadlines_until_ready,
    execution_review_fails_on_drive_authentication,
);

async fn execution_review_resolves_only_identical_archive_collisions(harness: &Harness) {
    use review_port::{Checkpoint, Item, Proof, ReviewRepository, Snapshot};
    use scryer_application::intake::execution::{Approval, Mode, Repository, RunState};

    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        let fixture = ExecutionReviewFixture::new(harness).await;
        let store = &*fixture.store;
        let batch =
            execution_review_plan(store, "archive-collision-plan", &[], true, "drive").await;
        let now = Utc::now();
        fixture.set_time(now);

        for (
            case,
            second_name,
            second_md5,
            second_size,
            second_group,
            second_action,
            kept,
            selected_count,
        ) in [
            (
                "same-name",
                "ep01.mkv",
                MD5_A,
                10,
                "group-1",
                Action::ArchiveIdentical,
                true,
                1,
            ),
            (
                "different-names",
                "ep01-copy.mkv",
                MD5_A,
                10,
                "group-1",
                Action::ArchiveIdentical,
                false,
                2,
            ),
            (
                "another-group",
                "ep01.mkv",
                MD5_A,
                10,
                "group-2",
                Action::ArchiveIdentical,
                true,
                1,
            ),
            (
                "different-md5",
                "ep01.mkv",
                MD5_B,
                10,
                "group-1",
                Action::ArchiveIdentical,
                false,
                0,
            ),
            (
                "different-size",
                "ep01.mkv",
                MD5_A,
                11,
                "group-1",
                Action::ArchiveIdentical,
                false,
                0,
            ),
            (
                "publish",
                "ep01.mkv",
                MD5_A,
                10,
                "group-1",
                Action::Publish,
                false,
                0,
            ),
            (
                "three-identical",
                "ep01.mkv",
                MD5_A,
                10,
                "group-1",
                Action::ArchiveIdentical,
                true,
                1,
            ),
            (
                "two-identical-one-different",
                "ep01.mkv",
                MD5_A,
                10,
                "group-1",
                Action::ArchiveIdentical,
                false,
                0,
            ),
        ] {
            let review = fixture.start(&batch, case, now).await;
            let third = match case {
                "three-identical" => Some(MD5_A),
                "two-identical-one-different" => Some(MD5_B),
                _ => None,
            };
            let page_row =
                |sequence, group: &str, subdir: &str, name: &str, md5: &str, size, action| {
                    let destination =
                        format!("Downloads/Descartados/Fixture Show/Season 01/{name}");
                    let before = Proof {
                        id: format!("file-{sequence}"),
                        name: name.into(),
                        path: format!("{subdir}/{name}"),
                        parent_id: Some(subdir.into()),
                        mime_type: Some("video/x-matroska".into()),
                        version: Some("7".into()),
                        md5: Some(md5.into()),
                        size: Some(size),
                    };
                    let survivor = Proof {
                        id: "catalog-copy".into(),
                        name: "Episode.mkv".into(),
                        path: "Published/Fixture Show/Season 01/Episode.mkv".into(),
                        parent_id: Some("published-season".into()),
                        ..before.clone()
                    };
                    let snapshot = Snapshot {
                        format: 1,
                        before,
                        destination_path: Some(destination.clone()),
                        destination_anchor_id: Some("drive".into()),
                        proposed: None,
                        folders: Vec::new(),
                        survivor: Some(survivor),
                        proposed_survivor: None,
                    };
                    (
                        collision_group(group, if group == "group-1" { 1 } else { 2 }),
                        Item {
                            sequence,
                            action,
                            snapshot,
                            reason: None,
                        },
                        Some(destination),
                    )
                };
            // Each path arrives on a separate checkpoint.
            let mut pages = vec![
                vec![page_row(
                    1,
                    "group-1",
                    "A",
                    "ep01.mkv",
                    MD5_A,
                    10,
                    Action::ArchiveIdentical,
                )],
                vec![page_row(
                    2,
                    second_group,
                    "B",
                    second_name,
                    second_md5,
                    second_size,
                    second_action,
                )],
            ];
            if let Some(md5) = third {
                pages.push(vec![page_row(
                    3,
                    "group-1",
                    "C",
                    "ep01.mkv",
                    md5,
                    10,
                    Action::ArchiveIdentical,
                )]);
            }
            pages.push(vec![]);
            for items in pages {
                let pending = ReviewRepository::get(store, "owner", &review.id, now)
                    .await
                    .unwrap();
                ReviewRepository::save(
                    store,
                    pending,
                    Checkpoint::Progress { items, retry: None },
                    now,
                )
                .await
                .unwrap();
            }
            let groups = ReviewRepository::groups(store, &review.id, 0, 10)
                .await
                .unwrap();
            assert_eq!(groups[0].eligible, selected_count > 0, "{case}");
            if second_group != "group-1" {
                assert!(!groups[1].eligible, "{case}");
            }
            let first = ReviewRepository::items(store, &review.id, "group-1", 0, 1)
                .await
                .unwrap()
                .remove(0);
            let second = ReviewRepository::items(store, &review.id, second_group, 1, 1)
                .await
                .unwrap()
                .remove(0);
            assert_eq!(first.snapshot.before.path, "A/ep01.mkv", "{case}");
            assert_eq!(second.sequence, 2, "{case}");
            assert_eq!(first.action, Action::ArchiveIdentical, "{case}");
            let conflict = Some(refusal::PLAN_DESTINATION_CONFLICT);
            assert_eq!(
                first.reason.as_deref(),
                if selected_count == 0 { conflict } else { None },
                "{case}"
            );
            assert_eq!(
                second.action,
                if kept { Action::Keep } else { second_action },
                "{case}"
            );
            assert_eq!(
                second.reason.as_deref(),
                if kept || selected_count == 0 {
                    conflict
                } else {
                    None
                },
                "{case}"
            );
            if third.is_some() {
                let row = ReviewRepository::items(store, &review.id, "group-1", 2, 1)
                    .await
                    .unwrap()
                    .remove(0);
                assert_eq!(row.sequence, 3, "{case}");
                assert_eq!(
                    row.action,
                    if kept {
                        Action::Keep
                    } else {
                        Action::ArchiveIdentical
                    },
                    "{case}"
                );
                assert_eq!(row.reason.as_deref(), conflict, "{case}");
            }
            let publish = i64::from(second_action == Action::Publish);
            let keep = i64::from(kept) * (1 + i64::from(third.is_some()));
            let count = 2 + i64::from(third.is_some());
            assert_eq!(
                ReviewRepository::counts(store, &review.id).await.unwrap(),
                [
                    (Action::Keep, keep),
                    (Action::ArchiveIdentical, count - keep - publish),
                    (Action::Publish, publish)
                ],
                "{case}"
            );
            let selected = ReviewRepository::select(
                store,
                "owner",
                &review.id,
                1,
                Selection::AllEligible,
                true,
                now,
            )
            .await
            .unwrap();
            let totals = ReviewRepository::selection_totals(
                store,
                &review.id,
                selected.selection_version,
                true,
                false,
            )
            .await
            .unwrap()
            .unwrap();
            assert_eq!(totals.file_count, selected_count, "{case}");
            assert_eq!(totals.total_bytes, Some(selected_count * 10), "{case}");
            if selected_count > 0 {
                let approval = Approval {
                    preview_id: review.id,
                    expected_plan_version: 1,
                    expected_selection_version: selected.selection_version,
                    mode: Mode::Selected,
                    request_id: format!("archive-collision-{case}"),
                };
                let run = store
                    .seal("owner", &approval, &["library".into()], now)
                    .await
                    .unwrap();
                let run = store.copy_page("owner", &run.id, now).await.unwrap();
                assert_eq!(run.state, RunState::Approved, "{case}");
                let effects = store.effects(&run.id, None, 0, 10).await.unwrap();
                let files: Vec<_> = effects
                    .iter()
                    .map(|effect| effect.intent.snapshot.before.id.as_str())
                    .collect();
                let expected = &["file-1", "file-2"][..selected_count as usize];
                assert_eq!(files, expected, "{case}");
            }
        }
    })
    .await
    .expect("archive collision reviews finish");
}

async fn execution_review_archives_a_copy_of_a_published_catalog_file(harness: &Harness) {
    use scryer_application::intake::archive_scope::{
        ArchiveRepository, LibraryDriveProof, ProvenFolder,
    };
    use scryer_application::intake::execution::{Approval, Mode, Repository, RunState};
    use scryer_application::intake::execution_review::ReviewRepository;

    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        let fixture = ExecutionReviewFixture::with_drive_files(harness, true, |files| {
            files.iter_mut().find(|file| file.id == "catalog-neighbor").unwrap().md5 = Some(MD5_B.into());
            files.iter_mut().find(|file| file.id == "file-2").unwrap().md5 = Some(MD5_B.into());
            files.iter_mut().find(|file| file.id == "file-3").unwrap().md5 = Some(MD5_C.into());
            files.iter_mut().find(|file| file.id == "file-4").unwrap().size = Some(20);
            let mut large = files.iter().find(|file| file.id == "catalog-copy").unwrap().clone();
            large.id = "catalog-large".into();
            large.name = "Large.mkv".into();
            large.size = Some(20);
            let mut double = large.clone();
            double.id = "catalog-double".into();
            double.name = "Double.mkv".into();
            double.size = Some(30);
            files.push(large);
            files.push(double);
            let mut entry = files.iter().find(|file| file.id == "file-4").unwrap().clone();
            entry.id = "file-5".into();
            entry.name = "Fixture 5.mkv".into();
            entry.size = Some(30);
            files.push(entry);

            for (id, parent, name) in [
                ("discard", "drive-root", "Descartados"),
                ("discard-show", "discard", "Fixture Show (2020) [tmdbid-42]"),
                ("discard-season", "discard-show", "Season 01"),
            ] {
                let mut directory = files[0].clone();
                directory.id = id.into();
                directory.name = name.into();
                directory.parents = vec![parent.into()];
                files.push(directory);
            }
        }).await;
        let store = &*fixture.store;
        let library = "series_default_library";
        let root = "catalog-review-root";
        let title = "published-show";
        let folder = "/fixtures/review/Fixture Show (2020) [tmdbid-42]";
        let path = format!("{folder}/Season 01/Episode.mkv");
        let at = *fixture.clock.0.lock().unwrap();
        harness.exec(
            "INSERT INTO library_roots (id, library_id, path, normalized_path, is_default, created_at, updated_at)
             VALUES ({}, {}, '/fixtures/review', '/fixtures/review', {}, {}, {})",
            vec![text(root), text(library), SqlArg::Bool(false), store.time(at), store.time(at)],
        ).await;
        harness.exec(
            "INSERT INTO titles (id, library_id, root_folder_id, name, facet, folder_path, created_at)
             VALUES ({}, {}, {}, 'Fixture Show', 'series', {}, '2026-01-01T00:00:00Z')",
            vec![text(title), text(library), text(root), text(folder)],
        ).await;
        harness.exec(
            "INSERT INTO media_files (id, title_id, file_path, size_bytes, created_at)
             VALUES ('catalog-first', {}, {}, 10, '2026-01-01T00:00:00Z')",
            vec![text(title), text(&path)],
        ).await;

        let mut route = route_fixture();
        route.selection.library_id = library.into();
        route.selection.root_id = root.into();
        route.root_path = "/fixtures/review".into();
        route.drive_folder_id = "published".into();
        let batch = identification_fixture_with_evidence(store, "published-copy", &[(Some(MD5_A), Some(10))], route.clone()).await;
        let work = IdentificationRepository::work(store, &[]).await.unwrap().unwrap();
        let file = store.observed(&work).await.unwrap().remove(0);
        let mut planned = candidate(file, PlanGroup {
            title_id: Some(title.into()),
            ..collision_group("published-group", 1)
        });
        let dest = planned.details.destination.as_mut().unwrap();
        dest.library_id = library.into();
        dest.root_id = root.into();
        dest.drive_folder_id = "published".into();
        planned.details.title = Some("Fixture Show".into());
        planned.catalog_pair = Some(CatalogPair { id: "catalog-first".into(), path: path.clone(), size: Some(10) });
        IdentificationRepository::save(store, &work, vec![planned]).await.unwrap();
        let work = IdentificationRepository::work(store, &[]).await.unwrap().unwrap();
        IdentificationRepository::save(store, &work, vec![]).await.unwrap();
        let planned = IdentificationRepository::items(store, &batch, "published-group", 0, 10).await.unwrap();
        assert_eq!(planned[0].decision, PlanDecision::Keep);
        assert_eq!(planned[0].reason, refusal::EVIDENCE_MISSING);

        let now = Utc::now();
        fixture.set_time(now);
        let connected = store.archive_drive("drive").await.unwrap();
        for other in store.binding_page(&connected, "", 100).await.unwrap() {
            if other.root_id != root {
                store.save_library_drive_binding(connected.clone(), other, LibraryDriveProof::OutsideDrive).await.unwrap();
            }
        }
        let mut ancestry = blake3::Hasher::new();
        for part in ["published", "Published", "drive", "Shared"] {
            ancestry.update(&(part.len() as u64).to_le_bytes());
            ancestry.update(part.as_bytes());
        }
        let ancestry = ancestry.finalize().to_hex().to_string();
        let binding = |sparse_count: Option<i64>| LibraryDriveProof::Folder(ProvenFolder {
            id: "published".into(),
            ancestry: ancestry.clone(),
            sparse_count,
            matched_sample_count: sparse_count.is_none().then_some(2),
        });
        for (name, proof, expected_reason) in [
            ("missing", None, Some(refusal::EXEC_ROOT_BINDING_REQUIRED)),
            ("protection-only", Some(binding(Some(1))), Some(refusal::EXEC_ROOT_BINDING_REQUIRED)),
            ("expired", None, Some(refusal::EXEC_ROOT_BINDING_REQUIRED)),
            ("outside", Some(LibraryDriveProof::OutsideDrive), Some(refusal::EXEC_CROSS_DRIVE)),
            ("folder", Some(binding(None)), None),
        ] {
            if name == "expired" {
                harness.exec(
                    "INSERT INTO media_files (id, title_id, file_path, size_bytes, created_at)
                     VALUES ('catalog-neighbor', {}, {}, 10, '2026-01-01T00:00:00Z')",
                    vec![text(title), text(format!("{folder}/Season 01/Neighbor.mkv"))],
                ).await;
                assert!(!store.library_drive_binding(&connected, root).await.unwrap().verified);
            }
            if let Some(proof) = proof {
                let current = store.library_drive_binding(&connected, root).await.unwrap();
                store.save_library_drive_binding(connected.clone(), current, proof).await.unwrap();
            }
            let review = fixture.start(&batch, name, now).await;
            assert!(fixture.worker.step(&fixture.drive).await.unwrap());
            assert!(fixture.worker.step(&fixture.drive).await.unwrap());
            let groups = ReviewRepository::groups(store, &review.id, 0, 10).await.unwrap();
            let group = &groups[0];
            let rows = ReviewRepository::items(store, &review.id, &group.id, 0, 10).await.unwrap();
            let row = &rows[0];
            assert_eq!(row.reason.as_deref(), expected_reason, "{name}");
            assert_eq!(group.eligible, expected_reason.is_none(), "{name}");
            if expected_reason.is_some() {
                assert_eq!(row.action, Action::Keep, "{name}");
                continue;
            }
            assert_eq!(row.action, Action::ArchiveIdentical);
            assert_eq!(ReviewRepository::counts(store, &review.id).await.unwrap(),
                [(Action::Keep, 0), (Action::ArchiveIdentical, 1), (Action::Publish, 0)]);
            let survivor = row.snapshot.survivor.as_ref().unwrap();
            assert_eq!(survivor.id, "catalog-copy");
            assert_eq!(survivor.version.as_deref(), Some("7"));
            assert_eq!(row.snapshot.destination_path.as_deref(), Some("Downloads/Descartados/Fixture Show (2020) [tmdbid-42]/Season 01/Fixture 1.mkv"));
            let selected = ReviewRepository::select(store, "owner", &review.id, 1, Selection::AllEligible, true, now).await.unwrap();
            let totals = ReviewRepository::selection_totals(store, &review.id, selected.selection_version, true, true).await.unwrap().unwrap();
            assert_eq!(totals.file_count, 1);
            let approval = Approval {
                preview_id: review.id,
                expected_plan_version: 1,
                expected_selection_version: selected.selection_version,
                mode: Mode::Selected,
                request_id: "catalog-duplicate-approval".into(),
            };
            let run = store.seal("owner", &approval, &[library.into()], now).await.unwrap();
            let run = store.copy_page("owner", &run.id, now).await.unwrap();
            assert_eq!(run.state, RunState::Approved);
            let effects = store.effects(&run.id, None, 0, 10).await.unwrap();
            let file_effect = effects.iter().find(|row| !row.intent.create_folder).unwrap();
            assert_eq!(file_effect.intent.snapshot.before.id, "file-1");
            assert_eq!(file_effect.intent.snapshot.survivor.as_ref().unwrap().id, "catalog-copy");
        }
        // The legacy plan above uses just its saved ExistingPair. A new plan
        // keeps the same publication decisions and can try every eligible version.
        harness.exec(
            "INSERT INTO episodes (id, title_id, episode_type, season_number, episode_number, created_at)
             VALUES ('published-ep', {}, 'standard', '1', '1', '2026-01-01T00:00:00Z'),
                    ('published-ep2', {}, 'standard', '1', '2', '2026-01-01T00:00:00Z')",
            vec![text(title), text(title)],
        ).await;
        harness.exec(
            "INSERT INTO media_files (id, title_id, file_path, size_bytes, created_at)
             VALUES ('catalog-large', {}, {}, 20, '2026-01-01T00:00:00Z'),
                    ('catalog-double', {}, {}, 30, '2026-01-01T00:00:00Z')",
            vec![
                text(title), text(format!("{folder}/Season 01/Large.mkv")),
                text(title), text(format!("{folder}/Season 01/Double.mkv")),
            ],
        ).await;
        harness.exec(
            "INSERT INTO file_episode_map (file_id, episode_id)
             SELECT id, 'published-ep' FROM media_files WHERE title_id = {}",
            vec![text(title)],
        ).await;
        harness.exec(
            "INSERT INTO file_episode_map (file_id, episode_id) VALUES ('catalog-double', 'published-ep2')",
            vec![],
        ).await;
        let current = store.library_drive_binding(&connected, root).await.unwrap();
        store.save_library_drive_binding(connected, current, binding(None)).await.unwrap();

        let evidence = [
            (Some(MD5_A), Some(10)),
            (Some(MD5_B), Some(10)),
            (Some(MD5_C), Some(10)),
            (Some(MD5_A), Some(20)),
            (Some(MD5_A), Some(30)),
        ];
        let batch = identification_fixture_with_evidence(store, "published-versions", &evidence, route.clone()).await;
        let work = IdentificationRepository::work(store, &[]).await.unwrap().unwrap();
        let files = store.observed(&work).await.unwrap();
        let targets: Vec<_> = files.iter().map(|file| CatalogTarget {
            sequence: file.sequence,
            title_id: title.into(),
            season: Some(1),
            episode_id: Some("published-ep".into()),
            size: file.size,
            additional_episode_ids: if file.sequence == 5 {
                vec!["published-ep2".into()]
            } else {
                Vec::new()
            },
        }).collect();
        let mut facts: HashMap<_, _> = store.catalog_targets(&targets).await.unwrap()
            .into_iter().map(|facts| (facts.sequence, facts)).collect();
        let archive = facts[&1].archive_pairs.clone();
        let plans = files.into_iter().map(|file| {
            let sequence = file.sequence;
            let facts = facts.remove(&sequence).unwrap();
            assert!(facts.multiple_files);
            assert!(facts.pair.is_none());
            let group = PlanGroup {
                title_id: Some(title.into()),
                ..collision_group(&format!("versions-{sequence}"), sequence)
            };
            let mut plan = candidate(file, group);
            plan.details.title = Some("Fixture Show".into());
            plan.keep_for_catalog_archive(facts.archive_pairs)
        }).collect();
        IdentificationRepository::save(store, &work, plans).await.unwrap();
        let work = IdentificationRepository::work(store, &[]).await.unwrap().unwrap();
        IdentificationRepository::save(store, &work, vec![]).await.unwrap();

        for sequence in 1..=5 {
            let group = format!("versions-{sequence}");
            let rows = IdentificationRepository::items(store, &batch, &group, 0, 10).await.unwrap();
            assert_eq!(rows[0].decision, PlanDecision::Keep);
            assert_eq!(rows[0].reason, refusal::EVIDENCE_MISSING);
            assert!(rows[0].details.destination.is_none());
            let first = rows[0].details.pair.as_ref().unwrap();
            assert_eq!(first.media_file_id.as_deref(), Some(match sequence {
                4 => "catalog-large",
                5 => "catalog-double",
                _ => "catalog-first",
            }));
        }

        let review = fixture.start(&batch, "versions", now).await;
        while ReviewRepository::get(store, "owner", &review.id, now)
            .await.unwrap().review.state == State::Building
        {
            assert!(fixture.worker.step(&fixture.drive).await.unwrap());
        }
        assert_eq!(ReviewRepository::get(store, "owner", &review.id, now)
            .await.unwrap().review.state, State::Ready);
        for (sequence, expected) in [
            (1, Some("catalog-copy")),
            (2, Some("catalog-neighbor")),
            (3, None),
            (4, Some("catalog-large")),
            (5, Some("catalog-double")),
        ] {
            let group = format!("versions-{sequence}");
            let rows = ReviewRepository::items(store, &review.id, &group, 0, 10).await.unwrap();
            let row = &rows[0];
            assert_eq!(row.snapshot.survivor.as_ref().map(|proof| proof.id.as_str()), expected);
            assert!(row.snapshot.proposed.is_none());
            if expected.is_some() {
                assert_eq!(row.action, Action::ArchiveIdentical);
                assert_eq!(row.reason, None);
            } else {
                assert_eq!(row.action, Action::Keep);
                assert_eq!(row.reason.as_deref(), Some(refusal::PLAN_DIFFERENT_BYTES));
            }
        }
        let selected = ReviewRepository::select(
            store, "owner", &review.id, 1, Selection::Groups(vec!["versions-2".into()]), true, now,
        ).await.unwrap();
        harness.exec(
            "INSERT INTO ps_drive_write_access
                 (account_id, revision, credential_revision, enabled_by, enabled_at)
             VALUES ('catalogue-account', 1, 1, 'owner', {})
             ON CONFLICT (account_id) DO NOTHING",
            vec![store.time(now)],
        ).await;
        let run = store.seal("owner", &Approval {
            preview_id: review.id,
            expected_plan_version: 1,
            expected_selection_version: selected.selection_version,
            mode: Mode::Selected,
            request_id: "catalog-versions-approval".into(),
        }, &[library.into()], now).await.unwrap();
        let run = store.copy_page("owner", &run.id, now).await.unwrap();
        assert_eq!(run.state, RunState::Approved);
        archive_and_undo_version(store, run, library, now).await;

        harness.exec(
            "DELETE FROM file_episode_map WHERE file_id = 'catalog-double' AND episode_id = 'published-ep2'",
            vec![],
        ).await;
        let review = fixture.start(&batch, "changed-coverage", now).await;
        assert!(fixture.worker.step(&fixture.drive).await.unwrap());
        assert!(fixture.worker.step(&fixture.drive).await.unwrap());
        let rows = ReviewRepository::items(store, &review.id, "versions-5", 0, 10).await.unwrap();
        assert_eq!(rows[0].action, Action::Keep);
        assert_eq!(rows[0].reason.as_deref(), Some(refusal::EXEC_CATALOG_SURVIVOR_UNPROVED));
        assert!(rows[0].snapshot.survivor.is_none());

        assert_archive_pair_does_not_change_publication(store, route, archive).await;
        assert_eq!(fixture.gateway.writer_builds.load(Ordering::SeqCst), 0);
    }).await.expect("catalog survivor review finishes");
}

async fn assert_archive_pair_does_not_change_publication(
    store: &IntakeStore,
    route: PlanRoute,
    archive: Option<CatalogArchivePairs>,
) {
    assert!(archive.is_some());
    for (case, archive) in [("without-pair", None), ("with-pair", archive)] {
        let evidence = [
            (Some(MD5_A), Some(10)),
            (Some(MD5_A), Some(11)),
            (Some(MD5_A), Some(12)),
            (Some(MD5_B), Some(11)),
        ];
        let batch =
            identification_fixture_with_evidence(store, case, &evidence, route.clone()).await;
        let work = IdentificationRepository::work(store, &[])
            .await
            .unwrap()
            .unwrap();
        let group = collision_group(case, 1);
        let plans = store
            .observed(&work)
            .await
            .unwrap()
            .into_iter()
            .map(|file| {
                let mut plan = candidate(file, group.clone());
                let dest = plan.details.destination.as_mut().unwrap();
                dest.library_id = route.selection.library_id.clone();
                dest.root_id = route.selection.root_id.clone();
                dest.drive_id = route.selection.drive_id.clone();
                dest.drive_folder_id = route.drive_folder_id.clone();
                plan.alternative = Some(PlanDestination {
                    name: "Additional.mkv".into(),
                    ..dest.clone()
                });
                if plan.file.sequence == 1 {
                    plan.keep_for_catalog_archive(archive.clone())
                } else {
                    plan
                }
            })
            .collect();
        store.save(&work, plans).await.unwrap();
        let work = IdentificationRepository::work(store, &[])
            .await
            .unwrap()
            .unwrap();
        store.save(&work, vec![]).await.unwrap();
        let rows = IdentificationRepository::items(store, &batch, case, 0, 10)
            .await
            .unwrap();
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[0].decision, PlanDecision::Keep);
        assert_eq!(rows[0].reason, refusal::EVIDENCE_MISSING);
        assert_eq!(rows[0].details.pair.is_some(), archive.is_some());
        assert_eq!(rows[1].decision, PlanDecision::NewEpisode);
        assert_eq!(
            rows[1].details.destination.as_ref().unwrap().name,
            "Episode 01.mkv"
        );
        assert_eq!(rows[2].decision, PlanDecision::Keep);
        assert_eq!(rows[2].reason, refusal::PLAN_EVIDENCE_CONFLICT);
        assert_eq!(rows[3].decision, PlanDecision::AdditionalVersion);
        assert_eq!(
            rows[3].details.destination.as_ref().unwrap().name,
            "Additional.mkv"
        );
    }
}

async fn archive_and_undo_version(
    store: &IntakeStore,
    run: scryer_application::intake::execution::Run,
    library: &str,
    now: DateTime<Utc>,
) {
    use scryer_application::intake::execution::{
        Command, Control, EffectState, Repository, RunState,
        undo::{UndoRequest, UndoScope},
        worker::{Change, Next, Receipt},
    };
    // The repository fixture supplies successful Drive receipts at the
    // dispatch boundary, as in the restart/undo journal tests.
    let libraries = [library.into()];
    store
        .control(
            "owner",
            &libraries,
            &Control {
                id: run.id.clone(),
                expected_version: run.version,
                command: Command::Start {
                    request_id: "archive-selected-version".into(),
                },
            },
            now,
        )
        .await
        .unwrap();

    let mut undo = None;
    for inverse in [false, true] {
        let pending = store.next_dispatch(now).await.unwrap().unwrap();
        assert_eq!(pending.effects.len(), 1);
        let effect = &pending.effects[0];
        assert!(!effect.intent.create_folder);
        assert_eq!(effect.intent.snapshot.before.id, "file-2");
        let mut after = if inverse {
            let origin = effect.intent.undo_destination.clone().unwrap();
            assert_eq!(origin.parent_id.as_deref(), Some("entry"));
            assert_eq!(origin.path, "Fixture 2.mkv");
            origin
        } else {
            assert_eq!(
                effect.intent.snapshot.survivor.as_ref().unwrap().id,
                "catalog-neighbor"
            );
            let mut moved = effect.intent.snapshot.before.clone();
            moved.parent_id = Some("discard-season".into());
            moved.path = effect.intent.snapshot.destination_path.clone().unwrap();
            moved
        };
        let (parent_name, parent_parent_id, version) = if inverse {
            ("Incoming", "drive-root", "9")
        } else {
            ("Season 01", "discard-show", "8")
        };
        after.version = Some(version.into());
        assert!(
            store
                .checkpoint(&pending, pending.effects.first(), Change::Prepare)
                .await
                .unwrap()
        );
        let prepared = store.next_dispatch(now).await.unwrap().unwrap();
        let mut receipt = Receipt {
            attempt: 1,
            progress: Default::default(),
            armed_at: now,
            parent_id: after.parent_id.clone().unwrap(),
            parent_name: parent_name.into(),
            parent_parent_id: Some(parent_parent_id.into()),
            earlier_uncertain: false,
            after: None,
            folder_id: None,
        };
        assert!(
            store
                .checkpoint(
                    &prepared,
                    prepared.effects.first(),
                    Change::Arm(receipt.clone())
                )
                .await
                .unwrap()
        );
        let armed = store.next_dispatch(now).await.unwrap().unwrap();
        receipt.after = Some(after);
        assert!(
            store
                .checkpoint(
                    &armed,
                    armed.effects.first(),
                    Change::Record {
                        state: EffectState::DriveConfirmed,
                        reason: None,
                        receipt: Some(receipt),
                        next: Next::Advance(now),
                    }
                )
                .await
                .unwrap()
        );
        let exhausted = store.next_dispatch(now).await.unwrap().unwrap();
        assert!(exhausted.effects.is_empty());
        assert!(
            store
                .checkpoint(&exhausted, None, Change::Close(now))
                .await
                .unwrap()
        );

        if !inverse {
            let archived = store.get("owner", &run.id).await.unwrap();
            assert_eq!(archived.state, RunState::Done);
            let scope = UndoScope {
                run_id: run.id.clone(),
                group_id: None,
            };
            let preview = store
                .undo_page("owner", &scope, i64::MAX, 10, true)
                .await
                .unwrap();
            assert_eq!(preview.file_count, Some(1));
            let run = store
                .confirm_undo(
                    "owner",
                    &libraries,
                    &UndoRequest {
                        scope,
                        expected_version: archived.version,
                        request_id: "undo-selected-version".into(),
                    },
                    now,
                )
                .await
                .unwrap();
            let queued = store.copy_page("owner", &run.id, now).await.unwrap();
            assert_eq!(queued.state, RunState::Queued);
            undo = Some(queued.id);
        }
    }
    let undo = undo.unwrap();
    assert_eq!(
        store.get("owner", &undo).await.unwrap().state,
        RunState::Done
    );
    let original = store.effects(&run.id, None, 0, 10).await.unwrap();
    assert_eq!(original[0].undone_by_run_id.as_deref(), Some(undo.as_str()));
}

async fn execution_review_archives_with_a_cross_drive_publication(harness: &Harness) {
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        let fixture = ExecutionReviewFixture::new(harness).await;
        let store = &*fixture.store;
        let batch = execution_review_plan(
            store,
            "review-cross-drive",
            &[MD5_A; 2],
            true,
            "other-drive",
        )
        .await;
        let now = Utc::now();
        fixture.set_time(now);
        let review = fixture.start(&batch, "cross-drive", now).await;
        assert!(fixture.worker.step(&fixture.drive).await.unwrap());
        assert!(fixture.worker.step(&fixture.drive).await.unwrap());
        let items = review_port::ReviewRepository::items(store, &review.id, "group-1", 0, 10)
            .await
            .unwrap();
        assert_eq!(items.len(), 2);
        let retained = &items[0];
        assert_eq!(retained.action, Action::Publish);
        assert_eq!(retained.reason.as_deref(), Some(refusal::EXEC_CROSS_DRIVE));
        assert_eq!(retained.snapshot.before.id, "file-1");
        let duplicate = &items[1];
        assert_eq!(duplicate.action, Action::ArchiveIdentical);
        assert_eq!(duplicate.reason, None);
        let survivor = duplicate.snapshot.survivor.as_ref().unwrap();
        assert_eq!(survivor.id, retained.snapshot.before.id);
        assert_eq!(survivor.parent_id.as_deref(), Some("entry"));
        let groups = review_port::ReviewRepository::groups(store, &review.id, 0, 10)
            .await
            .unwrap();
        assert!(groups[0].eligible);
        review_port::ReviewRepository::select(
            store,
            "owner",
            &review.id,
            1,
            Selection::Groups(vec![groups[0].id.clone()]),
            true,
            now,
        )
        .await
        .unwrap();

        use scryer_application::intake::execution::{Approval, Mode, Repository, RunState};
        let approval = Approval {
            preview_id: review.id.clone(),
            expected_plan_version: 1,
            expected_selection_version: 2,
            mode: Mode::Selected,
            request_id: "approval-racing-correction".into(),
        };
        let libraries = ["library".to_owned()];
        let barrier = tokio::sync::Barrier::new(2);
        let reads = fixture.gateway.reads.load(Ordering::SeqCst);
        let approve = async {
            barrier.wait().await;
            store.seal("owner", &approval, &libraries, now).await
        };
        let correct = async {
            barrier.wait().await;
            IdentificationRepository::resolve(
                store,
                "owner",
                &batch,
                &groups[0].id,
                1,
                GroupResolution {
                    keep: true,
                    ..GroupResolution::default()
                },
            )
            .await
        };
        let (result, correction) = tokio::join!(approve, correct);
        correction.unwrap();
        match result {
            Ok(run) => {
                assert_eq!(
                    review_port::ReviewRepository::get(store, "owner", &review.id, now)
                        .await
                        .unwrap()
                        .review
                        .state,
                    State::Sealed,
                );
                let approved = store.copy_page("owner", &run.id, now).await.unwrap();
                assert_eq!(approved.state, RunState::Approved);
                // The archive folders are effects of the same run.
                let effects = store.effects(&run.id, None, 0, 10).await.unwrap();
                assert_eq!(effects.len() as i64, approved.effect_count);
                let files: Vec<_> = effects
                    .iter()
                    .filter(|effect| !effect.intent.create_folder)
                    .map(|effect| effect.intent.snapshot.before.id.as_str())
                    .collect();
                assert_eq!(files, ["file-2"]);
            }
            Err(error) => assert_eq!(error.validation_reason(), Some(refusal::EXEC_REVIEW_STALE)),
        }
        assert_eq!(fixture.gateway.reads.load(Ordering::SeqCst), reads);
        assert_eq!(fixture.gateway.writer_builds.load(Ordering::SeqCst), 0);
    })
    .await
    .expect("execution_review_archives_with_a_cross_drive_publication finishes");
}

async fn execution_review_persists_prefix_and_limits_item_attempts(harness: &Harness) {
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        let fixture = ExecutionReviewFixture::new(harness).await;
        let store = &*fixture.store;
        let batch =
            execution_review_plan(store, "review-retries", &[MD5_A; 4], true, "drive").await;
        let mut now = Utc::now();
        let review = fixture.start(&batch, "retries", now).await;
        fixture.set_time(now);
        *fixture.gateway.next_error.lock().unwrap() = Some(("file-3", drive::UNAVAILABLE));
        assert!(fixture.worker.step(&fixture.drive).await.unwrap());
        let pending = review_port::ReviewRepository::get(store, "owner", &review.id, now)
            .await
            .unwrap();
        assert_eq!(pending.review.reason.as_deref(), Some(drive::UNAVAILABLE));
        assert_eq!(pending.cursor, 2);
        assert_eq!(pending.attempts, 1);
        let proved = review_port::ReviewRepository::items(store, &review.id, "group-1", 0, 10)
            .await
            .unwrap();
        assert_eq!(proved.len(), 2);
        assert_eq!(proved[1].action, Action::ArchiveIdentical);
        assert_eq!(proved[1].reason, None);

        now = review_port::ReviewRepository::next_due(store, now)
            .await
            .unwrap()
            .unwrap();
        fixture.set_time(now);
        *fixture.gateway.next_error.lock().unwrap() = Some(("file-3", drive::DAILY_LIMIT_EXCEEDED));
        assert!(fixture.worker.step(&fixture.drive).await.unwrap());
        let quota = review_port::ReviewRepository::get(store, "owner", &review.id, now)
            .await
            .unwrap();
        assert_eq!(
            quota.review.reason.as_deref(),
            Some(drive::DAILY_LIMIT_EXCEEDED)
        );
        assert_eq!(quota.attempts, 1);
        assert_eq!(quota.cursor, 2);
        assert_eq!(quota.review.expires_at, pending.review.expires_at);
        assert_eq!(
            store
                .batch("owner", &review.batch, now)
                .await
                .unwrap()
                .expires_at,
            pending.review.expires_at,
        );

        fixture
            .gateway
            .outage
            .store(true, std::sync::atomic::Ordering::SeqCst);
        for _ in 0..4 {
            now = review_port::ReviewRepository::next_due(store, now)
                .await
                .unwrap()
                .unwrap();
            fixture.set_time(now);
            assert!(fixture.worker.step(&fixture.drive).await.unwrap());
            let down = review_port::ReviewRepository::get(store, "owner", &review.id, now)
                .await
                .unwrap();
            assert_eq!(down.review.reason.as_deref(), Some(drive::UNAVAILABLE));
            assert_eq!((down.cursor, down.attempts), (2, 1));
        }
        fixture
            .gateway
            .outage
            .store(false, std::sync::atomic::Ordering::SeqCst);

        for expected_attempts in [2, 0] {
            now = review_port::ReviewRepository::next_due(store, now)
                .await
                .unwrap()
                .unwrap();
            fixture.set_time(now);
            *fixture.gateway.next_error.lock().unwrap() = Some(("file-3", drive::UNAVAILABLE));
            assert!(fixture.worker.step(&fixture.drive).await.unwrap());
            let progress = review_port::ReviewRepository::get(store, "owner", &review.id, now)
                .await
                .unwrap();
            assert_eq!(progress.attempts, expected_attempts);
        }
        assert!(fixture.worker.step(&fixture.drive).await.unwrap());
        let ready = review_port::ReviewRepository::get(store, "owner", &review.id, now)
            .await
            .unwrap();
        assert_eq!(ready.review.state, State::Ready);
        assert_eq!(ready.cursor, 4);
        let items = review_port::ReviewRepository::items(store, &review.id, "group-1", 0, 10)
            .await
            .unwrap();
        assert_eq!(items.len(), 4);
        assert_eq!(items[2].reason.as_deref(), Some(refusal::EXEC_DRIVE_READ));
        assert_eq!(items[3].action, Action::ArchiveIdentical);
        assert_eq!(items[3].reason, None);
        let groups = review_port::ReviewRepository::groups(store, &review.id, 0, 10)
            .await
            .unwrap();
        assert!(!groups[0].eligible);
    })
    .await
    .expect("execution_review_persists_prefix_and_limits_item_attempts finishes");
}

async fn execution_review_renews_both_deadlines_until_ready(harness: &Harness) {
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        let fixture = ExecutionReviewFixture::new(harness).await;
        let store = &*fixture.store;
        let batch = execution_review_plan(store, "review-long", &[MD5_A], true, "drive").await;
        let now = Utc::now();
        let inventory = store.batch("owner", &batch, now).await.unwrap();
        let long = fixture.start(&batch, "long", now).await;
        let page_at = inventory.expires_at.min(long.expires_at) - chrono::Duration::minutes(1);
        fixture.set_time(page_at);
        assert!(fixture.worker.step(&fixture.drive).await.unwrap());
        let building = review_port::ReviewRepository::get(store, "owner", &long.id, page_at)
            .await
            .unwrap();
        assert_eq!(building.cursor, 1);
        assert_eq!(building.review.state, State::Building);
        assert_eq!(
            building.review.expires_at.timestamp_millis(),
            (page_at + PREVIEW_TTL).timestamp_millis()
        );
        let ready_at = long.expires_at.max(inventory.expires_at) + chrono::Duration::minutes(1);
        assert!(ready_at < building.review.expires_at);
        assert_eq!(
            store
                .batch("owner", &long.batch, ready_at)
                .await
                .unwrap()
                .expires_at,
            building.review.expires_at
        );
        fixture.set_time(ready_at);
        assert!(fixture.worker.step(&fixture.drive).await.unwrap());
        let ready = review_port::ReviewRepository::get(store, "owner", &long.id, ready_at)
            .await
            .unwrap();
        assert_eq!(ready.review.state, State::Ready);
        assert_eq!(
            ready.review.expires_at.timestamp_millis(),
            (ready_at + PREVIEW_TTL).timestamp_millis()
        );
        assert_eq!(
            store
                .batch("owner", &long.batch, ready_at)
                .await
                .unwrap()
                .expires_at,
            ready.review.expires_at
        );
    })
    .await
    .expect("execution_review_renews_both_deadlines_until_ready finishes");
}

async fn execution_review_fails_on_drive_authentication(harness: &Harness) {
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        let fixture = ExecutionReviewFixture::new(harness).await;
        let store = &*fixture.store;
        let batch = execution_review_plan(store, "review-auth", &[MD5_A; 3], true, "drive").await;
        let now = Utc::now();
        fixture.set_time(now);
        let auth = fixture.start(&batch, "auth", now).await;
        *fixture.gateway.next_error.lock().unwrap() = Some(("file-3", drive::AUTH_FAILED));
        assert!(fixture.worker.step(&fixture.drive).await.unwrap());
        let failed = review_port::ReviewRepository::get(store, "owner", &auth.id, now)
            .await
            .unwrap();
        assert_eq!(failed.review.state, State::Failed);
        assert_eq!(failed.review.reason.as_deref(), Some(drive::AUTH_FAILED));
        assert!(!fixture.worker.step(&fixture.drive).await.unwrap());
    })
    .await
    .expect("execution_review_fails_on_drive_authentication finishes");
}

async fn ready_approval_review(
    fixture: &ExecutionReviewFixture,
    name: &str,
    now: DateTime<Utc>,
) -> Review {
    approval_review_with_folders(fixture, name, now, false).await
}

async fn approval_review_with_folders(
    fixture: &ExecutionReviewFixture,
    name: &str,
    now: DateTime<Utc>,
    missing: bool,
) -> Review {
    use scryer_application::intake::execution_review::{
        Checkpoint, Item, Proof, Segment, Snapshot,
    };

    let store = &*fixture.store;
    let batch = execution_review_plan(store, name, &[], true, "drive").await;
    let review = fixture.start(&batch, &format!("{name}-review"), now).await;
    let proof = Proof {
        id: "retained".into(),
        name: "Retained.mkv".into(),
        path: "Retained.mkv".into(),
        parent_id: Some("entry".into()),
        version: Some("7".into()),
        mime_type: Some("video/x-matroska".into()),
        md5: Some(MD5_A.into()),
        size: Some(10),
    };
    for sequences in [1..201, 201..401, 401..403] {
        let work = review_port::ReviewRepository::get(store, "owner", &review.id, now)
            .await
            .unwrap();
        let items = sequences
            .map(|sequence| {
                let action = if sequence == 402 {
                    Action::Publish
                } else {
                    Action::ArchiveIdentical
                };
                let mut before = proof.clone();
                before.id = format!("file-{sequence}");
                before.name = format!("File {sequence}.mkv");
                before.path = before.name.clone();
                let group = PlanGroup {
                    id: "group".into(),
                    sequence: 1,
                    label: "Fixture".into(),
                    title_id: None,
                    version: 1,
                };
                let snapshot = Snapshot {
                    format: 1,
                    before,
                    destination_path: Some(format!("Downloads/Descartados/File {sequence}.mkv")),
                    proposed: None,
                    destination_anchor_id: Some("drive".into()),
                    folders: [Segment {
                        name: "Descartados".into(),
                        id: Some("archive".into()),
                    }]
                    .into_iter()
                    .chain(missing.then(|| Segment {
                        name: "Filmes".into(),
                        id: None,
                    }))
                    .collect(),
                    survivor: Some(proof.clone()),
                    proposed_survivor: None,
                };
                (
                    group,
                    Item {
                        sequence,
                        action,
                        snapshot,
                        reason: None,
                    },
                    None,
                )
            })
            .collect();
        review_port::ReviewRepository::save(
            store,
            work,
            Checkpoint::Progress { items, retry: None },
            now,
        )
        .await
        .unwrap();
    }
    let work = review_port::ReviewRepository::get(store, "owner", &review.id, now)
        .await
        .unwrap();
    review_port::ReviewRepository::save(
        store,
        work,
        Checkpoint::Progress {
            items: vec![],
            retry: None,
        },
        now,
    )
    .await
    .unwrap();
    review
}

on_both_engines_with_catalog!(execution_copies_one_folder_intent_before_all_dependents);

async fn fail_intake_run_checkpoint(harness: &Harness, enabled: bool) {
    reject_intake_write(harness, "UPDATE", "ps_intake_exec_runs", enabled).await;
}

async fn reject_intake_write(harness: &Harness, event: &str, table: &str, enabled: bool) {
    let statements = match (&harness.datastore, enabled) {
        (StoreDatastore::Sqlite { .. }, true) => vec![format!(
            "CREATE TRIGGER reject_intake_write BEFORE {event} ON {table}
             BEGIN SELECT RAISE(ABORT, 'synthetic intake write failure'); END"
        )],
        (StoreDatastore::Sqlite { .. }, false) => vec!["DROP TRIGGER reject_intake_write".into()],
        (StoreDatastore::Postgres { .. }, true) => vec![
            "CREATE FUNCTION reject_intake_write() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN RAISE EXCEPTION 'synthetic intake write failure'; END; $$"
                .into(),
            format!(
                "CREATE TRIGGER reject_intake_write BEFORE {event} ON {table}
                 FOR EACH ROW EXECUTE FUNCTION reject_intake_write()"
            ),
        ],
        (StoreDatastore::Postgres { .. }, false) => vec![
            format!("DROP TRIGGER reject_intake_write ON {table}"),
            "DROP FUNCTION reject_intake_write()".into(),
        ],
    };
    for statement in statements {
        SqlRuntime::execute_write(
            &harness.datastore,
            "fixture_reject_intake_write",
            &statement,
            vec![],
        )
        .await
        .unwrap();
    }
}

async fn execution_copies_one_folder_intent_before_all_dependents(harness: &Harness) {
    use scryer_application::intake::execution::{
        Approval, Command, Control, EffectState, Mode, Repository, RunState,
        worker::{Change, Next, Receipt},
    };

    tokio::time::timeout(std::time::Duration::from_secs(45), async {
        let fixture = ExecutionReviewFixture::new(harness).await;
        let store = &*fixture.store;
        let now = *fixture.clock.0.lock().unwrap();
        allow_fixture_dispatch(harness, store, now).await;
        let review = approval_review_with_folders(&fixture, "shared-folder", now, true).await;
        let approval = Approval {
            preview_id: review.id,
            expected_plan_version: review.plan_version,
            expected_selection_version: review.selection_version,
            mode: Mode::AllEligible,
            request_id: "shared-folder".into(),
        };
        let libraries = vec!["library".into()];
        fail_intake_run_checkpoint(harness, true).await;
        assert!(
            store
                .seal("owner", &approval, &libraries, now)
                .await
                .is_err()
        );
        assert!(
            store
                .history("owner", &libraries, None, 1)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(store.next_dispatch(now).await.unwrap().is_none());
        fail_intake_run_checkpoint(harness, false).await;
        let mut run = store
            .seal("owner", &approval, &libraries, now)
            .await
            .unwrap();
        // Resume the approval copy in a fresh repository between pages.
        let restarted = IntakeStore::new(harness.datastore.clone());
        while run.state == RunState::Copying {
            run = restarted.copy_page("owner", &run.id, now).await.unwrap();
        }
        assert_eq!(run.effect_count, 402);
        let first = store.effects(&run.id, None, 0, 2).await.unwrap();
        let folder = &first[0].intent;
        assert!(folder.create_folder);
        assert_eq!(folder.snapshot.before.name, "Filmes");
        assert_eq!(folder.snapshot.folders.len(), 1);
        assert!(!first[1].intent.create_folder);
        let last = store.effects(&run.id, None, 401, 2).await.unwrap();
        assert_eq!(last.len(), 1);
        assert_eq!(last[0].intent.snapshot.before.id, "file-401");
        store
            .control(
                "owner",
                &["library".into()],
                &Control {
                    id: run.id.clone(),
                    expected_version: run.version,
                    command: Command::Start {
                        request_id: "start-shared-folder".into(),
                    },
                },
                now,
            )
            .await
            .unwrap();
        let pending = store.next_dispatch(now).await.unwrap().unwrap();
        assert_eq!(pending.effects.len(), 1);
        assert!(
            store
                .checkpoint(&pending, pending.effects.first(), Change::Prepare)
                .await
                .unwrap()
        );
        let prepared = restarted.next_dispatch(now).await.unwrap().unwrap();
        assert_eq!(prepared.effects[0].state, EffectState::Prepared);
        let mut receipt = Receipt {
            attempt: 1,
            progress: Default::default(),
            armed_at: now,
            parent_id: "archive".into(),
            parent_name: "Descartados".into(),
            parent_parent_id: Some("drive-root".into()),
            earlier_uncertain: false,
            after: None,
            folder_id: Some("generated-folder".into()),
        };
        fail_intake_run_checkpoint(harness, true).await;
        assert!(
            restarted
                .checkpoint(
                    &prepared,
                    prepared.effects.first(),
                    Change::Arm(receipt.clone())
                )
                .await
                .is_err()
        );
        let after_rollback = store.next_dispatch(now).await.unwrap().unwrap();
        assert_eq!(after_rollback.effects[0].state, EffectState::Prepared);
        assert!(after_rollback.effects[0].receipt.is_none());
        fail_intake_run_checkpoint(harness, false).await;
        assert!(
            restarted
                .checkpoint(
                    &prepared,
                    prepared.effects.first(),
                    Change::Arm(receipt.clone())
                )
                .await
                .unwrap()
        );
        let armed = store.next_dispatch(now).await.unwrap().unwrap();
        assert_eq!(armed.effects[0].state, EffectState::Armed);
        assert_eq!(
            armed.effects[0].receipt.as_ref().unwrap().folder_id,
            receipt.folder_id
        );
        let mut after = armed.effects[0].intent.snapshot.before.clone();
        after.id = "generated-folder".into();
        after.parent_id = Some("archive".into());
        after.version = Some("1".into());
        after.mime_type = Some("application/vnd.google-apps.folder".into());
        receipt.after = Some(after);
        let proof = Change::Record {
            state: EffectState::DriveConfirmed,
            reason: None,
            receipt: Some(receipt),
            next: Next::Advance(now),
        };
        fail_intake_run_checkpoint(harness, true).await;
        assert!(
            restarted
                .checkpoint(&armed, armed.effects.first(), proof.clone())
                .await
                .is_err()
        );
        let after_rollback = store.next_dispatch(now).await.unwrap().unwrap();
        assert_eq!(after_rollback.effects[0].state, EffectState::Armed);
        assert!(
            after_rollback.effects[0]
                .receipt
                .as_ref()
                .unwrap()
                .after
                .is_none()
        );
        fail_intake_run_checkpoint(harness, false).await;
        assert!(
            restarted
                .checkpoint(&after_rollback, after_rollback.effects.first(), proof)
                .await
                .unwrap()
        );
        let ready = store.next_dispatch(now).await.unwrap().unwrap();
        assert_eq!(ready.effects[0].intent.snapshot.before.id, "file-1");
        assert_eq!(ready.effects[0].created_parents, ["generated-folder"]);
        assert_eq!(
            ready.effects[0].intent.snapshot.folders[1].id.as_deref(),
            Some("generated-folder")
        );
        assert_eq!(fixture.gateway.writer_builds.load(Ordering::SeqCst), 0);
        assert_eq!(fixture.gateway.files[3].parents, ["entry"]);
        assert_eq!(fixture.gateway.files[4].version, Some(7));
    })
    .await
    .expect("folder journal fixture finishes");
}

async fn execution_approval_is_exact_and_resumable(harness: &Harness) {
    execution_approval_recovery(harness, false).await;
}

async fn execution_approval_background_races_with_request(harness: &Harness) {
    execution_approval_recovery(harness, true).await;
}

async fn execution_approval_recovery(harness: &Harness, race: bool) {
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        use chrono::SubsecRound;
        use scryer_application::intake::execution::{Approval, Mode, Repository, RunState};

        let fixture = ExecutionReviewFixture::new(harness).await;
        let store = &*fixture.store;
        let now = Utc::now().trunc_subsecs(3);
        let review = ready_approval_review(&fixture, "approval", now).await;
        let mut request = Approval {
            preview_id: review.id.clone(),
            request_id: "first".into(),
            expected_plan_version: 1,
            expected_selection_version: 1,
            mode: Mode::Selected,
        };
        let library_ids = vec!["library".to_owned()];
        assert_eq!(
            store.seal("owner", &request, &library_ids, now).await.unwrap_err().validation_reason(),
            Some(refusal::EXEC_EMPTY_SELECTION)
        );
        request.mode = Mode::AllEligible;

        // Both requests start together. Either may win, but only one may seal.
        let barrier = tokio::sync::Barrier::new(2);
        let other = Approval { request_id: "second".into(), ..request.clone() };
        let approve = |approval| {
            let barrier = &barrier;
            let library_ids = &library_ids;
            async move {
                barrier.wait().await;
                store.seal("owner", approval, library_ids, now).await
            }
        };
        let (left, right) = tokio::join!(approve(&request), approve(&other));
        let (winner, run, loser) = match (left, right) {
            (Ok(run), Err(error)) => (&request, run, error),
            (Err(error), Ok(run)) => (&other, run, error),
            results => panic!("expected exactly one approval, got {results:?}"),
        };
        assert_eq!(loser.validation_reason(), Some(refusal::EXEC_ALREADY_APPROVED));
        assert_eq!(loser.refusal_facts(), &[scryer_application::RefusalFact::new("executionId", run.id.clone())]);
        assert_eq!((run.state, run.effect_count), (RunState::Copying, 200));
        assert_eq!(
            store.seal("owner", winner, &library_ids, now).await.unwrap().id,
            run.id
        );
        let changed = Approval { mode: Mode::Selected, ..winner.clone() };
        assert_eq!(
            store.seal("owner", &changed, &library_ids, now).await.unwrap_err().validation_reason(),
            Some(refusal::REQUEST_REUSED)
        );
        assert_eq!(
            review_port::ReviewRepository::get(store, "owner", &review.id, now).await.unwrap().review.state,
            State::Sealed
        );
        assert!(review_port::ReviewRepository::select(
            store, "owner", &review.id, 1, Selection::AllEligible, true, now
        ).await.is_err());
        // A different store resumes the committed cursor after the review expires.
        let later = now + PREVIEW_TTL + chrono::Duration::seconds(1);
        assert!(!review_port::ReviewRepository::prune_chunk(store, later).await.unwrap());
        let reopened = IntakeStore::new(harness.datastore.clone());
        let worker = ExecutionReview::new(Arc::new(IntakeStore::new(harness.datastore.clone())));
        fixture.set_time(now);
        assert!(!worker.step(&fixture.drive).await.unwrap());
        assert!(review_port::ReviewRepository::next_due(store, now).await.unwrap().unwrap() > now);
        fixture.set_time(later);
        if race {
            // A replay grants the live request a new window to copy the next page.
            assert_eq!(reopened.seal("owner", winner, &library_ids, later).await.unwrap().effect_count, 200);
            assert!(!worker.step(&fixture.drive).await.unwrap());
        } else {
            // The journal insert of the next page fails on either engine.
            reject_intake_write(harness, "INSERT", "ps_intake_exec_effects", true).await;
            let mut attempt_at = later;
            for delay in [5, 10, 20, 40, 80, 160, 300, 300] {
                fixture.set_time(attempt_at);
                assert!(worker.step(&fixture.drive).await.unwrap());
                let pending = Repository::get(&reopened, "owner", &run.id).await.unwrap();
                assert_eq!((pending.state, pending.effect_count), (RunState::Copying, 200));
                let due = review_port::ReviewRepository::next_due(store, attempt_at)
                    .await.unwrap().unwrap();
                assert_eq!(due, attempt_at + chrono::Duration::seconds(delay));
                fixture.set_time(due - chrono::Duration::milliseconds(1));
                assert!(!worker.step(&fixture.drive).await.unwrap());
                attempt_at = due;
            }
            reject_intake_write(harness, "INSERT", "ps_intake_exec_effects", false).await;
            let row = SqlRuntime::fetch_optional(
                harness.datastore.read_exec(),
                "SELECT attempts, cursor FROM ps_intake_exec_runs WHERE id = {}",
                &[text(&run.id)],
            ).await.unwrap().unwrap();
            assert_eq!((row.i64("attempts").unwrap(), row.i64("cursor").unwrap()), (8, 200));
        }
        let due = review_port::ReviewRepository::next_due(store, later).await.unwrap().unwrap();
        assert!(due > later);
        fixture.set_time(due);
        assert!(worker.step(&fixture.drive).await.unwrap());
        let partial = Repository::get(&reopened, "owner", &run.id).await.unwrap();
        assert_eq!((partial.state, partial.effect_count), (RunState::Copying, 400));
        let row = SqlRuntime::fetch_optional(
            harness.datastore.read_exec(),
            "SELECT attempts FROM ps_intake_exec_runs WHERE id = {}",
            &[text(&run.id)],
        ).await.unwrap().unwrap();
        assert_eq!(row.i64("attempts").unwrap(), 0);
        if race {
            let barrier = tokio::sync::Barrier::new(2);
            let request_page = async {
                barrier.wait().await;
                Repository::copy_page(&reopened, "owner", &run.id, due).await.unwrap()
            };
            let background = async {
                barrier.wait().await;
                worker.step(&fixture.drive).await.unwrap()
            };
            let (from_request, _) = tokio::join!(request_page, background);
            assert_eq!((from_request.state, from_request.effect_count), (RunState::Approved, 401));
        } else {
            assert!(worker.step(&fixture.drive).await.unwrap());
        }
        let approved = Repository::get(&reopened, "owner", &run.id).await.unwrap();
        assert_eq!((approved.state, approved.effect_count), (RunState::Approved, 401));
        let replay = reopened.seal("owner", winner, &library_ids, later).await.unwrap();
        assert_eq!((replay.id, replay.state, replay.effect_count), (run.id.clone(), RunState::Approved, 401));
        assert_eq!(replay.created_at, run.created_at);
        let effects = reopened.effects(&run.id, Some("group"), 400, 100).await.unwrap();
        assert_eq!(effects.len(), 1);
        assert_eq!(effects[0].intent.snapshot.before.id, "file-401");
        assert_eq!(effects[0].intent.snapshot.survivor.as_ref().unwrap().id, "retained");
        assert!(Repository::get(&reopened, "other", &run.id).await.is_err());
        assert!(reopened.history("owner", &[], None, 50).await.unwrap().is_empty());
        assert_eq!(reopened.history("owner", &library_ids, None, 50).await.unwrap()[0].id, run.id);
        assert_eq!(fixture.gateway.reads.load(Ordering::SeqCst), 0);
        assert_eq!(fixture.gateway.writer_builds.load(Ordering::SeqCst), 0);
        let effects = SqlRuntime::fetch_optional(
            harness.datastore.read_exec(),
            "SELECT COUNT(*) AS total FROM ps_intake_exec_effects WHERE run_id = {}",
            &[text(&run.id)],
        ).await.unwrap().unwrap();
        assert_eq!(effects.i64("total").unwrap(), 401);
        let event = SqlRuntime::fetch_optional(
            harness.datastore.read_exec(),
            "SELECT COUNT(*) AS total FROM domain_events WHERE event_type = 'intake_execution_approved'",
            &[],
        ).await.unwrap().unwrap();
        assert_eq!(event.i64("total").unwrap(), 1);
        explain_execution_journal(&harness.datastore).await;
    }).await.expect("execution approval fixture finishes");
}

on_both_engines_with_catalog!(
    execution_approval_is_exact_and_resumable,
    execution_approval_background_races_with_request,
    execution_approval_closes_on_corrupt_copy_data_and_releases_review,
    execution_approval_closes_a_restored_run_and_leaves_idle_loop_read_only,
);

async fn execution_approval_closes_on_corrupt_copy_data_and_releases_review(harness: &Harness) {
    use chrono::SubsecRound;
    use scryer_application::intake::execution::{Approval, Mode, Repository, RunState};

    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        let fixture = ExecutionReviewFixture::new(harness).await;
        let store = &*fixture.store;
        let libraries = vec!["library".to_owned()];
        for field in ["binding", "request_body", "snapshot"] {
            let now = Utc::now().trunc_subsecs(3);
            let review = ready_approval_review(&fixture, field, now).await;
            let approval = Approval {
                preview_id: review.id.clone(),
                request_id: field.into(),
                expected_plan_version: 1,
                expected_selection_version: 1,
                mode: Mode::AllEligible,
            };
            let run = store.seal("owner", &approval, &libraries, now).await.unwrap();
            assert_eq!((run.state, run.effect_count), (RunState::Copying, 200));
            let (update, id) = if field == "snapshot" {
                (
                    "UPDATE ps_intake_exec_items SET snapshot = {} WHERE review_id = {} AND sequence = 400".to_owned(),
                    &review.id,
                )
            } else {
                (
                    format!("UPDATE ps_intake_exec_runs SET {field} = {{}} WHERE id = {{}}"),
                    &run.id,
                )
            };
            SqlRuntime::execute_write(
                &harness.datastore,
                "fixture_intake_approval_corruption",
                &update,
                vec![text("{broken"), text(id)],
            ).await.unwrap();

            let due = now + PREVIEW_TTL + chrono::Duration::seconds(1);
            fixture.set_time(due);
            assert!(!review_port::ReviewRepository::prune_chunk(store, due).await.unwrap());
            assert!(fixture.worker.step(&fixture.drive).await.unwrap());
            let interrupted = Repository::get(store, "owner", &run.id).await.unwrap();
            assert_eq!((interrupted.state, interrupted.effect_count), (RunState::Interrupted, 200), "{field}");
            assert_eq!(interrupted.reason.as_deref(), Some(refusal::EXEC_REVIEW_FAILED));
            let row = SqlRuntime::fetch_optional(
                harness.datastore.read_exec(),
                "SELECT cursor, attempts, next_run_at, closed_at FROM ps_intake_exec_runs WHERE id = {}",
                &[text(&run.id)],
            ).await.unwrap().unwrap();
            assert_eq!(row.i64("cursor").unwrap(), 200);
            assert_eq!(row.i64("attempts").unwrap(), 0);
            assert_eq!(row.opt_timestamp("next_run_at").unwrap(), None);
            assert_eq!(row.timestamp("closed_at").unwrap(), due);
            assert_approval_pass_is_idle(harness, &fixture, due).await;

            let history = store.history("owner", &libraries, None, 50).await.unwrap();
            assert_eq!(history.iter().find(|row| row.id == run.id).unwrap().state, RunState::Interrupted);
            let retry = Approval { request_id: format!("{field}-retry"), ..approval };
            let error = store.seal("owner", &retry, &libraries, due).await.unwrap_err();
            assert_eq!(error.validation_reason(), Some(refusal::EXEC_REVIEW_FAILED));
            assert!(error.refusal_facts().is_empty());

            for _ in 0..5 {
                if !review_port::ReviewRepository::prune_chunk(store, due).await.unwrap() {
                    break;
                }
            }
            assert!(!review_port::ReviewRepository::prune_chunk(store, due).await.unwrap());
            let review_row = SqlRuntime::fetch_optional(
                harness.datastore.read_exec(),
                "SELECT 1 FROM ps_intake_exec_reviews WHERE id = {}",
                &[text(&review.id)],
            ).await.unwrap();
            assert!(review_row.is_none());
            assert_eq!(Repository::get(store, "owner", &run.id).await.unwrap().state, RunState::Interrupted);
            let effects = SqlRuntime::fetch_optional(
                harness.datastore.read_exec(),
                "SELECT COUNT(*) AS total FROM ps_intake_exec_effects WHERE run_id = {}",
                &[text(&run.id)],
            ).await.unwrap().unwrap();
            assert_eq!(effects.i64("total").unwrap(), 200);
        }
        let events = SqlRuntime::fetch_optional(
            harness.datastore.read_exec(),
            "SELECT COUNT(*) AS total FROM domain_events WHERE event_type = 'intake_execution_approved'",
            &[],
        ).await.unwrap().unwrap();
        assert_eq!(events.i64("total").unwrap(), 0);
    }).await.expect("corrupt intake approval fixture finishes");
}

async fn execution_approval_closes_a_restored_run_and_leaves_idle_loop_read_only(
    harness: &Harness,
) {
    use chrono::SubsecRound;
    use scryer_application::intake::execution::{Repository, RunState};

    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        let fixture = ExecutionReviewFixture::new(harness).await;
        let store = &*fixture.store;
        let now = Utc::now().trunc_subsecs(3);
        fixture.set_time(now);
        SqlRuntime::execute_write(
            &harness.datastore,
            "fixture_restored_intake_approval",
            "INSERT INTO ps_intake_exec_runs (id, owner_id, batch_id, review_id, request_id,
                request_body, library_ids, binding, state, created_at)
             VALUES ('restored', 'owner', 'batch', 'reset-review', 'approval', {}, '[]', {}, 'COPYING', {})",
            vec![text("{}"), text("{}"), store.time(now)],
        ).await.unwrap();

        let restored = Repository::get(store, "owner", "restored").await.unwrap();
        assert_eq!(restored.state, RunState::Interrupted);
        assert_eq!(restored.reason.as_deref(), Some(refusal::EXEC_REVIEW_NOT_FOUND));
        assert!(fixture.worker.step(&fixture.drive).await.unwrap());
        let row = SqlRuntime::fetch_optional(
            harness.datastore.read_exec(),
            "SELECT state, reason_code, closed_at FROM ps_intake_exec_runs WHERE id = 'restored'",
            &[],
        ).await.unwrap().unwrap();
        assert_eq!(row.text("state").unwrap(), "INTERRUPTED");
        assert_eq!(row.text("reason_code").unwrap(), refusal::EXEC_REVIEW_NOT_FOUND);
        assert_eq!(row.timestamp("closed_at").unwrap(), now);

        assert_approval_pass_is_idle(harness, &fixture, now).await;
        assert_eq!(fixture.gateway.reads.load(Ordering::SeqCst), 0);
        assert_eq!(fixture.gateway.writer_builds.load(Ordering::SeqCst), 0);
    }).await.expect("restored intake approval fixture finishes");
}

async fn assert_approval_pass_is_idle(
    harness: &Harness,
    fixture: &ExecutionReviewFixture,
    now: DateTime<Utc>,
) {
    // An idle pass completes while a separate holder owns the write lock.
    let assert_idle = async {
        assert!(!fixture.worker.step(&fixture.drive).await.unwrap());
        assert!(
            review_port::ReviewRepository::next_due(&*fixture.store, now)
                .await
                .unwrap()
                .is_none()
        );
    };
    match &harness.datastore {
        StoreDatastore::Sqlite { writer_gate, .. } => {
            let _guard = writer_gate.lock().await;
            assert_idle.await;
        }
        StoreDatastore::Postgres { pool } => {
            let mut tx = SqlTx::Postgres(pool.begin().await.unwrap());
            lock(&mut tx).await.unwrap();
            SqlRuntime::execute(
                SqlExec::Tx(&mut tx),
                "LOCK TABLE ps_intake_exec_runs IN SHARE MODE",
                &[],
            )
            .await
            .unwrap();
            assert_idle.await;
        }
    }
}

on_both_engines_with_catalog!(archive_totals_cover_selection_and_whole_journal);

async fn archive_totals_cover_selection_and_whole_journal(harness: &Harness) {
    use scryer_application::intake::execution::{EffectState, Repository};
    use scryer_application::intake::execution_review::ReviewRepository;

    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        let fixture = ExecutionReviewFixture::new(harness).await;
        let store = &*fixture.store;
        let now = *fixture.clock.0.lock().unwrap();
        let review = approval_review_with_folders(&fixture, "archive-totals", now, true).await;
        harness.exec(
            "INSERT INTO ps_intake_exec_groups
                (review_id, group_id, sequence, source_version, label, selected, has_action, blocked)
             VALUES ({}, 'excluded', 1000, 1, 'Excluded', 1, 1, 1)",
            vec![text(&review.id)],
        ).await;
        harness.exec(
            "INSERT INTO ps_intake_exec_items (review_id, group_id, sequence, action, snapshot)
             VALUES ({}, 'excluded', 1000, 'ARCHIVE_IDENTICAL', {})",
            vec![text(&review.id), text(r#"{"before":{"size":999},"folders":[{"name":"Excluded","id":null}]}"#)],
        ).await;
        harness.exec(
            "UPDATE ps_intake_exec_items SET snapshot = {} WHERE review_id = {} AND sequence = 1",
            vec![
                text(r#"{"before":{"size":10},"folders":[{"name":"Descartados","id":"archive"},{"name":"Filmes","id":null},{"name":"Coleção","id":null}]}"#),
                text(&review.id),
            ],
        ).await;
        let read = |version| store.selection_totals(&review.id, version, true, true);
        let empty = read(review.selection_version).await.unwrap().unwrap();
        assert_eq!((empty.file_count, empty.total_bytes, empty.folder_count), (0, Some(0), Some(0)));
        let selected = store
            .select("owner", &review.id, review.selection_version, Selection::AllEligible, true, now)
            .await
            .unwrap();
        let totals = read(selected.selection_version).await.unwrap().unwrap();
        assert_eq!((totals.file_count, totals.total_bytes, totals.folder_count), (401, Some(4010), Some(2)));
        let without_folders = store.selection_totals(&review.id, selected.selection_version, false, false)
            .await.unwrap().unwrap();
        assert_eq!(without_folders.file_count, 401);
        assert_eq!(without_folders.folder_count, None);
        assert!(read(review.selection_version).await.unwrap().is_none());

        for id in ["whole-a", "whole-b", "other"] {
            harness.exec(
                "INSERT INTO ps_intake_exec_runs
                    (id, owner_id, batch_id, request_id, request_body, library_ids, binding, state, created_at)
                 VALUES ({}, 'owner', 'batch', {}, '', '[]', '', 'DONE', {})",
                vec![text(id), text(id), store.time(now)],
            ).await;
        }
        for (id, sequence, file, state, size) in [
            ("whole-a", 1, "a", "DRIVE_CONFIRMED", Some(3_000_000_000_i64)),
            ("whole-a", 2, "b", "PENDING", Some(5)),
            ("whole-a", 3, ":folder:parent", "DRIVE_CONFIRMED", None),
            ("whole-b", 1, "c", "SKIPPED", None),
            ("other", 1, "d", "DIVERGED", Some(100)),
        ] {
            harness.exec(
                "INSERT INTO ps_intake_exec_effects
                    (run_id, sequence, group_id, drive_id, drive_file_id, state, intent)
                 VALUES ({}, {}, 'group', 'drive', {}, {}, {})",
                vec![text(id), SqlArg::I64(sequence), text(file), text(state),
                    text(serde_json::json!({ "snapshot": { "before": { "size": size } } }).to_string())],
            ).await;
        }
        let results = store.progress(&["whole-a", "whole-b"], true, true).await.unwrap();
        assert_eq!(results.len(), 2);
        let first = &results["whole-a"];
        assert_eq!(first.counts, [(EffectState::DriveConfirmed, 2), (EffectState::Pending, 1)]);
        assert_eq!(first.total_file_count, Some(2));
        assert_eq!(first.confirmed_file_count, Some(1));
        assert_eq!(first.total_bytes, Some(3_000_000_005));
        assert_eq!(first.confirmed_bytes, Some(3_000_000_000));
        let second = &results["whole-b"];
        assert_eq!(second.counts, [(EffectState::Skipped, 1)]);
        assert_eq!(second.total_file_count, Some(1));
        assert_eq!(second.confirmed_file_count, Some(0));
        assert_eq!(second.total_bytes, None);
        let file_counts_only = store.progress(&["whole-a"], false, true).await.unwrap();
        assert_eq!(file_counts_only["whole-a"].total_file_count, Some(2));
        assert_eq!(file_counts_only["whole-a"].confirmed_file_count, Some(1));
        assert_eq!(file_counts_only["whole-a"].total_bytes, None);
        let counts_only = store.progress(&["whole-a"], false, false).await.unwrap();
        assert_eq!(counts_only["whole-a"].counts, first.counts);
        assert_eq!(counts_only["whole-a"].total_file_count, None);
        assert_eq!(counts_only["whole-a"].confirmed_file_count, None);
        assert_eq!(counts_only["whole-a"].total_bytes, None);
        assert_eq!(counts_only["whole-a"].confirmed_bytes, None);
        harness.exec(
            "UPDATE ps_intake_exec_runs SET undo_expired = 1 WHERE id = 'whole-a'",
            vec![],
        ).await;
        assert!(!store.progress(&["whole-a"], false, false).await.unwrap().contains_key("whole-a"));

        harness.exec(
            "UPDATE ps_intake_exec_runs SET batch_id = {}, binding = {} WHERE id IN ('whole-a', 'whole-b')",
            vec![text(&review.batch), text(r#"{"context":{"archive_scope":{"discard":{"path":"Frozen/Discard"}}}}"#)],
        ).await;
        for (snapshot, name, path) in [
            (r#"{"source":{"drive_id":"drive","folder_id":"entry","folder_name":"Outros","folder_path":"Downloads/Outros"}}"#, "Outros", Some("Downloads/Outros")),
            (r#"{"source":{"drive_id":"drive","folder_id":"drive","folder_name":"Shared","folder_path":""}}"#, "Shared", Some("")),
            (r#"{"source":{"drive_id":"drive","folder_id":"entry","folder_name":"Outros"}}"#, "Outros", None),
            (r#"{"source":{"drive_id":"drive","folder_id":"drive","folder_name":"Shared"}}"#, "Shared", Some("")),
        ] {
            harness.exec(
                "UPDATE ps_intake_batches SET snapshot = {} WHERE id = {}",
                vec![text(snapshot), text(&review.batch)],
            ).await;
            let locations = store.locations(&["whole-a", "whole-b", "other"], true, true)
                .await.unwrap();
            assert_eq!(locations.len(), 3);
            for id in ["whole-a", "whole-b"] {
                assert_eq!(locations[id].source_drive_name.as_deref(), Some("Shared"));
                assert_eq!(locations[id].source_folder_name.as_deref(), Some(name));
                assert_eq!(locations[id].source_folder_path.as_deref(), path);
                assert_eq!(locations[id].discard_path.as_deref(), Some("Frozen/Discard"));
            }
            assert_eq!(locations["other"].source_drive_name, None);
            assert_eq!(locations["other"].source_folder_name, None);
            assert_eq!(locations["other"].source_folder_path, None);
        }

        explain_archive_totals(&harness.datastore, &review.id).await;
    })
    .await
    .expect("archive totals fixture finishes");
}

async fn explain_archive_totals(datastore: &StoreDatastore, review_id: &str) {
    use super::super::{archive_scope, execution, execution_review};

    let mut tx = if let StoreDatastore::Postgres { pool } = datastore {
        let mut tx = SqlTx::Postgres(pool.begin().await.unwrap());
        for setting in [
            "SET LOCAL enable_seqscan = off",
            "SET LOCAL enable_bitmapscan = off",
            "SET LOCAL enable_sort = off",
        ] {
            SqlRuntime::execute(SqlExec::Tx(&mut tx), setting, &[])
                .await
                .unwrap();
        }
        Some(tx)
    } else {
        None
    };
    let postgres = tx.is_some();
    for (sql, args, indexes) in [
        (
            execution_review::selection_totals_sql(postgres, true, true),
            vec![text(review_id), SqlArg::I64(2)],
            &[
                "ps_intake_exec_groups_selection",
                "ps_intake_exec_items_archive_selection",
            ][..],
        ),
        (
            execution::progress_sql(postgres, 2, true, true),
            vec![text("whole-a"), text("whole-b")],
            &["ps_intake_exec_effects_work"][..],
        ),
        (
            execution::locations_sql(postgres, 2, true, true),
            vec![text("whole-a"), text("whole-b")],
            if postgres {
                // Two batch indexes serve this lookup and tie on an empty table.
                &[
                    "ps_intake_exec_runs_pkey",
                    "Index Scan using ps_intake_batches_",
                    "(id = r.batch_id)",
                    "ps_drive_roots_pkey",
                ][..]
            } else {
                &["SEARCH r USING", "SEARCH b USING", "SEARCH d USING"][..]
            },
        ),
        (
            execution::eligible_count_sql(postgres, false),
            vec![text("whole-a")],
            if postgres {
                &[
                    "Index Cond:",
                    "ps_intake_exec_effects e",
                    "ps_intake_exec_effects u",
                ][..]
            } else {
                &[
                    "SEARCH e USING INDEX ps_intake_exec_undo_page",
                    "SEARCH u USING INDEX ps_intake_exec_undo_group_uncertain",
                ][..]
            },
        ),
        (
            execution::eligible_count_sql(postgres, true),
            vec![text("whole-a"), text("group")],
            if postgres {
                &[
                    "Index Cond:",
                    "ps_intake_exec_effects e",
                    "ps_intake_exec_effects u",
                ][..]
            } else {
                &[
                    "SEARCH e USING INDEX ps_intake_exec_undo_group_page",
                    "SEARCH u USING INDEX ps_intake_exec_undo_group_uncertain",
                ][..]
            },
        ),
        (
            archive_scope::binding_summary_sql(postgres),
            vec![
                text("scope"),
                text("account"),
                SqlArg::I64(1),
                text("drive"),
            ],
            &["ps_intake_library_drive_bindings", "media_files"][..],
        ),
    ] {
        let (exec, prefix, column) = if let Some(tx) = tx.as_mut() {
            (SqlExec::Tx(tx), "EXPLAIN", "QUERY PLAN")
        } else {
            (datastore.read_exec(), "EXPLAIN QUERY PLAN", "detail")
        };
        let plan = SqlRuntime::fetch_all(exec, &format!("{prefix} {sql}"), &args)
            .await
            .unwrap()
            .iter()
            .map(|row| row.text(column).unwrap())
            .collect::<Vec<_>>()
            .join("\n");
        for index in indexes {
            assert!(plan.contains(index), "{index}\n{plan}");
        }
        assert!(!plan.contains("SCAN ps_intake_exec_effects"), "{plan}");
        assert!(
            !plan.contains("Seq Scan on ps_intake_exec_effects"),
            "{plan}"
        );
    }
}

async fn explain_execution_journal(datastore: &StoreDatastore) {
    let mut tx = if let StoreDatastore::Postgres { pool } = datastore {
        let mut tx = SqlTx::Postgres(pool.begin().await.unwrap());
        // Empty tables tie on cost. Without sorts, only an index that already
        // serves the order can win.
        for setting in [
            "SET LOCAL enable_seqscan = off",
            "SET LOCAL enable_bitmapscan = off",
            "SET LOCAL enable_sort = off",
        ] {
            SqlRuntime::execute(SqlExec::Tx(&mut tx), setting, &[])
                .await
                .unwrap();
        }
        Some(tx)
    } else {
        None
    };
    for (index, statement) in [
        ("runs_owner", "SELECT id FROM ps_intake_exec_runs WHERE owner_id = 'owner'
            AND (created_at, id) < ('2027-01-01', 'last') ORDER BY created_at DESC, id DESC LIMIT 50"),
        ("runs_work", "SELECT id, version, attempts, next_run_at FROM ps_intake_exec_runs WHERE state = 'COPYING'
            ORDER BY next_run_at NULLS LAST, id LIMIT 1"),
        ("runs_work", "SELECT id, version, attempts FROM ps_intake_exec_runs
            WHERE state = 'COPYING' AND next_run_at IS NULL ORDER BY next_run_at NULLS LAST, id LIMIT 1"),
        ("runs_retention", "SELECT id FROM ps_intake_exec_runs WHERE closed_at < '2027-01-01'
            ORDER BY closed_at, id LIMIT 50"),
        ("runs_inverse", "SELECT id FROM ps_intake_exec_runs WHERE parent_run_id = 'run' AND state = 'APPROVED' ORDER BY id"),
        ("runs_batch", "SELECT id FROM ps_intake_exec_runs WHERE batch_id = 'batch' AND state = 'APPROVED' ORDER BY id"),
        ("effects_work", "SELECT sequence FROM ps_intake_exec_effects WHERE run_id = 'run' AND state = 'PENDING' ORDER BY sequence"),
        ("effects_work", "SELECT sequence FROM ps_intake_exec_effects WHERE run_id = 'run' AND state = 'SKIPPED' LIMIT 1"),
        ("undo_group_page", "SELECT sequence FROM ps_intake_exec_effects
            WHERE run_id = 'run' AND group_id = 'group' AND sequence < 200
                AND original_sequence IS NULL AND substr(drive_file_id, 1, 8) <> ':folder:'
                AND state IN ('DRIVE_CONFIRMED', 'ARMED', 'SENT_UNPROVED', 'DIVERGED')
            ORDER BY sequence DESC LIMIT 20"),
        ("effects_group", "SELECT sequence FROM ps_intake_exec_effects WHERE run_id = 'run' AND group_id = 'group'
            AND sequence > 0 ORDER BY sequence LIMIT 50"),
        ("effects_file", "SELECT run_id, sequence FROM ps_intake_exec_effects WHERE drive_id = 'drive' AND drive_file_id = 'file'
            ORDER BY run_id, sequence LIMIT 50"),
        ("effects_inverse", "SELECT sequence FROM ps_intake_exec_effects WHERE run_id = 'run' AND original_sequence = 1"),
        ("claims_effect", "SELECT run_id, sequence FROM ps_intake_exec_claims WHERE run_id = 'run' AND sequence = 1"),
        ("items_archive_page", "SELECT sequence FROM ps_intake_exec_items WHERE review_id = 'review'
            AND action = 'ARCHIVE_IDENTICAL' AND reason_code IS NULL AND sequence > 0 ORDER BY sequence LIMIT 200"),
    ] {
        let (exec, prefix, column) = if let Some(tx) = tx.as_mut() {
            (SqlExec::Tx(tx), "EXPLAIN", "QUERY PLAN")
        } else {
            (datastore.read_exec(), "EXPLAIN QUERY PLAN", "detail")
        };
        let plan = SqlRuntime::fetch_all(exec, &format!("{prefix} {statement}"), &[])
            .await.unwrap().iter().map(|row| row.text(column).unwrap()).collect::<Vec<_>>().join("\n");
        assert!(plan.contains(&format!("ps_intake_exec_{index}")), "{index}\n{plan}");
    }
}

on_both_engines_with_catalog!(execution_start_is_explicit_and_idempotent);

on_both_engines_with_catalog!(
    archive_scope_requires_all_roots_and_invalidates_approved_reviews,
    archive_discard_path_expires_reviews_and_rejects_stale_writes,
);

async fn archive_discard_path_expires_reviews_and_rejects_stale_writes(harness: &Harness) {
    use scryer_application::intake::archive_scope::{ArchiveRepository, LibraryDriveProof};
    use scryer_application::intake::execution_review::ReviewRepository;

    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        let fixture = ExecutionReviewFixture::new(harness).await;
        let store = &*fixture.store;
        let now = *fixture.clock.0.lock().unwrap();
        let connection = store.archive_drive("drive").await.unwrap();
        assert_eq!(connection.discard.path, "Downloads/Descartados");
        assert_eq!(connection.discard.version, 1);
        for root in store.binding_page(&connection, "", 100).await.unwrap() {
            store
                .save_library_drive_binding(
                    connection.clone(),
                    root,
                    LibraryDriveProof::OutsideDrive,
                )
                .await
                .unwrap();
        }
        let batch = execution_review_plan(store, "discard-version", &[], true, "drive").await;
        let review = fixture.start(&batch, "discard-version-review", now).await;
        let context = ReviewRepository::get(store, "owner", &review.id, now)
            .await
            .unwrap()
            .context
            .unwrap();
        let scope = context.archive_scope.clone().unwrap();
        assert!(scope.complete);
        assert!(store.binding_current(&context).await.unwrap());

        let updated = store
            .save_discard_path(
                connection.clone(),
                scope.clone(),
                vec![],
                "Downloads/Rejected".into(),
            )
            .await
            .unwrap();
        assert_eq!(updated.version, 2);
        assert!(!store.binding_current(&context).await.unwrap());
        let stale = store
            .save_discard_path(connection, scope, vec![], "Downloads/Overwritten".into())
            .await
            .unwrap_err();
        assert_eq!(
            stale.validation_reason(),
            Some(refusal::EXEC_VERSION_CHANGED)
        );
        assert_eq!(store.archive_drive("drive").await.unwrap().discard, updated);
        assert_eq!(fixture.gateway.writer_builds.load(Ordering::SeqCst), 0);
    })
    .await
    .expect("discard path version fixture finishes");
}

async fn archive_scope_requires_all_roots_and_invalidates_approved_reviews(harness: &Harness) {
    use scryer_application::intake::archive_scope::{
        ArchiveRepository, LibraryDriveProof, ProvenFolder,
    };
    use scryer_application::intake::execution::{Approval, Mode, Repository, RunState};
    use scryer_application::intake::execution_review::ReviewRepository;

    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        let fixture = ExecutionReviewFixture::new(harness).await;
        let store = &*fixture.store;
        let now = *fixture.clock.0.lock().unwrap();
        let insert_root = |id: &'static str, path: &'static str| async move {
            SqlRuntime::execute_write(
                &harness.datastore,
                "test_insert_intake_archive_root",
                "INSERT INTO library_roots
                    (id, library_id, path, normalized_path, is_default, created_at, updated_at)
                 VALUES ({}, 'movie_default_library', {}, {}, {}, {}, {})",
                vec![
                    text(id),
                    text(path),
                    text(path),
                    SqlArg::Bool(false),
                    store.time(now),
                    store.time(now),
                ],
            )
            .await
            .unwrap();
        };
        let connection = store.archive_drive("drive").await.unwrap();
        for seeded in store.binding_page(&connection, "", 100).await.unwrap() {
            store
                .save_library_drive_binding(
                    connection.clone(),
                    seeded,
                    LibraryDriveProof::OutsideDrive,
                )
                .await
                .unwrap();
        }
        insert_root("scope-root-a", "/fixtures/scope").await;
        let root = store
            .library_drive_binding(&connection, "scope-root-a")
            .await
            .unwrap();
        assert_eq!((root.version, root.verified), (0, false));
        let initial = store.binding_summary(&connection).await.unwrap();
        assert_eq!(initial.pending, 1);
        assert_eq!(initial.total, initial.ready + 1);

        let missing = ready_approval_review(&fixture, "missing-library-binding", now).await;
        let missing = ReviewRepository::get(store, "owner", &missing.id, now)
            .await
            .unwrap();
        assert!(
            !missing
                .context
                .as_ref()
                .unwrap()
                .archive_scope
                .as_ref()
                .unwrap()
                .complete
        );

        let saved = store
            .save_library_drive_binding(
                connection.clone(),
                root.clone(),
                LibraryDriveProof::OutsideDrive,
            )
            .await
            .unwrap();
        assert_eq!((saved.version, saved.verified), (1, true));
        assert_eq!(saved.matched_sample_count, Some(0));
        let summary = store.binding_summary(&connection).await.unwrap();
        assert_eq!(
            (summary.total, summary.ready, summary.pending),
            (initial.total, initial.total, 0)
        );
        insert_root("scope-proof", "/fixtures/proof-count").await;
        let proof_root = store
            .library_drive_binding(&connection, "scope-proof")
            .await
            .unwrap();
        let proved = store
            .save_library_drive_binding(
                connection.clone(),
                proof_root,
                LibraryDriveProof::Folder(ProvenFolder {
                    id: "proof-folder".into(),
                    ancestry: "fixture-ancestry".into(),
                    sparse_count: None,
                    matched_sample_count: Some(2),
                }),
            )
            .await
            .unwrap();
        assert_eq!(proved.matched_sample_count, Some(2));
        let reread = store
            .library_drive_binding(&connection, "scope-proof")
            .await
            .unwrap();
        assert_eq!(reread.matched_sample_count, Some(2));
        harness
            .exec("DELETE FROM library_roots WHERE id = 'scope-proof'", vec![])
            .await;
        let conflict = store
            .save_library_drive_binding(connection.clone(), root, LibraryDriveProof::OutsideDrive)
            .await
            .unwrap_err();
        assert_eq!(
            conflict.validation_reason(),
            Some(refusal::EXEC_VERSION_CHANGED)
        );
        assert!(
            !store
                .binding_current(&missing.context.unwrap())
                .await
                .unwrap()
        );

        let review = ready_approval_review(&fixture, "proved-library-binding", now).await;
        let mut execution = store
            .seal(
                "owner",
                &Approval {
                    preview_id: review.id,
                    expected_plan_version: review.plan_version,
                    expected_selection_version: review.selection_version,
                    mode: Mode::AllEligible,
                    request_id: "approve-with-scope".into(),
                },
                &["library".into()],
                now,
            )
            .await
            .unwrap();
        while execution.state == RunState::Copying {
            execution = store.copy_page("owner", &execution.id, now).await.unwrap();
        }
        assert_eq!(execution.state, RunState::Approved);
        let approved =
            ReviewRepository::get(store, "owner", execution.review_id.as_ref().unwrap(), now)
                .await
                .unwrap()
                .context
                .unwrap();
        assert!(approved.archive_scope.as_ref().unwrap().complete);
        assert!(store.binding_current(&approved).await.unwrap());
        insert_root("scope-root-b", "/fixtures/second").await;
        assert!(!store.binding_current(&approved).await.unwrap());
        assert_eq!(fixture.gateway.writer_builds.load(Ordering::SeqCst), 0);

        let page = store
            .binding_page(&connection, "scope-root-a", 1)
            .await
            .unwrap();
        assert_eq!(page[0].root_id, "scope-root-b");
        assert_eq!((page[0].version, page[0].verified), (0, false));
        assert_eq!(
            store
                .library_drive_binding(&connection, "scope-root-a")
                .await
                .unwrap(),
            saved
        );
    })
    .await
    .expect("archive scope fixture finishes");
}

async fn execution_start_is_explicit_and_idempotent(harness: &Harness) {
    use scryer_application::intake::execution::{
        Approval, Command, Control, Mode, Repository, RunState,
    };

    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        let fixture = ExecutionReviewFixture::new(harness).await;
        let store = &*fixture.store;
        let now = *fixture.clock.0.lock().unwrap();
        let review = ready_approval_review(&fixture, "explicit-start", now).await;
        let libraries = vec!["library".to_owned()];
        let mut run = store
            .seal(
                "owner",
                &Approval {
                    preview_id: review.id,
                    expected_plan_version: review.plan_version,
                    expected_selection_version: review.selection_version,
                    mode: Mode::AllEligible,
                    request_id: "seal-explicit-start".into(),
                },
                &libraries,
                now,
            )
            .await
            .unwrap();
        while run.state == RunState::Copying {
            run = store.copy_page("owner", &run.id, now).await.unwrap();
        }
        assert_eq!(run.state, RunState::Approved);
        assert!(store.next_dispatch(now).await.unwrap().is_none());

        let start = Control {
            id: run.id.clone(),
            expected_version: run.version,
            command: Command::Start {
                request_id: "start-once".into(),
            },
        };
        let (left, right) = tokio::join!(
            store.control("owner", &libraries, &start, now),
            store.control("owner", &libraries, &start, now),
        );
        let left = left.unwrap();
        let right = right.unwrap();
        assert_eq!(left.id, right.id);
        assert_eq!(left.state, RunState::Queued);
        assert_eq!(left.version, right.version);
        assert_eq!(left.version, run.version + 1);
        assert_eq!(left.effect_count, run.effect_count);
        let work = store.next_dispatch(now).await.unwrap().unwrap();
        assert_eq!(work.cursor, 0);
        assert_eq!(work.effects[0].sequence, 1);
        assert_eq!(
            work.effects[0].state,
            scryer_application::intake::execution::EffectState::Pending
        );

        let pause = Control {
            id: run.id.clone(),
            expected_version: left.version,
            command: Command::Pause,
        };
        let paused = store
            .control("owner", &libraries, &pause, now)
            .await
            .unwrap();
        assert_eq!(paused.state, RunState::Paused);
        assert!(store.next_dispatch(now).await.unwrap().is_none());
        assert_eq!(
            store
                .control("owner", &libraries, &start, now)
                .await
                .unwrap()
                .state,
            RunState::Paused,
        );
        assert_eq!(
            store
                .control("owner", &libraries, &pause, now)
                .await
                .unwrap_err()
                .validation_reason(),
            Some(refusal::EXEC_VERSION_CHANGED),
        );
    })
    .await
    .expect("execution control fixture finishes");
}

on_both_engines_with_catalog!(execution_arm_survives_restart_and_keeps_file_claims);

on_both_engines_with_catalog!(archive_catalog_uses_dispersed_titles_and_exact_suffixes);

async fn archive_catalog_uses_dispersed_titles_and_exact_suffixes(harness: &Harness) {
    use scryer_application::intake::archive_scope::{
        ArchiveRepository, CatalogSample, LibraryDriveProof, ProvenFolder,
    };
    use scryer_application::intake::execution::{Approval, Mode, Repository};
    use scryer_application::intake::execution_review::Proof;

    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        let fixture = ExecutionReviewFixture::new(harness).await;
        let store = &*fixture.store;
        let at = *fixture.clock.0.lock().unwrap();
        harness.exec(
            "INSERT INTO library_roots (id, library_id, path, normalized_path, is_default, created_at, updated_at)
             VALUES ('sample-root', 'movie_default_library', '/fixtures/sample', '/fixtures/sample', {}, {}, {})",
            vec![SqlArg::Bool(false), store.time(at), store.time(at)],
        ).await;
        for title in ["A", "M", "Z"] {
            harness.exec(
                "INSERT INTO titles (id, library_id, root_folder_id, name, facet, created_at)
                 VALUES ({}, 'movie_default_library', 'sample-root', {}, 'movie', {})",
                vec![text(title), text(title), store.time(at)],
            ).await;
        }
        let drive = store.archive_drive("drive").await.unwrap();
        let root = store.library_drive_binding(&drive, "sample-root").await.unwrap();
        let proof = |count| LibraryDriveProof::Folder(ProvenFolder {
            id: "protected-folder".into(), ancestry: "fixture-ancestry".into(),
            sparse_count: Some(count),
            matched_sample_count: None,
        });
        let empty = store.save_library_drive_binding(drive.clone(), root, proof(0)).await.unwrap();
        assert!(empty.verified);
        assert_eq!(empty.sparse_count, Some(0));
        let empty = store.save_library_drive_binding(drive.clone(), empty, LibraryDriveProof::EmptyOutsideDrive).await.unwrap();
        assert!(empty.verified);
        assert_eq!(empty.folder_id, None);
        assert_eq!(empty.sparse_count, Some(0));
        harness.exec(
            "INSERT INTO media_files (id, title_id, file_path, size_bytes, created_at)
             VALUES ('a-00', 'A', '/fixtures/sample/A/00.mkv', 10, {})",
            vec![store.time(at)],
        ).await;
        let stale = store.library_drive_binding(&drive, "sample-root").await.unwrap();
        assert!(!stale.verified);
        let summary = store.binding_summary(&drive).await.unwrap();
        assert_eq!(summary.ready, 0);
        let singleton = store.save_library_drive_binding(drive.clone(), stale, proof(1)).await.unwrap();
        assert_eq!(singleton.sparse_count, Some(1));
        assert!(singleton.verified);
        let wrong_file = LibraryDriveProof::SingleFileOutsideDrive(CatalogSample {
            path: "A/wrong.mkv".into(), size: 10,
        });
        let refused = store.save_library_drive_binding(drive.clone(), singleton.clone(), wrong_file).await.unwrap_err();
        assert_eq!(refused.validation_reason(), Some(refusal::EXEC_REVIEW_STALE));
        let single_file = LibraryDriveProof::SingleFileOutsideDrive(CatalogSample {
            path: "A/00.mkv".into(), size: 10,
        });
        let singleton = store.save_library_drive_binding(drive.clone(), singleton, single_file).await.unwrap();
        assert!(singleton.verified);
        assert_eq!(singleton.folder_id, None);
        assert_eq!(singleton.sparse_count, Some(1));
        let mut paths = (1..=24).map(|n| ("A", format!("A/{n:02}.mkv"))).collect::<Vec<_>>();
        paths.extend([("M", "M/Middle.mkv".into()), ("Z", "Z/Last.mkv".into())]);
        let (values, args): (Vec<_>, Vec<_>) = paths.iter().enumerate().map(|(n, (title, path))| {
            ("({}, {}, {}, 10, {})", [
                text(format!("catalog-sample-{n}")), text(*title),
                text(format!("/fixtures/sample/{path}")), store.time(at),
            ])
        }).unzip();
        harness.exec(
            &format!("INSERT INTO media_files (id, title_id, file_path, size_bytes, created_at)
                VALUES {}", values.join(", ")),
            args.into_iter().flatten().collect(),
        ).await;
        let root = store.library_drive_binding(&drive, "sample-root").await.unwrap();
        assert!(!root.verified);
        assert_eq!(root.sparse_count, Some(1));
        let review = ready_approval_review(&fixture, "sparse-binding-stale", at).await;
        let blocked = store.seal("owner", &Approval {
            preview_id: review.id, expected_plan_version: review.plan_version,
            expected_selection_version: review.selection_version, mode: Mode::AllEligible,
            request_id: "sparse-binding-stale".into(),
        }, &["library".into()], at).await.unwrap_err();
        assert_eq!(blocked.validation_reason(), Some(refusal::EXEC_ROOT_BINDING_REQUIRED));

        let sample = store.binding_sample(&root).await.unwrap();
        assert_eq!(
            sample.iter().map(|file| file.path.as_str()).collect::<Vec<_>>(),
            ["A/00.mkv", "M/Middle.mkv", "Z/Last.mkv"],
        );
        let mut source = Proof {
            id: "source".into(), name: "Middle.mkv".into(), path: "Copy/M/Middle.mkv".into(),
            parent_id: None, mime_type: None, version: None, md5: None, size: Some(10),
        };
        let wrong_size = Proof { size: Some(11), ..source.clone() };
        let matches = store.catalog_path_matches("drive", &[(1, &source), (2, &wrong_size)]).await.unwrap();
        assert_eq!(matches[&1][0].relative_path, "M/Middle.mkv");
        assert!(!matches.contains_key(&2));
        source.path = "Copy/Am/Middle.mkv".into();
        assert!(store.catalog_path_matches("drive", &[(3, &source)]).await.unwrap().is_empty());

        harness.exec(
            "INSERT INTO media_files (id, title_id, file_path, size_bytes, created_at)
             VALUES ('nfd', 'M', {}, 10, {}), ('nfc', 'M', {}, 10, {})",
            vec![
                text("/fixtures/sample/E\u{301}te\u{301}/Re\u{301}sume\u{301}.mkv"), store.time(at),
                text("/fixtures/sample/Été/Résumé.mkv"), store.time(at),
            ],
        ).await;
        source.path = "Copy/Été/Résumé.mkv".into();
        let matches = store.catalog_path_matches("drive", &[(4, &source)]).await.unwrap();
        assert_eq!(matches[&4].len(), 2);
        for path in ["Été/Résumé.mkv", "E\u{301}te\u{301}/Re\u{301}sume\u{301}.mkv"] {
            assert!(matches[&4].iter().any(|entry| entry.relative_path == path));
        }
    }).await.expect("catalog sample fixture finishes");
}

on_both_engines_with_catalog!(execution_undo_reverses_proved_effects_once);

async fn execution_undo_reverses_proved_effects_once(harness: &Harness) {
    use scryer_application::intake::archive_scope::{ArchiveRepository, LibraryDriveProof};
    use scryer_application::intake::execution::{
        Approval, Command, Control, EffectState, Mode, Repository, RunState,
        undo::{UndoRequest, UndoScope},
        worker::{Change, Next, Receipt},
    };
    tokio::time::timeout(std::time::Duration::from_secs(45), async {
        let fixture = ExecutionReviewFixture::new(harness).await;
        let store = &*fixture.store;
        let now = *fixture.clock.0.lock().unwrap();
        allow_fixture_dispatch(harness, store, now).await;
        let libraries = vec!["library".into()];
        let connection = store.archive_drive("drive").await.unwrap();
        for root in store.binding_page(&connection, "", 100).await.unwrap() {
            store.save_library_drive_binding(connection.clone(), root, LibraryDriveProof::OutsideDrive).await.unwrap();
        }
        let scope_before_rename = store.archive_scope(&connection).await.unwrap();
        assert!(scope_before_rename.complete);
        let review = ready_approval_review(&fixture, "undo", now).await;
        let mut run = store.seal("owner", &Approval {
            preview_id: review.id, expected_plan_version: review.plan_version,
            expected_selection_version: review.selection_version, mode: Mode::AllEligible,
            request_id: "approve-undo-fixture".into(),
        }, &libraries, now).await.unwrap();
        while run.state == RunState::Copying {
            run = store.copy_page("owner", &run.id, now).await.unwrap();
        }
        store.control("owner", &libraries, &Control {
            id: run.id.clone(), expected_version: run.version,
            command: Command::Start { request_id: "start-undo-fixture".into() },
        }, now).await.unwrap();
        SqlRuntime::execute_write(&harness.datastore, "fixture_undo_second_group",
            "UPDATE ps_intake_exec_effects SET group_id = {} WHERE run_id = {} AND sequence IN (3, 4)",
            vec![text("uncertain-group"), text(&run.id)],
        ).await.unwrap();
        for _ in 0..3 {
            let pending = store.next_dispatch(now).await.unwrap().unwrap();
            assert!(store.checkpoint(&pending, pending.effects.first(), Change::Prepare).await.unwrap());
            let prepared = store.next_dispatch(now).await.unwrap().unwrap();
            let mut receipt = Receipt {
                attempt: 1,
                progress: Default::default(),
                armed_at: now, parent_id: "archive".into(), parent_name: "Descartados".into(),
                parent_parent_id: Some("drive-root".into()), earlier_uncertain: false,
                after: None, folder_id: None,
            };
            assert!(store.checkpoint(&prepared, prepared.effects.first(), Change::Arm(receipt.clone())).await.unwrap());
            let armed = store.next_dispatch(now).await.unwrap().unwrap();
            let mut after = armed.effects[0].intent.snapshot.before.clone();
            after.parent_id = Some("archive".into());
            after.path = armed.effects[0].intent.snapshot.destination_path.clone().unwrap();
            after.version = Some("8".into());
            receipt.after = Some(after);
            assert!(store.checkpoint(&armed, armed.effects.first(), Change::Record {
                state: EffectState::DriveConfirmed, reason: None, receipt: Some(receipt),
                next: Next::Advance(now),
            }).await.unwrap());
        }
        let pending = store.next_dispatch(now).await.unwrap().unwrap();
        assert!(store.checkpoint(&pending, pending.effects.first(), Change::Prepare).await.unwrap());
        let prepared = store.next_dispatch(now).await.unwrap().unwrap();
        let receipt = Receipt { attempt: 1, progress: Default::default(), armed_at: now, parent_id: "archive".into(), parent_name: "Descartados".into(),
            parent_parent_id: Some("drive-root".into()), earlier_uncertain: false, after: None, folder_id: None };
        assert!(store.checkpoint(&prepared, prepared.effects.first(), Change::Arm(receipt.clone())).await.unwrap());
        let armed = store.next_dispatch(now).await.unwrap().unwrap();
        assert!(store.checkpoint(&armed, armed.effects.first(), Change::Record {
            state: EffectState::SentUnproved, reason: Some(refusal::EXEC_EFFECT_UNCERTAIN),
            receipt: Some(receipt), next: Next::Pause,
        }).await.unwrap());
        let paused = store.get("owner", &run.id).await.unwrap();
        let scope = UndoScope { run_id: run.id.clone(), group_id: Some("group".into()) };
        let preview = store.undo_page("owner", &scope, i64::MAX, 1, true).await.unwrap();
        assert_eq!(preview.file_count, Some(2));
        assert_eq!(preview.items.len(), 1);
        assert_eq!(preview.items[0].sequence, 2);
        assert_eq!(preview.items[0].reason, None);
        let scope = UndoScope { run_id: run.id.clone(), group_id: None };
        let preview = store.undo_page("owner", &scope, i64::MAX, 4, true).await.unwrap();
        assert_eq!(preview.file_count, Some(2));
        assert_eq!(preview.items[0].sequence, 4);
        assert_eq!(preview.items[1].sequence, 3);
        assert!(preview.items[..2].iter().all(|item| item.reason.as_deref() == Some(refusal::UNDO_GROUP_UNCERTAIN)));
        let request = UndoRequest { scope, expected_version: paused.version, request_id: "undo-once".into() };
        // Renaming a library reinserts the same roots with fresh timestamps.
        SqlRuntime::execute_write(&harness.datastore, "rename_fixture_library",
            "UPDATE library_roots SET created_at = {}, updated_at = {}",
            vec![store.time(now + chrono::TimeDelta::seconds(1)), store.time(now + chrono::TimeDelta::seconds(1))],
        ).await.unwrap();
        assert_eq!(store.archive_scope(&connection).await.unwrap(), scope_before_rename);

        SqlRuntime::execute_write(&harness.datastore, "rotate_fixture_credential",
            "UPDATE ps_drive_accounts SET credential_revision = 2 WHERE id = 'catalogue-account'",
            vec![],
        ).await.unwrap();
        SqlRuntime::execute_write(&harness.datastore, "enable_fixture_write",
            "INSERT INTO ps_drive_write_access
                (account_id, revision, credential_revision, enabled_by, enabled_at)
             VALUES ('catalogue-account', 2, 2, 'owner', {})
             ON CONFLICT (account_id) DO UPDATE SET credential_revision = 2, revision = 2",
            vec![store.time(now)],
        ).await.unwrap();
        let renewed = store.archive_drive("drive").await.unwrap();
        for root in store.binding_page(&renewed, "", 100).await.unwrap() {
            store.save_library_drive_binding(renewed.clone(), root, LibraryDriveProof::OutsideDrive).await.unwrap();
        }
        let current_scope = store.archive_scope(&renewed).await.unwrap();
        let entries = store.profile_entry_ids("drive").await.unwrap();
        let new_discard = store.save_discard_path(
            renewed, current_scope, entries, "Downloads/Rejected".into(),
        ).await.unwrap();

        // Reconnecting another Google user can retain the same local account ID.
        SqlRuntime::execute_write(&harness.datastore, "replace_fixture_google_user",
            "UPDATE ps_drive_accounts SET key_id = 'different-user' WHERE id = 'catalogue-account'",
            vec![],
        ).await.unwrap();
        assert_eq!(store.confirm_undo("owner", &libraries, &request, now).await.unwrap_err()
            .validation_reason(), Some(refusal::EXEC_REVIEW_STALE));
        SqlRuntime::execute_write(&harness.datastore, "restore_fixture_google_user",
            "UPDATE ps_drive_accounts SET key_id = 'fixture' WHERE id = 'catalogue-account'",
            vec![],
        ).await.unwrap();

        let abandoned = store.confirm_undo("owner", &libraries, &UndoRequest {
            request_id: "undo-diverged".into(), ..request.clone()
        }, now).await.unwrap();
        let abandoned = store.copy_page("owner", &abandoned.id, now).await.unwrap();
        assert_eq!(store.control("owner", &libraries, &Control {
            id: abandoned.id.clone(), expected_version: abandoned.version,
            command: Command::CloseDiverged,
        }, now).await.unwrap_err().validation_reason(), Some(refusal::EXEC_STATE));
        let head = store.next_dispatch(now).await.unwrap().unwrap();
        assert_eq!(head.id, abandoned.id);
        assert!(store.checkpoint(&head, head.effects.first(), Change::Prepare).await.unwrap());
        let prepared = store.next_dispatch(now).await.unwrap().unwrap();
        let receipt = Receipt {
            attempt: 1,
            progress: Default::default(),
            armed_at: now, parent_id: "entry".into(), parent_name: "Incoming".into(),
            parent_parent_id: Some("drive-root".into()), earlier_uncertain: false,
            after: None, folder_id: None,
        };
        assert!(store.checkpoint(&prepared, prepared.effects.first(), Change::Arm(receipt.clone())).await.unwrap());
        let armed = store.next_dispatch(now).await.unwrap().unwrap();
        assert!(store.checkpoint(&armed, armed.effects.first(), Change::Record {
            state: EffectState::Diverged, reason: Some(refusal::EXEC_EFFECT_DIVERGED),
            receipt: Some(receipt), next: Next::Pause,
        }).await.unwrap());
        let diverged = store.get("owner", &abandoned.id).await.unwrap();
        let closed = store.control("owner", &libraries, &Control {
            id: diverged.id.clone(), expected_version: diverged.version,
            command: Command::CloseDiverged,
        }, now).await.unwrap();
        assert!(closed.state.is_closed());
        let preserved = store.effects(&closed.id, None, 0, 1).await.unwrap().remove(0);
        assert_eq!(preserved.state, EffectState::Diverged);
        assert_eq!(preserved.receipt.unwrap().parent_id, "entry");
        // The next inverse will have to reserve the same file and names.
        let original = store.get("owner", &run.id).await.unwrap();
        let request = UndoRequest { expected_version: original.version, ..request };
        let (first, duplicate) = tokio::join!(
            store.confirm_undo("owner", &libraries, &request, now),
            store.confirm_undo("owner", &libraries, &request, now),
        );
        let first = first.unwrap();
        assert_eq!(first.id, duplicate.unwrap().id);
        let locked = store.get("owner", &run.id).await.unwrap();
        assert_eq!(store.control("owner", &libraries, &Control {
            id: run.id.clone(), expected_version: locked.version, command: Command::Cancel,
        }, now).await.unwrap_err().validation_reason(), Some(refusal::UNDO_ALREADY_PENDING));
        let restarted = IntakeStore::new(harness.datastore.clone());
        let queued = restarted.copy_page("owner", &first.id, now).await.unwrap();
        assert_eq!(queued.state, RunState::Queued);
        let work = restarted.next_dispatch(now).await.unwrap().unwrap();
        assert_eq!(work.id, queued.id);
        assert_eq!(work.binding.credential_revision, 2);
        assert_eq!(work.binding.write_revision, Some(2));
        assert_eq!(work.binding.undo_discard.as_deref(), Some("Downloads/Descartados"));
        let current = work.binding.context.unwrap();
        assert!(scryer_application::intake::execution_review::ReviewRepository::binding_current(store, &current).await.unwrap());
        assert_eq!(current.archive_scope.unwrap().discard, new_discard);
        let effects = restarted.effects(&queued.id, None, 0, 3).await.unwrap();
        assert_eq!(effects.len(), 2);
        assert_eq!(effects[0].original_sequence, Some(2));
        assert_eq!(effects[1].original_sequence, Some(1));
        assert_eq!(effects[0].intent.snapshot.before.version.as_deref(), Some("8"));
        assert_eq!(effects[0].intent.undo_destination.as_ref().unwrap().parent_id.as_deref(), Some("entry"));
        for expected in [2, 1] {
            let pending = restarted.next_dispatch(now).await.unwrap().unwrap();
            assert_eq!(pending.effects[0].original_sequence, Some(expected));
            assert!(restarted.checkpoint(&pending, pending.effects.first(), Change::Prepare).await.unwrap());
            let prepared = restarted.next_dispatch(now).await.unwrap().unwrap();
            let mut receipt = Receipt {
                attempt: 1,
                progress: Default::default(),
                armed_at: now, parent_id: "entry".into(), parent_name: "Incoming".into(),
                parent_parent_id: Some("drive-root".into()), earlier_uncertain: false,
                after: None, folder_id: None,
            };
            assert!(restarted.checkpoint(&prepared, prepared.effects.first(), Change::Arm(receipt.clone())).await.unwrap());
            // A restart after arming the inverse must still have its original
            // sequence, and the original marker only appears with proof.
            let armed = store.next_dispatch(now).await.unwrap().unwrap();
            assert_eq!(armed.effects[0].state, EffectState::Armed);
            assert_eq!(armed.effects[0].original_sequence, Some(expected));
            let before_commit = store.effects(&run.id, None, expected - 1, 1).await.unwrap();
            assert!(before_commit[0].undone_by_run_id.is_none());
            let mut after = armed.effects[0].intent.undo_destination.clone().unwrap();
            after.version = Some("9".into());
            receipt.after = Some(after);
            let proved = Change::Record { state: EffectState::DriveConfirmed, reason: None,
                receipt: Some(receipt), next: Next::Advance(now) };
            if expected == 2 {
                fail_intake_run_checkpoint(harness, true).await;
                assert!(store.checkpoint(&armed, armed.effects.first(), proved.clone()).await.is_err());
                let rolled_back = restarted.next_dispatch(now).await.unwrap().unwrap();
                assert_eq!(rolled_back.effects[0].state, EffectState::Armed);
                let unlinked = restarted.effects(&run.id, None, expected - 1, 1).await.unwrap();
                assert!(unlinked[0].undone_by_run_id.is_none());
                fail_intake_run_checkpoint(harness, false).await;
            }
            assert!(store.checkpoint(&armed, armed.effects.first(), proved.clone()).await.unwrap());
            assert!(!restarted.checkpoint(&armed, armed.effects.first(), proved).await.unwrap());
            let after_commit = restarted.effects(&run.id, None, expected - 1, 1).await.unwrap();
            assert_eq!(after_commit[0].undone_by_run_id.as_deref(), Some(queued.id.as_str()));
        }
        let exhausted = store.next_dispatch(now).await.unwrap().unwrap();
        assert!(exhausted.effects.is_empty());
        assert!(store.checkpoint(&exhausted, None, Change::Close(now)).await.unwrap());
        let same = store.confirm_undo("owner", &libraries, &request, now).await.unwrap();
        assert_eq!(same.id, queued.id);
        assert_eq!(same.state, RunState::Done);
        let fresh = store.get("owner", &run.id).await.unwrap();
        let second = UndoRequest { expected_version: fresh.version, request_id: "undo-again".into(), ..request };
        assert_eq!(store.confirm_undo("owner", &libraries, &second, now).await.unwrap_err().validation_reason(),
            Some(refusal::UNDO_NOT_AVAILABLE));
        let untouched = store.effects(&run.id, None, 4, 1).await.unwrap();
        assert_eq!(untouched[0].state, EffectState::Pending);
        assert!(untouched[0].undone_by_run_id.is_none());
        assert_eq!(fixture.gateway.writer_builds.load(Ordering::SeqCst), 0);
        assert_eq!(fixture.gateway.files[3].parents, ["entry"]);
        assert_eq!(fixture.gateway.files[4].version, Some(7));
    }).await.expect("undo journal fixture finishes");
}

on_both_engines_with_catalog!(journal_prune_expires_undo_before_removing_its_first_page);

async fn journal_prune_expires_undo_before_removing_its_first_page(harness: &Harness) {
    use scryer_application::intake::execution::{
        Approval, Command, Control, Mode, Repository, RunState,
        undo::{UndoRequest, UndoScope},
    };

    tokio::time::timeout(std::time::Duration::from_secs(45), async {
        let fixture = ExecutionReviewFixture::new(harness).await;
        let store = &*fixture.store;
        let now = *fixture.clock.0.lock().unwrap();
        let libraries = vec!["library".into()];
        let review = ready_approval_review(&fixture, "prune-execution", now).await;
        let mut run = store
            .seal(
                "owner",
                &Approval {
                    preview_id: review.id,
                    expected_plan_version: review.plan_version,
                    expected_selection_version: review.selection_version,
                    mode: Mode::AllEligible,
                    request_id: "approve-prune-fixture".into(),
                },
                &libraries,
                now,
            )
            .await
            .unwrap();
        while run.state == RunState::Copying {
            run = store.copy_page("owner", &run.id, now).await.unwrap();
        }
        assert!(run.effect_count > 200);
        harness
            .exec(
                "UPDATE ps_intake_exec_runs SET state = 'DONE', closed_at = {} WHERE id = {}",
                vec![store.time(now), text(&run.id)],
            )
            .await;
        harness.exec(
            "INSERT INTO ps_intake_exec_runs (id, owner_id, batch_id, parent_run_id, request_id,
                request_body, library_ids, binding, state, created_at, next_run_at)
             SELECT 'active-inverse', owner_id, batch_id, id, 'active-inverse', {},
                library_ids, binding, 'COPYING', created_at, created_at
             FROM ps_intake_exec_runs WHERE id = {}",
            vec![text("{}"), text(&run.id)],
        ).await;

        let cutoff = now + chrono::TimeDelta::seconds(1);
        assert!(!store.prune_journal_chunk(cutoff).await.unwrap());
        store
            .control(
                "owner",
                &libraries,
                &Control {
                    id: "active-inverse".into(),
                    expected_version: 1,
                    command: Command::Cancel,
                },
                now,
            )
            .await
            .unwrap();
        assert!(store.prune_journal_chunk(cutoff).await.unwrap()); // Closed inverse.
        assert!(store.prune_journal_chunk(cutoff).await.unwrap()); // First original page.
        assert_eq!(
            store.effects(&run.id, None, 0, 1).await.unwrap()[0].sequence,
            201
        );
        let scope = UndoScope {
            run_id: run.id.clone(),
            group_id: None,
        };
        assert_eq!(
            store
                .undo_page("owner", &scope, i64::MAX, 1, false)
                .await
                .err()
                .unwrap()
                .validation_reason(),
            Some(refusal::UNDO_EXPIRED)
        );
        let expired = store.get("owner", &run.id).await.unwrap();
        assert!(expired.undo_expired);
        assert_eq!(
            store
                .confirm_undo(
                    "owner",
                    &libraries,
                    &UndoRequest {
                        scope,
                        expected_version: expired.version,
                        request_id: "forbidden-partial-undo".into(),
                    },
                    now
                )
                .await
                .unwrap_err()
                .validation_reason(),
            Some(refusal::UNDO_EXPIRED)
        );
        while store.prune_journal_chunk(cutoff).await.unwrap() {}
        assert!(store.get("owner", &run.id).await.is_err());
    })
    .await
    .expect("journal prune fixture finishes");
}

async fn execution_arm_survives_restart_and_keeps_file_claims(harness: &Harness) {
    use chrono::SubsecRound;
    use scryer_application::intake::execution::{
        Approval, Command, Control, EffectState, Mode, Repository, RunState,
        worker::{Change, Next, Receipt},
    };
    tokio::time::timeout(std::time::Duration::from_secs(45), async {
        let fixture = ExecutionReviewFixture::new(harness).await;
        let store = &*fixture.store;
        let now = fixture.clock.0.lock().unwrap().trunc_subsecs(3);
        allow_fixture_dispatch(harness, store, now).await;
        let libraries = vec!["library".to_owned()];
        let mut runs = Vec::new();
        for name in ["first", "same-file", "same-survivor"] {
            let review = ready_approval_review(&fixture, name, now).await;
            let mut run = store.seal("owner", &Approval {
                preview_id: review.id,
                expected_plan_version: review.plan_version,
                expected_selection_version: review.selection_version,
                mode: Mode::AllEligible,
                request_id: name.into(),
            }, &libraries, now).await.unwrap();
            while run.state == RunState::Copying {
                run = store.copy_page("owner", &run.id, now).await.unwrap();
            }
            runs.push(run);
        }
        let start = |run: &scryer_application::intake::execution::Run| Control {
            id: run.id.clone(),
            expected_version: run.version,
            command: Command::Start { request_id: "start".into() },
        };
        store.control("owner", &libraries, &start(&runs[0]), now).await.unwrap();
        let pending = store.next_dispatch(now).await.unwrap().unwrap();
        assert_eq!(pending.effects[0].state, EffectState::Pending);
        assert!(store.checkpoint(&pending, pending.effects.first(), Change::Prepare).await.unwrap());
        let restarted = IntakeStore::new(harness.datastore.clone());
        let prepared = restarted.next_dispatch(now).await.unwrap().unwrap();
        assert_eq!(prepared.effects[0].state, EffectState::Prepared);
        let due = now + chrono::TimeDelta::seconds(5);
        assert!(restarted.checkpoint(&prepared, prepared.effects.first(), Change::Defer {
            reason: drive::UNAVAILABLE, due,
        }).await.unwrap());
        let idle = restarted.next_dispatch(now).await.unwrap().unwrap();
        assert!(idle.effects.is_empty());
        assert_eq!(idle.due, due);
        assert_eq!(idle.attempts, 1);
        assert_eq!(idle.version, prepared.version + 1);
        let prepared = restarted.next_dispatch(due).await.unwrap().unwrap();
        assert_eq!(prepared.effects[0].state, EffectState::Prepared);
        assert_eq!(prepared.effects[0].sequence, 1);
        let now = due;
        let receipt = Receipt {
            attempt: 1,
            progress: Default::default(),
            armed_at: now,
            parent_id: "archive".into(),
            parent_name: "Descartados".into(),
            parent_parent_id: Some("drive-root".into()),
            earlier_uncertain: false,
            after: None,
            folder_id: None,
        };
        assert!(restarted.checkpoint(&prepared, prepared.effects.first(), Change::Arm(receipt.clone())).await.unwrap());
        assert!(!store.checkpoint(&prepared, prepared.effects.first(), Change::Arm(receipt.clone())).await.unwrap());
        let armed = store.next_dispatch(now).await.unwrap().unwrap();
        assert_eq!(armed.state, RunState::Reconciling);
        assert_eq!(armed.effects[0].state, EffectState::Armed);
        let armed_before_loss = armed.effects[0].receipt.clone();
        assert!(store.checkpoint(&armed, armed.effects.first(), Change::Record {
            state: EffectState::SentUnproved,
            reason: Some(refusal::EXEC_EFFECT_UNCERTAIN),
            receipt: Some(receipt),
            next: Next::Reconcile(now + chrono::TimeDelta::seconds(5)),
        }).await.unwrap());

        let mut distinct = store.effects(&runs[2].id, None, 0, 1).await.unwrap().remove(0).intent;
        distinct.snapshot.before.id = "different-source".into();
        distinct.snapshot.before.name = "Different source.mkv".into();
        SqlRuntime::execute_write(&harness.datastore, "fixture_intake_distinct_source",
            "UPDATE ps_intake_exec_effects SET intent = {}, drive_file_id = {} WHERE run_id = {} AND sequence = 1",
            vec![serialize(&distinct).unwrap(), text("different-source"), text(&runs[2].id)],
        ).await.unwrap();
        for run in &runs[1..] {
            store.control("owner", &libraries, &start(run), now).await.unwrap();
            let contending = store.next_dispatch(now).await.unwrap().unwrap();
            assert_eq!(contending.id, run.id);
            assert!(!store.checkpoint(&contending, contending.effects.first(), Change::Prepare).await.unwrap());
            let held = store.get("owner", &run.id).await.unwrap();
            assert_eq!(held.state, RunState::Paused);
            assert_eq!(held.reason.as_deref(), Some(refusal::EXEC_ITEM_BUSY));
        }
        let unproved = restarted.next_dispatch(now + chrono::TimeDelta::seconds(5)).await.unwrap().unwrap();
        assert_eq!(unproved.id, runs[0].id);
        assert_eq!(unproved.effects[0].state, EffectState::SentUnproved);
        let at_retry = now + chrono::TimeDelta::minutes(10);
        fixture.set_time(at_retry);
        let mut retry = unproved.effects[0].receipt.clone().unwrap();
        assert!(restarted.checkpoint(&unproved, unproved.effects.first(), Change::Record {
            state: EffectState::SentUnproved, reason: Some(refusal::EXEC_RETRY_READY),
            receipt: Some(retry.clone()), next: Next::Pause,
        }).await.unwrap());
        assert!(restarted.next_dispatch(at_retry).await.unwrap().is_none());
        let paused = store.get("owner", &runs[0].id).await.unwrap();
        let current_time = *fixture.clock.0.lock().unwrap();
        store.control("owner", &libraries, &Control {
            id: paused.id, expected_version: paused.version, command: Command::Resume,
        }, current_time).await.unwrap();
        let queued = restarted.next_dispatch(at_retry).await.unwrap().unwrap();
        assert_eq!(queued.state, RunState::Queued);
        retry.earlier_uncertain = true;
        retry.attempt += 1;
        retry.progress = Default::default();
        retry.armed_at = at_retry - chrono::TimeDelta::seconds(1);
        assert!(!restarted.checkpoint(&queued, queued.effects.first(), Change::Arm(retry.clone())).await.unwrap());
        retry.armed_at = at_retry;
        assert!(restarted.checkpoint(&queued, queued.effects.first(), Change::Arm(retry)).await.unwrap());
        let armed = restarted.next_dispatch(at_retry).await.unwrap().unwrap();
        // Attempt one returns after the second ARM. Even the current run version
        // cannot authorize its receipt to close or release attempt two.
        let mut stale = store.next_dispatch(at_retry).await.unwrap().unwrap();
        stale.effects[0].receipt = armed_before_loss;
        let mut delayed = stale.effects[0].receipt.clone().unwrap();
        let mut after = stale.effects[0].intent.snapshot.before.clone();
        after.parent_id = Some("archive".into());
        after.version = Some("8".into());
        delayed.after = Some(after);
        let late = Change::Record { state: EffectState::DriveConfirmed, reason: None,
            receipt: Some(delayed), next: Next::Advance(at_retry) };
        assert!(!store.checkpoint(&stale, stale.effects.first(), late.clone()).await.unwrap());
        assert!(!store.checkpoint(&armed, armed.effects.first(), late).await.unwrap());
        assert_eq!(store.get("owner", &armed.id).await.unwrap().version, armed.version);
        store.control("owner", &libraries, &Control {
            id: armed.id.clone(), expected_version: armed.version, command: Command::Cancel,
        }, at_retry).await.unwrap();
        let cancelling = restarted.next_dispatch(at_retry).await.unwrap().unwrap();
        let not_applied = |at| Change::Record {
            state: EffectState::NotApplied, reason: None,
            receipt: cancelling.effects[0].receipt.clone(), next: Next::Cancel(at),
        };
        assert!(!store.checkpoint(&cancelling, cancelling.effects.first(), not_applied(at_retry)).await.unwrap());
        let after_wait = at_retry + chrono::TimeDelta::minutes(10);
        assert!(store.checkpoint(&cancelling, cancelling.effects.first(), not_applied(after_wait)).await.unwrap());
        assert_eq!(store.get("owner", &armed.id).await.unwrap().state, RunState::Cancelled);
        assert_eq!(store.effects(&armed.id, None, 0, 1).await.unwrap()[0].state, EffectState::NotApplied);
        let waiting = store.get("owner", &runs[1].id).await.unwrap();
        store.control("owner", &libraries, &Control {
            id: waiting.id, expected_version: waiting.version, command: Command::Resume,
        }, after_wait).await.unwrap();
        let released = restarted.next_dispatch(after_wait).await.unwrap().unwrap();
        assert_eq!(released.id, runs[1].id);
        assert!(store.checkpoint(&released, released.effects.first(), Change::Prepare).await.unwrap());
        let first = store.next_dispatch(after_wait).await.unwrap().unwrap();
        assert!(store.checkpoint(&first, first.effects.first(), Change::Record {
            state: EffectState::Skipped, reason: Some(refusal::EXEC_SOURCE_CHANGED),
            receipt: None, next: Next::Advance(after_wait),
        }).await.unwrap());
        let advanced = store.next_dispatch(after_wait).await.unwrap().unwrap();
        assert_eq!(advanced.id, first.id);
        assert_eq!(advanced.effects[0].sequence, 2);
        let skipped = store.effects(&first.id, None, 0, 1).await.unwrap().remove(0);
        assert_eq!(skipped.state, EffectState::Skipped);
        assert_eq!(skipped.reason.as_deref(), Some(refusal::EXEC_SOURCE_CHANGED));

        assert!(store.checkpoint(&advanced, advanced.effects.first(), Change::Prepare).await.unwrap());
        let prepared = store.next_dispatch(after_wait).await.unwrap().unwrap();
        harness.exec("UPDATE ps_drive_write_access SET revision = revision + 1,
            credential_revision = NULL, enabled_at = NULL, enabled_by = NULL
            WHERE account_id = 'catalogue-account'", vec![]).await;
        let revoked = Change::Arm(Receipt {
            attempt: 1, progress: Default::default(), armed_at: after_wait,
            parent_id: "archive".into(), parent_name: "Descartados".into(),
            parent_parent_id: Some("drive-root".into()), earlier_uncertain: false,
            after: None, folder_id: None,
        });
        assert_eq!(store.checkpoint(&prepared, prepared.effects.first(), revoked).await
            .unwrap_err().validation_reason(), Some(refusal::EXEC_WRITE_GRANT_CHANGED));
        let refused = restarted.next_dispatch(after_wait).await.unwrap().unwrap();
        assert_eq!(refused.version, prepared.version);
        assert_eq!(refused.effects[0].state, EffectState::Prepared);
        assert!(refused.effects[0].receipt.is_none());

        assert_eq!(fixture.gateway.writer_builds.load(Ordering::SeqCst), 0);
        assert_eq!(fixture.gateway.files[3].parents, ["entry"]);
        assert_eq!(fixture.gateway.files[4].version, Some(7));
    }).await.expect("intake dispatch journal fixture finishes");
}

on_both_engines_with_catalog!(execution_checkpoints_follow_effect_and_control);

async fn allow_fixture_dispatch(harness: &Harness, store: &IntakeStore, now: DateTime<Utc>) {
    harness
        .exec(
            "INSERT INTO ps_drive_write_access
            (account_id, revision, credential_revision, enabled_by, enabled_at)
         VALUES ('catalogue-account', 1, 1, 'owner', {})",
            vec![store.time(now)],
        )
        .await;
}

// The self-reference is DEFERRABLE INITIALLY DEFERRED on both engines. All
// statements succeed, including the run update, and COMMIT itself must fail.
async fn fail_dispatch_commit(harness: &Harness, enabled: bool) {
    let statements = match (&harness.datastore, enabled) {
        (StoreDatastore::Sqlite { .. }, true) => vec![
            "CREATE TRIGGER break_commit AFTER UPDATE OF version ON ps_intake_exec_runs
             BEGIN UPDATE ps_intake_exec_runs SET parent_run_id = 'absent' WHERE id = NEW.id; END",
        ],
        (StoreDatastore::Sqlite { .. }, false) => vec!["DROP TRIGGER break_commit"],
        (StoreDatastore::Postgres { .. }, true) => vec![
            "CREATE FUNCTION break_commit() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN NEW.parent_run_id := 'absent'; RETURN NEW; END; $$",
            "CREATE TRIGGER break_commit BEFORE UPDATE OF version ON ps_intake_exec_runs
             FOR EACH ROW EXECUTE FUNCTION break_commit()",
        ],
        (StoreDatastore::Postgres { .. }, false) => vec![
            "DROP TRIGGER break_commit ON ps_intake_exec_runs",
            "DROP FUNCTION break_commit()",
        ],
    };
    for sql in statements {
        harness.exec(sql, vec![]).await;
    }
}

async fn execution_checkpoints_follow_effect_and_control(harness: &Harness) {
    use chrono::SubsecRound;
    use scryer_application::intake::execution::{
        Command, Control, Effect, EffectState, Repository, RunState,
        worker::{Change, Next, Receipt},
    };
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        let fixture = ExecutionReviewFixture::new(harness).await;
        let store = &*fixture.store;
        let now = fixture.clock.0.lock().unwrap().trunc_subsecs(3);
        let libraries = vec!["library".to_owned()];
        allow_fixture_dispatch(harness, store, now).await;
        let id = independent_dispatch(&fixture, &libraries, now).await;
        let command = |version, command| Control {
            id: id.clone(), expected_version: version, command,
        };
        let pending = store.next_dispatch(now).await.unwrap().unwrap();
        fail_dispatch_commit(harness, true).await;
        assert!(store.checkpoint(&pending, Some(&pending.effects[1]), Change::Prepare).await.is_err());
        fail_dispatch_commit(harness, false).await;
        let rolled_back = store.next_dispatch(now).await.unwrap().unwrap();
        assert_eq!(rolled_back.version, pending.version);
        assert_eq!(rolled_back.effects[1].state, EffectState::Pending);
        for index in [1, 0] {
            assert!(store.checkpoint(&pending, Some(&pending.effects[index]), Change::Prepare).await.unwrap());
        }
        let prepared = store.next_dispatch(now).await.unwrap().unwrap();
        let receipt = Receipt {
            attempt: 1, progress: Default::default(),
            armed_at: now, parent_id: "archive".into(), parent_name: "Descartados".into(),
            parent_parent_id: Some("drive-root".into()), earlier_uncertain: false,
            after: None, folder_id: None,
        };
        let arm = Change::Arm(receipt);
        fail_dispatch_commit(harness, true).await;
        assert!(store.checkpoint(&prepared, Some(&prepared.effects[1]), arm.clone()).await.is_err());
        fail_dispatch_commit(harness, false).await;
        for index in [1, 0] {
            assert!(store.checkpoint(&prepared, Some(&prepared.effects[index]), arm.clone()).await.unwrap());
        }
        let restarted = IntakeStore::new(harness.datastore.clone());
        let armed = restarted.next_dispatch(now).await.unwrap().unwrap();
        assert_eq!(armed.version, pending.version + 4);
        assert!(armed.effects[..2].iter().all(|e| e.state == EffectState::Armed));
        let proof = |effect: &Effect| {
            let mut receipt = effect.receipt.clone().unwrap();
            let mut after = effect.intent.snapshot.before.clone();
            after.parent_id = Some("archive".into());
            after.path = effect.intent.snapshot.destination_path.clone().unwrap();
            after.version = Some("8".into());
            receipt.after = Some(after);
            Change::Record { state: EffectState::DriveConfirmed, reason: None,
                receipt: Some(receipt), next: Next::Advance(now) }
        };
        fail_dispatch_commit(harness, true).await;
        assert!(store.checkpoint(&armed, Some(&armed.effects[1]), proof(&armed.effects[1])).await.is_err());
        fail_dispatch_commit(harness, false).await;
        assert!(store.checkpoint(&armed, Some(&armed.effects[1]), proof(&armed.effects[1])).await.unwrap());
        let gap = restarted.next_dispatch(now).await.unwrap().unwrap();
        assert_eq!(gap.cursor, 0);
        assert_eq!(gap.effects[0].sequence, 1);
        assert_eq!(gap.effects[1].sequence, 3);
        let claims = SqlRuntime::fetch_all(harness.datastore.read_exec(),
            "SELECT sequence FROM ps_intake_exec_claims WHERE run_id = {} ORDER BY sequence LIMIT 9",
            &[text(&id)]).await.unwrap();
        assert_eq!(claims.len(), 4);
        assert!(claims.iter().all(|row| row.i64("sequence").unwrap() == 1));
        assert_eq!(store.control("owner", &libraries, &command(armed.version, Command::Pause), now)
            .await.unwrap_err().validation_reason(), Some(refusal::EXEC_VERSION_CHANGED));
        let pause = store.control("owner", &libraries, &command(gap.version, Command::Pause), now)
            .await.unwrap();
        assert!(store.checkpoint(&armed, Some(&armed.effects[0]), proof(&armed.effects[0])).await.unwrap());
        let paused = store.get("owner", &id).await.unwrap();
        assert_eq!(paused.state, RunState::Paused);
        assert_eq!(paused.version, pause.version + 1);
        assert!(!store.checkpoint(&armed, Some(&armed.effects[0]), proof(&armed.effects[0])).await.unwrap());
        store.control("owner", &libraries, &command(paused.version, Command::Resume), now).await.unwrap();
        let resumed = store.next_dispatch(now).await.unwrap().unwrap();
        assert_eq!(resumed.cursor, 2);
        assert_eq!(resumed.effects[0].sequence, 3);
        assert!(store.checkpoint(&resumed, resumed.effects.first(), Change::Prepare).await.unwrap());
        let third = store.next_dispatch(now).await.unwrap().unwrap();
        let paused = store.control("owner", &libraries, &command(third.version, Command::Pause), now).await.unwrap();
        assert!(!store.checkpoint(&third, third.effects.first(), arm.clone()).await.unwrap());
        store.control("owner", &libraries, &command(paused.version, Command::Resume), now).await.unwrap();
        assert!(!store.checkpoint(&third, third.effects.first(), arm.clone()).await.unwrap());
        let third = store.next_dispatch(now).await.unwrap().unwrap();
        assert!(store.checkpoint(&third, third.effects.first(), arm.clone()).await.unwrap());
        let sent = store.next_dispatch(now).await.unwrap().unwrap();
        // Durable proof alone cannot skip an unfinished name check.
        let mut blocked = proof(&sent.effects[0]);
        if let Change::Record { ref mut reason, ref mut next, .. } = blocked {
            *reason = Some(drive::UNAVAILABLE);
            *next = Next::Reconcile(now);
        }
        assert!(store.checkpoint(&sent, sent.effects.first(), blocked).await.unwrap());
        let checking = store.next_dispatch(now).await.unwrap().unwrap();
        assert_eq!(checking.cursor, 2);
        assert_eq!(checking.effects[0].state, EffectState::DriveConfirmed);
        assert!(store.checkpoint(&checking, checking.effects.first(), proof(&checking.effects[0])).await.unwrap());

        // Cancellation must notice a send behind a still-pending head.
        let pending = store.next_dispatch(now).await.unwrap().unwrap();
        assert_eq!(pending.cursor, 3);
        assert!(store.checkpoint(&pending, Some(&pending.effects[1]), Change::Prepare).await.unwrap());
        let prepared = store.next_dispatch(now).await.unwrap().unwrap();
        assert!(store.checkpoint(&prepared, Some(&prepared.effects[1]), arm).await.unwrap());
        let sent = store.next_dispatch(now).await.unwrap().unwrap();
        assert_eq!(sent.effects[0].state, EffectState::Pending);
        let cancel = store.control("owner", &libraries, &command(sent.version, Command::Cancel), now).await.unwrap();
        assert_eq!(cancel.reason.as_deref(), Some(refusal::EXEC_CANCEL_REQUESTED));
        assert!(store.checkpoint(&sent, Some(&sent.effects[1]), proof(&sent.effects[1])).await.unwrap());
        assert_eq!(store.get("owner", &id).await.unwrap().state, RunState::Partial);
        assert_eq!(store.effects(&id, None, 4, 1).await.unwrap()[0].state, EffectState::DriveConfirmed);
        assert!(store.next_dispatch(now).await.unwrap().is_none());
    }).await.expect("effect checkpoint fixture finishes");
}

async fn independent_dispatch(
    fixture: &ExecutionReviewFixture,
    libraries: &[String],
    now: DateTime<Utc>,
) -> String {
    use scryer_application::intake::execution::{
        Approval, Command, Control, Mode, Repository, RunState,
    };
    let store = &*fixture.store;
    let review = ready_approval_review(fixture, "effect", now).await;
    let mut run = store
        .seal(
            "owner",
            &Approval {
                preview_id: review.id,
                expected_plan_version: review.plan_version,
                expected_selection_version: review.selection_version,
                mode: Mode::AllEligible,
                request_id: "approve-effects".into(),
            },
            libraries,
            now,
        )
        .await
        .unwrap();
    while run.state == RunState::Copying {
        run = store.copy_page("owner", &run.id, now).await.unwrap();
    }
    // Independent claims, including distinct survivors.
    let mut second = store
        .effects(&run.id, None, 1, 1)
        .await
        .unwrap()
        .remove(0)
        .intent;
    second.snapshot.survivor.as_mut().unwrap().id = "second-survivor".into();
    SqlRuntime::execute_write(
        &store.datastore,
        "fixture_second_survivor",
        "UPDATE ps_intake_exec_effects SET intent = {} WHERE run_id = {} AND sequence = 2",
        vec![serialize(&second).unwrap(), text(&run.id)],
    )
    .await
    .unwrap();
    store
        .control(
            "owner",
            libraries,
            &Control {
                id: run.id.clone(),
                expected_version: run.version,
                command: Command::Start {
                    request_id: "start-effects".into(),
                },
            },
            now,
        )
        .await
        .unwrap();
    run.id
}

on_both_engines_with_catalog!(execution_keeps_pause_before_first_arm);

async fn execution_keeps_pause_before_first_arm(harness: &Harness) {
    use chrono::SubsecRound;
    use scryer_application::intake::execution::{
        Command, Control, EffectState, Repository, RunState,
        worker::{Change, Next, Receipt},
    };
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        let fixture = ExecutionReviewFixture::new(harness).await;
        let store = &*fixture.store;
        let now = fixture.clock.0.lock().unwrap().trunc_subsecs(3);
        let libraries = vec!["library".to_owned()];
        allow_fixture_dispatch(harness, store, now).await;
        let id = independent_dispatch(&fixture, &libraries, now).await;
        let pending = store.next_dispatch(now).await.unwrap().unwrap();
        for effect in &pending.effects[..2] {
            assert!(
                store
                    .checkpoint(&pending, Some(effect), Change::Prepare)
                    .await
                    .unwrap()
            );
        }
        let prepared = store.next_dispatch(now).await.unwrap().unwrap();
        let mut receipt = Receipt {
            attempt: 1,
            progress: Default::default(),
            armed_at: now,
            parent_id: "archive".into(),
            parent_name: "Descartados".into(),
            parent_parent_id: Some("drive-root".into()),
            earlier_uncertain: false,
            after: None,
            folder_id: None,
        };
        assert!(
            store
                .checkpoint(
                    &prepared,
                    prepared.effects.first(),
                    Change::Arm(receipt.clone())
                )
                .await
                .unwrap()
        );
        // The second preflight fails before Arm while the first write is in flight.
        let pause = Change::Record {
            state: EffectState::NotApplied,
            reason: Some(refusal::EXEC_WRITE_GRANT_CHANGED),
            receipt: None,
            next: Next::Pause,
        };
        assert!(
            store
                .checkpoint(&prepared, Some(&prepared.effects[1]), pause)
                .await
                .unwrap()
        );
        let armed = store.next_dispatch(now).await.unwrap().unwrap();
        assert_eq!(armed.state, RunState::Reconciling);
        assert!(armed.effects[1].receipt.is_none());
        let snapshot = &armed.effects[0].intent.snapshot;
        let mut after = snapshot.before.clone();
        after.parent_id = Some(receipt.parent_id.clone());
        after.path = snapshot.destination_path.clone().unwrap();
        after.version = Some("8".into());
        receipt.after = Some(after);
        let proof = Change::Record {
            state: EffectState::DriveConfirmed,
            reason: None,
            receipt: Some(receipt),
            next: Next::Advance(now),
        };
        assert!(
            store
                .checkpoint(&armed, armed.effects.first(), proof)
                .await
                .unwrap()
        );
        let paused = store.get("owner", &id).await.unwrap();
        assert_eq!(paused.state, RunState::Paused);
        assert_eq!(
            paused.reason.as_deref(),
            Some(refusal::EXEC_WRITE_GRANT_CHANGED)
        );
        assert!(store.next_dispatch(now).await.unwrap().is_none());
        store
            .control(
                "owner",
                &libraries,
                &Control {
                    id,
                    expected_version: paused.version,
                    command: Command::Resume,
                },
                now,
            )
            .await
            .unwrap();
        let resumed = store.next_dispatch(now).await.unwrap().unwrap();
        assert_eq!(resumed.cursor, 1);
        assert_eq!(resumed.effects[0].state, EffectState::NotApplied);
        assert!(
            store
                .checkpoint(&resumed, resumed.effects.first(), Change::Prepare)
                .await
                .unwrap()
        );
    })
    .await
    .expect("receiptless pause survives the sibling's proof");
}

on_both_engines_with_catalog!(execution_legacy_journal_retries_only_after_resume);

async fn execution_legacy_journal_retries_only_after_resume(harness: &Harness) {
    use chrono::{SubsecRound, TimeDelta};
    use scryer_application::intake::execution::{
        Command, Control, EffectState, Execution, Repository, RunState,
        worker::{Change, Next, Receipt, ReceiptProgress},
    };
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        let fixture = ExecutionReviewFixture::with_drive_files(harness, false, |files| {
            files[3].name = "File 1.mkv".into();
        })
        .await;
        let store = &*fixture.store;
        let now = fixture.clock.0.lock().unwrap().trunc_subsecs(3);
        let libraries = vec!["library".to_owned()];
        allow_fixture_dispatch(harness, store, now).await;
        let id = independent_dispatch(&fixture, &libraries, now).await;
        let command = |version, command| Control {
            id: id.clone(),
            expected_version: version,
            command,
        };

        // An old run resumed after a failure before its first send.
        let pending = store.next_dispatch(now).await.unwrap().unwrap();
        let mut binding = serde_json::to_value(&pending.binding).unwrap();
        binding.as_object_mut().unwrap().remove("control_version");
        harness
            .exec(
                "UPDATE ps_intake_exec_runs SET binding = {} WHERE id = {}",
                vec![serialize(&binding).unwrap(), text(&id)],
            )
            .await;
        harness
            .exec(
                "UPDATE ps_intake_exec_effects SET state = 'NOT_APPLIED',
                 proof = NULL, reason_code = {} WHERE run_id = {} AND sequence = 1",
                vec![text(refusal::EXEC_WRITE_GRANT_CHANGED), text(&id)],
            )
            .await;
        let resumed = store.next_dispatch(now).await.unwrap().unwrap();
        assert_eq!(resumed.binding.control_version, 0);
        assert_eq!(resumed.effects[0].state, EffectState::NotApplied);
        assert!(resumed.effects[0].receipt.is_none());
        assert!(
            store
                .checkpoint(&resumed, resumed.effects.first(), Change::Prepare)
                .await
                .unwrap()
        );
        let prepared = store.next_dispatch(now).await.unwrap().unwrap();
        assert!(prepared.effects[0].reason.is_none());
        assert!(prepared.effects[0].receipt.is_none());
        let old = serde_json::json!({
            "armed_at": now, "parent_id": "archive", "parent_name": "Descartados",
            "parent_parent_id": "drive-root", "earlier_uncertain": false, "after": null
        });
        let mut first: Receipt = serde_json::from_value(old.clone()).unwrap();
        first.attempt = 1;
        assert!(
            store
                .checkpoint(&prepared, prepared.effects.first(), Change::Arm(first))
                .await
                .unwrap()
        );

        // Restart with the old ARMED format, retaining its real claims.
        harness
            .exec(
                "UPDATE ps_intake_exec_effects SET proof = {} WHERE run_id = {} AND sequence = 1",
                vec![serialize(&old).unwrap(), text(&id)],
            )
            .await;
        let retry_at = now + TimeDelta::minutes(10);
        fixture.set_time(retry_at);
        let restarted = Execution::new(Arc::new(IntakeStore::new(harness.datastore.clone())));
        let reading = store.next_dispatch(retry_at).await.unwrap().unwrap();
        let receipt = reading.effects[0].receipt.clone().unwrap();
        assert_eq!(receipt.attempt, 0);
        assert_eq!(receipt.progress, ReceiptProgress::Inspect);
        let ready = Change::Record {
            state: EffectState::SentUnproved,
            reason: Some(refusal::EXEC_RETRY_READY),
            receipt: Some(receipt.clone()),
            next: Next::Pause,
        };
        // Pause commits between the read and its result. The old observation
        // cannot authorize a retry or consume the newer control request.
        store
            .control(
                "owner",
                &libraries,
                &command(reading.version, Command::Pause),
                retry_at,
            )
            .await
            .unwrap();
        assert!(store.record_page(&reading, vec![(1, ready)]).await.unwrap());
        let checking = store.next_dispatch(retry_at).await.unwrap().unwrap();
        assert_eq!(checking.state, RunState::Reconciling);
        assert_eq!(
            checking.reason.as_deref(),
            Some(refusal::EXEC_PAUSE_REQUESTED)
        );
        assert!(
            restarted
                .recover_for_test(&fixture.drive)
                .await
                .unwrap()
                .is_none()
        );
        let paused = store.get("owner", &id).await.unwrap();
        assert_eq!(paused.state, RunState::Paused);
        assert_eq!(paused.reason.as_deref(), Some(refusal::EXEC_RETRY_READY));
        assert!(store.next_dispatch(retry_at).await.unwrap().is_none());
        store
            .control(
                "owner",
                &libraries,
                &command(paused.version, Command::Resume),
                retry_at,
            )
            .await
            .unwrap();
        assert_eq!(
            restarted.recover_for_test(&fixture.drive).await.unwrap(),
            Some(1)
        );
        let queued = store.next_dispatch(retry_at).await.unwrap().unwrap();
        let mut retry = Receipt {
            armed_at: retry_at,
            earlier_uncertain: true,
            ..receipt
        };
        assert!(
            !store
                .checkpoint(&queued, queued.effects.first(), Change::Arm(retry.clone()))
                .await
                .unwrap()
        );
        retry.attempt = 1;
        assert!(
            store
                .checkpoint(&queued, queued.effects.first(), Change::Arm(retry))
                .await
                .unwrap()
        );
        let armed = store.next_dispatch(retry_at).await.unwrap().unwrap();
        assert_eq!(armed.effects[0].state, EffectState::Armed);
        assert_eq!(armed.effects[0].receipt.as_ref().unwrap().attempt, 1);
        assert_eq!(fixture.gateway.writer_builds.load(Ordering::SeqCst), 0);
    })
    .await
    .expect("legacy journal retry respects a racing pause");
}

on_both_engines_with_catalog!(execution_recovers_every_attempt_before_retry);

async fn execution_recovers_every_attempt_before_retry(harness: &Harness) {
    use chrono::{SubsecRound, TimeDelta};
    use scryer_application::intake::execution::{
        Command, Control, EffectState, Execution, Repository, RunState,
        worker::{Change, Next, Receipt},
    };
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        let fixture = ExecutionReviewFixture::with_drive_files(harness, false, |files| {
            files[3].name = "File 1.mkv".into();
            files[4].name = "File 2.mkv".into();
        })
        .await;
        let store = &*fixture.store;
        let now = fixture.clock.0.lock().unwrap().trunc_subsecs(3);
        let libraries = vec!["library".to_owned()];
        allow_fixture_dispatch(harness, store, now).await;
        let id = independent_dispatch(&fixture, &libraries, now).await;
        let pending = store.next_dispatch(now).await.unwrap().unwrap();
        for effect in &pending.effects[..2] {
            assert!(
                store
                    .checkpoint(&pending, Some(effect), Change::Prepare)
                    .await
                    .unwrap()
            );
        }
        let prepared = store.next_dispatch(now).await.unwrap().unwrap();
        let receipt = Receipt {
            attempt: 1,
            progress: Default::default(),
            armed_at: now,
            parent_id: "archive".into(),
            parent_name: "Descartados".into(),
            parent_parent_id: Some("drive-root".into()),
            earlier_uncertain: false,
            after: None,
            folder_id: None,
        };
        for effect in &prepared.effects[..2] {
            assert!(
                store
                    .checkpoint(&prepared, Some(effect), Change::Arm(receipt.clone()))
                    .await
                    .unwrap()
            );
        }
        let armed = store.next_dispatch(now).await.unwrap().unwrap();
        assert!(
            store
                .checkpoint(
                    &armed,
                    Some(&armed.effects[1]),
                    Change::Record {
                        state: EffectState::SentUnproved,
                        reason: Some(refusal::EXEC_EFFECT_UNCERTAIN),
                        receipt: Some(receipt),
                        next: Next::Reconcile(now + TimeDelta::seconds(5)),
                    }
                )
                .await
                .unwrap()
        );
        // One old ARMED receipt, a lost reply for its sibling, then a crash.
        let mut binding = serde_json::to_value(&armed.binding).unwrap();
        binding.as_object_mut().unwrap().remove("control_version");
        let old = serde_json::json!({
            "armed_at": now, "parent_id": "archive", "parent_name": "Descartados",
            "parent_parent_id": "drive-root", "earlier_uncertain": false, "after": null
        });
        harness
            .exec(
                "UPDATE ps_intake_exec_runs SET binding = {} WHERE id = {}",
                vec![serialize(&binding).unwrap(), text(&id)],
            )
            .await;
        harness
            .exec(
                "UPDATE ps_intake_exec_effects SET proof = {} WHERE run_id = {} AND sequence = 1",
                vec![serialize(&old).unwrap(), text(&id)],
            )
            .await;
        let restarted = Execution::new(Arc::new(IntakeStore::new(harness.datastore.clone())));
        let reads = || fixture.gateway.reads.load(Ordering::SeqCst);
        let baseline = reads();
        let before = store.get("owner", &id).await.unwrap();
        fixture.set_time(now + TimeDelta::seconds(599));
        assert!(
            restarted
                .recover_for_test(&fixture.drive)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(reads(), baseline + 2);
        // One atomic recovery page. No partial pause after the first result.
        assert_eq!(
            store.get("owner", &id).await.unwrap().version,
            before.version + 1
        );
        let effects = store.effects(&id, None, 0, 2).await.unwrap();
        assert!(effects.iter().all(|e| e.state == EffectState::SentUnproved));
        assert_eq!(effects[0].receipt.as_ref().unwrap().attempt, 0);
        assert_eq!(effects[1].receipt.as_ref().unwrap().attempt, 1);
        assert_eq!(
            store.get("owner", &id).await.unwrap().state,
            RunState::Reconciling
        );
        let retry_at = now + TimeDelta::minutes(12);
        fixture.set_time(retry_at);
        assert!(
            restarted
                .recover_for_test(&fixture.drive)
                .await
                .unwrap()
                .is_none()
        );
        let paused = store.get("owner", &id).await.unwrap();
        assert_eq!(paused.state, RunState::Paused);
        assert_eq!(paused.reason.as_deref(), Some(refusal::EXEC_RETRY_READY));
        store
            .control(
                "owner",
                &libraries,
                &Control {
                    id: id.clone(),
                    expected_version: paused.version,
                    command: Command::Resume,
                },
                retry_at,
            )
            .await
            .unwrap();
        // A restart after Resume must inspect both again before selecting a retry.
        assert_eq!(
            restarted.recover_for_test(&fixture.drive).await.unwrap(),
            Some(1)
        );
        assert_eq!(reads(), baseline + 6);
        *fixture.gateway.next_error.lock().unwrap() = Some(("file-2", drive::UNAVAILABLE));
        assert!(
            restarted
                .recover_for_test(&fixture.drive)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(reads(), baseline + 8);
        assert_eq!(fixture.gateway.writer_builds.load(Ordering::SeqCst), 0);
        let waiting = store.get("owner", &id).await.unwrap();
        assert_eq!(waiting.state, RunState::Reconciling);
        store
            .control(
                "owner",
                &libraries,
                &Control {
                    id: id.clone(),
                    expected_version: waiting.version,
                    command: Command::Cancel,
                },
                retry_at,
            )
            .await
            .unwrap();
        assert!(
            restarted
                .recover_for_test(&fixture.drive)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(reads(), baseline + 10);
        assert_eq!(
            store.get("owner", &id).await.unwrap().state,
            RunState::Cancelled
        );
        assert!(
            store
                .effects(&id, None, 0, 2)
                .await
                .unwrap()
                .iter()
                .all(|e| e.state == EffectState::NotApplied)
        );
    })
    .await
    .expect("recovery finishes without a write client");
}

on_both_engines_with_catalog!(execution_refills_a_window_with_deferred_work);

async fn execution_refills_a_window_with_deferred_work(harness: &Harness) {
    use chrono::{SubsecRound, TimeDelta};
    use scryer_application::intake::execution::{
        EffectState, Repository,
        worker::{Change, Next},
    };
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        let fixture = ExecutionReviewFixture::new(harness).await;
        let store = &*fixture.store;
        let now = fixture.clock.0.lock().unwrap().trunc_subsecs(3);
        allow_fixture_dispatch(harness, store, now).await;
        let id = independent_dispatch(&fixture, &["library".to_owned()], now).await;
        // Only the first two remain open. The next independent file is
        // just beyond the current window, and shares its survivor with #1.
        harness
            .exec(
                "UPDATE ps_intake_exec_effects SET state = 'SKIPPED'
             WHERE run_id = {} AND sequence BETWEEN 3 AND 64",
                vec![text(&id)],
            )
            .await;
        let pending = store.next_dispatch(now).await.unwrap().unwrap();
        assert_eq!(pending.effects.len(), 2);
        let defer = Change::Defer {
            reason: drive::UNAVAILABLE,
            due: now + TimeDelta::seconds(37),
        };
        assert!(
            store
                .checkpoint(&pending, Some(&pending.effects[1]), Change::Prepare)
                .await
                .unwrap()
        );
        let prepared = store.next_dispatch(now).await.unwrap().unwrap();
        assert!(
            store
                .checkpoint(&prepared, Some(&prepared.effects[1]), defer.clone())
                .await
                .unwrap()
        );
        let first = store.next_dispatch(now).await.unwrap().unwrap();
        assert_eq!(first.due, now);
        assert!(
            store
                .checkpoint(&first, first.effects.first(), Change::Prepare)
                .await
                .unwrap()
        );
        let prepared = store.next_dispatch(now).await.unwrap().unwrap();
        assert!(
            store
                .checkpoint(
                    &prepared,
                    prepared.effects.first(),
                    Change::Record {
                        state: EffectState::Skipped,
                        reason: Some(refusal::EXEC_SOURCE_CHANGED),
                        receipt: None,
                        next: Next::Advance(now),
                    }
                )
                .await
                .unwrap()
        );

        let refill = store.next_dispatch(now).await.unwrap().unwrap();
        assert_eq!(refill.due, now);
        assert_eq!(refill.effects[1].sequence, 65);
        assert_eq!(refill.binding.schedule.waits[&2].attempts, 1);
        assert!(
            store
                .checkpoint(&refill, Some(&refill.effects[1]), Change::Prepare)
                .await
                .unwrap()
        );
        let prepared = store.next_dispatch(now).await.unwrap().unwrap();
        assert!(
            store
                .checkpoint(&prepared, Some(&prepared.effects[1]), defer)
                .await
                .unwrap()
        );
        let idle = store.next_dispatch(now).await.unwrap().unwrap();
        assert_eq!(idle.due, now + TimeDelta::seconds(37));
        assert!(idle.effects.is_empty());
        assert_eq!(idle.version, prepared.version + 1);
        assert_eq!(
            store.next_dispatch(now).await.unwrap().unwrap().version,
            idle.version
        );
    })
    .await
    .expect("deferred work does not stall an independent refill");
}

on_both_engines_with_catalog!(execution_admits_independent_work_behind_a_gap);

async fn execution_admits_independent_work_behind_a_gap(harness: &Harness) {
    use chrono::{SubsecRound, TimeDelta};
    use scryer_application::intake::execution::{
        EffectState, Repository, RunState,
        worker::{Change, Next, Receipt},
    };
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        let fixture = ExecutionReviewFixture::new(harness).await;
        let store = &*fixture.store;
        let now = fixture.clock.0.lock().unwrap().trunc_subsecs(3);
        allow_fixture_dispatch(harness, store, now).await;
        let id = independent_dispatch(&fixture, &["library".to_owned()], now).await;
        let page = store.next_dispatch(now).await.unwrap().unwrap();
        assert!(page.effects.len() > 16);
        assert!(
            store
                .checkpoint(&page, page.effects.first(), Change::Prepare)
                .await
                .unwrap()
        );
        // Third effect shares the first survivor. A collision must be read-only.
        let prepared = store.next_dispatch(now).await.unwrap().unwrap();
        assert_eq!(
            prepared.effects[0]
                .intent
                .snapshot
                .survivor
                .as_ref()
                .unwrap()
                .id,
            prepared.effects[2]
                .intent
                .snapshot
                .survivor
                .as_ref()
                .unwrap()
                .id
        );
        assert!(
            !store
                .checkpoint(&prepared, Some(&prepared.effects[2]), Change::Prepare)
                .await
                .unwrap()
        );
        assert_eq!(
            store.get("owner", &id).await.unwrap().version,
            prepared.version
        );
        let receipt = Receipt {
            attempt: 1,
            progress: Default::default(),
            armed_at: now,
            parent_id: "archive".into(),
            parent_name: "Descartados".into(),
            parent_parent_id: Some("drive-root".into()),
            earlier_uncertain: false,
            after: None,
            folder_id: None,
        };
        assert!(
            store
                .checkpoint(
                    &prepared,
                    prepared.effects.first(),
                    Change::Arm(receipt.clone())
                )
                .await
                .unwrap()
        );
        let armed = store.next_dispatch(now).await.unwrap().unwrap();
        assert!(
            store
                .checkpoint(&armed, Some(&armed.effects[1]), Change::Prepare)
                .await
                .unwrap()
        );
        let both = store.next_dispatch(now).await.unwrap().unwrap();
        let later = now + TimeDelta::seconds(37);
        assert!(
            store
                .checkpoint(
                    &both,
                    Some(&both.effects[1]),
                    Change::Defer {
                        reason: drive::UNAVAILABLE,
                        due: later,
                    }
                )
                .await
                .unwrap()
        );
        let earlier = now + TimeDelta::seconds(5);
        assert!(
            store
                .checkpoint(
                    &both,
                    both.effects.first(),
                    Change::Record {
                        state: EffectState::SentUnproved,
                        reason: Some(refusal::EXEC_EFFECT_UNCERTAIN),
                        receipt: Some(receipt),
                        next: Next::Reconcile(earlier),
                    }
                )
                .await
                .unwrap()
        );
        let restarted = IntakeStore::new(harness.datastore.clone());
        let due = restarted.next_dispatch(earlier).await.unwrap().unwrap();
        assert_eq!(due.state, RunState::Reconciling);
        assert_eq!(due.due, earlier);
        assert_eq!(due.binding.schedule.waits[&2].due, later);
        assert_eq!(due.binding.schedule.waits[&1].attempts, 1);
        assert_eq!(due.binding.schedule.waits[&2].attempts, 1);
        assert!(
            !store
                .checkpoint(&due, Some(&due.effects[2]), Change::Prepare)
                .await
                .unwrap()
        );
        assert_eq!(store.get("owner", &id).await.unwrap().version, due.version);
    })
    .await
    .expect("a sibling cannot consume another claim or retry");
}

on_both_engines_with_catalog!(execution_same_nfc_destination_and_folder_barriers);

async fn execution_same_nfc_destination_and_folder_barriers(harness: &Harness) {
    use chrono::SubsecRound;
    use scryer_application::intake::execution::{
        EffectState, FOLDER_KEY_PREFIX, Repository,
        worker::{Change, Receipt, ReceiptProgress},
    };
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        let fixture = ExecutionReviewFixture::new(harness).await;
        let store = &*fixture.store;
        let now = fixture.clock.0.lock().unwrap().trunc_subsecs(3);
        allow_fixture_dispatch(harness, store, now).await;
        let id = independent_dispatch(&fixture, &["library".to_owned()], now).await;
        let initial = store.next_dispatch(now).await.unwrap().unwrap();
        let mut first = initial.effects[0].intent.clone();
        first.snapshot.before.name = "Cópia.mkv".into();
        let mut second = initial.effects[1].intent.clone();
        second.snapshot.before.name = "Co\u{301}pia.mkv".into();
        second.snapshot.before.parent_id = Some("different-parent".into());
        let mut folder = initial.effects[2].intent.clone();
        let key = format!("{FOLDER_KEY_PREFIX}shared");
        folder.create_folder = true;
        folder.snapshot.before.id.clone_from(&key);
        folder.snapshot.survivor = None;
        let mut child = initial.effects[3].intent.clone();
        child.snapshot.folders[0].id = Some(key.clone());
        harness
            .exec(
                "UPDATE ps_intake_exec_effects SET intent =
            CASE sequence WHEN 1 THEN {} WHEN 2 THEN {} WHEN 3 THEN {} ELSE {} END,
            drive_file_id = CASE WHEN sequence = 3 THEN {} ELSE drive_file_id END
            WHERE run_id = {} AND sequence BETWEEN 1 AND 4",
                vec![
                    serialize(&first).unwrap(),
                    serialize(&second).unwrap(),
                    serialize(&folder).unwrap(),
                    serialize(&child).unwrap(),
                    text(&key),
                    text(&id),
                ],
            )
            .await;
        let page = store.next_dispatch(now).await.unwrap().unwrap();
        assert_eq!(page.effects.len(), 2);
        assert!(
            store
                .checkpoint(&page, page.effects.first(), Change::Prepare)
                .await
                .unwrap()
        );
        let reserved = store.get("owner", &id).await.unwrap();
        assert!(
            !store
                .checkpoint(&page, Some(&page.effects[1]), Change::Prepare)
                .await
                .unwrap()
        );
        assert_eq!(
            store.get("owner", &id).await.unwrap().version,
            reserved.version
        );
        // Simulate a prior dispatcher having committed a folder across a gap.
        let mut after = folder.snapshot.before;
        after.id = "created".into();
        after.parent_id = Some("archive".into());
        let receipt = Receipt {
            attempt: 1,
            progress: ReceiptProgress::Advance,
            armed_at: now,
            parent_id: "archive".into(),
            parent_name: "Descartados".into(),
            parent_parent_id: Some("drive-root".into()),
            earlier_uncertain: false,
            after: Some(after),
            folder_id: Some("created".into()),
        };
        harness
            .exec(
                "UPDATE ps_intake_exec_effects SET state = 'DRIVE_CONFIRMED', proof = {}
            WHERE run_id = {} AND sequence = 3",
                vec![serialize(&receipt).unwrap(), text(&id)],
            )
            .await;
        let gap = store.next_dispatch(now).await.unwrap().unwrap();
        assert_eq!(gap.cursor, 0);
        assert_eq!(gap.effects[0].state, EffectState::Prepared);
        assert_eq!(gap.effects[2].sequence, 4);
        assert_eq!(gap.effects[2].created_parents, ["created"]);
        assert_eq!(
            gap.effects[2].intent.snapshot.folders[0].id.as_deref(),
            Some("created")
        );
    })
    .await
    .expect("both sides of the folder barrier respect the durable proof");
}
