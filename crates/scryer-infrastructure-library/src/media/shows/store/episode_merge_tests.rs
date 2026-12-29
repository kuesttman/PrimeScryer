//! Merging doubled episode rows against the real schema, on both engines.

use scryer_application::{EpisodeMerge, EpisodeMergeUndoTarget, ShowRepository};
use scryer_infrastructure_sql::domain_event_payload::{
    decode_domain_event_payload, encode_domain_event_payload,
};

use super::{ShowStore, episode_merge};
use crate::media::catalog_sources::tests::{Harness, on_both_engines_with_catalog};
use crate::queries::sql_runtime::SqlArg;

const AT: &str = "'2026-01-01T00:00:00Z'";

on_both_engines_with_catalog!(
    files_end_on_the_kept_row_once,
    a_file_shared_by_both_rows_stays_primary,
    a_merge_turns_no_monitoring_on,
    a_merge_preserves_priority_and_rematch_clears_it,
    two_old_rows_fold_into_one,
    wanted_items_keep_their_decisions_and_progress,
    every_other_reference_follows,
    a_history_longer_than_one_page_follows,
    transcodes_follow_the_episode,
    offers_open_for_both_rows_keep_both_rows,
    an_unreadable_open_offer_stops_the_merge,
    a_second_merge_and_foreign_rows_change_nothing,
    only_rows_with_something_attached_are_in_use,
    growing_tables_are_reached_through_an_index,
    large_undo_groups_keep_apart_only_from_the_kept_row,
    pruning_drops_only_marks_for_missing_titles,
);

async fn a_merge_preserves_priority_and_rematch_clears_it(harness: &Harness) {
    use crate::media::titles::store::TitleStore;
    use scryer_application::TitleRepository;

    let catalog = Catalog::new(harness).await;
    catalog.episode("old", 1, 1, false).await;
    catalog.episode("kept", 2, 1, false).await;
    catalog
        .sql(&format!(
            "INSERT INTO ps_missing_priorities
             (scope_key, title_id, episode_id, updated_by, updated_at)
         VALUES ('episode:old', 'show', 'old', 'operator', {AT})"
        ))
        .await;
    let retired = catalog
        .store
        .merge_episodes(
            "show",
            &[EpisodeMerge {
                from: "old".into(),
                into: "kept".into(),
            }],
        )
        .await
        .unwrap();
    assert_eq!(retired, ["old"]);
    let marks = harness.rows(
        "SELECT scope_key, episode_id, updated_by FROM ps_missing_priorities WHERE title_id = 'show'",
        &[],
    ).await;
    assert_eq!(marks.len(), 1);
    assert_eq!(marks[0].text("scope_key").unwrap(), "episode:kept");
    assert_eq!(marks[0].text("episode_id").unwrap(), "kept");
    assert_eq!(marks[0].text("updated_by").unwrap(), "operator");

    // The title keeps its local ID even when the provider identity changes.
    TitleStore::new(harness.datastore.clone())
        .replace_match_state(
            "show",
            vec![scryer_domain::ExternalId::new("tvdb", "842")],
            vec![],
        )
        .await
        .unwrap();
    assert!(
        harness
            .rows(
                "SELECT scope_key FROM ps_missing_priorities WHERE title_id = 'show'",
                &[],
            )
            .await
            .is_empty()
    );
    assert_eq!(
        harness
            .rows("SELECT id FROM episodes WHERE id = 'kept'", &[])
            .await
            .len(),
        1
    );
}

struct Catalog<'a> {
    harness: &'a Harness,
    store: ShowStore,
}

