use super::*;
use scryer_application::episode_file_segments::{SegmentInput, SegmentPosition, SegmentRow};
use scryer_application::episode_segments_refusal as refusal;
use scryer_application::file_tags::{FileTagChange, FileTagRepository, FileTagSource};
use scryer_application::location::merge::engine::{TitleMergeRepository, plan_merge};
use scryer_application::recycle_bin::RecycleBinConfig;
use scryer_application::testing::{
    UpgradeForTestInput, execute_manual_upgrade_for_test, execute_upgrade_for_test,
};
use scryer_application::upgrade::UpgradeResult;
use scryer_application::{AppResult, AppUseCase, FileImporter};
use scryer_domain::{ImportFileResult, ImportMode, ImportSourceSnapshot};
use scryer_infrastructure_library::media::libraries::title_merge_store::TitleMergeStore;
use scryer_infrastructure_workflow::workflow::file_importer::FsFileImporter;
use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

fn input(world: &World, path: String) -> Vec<SegmentInput> {
    vec![SegmentInput {
        title_id: world.title.id.clone(),
        file_path: path,
        positions: vec![
            SegmentPosition {
                season: 1,
                episode: 101,
            },
            SegmentPosition {
                season: 1,
                episode: 103,
            },
        ],
    }]
}

async fn confirm(world: &World, rows: Vec<SegmentInput>, id: &str) -> (String, Vec<SegmentRow>) {
    let preview = world
        .ctx_app
        .preview_episode_file_segments(&world.actor, rows.clone())
        .await
        .unwrap();
    let run = world
        .ctx_app
        .apply_episode_file_segments(&world.actor, rows, preview.fingerprint, id.into())
        .await
        .unwrap();
    assert!(
        run.rows.iter().all(|row| row.refusal.is_none()),
        "{:?}",
        run.rows
    );
    (run.batch_id, run.rows)
}

const SEGMENTS_TAG_ID: &str = "system:episode_segments";
const SEGMENT_TAG_PAGE: &str = r#"
    query($input: ID!, $after: ID) {
        fileTagFileCount(tagId: $input)
        taggedMediaFileIds(tagId: $input, after: $after, limit: 1)
    }"#;

#[test]
fn sqlite_computed_episode_segments_file_tag() {
    run_refresh_test("segment-tag-sqlite", || async {
        tokio::time::timeout(Duration::from_secs(120), async {
            exercise_computed_file_tag(World::sqlite(MediaFacet::Series).await).await;
        })
        .await
        .expect("SQLite computed tag test must complete");
    });
}

#[test]
#[ignore = "requires SCRYER_TEST_POSTGRES_URL pointing to an isolated PostgreSQL test database"]
fn postgres_computed_episode_segments_file_tag() {
    run_refresh_test("segment-tag-postgres", || async {
        tokio::time::timeout(Duration::from_secs(120), async {
            let Some(world) = World::postgres(MediaFacet::Series).await else {
                return;
            };
            exercise_computed_file_tag(world).await;
        })
        .await
        .expect("PostgreSQL computed tag test must complete");
    });
}

async fn title_with_file_tags(world: &World, actor: &User) -> Value {
    let req = Request::new(
        "query($input: ID!) {
            title(id: $input) {
                mediaFiles { id tags { origin definition { code readOnly } ruleId reason { measure } } }
            }
        }",
    )
    .variables(Variables::from_json(json!({ "input": world.title.id })))
    .data(actor.clone())
    .data(scryer_interface::RequestLoaders::new(
        world.ctx_app.clone(),
        actor.clone(),
    ));
    serde_json::to_value(world.schema.execute(req).await).unwrap()
}

async fn file_tags(world: &World, file_id: &str) -> Value {
    let body = title_with_file_tags(world, &world.actor).await;
    assert_no_errors(&body);
    body["data"]["title"]["mediaFiles"]
        .as_array()
        .unwrap()
        .iter()
        .find(|file| file["id"] == file_id)
        .expect("catalog file in title response")["tags"]
        .clone()
}

async fn segment_tag_page(world: &World, actor: &User, after: Option<&str>) -> Value {
    let req = Request::new(SEGMENT_TAG_PAGE)
        .variables(Variables::from_json(
            json!({ "input": SEGMENTS_TAG_ID, "after": after }),
        ))
        .data(actor.clone());
    let body = serde_json::to_value(world.schema.execute(req).await).unwrap();
    assert_no_errors(&body);
    body["data"].clone()
}

async fn tagged_files_page(world: &World, actor: &User, filter: Value, after: Value) -> Value {
    let req = Request::new(
        r#"query($filter: TaggedMediaFileFilterInput, $after: String) {
            taggedMediaFiles(filter: $filter, first: 1, after: $after) {
                nodes {
                    fileId title { id } library { id } facet filePath
                    tags { origin definition { code readOnly } ruleId reason { measure } }
                    episodePreview { episodes { id episodeNumber } hasMore }
                }
                pageInfo { endCursor hasNextPage }
            }
        }"#,
    )
    .variables(Variables::from_json(
        json!({ "filter": filter, "after": after }),
    ))
    .data(actor.clone());
    serde_json::to_value(world.schema.execute(req).await).unwrap()
}

