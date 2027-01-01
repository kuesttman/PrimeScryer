//! The GraphQL surface of titles that keep files under more than one quality
//! profile: a library's added quality profiles, a title's own choices, each
//! file's and wanted item's quality profile, moving a file between them, and
//! the quality profile a search or import acts for.

use super::*;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use scryer_application::{
    ProfileSlotRetireScope, ProfileSlotRetirement, QualityProfileSlotReference,
    QualityProfileSlotRepository, TitleProfileSlotRows,
};
use scryer_infrastructure_library::media::libraries::profile_slot_store::QualityProfileSlotStore;

/// A movie file name template that names each quality profile's file apart.
const PROFILE_MOVIE_TEMPLATE: &str =
    "{title} ({year}) - {quality}{?quality_profile: - {quality_profile}}.{ext}";

/// The stored quality profile keys, counting the reads that list titles'
/// added quality profiles.
struct CountingSlotStore {
    inner: QualityProfileSlotStore,
    title_rows_reads: Arc<AtomicUsize>,
}

#[async_trait]
impl QualityProfileSlotRepository for CountingSlotStore {
    async fn list_library_profile_slots(
        &self,
        library_id: &str,
    ) -> scryer_application::AppResult<Vec<scryer_domain::LibraryProfileSlot>> {
        self.inner.list_library_profile_slots(library_id).await
    }

    async fn upsert_library_profile_slot(
        &self,
        slot: &scryer_domain::LibraryProfileSlot,
    ) -> scryer_application::AppResult<()> {
        self.inner.upsert_library_profile_slot(slot).await
    }

    async fn delete_library_profile_slot(
        &self,
        library_id: &str,
        profile_slot: &scryer_domain::ProfileSlot,
    ) -> scryer_application::AppResult<bool> {
        self.inner
            .delete_library_profile_slot(library_id, profile_slot)
            .await
    }

    async fn list_title_profile_slot_overrides(
        &self,
        title_id: &str,
    ) -> scryer_application::AppResult<Vec<scryer_domain::TitleProfileSlotOverride>> {
        self.inner.list_title_profile_slot_overrides(title_id).await
    }

    async fn upsert_title_profile_slot_override(
        &self,
        choice: &scryer_domain::TitleProfileSlotOverride,
    ) -> scryer_application::AppResult<()> {
        self.inner.upsert_title_profile_slot_override(choice).await
    }

    async fn delete_title_profile_slot_override(
        &self,
        title_id: &str,
        profile_slot: &scryer_domain::ProfileSlot,
    ) -> scryer_application::AppResult<bool> {
        self.inner
            .delete_title_profile_slot_override(title_id, profile_slot)
            .await
    }

    async fn effective_profile_slots_for_titles(
        &self,
        title_ids: &[String],
    ) -> scryer_application::AppResult<HashMap<String, Vec<scryer_domain::EffectiveProfileSlot>>>
    {
        self.inner
            .effective_profile_slots_for_titles(title_ids)
            .await
    }

    async fn title_profile_slot_rows(
        &self,
        title_ids: &[String],
    ) -> scryer_application::AppResult<HashMap<String, TitleProfileSlotRows>> {
        self.title_rows_reads.fetch_add(1, Ordering::SeqCst);
        self.inner.title_profile_slot_rows(title_ids).await
    }

    async fn list_all_library_profile_slots(
        &self,
    ) -> scryer_application::AppResult<Vec<scryer_domain::LibraryProfileSlot>> {
        self.inner.list_all_library_profile_slots().await
    }

    async fn retire_profile_slot_state(
        &self,
        scope: &ProfileSlotRetireScope,
        profile_slot: &scryer_domain::ProfileSlot,
    ) -> scryer_application::AppResult<ProfileSlotRetirement> {
        self.inner
            .retire_profile_slot_state(scope, profile_slot)
            .await
    }

    async fn quality_profile_slot_references(
        &self,
    ) -> scryer_application::AppResult<Vec<QualityProfileSlotReference>> {
        self.inner.quality_profile_slot_references().await
    }
}

struct ProfilesFixture {
    app: scryer_application::AppUseCase,
    schema: scryer_interface::ApiSchema,
    admin: User,
    title_rows_reads: Arc<AtomicUsize>,
}

impl ProfilesFixture {
    async fn new(ctx: &TestContext) -> Self {
        seed_typed_settings_definitions(ctx).await;
        let title_rows_reads = Arc::new(AtomicUsize::new(0));
        let store = Arc::new(CountingSlotStore {
            inner: QualityProfileSlotStore::new(ctx.db.datastore()),
            title_rows_reads: title_rows_reads.clone(),
        });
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
        Self {
            app,
            schema,
            admin,
            title_rows_reads,
        }
    }

    /// Run `query` as `actor` with the request's loaders, the way the HTTP
    /// handler runs it.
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

    async fn set_movie_template(&self, template: &str) {
        self.app
            .update_media_settings(
                &self.admin,
                MediaFacet::Movie,
                scryer_application::UpdateMediaSettings {
                    automatic_primary: None,
                    required_audio_languages: None,
                    preferred_audio_languages: None,
                    optional_audio_languages: None,
                    optional_audio_languages_keep_searching: None,
                    folder_template: None,
                    keep_movie_category: None,
                    colon_replacement: None,
                    season_folder_template: None,
                    specials_folder_template: None,
                    use_season_folders: None,
                    rename_enabled: None,
                    rename_template: Some(template.to_string()),
                    title_naming_language_order: None,
                    rename_collision_policy: None,
                    rename_missing_metadata_policy: None,
                    filler_policy: None,
                    recap_policy: None,
                    monitor_specials: None,
                    inter_season_movies: None,
                    monitor_filler_movies: None,
                    nfo_write_on_import: None,
                    plexmatch_write_on_import: None,
                    import_mode: None,
                    set_permissions_linux: None,
                    file_chmod: None,
                    folder_chmod: None,
                    chown_group: None,
                    movie_availability: Default::default(),
                },
            )
            .await
            .expect("save the movie file name template");
    }

    /// Add the builtin 1080p quality profile to the movie library and return
    /// its key.
    async fn add_movie_profile(&self) -> String {
        let body = self
            .run(
                SET_LIBRARY_PROFILE,
                json!({"input": {"libraryId": movie_library_id(), "qualityProfileId": "1080p"}}),
            )
            .await;
        assert_no_errors(&body);
        let added = body["data"]["setLibraryAddedQualityProfile"]
            .as_array()
            .expect("added quality profiles");
        assert_eq!(added.len(), 1, "{body}");
        added[0]["key"].as_str().expect("key").to_string()
    }
}

const SET_LIBRARY_PROFILE: &str = r#"mutation($input: SetLibraryAddedQualityProfileInput!) {
    setLibraryAddedQualityProfile(input: $input) {
        key qualityProfileId qualityProfileName placement position
    }
}"#;

const TITLE_PROFILES: &str = r#"query($id: ID!) {
    title(id: $id) {
        qualityProfiles {
            key isMain qualityProfileId qualityProfileName origin enabled hasTitleChoice
        }
    }
}"#;

const SET_TITLE_CHOICE: &str = r#"mutation($input: SetTitleQualityProfileChoiceInput!) {
    setTitleQualityProfileChoice(input: $input) { key enabled origin hasTitleChoice qualityProfileId }
}"#;

const MOVE_FILE: &str = r#"mutation($input: MoveMediaFileToQualityProfileInput!) {
    moveMediaFileToQualityProfile(input: $input) {
        previousPath previousQualityProfileKey arrivedAsPrimary leftPrimary
        file { id filePath role qualityProfile { key isMain qualityProfileName } }
    }
}"#;

fn movie_library_id() -> String {
    scryer_domain::default_library_id_for_facet(&MediaFacet::Movie)
}

/// Asserts `body` is refused with exactly `code` and `reason`.
fn assert_refusal(body: &Value, code: &str, reason: &str) {
    let extensions = &body["errors"][0]["extensions"];
    assert_eq!(extensions["code"], code, "{body}");
    assert_eq!(extensions["reason"], reason, "{body}");
}

const VALIDATION: &str = "VALIDATION_ERROR";
const DENIED: &str = "UNAUTHORIZED";
const LIBRARY_DENIED: &str = "AUTHORIZATION_LIBRARY_ACCESS_DENIED";
const ACTION_DENIED: &str = "AUTHORIZATION_ACTION_PERMISSION_DENIED";