impl<'a> Catalog<'a> {
    /// A series with a monitored season 1 and an unmonitored season 2.
    async fn new(harness: &'a Harness) -> Self {
        let catalog = Self {
            harness,
            store: ShowStore::new(harness.datastore.clone()),
        };
        catalog.title("show").await;
        catalog
            .sql(&format!(
                "INSERT INTO collections (id, title_id, collection_type, collection_index,
                                          monitored, created_at)
                 VALUES ('s1', 'show', 'season', '1', TRUE, {AT}),
                        ('s2', 'show', 'season', '2', FALSE, {AT})"
            ))
            .await;
        catalog
    }

    async fn sql(&self, sql: &str) {
        self.harness.exec(sql, vec![]).await;
    }

    async fn title(&self, id: &str) {
        self.sql(&format!(
            "INSERT INTO titles (id, name, name_normalized, facet, monitored, status, tags,
                                 external_ids, created_at, library_id, root_folder_id)
             VALUES ('{id}', 'Synthetic {id}', '{id}', 'anime', TRUE, 'active', '[]', '[]', {AT},
                     'library-synthetic', 'root-synthetic')"
        ))
        .await;
    }

    async fn episode(&self, id: &str, season: i32, number: i32, monitored: bool) {
        self.sql(&format!(
            "INSERT INTO episodes (id, title_id, collection_id, episode_type, season_number,
                                   episode_number, tmdb_id, monitored, created_at)
             VALUES ('{id}', 'show', 's{season}', 'standard', '{season}', '{number}', '12',
                     {monitored}, {AT})"
        ))
        .await;
    }

    async fn file(&self, id: &str, links: &[(&str, &str)]) {
        self.sql(&format!(
            "INSERT INTO media_files (id, title_id, file_path, size_bytes, scan_status, role,
                                      created_at)
             VALUES ('{id}', 'show', '/synthetic/{id}.mkv', 100, 'scanned', 'primary', {AT})"
        ))
        .await;
        for (episode, role) in links {
            self.sql(&format!(
                "INSERT INTO file_episode_map (file_id, episode_id, role)
                 VALUES ('{id}', '{episode}', '{role}')"
            ))
            .await;
        }
    }

    async fn wanted(&self, id: &str, episode: &str, status: &str) {
        self.sql(&format!(
            "INSERT INTO wanted_items (id, title_id, episode_id, media_type, status,
                                       created_at, updated_at)
             VALUES ('{id}', 'show', '{episode}', 'episode', '{status}', {AT}, {AT})"
        ))
        .await;
    }

    /// Returns the rows that went, in order.
    async fn merge(&self, pairs: &[(&str, &str)]) -> Vec<String> {
        let merges = pairs
            .iter()
            .map(|(from, into)| EpisodeMerge {
                from: from.to_string(),
                into: into.to_string(),
            })
            .collect::<Vec<_>>();
        let mut retired = self
            .store
            .merge_episodes("show", &merges)
            .await
            .expect("the merge commits");
        retired.sort();
        retired
    }

    async fn source(&self) {
        self.sql(&format!(
            "INSERT INTO ps_catalog_sources (id, name, adapter, origin, created_at, updated_at)
             VALUES ('src', 'Synthetic', 'm3u', 'url', {AT}, {AT})"
        ))
        .await;
    }

    /// A download of offer `offer`, one letter, for the episodes `ids`.
    async fn offer(&self, id: &str, offer: &str, ids: &str, closed: bool) {
        let closed_at = if closed { AT } else { "NULL" };
        self.sql(&format!(
            "INSERT INTO ps_catalog_offer_downloads (download_id, source_id, snapshot_id,
                 offer_id, offer_key, offer_key_version, target_title_id, target_episode_ids,
                 target_scope_key, output_stem, requested_at, closed_at)
             VALUES ('{id}', 'src', 'snap', 'offer-{id}', '{}', 1, 'show', '{ids}', '{}',
                     'stem', {AT}, {closed_at})",
            offer.repeat(64),
            scope(ids),
        ))
        .await;
    }

    async fn offers(&self) -> Vec<String> {
        self.values(
            "SELECT download_id || ' ' || target_episode_ids || ' ' || target_scope_key AS v
               FROM ps_catalog_offer_downloads ORDER BY download_id",
        )
        .await
    }

    async fn transcode(&self, id: &str, file: &str, episode: &str, state: &str) {
        self.sql(&format!(
            "INSERT INTO transcode_jobs (id, media_file_id, title_id, episode_id, profile_id,
                 profile_revision, executor, state, run, failed_runs, confirmed_segments,
                 plan_json, ledger_json, source_path, source_size, queued_at, updated_at,
                 started_by)
             VALUES ('{id}', '{file}', 'show', '{episode}', 'profile', 1, 'synthetic', '{state}',
                     1, 0, 0, 'plan', 'ledger', '/synthetic/{file}.mkv', 100, {AT}, {AT}, 'user')"
        ))
        .await;
    }

    async fn decision(&self, episode: &str) {
        self.sql(&format!(
            "INSERT INTO ps_catalog_review_decisions (source_id, offer_key, key_version, decision,
                                                      target_title_id, target_episode_id,
                                                      offer_title, decided_by_user_id, decided_at)
             VALUES ('src', '{}', 1, 'accept', 'show', '{episode}', 'Offer', 'user', {AT})",
            "a".repeat(64)
        ))
        .await;
    }

    async fn report(&self, id: &str, episode: &str, status: &str) {
        self.sql(&format!(
            "INSERT INTO libraries (id, facet, name, slug, created_at, updated_at)
             VALUES ('library-synthetic', 'anime', 'Synthetic', 'synthetic', {AT}, {AT})
             ON CONFLICT (id) DO NOTHING"
        ))
        .await;
        self.sql(&format!(
            "INSERT INTO media_issues (id, library_id, title_id, media_file_id, file_path_snapshot,
                 file_version, content_scheme, size_bytes, sample_bytes, sample_blake3,
                 reporter_user_id, reason, remediation, status, affected_episode_ids_json,
                 execution_status, created_at, updated_at)
             VALUES ('{id}', 'library-synthetic', 'show', 'file-{id}', '/synthetic/file.mkv', '1',
                     'synthetic', 1, 1, 'digest', 'user', 'corrupted', 'mark_bad', '{status}',
                     '[\"{episode}\"]', 'none', {AT}, {AT})"
        ))
        .await;
    }

    async fn episode_ids(&self) -> Vec<String> {
        self.values("SELECT id AS v FROM episodes ORDER BY id")
            .await
    }

    /// `query` selects one text column `v`.
    async fn values(&self, query: &str) -> Vec<String> {
        self.harness
            .rows(query, &[])
            .await
            .iter()
            .map(|row| {
                row.opt_text("v")
                    .expect("a text column")
                    .unwrap_or_default()
            })
            .collect()
    }

    async fn links(&self) -> Vec<String> {
        self.values(
            "SELECT file_id || ' ' || episode_id || ' ' || role AS v FROM file_episode_map
              ORDER BY file_id, episode_id",
        )
        .await
    }

    async fn monitored(&self) -> Vec<String> {
        self.values(
            "SELECT id AS v FROM episodes WHERE monitored
             UNION ALL SELECT id AS v FROM collections WHERE monitored
              ORDER BY v",
        )
        .await
    }
}

