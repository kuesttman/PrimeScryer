use super::library_rename_tests::{test_media_file, test_movie_collection, test_movie_title};
use super::rename_labels::{
    bitrate_label, episode_code, file_size_label, names_4k, parse_block_group,
    streaming_service_label, version_label_cut_inside_block,
};
use super::*;
use scryer_domain::{ExternalId, MediaFacet, Title};

use crate::release_parser::StreamingService;

/// The built-in "detailed versions" model, as the settings screen offers it.
const MOVIE: &str = "{title_without_year}{?year: ({year})}{?tmdb_id: [tmdbid-{tmdb_id}]} - {[quality_label, bitrate]} {[edition]} {[streaming_service.source_label]} {[dynamic_range_label]} {[audio_label, video_codec_label, audio_codec]}.{ext}";
const EPISODE: &str = "{title_without_year}{?year: ({year})} {episode_code} - {[quality_label, bitrate]} {[streaming_service.source_label]} {[dynamic_range_label]} {[audio_label, video_codec_label, audio_codec audio_channels]}.{ext}";

fn render(template: &str, values: &[(&str, &str)]) -> String {
    let tokens = values
        .iter()
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect();
    render_rename_template(template, &tokens)
}

#[test]
fn blocks_write_separators_only_between_present_parts() {
    let block = "{[quality_label, bitrate]}";
    assert_eq!(
        render(
            block,
            &[("quality_label", "1080p"), ("bitrate", "8.3 Mbps")]
        ),
        "[1080p, 8.3 Mbps]"
    );
    assert_eq!(render(block, &[("bitrate", "8.3 Mbps")]), "[8.3 Mbps]");
    assert_eq!(
        render(
            "{(audio_label, video_codec_label, audio_codec audio_channels)}",
            &[("audio_label", "Dual"), ("audio_channels", "2.0")]
        ),
        "(Dual, 2.0)"
    );
    assert_eq!(
        render(
            "{[streaming_service.source_label]}",
            &[("source_label", "WEB-DL")]
        ),
        "[WEB-DL]"
    );
}

#[test]
fn empty_blocks_leave_no_brackets_double_space_or_dangling_dash() {
    let template = "{title} - {[quality_label]} {[edition]} {[source_label]}.{ext}";
    let base = [("title", "Dune"), ("ext", "mkv")];
    assert_eq!(render(template, &base), "Dune.mkv");
    assert_eq!(
        render(template, &[base[0], base[1], ("edition", "IMAX")]),
        "Dune - [IMAX].mkv"
    );
    assert_eq!(
        render(
            template,
            &[
                base[0],
                base[1],
                ("quality_label", "4K"),
                ("source_label", "Remux")
            ]
        ),
        "Dune - [4K] [Remux].mkv"
    );
    assert_eq!(render("{title} - {[edition]}", &base), "Dune");
}

#[test]
fn malformed_blocks_are_refused_with_a_reason() {
    for template in [
        "{title} {[}",
        "{title} {[]}",
        "{title} {[quality_label, ]}",
        "{title} {[, quality_label]}",
        "{title} {[quality_label)}",
        "{title} {[quality_label]",
        "{title} {[quality_label|truncate:2]}",
    ] {
        let error = validate_rename_template_for_facet(template, &MediaFacet::Movie).unwrap_err();
        assert!(
            matches!(
                error.validation_reason(),
                Some(
                    crate::error_reasons::library::TEMPLATE_BLOCK_INVALID
                        | crate::error_reasons::library::TEMPLATE_BRACES_UNBALANCED
                )
            ),
            "{template}: {error:?}"
        );
    }
    assert_eq!(
        validate_rename_template_for_facet("{title} {[nope]}", &MediaFacet::Movie)
            .unwrap_err()
            .validation_reason(),
        Some(crate::error_reasons::library::TEMPLATE_TOKEN_UNSUPPORTED)
    );
    assert_eq!(
        validate_season_folder_template("Season {season} {[year]}")
            .unwrap_err()
            .validation_reason(),
        Some(crate::error_reasons::library::TEMPLATE_BLOCK_INVALID)
    );
    assert!(parse_block_group(&['{', 'a', '}'], 0).is_none());
}

#[test]
fn built_in_models_pass_validation() {
    validate_rename_template_for_facet(MOVIE, &MediaFacet::Movie).unwrap();
    validate_rename_template_for_facet(EPISODE, &MediaFacet::Series).unwrap();
    validate_rename_template_for_facet(EPISODE, &MediaFacet::Anime).unwrap();
    validate_title_folder_template(
        "{title_without_year}{?year: ({year})}{?tmdb_id: [tmdbid-{tmdb_id}]}",
    )
    .unwrap();
    validate_season_folder_template("Temporada {season:2}{?season_name: - {season_name}}").unwrap();
    validate_specials_folder_template("Temporada 00").unwrap();
}

#[test]
fn label_values() {
    let spelled = [478, 1_000, 9_949, 9_960, 36_200, 0].map(bitrate_label);
    assert_eq!(
        spelled,
        ["478 kbps", "1.0 Mbps", "9.9 Mbps", "10 Mbps", "36 Mbps", ""]
    );
    assert_eq!(episode_code("1", "5"), "S01E05");
    assert_eq!(episode_code("1", "02-03"), "S01E02-E03");
    assert_eq!(episode_code("0", "1"), "S00E01");
    assert_eq!(episode_code("", "1"), "");
    for name in [
        "Film - [4K, 21 Mbps] [x265]",
        "Film (4K 478 kbps)",
        "Film - [4K, WEB-DL]",
        "Film - (4K)",
        "Film - [WEB-DL.4K]",
        "Film - 4K",
        "Film.4K.WEB-DL",
        "Film.4K.AAC",
        "Film - [WEB-DL, 4K, Dual]",
        "Film [WEB-DL (AMZN), 4K, IMAX]",
    ] {
        assert!(names_4k(name, "Film", None), "{name}");
    }
    assert!(!names_4k("Film [4KIDS Mbps]", "Film", None));
    for name in [
        "Film 4K Remaster",
        "Film.2021.WEB-DL.from.4K.master",
        "Film (from 4K)",
        "Film [4K Restoration]",
        "Film - 4K Kids",
        "Film.WEB-DL.4K,Remaster",
    ] {
        assert!(!names_4k(name, "Film", None), "{name}");
    }
    assert!(!names_4k("The 4K Story (2021)", "The 4K Story", None));
    assert!(names_4k("The 4K Story - 4K", "The 4K Story", None));
}