async fn exercise_computed_file_tag(world: World) {
    let vocabulary = world
        .run(
            r#"{ fileTagDefinitions(after: "A", limit: 1) { id code name system readOnly } }"#,
            Value::Null,
        )
        .await;
    assert_no_errors(&vocabulary);
    assert_eq!(
        vocabulary["data"]["fileTagDefinitions"],
        json!([{
            "id": SEGMENTS_TAG_ID, "code": "EPISODE_SEGMENTS", "name": null,
            "system": true, "readOnly": true
        }])
    );

    let season = world.season(1).await;
    let first = world.episode(&season, 1, 101, 101, None, 101).await;
    world.episode(&season, 1, 103, 103, None, 103).await;
    let file = world.file("first.mkv", &first).await;
    let other = world.file("second.mkv", &first).await;
    let rows = input(&world, format!("/synthetic/{}/first.mkv", world.title.id));
    let other_rows = input(&world, format!("/synthetic/{}/second.mkv", world.title.id));
    assert_eq!(file_tags(&world, &file).await, json!([]));
    let (batch, _) = confirm(&world, rows.clone(), "tag-first").await;
    let (other_batch, _) = confirm(&world, other_rows.clone(), "tag-second").await;

    let tagged = json!({ "origin": "COMPUTED", "definition": { "code": "EPISODE_SEGMENTS", "readOnly": true },
                        "ruleId": null, "reason": null });
    assert_eq!(file_tags(&world, &file).await, json!([tagged]));
    assert_eq!(file_tags(&world, &other).await, json!([tagged]));

    let mut ordered = [file.as_str(), other.as_str()];
    ordered.sort_unstable();
    for (after, expected) in [
        (None, json!([ordered[0]])),
        (Some(ordered[0]), json!([ordered[1]])),
        (Some(ordered[1]), json!([])),
    ] {
        assert_eq!(
            segment_tag_page(&world, &world.actor, after).await,
            json!({ "fileTagFileCount": 2, "taggedMediaFileIds": expected })
        );
    }
    let filter = json!({
        "tagId": SEGMENTS_TAG_ID,
        "libraryId": world.title.library_id,
        "facets": ["SERIES", "ANIME"]
    });
    let page = tagged_files_page(&world, &world.actor, filter.clone(), Value::Null).await;
    assert_no_errors(&page);
    let page = &page["data"]["taggedMediaFiles"];
    let node = &page["nodes"][0];
    assert_eq!(node["fileId"], ordered[0]);
    assert_eq!(node["title"]["id"], json!(world.title.id));
    assert_eq!(node["library"]["id"], json!(world.title.library_id));
    assert_eq!(node["facet"], "SERIES");
    assert_eq!(node["tags"], json!([tagged]));
    assert!(
        node["filePath"]
            .as_str()
            .unwrap()
            .starts_with("/synthetic/")
    );
    assert_eq!(
        node["episodePreview"]["episodes"].as_array().unwrap().len(),
        2
    );
    assert_eq!(node["episodePreview"]["hasMore"], false);
    assert_eq!(page["pageInfo"]["hasNextPage"], true);
    let cursor = page["pageInfo"]["endCursor"].clone();
    let mut reordered = filter.clone();
    reordered["facets"] = json!(["ANIME", "SERIES", "ANIME"]);
    let second = tagged_files_page(&world, &world.actor, reordered, cursor.clone()).await;
    assert_no_errors(&second);
    let second = &second["data"]["taggedMediaFiles"];
    assert_eq!(second["nodes"][0]["fileId"], ordered[1]);
    assert_eq!(second["pageInfo"]["hasNextPage"], false);
    let end = tagged_files_page(
        &world,
        &world.actor,
        filter.clone(),
        second["pageInfo"]["endCursor"].clone(),
    )
    .await;
    assert_no_errors(&end);
    assert_eq!(end["data"]["taggedMediaFiles"]["nodes"], json!([]));
    assert!(end["data"]["taggedMediaFiles"]["pageInfo"]["endCursor"].is_null());

    let mut narrower = filter.clone();
    narrower["facets"] = json!(["SERIES"]);
    for (requested, token) in [
        (filter.clone(), json!("invalid!")),
        (json!({ "tagId": SEGMENTS_TAG_ID }), cursor.clone()),
        (narrower, cursor.clone()),
    ] {
        let refused = tagged_files_page(&world, &world.actor, requested, token).await;
        assert_eq!(
            refused["errors"][0]["extensions"]["reason"],
            "FILE_TAG_INVALID_CURSOR"
        );
    }
    for facets in [json!(["MOVIE"]), json!([])] {
        let wrong_facet = tagged_files_page(
            &world,
            &world.actor,
            json!({ "libraryId": world.title.library_id, "facets": facets }),
            Value::Null,
        )
        .await;
        assert_no_errors(&wrong_facet);
        assert_eq!(wrong_facet["data"]["taggedMediaFiles"]["nodes"], json!([]));
    }
    let another_library = LibraryStore::new(segment_test_datastore(&world))
        .list(None)
        .await
        .unwrap()
        .into_iter()
        .find(|library| library.id != world.title.library_id)
        .expect("a default library without these files");
    let mut viewer = User::new_admin("segment-tag-viewer");
    viewer.authorization = UserAuthorization {
        libraries: HashMap::from([(
            another_library.id.clone(),
            LibraryPermissionMask::from_permission(LibraryPermission::View),
        )]),
        loaded: true,
        ..UserAuthorization::default()
    };
    assert_eq!(
        segment_tag_page(&world, &viewer, None).await,
        json!({ "fileTagFileCount": 0, "taggedMediaFileIds": [] })
    );
    let denied = title_with_file_tags(&world, &viewer).await;
    assert_eq!(
        denied["errors"][0]["extensions"]["reason"], "AUTHORIZATION_LIBRARY_ACCESS_DENIED",
        "{denied}"
    );
    assert!(denied["data"]["title"].is_null(), "{denied}");
    // Check the field's loader directly because the title query hides the whole file.
    let loaders = scryer_interface::RequestLoaders::new(world.ctx_app.clone(), viewer.clone());
    assert!(
        loaders
            .media_file_tags
            .load_one(file.clone())
            .await
            .unwrap()
            .is_none()
    );
    viewer.authorization.libraries.insert(
        world.title.library_id.clone(),
        LibraryPermissionMask::from_permission(LibraryPermission::View),
    );
    assert_eq!(
        segment_tag_page(&world, &viewer, None).await,
        json!({ "fileTagFileCount": 2, "taggedMediaFileIds": [ordered[0]] })
    );

    let denied = tagged_files_page(&world, &viewer, filter.clone(), cursor.clone()).await;
    assert_eq!(
        denied["errors"][0]["extensions"]["reason"],
        "AUTHORIZATION_LIBRARY_ACCESS_DENIED"
    );
    viewer.authorization.libraries.insert(
        another_library.id.clone(),
        LibraryPermissionMask::from_permission(LibraryPermission::ManageTitles),
    );
    viewer.authorization.libraries.insert(
        world.title.library_id.clone(),
        LibraryPermissionMask::from_permission(LibraryPermission::ManageTitles),
    );
    assert_no_errors(&tagged_files_page(&world, &viewer, filter.clone(), Value::Null).await);
    viewer.authorization.libraries.insert(
        world.title.library_id.clone(),
        LibraryPermissionMask::from_permission(LibraryPermission::View),
    );
    let denied = tagged_files_page(&world, &viewer, filter.clone(), cursor).await;
    assert_eq!(
        denied["errors"][0]["extensions"]["reason"],
        "AUTHORIZATION_LIBRARY_ACCESS_DENIED"
    );
    let mixed_access = tagged_files_page(&world, &viewer, Value::Null, Value::Null).await;
    assert_no_errors(&mixed_access);
    assert_eq!(mixed_access["data"]["taggedMediaFiles"]["nodes"], json!([]));

    let manual = format!(
        r#"mutation($input: ID!) {{ setManualFileTag(tagId: $input, fileIds: ["{file}"], apply: true) }}"#
    );
    let applied = world.run(&manual, json!("system:low_quality")).await;
    assert_no_errors(&applied);
    let mut rule = FileTagChange {
        tag_id: "system:low_quality".into(),
        file_ids: vec![file.clone()],
        source: FileTagSource::Rule {
            rule_id: "bitrate-rule".into(),
            measure: "bitrate_kbps".into(),
            measured_value: Some("450".into()),
            threshold: Some("1000".into()),
        },
        apply: true,
        assigned_at: chrono::Utc::now(),
        allowed_libraries: vec![world.title.library_id.clone()],
    };
    assert_eq!(
        world.media_files.change_assignments(&rule).await.unwrap(),
        1
    );
    assert_eq!(
        file_tags(&world, &file).await,
        json!([
            tagged,
            { "origin": "MANUAL", "definition": { "code": "LOW_QUALITY", "readOnly": false },
              "ruleId": null, "reason": null },
            { "origin": "RULE", "definition": { "code": "LOW_QUALITY", "readOnly": false },
              "ruleId": "bitrate-rule", "reason": { "measure": "bitrate_kbps" } }
        ])
    );
    // The persisted and computed branches overlap, and the persisted branch
    // also sees one row per assignment source. The page still contains each file once.
    let all = tagged_files_page(&world, &world.actor, Value::Null, Value::Null).await;
    assert_no_errors(&all);
    assert_eq!(
        all["data"]["taggedMediaFiles"]["nodes"][0]["fileId"],
        ordered[0]
    );
    let all_next = tagged_files_page(
        &world,
        &world.actor,
        json!({ "facets": null }),
        all["data"]["taggedMediaFiles"]["pageInfo"]["endCursor"].clone(),
    )
    .await;
    assert_no_errors(&all_next);
    assert_eq!(
        all_next["data"]["taggedMediaFiles"]["nodes"][0]["fileId"],
        ordered[1]
    );
    assert_eq!(
        all_next["data"]["taggedMediaFiles"]["pageInfo"]["hasNextPage"],
        false
    );
    for page in [&all, &all_next] {
        let node = &page["data"]["taggedMediaFiles"]["nodes"][0];
        assert_eq!(
            node["tags"],
            file_tags(&world, node["fileId"].as_str().unwrap()).await
        );
    }

    for mutation in [
        manual.clone(),
        manual.replace("apply: true", "apply: false"),
        "mutation($input: ID!) { updateFileTagDefinition(id: $input, color: \"green\") { id } }"
            .into(),
        "mutation($input: ID!) { deleteFileTagDefinition(id: $input) }".into(),
    ] {
        let refused = world.run(&mutation, json!(SEGMENTS_TAG_ID)).await;
        assert_eq!(
            refused["errors"][0]["extensions"]["reason"], "FILE_TAG_COMPUTED_IMMUTABLE",
            "{refused}"
        );
    }
    // There is no public file-tag rule mutation yet. The rule writer enters
    // through the same repository port that persists manual assignments.
    rule.tag_id = SEGMENTS_TAG_ID.into();
    assert_eq!(
        world
            .media_files
            .change_assignments(&rule)
            .await
            .unwrap_err()
            .validation_reason(),
        Some("FILE_TAG_COMPUTED_IMMUTABLE")
    );

    let reverted = world
        .ctx_app
        .revert_episode_file_segments(&world.actor, other_batch)
        .await
        .unwrap();
    assert!(reverted.rows[0].refusal.is_none(), "{:?}", reverted.rows);
    assert_eq!(file_tags(&world, &other).await, json!([]));
    assert_eq!(
        segment_tag_page(&world, &world.actor, None).await,
        json!({ "fileTagFileCount": 1, "taggedMediaFileIds": [&file] })
    );
    let manual_other = manual.replace(file.as_str(), other.as_str());
    assert_no_errors(
        &world
            .run(&manual_other, json!("system:nonstandard_codec"))
            .await,
    );
    let reverted_page = tagged_files_page(
        &world,
        &world.actor,
        json!({ "tagId": "system:nonstandard_codec" }),
        Value::Null,
    )
    .await;
    assert_no_errors(&reverted_page);
    let reverted_node = &reverted_page["data"]["taggedMediaFiles"]["nodes"][0];
    let manual_tag = json!({
        "origin": "MANUAL",
        "definition": { "code": "NONSTANDARD_CODEC", "readOnly": false },
        "ruleId": null,
        "reason": null
    });
    assert_eq!(reverted_node["fileId"], other.as_str());
    assert_eq!(reverted_node["tags"], json!([manual_tag]));
    let ended = world.run(
        "mutation($input: ID!) { revertEpisodeFileSegments(batchId: $input, mode: END_PROTECTION) { rows { refusal } } }",
        json!(batch),
    ).await;
    assert_no_errors(&ended);
    assert!(
        ended["data"]["revertEpisodeFileSegments"]["rows"][0]["refusal"].is_null(),
        "{ended}"
    );
    assert_eq!(file_tags(&world, &file).await.as_array().unwrap().len(), 2);
    let empty = json!({ "fileTagFileCount": 0, "taggedMediaFileIds": [] });
    assert_eq!(segment_tag_page(&world, &world.actor, None).await, empty);

    confirm(&world, rows, "tag-orphan").await;
    world.media_files.delete_media_file(&file).await.unwrap();
    assert!(segment_records(&world).await.iter().any(|record| {
        record["fileId"] == file.as_str()
            && record["status"] == "ORPHANED"
            && record["fileExists"] == false
    }));
    assert_eq!(segment_tag_page(&world, &world.actor, None).await, empty);
    assert!(
        world
            .media_files
            .list_assignments(std::slice::from_ref(&file))
            .await
            .unwrap()
            .is_empty()
    );

    confirm(&world, other_rows, "tag-title-mismatch").await;
    assert_eq!(
        segment_tag_page(&world, &world.actor, None).await,
        json!({ "fileTagFileCount": 1, "taggedMediaFileIds": [&other] })
    );
    let mut previous_title = world.title.clone();
    previous_title.id = Id::new().0;
    previous_title.name = "Previous segment title".into();
    previous_title.external_ids.clear();
    previous_title.folder_path = None;
    let previous_title = TitleStore::new(segment_test_datastore(&world))
        .create(previous_title)
        .await
        .unwrap();
    world
        .exec(format!(
            "UPDATE ps_episode_file_segments SET title_id = '{}' \
             WHERE file_id = '{other}' AND reverted_at IS NULL",
            previous_title.id
        ))
        .await;
    assert_eq!(file_tags(&world, &other).await, json!([manual_tag]));
    assert_eq!(segment_tag_page(&world, &world.actor, None).await, empty);
    let mismatched = tagged_files_page(&world, &world.actor, filter, Value::Null).await;
    assert_no_errors(&mismatched);
    assert_eq!(mismatched["data"]["taggedMediaFiles"]["nodes"], json!([]));

    // Give the remaining file more than three episode links.
    for number in 104..=106 {
        let episode = world
            .episode(
                &season,
                1,
                number,
                i64::from(number),
                None,
                i64::from(number),
            )
            .await;
        world
            .media_files
            .link_file_to_episode(&other, &episode)
            .await
            .unwrap();
    }
    let page = tagged_files_page(&world, &world.actor, Value::Null, Value::Null).await;
    assert_no_errors(&page);
    let node = &page["data"]["taggedMediaFiles"]["nodes"][0];
    assert_eq!(node["tags"], json!([manual_tag]));
    let preview = &node["episodePreview"];
    assert_eq!(preview["episodes"].as_array().unwrap().len(), 3);
    assert_eq!(preview["hasMore"], true);

    // Make the preview's table unavailable in this isolated database. A
    // projection that does not select the preview can still read the page.
    world
        .exec("ALTER TABLE file_episode_map RENAME TO hidden_file_episode_map".into())
        .await;
    let lean = world
        .run("{ taggedMediaFiles { nodes { fileId } } }", Value::Null)
        .await;
    let requires_links = tagged_files_page(&world, &world.actor, Value::Null, Value::Null).await;
    world
        .exec("ALTER TABLE hidden_file_episode_map RENAME TO file_episode_map".into())
        .await;
    assert_no_errors(&lean);
    assert_eq!(
        lean["data"]["taggedMediaFiles"]["nodes"],
        json!([{ "fileId": &other }])
    );
    assert_eq!(
        requires_links["errors"][0]["extensions"]["code"],
        "INTERNAL_ERROR"
    );
    world
        .exec("ALTER TABLE ps_file_tag_definitions RENAME TO hidden_file_tag_definitions".into())
        .await;
    let lean = world
        .run("{ taggedMediaFiles { nodes { fileId } } }", Value::Null)
        .await;
    let requires_definitions = world
        .run(
            "{ taggedMediaFiles { nodes { tags { definition { id } } } } }",
            Value::Null,
        )
        .await;
    world
        .exec("ALTER TABLE hidden_file_tag_definitions RENAME TO ps_file_tag_definitions".into())
        .await;
    assert_no_errors(&lean);
    assert_eq!(
        requires_definitions["errors"][0]["extensions"]["code"],
        "INTERNAL_ERROR"
    );
    world.close().await;
}

async fn exercise_segment_merge_and_repair(world: World) {
    let season = world.season(1).await;
    let first = world.episode(&season, 1, 101, 101, None, 101).await;
    let gap = world.episode(&season, 1, 102, 102, None, 102).await;
    let last = world.episode(&season, 1, 103, 103, None, 103).await;
    let kept = world.episode(&season, 1, 104, 104, None, 104).await;
    let name = "Synthetic.Merge.S01E101.1080p.WEB-DL.mkv";
    let file = world.file(name, &first).await;
    let incumbent = world.file("incumbent.mkv", &last).await;
    world.primary(&file, &first).await;
    world.primary(&incumbent, &last).await;
    let path = format!("/synthetic/{}/{name}", world.title.id);
    let rows = input(&world, path);
    let original = world.links().await;
    let preview = world
        .ctx_app
        .preview_episode_file_segments(&world.actor, rows.clone())
        .await
        .unwrap();
    let applied = world
        .ctx_app
        .apply_episode_file_segments(
            &world.actor,
            rows.clone(),
            preview.fingerprint.clone(),
            "first-confirm".into(),
        )
        .await
        .unwrap();
    assert_eq!(applied.events.len(), 1);
    let replayed = world
        .ctx_app
        .apply_episode_file_segments(
            &world.actor,
            rows.clone(),
            preview.fingerprint,
            "first-confirm".into(),
        )
        .await
        .unwrap();
    assert_eq!(replayed.batch_id, applied.batch_id);
    assert!(replayed.events.is_empty());
    let stale = world
        .ctx_app
        .apply_episode_file_segments(
            &world.actor,
            rows.clone(),
            "0".repeat(64),
            "old-preview".into(),
        )
        .await
        .unwrap_err();
    assert_eq!(stale.validation_reason(), Some(refusal::PREVIEW_STALE));
    let reverted = world
        .ctx_app
        .revert_episode_file_segments(&world.actor, applied.batch_id)
        .await
        .unwrap();
    assert!(reverted.rows[0].refusal.is_none());
    assert_eq!(world.links().await, original);

    let (batch, changed) = confirm(&world, rows.clone(), "merge-confirm").await;
    assert_eq!(changed[0].after[0].episode_id, first);
    assert_eq!(changed[0].after[1].episode_id, last);
    let links = world.links().await;
    assert_eq!(links[&(file.clone(), first.clone())], "primary");
    assert_eq!(links[&(file.clone(), last.clone())], "additional");
    assert_eq!(links[&(incumbent.clone(), last.clone())], "primary");
    assert!(!links.keys().any(|(_, episode)| episode == &gap));
    let rematch = world
        .shows
        .delete_episodes_for_title(&world.title.id)
        .await
        .unwrap_err();
    assert_eq!(rematch.validation_reason(), Some(refusal::PROTECTED));
    assert_eq!(world.links().await, links);

    let repair = world
        .ctx_app
        .preview_episode_link_repair(&world.actor, &world.title.id, None, 0)
        .await
        .unwrap();
    assert!(
        repair
            .items
            .iter()
            .any(|item| { item.file_id == file && item.refusal == Some(refusal::PROTECTED) })
    );
    let repair_run = world
        .ctx_app
        .apply_episode_link_repair(&world.actor, &world.title.id, &repair.fingerprint)
        .await
        .unwrap();
    assert_eq!(repair_run.files_moved, 0);
    assert!(
        repair_run
            .refusals
            .iter()
            .any(|item| item.reason == refusal::PROTECTED)
    );
    assert_eq!(world.links().await, links);

    let refused = world
        .shows
        .merge_episodes(
            &world.title.id,
            &[EpisodeMerge {
                from: last.clone(),
                into: first.clone(),
            }],
        )
        .await
        .unwrap();
    assert!(refused.is_empty());
    assert_eq!(world.links().await, links);

    // The roles can return to the same values after edits. The stored
    // revision still prevents restoring the state that preceded confirmation.
    world.primary(&file, &last).await;
    world.primary(&incumbent, &last).await;
    assert_eq!(world.links().await, links);
    let edited = world
        .ctx_app
        .revert_episode_file_segments(&world.actor, batch.clone())
        .await
        .unwrap();
    assert_eq!(
        edited.rows[0].refusal.as_deref(),
        Some(refusal::PREVIEW_STALE)
    );

    assert_eq!(
        world
            .shows
            .merge_episodes(
                &world.title.id,
                &[EpisodeMerge {
                    from: last.clone(),
                    into: kept.clone(),
                }]
            )
            .await
            .unwrap(),
        [last]
    );
    assert!(
        world
            .links()
            .await
            .contains_key(&(file.clone(), kept.clone()))
    );
    let reverted = world
        .ctx_app
        .revert_episode_file_segments(&world.actor, batch)
        .await
        .unwrap();
    assert_eq!(
        reverted.rows[0].refusal.as_deref(),
        Some(refusal::PREVIEW_STALE)
    );
    assert_eq!(reverted.rows[0].before[1].episode_id, kept);
    assert_eq!(
        world
            .media_files
            .protected_episode_segment_files(std::slice::from_ref(&file))
            .await
            .unwrap(),
        std::collections::HashSet::from([file])
    );
    world.close().await;
}

