//! The engine against synthetic folders. Every title, group and date here is
//! invented; days are plain numbers on an arbitrary scale.

use super::engine::*;
use super::reasons::{evidence, refusal};

const WEEK: i32 = 7;
/// A day long after everything in a fixture aired.
const LATER: i32 = 100_000;

/// `count` weekly episodes of one season, the first airing on `first_day`
/// with absolute number `first_absolute`.
fn season(
    season: u32,
    count: u32,
    first_day: i32,
    first_absolute: u32,
) -> Vec<CatalogEpisodeEntry> {
    (1..=count)
        .map(|episode| CatalogEpisodeEntry {
            season,
            episode,
            id: format!("s{season}e{episode}"),
            absolute: Some(first_absolute + episode - 1),
            air_day: Some(first_day + i32::try_from(episode - 1).unwrap() * WEEK),
            duration_seconds: Some(1_440),
        })
        .collect()
}

fn special(episode: u32, air_day: i32) -> CatalogEpisodeEntry {
    CatalogEpisodeEntry {
        season: 0,
        episode,
        id: format!("s0e{episode}"),
        absolute: None,
        air_day: Some(air_day),
        duration_seconds: Some(1_440),
    }
}

/// A file written `SxxEyy`, under the catalog title's own name.
fn written(season: u32, numbers: &[u32]) -> FolderFileEvidence {
    FolderFileEvidence {
        key: format!(
            "Show S{season:02}E{}.mkv",
            numbers
                .iter()
                .map(|number| format!("{number:03}"))
                .collect::<Vec<_>>()
                .join("E")
        ),
        title_key: Some("show".to_string()),
        names_catalog_title: true,
        season: Some(season),
        episodes: numbers.to_vec(),
        ..Default::default()
    }
}

/// A file written with a bare number, anime style.
fn bare(number: u32) -> FolderFileEvidence {
    FolderFileEvidence {
        key: format!("Show - {number:03}.mkv"),
        title_key: Some("show".to_string()),
        names_catalog_title: true,
        absolutes: vec![number],
        ..Default::default()
    }
}

fn run_of(season: u32, numbers: impl IntoIterator<Item = u32>) -> Vec<FolderFileEvidence> {
    numbers
        .into_iter()
        .map(|number| written(season, &[number]))
        .collect()
}

fn propose(files: Vec<FolderFileEvidence>, catalog: Vec<CatalogEpisodeEntry>) -> FolderEpisodeMap {
    propose_at(files, catalog, LATER)
}

fn propose_at(
    files: Vec<FolderFileEvidence>,
    catalog: Vec<CatalogEpisodeEntry>,
    today: i32,
) -> FolderEpisodeMap {
    let input = FolderEpisodeMapInput {
        files,
        catalog,
        today: Some(today),
    };
    let map = propose_folder_episode_map(&input);
    assert_well_formed(&input, &map);
    map
}

/// What every proposal owes, whatever the folder.
fn assert_well_formed(input: &FolderEpisodeMapInput, map: &FolderEpisodeMap) {
    assert_eq!(map.files.len(), input.files.len());
    let mut keys = map.files.iter().map(|file| &file.key).collect::<Vec<_>>();
    assert!(keys.is_sorted(), "proposals are ordered by key");
    keys.dedup();
    assert_eq!(keys.len(), input.files.len(), "one proposal per file");
    for file in &map.files {
        match file.refusal {
            None => {
                assert!(!file.episodes.is_empty(), "{}: placed nowhere", file.key);
                assert!(file.reading.is_some(), "{}", file.key);
                assert!(!file.evidence.is_empty(), "{}: placed on nothing", file.key);
                for name in &file.evidence {
                    assert!(evidence::ALL.contains(name), "{name}");
                }
            }
            Some(reason) => {
                assert!(refusal::ALL.contains(&reason), "{reason}");
                assert!(file.episodes.is_empty(), "{}: refused but placed", file.key);
                assert!(file.reading.is_none() && file.evidence.is_empty());
            }
        }
        for alternative in &file.alternatives {
            if let Some(reason) = alternative.dismissed {
                assert!(refusal::ALL.contains(&reason), "{reason}");
            }
        }
    }
    let decided = map.files.iter().filter(|file| file.is_decided()).count();
    assert_eq!(map.summary.decided as usize, decided);
    assert_eq!(map.summary.refused as usize, map.files.len() - decided);
    assert_eq!(
        map.summary
            .refusals
            .iter()
            .map(|count| count.files)
            .sum::<u32>(),
        map.summary.refused
    );
}

fn placed(map: &FolderEpisodeMap, key: &str) -> Vec<(u32, u32)> {
    let file = file(map, key);
    assert_eq!(file.refusal, None, "{key} was refused");
    file.episodes
        .iter()
        .map(|episode| (episode.season, episode.episode))
        .collect()
}

fn file<'a>(map: &'a FolderEpisodeMap, key: &str) -> &'a FileProposal {
    map.files
        .iter()
        .find(|file| file.key == key)
        .unwrap_or_else(|| panic!("no proposal for {key}"))
}

fn refusals(map: &FolderEpisodeMap) -> Vec<(&str, &'static str)> {
    map.files
        .iter()
        .filter_map(|file| Some((file.key.as_str(), file.refusal?)))
        .collect()
}

/// One catalog season of twenty-eight, aired as thirteen episodes, a long
/// pause, then fifteen: the catalog keeps as one season what releases call
/// two.
fn two_cours_in_one_season() -> Vec<CatalogEpisodeEntry> {
    let mut catalog = season(1, 28, 1_000, 1);
    for entry in catalog.iter_mut().skip(13) {
        entry.air_day = entry.air_day.map(|day| day + 300);
    }
    catalog
}

// ── acceptance: a release season that is a stretch of a catalog season ────

#[test]
fn a_whole_second_release_season_lands_on_the_second_stretch_of_the_catalog_season() {
    let map = propose(run_of(2, 1..=15), two_cours_in_one_season());

    assert_eq!(refusals(&map), Vec::new());
    for number in 1..=15u32 {
        let key = format!("Show S02E{number:03}.mkv");
        assert_eq!(placed(&map, &key), vec![(1, 13 + number)]);
        let proposal = file(&map, &key);
        assert_eq!(proposal.reading, Some(Reading::Cour));
        assert_eq!(
            proposal.evidence,
            vec![
                evidence::AIR_GAP_SEGMENT,
                evidence::BLOCK_FILLS_SEGMENT,
                evidence::SEASON_ABSENT_FROM_CATALOG,
            ]
        );
    }
    assert_eq!(
        map.blocks[0].readings,
        vec![BlockReading {
            reading: Reading::Cour,
            files: 15,
            target_season: Some(1),
            offset: Some(13),
        }]
    );
    assert_eq!(map.seasons[0].covered, 15);
    assert_eq!(map.seasons[0].holes, (1..=13).collect::<Vec<_>>());
}

#[test]
fn a_lone_file_of_a_release_season_is_not_placed_by_the_cour_reading_alone() {
    let map = propose(run_of(2, [3]), two_cours_in_one_season());

    let proposal = file(&map, "Show S02E003.mkv");
    assert_eq!(proposal.refusal, Some(refusal::READING_UNCORROBORATED));
    // Both ways of reading the number are offered, and neither is taken.
    assert_eq!(
        proposal.alternatives,
        vec![
            Alternative {
                reading: Reading::Absolute,
                episodes: vec![EpisodeRef {
                    season: 1,
                    episode: 3,
                    id: "s1e3".to_string(),
                }],
                dismissed: Some(refusal::READING_UNCORROBORATED),
            },
            Alternative {
                reading: Reading::Cour,
                episodes: vec![EpisodeRef {
                    season: 1,
                    episode: 16,
                    id: "s1e16".to_string(),
                }],
                dismissed: Some(refusal::READING_UNCORROBORATED),
            },
        ]
    );
}