fn scope(ids: &str) -> String {
    blake3::hash(ids.as_bytes()).to_hex().to_string()
}

async fn pruning_drops_only_marks_for_missing_titles(harness: &Harness) {
    let catalog = Catalog::new(harness).await;
    catalog
        .sql(
            "WITH RECURSIVE marks(n) AS (
             SELECT 1 UNION ALL SELECT n + 1 FROM marks WHERE n < 401
         )
         INSERT INTO ps_episode_merge_kept_apart (title_id, first_episode_id, second_episode_id)
         SELECT 'gone', 'a', 'b' || CAST(n AS TEXT) FROM marks",
        )
        .await;
    catalog.sql(
        "INSERT INTO ps_episode_merge_kept_apart (title_id, first_episode_id, second_episode_id)
         VALUES ('show', 'a', 'b')",
    ).await;

    let cutoff = chrono::Utc::now();
    for _ in 0..2 {
        catalog.store.prune_episode_merges(cutoff).await.unwrap();
        assert_eq!(
            catalog
                .values("SELECT title_id AS v FROM ps_episode_merge_kept_apart")
                .await,
            ["show"]
        );
    }
}

async fn large_undo_groups_keep_apart_only_from_the_kept_row(harness: &Harness) {
    let catalog = Catalog::new(harness).await;
    catalog.episode("kept", 1, 1, false).await;
    let old = (1..=17)
        .map(|number| format!("old-{number}"))
        .collect::<Vec<_>>();
    for (number, id) in (1..).zip(&old) {
        catalog.episode(id, 2, number, false).await;
    }
    let pairs = old
        .iter()
        .map(|id| (id.as_str(), "kept"))
        .collect::<Vec<_>>();
    assert_eq!(catalog.merge(&pairs).await.len(), old.len());
    let history = catalog
        .store
        .list_episode_merges("show", 17, 0, Default::default())
        .await
        .unwrap();
    assert_eq!(
        catalog
            .store
            .undo_episode_merge(
                "show",
                EpisodeMergeUndoTarget::Run(history[0].run_id.clone())
            )
            .await
            .unwrap(),
        old.len()
    );
    let mut expected = old
        .iter()
        .map(|id| format!("kept {id}"))
        .collect::<Vec<_>>();
    expected.sort_unstable();
    assert_eq!(
        catalog
            .values(
                "SELECT first_episode_id || ' ' || second_episode_id AS v
             FROM ps_episode_merge_kept_apart WHERE title_id = 'show' ORDER BY v"
            )
            .await,
        expected
    );
}

async fn files_end_on_the_kept_row_once(harness: &Harness) {
    let catalog = Catalog::new(harness).await;
    for number in 1..=3 {
        catalog
            .episode(&format!("live{number}"), 1, number, false)
            .await;
        catalog
            .episode(&format!("old{number}"), 2, number, false)
            .await;
    }
    catalog.file("only-old", &[("old1", "primary")]).await;
    catalog.file("only-live", &[("live2", "primary")]).await;
    catalog.file("both-old", &[("old3", "primary")]).await;
    catalog.file("both-live", &[("live3", "primary")]).await;

    let pairs = [("old1", "live1"), ("old2", "live2"), ("old3", "live3")];
    assert_eq!(catalog.merge(&pairs).await, ["old1", "old2", "old3"]);
    assert_eq!(
        catalog.links().await,
        [
            "both-live live3 primary",
            "both-old live3 additional",
            "only-live live2 primary",
            "only-old live1 primary",
        ]
    );
    assert_eq!(catalog.episode_ids().await, ["live1", "live2", "live3"]);
    assert_eq!(
        catalog
            .values("SELECT file_path AS v FROM media_files ORDER BY id")
            .await
            .len(),
        4,
        "no file record goes"
    );
}

