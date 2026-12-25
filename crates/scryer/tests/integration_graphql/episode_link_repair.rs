//! Episode link repair through GraphQL, against the real stores.

use super::*;

const PREVIEW_QUERY: &str = r#"
    query Preview($input: EpisodeLinkRepairPreviewInput!) {
      episodeLinkRepairPreview(input: $input) {
        titleId
        fingerprint
        filesExamined
        filesConsistent
        filesNotJudged
        filesToMove
        filesRefused
        refusals { reason files }
        episodesLeftWithoutPrimary
        totalItems
        items {
          fileId
          filePath
          namedSeason
          namedEpisodes
          linkedEpisodeIds
          targetEpisodeIds
          refusal
          conflictingFileId
        }
      }
    }
"#;

const APPLY_MUTATION: &str = r#"
    mutation Apply($input: ApplyEpisodeLinkRepairInput!) {
      applyEpisodeLinkRepair(input: $input) {
        titleId
        repairId
        filesMoved
        filesRefused
        refusals { reason files }
        episodesLeftWithoutPrimary
      }
    }
"#;

const REVERT_MUTATION: &str = r#"
    mutation Revert($input: RevertEpisodeLinkRepairInput!) {
      revertEpisodeLinkRepair(input: $input) {
        repairId
        filesMoved
        filesRefused
        refusals { reason files }
      }
    }
"#;

/// Write a synthetic file into the season folder and link it to `episode` as
/// an additional file, the way a scan links a second version.
async fn seed_additional_file(
    ctx: &TestContext,
    fixture: &ReassignFixture,
    file_name: &str,
    episode: &Episode,
) -> (String, std::path::PathBuf) {
    let path = fixture.season_dir.join(file_name);
    let bytes = format!("synthetic {file_name}").into_bytes();
    std::fs::write(&path, &bytes).expect("write synthetic file");
    let file_id = ctx
        .media_files
        .insert_media_file(&InsertMediaFileInput {
            title_id: fixture.title.id.clone(),
            file_path: path.to_string_lossy().into_owned(),
            size_bytes: bytes.len() as i64,
            quality_label: Some("1080p".to_string()),
            ..Default::default()
        })
        .await
        .expect("insert media file");
    ctx.media_files
        .link_file_to_episode(&file_id, &episode.id)
        .await
        .expect("link additional file");
    (file_id, path)
}

