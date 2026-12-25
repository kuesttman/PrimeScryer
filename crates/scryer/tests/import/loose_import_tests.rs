//! Importing loose episode files: the preview writes nothing, the import moves
//! each confirmed file by a rename, and nothing already in the library or on
//! its disk is ever touched.

use std::collections::BTreeMap;

use super::*;
use scryer_application::{
    AppError, AppResult, AppUseCase, FileImporter, ImportFileExecutionContext,
    ImportFilePermissions, ImportFileTransferProgressSender, LooseImportItem, LooseImportMapping,
    error_reasons::{import as import_reason, loose_import as reason},
    import_loose_files, preview_loose_import,
};
use scryer_domain::User;

const BLACK_CLOVER_173: &str =
    "Black.Clover.S05E173.Black.Guardian.1080p.CR.WEB-DL.AAC2.0.H.264.DUAL-Lucano22.mkv";
const BLACK_CLOVER_176: &str =
    "Black.Clover.S05E176.The.Sacred.Valkyrie.1080p.CR.WEB-DL.AAC2.0.H.264-Lucano22.mkv";
const BLACK_CLOVER_176_DUAL: &str =
    "Black.Clover.S05E176.The.Sacred.Valkyrie.1080p.CR.WEB-DL.AAC2.0.H.264.DUAL-Lucano22.mkv";
const APOTHECARY_302: &str =
    "The.Apothecary.Diaries.S03E02.1080p.CR.WEB-DL.AAC2.0.H.264.DUAL-BiOMA.mkv";
const TOUGEN_204: &str = "TOUGEN.ANKI.S02E04.Child.of.Kishin.Hayate.Todoroki.1080p.CR.WEB-DL.AAC2.0.H.264.DUAL-OLYMPUS.mkv";
const TOUGEN_205: &str =
    "TOUGEN.ANKI.S02E05.New.Blood.1080p.CR.WEB-DL.AAC2.0.H.264.DUAL-OLYMPUS.mkv";

struct Loose {
    ctx: TestContext,
    app: AppUseCase,
    user: User,
    _dir: tempfile::TempDir,
    root: PathBuf,
    library: PathBuf,
}

