use super::*;
use scryer_application::missing_inventory::{Paging, TitleSelection, Window};
use scryer_infrastructure_datastore::{MigrationMode, SqliteServices, postgres, ps_migrations};
use serde_json::Value;
use sqlx::Row;

// Enough series and files for the planner to choose between starting from
// titles and aggregating the episodes in one pass.
const CATALOG: &str = "
    WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 8000)
    INSERT INTO titles (id, name, catalog_sort_key, catalog_name_tie_key, facet, library_id,
                        root_folder_id, monitored, status, created_at)
    SELECT 'series-' || i, 'Series ' || i, 'series ' || i, 'Series ' || i,
           CASE WHEN i % 2 = 0 THEN 'series' ELSE 'anime' END,
           CASE WHEN i % 2 = 0 THEN 'series_default_library' ELSE 'anime_default_library' END,
           CASE WHEN i % 2 = 0 THEN 'canonical_root_for_series_default_library'
                ELSE 'canonical_root_for_anime_default_library' END,
           FALSE, 'active', '2020-01-01'
    FROM n;
    INSERT INTO collections (id, title_id, collection_type, collection_index, monitored, created_at)
    SELECT 'season-' || id, id, 'season', '1', FALSE, '2020-01-01' FROM titles;
    INSERT INTO episodes (id, title_id, collection_id, episode_type, episode_number,
                          air_date, monitored, created_at)
    SELECT c.id || '-' || n.i, c.title_id, c.id, 'standard', CAST(n.i AS TEXT),
           '2020-01-01', FALSE, '2020-01-01'
    FROM collections c CROSS JOIN (
        SELECT 1 AS i UNION ALL SELECT 2 UNION ALL SELECT 3 UNION ALL SELECT 4
        UNION ALL SELECT 5 UNION ALL SELECT 6 UNION ALL SELECT 7 UNION ALL SELECT 8
    ) n;
    INSERT INTO media_files (id, title_id, file_path, size_bytes, role, scan_status, created_at)
    SELECT 'file-' || e.id, e.title_id, '/synthetic/' || e.id || '.mkv', 1,
           'primary', 'imported', '2020-01-01'
    FROM episodes e WHERE e.episode_number IN ('1', '2', '3', '4');
    INSERT INTO file_episode_map (file_id, episode_id)
    SELECT m.id, substr(m.id, 6) FROM media_files m;
    ANALYZE titles;
    ANALYZE collections;
    ANALYZE episodes;
    ANALYZE media_files;
    ANALYZE file_episode_map;";

const EDITORIAL: &str = "
    INSERT INTO ps_missing_priorities (scope_key, title_id, episode_id, updated_by, updated_at)
    SELECT 'episode:' || id, title_id, id, 'operator', '2020-01-01T00:00:00.000Z'
    FROM episodes WHERE episode_number = '8';
    INSERT INTO titles (id, name, catalog_sort_key, catalog_name_tie_key, facet, library_id,
                        root_folder_id, monitored, status, created_at)
    VALUES ('review-plan', 'Test Movie', 'test movie', 'Test Movie', 'movie',
            'movie_default_library', 'canonical_root_for_movie_default_library',
            FALSE, 'active', '2020-01-01');
    INSERT INTO ps_missing_movie_file_reviews
        (title_id, file_id, size_bytes, reason, recorded_by, recorded_at)
    SELECT 'review-plan', id, 1, 'CAM_REJECTED', 'operator', '2020-01-01T00:00:00.000Z'
    FROM titles WHERE facet <> 'movie';
    ANALYZE ps_missing_priorities;
    ANALYZE ps_missing_movie_file_reviews;";

const LEGACY_TAGS: &str = "
    INSERT INTO ps_file_tag_assignments (file_id, tag_id, rule_id, assigned_at)
    SELECT id, CASE WHEN id = 'file-season-series-8000-1' THEN 'system:legacy_container'
                    WHEN id = 'file-season-series-8000-2' THEN 'system:unsupported_video_codec'
                    WHEN id = 'file-season-series-8000-3' THEN 'system:unsupported_audio_codec'
                    ELSE 'system:low_quality' END, '', '2020-01-01T00:00:00.000Z'
    FROM media_files;
    ANALYZE ps_file_tag_assignments;";