struct ConfirmDuringTransfer {
    app: AppUseCase,
    actor: User,
    rows: Vec<SegmentInput>,
    fingerprint: String,
}

#[async_trait::async_trait]
impl FileImporter for ConfirmDuringTransfer {
    async fn snapshot_import_source(&self, source: &Path) -> AppResult<ImportSourceSnapshot> {
        FsFileImporter::new().snapshot_import_source(source).await
    }

    async fn import_file(
        &self,
        source: &Path,
        destination: &Path,
        mode: ImportMode,
        expected_source: Option<&ImportSourceSnapshot>,
    ) -> AppResult<ImportFileResult> {
        // The upgrade has made its first protection check. Confirm a real
        // batch in the same app before its transfer returns to finalization.
        let applied = self
            .app
            .apply_episode_file_segments(
                &self.actor,
                self.rows.clone(),
                self.fingerprint.clone(),
                "during-transfer".into(),
            )
            .await?;
        assert!(applied.rows[0].refusal.is_none(), "{:?}", applied.rows);
        FsFileImporter::new()
            .import_file(source, destination, mode, expected_source)
            .await
    }
    async fn remove_import_source_after_verified_import(
        &self,
        guard: scryer_domain::ImportSourceCleanupGuard,
        final_dest_path: &Path,
    ) -> AppResult<()> {
        FsFileImporter::new()
            .remove_import_source_after_verified_import(guard, final_dest_path)
            .await
    }
}

async fn exercise_segment_upgrade_race(world: World) {
    let season = world.season(1).await;
    let first = world.episode(&season, 1, 101, 101, None, 101).await;
    let last = world.episode(&season, 1, 103, 103, None, 103).await;
    let temp = std::fs::canonicalize(std::env::temp_dir()).unwrap();
    let media = tempfile::tempdir_in(&temp).unwrap();
    let downloads = tempfile::tempdir_in(&temp).unwrap();
    let source = downloads.path().join("Synthetic.Merge.2160p.mkv");
    std::fs::write(&source, b"synthetic upgrade").unwrap();
    let segment_path = media.path().join("Synthetic.Merge.S01E101.mkv");
    let incumbent_path = media.path().join("Synthetic.Merge.S01E103.mkv");
    let mut files = Vec::new();
    for (path, episode) in [(&segment_path, &first), (&incumbent_path, &last)] {
        std::fs::write(path, b"original").unwrap();
        let file = world
            .media_files
            .insert_media_file(&InsertMediaFileInput {
                title_id: world.title.id.clone(),
                file_path: path.to_string_lossy().into_owned(),
                size_bytes: 8,
                quality_label: Some("1080p".into()),
                ..Default::default()
            })
            .await
            .unwrap();
        world
            .media_files
            .link_file_to_episode(&file, episode)
            .await
            .unwrap();
        world.primary(&file, episode).await;
        files.push(
            world
                .media_files
                .get_media_file_by_id(&file)
                .await
                .unwrap()
                .unwrap(),
        );
    }
    let rows = input(&world, segment_path.to_string_lossy().into_owned());
    let preview = world
        .ctx_app
        .preview_episode_file_segments(&world.actor, rows.clone())
        .await
        .unwrap();
    let importer = Arc::new(ConfirmDuringTransfer {
        app: world.ctx_app.clone(),
        actor: world.actor.clone(),
        rows,
        fingerprint: preview.fingerprint,
    });
    let app = world
        .ctx_app
        .with_test_overrides(|builder| builder.with_file_importer(importer));
    let media_root = media.path().to_str().unwrap();
    let recycle_config = RecycleBinConfig {
        enabled: false,
        base_path: media.path().join(".scryer-recycle"),
        retention_days: 7,
        cleanup_enabled: false,
        validation_error: None,
        source_roots: vec![media.path().to_path_buf()],
    };

    // The first attempt reaches the real transfer and learns of the new
    // segment record before any incumbent can be moved. The second attempts
    // to upgrade the other episode, where the compound file is additional.
    for (at, episode) in [&first, &last].into_iter().enumerate() {
        let destination = if at == 0 {
            &segment_path
        } else {
            &incumbent_path
        };
        let upgrade = execute_upgrade_for_test(
            &app,
            UpgradeForTestInput {
                actor: &world.actor,
                title: &world.title,
                existing_file: &files[at],
                source_path: &source,
                dest_path: destination,
                parsed: scryer_application::parse_release_metadata("Synthetic.Merge.2160p.WEB-DL"),
                final_score: 900,
                target_episode_ids: std::slice::from_ref(episode),
                media_root: Some(media_root),
                recycle_config: &recycle_config,
            },
        );
        let result = tokio::time::timeout(Duration::from_secs(30), upgrade)
            .await
            .expect("upgrade must complete")
            .expect("upgrade attempt");
        let UpgradeResult::Rejected(rejection) = result else {
            panic!("an automatic upgrade of either segment must be held");
        };
        assert_eq!(rejection.recycle_reason, refusal::PROTECTED);
        assert_eq!(std::fs::read(&segment_path).unwrap(), b"original");
        assert_eq!(std::fs::read(&incumbent_path).unwrap(), b"original");
        assert_eq!(std::fs::read(&source).unwrap(), b"synthetic upgrade");
        assert_eq!(std::fs::read_dir(media.path()).unwrap().count(), 2);
    }
    let links = world.links().await;
    assert_eq!(links[&(files[0].id.clone(), last)], "additional");
    world.close().await;
}

#[test]
fn sqlite_confirmed_segments_guard_repair_merge_and_upgrade() {
    run_refresh_test("episode-segments-sqlite", || async {
        tokio::time::timeout(Duration::from_secs(120), async {
            exercise_segment_merge_and_repair(World::sqlite(MediaFacet::Series).await).await;
            exercise_segment_rename_reversal(World::sqlite(MediaFacet::Series).await).await;
            exercise_segment_end_protection(World::sqlite(MediaFacet::Series).await).await;
            exercise_segment_manual_swap(World::sqlite(MediaFacet::Series).await).await;
            exercise_segment_merge_undo(World::sqlite(MediaFacet::Series).await).await;
            exercise_segment_title_merge(World::sqlite(MediaFacet::Series).await).await;
            exercise_manual_segment_upgrade(
                World::sqlite(MediaFacet::Series).await,
                ManualReplacement::Retire,
            )
            .await;
            exercise_manual_segment_upgrade(
                World::sqlite(MediaFacet::Series).await,
                ManualReplacement::Keep,
            )
            .await;
            exercise_manual_segment_upgrade(
                World::sqlite(MediaFacet::Series).await,
                ManualReplacement::RetireOnlyVersion,
            )
            .await;
            exercise_segment_upgrade_race(World::sqlite(MediaFacet::Series).await).await;
        })
        .await
        .expect("SQLite segment tests must complete");
    });
}

#[test]
#[ignore = "requires SCRYER_TEST_POSTGRES_URL pointing to an isolated PostgreSQL test database"]
fn postgres_confirmed_segments_guard_repair_merge_and_upgrade() {
    run_refresh_test("episode-segments-postgres", || async {
        tokio::time::timeout(Duration::from_secs(120), async {
            let Some(world) = World::postgres(MediaFacet::Series).await else {
                return;
            };
            exercise_segment_merge_and_repair(world).await;
            exercise_segment_rename_reversal(World::postgres(MediaFacet::Series).await.unwrap())
                .await;
            exercise_segment_end_protection(World::postgres(MediaFacet::Series).await.unwrap())
                .await;
            exercise_segment_manual_swap(World::postgres(MediaFacet::Series).await.unwrap()).await;
            exercise_segment_merge_undo(World::postgres(MediaFacet::Series).await.unwrap()).await;
            exercise_segment_title_merge(World::postgres(MediaFacet::Series).await.unwrap()).await;
            exercise_manual_segment_upgrade(
                World::postgres(MediaFacet::Series).await.unwrap(),
                ManualReplacement::RetireOnlyVersion,
            )
            .await;
            exercise_segment_upgrade_race(World::postgres(MediaFacet::Series).await.unwrap()).await;
        })
        .await
        .expect("PostgreSQL segment tests must complete");
    });
}

#[test]
fn sqlite_confirmed_segments_survive_scan_and_recataloging() {
    run_refresh_test("episode-segments-recatalog-sqlite", || async {
        tokio::time::timeout(Duration::from_secs(120), async {
            exercise_segment_scan_and_names(World::sqlite(MediaFacet::Series).await).await;
            for (reversed, cataloged, profile) in SEGMENT_FOLDER_CASES {
                exercise_segment_folder_change(
                    World::sqlite(MediaFacet::Series).await,
                    reversed,
                    cataloged,
                    profile,
                )
                .await;
            }
            exercise_segment_recatalog(World::sqlite(MediaFacet::Series).await).await;
            exercise_segment_recatalog_undo(World::sqlite(MediaFacet::Series).await).await;
            exercise_segment_moved_profile(World::sqlite(MediaFacet::Series).await).await;
            exercise_segment_community_names(World::sqlite(MediaFacet::Anime).await).await;
        })
        .await
        .expect("SQLite segment recatalog tests must complete");
    });
}

#[test]
#[ignore = "requires SCRYER_TEST_POSTGRES_URL pointing to an isolated PostgreSQL test database"]
fn postgres_confirmed_segments_survive_scan_and_recataloging() {
    run_refresh_test("episode-segments-recatalog-postgres", || async {
        tokio::time::timeout(Duration::from_secs(120), async {
            let Some(world) = World::postgres(MediaFacet::Series).await else {
                return;
            };
            exercise_segment_scan_and_names(world).await;
            for (reversed, cataloged, profile) in SEGMENT_FOLDER_CASES {
                exercise_segment_folder_change(
                    World::postgres(MediaFacet::Series).await.unwrap(),
                    reversed,
                    cataloged,
                    profile,
                )
                .await;
            }
            exercise_segment_recatalog(World::postgres(MediaFacet::Series).await.unwrap()).await;
            exercise_segment_recatalog_undo(World::postgres(MediaFacet::Series).await.unwrap())
                .await;
            exercise_segment_moved_profile(World::postgres(MediaFacet::Series).await.unwrap())
                .await;
            exercise_segment_community_names(World::postgres(MediaFacet::Anime).await.unwrap())
                .await;
        })
        .await
        .expect("PostgreSQL segment recatalog tests must complete");
    });
}