#[test]
fn a_release_season_still_airing_fills_the_aired_part_of_its_stretch() {
    let catalog = two_cours_in_one_season();
    // Nine episodes of the second stretch have aired.
    let today = catalog[13 + 8].air_day.unwrap();

    let map = propose_at(run_of(2, 1..=9), catalog.clone(), today);
    assert_eq!(refusals(&map), Vec::new());
    assert_eq!(placed(&map, "Show S02E009.mkv"), vec![(1, 22)]);
    assert_eq!(map.seasons[0].aired, 22);

    // One file short of what has aired proves nothing about the block.
    let map = propose_at(run_of(2, 1..=8), catalog, today);
    assert_eq!(map.summary.decided, 0);
    assert!(
        refusals(&map)
            .iter()
            .all(|(_, reason)| *reason == refusal::READING_UNCORROBORATED)
    );
}

#[test]
fn a_file_the_stored_bridge_translated_is_placed_where_the_bridge_says() {
    let mut loose = written(3, &[2]);
    loose.bridge = BridgeReading::Resolved(vec!["s1e50".to_string()]);
    let map = propose(vec![loose], season(1, 60, 1_000, 1));

    assert_eq!(placed(&map, "Show S03E002.mkv"), vec![(1, 50)]);
    let proposal = file(&map, "Show S03E002.mkv");
    assert_eq!(proposal.reading, Some(Reading::Bridge));
    assert_eq!(proposal.evidence, vec![evidence::BRIDGE_TRANSLATED]);
}

#[test]
fn the_bridge_outranks_a_literal_reading_and_keeps_it_as_the_alternative() {
    let mut catalog = season(1, 24, 1_000, 1);
    catalog.extend(season(2, 12, 2_000, 25));
    let mut loose = written(2, &[5]);
    loose.bridge = BridgeReading::Resolved(vec!["s1e17".to_string()]);
    let map = propose(vec![loose], catalog);

    assert_eq!(placed(&map, "Show S02E005.mkv"), vec![(1, 17)]);
    assert_eq!(
        file(&map, "Show S02E005.mkv").alternatives,
        vec![Alternative {
            reading: Reading::Literal,
            episodes: vec![EpisodeRef {
                season: 2,
                episode: 5,
                id: "s2e5".to_string(),
            }],
            dismissed: Some(refusal::OVERRULED_BY_BRIDGE),
        }]
    );
}

#[test]
fn a_file_the_bridge_cannot_place_is_refused_whatever_else_reads_it() {
    let mut loose = written(1, &[5]);
    loose.bridge = BridgeReading::Unplaceable;
    let map = propose(vec![loose], season(1, 12, 1_000, 1));

    assert_eq!(
        refusals(&map),
        vec![("Show S01E005.mkv", refusal::BRIDGE_AMBIGUOUS)]
    );
    assert_eq!(file(&map, "Show S01E005.mkv").alternatives.len(), 1);
}

// ── acceptance: one file more than the season, and it is the OVA ──────────

fn twelve_and_an_ova() -> Vec<CatalogEpisodeEntry> {
    let mut catalog = season(1, 12, 1_000, 1);
    catalog.push(special(1, 1_000 + 20 * WEEK));
    catalog
}

#[test]
fn the_thirteenth_file_of_a_twelve_episode_season_is_the_special_that_aired_after_it() {
    let map = propose(run_of(1, 1..=13), twelve_and_an_ova());

    assert_eq!(refusals(&map), Vec::new());
    assert_eq!(placed(&map, "Show S01E012.mkv"), vec![(1, 12)]);
    assert_eq!(placed(&map, "Show S01E013.mkv"), vec![(0, 1)]);
    let extra = file(&map, "Show S01E013.mkv");
    assert_eq!(extra.reading, Some(Reading::OverflowSpecial));
    assert_eq!(
        extra.evidence,
        vec![
            evidence::NUMBER_BEYOND_SEASON,
            evidence::BLOCK_FILLS_SEASON,
            evidence::OVERFLOW_MATCHES_SPECIALS,
        ]
    );
    let coverage = map
        .seasons
        .iter()
        .map(|season| (season.season, season.covered, season.aired))
        .collect::<Vec<_>>();
    assert_eq!(coverage, vec![(0, 1, 1), (1, 12, 12)]);
}

#[test]
fn thirteen_bare_numbers_place_the_last_one_on_the_special_too() {
    let mut files = (1..=12).map(bare).collect::<Vec<_>>();
    // The parser reads `13 (OVA)` as a special numbered in the run.
    let mut ova = bare(13);
    ova.kind = FolderFileKind::Special;
    files.push(ova);
    let map = propose(files, twelve_and_an_ova());

    assert_eq!(refusals(&map), Vec::new());
    assert_eq!(placed(&map, "Show - 005.mkv"), vec![(1, 5)]);
    assert_eq!(placed(&map, "Show - 013.mkv"), vec![(0, 1)]);
    assert_eq!(
        file(&map, "Show - 005.mkv").evidence,
        vec![evidence::ABSOLUTE_IN_CATALOG]
    );
}

#[test]
fn a_file_past_the_season_is_not_a_special_unless_the_folder_holds_the_whole_season() {
    let map = propose(run_of(1, [13]), twelve_and_an_ova());

    let extra = file(&map, "Show S01E013.mkv");
    assert_eq!(extra.refusal, Some(refusal::EXTRA_EPISODE_UNPLACED));
    assert_eq!(extra.alternatives[0].reading, Reading::OverflowSpecial);
    assert_eq!(extra.alternatives[0].episodes[0].season, 0);
}

#[test]
fn a_file_past_the_season_is_not_placed_when_two_specials_could_be_it() {
    let mut catalog = twelve_and_an_ova();
    catalog.push(special(2, 1_000 + 30 * WEEK));
    let map = propose(run_of(1, 1..=13), catalog);

    assert_eq!(
        refusals(&map),
        vec![("Show S01E013.mkv", refusal::EXTRA_EPISODE_UNPLACED)]
    );
}

#[test]
fn a_file_past_a_season_that_only_just_ended_may_be_an_episode_the_catalog_lacks() {
    let catalog = twelve_and_an_ova();
    let finale = catalog[11].air_day.unwrap();
    let mut files = run_of(1, 1..=13);
    // The special is dated in the future, so nothing has aired after the finale.
    let map = propose_at(std::mem::take(&mut files), catalog, finale + 5);

    assert_eq!(
        refusals(&map),
        vec![("Show S01E013.mkv", refusal::CATALOG_MAY_BE_BEHIND)]
    );
}

#[test]
fn a_file_too_short_to_be_the_special_is_not_placed_on_it() {
    let mut files = run_of(1, 1..=13);
    files[12].duration_seconds = Some(120);
    let map = propose(files, twelve_and_an_ova());

    assert_eq!(
        refusals(&map),
        vec![("Show S01E013.mkv", refusal::DURATION_MISMATCH)]
    );

    let mut files = run_of(1, 1..=13);
    files[12].duration_seconds = Some(1_500);
    let map = propose(files, twelve_and_an_ova());
    assert!(
        file(&map, "Show S01E013.mkv")
            .evidence
            .contains(&evidence::DURATION_COMPATIBLE)
    );
}

