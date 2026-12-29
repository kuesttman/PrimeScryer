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
            let name = format!("Sample {n}.mkv");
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
    let first = IdentificationRepository::work(&store)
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
    let second = IdentificationRepository::work(&restarted)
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
        IdentificationRepository::work(&restarted)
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
    let last = IdentificationRepository::work(&restarted)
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
    let correction = IdentificationRepository::work(&restarted)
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
    let last = IdentificationRepository::work(&restarted)
        .await
        .unwrap()
        .unwrap();
    restarted.save(&last, vec![]).await.unwrap();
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

#[tokio::test]
async fn sqlite_intake_identification_checkpoints_and_catalog_plans() {
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        let harness = Harness::sqlite_with_catalog().await;
        durable_identification(&harness).await;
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
        explain_catalog(&harness.datastore).await;
        harness.finish().await;
    })
    .await
    .expect("Postgres intake fixture finishes");
}
