use super::*;

#[tokio::test]
async fn discard_path_is_resolved_by_id_and_refuses_protected_areas() {
    use super::super::discard_path::{parse_discard_path, prove_discard_path};

    let path = parse_discard_path("Downloads/Quarentena/Descartados").unwrap();
    for invalid in [
        "/Downloads/Descartados",
        "Downloads/../Descartados",
        "Downloads/.scryer-recycle",
        "Downloads//Descartados",
    ] {
        assert_eq!(
            parse_discard_path(invalid).unwrap_err().validation_reason(),
            Some(refusal::EXEC_DISCARD_PATH_INVALID)
        );
    }
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        let drive = FakeDrive {
            files: vec![
                item("drive", "", "Shared", true),
                item("downloads", "drive", "Downloads", true),
                item("quarantine", "downloads", "Quarentena", true),
                item("entry", "downloads", "Incoming", true),
                item("archive", "quarantine", "Descartados", true),
                item("library", "archive", "Filmes", true),
            ],
            calls: Default::default(),
            item_error: None,
            list_error: None,
            long_listing: false,
        };
        assert!(
            prove_discard_path(&drive, "drive", "downloads", &path, &[], &["entry".into()])
                .await
                .is_ok()
        );
        for (libraries, entries) in [
            (vec!["library".into()], vec![]),
            (vec!["quarantine".into()], vec![]),
            (vec![], vec!["quarantine".into()]),
            (vec![], vec!["library".into()]),
        ] {
            let error =
                prove_discard_path(&drive, "drive", "downloads", &path, &libraries, &entries)
                    .await
                    .unwrap_err();
            assert_eq!(error.validation_reason(), Some(refusal::EXEC_AREA_OVERLAP));
        }
        assert_eq!(drive.files[4].parents, ["quarantine"]);
        assert_eq!(drive.files[5].parents, ["archive"]);
        assert!(
            drive
                .calls
                .lock()
                .unwrap()
                .iter()
                .all(|(verb, _)| matches!(*verb, "GET" | "LIST"))
        );
    })
    .await
    .expect("discard path proof fixture finishes");
}

#[tokio::test]
async fn archive_binding_requires_catalog_matches_and_rejects_false_absence() {
    use super::super::archive_scope::{
        ArchiveScope, CatalogSample, LibraryDriveProof, prove_binding, verify_live_folders,
    };

    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        let mut drive = FakeDrive {
            files: vec![
                item("drive", "", "Shared", true),
                item("library", "drive", "Library", true),
                item("show", "library", "Show", true),
                item("a", "show", "A.mkv", false),
                item("b", "show", "B.mkv", false),
                item("neighbor", "drive", "B.mkv", false),
            ],
            calls: Default::default(),
            item_error: None,
            list_error: None,
            long_listing: false,
        };
        let samples = [
            CatalogSample {
                path: "Show/A.mkv".into(),
                size: 10,
            },
            CatalogSample {
                path: "Show/B.mkv".into(),
                size: 10,
            },
        ];
        let LibraryDriveProof::Folder(proved) =
            prove_binding(&drive, "drive", Some("library"), &samples)
                .await
                .unwrap()
        else {
            panic!("expected a folder proof")
        };
        assert_eq!(proved.sparse_count, None);
        assert_eq!(proved.matched_sample_count, Some(2));
        for count in [0, 1] {
            let LibraryDriveProof::Folder(protected) =
                prove_binding(&drive, "drive", Some("library"), &samples[..count])
                    .await
                    .unwrap()
            else {
                panic!("expected a folder proof")
            };
            assert_eq!(protected.sparse_count, Some(count as i64));
            assert_eq!(protected.matched_sample_count, None);
            assert_eq!(protected.ancestry, proved.ancestry);
        }
        for (folder, sample, reason) in [
            (None, &samples[..1], refusal::EXEC_BINDING_PRESENT_ON_DRIVE),
            (
                Some("drive"),
                &samples[..],
                refusal::EXEC_BINDING_SAMPLE_MISMATCH,
            ),
            (None, &samples[..], refusal::EXEC_BINDING_PRESENT_ON_DRIVE),
            (
                None,
                &[
                    samples[0].clone(),
                    CatalogSample {
                        path: "Other/Missing.mkv".into(),
                        size: 10,
                    },
                ][..],
                refusal::EXEC_BINDING_SAMPLE_MIXED,
            ),
        ] {
            let error = prove_binding(&drive, "drive", folder, sample)
                .await
                .unwrap_err();
            assert_eq!(error.validation_reason(), Some(reason));
        }
        assert!(matches!(
            prove_binding(&drive, "drive", None, &[]).await.unwrap(),
            LibraryDriveProof::EmptyOutsideDrive
        ));
        let absent = [CatalogSample {
            path: "Other/A.mkv".into(),
            size: 10,
        }];
        assert!(
            matches!(prove_binding(&drive, "drive", None, &absent).await.unwrap(),
            LibraryDriveProof::SingleFileOutsideDrive(file) if file.path == absent[0].path)
        );
        drive.item_error = Some(("a", drive_refusal::UNAVAILABLE));
        let unreadable = prove_binding(&drive, "drive", None, &absent)
            .await
            .unwrap_err();
        assert_eq!(
            unreadable.validation_reason(),
            Some(refusal::EXEC_DRIVE_READ)
        );
        drive.item_error = None;
        assert_eq!(
            drive
                .files
                .iter()
                .map(|file| (file.id.as_str(), file.parents[0].as_str()))
                .collect::<Vec<_>>(),
            [
                ("drive", ""),
                ("library", "drive"),
                ("show", "library"),
                ("a", "show"),
                ("b", "show"),
                ("neighbor", "drive")
            ]
        );
        let scope = ArchiveScope {
            fingerprint: "fixture".into(),
            complete: true,
            sparse_reproof_required: false,
            protected_folders: [(proved.id, proved.ancestry)].into(),
            catalog_roots: None,
            discard: Default::default(),
        };
        verify_live_folders(&drive, "drive", &scope).await.unwrap();
        drive.item_error = Some(("library", drive_refusal::UNAVAILABLE));
        let unavailable = verify_live_folders(&drive, "drive", &scope)
            .await
            .unwrap_err();
        assert_eq!(
            unavailable.validation_reason(),
            Some(drive_refusal::UNAVAILABLE)
        );
        drive.item_error = None;
        drive.files[1].name = "Relocated library".into();
        let moved = verify_live_folders(&drive, "drive", &scope)
            .await
            .unwrap_err();
        assert_eq!(moved.validation_reason(), Some(refusal::EXEC_REVIEW_STALE));
        assert!(
            drive
                .calls
                .lock()
                .unwrap()
                .iter()
                .all(|(verb, _)| matches!(*verb, "GET" | "LIST" | "SEARCH"))
        );
        drive.files[2].name = "Série".into();
        drive.files[3].name = "Épisode.mkv".into();
        let decomposed = [CatalogSample {
            path: "Se\u{301}rie/E\u{301}pisode.mkv".into(),
            size: 10,
        }];
        let present = prove_binding(&drive, "drive", None, &decomposed)
            .await
            .unwrap_err();
        assert_eq!(
            present.validation_reason(),
            Some(refusal::EXEC_BINDING_PRESENT_ON_DRIVE)
        );
    })
    .await
    .expect("binding proof fixture finishes");
}

