//! The assembling layer end to end: real file names through the parser, the
//! stored bridge through the existing translator, into the engine. Every
//! title, group and date here is invented.

use chrono::NaiveDate;
use scryer_domain::{
    AnimeCommunitySeason, AnimeCommunitySeasonRange, AnimeNumberingBridge, Episode, EpisodeType,
    MediaFacet, NumberingBridgeSource, Title,
};

use super::assemble::{FolderFile, propose_title_folder_episode_map};
use super::engine::{FileProposal, FolderEpisodeMap, Reading};
use super::reasons::{evidence, refusal};

const SERIES_NAME: &str = "Iron Kestrel";

fn title(facet: MediaFacet) -> Title {
    Title {
        id: "title-1".to_string(),
        name: SERIES_NAME.to_string(),
        library_id: scryer_domain::default_library_id_for_facet(&facet),
        facet,
        root_folder_id: scryer_domain::root_folder_id_for_path("/data/test"),
        monitored: true,
        tags: Vec::new(),
        canonical_tags: Vec::new(),
        external_ids: Vec::new(),
        created_by: None,
        created_at: chrono::Utc::now(),
        year: Some(2020),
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

fn episode(number: u32, absolute: Option<u32>, aired: NaiveDate) -> Episode {
    Episode {
        layout: None,
        id: format!("ep-{number}"),
        title_id: "title-1".to_string(),
        collection_id: Some("season-1".to_string()),
        episode_type: EpisodeType::Standard,
        episode_number: Some(number.to_string()),
        season_number: Some("1".to_string()),
        episode_label: None,
        title: None,
        air_date: Some(aired.format("%Y-%m-%d").to_string()),
        duration_seconds: Some(1_440),
        has_multi_audio: false,
        has_subtitle: false,
        is_filler: false,
        is_recap: false,
        absolute_number: absolute.map(|value| value.to_string()),
        contiguous_absolute_number: None,
        overview: None,
        tvdb_id: None,
        tmdb_id: None,
        image_url: None,
        monitored: true,
        created_at: chrono::Utc::now(),
    }
}

fn day(year: i32, month: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(year, month, day).expect("valid date")
}

/// One catalog season of twenty-eight, aired as thirteen weekly episodes, a
/// pause of half a year, then fifteen more: what releases call seasons one
/// and two.
fn one_season_aired_as_two_cours(with_absolute: bool) -> Vec<Episode> {
    (1..=28u32)
        .map(|number| {
            let aired = if number <= 13 {
                day(2020, 1, 5) + chrono::Duration::days(i64::from(number - 1) * 7)
            } else {
                day(2020, 10, 4) + chrono::Duration::days(i64::from(number - 14) * 7)
            };
            episode(number, with_absolute.then_some(number), aired)
        })
        .collect()
}

/// A single season of twelve weekly episodes.
fn one_plain_season() -> Vec<Episode> {
    (1..=12u32)
        .map(|number| {
            let aired = day(2020, 1, 5) + chrono::Duration::days(i64::from(number - 1) * 7);
            episode(number, Some(number), aired)
        })
        .collect()
}

/// The stored release-order bridge: release season two is episodes fourteen
/// to twenty-eight of catalog season one.
fn release_order_bridge() -> AnimeNumberingBridge {
    AnimeNumberingBridge {
        source: NumberingBridgeSource::TmdbRelease,
        seasons: vec![AnimeCommunitySeason {
            index: 2,
            episode_count: Some(15),
            ranges: vec![AnimeCommunitySeasonRange {
                community_episode_start: 1,
                community_episode_end: Some(15),
                tvdb_season: 1,
                tvdb_episode_start: 14,
                tvdb_episode_end: Some(28),
            }],
            ..Default::default()
        }],
        ..Default::default()
    }
}

fn release_name(season: u32, number: u32) -> String {
    format!("Iron.Kestrel.S{season:02}E{number:02}.1080p.WEB-DL.AAC2.0.H.264-GRP.mkv")
}

fn propose(
    title: &Title,
    episodes: &[Episode],
    bridge: Option<&AnimeNumberingBridge>,
    paths: &[String],
) -> FolderEpisodeMap {
    let files = paths
        .iter()
        .map(|path| FolderFile {
            relative_path: path,
            ..Default::default()
        })
        .collect::<Vec<_>>();
    propose_title_folder_episode_map(title, episodes, bridge, &files, day(2030, 1, 1))
}

fn file<'a>(map: &'a FolderEpisodeMap, key: &str) -> &'a FileProposal {
    map.files
        .iter()
        .find(|file| file.key == key)
        .unwrap_or_else(|| panic!("no proposal for {key}"))
}

