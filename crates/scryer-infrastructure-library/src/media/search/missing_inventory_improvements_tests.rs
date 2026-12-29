use super::*;
use scryer_application::missing_inventory::{ImprovementSelection, Paging, Window};
use scryer_domain::ProfileSlot;
use scryer_infrastructure_datastore::{MigrationMode, SqliteServices, postgres, ps_migrations};
use serde_json::{Value, json};

#[path = "missing_inventory_improvements_reference.rs"]
mod reference;

const MOVIES: &str = "movie_default_library";
const SERIES: &str = "series_default_library";
const MOVIE_MEDIUM: &str = "q0000000000000001";
const SERIES_MEDIUM: &str = "q0000000000000002";

const FIXTURE: &str = "
    INSERT INTO titles (id, name, year, catalog_sort_key, catalog_name_tie_key, facet, library_id,
                        root_folder_id, monitored, status, created_at)
    VALUES
        ('film', 'Film', 2000, 'film', 'Film', 'movie', 'movie_default_library',
         'canonical_root_for_movie_default_library', FALSE, 'active', '2020-01-01'),
        ('no-file', 'Film', NULL, 'film', 'Film', 'movie', 'movie_default_library',
         'canonical_root_for_movie_default_library', FALSE, 'active', '2020-01-01'),
        ('show', 'Show', 2001, 'show', 'Show', 'series', 'series_default_library',
         'canonical_root_for_series_default_library', FALSE, 'active', '2020-01-01'),
        ('off', 'Show', NULL, 'show', 'Show', 'series', 'series_default_library',
         'canonical_root_for_series_default_library', FALSE, 'active', '2020-01-01');
    INSERT INTO collections (id, title_id, collection_type, collection_index, monitored, created_at)
    VALUES ('season', 'show', 'season', '1', FALSE, '2020-01-01'),
           ('off-season', 'off', 'season', '1', FALSE, '2020-01-01');
    INSERT INTO episodes (id, title_id, collection_id, episode_type, episode_number, monitored, created_at)
    VALUES ('e1', 'show', 'season', 'standard', '1', FALSE, '2020-01-01'),
           ('e2', 'show', 'season', 'standard', '2', FALSE, '2020-01-01'),
           ('e3', 'show', 'season', 'standard', '3', FALSE, '2020-01-01'),
           ('e4', 'show', 'season', 'standard', '4', FALSE, '2020-01-01'),
           ('off-1', 'off', 'off-season', 'standard', '1', FALSE, '2020-01-01');
    INSERT INTO library_quality_profile_slots
        (library_id, profile_slot, quality_profile_id, position, created_at, updated_at)
    VALUES ('movie_default_library', 'q0000000000000001', 'medium', 0, '2020-01-01', '2020-01-01'),
           ('series_default_library', 'q0000000000000002', 'medium', 0, '2020-01-01', '2020-01-01');
    INSERT INTO title_quality_profile_slots (title_id, profile_slot, enabled, created_at, updated_at)
    VALUES ('off', 'q0000000000000002', FALSE, '2020-01-01', '2020-01-01');
    INSERT INTO media_files
        (id, title_id, file_path, size_bytes, role, profile_slot, edition, created_at)
    VALUES
        ('cut', 'film', '/fixture/cut', 11, 'additional', 'q0000000000000001', NULL, '2020-01-01'),
        ('cam', 'film', '/fixture/cam', 12, 'additional', 'q0000000000000001', NULL, '2020-01-01'),
        ('stale-cam', 'film', '/fixture/changed', 14, 'additional', '', NULL, '2020-01-01'),
        ('pack', 'show', '/fixture/pack', 13, 'additional', '', NULL, '2020-01-01'),
        ('medium', 'show', '/fixture/medium', 9, 'additional', 'q0000000000000002', NULL, '2020-01-01'),
        ('special', 'show', '/fixture/special', 9, 'additional', '', 'Extended', '2020-01-01'),
        ('retired', 'show', '/fixture/.scryer-recycle/retired', 7, 'additional',
         'q0000000000000002', NULL, '2020-01-01'),
        ('off-copy', 'off', '/fixture/off-copy', 5, 'additional', '', NULL, '2020-01-01');
    INSERT INTO file_episode_map (file_id, episode_id, profile_slot)
    VALUES ('pack', 'e1', ''), ('pack', 'e2', ''), ('medium', 'e1', 'q0000000000000002'),
           ('special', 'e3', ''), ('retired', 'e4', 'q0000000000000002'),
           ('off-copy', 'off-1', '');
    INSERT INTO ps_file_tag_assignments (file_id, tag_id, rule_id, assigned_at) VALUES
        ('cut', 'system:low_quality', '', '2020-01-01T00:00:00.000Z'),
        ('cam', 'system:missing_medium', '', '2020-01-01T00:00:00.000Z'),
        ('pack', 'system:low_quality', '', '2020-01-01T00:00:00.000Z'),
        ('pack', 'system:missing_medium', '', '2020-01-01T00:00:00.000Z'),
        ('special', 'system:low_quality', '', '2020-01-01T00:00:00.000Z'),
        ('retired', 'system:low_quality', '', '2020-01-01T00:00:00.000Z'),
        ('retired', 'system:missing_medium', '', '2020-01-01T00:00:00.000Z'),
        ('off-copy', 'system:missing_medium', '', '2020-01-01T00:00:00.000Z');
    INSERT INTO ps_file_tag_assignments (file_id, tag_id, rule_id, measure, assigned_at)
    VALUES ('pack', 'system:low_quality', 'duplicate-rule', 'bitrate', '2020-01-01T00:00:00.000Z');
    INSERT INTO ps_missing_movie_file_reviews
        (title_id, file_id, size_bytes, reason, recorded_by, recorded_at)
    VALUES ('film', 'cut', 11, 'CUT_CONFIRMED', 'operator', '2020-01-01'),
           ('film', 'cam', 12, 'CAM_REJECTED', 'operator', '2020-01-01'),
           ('film', 'stale-cam', 13, 'CAM_REJECTED', 'operator', '2020-01-01');";