#[test]
fn catalog_path_may_only_match_the_proved_survivor() {
    use crate::intake::archive_scope::{ArchiveScope, CatalogPathMatch, protect_catalog_source};

    let root = item("bound-root", "drive", "Catalog", true);
    let season = item("season", "bound-root", "Season 1", true);
    let survivor = item("retained-id", "season", "Épisode.mkv", false);
    let chain = [season, root];
    let scope = ArchiveScope {
        fingerprint: "fixture".into(),
        complete: true,
        sparse_reproof_required: false,
        protected_folders: [("bound-root".into(), "proof".into())].into(),
        catalog_roots: None,
        discard: Default::default(),
    };
    let same_path = CatalogPathMatch {
        folder_id: Some("bound-root".into()),
        relative_path: "Season 1/Épisode.mkv".into(),
    };
    assert!(
        protect_catalog_source(
            std::slice::from_ref(&same_path),
            Some(&scope),
            "source-id",
            &survivor,
            &chain,
        )
        .is_ok()
    );
    let decomposed = CatalogPathMatch {
        relative_path: "Season 1/E\u{301}pisode.mkv".into(),
        ..same_path.clone()
    };
    assert!(
        protect_catalog_source(
            std::slice::from_ref(&decomposed),
            Some(&scope),
            "source-id",
            &survivor,
            &chain
        )
        .is_ok()
    );
    assert_eq!(
        protect_catalog_source(
            &[same_path.clone(), decomposed],
            Some(&scope),
            "source-id",
            &survivor,
            &chain
        )
        .unwrap_err()
        .0,
        refusal::EXEC_SOURCE_CATALOG_MATCH,
    );
    assert_eq!(
        protect_catalog_source(
            std::slice::from_ref(&same_path),
            Some(&scope),
            "retained-id",
            &survivor,
            &chain,
        )
        .unwrap_err()
        .0,
        refusal::EXEC_SOURCE_CATALOG_MATCH
    );
    let unbound = CatalogPathMatch {
        folder_id: None,
        ..same_path
    };
    assert_eq!(
        protect_catalog_source(&[unbound], Some(&scope), "source-id", &survivor, &chain,)
            .unwrap_err()
            .0,
        refusal::EXEC_SOURCE_CATALOG_MATCH
    );
}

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
    async fn named(&self, drive: &str, name: &str, after: Option<&str>) -> DriveResult<FolderPage> {
        assert!(after.is_none());
        self.calls.lock().unwrap().push(("SEARCH", name.into()));
        serde_json::from_value(serde_json::json!({"files": self.files.iter()
            .filter(|file| file.drive_id.as_deref() == Some(drive) && file.name == name)
            .map(|file| serde_json::json!({
                "id": file.id, "name": file.name, "parents": file.parents,
                "driveId": file.drive_id, "mimeType": file.mime_type,
            })).collect::<Vec<_>>()
        }))
        .map_err(|_| drive_refusal::LISTING_INCOMPLETE)
    }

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
async fn undo_preflight_verifies_original_parent_name_and_the_complete_after_proof() {
    use super::super::archive_scope::{ArchiveScope, DiscardPath};
    use super::super::execution::undo::preflight;

    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        let mut drive = FakeDrive {
            files: vec![
                item("drive", "", "Shared", true),
                item("downloads", "drive", "Downloads", true),
                item("entry", "downloads", "Incoming", true),
                item("archive", "downloads", "Descartados", true),
                item("show", "archive", "Show", true),
                item("season", "show", "Temporada 1", true),
                item("source", "season", "A.mkv", false),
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
                    folder_path: None,
                },
                account_id: "account".into(),
                credential_revision: 1,
                rules: vec![],
            },
            routes: vec![],
            archive_scope: Some(ArchiveScope {
                fingerprint: "fixture".into(),
                complete: true,
                sparse_reproof_required: false,
                protected_folders: Default::default(),
                catalog_roots: None,
                discard: DiscardPath::default(),
            }),
        };
        let origin = Proof::from_item(&item("source", "entry", "A.mkv", false), "A.mkv".into());
        drive.files[6].version = Some(8);
        let archived = Proof::from_item(
            &drive.files[6],
            "Downloads/Descartados/Show/Temporada 1/A.mkv".into(),
        );
        let intact = drive.files[7..].to_vec();
        let (from, to) = preflight(
            &mut Reads::new(&drive, "drive"),
            &context,
            &archived,
            &origin,
            "Downloads/Descartados",
            &[],
            true,
        )
        .await
        .unwrap();
        assert_eq!(from.version, 8);
        assert_eq!(from.parent_id.as_deref(), Some("season"));
        assert_eq!(to.parent.id, "entry");

        // Drive advances a moved file again on its own. The undo starts from
        // the version it reads now.
        drive.files[6].version = Some(9);
        let (from, _) = preflight(
            &mut Reads::new(&drive, "drive"),
            &context,
            &archived,
            &origin,
            "Downloads/Descartados",
            &[],
            true,
        )
        .await
        .unwrap();
        assert_eq!(from.version, 9);
        drive.files[6].version = Some(8);

        let occupant = item("occupant", "entry", "A.mkv", false);
        drive.files.push(occupant.clone());
        assert_eq!(
            preflight(
                &mut Reads::new(&drive, "drive"),
                &context,
                &archived,
                &origin,
                "Downloads/Descartados",
                &[],
                true
            )
            .await
            .err(),
            Some(refusal::UNDO_ORIGIN_OCCUPIED)
        );
        let moved = drive.files[6].clone();
        for (change, edit) in [
            ("an earlier version", {
                let mut file = moved.clone();
                file.version = Some(7);
                file
            }),
            ("other content", {
                let mut file = moved.clone();
                file.version = Some(9);
                file.md5 = Some("ffffffffffffffffffffffffffffffff".into());
                file
            }),
            ("another size", {
                let mut file = moved.clone();
                file.version = Some(9);
                file.size = Some(11);
                file
            }),
            ("another name", {
                let mut file = moved.clone();
                file.version = Some(9);
                file.name = "renamed.mkv".into();
                file
            }),
        ] {
            drive.files[6] = edit;
            assert_eq!(
                preflight(
                    &mut Reads::new(&drive, "drive"),
                    &context,
                    &archived,
                    &origin,
                    "Downloads/Descartados",
                    &[],
                    true
                )
                .await
                .err(),
                Some(refusal::UNDO_EFFECT_CHANGED),
                "{change}"
            );
        }
        drive.files[6] = moved;
        drive.files[2].trashed = true;
        assert_eq!(
            preflight(
                &mut Reads::new(&drive, "drive"),
                &context,
                &archived,
                &origin,
                "Downloads/Descartados",
                &[],
                true
            )
            .await
            .err(),
            Some(refusal::UNDO_ORIGIN_MISSING)
        );
        assert_eq!(drive.files[7..10], intact);
        assert_eq!(drive.files[10], occupant);
        assert!(
            drive
                .calls
                .lock()
                .unwrap()
                .iter()
                .all(|(verb, _)| matches!(*verb, "GET" | "LIST"))
        );
    })
    .await
    .unwrap();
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
                    folder_path: None,
                },
                account_id: "account".into(),
                credential_revision: 1,
                rules: vec![],
            },
            routes: vec![],
            archive_scope: None,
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
        let (_, destination) = archive_preflight(&drive, &context, &snapshot, &[], &[], &[])
            .await
            .ok()
            .unwrap();
        assert_eq!(destination.parent.id, "season");

        // Drain even a second window of GETs before listing a created parent.
        // The earlier LIST refusal still takes precedence over missing descendants.
        let mut deep = snapshot.clone();
        deep.folders
            .extend((0..MAX_CONCURRENT_READS_PER_ACCOUNT).map(|i| Segment {
                id: Some(format!("missing-{i}")),
                name: format!("Missing {i}"),
            }));
        drive.calls.lock().unwrap().clear();
        drive.list_error = Some(drive_refusal::RATE_LIMITED);
        assert_eq!(
            archive_parent(&drive, &context, &deep, &[], &["downloads".into()])
                .await
                .err(),
            Some(drive_refusal::RATE_LIMITED)
        );
        let calls = drive.calls.lock().unwrap().clone();
        assert_eq!(calls.len(), deep.folders.len() + 2);
        assert_eq!(calls.last(), Some(&("LIST", "drive".into())));
        drive.list_error = None;

        drive.files[7].version = Some(8);
        assert_eq!(
            archive_preflight(&drive, &context, &snapshot, &[], &[], &[])
                .await
                .err(),
            Some(refusal::EXEC_SURVIVOR_UNPROVED)
        );
        drive.files[7].version = Some(7);
        drive.files[6].version = Some(8);
        assert_eq!(
            archive_preflight(&drive, &context, &snapshot, &[], &[], &[])
                .await
                .err(),
            Some(refusal::EXEC_SOURCE_CHANGED)
        );
        drive.files[6].version = Some(7);
        assert_eq!(
            archive_preflight(&drive, &context, &snapshot, &["entry".into()], &[], &[])
                .await
                .err(),
            Some(refusal::EXEC_SOURCE_PUBLISHED)
        );

        let mut missing = snapshot.clone();
        missing.folders[3].id = None;
        assert_eq!(
            archive_preflight(&drive, &context, &missing, &[], &[], &[])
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
                    folder_path: None,
                },
                account_id: "account".into(),
                credential_revision: 1,
                rules: vec![],
            },
            routes: vec![],
            archive_scope: None,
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
            title_folder_path: None,
            current_catalog_pairs: Vec::new(),
        };
        async fn review(
            drive: &FakeDrive,
            context: &ReviewContext,
            candidate: &Candidate,
        ) -> Result<Snapshot, Block> {
            let mut snapshot = Snapshot::new(candidate);
            let (segments, survivor) = archive_inputs(context, candidate)?;
            inspect(
                &mut Reads::new(drive, &context.inventory.source.drive_id),
                context,
                candidate,
                &mut snapshot,
                &segments,
                survivor,
                &[],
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
        drive
            .files
            .retain(|row| !matches!(row.id.as_str(), "title1" | "title2"));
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
        published_context.archive_scope = Some(super::super::archive_scope::ArchiveScope {
            fingerprint: "fixture".into(),
            complete: true,
            sparse_reproof_required: false,
            protected_folders: [("published".into(), "fixture".into())].into(),
            catalog_roots: None,
            discard: Default::default(),
        });
        let copy = review(&drive, &published_context, &candidate)
            .await
            .unwrap()
            .survivor
            .unwrap();
        assert_eq!(copy.path, "Library/Title/B.mkv");
        drive
            .files
            .iter_mut()
            .find(|row| row.id == "published")
            .unwrap()
            .parents = vec!["archive".into()];
        assert_eq!(
            review(&drive, &published_context, &candidate)
                .await
                .unwrap_err()
                .0,
            refusal::EXEC_SURVIVOR_UNSAFE
        );

        drive.long_listing = true;
        drive.calls.lock().unwrap().clear();
        let mut reads = Reads::new(&drive, &context.inventory.source.drive_id);
        for _ in 0..2 {
            assert_eq!(
                reads
                    .child(&drive.files[0], "Downloads")
                    .await
                    .unwrap_err()
                    .0,
                refusal::EXEC_DRIVE_READ
            );
        }
        assert_eq!(drive.calls.lock().unwrap().len(), 10);
    })
    .await
    .expect("review reads complete");
}