#[tokio::test]
async fn library_primary_files_require_admin_and_start_only_as_an_explicit_job() {
    use scryer_application::{JobKey, JobRunStatus};
    let operation = async {
        let ctx = TestContext::new().await;
        let fixture = ProfilesFixture::new(&ctx).await;
        let library = movie_library_id();
        let editor = fixture.restricted(&library, &[LibraryPermission::ManageTitles]);
        let preview = r#"query($id: ID!, $after: String) {
            previewLibraryPrimaryFiles(libraryId: $id, after: $after, limit: 1) {
                nextCursor items { titleId titleName episodeId previousPath selectedPath }
            }
        }"#;
        let apply = r#"mutation($id: ID!) {
            selectLibraryPrimaryFiles(libraryId: $id) { id jobKey controls { cancellable } }
        }"#;
        for request in [preview, apply] {
            let denied = fixture
                .run_as(&editor, request, json!({"id": library}))
                .await;
            assert_refusal(&denied, DENIED, ACTION_DENIED);
        }
        let invalid = fixture
            .run(preview, json!({"id": library, "after": "!"}))
            .await;
        assert_refusal(&invalid, VALIDATION, "JOB_PRIMARY_CURSOR_INVALID");
        // Exercise the scoped title read, even though this title has no files.
        movie_title(&ctx, "No files").await;
        let result = fixture.run(preview, json!({"id": library})).await;
        assert_eq!(
            result["data"]["previewLibraryPrimaryFiles"],
            json!({"nextCursor": null, "items": []}),
            "{result}"
        );
        let profile = scryer_application::builtin_1080p_profile();
        fixture
            .app
            .save_quality_profile_settings(
                &fixture.admin,
                scryer_application::SaveQualityProfileSettings {
                    global_profile_id: Some(profile.id.clone()),
                    profiles: vec![profile],
                    replace_existing: false,
                    category_selections: vec![],
                    global_scoring_persona: None,
                    category_persona_selections: vec![],
                },
            )
            .await
            .unwrap();
        let a = movie_title(&ctx, "First proposal").await;
        let b = movie_title(&ctx, "Second proposal").await;
        let db = ctx.db.pool();
        sqlx::query("INSERT INTO media_files (id,title_id,file_path,size_bytes,role,scan_status,created_at,video_height,video_width,resolution)
            SELECT 'candidate-' || id, id, '/synthetic-quality-profiles/' || id || '/candidate.mkv',
            1000000000,'additional','scanned','2026-01-01T00:00:00Z',1080,1920,'1080P' FROM titles WHERE id IN (?,?)")
            .bind(&a.id).bind(&b.id).execute(db).await.unwrap();
        // One request must stop before the first proposal, even on an empty page.
        for i in 0..50 {
            movie_title(&ctx, &format!("Empty {i:02}")).await;
        }
        let empty = fixture.run(preview, json!({"id": library})).await;
        let sample = &empty["data"]["previewLibraryPrimaryFiles"];
        assert_eq!(sample["items"], json!([]), "{empty}");
        let after = sample["nextCursor"].as_str().unwrap();
        let first = fixture
            .run(preview, json!({"id": library, "after": after}))
            .await;
        let page = &first["data"]["previewLibraryPrimaryFiles"];
        assert_eq!(page["items"].as_array().unwrap().len(), 1);
        let cursor = page["nextCursor"].as_str().unwrap();
        let next = fixture
            .run(preview, json!({"id": library, "after": cursor}))
            .await;
        let rest = &next["data"]["previewLibraryPrimaryFiles"];
        assert_eq!(rest["items"].as_array().unwrap().len(), 1);
        assert_ne!(page["items"][0]["titleId"], rest["items"][0]["titleId"]);
        assert!(rest["nextCursor"].is_null());
        let primaries = async || {
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM media_files WHERE title_id IN (?,?) AND role='primary'",
            )
            .bind(&a.id)
            .bind(&b.id)
            .fetch_one(db)
            .await
            .unwrap()
        };
        assert_eq!(primaries().await, 0);
        let key = JobKey::LibraryPrimaryFiles;
        assert!(!key.manual_trigger_allowed());
        assert_eq!(key.interval_seconds(), None);
        assert!(
            fixture
                .app
                .list_job_runs(&fixture.admin, key, 1)
                .await
                .unwrap()
                .is_empty()
        );
        let accepted = fixture.run(apply, json!({"id": library})).await;
        let run = &accepted["data"]["selectLibraryPrimaryFiles"];
        assert_eq!(run["jobKey"], "LIBRARY_PRIMARY_FILES", "{accepted}");
        assert_eq!(run["controls"]["cancellable"], true);
        loop {
            let runs = fixture
                .app
                .list_job_runs(&fixture.admin, key, 1)
                .await
                .unwrap();
            if let Some(terminal) = runs
                .iter()
                .find(|r| r.id == run["id"].as_str().unwrap() && r.status.is_terminal())
            {
                assert_eq!(terminal.status, JobRunStatus::Completed, "{terminal:?}");
                assert_eq!(terminal.activity.progress.done, Some(2));
                let summary: Value =
                    serde_json::from_str(terminal.summary_json.as_deref().unwrap()).unwrap();
                assert_eq!(summary["changed"], 2);
                assert_eq!(primaries().await, 2);
                break;
            }
            tokio::task::yield_now().await;
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(120), operation)
        .await
        .expect("library primary job ends");
}

const TRIGGER_SEARCH: &str = r#"mutation($input: TriggerAcquisitionSearchInput!) {
    triggerAcquisitionSearch(input: $input) { id total }
}"#;

const REMOVE_LIBRARY_PROFILE: &str = r#"mutation($library: ID!, $key: String!) {
    removeLibraryAddedQualityProfile(libraryId: $library, key: $key) { key }
}"#;

const CLEAR_TITLE_CHOICE: &str = r#"mutation($title: ID!, $key: String!) {
    clearTitleQualityProfileChoice(titleId: $title, key: $key) {
        key enabled hasTitleChoice
    }
}"#;

async fn movie_title(ctx: &TestContext, name: &str) -> Title {
    create_catalog_title(ctx, name, MediaFacet::Movie, vec![], vec![], true).await
}

/// A catalog row for a file under `profile_slot`. Its path is synthetic:
/// nothing here reads the disk.
async fn seed_file(ctx: &TestContext, title: &Title, name: &str, profile_slot: &str) -> String {
    ctx.media_files
        .insert_media_file(&InsertMediaFileInput {
            title_id: title.id.clone(),
            file_path: format!("/synthetic-quality-profiles/{}/{name}", title.id),
            size_bytes: 1_000,
            role: scryer_application::MediaFileRole::Primary,
            profile_slot: scryer_domain::ProfileSlot::parse_added(profile_slot)
                .unwrap_or_else(scryer_domain::ProfileSlot::main),
            quality_label: Some("1080P".to_string()),
            ..Default::default()
        })
        .await
        .expect("insert media file")
}

#[tokio::test]
async fn a_librarys_added_quality_profiles_are_listed_changed_and_removed() {
    let ctx = TestContext::new().await;
    let fixture = ProfilesFixture::new(&ctx).await;
    let library_id = movie_library_id();

    // A template without the token cannot keep two files of one title apart.
    fixture
        .set_movie_template("{title} ({year}) - {quality}.{ext}")
        .await;
    let refused = fixture
        .run(
            SET_LIBRARY_PROFILE,
            json!({"input": {"libraryId": library_id, "qualityProfileId": "1080p"}}),
        )
        .await;
    assert_refusal(
        &refused,
        VALIDATION,
        "PROFILE_SLOTS_SAME_FOLDER_TEMPLATE_LACKS_QUALITY_PROFILE",
    );

    fixture.set_movie_template(PROFILE_MOVIE_TEMPLATE).await;
    let key = fixture.add_movie_profile().await;
    assert!(key.starts_with('q'), "{key}");

    let listed = fixture
        .run(
            r#"query($id: ID!) {
                libraryAddedQualityProfiles(libraryId: $id) {
                    key qualityProfileId qualityProfileName placement position
                }
            }"#,
            json!({"id": library_id}),
        )
        .await;
    assert_no_errors(&listed);
    let profile = &listed["data"]["libraryAddedQualityProfiles"][0];
    assert_eq!(profile["key"], key.as_str());
    assert_eq!(profile["qualityProfileId"], "1080p");
    assert!(profile["qualityProfileName"].is_string(), "{listed}");
    assert_eq!(profile["placement"], "SAME_FOLDER");

    let second_root = fixture
        .run(
            SET_LIBRARY_PROFILE,
            json!({"input": {
                "libraryId": library_id, "key": key, "qualityProfileId": "1080p",
                "placement": "SECOND_ROOT",
            }}),
        )
        .await;
    assert_refusal(
        &second_root,
        VALIDATION,
        "PROFILE_SLOTS_SECOND_ROOT_UNAVAILABLE",
    );

    // Someone who cannot manage the library neither reads nor changes them.
    let viewer = fixture.restricted(&library_id, &[LibraryPermission::View]);
    let read = fixture
        .run_as(
            &viewer,
            r#"query($id: ID!) { libraryAddedQualityProfiles(libraryId: $id) { key } }"#,
            json!({"id": library_id}),
        )
        .await;
    assert_refusal(&read, DENIED, ACTION_DENIED);
    let change = fixture
        .run_as(
            &viewer,
            SET_LIBRARY_PROFILE,
            json!({"input": {"libraryId": library_id, "qualityProfileId": "1080p"}}),
        )
        .await;
    assert_refusal(&change, DENIED, ACTION_DENIED);
    let viewer_removal = fixture
        .run_as(
            &viewer,
            REMOVE_LIBRARY_PROFILE,
            json!({"library": library_id, "key": key}),
        )
        .await;
    assert_refusal(&viewer_removal, DENIED, ACTION_DENIED);

    let unknown = fixture
        .run(
            REMOVE_LIBRARY_PROFILE,
            json!({"library": library_id, "key": "not-a-key"}),
        )
        .await;
    assert_refusal(&unknown, VALIDATION, "PROFILE_SLOTS_INVALID_KEY");

    let removed = fixture
        .run(
            REMOVE_LIBRARY_PROFILE,
            json!({"library": library_id, "key": key}),
        )
        .await;
    assert_no_errors(&removed);
    assert_eq!(
        removed["data"]["removeLibraryAddedQualityProfile"],
        json!([])
    );
}