fn coordinates(proposal: &FileProposal) -> Vec<(u32, u32)> {
    proposal
        .episodes
        .iter()
        .map(|episode| (episode.season, episode.episode))
        .collect()
}

#[test]
fn a_release_season_folder_lands_on_the_stretch_of_the_catalog_season_it_fills() {
    let paths = (1..=15)
        .map(|number| release_name(2, number))
        .collect::<Vec<_>>();
    let map = propose(
        &title(MediaFacet::Anime),
        &one_season_aired_as_two_cours(true),
        None,
        &paths,
    );

    assert_eq!(map.summary.decided, 15);
    for (number, path) in (1..=15u32).zip(&paths) {
        let proposal = file(&map, path);
        assert_eq!(proposal.refusal, None, "{path}");
        assert_eq!(proposal.reading, Some(Reading::Cour), "{path}");
        assert_eq!(coordinates(proposal), vec![(1, 13 + number)], "{path}");
    }
}

#[test]
fn a_lone_release_season_file_is_placed_only_when_the_stored_bridge_translates_it() {
    let title = title(MediaFacet::Series);
    let episodes = one_season_aired_as_two_cours(false);
    let paths = vec![release_name(2, 3)];

    // Alone, the file cannot show which numbering it was written in.
    let unbridged = propose(&title, &episodes, None, &paths);
    let proposal = file(&unbridged, &paths[0]);
    assert_eq!(proposal.refusal, Some(refusal::READING_UNCORROBORATED));
    assert!(proposal.episodes.is_empty());

    // The existing translator reads the stored bridge, and its answer decides.
    let bridge = release_order_bridge();
    let bridged = propose(&title, &episodes, Some(&bridge), &paths);
    let proposal = file(&bridged, &paths[0]);
    assert_eq!(proposal.refusal, None);
    assert_eq!(proposal.reading, Some(Reading::Bridge));
    assert_eq!(proposal.evidence, vec![evidence::BRIDGE_TRANSLATED]);
    assert_eq!(coordinates(proposal), vec![(1, 16)]);
    assert_eq!(proposal.episodes[0].id, "ep-16");
}

#[test]
fn a_season_folder_yields_versions_a_folder_season_and_named_intruders() {
    let first = format!("Season 01/{}", release_name(1, 1));
    let second = "Season 01/Iron.Kestrel.S01E01.720p.WEB-DL.AAC2.0.H.264-OTHER.mkv".to_string();
    let bare = "Season 01/[Group] Iron Kestrel - 05 [1080p].mkv".to_string();
    let foreign = "Season 01/Copper.Finch.S01E02.1080p.WEB-DL.AAC2.0.H.264-GRP.mkv".to_string();
    let creditless = "Season 01/Iron Kestrel - NCOP [1080p].mkv".to_string();
    let paths = vec![
        first.clone(),
        second.clone(),
        bare.clone(),
        foreign.clone(),
        creditless.clone(),
    ];
    let map = propose(&title(MediaFacet::Anime), &one_plain_season(), None, &paths);

    // Two releases of the first episode are two versions of it.
    assert_eq!(coordinates(file(&map, &first)), vec![(1, 1)]);
    assert_eq!(coordinates(file(&map, &second)), vec![(1, 1)]);
    assert_eq!(map.versions.len(), 1);
    assert_eq!(map.versions[0].files, vec![first.clone(), second.clone()]);
    assert_eq!(map.versions[0].distinct_variants, 2);
    assert!(!map.versions[0].has_duplicates);

    // A bare number takes its season from the folder, and says so.
    let proposal = file(&map, &bare);
    assert_eq!(coordinates(proposal), vec![(1, 5)]);
    assert!(proposal.evidence.contains(&evidence::SEASON_FROM_FOLDER));

    // Another series and a creditless opening are refused by what they are.
    assert_eq!(file(&map, &foreign).refusal, Some(refusal::FOREIGN_TITLE));
    assert_eq!(
        file(&map, &creditless).refusal,
        Some(refusal::EXTRA_NOT_EPISODE)
    );
    assert_eq!(map.summary.decided, 3);
}