const CATALOG_TITLE: &str = "Fixture Show (2020) [tmdbid-42]";
const CATALOG_SEASON: &str = "Season 01";

fn catalog_review_fixture() -> (FakeDrive, ReviewContext) {
    let drive = FakeDrive {
        files: vec![
            item("drive", "", "Shared", true),
            item("downloads", "drive", "Downloads", true),
            item("entry", "downloads", "Incoming", true),
            item("archive", "downloads", "Descartados", true),
            item("archive-title", "archive", CATALOG_TITLE, true),
            item("archive-season", "archive-title", CATALOG_SEASON, true),
            item("published", "drive", "Published", true),
            item("published-title", "published", CATALOG_TITLE, true),
            item("published-season", "published-title", CATALOG_SEASON, true),
        ],
        calls: Default::default(),
        item_error: None,
        list_error: None,
        long_listing: false,
    };
    let ancestry = folder_ancestry(&[drive.files[6].clone(), drive.files[0].clone()]);
    let context = ReviewContext {
        format: 1,
        inventory: InventorySnapshot {
            source: super::super::InventorySource {
                drive_id: "drive".into(),
                root_id: "downloads".into(),
                folder_id: "entry".into(),
                folder_name: None,
                folder_path: None,
            },
            account_id: "account".into(),
            credential_revision: 1,
            rules: vec![],
        },
        routes: vec![serde_json::from_value(serde_json::json!({
            "selection": {"kind": "Series", "library_id": "library", "root_id": "root", "drive_id": "drive"},
            "root_path": "/media/shows", "drive_folder_id": "published",
            "naming": {"template": "{title}", "folder_template": "{title}",
                "season_template": "Season {season}", "specials_template": "Specials",
                "colon_replacement": "remove", "missing_metadata": "skip"},
        })).unwrap()],
        archive_scope: Some(super::super::archive_scope::ArchiveScope {
            fingerprint: "fixture".into(),
            complete: true,
            sparse_reproof_required: false,
            protected_folders: [("published".into(), ancestry)].into(),
            catalog_roots: Some([("/media/shows".into(), super::super::archive_scope::CatalogRoot {
                library_id: "library".into(),
                folder_id: Some("published".into()),
                outside_drive: false,
            })].into()),
            discard: Default::default(),
        }),
    };
    (drive, context)
}