impl Loose {
    async fn new() -> Self {
        let ctx = TestContext::new().await;
        let app = app_with_real_imports(&ctx).await;
        let user = ctx.app.find_or_create_default_user().await.unwrap();
        let dir = tempfile::tempdir().expect("tempdir");
        let base = dir.path().canonicalize().expect("canonical tempdir");
        let (root, library) = (base.join("Downloads"), base.join("Library"));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&library).unwrap();
        Self {
            ctx,
            app,
            user,
            _dir: dir,
            root,
            library,
        }
    }

    /// A title nobody monitors, as one added only to file what is already here.
    async fn title(&self, id: &str, name: &str) -> Title {
        add_series_title(&self.ctx, id, name, self.library.to_str().unwrap()).await;
        self.ctx
            .titles
            .update_monitored(id, false)
            .await
            .expect("unmonitor title")
    }

    /// Catalog `(episode, absolute)` pairs under one season of `title`.
    async fn season(&self, title: &Title, season: u32, episodes: &[(u32, u32)]) -> Vec<Episode> {
        let collection = Collection {
            id: Id::new().0,
            title_id: title.id.clone(),
            collection_type: scryer_domain::CollectionType::Season,
            collection_index: season.to_string(),
            label: None,
            ordered_path: None,
            narrative_order: None,
            first_episode_number: None,
            last_episode_number: None,
            monitored: true,
            created_at: chrono::Utc::now(),
        };
        self.ctx
            .shows
            .create_collection(collection.clone())
            .await
            .expect("create collection");
        let mut created = Vec::new();
        for (number, absolute) in episodes {
            let episode = Episode {
                layout: None,
                id: Id::new().0,
                title_id: title.id.clone(),
                collection_id: Some(collection.id.clone()),
                episode_type: scryer_domain::EpisodeType::Standard,
                episode_number: Some(number.to_string()),
                season_number: Some(season.to_string()),
                episode_label: Some(format!("S{season:02}E{number:02}")),
                title: None,
                air_date: None,
                duration_seconds: Some(1440),
                has_multi_audio: false,
                has_subtitle: false,
                is_filler: false,
                is_recap: false,
                absolute_number: Some(absolute.to_string()),
                contiguous_absolute_number: None,
                overview: None,
                tvdb_id: None,
                tmdb_id: None,
                image_url: None,
                monitored: true,
                created_at: chrono::Utc::now(),
            };
            self.ctx
                .shows
                .create_episode(episode.clone())
                .await
                .expect("create episode");
            created.push(episode);
        }
        created
    }

    fn steer(&mut self, importer: SteeredImporter) {
        self.app = self
            .app
            .with_test_overrides(|builder| builder.with_file_importer(Arc::new(importer)));
    }

    fn drop_file(&self, name: &str) -> PathBuf {
        let path = copy_fixture(&self.root, "h264_aac.mkv", name);
        pad_file_past_series_sample_threshold(&path);
        path
    }

    async fn preview(
        &self,
        mappings: Vec<LooseImportMapping>,
    ) -> BTreeMap<String, LooseImportItem> {
        preview_loose_import(&self.app, &self.user, Some(&self.root), mappings)
            .await
            .expect("preview")
            .items
            .into_iter()
            .map(|item| (item.file_name.clone(), item))
            .collect()
    }

    async fn import(
        &self,
        mappings: Vec<LooseImportMapping>,
    ) -> Vec<scryer_application::LooseImportResult> {
        import_loose_files(&self.app, &self.user, Some(&self.root), mappings)
            .await
            .expect("import")
    }

    /// Every path under the loose folder and the library, with its length and
    /// time.
    fn snapshot(&self) -> BTreeMap<PathBuf, (u64, std::time::SystemTime)> {
        let mut pending = vec![self.root.clone(), self.library.clone()];
        let mut seen = BTreeMap::new();
        while let Some(path) = pending.pop() {
            let metadata = std::fs::symlink_metadata(&path).unwrap();
            seen.insert(path.clone(), (metadata.len(), metadata.modified().unwrap()));
            if metadata.is_dir() {
                pending.extend(
                    std::fs::read_dir(&path)
                        .unwrap()
                        .map(|entry| entry.unwrap().path()),
                );
            }
        }
        seen
    }
}

/// The real importer, which a test can hold before it reads a source and can
/// have fail to rename one file.
#[derive(Default)]
struct SteeredImporter {
    inner: FsFileImporter,
    /// Told when a source is about to be read, and waited on until closed.
    held: Option<(Arc<tokio::sync::Semaphore>, Arc<tokio::sync::Semaphore>)>,
    fails_to_rename: Option<&'static str>,
}

#[async_trait::async_trait]
impl FileImporter for SteeredImporter {
    async fn snapshot_import_source(
        &self,
        source: &Path,
    ) -> AppResult<scryer_domain::ImportSourceSnapshot> {
        if let Some((reached, release)) = &self.held {
            reached.add_permits(1);
            // Closed, not granted, when the test lets go: later reads pass.
            let _ = release.acquire().await;
        }
        self.inner.snapshot_import_source(source).await
    }

    async fn import_file(
        &self,
        source: &Path,
        dest: &Path,
        mode: scryer_domain::ImportMode,
        expected_source: Option<&scryer_domain::ImportSourceSnapshot>,
    ) -> AppResult<scryer_domain::ImportFileResult> {
        self.inner
            .import_file(source, dest, mode, expected_source)
            .await
    }