#[test]
fn a_title_with_accents_is_known_under_the_unaccented_name_a_file_carries() {
    let mut title = title(MediaFacet::Anime);
    title.name = "Diário de Ferro".to_string();
    let paths = vec![
        "Diario.de.Ferro.S01E01.1080p.WEB-DL.AAC2.0.H.264-GRP.mkv".to_string(),
        "Diário de Ferro (2020) S01E02 - [1080p, x264, AAC 2.0].mkv".to_string(),
    ];
    let map = propose(&title, &one_plain_season(), None, &paths);

    assert_eq!(coordinates(file(&map, &paths[0])), vec![(1, 1)]);
    assert_eq!(coordinates(file(&map, &paths[1])), vec![(1, 2)]);
    assert_eq!(map.summary.refused, 0);
}

#[test]
fn bridge_cannot_choose_one_of_two_catalog_rows_by_input_order() {
    let mut episodes = one_season_aired_as_two_cours(false);
    let mut duplicate = episodes[15].clone();
    duplicate.id = "ep-16-duplicate".into();
    episodes.push(duplicate);
    let title = title(MediaFacet::Anime);
    let bridge = release_order_bridge();
    for _ in 0..2 {
        let map = propose(&title, &episodes, Some(&bridge), &[release_name(2, 3)]);
        assert!(map.files[0].refusal.is_some());
        episodes.reverse();
    }
}

#[test]
fn parent_folder_can_contradict_an_otherwise_matching_file() {
    let map = propose(
        &title(MediaFacet::Anime),
        &one_plain_season(),
        None,
        &["Iron Kestrel (2024) Live Action/[Grp] Iron Kestrel - 05 [1080p].mkv".into()],
    );
    assert!(map.files[0].refusal.is_some());
}

#[test]
fn public_map_indexes_catalog_and_bridge_once_for_twenty_thousand_files() {
    use super::assemble::FOLDER_INDEX_WORK;
    use crate::anime_numbering::FOLDER_NUMBERING_WORK;

    let mut catalog = Vec::new();
    let mut paths = Vec::new();
    let mut bridge = release_order_bridge();
    bridge.seasons.clear();
    for season in 1..=200 {
        let release_season = season + 200;
        bridge.seasons.push(AnimeCommunitySeason {
            index: release_season,
            episode_count: Some(100),
            ranges: vec![AnimeCommunitySeasonRange {
                community_episode_start: 1,
                community_episode_end: Some(100),
                tvdb_season: season,
                tvdb_episode_start: 1,
                tvdb_episode_end: Some(100),
            }],
            ..Default::default()
        });
        for number in 1..=100 {
            let mut entry = episode(number, None, day(2020, 1, 5));
            entry.id = format!("s{season}e{number}");
            entry.season_number = Some(season.to_string());
            entry.title = Some(format!("Invented story {season} part {number}"));
            catalog.push(entry);
            paths.push(release_name(release_season.try_into().unwrap(), number));
        }
    }

    FOLDER_INDEX_WORK.set([0; 6]);
    FOLDER_NUMBERING_WORK.set([0; 3]);
    let map = propose(&title(MediaFacet::Anime), &catalog, Some(&bridge), &paths);
    assert_eq!(map.summary.decided, 20_000);
    assert!(
        map.files
            .iter()
            .all(|file| file.reading == Some(Reading::Bridge))
    );
    assert_eq!(FOLDER_INDEX_WORK.get(), [1, 20_000, 1, 200, 20_000, 0]);
    assert_eq!(FOLDER_NUMBERING_WORK.get(), [20_000, 40_000, 20_000]);
}