fn catalog_candidate(drive: &mut FakeDrive, sequence: i64) -> Candidate {
    let origin_name = format!("Copy-{sequence}.mkv");
    let catalog_name = format!("Episode-{sequence}.mkv");
    let before = item(&format!("copy-{sequence}"), "entry", &origin_name, false);
    drive.files.push(before.clone());
    drive.files.push(item(
        &format!("episode-{sequence}"),
        "published-season",
        &catalog_name,
        false,
    ));
    let pair = ExistingPair {
        media_file_id: Some(format!("catalog-{sequence}")),
        drive_file_id: None,
        path: format!("/media/shows/{CATALOG_TITLE}/{CATALOG_SEASON}/{catalog_name}"),
    };
    Candidate {
        group: PlanGroup {
            id: format!("group-{sequence}"),
            sequence,
            version: 1,
            label: "Fixture Show".into(),
            title_id: Some("fixture-show".into()),
        },
        sequence,
        decision: PlanDecision::Keep,
        reason: refusal::EVIDENCE_MISSING.into(),
        details: PlanDetails {
            title: Some("Fixture Show".into()),
            season: Some(1),
            pair: Some(pair.clone()),
            ..Default::default()
        },
        before: Proof::from_item(&before, origin_name),
        retained: None,
        title_folder_path: Some(format!("/media/shows/{CATALOG_TITLE}")),
        current_catalog_pairs: vec![pair],
    }
}