async fn a_file_shared_by_both_rows_stays_primary(harness: &Harness) {
    let catalog = Catalog::new(harness).await;
    catalog.episode("live", 1, 1, false).await;
    catalog.episode("old", 2, 1, false).await;
    catalog
        .file("shared", &[("old", "primary"), ("live", "additional")])
        .await;

    catalog.merge(&[("old", "live")]).await;
    assert_eq!(catalog.links().await, ["shared live primary"]);
}

/// Turning an episode or its season on starts a search the operator did not
/// ask for.
async fn a_merge_turns_no_monitoring_on(harness: &Harness) {
    let catalog = Catalog::new(harness).await;
    // The old rows' season is monitored, the live rows' is not.
    catalog.episode("old1", 1, 1, true).await;
    catalog.episode("live1", 2, 1, false).await;
    catalog.episode("old2", 1, 2, false).await;
    catalog.episode("live2", 2, 2, true).await;

    catalog.merge(&[("old1", "live1"), ("old2", "live2")]).await;
    assert_eq!(catalog.episode_ids().await, ["live1", "live2"]);
    assert_eq!(catalog.monitored().await, ["live2", "s1"]);
}

async fn two_old_rows_fold_into_one(harness: &Harness) {
    let catalog = Catalog::new(harness).await;
    catalog.episode("live", 1, 50, false).await;
    catalog.episode("old-a", 2, 1, true).await;
    catalog.episode("old-b", 2, 2, false).await;
    catalog.file("a", &[("old-a", "primary")]).await;
    catalog.file("b", &[("old-b", "primary")]).await;
    catalog
        .file("ab", &[("old-a", "additional"), ("old-b", "additional")])
        .await;
    catalog.wanted("wa", "old-a", "wanted").await;
    catalog.wanted("wb", "old-b", "completed").await;

    let pairs = [("old-a", "live"), ("old-b", "live")];
    assert_eq!(catalog.merge(&pairs).await, ["old-a", "old-b"]);
    assert_eq!(
        catalog.links().await,
        ["a live primary", "ab live additional", "b live additional"]
    );
    assert_eq!(
        catalog
            .values("SELECT id || ' ' || episode_id || ' ' || status AS v FROM wanted_items")
            .await,
        ["wa live completed"]
    );
    assert_eq!(catalog.monitored().await, ["s1"]);
}

async fn wanted_items_keep_their_decisions_and_progress(harness: &Harness) {
    let catalog = Catalog::new(harness).await;
    for number in 1..=3 {
        catalog
            .episode(&format!("live{number}"), 1, number, false)
            .await;
        catalog
            .episode(&format!("old{number}"), 2, number, false)
            .await;
    }
    catalog.wanted("w-old1", "old1", "grabbed").await;
    catalog.wanted("w-live1", "live1", "wanted").await;
    catalog.wanted("w-old2", "old2", "wanted").await;
    catalog.wanted("w-live2", "live2", "completed").await;
    catalog.wanted("w-old3", "old3", "paused").await;
    catalog
        .sql(
            "UPDATE wanted_items SET grabbed_release = 'Synthetic.Release', collection_id = 's2'
              WHERE id IN ('w-old1', 'w-old3')",
        )
        .await;
    for (id, item) in [("d1", "w-old1"), ("d2", "w-live1"), ("d3", "w-old3")] {
        catalog
            .sql(&format!(
                "INSERT INTO release_decisions (id, wanted_item_id, title_id, release_title,
                                                decision_code, candidate_score, created_at)
                 VALUES ('{id}', '{item}', 'show', 'Synthetic.Release', 'accepted', 1, {AT})"
            ))
            .await;
    }
    for (id, item, coverage) in [
        ("p1", "w-old1", "episode:old1"),
        ("p2", "w-live1", "episodes:live2,old1,old3"),
        ("p3", "w-old3", "collection:s2"),
    ] {
        catalog
            .sql(&format!(
                "INSERT INTO pending_releases (id, wanted_item_id, title_id, release_title,
                                               release_score, added_at, delay_until,
                                               last_observed_at, coverage_identity)
                 VALUES ('{id}', '{item}', 'show', 'Synthetic {id}', 1, {AT}, {AT}, {AT},
                         '{coverage}')"
            ))
            .await;
    }

    let pairs = [("old1", "live1"), ("old2", "live2"), ("old3", "live3")];
    assert_eq!(catalog.merge(&pairs).await, ["old1", "old2", "old3"]);
    assert_eq!(
        catalog
            .values(
                "SELECT id || ' ' || episode_id || ' ' || status || ' '
                        || COALESCE(grabbed_release, '-') || ' '
                        || COALESCE(collection_id, '-') AS v
                   FROM wanted_items ORDER BY id"
            )
            .await,
        [
            "w-live1 live1 grabbed Synthetic.Release -",
            "w-live2 live2 completed - -",
            "w-old3 live3 paused Synthetic.Release s1",
        ]
    );
    assert_eq!(
        catalog
            .values("SELECT id || ' ' || wanted_item_id AS v FROM release_decisions ORDER BY id")
            .await,
        ["d1 w-live1", "d2 w-live1", "d3 w-old3"]
    );
    assert_eq!(
        catalog
            .values(
                "SELECT id || ' ' || wanted_item_id || ' ' || coverage_identity AS v
                   FROM pending_releases ORDER BY id"
            )
            .await,
        [
            "p1 w-live1 episode:live1",
            "p2 w-live1 episodes:live1,live2,live3",
            "p3 w-old3 collection:s2",
        ]
    );
}