#[test]
fn bridge_pointing_at_an_absent_row_cannot_fall_back_to_a_literal() {
    let mut episodes = one_plain_season();
    let mut literal = episode(3, Some(15), day(2020, 10, 1));
    literal.id = "s2e3".into();
    literal.season_number = Some("2".into());
    episodes.push(literal);
    let map = propose(
        &title(MediaFacet::Anime),
        &episodes,
        Some(&release_order_bridge()),
        &[release_name(2, 3)],
    );
    assert_eq!(map.files[0].refusal, Some(refusal::BRIDGE_AMBIGUOUS));
}

#[test]
fn only_file_name_can_explicitly_assign_an_ova_to_season_zero() {
    let mut episodes = one_plain_season();
    let mut special = episode(2, None, day(2021, 1, 5));
    special.id = "ova-2".into();
    special.season_number = Some("0".into());
    special.episode_type = EpisodeType::Ova;
    episodes.push(special);
    let loose = "Season 01/Iron Kestrel OVA 2.mkv".to_string();
    let explicit = "Specials/Iron.Kestrel.S00E02.1080p.mkv".to_string();
    let map = propose(
        &title(MediaFacet::Anime),
        &episodes,
        None,
        &[loose.clone(), explicit.clone()],
    );
    assert!(file(&map, &loose).refusal.is_some());
    assert_eq!(coordinates(file(&map, &explicit)), vec![(0, 2)]);
}

// ── a number the bridge did not translate ─────────────────────────────────

fn season_of(season: u32, count: u32, first: NaiveDate, first_absolute: u32) -> Vec<Episode> {
    (1..=count)
        .map(|number| {
            let aired = first + chrono::Duration::days(i64::from(number - 1) * 7);
            let mut entry = episode(number, Some(first_absolute + number - 1), aired);
            entry.id = format!("s{season}e{number}");
            entry.season_number = Some(season.to_string());
            entry
        })
        .collect()
}

fn two_plain_seasons() -> Vec<Episode> {
    let mut episodes = season_of(1, 12, day(2020, 1, 5), 1);
    episodes.extend(season_of(2, 12, day(2021, 1, 3), 13));
    episodes
}

/// A bridge whose only cour is known by a name of its own.
fn named_cour_bridge(ranges: Vec<AnimeCommunitySeasonRange>) -> AnimeNumberingBridge {
    let mut bridge = release_order_bridge();
    bridge.seasons[0].titles = vec!["Iron Kestrel Rising Moon".to_string()];
    bridge.seasons[0].ranges = ranges;
    bridge
}

fn bare_names(numbers: std::ops::RangeInclusive<u32>) -> Vec<String> {
    numbers
        .map(|number| format!("[Grp] Iron Kestrel - {number:02} [1080p].mkv"))
        .collect()
}

#[test]
fn a_stored_bridge_does_not_vouch_for_numbers_written_without_a_season() {
    let title = title(MediaFacet::Anime);
    let episodes = one_season_aired_as_two_cours(true);
    let paths = bare_names(1..=12);
    let unbridged = propose(&title, &episodes, None, &paths);
    let bridged = propose(&title, &episodes, Some(&release_order_bridge()), &paths);
    for map in [&unbridged, &bridged] {
        for path in &paths {
            assert_eq!(
                file(map, path).refusal,
                Some(refusal::BARE_NUMBER_MAY_RESTART),
                "{path}"
            );
        }
    }

    // The whole series in one folder still counts straight through.
    let paths = bare_names(1..=28);
    let map = propose(&title, &episodes, Some(&release_order_bridge()), &paths);
    for (number, path) in (1..=28u32).zip(&paths) {
        assert_eq!(coordinates(file(&map, path)), vec![(1, number)], "{path}");
        assert_eq!(file(&map, path).reading, Some(Reading::Absolute), "{path}");
    }
}

#[test]
fn a_stored_bridge_does_not_take_a_season_folder_file_to_another_season() {
    let title = title(MediaFacet::Anime);
    let mut bridge = release_order_bridge();
    bridge.seasons[0].index = 5;
    for bridge in [None, Some(&bridge)] {
        let map = propose(
            &title,
            &two_plain_seasons(),
            bridge,
            &["Season 2/Iron Kestrel - 05.mkv".into()],
        );
        assert_eq!(map.files[0].refusal, Some(refusal::READINGS_DISAGREE));
    }
}