#[test]
fn analyzed_file_and_catalog_tokens_are_empty_without_evidence() {
    let mut title = test_movie_title("Fixture");
    title.year = None;
    let parsed = parse_release_metadata("Fixture.1080p.8.3.Mbps");
    let template = "{dimensions}{frame_rate}{container}{subtitle_languages}{duration_minutes}{file_size}{video_bitrate}{total_bitrate}{hd}{original_language}{country}{network}{studio}{status}{premiere_date}{decade}";
    for facet in [MediaFacet::Movie, MediaFacet::Series, MediaFacet::Anime] {
        validate_rename_template_for_facet(template, &facet).unwrap();
    }
    let tokens = title_rename_tokens(&title, None, &parsed, "mkv").0;
    assert_eq!(render_rename_template(template, &tokens), "");
    for token in template[1..template.len() - 1].split("}{") {
        let optional = format!("{{title}}{{?{token}: - {{{token}}}}}.{{ext}}");
        assert_eq!(render_rename_template(&optional, &tokens), "Fixture.mkv");
    }
}

#[test]
fn only_templates_reading_probe_values_need_analyzed_import_destinations() {
    for template in [
        "{title} {[dimensions, hd]}.{ext}",
        "{title}{?frame_rate: - {frame_rate}}.{ext}",
        "{title} {container} {subtitle_languages} {duration_minutes} {video_bitrate} {total_bitrate}.{ext}",
    ] {
        assert!(FileNameTemplate::new(template).reads_probe_measurements());
    }
    for template in [
        "{title} {file_size} {status}.{ext}",
        "{title} {{dimensions}}.{ext}",
    ] {
        assert!(!FileNameTemplate::new(template).reads_probe_measurements());
    }
}

#[test]
fn file_size_labels_promote_units_when_rounding_reaches_1024() {
    let mib = 1024 * 1024;
    let gib = 1024 * mib;
    for (bytes, expected) in [
        (mib - 52, "1023.9 KiB"),
        (mib - 51, "1 MiB"),
        (mib - 1, "1 MiB"),
        (gib - 52_429, "1023.9 MiB"),
        (gib - 52_428, "1 GiB"),
        (gib - 1, "1 GiB"),
    ] {
        assert_eq!(file_size_label(bytes), expected, "{bytes} bytes");
    }
}

#[test]
fn automatic_naming_omits_non_latin_catalog_labels() {
    let mut title = test_movie_title("Lantern Harbor");
    title.network = Some("東京テレビ".into());
    title.studio = Some("  Étoile Studio  ".into());
    let parsed = parse_release_metadata("Lantern.Harbor");
    let tokens = title_rename_tokens(&title, None, &parsed, "mkv").0;
    assert_eq!(tokens["network"], "東京テレビ");

    title.automatic_naming = Some(scryer_domain::title_naming::AutomaticNaming::Pinned {
        language: "en".into(),
        name: "Lantern Harbor".into(),
    });
    for tokens in [
        build_title_folder_tokens(&title, None),
        title_rename_tokens(&title, None, &parsed, "mkv").0,
    ] {
        assert_eq!(tokens["network"], "");
        assert_eq!(tokens["studio"], "Étoile Studio");
    }
}

#[test]
fn analyzed_file_and_catalog_tokens_render_recorded_values() {
    let mut title = test_movie_title("Fixture");
    title.year = Some(1999);
    title.language = Some("jpn".into());
    title.country = Some("JP".into());
    title.network = Some("A/B".into());
    title.studio = Some("C*D".into());
    title.content_status = Some("Ended".into());
    title.first_aired = Some("1999-03-02".into());
    let mut file = analyzed("a", "/library/Fixture.mkv", 8_300);
    file.video_frame_rate = Some("23.9760".into());
    file.container_format = Some("Matroska".into());
    file.subtitle_languages = vec!["eng".into(), "por".into()];
    file.duration_seconds = Some(1_440);
    file.size_bytes = 1_610_612_736;
    file.analysis_details.overall_bitrate_bps = Some(11_600_000);
    let parsed = parse_release_metadata("Fixture");
    let tokens = title_rename_tokens(
        &title,
        Some(RenameMediaEvidence::from_media_file(&file, Some(&title))),
        &parsed,
        "mkv",
    )
    .0;
    for (token, expected) in [
        ("dimensions", "1920x1080"),
        ("frame_rate", "23.976"),
        ("container", "mkv"),
        ("subtitle_languages", "ENG+POR"),
        ("duration_minutes", "24"),
        ("file_size", "1.5 GiB"),
        ("video_bitrate", "8.3 Mbps"),
        ("total_bitrate", "12 Mbps"),
        ("hd", "FHD"),
        ("original_language", "jpn"),
        ("country", "JP"),
        ("network", "A B"),
        ("studio", "C D"),
        ("status", "Ended"),
        ("premiere_date", "1999-03-02"),
        ("decade", "1990s"),
    ] {
        assert_eq!(
            render_rename_template(&format!("{{{token}}}"), &tokens),
            expected
        );
    }
    assert_eq!(
        render_rename_template("{title}.{ext}", &tokens),
        "Fixture.mkv"
    );
    title.year = Some(2000);
    assert_eq!(
        title_rename_tokens(&title, None, &parsed, "mkv").0["decade"],
        "2000s"
    );
}