fn snapshot(item: Improvement) -> Value {
    json!([
        item.key,
        item.name,
        item.facet.as_str(),
        item.season_number,
        item.episode_number,
        item.episode_name,
        item.reasons,
        item.medium_present
    ])
}

async fn read(
    datastore: &StoreDatastore,
    query: &ImprovementQuery<'_>,
    band: Option<(PageBand<'_>, i64)>,
) -> (Vec<Value>, Option<i64>) {
    let is_page = band.is_some();
    let (old_sql, old_args) = reference::statement(datastore, query, band);
    let (sql, args) = statement(datastore, query, band);
    let mut results = Vec::new();
    for (sql, args) in [(old_sql, old_args), (sql, args)] {
        let rows = SqlRuntime::fetch_all(datastore.read_exec(), &sql, &args)
            .await
            .unwrap();
        results.push(if is_page {
            (
                rows.iter()
                    .map(|row| snapshot(decode(row, query).unwrap()))
                    .collect(),
                None,
            )
        } else {
            (Vec::new(), Some(rows[0].i64("total").unwrap()))
        });
    }
    assert_eq!(results[0], results[1]);
    results.pop().unwrap()
}

async fn assert_equivalent(datastore: &StoreDatastore) {
    let libraries = [MOVIES.into(), SERIES.into()];
    let configured = [
        (
            MOVIES.into(),
            ProfileSlot::parse_added(MOVIE_MEDIUM).unwrap(),
        ),
        (
            SERIES.into(),
            ProfileSlot::parse_added(SERIES_MEDIUM).unwrap(),
        ),
    ];
    let stale = [(
        SERIES.into(),
        ProfileSlot::parse_added(MOVIE_MEDIUM).unwrap(),
    )];
    let filter = Filter {
        facets: vec![MediaFacet::Movie, MediaFacet::Series],
        ..Default::default()
    };
    let window = Window::new(
        (),
        Paging {
            first: Some(2),
            after: None,
        },
    )
    .unwrap();
    for medium_profiles in [&[][..], &configured[..], &stale[..]] {
        for library_ids in [&libraries[..], &libraries[1..]] {
            for reason in [
                None,
                Some(ImprovementReason::LowQuality),
                Some(ImprovementReason::MissingMedium),
                Some(ImprovementReason::CutConfirmed),
            ] {
                for (reasons, medium_present) in
                    [(false, false), (true, false), (false, true), (true, true)]
                {
                    let query = ImprovementQuery {
                        library_ids,
                        filter: &filter,
                        window: &window,
                        medium_profiles,
                        reason,
                        selection: ImprovementSelection {
                            page: true,
                            total: true,
                            reasons,
                            medium_present,
                        },
                    };
                    let (all, _) = read(datastore, &query, Some((PageBand::First, 50))).await;
                    let (_, total) = read(datastore, &query, None).await;
                    assert_eq!(total.unwrap() as usize, all.len());
                    let (first, _) = read(datastore, &query, Some((PageBand::First, 1))).await;
                    if let Some(item) = first.first() {
                        let key: ImprovementKey = serde_json::from_value(item[0].clone()).unwrap();
                        let (mut rest, _) =
                            read(datastore, &query, Some((PageBand::ResumeLibrary(&key), 50)))
                                .await;
                        let (later, _) = read(
                            datastore,
                            &query,
                            Some((PageBand::LaterLibraries(&key.title.library_id), 50)),
                        )
                        .await;
                        rest.extend(later);
                        assert_eq!(rest.as_slice(), &all[1..]);
                    }
                }
            }
        }
    }
}

#[tokio::test]
async fn missing_inventory_improvements_sqlite_equivalence_and_plan() {
    let services = SqliteServices::new(":memory:").await.unwrap();
    sqlx::raw_sql(FIXTURE)
        .execute(services.pool())
        .await
        .unwrap();
    let datastore = services.datastore();
    assert_equivalent(&datastore).await;

    let filter = Filter {
        facets: vec![MediaFacet::Series],
        ..Default::default()
    };
    let query = ImprovementQuery {
        library_ids: &[SERIES.into()],
        filter: &filter,
        window: &Window::new(
            (),
            Paging {
                first: Some(50),
                after: None,
            },
        )
        .unwrap(),
        medium_profiles: &[],
        reason: Some(ImprovementReason::LowQuality),
        selection: ImprovementSelection {
            page: true,
            total: true,
            reasons: false,
            medium_present: false,
        },
    };
    for band in [None, Some((PageBand::First, 50))] {
        let (sql, args) = statement(&datastore, &query, band);
        assert!(!sql.contains("system:missing_medium"), "{sql}");
        assert!(!sql.contains("CUT_CONFIRMED"), "{sql}");
        assert!(!sql.contains("library_quality_profile_slots"), "{sql}");
        let plan = SqlRuntime::fetch_all(
            datastore.read_exec(),
            &format!("EXPLAIN QUERY PLAN {sql}"),
            &args,
        )
        .await
        .unwrap();
        let details: Vec<_> = plan.iter().map(|row| row.text("detail").unwrap()).collect();
        assert!(
            details.iter().any(|line| {
                line.contains("ps_idx_file_tag_assignments_tag_file") && line.contains("(tag_id=?)")
            }),
            "{details:?}"
        );
        assert!(
            !details.iter().any(|line| line.contains("CORRELATED")),
            "{details:?}"
        );
    }

    let medium_profiles = [(
        SERIES.into(),
        ProfileSlot::parse_added(SERIES_MEDIUM).unwrap(),
    )];
    // Exercise all spellings in release names, a field older catalog rows still use.
    for spelling in [
        "Sem censura",
        "Sem.censura",
        "Sem-censura",
        "Sem_censura",
        "SemCensura",
    ] {
        sqlx::query("UPDATE media_files SET grabbed_release_title = ? WHERE id = 'pack'")
            .bind(spelling)
            .execute(services.pool())
            .await
            .unwrap();
        let (sql, args) = statement(&datastore, &query, None);
        let rows = SqlRuntime::fetch_all(datastore.read_exec(), &sql, &args)
            .await
            .unwrap();
        assert_eq!(rows[0].i64("total").unwrap(), 0, "{spelling}");
    }

    let medium_query = ImprovementQuery {
        reason: Some(ImprovementReason::MissingMedium),
        medium_profiles: &medium_profiles,
        ..query
    };
    let (sql, args) = statement(&datastore, &medium_query, None);
    assert!(!sql.contains("system:low_quality"), "{sql}");
    let plan = SqlRuntime::fetch_all(
        datastore.read_exec(),
        &format!("EXPLAIN QUERY PLAN {sql}"),
        &args,
    )
    .await
    .unwrap();
    let details: Vec<_> = plan.iter().map(|row| row.text("detail").unwrap()).collect();
    assert!(
        details
            .iter()
            .any(|line| line.contains("file_episode_map") && line.contains("(file_id=?)")),
        "{details:?}"
    );
    assert!(
        !details.iter().any(|line| line.contains("CORRELATED")),
        "{details:?}"
    );
}

#[tokio::test]
async fn missing_inventory_improvements_postgres_equivalence() {
    let Ok(url) = std::env::var("SCRYER_TEST_POSTGRES_URL") else {
        eprintln!("skipped: SCRYER_TEST_POSTGRES_URL must name an isolated test database");
        return;
    };
    let admin = sqlx::PgPool::connect(&url).await.unwrap();
    let namespace = format!(
        "ps_improvement_equivalence_{}",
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
    sqlx::raw_sql(FIXTURE).execute(&pool).await.unwrap();
    assert_equivalent(&StoreDatastore::Postgres { pool: pool.clone() }).await;
    pool.close().await;
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "DROP SCHEMA {namespace} CASCADE"
    )))
    .execute(&admin)
    .await
    .unwrap();
}