#[test]
fn a_season_the_bridge_counts_elsewhere_is_not_read_from_the_folder_as_the_catalogs() {
    // The bridge puts release season two inside catalog season one, and the
    // number stands apart from the season that says so.
    let mut episodes = one_season_aired_as_two_cours(true);
    episodes.extend(season_of(2, 15, day(2022, 1, 2), 29));
    let map = propose(
        &title(MediaFacet::Anime),
        &episodes,
        Some(&release_order_bridge()),
        &(1..=15)
            .map(|number| format!("Season 2/Iron Kestrel - {number:02}.mkv"))
            .collect::<Vec<_>>(),
    );
    for proposal in &map.files {
        assert_eq!(proposal.refusal, Some(refusal::BRIDGE_AMBIGUOUS));
    }
}

#[test]
fn a_named_cour_is_placed_by_its_mapping_or_not_at_all() {
    let title = title(MediaFacet::Anime);
    let episodes = one_season_aired_as_two_cours(true);
    let path = "[Grp] Iron Kestrel Rising Moon - 01 [1080p].mkv".to_string();
    let mapped = named_cour_bridge(release_order_bridge().seasons.remove(0).ranges);
    let map = propose(
        &title,
        &episodes,
        Some(&mapped),
        std::slice::from_ref(&path),
    );
    assert_eq!(coordinates(file(&map, &path)), vec![(1, 14)]);
    assert_eq!(file(&map, &path).reading, Some(Reading::Bridge));

    // No range holds the number: the cour is known, its place is not.
    let unmapped = named_cour_bridge(Vec::new());
    let map = propose(
        &title,
        &episodes,
        Some(&unmapped),
        std::slice::from_ref(&path),
    );
    assert_eq!(file(&map, &path).refusal, Some(refusal::BRIDGE_AMBIGUOUS));
}

#[test]
fn a_bridge_the_operator_turned_down_lends_no_cour_name() {
    let mut title = title(MediaFacet::Anime);
    title.tags = vec!["scryer:release-numbering:official".to_string()];
    assert_eq!(
        scryer_domain::ReleaseNumbering::from_title_tags(&title.tags),
        scryer_domain::ReleaseNumbering::Official
    );
    let path = "[Grp] Iron Kestrel Rising Moon - 01 [1080p].mkv".to_string();
    let bridge = named_cour_bridge(release_order_bridge().seasons.remove(0).ranges);
    let episodes = season_of(1, 25, day(2020, 1, 5), 1);
    let map = propose(
        &title,
        &episodes,
        Some(&bridge),
        std::slice::from_ref(&path),
    );
    assert_eq!(file(&map, &path).refusal, Some(refusal::NAME_NOT_KNOWN));
}

// ── what the folders and the words around the title say ───────────────────