#[test]
fn premiere_and_decade_use_the_catalog_dates_already_loaded_for_movies() {
    let mut title = test_movie_title("Fixture");
    title.year = None;
    title.digital_release_date = Some("2000-05-03".into());
    let parsed = parse_release_metadata("Fixture");
    let tokens = title_rename_tokens(&title, None, &parsed, "mkv").0;
    assert_eq!(tokens["premiere_date"], "2000-05-03");
    assert_eq!(tokens["decade"], "2000s");

    title.movie_release_dates = Some(scryer_domain::MovieReleaseDates {
        any_market_theatrical_dates: vec!["1999-12-29T00:00:00Z".into()],
        ..Default::default()
    });
    let tokens = title_rename_tokens(&title, None, &parsed, "mkv").0;
    assert_eq!(tokens["premiere_date"], "1999-12-29");
    assert_eq!(tokens["decade"], "1990s");
}

#[test]
fn definition_uses_measured_dimensions_and_bitrates_do_not_substitute_for_each_other() {
    let title = film();
    let parsed = parse_release_metadata("Dune.2160p");
    let mut file = bare_file("a", "/library/Dune.mkv");
    for (width, height, definition) in [
        (720, 480, "SD"),
        (1280, 544, "HD"),
        (1920, 800, "FHD"),
        (3840, 1600, "UHD"),
    ] {
        file.video_width = Some(width);
        file.video_height = Some(height);
        file.video_frame_rate = Some("24.000".into());
        file.video_bitrate_kbps = Some(800);
        let tokens = title_rename_tokens(
            &title,
            Some(RenameMediaEvidence::from_media_file(&file, Some(&title))),
            &parsed,
            "mkv",
        )
        .0;
        assert_eq!(tokens["hd"], definition);
        assert_eq!(tokens["frame_rate"], "24");
        assert_eq!(tokens["video_bitrate"], "800 kbps");
        assert_eq!(tokens["total_bitrate"], "");
        assert_eq!(tokens["bitrate"], "800 kbps");
    }
}

#[test]
fn edition_in_episode_templates_uses_current_name_then_kept_release() {
    let mut title = test_movie_title("Fixture");
    let mut file = bare_file("a", "/library/Fixture.S01E01.mkv");
    file.release = Some(Box::new(crate::derive_media_file_release(
        "Fixture.S01E01.1080p.BluRay.mkv",
        crate::ReleaseNameSource::Download,
        crate::ReleaseDataOrigin::Import,
        crate::ReleaseNameHints {
            edition: Some("Extended"),
            ..Default::default()
        },
    )));
    let template = "{title} {episode_code}{?edition: - {edition}}.{ext}";
    for facet in [MediaFacet::Series, MediaFacet::Anime] {
        title.facet = facet;
        validate_rename_template_for_facet(template, &title.facet).unwrap();
        let render = |file: &TitleMediaFile| {
            series_file_name_for_episodes(
                &title,
                file,
                &[super::library_rename_tests::test_series_episode()],
                &HashMap::new(),
                template,
                ColonReplacement::Remove,
                &RenameQualityProfileNames::default(),
            )
            .unwrap()
        };
        assert_eq!(render(&file), "Fixture S01E01 - Extended.mkv");
        let mut current = file.clone();
        current.edition = Some("Extended".into());
        current.file_path = "/library/Fixture.S01E01.Directors.Cut.1080p.mkv".into();
        assert_eq!(render(&current), "Fixture S01E01 - Director's Cut.mkv");
        let imported = crate::import_workflow::episode_import_rename_tokens(
            &title,
            &parse_release_metadata("Fixture.S01E01.Directors.Cut.1080p"),
            None,
            0,
            "mkv",
            1,
            "1",
            None,
            None,
            None,
            None,
        );
        assert_eq!(
            render_rename_file_name(template, &imported),
            render(&current)
        );
        current.file_path.clone_from(&file.file_path);
        current.edition = None;
        current.release = None;
        assert_eq!(render(&current), "Fixture S01E01.mkv");
    }
}

#[test]
fn default_file_templates_keep_their_exact_names() {
    use crate::settings::keys::{
        DEFAULT_RENAME_TEMPLATE_ANIME, DEFAULT_RENAME_TEMPLATE_MOVIE,
        DEFAULT_RENAME_TEMPLATE_SERIES,
    };

    for (facet, template, expected) in [
        (
            MediaFacet::Movie,
            DEFAULT_RENAME_TEMPLATE_MOVIE,
            "Fixture (1999) - 1080p.mkv",
        ),
        (
            MediaFacet::Series,
            DEFAULT_RENAME_TEMPLATE_SERIES,
            "Fixture - S01E05 - 1080p.mkv",
        ),
        (
            MediaFacet::Anime,
            DEFAULT_RENAME_TEMPLATE_ANIME,
            "Fixture - S01E05 (18) - Pilot - 1080p.mkv",
        ),
    ] {
        let mut title = test_movie_title("Fixture");
        title.facet = facet;
        title.year = Some(1999);
        title.content_status = Some("Continuing".into());
        let mut file = analyzed("a", "/library/Fixture.mkv", 8_300);
        file.edition = Some("Extended".into());
        let mut tokens = title_rename_tokens(
            &title,
            Some(RenameMediaEvidence::from_media_file(&file, Some(&title))),
            &parse_release_metadata("Fixture"),
            "mkv",
        )
        .0;
        insert_series_rename_tokens(
            &mut tokens,
            SeriesRenameNumbering {
                season: "1",
                season_order: "1",
                episode: "5",
                absolute_episode: "18",
                episode_title: "Pilot",
                season_name: "",
            },
        );
        assert_eq!(render_rename_file_name(template, &tokens), expected);
    }
}

