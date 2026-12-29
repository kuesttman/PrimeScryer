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
}

#[async_trait]
impl ReviewDrive for FakeDrive {
    async fn item(&self, id: &str) -> DriveResult<DriveItem> {
        self.calls.lock().unwrap().push(("GET", id.into()));
        self.files
            .iter()
            .find(|item| item.id == id)
            .cloned()
            .ok_or(drive_refusal::ITEM_NOT_FOUND)
    }

    async fn children(&self, parent: &DriveItem, after: Option<&str>) -> DriveResult<FolderPage> {
        assert!(after.is_none());
        self.calls.lock().unwrap().push(("LIST", parent.id.clone()));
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
            survivor_stays: true,
        };
        async fn review(
            drive: &FakeDrive,
            context: &ReviewContext,
            candidate: &Candidate,
        ) -> Result<Snapshot, Block> {
            let mut snapshot = Snapshot::new(candidate);
            inspect(
                &mut Reads::new(drive, context),
                candidate,
                &mut snapshot,
                &archive_segments(candidate).unwrap(),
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

        candidate.survivor_stays = false;
        assert_eq!(
            review(&drive, &context, &candidate).await.unwrap_err().0,
            refusal::EXEC_SURVIVOR_UNSAFE
        );
        candidate.survivor_stays = true;
        drive.files[4].size = Some(11);
        assert_eq!(
            review(&drive, &context, &candidate).await.unwrap_err().0,
            refusal::EXEC_SURVIVOR_UNSAFE
        );
        drive.files[4].size = Some(10);
        drive.files.extend([
            item("archive", "downloads", "Descartados", true),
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
        candidate.details.pair.as_mut().unwrap().drive_file_id = Some("source".into());
        assert_eq!(
            review(&drive, &context, &candidate).await.unwrap_err().0,
            refusal::EXEC_SURVIVOR_UNSAFE
        );
    })
    .await
    .expect("review reads complete");
}