async fn exercise_segment_scan_and_names(world: World) {
    let directory = tempfile::tempdir().unwrap();
    let folder = directory.path().join(&world.title.name);
    std::fs::create_dir(&folder).unwrap();
    let library = LibraryStore::new(segment_test_datastore(&world));
    library
        .set_root_path(
            &world.title.root_folder_id,
            directory.path().to_str().unwrap(),
        )
        .await
        .unwrap();
    TitleStore::new(segment_test_datastore(&world))
        .set_folder_path(&world.title.id, folder.to_str().unwrap())
        .await
        .unwrap();
    let season = world.season(1).await;
    let mut episodes = HashMap::new();
    for number in [101, 102, 103, 114, 115, 116, 120, 121] {
        episodes.insert(
            number,
            world
                .episode(
                    &season,
                    1,
                    number,
                    i64::from(number),
                    None,
                    i64::from(number),
                )
                .await,
        );
    }
    let mut files = Vec::new();
    for number in [101, 114, 120] {
        let name = format!("{}.S01E{number}.mkv", world.title.name);
        let path = folder.join(&name);
        std::fs::write(&path, vec![number as u8; 100]).unwrap();
        let id = world.file(&name, &episodes[&number]).await;
        world
            .media_files
            .update_media_file_path(&id, path.to_str().unwrap())
            .await
            .unwrap();
        world.primary(&id, &episodes[&number]).await;
        files.push((id, path.to_string_lossy().into_owned()));
    }
    world
        .media_files
        .link_file_to_episode(&files[2].0, &episodes[&121])
        .await
        .unwrap();
    let preview = async || {
        let body = world
            .run(
                "query($input: MediaRenamePreviewInput!) {
                mediaRenamePreview(input: $input) { items { currentPath normalizedFilename } }
            }",
                json!({ "titleId": world.title.id, "facet": "SERIES" }),
            )
            .await;
        assert!(body["errors"].is_null(), "{body}");
        body["data"]["mediaRenamePreview"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| {
                (
                    item["currentPath"].as_str().unwrap().to_owned(),
                    item["normalizedFilename"].as_str().unwrap().to_owned(),
                )
            })
            .collect::<HashMap<_, _>>()
    };
    let ordinary = preview().await[&files[2].1].clone();
    let incumbent = world.file("incumbent-s103.mkv", &episodes[&103]).await;
    world.primary(&incumbent, &episodes[&103]).await;
    confirm(&world, input(&world, files[0].1.clone()), "gap").await;
    world
        .media_files
        .delete_media_file(&incumbent)
        .await
        .unwrap();
    assert_eq!(
        world.links().await[&(files[0].0.clone(), episodes[&103].clone())],
        "additional"
    );
    let mut ordered = input(&world, files[1].1.clone());
    ordered[0].positions = [114, 116, 115]
        .map(|episode| SegmentPosition { season: 1, episode })
        .to_vec();
    confirm(&world, ordered, "range").await;

    let names = preview().await;
    assert!(names[&files[0].1].contains("S01E101"), "{names:?}");
    assert!(!names[&files[0].1].contains("103"), "{names:?}");
    assert!(names[&files[1].1].contains("S01E114-E116"), "{names:?}");
    assert_eq!(names[&files[2].1], ordinary);
    world
        .exec(format!(
            "UPDATE titles SET monitored = TRUE WHERE id = '{}'",
            world.title.id
        ))
        .await;
    world
        .exec(format!(
            "UPDATE episodes SET monitored = TRUE WHERE title_id = '{}'",
            world.title.id
        ))
        .await;
    let missing = world
        .media_files
        .list_missing_scope_candidates_for_title(Some(&world.title.id))
        .await
        .unwrap();
    let missing_ids = missing
        .episodes
        .iter()
        .map(|item| item.episode_id.as_str())
        .collect::<Vec<_>>();
    assert!(missing_ids.contains(&episodes[&102].as_str()));
    assert!(!missing_ids.contains(&episodes[&101].as_str()));
    assert!(!missing_ids.contains(&episodes[&103].as_str()));
    let protected = world
        .media_files
        .protected_episode_upgrade_scopes(&[
            episodes[&101].clone(),
            episodes[&102].clone(),
            episodes[&103].clone(),
        ])
        .await
        .unwrap();
    assert_eq!(
        protected,
        [
            (episodes[&101].clone(), scryer_domain::ProfileSlot::main()),
            (episodes[&103].clone(), scryer_domain::ProfileSlot::main()),
        ]
        .into_iter()
        .collect()
    );

    let before = world.links().await;
    for whole_library in [false, true, false] {
        if whole_library {
            world
                .ctx_app
                .scan_library(&world.actor, MediaFacet::Series)
                .await
                .unwrap();
        } else {
            let body = world
                .run(
                    "mutation($input: ID!) { scanTitleLibrary(titleId: $input) { scanned } }",
                    json!(world.title.id),
                )
                .await;
            assert!(body["errors"].is_null(), "{body}");
        }
        let after = world.links().await;
        for (id, _) in &files[..2] {
            assert_eq!(
                before
                    .iter()
                    .filter(|((file, _), _)| file == id)
                    .collect::<Vec<_>>(),
                after
                    .iter()
                    .filter(|((file, _), _)| file == id)
                    .collect::<Vec<_>>(),
            );
        }
        assert!(!after.keys().any(|(_, episode)| episode == &episodes[&102]));
    }
    world.close().await;
}

#[derive(Clone, Copy)]
enum SegmentFolderProfile {
    Main,
    Added,
    MovedToMain,
}

const SEGMENT_FOLDER_CASES: [(bool, bool, SegmentFolderProfile); 5] = [
    (false, false, SegmentFolderProfile::Main),
    (true, false, SegmentFolderProfile::Main),
    (true, true, SegmentFolderProfile::Main),
    (false, false, SegmentFolderProfile::Added),
    (false, false, SegmentFolderProfile::MovedToMain),
];

async fn exercise_segment_folder_change(
    world: World,
    reversed: bool,
    cataloged: bool,
    profile: SegmentFolderProfile,
) {
    let root = tempfile::tempdir().unwrap();
    let previous = root.path().join("Previously assigned");
    let selected = root.path().join(&world.title.name);
    std::fs::create_dir(&previous).unwrap();
    std::fs::create_dir(&selected).unwrap();
    LibraryStore::new(segment_test_datastore(&world))
        .set_root_path(&world.title.root_folder_id, root.path().to_str().unwrap())
        .await
        .unwrap();
    TitleStore::new(segment_test_datastore(&world))
        .set_folder_path(&world.title.id, previous.to_str().unwrap())
        .await
        .unwrap();
    let season = world.season(1).await;
    let first = world.episode(&season, 1, 101, 101, None, 101).await;
    let last = world.episode(&season, 1, 103, 103, None, 103).await;
    let (occupied, ordinary_name) = if reversed {
        (&first, "Synthetic.Merge - S01E101.mkv")
    } else {
        (&last, "Synthetic.Merge - S01E103.mkv")
    };
    let ordinary_source = previous.join(ordinary_name);
    let ordinary_destination = selected.join(ordinary_name);
    std::fs::write(&ordinary_source, [8_u8; 100]).unwrap();
    std::fs::write(&ordinary_destination, [8_u8; 100]).unwrap();
    let name = "Synthetic.Merge.S01E101.mkv";
    let source = previous.join(name);
    let destination = selected.join(name);
    std::fs::write(&source, [7_u8; 100]).unwrap();
    std::fs::write(&destination, [7_u8; 100]).unwrap();
    let slot = match profile {
        SegmentFolderProfile::Main => scryer_domain::ProfileSlot::main(),
        _ => scryer_domain::ProfileSlot::new_added(),
    };
    let id = world
        .media_files
        .insert_media_file(&InsertMediaFileInput {
            title_id: world.title.id.clone(),
            file_path: source.to_str().unwrap().into(),
            size_bytes: 100,
            profile_slot: slot.clone(),
            quality_label: Some("1080p".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    world
        .media_files
        .link_file_to_episode(&id, &first)
        .await
        .unwrap();
    world.primary(&id, &first).await;
    let mut rows = input(&world, source.to_string_lossy().into_owned());
    if reversed {
        rows[0].positions.reverse();
    }
    let (batch, _) = confirm(&world, rows, "move-folder").await;
    if matches!(profile, SegmentFolderProfile::MovedToMain) {
        let moved = world
            .media_files
            .move_media_file_profile_slot(&scryer_application::MediaFileProfileMoveRequest {
                file_id: id.clone(),
                title_id: world.title.id.clone(),
                from_profile_slot: slot,
                to_profile_slot: scryer_domain::ProfileSlot::main(),
            })
            .await
            .unwrap();
        assert!(matches!(
            moved,
            scryer_application::MediaFileProfileMoveOutcome::Moved(_)
        ));
    }
    let ordinary = world.file(ordinary_name, occupied).await;
    world
        .media_files
        .update_media_file_path(&ordinary, ordinary_source.to_str().unwrap())
        .await
        .unwrap();
    let cataloged_id = if cataloged {
        // This path is already in the catalog, so the final reconciliation
        // must reattach the record even though the scan does not insert it.
        Some(
            world
                .media_files
                .insert_media_file(&InsertMediaFileInput {
                    title_id: world.title.id.clone(),
                    file_path: destination.to_str().unwrap().into(),
                    size_bytes: 100,
                    ..Default::default()
                })
                .await
                .unwrap(),
        )
    } else {
        None
    };
    let body = world.run(
        "mutation($input: ApplyTitleFolderChangeInput!) {
            applyTitleFolderChange(input: $input) { outcome }
        }",
        json!({ "titleId": world.title.id, "folderPath": destination.parent().unwrap().to_str().unwrap() }),
    ).await;
    assert!(body["errors"].is_null(), "{body}");
    assert_eq!(
        body["data"]["applyTitleFolderChange"]["outcome"],
        "ASSIGNED"
    );
    let new_file = world
        .media_files
        .get_media_file_by_path(destination.to_str().unwrap())
        .await
        .unwrap()
        .unwrap();
    if let Some(cataloged_id) = cataloged_id {
        assert_eq!(new_file.id, cataloged_id);
    } else {
        assert_ne!(new_file.id, id);
    }
    assert!(new_file.profile_slot.is_main());
    assert_eq!(
        segment_records(&world).await,
        vec![json!({
            "fileId": new_file.id, "status": "ACTIVE", "reasonCode": null, "fileExists": true
        })]
    );
    let ordinary = world
        .media_files
        .get_media_file_by_path(ordinary_destination.to_str().unwrap())
        .await
        .unwrap()
        .unwrap();
    let links = world.links().await;
    assert_eq!(links[&(ordinary.id, occupied.clone())], "primary");
    for episode in [&first, &last] {
        let expected = if episode == occupied {
            "additional"
        } else {
            "primary"
        };
        assert_eq!(links[&(new_file.id.clone(), episode.clone())], expected);
    }
    let ordered = world
        .media_files
        .ordered_active_segment_episodes(std::slice::from_ref(&new_file.id))
        .await
        .unwrap();
    let expected = if reversed {
        [&last, &first]
    } else {
        [&first, &last]
    };
    assert_eq!(ordered[&new_file.id], expected.map(String::clone).to_vec());
    assert_eq!(
        world
            .media_files
            .protected_episode_segment_files(std::slice::from_ref(&new_file.id))
            .await
            .unwrap()
            .len(),
        1
    );
    if matches!(profile, SegmentFolderProfile::Added) {
        // Change only the live role, leaving the recorded revision untouched.
        let id = &new_file.id;
        world
            .exec(format!(
                "UPDATE file_episode_map SET role = 'additional'
                 WHERE file_id = '{id}' AND episode_id = '{first}'"
            ))
            .await;
        let stale = world
            .ctx_app
            .revert_episode_file_segments(&world.actor, batch.clone())
            .await
            .unwrap();
        assert_eq!(
            stale.rows[0].refusal.as_deref(),
            Some(refusal::PREVIEW_STALE)
        );
        world
            .exec(format!(
                "UPDATE file_episode_map SET role = 'primary'
                 WHERE file_id = '{id}' AND episode_id = '{first}'"
            ))
            .await;
    }
    let undone = world
        .ctx_app
        .revert_episode_file_segments(&world.actor, batch)
        .await
        .unwrap();
    if reversed {
        assert_eq!(undone.rows[0].refusal.as_deref(), Some(refusal::PROTECTED));
        assert_eq!(world.links().await, links);
    } else {
        assert!(undone.rows[0].refusal.is_none(), "{:?}", undone.rows);
        assert_eq!(
            world.links().await[&(new_file.id.clone(), first)],
            "primary"
        );
        assert!(!world.links().await.contains_key(&(new_file.id, last)));
    }
    assert_eq!(std::fs::read(&source).unwrap(), [7_u8; 100]);
    assert_eq!(std::fs::read(&destination).unwrap(), [7_u8; 100]);
    world.close().await;
}

async fn exercise_segment_recatalog(world: World) {
    let season = world.season(1).await;
    let first = world.episode(&season, 1, 101, 101, None, 101).await;
    let last = world.episode(&season, 1, 103, 103, None, 103).await;
    let name = "Synthetic.S01E101.mkv";
    let folder = format!("/synthetic/{}", world.title.id);
    let path = format!("{folder}/{name}");
    TitleStore::new(segment_test_datastore(&world))
        .set_folder_path(&world.title.id, &folder)
        .await
        .unwrap();
    // Exercise the scan's candidate check before any final reconciliation.
    let mut old = world
        .media_files
        .insert_media_file(&InsertMediaFileInput {
            title_id: world.title.id.clone(),
            file_path: path.clone(),
            size_bytes: 100,
            profile_slot: scryer_domain::ProfileSlot::new_added(),
            ..Default::default()
        })
        .await
        .unwrap();
    world
        .media_files
        .link_file_to_episode(&old, &first)
        .await
        .unwrap();
    confirm(&world, input(&world, path.clone()), "recatalog").await;
    world.media_files.delete_media_file(&old).await.unwrap();
    let scan = InsertMediaFileInput {
        title_id: world.title.id.clone(),
        file_path: path.clone(),
        size_bytes: 100,
        ..Default::default()
    };
    let replacement = world
        .media_files
        .insert_scanned_media_file(&scan)
        .await
        .unwrap()
        .unwrap();
    assert_ne!(old, replacement.id);
    assert_eq!(
        replacement.confirmed_episode_ids,
        vec![first.clone(), last.clone()]
    );
    assert!(
        world
            .links()
            .await
            .contains_key(&(replacement.id.clone(), last.clone()))
    );

    // Two detached records with the same proof cannot be assigned to one row.
    world
        .media_files
        .delete_media_file(&replacement.id)
        .await
        .unwrap();
    old = world.file(name, &first).await;
    confirm(&world, input(&world, path.clone()), "ambiguous").await;
    world.media_files.delete_media_file(&old).await.unwrap();
    let new = world
        .media_files
        .insert_scanned_media_file(&scan)
        .await
        .unwrap()
        .unwrap();
    assert!(new.confirmed_episode_ids.is_empty());
    assert!(!world.links().await.contains_key(&(new.id, last.clone())));
    let body = world
        .run(
            "query($input: ID!) {
            episodeFileSegments(titleId: $input, limit: 1, offset: 1) {
                fileId titleId positions { season episode } status reasonCode
            }
        }",
            json!(world.title.id),
        )
        .await;
    assert!(body["errors"].is_null(), "{body}");
    let records = body["data"]["episodeFileSegments"].as_array().unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["status"], "ORPHANED");
    assert_eq!(records[0]["reasonCode"], "EPISODE_SEGMENTS_ORPHANED");
    assert_eq!(
        records[0]["positions"],
        json!([
            { "season": 1, "episode": 101 }, { "season": 1, "episode": 103 }
        ])
    );

    let source_name = "Existing.S01E101.mkv";
    let source_id = world.file(source_name, &first).await;
    let incumbent = world.file("Incumbent.S01E101.mkv", &first).await;
    world.primary(&incumbent, &first).await;
    let path = format!("{folder}/{source_name}");
    confirm(&world, input(&world, path), "stored-fingerprint").await;
    world
        .media_files
        .delete_media_file(&incumbent)
        .await
        .unwrap();
    let destination_id = world.file("Other.Name.S01E101.mkv", &first).await;
    let duplicate_id = world
        .media_files
        .insert_media_file(&InsertMediaFileInput {
            title_id: world.title.id.clone(),
            file_path: format!("{folder}/Duplicate.S01E101.mkv"),
            size_bytes: 100,
            profile_slot: scryer_domain::ProfileSlot::new_added(),
            ..Default::default()
        })
        .await
        .unwrap();
    let other = world.file("Incumbent.S01E103.mkv", &last).await;
    let digest = "a".repeat(64);
    world
        .exec(format!(
            "UPDATE media_files SET full_blake3 = '{digest}'
             WHERE id IN ('{source_id}', '{destination_id}', '{duplicate_id}')"
        ))
        .await;
    world
        .media_files
        .delete_media_file(&source_id)
        .await
        .unwrap();
    // Simulate the catalog after the scan elected the new file for E101 and
    // another file for E103, before the final folder reconciliation.
    world.primary(&destination_id, &first).await;
    world.primary(&other, &last).await;
    world
        .media_files
        .reconcile_detached_episode_segments(&world.title.id)
        .await
        .unwrap();
    assert!(
        world
            .media_files
            .protected_episode_segment_files(&[destination_id.clone(), duplicate_id.clone()])
            .await
            .unwrap()
            .is_empty()
    );
    world
        .media_files
        .delete_media_file(&duplicate_id)
        .await
        .unwrap();
    world
        .media_files
        .reconcile_detached_episode_segments(&world.title.id)
        .await
        .unwrap();
    let links = world.links().await;
    assert_eq!(links[&(destination_id.clone(), first)], "primary");
    assert_eq!(links[&(destination_id.clone(), last.clone())], "additional");
    assert_eq!(links[&(other, last)], "primary");
    assert!(
        world
            .media_files
            .protected_episode_segment_files(&[destination_id])
            .await
            .unwrap()
            .len()
            == 1
    );
    world.close().await;
}