#[test]
fn version_labels_cut_inside_a_block_are_detected() {
    let folder = "The Paradise (2025) [tmdbid-1]";
    let stems = |versions: [&str; 2]| versions.map(|version| format!("{folder} - {version}"));
    for (versions, cut) in [
        (
            [
                "[1080p, 6.3 Mbps] [AMZN.WEB-DL]",
                "[4K, 21 Mbps] [AMZN.WEB-DL]",
            ],
            false,
        ),
        (
            [
                "[1080p, 8.3 Mbps] [AMZN.WEB-DL]",
                "[1080p, 8.7 Mbps] [AMZN.WEB-DL]",
            ],
            false,
        ),
        (
            [
                "[1080p, 8.3 Mbps] [AMZN.WEB-DL] [x264]",
                "[1080p, 8.3 Mbps] [NF.WEB-DL] [x264]",
            ],
            false,
        ),
        (
            [
                "[1080p, 8.3 Mbps] [AMZN.WEB-DL] [Dual]",
                "[1080p, 8.3 Mbps] [AMZN.WEB-DL] [x264]",
            ],
            true,
        ),
        (
            [
                "[1080p, 8.3 Mbps] [AMZN.WEBDL] [Dual]",
                "[1080p, 8.3 Mbps] [AMZN.WEBDL] [x264]",
            ],
            true,
        ),
        (
            [
                "[1080p, 8.3 Mbps] [AMZN WEBDL] [Dual]",
                "[1080p, 8.3 Mbps] [AMZN WEBDL] [x264]",
            ],
            false,
        ),
    ] {
        let names = stems(versions);
        let names = names.iter().map(String::as_str).collect::<Vec<_>>();
        assert_eq!(version_label_cut_inside_block(&names), cut, "{versions:?}");
    }
}

const SERVICES: &[StreamingService] = {
    use StreamingService::*;
    &[
        Amazon,
        Netflix,
        AppleTvPlus,
        DisneyPlus,
        HboMax,
        ParamountPlus,
        Peacock,
        Hulu,
        Crunchyroll,
        Funimation,
        Hidive,
        Stan,
        Itunes,
        Bilibili,
        Hotstar,
        BbcIplayer,
        Youtube,
        Abema,
        AbcIview,
        Adn,
        Atv,
        Bcore,
        BGlobal,
        CanalPlus,
        CbcGem,
        Channel4,
        CoupangPlay,
        Crave,
        DcUniverse,
        DiscoveryPlus,
        DisneyPlusHotstar,
        DmmTv,
        Fod,
        FridayVideo,
        HamiVideo,
        Iqiyi,
        Itvx,
        Kktv,
        Kocowa,
        LineTv,
        My5,
        MyTvSuper,
        Nlziet,
        Now,
        OvidTv,
        PatheThuis,
        Play,
        Quibi,
        RokuChannel,
        Salto,
        Showtime,
        StarPlus,
        Syfy,
        Tver,
        Tving,
        Videoland,
        Viki,
        Viu,
        Vrv,
        Wakanim,
        Wavve,
        WeTv,
        Youku,
        YoutubePremium,
    ]
};

#[test]
fn every_service_label_reads_back_as_the_same_service() {
    for service in SERVICES {
        let label = streaming_service_label(*service);
        for source in [".WEB-DL", " WEBDL"] {
            let name =
                format!("Film (2021) [tmdbid-1] - [1080p, 8.3 Mbps] [{label}{source}] [x264]");
            assert_eq!(
                parse_release_metadata(&name).streaming_service,
                Some(*service),
                "{name}"
            );
        }
    }
}

fn film() -> Title {
    let mut title = test_movie_title("Dune");
    title.year = Some(2021);
    title.external_ids = vec![ExternalId::new("tmdb", "438631")];
    title
}

/// A file carrying only the facts a test sets.
fn bare_file(id: &str, path: &str) -> TitleMediaFile {
    let mut file = test_media_file(path);
    file.id = id.to_string();
    file.quality_label = None;
    file.video_width = None;
    file.video_height = None;
    file.video_bitrate_kbps = None;
    file.video_codec = None;
    file.video_bit_depth = None;
    file.video_hdr_format = None;
    file.audio_codec = None;
    file.audio_profile = None;
    file.audio_channels = None;
    file.audio_languages = Vec::new();
    file.audio_streams = Vec::new();
    file.source_type = None;
    file.video_codec_parsed = None;
    file.audio_codec_parsed = None;
    file.audio_channels_parsed = None;
    file.release_group = None;
    file.edition = None;
    file
}

fn analyzed(id: &str, path: &str, kbps: i32) -> TitleMediaFile {
    let mut file = bare_file(id, path);
    file.video_width = Some(1920);
    file.video_height = Some(1080);
    file.video_bitrate_kbps = Some(kbps);
    file.video_codec = Some(crate::release_parser::VideoCodec::H264);
    file.source_type = Some("WEB-DL".to_string());
    file
}

fn plan(files: Vec<TitleMediaFile>, template: &str) -> Vec<RenamePlanItem> {
    let collections = files
        .iter()
        .map(|file| {
            let mut collection = test_movie_collection(&file.file_path);
            collection.id = format!("c-{}", file.id);
            collection.label = None;
            collection
        })
        .collect();
    let mut planning = RenamePlanningState::default();
    build_movie_rename_plan_items(
        &film(),
        collections,
        files,
        &mut MovieRenamePlanOptions {
            uncollected_file_ids: &HashSet::new(),
            colon_replacement: ColonReplacement::Remove,
            recorded_folder: None,
            destination_folder: Path::new("/media/Movies/Film"),
            media_root: "/media/Movies",
            template,
            missing_metadata_policy: &RenameMissingMetadataPolicy::Skip,
            quality_profile_names: &RenameQualityProfileNames::default(),
            planning: &mut planning,
        },
    )
}

fn names(items: &[RenamePlanItem]) -> Vec<String> {
    items
        .iter()
        .map(|item| {
            let path = item.proposed_path.clone().unwrap_or_default();
            path.rsplit('/').next().unwrap_or_default().to_string()
        })
        .collect()
}

/// The name `file` gets, checked to stay the same when renamed again.
fn settled(mut file: TitleMediaFile) -> String {
    let first = names(&plan(vec![file.clone()], MOVIE)).remove(0);
    file.file_path = format!("/media/Movies/Film/{first}");
    let second = names(&plan(vec![file], MOVIE)).remove(0);
    assert_eq!(second, first);
    first
}

