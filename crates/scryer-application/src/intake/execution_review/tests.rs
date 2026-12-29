use super::*;

fn item(id: &str, parent: &str, name: &str, folder: bool) -> DriveItem {
    serde_json::from_value(serde_json::json!({
        "id": id, "parents": [parent], "name": name, "driveId": "drive",
        "mimeType": if folder { "application/vnd.google-apps.folder" } else { "video/x-matroska" },
        "version": "7", "size": "10", "md5Checksum": "0123456789abcdef0123456789abcdef"
    }))
    .unwrap()
}

struct FakeDrive {
    files: Vec<DriveItem>,
    calls: std::sync::Mutex<Vec<(&'static str, String)>>,
    item_error: Option<(&'static str, &'static str)>,
    list_error: Option<&'static str>,
    long_listing: bool,
}

#[async_trait]
impl ReviewDrive for FakeDrive {
    async fn item(&self, id: &str) -> DriveResult<DriveItem> {
        self.calls.lock().unwrap().push(("GET", id.into()));
        if let Some((target, code)) = self.item_error
            && target == id
        {
            return Err(code);
        }
        self.files
            .iter()
            .find(|item| item.id == id)
            .cloned()
            .ok_or(drive_refusal::ITEM_NOT_FOUND)
    }

    async fn children(&self, parent: &DriveItem, after: Option<&str>) -> DriveResult<FolderPage> {
        self.calls.lock().unwrap().push(("LIST", parent.id.clone()));
        if let Some(code) = self.list_error {
            return Err(code);
        }
        if self.long_listing {
            let next = after.map_or(1, |token| token.parse::<u32>().unwrap() + 1);
            return Ok(serde_json::from_value(serde_json::json!({
                "files": [], "nextPageToken": next.to_string()
            }))
            .unwrap());
        }
        assert!(after.is_none());
        serde_json::from_value(serde_json::json!({"files": self.files.iter()
            .filter(|item| matches!(item.parents.as_slice(), [id] if id == &parent.id))
            .map(|item| serde_json::json!({
                "id": item.id, "name": item.name, "parents": item.parents, "driveId": item.drive_id,
                "mimeType": item.mime_type, "version": item.version.map(|v| v.to_string())
            })).collect::<Vec<_>>()
        }))
        .map_err(|_| drive_refusal::LISTING_INCOMPLETE)
    }
}

#[tokio::test]
async fn archival_preflight_refuses_changed_evidence_and_name_collisions() {
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        let mut drive = FakeDrive {
            files: vec![
                item("drive", "", "Shared", true),
                item("downloads", "drive", "Downloads", true),
                item("entry", "downloads", "Incoming", true),
                item("archive", "downloads", "Descartados", true),
                item("show", "archive", "Show", true),
                item("season", "show", "Temporada 1", true),
                item("source", "entry", "A.mkv", false),
                item("survivor", "entry", "B.mkv", false),
                item("neighbor", "entry", "C.mkv", false),
                item("outside", "drive", "outside.mkv", false),
            ],
            calls: Default::default(),
            item_error: None,
            list_error: None,
            long_listing: false,
        };
        let context = ReviewContext {
            format: 1,
            inventory: InventorySnapshot {
                source: super::super::InventorySource {
                    drive_id: "drive".into(),
                    root_id: "downloads".into(),
                    folder_id: "entry".into(),
                    folder_name: None,
                },
                account_id: "account".into(),
                credential_revision: 1,
                rules: vec![],
            },
            routes: vec![],
        };
        let snapshot = Snapshot {
            format: 1,
            before: Proof::from_item(&drive.files[6], "A.mkv".into()),
            destination_path: Some("Downloads/Descartados/Show/Temporada 1/A.mkv".into()),
            proposed: None,
            destination_anchor_id: Some("drive".into()),
            folders: drive
                .files
                .iter()
                .filter(|row| {
                    matches!(row.id.as_str(), "downloads" | "archive" | "show" | "season")
                })
                .map(|row| Segment {
                    name: row.name.clone(),
                    id: Some(row.id.clone()),
                })
                .collect(),
            survivor: Some(Proof::from_item(
                &drive.files[7],
                "Downloads/Incoming/B.mkv".into(),
            )),
            proposed_survivor: None,
        };
        let intact = drive.files[7..].to_vec();
        let (_, destination) = archive_preflight(&drive, &context, &snapshot, &[])
            .await
            .ok()
            .unwrap();
        assert_eq!(destination.parent.id, "season");

        drive.files[7].version = Some(8);
        assert_eq!(
            archive_preflight(&drive, &context, &snapshot, &[])
                .await
                .err(),
            Some(refusal::EXEC_SURVIVOR_UNPROVED)
        );
        drive.files[7].version = Some(7);
        drive.files[6].version = Some(8);
        assert_eq!(
            archive_preflight(&drive, &context, &snapshot, &[])
                .await
                .err(),
            Some(refusal::EXEC_SOURCE_CHANGED)
        );
        drive.files[6].version = Some(7);
        assert_eq!(
            archive_preflight(&drive, &context, &snapshot, &["entry".into()])
                .await
                .err(),
            Some(refusal::EXEC_SOURCE_PUBLISHED)
        );

        let mut missing = snapshot.clone();
        missing.folders[3].id = None;
        assert_eq!(
            archive_preflight(&drive, &context, &missing, &[])
                .await
                .err(),
            Some(refusal::EXEC_DESTINATION_MISSING)
        );

        let mut proof = snapshot.before.clone();
        proof.parent_id = Some("season".into());
        proof.version = Some("8".into());
        drive
            .files
            .push(item("collision", "season", "A.mkv", false));
        assert_eq!(
            archive_collision(&drive, &context, &proof, "Temporada 1", Some("show")).await,
            Err(scryer_google_drive::write_codes::DRIVE_WRITE_APPLIED_NAME_DUPLICATE)
        );
        assert_eq!(drive.files[7..10], intact);
        assert_eq!(drive.files[6].parents, ["entry"]);
        assert!(
            drive
                .calls
                .lock()
                .unwrap()
                .iter()
                .all(|(method, _)| matches!(*method, "GET" | "LIST"))
        );
    })
    .await
    .expect("archival preflight fixture finishes");
}