async fn every_other_reference_follows(harness: &Harness) {
    let catalog = Catalog::new(harness).await;
    catalog.episode("live", 1, 1, false).await;
    catalog.episode("old", 2, 1, false).await;
    catalog.file("file", &[("old", "primary")]).await;
    for sql in [
        "INSERT INTO downloads (id, origin, created_at) VALUES ('dl', 'scryer_submission', AT)",
        "INSERT INTO download_submissions (id, title_id, facet, download_client_id,
                                           download_client_type, submitted_at, episode_id)
         VALUES ('dl', 'show', 'anime', 'client', 'synthetic', AT, 'old')",
        "INSERT INTO download_submission_episode_links (download_id, episode_id)
         VALUES ('dl', 'old'), ('dl', 'live')",
        "INSERT INTO download_import_artifacts (id, source_system, source_ref,
                                                normalized_file_name, media_kind, title_id,
                                                episode_id, result, created_at)
         VALUES ('art', 'synthetic', 'ref', 'file', 'episode', 'show', 'old', 'imported', AT)",
        "INSERT INTO workflow_operations (id, operation_type, status, title_id, episode_id,
                                          created_at, updated_at)
         VALUES ('op', 'import', 'completed', 'show', 'old', AT, AT)",
        "INSERT INTO subtitle_downloads (id, media_file_id, title_id, episode_id, language,
                                         provider, file_path, downloaded_at)
         VALUES ('sub', 'file', 'show', 'old', 'pt', 'synthetic', '/synthetic/file.srt', AT)",
        "INSERT INTO episode_external_ids (id, title_id, episode_id, source, external_id,
                                           provenance, created_at, updated_at)
         VALUES ('x1', 'show', 'old', 'mal', '1', 'synthetic', AT, AT),
                ('x2', 'show', 'live', 'mal', '1', 'synthetic', AT, AT),
                ('x3', 'show', 'old', 'mal', '2', 'synthetic', AT, AT)",
        "INSERT INTO lifecycle_rule_exclusions (id, title_id, subject_kind, subject_id, created_at)
         VALUES ('keep', 'show', 'episode', 'old', AT)",
        "INSERT INTO arr_compat_ids (kind, scryer_id) VALUES ('episode', 'old')",
        "INSERT INTO media_server_connections (id, provider, display_name, base_url, created_at,
                                               updated_at)
         VALUES ('ms1', 'jellyfin', 'One', 'http://synthetic.invalid', AT, AT),
                ('ms2', 'jellyfin', 'Two', 'http://synthetic.invalid', AT, AT)",
        "INSERT INTO media_server_playback_items (connection_id, entity_kind, entity_id,
                                                  provider_item_id, last_seen_at)
         VALUES ('ms1', 'episode', 'old', 'i1', AT), ('ms2', 'episode', 'old', 'i2', AT),
                ('ms2', 'episode', 'live', 'i3', AT)",
        "INSERT INTO media_server_audience_plays (connection_id, external_account_id,
                                                  provider_item_id, kind, scryer_title_id,
                                                  scryer_episode_id)
         VALUES ('ms1', 'viewer', 'i1', 'episode', 'show', 'old')",
    ] {
        catalog.sql(&sql.replace("AT", AT)).await;
    }
    catalog.source().await;
    catalog.decision("old").await;
    catalog.report("r1", "old", "pending").await;
    let payload = serde_json::json!({
        "type": "media_file_reassigned",
        "data": { "episode_ids": ["old", "live"], "previous_episode_ids": ["old"] }
    });
    harness
        .exec(
            "INSERT INTO domain_events (event_id, occurred_at, title_id, schema_version,
                                        stream_kind, stream_id, event_type, payload_json)
             VALUES ('ev', '2026-01-01T00:00:00Z', 'show', 1, 'title', 'show',
                     'media_file_reassigned', {})",
            vec![SqlArg::OptBytes(Some(
                encode_domain_event_payload(&payload).expect("the payload encodes"),
            ))],
        )
        .await;

    catalog.merge(&[("old", "live")]).await;

    for (table, column, rows) in [
        ("download_submissions", "episode_id", 1),
        ("download_submission_episode_links", "episode_id", 1),
        ("download_import_artifacts", "episode_id", 1),
        ("workflow_operations", "episode_id", 1),
        ("subtitle_downloads", "episode_id", 1),
        ("episode_external_ids", "episode_id", 2),
        ("lifecycle_rule_exclusions", "subject_id", 1),
        ("arr_compat_ids", "scryer_id", 1),
        ("media_server_audience_plays", "scryer_episode_id", 1),
        ("ps_catalog_review_decisions", "target_episode_id", 1),
    ] {
        assert_eq!(
            catalog
                .values(&format!("SELECT {column} AS v FROM {table}"))
                .await,
            vec!["live"; rows],
            "{table}"
        );
    }
    assert_eq!(
        catalog
            .values(
                "SELECT provider_item_id || ' ' || entity_id AS v
                   FROM media_server_playback_items ORDER BY provider_item_id"
            )
            .await,
        ["i1 live", "i2 old", "i3 live"],
        "a server item the kept row already has is not overwritten"
    );
    assert_eq!(
        catalog
            .values("SELECT affected_episode_ids_json AS v FROM media_issues")
            .await,
        [r#"["live"]"#]
    );
    let event = harness
        .rows(
            "SELECT payload_json FROM domain_events WHERE event_id = 'ev'",
            &[],
        )
        .await;
    let stored = event[0]
        .opt_bytes("payload_json")
        .expect("a payload column")
        .expect("a payload");
    let data = &decode_domain_event_payload(&stored).expect("the payload decodes")["data"];
    assert_eq!(data["episode_ids"], serde_json::json!(["live"]));
    assert_eq!(data["previous_episode_ids"], serde_json::json!(["live"]));
}