#[tokio::test]
async fn catalog_survivors_share_one_season_listing_for_two_hundred_files() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let (mut drive, context) = catalog_review_fixture();
        let candidates: Vec<_> = (1..=200)
            .map(|sequence| catalog_candidate(&mut drive, sequence))
            .collect();
        let mut reads = Reads::new(&drive, "drive");
        for candidate in candidates {
            let sequence = candidate.sequence;
            let (_, row, key) = materialize(&context, Some(&mut reads), candidate, &[], true)
                .await
                .unwrap();
            assert_eq!(row.action, Action::ArchiveIdentical);
            assert_eq!(row.reason, None);
            assert!(key.is_some());
            let retained = row.snapshot.survivor.unwrap();
            assert_eq!(retained.id, format!("episode-{sequence}"));
            assert_eq!(
                retained.path,
                format!("Published/{CATALOG_TITLE}/{CATALOG_SEASON}/Episode-{sequence}.mkv")
            );
            assert_eq!(retained.version.as_deref(), Some("7"));
        }
        let calls = drive.calls.lock().unwrap();
        for folder in ["published", "published-title", "published-season"] {
            let listings = calls
                .iter()
                .filter(|(method, id)| *method == "LIST" && id.as_str() == folder)
                .count();
            assert_eq!(listings, 1, "{folder}");
        }
    })
    .await
    .expect("one page of catalog comparisons finishes");
}