#[test]
fn a_special_that_aired_mid_season_makes_every_later_number_of_a_long_block_unsafe() {
    let mut catalog = season(1, 12, 1_000, 1);
    // Aired between episodes six and seven.
    catalog.push(special(1, 1_000 + 5 * WEEK + 3));

    let map = propose(run_of(1, 1..=13), catalog.clone());
    for number in 1..=6u32 {
        assert_eq!(
            placed(&map, &format!("Show S01E{number:03}.mkv")),
            vec![(1, number)]
        );
    }
    for number in 7..=13u32 {
        assert_eq!(
            file(&map, &format!("Show S01E{number:03}.mkv")).refusal,
            Some(refusal::SPECIAL_MAY_SHIFT_NUMBERS),
            "{number}"
        );
    }

    // One number short, the folder may hide an included OVA and a missing
    // last episode.
    let map = propose(run_of(1, 1..=11), catalog);
    assert_eq!(map.summary.decided, 6);
    for number in 7..=11 {
        assert_eq!(
            file(&map, &format!("Show S01E{number:03}.mkv")).refusal,
            Some(refusal::SPECIAL_MAY_SHIFT_NUMBERS)
        );
    }
}

// ── acceptance: two versions of the same episode ──────────────────────────

#[test]
fn two_versions_of_each_episode_land_on_the_same_episodes_and_are_reported_as_versions() {
    let mut files = Vec::new();
    for group in ["alpha", "beta"] {
        for mut file in run_of(1, 1..=3) {
            file.key = format!("{group}/{}", file.key);
            file.variant = format!("group={group}");
            files.push(file);
        }
    }
    let map = propose(files, season(1, 12, 1_000, 1));

    assert_eq!(refusals(&map), Vec::new());
    assert_eq!(placed(&map, "alpha/Show S01E002.mkv"), vec![(1, 2)]);
    assert_eq!(placed(&map, "beta/Show S01E002.mkv"), vec![(1, 2)]);
    assert_eq!(map.versions.len(), 3);
    assert_eq!(
        map.versions[1],
        VersionGroup {
            episodes: vec![EpisodeRef {
                season: 1,
                episode: 2,
                id: "s1e2".to_string(),
            }],
            files: vec![
                "alpha/Show S01E002.mkv".to_string(),
                "beta/Show S01E002.mkv".to_string(),
            ],
            distinct_variants: 2,
            has_duplicates: false,
        }
    );
    assert_eq!(map.summary.covered_episodes, 3);
    assert_eq!(map.seasons[0].missing_after, 9);
}

#[test]
fn two_files_with_the_same_signature_are_reported_as_duplicates() {
    let mut copy = written(1, &[1]);
    copy.key = "Show S01E001 (1).mkv".to_string();
    let map = propose(vec![written(1, &[1]), copy], season(1, 12, 1_000, 1));

    assert_eq!(refusals(&map), Vec::new());
    assert!(map.versions[0].has_duplicates);
    assert_eq!(map.versions[0].distinct_variants, 1);
}

#[test]
fn versions_written_in_two_numberings_meet_on_the_same_episode() {
    // One group counts within the season, another straight through.
    let mut catalog = season(1, 12, 1_000, 1);
    catalog.extend(season(2, 12, 2_000, 13));
    let mut files = run_of(2, 1..=5);
    files.extend(run_of(2, [18, 19]));
    let map = propose(files, catalog);

    assert_eq!(refusals(&map), Vec::new());
    assert_eq!(placed(&map, "Show S02E018.mkv"), vec![(2, 6)]);
    assert_eq!(placed(&map, "Show S02E019.mkv"), vec![(2, 7)]);
    assert_eq!(
        file(&map, "Show S02E018.mkv").evidence,
        vec![
            evidence::NUMBER_BEYOND_SEASON,
            evidence::ABSOLUTE_BEYOND_EVERY_SEASON,
            evidence::ABSOLUTE_IN_WRITTEN_SEASON,
        ]
    );
}

// ── absolute numbers under a season label ─────────────────────────────────

#[test]
fn an_absolute_number_under_a_season_the_catalog_lacks_lands_in_the_last_season() {
    let mut catalog = season(1, 170, 1_000, 1);
    catalog.extend(season(2, 26, 9_000, 171));
    let map = propose(run_of(5, 173..=177), catalog);

    assert_eq!(refusals(&map), Vec::new());
    assert_eq!(placed(&map, "Show S05E173.mkv"), vec![(2, 3)]);
    assert_eq!(placed(&map, "Show S05E177.mkv"), vec![(2, 7)]);
    assert_eq!(
        file(&map, "Show S05E173.mkv").evidence,
        vec![
            evidence::SEASON_ABSENT_FROM_CATALOG,
            evidence::ABSOLUTE_BEYOND_EVERY_SEASON,
            evidence::ABSOLUTE_IN_LATEST_SEASON,
        ]
    );
}

#[test]
fn a_number_that_could_count_within_a_season_is_not_read_as_absolute() {
    // 160 fits inside the first season, so `S05E160` says nothing certain.
    let mut catalog = season(1, 170, 1_000, 1);
    catalog.extend(season(2, 26, 9_000, 171));
    let map = propose(run_of(5, [160]), catalog);

    let proposal = file(&map, "Show S05E160.mkv");
    assert_eq!(proposal.refusal, Some(refusal::READING_UNCORROBORATED));
    assert_eq!(proposal.alternatives[0].reading, Reading::Absolute);
}

#[test]
fn a_number_just_past_a_season_that_only_just_ended_is_not_read_as_absolute() {
    // Two seasons of twelve; the second ended five days ago. `S02E13` is as
    // likely the thirteenth episode of a season the catalog has not caught up
    // with as it is absolute thirteen.
    let mut catalog = season(1, 12, 1_000, 1);
    catalog.extend(season(2, 12, 2_000, 13));
    let finale = catalog[23].air_day.unwrap();
    let map = propose_at(run_of(2, [13]), catalog.clone(), finale + 5);
    assert_eq!(
        refusals(&map),
        vec![("Show S02E013.mkv", refusal::CATALOG_MAY_BE_BEHIND)]
    );

    // Long after the finale the season is closed and the number is absolute.
    let map = propose(run_of(2, [13]), catalog);
    assert_eq!(placed(&map, "Show S02E013.mkv"), vec![(2, 1)]);
}

#[test]
fn an_absolute_reading_yields_to_the_file_that_holds_the_episode_as_written() {
    let mut catalog = season(1, 12, 1_000, 1);
    catalog.extend(season(2, 12, 2_000, 13));
    let mut files = run_of(2, 1..=12);
    files.extend(run_of(2, [13]));
    let map = propose(files, catalog);

    assert_eq!(placed(&map, "Show S02E001.mkv"), vec![(2, 1)]);
    let thirteenth = file(&map, "Show S02E013.mkv");
    assert_eq!(thirteenth.refusal, Some(refusal::EPISODE_ALREADY_HELD));
    assert_eq!(thirteenth.alternatives[0].episodes[0].episode, 1);
}

#[test]
fn a_block_that_counts_straight_through_two_catalog_seasons_is_read_as_absolute() {
    let mut catalog = season(1, 12, 1_000, 1);
    catalog.extend(season(2, 12, 2_000, 13));
    let map = propose(run_of(1, 1..=24), catalog.clone());

    assert_eq!(refusals(&map), Vec::new());
    assert_eq!(placed(&map, "Show S01E012.mkv"), vec![(1, 12)]);
    assert_eq!(placed(&map, "Show S01E013.mkv"), vec![(2, 1)]);
    assert_eq!(placed(&map, "Show S01E024.mkv"), vec![(2, 12)]);
    assert_eq!(
        file(&map, "Show S01E024.mkv").evidence,
        vec![
            evidence::NUMBER_BEYOND_SEASON,
            evidence::BLOCK_RUNS_THROUGH_SEASONS,
        ]
    );

    // Stopping short of the season's end proves no such thing.
    let map = propose(run_of(1, 1..=20), catalog);
    assert_eq!(map.summary.decided, 12);
    assert_eq!(
        file(&map, "Show S01E013.mkv").refusal,
        Some(refusal::READING_UNCORROBORATED)
    );
}

// ── adversarial folders ───────────────────────────────────────────────────