#[tokio::test]
async fn a_title_lists_its_quality_profiles_and_its_own_choices() {
    let ctx = TestContext::new().await;
    let fixture = ProfilesFixture::new(&ctx).await;
    fixture.set_movie_template(PROFILE_MOVIE_TEMPLATE).await;
    let key = fixture.add_movie_profile().await;
    let title = movie_title(&ctx, "Synthetic Two Profile Film").await;

    let listed = fixture.run(TITLE_PROFILES, json!({"id": title.id})).await;
    assert_no_errors(&listed);
    let profiles = listed["data"]["title"]["qualityProfiles"]
        .as_array()
        .expect("quality profiles")
        .clone();
    assert_eq!(profiles.len(), 2, "{listed}");
    assert_eq!(profiles[0]["isMain"], true);
    assert_eq!(profiles[0]["key"], "");
    assert_eq!(profiles[0]["origin"], "MAIN");
    assert!(profiles[0]["qualityProfileName"].is_string(), "{listed}");
    assert_eq!(profiles[1]["key"], key.as_str());
    assert_eq!(profiles[1]["origin"], "LIBRARY");
    assert_eq!(profiles[1]["enabled"], true);
    assert_eq!(profiles[1]["hasTitleChoice"], false);
    assert_ne!(
        profiles[0]["qualityProfileId"],
        profiles[1]["qualityProfileId"]
    );

    let off = fixture
        .run(
            SET_TITLE_CHOICE,
            json!({"input": {"titleId": title.id, "key": key, "enabled": false}}),
        )
        .await;
    assert_no_errors(&off);
    let added = &off["data"]["setTitleQualityProfileChoice"][1];
    assert_eq!(added["enabled"], false, "{off}");
    assert_eq!(added["hasTitleChoice"], true);
    assert_eq!(added["origin"], "LIBRARY");

    let unknown = fixture
        .run(
            SET_TITLE_CHOICE,
            json!({"input": {
                "titleId": title.id,
                "key": scryer_domain::ProfileSlot::new_added().as_str(),
                "enabled": false,
            }}),
        )
        .await;
    assert_refusal(&unknown, VALIDATION, "PROFILE_SLOTS_UNKNOWN_KEY");

    let viewer = fixture.restricted(&title.library_id, &[LibraryPermission::View]);
    let refused = fixture
        .run_as(
            &viewer,
            SET_TITLE_CHOICE,
            json!({"input": {"titleId": title.id, "key": key, "enabled": true}}),
        )
        .await;
    assert_refusal(&refused, DENIED, ACTION_DENIED);
    let viewer_clear = fixture
        .run_as(
            &viewer,
            CLEAR_TITLE_CHOICE,
            json!({"title": title.id, "key": key}),
        )
        .await;
    assert_refusal(&viewer_clear, DENIED, ACTION_DENIED);

    // Someone who cannot see the title's library does not read its profiles.
    let outsider = fixture.restricted(
        &scryer_domain::default_library_id_for_facet(&MediaFacet::Series),
        &[LibraryPermission::View],
    );
    let hidden = fixture
        .run_as(&outsider, TITLE_PROFILES, json!({"id": title.id}))
        .await;
    assert_refusal(&hidden, DENIED, LIBRARY_DENIED);

    let cleared = fixture
        .run(CLEAR_TITLE_CHOICE, json!({"title": title.id, "key": key}))
        .await;
    assert_no_errors(&cleared);
    let added = &cleared["data"]["clearTitleQualityProfileChoice"][1];
    assert_eq!(added["enabled"], true, "{cleared}");
    assert_eq!(added["hasTitleChoice"], false);
}