async fn a_history_longer_than_one_page_follows(harness: &Harness) {
    let catalog = Catalog::new(harness).await;
    catalog.episode("live", 1, 1, false).await;
    catalog.episode("old", 2, 1, false).await;
    let payload = encode_domain_event_payload(&serde_json::json!({
        "type": "media_file_reassigned",
        "data": { "episode_ids": ["old"] }
    }))
    .expect("the payload encodes");
    let events = 1_001;
    let rows = (0..events)
        .map(|n| {
            format!(
                "('ev-{n}', '2026-01-01T00:00:00Z', 'show', 1, 'title', 'show',
                  'media_file_reassigned', {{}})"
            )
        })
        .collect::<Vec<_>>();
    harness
        .exec(
            &format!(
                "INSERT INTO domain_events (event_id, occurred_at, title_id, schema_version,
                                            stream_kind, stream_id, event_type, payload_json)
                 VALUES {}",
                rows.join(", ")
            ),
            vec![SqlArg::OptBytes(Some(payload)); events],
        )
        .await;

    catalog.merge(&[("old", "live")]).await;
    let stored = harness
        .rows("SELECT payload_json FROM domain_events", &[])
        .await;
    assert_eq!(stored.len(), events);
    for row in &stored {
        let payload = row
            .opt_bytes("payload_json")
            .expect("a payload column")
            .expect("a payload");
        assert_eq!(
            decode_domain_event_payload(&payload).expect("the payload decodes")["data"]["episode_ids"],
            serde_json::json!(["live"])
        );
    }
}

async fn transcodes_follow_the_episode(harness: &Harness) {
    let catalog = Catalog::new(harness).await;
    catalog.episode("live", 1, 1, false).await;
    catalog.episode("old", 2, 1, false).await;
    catalog.file("open", &[("old", "primary")]).await;
    catalog.file("ended", &[("old", "additional")]).await;
    catalog.transcode("t1", "open", "old", "running").await;
    catalog.transcode("t2", "ended", "old", "completed").await;
    catalog.transcode("t3", "gone", "old", "completed").await;
    catalog.transcode("t4", "loose", "old", "queued").await;

    catalog.merge(&[("old", "live")]).await;
    assert_eq!(
        catalog
            .values("SELECT id || ' ' || episode_id AS v FROM transcode_jobs ORDER BY id")
            .await,
        ["t1 live", "t2 live", "t3 old", "t4 live"],
        "an ended transcode without its file is only history"
    );
}