#[tokio::test]
async fn review_freezes_missing_folders_and_requires_a_distinct_stationary_equal_survivor() {
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        let mut drive = FakeDrive {
            files: vec![
                item("drive", "", "Shared", true),
                item("downloads", "drive", "Downloads", true),
                item("entry", "downloads", "Incoming", true),
                item("source", "entry", "A.mkv", false),
                item("survivor", "entry", "B.mkv", false),
            ],
            calls: Default::default(),
            item_error: None,
            list_error: None,
            long_listing: false,
        };
        let context = ReviewContext {
            format: 1,
            inventory: InventorySnapshot {
                source: super::super::InventorySource {
                    drive_id: "drive".into(),
                    root_id: "downloads".into(),
                    folder_id: "entry".into(),
                    folder_name: None,
                },
                account_id: "account".into(),
                credential_revision: 1,
                rules: vec![],
            },
            routes: vec![],
        };
        let mut candidate = Candidate {
            group: PlanGroup {
                id: "group".into(),
                version: 1,
                sequence: 1,
                label: "Épisode".into(),
                title_id: None,
            },
            before: Proof::from_item(&drive.files[3], "A.mkv".into()),
            sequence: 2,
            decision: PlanDecision::Identical,
            reason: refusal::PLAN_EQUAL_BYTES.into(),
            details: PlanDetails {
                title: Some("Épisode".into()),
                season: Some(1),
                pair: Some(ExistingPair {
                    media_file_id: None,
                    drive_file_id: Some("survivor".into()),
                    path: "B.mkv".into(),
                }),
                ..Default::default()
            },
            retained: Some(Proof::from_item(&drive.files[4], "B.mkv".into())),
        };
        async fn review(
            drive: &FakeDrive,
            context: &ReviewContext,
            candidate: &Candidate,
        ) -> Result<Snapshot, Block> {
            let mut snapshot = Snapshot::new(candidate);
            let (segments, survivor) = archive_inputs(candidate)?;
            inspect(
                &mut Reads::new(drive, context),
                candidate,
                &mut snapshot,
                &segments,
                survivor,
            )
            .await?;
            Ok(snapshot)
        }
        let snapshot = review(&drive, &context, &candidate).await.unwrap();
        assert_eq!(snapshot.destination_anchor_id.as_deref(), Some("drive"));
        assert_eq!(snapshot.folders[0].id.as_deref(), Some("downloads"));
        assert_eq!(snapshot.folders[1].id, None);
        assert_eq!(snapshot.folders[1].name, "Descartados");
        assert_eq!(snapshot.survivor.unwrap().id, "survivor");
        assert!(
            drive
                .calls
                .lock()
                .unwrap()
                .iter()
                .all(|(method, _)| matches!(*method, "GET" | "LIST"))
        );

        let version = candidate.before.version.take();
        assert_eq!(
            review(&drive, &context, &candidate).await.unwrap_err().0,
            refusal::EVIDENCE_MISSING
        );
        candidate.before.version = version;

        let retained = candidate.retained.take();
        assert_eq!(
            review(&drive, &context, &candidate).await.unwrap_err().0,
            refusal::EXEC_SURVIVOR_UNSAFE
        );
        candidate.retained = retained;
        drive.files[4].size = Some(11);
        assert_eq!(
            review(&drive, &context, &candidate).await.unwrap_err().0,
            refusal::EXEC_SURVIVOR_UNSAFE
        );
        drive.files[4].size = Some(10);
        drive.files.extend([
            item("archive", "downloads", "Descartados", true),
            item("deeper", "archive", "another folder", true),
        ]);
        drive.files[4].parents = vec!["deeper".into()];
        assert_eq!(
            review(&drive, &context, &candidate).await.unwrap_err().0,
            refusal::EXEC_SURVIVOR_UNSAFE
        );
        drive.files[4].parents = vec!["entry".into()];
        drive.files[4].trashed = true;
        assert_eq!(
            review(&drive, &context, &candidate).await.unwrap_err().0,
            refusal::EXEC_SURVIVOR_UNSAFE
        );
        drive.files[4].trashed = false;
        drive.files[4].version = Some(8);
        assert_eq!(
            review(&drive, &context, &candidate).await.unwrap_err().0,
            refusal::EXEC_SURVIVOR_UNSAFE
        );
        drive.files[4].version = Some(7);

        drive.files.extend([
            item("title1", "archive", "Épisode", true),
            item("title2", "archive", "E\u{301}pisode", true),
        ]);
        assert_eq!(
            review(&drive, &context, &candidate).await.unwrap_err().0,
            refusal::PLAN_DESTINATION_CONFLICT
        );
        drive.files[2].parents = vec!["archive".into()];
        assert_eq!(
            review(&drive, &context, &candidate).await.unwrap_err().0,
            refusal::EXEC_AREA_OVERLAP
        );
        drive.files[2].parents = vec!["downloads".into()];
        drive.files.retain(|row| !matches!(row.id.as_str(), "title1" | "title2"));
        let mut overlapping = context.clone();
        overlapping.inventory.source.folder_id = "downloads".into();
        assert_eq!(
            review(&drive, &overlapping, &candidate)
                .await
                .unwrap_err()
                .0,
            refusal::EXEC_ENTRY_ARCHIVE_ANCESTOR
        );

        for code in [
            drive_refusal::RATE_LIMITED,
            drive_refusal::DAILY_LIMIT_EXCEEDED,
            drive_refusal::UNAVAILABLE,
        ] {
            drive.item_error = Some(("survivor", code));
            assert_eq!(
                review(&drive, &context, &candidate).await.unwrap_err().0,
                code
            );
            drive.item_error = None;
            drive.list_error = Some(code);
            assert_eq!(
                review(&drive, &context, &candidate).await.unwrap_err().0,
                code
            );
            drive.list_error = None;
        }

        candidate.details.pair.as_mut().unwrap().drive_file_id = Some("source".into());
        assert_eq!(
            review(&drive, &context, &candidate).await.unwrap_err().0,
            refusal::EXEC_SURVIVOR_UNSAFE
        );
        let pair = candidate.details.pair.as_mut().unwrap();
        pair.media_file_id = Some("catalog-copy".into());
        pair.drive_file_id = None;
        assert_eq!(
            review(&drive, &context, &candidate).await.unwrap_err().0,
            refusal::EXEC_CATALOG_SURVIVOR_UNPROVED
        );

        // A catalog copy with a Drive ID still needs a resolved published
        // parent. An apparently equal file elsewhere on the drive is unsafe.
        candidate.retained = None;
        candidate.details.pair.as_mut().unwrap().drive_file_id = Some("survivor".into());
        drive.files.extend([
            item("published", "drive", "Library", true),
            item("published-title", "published", "Title", true),
        ]);
        drive.files[4].parents = vec!["published-title".into()];
        assert_eq!(
            review(&drive, &context, &candidate).await.unwrap_err().0,
            refusal::EXEC_SURVIVOR_UNSAFE
        );
        let mut published_context = context.clone();
        published_context.routes.push(serde_json::from_value(serde_json::json!({
            "selection": {"kind": "Series", "library_id": "lib", "root_id": "lib-root", "drive_id": "drive"},
            "root_path": "/fixtures/library",
            "drive_folder_id": "published",
            "naming": {
                "template": "{title} {episode_code}", "folder_template": "{title}",
                "season_template": "Season {season}", "specials_template": "Specials",
                "colon_replacement": "remove", "missing_metadata": "skip"
            }
        })).unwrap());
        let copy = review(&drive, &published_context, &candidate).await.unwrap().survivor.unwrap();
        assert_eq!(copy.path, "Library/Title/B.mkv");
        drive.files.iter_mut().find(|row| row.id == "published").unwrap().parents = vec!["archive".into()];
        assert_eq!(
            review(&drive, &published_context, &candidate).await.unwrap_err().0,
            refusal::EXEC_SURVIVOR_UNSAFE
        );


        drive.long_listing = true;
        drive.calls.lock().unwrap().clear();
        let mut reads = Reads::new(&drive, &context);
        for _ in 0..2 {
            assert_eq!(
                reads.child(&drive.files[0], DOWNLOADS).await.unwrap_err().0,
                refusal::EXEC_DRIVE_READ
            );
        }
        assert_eq!(drive.calls.lock().unwrap().len(), 10);
    })
    .await
    .expect("review reads complete");
}

#[test]
fn review_cache_evicts_the_least_recent_entry_and_keeps_pinned_folders() {
    let mut cache = Cache::new(2, "root");
    for id in ["root", "downloads", "discards"] {
        cache.pinned.insert(id.into());
        cache.insert(id.into(), id);
    }
    cache.insert("old".into(), "old");
    cache.insert("active".into(), "active");
    assert_eq!(cache.get("old"), Some(&"old"));
    cache.insert("next".into(), "next");
    for id in ["root", "downloads", "discards", "old", "next"] {
        assert_eq!(cache.get(id), Some(&id));
    }
    assert_eq!(cache.get("active"), None);
}