// Few files keep a tag this page reads; the rest carry one it must not walk.
const FEW_TAGS: &str = "
    INSERT INTO ps_file_tag_definitions (id, code, name, color, symbol, created_by)
    VALUES ('plan-other', 'PLAN_OTHER', 'Other', 'gray', 'tag', 'operator');
    UPDATE ps_file_tag_assignments SET tag_id = 'plan-other'
    WHERE file_id NOT LIKE 'file-season-series-80%';
    ANALYZE ps_file_tag_assignments;";

// Each upgrade tag is sparse. Without a reason filter all 32,000 tags qualify.
async fn improvement_plans(
    db: &StoreDatastore,
    explain: &str,
    many_tags: bool,
) -> [Vec<SqlRow>; 4] {
    use scryer_application::missing_inventory::{ImprovementQuery, ImprovementReason};

    let mut query = ImprovementQuery {
        library_ids: &["series_default_library".into()],
        filter: &Filter {
            facets: vec![MediaFacet::Series],
            ..Default::default()
        },
        medium_profiles: &[],
        accepted_formats: &[],
        reason: Some(ImprovementReason::LegacyContainer),
    };
    let mut page = Window::new((), Paging::default()).unwrap();
    let (sql, args) = improvements::statement(db, &query, Some(&page), true, false);
    let sparse = SqlRuntime::fetch_all(db.read_exec(), &format!("{explain} {sql}"), &args)
        .await
        .unwrap();

    query.reason = Some(ImprovementReason::UnsupportedVideoCodec);
    let (sql, args) = improvements::statement(db, &query, Some(&page), true, false);
    let video = SqlRuntime::fetch_all(db.read_exec(), &format!("{explain} {sql}"), &args)
        .await
        .unwrap();
    query.reason = Some(ImprovementReason::UnsupportedAudioCodec);
    let (sql, args) = improvements::statement(db, &query, Some(&page), true, false);
    let audio = SqlRuntime::fetch_all(db.read_exec(), &format!("{explain} {sql}"), &args)
        .await
        .unwrap();
    query.reason = None;
    page.after = Some(TitleKey {
        high_priority: false,
        id: "series-4000".into(),
        library_id: "series_default_library".into(),
        sort_key: "series 4000".into(),
        tie_key: "Series 4000".into(),
        year: None,
    });
    let (sql, args) = improvements::statement(db, &query, Some(&page), true, many_tags);
    let dense = SqlRuntime::fetch_all(db.read_exec(), &format!("{explain} {sql}"), &args)
        .await
        .unwrap();
    [sparse, video, audio, dense]
}

const ONE_PRIORITY: &str = "
    UPDATE titles SET catalog_sort_key = 'zzzz last title' WHERE id = 'series-8000';
    INSERT INTO ps_missing_priorities (scope_key, title_id, episode_id, updated_by, updated_at)
    VALUES ('episode:season-series-8000-8', 'series-8000', 'season-series-8000-8',
            'operator', '2020-01-01T00:00:00.000Z');
    ANALYZE titles;
    ANALYZE ps_missing_priorities;";

async fn sparse_high_band_plans(datastore: &StoreDatastore, explain: &str) -> Vec<Vec<SqlRow>> {
    let predicates = InventorySql::new(datastore);
    let filter = Filter {
        facets: vec![MediaFacet::Series],
        ..Filter::default()
    };
    let mut plans = Vec::new();
    for after in [
        None,
        Some(TitleKey {
            high_priority: true,
            id: "series-10".into(),
            library_id: "series_default_library".into(),
            sort_key: "series 10".into(),
            tie_key: "Series 10".into(),
            year: None,
        }),
    ] {
        let mut window = Window::new(
            (),
            Paging {
                first: Some(1),
                after: None,
            },
        )
        .unwrap();
        window.after = after;
        let query = TitleQuery {
            library_ids: &["series_default_library".into()],
            filter: &filter,
            window: &window,
            selection: TitleSelection::default(),
        };
        let (sql, args) =
            ordered_title_page_sql(datastore, &query, &predicates, true, "", Some(true));
        let page = SqlRuntime::fetch_all(datastore.read_exec(), &sql, &args)
            .await
            .unwrap();
        assert_eq!(page.len(), 1);
        assert_eq!(page[0].text("id").unwrap(), "series-8000");
        plans.push(
            SqlRuntime::fetch_all(datastore.read_exec(), &format!("{explain} {sql}"), &args)
                .await
                .unwrap(),
        );
    }
    plans
}

