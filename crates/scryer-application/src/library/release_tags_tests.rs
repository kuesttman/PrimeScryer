use super::library_rename_tests::{test_media_file, test_movie_collection, test_movie_title};
use super::release_tags::{
    ReleaseTagFacts, episode_code, first_block, hyphenless_web_dl, release_tags,
};
use super::*;
use scryer_domain::{ExternalId, MediaFacet, Title};

use crate::release_parser::StreamingService;

const MOVIE: &str = "{title_without_year}{?year: ({year})}{?tmdb_id: [tmdbid-{tmdb_id}]}{?release_tags: - {release_tags}}.{ext}";
const EPISODE: &str =
    "{title_without_year}{?year: ({year})} {episode_code}{?release_tags: - {release_tags}}.{ext}";

fn langs(codes: &[&str]) -> Vec<String> {
    codes.iter().map(|code| code.to_string()).collect()
}

fn web_facts(languages: &[String]) -> ReleaseTagFacts<'_> {
    ReleaseTagFacts {
        quality: "1080p",
        bitrate_kbps: Some(8_300),
        source: "WEB-DL",
        audio_languages: languages,
        video_codec: "H.264",
        audio_codec: "EAC3",
        audio_channels: "5.1",
        ..ReleaseTagFacts::default()
    }
}

#[test]
fn release_tags_movie_with_edition_and_service() {
    let languages = langs(&["POR", "ENG"]);
    let facts = ReleaseTagFacts {
        edition: "Extended Cut",
        streaming_service: Some(&StreamingService::Amazon),
        ..web_facts(&languages)
    };
    assert_eq!(
        release_tags(&facts),
        "[1080p, 8.3 Mbps] [Extended Cut] [AMZN WEB-DL] [Dual, x264, EAC3]"
    );
}

#[test]
fn release_tags_4k_puts_hdr_in_its_own_block() {
    let languages = langs(&["POR", "ENG"]);
    let facts = ReleaseTagFacts {
        quality: "2160p",
        bitrate_kbps: Some(21_300),
        streaming_service: Some(&StreamingService::Netflix),
        dynamic_range: "DV HDR10",
        video_codec: "H.265",
        ..web_facts(&languages)
    };
    assert_eq!(
        release_tags(&facts),
        "[4K, 21 Mbps] [NF WEB-DL] [Dolby Vision] [Dual, x265, EAC3]"
    );
}

#[test]
fn release_tags_bitrate_spelling() {
    let spelled = |kbps| {
        release_tags(&ReleaseTagFacts {
            bitrate_kbps: Some(kbps),
            ..ReleaseTagFacts::default()
        })
    };
    assert_eq!(spelled(478), "[478 kbps]");
    assert_eq!(spelled(1_000), "[1.0 Mbps]");
    assert_eq!(spelled(9_949), "[9.9 Mbps]");
    assert_eq!(spelled(9_960), "[10 Mbps]");
    assert_eq!(spelled(36_200), "[36 Mbps]");
    assert_eq!(spelled(0), "");
}

#[test]
fn release_tags_episode_spells_channels_and_languages() {
    let languages = langs(&["JPN", "POR"]);
    let facts = ReleaseTagFacts {
        streaming_service: Some(&StreamingService::Crunchyroll),
        audio_codec: "AAC",
        audio_channels: "2.0",
        episodic: true,
        portuguese_tracks: 1,
        ..web_facts(&languages)
    };
    assert_eq!(
        release_tags(&facts),
        "[1080p, 8.3 Mbps] [CR WEB-DL] [Dual, x264, AAC 2.0]"
    );
    let two_portuguese = ReleaseTagFacts {
        portuguese_tracks: 2,
        ..facts.clone()
    };
    assert!(release_tags(&two_portuguese).contains("[MULTi, x264, AAC 2.0]"));
    let japanese = langs(&["JPN"]);
    let subtitled = ReleaseTagFacts {
        audio_languages: &japanese,
        ..facts
    };
    assert!(release_tags(&subtitled).contains("[LEG, x264, AAC 2.0]"));
}

#[test]
fn release_tags_leave_no_empty_block_or_stray_comma() {
    assert_eq!(release_tags(&ReleaseTagFacts::default()), "");
    let only_codec = ReleaseTagFacts {
        video_codec: "H.265",
        dynamic_range: "SDR",
        ..ReleaseTagFacts::default()
    };
    assert_eq!(release_tags(&only_codec), "[x265]");
    let only_quality = ReleaseTagFacts {
        quality: "720p",
        dual_audio_hint: true,
        ..ReleaseTagFacts::default()
    };
    assert_eq!(release_tags(&only_quality), "[720p] [Dual]");
}

#[test]
fn release_tags_tie_helpers() {
    let tags = "[1080p, 8.3 Mbps] [AMZN WEB-DL] [Dual]";
    assert_eq!(first_block(tags), "[1080p, 8.3 Mbps]");
    assert_eq!(first_block(""), "");
    assert_eq!(
        hyphenless_web_dl(tags),
        "[1080p, 8.3 Mbps] [AMZN WEBDL] [Dual]"
    );
}

#[test]
fn episode_code_single_double_and_special() {
    assert_eq!(episode_code("1", "5"), "S01E05");
    assert_eq!(episode_code("1", "02-03"), "S01E02-E03");
    assert_eq!(episode_code("0", "1"), "S00E01");
    assert_eq!(episode_code("", "1"), "");
    assert_eq!(episode_code("1", ""), "");
}

fn film(name: &str) -> Title {
    let mut title = test_movie_title(name);
    title.year = Some(2021);
    title.external_ids = vec![ExternalId::new("tmdb", "438631")];
    title
}