#[test]
fn renaming_twice_gives_the_same_name() {
    let sources = [
        "WEB-DL",
        "WEBRip",
        "BluRay",
        "BluRay.REMUX",
        "HDTV",
        "DVDRip",
        "BDRip",
    ];
    for resolution in ["2160p", "4K", "1080p", "720p"] {
        for source in sources {
            for separator in [".", " "] {
                let release = format!(
                    "Dune 2021 [{resolution}] [NF{separator}{source}] DV HDR10 DDP5.1 x265"
                );
                let path = format!("/media/Movies/Film/{release}.mkv");
                settled(bare_file("a", &path));
                let mut file = analyzed("a", &path, 21_000);
                file.source_type = None;
                settled(file);
                // A recorded bitrate and nothing else from analysis.
                let mut file = bare_file("a", &path);
                file.video_bitrate_kbps = Some(21_000);
                settled(file);
            }
        }
    }
    for service in SERVICES {
        let label = streaming_service_label(*service);
        for separator in [".", " "] {
            let path =
                format!("/media/Movies/Film/Dune 2021 1080p {label}{separator}WEB-DL x264.mkv");
            let name = settled(bare_file("a", &path));
            assert!(name.contains(&format!("[{label}.WEB-DL]")), "{name}");
        }
    }
}

#[test]
fn movie_model_renders_every_block() {
    let mut file = analyzed("a", "/media/Movies/Film/Dune.2021.AMZN.mkv", 8_300);
    file.edition = Some("Extended Cut".to_string());
    file.audio_languages = vec!["por".to_string(), "eng".to_string()];
    file.audio_codec = Some("eac3".to_string());
    file.video_hdr_format = Some("Dolby Vision".to_string());
    assert_eq!(
        settled(file),
        "Dune (2021) [tmdbid-438631] - [1080p, 8.3 Mbps] [Extended Cut] [AMZN.WEB-DL] [Dolby Vision] [Dual, x264, EAC3].mkv"
    );
}

#[test]
fn remux_reads_the_same_before_and_after_it_is_recorded() {
    let release = "Dune.2021.2160p.BluRay.REMUX.x265-GRP";
    let parsed = parse_release_metadata(release);
    let (tokens, _) = title_rename_tokens(&film(), None, &parsed, "mkv");
    assert_eq!(tokens["source_label"], "Remux");
    assert_eq!(tokens["source"], "BluRay");
    let mut file = bare_file("a", &format!("/media/Movies/Film/{release}.mkv"));
    file.source_type = Some("Remux".to_string());
    assert!(settled(file).contains("[Remux]"));
}

#[test]
fn rename_bitrate_prefers_measurement_then_estimate_then_current_name() {
    let title = film();
    let label = |file: &TitleMediaFile, name: &str| {
        title_rename_tokens(
            &title,
            Some(RenameMediaEvidence::from_media_file(file, Some(&title))),
            &parse_release_metadata(name),
            "mkv",
        )
        .0["bitrate"]
            .clone()
    };
    let name = "Dune.2021.902.kbps";
    let mut file = bare_file("a", "/media/Movies/Film/Dune.2021.902.kbps.mkv");
    file.size_bytes = 1_250_000_000;
    file.duration_seconds = Some(1_000);
    file.audio_bitrate_kbps = Some(1_000);
    file.audio_streams = [Some(1_000), None, Some(700)]
        .into_iter()
        .map(|bitrate_kbps| crate::AudioStreamDetail {
            codec: None,
            profile: None,
            channels: None,
            language: None,
            name: None,
            bitrate_kbps,
        })
        .collect();
    assert_eq!(label(&file, name), "8.3 Mbps");

    file.video_bitrate_kbps = Some(12_000);
    assert_eq!(label(&file, name), "12 Mbps");
    file.analysis_details.overall_bitrate_bps = Some(13_000_000);
    assert_eq!(label(&file, name), "13 Mbps");

    file.video_bitrate_kbps = Some(0);
    file.analysis_details.overall_bitrate_bps = None;
    file.audio_streams.clear();
    file.audio_bitrate_kbps = Some(1_700);
    assert_eq!(label(&file, name), "8.3 Mbps");

    file.size_bytes = 125_000_000;
    assert_eq!(label(&file, name), "902 kbps");
    file.size_bytes = 1_250_000_000;
    file.duration_seconds = Some(0);
    assert_eq!(label(&file, name), "902 kbps");
    file.duration_seconds = Some(1_000);
    file.size_bytes = 0;
    assert_eq!(label(&file, "Dune.2021.[8.3 Mbps]"), "8.3 Mbps");
    file.duration_seconds = None;
    file.audio_bitrate_kbps = None;
    assert_eq!(label(&file, "Dune.2021"), "");
}