#[tokio::test]
async fn catalog_review_tries_the_next_equal_file_when_only_it_proves_the_catalog_path() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let (mut drive, context) = catalog_review_fixture();
        let mut candidate = catalog_candidate(&mut drive, 1);
        let alternate = catalog_candidate(&mut drive, 2);
        candidate
            .current_catalog_pairs
            .extend(alternate.current_catalog_pairs);
        let catalog = [CatalogPathMatch {
            folder_id: Some("published".into()),
            relative_path: format!("{CATALOG_TITLE}/{CATALOG_SEASON}/Episode-2.mkv"),
        }];
        let mut reads = Reads::new(&drive, "drive");
        let (_, row, key) = materialize(&context, Some(&mut reads), candidate, &catalog, true)
            .await
            .unwrap();
        assert_eq!(row.action, Action::ArchiveIdentical);
        assert_eq!(row.reason, None);
        assert!(key.is_some());
        assert_eq!(row.snapshot.survivor.unwrap().id, "episode-2");
        assert_eq!(
            row.snapshot
                .proposed_survivor
                .unwrap()
                .media_file_id
                .as_deref(),
            Some("catalog-2")
        );
    })
    .await
    .expect("review checks the next equal catalog candidate");
}

#[tokio::test]
async fn catalog_survivor_requires_unique_current_equal_evidence() {
    tokio::time::timeout(Duration::from_secs(10), async {
        for (case, reason) in [
            ("md5", refusal::PLAN_DIFFERENT_BYTES),
            ("size", refusal::PLAN_DIFFERENT_BYTES),
            ("missing", refusal::EXEC_CATALOG_SURVIVOR_UNPROVED),
            ("homonym", refusal::EXEC_CATALOG_SURVIVOR_UNPROVED),
            ("folder-homonym", refusal::EXEC_CATALOG_SURVIVOR_UNPROVED),
            ("other-drive", refusal::EXEC_DRIVE_READ),
            ("moved-root", refusal::EXEC_ROOT_BINDING_REQUIRED),
            ("catalog-changed", refusal::EXEC_CATALOG_SURVIVOR_UNPROVED),
        ] {
            let (mut drive, context) = catalog_review_fixture();
            let mut candidate = catalog_candidate(&mut drive, 1);
            match case {
                "md5" => drive.files.last_mut().unwrap().md5 = Some("f".repeat(32)),
                "size" => drive.files.last_mut().unwrap().size = Some(11),
                "missing" => {
                    drive.files.pop();
                }
                "homonym" => {
                    drive
                        .files
                        .push(item("homonym", "published-season", "Episode-1.mkv", false))
                }
                "folder-homonym" => drive.files.push(item(
                    "folder-homonym",
                    "published-title",
                    CATALOG_SEASON,
                    true,
                )),
                "other-drive" => {
                    drive.files.last_mut().unwrap().drive_id = Some("different-drive".into());
                }
                "moved-root" => drive.files[6].name = "Renamed".into(),
                "catalog-changed" => candidate.current_catalog_pairs.clear(),
                _ => unreachable!(),
            }
            let mut reads = Reads::new(&drive, "drive");
            let (_, row, key) = materialize(&context, Some(&mut reads), candidate, &[], true)
                .await
                .unwrap();
            assert_eq!(row.action, Action::Keep, "{case}");
            assert_eq!(row.reason.as_deref(), Some(reason), "{case}");
            assert!(row.snapshot.survivor.is_none());
            assert!(key.is_none());
        }
    })
    .await
    .expect("catalog survivor refusal cases finish");
}

#[tokio::test]
async fn catalog_review_freezes_nfc_folders_and_preflights_the_created_destination() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let (mut drive, context) = catalog_review_fixture();
        let mut candidate = catalog_candidate(&mut drive, 1);
        let title = "Se\u{301}rie";
        let season = "E\u{301}poca 01";
        drive.files.retain(|file| !file.id.starts_with("archive-"));
        for file in &mut drive.files {
            match file.id.as_str() {
                "published-title" => file.name = title.into(),
                "published-season" => file.name = season.into(),
                _ => {}
            }
        }
        candidate.title_folder_path = Some(format!("/media/shows/{title}"));
        candidate.current_catalog_pairs[0].path =
            format!("/media/shows/{title}/{season}/Episode-1.mkv");

        let (_, mut row, key) = materialize(
            &context,
            Some(&mut Reads::new(&drive, "drive")),
            candidate,
            &[],
            true,
        )
        .await
        .unwrap();
        assert_eq!(row.action, Action::ArchiveIdentical);
        assert_eq!(row.reason, None);
        let path = "Downloads/Descartados/Série/Época 01/Copy-1.mkv";
        assert_eq!(key.as_deref(), Some(path));
        assert_eq!(row.snapshot.destination_path.as_deref(), Some(path));

        let protected = ["published".into()];
        let mut created = Vec::new();
        for (index, id, parent, name) in [
            (2, "created-title", "archive", "Série"),
            (3, "created-season", "created-title", "Época 01"),
        ] {
            let segment = &row.snapshot.folders[index];
            assert_eq!(segment.id, None);
            let mut folder = row.snapshot.clone();
            folder.before.name = segment.name.clone();
            folder.folders.truncate(index);
            let destination = folder_preflight(&drive, &context, &folder, &protected, &created)
                .await
                .unwrap();
            assert_eq!(destination.name, name);
            assert_eq!(destination.parent.id, parent);
            drive.files.push(item(id, parent, name, true));
            row.snapshot.folders[index].id = Some(id.into());
            created.push(id.into());
        }
        let (before, destination) =
            archive_preflight(&drive, &context, &row.snapshot, &protected, &created, &[])
                .await
                .unwrap();
        assert_eq!(before.id, "copy-1");
        assert_eq!(destination.parent.id, "created-season");

        // Reviews already approved may have frozen the original spellings.
        row.snapshot.folders[2].name = title.into();
        row.snapshot.folders[3].name = season.into();
        let (_, destination) =
            archive_preflight(&drive, &context, &row.snapshot, &protected, &created, &[])
                .await
                .unwrap();
        assert_eq!(destination.parent.id, "created-season");
    })
    .await
    .expect("normalized catalog folders pass review and execution preflight");
}