#[test]
fn numbering_that_restarts_per_cour_tiles_one_continuous_catalog_season() {
    // No pause in the air dates: only the folder itself shows the split.
    let mut files = run_of(1, 1..=12);
    files.extend(run_of(2, 1..=12));
    let map = propose(files, season(1, 24, 1_000, 1));

    assert_eq!(refusals(&map), Vec::new());
    assert_eq!(placed(&map, "Show S01E012.mkv"), vec![(1, 12)]);
    assert_eq!(placed(&map, "Show S02E001.mkv"), vec![(1, 13)]);
    assert_eq!(placed(&map, "Show S02E012.mkv"), vec![(1, 24)]);
    assert_eq!(
        file(&map, "Show S02E001.mkv").evidence,
        vec![evidence::BLOCKS_TILE_SEASON]
    );
    assert_eq!(map.seasons[0].holes, Vec::<u32>::new());
    assert_eq!(map.seasons[0].covered, 24);
}

#[test]
fn restarted_numbering_that_does_not_add_up_to_the_season_is_not_tiled() {
    let mut files = run_of(1, 1..=12);
    files.extend(run_of(2, 1..=11));
    let map = propose(files, season(1, 24, 1_000, 1));

    assert_eq!(map.summary.decided, 12);
    assert_eq!(
        map.summary.refusals,
        vec![ReasonCount {
            reason: refusal::READING_UNCORROBORATED,
            files: 11,
        }]
    );
}

#[test]
fn a_second_season_the_catalog_also_holds_is_refused_when_the_folder_reads_both_ways() {
    // The catalog has a second season of its own, and the folder's two blocks
    // also add up to the first. Nothing says which numbering the group used.
    let mut catalog = season(1, 24, 1_000, 1);
    catalog.extend(season(2, 12, 3_000, 25));
    let mut files = run_of(1, 1..=12);
    files.extend(run_of(2, 1..=12));
    let map = propose(files, catalog);

    assert_eq!(placed(&map, "Show S01E005.mkv"), vec![(1, 5)]);
    let second = file(&map, "Show S02E005.mkv");
    assert_eq!(second.refusal, Some(refusal::READINGS_DISAGREE));
    assert_eq!(
        second
            .alternatives
            .iter()
            .map(|alternative| (alternative.reading, alternative.episodes[0].season))
            .collect::<Vec<_>>(),
        vec![(Reading::Literal, 2), (Reading::Tiling, 1)]
    );
}

#[test]
fn a_folder_that_holds_the_first_season_whole_keeps_the_second_literal() {
    // Same catalog, but the first season's files are all there: the stretch
    // the cour reading would give the second block is already held.
    let mut catalog = two_cours_in_one_season();
    catalog.extend(season(2, 15, 5_000, 29));
    let mut files = run_of(1, 1..=28);
    files.extend(run_of(2, 1..=15));
    let map = propose(files, catalog);

    assert_eq!(refusals(&map), Vec::new());
    assert_eq!(placed(&map, "Show S02E001.mkv"), vec![(2, 1)]);
    assert_eq!(
        file(&map, "Show S02E001.mkv").alternatives,
        vec![Alternative {
            reading: Reading::Cour,
            episodes: vec![EpisodeRef {
                season: 1,
                episode: 14,
                id: "s1e14".to_string(),
            }],
            dismissed: Some(refusal::EPISODE_ALREADY_HELD),
        }]
    );
}

#[test]
fn a_lone_season_folder_that_fits_both_a_catalog_season_and_a_stretch_is_refused() {
    let mut catalog = two_cours_in_one_season();
    catalog.extend(season(2, 15, 5_000, 29));
    let map = propose(run_of(2, 1..=15), catalog);

    assert_eq!(map.summary.decided, 0);
    assert_eq!(
        map.summary.refusals,
        vec![ReasonCount {
            reason: refusal::READINGS_DISAGREE,
            files: 15,
        }]
    );
}

#[test]
fn holes_in_a_folder_are_reported_and_shift_nothing() {
    let files = run_of(1, (1..=5).chain(8..=12));
    let map = propose(files, season(1, 12, 1_000, 1));

    assert_eq!(refusals(&map), Vec::new());
    assert_eq!(placed(&map, "Show S01E008.mkv"), vec![(1, 8)]);
    assert_eq!(
        map.seasons,
        vec![SeasonCoverage {
            season: 1,
            listed: 12,
            aired: 12,
            covered: 10,
            holes: vec![6, 7],
            missing_after: 0,
        }]
    );
}

#[test]
fn a_season_still_airing_is_covered_up_to_what_aired() {
    let catalog = season(1, 12, 1_000, 1);
    let today = catalog[6].air_day.unwrap();
    let mut files = run_of(1, 1..=7);
    files.extend(run_of(1, [9]));
    let map = propose_at(files, catalog, today);

    assert_eq!(
        refusals(&map),
        vec![("Show S01E009.mkv", refusal::EPISODE_NOT_AIRED)]
    );
    assert_eq!(
        map.seasons,
        vec![SeasonCoverage {
            season: 1,
            listed: 12,
            aired: 7,
            covered: 7,
            holes: Vec::new(),
            missing_after: 0,
        }]
    );
}

#[test]
fn a_file_dated_before_its_episode_aired_is_refused() {
    let catalog = season(1, 12, 1_000, 1);
    let mut early = written(1, &[5]);
    early.dated = Some(catalog[4].air_day.unwrap() - 10);
    let mut on_time = written(1, &[6]);
    on_time.dated = Some(catalog[5].air_day.unwrap());
    let map = propose(vec![early, on_time], catalog);

    assert_eq!(
        refusals(&map),
        vec![("Show S01E005.mkv", refusal::DATED_BEFORE_AIRING)]
    );
}

#[test]
fn a_folder_with_two_series_places_only_the_catalog_title() {
    let mut files = run_of(1, 1..=3);
    for mut intruder in run_of(1, 1..=3) {
        intruder.key = intruder.key.replace("Show", "Other");
        intruder.title_key = Some("other".to_string());
        intruder.names_catalog_title = false;
        files.push(intruder);
    }
    let map = propose(files, season(1, 12, 1_000, 1));

    assert_eq!(map.summary.decided, 3);
    assert_eq!(placed(&map, "Show S01E002.mkv"), vec![(1, 2)]);
    assert_eq!(
        map.summary.refusals,
        vec![ReasonCount {
            reason: refusal::FOREIGN_TITLE,
            files: 3,
        }]
    );
    assert!(map.versions.is_empty());
}

#[test]
fn a_folder_with_two_series_and_no_known_name_places_nothing() {
    let mut files = Vec::new();
    for name in ["first", "second"] {
        for mut file in run_of(1, 1..=2) {
            file.key = format!("{name} {}", file.key);
            file.title_key = Some(name.to_string());
            file.names_catalog_title = false;
            files.push(file);
        }
    }
    let map = propose(files, season(1, 12, 1_000, 1));

    assert_eq!(
        map.summary.refusals,
        vec![ReasonCount {
            reason: refusal::MIXED_TITLES,
            files: 4,
        }]
    );
}

#[test]
fn a_name_the_catalog_title_is_not_known_by_is_never_placed() {
    // A sequel or a spin-off numbers its own episodes from one under its own
    // name; sitting in this title's folder does not make it this title.
    let mut files = run_of(1, 1..=3);
    for file in &mut files {
        file.title_key = Some("romaji".to_string());
        file.names_catalog_title = false;
    }
    let map = propose(files, season(1, 12, 1_000, 1));
    assert_eq!(
        map.summary.refusals,
        vec![ReasonCount {
            reason: refusal::NAME_NOT_KNOWN,
            files: 3,
        }]
    );
}