    async fn import_file_verified_with_execution_context(
        &self,
        source: &Path,
        dest: &Path,
        mode: scryer_domain::ImportMode,
        expected_source: Option<&scryer_domain::ImportSourceSnapshot>,
        progress: Option<ImportFileTransferProgressSender>,
        permissions: &ImportFilePermissions,
        context: &ImportFileExecutionContext,
        depth: scryer_domain::VerificationDepth,
    ) -> AppResult<scryer_domain::ImportFileResult> {
        assert!(context.rename_only(), "a loose file is only ever renamed");
        if source.file_name().and_then(|name| name.to_str()) == self.fails_to_rename
            && self.fails_to_rename.is_some()
        {
            return Err(AppError::RepositoryFailed {
                message: "synthetic rename failure".to_string(),
                reason: import_reason::RENAME_ONLY_UNAVAILABLE,
            });
        }
        self.inner
            .import_file_verified_with_execution_context(
                source,
                dest,
                mode,
                expected_source,
                progress,
                permissions,
                context,
                depth,
            )
            .await
    }

    async fn remove_import_source_after_verified_import(
        &self,
        guard: scryer_domain::ImportSourceCleanupGuard,
        final_dest_path: &Path,
    ) -> AppResult<()> {
        self.inner
            .remove_import_source_after_verified_import(guard, final_dest_path)
            .await
    }
}

fn mapped(file_name: &str, title: &Title, episode: &Episode) -> LooseImportMapping {
    LooseImportMapping {
        file_name: file_name.to_string(),
        title_id: Some(title.id.clone()),
        episode_ids: vec![episode.id.clone()],
    }
}

fn refusal(item: &LooseImportItem) -> Option<&'static str> {
    item.refusal.as_ref().map(|refusal| refusal.reason)
}

#[tokio::test]
async fn preview_writes_nothing_and_import_moves_the_confirmed_file() {
    let loose = Loose::new().await;
    let title = loose.title("tougen", "Tougen Anki").await;
    loose.season(&title, 1, &[(1, 1), (2, 2)]).await;
    let second = loose.season(&title, 2, &[(4, 28), (5, 29)]).await;
    let source = loose.drop_file(TOUGEN_204);
    let other = loose.drop_file(TOUGEN_205);
    let bytes = std::fs::read(&source).unwrap();

    let before = loose.snapshot();
    let items = loose.preview(Vec::new()).await;
    assert_eq!(
        loose.snapshot(),
        before,
        "a preview changes nothing on disk"
    );
    let item = &items[TOUGEN_204];
    assert_eq!(refusal(item), None, "{item:?}");
    assert_eq!(item.title_id.as_deref(), Some("tougen"));
    assert_eq!(item.episodes[0].id, second[0].id);
    assert!(item.is_dual_audio);
    assert!(item.creates_title_folder);

    let results = loose
        .import(vec![mapped(TOUGEN_204, &title, &second[0])])
        .await;
    assert_eq!(results.len(), 1);
    assert!(results[0].imported, "{results:?}");
    let destination = PathBuf::from(results[0].destination_path.as_deref().unwrap());
    assert!(destination.starts_with(&loose.library));
    assert_eq!(
        destination.parent(),
        Path::new(item.destination_path.as_deref().unwrap()).parent()
    );
    assert_eq!(std::fs::read(&destination).unwrap(), bytes);
    assert!(!source.exists(), "the file was moved, not copied");
    assert!(other.exists(), "a file nobody confirmed stays");
    let files = loose
        .ctx
        .media_files
        .list_media_files_for_title(&title.id)
        .await
        .unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].episode_id.as_deref(), Some(second[0].id.as_str()));

    // The episode now has a file: the same episode again is refused and the
    // library file is left alone.
    let again = loose.drop_file(TOUGEN_204);
    let results = loose
        .import(vec![mapped(TOUGEN_204, &title, &second[0])])
        .await;
    assert!(!results[0].imported);
    assert_eq!(
        results[0].reason.as_deref(),
        Some(reason::EPISODE_IN_LIBRARY)
    );
    assert_eq!(std::fs::read(&destination).unwrap(), bytes);
    assert!(again.exists());
}

