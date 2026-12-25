//! The GraphQL surface of the versions report: the titles of a library that
//! keep several files for one film, each with a dry-run plan, read in pages
//! by someone who manages the library's titles.

use super::*;

use std::sync::Arc;

use scryer_infrastructure_library::media::libraries::profile_slot_store::QualityProfileSlotStore;

const VERSION_PLAN: &str = r#"query($library: ID!, $limit: Int, $cursor: String) {
    libraryVersionSlotPlan(libraryId: $library, limit: $limit, cursor: $cursor) {
        items {
            titleId titleName
            qualityProfiles { key isMain qualityProfileId qualityProfileName placement }
            units {
                episodeId seasonNumber episodeNumber
                files {
                    fileId fileName qualityTier audioLanguages edition sizeBytes
                    currentKey currentRole suggestedKey suggestedRole action reason
                    upgradeExposure
                }
                conflicts { reason key fileIds }
            }
            missingQualityProfiles { reason qualityTier audioLanguages fileIds }
            outsideFolders { reason itemId path sizeBytes }
        }
        nextCursor
    }
}"#;

const VERSION_PLAN_TOTALS: &str = r#"query($library: ID!) {
    libraryVersionSlotPlan(libraryId: $library) {
        totals { titles titlesWithOutsideFolder }
    }
}"#;

struct VersionsFixture {
    app: scryer_application::AppUseCase,
    schema: scryer_interface::ApiSchema,
    admin: User,
}

impl VersionsFixture {
    async fn new(ctx: &TestContext) -> Self {
        seed_typed_settings_definitions(ctx).await;
        // The stored quality profile keys, which serve the report's reads.
        let store = Arc::new(QualityProfileSlotStore::new(ctx.db.datastore()));
        let app = ctx
            .app
            .with_test_overrides(move |builder| builder.with_quality_profile_slot_store(store));
        let schema = scryer_interface::build_schema(app.clone(), ctx.auth_runtime.clone());
        let admin = app
            .find_or_create_default_user()
            .await
            .expect("default user");
        let admin = app
            .attach_user_authorization(admin)
            .await
            .expect("attach user authorization");
        Self { app, schema, admin }
    }

    async fn run_as(&self, actor: &User, query: &str, variables: Value) -> Value {
        let loaders = scryer_interface::RequestLoaders::new(self.app.clone(), actor.clone());
        let response = self
            .schema
            .execute(
                async_graphql::Request::new(query)
                    .variables(async_graphql::Variables::from_json(variables))
                    .data(actor.clone())
                    .data(loaders),
            )
            .await;
        serde_json::to_value(&response).expect("serialize response")
    }

    async fn run(&self, query: &str, variables: Value) -> Value {
        self.run_as(&self.admin, query, variables).await
    }

    /// The admin with only `permissions` on `library_id` and no app
    /// permissions.
    fn restricted(&self, library_id: &str, permissions: &[LibraryPermission]) -> User {
        let mut user = self.admin.clone();
        user.authorization = scryer_domain::UserAuthorization {
            app: scryer_domain::AppPermissionMask::NONE,
            libraries: HashMap::from([(
                library_id.to_string(),
                scryer_domain::LibraryPermissionMask::from_permissions(permissions.iter().copied()),
            )]),
            loaded: true,
            ..Default::default()
        };
        user
    }
}

fn movie_library_id() -> String {
    scryer_domain::default_library_id_for_facet(&MediaFacet::Movie)
}

/// A catalog row for a film file. Its path is synthetic: nothing here reads
/// the disk.
async fn seed_version(
    ctx: &TestContext,
    title: &Title,
    name: &str,
    quality: &str,
    role: scryer_application::MediaFileRole,
) -> String {
    ctx.media_files
        .insert_media_file(&InsertMediaFileInput {
            title_id: title.id.clone(),
            file_path: format!("/synthetic-versions/{}/{name}", title.id),
            size_bytes: 1_000,
            role,
            quality_label: Some(quality.to_string()),
            ..Default::default()
        })
        .await
        .expect("insert media file")
}

/// The media file rows of the catalog, to show a read left them alone.
async fn stored_files(ctx: &TestContext, title: &Title) -> Vec<(String, String, String)> {
    let mut files = ctx
        .media_files
        .list_media_files_for_title(&title.id)
        .await
        .expect("list media files")
        .into_iter()
        .map(|file| {
            (
                file.id,
                file.file_path,
                format!("{:?}/{}", file.role, file.profile_slot.as_str()),
            )
        })
        .collect::<Vec<_>>();
    files.sort();
    files
}