#[test]
fn seasonless_numbers_that_fit_a_later_season_are_not_read_as_absolute() {
    let mut catalog = season(1, 12, 1_000, 1);
    catalog.extend(season(2, 12, 2_000, 13));

    // Twelve bare numbers are season one counted through, or season two
    // counted from one: the numbers do not say which.
    let map = propose((1..=12).map(bare).collect(), catalog.clone());
    assert_eq!(
        map.summary.refusals,
        vec![ReasonCount {
            reason: refusal::BARE_NUMBER_MAY_RESTART,
            files: 12,
        }]
    );
    assert!(
        file(&map, "Show - 005.mkv")
            .alternatives
            .contains(&Alternative {
                reading: Reading::Absolute,
                episodes: vec![EpisodeRef {
                    season: 1,
                    episode: 5,
                    id: "s1e5".to_string(),
                }],
                dismissed: Some(refusal::BARE_NUMBER_MAY_RESTART),
            })
    );

    // Twenty-four of them cannot restart anywhere, and they are both seasons
    // whole: they count straight through.
    let map = propose((1..=24).map(bare).collect(), catalog);
    assert_eq!(refusals(&map), Vec::new());
    assert_eq!(placed(&map, "Show - 017.mkv"), vec![(2, 5)]);
    assert_eq!(
        file_evidence(&map, "Show - 017.mkv"),
        vec![
            evidence::ABSOLUTE_IN_CATALOG,
            evidence::BLOCK_TOO_LONG_TO_RESTART,
            evidence::BLOCK_SPANS_WHOLE_STRETCHES,
        ]
    );
}

#[test]
fn seasonless_numbers_count_through_the_catalog_only_as_whole_seasons() {
    let mut catalog = season(1, 12, 1_000, 1);
    catalog.extend(season(2, 12, 2_000, 13));
    catalog.extend(season(3, 12, 3_000, 25));

    // Twenty numbers are too many to restart anywhere, yet they stop in the
    // middle of season two. A remake or a sequel filed under the same name
    // counts like this, and nothing ties the run to this catalog.
    let map = propose((1..=20).map(bare).collect(), catalog.clone());
    assert_eq!(
        map.summary.refusals,
        vec![ReasonCount {
            reason: refusal::BARE_NUMBERS_NOT_WHOLE_RUN,
            files: 20,
        }]
    );

    // A hole breaks the run even when it ends on a season's last episode.
    let holed = (1..=24).filter(|number| *number != 7).map(bare).collect();
    let map = propose(holed, catalog.clone());
    assert_eq!(
        map.summary.refusals,
        vec![ReasonCount {
            reason: refusal::BARE_NUMBERS_NOT_WHOLE_RUN,
            files: 23,
        }]
    );

    // Seasons two and three whole, numbered straight through.
    let map = propose((13..=36).map(bare).collect(), catalog);
    assert_eq!(refusals(&map), Vec::new());
    assert_eq!(placed(&map, "Show - 030.mkv"), vec![(3, 6)]);
}

#[test]
fn seasonless_numbers_may_stop_at_the_last_episode_a_season_has_aired() {
    let mut catalog = season(1, 12, 1_000, 1);
    catalog.extend(season(2, 12, 2_000, 13));
    // Season two is at its sixth episode.
    let today = 2_000 + 5 * WEEK + 1;

    let map = propose_at((1..=18).map(bare).collect(), catalog.clone(), today);
    assert_eq!(refusals(&map), Vec::new());
    assert_eq!(placed(&map, "Show - 018.mkv"), vec![(2, 6)]);

    // One file short of it, nothing says where the run was meant to stop.
    let map = propose_at((1..=17).map(bare).collect(), catalog, today);
    assert_eq!(
        map.summary.refusals,
        vec![ReasonCount {
            reason: refusal::BARE_NUMBERS_NOT_WHOLE_RUN,
            files: 17,
        }]
    );
}

#[test]
fn the_run_of_one_directory_does_not_vouch_for_the_bare_numbers_of_another() {
    let mut catalog = season(1, 12, 1_000, 1);
    catalog.extend(season(2, 12, 2_000, 13));
    // One release counts straight through both seasons. Beside it, in its own
    // directory, twelve files count from one: season one again, or season two.
    let mut files = (1..=24).map(bare).collect::<Vec<_>>();
    files.extend((1..=12).map(|number| {
        let mut file = bare(number);
        file.key = format!("Second/{}", file.key);
        file
    }));
    let map = propose(files, catalog);

    assert_eq!(
        map.summary.refusals,
        vec![ReasonCount {
            reason: refusal::BARE_NUMBER_MAY_RESTART,
            files: 12,
        }]
    );
    assert_eq!(placed(&map, "Show - 017.mkv"), vec![(2, 5)]);
    assert_eq!(
        file(&map, "Second/Show - 005.mkv").refusal,
        Some(refusal::BARE_NUMBER_MAY_RESTART)
    );
}

#[test]
fn seasonless_numbers_that_fit_a_later_cour_are_not_read_as_absolute() {
    // Thirteen bare numbers fit the fifteen of the second stretch as well.
    let map = propose((1..=13).map(bare).collect(), two_cours_in_one_season());
    assert_eq!(
        map.summary.refusals,
        vec![ReasonCount {
            reason: refusal::BARE_NUMBER_MAY_RESTART,
            files: 13,
        }]
    );

    let map = propose((1..=28).map(bare).collect(), two_cours_in_one_season());
    assert_eq!(refusals(&map), Vec::new());
    assert_eq!(placed(&map, "Show - 020.mkv"), vec![(1, 20)]);
}

#[test]
fn intruders_are_refused_by_what_they_are() {
    let mut files = run_of(1, 1..=2);
    files.push(FolderFileEvidence {
        key: "Show - Movie.mkv".to_string(),
        title_key: Some("show".to_string()),
        names_catalog_title: true,
        ..Default::default()
    });
    files.push(FolderFileEvidence {
        key: "Show - NCOP1.mkv".to_string(),
        title_key: Some("show".to_string()),
        names_catalog_title: true,
        kind: FolderFileKind::Extra,
        ..Default::default()
    });
    files.push(FolderFileEvidence {
        key: "Show S01 1080p".to_string(),
        title_key: Some("show".to_string()),
        names_catalog_title: true,
        season: Some(1),
        kind: FolderFileKind::Pack,
        ..Default::default()
    });
    let mut loose_special = bare(2);
    loose_special.key = "Show - OVA 2.mkv".to_string();
    loose_special.kind = FolderFileKind::Special;
    files.push(loose_special);
    let mut catalog = season(1, 12, 1_000, 1);
    catalog.push(special(2, 1_050));
    let map = propose(files, catalog);

    assert_eq!(
        refusals(&map),
        vec![
            ("Show - Movie.mkv", refusal::NO_EPISODE_NUMBER),
            ("Show - NCOP1.mkv", refusal::EXTRA_NOT_EPISODE),
            ("Show - OVA 2.mkv", refusal::SPECIAL_UNPLACED),
            ("Show S01 1080p", refusal::PACK_NOT_A_FILE),
        ]
    );
    // The second OVA is not the catalog's second special: offered, not placed.
    assert_eq!(
        file(&map, "Show - OVA 2.mkv").alternatives[0].episodes[0].id,
        "s0e2"
    );
    assert_eq!(map.summary.decided, 2);
}

#[test]
fn season_zero_written_in_the_name_is_read_as_written() {
    let mut catalog = season(1, 12, 1_000, 1);
    catalog.push(special(3, 1_050));
    let map = propose(vec![written(0, &[3]), written(0, &[4])], catalog);

    assert_eq!(placed(&map, "Show S00E003.mkv"), vec![(0, 3)]);
    assert_eq!(
        file(&map, "Show S00E003.mkv").evidence,
        vec![evidence::SPECIAL_SEASON_WRITTEN]
    );
    assert_eq!(
        file(&map, "Show S00E004.mkv").refusal,
        Some(refusal::EPISODE_NOT_IN_CATALOG)
    );
}