#[tokio::test]
async fn an_absolute_number_is_offered_and_imported_only_once_confirmed() {
    let loose = Loose::new().await;
    let title = loose.title("clover", "Black Clover").await;
    loose.season(&title, 1, &[(1, 1), (3, 3)]).await;
    let second = loose.season(&title, 2, &[(3, 173), (6, 176)]).await;
    loose.drop_file(BLACK_CLOVER_173);

    let items = loose.preview(Vec::new()).await;
    let item = &items[BLACK_CLOVER_173];
    assert_eq!(refusal(item), Some(reason::EPISODE_NOT_FOUND));
    assert_eq!(item.candidates.len(), 1);
    assert_eq!(item.candidates[0].id, second[0].id);

    let confirmed = mapped(BLACK_CLOVER_173, &title, &second[0]);
    let items = loose.preview(vec![confirmed.clone()]).await;
    assert_eq!(refusal(&items[BLACK_CLOVER_173]), None);
    let results = loose.import(vec![confirmed]).await;
    assert!(results[0].imported, "{results:?}");
    assert!(
        results[0]
            .destination_path
            .as_deref()
            .unwrap()
            .contains("S02E03")
    );
}

#[tokio::test]
async fn an_episode_listed_under_two_seasons_is_never_chosen_for_the_operator() {
    let loose = Loose::new().await;
    let title = loose.title("apothecary", "The Apothecary Diaries").await;
    let long = loose.season(&title, 1, &[(1, 1), (50, 50)]).await;
    let short = loose.season(&title, 3, &[(2, 50)]).await;
    loose.drop_file(APOTHECARY_302);

    let items = loose.preview(Vec::new()).await;
    let item = &items[APOTHECARY_302];
    assert_eq!(refusal(item), Some(reason::NUMBERING_AMBIGUOUS));
    let offered = item
        .candidates
        .iter()
        .map(|candidate| candidate.id.as_str())
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(offered, [long[1].id.as_str(), short[0].id.as_str()].into());

    // On disk already, under a name the catalog knows nothing about.
    let folder = loose.library.join("The Apothecary Diaries (2024)/Season 1");
    std::fs::create_dir_all(&folder).unwrap();
    let held = folder.join("Diarios (2023) S01E50 - [CR.WEB-DL] [1080p, x264].mkv");
    std::fs::write(&held, b"already here").unwrap();
    let confirmed = mapped(APOTHECARY_302, &title, &long[1]);
    let items = loose.preview(vec![confirmed.clone()]).await;
    assert_eq!(
        refusal(&items[APOTHECARY_302]),
        Some(reason::EPISODE_ON_DISK)
    );
    let before = loose.snapshot();
    let results = loose.import(vec![confirmed]).await;
    assert_eq!(results[0].reason.as_deref(), Some(reason::EPISODE_ON_DISK));
    assert_eq!(results[0].existing_path.as_deref(), held.to_str());
    assert_eq!(loose.snapshot(), before);
}

#[tokio::test]
async fn a_season_kept_in_a_differently_named_folder_gets_no_second_folder() {
    let loose = Loose::new().await;
    let title = loose.title("tougen", "Tougen Anki").await;
    let second = loose.season(&title, 2, &[(3, 27), (4, 28)]).await;
    let folder = loose.library.join("Tougen Anki (2024)/2ª Temporada");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("Tougen Anki (2024) S02E03.mkv"), b"three").unwrap();
    loose.drop_file(TOUGEN_204);
    let before = loose.snapshot();
    let results = loose
        .import(vec![mapped(TOUGEN_204, &title, &second[1])])
        .await;
    assert_eq!(
        results[0].reason.as_deref(),
        Some(reason::SEASON_FOLDER_DIFFERS)
    );
    assert_eq!(loose.snapshot(), before);
}

