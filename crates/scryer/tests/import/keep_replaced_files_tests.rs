//! Imports into a library that keeps the files an upgrade replaces: the
//! replaced file stays on disk and in the catalog as an additional file of
//! its quality profile, the new file takes its role, and nothing is recycled,
//! deleted or written over.

use super::*;

/// Turn "keep replaced files" on for `library_id`, stored as the library
/// settings save stores it.
async fn keep_replaced_files(ctx: &TestContext, library_id: &str) {
    ctx.settings_store
        .batch_ensure_setting_definitions(vec![SettingDefinitionSeed {
            category: "media".into(),
            scope: "system".into(),
            key_name: scryer_application::IMPORT_KEEP_REPLACED_FILES_KEY.into(),
            data_type: "boolean".into(),
            default_value_json: "false".into(),
            is_sensitive: false,
            validation_json: None,
        }])
        .await
        .expect("seed the keep-replaced-files definition");
    ctx.settings_store
        .upsert_setting_value(
            "system",
            scryer_application::IMPORT_KEEP_REPLACED_FILES_KEY,
            Some(library_id.to_string()),
            "true",
            "test",
            None,
        )
        .await
        .expect("turn keep-replaced-files on");
}

/// Files in and beside the title folder that no import owns, with their
/// bytes, to prove an upgrade left them alone.
fn unrelated_files(library_root: &Path, title_folder: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let other_title = library_root.join("Unrelated Title (1990)");
    std::fs::create_dir_all(title_folder).expect("create the title folder");
    std::fs::create_dir_all(&other_title).expect("create another title's folder");
    [
        (title_folder.join("notes.txt"), "the operator's own note"),
        (
            title_folder.join("Uncataloged.Copy.mkv"),
            "no row names this",
        ),
        (
            other_title.join("Unrelated Title (1990).mkv"),
            "another title's file",
        ),
    ]
    .into_iter()
    .map(|(path, bytes)| {
        std::fs::write(&path, bytes).expect("write an unrelated file");
        (path, bytes.as_bytes().to_vec())
    })
    .collect()
}

fn assert_untouched(files: &[(PathBuf, Vec<u8>)]) {
    for (path, bytes) in files {
        assert_eq!(
            &std::fs::read(path)
                .unwrap_or_else(|error| panic!("{} is gone: {error}", path.display())),
            bytes,
            "{} changed",
            path.display()
        );
    }
}

/// No name an upgrade stages or backs a file up under is left in `folder`.
fn assert_no_upgrade_staging(folder: &Path) {
    for entry in std::fs::read_dir(folder).expect("list the title folder") {
        let name = entry.expect("entry").file_name();
        assert!(
            !name.to_string_lossy().starts_with(".scry"),
            "{name:?} was left behind"
        );
    }
}

/// A movie upgrade in a library that keeps replaced files leaves the old
/// file where it is as an additional file. The new file is the title's only
/// primary, nothing is recycled, and files the import does not own are not
/// touched.
#[tokio::test]
async fn a_movie_upgrade_keeps_the_replaced_file_as_an_additional_file() {
    let ctx = TestContext::new().await;
    let user = ctx.app.find_or_create_default_user().await.unwrap();
    let dest_root = tempfile::tempdir().expect("dest tempdir");
    let title = add_movie_title(
        &ctx,
        "title-kept-movie-upgrade",
        "Two Key Movie",
        dest_root.path().to_str().unwrap(),
    )
    .await;
    let app = app_with_real_imports(&ctx).await;
    keep_replaced_files(&ctx, &movie_library_id()).await;
    let folder = dest_root.path().join("Two Key Movie (2024)");
    let unrelated = unrelated_files(dest_root.path(), &folder);
    let old_path = folder.join("Main Copy.mkv");
    let old_file = seed_profile_file(
        &ctx,
        &title,
        &old_path,
        720,
        scryer_application::MediaFileRole::Primary,
        &ProfileSlot::main(),
        None,
    )
    .await;
    seed_profile_scope(
        &ctx,
        &title,
        None,
        None,
        AcquisitionScopeStatus::Grabbed,
        &ProfileSlot::main(),
    )
    .await;
    let old_bytes = std::fs::read(&old_path).expect("read the old file");

    let source_dir = tempfile::tempdir().expect("source tempdir");
    let source = copy_import_fixture(
        source_dir.path(),
        1080,
        "Two.Key.Movie.2024.1080p.WEB-DL.H264.mkv",
    );
    let new_bytes = std::fs::read(&source).expect("read the download");
    let completed = scryer_completed(
        "dl-kept-movie-upgrade",
        source_dir.path().to_str().unwrap(),
        &title.id,
        "movie",
    );
    record_movie_grab_submission(
        &ctx,
        &completed,
        &title,
        "Two.Key.Movie.2024.1080p.WEB-DL.H264-GRP",
    )
    .await;

    let result = import_completed_download(&app, &user, &completed)
        .await
        .expect("import completed download");

    assert_eq!(result.decision, ImportDecision::Imported, "{result:?}");
    assert!(result.upgrade, "{result:?}");
    assert_eq!(
        result.upgrade_previous_path, None,
        "the replaced file left no path: {result:?}"
    );
    let dest = result.dest_path.clone().expect("dest path");
    assert_ne!(dest, old_path.to_string_lossy());
    assert_eq!(std::fs::read(&dest).expect("read the new file"), new_bytes);
    assert_eq!(
        std::fs::read(&old_path).expect("the replaced file is still there"),
        old_bytes
    );
    assert_untouched(&unrelated);
    assert_no_upgrade_staging(&folder);
    assert_nothing_recycled(&ctx, &app).await;

    let files = title_files(&ctx, &title).await;
    assert_eq!(files.len(), 2, "{files:#?}");
    let replacement = files
        .iter()
        .find(|file| file.file_path == dest)
        .expect("the replacement row");
    assert_eq!(replacement.role, scryer_application::MediaFileRole::Primary);
    assert!(replacement.profile_slot.is_main());
    let kept = file_by_id(&files, &old_file);
    assert_eq!(kept.role, scryer_application::MediaFileRole::Additional);
    assert_eq!(kept.file_path, old_path.to_string_lossy());
    assert!(kept.profile_slot.is_main());
}

