//! `durationSuspects` end to end: access, paging, the reason filter and a
//! statement count that does not grow with the page.

use super::*;

const PAGE_QUERY: &str =
    "query($library: ID!, $reason: DurationSuspectReasonValue, $first: Int, $after: String) {
    durationSuspects(libraryId: $library, reason: $reason, first: $first, after: $after) {
        items {
            titleId title year reason officialMinutes fingerprint
            files { fileId name minutes edition reason longerCutPossible }
        }
        nextCursor
    }
}";

const CURSOR_QUERY: &str = "query($library: ID!) {
    durationSuspects(libraryId: $library) { nextCursor }
}";

/// Counts the statements sqlx runs on any thread. Each test runs in its own
/// process, so the global subscriber sees only this one.
#[derive(Clone, Default)]
pub(super) struct Statements(std::sync::Arc<std::sync::atomic::AtomicUsize>);

impl Statements {
    pub(super) fn get(&self) -> usize {
        self.0.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Statements {
    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        if event.metadata().target() == "sqlx::query" {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    }
}

async fn movie(ctx: &TestContext, name: &str, runtime: i64, seconds: &[i64]) -> String {
    let title = create_catalog_title(ctx, name, MediaFacet::Movie, vec![], vec![], true).await;
    sqlx::query("UPDATE titles SET runtime_minutes = ? WHERE id = ?")
        .bind(runtime)
        .bind(&title.id)
        .execute(ctx.db.pool())
        .await
        .expect("set the runtime");
    for (index, seconds) in seconds.iter().enumerate() {
        sqlx::query(
            "INSERT INTO media_files (id, title_id, file_path, size_bytes, scan_status,
                                      created_at, duration_seconds)
             VALUES (?, ?, ?, 1, 'scanned', '2026-01-01T00:00:00Z', ?)",
        )
        .bind(format!("{}-{index}", title.id))
        .bind(&title.id)
        .bind(format!("/synthetic/{}/{index}.mkv", title.id))
        .bind(seconds)
        .execute(ctx.db.pool())
        .await
        .expect("a synthetic media file");
    }
    title.id
}

#[tokio::test]
async fn duration_suspects_are_paged_filtered_and_need_library_access() {
    use tracing_subscriber::layer::SubscriberExt;

    let statements = Statements::default();
    tracing::subscriber::set_global_default(
        tracing_subscriber::registry().with(statements.clone()),
    )
    .expect("install the statement counter");

    let ctx = TestContext::new().await;
    let library = scryer_domain::default_library_id_for_facet(&MediaFacet::Movie);
    let wrong = movie(&ctx, "Amber Fixture", 100, &[140 * 60]).await;
    let version = movie(&ctx, "Basalt Fixture", 100, &[100 * 60, 140 * 60]).await;
    movie(&ctx, "Cobalt Fixture", 100, &[104 * 60]).await;

    let admin = ctx
        .app
        .find_or_create_default_user()
        .await
        .expect("operator");
    let schema = scryer_interface::build_schema(ctx.app.clone(), ctx.auth_runtime.clone());
    let execute = |query: &str, variables: Value, actor: User| {
        let request = async_graphql::Request::new(query)
            .variables(async_graphql::Variables::from_json(variables))
            .data(actor);
        let schema = schema.clone();
        async move { serde_json::to_value(schema.execute(request).await).expect("response") }
    };
    let page = |variables: Value| execute(PAGE_QUERY, variables, admin.clone());

    let first = page(json!({"library": library, "first": 1})).await;
    assert_no_errors(&first);
    let first = &first["data"]["durationSuspects"];
    assert_eq!(first["items"][0]["titleId"], wrong.as_str());
    assert_eq!(first["items"][0]["reason"], "TITLE_MISMATCH");
    assert_eq!(first["items"][0]["officialMinutes"], 100);
    assert_eq!(first["items"][0]["files"][0]["minutes"], 140);
    assert_eq!(first["items"][0]["files"][0]["name"], "0.mkv");
    let cursor = first["nextCursor"]
        .as_str()
        .expect("a second page")
        .to_string();

    let second = page(json!({"library": library, "first": 1, "after": cursor})).await;
    assert_no_errors(&second);
    let second = &second["data"]["durationSuspects"];
    assert_eq!(second["items"][0]["titleId"], version.as_str());
    assert_eq!(second["items"][0]["reason"], "VERSION_MISMATCH");
    assert_eq!(second["nextCursor"], Value::Null);

    let filtered = page(json!({"library": library, "reason": "VERSION_MISMATCH"})).await;
    assert_no_errors(&filtered);
    let items = filtered["data"]["durationSuspects"]["items"]
        .as_array()
        .expect("items");
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["titleId"], version.as_str());

    let invalid = page(json!({"library": library, "after": "not-a-cursor"})).await;
    assert_eq!(
        invalid["errors"][0]["extensions"]["reason"],
        scryer_application::identify::refusal::DURATION_CURSOR_INVALID,
        "{invalid}"
    );

    let mut outsider = admin.clone();
    outsider.authorization = scryer_domain::UserAuthorization {
        app: scryer_domain::AppPermissionMask::NONE,
        libraries: HashMap::new(),
        loaded: true,
        ..Default::default()
    };
    let refused = execute(PAGE_QUERY, json!({"library": library}), outsider).await;
    assert_eq!(
        refused["errors"][0]["extensions"]["reason"],
        scryer_application::error_reasons::authorization::LIBRARY_ACCESS_DENIED,
        "{refused}"
    );

    // Two reads whatever the page holds, and one when no item is selected.
    let count = async |query: &str| {
        let before = statements.get();
        let body = execute(query, json!({"library": library}), admin.clone()).await;
        assert_no_errors(&body);
        statements.get() - before
    };
    let small = count(PAGE_QUERY).await;
    for index in 0..20 {
        movie(&ctx, &format!("Dune Fixture {index:02}"), 100, &[140 * 60]).await;
    }
    assert_eq!(count(PAGE_QUERY).await, small);
    assert_eq!(count(CURSOR_QUERY).await, small - 1);
}