#[tokio::test]
async fn of_two_files_for_one_episode_only_the_dual_audio_one_goes_ahead() {
    let loose = Loose::new().await;
    let title = loose.title("clover", "Black Clover").await;
    let second = loose.season(&title, 2, &[(6, 176)]).await;
    let plain = loose.drop_file(BLACK_CLOVER_176);
    let dual = loose.drop_file(BLACK_CLOVER_176_DUAL);
    let both = vec![
        mapped(BLACK_CLOVER_176, &title, &second[0]),
        mapped(BLACK_CLOVER_176_DUAL, &title, &second[0]),
    ];
    let items = loose.preview(both.clone()).await;
    assert_eq!(refusal(&items[BLACK_CLOVER_176_DUAL]), None);
    assert_eq!(
        refusal(&items[BLACK_CLOVER_176]),
        Some(reason::DUPLICATE_OF_DUAL_AUDIO)
    );
    let results = loose.import(both).await;
    let imported = results
        .iter()
        .filter(|result| result.imported)
        .map(|result| result.file_name.as_str())
        .collect::<Vec<_>>();
    assert_eq!(imported, [BLACK_CLOVER_176_DUAL]);
    assert!(plain.exists() && !dual.exists());
}

#[tokio::test]
async fn an_unknown_file_a_folder_and_a_link_stay_where_they_are() {
    let loose = Loose::new().await;
    let title = loose.title("tougen", "Tougen Anki").await;
    let second = loose.season(&title, 2, &[(4, 28)]).await;
    let unknown = "Spare.Me.Great.Lord.S03E01.1080p.CR.WEB-DL.AAC2.0.H.264-Group.mkv";
    loose.drop_file(unknown);
    std::fs::create_dir_all(loose.root.join("Pasta")).unwrap();
    copy_fixture(&loose.root.join("Pasta"), "h264_aac.mkv", TOUGEN_205);
    let outside = tempfile::tempdir().unwrap();
    let target = copy_fixture(outside.path(), "h264_aac.mkv", "outside.mkv");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&target, loose.root.join(TOUGEN_204)).unwrap();

    let before = loose.snapshot();
    let items = loose.preview(Vec::new()).await;
    assert_eq!(refusal(&items[unknown]), Some(reason::TITLE_NOT_IDENTIFIED));
    assert!(
        !items.contains_key(TOUGEN_205),
        "only the first level is read"
    );
    #[cfg(unix)]
    {
        assert_eq!(refusal(&items[TOUGEN_204]), Some(reason::FILE_NOT_REGULAR));
        let results = loose
            .import(vec![mapped(TOUGEN_204, &title, &second[0])])
            .await;
        assert_eq!(results[0].reason.as_deref(), Some(reason::FILE_NOT_REGULAR));
    }
    assert_eq!(loose.snapshot(), before);
    assert!(target.exists());
}

#[tokio::test]
async fn a_file_that_fails_halfway_is_not_lost_and_the_others_are_reported() {
    let mut loose = Loose::new().await;
    let title = loose.title("tougen", "Tougen Anki").await;
    let second = loose.season(&title, 2, &[(4, 28), (5, 29)]).await;
    let (failing, good) = (loose.drop_file(TOUGEN_204), loose.drop_file(TOUGEN_205));
    let bytes = std::fs::read(&failing).unwrap();
    loose.steer(SteeredImporter {
        fails_to_rename: Some(TOUGEN_204),
        ..Default::default()
    });
    let mappings = vec![
        mapped(TOUGEN_204, &title, &second[0]),
        mapped(TOUGEN_205, &title, &second[1]),
    ];
    let results = loose.import(mappings).await;
    assert_eq!(results.len(), 2);
    assert!(!results[0].imported, "{results:?}");
    assert_eq!(
        results[0].reason.as_deref(),
        Some(import_reason::RENAME_ONLY_UNAVAILABLE)
    );
    assert_eq!(std::fs::read(&failing).unwrap(), bytes);
    assert!(results[1].imported, "{results:?}");
    assert!(!good.exists());
    let files = loose
        .ctx
        .media_files
        .list_media_files_for_title(&title.id)
        .await
        .unwrap();
    assert_eq!(files.len(), 1, "only the file that moved is cataloged");
}