#[tokio::test]
async fn catalog_review_uses_only_the_nearest_root_binding() {
    use super::super::archive_scope::CatalogRoot;

    tokio::time::timeout(Duration::from_secs(10), async {
        let (mut drive, mut context) = catalog_review_fixture();
        let mut candidate = catalog_candidate(&mut drive, 1);
        candidate.current_catalog_pairs[0].path =
            format!("/media/shows/Nested/{CATALOG_TITLE}/{CATALOG_SEASON}/Episode-1.mkv");
        candidate.title_folder_path = Some(format!("/media/shows/Nested/{CATALOG_TITLE}"));
        // The outer binding could otherwise resolve this exact relative path.
        drive
            .files
            .push(item("nested", "published", "Nested", true));
        drive.files[7].parents = vec!["nested".into()];
        let scope = context.archive_scope.as_mut().unwrap();
        scope.protected_folders.insert(
            "nested".into(),
            folder_ancestry(&[
                drive.files.last().unwrap().clone(),
                drive.files[6].clone(),
                drive.files[0].clone(),
            ]),
        );
        scope.catalog_roots.as_mut().unwrap().insert(
            "/media/shows/Nested".into(),
            CatalogRoot {
                library_id: "library".into(),
                folder_id: Some("nested".into()),
                outside_drive: false,
            },
        );
        let target = catalog_target(&context, &candidate, &candidate.current_catalog_pairs[0])
            .ok()
            .unwrap();
        assert_eq!(target.folder_id, "nested");
        assert_eq!(
            target.components,
            [CATALOG_TITLE, CATALOG_SEASON, "Episode-1.mkv"]
        );
        assert_eq!(
            catalog_survivor(&mut Reads::new(&drive, "drive"), &target, &candidate.before)
                .await
                .unwrap(),
            "episode-1"
        );

        let scope = context.archive_scope.as_mut().unwrap();
        scope
            .catalog_roots
            .as_mut()
            .unwrap()
            .get_mut("/media/shows/Nested")
            .unwrap()
            .folder_id = None;
        scope.protected_folders.remove("nested");
        drive.calls.lock().unwrap().clear();
        let (_, row, key) = materialize(
            &context,
            Some(&mut Reads::new(&drive, "drive")),
            candidate,
            &[],
            true,
        )
        .await
        .unwrap();
        assert_eq!(row.action, Action::Keep);
        assert_eq!(
            row.reason.as_deref(),
            Some(refusal::EXEC_ROOT_BINDING_REQUIRED)
        );
        assert!(key.is_none());
        assert!(drive.calls.lock().unwrap().is_empty());
    })
    .await
    .expect("nested catalog root review finishes");
}

#[tokio::test]
async fn catalog_review_keeps_the_published_file_inside_the_entry() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let (mut drive, mut context) = catalog_review_fixture();
        let mut candidate = catalog_candidate(&mut drive, 1);
        drive.files[6].parents = vec!["entry".into()];
        context
            .archive_scope
            .as_mut()
            .unwrap()
            .protected_folders
            .insert(
                "published".into(),
                folder_ancestry(&[6, 2, 1, 0].map(|index| drive.files[index].clone())),
            );
        candidate.before = Proof::from_item(
            drive.files.last().unwrap(),
            format!("Published/{CATALOG_TITLE}/{CATALOG_SEASON}/Episode-1.mkv"),
        );
        let (_, published, key) = materialize(
            &context,
            Some(&mut Reads::new(&drive, "drive")),
            candidate,
            &[],
            true,
        )
        .await
        .unwrap();
        assert_eq!(published.action, Action::Keep);
        assert_eq!(
            published.reason.as_deref(),
            Some(refusal::PLAN_CATALOG_PATH)
        );
        assert!(key.is_none());
    })
    .await
    .expect("review preserves the published file inside the entry");
}