/// Offer `a` is being downloaded for the live row and for an old one: which
/// episode it is stays the operator's call, and neither download may be left
/// naming a row that is gone.
async fn offers_open_for_both_rows_keep_both_rows(harness: &Harness) {
    let catalog = Catalog::new(harness).await;
    catalog.episode("live", 1, 1, false).await;
    catalog.episode("old", 2, 1, false).await;
    catalog.episode("live2", 1, 2, false).await;
    catalog.episode("old2", 2, 2, false).await;
    catalog.file("file", &[("old", "primary")]).await;
    catalog.source().await;
    let (live, old, old2) = (r#"["live"]"#, r#"["old"]"#, r#"["old2"]"#);
    catalog.offer("d1", "a", live, false).await;
    catalog.offer("d2", "a", old, false).await;
    catalog.offer("d3", "b", old, false).await;
    catalog.offer("d4", "b", old2, false).await;
    // These are started jobs, so only offer collisions should hold the merge.
    catalog
        .sql(&format!(
            "INSERT INTO downloads (id, origin, created_at)
         VALUES ('d2', 'scryer_submission', {AT}), ('d3', 'scryer_submission', {AT}),
                ('d4', 'scryer_submission', {AT})"
        ))
        .await;
    catalog
        .sql(
            "INSERT INTO download_submissions (id, title_id, facet, download_client_id,
                                           download_client_type, download_client_item_id)
         VALUES ('d2', 'show', 'anime', 'client', 'synthetic', 'job-2'),
                ('d3', 'show', 'anime', 'client', 'synthetic', 'job-3'),
                ('d4', 'show', 'anime', 'client', 'synthetic', 'job-4')",
        )
        .await;
    let before = catalog.offers().await;

    let pairs = [("old", "live"), ("old2", "live2")];
    assert_eq!(catalog.merge(&pairs).await, ["old2"]);
    assert_eq!(catalog.episode_ids().await, ["live", "live2", "old"]);
    assert_eq!(catalog.links().await, ["file old primary"]);
    let live2 = r#"["live2"]"#;
    let mut expected = before;
    expected[3] = format!("d4 {live2} {}", scope(live2));
    assert_eq!(catalog.offers().await, expected);

    // Once one of the two is over, the rows merge.
    catalog
        .sql(&format!(
            "UPDATE ps_catalog_offer_downloads SET closed_at = {AT} WHERE download_id = 'd1'"
        ))
        .await;
    assert_eq!(catalog.merge(&pairs).await, ["old"]);
    assert_eq!(
        catalog.offers().await[..3],
        ["d1", "d2", "d3"].map(|id| format!("{id} {live} {}", scope(live)))
    );
}

async fn an_unreadable_open_offer_stops_the_merge(harness: &Harness) {
    let catalog = Catalog::new(harness).await;
    catalog.episode("live", 1, 1, false).await;
    catalog.episode("old", 2, 1, false).await;
    catalog.file("file", &[("old", "primary")]).await;
    catalog.source().await;
    catalog.offer("d1", "a", "not a list", false).await;
    let merge = [EpisodeMerge {
        from: "old".into(),
        into: "live".into(),
    }];

    assert!(catalog.store.merge_episodes("show", &merge).await.is_err());
    assert_eq!(catalog.episode_ids().await, ["live", "old"]);
    assert_eq!(catalog.links().await, ["file old primary"]);
}

async fn a_second_merge_and_foreign_rows_change_nothing(harness: &Harness) {
    let catalog = Catalog::new(harness).await;
    catalog.episode("live", 1, 1, false).await;
    catalog.episode("old", 2, 1, true).await;
    catalog.title("other").await;
    catalog
        .sql(&format!(
            "INSERT INTO episodes (id, title_id, episode_type, monitored, created_at)
             VALUES ('foreign', 'other', 'standard', TRUE, {AT})"
        ))
        .await;

    assert!(catalog.merge(&[("foreign", "live")]).await.is_empty());
    assert_eq!(catalog.merge(&[("old", "live")]).await, ["old"]);
    assert!(catalog.merge(&[("old", "live")]).await.is_empty());
    assert_eq!(catalog.episode_ids().await, ["foreign", "live"]);
    assert_eq!(catalog.monitored().await, ["foreign", "s1"]);
    let chain = [("live", "foreign"), ("foreign", "live")].map(|(from, into)| EpisodeMerge {
        from: from.into(),
        into: into.into(),
    });
    assert!(catalog.store.merge_episodes("show", &chain).await.is_err());
}