fn version(id: &str, path: &str, kbps: u64) -> (Collection, TitleMediaFile) {
    let mut file = test_media_file(path);
    file.id = id.to_string();
    // Only the facts each test names: the shared fixture carries more.
    file.edition = None;
    file.video_hdr_format = None;
    file.audio_codec = None;
    file.audio_profile = None;
    file.audio_channels = None;
    file.audio_languages = Vec::new();
    file.audio_streams = Vec::new();
    file.audio_codec_parsed = None;
    file.audio_channels_parsed = None;
    file.video_width = Some(1920);
    file.video_height = Some(1080);
    file.video_bitrate_kbps = Some(i32::try_from(kbps).unwrap());
    file.video_codec = Some(crate::release_parser::VideoCodec::H264);
    file.source_type = Some("WEB-DL".to_string());
    let mut collection = test_movie_collection(path);
    collection.id = format!("c-{id}");
    collection.label = None;
    (collection, file)
}

fn plan(versions: Vec<(Collection, TitleMediaFile)>, title: &Title) -> Vec<RenamePlanItem> {
    let (collections, files): (Vec<_>, Vec<_>) = versions.into_iter().unzip();
    let mut planning = RenamePlanningState::default();
    build_movie_rename_plan_items(
        title,
        collections,
        files,
        &mut MovieRenamePlanOptions {
            recorded_folder: None,
            destination_folder: Path::new("/media/Movies/Film"),
            media_root: "/media/Movies",
            template: MOVIE,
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

#[test]
fn movie_plan_renders_the_approved_name_and_is_stable() {
    let (collection, file) = version("a", "/media/Movies/Film/Dune.2021.AMZN.mkv", 8_300);
    let first = names(&plan(vec![(collection, file)], &film("Dune")));
    let expected = "Dune (2021) [tmdbid-438631] - [1080p, 8.3 Mbps] [AMZN WEB-DL] [x264].mkv";
    assert_eq!(first, vec![expected.to_string()]);
    let (collection, file) = version("a", &format!("/media/Movies/Film/{expected}"), 8_300);
    assert_eq!(names(&plan(vec![(collection, file)], &film("Dune"))), first);
}

#[test]
fn movie_plan_drops_the_hyphen_only_for_tied_versions() {
    let items = plan(
        vec![
            version("a", "/media/Movies/Film/one.AMZN.mkv", 8_300),
            version("b", "/media/Movies/Film/two.NF.mkv", 8_300),
            version("c", "/media/Movies/Film/three.mkv", 4_000),
        ],
        &film("Dune"),
    );
    let mut rendered = names(&items);
    rendered.sort();
    assert_eq!(
        rendered,
        vec![
            "Dune (2021) [tmdbid-438631] - [1080p, 4.0 Mbps] [WEB-DL] [x264].mkv",
            "Dune (2021) [tmdbid-438631] - [1080p, 8.3 Mbps] [AMZN WEBDL] [x264].mkv",
            "Dune (2021) [tmdbid-438631] - [1080p, 8.3 Mbps] [NF WEBDL] [x264].mkv",
        ]
    );
}

#[test]
fn movie_plan_reports_identical_versions_as_a_conflict() {
    let items = plan(
        vec![
            version("a", "/media/Movies/Film/one.mkv", 8_300),
            version("b", "/media/Movies/Film/two.mkv", 8_300),
        ],
        &film("Dune"),
    );
    assert_eq!(
        items
            .iter()
            .filter(|item| item.reason_code == "collision_within_plan")
            .count(),
        1
    );
    assert!(names(&items).iter().all(|name| !name.contains("(1)")));
}

#[test]
fn movie_name_replaces_forbidden_characters() {
    let (collection, file) = version("a", "/media/Movies/Film/x.mkv", 8_300);
    let rendered = names(&plan(vec![(collection, file)], &film("Who? A/B: \"C\"")));
    assert!(
        rendered[0].starts_with("Who A B C (2021) [tmdbid-438631] - ["),
        "{rendered:?}"
    );
}

#[test]
fn long_title_is_shortened_without_cutting_the_tags() {
    let (collection, file) = version("a", "/media/Movies/Film/x.mkv", 8_300);
    let rendered = names(&plan(vec![(collection, file)], &film(&"Ação ".repeat(60))));
    assert!(rendered[0].len() <= 216, "{}", rendered[0].len());
    assert!(
        rendered[0].ends_with(" (2021) [tmdbid-438631] - [1080p, 8.3 Mbps] [WEB-DL] [x264].mkv"),
        "{rendered:?}"
    );
}

#[test]
fn episode_template_renders_double_and_special() {
    let title = Title {
        facet: MediaFacet::Series,
        ..film("Show (2020)")
    };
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
fn approved_templates_pass_validation_and_season_folders_render() {
    validate_rename_template_for_facet(MOVIE, &MediaFacet::Movie).unwrap();
    validate_rename_template_for_facet(EPISODE, &MediaFacet::Anime).unwrap();
    assert!(validate_rename_template_for_facet(EPISODE, &MediaFacet::Movie).is_err());
    let season = "Temporada {season:2}{?season_name: - {season_name}}";
    validate_season_folder_template(season).unwrap();
    validate_specials_folder_template("Temporada 00").unwrap();
    let folder = |name: &str| {
        render_title_folder_template(
            season,
            &[("season", "2"), ("season_name", name)]
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .into(),
        )
    };
    assert_eq!(folder(""), "Temporada 02");
    assert_eq!(folder("Nome"), "Temporada 02 - Nome");
}