#[test]
fn a_number_below_a_folder_of_something_else_is_not_an_episode() {
    for (path, reason) in [
        ("OVA/Iron Kestrel - 01.mkv", refusal::SPECIAL_UNPLACED),
        ("OVAs/01.mkv", refusal::SPECIAL_UNPLACED),
        ("Specials/Iron Kestrel - 01.mkv", refusal::SPECIAL_UNPLACED),
        ("Especiais/Iron Kestrel - 01.mkv", refusal::SPECIAL_UNPLACED),
        ("Season 0/Iron Kestrel - 01.mkv", refusal::SPECIAL_UNPLACED),
        ("Movies/Iron Kestrel - 01.mkv", refusal::SPECIAL_UNPLACED),
        (
            "Iron Kestrel OVA [BD 1080p]/Iron Kestrel - 01.mkv",
            refusal::SPECIAL_UNPLACED,
        ),
        ("Extras/Iron Kestrel - 01.mkv", refusal::EXTRA_NOT_EPISODE),
        (
            "Featurettes/Iron Kestrel - 01.mkv",
            refusal::EXTRA_NOT_EPISODE,
        ),
        ("NC/Iron Kestrel - 01.mkv", refusal::EXTRA_NOT_EPISODE),
        (
            "Season 1/Extras/Iron Kestrel - 01.mkv",
            refusal::EXTRA_NOT_EPISODE,
        ),
        ("Season 1/Extras/1080p/01.mkv", refusal::EXTRA_NOT_EPISODE),
        (
            "Extras/Season 1/Iron Kestrel - 01.mkv",
            refusal::EXTRA_NOT_EPISODE,
        ),
        // Even a season written in the name is the menu's, not the show's.
        ("Extras/Iron Kestrel S01E01.mkv", refusal::EXTRA_NOT_EPISODE),
        ("Iron Kestrel Zero/01.mkv", refusal::FOLDER_NAMES_OTHER_WORK),
        (
            "Iron Kestrel Zero/Iron Kestrel - 01.mkv",
            refusal::FOLDER_NAMES_OTHER_WORK,
        ),
        (
            "Iron Kestrel Zero/Season 1/Iron Kestrel - 01.mkv",
            refusal::FOLDER_NAMES_OTHER_WORK,
        ),
        (
            "Iron Kestrel Remake/Iron Kestrel - 01.mkv",
            refusal::FOLDER_NAMES_OTHER_WORK,
        ),
        (
            "Iron Kestrel (2024)/Iron Kestrel - 01.mkv",
            refusal::FOLDER_NAMES_OTHER_WORK,
        ),
        (
            "Iron Kestrel 2/Iron Kestrel - 01.mkv",
            refusal::FOLDER_NAMES_OTHER_WORK,
        ),
        ("Copper Finch/01.mkv", refusal::FOLDER_NAME_NOT_KNOWN),
        (
            "Copper Finch/Iron Kestrel - 01.mkv",
            refusal::FOLDER_NAME_NOT_KNOWN,
        ),
        ("Part 2/Iron Kestrel - 01.mkv", refusal::PART_MAY_RESTART),
        (
            "Season 1/Season 2/Iron Kestrel - 01.mkv",
            refusal::READINGS_DISAGREE,
        ),
    ] {
        let map = propose(
            &title(MediaFacet::Anime),
            &one_plain_season(),
            None,
            &[path.to_string()],
        );
        assert_eq!(map.files[0].refusal, Some(reason), "{path}");
    }
}

#[test]
fn a_number_behind_more_than_the_title_is_not_an_episode() {
    for name in [
        "Iron Kestrel Zero - 01.mkv",
        "Iron Kestrel II - 01.mkv",
        "Iron Kestrel 2 - 01.mkv",
        "Iron Kestrel Movie 02.mkv",
        "Iron Kestrel - Movie 02.mkv",
        "Iron Kestrel 02 (Movie).mkv",
        "Iron Kestrel SP02.mkv",
        "Iron Kestrel PV 02.mkv",
        "Iron Kestrel ED 02.mkv",
        "Iron Kestrel Menu 02.mkv",
        "Iron Kestrel Remake - 02.mkv",
        "Iron Kestrel Live Action - 02.mkv",
        "Iron Kestrel (2024) - 02.mkv",
        "Iron Kestrel Part 2 - 01.mkv",
        "Iron Kestrel Cour 2 - 01.mkv",
        "Iron Kestrel 2ª Temporada - 05.mkv",
    ] {
        let map = propose(
            &title(MediaFacet::Anime),
            &one_plain_season(),
            None,
            &[name.to_string()],
        );
        assert!(map.files[0].refusal.is_some(), "{name}");
    }
}

#[test]
fn later_part_folder_can_restart_even_with_an_explicit_season() {
    for folder in ["Part 2", "Cour 2"] {
        let path = format!("Season 01/{folder}/{}", release_name(1, 1));
        let map = propose(
            &title(MediaFacet::Anime),
            &one_plain_season(),
            None,
            &[path],
        );
        assert_eq!(map.files[0].refusal, Some(refusal::PART_MAY_RESTART));
    }
}

#[test]
fn later_part_folder_accepts_number_words_in_either_order() {
    let episodes = season_of(1, 24, day(2020, 1, 5), 1);
    for folder in [
        "2nd Cour",
        "Part II",
        "Part Two",
        "Segunda Parte",
        "2ª Parte",
        "II Part",
        "Part XI",
        "Cour 2nd",
    ] {
        let path = format!("Season 01/{folder}/{}", release_name(1, 1));
        let map = propose(&title(MediaFacet::Anime), &episodes, None, &[path]);
        assert_eq!(
            map.files[0].refusal,
            Some(refusal::PART_MAY_RESTART),
            "{folder}"
        );
    }
}