#[test]
fn a_season_taken_from_the_folder_is_named_as_such() {
    let mut file = bare(5);
    file.folder_season = Some(2);
    let mut catalog = season(1, 12, 1_000, 1);
    catalog.extend(season(2, 12, 2_000, 13));
    // With no absolute slot for five, the season folder supplies the coordinate.
    catalog[4].absolute = None;
    let map = propose(vec![file], catalog);

    assert_eq!(placed(&map, "Show - 005.mkv"), vec![(2, 5)]);
    assert_eq!(
        file_evidence(&map, "Show - 005.mkv"),
        vec![evidence::LITERAL_IN_CATALOG, evidence::SEASON_FROM_FOLDER]
    );
}

fn file_evidence(map: &FolderEpisodeMap, key: &str) -> Vec<&'static str> {
    file(map, key).evidence.clone()
}

#[test]
fn a_multi_episode_file_lands_on_every_episode_it_names_or_on_none() {
    let map = propose(
        vec![written(1, &[1, 2]), written(1, &[12, 13])],
        season(1, 12, 1_000, 1),
    );

    assert_eq!(placed(&map, "Show S01E001E002.mkv"), vec![(1, 1), (1, 2)]);
    assert_eq!(
        file(&map, "Show S01E012E013.mkv").refusal,
        Some(refusal::EPISODE_NOT_IN_CATALOG)
    );
}

#[test]
fn a_file_named_as_written_and_one_the_bridge_moved_there_are_two_versions() {
    let mut moved = written(4, &[2]);
    moved.bridge = BridgeReading::Resolved(vec!["s1e5".to_string()]);
    let map = propose(
        vec![written(1, &[5]), moved, bare(5)],
        season(1, 12, 1_000, 1),
    );

    assert_eq!(refusals(&map), Vec::new());
    assert_eq!(map.versions.len(), 1);
    assert_eq!(map.versions[0].files.len(), 3);
}

#[test]
fn two_inferred_readings_of_different_numbers_cannot_share_one_catalog_episode() {
    // `S01E18` counted straight through and `S02E18` counted absolutely both
    // arrive at the sixth episode of season two. Neither is as written.
    let mut catalog = season(1, 12, 1_000, 1);
    catalog.extend(season(2, 12, 2_000, 13));
    let mut files = run_of(1, 1..=24);
    files.extend(run_of(2, [18]));
    let map = propose(files, catalog);

    assert_eq!(
        refusals(&map),
        vec![
            ("Show S01E018.mkv", refusal::EPISODE_CLAIMED_TWICE),
            ("Show S02E018.mkv", refusal::EPISODE_CLAIMED_TWICE),
        ]
    );
    assert_eq!(placed(&map, "Show S01E017.mkv"), vec![(2, 5)]);
}

#[test]
fn a_number_the_catalog_holds_twice_is_refused_as_such() {
    let mut catalog = season(1, 12, 1_000, 1);
    let mut twin = catalog[4].clone();
    twin.id = "s1e5-twin".to_string();
    catalog.push(twin);
    let map = propose(run_of(1, [4, 5]), catalog);

    assert_eq!(
        refusals(&map),
        vec![("Show S01E005.mkv", refusal::CATALOG_NUMBER_REPEATED)]
    );
}

/// A catalog that still carries the old split of a season it now keeps as
/// one: season two's twelve are episodes thirteen to twenty-four of season
/// one, listed a second time.
fn a_season_listed_under_two_numberings() -> Vec<CatalogEpisodeEntry> {
    let mut catalog = season(1, 24, 1_000, 1);
    catalog.extend(season(2, 12, 1_000 + 12 * WEEK, 13));
    catalog
}

#[test]
fn an_episode_the_catalog_lists_under_two_numbers_is_placed_on_neither_row() {
    // Whichever numbering the file is written in, its number names one of two
    // rows of the same episode, and nothing says which one the library keeps.
    let map = propose(
        vec![written(2, &[3]), written(1, &[15]), written(1, &[4])],
        a_season_listed_under_two_numberings(),
    );

    assert_eq!(
        refusals(&map),
        vec![
            ("Show S01E015.mkv", refusal::EPISODE_LISTED_TWICE),
            ("Show S02E003.mkv", refusal::EPISODE_LISTED_TWICE),
        ]
    );
    // An episode listed once is placed as before.
    assert_eq!(placed(&map, "Show S01E004.mkv"), vec![(1, 4)]);
    // The row the name points at is still offered, and both rows are named.
    assert!(
        file(&map, "Show S02E003.mkv")
            .alternatives
            .contains(&Alternative {
                reading: Reading::Literal,
                episodes: vec![EpisodeRef {
                    season: 2,
                    episode: 3,
                    id: "s2e3".to_string(),
                }],
                dismissed: Some(refusal::EPISODE_LISTED_TWICE),
            })
    );
    assert_eq!(
        map.listed_twice,
        vec![vec![
            EpisodeRef {
                season: 1,
                episode: 15,
                id: "s1e15".to_string(),
            },
            EpisodeRef {
                season: 2,
                episode: 3,
                id: "s2e3".to_string(),
            },
        ]]
    );
}

#[test]
fn the_stored_bridge_names_its_row_even_when_the_catalog_lists_the_episode_twice() {
    let mut loose = written(2, &[3]);
    loose.bridge = BridgeReading::Resolved(vec!["s1e15".to_string()]);
    let map = propose(vec![loose], a_season_listed_under_two_numberings());

    assert_eq!(placed(&map, "Show S02E003.mkv"), vec![(1, 15)]);
    assert_eq!(
        file(&map, "Show S02E003.mkv").reading,
        Some(Reading::Bridge)
    );
    assert_eq!(map.listed_twice, Vec::<Vec<EpisodeRef>>::new());
}

#[test]
fn an_empty_folder_and_an_empty_catalog_are_answered_without_inventing_anything() {
    let map = propose(Vec::new(), season(1, 12, 1_000, 1));
    assert_eq!(map, FolderEpisodeMap::default());

    let map = propose(run_of(1, 1..=2), Vec::new());
    assert_eq!(map.summary.decided, 0);
    assert_eq!(
        map.summary.refusals[0].reason,
        refusal::EPISODE_NOT_IN_CATALOG
    );
}

#[test]
fn without_a_today_nothing_that_needs_a_finished_season_is_decided() {
    let input = FolderEpisodeMapInput {
        files: run_of(1, 1..=13),
        catalog: twelve_and_an_ova(),
        today: None,
    };
    let map = propose_folder_episode_map(&input);
    assert_well_formed(&input, &map);
    assert_eq!(map.summary.decided, 12);
    assert_eq!(
        file(&map, "Show S01E013.mkv").refusal,
        Some(refusal::CATALOG_MAY_BE_BEHIND)
    );
}

// ── properties ────────────────────────────────────────────────────────────

/// A small deterministic generator: the tests must not depend on a seed the
/// machine picks.
struct Lcg(u64);

impl Lcg {
    fn next(&mut self, bound: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        usize::try_from((self.0 >> 33) % (bound as u64)).unwrap()
    }

    fn shuffle<T>(&mut self, items: &mut [T]) {
        for last in (1..items.len()).rev() {
            let other = self.next(last + 1);
            items.swap(last, other);
        }
    }
}