#[test]
fn rename_repeated_audio_language_keeps_only_current_name_markers() {
    use MediaFacet::{Movie, Series};

    for (facet, title_name, suffix, second_language, commentary, expected) in [
        (Movie, "Dune", "[Dual]", "eng", false, "Dual"),
        (Series, "Dune", "[Dual]", "eng", false, "Dual"),
        (Movie, "Dune", "[LEG, Multi-Audio]", "eng", false, "MULTi"),
        (Series, "Dune", "[MULTi]", "eng", false, "MULTi"),
        (Movie, "Dune", "1080p", "eng", false, "LEG"),
        (Movie, "Dune", "[Multi Subs]", "eng", false, "LEG"),
        (Movie, "Dune", "[Dual]", "spa", false, "LEG"),
        (Movie, "Dual", "1080p", "eng", false, "LEG"),
        (Movie, "Dual", "[Dual]", "eng", false, "Dual"),
        (Movie, "Dune", "[Dual]", "eng", true, "LEG"),
    ] {
        let mut title = film();
        let numbering = if facet == Movie { "2021" } else { "S01E01" };
        let name = format!("{title_name}.{numbering}.{suffix}");
        title.facet = facet;
        title.name = title_name.to_string();
        let mut file = bare_file("a", &format!("/media/Movies/Film/{name}.mkv"));
        file.scene_name = Some("Dune.2021.Dual".to_string());
        file.audio_streams = ["eng", second_language]
            .into_iter()
            .map(|language| crate::AudioStreamDetail {
                codec: None,
                profile: None,
                channels: None,
                language: Some(language.to_string()),
                name: None,
                bitrate_kbps: None,
            })
            .collect();
        file.analysis_details.streams = [false, commentary]
            .into_iter()
            .map(|commentary| {
                let mut track = scryer_media_types::StreamDetail {
                    kind: scryer_media_types::StreamKind::Audio,
                    ..Default::default()
                };
                track.metadata.disposition.commentary = Some(commentary);
                track
            })
            .collect();
        let evidence = RenameMediaEvidence::for_template(
            &file,
            &FileNameTemplate::new("{audio_label}"),
            &title,
        );
        let (tokens, _) = title_rename_tokens(
            &title,
            Some(evidence),
            &parse_release_metadata(&name),
            "mkv",
        );
        assert_eq!(
            tokens["audio_label"], expected,
            "{name} ({second_language}, {commentary})"
        );
        assert_eq!(
            tokens["dual_audio_label"],
            if expected == "LEG" { "" } else { expected },
            "{name}"
        );
    }
}

#[test]
fn rename_audio_labels_use_track_evidence_before_name_markers() {
    for (facet, tracks, name, label, languages) in [
        (
            MediaFacet::Movie,
            &[("por", ""), ("und", "")][..],
            "Dune.2021",
            "Dual",
            "POR",
        ),
        (
            MediaFacet::Series,
            &[("por", ""), ("und", "")][..],
            "Dune.S01E01",
            "Dual",
            "POR",
        ),
        (
            MediaFacet::Series,
            &[("por", ""), ("und", "Português 2.0")][..],
            "Dune.S01E01",
            "MULTi",
            "POR",
        ),
        (
            MediaFacet::Movie,
            &[("por", ""), ("por", "")][..],
            "Dune.2021.Dual",
            "",
            "POR",
        ),
        (
            MediaFacet::Movie,
            &[("por", ""), ("new", "")][..],
            "Dune.2021",
            "Dual",
            "POR",
        ),
        (MediaFacet::Anime, &[("new", "")][..], "Dune.S01E01", "", ""),
        (
            MediaFacet::Anime,
            &[("jpn", ""), ("new", "")][..],
            "Dune.S01E01.LEG",
            "Dual",
            "JPN",
        ),
        (
            MediaFacet::Anime,
            &[("jpn", "")][..],
            "Dune.S01E01",
            "LEG",
            "JPN",
        ),
        (
            MediaFacet::Anime,
            &[("und", "Japanese")][..],
            "Dune.S01E01.Dual",
            "LEG",
            "JPN",
        ),
        (
            MediaFacet::Movie,
            &[("eng", ""), ("und", "")][..],
            "Dune.2021.Legendado",
            "LEG",
            "ENG",
        ),
        (
            MediaFacet::Movie,
            &[("und", "")][..],
            "Dune.2021.Dual",
            "",
            "",
        ),
        (MediaFacet::Movie, &[("und", "")][..], "Dune.2021", "", ""),
        (
            MediaFacet::Movie,
            &[("und", ""), ("zxx", "")][..],
            "Dune.2021.Dual",
            "Dual",
            "",
        ),
        (
            MediaFacet::Movie,
            &[("unk", "")][..],
            "Dune.2021.Dublado",
            "",
            "",
        ),
        (
            MediaFacet::Movie,
            &[("eng", ""), ("mis", "")][..],
            "Dune.2021",
            "",
            "ENG",
        ),
        (
            MediaFacet::Movie,
            &[("por", ""), ("por", ""), ("kor", "")][..],
            "Dune.2021",
            "Dual",
            "POR+KOR",
        ),
        (
            MediaFacet::Anime,
            &[("por", ""), ("jpn", ""), ("und", "")][..],
            "Dune.S01E01",
            "MULTi",
            "POR+JPN",
        ),
        (
            MediaFacet::Series,
            &[("und", ""), ("und", "")][..],
            "Dune.S01E01",
            "Dual",
            "",
        ),
        (
            MediaFacet::Series,
            &[("jpn", ""), ("eng", "")][..],
            "Dune.S01E01",
            "LEG",
            "JPN+ENG",
        ),
        (
            MediaFacet::Movie,
            &[("mul", "")][..],
            "Dune.2021.Legendado",
            "LEG",
            "",
        ),
        (
            MediaFacet::Movie,
            &[("zxx", "")][..],
            "Dune.2021.LEG",
            "LEG",
            "",
        ),
    ] {
        let mut title = film();
        title.facet = facet;
        title.language = Some("ja".into());
        let analysis = crate::MediaFileAnalysis {
            audio_streams: tracks
                .iter()
                .map(|(tag, name)| crate::AudioStreamDetail {
                    codec: None,
                    profile: None,
                    channels: None,
                    language: Some((*tag).into()),
                    name: Some((*name).into()),
                    bitrate_kbps: None,
                })
                .collect(),
            audio_languages: vec!["fra".into()],
            ..Default::default()
        };
        let parsed = parse_release_metadata(name);
        let (tokens, _) = title_rename_tokens(
            &title,
            Some(RenameMediaEvidence::from_analysis(&analysis, &title)),
            &parsed,
            "mkv",
        );
        assert_eq!(tokens["audio_label"], label, "{name} {tracks:?}");
        assert_eq!(
            tokens["dual_audio_label"],
            if label == "LEG" { "" } else { label },
            "{name} {tracks:?}"
        );
        assert_eq!(tokens["audio_languages"], languages, "{name} {tracks:?}");
    }
}