#[tokio::test]
async fn automatic_primary_changes_only_roles_and_undo_pins_the_old_file() {
    let operation = async {
        let ctx = TestContext::new().await;
        let fixture = ProfilesFixture::new(&ctx).await;
        let app = &fixture.app;
        let profile = scryer_application::builtin_4k_profile();
        app.save_quality_profile_settings(
            &fixture.admin,
            scryer_application::SaveQualityProfileSettings {
                global_profile_id: Some(profile.id.clone()),
                profiles: vec![profile],
                replace_existing: false,
                category_selections: vec![],
                global_scoring_persona: None,
                category_persona_selections: vec![],
            },
        )
        .await
        .unwrap();
        let title = movie_title(&ctx, "Automatic selection").await;
        let dir = tempfile::tempdir().unwrap();
        let insert = async |name: &str, role: MediaFileRole| {
            let path = dir.path().join(name);
            tokio::fs::write(&path, name.as_bytes()).await.unwrap();
            ctx.media_files
                .insert_media_file(&InsertMediaFileInput {
                    title_id: title.id.clone(),
                    file_path: path.to_string_lossy().into_owned(),
                    size_bytes: name.len() as i64,
                    role,
                    ..Default::default()
                })
                .await
                .unwrap()
        };
        let old = insert("first.mkv", MediaFileRole::Primary).await;
        let new = insert("other.mkv", MediaFileRole::Additional).await;
        tokio::fs::write(dir.path().join("first.srt"), b"first.srt")
            .await
            .unwrap();
        let db = ctx.db.pool();
        let primary = async || {
            sqlx::query_scalar::<_, String>(
                "SELECT id FROM media_files WHERE title_id=? AND role='primary'",
            )
            .bind(&title.id)
            .fetch_one(db)
            .await
            .unwrap()
        };
        let weak = || MediaFileAnalysis {
            video_height: Some(1080),
            video_width: Some(1920),
            video_bitrate_kbps: Some(2300),
            audio_languages: vec!["eng".into()],
            ..Default::default()
        };
        ctx.media_files
            .update_media_file_analysis(&old, weak())
            .await
            .unwrap();
        let pending =
            std::sync::Arc::new(scryer_application::primary_files::PrimaryNotifications::default());
        ctx.media_files.watch_primary_changes(pending.clone());
        let run = async || {
            app.process_primary_changes_for_test(
                scryer_application::primary_files::PrimaryChanges {
                    files: vec![new.clone()],
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        };
        run().await;
        assert_eq!(primary().await, old, "an unanalysed file cannot take over");
        ctx.media_files
            .update_media_file_analysis(&new, weak())
            .await
            .unwrap();
        app.process_primary_changes_for_test(pending.next_batch().await)
            .await
            .unwrap();
        assert_eq!(
            primary().await,
            old,
            "identical analyses keep the incumbent"
        );
        ctx.media_files
            .update_media_file_analysis(
                &new,
                MediaFileAnalysis {
                    video_height: Some(2160),
                    video_width: Some(3840),
                    video_bitrate_kbps: Some(18000),
                    has_multiaudio: true,
                    audio_languages: vec!["eng".into(), "por".into()],
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let expected = app
            .preview_primary_files(&title, &scryer_domain::ProfileSlot::main(), None, 1)
            .await
            .unwrap();
        assert_eq!(expected.proposals.len(), 1);
        assert_eq!(expected.proposals[0].proposed_file_id, new);
        let toggle = async |enabled| {
            app.update_media_settings(
                &fixture.admin,
                MediaFacet::Movie,
                scryer_application::UpdateMediaSettings {
                    automatic_primary: Some(enabled),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        };
        assert!(app.automatic_primary_enabled().await.unwrap());
        toggle(false).await;
        run().await;
        assert_eq!(
            primary().await,
            old,
            "disabled selection must leave roles alone"
        );
        toggle(true).await;
        sqlx::raw_sql(
            "CREATE TRIGGER preserve_files BEFORE DELETE ON media_files
            BEGIN SELECT RAISE(ABORT,'removed a file'); END;
            CREATE TRIGGER preserve_paths BEFORE UPDATE OF file_path ON media_files
            BEGIN SELECT RAISE(ABORT,'moved a file'); END;
            CREATE TRIGGER no_download BEFORE INSERT ON download_submissions
            BEGIN SELECT RAISE(ABORT,'download'); END;
            CREATE TRIGGER no_search BEFORE INSERT ON wanted_items
            BEGIN SELECT RAISE(ABORT,'search'); END;",
        )
        .execute(db)
        .await
        .unwrap();
        let preview = app
            .preview_library_primary_files(&fixture.admin, &title.library_id, None, 20, true)
            .await
            .unwrap();
        assert_eq!(preview.items.len(), 1);
        let changes = pending.next_batch().await;
        assert_eq!(changes.files, std::slice::from_ref(&new));
        sqlx::raw_sql(
            "CREATE TRIGGER skip_promotion BEFORE UPDATE OF role ON media_files
             WHEN NEW.role='primary' BEGIN SELECT RAISE(IGNORE); END;",
        )
        .execute(db)
        .await
        .unwrap();
        let refused = app
            .process_primary_changes_for_test(scryer_application::primary_files::PrimaryChanges {
                files: vec![new.clone()],
                ..Default::default()
            })
            .await
            .unwrap_err();
        assert_eq!(refused.reason(), Some("JOB_PRIMARY_SELECTION_CHANGED"));
        assert_eq!(primary().await, old);
        sqlx::query("DROP TRIGGER skip_promotion")
            .execute(db)
            .await
            .unwrap();
        // A failed history append must roll the entire role swap back.
        sqlx::raw_sql(
            "CREATE TRIGGER reject_history BEFORE INSERT ON domain_events
            BEGIN SELECT RAISE(ABORT,'history unavailable'); END;",
        )
        .execute(db)
        .await
        .unwrap();
        let failed = app.process_primary_changes_for_test(changes).await;
        assert!(failed.is_err());
        assert_eq!(primary().await, old);
        sqlx::query("DROP TRIGGER reject_history")
            .execute(db)
            .await
            .unwrap();
        run().await;
        assert_eq!(primary().await, new);
        assert!(
            app.preview_primary_files(&title, &scryer_domain::ProfileSlot::main(), None, 1)
                .await
                .unwrap()
                .proposals
                .is_empty()
        );
        let history = app
            .list_title_history_for_title(
                &fixture.admin,
                &title.id,
                Some(&[scryer_domain::TitleHistoryEventType::PrimaryFileChanged]),
                10,
                0,
            )
            .await
            .unwrap();
        assert_eq!(history.records.len(), 1);
        let event: Value =
            serde_json::from_str(history.records[0].data_json.as_deref().unwrap()).unwrap();
        assert_eq!(event["data"]["previous_file_ids"], json!([old]));
        assert_eq!(event["data"]["file_id"], new);
        assert_eq!(event["data"]["automatic"], true);
        assert_eq!(
            event["data"]["previous_path"],
            preview.items[0].previous_path.as_deref().unwrap()
        );
        assert_eq!(
            event["data"]["selected_path"],
            preview.items[0].selected_path
        );
        assert!(pending.try_batch().is_none());
        let undo = r#"mutation($input: SetPrimaryMovieFileInput!) {
            setPrimaryMovieFile(input: $input) { id }
        }"#;
        let input = json!({"input": {
            "titleId": title.id, "fileId": old, "expectedPrimaryFileId": new
        }});
        let missing = fixture
            .run(
                undo,
                json!({"input": {
                    "titleId": title.id, "fileId": "gone", "expectedPrimaryFileId": new
                }}),
            )
            .await;
        assert_refusal(&missing, VALIDATION, "CATALOG_PRIMARY_UNDO_FILE_MISSING");
        let stale = fixture
            .run(
                undo,
                json!({"input": {
                    "titleId": title.id, "fileId": old, "expectedPrimaryFileId": "other"
                }}),
            )
            .await;
        assert_refusal(&stale, VALIDATION, "CATALOG_PRIMARY_UNDO_STALE");
        assert_eq!(primary().await, new);
        assert_no_errors(&fixture.run(undo, input.clone()).await);
        let replay = fixture.run(undo, input).await;
        assert_refusal(&replay, VALIDATION, "CATALOG_PRIMARY_UNDO_STALE");
        sqlx::raw_sql(
            "CREATE TRIGGER no_role_updates BEFORE UPDATE OF role ON media_files
            BEGIN SELECT RAISE(ABORT,'idle write'); END;
            CREATE TRIGGER no_event BEFORE INSERT ON domain_events
            BEGIN SELECT RAISE(ABORT,'idle history'); END;",
        )
        .execute(db)
        .await
        .unwrap();
        run().await;
        assert_eq!(primary().await, old);
        let pins = ctx
            .media_files
            .manual_primary_files(std::slice::from_ref(&old))
            .await
            .unwrap();
        assert!(pins[&old].1.contains(""));
        for name in ["first.mkv", "other.mkv", "first.srt"] {
            let bytes = tokio::fs::read(dir.path().join(name)).await.unwrap();
            assert_eq!(bytes, name.as_bytes());
        }
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM media_files WHERE title_id=?")
                .bind(&title.id)
                .fetch_one(db)
                .await
                .unwrap(),
            2
        );
    };
    tokio::time::timeout(std::time::Duration::from_secs(120), operation)
        .await
        .expect("automatic selection completes");
}

#[tokio::test]
async fn automatic_primary_uses_the_preview_for_editions_and_each_active_profile() {
    let operation = async {
        let ctx = TestContext::new().await;
        let fixture = ProfilesFixture::new(&ctx).await;
        let app = &fixture.app;
        let profile = scryer_application::builtin_4k_profile();
        app.save_quality_profile_settings(
            &fixture.admin,
            scryer_application::SaveQualityProfileSettings {
                global_profile_id: Some(profile.id.clone()),
                profiles: vec![profile, scryer_application::builtin_1080p_profile()],
                replace_existing: false,
                category_selections: vec![],
                global_scoring_persona: None,
                category_persona_selections: vec![],
            },
        )
        .await
        .unwrap();
        fixture.set_movie_template(PROFILE_MOVIE_TEMPLATE).await;
        let key = fixture.add_movie_profile().await;
        let added = scryer_domain::ProfileSlot::parse_added(&key).unwrap();
        let title = movie_title(&ctx, "Editions").await;
        let db = ctx.db.pool();
        let pending =
            std::sync::Arc::new(scryer_application::primary_files::PrimaryNotifications::default());
        ctx.media_files.watch_primary_changes(pending.clone());
        for (slot, edition) in [
            (scryer_domain::ProfileSlot::main(), "Extended"),
            (added.clone(), "Director's Cut"),
            (added.clone(), "Remaster"),
            (added.clone(), "Uncut"),
        ] {
            let id = ctx
                .media_files
                .insert_media_file(&InsertMediaFileInput {
                    title_id: title.id.clone(),
                    file_path: format!("/synthetic-quality-profiles/{}/{edition}.mkv", title.id),
                    size_bytes: 2_000_000_000,
                    role: MediaFileRole::Additional,
                    profile_slot: slot.clone(),
                    edition: Some(edition.into()),
                    ..Default::default()
                })
                .await
                .unwrap();
            let inserted = pending.next_batch().await;
            assert_eq!(inserted.files, std::slice::from_ref(&id));
            app.process_primary_changes_for_test(inserted)
                .await
                .unwrap();
            ctx.media_files
                .update_media_file_analysis(
                    &id,
                    MediaFileAnalysis {
                        video_height: Some(1080),
                        video_width: Some(1920),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
            let primary = async || {
                sqlx::query_scalar::<_,String>(
                "SELECT id FROM media_files WHERE title_id=? AND profile_slot=? AND role='primary' ORDER BY id"
            ).bind(&title.id).bind(slot.as_str()).fetch_all(db).await.unwrap()
            };
            let before = primary().await;
            let preview = app
                .preview_primary_files(&title, &slot, None, 1)
                .await
                .unwrap();
            let expected = match preview.proposals.as_slice() {
                [] => before,
                [one] => vec![one.proposed_file_id.clone()],
                _ => panic!("one scope per movie and profile"),
            };
            app.process_primary_changes_for_test(pending.next_batch().await)
                .await
                .unwrap();
            assert_eq!(primary().await, expected, "{edition}");
        }
        let counts = sqlx::query_as::<_, (i64,i64)>(
            "SELECT COUNT(*), COUNT(DISTINCT profile_slot) FROM media_files WHERE title_id=? AND role='primary'"
        ).bind(&title.id).fetch_one(db).await.unwrap();
        assert_eq!(counts, (2, 2));
    };
    tokio::time::timeout(std::time::Duration::from_secs(120), operation)
        .await
        .expect("edition comparisons complete");
}

#[tokio::test]
async fn automatic_primary_removal_rechecks_only_the_two_old_episode_links() {
    let operation = async {
        let ctx = TestContext::new().await;
        let fixture = ProfilesFixture::new(&ctx).await;
        let profile = scryer_application::builtin_1080p_profile();
        fixture
            .app
            .save_quality_profile_settings(
                &fixture.admin,
                scryer_application::SaveQualityProfileSettings {
                    global_profile_id: Some(profile.id.clone()),
                    profiles: vec![profile],
                    replace_existing: false,
                    category_selections: vec![],
                    global_scoring_persona: None,
                    category_persona_selections: vec![],
                },
            )
            .await
            .unwrap();
        let title = create_catalog_title(
            &ctx,
            "Two affected episodes",
            MediaFacet::Series,
            vec![],
            vec![],
            true,
        )
        .await;
        let old = seed_file(&ctx, &title, "removed.mkv", "").await;
        let kept = seed_file(&ctx, &title, "kept.mkv", "").await;
        ctx.media_files
            .update_media_file_analysis(
                &kept,
                MediaFileAnalysis {
                    video_height: Some(1080),
                    video_width: Some(1920),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let db = ctx.db.pool();
        sqlx::query("INSERT INTO episodes (id,title_id,episode_type,episode_number,created_at)
            VALUES ('one',?,'standard','1','2026-01-01T00:00:00Z'),('two',?,'standard','2','2026-01-01T00:00:00Z'),('other',?,'standard','3','2026-01-01T00:00:00Z')")
            .bind(&title.id).bind(&title.id).bind(&title.id).execute(db).await.unwrap();
        sqlx::query("INSERT INTO file_episode_map (file_id,episode_id,role) VALUES
            (?,'one','primary'),(?,'two','primary'),(?,'one','additional'),(?,'two','additional'),(?,'other','additional')")
            .bind(&old).bind(&old).bind(&kept).bind(&kept).bind(&kept).execute(db).await.unwrap();
        let pending =
            std::sync::Arc::new(scryer_application::primary_files::PrimaryNotifications::default());
        ctx.media_files.watch_primary_changes(pending.clone());
        ctx.media_files.delete_media_file(&old).await.unwrap();
        let changes = pending.next_batch().await;
        assert_eq!(changes.episodes.len(), 2);
        sqlx::raw_sql(
            "CREATE TRIGGER preserve_files BEFORE DELETE ON media_files
            BEGIN SELECT RAISE(ABORT,'removed a file'); END;
            CREATE TRIGGER preserve_links BEFORE DELETE ON file_episode_map
            BEGIN SELECT RAISE(ABORT,'removed a link'); END;",
        )
        .execute(db)
        .await
        .unwrap();
        fixture
            .app
            .process_primary_changes_for_test(changes)
            .await
            .unwrap();
        let roles = sqlx::query_as::<_, (String, String)>(
            "SELECT episode_id,role FROM file_episode_map WHERE file_id=? ORDER BY episode_id",
        )
        .bind(&kept)
        .fetch_all(db)
        .await
        .unwrap();
        assert_eq!(
            roles,
            vec![
                ("one".into(), "primary".into()),
                ("other".into(), "additional".into()),
                ("two".into(), "primary".into())
            ]
        );
        assert!(
            pending.try_batch().is_none(),
            "a role write must not enqueue another selection"
        );

        // Model a stale file scope after one episode moved to a different title.
        // The same file still covers a valid episode that needs a primary.
        let other = create_catalog_title(
            &ctx,
            "New episode owner",
            MediaFacet::Series,
            vec![],
            vec![],
            true,
        )
        .await;
        sqlx::query("UPDATE episodes SET title_id=? WHERE id='other'")
            .bind(&other.id)
            .execute(db)
            .await
            .unwrap();
        sqlx::query("UPDATE file_episode_map SET role='additional' WHERE episode_id='one'")
            .execute(db)
            .await
            .unwrap();
        fixture
            .app
            .process_primary_changes_for_test(scryer_application::primary_files::PrimaryChanges {
                files: vec![kept.clone()],
                ..Default::default()
            })
            .await
            .unwrap();
        let after_move = sqlx::query_as::<_, (String, String)>(
            "SELECT episode_id,role FROM file_episode_map WHERE file_id=? ORDER BY episode_id",
        )
        .bind(&kept)
        .fetch_all(db)
        .await
        .unwrap();
        assert_eq!(after_move, roles);
        sqlx::query("UPDATE episodes SET title_id=? WHERE id='other'")
            .bind(&title.id)
            .execute(db)
            .await
            .unwrap();

        // The explicit relink may remove its old link. Selection itself may
        // only update roles on the former and current episodes.
        sqlx::query("DROP TRIGGER preserve_links")
            .execute(db)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO episodes (id,title_id,episode_type,episode_number,created_at)
            VALUES ('new',?,'standard','4','2026-01-01T00:00:00Z')",
        )
        .bind(&title.id)
        .execute(db)
        .await
        .unwrap();
        let relinked = ctx
            .media_files
            .replace_file_episode_links(
                &kept,
                &["one".into(), "two".into(), "other".into()],
                &["new".into()],
            )
            .await
            .unwrap();
        assert_eq!(
            relinked,
            scryer_application::EpisodeLinkReplacement::Replaced
        );
        let changes = pending.next_batch().await;
        let affected = changes
            .episodes
            .iter()
            .map(String::as_str)
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(
            affected,
            std::collections::BTreeSet::from(["new", "one", "other", "two"])
        );
        fixture
            .app
            .process_primary_changes_for_test(changes)
            .await
            .unwrap();
        let final_links = sqlx::query_as::<_, (String, String)>(
            "SELECT episode_id,role FROM file_episode_map WHERE file_id=?",
        )
        .bind(&kept)
        .fetch_all(db)
        .await
        .unwrap();
        assert_eq!(final_links, vec![("new".into(), "primary".into())]);
    };
    tokio::time::timeout(std::time::Duration::from_secs(120), operation)
        .await
        .expect("episode selection completes");
}

#[tokio::test]
async fn manual_primary_is_durable_scoped_and_idempotent() {
    let operation = async {
        let ctx = TestContext::new().await;
        let fixture = ProfilesFixture::new(&ctx).await;
        let title = movie_title(&ctx, "Primary selection").await;
        let old = seed_file(&ctx, &title, "old.mkv", "").await;
        let id = seed_file(&ctx, &title, "chosen.mkv", "").await;
        let db = ctx.db.pool();
        sqlx::query("UPDATE media_files SET role = 'additional' WHERE id = ?")
            .bind(&id)
            .execute(db)
            .await
            .unwrap();
        sqlx::raw_sql(
            "CREATE TRIGGER no_path_updates BEFORE UPDATE OF file_path ON media_files
            BEGIN SELECT RAISE(ABORT,'path change'); END;
            CREATE TRIGGER no_download BEFORE INSERT ON download_submissions
            BEGIN SELECT RAISE(ABORT,'download'); END;",
        )
        .execute(db)
        .await
        .unwrap();
        let select = r#"mutation($title: ID!, $file: ID!) {
            setPrimaryMovieFile(input:{titleId:$title, fileId:$file}) { mediaFiles {id role manualPrimary} }
        }"#;
        let variables = json!({"title":title.id, "file":id});
        let viewer = fixture.restricted(&title.library_id, &[LibraryPermission::View]);
        let refused = fixture.run_as(&viewer, select, variables.clone()).await;
        assert!(refused["errors"].is_array(), "{refused}");
        let body = fixture.run(select, variables.clone()).await;
        assert_no_errors(&body);
        let files = body["data"]["setPrimaryMovieFile"]["mediaFiles"]
            .as_array()
            .unwrap();
        assert_eq!(files.len(), 2);
        for f in files {
            let chosen = f["id"] == id;
            assert_eq!(f["manualPrimary"], chosen);
            assert_eq!(f["role"], if chosen { "primary" } else { "additional" });
        }
        ctx.media_files
            .update_media_file_analysis(
                &id,
                MediaFileAnalysis {
                    video_height: Some(720),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        sqlx::raw_sql(
            "CREATE TRIGGER no_role_updates BEFORE UPDATE OF role ON media_files
            BEGIN SELECT RAISE(ABORT,'redundant role change'); END;
            CREATE TRIGGER no_choice_insert BEFORE INSERT ON ps_manual_primaries
            BEGIN SELECT RAISE(ABORT,'redundant pin'); END;
            CREATE TRIGGER no_choice_update BEFORE UPDATE ON ps_manual_primaries
            BEGIN SELECT RAISE(ABORT,'redundant pin update'); END;",
        )
        .execute(db)
        .await
        .unwrap();
        assert_no_errors(&fixture.run(select, variables.clone()).await);
        let history = fixture
            .app
            .list_title_history_for_title(
                &fixture.admin,
                &title.id,
                Some(&[scryer_domain::TitleHistoryEventType::PrimaryFileChanged]),
                10,
                0,
            )
            .await
            .unwrap();
        assert_eq!(history.records.len(), 1);
        let event = history.records[0].data_json.as_deref().unwrap();
        assert!(event.contains(&old) && event.contains(&id));
        let cleared = fixture.run(r#"mutation($title: ID!, $file: ID!) {
            clearManualPrimary(input:{titleId:$title, fileId:$file}) { mediaFiles { manualPrimary } }
        }"#,variables).await;
        assert_no_errors(&cleared);
        assert!(
            cleared["data"]["clearManualPrimary"]["mediaFiles"]
                .as_array()
                .unwrap()
                .iter()
                .all(|f| f["manualPrimary"] == false)
        );
    };
    tokio::time::timeout(std::time::Duration::from_secs(120), operation)
        .await
        .expect("manual selection completes");
}

#[tokio::test]
async fn series_movie_primary_selects_and_clears_only_the_displayed_link() {
    let operation = async {
        let ctx = TestContext::new().await;
        let fixture = ProfilesFixture::new(&ctx).await;
        let title = create_catalog_title(
            &ctx,
            "Violet Comets",
            MediaFacet::Anime,
            vec![],
            vec![],
            true,
        )
        .await;
        let other = create_catalog_title(
            &ctx,
            "Silver Tides",
            MediaFacet::Anime,
            vec![],
            vec![],
            true,
        )
        .await;
        let a =
            create_test_series_movie_link(&ctx, &title, "First Orbit", "8011111", None, None).await;
        let b =
            create_test_series_movie_link(&ctx, &title, "Next Orbit", "8011112", None, None).await;
        let foreign =
            create_test_series_movie_link(&ctx, &other, "New Tide", "8011113", None, None).await;
        let (first, second) = if a.id < b.id {
            (a.id, b.id)
        } else {
            (b.id, a.id)
        };
        let file = seed_file(&ctx, &title, "both.mkv", "").await;
        let set = "mutation($input: SetPrimaryMovieFileInput!) { setPrimaryMovieFile(input:$input) { id } }";
        let clear = "mutation($input: ClearManualPrimaryInput!) { clearManualPrimary(input:$input) { id } }";
        let implicit = json!({"input":{"titleId":title.id,"fileId":file}});
        let explicit =
            |id: &str| json!({"input":{"titleId":title.id,"fileId":file,"seriesMovieLinkId":id}});
        let read = r#"query($title: ID!, $first: ID!, $second: ID!) {
            title(id:$title) { mediaFiles {
                first: manualPrimary(seriesMovieLinkId:$first)
                second: manualPrimary(seriesMovieLinkId:$second)
            } }
        }"#;
        let variables = json!({"title":title.id,"first":first,"second":second});
        ctx.media_files
            .link_file_to_series_movie(&file, &first)
            .await
            .unwrap();
        for mutation in [set, clear] {
            let invalid = fixture.run(mutation, explicit(&second)).await;
            assert_refusal(&invalid, "NOT_FOUND", "CATALOG_SERIES_MOVIE_LINK_NOT_FOUND");
            assert_no_errors(&fixture.run(mutation, implicit.clone()).await);
        }
        ctx.media_files
            .link_file_to_series_movie(&file, &second)
            .await
            .unwrap();
        assert_no_errors(&fixture.run(set, explicit(&second)).await);
        let body = fixture.run(read, variables.clone()).await;
        assert_no_errors(&body);
        assert_eq!(
            body["data"]["title"]["mediaFiles"][0],
            json!({"first":false,"second":true})
        );
        assert_no_errors(&fixture.run(set, explicit(&first)).await);
        for mutation in [set, clear] {
            let ambiguous = fixture.run(mutation, implicit.clone()).await;
            assert_refusal(
                &ambiguous,
                VALIDATION,
                "CATALOG_PRIMARY_SERIES_MOVIE_LINK_REQUIRED",
            );
        }
        assert_no_errors(&fixture.run(clear, explicit(&second)).await);
        let body = fixture.run(read, variables).await;
        assert_no_errors(&body);
        assert_eq!(
            body["data"]["title"]["mediaFiles"][0],
            json!({"first":true,"second":false})
        );

        // Even an existing mapping cannot authorize a link owned by another series.
        sqlx::query(
            "INSERT INTO file_series_movie_link_map (file_id,series_movie_link_id) VALUES (?,?)",
        )
        .bind(&file)
        .bind(&foreign.id)
        .execute(ctx.db.pool())
        .await
        .unwrap();
        for mutation in [set, clear] {
            let invalid = fixture.run(mutation, explicit(&foreign.id)).await;
            assert_refusal(&invalid, "NOT_FOUND", "CATALOG_SERIES_MOVIE_LINK_NOT_FOUND");
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(120), operation)
        .await
        .expect("series movie selection completes");
}

#[tokio::test]
async fn episode_primary_changes_only_the_requested_link_and_expires_on_removal() {
    let operation = async {
        let ctx = TestContext::new().await;
        let fixture = ProfilesFixture::new(&ctx).await;
        let title =
            create_catalog_title(&ctx, "Two links", MediaFacet::Series, vec![], vec![], true).await;
        let old = seed_file(&ctx, &title, "old.mkv", "").await;
        let new = seed_file(&ctx, &title, "new.mkv", "").await;
        let db = ctx.db.pool();
        sqlx::query("INSERT INTO episodes (id,title_id,episode_type,episode_number,created_at)
            VALUES ('ep1',?,'standard','1','2026-01-01T00:00:00Z'),('ep2',?,'standard','2','2026-01-01T00:00:00Z')")
            .bind(&title.id).bind(&title.id).execute(db).await.unwrap();
        sqlx::query("INSERT INTO file_episode_map (file_id,episode_id,role)
            VALUES (?,'ep1','primary'),(?,'ep2','primary'),(?,'ep1','additional'),(?,'ep2','additional')")
            .bind(&old).bind(&old).bind(&new).bind(&new).execute(db).await.unwrap();
        let body = fixture
            .run(
                r#"mutation($title: ID!, $file: ID!) {
            setPrimaryEpisodeFile(input:{titleId:$title, episodeId:"ep2", fileId:$file}) { id }
        }"#,
                json!({"title":title.id,"file":new}),
            )
            .await;
        assert_no_errors(&body);
        let roles: Vec<String> = sqlx::query_scalar(
            "SELECT file_id FROM file_episode_map WHERE role='primary'
            AND episode_id IN ('ep1','ep2') ORDER BY episode_id",
        )
        .fetch_all(db)
        .await
        .unwrap();
        assert_eq!(roles, vec![old.clone(), new.clone()]);
        let undo = r#"mutation($input: SetPrimaryEpisodeFileInput!) {
            setPrimaryEpisodeFile(input: $input) { id }
        }"#;
        let stale = fixture
            .run(
                undo,
                json!({"input": {
                    "titleId":title.id,"fileId":old,"episodeId":"ep1","expectedPrimaryFileId":new
                }}),
            )
            .await;
        assert_refusal(&stale, VALIDATION, "CATALOG_PRIMARY_UNDO_STALE");
        let choices = ctx
            .media_files
            .manual_primary_files(std::slice::from_ref(&new))
            .await
            .unwrap();
        assert_eq!(
            choices[&new].1,
            [String::from("episode:ep2")]
                .into_iter()
                .collect::<std::collections::HashSet<_>>()
        );
        ctx.media_files.delete_media_file(&new).await.unwrap();
        let pins: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM ps_manual_primaries WHERE file_id=?")
                .bind(&new)
                .fetch_one(db)
                .await
                .unwrap();
        assert_eq!(pins, 0);
    };
    tokio::time::timeout(std::time::Duration::from_secs(120), operation)
        .await
        .expect("episode selection completes");
}

#[tokio::test]
async fn primary_preview_batches_files_and_never_writes_roles() {
    use tracing_subscriber::layer::SubscriberExt;
    let counter = super::duration_suspects::Statements::default();
    tracing::subscriber::set_global_default(tracing_subscriber::registry().with(counter.clone()))
        .unwrap();
    let operation = async {
        let ctx = TestContext::new().await;
        // The preview scores with the title's profile, so one must be chosen.
        seed_typed_settings_definitions(&ctx).await;
        let actor = ctx.app.find_or_create_default_user().await.unwrap();
        let profile = scryer_application::builtin_1080p_profile();
        ctx.app
            .save_quality_profile_settings(
                &actor,
                scryer_application::SaveQualityProfileSettings {
                    global_profile_id: Some(profile.id.clone()),
                    profiles: vec![profile],
                    replace_existing: false,
                    category_selections: vec![],
                    global_scoring_persona: None,
                    category_persona_selections: vec![],
                },
            )
            .await
            .unwrap();
        let title = movie_title(&ctx, "Preview page").await;
        let old = seed_file(&ctx, &title, "old.mkv", "").await;
        let db = ctx.db.pool();
        sqlx::raw_sql(
            "CREATE TRIGGER no_role_updates BEFORE UPDATE ON media_files
            BEGIN SELECT RAISE(ABORT,'preview wrote a role'); END;
            CREATE TRIGGER no_pins BEFORE INSERT ON ps_manual_primaries
            BEGIN SELECT RAISE(ABORT,'preview wrote a preference'); END;",
        )
        .execute(db)
        .await
        .unwrap();
        let slot = scryer_domain::ProfileSlot::main();
        let count = async || {
            let before = counter.get();
            let page = ctx
                .app
                .preview_primary_files(&title, &slot, None, 20)
                .await
                .unwrap();
            let statements = counter.get() - before;
            assert_eq!(page.proposals.len(), 1);
            assert_eq!(
                page.proposals[0].current_file_id.as_deref(),
                Some(old.as_str())
            );
            assert!(page.next_cursor.is_none());
            statements
        };
        let insert = async |start: i64, end: i64| {
            sqlx::query("WITH RECURSIVE files(n) AS (SELECT ? UNION ALL SELECT n+1 FROM files WHERE n < ?)
                INSERT INTO media_files (id,title_id,file_path,size_bytes,role,scan_status,created_at,video_height,video_width,resolution)
                SELECT 'batch-' || n,?, '/synthetic-quality-profiles/' || ? || '/' || n || '.mkv',
                    1000000000,'additional','scanned','2026-01-01T00:00:00Z',1080,1920,'1080P' FROM files")
                .bind(start).bind(end).bind(&title.id).bind(&title.id).execute(db).await.unwrap();
        };
        insert(1, 1).await;
        count().await;
        let small = count().await;
        insert(2, 500).await;
        assert!(small > 0);
        assert_eq!(count().await, small);
    };
    tokio::time::timeout(std::time::Duration::from_secs(120), operation)
        .await
        .expect("batched preview completes");
}

/// Every file of every listed title gets its quality profile from one read
/// of the titles' added quality profiles, however many files there are.
#[tokio::test]
async fn files_name_their_quality_profile_from_one_read_per_request() {
    let ctx = TestContext::new().await;
    let fixture = ProfilesFixture::new(&ctx).await;
    fixture.set_movie_template(PROFILE_MOVIE_TEMPLATE).await;
    let key = fixture.add_movie_profile().await;
    let mut titles = Vec::new();
    for index in 0..3 {
        let title = movie_title(&ctx, &format!("Synthetic Profile Film {index}")).await;
        seed_file(&ctx, &title, "main.mkv", "").await;
        seed_file(&ctx, &title, "added.mkv", &key).await;
        titles.push(title);
    }

    let query = r#"query {
        titles(facet: MOVIE) {
            items {
                id
                mediaFiles {
                    filePath
                    qualityProfile {
                        key isMain qualityProfileName titleHasMultipleQualityProfiles
                    }
                }
            }
        }
    }"#;
    fixture.title_rows_reads.store(0, Ordering::SeqCst);
    let body = fixture.run(query, json!({})).await;
    assert_no_errors(&body);
    assert_eq!(
        fixture.title_rows_reads.load(Ordering::SeqCst),
        1,
        "one read for every title's files: {body}"
    );
    let items = body["data"]["titles"]["items"].as_array().expect("titles");
    let mut seen = 0;
    for item in items {
        for file in item["mediaFiles"].as_array().expect("files") {
            let profile = &file["qualityProfile"];
            let path = file["filePath"].as_str().expect("path");
            assert_eq!(profile["titleHasMultipleQualityProfiles"], true, "{file}");
            assert!(profile["qualityProfileName"].is_string(), "{file}");
            if path.ends_with("added.mkv") {
                assert_eq!(profile["key"], key.as_str());
                assert_eq!(profile["isMain"], false);
            } else {
                assert_eq!(profile["key"], "");
                assert_eq!(profile["isMain"], true);
            }
            seen += 1;
        }
    }
    assert_eq!(seen, 6, "{body}");

    // The same query without the new fields reads nothing of the kind.
    fixture.title_rows_reads.store(0, Ordering::SeqCst);
    let plain = fixture
        .run(
            "query { titles(facet: MOVIE) { items { id mediaFiles { filePath } } } }",
            json!({}),
        )
        .await;
    assert_no_errors(&plain);
    assert_eq!(fixture.title_rows_reads.load(Ordering::SeqCst), 0);
}

/// With no added quality profile anywhere, a title shows only its main one
/// and nothing reads added quality profiles, selected or not.
#[tokio::test]
async fn a_main_only_title_reads_nothing_more() {
    let ctx = TestContext::new().await;
    let fixture = ProfilesFixture::new(&ctx).await;
    let title = movie_title(&ctx, "Synthetic Single Profile Film").await;
    seed_file(&ctx, &title, "main.mkv", "").await;

    fixture.title_rows_reads.store(0, Ordering::SeqCst);
    let body = fixture
        .run(
            r#"query($id: ID!) {
                title(id: $id) {
                    qualityProfiles { key isMain origin enabled qualityProfileId }
                    mediaFiles { qualityProfile { key isMain titleHasMultipleQualityProfiles } }
                }
            }"#,
            json!({"id": title.id}),
        )
        .await;
    assert_no_errors(&body);
    assert_eq!(fixture.title_rows_reads.load(Ordering::SeqCst), 0);
    assert_eq!(
        body["data"]["title"]["qualityProfiles"],
        json!([{"key": "", "isMain": true, "origin": "MAIN", "enabled": true, "qualityProfileId": null}])
    );
    assert_eq!(
        body["data"]["title"]["mediaFiles"][0]["qualityProfile"],
        json!({"key": "", "isMain": true, "titleHasMultipleQualityProfiles": false})
    );
}

#[tokio::test]
async fn moving_a_file_to_another_quality_profile_refuses_with_codes() {
    let ctx = TestContext::new().await;
    let fixture = ProfilesFixture::new(&ctx).await;
    fixture.set_movie_template(PROFILE_MOVIE_TEMPLATE).await;
    let key = fixture.add_movie_profile().await;
    let title = movie_title(&ctx, "Synthetic Move Film").await;
    let file_id = seed_file(&ctx, &title, "main.mkv", "").await;

    let same = fixture
        .run(
            MOVE_FILE,
            json!({"input": {"mediaFileId": file_id, "qualityProfileKey": ""}}),
        )
        .await;
    assert_refusal(&same, VALIDATION, "MEDIA_FILE_PROFILE_MOVE_SAME_PROFILE");

    let not_on_title = fixture
        .run(
            MOVE_FILE,
            json!({"input": {
                "mediaFileId": file_id,
                "qualityProfileKey": scryer_domain::ProfileSlot::new_added().as_str(),
            }}),
        )
        .await;
    assert_refusal(
        &not_on_title,
        VALIDATION,
        "MEDIA_FILE_PROFILE_MOVE_PROFILE_NOT_ON_TITLE",
    );

    let malformed = fixture
        .run(
            MOVE_FILE,
            json!({"input": {"mediaFileId": file_id, "qualityProfileKey": "slot-1"}}),
        )
        .await;
    assert_refusal(&malformed, VALIDATION, "PROFILE_SLOTS_INVALID_KEY");

    let viewer = fixture.restricted(&title.library_id, &[LibraryPermission::View]);
    let refused = fixture
        .run_as(
            &viewer,
            MOVE_FILE,
            json!({"input": {"mediaFileId": file_id, "qualityProfileKey": key}}),
        )
        .await;
    assert_refusal(&refused, DENIED, LIBRARY_DENIED);
    let files = ctx
        .media_files
        .list_media_files_for_title(&title.id)
        .await
        .expect("list files");
    assert!(files.iter().all(|file| file.profile_slot.is_main()));
}

/// A file moves to the added quality profile, takes the name that profile
/// renders, and the result says what changed. The film has no collection, as
/// one linked by hand does.
#[cfg(unix)]
#[tokio::test]
async fn a_file_moves_to_another_quality_profile() {
    let mut ctx = TestContext::new().await;
    ctx.app = ctx.app.with_test_overrides(|builder| {
        builder.with_library_renamer(std::sync::Arc::new(FileSystemLibraryRenamer::new()))
    });
    let fixture = ProfilesFixture::new(&ctx).await;
    fixture.set_movie_template(PROFILE_MOVIE_TEMPLATE).await;
    let key = fixture.add_movie_profile().await;
    let base = std::fs::canonicalize(std::env::temp_dir()).expect("temp dir");
    let media_root = tempfile::tempdir_in(base).expect("media root");
    configure_default_library_root(&ctx, MediaFacet::Movie, media_root.path()).await;
    let title = movie_title(&ctx, "Synthetic Moving Film").await;
    let title_dir = media_root.path().join("Synthetic Moving Film (2024)");
    std::fs::create_dir_all(&title_dir).expect("title folder");
    set_title_folder_path(&ctx, &title.id, &title_dir).await;
    let path = title_dir.join("Synthetic Moving Film (2024) - 1080P.mkv");
    std::fs::write(&path, b"synthetic film").expect("write file");
    let file_id = ctx
        .media_files
        .insert_media_file(&InsertMediaFileInput {
            title_id: title.id.clone(),
            file_path: path.to_string_lossy().into_owned(),
            size_bytes: 14,
            role: scryer_application::MediaFileRole::Primary,
            quality_label: Some("1080P".to_string()),
            ..Default::default()
        })
        .await
        .expect("insert file");

    let moved = fixture
        .run(
            MOVE_FILE,
            json!({"input": {"mediaFileId": file_id, "qualityProfileKey": key}}),
        )
        .await;
    assert_no_errors(&moved);
    let result = &moved["data"]["moveMediaFileToQualityProfile"];
    assert_eq!(result["previousQualityProfileKey"], "", "{moved}");
    assert_eq!(result["previousPath"], path.to_string_lossy().as_ref());
    assert_eq!(result["arrivedAsPrimary"], true);
    assert_eq!(result["leftPrimary"], true);
    assert_eq!(result["file"]["qualityProfile"]["key"], key.as_str());
    assert_eq!(result["file"]["qualityProfile"]["isMain"], false);
    let new_path = result["file"]["filePath"].as_str().expect("new path");
    // Nothing is deleted: the file is on disk where the catalog says.
    assert_ne!(new_path, path.to_string_lossy(), "{moved}");
    assert_eq!(
        std::fs::read(new_path).expect("moved file"),
        b"synthetic film"
    );
    assert!(!path.exists(), "{moved}");
}

#[tokio::test]
async fn searches_and_imports_name_a_quality_profile_the_title_has() {
    let ctx = TestContext::new().await;
    let fixture = ProfilesFixture::new(&ctx).await;
    fixture.set_movie_template(PROFILE_MOVIE_TEMPLATE).await;
    let key = fixture.add_movie_profile().await;
    let title = movie_title(&ctx, "Synthetic Search Film").await;

    // Only an automatic search takes a quality profile.
    let wanted = fixture
        .run(
            TRIGGER_SEARCH,
            json!({"input": {"titleId": title.id, "qualityProfileKey": key}}),
        )
        .await;
    assert_refusal(&wanted, VALIDATION, "INTERFACE_ACQUISITION_SCOPE_INVALID");
    let unknown = fixture
        .run(
            TRIGGER_SEARCH,
            json!({"input": {
                "intent": "AUTOMATIC",
                "titleId": title.id,
                "qualityProfileKey": scryer_domain::ProfileSlot::new_added().as_str(),
            }}),
        )
        .await;
    assert_refusal(&unknown, VALIDATION, "PROFILE_SLOTS_UNKNOWN_KEY");

    let interactive = fixture
        .run(
            r#"mutation($input: SearchReleasesInput!) {
                startInteractiveReleaseSearch(input: $input) { id }
            }"#,
            json!({"input": {
                "titleId": title.id,
                "qualityProfileKey": scryer_domain::ProfileSlot::new_added().as_str(),
            }}),
        )
        .await;
    assert_refusal(&interactive, VALIDATION, "PROFILE_SLOTS_UNKNOWN_KEY");

    let one_shot = fixture
        .run(
            r#"query($input: SearchReleasesInput!) { searchReleases(input: $input) { title } }"#,
            json!({"input": {"titleId": title.id, "qualityProfileKey": key}}),
        )
        .await;
    assert_refusal(
        &one_shot,
        VALIDATION,
        "INTERFACE_RELEASE_SEARCH_QUALITY_PROFILE_UNSUPPORTED",
    );

    let import = fixture
        .run(
            r#"mutation($input: QueueManualImportInput!) {
                queueManualImport(input: $input) { __typename }
            }"#,
            json!({"input": {
                "selectionId": "synthetic-selection",
                "files": [{"candidateId": "candidate-1", "qualityProfileKey": "slot-1"}],
            }}),
        )
        .await;
    assert_refusal(&import, VALIDATION, "PROFILE_SLOTS_INVALID_KEY");
}

/// An automatic search for a title reaches each of its quality profiles, or
/// only the one it names.
#[tokio::test]
async fn an_automatic_search_acts_on_the_quality_profile_it_names() {
    let ctx = TestContext::new().await;
    let fixture = ProfilesFixture::new(&ctx).await;
    fixture.set_movie_template(PROFILE_MOVIE_TEMPLATE).await;
    let key = fixture.add_movie_profile().await;
    let title = movie_title(&ctx, "Synthetic Named Search Film").await;

    // Each search runs to its end before the next starts, since a title takes
    // one search at a time.
    let total = async |body: &Value| {
        assert_no_errors(body);
        let job = &body["data"]["triggerAcquisitionSearch"];
        let id = job["id"].as_str().expect("job id").to_string();
        // The search publishes terminal state before dropping its admission guard.
        let polled = tokio::time::timeout(crate::common::WAIT_UNTIL_TIMEOUT, async {
            fixture.app.wait_for_acquisition_search_admission().await;
            fixture
                .run(
                    "query($id: ID!) { acquisitionSearchJob(id: $id) { finishedAt } }",
                    json!({"id": id}),
                )
                .await
        })
        .await
        .expect("search should release admission");
        assert_no_errors(&polled);
        assert!(
            polled["data"]["acquisitionSearchJob"]["finishedAt"].is_string(),
            "{polled}"
        );
        job["total"].as_i64().expect("total")
    };
    let every = fixture
        .run(
            TRIGGER_SEARCH,
            json!({"input": {"intent": "AUTOMATIC", "titleId": title.id}}),
        )
        .await;
    assert_eq!(total(&every).await, 2, "{every}");
    let named = fixture
        .run(
            TRIGGER_SEARCH,
            json!({"input": {"intent": "AUTOMATIC", "titleId": title.id, "qualityProfileKey": key}}),
        )
        .await;
    assert_eq!(total(&named).await, 1, "{named}");

    // With the added profile switched off for this title, the key no longer
    // names one of its profiles and the main one is all that is left.
    let off = fixture
        .run(
            SET_TITLE_CHOICE,
            json!({"input": {"titleId": title.id, "key": key, "enabled": false}}),
        )
        .await;
    assert_no_errors(&off);
    let switched_off = fixture
        .run(
            TRIGGER_SEARCH,
            json!({"input": {"intent": "AUTOMATIC", "titleId": title.id, "qualityProfileKey": key}}),
        )
        .await;
    assert_refusal(&switched_off, VALIDATION, "PROFILE_SLOTS_UNKNOWN_KEY");
    let main_only = fixture
        .run(
            TRIGGER_SEARCH,
            json!({"input": {"intent": "AUTOMATIC", "titleId": title.id}}),
        )
        .await;
    assert_eq!(total(&main_only).await, 1, "{main_only}");
}

/// A key belongs to the library that adds it: a title of another library
/// refuses it for a choice, a move and a search.
#[tokio::test]
async fn a_key_from_another_library_is_refused_on_a_title() {
    let ctx = TestContext::new().await;
    let fixture = ProfilesFixture::new(&ctx).await;
    fixture.set_movie_template(PROFILE_MOVIE_TEMPLATE).await;
    let movie_key = fixture.add_movie_profile().await;
    let series = create_catalog_title(
        &ctx,
        "Synthetic Other Library Series",
        MediaFacet::Series,
        vec![],
        vec![],
        true,
    )
    .await;
    let file_id = seed_file(&ctx, &series, "main.mkv", "").await;

    let choice = fixture
        .run(
            SET_TITLE_CHOICE,
            json!({"input": {"titleId": series.id, "key": movie_key, "enabled": true}}),
        )
        .await;
    assert_refusal(&choice, VALIDATION, "PROFILE_SLOTS_UNKNOWN_KEY");
    let moved = fixture
        .run(
            MOVE_FILE,
            json!({"input": {"mediaFileId": file_id, "qualityProfileKey": movie_key}}),
        )
        .await;
    assert_refusal(
        &moved,
        VALIDATION,
        "MEDIA_FILE_PROFILE_MOVE_PROFILE_NOT_ON_TITLE",
    );
    let search = fixture
        .run(
            TRIGGER_SEARCH,
            json!({"input": {
                "intent": "AUTOMATIC",
                "titleId": series.id,
                "qualityProfileKey": movie_key,
            }}),
        )
        .await;
    assert_refusal(&search, VALIDATION, "PROFILE_SLOTS_UNKNOWN_KEY");
    let files = ctx
        .media_files
        .list_media_files_for_title(&series.id)
        .await
        .expect("list files");
    assert!(files.iter().all(|file| file.profile_slot.is_main()));
}