async fn segment_records(world: &World) -> Vec<serde_json::Value> {
    let body = world
        .run(
            "query($input: ID!) {
                episodeFileSegments(titleId: $input) { fileId status reasonCode fileExists }
            }",
            json!(world.title.id),
        )
        .await;
    assert!(body["errors"].is_null(), "{body}");
    body["data"]["episodeFileSegments"]
        .as_array()
        .unwrap()
        .clone()
}

async fn exercise_segment_recatalog_undo(world: World) {
    let season = world.season(1).await;
    let first = world.episode(&season, 1, 101, 101, None, 101).await;
    world.episode(&season, 1, 103, 103, None, 103).await;
    let folder = format!("/synthetic/{}", world.title.id);
    TitleStore::new(segment_test_datastore(&world))
        .set_folder_path(&world.title.id, &folder)
        .await
        .unwrap();
    let old = world.file("Synthetic.S01E101.mkv", &first).await;
    let incumbent = world.file("Incumbent.S01E101.mkv", &first).await;
    world.primary(&incumbent, &first).await;
    let path = format!("{folder}/Synthetic.S01E101.mkv");
    let (batch, confirmed) = confirm(&world, input(&world, path), "recatalog-undo").await;
    assert_eq!(confirmed[0].before[0].role.as_str(), "additional");
    world
        .media_files
        .delete_media_file(&incumbent)
        .await
        .unwrap();
    world.media_files.delete_media_file(&old).await.unwrap();
    // The regular scan has already elected the replacement before the final
    // reconciliation attaches the record and snapshots that primary role.
    let replacement = world.file("Synthetic.S01E101.mkv", &first).await;
    world.primary(&replacement, &first).await;
    world
        .media_files
        .reconcile_detached_episode_segments(&world.title.id)
        .await
        .unwrap();
    assert_ne!(old, replacement);
    assert_eq!(
        file_tags(&world, &replacement).await[0]["origin"],
        "COMPUTED"
    );
    assert_eq!(
        segment_tag_page(&world, &world.actor, None).await,
        json!({ "fileTagFileCount": 1, "taggedMediaFileIds": [&replacement] })
    );
    let undone = world
        .ctx_app
        .revert_episode_file_segments(&world.actor, batch)
        .await
        .unwrap();
    assert!(undone.rows[0].refusal.is_none(), "{:?}", undone.rows);
    assert_eq!(undone.rows[0].after[0].role.as_str(), "primary");
    assert_eq!(
        world.links().await,
        std::collections::BTreeMap::from([((replacement.clone(), first), "primary".to_string())])
    );
    world
        .media_files
        .delete_media_file(&replacement)
        .await
        .unwrap();
    assert_eq!(
        segment_records(&world).await,
        vec![json!({
            "fileId": replacement, "status": "REVERTED", "reasonCode": null, "fileExists": false
        })]
    );
    world.close().await;
}

async fn exercise_segment_moved_profile(world: World) {
    let season = world.season(1).await;
    let first = world.episode(&season, 1, 101, 101, None, 101).await;
    world.episode(&season, 1, 103, 103, None, 103).await;
    let file = world.file("Segments.S01E101.mkv", &first).await;
    let rows = input(
        &world,
        format!("/synthetic/{}/Segments.S01E101.mkv", world.title.id),
    );
    confirm(&world, rows, "move-profile").await;
    let moved = world
        .media_files
        .move_media_file_profile_slot(&scryer_application::MediaFileProfileMoveRequest {
            file_id: file.clone(),
            title_id: world.title.id.clone(),
            from_profile_slot: scryer_domain::ProfileSlot::main(),
            to_profile_slot: scryer_domain::ProfileSlot::new_added(),
        })
        .await
        .unwrap();
    assert!(matches!(
        moved,
        scryer_application::MediaFileProfileMoveOutcome::Moved(_)
    ));
    assert_eq!(
        segment_records(&world).await,
        vec![json!({
            "fileId": file, "status": "ACTIVE", "reasonCode": null, "fileExists": true
        })]
    );
    assert_eq!(
        world
            .media_files
            .protected_episode_segment_files(&[file])
            .await
            .unwrap()
            .len(),
        1
    );
    world.close().await;
}

async fn exercise_segment_community_names(world: World) {
    let root = tempfile::tempdir().unwrap();
    let folder = root.path().join(&world.title.name);
    std::fs::create_dir(&folder).unwrap();
    LibraryStore::new(segment_test_datastore(&world))
        .set_root_path(&world.title.root_folder_id, root.path().to_str().unwrap())
        .await
        .unwrap();
    TitleStore::new(segment_test_datastore(&world))
        .set_folder_path(&world.title.id, folder.to_str().unwrap())
        .await
        .unwrap();
    world
        .exec(format!(
            r#"UPDATE titles SET tags = '["scryer:library-numbering:community"]' WHERE id = '{}'"#,
            world.title.id
        ))
        .await;
    let settings = world
        .run(
            r#"mutation {
                updateMediaSettings(input: {
                    scope: ANIME, folderTemplate: "{title}", useSeasonFolders: true,
                    seasonFolderTemplate: "Season {season:2} - {season_name}",
                    renameTemplate: "{title} - {episode_code} - {season_name}.{ext}"
                }) { renameTemplate }
            }"#,
            json!(null),
        )
        .await;
    assert!(settings["errors"].is_null(), "{settings}");

    let season = world.season(1).await;
    let mut episodes = HashMap::new();
    for (official, layout) in [(101, 3), (102, 7), (114, 11), (116, 13), (119, 12)] {
        let id = world
            .episode(
                &season,
                1,
                official,
                i64::from(official),
                None,
                i64::from(official),
            )
            .await;
        world
            .exec(format!(
                "UPDATE episodes SET layout_season_number = 2, layout_episode_number = {layout},
                     layout_season_name = 'Return Arc' WHERE id = '{id}'"
            ))
            .await;
        episodes.insert(official, id);
    }
    for (number, positions, expected_code) in [
        (101, &[102, 101][..], "S02E07"),
        (114, &[119, 114, 116][..], "S02E11-E13"),
    ] {
        let name = format!("Synthetic.Merge.S01E{number}.mkv");
        let path = folder.join(&name);
        std::fs::write(&path, [7_u8; 100]).unwrap();
        let file = world.file(&name, &episodes[&number]).await;
        world
            .media_files
            .update_media_file_path(&file, path.to_str().unwrap())
            .await
            .unwrap();
        let mut rows = input(&world, path.to_str().unwrap().to_owned());
        rows[0].positions = positions
            .iter()
            .map(|&episode| SegmentPosition { season: 1, episode })
            .collect();
        confirm(&world, rows, expected_code).await;
        let plan = world
            .ctx_app
            .preview_rename_for_title(&world.actor, &world.title.id, MediaFacet::Anime)
            .await
            .unwrap();
        let item = plan
            .items
            .iter()
            .find(|item| item.media_file_id.as_ref() == Some(&file))
            .unwrap();
        let proposed = Path::new(item.proposed_path.as_deref().unwrap());
        assert_eq!(
            proposed.parent().unwrap().file_name().unwrap(),
            "Season 02 - Return Arc"
        );
        let filename = proposed.file_name().unwrap().to_str().unwrap();
        assert!(
            filename.ends_with(&format!("{expected_code} - Return Arc.mkv")),
            "{filename}"
        );
    }
    world.close().await;
}

async fn exercise_segment_rename_reversal(world: World) {
    let season = world.season(1).await;
    let first = world.episode(&season, 1, 101, 101, None, 101).await;
    world.episode(&season, 1, 103, 103, None, 103).await;
    let file = world.file("before.mkv", &first).await;
    // The only file of an episode is its primary one. Undo keeps that role, so
    // the links come back exactly as they were.
    world.primary(&file, &first).await;
    let before = world.links().await;
    let path = format!("/synthetic/{}/before.mkv", world.title.id);
    let (batch, _) = confirm(&world, input(&world, path), "rename").await;
    let renamed = format!("/synthetic/{}/after.mkv", world.title.id);
    world
        .media_files
        .update_media_file_path(&file, &renamed)
        .await
        .unwrap();
    world
        .exec(format!(
            "UPDATE media_files SET size_bytes = 200 WHERE id = '{file}'"
        ))
        .await;
    let body = world.run(
        "mutation($input: ID!) { revertEpisodeFileSegments(batchId: $input) { rows { refusal filePath } } }",
        json!(batch),
    ).await;
    assert!(body["errors"].is_null(), "{body}");
    let row = &body["data"]["revertEpisodeFileSegments"]["rows"][0];
    assert!(row["refusal"].is_null(), "{body}");
    assert_eq!(row["filePath"].as_str(), Some(renamed.as_str()));
    assert_eq!(world.links().await, before);
    world.close().await;
}