/// When the import would give the new file the old file's own name, it takes
/// a name of its own beside it instead. The old file keeps its name and its
/// bytes: nothing is written over, moved aside or renamed.
#[tokio::test]
async fn a_movie_upgrade_onto_the_replaced_files_name_takes_its_own_name() {
    let ctx = TestContext::new().await;
    let user = ctx.app.find_or_create_default_user().await.unwrap();
    let dest_root = tempfile::tempdir().expect("dest tempdir");
    let title = add_movie_title(
        &ctx,
        "title-kept-movie-same-name",
        "Two Key Movie",
        dest_root.path().to_str().unwrap(),
    )
    .await;
    // Without renaming the new file keeps the download's name, which is the
    // old file's.
    disable_rename(&ctx, MediaFacet::Movie).await;
    let app = app_with_real_imports(&ctx).await;
    keep_replaced_files(&ctx, &movie_library_id()).await;
    let folder = dest_root.path().join("Two Key Movie (2024)");
    let unrelated = unrelated_files(dest_root.path(), &folder);
    let shared_name = "Two.Key.Movie.2024.mkv";
    let old_path = folder.join(shared_name);
    let old_file = seed_profile_file(
        &ctx,
        &title,
        &old_path,
        720,
        scryer_application::MediaFileRole::Primary,
        &ProfileSlot::main(),
        None,
    )
    .await;
    seed_profile_scope(
        &ctx,
        &title,
        None,
        None,
        AcquisitionScopeStatus::Grabbed,
        &ProfileSlot::main(),
    )
    .await;
    let old_bytes = std::fs::read(&old_path).expect("read the old file");

    let source_dir = tempfile::tempdir().expect("source tempdir");
    let source = copy_import_fixture(source_dir.path(), 1080, shared_name);
    let new_bytes = std::fs::read(&source).expect("read the download");
    assert_ne!(old_bytes, new_bytes, "the two files differ");
    let completed = scryer_completed(
        "dl-kept-movie-same-name",
        source_dir.path().to_str().unwrap(),
        &title.id,
        "movie",
    );
    record_movie_grab_submission(
        &ctx,
        &completed,
        &title,
        "Two.Key.Movie.2024.1080p.WEB-DL.H264-GRP",
    )
    .await;

    let result = import_completed_download(&app, &user, &completed)
        .await
        .expect("import completed download");

    assert_eq!(result.decision, ImportDecision::Imported, "{result:?}");
    assert!(result.upgrade, "{result:?}");
    let dest = PathBuf::from(result.dest_path.clone().expect("dest path"));
    assert_ne!(dest, old_path, "the new file has a path of its own");
    assert_eq!(dest.parent(), old_path.parent());
    let dest_name = dest.file_name().unwrap().to_string_lossy().into_owned();
    assert!(
        dest_name.starts_with("Two.Key.Movie.2024 - ") && dest_name.ends_with(".mkv"),
        "{dest_name}"
    );
    assert_eq!(std::fs::read(&dest).expect("read the new file"), new_bytes);
    assert_eq!(
        std::fs::read(&old_path).expect("the replaced file keeps its name"),
        old_bytes,
        "the replaced file was not written over"
    );
    assert_untouched(&unrelated);
    assert_no_upgrade_staging(&folder);
    assert_nothing_recycled(&ctx, &app).await;

    let files = title_files(&ctx, &title).await;
    assert_eq!(files.len(), 2, "{files:#?}");
    let kept = file_by_id(&files, &old_file);
    assert_eq!(kept.role, scryer_application::MediaFileRole::Additional);
    assert_eq!(kept.file_path, old_path.to_string_lossy());
    let replacement = files
        .iter()
        .find(|file| file.id != old_file)
        .expect("the replacement row");
    assert_eq!(replacement.role, scryer_application::MediaFileRole::Primary);
    assert_eq!(replacement.file_path, dest.to_string_lossy());
}