#[tokio::test]
async fn the_versions_report_pages_titles_with_several_files_and_changes_nothing() {
    let ctx = TestContext::new().await;
    let fixture = VersionsFixture::new(&ctx).await;
    let library_id = movie_library_id();
    let primary = scryer_application::MediaFileRole::Primary;
    let additional = scryer_application::MediaFileRole::Additional;

    let amber =
        create_catalog_title(&ctx, "Amber Coast", MediaFacet::Movie, vec![], vec![], true).await;
    let amber_hd = seed_version(&ctx, &amber, "amber coast 1080p.mkv", "1080P", primary).await;
    let amber_sd = seed_version(&ctx, &amber, "amber coast 720p.mkv", "720P", additional).await;
    let single =
        create_catalog_title(&ctx, "Single Copy", MediaFacet::Movie, vec![], vec![], true).await;
    seed_version(&ctx, &single, "single copy 1080p.mkv", "1080P", primary).await;
    let tide =
        create_catalog_title(&ctx, "Tide Chart", MediaFacet::Movie, vec![], vec![], true).await;
    seed_version(&ctx, &tide, "tide chart 1080p.mkv", "1080P", primary).await;
    seed_version(&ctx, &tide, "tide chart 2160p.mkv", "2160P", additional).await;
    let before = (
        stored_files(&ctx, &amber).await,
        stored_files(&ctx, &tide).await,
    );

    // The first page holds one title and says there is another.
    let first = fixture
        .run(VERSION_PLAN, json!({"library": library_id, "limit": 1}))
        .await;
    assert_no_errors(&first);
    let page = &first["data"]["libraryVersionSlotPlan"];
    let items = page["items"].as_array().expect("items");
    assert_eq!(items.len(), 1, "{first}");
    let item = &items[0];
    assert_eq!(item["titleId"], amber.id.as_str());
    assert_eq!(item["titleName"], "Amber Coast");
    assert_eq!(item["qualityProfiles"][0]["isMain"], true, "{first}");
    assert_eq!(item["qualityProfiles"][0]["key"], "");
    assert_eq!(item["outsideFolders"], json!([]));
    let units = item["units"].as_array().expect("units");
    assert_eq!(units.len(), 1, "{first}");
    assert!(units[0]["episodeId"].is_null(), "{first}");
    let files = units[0]["files"].as_array().expect("files");
    assert_eq!(files.len(), 2, "{first}");
    for file in files {
        let (name, tier, role) = if file["fileId"] == amber_hd.as_str() {
            ("amber coast 1080p.mkv", "1080P", "PRIMARY")
        } else {
            assert_eq!(file["fileId"], amber_sd.as_str(), "{first}");
            ("amber coast 720p.mkv", "720P", "ADDITIONAL")
        };
        assert_eq!(file["fileName"], name);
        assert_eq!(file["qualityTier"], tier);
        assert_eq!(file["currentRole"], role);
        assert_eq!(file["currentKey"], "");
        assert_eq!(file["sizeBytes"], 1_000);
        let reason = file["reason"].as_str().expect("reason");
        assert!(reason.starts_with("VERSION_PLAN_"), "{first}");
        // With one quality profile nothing has another to move to.
        assert_eq!(file["action"], "KEEP", "{first}");
        assert_eq!(file["suggestedKey"], "");
        assert_eq!(file["suggestedRole"], role);
    }
    let cursor = page["nextCursor"].as_str().expect("a next cursor");

    // The second page starts after it and is the last.
    let second = fixture
        .run(
            VERSION_PLAN,
            json!({"library": library_id, "limit": 1, "cursor": cursor}),
        )
        .await;
    assert_no_errors(&second);
    let page = &second["data"]["libraryVersionSlotPlan"];
    let items = page["items"].as_array().expect("items");
    assert_eq!(items.len(), 1, "{second}");
    assert_eq!(items[0]["titleId"], tide.id.as_str());
    assert!(page["nextCursor"].is_null(), "{second}");

    // Totals are their own selection and count the whole report.
    let totals = fixture
        .run(VERSION_PLAN_TOTALS, json!({"library": library_id}))
        .await;
    assert_no_errors(&totals);
    assert_eq!(
        totals["data"]["libraryVersionSlotPlan"]["totals"],
        json!({"titles": 2, "titlesWithOutsideFolder": 0})
    );

    // Reading the report left every file where and as it was.
    assert_eq!(
        (
            stored_files(&ctx, &amber).await,
            stored_files(&ctx, &tide).await
        ),
        before
    );
}

#[tokio::test]
async fn the_versions_report_refuses_a_foreign_cursor_and_a_viewer() {
    let ctx = TestContext::new().await;
    let fixture = VersionsFixture::new(&ctx).await;
    let library_id = movie_library_id();

    let refused = fixture
        .run(
            VERSION_PLAN,
            json!({"library": library_id, "cursor": "not a cursor"}),
        )
        .await;
    let extensions = &refused["errors"][0]["extensions"];
    assert_eq!(extensions["code"], "VALIDATION_ERROR", "{refused}");
    assert_eq!(
        extensions["reason"], "VERSION_PLAN_CURSOR_INVALID",
        "{refused}"
    );

    // Someone who cannot manage the library's titles reads neither the page
    // nor the totals.
    let viewer = fixture.restricted(&library_id, &[LibraryPermission::View]);
    for query in [VERSION_PLAN, VERSION_PLAN_TOTALS] {
        let denied = fixture
            .run_as(&viewer, query, json!({"library": library_id}))
            .await;
        let extensions = &denied["errors"][0]["extensions"];
        assert_eq!(extensions["code"], "UNAUTHORIZED", "{denied}");
        assert_eq!(
            extensions["reason"], "AUTHORIZATION_ACTION_PERMISSION_DENIED",
            "{denied}"
        );
    }

    // Managing titles is enough.
    let manager = fixture.restricted(
        &library_id,
        &[LibraryPermission::View, LibraryPermission::ManageTitles],
    );
    let allowed = fixture
        .run_as(&manager, VERSION_PLAN, json!({"library": library_id}))
        .await;
    assert_no_errors(&allowed);
    assert_eq!(
        allowed["data"]["libraryVersionSlotPlan"]["items"],
        json!([])
    );
}