#[test]
fn dual_audio_label_renders_in_blocks_and_optional_groups() {
    let template =
        "{[dual_audio_label, video_codec_label]}{?dual_audio_label: - {dual_audio_label}}";
    validate_rename_template(template).unwrap();
    for facet in [MediaFacet::Movie, MediaFacet::Series, MediaFacet::Anime] {
        validate_rename_template_for_facet(template, &facet).unwrap();
    }
    for (label, expected) in [("", "[x264]"), ("Dual", "[Dual, x264] - Dual")] {
        assert_eq!(
            render(
                template,
                &[("dual_audio_label", label), ("video_codec_label", "x264")]
            ),
            expected
        );
    }
}

#[test]
fn rename_audio_falls_back_to_recorded_release_markers() {
    let mut file = bare_file("a", "/media/Movies/Dune.2021.1080p.mkv");
    file.scene_name = Some("Dune.2021.1080p.Dual.x264-GRP".into());
    let template = FileNameTemplate::new("{title}{?dual_audio_label: - dubbed}.{ext}");
    let title = film();
    let evidence = RenameMediaEvidence::for_template(&file, &template, &title);
    let parsed = parse_release_metadata("Dune.2021.1080p.mkv");
    let (tokens, _) = title_rename_tokens(&title, Some(evidence), &parsed, "mkv");
    assert_eq!(tokens["dual_audio_label"], "Dual");
    assert!(settled(file).contains("Dual"));
    let file = bare_file("a", "/media/Movies/Dune.2021.1080p.Dual.x264.mkv");
    assert!(settled(file).contains("Dual"));

    let title = |name: &str| {
        let mut title = film();
        title.name = name.into();
        title
    };
    let label = |title: &Title, name: &str| {
        let parsed = parse_release_metadata(name);
        title_rename_tokens(title, None, &parsed, "mkv").0["audio_label"].clone()
    };
    let dual = title("Dual");
    assert_eq!(label(&dual, "[GRP] Dual.2021.1080p.x264"), "");
    assert_eq!(label(&dual, "[GRP] Dual.2021.1080p.DUAL.x264"), "Dual");
}

#[test]
fn commentary_tracks_do_not_make_multi() {
    let stream = |language: &str| crate::AudioStreamDetail {
        codec: Some("aac".to_string()),
        profile: None,
        channels: Some(2),
        language: Some(language.to_string()),
        name: None,
        bitrate_kbps: None,
    };
    let track = |commentary: bool| {
        let mut track = scryer_media_types::StreamDetail {
            kind: scryer_media_types::StreamKind::Audio,
            ..Default::default()
        };
        track.metadata.disposition.commentary = Some(commentary);
        track
    };
    let details = scryer_media_types::AnalysisDetails {
        streams: vec![track(false), track(true)],
        ..Default::default()
    };
    let streams = [stream("por"), stream("por")];
    let audio = crate::audio_requirements::resolve_file_audio(&streams, &details, &[], None);
    assert_eq!(audio.portuguese_tracks, 1);
    assert_eq!(audio.track_count, 1);
}

#[test]
fn only_tied_versions_drop_the_hyphen_and_the_dot() {
    let mut first = analyzed("a", "/media/Movies/Film/one.AMZN.mkv", 8_300);
    first.audio_languages = vec!["por".to_string(), "eng".to_string()];
    let second = analyzed("b", "/media/Movies/Film/two.AMZN.mkv", 8_300);
    let third = analyzed("c", "/media/Movies/Film/three.mkv", 4_000);
    let items = plan(vec![first.clone(), second.clone()], MOVIE);
    let tied = names(&items);
    assert!(
        tied.iter().all(|name| name.contains("[AMZN WEBDL]")),
        "{tied:?}"
    );
    // Renaming the tied names again changes nothing.
    first.file_path = format!("/media/Movies/Film/{}", tied[0]);
    second_stays(second, &tied[1], first, &tied);

    let apart = names(&plan(
        vec![
            analyzed("a", "/media/Movies/Film/one.AMZN.mkv", 8_300),
            third,
        ],
        MOVIE,
    ));
    assert!(
        apart.iter().all(|name| name.contains("WEB-DL]")),
        "{apart:?}"
    );
}

fn second_stays(mut second: TitleMediaFile, name: &str, first: TitleMediaFile, tied: &[String]) {
    second.file_path = format!("/media/Movies/Film/{name}");
    assert_eq!(names(&plan(vec![first, second], MOVIE)), tied);
}

#[test]
fn identical_versions_stay_a_conflict() {
    let items = plan(
        vec![
            analyzed("a", "/media/Movies/Film/one.mkv", 8_300),
            analyzed("b", "/media/Movies/Film/two.mkv", 8_300),
        ],
        MOVIE,
    );
    let conflicts = items
        .iter()
        .filter(|item| item.reason_code == "collision_within_plan")
        .count();
    assert_eq!(conflicts, 1);
}

#[test]
fn long_names_keep_whole_blocks_the_extension_and_room_for_the_mark() {
    for template in [MOVIE, "{title} - {[quality_label, bitrate]}"] {
        let values = [
            ("title", "Ação ".repeat(60)),
            ("title_without_year", "Ação ".repeat(60)),
            ("quality_label", "1080p".to_string()),
            ("bitrate", "8.3 Mbps".to_string()),
            ("ext", "mkv".to_string()),
        ]
        .map(|(name, value)| (name.to_string(), value))
        .into();
        let name = render_rename_file_name(template, &values);
        let stem = name.strip_suffix(".mkv").unwrap_or(&name);
        assert!(stem.ends_with("[1080p, 8.3 Mbps]"), "{name}");
        assert!(stem.len() + ".enc.mkv".len() <= 216, "{}", stem.len());
    }
}

#[test]
fn long_names_without_blocks_are_cut_as_before() {
    let values = [
        ("title".to_string(), "a".repeat(230)),
        ("ext".to_string(), "mkv".to_string()),
    ]
    .into();
    assert_eq!(
        render_rename_template("{title} - release_tags.{ext}", &values),
        format!("{}.mkv", "a".repeat(212))
    );
}