/// A two-episode file that upgrades two single-episode primaries takes both
/// episodes' primary role, and both replaced files stay as additional files
/// of their episodes. None of them is cleaned up as superseded.
#[tokio::test]
async fn a_multi_episode_upgrade_keeps_every_episode_file_it_replaces() {
    let show = two_profile_show("title-kept-multi-episode-upgrade").await;
    let ctx = &show.ctx;
    keep_replaced_files(ctx, &series_library_id()).await;
    let old_e01 = show_folder(&show).join("Main E01.mkv");
    let old_e02 = show_folder(&show).join("Main E02.mkv");
    let mut old_files = Vec::new();
    for (path, episode) in [(&old_e01, &show.episode_1), (&old_e02, &show.episode_2)] {
        let file_id = seed_profile_file(
            ctx,
            &show.title,
            path,
            720,
            scryer_application::MediaFileRole::Primary,
            &ProfileSlot::main(),
            Some(episode),
        )
        .await;
        seed_profile_scope(
            ctx,
            &show.title,
            Some(episode),
            None,
            AcquisitionScopeStatus::Grabbed,
            &ProfileSlot::main(),
        )
        .await;
        old_files.push((
            file_id,
            episode.id.clone(),
            path.clone(),
            std::fs::read(path).expect("read the old episode file"),
        ));
    }

    let source_dir = tempfile::tempdir().expect("source tempdir");
    let source = copy_import_fixture(
        source_dir.path(),
        1080,
        "Two.Key.Show.S01E01E02.1080p.WEB-DL.H264.mkv",
    );
    pad_file_past_series_sample_threshold(&source);
    let completed = scryer_completed(
        "dl-kept-multi-episode-upgrade",
        source_dir.path().to_str().unwrap(),
        &show.title.id,
        "series",
    );
    record_grab_submission(
        ctx,
        &completed,
        &show.title,
        "Two.Key.Show.S01E01E02.1080p.WEB-DL.H264-GRP",
        "series",
        SubmissionScope::EpisodeSet {
            episode_ids: vec![show.episode_1.id.clone(), show.episode_2.id.clone()],
        },
    )
    .await;

    let result = import_completed_download(&show.app, &show.user, &completed)
        .await
        .expect("import completed download");

    assert_eq!(result.decision, ImportDecision::Imported, "{result:?}");
    assert_nothing_recycled(ctx, &show.app).await;
    assert_no_upgrade_staging(&show_folder(&show));
    // The listing has one row per episode link: the new file's two, and one
    // for each kept file.
    let files = title_files(ctx, &show.title).await;
    assert_eq!(files.len(), 4, "{files:#?}");
    for (file_id, episode_id, path, bytes) in &old_files {
        assert_eq!(
            &std::fs::read(path).expect("the replaced episode file is still there"),
            bytes
        );
        let kept = file_by_id(&files, file_id);
        assert_eq!(
            kept.role,
            scryer_application::MediaFileRole::Additional,
            "{files:#?}"
        );
        assert_eq!(kept.episode_id.as_deref(), Some(episode_id.as_str()));
        assert_eq!(kept.file_path, path.to_string_lossy());
    }
    let primaries = files
        .iter()
        .filter(|file| file.role == scryer_application::MediaFileRole::Primary)
        .collect::<Vec<_>>();
    assert_eq!(primaries.len(), 2, "{files:#?}");
    assert_eq!(
        primaries[0].id, primaries[1].id,
        "one new file is the primary of both episodes: {files:#?}"
    );
    assert!(
        old_files
            .iter()
            .all(|(file_id, ..)| *file_id != primaries[0].id),
        "{files:#?}"
    );
    let mut episodes = primaries
        .iter()
        .map(|file| file.episode_id.clone())
        .collect::<Vec<_>>();
    episodes.sort();
    let mut expected = vec![
        Some(show.episode_1.id.clone()),
        Some(show.episode_2.id.clone()),
    ];
    expected.sort();
    assert_eq!(episodes, expected, "{files:#?}");
}