/// The state a renumbering refresh leaves behind: one file sits on the row of
/// another episode than the one its name states. The repair moves only that
/// link, leaves the file on disk alone, records the run and puts it back.
#[tokio::test]
async fn graphql_episode_link_repair_previews_applies_records_and_reverts() {
    let ctx = TestContext::new().await;
    let fixture = reassign_fixture(&ctx, "Repair Fixture", "97121").await;
    let (first, second, third) = (
        &fixture.episodes[0],
        &fixture.episodes[1],
        &fixture.episodes[2],
    );
    let (right_id, _) = seed_primary_file(
        &ctx,
        &fixture,
        "Repair.Fixture.S01E01.1080p.WEB-DL.mkv",
        first,
    )
    .await;
    let (wrong_id, wrong_path) = seed_additional_file(
        &ctx,
        &fixture,
        "Repair.Fixture.S01E02.1080p.WEB-DL.mkv",
        first,
    )
    .await;
    let (unknown_id, unknown_path) = seed_primary_file(
        &ctx,
        &fixture,
        "Repair.Fixture.S01E09.1080p.WEB-DL.mkv",
        third,
    )
    .await;
    let wrong_bytes = std::fs::read(&wrong_path).expect("read seeded file");
    let input = json!({ "input": { "titleId": fixture.title.id } });

    let body = gql(&ctx, PREVIEW_QUERY, input.clone()).await;
    assert_no_errors(&body);
    let preview = &body["data"]["episodeLinkRepairPreview"];
    assert_eq!(preview["titleId"], json!(fixture.title.id));
    assert_eq!(preview["filesExamined"], 3, "{preview}");
    assert_eq!(preview["filesConsistent"], 1, "{preview}");
    assert_eq!(preview["filesNotJudged"], 0, "{preview}");
    assert_eq!(preview["filesToMove"], 1, "{preview}");
    assert_eq!(preview["filesRefused"], 1, "{preview}");
    assert_eq!(
        preview["refusals"],
        json!([{ "reason": "EPISODE_LINK_REPAIR_LITERAL_EPISODE_MISSING", "files": 1 }])
    );
    assert_eq!(preview["episodesLeftWithoutPrimary"], json!([second.id]));
    assert_eq!(preview["totalItems"], 2);
    assert_eq!(
        preview["items"],
        json!([
            {
                "fileId": wrong_id,
                "filePath": wrong_path.to_string_lossy(),
                "namedSeason": 1,
                "namedEpisodes": [2],
                "linkedEpisodeIds": [first.id],
                "targetEpisodeIds": [second.id],
                "refusal": null,
                "conflictingFileId": null,
            },
            {
                "fileId": unknown_id,
                "filePath": unknown_path.to_string_lossy(),
                "namedSeason": 1,
                "namedEpisodes": [9],
                "linkedEpisodeIds": [third.id],
                "targetEpisodeIds": [],
                "refusal": "EPISODE_LINK_REPAIR_LITERAL_EPISODE_MISSING",
                "conflictingFileId": null,
            },
        ]),
        "{preview}"
    );
    // A preview writes nothing.
    assert_eq!(
        file_links(&ctx, &fixture.title.id, &wrong_id).await,
        vec![(first.id.clone(), "additional".to_string())]
    );

    // A fingerprint that names another preview is refused and writes nothing.
    let stale = gql(
        &ctx,
        APPLY_MUTATION,
        json!({ "input": { "titleId": fixture.title.id, "fingerprint": "another-preview" } }),
    )
    .await;
    let extensions = &stale["errors"][0]["extensions"];
    assert_eq!(extensions["code"], "VALIDATION_ERROR", "{stale}");
    assert_eq!(extensions["reason"], "EPISODE_LINK_REPAIR_PREVIEW_STALE");
    assert_eq!(
        file_links(&ctx, &fixture.title.id, &wrong_id).await,
        vec![(first.id.clone(), "additional".to_string())]
    );

    // Fail the durable event write after the repository has attempted the
    // link writes. The failed mutation must leave the old link and allow
    // retrying the same fingerprint.
    sqlx::query(
        "CREATE TRIGGER fail_repair_history BEFORE INSERT ON domain_events
         WHEN NEW.event_type = 'media_file_reassigned'
         BEGIN SELECT RAISE(ABORT, 'synthetic history failure'); END",
    )
    .execute(ctx.db.pool())
    .await
    .expect("install synthetic history failure");
    let failed = gql(
        &ctx,
        APPLY_MUTATION,
        json!({ "input": {
            "titleId": fixture.title.id,
            "fingerprint": preview["fingerprint"],
        } }),
    )
    .await;
    assert!(failed.get("errors").is_some(), "{failed}");
    assert_eq!(
        file_links(&ctx, &fixture.title.id, &wrong_id).await,
        vec![(first.id.clone(), "additional".to_string())]
    );
    sqlx::query("DROP TRIGGER fail_repair_history")
        .execute(ctx.db.pool())
        .await
        .expect("clear synthetic history failure");

    let applied = gql(
        &ctx,
        APPLY_MUTATION,
        json!({ "input": {
            "titleId": fixture.title.id,
            "fingerprint": preview["fingerprint"],
        } }),
    )
    .await;
    assert_no_errors(&applied);
    let run = &applied["data"]["applyEpisodeLinkRepair"];
    assert_eq!(run["filesMoved"], 1, "{run}");
    assert_eq!(run["filesRefused"], 1, "{run}");
    assert_eq!(run["episodesLeftWithoutPrimary"], json!([second.id]));
    let repair_id = run["repairId"].as_str().expect("repair id").to_string();
    let correlation = format!("episode-link-repair:{repair_id}");
    let durable_id: String = sqlx::query_scalar(
        "SELECT correlation_id FROM domain_events WHERE event_id = ? AND title_id = ?",
    )
    .bind(&correlation)
    .bind(&fixture.title.id)
    .fetch_one(ctx.db.pool())
    .await
    .expect("repair is available by its unique event key");
    assert_eq!(durable_id, correlation);

    // Only the link moved: same role, same path, same bytes, and the two
    // other files are as they were.
    assert_eq!(
        file_links(&ctx, &fixture.title.id, &wrong_id).await,
        vec![(second.id.clone(), "additional".to_string())]
    );
    assert_eq!(
        file_links(&ctx, &fixture.title.id, &right_id).await,
        vec![(first.id.clone(), "primary".to_string())]
    );
    assert_eq!(
        file_links(&ctx, &fixture.title.id, &unknown_id).await,
        vec![(third.id.clone(), "primary".to_string())]
    );
    assert_eq!(std::fs::read(&wrong_path).expect("file kept"), wrong_bytes);
    assert!(unknown_path.exists());
    let stored = ctx
        .media_files
        .get_media_file_by_id(&wrong_id)
        .await
        .expect("read file")
        .expect("file row");
    assert_eq!(stored.file_path, wrong_path.to_string_lossy());

    let history = gql(
        &ctx,
        r#"
        query TitleHistory($titleId: ID!) {
          titleHistory(filter: { titleIds: [$titleId], limit: 10 }) {
            items { eventType destPath }
          }
        }
        "#,
        json!({ "titleId": fixture.title.id }),
    )
    .await;
    assert_no_errors(&history);
    let items = history["data"]["titleHistory"]["items"]
        .as_array()
        .expect("history items");
    assert!(
        items.iter().any(|item| item["eventType"] == "rematched"
            && item["destPath"] == json!(wrong_path.to_string_lossy())),
        "repair recorded in title history: {items:?}"
    );

    // Applying again finds nothing to move and writes nothing.
    let body = gql(&ctx, PREVIEW_QUERY, input.clone()).await;
    assert_no_errors(&body);
    let again = &body["data"]["episodeLinkRepairPreview"];
    assert_eq!(again["filesToMove"], 0, "{again}");
    assert_eq!(again["filesConsistent"], 2, "{again}");
    assert_eq!(again["filesRefused"], 1, "{again}");
    let replay = gql(
        &ctx,
        APPLY_MUTATION,
        json!({ "input": {
            "titleId": fixture.title.id,
            "fingerprint": again["fingerprint"],
        } }),
    )
    .await;
    assert_no_errors(&replay);
    assert_eq!(replay["data"]["applyEpisodeLinkRepair"]["filesMoved"], 0);
    assert!(replay["data"]["applyEpisodeLinkRepair"]["repairId"].is_null());

    let revert_input = json!({ "input": { "titleId": fixture.title.id, "repairId": repair_id } });
    let reverted = gql(&ctx, REVERT_MUTATION, revert_input.clone()).await;
    assert_no_errors(&reverted);
    let undo = &reverted["data"]["revertEpisodeLinkRepair"];
    assert_eq!(undo["filesMoved"], 1, "{undo}");
    assert_eq!(undo["filesRefused"], 0, "{undo}");
    assert!(undo["repairId"].is_string(), "{undo}");
    assert_eq!(
        file_links(&ctx, &fixture.title.id, &wrong_id).await,
        vec![(first.id.clone(), "additional".to_string())]
    );
    assert_eq!(std::fs::read(&wrong_path).expect("file kept"), wrong_bytes);

    // The run is already undone: its file no longer has the links it left.
    let twice = gql(&ctx, REVERT_MUTATION, revert_input).await;
    assert_no_errors(&twice);
    let undo = &twice["data"]["revertEpisodeLinkRepair"];
    assert_eq!(undo["filesMoved"], 0, "{undo}");
    assert_eq!(
        undo["refusals"],
        json!([{ "reason": "EPISODE_LINK_REPAIR_LINKS_CHANGED", "files": 1 }])
    );
    assert!(undo["repairId"].is_null(), "{undo}");

    let unknown_run = gql(
        &ctx,
        REVERT_MUTATION,
        json!({ "input": { "titleId": fixture.title.id, "repairId": "no-such-run" } }),
    )
    .await;
    assert_eq!(
        unknown_run["errors"][0]["extensions"]["reason"], "EPISODE_LINK_REPAIR_RUN_NOT_FOUND",
        "{unknown_run}"
    );
}