#[tokio::test]
async fn catalog_review_keeps_the_published_file_in_either_pair_order_without_drive_reads() {
    tokio::time::timeout(Duration::from_secs(10), async {
        for reverse in [false, true] {
            let (mut drive, mut context) = catalog_review_fixture();
            let mut candidate = catalog_candidate(&mut drive, 1);
            drive.files[6].parents = vec!["entry".into()];
            context
                .archive_scope
                .as_mut()
                .unwrap()
                .protected_folders
                .insert(
                    "published".into(),
                    folder_ancestry(&[6, 2, 1, 0].map(|index| drive.files[index].clone())),
                );
            let relative = format!("{CATALOG_TITLE}/{CATALOG_SEASON}/Episode-1.mkv");
            let source = drive.files.last().unwrap().clone();
            let alternate = catalog_candidate(&mut drive, 2);
            candidate
                .current_catalog_pairs
                .extend(alternate.current_catalog_pairs);
            if reverse {
                candidate.current_catalog_pairs.reverse();
            }
            let folders = HashMap::from([("published".into(), "Published/".into())]);

            // A matching suffix under another directory cannot identify the source.
            candidate.before = Proof::from_item(&source, format!("Other/{relative}"));
            candidate.mark_catalog_source(&context, &folders);
            assert!(needs_drive(&context, &candidate));

            candidate.before = Proof::from_item(&source, format!("Published/{relative}"));
            candidate.mark_catalog_source(&context, &folders);
            assert!(!needs_drive(&context, &candidate), "reverse={reverse}");
            let (_, published, key) = materialize(
                &context,
                Some(&mut Reads::new(&drive, "drive")),
                candidate,
                &[],
                true,
            )
            .await
            .unwrap();
            assert_eq!(published.action, Action::Keep, "reverse={reverse}");
            assert_eq!(
                published.reason.as_deref(),
                Some(refusal::PLAN_CATALOG_PATH),
                "reverse={reverse}"
            );
            assert!(published.snapshot.survivor.is_none());
            assert!(key.is_none());
            assert!(drive.calls.lock().unwrap().is_empty());
        }
    })
    .await
    .expect("review preserves the published file inside the entry");
}

#[tokio::test]
async fn catalog_review_keeps_only_the_copy_with_an_occupied_discard_destination() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let (mut drive, context) = catalog_review_fixture();
        let occupied = catalog_candidate(&mut drive, 1);
        let mut available = catalog_candidate(&mut drive, 2);
        available.group = occupied.group.clone();
        drive
            .files
            .push(item("existing", "archive-season", "Copy-1.mkv", false));
        let mut reads = Reads::new(&drive, "drive");
        let (_, row, key) = materialize(&context, Some(&mut reads), occupied, &[], true)
            .await
            .unwrap();
        assert_eq!(row.action, Action::Keep);
        assert_eq!(
            row.reason.as_deref(),
            Some(refusal::PLAN_DESTINATION_CONFLICT)
        );
        assert!(key.is_none());
        let (_, row, key) = materialize(&context, Some(&mut reads), available, &[], true)
            .await
            .unwrap();
        assert_eq!(row.action, Action::ArchiveIdentical);
        assert_eq!(row.reason, None);
        assert!(key.is_some());
    })
    .await
    .expect("occupied discard destination leaves its sibling eligible");
}

#[tokio::test]
async fn archived_catalog_copy_rechecks_survivor_and_falls_back_without_title_folder() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let (mut drive, context) = catalog_review_fixture();
        let candidate = catalog_candidate(&mut drive, 1);
        let (_, row, _) = materialize(
            &context,
            Some(&mut Reads::new(&drive, "drive")),
            candidate,
            &[],
            true,
        )
        .await
        .unwrap();
        let protected = ["published".into()];
        let (_, destination) =
            archive_preflight(&drive, &context, &row.snapshot, &protected, &[], &[])
                .await
                .unwrap();
        assert_eq!(destination.parent.id, "archive-season");

        drive.files.last_mut().unwrap().version = Some(8);
        assert_eq!(
            archive_preflight(&drive, &context, &row.snapshot, &protected, &[], &[])
                .await
                .err(),
            Some(refusal::EXEC_SURVIVOR_UNPROVED)
        );
        drive.files.pop();
        assert_eq!(
            archive_preflight(&drive, &context, &row.snapshot, &protected, &[], &[])
                .await
                .err(),
            Some(refusal::EXEC_SURVIVOR_UNPROVED)
        );

        let mut candidate = catalog_candidate(&mut drive, 2);
        candidate.title_folder_path = None;
        let (_, row, _) = materialize(
            &context,
            Some(&mut Reads::new(&drive, "drive")),
            candidate,
            &[],
            true,
        )
        .await
        .unwrap();
        assert_eq!(row.action, Action::ArchiveIdentical);
        assert_eq!(row.reason, None);
        assert_eq!(
            row.snapshot.destination_path.as_deref(),
            Some("Downloads/Descartados/Fixture Show/Temporada 1/Copy-2.mkv")
        );
    })
    .await
    .expect("frozen catalog survivor is checked at preflight");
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