async fn only_rows_with_something_attached_are_in_use(harness: &Harness) {
    let catalog = Catalog::new(harness).await;
    let attached = [
        "completed",
        "decided",
        "excluded",
        "favorite",
        "filed",
        "grabbed",
        "imported",
        "marked",
        "offered",
        "paused",
        "played",
        "reported",
        "subtitled",
        "transcoded",
        "watched",
    ];
    let idle = ["idle", "retired", "withdrawn", "wished"];
    let ids = [&attached[..], &idle[..]]
        .concat()
        .iter()
        .map(|id| id.to_string())
        .collect::<Vec<_>>();
    for (number, id) in (1..).zip(&ids) {
        catalog.episode(id, 1, number, true).await;
    }
    catalog.file("file", &[("filed", "primary")]).await;
    for (id, episode, status) in [
        ("w1", "grabbed", "grabbed"),
        ("w2", "paused", "paused"),
        ("w3", "wished", "wanted"),
        ("w4", "completed", "completed"),
    ] {
        catalog.wanted(id, episode, status).await;
    }
    catalog
        .transcode("t1", "other", "transcoded", "queued")
        .await;
    catalog
        .transcode("t2", "another", "idle", "completed")
        .await;
    catalog.source().await;
    catalog.offer("d1", "a", r#"["offered"]"#, false).await;
    catalog.offer("d2", "b", r#"["withdrawn"]"#, true).await;
    for sql in [
        "INSERT INTO lifecycle_rule_exclusions (id, title_id, subject_kind, subject_id, created_at)
         VALUES ('keep', 'show', 'episode', 'excluded', AT)",
        "INSERT INTO lifecycle_rule_sets (id, name, created_at, updated_at)
         VALUES ('rules', 'Synthetic', AT, AT)",
        "INSERT INTO lifecycle_candidates (id, rule_set_id, revision_number, title_id,
                                           subject_kind, subject_id, state)
         VALUES ('c1', 'rules', 1, 'show', 'episode', 'marked', 'observing'),
                ('c2', 'rules', 1, 'show', 'episode', 'retired', 'canceled')",
        "INSERT INTO download_import_artifacts (id, source_system, source_ref,
                                                normalized_file_name, media_kind, title_id,
                                                episode_id, result, created_at)
         VALUES ('art', 'synthetic', 'ref', 'file', 'episode', 'show', 'imported', 'imported', AT)",
        "INSERT INTO media_server_connections (id, provider, display_name, base_url, created_at,
                                               updated_at)
         VALUES ('ms1', 'jellyfin', 'One', 'http://synthetic.invalid', AT, AT)",
        "INSERT INTO media_server_audience_plays (connection_id, external_account_id,
                                                  provider_item_id, kind, scryer_title_id,
                                                  scryer_episode_id)
         VALUES ('ms1', 'viewer', 'i1', 'episode', 'show', 'played')",
        "INSERT INTO media_server_audience_favorites (connection_id, external_account_id,
                                                      provider_item_id, kind, scryer_title_id,
                                                      scryer_episode_id)
         VALUES ('ms1', 'viewer', 'i2', 'episode', 'show', 'favorite')",
        "INSERT INTO media_server_user_media_signals (id, connection_id, provider,
                                                      external_user_id, provider_item_id, kind,
                                                      scryer_title_id, scryer_episode_id)
         VALUES ('s1', 'ms1', 'jellyfin', 'viewer', 'i3', 'episode', 'show', 'watched')",
        "INSERT INTO subtitle_downloads (id, media_file_id, title_id, episode_id, language,
                                         provider, file_path, downloaded_at)
         VALUES ('sub', 'file', 'show', 'subtitled', 'pt', 'synthetic', '/synthetic/file.srt', AT)",
    ] {
        catalog.sql(&sql.replace("AT", AT)).await;
    }
    catalog.decision("decided").await;
    catalog.report("r1", "reported", "pending").await;
    catalog.report("r2", "idle", "canceled").await;

    let in_use = catalog
        .store
        .list_episode_ids_in_use("show", &ids)
        .await
        .expect("the read runs");
    assert_eq!(in_use, attached);
    let of_another_title = catalog
        .store
        .list_episode_ids_in_use("other", &ids)
        .await
        .expect("the read runs");
    assert!(of_another_title.is_empty());
}

/// These tables grow with activity, and most have no index that starts with
/// the episode. SQLite must take the partial ones with bound parameters.
async fn growing_tables_are_reached_through_an_index(harness: &Harness) {
    let binds = |count: usize| vec![SqlArg::Text("x".into()); count];
    let decisions = "ps_idx_catalog_decision_episodes";
    let [open_transcodes, transcodes_of_files] = episode_merge::transcode_statements(2);
    for (sql, count, table, index) in [
        (
            episode_merge::plain_reference_sql(
                2,
                "ps_catalog_review_decisions",
                "target_episode_id",
                Some("target_title_id"),
            ),
            5,
            "ps_catalog_review_decisions",
            decisions,
        ),
        (
            episode_merge::open_offers_sql(harness.postgres_engine()),
            1,
            "ps_catalog_offer_downloads",
            "ps_idx_offer_downloads_open_title",
        ),
        (open_transcodes, 4, "transcode_jobs", "idx_transcode_jobs_"),
        (
            transcodes_of_files,
            4,
            "transcode_jobs",
            "idx_transcode_jobs_",
        ),
        (
            episode_merge::in_use_sql(2),
            3 + episode_merge::IN_USE_BY_TITLE.len(),
            "ps_catalog_review_decisions",
            decisions,
        ),
        (
            episode_merge::CLOSED_OFFERS.to_string(),
            1,
            "download_submissions",
            "",
        ),
    ] {
        let plan = harness.plan(&sql, binds(count)).await;
        assert!(
            plan.iter().any(|step| step.contains(index)),
            "{table} is reached through {index}: {plan:#?}"
        );
        assert!(
            !plan.iter().any(|step| {
                step.contains("Seq Scan")
                    || (step.starts_with("SCAN")
                        && step != "SCAN merged"
                        && !step.contains("CONSTANT ROW"))
            }),
            "a table is scanned for {table}: {plan:#?}"
        );
    }
}