async fn editorial_plans(datastore: &StoreDatastore, explain: &str) -> [Vec<SqlRow>; 2] {
    use scryer_application::missing_inventory::MovieFileReviewKey;

    let mut episode_window = Window::new(
        (),
        Paging {
            first: Some(1),
            after: None,
        },
    )
    .unwrap();
    episode_window.after = Some(EpisodeKey {
        high_priority: false,
        number: Some(5.0),
        id: "season-series-4000-5".into(),
    });
    let query = DetailQuery {
        library_id: "series_default_library",
        title_id: "series-4000",
        filter: &Filter {
            facets: vec![MediaFacet::Series],
            ..Default::default()
        },
        window: &episode_window,
    };
    let (episode_sql, episode_args) = episodes_sql(datastore, &query, "season-series-4000");
    let mut review_window = Window::new(
        (),
        Paging {
            first: Some(1),
            after: None,
        },
    )
    .unwrap();
    review_window.after = Some(MovieFileReviewKey {
        recorded_at: "2020-01-01T00:00:00.000Z".parse().unwrap(),
        file_id: "series-4000".into(),
    });
    let (review_sql, review_args) = editorial::review_page_sql(
        datastore,
        "movie_default_library",
        "review-plan",
        &review_window,
    )
    .unwrap();
    let episodes = SqlRuntime::fetch_all(
        datastore.read_exec(),
        &format!("{explain} {episode_sql}"),
        &episode_args,
    )
    .await
    .unwrap();
    let reviews = SqlRuntime::fetch_all(
        datastore.read_exec(),
        &format!("{explain} {review_sql}"),
        &review_args,
    )
    .await
    .unwrap();
    [episodes, reviews]
}

const EDITORIAL_INDEXES: [&str; 2] = [
    "idx_episodes_collection",
    "ps_idx_missing_movie_file_reviews_recent",
];

const REVIEW_FILE_INDEX: &str = "ps_idx_missing_movie_file_reviews_file";

async fn review_move_plan(datastore: &StoreDatastore, explain: &str) -> Vec<SqlRow> {
    let sql = editorial::DELETE_REASSIGNED_REVIEWS_SQL;
    SqlRuntime::fetch_all(
        datastore.read_exec(),
        &format!("{explain} {sql}"),
        &[
            SqlArg::Text("series-4000".into()),
            SqlArg::Text("destination".into()),
        ],
    )
    .await
    .unwrap()
}

async fn plans(datastore: &StoreDatastore, explain: &str) -> (Vec<SqlRow>, Vec<SqlRow>) {
    let filter = Filter {
        facets: vec![MediaFacet::Series],
        ..Filter::default()
    };
    let window = Window::new(
        (),
        Paging {
            first: Some(1),
            after: None,
        },
    )
    .unwrap();
    let query = TitleQuery {
        library_ids: &["series_default_library".into()],
        filter: &filter,
        window: &window,
        selection: TitleSelection {
            page: true,
            counts: true,
            ..Default::default()
        },
    };
    let predicates = InventorySql::new(datastore);
    let (page, args) = title_page_sql(datastore, &query, &predicates);
    let page = SqlRuntime::fetch_all(datastore.read_exec(), &format!("{explain} {page}"), &args)
        .await
        .unwrap();

    let totals_filter = Filter {
        facets: vec![MediaFacet::Anime, MediaFacet::Series],
        ..Filter::default()
    };
    let totals_query = TitleQuery {
        library_ids: &[
            "anime_default_library".into(),
            "series_default_library".into(),
        ],
        filter: &totals_filter,
        ..query
    };
    let (totals, args) = totals_sql(datastore, &totals_query, &predicates);
    let totals =
        SqlRuntime::fetch_all(datastore.read_exec(), &format!("{explain} {totals}"), &args)
            .await
            .unwrap();
    (page, totals)
}