#[tokio::test]
async fn a_second_import_is_refused_until_the_running_one_ends() {
    let mut loose = Loose::new().await;
    let title = loose.title("tougen", "Tougen Anki").await;
    let second = loose.season(&title, 2, &[(4, 28), (5, 29)]).await;
    let (first_file, other_file) = (loose.drop_file(TOUGEN_204), loose.drop_file(TOUGEN_205));
    let reached = Arc::new(tokio::sync::Semaphore::new(0));
    let release = Arc::new(tokio::sync::Semaphore::new(0));
    loose.steer(SteeredImporter {
        held: Some((reached.clone(), release.clone())),
        ..Default::default()
    });

    let (app, user, root) = (loose.app.clone(), loose.user.clone(), loose.root.clone());
    let mapping = mapped(TOUGEN_204, &title, &second[0]);
    let running =
        tokio::spawn(
            async move { import_loose_files(&app, &user, Some(&root), vec![mapping]).await },
        );
    tokio::time::timeout(Duration::from_secs(300), reached.acquire())
        .await
        .expect("the first import reaches its file")
        .unwrap()
        .forget();

    let other = mapped(TOUGEN_205, &title, &second[1]);
    let refused = import_loose_files(
        &loose.app,
        &loose.user,
        Some(&loose.root),
        vec![other.clone()],
    )
    .await
    .expect_err("one import at a time");
    assert_eq!(refused.validation_reason(), Some(reason::ALREADY_RUNNING));
    assert!(first_file.exists() && other_file.exists());

    release.close();
    let results = tokio::time::timeout(Duration::from_secs(300), running)
        .await
        .expect("the first import ends")
        .unwrap()
        .expect("import");
    assert!(results[0].imported, "{results:?}");
    let results = loose.import(vec![other]).await;
    assert!(results[0].imported, "{results:?}");
    assert!(!first_file.exists() && !other_file.exists());
}

#[tokio::test]
async fn the_folder_and_the_names_cannot_reach_anywhere_else() {
    let loose = Loose::new().await;
    let title = loose.title("tougen", "Tougen Anki").await;
    let second = loose.season(&title, 2, &[(4, 28)]).await;
    let refused = async |root: Option<&Path>| {
        preview_loose_import(&loose.app, &loose.user, root, Vec::new())
            .await
            .expect_err("the folder is refused")
            .reason()
    };
    assert_eq!(refused(None).await, Some(reason::NOT_CONFIGURED));
    assert_eq!(
        refused(Some(Path::new("Downloads"))).await,
        Some(reason::ROOT_INVALID)
    );
    assert_eq!(
        refused(Some(&loose.root.join("../Library"))).await,
        Some(reason::ROOT_INVALID)
    );
    assert_eq!(
        refused(Some(&loose.root.join("missing"))).await,
        Some(reason::ROOT_UNAVAILABLE)
    );
    assert_eq!(
        refused(Some(&loose.library)).await,
        Some(reason::ROOT_INSIDE_LIBRARY)
    );
    #[cfg(unix)]
    {
        let link = loose.root.join("link");
        std::os::unix::fs::symlink(&loose.library, &link).unwrap();
        assert_eq!(refused(Some(&link)).await, Some(reason::ROOT_INVALID));
    }
    for name in [
        "../Library/x.mkv",
        "Pasta/x.mkv",
        "..",
        "/etc/x.mkv",
        "a\\b.mkv",
        "",
    ] {
        let error = import_loose_files(
            &loose.app,
            &loose.user,
            Some(&loose.root),
            vec![mapped(name, &title, &second[0])],
        )
        .await
        .expect_err("a path is not a file name");
        assert_eq!(error.reason(), Some(reason::FILE_NAME_INVALID), "{name}");
    }
    let error = import_loose_files(
        &loose.app,
        &loose.user,
        Some(&loose.root),
        vec![LooseImportMapping {
            file_name: TOUGEN_204.to_string(),
            ..Default::default()
        }],
    )
    .await
    .expect_err("an import guesses nothing");
    assert_eq!(error.reason(), Some(reason::MAPPING_REQUIRED));
}