fn part_test_paths(marker: &str) -> impl Iterator<Item = String> + '_ {
    ["S01E05", "- 05"].into_iter().flat_map(move |episode| {
        [
            format!("Iron Kestrel {marker} {episode}.mkv"),
            format!("{marker}/Iron Kestrel {episode}.mkv"),
            format!("Season 01/{marker}/Iron Kestrel {episode}.mkv"),
        ]
    })
}

#[test]
fn later_parts_refuse_placement_across_file_and_folder_names() {
    let title = title(MediaFacet::Anime);
    let episodes = one_plain_season();
    let mut proposed = Vec::new();
    let mut checked = 0;
    for word in ["Part", "Parte", "Pt", "Cour"] {
        for number in ["2", "II", "Two", "Segunda", "2nd", "2ª"] {
            for marker in [
                format!("{word} {number}"),
                format!("{number} {word}"),
                format!("1 - {word} {number}"),
                format!("1 - {number} {word}"),
                format!("{number} {word} 2"),
                format!("{number} {word} 1"),
            ] {
                for path in part_test_paths(&marker) {
                    let map = propose(&title, &episodes, None, std::slice::from_ref(&path));
                    checked += 1;
                    if map.files[0].refusal.is_none() {
                        proposed.push(path);
                    }
                }
            }
        }
    }
    assert!(
        proposed.is_empty(),
        "{} of {checked} names placed: {proposed:#?}",
        proposed.len()
    );
}

#[test]
fn first_parts_and_catalog_titles_named_part_two_are_placed() {
    let mut title = title(MediaFacet::Anime);
    let episodes = one_plain_season();
    for path in [
        "Part 1/Iron Kestrel S01E05.mkv",
        "Part 1/Iron Kestrel - 05.mkv",
        "Season 01/Part I/Iron Kestrel S01E05.mkv",
        "Season 01/Part I/Iron Kestrel - 05.mkv",
    ] {
        let map = propose(&title, &episodes, None, &[path.into()]);
        assert_eq!(coordinates(&map.files[0]), vec![(1, 5)], "{path}");
    }
    title.name = "Iron Kestrel Part II".into();
    for path in [
        "Iron Kestrel Part II S01E05.mkv",
        "Iron Kestrel Part II/Iron Kestrel Part II S01E05.mkv",
        "Season 01/Iron Kestrel Part II/Iron Kestrel Part II - 05.mkv",
    ] {
        let map = propose(&title, &episodes, None, &[path.into()]);
        assert_eq!(coordinates(&map.files[0]), vec![(1, 5)], "{path}");
    }
}