#[test]
fn episode_model_renders_double_and_special() {
    let mut title = film();
    title.name = "Show (2020)".to_string();
    title.year = Some(2020);
    title.external_ids = Vec::new();
    title.facet = MediaFacet::Series;
    for (season, episode, expected) in [
        ("1", "5", "Show (2020) S01E05.mkv"),
        ("1", "02-03", "Show (2020) S01E02-E03.mkv"),
        ("0", "1", "Show (2020) S00E01.mkv"),
    ] {
        let (mut tokens, _) =
            title_rename_tokens(&title, None, &parse_release_metadata("x"), "mkv");
        insert_series_rename_tokens(
            &mut tokens,
            SeriesRenameNumbering {
                season,
                season_order: season,
                episode,
                absolute_episode: "",
                episode_title: "",
                season_name: "",
            },
        );
        assert_eq!(render_rename_template(EPISODE, &tokens), expected);
    }
}

#[test]
fn every_resolution_reads_back_from_every_format_a_template_writes() {
    let templates = [
        "{title} - {[quality_label, source_label]}.{ext}",
        "{title} - {[source_label, quality_label]}.{ext}",
        "{title} - {[quality_label.source_label]}.{ext}",
        "{title} - {(quality_label)}.{ext}",
        "{title} - {quality_label}.{ext}",
        "{title}.{quality_label}.{source_label}.{ext}",
        "{title} {quality_label} {source_label}.{ext}",
        "{title}_{quality_label}.{ext}",
    ];
    for resolution in ["2160p", "1080p", "720p", "576p", "480p"] {
        for template in templates {
            let path = format!("/media/Movies/Film/Dune.2021.{resolution}.WEB-DL.mkv");
            let mut file = bare_file("a", &path);
            let first = names(&plan(vec![file.clone()], template)).remove(0);
            let label = if resolution == "2160p" {
                "4K"
            } else {
                resolution
            };
            assert!(first.contains(label), "{template} {resolution}: {first}");
            file.file_path = format!("/media/Movies/Film/{first}");
            let second = names(&plan(vec![file], template)).remove(0);
            assert_eq!(second, first, "{template} {resolution}");
        }
    }
}

#[test]
fn import_and_rename_end_a_name_with_the_extension() {
    let tokens = [("title", "Dune"), ("quality_label", "4K"), ("ext", "mkv")]
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .into();
    for template in [
        "{title} - {[quality_label]}",
        "{title} - {[quality_label]}.{ext}",
        "{title} - {[quality_label]}.{EXT}",
    ] {
        assert_eq!(
            render_rename_file_name(template, &tokens),
            "Dune - [4K].mkv",
            "{template}"
        );
        let file = analyzed("a", "/media/Movies/Film/x.mkv", 8_000);
        let renamed = names(&plan(vec![file], template)).remove(0);
        assert_eq!(renamed, "Dune - [1080p].mkv", "{template}");
    }
}

#[test]
fn private_use_characters_in_a_template_are_kept() {
    assert_eq!(
        render(
            "{title} \u{E002} {year}.{ext}",
            &[("title", "A\u{E002}B"), ("year", "2021"), ("ext", "mkv")]
        ),
        "A\u{E002}B \u{E002} 2021.mkv"
    );
}

#[test]
fn punctuation_that_introduces_an_empty_block_goes_with_it() {
    let values = [("title", "Dune"), ("year", "2021"), ("ext", "mkv")];
    for (template, expected) in [
        ("{title}, {[edition]}.{ext}", "Dune.mkv"),
        ("{title}; {[edition]}", "Dune"),
        ("{title} - {[edition]}, {[source]}.{ext}", "Dune.mkv"),
        ("{title}, {[edition]} {[year]}.{ext}", "Dune, [2021].mkv"),
        ("{title} - {[edition]} - {year}.{ext}", "Dune - 2021.mkv"),
        ("{[edition]}, {title}.{ext}", "Dune.mkv"),
    ] {
        assert_eq!(render(template, &values), expected, "{template}");
    }
}

#[test]
fn an_upper_case_extension_token_and_a_trailing_group_keep_blocks_whole() {
    for template in [
        "{title} - {[quality_label, bitrate]}.{EXT}",
        "{title} - {[quality_label, bitrate]}{?quality_profile: - {quality_profile}}.{ext}",
    ] {
        let values = [
            ("title", "a".repeat(230)),
            ("quality_label", "1080p".to_string()),
            ("bitrate", "8.3 Mbps".to_string()),
            ("quality_profile", "HD".to_string()),
            ("ext", "mkv".to_string()),
        ]
        .map(|(name, value)| (name.to_string(), value))
        .into();
        let name = render_rename_template(template, &values);
        assert!(name.contains("[1080p, 8.3 Mbps]"), "{template}: {name}");
        assert!(name.ends_with(".mkv"), "{name}");
    }
}

#[test]
fn a_truncate_limit_of_any_size_is_accepted_and_renders() {
    let values = [("title", "Dune"), ("ext", "mkv")];
    for limit in ["65536", "18446744073709551616"] {
        let template = format!("{{title|truncate:{limit}}}.{{ext}}");
        validate_rename_template(&template).expect("any positive number");
        assert_eq!(render(&template, &values), "Dune.mkv");
    }
    for limit in ["", "0", "-1", "x"] {
        let template = format!("{{title|truncate:{limit}}}.{{ext}}");
        assert!(validate_rename_template(&template).is_err(), "{limit}");
    }
}

#[test]
fn an_import_whose_template_writes_nothing_is_named_after_the_title() {
    let tokens = [("title", "Dune"), ("ext", "mkv")]
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .into();
    assert_eq!(render_rename_file_name("{[edition]}", &tokens), "Dune.mkv");
}

#[test]
fn a_quality_profile_block_after_a_dot_is_refused_like_the_token() {
    assert!(rename_template_quality_profile_follows_dot(
        "{title}.{[quality_profile]}.{ext}"
    ));
    assert!(!rename_template_quality_profile_follows_dot(
        "{title} {[quality_profile]}.{ext}"
    ));
}