async fn export_plans(datastore: &StoreDatastore, explain: &str) -> Vec<Vec<SqlRow>> {
    let mut plans = Vec::new();
    for (sql, args) in export::cursor_queries(datastore) {
        plans.push(
            SqlRuntime::fetch_all(datastore.read_exec(), &format!("{explain} {sql}"), &args)
                .await
                .unwrap(),
        );
    }
    plans
}

const EXPORT_INDEXES: [&str; 3] = [
    "idx_titles_catalog_order_asc",
    "idx_collections_title",
    "idx_episodes_collection",
];

#[tokio::test]
async fn missing_inventory_sqlite_query_plans() {
    let services = SqliteServices::new(":memory:").await.unwrap();
    sqlx::raw_sql(CATALOG)
        .execute(services.pool())
        .await
        .unwrap();
    sqlx::raw_sql(ONE_PRIORITY)
        .execute(services.pool())
        .await
        .unwrap();
    for plan in sparse_high_band_plans(&services.datastore(), "EXPLAIN QUERY PLAN").await {
        let details: Vec<_> = plan.iter().map(|row| row.text("detail").unwrap()).collect();
        assert!(
            details
                .iter()
                .any(|line| line.starts_with("SEARCH t ") && line.contains("(id=?)")),
            "{details:?}"
        );
        assert!(
            !details.iter().any(|line| line.starts_with("SCAN t ")
                || line.contains("idx_titles_library_catalog_order_asc")),
            "{details:?}"
        );
    }
    sqlx::query("DELETE FROM ps_missing_priorities")
        .execute(services.pool())
        .await
        .unwrap();
    sqlx::raw_sql(EDITORIAL)
        .execute(services.pool())
        .await
        .unwrap();
    let (page, totals) = plans(&services.datastore(), "EXPLAIN QUERY PLAN").await;
    let details = |rows: &[SqlRow]| {
        rows.iter()
            .map(|row| row.text("detail").unwrap())
            .collect::<Vec<_>>()
    };
    sqlx::raw_sql(LEGACY_TAGS)
        .execute(services.pool())
        .await
        .unwrap();
    let [sparse, video, audio, dense] =
        improvement_plans(&services.datastore(), "EXPLAIN QUERY PLAN", true).await;
    sqlx::raw_sql(FEW_TAGS)
        .execute(services.pool())
        .await
        .unwrap();
    let [_, _, _, few] =
        improvement_plans(&services.datastore(), "EXPLAIN QUERY PLAN", false).await;
    let sparse = [sparse, video, audio].map(|rows| details(&rows));
    for plan in &sparse {
        for index in [
            "ps_idx_file_tag_assignments_tag_file",
            "idx_file_episode_map_episode",
        ] {
            assert!(
                plan.iter()
                    .any(|line| line.starts_with("SEARCH ") && line.contains(index)),
                "{plan:?}"
            );
        }
    }
    let dense = details(&dense);
    assert!(
        dense.iter().any(|line| line.starts_with("SEARCH t ")
            && line.contains("idx_titles_library_catalog_order_asc")),
        "{dense:?}"
    );
    for plan in sparse.into_iter().chain([dense, details(&few)]) {
        assert!(
            plan.iter().any(|line| line.starts_with("SEARCH other_tag ")
                && line.contains("file_id=?")
                && line.contains("tag_id=?")),
            "{plan:?}"
        );
        assert!(
            !plan.iter().any(|line| {
                line.starts_with("SCAN ")
                    && matches!(
                        line.split_whitespace().nth(1),
                        Some("mf" | "better" | "other_link" | "link" | "tag" | "e" | "other_tag")
                    )
            }),
            "{plan:?}"
        );
    }
    let review_move = details(&review_move_plan(&services.datastore(), "EXPLAIN QUERY PLAN").await);
    assert!(
        review_move.iter().any(|line| {
            line.starts_with("SEARCH ")
                && line.contains(REVIEW_FILE_INDEX)
                && line.contains("(file_id=?)")
        }),
        "expected file_id probe on {REVIEW_FILE_INDEX} in {review_move:?}"
    );
    assert!(
        !review_move
            .iter()
            .any(|line| line.starts_with("SCAN ps_missing_movie_file_reviews")),
        "{review_move:?}"
    );
    for (plan, index) in editorial_plans(&services.datastore(), "EXPLAIN QUERY PLAN")
        .await
        .iter()
        .zip(EDITORIAL_INDEXES)
    {
        let plan = details(plan);
        assert!(
            plan.iter()
                .any(|line| line.starts_with("SEARCH ") && line.contains(index)),
            "expected cursor probe on {index} in {plan:?}"
        );
        if index == EDITORIAL_INDEXES[1] {
            assert!(
                plan.iter()
                    .any(|line| { line.starts_with("SEARCH mf ") && line.contains("(id=?)") }),
                "expected live file probe by ID in {plan:?}"
            );
            assert!(
                plan.iter().any(|line| {
                    line.starts_with("SEARCH r ") && line.contains("(title_id=? AND file_id=?)")
                }),
                "expected movie review probe by title and file ID in {plan:?}"
            );
        }
    }
    let page = details(&page);
    let totals = details(&totals);
    assert!(
        page.iter()
            .any(|line| line.contains("idx_titles_library_catalog_order_asc")),
        "{page:?}"
    );
    assert!(
        totals
            .iter()
            .any(|line| line == "MATERIALIZE season_counts"),
        "{totals:?}"
    );
    assert_eq!(
        totals
            .iter()
            .filter(|line| {
                line.as_str() == "SCAN e"
                    || line.starts_with("SCAN e ")
                    || line.starts_with("SEARCH e ")
            })
            .count(),
        1,
        "{totals:?}"
    );
    assert!(
        totals
            .iter()
            .any(|line| line.starts_with("SEARCH covered ") && line.contains("LEFT-JOIN")),
        "{totals:?}"
    );
    assert!(
        !totals.iter().any(|line| line.starts_with("SCAN covered")),
        "{totals:?}"
    );
    for (plan, index) in export_plans(&services.datastore(), "EXPLAIN QUERY PLAN")
        .await
        .iter()
        .zip(EXPORT_INDEXES)
    {
        let plan = details(plan);
        assert!(
            plan.iter()
                .any(|line| line.starts_with("SEARCH ") && line.contains(index)),
            "expected cursor probe on {index} in {plan:?}"
        );
        assert!(
            !plan
                .iter()
                .any(|line| matches!(line.as_str(), "SCAN c" | "SCAN e")),
            "{plan:?}"
        );
    }
}

