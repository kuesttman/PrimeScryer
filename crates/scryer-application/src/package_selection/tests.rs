use super::*;
use chrono::Utc;

fn anime_pack_title() -> scryer_domain::Title {
    scryer_domain::Title {
        id: "title-1".to_string(),
        name: "Lantern Verge".to_string(),
        facet: scryer_domain::MediaFacet::Anime,
        library_id: scryer_domain::default_library_id_for_facet(&scryer_domain::MediaFacet::Anime),
        root_folder_id: scryer_domain::root_folder_id_for_path("/data/test"),
        monitored: true,
        tags: Vec::new(),
        canonical_tags: Vec::new(),
        external_ids: Vec::new(),
        created_by: None,
        created_at: chrono::DateTime::<Utc>::UNIX_EPOCH,
        year: Some(2025),
        overview: None,
        poster_url: None,
        poster_source_url: None,
        background_url: None,
        background_source_url: None,
        sort_title: None,
        catalog_sort_key: String::new(),
        slug: None,
        imdb_id: None,
        runtime_minutes: None,
        popularity: None,
        content_status: None,
        language: None,
        first_aired: None,
        network: None,
        studio: None,
        country: None,
        aliases: Vec::new(),
        tagged_aliases: Vec::new(),
        metadata_language: None,
        metadata_fetched_at: None,
        min_availability: None,
        digital_release_date: None,
        movie_release_dates: None,
        folder_path: None,
    }
}

fn catalog_episode(id: &str, episode: u32, absolute: u32) -> scryer_domain::Episode {
    scryer_domain::Episode {
        layout: None,
        id: id.to_string(),
        title_id: "title-1".to_string(),
        collection_id: Some("season-1".to_string()),
        episode_type: scryer_domain::EpisodeType::Standard,
        episode_number: Some(episode.to_string()),
        season_number: Some("1".to_string()),
        episode_label: Some(format!("S01E{episode:02}")),
        title: Some(format!("Episode {episode}")),
        air_date: None,
        duration_seconds: None,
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
        created_at: chrono::DateTime::<Utc>::UNIX_EPOCH,
    }
}

fn files(entries: &[(&str, u64)]) -> Vec<DownloadClientFile> {
    entries
        .iter()
        .enumerate()
        .map(|(index, &(path, size_bytes))| DownloadClientFile {
            index: u32::try_from(index).unwrap(),
            relative_path: path.into(),
            size_bytes,
            progress: 0.0,
            selected: false,
        })
        .collect()
}

fn missing(ids: &[&str]) -> HashSet<String> {
    ids.iter().map(|id| (*id).to_owned()).collect()
}

fn picked(plan: &PackageSelection) -> Vec<u32> {
    plan.files
        .iter()
        .filter_map(|file| {
            matches!(file.action, PackageFileAction::Select { .. }).then_some(file.index)
        })
        .collect()
}

#[test]
fn selects_only_episode_thirteen_and_its_sidecar_from_a_complete_anime_pack() {
    let title = anime_pack_title();
    let episodes: Vec<_> = (1..=13)
        .map(|n| catalog_episode(&format!("ep-{n}"), n, n))
        .collect();
    let mut manifest: Vec<_> = (1..=13)
        .map(|n| {
            (
                format!("[GroupTag] {} - {n:02} (1080p).mkv", title.name),
                if n == 13 { 900_000_000 } else { 1_400_000_000 },
            )
        })
        .collect();
    manifest.push((
        format!("[GroupTag] {} - 13 (1080p).pt-BR.srt", title.name),
        9_000,
    ));
    manifest.push((
        format!("[GroupTag] {} - 12 (1080p).pt-BR.srt", title.name),
        9_000,
    ));

    let manifest = files(
        &manifest
            .iter()
            .map(|(name, size)| (name.as_str(), *size))
            .collect::<Vec<_>>(),
    );
    let plan = match_package_files(&manifest, &title, &episodes, &missing(&["ep-13"]));
    assert_eq!(picked(&plan), [12, 13]);
    assert_eq!(plan.selected_bytes, 900_009_000);
    assert_eq!(plan.total_bytes, 17_700_018_000);
    assert_eq!(
        plan.files[11].action,
        PackageFileAction::Ignore {
            reason: reasons::EPISODES_ALREADY_PRESENT
        }
    );
}