#[tokio::test]
async fn graphql_episode_link_repair_refuses_a_movie_and_a_viewer() {
    let ctx = TestContext::new().await;
    let fixture = reassign_fixture(&ctx, "Guarded Repair Fixture", "97122").await;
    let (file_id, _) = seed_additional_file(
        &ctx,
        &fixture,
        "Guarded.Repair.Fixture.S01E02.1080p.WEB-DL.mkv",
        &fixture.episodes[0],
    )
    .await;
    let movie = create_catalog_title(
        &ctx,
        "Repair Movie Fixture",
        MediaFacet::Movie,
        vec![],
        vec![],
        true,
    )
    .await;

    let body = gql(
        &ctx,
        PREVIEW_QUERY,
        json!({ "input": { "titleId": movie.id } }),
    )
    .await;
    let extensions = &body["errors"][0]["extensions"];
    assert_eq!(extensions["code"], "VALIDATION_ERROR", "{body}");
    assert_eq!(
        extensions["reason"],
        "EPISODE_LINK_REPAIR_NOT_EPISODIC_TITLE"
    );

    // Viewing a library does not allow repairing it, nor reading the preview.
    let schema = scryer_interface::build_schema(ctx.app.clone(), ctx.auth_runtime.clone());
    let admin = ctx
        .app
        .find_or_create_default_user()
        .await
        .expect("operator");
    let mut viewer = admin.clone();
    viewer.authorization = scryer_domain::UserAuthorization {
        app: scryer_domain::AppPermissionMask::NONE,
        libraries: std::collections::HashMap::from([(
            fixture.title.library_id.clone(),
            scryer_domain::LibraryPermissionMask::from_permissions([LibraryPermission::View]),
        )]),
        loaded: true,
        ..Default::default()
    };
    let execute = |query: &'static str, variables: Value, actor: User| {
        schema.execute(
            async_graphql::Request::new(query)
                .variables(async_graphql::Variables::from_json(variables))
                .data(actor),
        )
    };
    let input = json!({ "input": { "titleId": fixture.title.id } });
    let allowed = serde_json::to_value(execute(PREVIEW_QUERY, input.clone(), admin).await)
        .expect("serialize response");
    assert_no_errors(&allowed);
    let fingerprint = allowed["data"]["episodeLinkRepairPreview"]["fingerprint"].clone();
    assert_eq!(
        allowed["data"]["episodeLinkRepairPreview"]["filesToMove"],
        1
    );

    let refused = serde_json::to_value(execute(PREVIEW_QUERY, input, viewer.clone()).await)
        .expect("serialize response");
    assert_eq!(
        refused["errors"][0]["extensions"]["reason"],
        scryer_application::error_reasons::authorization::LIBRARY_ACCESS_DENIED,
        "{refused}"
    );
    let refused = serde_json::to_value(
        execute(
            APPLY_MUTATION,
            json!({ "input": { "titleId": fixture.title.id, "fingerprint": fingerprint } }),
            viewer,
        )
        .await,
    )
    .expect("serialize response");
    assert_eq!(
        refused["errors"][0]["extensions"]["reason"],
        scryer_application::error_reasons::authorization::LIBRARY_ACCESS_DENIED,
        "{refused}"
    );
    assert_eq!(
        file_links(&ctx, &fixture.title.id, &file_id).await,
        vec![(fixture.episodes[0].id.clone(), "additional".to_string())]
    );
}