fn postgres_nodes(plan: &Value) -> Vec<&Value> {
    let mut nodes = vec![plan];
    if let Some(children) = plan["Plans"].as_array() {
        nodes.extend(children.iter().flat_map(postgres_nodes));
    }
    nodes
}

/// A page reads what it shows, never a whole growing table.
fn assert_no_catalog_scan(plan: &Value) {
    assert!(
        !postgres_nodes(plan).iter().any(|node| {
            node["Node Type"] == "Seq Scan"
                && matches!(
                    node["Relation Name"].as_str(),
                    Some(
                        "titles" | "collections" | "episodes" | "file_episode_map" | "media_files"
                    )
                )
        }),
        "{plan}"
    );
}

fn postgres_plan(rows: &[SqlRow]) -> Value {
    let SqlRow::Postgres(row) = &rows[0] else {
        panic!("expected PostgreSQL plan");
    };
    let result: Value = row.try_get("QUERY PLAN").unwrap();
    result[0]["Plan"].clone()
}

#[tokio::test]
async fn missing_inventory_postgres_query_plans() {
    let Ok(url) = std::env::var("SCRYER_TEST_POSTGRES_URL") else {
        eprintln!("skipped: SCRYER_TEST_POSTGRES_URL must name an isolated test database");
        return;
    };
    let admin = sqlx::PgPool::connect(&url).await.unwrap();
    let namespace = format!(
        "ps_missing_inventory_plan_{}",
        uuid::Uuid::new_v4().simple()
    );
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!("CREATE SCHEMA {namespace}")))
        .execute(&admin)
        .await
        .unwrap();
    let options: sqlx::postgres::PgConnectOptions = url.parse().unwrap();
    let pool = sqlx::postgres::PgPoolOptions::new()
        .connect_with(options.options([
            ("search_path", namespace.as_str()),
            ("statement_timeout", "120000"),
        ]))
        .await
        .unwrap();
    postgres::replay_source_catalog_for_fresh_install(&pool, None)
        .await
        .unwrap();
    ps_migrations::postgres::run_ps_migrations(&pool, MigrationMode::Apply)
        .await
        .unwrap();
    // A background vacuum would mark pages all-visible and change the plans
    // under the assertions, depending on how long the fixture takes to load.
    for table in [
        "titles",
        "collections",
        "episodes",
        "media_files",
        "file_episode_map",
        "ps_missing_priorities",
        "ps_missing_movie_file_reviews",
        "ps_file_tag_assignments",
    ] {
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "ALTER TABLE {table} SET (autovacuum_enabled = false)"
        )))
        .execute(&pool)
        .await
        .unwrap();
    }
    sqlx::raw_sql(CATALOG).execute(&pool).await.unwrap();
    sqlx::raw_sql(ONE_PRIORITY).execute(&pool).await.unwrap();
    let datastore = StoreDatastore::Postgres { pool: pool.clone() };
    let sparse =
        sparse_high_band_plans(&datastore, "EXPLAIN (ANALYZE, FORMAT JSON, TIMING OFF)").await;
    sqlx::query("DELETE FROM ps_missing_priorities")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::raw_sql(EDITORIAL).execute(&pool).await.unwrap();
    let (page, totals) = plans(&datastore, "EXPLAIN (ANALYZE, FORMAT JSON, TIMING OFF)").await;
    let exports = export_plans(&datastore, "EXPLAIN (ANALYZE, FORMAT JSON, TIMING OFF)").await;
    let editorial = editorial_plans(&datastore, "EXPLAIN (ANALYZE, FORMAT JSON, TIMING OFF)").await;
    let review_move = review_move_plan(&datastore, "EXPLAIN (FORMAT JSON)").await;
    sqlx::raw_sql(LEGACY_TAGS).execute(&pool).await.unwrap();
    let [legacy, video, audio, dense] =
        improvement_plans(&datastore, "EXPLAIN (FORMAT JSON)", true).await;
    // Vacuumed tables, as in production, make a full index-only scan cheaper.
    sqlx::query("VACUUM (ANALYZE) media_files, file_episode_map, ps_file_tag_assignments")
        .execute(&pool)
        .await
        .unwrap();
    let vacuumed = improvement_plans(&datastore, "EXPLAIN (FORMAT JSON)", true).await;
    sqlx::raw_sql(FEW_TAGS).execute(&pool).await.unwrap();
    let few = improvement_plans(&datastore, "EXPLAIN (FORMAT JSON)", false).await;
    pool.close().await;
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "DROP SCHEMA {namespace} CASCADE"
    )))
    .execute(&admin)
    .await
    .unwrap();

    let video = postgres_plan(&video);
    let audio = postgres_plan(&audio);
    let legacy = postgres_plan(&legacy);
    let dense = postgres_plan(&dense);
    for plan in [&legacy, &video, &audio] {
        assert!(
            postgres_nodes(plan)
                .iter()
                .any(|node| { node["Index Name"] == "ps_idx_file_tag_assignments_tag_file" }),
            "{plan}"
        );
    }
    let others: Vec<_> = vacuumed
        .iter()
        .chain(&few)
        .map(|rows| postgres_plan(rows))
        .collect();
    for plan in [&legacy, &video, &audio, &dense].into_iter().chain(&others) {
        assert_no_catalog_scan(plan);
        assert!(
            postgres_nodes(plan).iter().any(|node| {
                node["Alias"]
                    .as_str()
                    .is_some_and(|alias| alias.starts_with("other_tag"))
                    && node["Index Cond"]
                        .as_str()
                        .is_some_and(|condition| condition.contains("file_id"))
            }),
            "{plan}"
        );
        for node in postgres_nodes(plan) {
            assert!(
                node["Node Type"] != "Seq Scan"
                    || node["Relation Name"] != "ps_file_tag_assignments",
                "{plan}"
            );
            // A full index-only scan of the episode map is also a catalog walk.
            if node["Relation Name"] == "file_episode_map" {
                assert!(
                    node["Index Cond"].is_string() || node["Recheck Cond"].is_string(),
                    "{plan}"
                );
            }
        }
    }
    let review_move = postgres_plan(&review_move);
    let review_nodes = postgres_nodes(&review_move);
    assert!(
        review_nodes.iter().any(|node| {
            node["Index Name"] == REVIEW_FILE_INDEX
                && node["Index Cond"]
                    .as_str()
                    .is_some_and(|condition| condition.contains("file_id"))
        }),
        "expected file_id probe on {REVIEW_FILE_INDEX} in {review_move}"
    );
    assert!(
        !review_nodes.iter().any(|node| {
            node["Node Type"] == "Seq Scan"
                && node["Relation Name"] == "ps_missing_movie_file_reviews"
        }),
        "{review_move}"
    );
    for rows in sparse {
        let plan = postgres_plan(&rows);
        let nodes = postgres_nodes(&plan);
        assert!(
            nodes
                .iter()
                .any(|node| node["Relation Name"] == "ps_missing_priorities")
        );
        let title_nodes: Vec<_> = nodes
            .iter()
            .filter(|node| node["Relation Name"] == "titles")
            .collect();
        assert_eq!(title_nodes.len(), 1, "{plan}");
        let title = title_nodes[0];
        assert_eq!(title["Index Name"], "titles_pkey", "{plan}");
        assert_eq!(title["Actual Loops"], 1, "{plan}");
        assert_eq!(title["Actual Rows"].as_f64(), Some(1.0), "{plan}");
        assert_eq!(
            title["Rows Removed by Filter"].as_f64().unwrap_or(0.0),
            0.0,
            "{plan}"
        );
    }

    for (lines, index) in editorial.iter().zip(EDITORIAL_INDEXES) {
        let plan = postgres_plan(lines);
        assert!(
            postgres_nodes(&plan)
                .iter()
                .any(|node| node["Index Name"] == index),
            "expected cursor probe on {index} in {plan}"
        );
        assert_no_catalog_scan(&plan);
        if index == EDITORIAL_INDEXES[1] {
            let nodes = postgres_nodes(&plan);
            assert!(
                // Two indexes lead with the file ID; either one is a point probe.
                nodes.iter().any(|node| {
                    node["Relation Name"] == "media_files"
                        && node["Index Cond"]
                            .as_str()
                            .is_some_and(|condition| condition.starts_with("(id = "))
                }),
                "expected live file probe by ID in {plan}"
            );
            assert!(
                nodes.iter().any(|node| {
                    matches!(
                        node["Index Name"].as_str(),
                        Some("ps_missing_movie_file_reviews_pkey" | REVIEW_FILE_INDEX)
                    ) && node["Index Cond"]
                        .as_str()
                        .is_some_and(|condition| condition.contains("file_id"))
                }),
                "expected movie review probe by file ID in {plan}"
            );
        }
    }
    let page = postgres_plan(&page);
    assert!(
        postgres_nodes(&page)
            .iter()
            .any(|node| { node["Index Name"] == "idx_titles_library_catalog_order_asc" }),
        "{page}"
    );
    assert_no_catalog_scan(&page);
    let totals = postgres_plan(&totals);
    let nodes = postgres_nodes(&totals);
    assert!(
        nodes
            .iter()
            .any(|node| node["Subplan Name"] == "CTE season_counts"),
        "{totals}"
    );
    // PK probes and one-time scans are fine. Repeated scans of episodes
    // or an inner full scan on a growing relation are the regression.
    for node in nodes {
        let relation = node["Relation Name"].as_str();
        if relation == Some("episodes")
            || (matches!(
                relation,
                Some("file_episode_map" | "media_files" | "collections" | "titles")
            ) && node["Node Type"] == "Seq Scan")
            || node["CTE Name"] == "season_counts"
        {
            assert!(node["Actual Loops"].as_u64().unwrap() <= 1, "{totals}");
        }
    }
    for (plan, index) in exports.iter().zip(EXPORT_INDEXES) {
        let plan = postgres_plan(plan);
        let nodes = postgres_nodes(&plan);
        assert!(
            nodes.iter().any(|node| node["Index Name"] == index),
            "expected cursor probe on {index} in {plan}"
        );
        assert_no_catalog_scan(&plan);
    }
}
