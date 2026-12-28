use super::*;

const PREVIEW: &str = "
    query ($rows: [EpisodeFileSegmentsRowInput!]!) {
      previewEpisodeFileSegments(rows: $rows) {
        fingerprint
        rows { fileId refusal before { episodeId role } after { episodeId role } }
      }
    }";
const APPLY: &str = "
    mutation ($rows: [EpisodeFileSegmentsRowInput!]!, $fingerprint: String!, $requestId: ID!) {
      applyEpisodeFileSegments(rows: $rows, fingerprint: $fingerprint, requestId: $requestId) {
        batchId
        rows { fileId refusal }
      }
    }";
const REVERT: &str = "
    mutation ($batchId: ID!) {
      revertEpisodeFileSegments(batchId: $batchId) { batchId rows { fileId refusal } }
    }";

#[tokio::test]
async fn graphql_episode_file_segments_preserve_the_gap_and_an_existing_primary() {
    tokio::time::timeout(
        std::time::Duration::from_secs(120),
        exercise_graphql_segments(),
    )
    .await
    .expect("GraphQL segment test must complete");
}

async fn exercise_graphql_segments() {
    let ctx = TestContext::new().await;
    let fixture = reassign_fixture(&ctx, "Segment Fixture", "97190").await;
    let [first, gap, third] = fixture.episodes.as_slice() else {
        panic!("expected three episodes");
    };
    sqlx::query("UPDATE episodes SET episode_number = CAST(100 + CAST(episode_number AS INTEGER) AS TEXT) WHERE title_id = ?")
        .bind(&fixture.title.id)
        .execute(ctx.db.pool())
        .await
        .expect("number episodes 101 through 103");
    let (file, path) =
        seed_primary_file(&ctx, &fixture, "Segment.Fixture.S01E101.mkv", first).await;
    let (incumbent, _) =
        seed_primary_file(&ctx, &fixture, "Segment.Fixture.S01E103.mkv", third).await;
    let rows = json!([{
        "titleId": fixture.title.id,
        "filePath": path.to_string_lossy(),
        "positions": [{ "season": 1, "episode": 101 }, { "season": 1, "episode": 103 }]
    }]);

    let body = gql(&ctx, PREVIEW, json!({ "rows": rows })).await;
    assert_no_errors(&body);
    let preview = &body["data"]["previewEpisodeFileSegments"];
    assert_eq!(preview["rows"][0]["after"][0]["episodeId"], first.id);
    assert_eq!(preview["rows"][0]["after"][1]["episodeId"], third.id);
    assert_eq!(preview["rows"][0]["refusal"], serde_json::Value::Null);

    let bad = gql(
        &ctx,
        APPLY,
        json!({
            "rows": rows, "fingerprint": "obsolete", "requestId": "stale"
        }),
    )
    .await;
    assert_eq!(
        bad["errors"][0]["extensions"]["reason"],
        "EPISODE_SEGMENTS_PREVIEW_STALE"
    );

    let variables = json!({
        "rows": rows, "fingerprint": preview["fingerprint"], "requestId": "segments-1"
    });
    sqlx::query(
        "CREATE TRIGGER fail_segment_history BEFORE INSERT ON domain_events
         WHEN NEW.event_type = 'media_file_reassigned'
         BEGIN SELECT RAISE(IGNORE); END",
    )
    .execute(ctx.db.pool())
    .await
    .expect("install synthetic history failure");
    let failed = gql(&ctx, APPLY, variables.clone()).await;
    assert!(!failed["errors"].is_null(), "{failed}");
    assert_eq!(
        file_links(&ctx, &fixture.title.id, &file).await,
        vec![(first.id.clone(), "primary".into())]
    );
    sqlx::query("DROP TRIGGER fail_segment_history")
        .execute(ctx.db.pool())
        .await
        .expect("allow history inserts again");

    let applied = gql(&ctx, APPLY, variables.clone()).await;
    assert_no_errors(&applied);
    let replay = gql(&ctx, APPLY, variables).await;
    assert_no_errors(&replay);
    assert_eq!(replay["data"], applied["data"]);
    let links = file_links(&ctx, &fixture.title.id, &file).await;
    assert_eq!(links.len(), 2);
    assert!(links.contains(&(first.id.clone(), "primary".into())));
    assert!(links.contains(&(third.id.clone(), "additional".into())));
    assert!(links.iter().all(|(episode, _)| episode != &gap.id));
    assert_eq!(
        file_links(&ctx, &fixture.title.id, &incumbent).await,
        vec![(third.id.clone(), "primary".into())]
    );

    let batch = &applied["data"]["applyEpisodeFileSegments"]["batchId"];
    let undone = gql(&ctx, REVERT, json!({ "batchId": batch })).await;
    assert_no_errors(&undone);
    assert_eq!(
        undone["data"]["revertEpisodeFileSegments"]["rows"][0]["refusal"],
        serde_json::Value::Null
    );
    assert_eq!(
        file_links(&ctx, &fixture.title.id, &file).await,
        vec![(first.id.clone(), "primary".into())]
    );

    let body = gql(&ctx, PREVIEW, json!({ "rows": rows })).await;
    assert_no_errors(&body);
    let reapplied = gql(
        &ctx,
        APPLY,
        json!({
            "rows": rows,
            "fingerprint": body["data"]["previewEpisodeFileSegments"]["fingerprint"],
            "requestId": "segments-2"
        }),
    )
    .await;
    assert_no_errors(&reapplied);
    sqlx::query("DELETE FROM file_episode_map WHERE file_id = ? AND episode_id = ?")
        .bind(&file)
        .bind(&third.id)
        .execute(ctx.db.pool())
        .await
        .expect("simulate an operator editing the links");
    let refused = gql(
        &ctx,
        REVERT,
        json!({
            "batchId": reapplied["data"]["applyEpisodeFileSegments"]["batchId"]
        }),
    )
    .await;
    assert_no_errors(&refused);
    assert_eq!(
        refused["data"]["revertEpisodeFileSegments"]["rows"][0]["refusal"],
        "EPISODE_SEGMENTS_PREVIEW_STALE"
    );
}