/// Folders that exercise every reading at once.
fn mixed_fixtures() -> Vec<(Vec<FolderFileEvidence>, Vec<CatalogEpisodeEntry>)> {
    let mut fixtures = Vec::new();

    fixtures.push((run_of(2, 1..=15), two_cours_in_one_season()));
    fixtures.push((run_of(1, 1..=13), twelve_and_an_ova()));

    let mut catalog = season(1, 12, 1_000, 1);
    catalog.extend(season(2, 12, 2_000, 13));
    catalog.push(special(1, 1_500));
    catalog.push(special(2, 1_040));
    let mut files = run_of(1, 1..=24);
    files.extend(run_of(2, 1..=5));
    files.extend(run_of(2, [18, 19, 30]));
    files.extend((1..=12).map(bare));
    for mut intruder in run_of(1, 1..=3) {
        intruder.key = format!("other/{}", intruder.key);
        intruder.title_key = Some("other".to_string());
        intruder.names_catalog_title = false;
        files.push(intruder);
    }
    let mut moved = written(4, &[2]);
    moved.bridge = BridgeReading::Resolved(vec!["s1e5".to_string()]);
    files.push(moved);
    let mut unplaceable = written(4, &[3]);
    unplaceable.bridge = BridgeReading::Unplaceable;
    files.push(unplaceable);
    fixtures.push((files, catalog));

    let mut files = run_of(1, 1..=12);
    files.extend(run_of(2, 1..=12));
    files.extend(run_of(3, 1..=4));
    fixtures.push((files, season(1, 24, 1_000, 1)));

    fixtures
}

#[test]
fn the_order_files_and_catalog_arrive_in_does_not_change_the_proposal() {
    let mut generator = Lcg(92);
    for (files, catalog) in mixed_fixtures() {
        let expected = propose(files.clone(), catalog.clone());
        for _ in 0..25 {
            let mut shuffled_files = files.clone();
            let mut shuffled_catalog = catalog.clone();
            generator.shuffle(&mut shuffled_files);
            generator.shuffle(&mut shuffled_catalog);
            assert_eq!(propose(shuffled_files, shuffled_catalog), expected);
        }
        let mut reversed = files.clone();
        reversed.reverse();
        assert_eq!(propose(reversed, catalog), expected);
    }
}

#[test]
fn a_file_placed_with_its_neighbours_is_never_placed_elsewhere_when_some_are_removed() {
    // Taking files away may cost a placement its evidence; it must never move
    // one. Whatever is still placed is placed exactly where the full folder
    // placed it, or the full folder had refused it.
    let mut generator = Lcg(77);
    for (files, catalog) in mixed_fixtures() {
        let full = propose(files.clone(), catalog.clone());
        for _ in 0..40 {
            let mut subset = files.clone();
            generator.shuffle(&mut subset);
            subset.truncate(1 + generator.next(files.len()));
            let partial = propose(subset, catalog.clone());
            for proposal in partial.files.iter().filter(|file| file.is_decided()) {
                let whole = file(&full, &proposal.key);
                if whole.is_decided() {
                    assert_eq!(proposal.episodes, whole.episodes, "{}", proposal.key);
                }
            }
        }
    }
}

#[test]
fn an_inferred_placement_never_shares_an_episode_with_a_file_written_differently() {
    for (files, catalog) in mixed_fixtures() {
        let map = propose(files.clone(), catalog);
        let mut placements = std::collections::BTreeMap::<String, Vec<_>>::new();
        for proposal in map.files.iter().filter(|file| file.is_decided()) {
            let source = files.iter().find(|file| file.key == proposal.key).unwrap();
            let token = source.season.or(source.folder_season);
            let inferred = match proposal.reading {
                Some(Reading::Cour | Reading::Tiling | Reading::OverflowSpecial) => true,
                Some(Reading::Absolute) => token.is_some(),
                _ => false,
            };
            for episode in &proposal.episodes {
                placements.entry(episode.id.clone()).or_default().push((
                    inferred,
                    source.title_key.clone(),
                    token,
                ));
            }
        }
        for (episode, owners) in placements {
            if owners.iter().any(|(inferred, _, _)| *inferred) {
                let written = owners
                    .iter()
                    .map(|(_, title, token)| (title, token))
                    .collect::<std::collections::BTreeSet<_>>();
                assert_eq!(written.len(), 1, "{episode}: {owners:?}");
            }
        }
    }
}

#[test]
fn a_large_folder_against_a_large_catalog_is_mapped_in_one_pass() {
    // Not a timing test: a quadratic step would not finish in a test run.
    let mut catalog = Vec::new();
    let mut first_absolute = 1;
    for number in 1..=40u32 {
        catalog.extend(season(
            number,
            500,
            i32::try_from(number).unwrap() * 4_000,
            first_absolute,
        ));
        first_absolute += 500;
    }
    let mut files = Vec::new();
    for number in 1..=40u32 {
        files.extend(run_of(number, 1..=500));
    }
    let map = propose_at(files, catalog, 1_000_000);
    assert_eq!(map.summary.decided, 20_000);
    assert_eq!(map.summary.covered_episodes, 20_000);
}

#[test]
fn refuses_cour_after_a_missing_catalog_episode() {
    let mut catalog = season(1, 2, 1000, 1);
    let mut tail = season(1, 5, 1035, 1).split_off(3);
    tail[0].air_day = Some(1056);
    tail[1].air_day = Some(1063);
    catalog.extend(tail);
    let map = propose(run_of(2, 1..=2), catalog);
    assert!(map.files.iter().all(|file| file.refusal.is_some()));
}

#[test]
fn refuses_conflicting_folder_and_file_seasons() {
    let mut catalog = season(1, 12, 1000, 1);
    catalog.extend(season(2, 12, 1200, 13));
    let mut explicit = written(1, &[1]);
    explicit.folder_season = Some(2);
    let mut absolute = bare(5);
    absolute.folder_season = Some(2);
    let map = propose(vec![explicit, absolute], catalog);
    assert!(map.files.iter().all(|file| file.refusal.is_some()));
}

#[test]
fn refuses_shifted_numbers_in_a_partial_folder() {
    let mut catalog = season(1, 12, 1000, 1);
    catalog.push(special(1, 1031));
    let mut files = run_of(1, 1..=8);
    files[5].duration_seconds = Some(180);
    let map = propose(files, catalog);
    assert_eq!(
        map.files[5].refusal,
        Some(refusal::SPECIAL_MAY_SHIFT_NUMBERS),
    );
}

#[test]
fn refuses_invalid_bridge_targets_before_falling_back() {
    let catalog = season(1, 4, 1000, 1);
    for ids in [vec!["s1e1".into()], vec!["missing".into(), "s1e2".into()]] {
        let mut file = written(1, &[1, 2]);
        file.bridge = BridgeReading::Resolved(ids);
        assert!(
            propose(vec![file], catalog.clone()).files[0]
                .refusal
                .is_some()
        );
    }
}

#[test]
fn season_folder_does_not_make_ova_a_regular_episode() {
    let mut catalog = season(1, 12, 1000, 1);
    catalog.push(special(2, 1200));
    let mut file = bare(2);
    file.folder_season = Some(1);
    file.kind = FolderFileKind::Special;
    assert_eq!(
        propose(vec![file], catalog).files[0].refusal,
        Some(refusal::SPECIAL_UNPLACED)
    );
}

#[test]
fn a_loose_ova_cannot_fill_a_cour_as_a_regular_episode() {
    let mut files = run_of(2, 1..=15);
    let mut ova = written(2, &[3]);
    ova.key = "Show S02E003 OVA.mkv".into();
    ova.kind = FolderFileKind::Special;
    files.push(ova);
    let map = propose(files, two_cours_in_one_season());
    let ova = file(&map, "Show S02E003 OVA.mkv");
    assert_eq!(ova.refusal, Some(refusal::SPECIAL_UNPLACED));
    assert!(ova.episodes.is_empty());
    assert_eq!(map.summary.decided, 15);
}

/// Twelve weekly episodes with a special between the sixth and the seventh.
fn twelve_with_a_special_in_the_middle() -> Vec<CatalogEpisodeEntry> {
    let mut catalog = season(1, 12, 1_000, 1);
    catalog.push(special(1, 1_000 + 5 * WEEK + 3));
    catalog
}