#[test]
fn ordinary_layouts_are_placed() {
    for path in [
        "Iron Kestrel - 05.mkv",
        "[Grp] Iron Kestrel - 05 [1080p].mkv",
        "[Grp] Iron Kestrel - 05v2 [1080p][A1B2C3D4].mkv",
        "[Grp] Iron Kestrel - 05 (BD 1920x1080 x264 FLAC).mkv",
        "Iron Kestrel S01E05.mkv",
        "Iron.Kestrel.S01E05.The.Fifth.One.1080p.WEB-DL.AAC2.0.H.264-GRP.mkv",
        "Iron Kestrel (2020) - S01E05 - The Fifth One.mkv",
        "Iron Kestrel 1x05.mkv",
        "Iron Kestrel Episode 05.mkv",
        "05.mkv",
        "Season 1/05.mkv",
        "Season 01/S01E05.mkv",
        "Season 01/Part I/S01E05.mkv",
        "Season 01/Iron Kestrel - 05.mkv",
        "Season 1/1080p/Iron Kestrel - 05.mkv",
        "Temporada 1/Iron Kestrel - S01E05.mkv",
        "1ª Temporada/Iron Kestrel - 05.mkv",
        "1ª Temporada - O Voo do Falcão/Iron Kestrel - S01E05.mkv",
        "Complete/Iron Kestrel S01E05.mkv",
        "Dublado/Iron Kestrel - 05.mkv",
        "Iron Kestrel/Iron Kestrel - 05.mkv",
        "Iron Kestrel (2020)/Season 1/Iron Kestrel - 05.mkv",
        "Iron Kestrel [1920x1080]/Iron Kestrel - 05.mkv",
        "[Grp] Iron Kestrel (01-12) [BD 1080p][Dual Audio]/[Grp] Iron Kestrel - 05.mkv",
        "Iron Kestrel (TV + OVA)/Iron Kestrel - 05.mkv",
        "Iron Kestrel [Otto] [BD 720p]/Iron Kestrel - 05.mkv",
        "[Grp] Iron Kestrel [DTV 704x400p]/[Grp] Iron Kestrel - 05.mkv",
        "[2020] Iron Kestrel/Iron Kestrel [Fansub Um & Dois] [BD 1080p]/Iron Kestrel - 05.mkv",
        "Iron.Kestrel.S01.1080p.BluRay.x264-GRP/Iron.Kestrel.S01E05.1080p.BluRay.x264-GRP.mkv",
        "Iron.Kestrel.S01E05.1080p.WEB-DL-GRP/Iron.Kestrel.S01E05.1080p.WEB-DL-GRP.mkv",
        "Iron Kestrel - 05/Iron Kestrel - 05.mkv",
    ] {
        let map = propose(
            &title(MediaFacet::Anime),
            &one_plain_season(),
            None,
            &[path.to_string()],
        );
        assert_eq!(map.files[0].refusal, None, "{path}");
        assert_eq!(coordinates(&map.files[0]), vec![(1, 5)], "{path}");
    }
}

#[test]
fn a_title_that_carries_a_word_of_the_table_is_still_itself() {
    let mut title = title(MediaFacet::Anime);
    title.name = "Remake Our Voyage!".to_string();
    for path in [
        "Remake Our Voyage! [1920x1080]/Remake Our Voyage! - 05.mkv",
        "Remake Our Voyage! (BD 1080p)/[Grp] Remake Our Voyage! - 05 [1080p].mkv",
    ] {
        let map = propose(&title, &one_plain_season(), None, &[path.to_string()]);
        assert_eq!(coordinates(&map.files[0]), vec![(1, 5)], "{path}");
    }
}

#[test]
fn a_whole_season_folder_settles_what_its_bare_numbers_count() {
    let title = title(MediaFacet::Anime);
    let paths = |numbers: std::ops::RangeInclusive<u32>| {
        numbers
            .map(|number| format!("Season 2/Iron Kestrel - {number:02}.mkv"))
            .collect::<Vec<_>>()
    };
    let whole = paths(1..=12);
    let map = propose(&title, &two_plain_seasons(), None, &whole);
    for (number, path) in (1..=12u32).zip(&whole) {
        assert_eq!(coordinates(file(&map, path)), vec![(2, number)], "{path}");
        assert!(
            file(&map, path)
                .evidence
                .contains(&evidence::BLOCK_FILLS_SEASON),
            "{path}"
        );
    }

    // One number short or one too many, and the folder shows nothing.
    for numbers in [1..=11, 1..=13] {
        let map = propose(&title, &two_plain_seasons(), None, &paths(numbers));
        assert_eq!(
            file(&map, "Season 2/Iron Kestrel - 05.mkv").refusal,
            Some(refusal::READINGS_DISAGREE)
        );
    }
}

#[test]
fn each_folder_name_is_parsed_once_for_all_its_files() {
    use super::assemble::FOLDER_INDEX_WORK;

    let paths = (1..=12u32)
        .flat_map(|number| {
            [
                format!("Season 1/1080p/Iron Kestrel - {number:02}.mkv"),
                format!("Season 1/720p/Iron Kestrel - {number:02}.mkv"),
            ]
        })
        .collect::<Vec<_>>();
    FOLDER_INDEX_WORK.set([0; 6]);
    propose(&title(MediaFacet::Anime), &one_plain_season(), None, &paths);
    assert_eq!(FOLDER_INDEX_WORK.get()[4..], [24, 3]);
}