#[test]
fn separates_seasons_and_uses_the_catalogs_contiguous_anime_scale() {
    let title = anime_pack_title();
    let mut s2 = catalog_episode("s2", 1, 17);
    s2.season_number = Some("2".into());
    s2.contiguous_absolute_number = Some(14);
    let episodes = [catalog_episode("s1", 1, 1), s2];

    let manifest = files(&[
        (&format!("Season 1/{}.S01E01.mkv", title.name), 100),
        (&format!("Season 2/{}.S02E01.mkv", title.name), 200),
    ]);
    assert_eq!(
        picked(&match_package_files(
            &manifest,
            &title,
            &episodes,
            &missing(&["s2"])
        )),
        [1]
    );

    let manifest = files(&[
        (&format!("[GroupTag] {} - 14 [1080p].mkv", title.name), 100),
        (&format!("[GroupTag] {} - 17 [1080p].mkv", title.name), 200),
    ]);
    assert_eq!(
        picked(&match_package_files(
            &manifest,
            &title,
            &episodes,
            &missing(&["s2"])
        )),
        [0]
    );
}

#[test]
fn a_double_episode_reports_existing_coverage_and_excludes_samples_and_extras() {
    let title = anime_pack_title();
    let episodes = [
        catalog_episode("present", 1, 1),
        catalog_episode("missing", 2, 2),
    ];
    let manifest = files(&[
        (&format!("{}.S01E01-E02.1080p.mkv", title.name), 400),
        (&format!("Sample/{}.S01E02.mkv", title.name), 20),
        (&format!("Extras/{}.S01E02.mkv", title.name), 30),
        (&format!("{}.S01E02.sample.mkv", title.name), 25),
    ]);
    let plan = match_package_files(&manifest, &title, &episodes, &missing(&["missing"]));
    assert_eq!(picked(&plan), [0]);
    assert_eq!(
        plan.files[0].action,
        PackageFileAction::Select {
            missing_episode_ids: vec!["missing".into()],
            existing_episode_ids: vec!["present".into()],
        }
    );
    for file in &plan.files[1..] {
        assert_eq!(
            file.action,
            PackageFileAction::Ignore {
                reason: reasons::AUXILIARY_FILE
            }
        );
    }
    assert_eq!(plan.selected_bytes, 400);
    assert_eq!(plan.total_bytes, 475);
}

#[test]
fn marks_both_video_versions_ambiguous_and_does_not_select_their_subtitle() {
    let title = anime_pack_title();
    let episodes = [catalog_episode("ep", 1, 1)];
    let manifest = files(&[
        (&format!("{}.S01E01.1080p.mkv", title.name), 100),
        (&format!("{}.S01E01.720p.mkv", title.name), 200),
        (&format!("{}.S01E01.en.srt", title.name), 10),
    ]);
    let plan = match_package_files(&manifest, &title, &episodes, &missing(&["ep"]));
    assert!(picked(&plan).is_empty());
    for file in &plan.files[..2] {
        assert_eq!(
            file.action,
            PackageFileAction::Ambiguous {
                reason: reasons::DUPLICATE_EPISODE
            }
        );
    }
    assert_eq!(plan.selected_bytes, 0);
}

#[test]
fn verification_demands_the_exact_set_and_a_known_index() {
    let mut manifest = files(&[("a.mkv", 10), ("b.mkv", 20), ("b.en.srt", 3)]);
    manifest[1].index = 9;
    manifest[2].index = 15;
    manifest[1].selected = true;
    manifest[2].selected = true;
    assert!(verify_selection(&manifest, &[15, 9]).is_ok());
    for requested in [&[9][..], &[0, 9, 15], &[9, 15, 99]] {
        assert_eq!(
            verify_selection(&manifest, requested)
                .unwrap_err()
                .validation_reason(),
            Some(reasons::SELECTION_MISMATCH),
        );
    }
}

#[test]
fn a_manifest_rejects_path_escape_and_duplicate_client_indices() {
    let mut manifest = files(&[("a.mkv", 10), ("../b.mkv", 20)]);
    assert!(validate_file_manifest(&manifest).is_err());
    manifest[1].relative_path = "folder/b.mkv".into();
    assert!(validate_file_manifest(&manifest).is_ok());
    manifest[1].index = manifest[0].index;
    assert!(validate_file_manifest(&manifest).is_err());
}