#[test]
fn a_directory_that_holds_the_season_exactly_shows_no_special_was_counted() {
    let catalog = twelve_with_a_special_in_the_middle();
    let bare_run = || (1..=12).map(bare).collect::<Vec<_>>();
    for files in [run_of(1, 1..=12), bare_run()] {
        let map = propose(files, catalog.clone());
        assert_eq!(map.summary.decided, 12);
        for proposal in &map.files {
            let after = proposal.episodes[0].episode > 6;
            assert_eq!(
                proposal.evidence.contains(&evidence::BLOCK_FILLS_SEASON),
                after,
                "{}",
                proposal.key
            );
        }
    }

    // While the season airs, a group one episode behind that counted the
    // special has written the same numbers.
    let airing = 1_000 + 9 * WEEK + 1;
    let map = propose_at(run_of(1, 1..=10), catalog, airing);
    assert_eq!(map.summary.decided, 6);
}

#[test]
fn a_partial_version_may_have_counted_the_special() {
    let catalog = twelve_with_a_special_in_the_middle();
    let second = |mut file: FolderFileEvidence| {
        file.key = file.key.replace(".mkv", " second.mkv");
        file.variant = "group=second".into();
        file
    };
    let mut files = (1..=12).map(bare).collect::<Vec<_>>();
    files.push(second(bare(9)));
    let map = propose(files.clone(), catalog.clone());
    // The release that is whole by itself still shows what it counts.
    assert_eq!(
        refusals(&map),
        [("Show - 009 second.mkv", refusal::SPECIAL_MAY_SHIFT_NUMBERS)]
    );

    // Two whole releases side by side leave no such doubt.
    files.pop();
    files.extend((1..=12).map(|number| second(bare(number))));
    assert_eq!(propose(files, catalog.clone()).summary.decided, 24);

    // Writing the season does not prove how the partial version counts.
    let mut files = run_of(1, 1..=12);
    files.push(second(written(1, &[9])));
    let map = propose(files, catalog);
    assert_eq!(map.summary.decided, 12);
    assert_eq!(
        refusals(&map),
        [(
            "Show S01E009 second.mkv",
            refusal::SPECIAL_MAY_SHIFT_NUMBERS
        )]
    );
}

#[test]
fn a_loose_special_beside_the_season_leaves_its_numbers_in_doubt() {
    let mut loose = bare(1);
    loose.key = "Show - SP1.mkv".into();
    loose.kind = FolderFileKind::Special;
    for run in [run_of(1, 1..=12), (1..=12).map(bare).collect()] {
        let mut files = run;
        files.push(loose.clone());
        let map = propose(files, twelve_with_a_special_in_the_middle());
        assert_eq!(map.summary.decided, 6);
    }
}

#[test]
fn how_fresh_a_season_is_costs_one_pass_whatever_the_folder_holds() {
    let mut catalog = season(1, 500, 1_000, 1);
    catalog.extend(season(2, 500, 6_000, 501));
    let rows = catalog.len();
    // Numbers past the season, each of which asks whether the catalog lags.
    let files = run_of(2, 501..=1_000);
    FRESHNESS_ROWS.set(0);
    let map = propose(files, catalog);
    assert_eq!(map.files.len(), 500);
    assert!(FRESHNESS_ROWS.get() <= rows, "{}", FRESHNESS_ROWS.get());
}

#[test]
fn a_version_does_not_settle_the_directorys_bare_numbering() {
    let mut catalog = season(1, 12, 1_000, 1);
    catalog.extend(season(2, 12, 1_200, 13));
    let mut files = (1..=24).map(bare).collect::<Vec<_>>();
    let mut other = bare(26);
    other.variant = "group=other".into();
    files.push(other);

    let map = propose(files, catalog);
    assert_eq!(
        file(&map, "Show - 013.mkv").refusal,
        Some(refusal::BARE_NUMBERS_NOT_WHOLE_RUN)
    );
}

#[test]
fn one_group_with_mixed_signatures_cannot_lend_whole_season_proof() {
    let catalog = twelve_with_a_special_in_the_middle();
    let mut files = run_of(1, 1..=12);
    for file in &mut files {
        file.variant = "group=grpa;quality=1080p".into();
    }
    // Only E08 is from the group's alternate numbering, where it is actually E07.
    files[7].variant = "group=grpa;quality=720p".into();
    let map = propose(files, catalog);
    assert_eq!(
        file(&map, "Show S01E008.mkv").refusal,
        Some(refusal::SPECIAL_MAY_SHIFT_NUMBERS)
    );
}

#[test]
fn a_numbered_special_can_shift_other_versions_in_the_same_directory() {
    let mut catalog = twelve_with_a_special_in_the_middle();
    catalog.last_mut().unwrap().duration_seconds = Some(180);
    for (special_duration, reason) in [
        (Some(180), refusal::SPECIAL_MAY_SHIFT_NUMBERS),
        (None, refusal::SPECIAL_SHIFT_NEEDS_DURATION),
    ] {
        let mut files = run_of(1, 1..=8);
        for (index, file) in files.iter_mut().enumerate() {
            let quality = if index == 7 { "720p" } else { "1080p" };
            file.key = format!("Season 01/Show.S01E{:02}.{quality}-GRPA.mkv", index + 1);
            file.variant = format!("group=grpa;quality={quality}");
            file.duration_seconds = if index == 6 {
                special_duration
            } else {
                Some(1_440)
            };
        }

        let map = propose(files, catalog.clone());
        assert_eq!(
            file(&map, "Season 01/Show.S01E08.720p-GRPA.mkv").refusal,
            Some(reason)
        );
    }
}

#[test]
fn a_possible_shift_does_not_confirm_a_competing_absolute_reading() {
    let mut catalog = season(1, 12, 1_000, 1);
    catalog.extend(season(2, 12, 1_200, 13));
    let mut ova = special(1, 1_238);
    ova.duration_seconds = Some(180);
    catalog.push(ova);
    let mut file = bare(7);
    file.key = "Season 02/Show - 007.mkv".into();
    file.folder_season = Some(2);

    let map = propose(vec![file], catalog);
    assert_eq!(
        map.files[0].refusal,
        Some(refusal::SPECIAL_SHIFT_NEEDS_DURATION)
    );
}

#[test]
fn a_short_or_long_special_requires_compatible_file_durations() {
    let with = |seconds: Option<u32>| {
        let mut catalog = twelve_with_a_special_in_the_middle();
        catalog.last_mut().unwrap().duration_seconds = seconds;
        catalog
    };
    // A short or long special is still possible when the files were not timed.
    for seconds in [180, 5_400] {
        let mut files = run_of(1, 1..=8);
        // The measured E08 can still be shifted by the unmeasured E07.
        files[7].duration_seconds = Some(1_440);
        let map = propose(files.clone(), with(Some(seconds)));
        assert_eq!(map.summary.decided, 6, "{seconds}");
        assert!(
            map.files[6..]
                .iter()
                .all(|file| { file.refusal == Some(refusal::SPECIAL_SHIFT_NEEDS_DURATION) })
        );
        files[6].duration_seconds = Some(1_440);
        let map = propose(files, with(Some(seconds)));
        assert_eq!(map.summary.decided, 8, "{seconds}");
    }
    // One of an episode's length may be, and so may one nobody timed.
    for seconds in [Some(1_200), Some(0), None] {
        let map = propose(run_of(1, 1..=8), with(seconds));
        assert_eq!(map.summary.decided, 6, "{seconds:?}");
    }
    // One number past the season is one thing more in the numbering.
    let map = propose(run_of(1, 1..=13), with(Some(180)));
    assert_eq!(map.summary.decided, 6);
    // A file that is itself a short shows this release did number it.
    let mut files = run_of(1, 1..=8);
    files[6].duration_seconds = Some(180);
    let map = propose(files, with(Some(180)));
    assert_eq!(map.summary.decided, 6);
}
