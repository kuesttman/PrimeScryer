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
        automatic_naming: None,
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

fn match_package_files(
    files: &[DownloadClientFile],
    title: &Title,
    episodes: &[Episode],
    missing: &HashSet<String>,
) -> PackageSelection {
    super::match_package_files(files, title, episodes, missing, PackageRelease::default())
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
fn companion_absolute_must_belong_to_the_proven_seasonal_range() {
    let mut first = catalog_episode("first", 1, 1);
    first.absolute_number = None;
    let episodes = [
        first,
        catalog_episode("second", 2, 2),
        catalog_episode("third", 3, 3),
    ];
    let catalog = EpisodeIndex::new(&episodes, AbsoluteScale::Raw);
    let mut identity = crate::ParsedEpisodeMetadata {
        season: Some(1),
        episode_numbers: vec![1, 2],
        absolute_episode_numbers: vec![2],
        ..Default::default()
    };
    let Some(PlannedMemberDraft::Resolved(covered)) = catalog.resolve(&identity, None, true) else {
        panic!("the explicit seasonal range proves both episodes");
    };
    assert_eq!(covered, [&episodes[0], &episodes[1]]);

    identity.absolute_episode_numbers = vec![3];
    assert!(catalog.resolve(&identity, None, true).is_none());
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

fn two_season_catalog() -> Vec<Episode> {
    (1..=12)
        .map(|number| catalog_episode(&format!("s1e{number}"), number, number))
        .chain((1..=13).map(|number| Episode {
            season_number: Some("2".into()),
            collection_id: Some("season-2".into()),
            episode_label: Some(format!("S02E{number:02}")),
            ..catalog_episode(&format!("s2e{number}"), number, 12 + number)
        }))
        .collect()
}

#[test]
fn season_two_pack_proves_local_numbering_before_choosing_missing_episodes() {
    let title = anime_pack_title();
    let episodes = two_season_catalog();
    let release = "[GroupTag] Lantern Verge S2 [01-13]";
    for (root, release_scope) in [
        (
            release,
            PackageRelease {
                name: release,
                declared_season: Some(2),
                ..Default::default()
            },
        ),
        ("Season 2", PackageRelease::default()),
    ] {
        let names: Vec<_> = (1..=13)
            .map(|number| format!("{root}/{} - {number:02}.mkv", title.name))
            .collect();
        let manifest = files(
            &names
                .iter()
                .map(|name| (name.as_str(), 100))
                .collect::<Vec<_>>(),
        );
        for (id, index) in [("s2e13", 12), ("s2e1", 0)] {
            let plan = super::match_package_files(
                &manifest,
                &title,
                &episodes,
                &missing(&[id]),
                release_scope,
            );
            assert_eq!(picked(&plan), [index], "{root}: {id}");
            assert!(plan.uncovered_missing_episode_ids.is_empty());
        }
    }
}

#[test]
fn a_number_with_two_valid_readings_is_ambiguous_without_pack_evidence() {
    let title = anime_pack_title();
    let episodes = two_season_catalog();
    let manifest = files(&[("Season 2/Lantern Verge - 13.mkv", 100)]);
    let plan = match_package_files(&manifest, &title, &episodes, &missing(&["s2e1", "s2e13"]));
    assert_eq!(plan.files[0].action, ambiguous(reasons::UNRESOLVED_EPISODE));
    assert_eq!(plan.uncovered_missing_episode_ids, ["s2e1", "s2e13"]);
}

#[test]
fn exposes_missing_episodes_without_video_even_if_a_subtitle_exists() {
    let title = anime_pack_title();
    let episodes = two_season_catalog();
    let manifest = files(&[
        ("Lantern Verge.S02E12.en.srt", 5),
        ("Lantern Verge.S02E13.mkv", 100),
    ]);
    let plan = match_package_files(&manifest, &title, &episodes, &missing(&["s2e12", "s2e13"]));
    assert_eq!(picked(&plan), [1]);
    assert_eq!(plan.uncovered_missing_episode_ids, ["s2e12"]);
}

#[test]
fn ambiguous_ordinals_do_not_select_episodes() {
    let title = anime_pack_title();
    let episodes = [
        catalog_episode("first", 1, 1),
        catalog_episode("fourth", 4, 4),
    ];
    let manifest = files(&[("Season 1/01_04. Lantern Verge.mkv", 100)]);
    let plan = match_package_files(&manifest, &title, &episodes, &missing(&["first", "fourth"]));
    assert_eq!(plan.files[0].action, ambiguous(reasons::UNRESOLVED_EPISODE));
}

#[test]
fn duplicate_coverage_matters_only_for_missing_episodes() {
    let title = anime_pack_title();
    let episodes = [
        catalog_episode("present", 1, 1),
        catalog_episode("missing", 2, 2),
    ];
    let manifest = files(&[
        ("Lantern Verge.S01E01.1080p.mkv", 100),
        ("Lantern Verge.S01E01.720p.mkv", 100),
        ("Lantern Verge.S01E01-E02.mkv", 200),
    ]);
    let plan = match_package_files(&manifest, &title, &episodes, &missing(&["missing"]));
    assert_eq!(picked(&plan), [2]);
    for file in &plan.files[..2] {
        assert_eq!(file.action, ignore(reasons::EPISODES_ALREADY_PRESENT));
    }
    assert_eq!(
        plan.files[2].action,
        PackageFileAction::Select {
            missing_episode_ids: vec!["missing".into()],
            existing_episode_ids: vec!["present".into()],
        }
    );
}

#[test]
fn ignores_auxiliaries_inside_a_pack_whose_root_is_named_extras() {
    let mut title = anime_pack_title();
    title.name = "Extras".into();
    let episodes = [catalog_episode("ep", 13, 13)];
    let manifest = files(&[
        ("Extras/Extras.S01E13.mkv", 100),
        ("Extras/sample-Extras.S01E13.mkv", 10),
        ("Extras/NCOP/Extras.S01E13.mkv", 10),
        ("Extras/Bonus/Extras.S01E13.mkv", 10),
        ("Extras/Specials/Extras.S01E13.mkv", 10),
        ("Extras/Featurettes/Extras.S01E13.mkv", 10),
    ]);
    let plan = match_package_files(&manifest, &title, &episodes, &missing(&["ep"]));
    assert_eq!(picked(&plan), [0]);
    for file in &plan.files[1..] {
        assert_eq!(file.action, ignore(reasons::AUXILIARY_FILE));
    }
}

#[test]
fn selects_missing_special_only_with_explicit_season_zero_in_specials_directory() {
    let title = anime_pack_title();
    let mut special = catalog_episode("special", 1, 1);
    special.collection_id = Some("season-0".into());
    special.episode_type = scryer_domain::EpisodeType::Special;
    special.season_number = Some("0".into());
    special.episode_label = Some("S00E01".into());
    special.absolute_number = None;
    let episodes = [special, catalog_episode("regular", 1, 1)];
    let manifest = files(&[
        ("Pack/Specials/Lantern Verge.S00E01.mkv", 100),
        ("Pack/Specials/Lantern Verge.S01E01.mkv", 10),
        ("Pack/Specials/Lantern Verge.SP01.mkv", 10),
        ("Pack/Extras/Lantern Verge.S00E01.mkv", 10),
        ("Pack/Sample/Lantern Verge.S00E01.mkv", 10),
        ("Pack/Featurettes/Lantern Verge.S00E01.mkv", 10),
        ("Pack/Specials/Extras/Lantern Verge.S00E01.mkv", 10),
    ]);
    let plan = match_package_files(
        &manifest,
        &title,
        &episodes,
        &missing(&["special", "regular"]),
    );
    assert_eq!(picked(&plan), [0]);
    assert_eq!(
        plan.files[0].action,
        PackageFileAction::Select {
            missing_episode_ids: vec!["special".into()],
            existing_episode_ids: Vec::new(),
        }
    );
    for file in &plan.files[1..] {
        assert_eq!(file.action, ignore(reasons::AUXILIARY_FILE));
    }
    assert_eq!(plan.uncovered_missing_episode_ids, ["regular"]);
}

#[test]
fn manifests_accept_colons_and_repeated_padding_but_not_drive_paths_or_media_duplicates() {
    let mut manifest = files(&[
        ("Re:Zero/Season 2/E01.mkv", 100),
        ("Re:Zero/.pad/12", 12),
        ("Re:Zero/.pad/12", 12),
    ]);
    assert!(validate_file_manifest(&manifest).is_ok());
    manifest[0].relative_path = "C:relative.mkv".into();
    assert!(validate_file_manifest(&manifest).is_err());
    manifest[0].relative_path = "C:/absolute.mkv".into();
    assert!(validate_file_manifest(&manifest).is_err());
    manifest[0].relative_path = "Re:Zero/Season 2/E01.mkv".into();
    manifest[2].relative_path = manifest[0].relative_path.clone();
    assert!(validate_file_manifest(&manifest).is_err());
}

#[test]
fn proves_community_cour_members_via_the_import_numbering_bridge() {
    let title = anime_pack_title();
    let episodes: Vec<_> = (1..=4)
        .map(|number| catalog_episode(&format!("ep-{number}"), number, number))
        .collect();
    let bridge = scryer_domain::AnimeNumberingBridge {
        source: Default::default(),
        generated_on: "2026-08-30".into(),
        corroborating_order: None,
        seasons: vec![scryer_domain::AnimeCommunitySeason {
            season_number: None,
            display_title: None,
            index: 2,
            anidb_id: None,
            anilist_id: None,
            mal_id: None,
            titles: vec!["Lantern Verge Cour 2".into()],
            ranges: vec![scryer_domain::AnimeCommunitySeasonRange {
                community_episode_start: 1,
                community_episode_end: Some(2),
                tvdb_season: 1,
                tvdb_episode_start: 3,
                tvdb_episode_end: Some(4),
            }],
            absolute_start: Some(3),
            contiguous_absolute_start: None,
            episode_count: Some(2),
        }],
    };
    let manifest = files(&[
        ("Season 2/Lantern Verge S02E01.mkv", 100),
        ("Season 2/Lantern Verge S02E02.mkv", 100),
    ]);
    let release = PackageRelease {
        name: "Lantern Verge S02 Complete 1080p WEB-DL-FIXTUREGRP",
        declared_season: Some(2),
        ..Default::default()
    };
    let wanted = missing(&["ep-4"]);
    let plan = super::match_package_files(&manifest, &title, &episodes, &wanted, release);
    assert!(picked(&plan).is_empty());
    let plan = super::match_package_files(
        &manifest,
        &title,
        &episodes,
        &wanted,
        PackageRelease {
            anime_numbering_bridge: Some(&bridge),
            ..release
        },
    );
    assert_eq!(picked(&plan), [1]);
    assert!(plan.uncovered_missing_episode_ids.is_empty());
}