async fn exercise_segment_end_protection(world: World) {
    let season = world.season(1).await;
    let first = world.episode(&season, 1, 101, 101, None, 101).await;
    let last = world.episode(&season, 1, 103, 103, None, 103).await;
    let file = world.file("edited.mkv", &first).await;
    let rows = input(&world, format!("/synthetic/{}/edited.mkv", world.title.id));
    let (batch, _) = confirm(&world, rows.clone(), "original-segments").await;
    let alternate = world.file("alternate.mkv", &last).await;
    world.primary(&alternate, &last).await;
    let links = world.links().await;
    let refused = world
        .ctx_app
        .revert_episode_file_segments(&world.actor, batch.clone())
        .await
        .unwrap();
    assert_eq!(
        refused.rows[0].refusal.as_deref(),
        Some(refusal::PREVIEW_STALE)
    );

    let body = world.run(
        "mutation($input: ID!) { revertEpisodeFileSegments(batchId: $input, mode: END_PROTECTION) { rows { refusal } } }",
        json!(batch),
    ).await;
    assert!(body["errors"].is_null(), "{body}");
    assert!(
        body["data"]["revertEpisodeFileSegments"]["rows"][0]["refusal"].is_null(),
        "{body}"
    );
    assert_eq!(world.links().await, links);
    assert!(
        world
            .media_files
            .protected_episode_segment_files(&[file])
            .await
            .unwrap()
            .is_empty()
    );
    use scryer_application::DomainEventRepository;
    use scryer_domain::{DomainEventFilter, DomainEventPayload, DomainEventType};
    use scryer_infrastructure_workflow::workflow::stores::DomainEventStore;
    let datastore = match &world.database {
        Database::Sqlite(_) => world.ctx.db.datastore(),
        Database::Postgres { pool, .. } => StoreDatastore::Postgres { pool: pool.clone() },
    };
    let events = DomainEventStore::new(datastore)
        .list(&DomainEventFilter {
            title_id: Some(world.title.id.clone()),
            event_types: Some(vec![DomainEventType::MediaFileReassigned]),
            limit: 10,
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(events.iter().any(|event| matches!(
        &event.payload,
        DomainEventPayload::MediaFileReassigned(data)
            if data.episode_segment_protection_ended == Some(true)
                && data.previous_episode_ids == data.episode_ids
    )));
    confirm(&world, rows, "segments-after-end").await;
    let file = world
        .media_files
        .get_media_file_by_path(&format!("/synthetic/{}/edited.mkv", world.title.id))
        .await
        .unwrap()
        .unwrap();
    world.media_files.delete_media_file(&file.id).await.unwrap();
    assert!(
        segment_records(&world)
            .await
            .iter()
            .any(|record| { record["status"] == "ENDED" && record["fileExists"] == false })
    );
    world.close().await;
}

async fn exercise_segment_manual_swap(world: World) {
    let season = world.season(1).await;
    let first = world.episode(&season, 1, 101, 101, None, 101).await;
    let last = world.episode(&season, 1, 103, 103, None, 103).await;
    let original = world.file("original.mkv", &first).await;
    let path = format!("/synthetic/{}/original.mkv", world.title.id);
    let (batch, _) = confirm(&world, input(&world, path), "converted-segments").await;
    let replacement = world.file("converted.mkv", &first).await;

    let links = world.links().await;
    let error = world
        .media_files
        .replace_manual_media_file_for_upgrade(
            &original,
            &replacement,
            &format!("/synthetic/{}/converted.mkv", world.title.id),
            &[],
        )
        .await
        .unwrap_err();
    assert_eq!(
        error.validation_reason(),
        Some("EPISODE_SEGMENTS_REPLACEMENT_LINKS_CHANGED")
    );
    assert_eq!(world.links().await, links);
    world
        .media_files
        .link_file_to_episode(&replacement, &last)
        .await
        .unwrap();
    world
        .media_files
        .replace_manual_media_file_for_upgrade(
            &original,
            &replacement,
            &format!("/synthetic/{}/converted.mkv", world.title.id),
            &[],
        )
        .await
        .unwrap();
    assert_eq!(
        world
            .media_files
            .protected_episode_segment_files(&[original, replacement.clone()])
            .await
            .unwrap(),
        std::collections::HashSet::from([replacement.clone()]),
    );
    let run = world
        .ctx_app
        .revert_episode_file_segments(&world.actor, batch)
        .await
        .unwrap();
    assert!(run.rows[0].refusal.is_none(), "{:?}", run.rows);
    assert_eq!(run.rows[0].file_id.as_deref(), Some(replacement.as_str()));
    world.close().await;
}

async fn exercise_segment_merge_undo(world: World) {
    let season = world.season(1).await;
    let first = world.episode(&season, 1, 101, 101, None, 101).await;
    let last = world.episode(&season, 1, 103, 103, None, 103).await;
    let kept = world.episode(&season, 1, 104, 104, None, 104).await;
    let kept_first = world.episode(&season, 1, 102, 102, None, 102).await;
    let file = world.file("merge-undo.mkv", &first).await;
    let (batch, _) = confirm(
        &world,
        input(
            &world,
            format!("/synthetic/{}/merge-undo.mkv", world.title.id),
        ),
        "merge-undo",
    )
    .await;
    let links = world.links().await;
    assert_eq!(
        world
            .shows
            .merge_episodes(
                &world.title.id,
                &[EpisodeMerge {
                    from: last.clone(),
                    into: kept
                }],
            )
            .await
            .unwrap(),
        std::slice::from_ref(&last)
    );
    let merges = world.merges(10, 0).await;
    assert_eq!(
        world
            .shows
            .merge_episodes(
                &world.title.id,
                &[EpisodeMerge {
                    from: first.clone(),
                    into: kept_first
                }],
            )
            .await
            .unwrap(),
        std::slice::from_ref(&first)
    );
    let newer = world
        .merges(10, 0)
        .await
        .into_iter()
        .find(|pair| pair["fromEpisodeId"].as_str() == Some(first.as_str()))
        .unwrap();
    let body = world.undo_pair(&newer["id"]).await;
    assert!(body["errors"].is_null(), "{body}");
    let body = world.undo_pair(&merges[0]["id"]).await;
    assert!(body["errors"].is_null(), "{body}");
    assert_eq!(world.links().await, links);
    let run = world
        .ctx_app
        .revert_episode_file_segments(&world.actor, batch)
        .await
        .unwrap();
    assert_eq!(run.rows[0].file_id.as_deref(), Some(file.as_str()));
    assert_eq!(run.rows[0].before[0].episode_id, first);
    assert_eq!(run.rows[0].before[1].episode_id, last);
    world.close().await;
}

fn segment_test_datastore(world: &World) -> StoreDatastore {
    match &world.database {
        Database::Sqlite(_) => world.ctx.db.datastore(),
        Database::Postgres { pool, .. } => StoreDatastore::Postgres { pool: pool.clone() },
    }
}

async fn exercise_segment_title_merge(mut world: World) {
    let season = world.season(1).await;
    let first = world.episode(&season, 1, 101, 101, None, 101).await;
    world.episode(&season, 1, 103, 103, None, 103).await;
    let mut batches = Vec::new();
    for name in ["restore.mkv", "end.mkv"] {
        let file = world.file(name, &first).await;
        let path = format!("/synthetic/{}/{name}", world.title.id);
        let (batch, _) = confirm(&world, input(&world, path), name).await;
        batches.push((batch, file));
    }

    let datastore = segment_test_datastore(&world);
    let mut destination = world.title.clone();
    destination.id = Id::new().0;
    destination.name = "Segment merge destination".into();
    destination.external_ids.clear();
    destination.folder_path = None;
    TitleStore::new(datastore.clone())
        .create(destination.clone())
        .await
        .unwrap();
    let source = std::mem::replace(&mut world.title, destination);
    let season = world.season(1).await;
    let first = world.episode(&season, 1, 101, 101, None, 101).await;
    let last = world.episode(&season, 1, 103, 103, None, 103).await;
    let store = TitleMergeStore::new(datastore);
    let snapshot = store
        .load_merge_snapshot(&source.id, &world.title.id, None)
        .await
        .unwrap();
    store
        .execute_title_merge(&plan_merge(&snapshot))
        .await
        .unwrap();

    let (restore, restored_file) = &batches[0];
    let run = world
        .ctx_app
        .revert_episode_file_segments(&world.actor, restore.clone())
        .await
        .unwrap();
    assert!(run.rows[0].refusal.is_none(), "{:?}", run.rows);
    assert_eq!(run.rows[0].title_id, world.title.id);
    assert_eq!(run.rows[0].after[0].episode_id, first);

    let (end, ended_file) = &batches[1];
    let links = world.links().await;
    assert!(!links.contains_key(&(restored_file.clone(), last.clone())));
    assert!(links.contains_key(&(ended_file.clone(), last)));
    let run = world
        .ctx_app
        .revert_episode_file_segments_with_mode(
            &world.actor,
            end.clone(),
            scryer_application::episode_file_segments::SegmentRevertMode::EndProtection,
        )
        .await
        .unwrap();
    assert!(run.rows[0].refusal.is_none(), "{:?}", run.rows);
    assert_eq!(run.rows[0].title_id, world.title.id);
    assert_eq!(world.links().await, links);
    assert!(
        world
            .media_files
            .protected_episode_segment_files(&[restored_file.clone(), ended_file.clone()])
            .await
            .unwrap()
            .is_empty()
    );
    world.close().await;
}

struct MustNotTransfer;

#[async_trait::async_trait]
impl FileImporter for MustNotTransfer {
    async fn snapshot_import_source(&self, source: &Path) -> AppResult<ImportSourceSnapshot> {
        FsFileImporter::new().snapshot_import_source(source).await
    }

    async fn import_file(
        &self,
        _source: &Path,
        _destination: &Path,
        _mode: ImportMode,
        _expected_source: Option<&ImportSourceSnapshot>,
    ) -> AppResult<ImportFileResult> {
        panic!("different coverage must be refused before transferring the replacement");
    }

    async fn remove_import_source_after_verified_import(
        &self,
        _guard: scryer_domain::ImportSourceCleanupGuard,
        _final_dest_path: &Path,
    ) -> AppResult<()> {
        panic!("the refused upgrade must preserve the import source");
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ManualReplacement {
    Keep,
    Retire,
    RetireOnlyVersion,
}

async fn exercise_manual_segment_upgrade(world: World, policy: ManualReplacement) {
    let keep = policy == ManualReplacement::Keep;
    let require_only_version = policy == ManualReplacement::RetireOnlyVersion;
    let media = tempfile::tempdir().unwrap();
    let downloads = tempfile::tempdir().unwrap();
    let media_root = media.path().canonicalize().unwrap();
    let old_path = media_root.join("original.mkv");
    let source = downloads.path().join("Synthetic.Merge.S01E101.2160p.mkv");
    std::fs::write(&old_path, b"original").unwrap();
    std::fs::write(&source, b"synthetic upgrade").unwrap();

    let season = world.season(1).await;
    let first = world.episode(&season, 1, 101, 101, None, 101).await;
    let last = world.episode(&season, 1, 103, 103, None, 103).await;
    let path = old_path.to_string_lossy().into_owned();
    let file = world
        .media_files
        .insert_media_file(&InsertMediaFileInput {
            title_id: world.title.id.clone(),
            file_path: path.clone(),
            size_bytes: 8,
            ..Default::default()
        })
        .await
        .unwrap();
    world
        .media_files
        .link_file_to_episode(&file, &first)
        .await
        .unwrap();
    world.primary(&file, &first).await;
    confirm(&world, input(&world, path), "manual-upgrade").await;
    let before = world.links().await;
    let old = world
        .media_files
        .get_media_file_by_id(&file)
        .await
        .unwrap()
        .unwrap();

    if keep {
        seed_library_settings_definitions(&world.ctx).await;
        world
            .ctx
            .settings_store
            .upsert_setting_value(
                "system",
                scryer_application::IMPORT_KEEP_REPLACED_FILES_KEY,
                Some(world.title.library_id.clone()),
                "true",
                "test",
                None,
            )
            .await
            .unwrap();
    }
    let importer: Arc<dyn FileImporter> = if keep {
        Arc::new(FsFileImporter::new())
    } else {
        Arc::new(MustNotTransfer)
    };
    let app = world
        .ctx_app
        .with_test_overrides(|builder| builder.with_file_importer(importer));
    let recycle_config = RecycleBinConfig {
        enabled: false,
        base_path: media_root.join(".scryer-recycle"),
        retention_days: 7,
        cleanup_enabled: false,
        validation_error: None,
        source_roots: vec![media_root.clone()],
    };
    let upgrade_input = |target_episode_ids| UpgradeForTestInput {
        actor: &world.actor,
        title: &world.title,
        existing_file: &old,
        source_path: &source,
        dest_path: &old_path,
        parsed: scryer_application::parse_release_metadata("Synthetic.Merge.S01E101.2160p"),
        final_score: 900,
        target_episode_ids,
        media_root: media_root.to_str(),
        recycle_config: &recycle_config,
    };
    let matching_episodes = [first.clone(), last.clone()];
    let result = execute_manual_upgrade_for_test(
        &app,
        upgrade_input(std::slice::from_ref(&first)),
        require_only_version,
    )
    .await;
    assert_eq!(std::fs::read(&old_path).unwrap(), b"original");
    if keep {
        assert!(matches!(result.unwrap(), UpgradeResult::Upgraded(_)));
        let files = world
            .media_files
            .list_media_files_for_title(&world.title.id)
            .await
            .unwrap();
        let ids = files.iter().map(|row| row.id.clone()).collect::<Vec<_>>();
        assert!(ids.iter().any(|id| id != &file));
        assert_eq!(
            world
                .media_files
                .protected_episode_segment_files(&ids)
                .await
                .unwrap(),
            std::collections::HashSet::from([file.clone()])
        );
        let links = world.links().await;
        assert_eq!(links[&(file.clone(), first.clone())], "additional");
        // The replacement holds only the first episode, so the kept file
        // stays the primary one for the other.
        assert_eq!(links[&(file.clone(), last.clone())], "primary");
    } else {
        let error = result.err().expect("different coverage must be refused");
        assert_eq!(
            error.validation_reason(),
            Some(refusal::REPLACEMENT_LINKS_CHANGED)
        );
        assert_eq!(world.links().await, before);
        assert_eq!(std::fs::read_dir(&media_root).unwrap().count(), 1);
        assert_eq!(std::fs::read(&source).unwrap(), b"synthetic upgrade");
    }

    if require_only_version {
        let app = world.ctx_app.with_test_overrides(|builder| {
            builder.with_file_importer(Arc::new(FsFileImporter::new()))
        });
        let UpgradeResult::Upgraded(outcome) =
            execute_manual_upgrade_for_test(&app, upgrade_input(&matching_episodes), true)
                .await
                .expect("a manual replacement with matching coverage must succeed")
        else {
            panic!("the manual replacement was rejected");
        };
        assert_eq!(std::fs::read(&old_path).unwrap(), b"synthetic upgrade");
        assert_eq!(std::fs::read_dir(&media_root).unwrap().count(), 1);
        let replacement = outcome.new_file_id;
        assert_ne!(replacement, file);
        assert_eq!(
            world.links().await,
            before
                .into_iter()
                .map(|((_, episode), role)| ((replacement.clone(), episode), role))
                .collect::<std::collections::BTreeMap<_, _>>(),
        );
        assert_eq!(
            world
                .media_files
                .protected_episode_segment_files(&[file, replacement.clone()])
                .await
                .unwrap(),
            std::collections::HashSet::from([replacement]),
        );
    }
    world.close().await;
}

#[test]
fn sqlite_protected_identical_location_copies_require_matching_episode_links() {
    run_refresh_test("episode-segments-location-dedup", || async {
        tokio::time::timeout(Duration::from_secs(120), async {
            for scenario in [
                SegmentLocationCase::Matching,
                SegmentLocationCase::KnownConflict,
                SegmentLocationCase::LateConflict,
                SegmentLocationCase::DifferentContent,
            ] {
                exercise_segment_location_dedup(World::sqlite(MediaFacet::Series).await, scenario)
                    .await;
            }
        })
        .await
        .expect("location deduplication completes");
    });
}

#[test]
#[ignore = "requires SCRYER_TEST_POSTGRES_URL pointing to an isolated PostgreSQL test database"]
fn postgres_protected_identical_location_copies_require_matching_episode_links() {
    run_refresh_test("episode-segments-location-dedup-postgres", || async {
        tokio::time::timeout(Duration::from_secs(120), async {
            let Some(world) = World::postgres(MediaFacet::Series).await else {
                return;
            };
            exercise_segment_location_dedup(world, SegmentLocationCase::Matching).await;
            exercise_segment_location_dedup(
                World::postgres(MediaFacet::Series).await.unwrap(),
                SegmentLocationCase::LateConflict,
            )
            .await;
        })
        .await
        .expect("PostgreSQL location deduplication completes");
    });
}

#[test]
fn sqlite_protected_identical_location_batches_resume_in_order() {
    run_refresh_test("episode-segments-location-batch-resume", || async {
        tokio::time::timeout(Duration::from_secs(120), async {
            exercise_segment_location_batch_resume(World::sqlite(MediaFacet::Series).await).await;
        })
        .await
        .expect("location batch retry completes");
    });
}

#[test]
#[ignore = "requires SCRYER_TEST_POSTGRES_URL pointing to an isolated PostgreSQL test database"]
fn postgres_protected_identical_location_batches_resume_in_order() {
    run_refresh_test(
        "episode-segments-location-batch-resume-postgres",
        || async {
            tokio::time::timeout(Duration::from_secs(120), async {
                let Some(world) = World::postgres(MediaFacet::Series).await else {
                    return;
                };
                exercise_segment_location_batch_resume(world).await;
            })
            .await
            .expect("PostgreSQL location batch retry completes");
        },
    );
}

async fn exercise_segment_location_batch_resume(mut world: World) {
    use scryer_application::LocationOperationRepository;
    use scryer_application::disk::{Disk, HashAsk};
    use scryer_application::location::classify::TitleLocationClass;
    use scryer_application::location::live::{TitleRefusalFact, TransferTitle};
    use scryer_application::location::model::{
        LocationExecutionMode, LocationOperation, LocationOperationCounters,
        LocationOperationState, LocationOperationType, TitleCheckpointState, VerificationDepth,
    };
    use scryer_application::location::operations::LocationResumeDecision;
    use scryer_application::location::resolution::{
        FileResolution, ResolutionDisposition, file_version,
    };
    use scryer_application::location::root_move::{
        RootMoveExecutionPlan, RootMoveFileExecution, RootMoveTitleExecution,
    };
    use scryer_application::stored_paths::{path_to_stored_string, stored_path_to_path_buf};
    use scryer_infrastructure_library::media::libraries::location_operation_store::LocationOperationStore;
    use scryer_infrastructure_sql::runtime::{SqlArg, SqlRuntime};
    use scryer_infrastructure_workflow::workflow::stores::workflow_operation_store::WorkflowOperationStore;

    let datastore = match &world.database {
        Database::Sqlite(_) => world.ctx.db.datastore(),
        Database::Postgres { pool, .. } => StoreDatastore::Postgres { pool: pool.clone() },
    };
    let store = Arc::new(LocationOperationStore::new(datastore.clone()));
    world.ctx_app = world.ctx_app.with_test_overrides(|services| {
        services
            .with_location_operation_repository(store.clone())
            .with_job_runs(Arc::new(WorkflowOperationStore::new(datastore.clone())))
    });
    let dirs = tempfile::tempdir().unwrap();
    let root = dirs.path().canonicalize().unwrap();
    let folder = root.join("Series");
    std::fs::create_dir(&folder).unwrap();
    LibraryStore::new(datastore.clone())
        .set_root_path(&world.title.root_folder_id, &path_to_stored_string(&root))
        .await
        .unwrap();
    let path = |name: &str| path_to_stored_string(folder.join(name));
    let folder_path = path_to_stored_string(&folder);
    let reused_path = path("reused.mkv");
    let previous_path = path("previous.mkv");
    let first_survivor_path = path("first-survivor.mkv");
    let late_source_path = path("late-source.mkv");
    let late_survivor_path = path("late-survivor.mkv");
    TitleStore::new(datastore.clone())
        .set_folder_path(&world.title.id, &folder_path)
        .await
        .unwrap();

    let season = world.season(1).await;
    let first = world.episode(&season, 1, 101, 101, None, 101).await;
    let last = world.episode(&season, 1, 103, 103, None, 103).await;
    let first_copy = world.file("reused.mkv", &first).await;
    let moved = world.file("previous.mkv", &first).await;
    let first_survivor = world.file("first-survivor.mkv", &first).await;
    let late_copy = world.file("late-source.mkv", &first).await;
    let late_survivor = world.file("late-survivor.mkv", &first).await;
    for (id, file_path, content) in [
        (&first_copy, &reused_path, b"first sample"),
        (&moved, &previous_path, b"first sample"),
        (&first_survivor, &first_survivor_path, b"first sample"),
        (&late_copy, &late_source_path, b"other sample"),
        (&late_survivor, &late_survivor_path, b"other sample"),
    ] {
        std::fs::write(stored_path_to_path_buf(file_path), content).unwrap();
        world
            .media_files
            .update_media_file_path(id, file_path)
            .await
            .unwrap();
    }
    for id in [&moved, &first_survivor] {
        world
            .media_files
            .link_file_to_episode(id, &last)
            .await
            .unwrap();
    }
    // Both protected copies and their survivors can hold the same additional
    // links because the file being moved holds the two primary links.
    world.primary(&moved, &first).await;
    world.primary(&moved, &last).await;
    let (batch, _) = confirm(
        &world,
        [reused_path.clone(), late_source_path.clone()]
            .into_iter()
            .flat_map(|path| input(&world, path))
            .collect(),
        "location-batch-resume",
    )
    .await;

    // Seed the journal at the executor boundary. The public manual-move
    // planner maps each relative name once and cannot express this reuse.
    let title = &world.title;
    let plan = RootMoveExecutionPlan {
        titles: vec![RootMoveTitleExecution {
            title_id: title.id.clone(),
            title_name: title.name.clone(),
            sequence: 0,
            class: TitleLocationClass::RootMove,
            source_library_id: title.library_id.clone(),
            source_root_id: title.root_folder_id.clone(),
            source_folder_path: Some(folder_path.clone()),
            destination_library_id: title.library_id.clone(),
            destination_root_id: title.root_folder_id.clone(),
            destination_folder_path: Some(folder_path),
            destination_root_path: None,
            source_root_path: None,
            same_volume: None,
            files: Vec::new(),
            deduplicated_sources: Vec::new(),
            renamed_destinations: Vec::new(),
            prune_directories: Vec::new(),
            warnings: Vec::new(),
            converted_facet: None,
            dropped_tag_prefixes: Vec::new(),
            merge_target_title_id: None,
        }],
        catalog_paths: BTreeMap::from([(
            title.id.clone(),
            [
                (&first_copy, &reused_path, &first_survivor_path),
                (&moved, &previous_path, &reused_path),
                (&late_copy, &late_source_path, &late_survivor_path),
            ]
            .into_iter()
            .map(|(id, source, destination)| RootMoveFileExecution {
                media_file_id: Some(id.clone()),
                source_path: source.clone(),
                destination_path: destination.clone(),
                size_bytes: 12,
                source_content: None,
            })
            .collect(),
        )]),
        ..RootMoveExecutionPlan::default()
    };
    let now = Utc::now();
    let operation = LocationOperation {
        id: Id::new().0,
        operation_type: LocationOperationType::RootMove,
        mode: LocationExecutionMode::UserMovedFiles,
        state: LocationOperationState::Queued,
        initiated_by_user_id: None,
        source_library_id: Some(title.library_id.clone()),
        destination_library_id: Some(title.library_id.clone()),
        source_root_id: Some(title.root_folder_id.clone()),
        destination_root_id: Some(title.root_folder_id.clone()),
        plan_fingerprint: "segment-batch-resume".into(),
        verification_depth: VerificationDepth::Full,
        verification_fallback_count: 0,
        counters: LocationOperationCounters {
            titles_total: 1,
            ..LocationOperationCounters::default()
        },
        detail: None,
        reason_code: None,
        job_run_id: None,
        workflow_operation_id: None,
        cancel_requested: false,
        cancel_requested_at: None,
        confirmed_at: Some(now),
        started_at: None,
        created_at: now,
        updated_at: now,
        completed_at: None,
    };
    let plan_json = serde_json::to_string(&plan).unwrap();
    store
        .create_location_operation(&operation, Some(&plan_json))
        .await
        .unwrap();
    // The row a started operation seeds for each title: failures are kept there.
    store
        .upsert_transfer_title(
            &operation.id,
            &TransferTitle {
                title_id: title.id.clone(),
                name: title.name.clone(),
                sequence: 0,
                state: TitleCheckpointState::Pending,
                files_total: 0,
                files_done: 0,
                bytes_total: 0,
                copy_bytes: 0,
                verification_bytes: 0,
                current_file: None,
                copying: 0,
                verifying: 0,
                recording: 0,
                detail: None,
                refusal: None,
            },
        )
        .await
        .unwrap();
    for (source, destination) in [
        (&reused_path, &first_survivor_path),
        (&late_source_path, &late_survivor_path),
    ] {
        let source_file = stored_path_to_path_buf(source);
        let destination_file = stored_path_to_path_buf(destination);
        let disk = Disk::process();
        let source_hash = disk
            .full_hash(HashAsk::new(&source_file))
            .await
            .into_known()
            .unwrap();
        let destination_hash = disk
            .full_hash(HashAsk::new(&destination_file))
            .await
            .into_known()
            .unwrap();
        assert_eq!(source_hash.blake3, destination_hash.blake3);
        store
            .save_file_resolution(&FileResolution {
                operation_id: operation.id.clone(),
                title_id: title.id.clone(),
                source_path: source.clone(),
                original_destination: destination.clone(),
                destination_path: destination.clone(),
                disposition: ResolutionDisposition::Identical,
                completed: true,
                source_version: Some(file_version(&source_file).await.unwrap()),
                destination_version: Some(file_version(&destination_file).await.unwrap()),
                identity_hash: Some(destination_hash.blake3),
                warning: None,
                reason_code: None,
            })
            .await
            .unwrap();
    }
    // The manual move has already settled the disk: the incoming primary
    // occupies the old duplicate's name, with the same bytes.
    std::fs::rename(
        stored_path_to_path_buf(&previous_path),
        stored_path_to_path_buf(&reused_path),
    )
    .unwrap();
    std::fs::remove_file(stored_path_to_path_buf(&late_source_path)).unwrap();
    let read_disk = || {
        std::fs::read_dir(&folder)
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                (
                    entry.file_name().into_string().unwrap(),
                    std::fs::read(entry.path()).unwrap(),
                )
            })
            .collect::<BTreeMap<_, _>>()
    };
    let expected_disk = BTreeMap::from([
        ("first-survivor.mkv".into(), b"first sample".to_vec()),
        ("late-survivor.mkv".into(), b"other sample".to_vec()),
        ("reused.mkv".into(), b"first sample".to_vec()),
    ]);
    let read_segments = async || {
        SqlRuntime::fetch_all(
            datastore.read_exec(),
            "SELECT file_id, file_path FROM ps_episode_file_segments
              WHERE batch_id = {} AND reverted_at IS NULL ORDER BY row_number",
            &[SqlArg::Text(batch.clone())],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| (row.text("file_id").unwrap(), row.text("file_path").unwrap()))
        .collect::<Vec<_>>()
    };

    let outcome = world
        .ctx_app
        .run_root_move(&operation.id, &plan)
        .await
        .unwrap();
    assert_eq!(outcome.state, LocationOperationState::Failed, "{outcome:?}");
    let failed = world
        .ctx_app
        .location_transfer_title_outcome(&world.actor, &operation.id, &title.id)
        .await
        .unwrap()
        .expect("the title's transfer row");
    let refusal = failed
        .refusal
        .unwrap_or_else(|| panic!("a coded failure: {:?}", failed.detail));
    assert_eq!(refusal.reason, refusal::IDENTICAL_COPY_CONFLICT);
    assert_eq!(
        refusal.facts.get("filePath"),
        Some(&TitleRefusalFact::Text(late_source_path.clone())),
    );
    assert_eq!(
        read_segments().await,
        [
            (first_survivor.clone(), first_survivor_path.clone()),
            (late_copy.clone(), late_source_path.clone()),
        ]
    );
    let read_files = async || {
        SqlRuntime::fetch_all(
            datastore.read_exec(),
            "SELECT id, file_path FROM media_files WHERE title_id = {} ORDER BY id LIMIT 6",
            &[SqlArg::Text(title.id.clone())],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| (row.text("id").unwrap(), row.text("file_path").unwrap()))
        .collect::<BTreeMap<_, _>>()
    };
    let expected_files = BTreeMap::from([
        (first_survivor.clone(), first_survivor_path.clone()),
        (moved.clone(), reused_path.clone()),
        (late_survivor.clone(), late_survivor_path.clone()),
    ]);
    let mut after_failure = expected_files.clone();
    after_failure.insert(late_copy.clone(), late_source_path.clone());
    assert_eq!(read_files().await, after_failure);
    assert_eq!(read_disk(), expected_disk);

    world
        .media_files
        .link_file_to_episode(&late_survivor, &last)
        .await
        .unwrap();
    let LocationResumeDecision::Resume(resume_plan) = world
        .ctx_app
        .resume_location_operation(&operation.id)
        .await
        .unwrap()
    else {
        panic!("the failed operation must be resumable");
    };
    let outcome = world
        .ctx_app
        .run_root_move(&operation.id, &resume_plan)
        .await
        .unwrap();
    assert!(
        matches!(
            outcome.state,
            LocationOperationState::Completed | LocationOperationState::CompletedWithWarnings
        ),
        "{outcome:?}"
    );
    assert_eq!(read_files().await, expected_files);
    assert_eq!(
        read_segments().await,
        [
            (first_survivor.clone(), first_survivor_path),
            (late_survivor.clone(), late_survivor_path),
        ]
    );
    let expected_links = [
        (first_survivor, "additional"),
        (moved, "primary"),
        (late_survivor, "additional"),
    ]
    .into_iter()
    .flat_map(|(id, role)| {
        [&first, &last]
            .into_iter()
            .map(move |episode| ((id.clone(), episode.clone()), role.to_string()))
    })
    .collect::<BTreeMap<_, _>>();
    assert_eq!(world.links().await, expected_links);
    assert_eq!(read_disk(), expected_disk);
    world.close().await;
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SegmentLocationCase {
    Matching,
    KnownConflict,
    LateConflict,
    DifferentContent,
}

async fn exercise_segment_location_dedup(mut world: World, case: SegmentLocationCase) {
    use scryer_application::disk::{Disk, HashAsk};
    use scryer_application::location::model::{PersistedContentHashes, TitleCheckpointState};
    use scryer_application::location::preview::PlanItemKind;
    use scryer_infrastructure_library::media::libraries::location_operation_store::LocationOperationStore;
    use scryer_infrastructure_workflow::workflow::stores::workflow_operation_store::WorkflowOperationStore;

    use scryer_application::LibraryRootDraft;
    use scryer_application::location::classify::DestinationRequest;
    use scryer_application::location::model::LocationOperationState;
    use scryer_application::location::operations::{RootMovePreviewRequest, StartRootMoveRequest};
    use scryer_application::location::preview::PlanConfirmationRequest;

    let datastore = match &world.database {
        Database::Sqlite(_) => world.ctx.db.datastore(),
        Database::Postgres { pool, .. } => {
            let datastore = StoreDatastore::Postgres { pool: pool.clone() };
            scryer_infrastructure_identity::users::store::UserStore::new(datastore.clone())
                .create(world.actor.clone())
                .await
                .unwrap();
            datastore
        }
    };
    let titles = TitleStore::new(datastore.clone());
    let libraries = LibraryStore::new(datastore.clone());
    world.ctx_app = world.ctx_app.with_test_overrides(|services| {
        services
            .with_location_operation_repository(Arc::new(LocationOperationStore::new(
                datastore.clone(),
            )))
            .with_job_runs(Arc::new(WorkflowOperationStore::new(datastore.clone())))
            .with_title_merge_repository(Arc::new(TitleMergeStore::new(datastore)))
    });
    let dirs = tempfile::tempdir().unwrap();
    let root = dirs.path().canonicalize().unwrap();
    let source_root = root.join("source");
    let destination_root = root.join("destination");
    let source_folder = source_root.join("Series");
    let destination_folder = destination_root.join("Series");
    std::fs::create_dir_all(&source_folder).unwrap();
    std::fs::create_dir_all(&destination_folder).unwrap();
    let source_path = source_folder.join("duplicate.mkv");
    let destination_path = destination_folder.join("duplicate.mkv");
    let bytes = vec![42; 3 * 1024 * 1024];
    let mut incoming = bytes.clone();
    if case == SegmentLocationCase::DifferentContent {
        incoming[1536 * 1024] = 43;
    }
    std::fs::write(&source_path, &incoming).unwrap();
    std::fs::write(&destination_path, &bytes).unwrap();
    let companion = source_folder.join("cover.jpg");
    std::fs::write(&companion, b"synthetic artwork").unwrap();

    libraries
        .set_root_path(&world.title.root_folder_id, source_root.to_str().unwrap())
        .await
        .unwrap();
    titles
        .set_folder_path(&world.title.id, source_folder.to_str().unwrap())
        .await
        .unwrap();
    let mut library = libraries
        .get_by_id(&world.title.library_id)
        .await
        .unwrap()
        .unwrap();
    library.id = Id::new().0;
    library.name = "Segment move destination".into();
    library.slug = "segment-move-destination".into();
    library.is_default = false;
    let library = libraries
        .create(
            library,
            vec![LibraryRootDraft {
                id: None,
                path: destination_root.to_string_lossy().into_owned(),
                is_default: true,
            }],
        )
        .await
        .unwrap();

    let season = world.season(1).await;
    let first = world.episode(&season, 1, 101, 101, None, 101).await;
    world.episode(&season, 1, 103, 103, None, 103).await;
    let source_file = world.file("duplicate.mkv", &first).await;
    world
        .media_files
        .update_media_file_path(&source_file, source_path.to_str().unwrap())
        .await
        .unwrap();
    // The preview compares the recorded size with the one on disk.
    world
        .media_files
        .update_media_file_source_signature(&source_file, bytes.len() as i64, None, None)
        .await
        .unwrap();
    let (batch, _) = confirm(
        &world,
        input(&world, source_path.to_string_lossy().into_owned()),
        "move-dedup",
    )
    .await;

    let mut destination = world.title.clone();
    destination.id = Id::new().0;
    destination.library_id = library.id;
    destination.root_folder_id = library.roots[0].id.clone();
    destination.folder_path = Some(destination_folder.to_string_lossy().into_owned());
    titles.create(destination.clone()).await.unwrap();
    let source = std::mem::replace(&mut world.title, destination);
    let season = world.season(1).await;
    let first = world.episode(&season, 1, 101, 101, None, 101).await;
    let last = world.episode(&season, 1, 103, 103, None, 103).await;
    let survivor = world.file("duplicate.mkv", &first).await;
    world.primary(&survivor, &first).await;
    world
        .media_files
        .update_media_file_path(&survivor, destination_path.to_str().unwrap())
        .await
        .unwrap();
    // The preview compares the recorded size with the one on disk.
    world
        .media_files
        .update_media_file_source_signature(&survivor, bytes.len() as i64, None, None)
        .await
        .unwrap();
    if case == SegmentLocationCase::Matching {
        world
            .media_files
            .link_file_to_episode(&survivor, &last)
            .await
            .unwrap();
        world.primary(&survivor, &last).await;
    }

    if case == SegmentLocationCase::KnownConflict {
        for (id, path) in [(&source_file, &source_path), (&survivor, &destination_path)] {
            let hash = Disk::process()
                .full_hash(HashAsk::new(path.as_path()))
                .await
                .into_known()
                .expect("full hash");
            world
                .media_files
                .update_media_file_content_hashes(
                    id,
                    &PersistedContentHashes::from_known(&hash, Utc::now()),
                )
                .await
                .unwrap();
        }
    }

    let mut unrelated = source.clone();
    unrelated.id = Id::new().0;
    unrelated.name = "Unrelated series".into();
    unrelated.imdb_id = None;
    unrelated.external_ids.clear();
    unrelated.slug = None;
    let unrelated_folder = source_root.join("Unrelated series");
    std::fs::create_dir_all(&unrelated_folder).unwrap();
    let unrelated_path = unrelated_folder.join("unrelated.mkv");
    std::fs::write(&unrelated_path, b"unrelated synthetic media").unwrap();
    unrelated.folder_path = Some(unrelated_folder.to_string_lossy().into_owned());
    titles.create(unrelated.clone()).await.unwrap();
    let unrelated_file = world
        .media_files
        .insert_media_file(&InsertMediaFileInput {
            title_id: unrelated.id.clone(),
            file_path: unrelated_path.to_string_lossy().into_owned(),
            size_bytes: 25,
            ..Default::default()
        })
        .await
        .unwrap();

    let request = RootMovePreviewRequest {
        title_ids: vec![source.id.clone(), unrelated.id.clone()],
        destination: DestinationRequest::to_library_root(
            world.title.library_id.clone(),
            world.title.root_folder_id.clone(),
        ),
    };
    let preview = world
        .ctx_app
        .preview_root_move(&world.actor, request.clone())
        .await
        .unwrap();
    if case == SegmentLocationCase::KnownConflict {
        let section = preview.plan.section(PlanItemKind::Blocked).unwrap();
        assert_eq!(
            preview.plan.counts.for_kind(PlanItemKind::Blocked),
            1,
            "{:#?}",
            preview.plan
        );
        let item = &section.items.items[0];
        assert_eq!(item.title_id.as_deref(), Some(source.id.as_str()));
        assert_eq!(
            item.reason_code.as_deref(),
            Some("EPISODE_SEGMENTS_IDENTICAL_COPY_CONFLICT")
        );
        assert_eq!(item.source_path.as_deref(), source_path.to_str());
        assert!(preview.execution.title(&unrelated.id).is_some());
    } else {
        assert_eq!(
            preview.plan.counts.for_kind(PlanItemKind::Dedup),
            1,
            "{:#?}",
            preview.plan
        );
        let accepted = world
            .ctx_app
            .start_root_move(
                &world.actor,
                StartRootMoveRequest {
                    title_ids: request.title_ids,
                    destination: request.destination,
                    confirmation: PlanConfirmationRequest {
                        fingerprint: preview.plan.fingerprint,
                        typed_confirmation: None,
                    },
                },
            )
            .await
            .unwrap();
        let operation = loop {
            let operation = world
                .ctx_app
                .location_operation(&accepted.operation.id)
                .await
                .unwrap()
                .unwrap();
            if operation.state.is_terminal() {
                break operation;
            }
            tokio::task::yield_now().await;
        };
        if case == SegmentLocationCase::LateConflict {
            let checkpoints = world
                .ctx_app
                .location_operation_checkpoints(&operation.id)
                .await
                .unwrap();
            let failed = checkpoints
                .iter()
                .find(|row| row.title_id == source.id)
                .unwrap();
            assert_eq!(failed.state, TitleCheckpointState::Failed, "{failed:?}");
            let outcome = world
                .ctx_app
                .location_transfer_title_outcome(&world.actor, &operation.id, &source.id)
                .await
                .unwrap()
                .unwrap();
            let refusal = outcome.refusal.as_ref().unwrap();
            assert_eq!(refusal.reason, "EPISODE_SEGMENTS_IDENTICAL_COPY_CONFLICT");
            assert_eq!(
                refusal.facts.get("filePath"),
                Some(&scryer_application::location::live::TitleRefusalFact::Text(
                    source_path.to_string_lossy().into_owned(),
                )),
            );
            assert_eq!(std::fs::read(&source_path).unwrap(), incoming);
            assert!(companion.exists());
            assert!(!destination_folder.join("cover.jpg").exists());
        } else {
            assert!(
                matches!(
                    operation.state,
                    LocationOperationState::Completed
                        | LocationOperationState::CompletedWithWarnings
                ),
                "{operation:?}"
            );
            assert!(!source_path.exists());
            if case == SegmentLocationCase::DifferentContent {
                let row = world
                    .media_files
                    .get_media_file_by_id(&source_file)
                    .await
                    .unwrap()
                    .unwrap();
                assert_ne!(row.file_path, destination_path.to_string_lossy());
                assert_eq!(std::fs::read(&row.file_path).unwrap(), incoming);
            } else {
                assert!(
                    world
                        .media_files
                        .get_media_file_by_id(&source_file)
                        .await
                        .unwrap()
                        .is_none()
                );
                let run = world
                    .ctx_app
                    .revert_episode_file_segments(&world.actor, batch)
                    .await
                    .unwrap();
                assert!(run.rows[0].refusal.is_none(), "{:?}", run.rows);
                assert_eq!(run.rows[0].file_id.as_deref(), Some(survivor.as_str()));
                assert_eq!(run.rows[0].after[0].episode_id, first);
            }
        }
        assert_eq!(
            titles
                .get_by_id(&unrelated.id)
                .await
                .unwrap()
                .unwrap()
                .root_folder_id,
            world.title.root_folder_id,
        );
        let moved = world
            .media_files
            .get_media_file_by_id(&unrelated_file)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            std::fs::read(&moved.file_path).unwrap(),
            b"unrelated synthetic media"
        );
        assert_ne!(moved.file_path, unrelated_path.to_string_lossy());
    }
    if case != SegmentLocationCase::Matching {
        assert_eq!(
            world
                .media_files
                .protected_episode_segment_files(&[source_file.clone(), survivor])
                .await
                .unwrap(),
            std::collections::HashSet::from([source_file]),
        );
    }
    assert_eq!(std::fs::read(&destination_path).unwrap(), bytes);
    world.close().await;
}
