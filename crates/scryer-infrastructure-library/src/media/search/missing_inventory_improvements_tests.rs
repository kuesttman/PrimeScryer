use super::*;
use scryer_application::missing_inventory::{AcceptedFormats, Paging};
use scryer_domain::ProfileSlot;
use scryer_domain::file_tags::{
    DEFAULT_AUDIO_CODEC_ALLOWLIST, DEFAULT_CONTAINER_ALLOWLIST, DEFAULT_VIDEO_CODEC_ALLOWLIST,
};
use scryer_infrastructure_datastore::{MigrationMode, SqliteServices, postgres, ps_migrations};

#[path = "missing_inventory_improvements_reference.rs"]
mod reference;

const MOVIES: &str = "movie_default_library";
const SERIES: &str = "series_default_library";
const MOVIE_MEDIUM: &str = "q0000000000000001";
const SERIES_MEDIUM: &str = "q0000000000000002";

const FIXTURE: &str = "
    INSERT INTO titles (id, name, year, catalog_sort_key, catalog_name_tie_key, facet, library_id,
                        root_folder_id, monitored, status, created_at)
    VALUES
        ('film', 'Film', 2000, 'film', 'Film', 'movie', 'movie_default_library',
         'canonical_root_for_movie_default_library', FALSE, 'active', '2020-01-01'),
        ('no-file', 'Film', NULL, 'film', 'Film', 'movie', 'movie_default_library',
         'canonical_root_for_movie_default_library', FALSE, 'active', '2020-01-01'),
        ('show', 'Show', 2001, 'show', 'Show', 'series', 'series_default_library',
         'canonical_root_for_series_default_library', FALSE, 'active', '2020-01-01'),
        ('off', 'Show', NULL, 'show', 'Show', 'series', 'series_default_library',
         'canonical_root_for_series_default_library', FALSE, 'active', '2020-01-01');
    INSERT INTO collections (id, title_id, collection_type, collection_index, monitored, created_at)
    VALUES ('season', 'show', 'season', '1', FALSE, '2020-01-01'),
           ('off-season', 'off', 'season', '1', FALSE, '2020-01-01');
    INSERT INTO episodes (id, title_id, collection_id, episode_type, episode_number, monitored, created_at)
    VALUES ('e1', 'show', 'season', 'standard', '1', FALSE, '2020-01-01'),
           ('e2', 'show', 'season', 'standard', '2', FALSE, '2020-01-01'),
           ('e3', 'show', 'season', 'standard', '3', FALSE, '2020-01-01'),
           ('e4', 'show', 'season', 'standard', '4', FALSE, '2020-01-01'),
           ('off-1', 'off', 'off-season', 'standard', '1', FALSE, '2020-01-01');
    INSERT INTO library_quality_profile_slots
        (library_id, profile_slot, quality_profile_id, position, created_at, updated_at)
    VALUES ('movie_default_library', 'q0000000000000001', 'medium', 0, '2020-01-01', '2020-01-01'),
           ('series_default_library', 'q0000000000000002', 'medium', 0, '2020-01-01', '2020-01-01');
    INSERT INTO title_quality_profile_slots (title_id, profile_slot, enabled, created_at, updated_at)
    VALUES ('off', 'q0000000000000002', FALSE, '2020-01-01', '2020-01-01');
    INSERT INTO media_files
        (id, title_id, file_path, size_bytes, role, profile_slot, edition, created_at)
    VALUES
        ('cut', 'film', '/fixture/cut', 11, 'additional', 'q0000000000000001', NULL, '2020-01-01'),
        ('cam', 'film', '/fixture/cam', 12, 'additional', 'q0000000000000001', NULL, '2020-01-01'),
        ('stale-cam', 'film', '/fixture/changed', 14, 'additional', '', NULL, '2020-01-01'),
        ('pack', 'show', '/fixture/pack', 13, 'additional', '', NULL, '2020-01-01'),
        ('medium', 'show', '/fixture/medium', 9, 'additional', 'q0000000000000002', NULL, '2020-01-01'),
        ('special', 'show', '/fixture/special', 9, 'additional', '', 'Extended', '2020-01-01'),
        ('retired', 'show', '/fixture/.scryer-recycle/retired', 7, 'additional',
         'q0000000000000002', NULL, '2020-01-01'),
        ('off-copy', 'off', '/fixture/off-copy', 5, 'additional', '', NULL, '2020-01-01');
    INSERT INTO file_episode_map (file_id, episode_id, profile_slot)
    VALUES ('pack', 'e1', ''), ('pack', 'e2', ''), ('medium', 'e1', 'q0000000000000002'),
           ('special', 'e3', ''), ('retired', 'e4', 'q0000000000000002'),
           ('off-copy', 'off-1', '');
    INSERT INTO ps_file_tag_assignments (file_id, tag_id, rule_id, assigned_at) VALUES
        ('cut', 'system:low_quality', '', '2020-01-01T00:00:00.000Z'),
        ('cam', 'system:missing_medium', '', '2020-01-01T00:00:00.000Z'),
        ('pack', 'system:low_quality', '', '2020-01-01T00:00:00.000Z'),
        ('pack', 'system:missing_medium', '', '2020-01-01T00:00:00.000Z'),
        ('special', 'system:low_quality', '', '2020-01-01T00:00:00.000Z'),
        ('retired', 'system:low_quality', '', '2020-01-01T00:00:00.000Z'),
        ('retired', 'system:missing_medium', '', '2020-01-01T00:00:00.000Z'),
        ('off-copy', 'system:missing_medium', '', '2020-01-01T00:00:00.000Z');
    INSERT INTO ps_file_tag_assignments (file_id, tag_id, rule_id, measure, assigned_at)
    VALUES ('pack', 'system:low_quality', 'duplicate-rule', 'bitrate', '2020-01-01T00:00:00.000Z');
    INSERT INTO ps_missing_movie_file_reviews
        (title_id, file_id, size_bytes, reason, recorded_by, recorded_at)
    VALUES ('film', 'cut', 11, 'CUT_CONFIRMED', 'operator', '2020-01-01'),
           ('film', 'cam', 12, 'CAM_REJECTED', 'operator', '2020-01-01'),
           ('film', 'stale-cam', 13, 'CAM_REJECTED', 'operator', '2020-01-01');";

async fn rows(db: &StoreDatastore, (sql, args): (String, Vec<SqlArg>)) -> Vec<SqlRow> {
    SqlRuntime::fetch_all(db.read_exec(), &sql, &args)
        .await
        .unwrap()
}

fn episode_snapshot(row: &SqlRow) -> (Option<String>, Vec<ImprovementReason>, Option<bool>) {
    let reasons = REASONS
        .iter()
        .filter_map(|&(reason, col)| row.bool(col).unwrap().then_some(reason))
        .collect();
    (
        row.opt_text("episode_id").unwrap(),
        reasons,
        row.opt_bool("medium_present").unwrap(),
    )
}

async fn assert_equivalent(db: &StoreDatastore, accepted_formats: &[(String, AcceptedFormats)]) {
    let libraries = [MOVIES.into(), SERIES.into()];
    let configured = [
        (
            MOVIES.into(),
            ProfileSlot::parse_added(MOVIE_MEDIUM).unwrap(),
        ),
        (
            SERIES.into(),
            ProfileSlot::parse_added(SERIES_MEDIUM).unwrap(),
        ),
    ];
    let stale = [(
        SERIES.into(),
        ProfileSlot::parse_added(MOVIE_MEDIUM).unwrap(),
    )];
    let filter = Filter {
        facets: vec![MediaFacet::Movie, MediaFacet::Series],
        ..Default::default()
    };
    let detail = Window::new((), Paging::default()).unwrap();

    for medium_profiles in [&[][..], &configured[..], &configured[1..], &stale[..]] {
        let mut query = ImprovementQuery {
            library_ids: &libraries,
            filter: &filter,
            medium_profiles,
            accepted_formats,
            reason: None,
        };
        let reference = rows(db, reference::statement(db, &query)).await;
        for reason in [
            None,
            Some(ImprovementReason::LowQuality),
            Some(ImprovementReason::LegacyContainer),
            Some(ImprovementReason::UnsupportedVideoCodec),
            Some(ImprovementReason::UnsupportedAudioCodec),
            Some(ImprovementReason::MissingMedium),
            Some(ImprovementReason::CutConfirmed),
        ] {
            query.reason = reason;
            let mut titles = Vec::<(String, bool, [i64; REASONS.len()])>::new();
            let mut episodes = Vec::new();
            for row in &reference {
                let id = row.text("title_id").unwrap();
                if titles.last().is_none_or(|(title, ..)| title != &id) {
                    titles.push((id.clone(), false, [0; REASONS.len()]));
                }
                let (_, matches, counts) = titles.last_mut().unwrap();
                let episode = episode_snapshot(row);
                for (index, (reason, _)) in REASONS.iter().enumerate() {
                    counts[index] += i64::from(episode.1.contains(reason));
                }
                let selected =
                    reason.map_or(!episode.1.is_empty(), |reason| episode.1.contains(&reason));
                *matches |= selected;
                if selected && id == "show" {
                    episodes.push(episode);
                }
            }
            let titles: Vec<_> = titles
                .into_iter()
                .filter(|(_, matches, _)| *matches)
                .map(|(id, _, counts)| (id, counts))
                .collect();
            let actual: Vec<_> = rows(db, episode_statement(db, &query, "show", &detail, true))
                .await
                .iter()
                .map(episode_snapshot)
                .collect();
            assert_eq!(actual, episodes);
            for dense in [false, true] {
                let mut page = Window::new(
                    (),
                    Paging {
                        first: Some(1),
                        after: None,
                    },
                )
                .unwrap();
                let mut actual = Vec::new();
                for index in 0..=titles.len() {
                    let batch = rows(db, statement(db, &query, Some(&page), true, dense)).await;
                    assert_eq!(batch.len(), (titles.len() - index).min(2));
                    if let Some(row) = batch.first() {
                        let key = title_key(row).unwrap();
                        actual.push((
                            key.id.clone(),
                            REASONS.map(|(_, col)| row.i64(col).unwrap()),
                        ));
                        page.after = Some(key);
                    }
                }
                assert_eq!(actual, titles);
                let (sql, args) = statement(db, &query, None, false, dense);
                assert_eq!(
                    read_total(db, &sql, &args).await.unwrap() as usize,
                    titles.len()
                );
            }
        }
    }
}

// The same pack covers e1 and e2. Only e1 initially has an equal-height
// alternative. Neither a CAM nor a lower copy can replace the tagged movie.
const LEGACY_FIXTURE: &str = "
    UPDATE media_files SET scan_status = 'scanned', video_height = 720, container_format = 'avi',
                           video_codec = 'h264', grabbed_release_title = NULL;
    UPDATE media_files SET container_format = 'matroska,webm' WHERE id = 'medium';
    UPDATE media_files SET container_format = 'mp4' WHERE id = 'cam';
    UPDATE media_files SET container_format = 'mov', video_height = 480 WHERE id = 'stale-cam';
    INSERT INTO ps_file_tag_assignments (file_id, tag_id, rule_id, assigned_at)
    VALUES ('cut', 'system:legacy_container', '', '2020-01-01T00:00:00.000Z'),
           ('special', 'system:legacy_container', '', '2020-01-01T00:00:00.000Z'),
           ('retired', 'system:legacy_container', '', '2020-01-01T00:00:00.000Z');
    INSERT INTO ps_file_tag_assignments (file_id, tag_id, rule_id, measure, threshold, assigned_at)
    VALUES ('pack', 'system:legacy_container', 'rule', 'container_allowlist', 'MKV,MP4,M4V,WEBM',
            '2020-01-01T00:00:00.000Z');";

const BETTER_COPIES: &str = "
    UPDATE media_files SET video_height = 1080 WHERE id = 'stale-cam';
    INSERT INTO file_episode_map (file_id, episode_id, profile_slot)
    VALUES ('medium', 'e2', 'q0000000000000002');";

// A rule can choose a stricter list than the default. The movie has a
// manual tag and keeps the default even when the pack's rule changes.
const MP4_ONLY: &str = "
    UPDATE ps_file_tag_assignments SET threshold = 'MP4' WHERE rule_id = 'rule';";

// Each step builds on the preceding catalog state, on both engines.
const LEGACY_CASES: &[(&str, bool, &[&str])] = &[
    (LEGACY_FIXTURE, true, &["e2"]),
    (BETTER_COPIES, false, &[]),
    // Even an allowed container cannot replace a legacy copy if its
    // video or audio has been rejected.
    (
        "INSERT INTO ps_file_tag_assignments (file_id, tag_id, rule_id, assigned_at) VALUES
            ('medium', 'system:unsupported_video_codec', '', '2020-01-01T00:00:00.000Z'),
            ('stale-cam', 'system:unsupported_audio_codec', '', '2020-01-01T00:00:00.000Z');",
        true,
        &["e1", "e2"],
    ),
    (
        "DELETE FROM ps_file_tag_assignments WHERE tag_id IN
            ('system:unsupported_video_codec', 'system:unsupported_audio_codec');",
        false,
        &[],
    ),
    (MP4_ONLY, false, &["e1", "e2"]),
    (
        "UPDATE media_files SET container_format = 'webm' WHERE id = 'stale-cam';
         UPDATE media_files SET container_format = 'strm' WHERE id = 'medium';
         UPDATE ps_file_tag_assignments SET threshold = 'STRM,ISO,IMG,MP4' WHERE rule_id = 'rule';",
        true,
        &["e1", "e2"],
    ),
    (
        "UPDATE media_files SET video_height = NULL WHERE id = 'cut';
         UPDATE media_files SET container_format = ' ISO ' WHERE id = 'medium';",
        true,
        &["e1", "e2"],
    ),
    (
        "UPDATE media_files SET video_height = 720 WHERE id = 'cut';
         UPDATE media_files SET container_format = 'mp4' WHERE id = 'stale-cam';
         UPDATE ps_missing_movie_file_reviews SET size_bytes = 14, reason = 'CUT_CONFIRMED'
         WHERE file_id = 'stale-cam';
         UPDATE media_files SET container_format = 'img' WHERE id = 'medium';",
        true,
        &["e1", "e2"],
    ),
    (
        "UPDATE ps_missing_movie_file_reviews SET size_bytes = 13 WHERE file_id = 'stale-cam';
         UPDATE media_files SET container_format = 'mp4' WHERE id = 'medium';",
        false,
        &[],
    ),
    (
        "UPDATE media_files SET video_codec = NULL WHERE id IN ('medium', 'stale-cam');",
        true,
        &["e1", "e2"],
    ),
    (
        "UPDATE media_files SET video_codec = 'h264' WHERE id IN ('medium', 'stale-cam');
         UPDATE media_files SET container_format = 'iso' WHERE id = 'pack';
         UPDATE media_files SET container_format = 'avi' WHERE id = 'medium';",
        false,
        &[],
    ),
];

// Run after LEGACY_CASES. A lower movie, rejected copies, a WebM and
// another episode of this series cannot satisfy either codec policy.
type CodecCase<'a> = (&'a str, bool, &'a [&'a str], bool, &'a [&'a str]);
const CODEC_CASES: &[CodecCase<'_>] = &[
    (
        "DELETE FROM ps_file_tag_assignments WHERE tag_id = 'system:legacy_container';
         UPDATE media_files SET container_format = 'mkv', video_codec = 'vp9', audio_codec = 'dts', video_height = 720;
         UPDATE media_files SET video_codec = 'avc', audio_codec = 'E-AC-3 Atmos' WHERE id IN ('cam', 'cut', 'medium');
         INSERT INTO ps_file_tag_assignments (file_id, tag_id, rule_id, assigned_at)
         SELECT id, 'system:unsupported_video_codec', '', '2020-01-01T00:00:00.000Z' FROM media_files WHERE id IN ('pack', 'stale-cam', 'special', 'retired');
         INSERT INTO ps_file_tag_assignments (file_id, tag_id, rule_id, measure, threshold, assigned_at)
         SELECT id, 'system:unsupported_audio_codec', 'a', 'audio_codec_allowlist', 'PRIMARY:AAC,EAC3', '2020-01-01T00:00:00.000Z' FROM media_files WHERE id IN ('pack', 'stale-cam');
         UPDATE media_files SET video_height = 480 WHERE id = 'cut';
         UPDATE ps_missing_movie_file_reviews SET size_bytes = 10 WHERE file_id = 'cut';
         DELETE FROM file_episode_map WHERE episode_id = 'e2' AND file_id = 'medium';",
        true, &["e2"], true, &["e2"],
    ),
    (
        "UPDATE media_files SET video_height = 1080, container_format = 'webm' WHERE id = 'cut';
         UPDATE media_files SET scan_status = 'imported' WHERE id = 'medium';",
        true, &["e1", "e2"], true, &["e1", "e2"],
    ),
    (
        "UPDATE media_files SET container_format = 'mp4', video_codec = 'x265', audio_codec = 'mp4a' WHERE id = 'cut';
         UPDATE media_files SET scan_status = 'scanned', audio_codec = 'flac' WHERE id = 'medium';",
        false, &["e2"], false, &["e1", "e2"],
    ),
    (
        "UPDATE ps_missing_movie_file_reviews SET size_bytes = 11 WHERE file_id = 'cut';
         INSERT INTO ps_file_tag_assignments (file_id, tag_id, rule_id, assigned_at)
         VALUES ('pack', 'system:legacy_container', '', '2020-01-01T00:00:00.000Z');",
        true, &[], true, &[],
    ),
    (
        "DELETE FROM ps_file_tag_assignments WHERE tag_id = 'system:legacy_container';
         UPDATE media_files SET audio_codec = 'ddp' WHERE id = 'medium';
         UPDATE media_files SET scan_status = 'imported' WHERE id = 'stale-cam';",
        false, &["e2"], false, &["e2"],
    ),
    // ANY found DTS on secondary tracks. Neither copy can clear any
    // upgrade reason, even if the other assignment came from another rule.
    (
        "UPDATE media_files SET audio_codec = 'aac' WHERE id = 'pack';
         UPDATE ps_file_tag_assignments SET threshold = 'ANY:AAC,EAC3', measured_value = 'DTS' WHERE rule_id = 'a';
         INSERT INTO ps_file_tag_assignments (file_id, tag_id, rule_id, measure, measured_value, threshold, assigned_at)
         VALUES ('medium', 'system:unsupported_audio_codec', 'a', 'audio_codec_allowlist', 'DTS', 'ANY:AAC,EAC3', '2020-01-01T00:00:00.000Z');",
        false, &["e1", "e2"], false, &["e1", "e2"],
    ),
    (
        "UPDATE ps_file_tag_assignments SET rule_id = 'b', threshold = 'ANY:FLAC' WHERE file_id = 'medium' AND rule_id = 'a';
         UPDATE media_files SET audio_codec = 'flac' WHERE id = 'pack';",
        false, &["e1", "e2"], false, &["e1", "e2"],
    ),
    // Raising the rule's bar keeps the same H.264 copy from clearing e1.
    (
        "DELETE FROM ps_file_tag_assignments WHERE rule_id = 'b';
         UPDATE ps_file_tag_assignments
         SET rule_id = 'v', measure = 'video_codec_allowlist', threshold = 'H.265'
         WHERE file_id = 'pack' AND tag_id = 'system:unsupported_video_codec';",
        false, &["e1", "e2"], false, &["e2"],
    ),
    (
        "UPDATE media_files SET video_codec = 'HEVC' WHERE id = 'medium';",
        false, &["e2"], false, &["e2"],
    ),
    // A container rejection also disqualifies a copy with accepted codecs.
    (
        "INSERT INTO ps_file_tag_assignments (file_id, tag_id, rule_id, assigned_at)
         VALUES ('medium', 'system:legacy_container', '', '2020-01-01T00:00:00.000Z');",
        false, &["e1", "e2"], false, &["e1", "e2"],
    ),
    // The analyzer stores MPEG-2 and PCM under probe-specific names.
    (
        "DELETE FROM ps_file_tag_assignments WHERE file_id = 'medium' AND tag_id = 'system:legacy_container';
         UPDATE ps_file_tag_assignments SET threshold = 'MPEG2' WHERE rule_id = 'v';
         UPDATE ps_file_tag_assignments SET threshold = 'PRIMARY:PCM' WHERE rule_id = 'a' AND file_id = 'pack';
         UPDATE media_files SET video_codec = 'mpeg2video', audio_codec = 'pcm_bluray' WHERE id = 'medium';",
        false, &["e2"], false, &["e2"],
    ),
    (
        "UPDATE ps_file_tag_assignments SET threshold = 'PRIMARY:DTSMA' WHERE rule_id = 'a' AND file_id = 'pack';
         UPDATE media_files SET audio_codec = 'dts', audio_profile = 'DTS-HD MA' WHERE id = 'medium';",
        false, &["e2"], false, &["e2"],
    ),
    (
        "UPDATE media_files SET audio_profile = 'DTS-HD MA + DTS:X IMAX' WHERE id = 'medium';",
        false, &["e2"], false, &["e1", "e2"],
    ),
    (
        "UPDATE ps_file_tag_assignments SET threshold = 'PRIMARY:DTSX' WHERE rule_id = 'a' AND file_id = 'pack';",
        false, &["e2"], false, &["e2"],
    ),
    (
        "UPDATE ps_file_tag_assignments SET threshold = 'PRIMARY:DTSHD' WHERE rule_id = 'a' AND file_id = 'pack';
         UPDATE media_files SET audio_profile = 'DTS-HD HRA' WHERE id = 'medium';",
        false, &["e2"], false, &["e2"],
    ),
    // Same movie, same height. A passes audio, B passes video, but neither
    // is an acceptable replacement. Both old review sizes are stale.
    (
        "UPDATE ps_missing_movie_file_reviews SET size_bytes = 10 WHERE file_id = 'cut';
         UPDATE media_files SET scan_status = 'scanned', container_format = 'mkv', video_height = 1080,
            video_codec = 'av1', audio_codec = 'aac' WHERE id = 'stale-cam';
         UPDATE media_files SET container_format = 'mkv', video_height = 1080,
            video_codec = 'h264', audio_codec = 'dts' WHERE id = 'cut';
         UPDATE ps_file_tag_assignments SET file_id = 'cut', threshold = 'PRIMARY:AAC,EAC3'
            WHERE file_id = 'stale-cam' AND tag_id = 'system:unsupported_audio_codec';",
        true, &["e2"], true, &["e2"],
    ),
];

/// One library's rules. An absent list is the built-in one.
fn library_rules(
    library: &str,
    containers: Option<&str>,
    video_codecs: Option<&str>,
    audio_codecs: Option<&str>,
) -> (String, AcceptedFormats) {
    let accepted = AcceptedFormats {
        containers: containers.unwrap_or(DEFAULT_CONTAINER_ALLOWLIST).into(),
        video_codecs: video_codecs.unwrap_or(DEFAULT_VIDEO_CODEC_ALLOWLIST).into(),
        audio_codecs: audio_codecs.unwrap_or(DEFAULT_AUDIO_CODEC_ALLOWLIST).into(),
    };
    (library.into(), accepted)
}

// The catalog state a case starts from: the last LEGACY_CASES or CODEC_CASES
// entry applied.
#[derive(Clone, Copy, PartialEq, Eq)]
enum RuleStep {
    Legacy(usize),
    Codec(usize),
    ManualAudio,
}

// Every audio tag becomes manual, without the list its rule recorded.
const MANUAL_AUDIO: &str = "
    UPDATE ps_file_tag_assignments
    SET rule_id = '', measure = NULL, measured_value = NULL, threshold = NULL
    WHERE tag_id = 'system:unsupported_audio_codec';";

// (state, library, its containers, video and audio lists, reason, expected).
// A tag with a list of its own ignores the library's rules, and one library's
// rules never reach the other.
type RuleCase<'a> = (
    RuleStep,
    &'a str,
    [Option<&'a str>; 3],
    ImprovementReason,
    bool,
    &'a [&'a str],
);
const LIBRARY_RULE_CASES: &[RuleCase<'_>] = {
    use ImprovementReason::{LegacyContainer, UnsupportedAudioCodec, UnsupportedVideoCodec};
    use RuleStep::{Codec, Legacy, ManualAudio};
    &[
        // The movie's tag is manual and its better copy is an MP4.
        (
            Legacy(1),
            MOVIES,
            [Some("MKV"), None, None],
            LegacyContainer,
            true,
            &[],
        ),
        (
            Legacy(1),
            MOVIES,
            [Some("MP4"), None, None],
            LegacyContainer,
            false,
            &[],
        ),
        (
            Legacy(1),
            SERIES,
            [Some("MKV"), None, None],
            LegacyContainer,
            false,
            &[],
        ),
        // The pack's rule accepts the MKV copy its library would refuse.
        (
            Legacy(1),
            SERIES,
            [Some("AVI"), None, None],
            LegacyContainer,
            false,
            &[],
        ),
        // The pack's video tag is manual and its audio tag is not.
        (
            Codec(2),
            SERIES,
            [None, Some("H.265"), None],
            UnsupportedVideoCodec,
            false,
            &["e1", "e2"],
        ),
        (
            Codec(2),
            MOVIES,
            [None, Some("H.264"), None],
            UnsupportedVideoCodec,
            true,
            &["e2"],
        ),
        (
            Codec(2),
            SERIES,
            [None, None, Some("FLAC")],
            UnsupportedAudioCodec,
            false,
            &["e1", "e2"],
        ),
        // A better copy has to be in an accepted container too.
        (
            Codec(2),
            SERIES,
            [Some("MP4"), None, None],
            UnsupportedVideoCodec,
            false,
            &["e1", "e2"],
        ),
        (
            ManualAudio,
            MOVIES,
            [None, None, Some("DTSHD")],
            UnsupportedAudioCodec,
            true,
            &["e1", "e2"],
        ),
        (
            ManualAudio,
            SERIES,
            [None, None, Some("DTSHD,FLAC")],
            UnsupportedAudioCodec,
            true,
            &["e2"],
        ),
    ]
};

async fn assert_library_rules(db: &StoreDatastore, step: RuleStep) {
    let cases = LIBRARY_RULE_CASES.iter().filter(|case| case.0 == step);
    for &(_, library, [containers, video, audio], reason, movie, episodes) in cases {
        let accepted = [library_rules(library, containers, video, audio)];
        assert_upgrade_with(db, &accepted, reason, movie, episodes).await;
    }
}

/// The built-in lists give the same rows whether the store falls back to them
/// or is told about them.
async fn assert_upgrade(
    db: &StoreDatastore,
    reason: ImprovementReason,
    movie: bool,
    expected_episodes: &[&str],
) {
    let spelled_out = [
        library_rules(MOVIES, None, None, None),
        library_rules(SERIES, None, None, None),
    ];
    for accepted in [&[][..], &spelled_out[..]] {
        assert_upgrade_with(db, accepted, reason, movie, expected_episodes).await;
    }
}

async fn assert_upgrade_with(
    db: &StoreDatastore,
    accepted_formats: &[(String, AcceptedFormats)],
    reason: ImprovementReason,
    movie: bool,
    expected_episodes: &[&str],
) {
    let column = reason_matches(Some(reason));
    let filter = Filter {
        facets: vec![MediaFacet::Movie, MediaFacet::Series],
        ..Default::default()
    };
    let query = ImprovementQuery {
        library_ids: &[MOVIES.into(), SERIES.into()],
        filter: &filter,
        medium_profiles: &[],
        accepted_formats,
        reason: Some(reason),
    };
    let page = Window::new((), Paging::default()).unwrap();
    for dense in [false, true] {
        let titles = rows(db, statement(db, &query, Some(&page), true, dense)).await;
        let mut expected = Vec::new();
        if movie {
            expected.push("film");
        }
        if !expected_episodes.is_empty() {
            expected.push("show");
        }
        assert_eq!(
            titles
                .iter()
                .map(|row| row.text("id").unwrap())
                .collect::<Vec<_>>(),
            expected
        );
        for row in &titles {
            let count = if row.text("id").unwrap() == "film" {
                1
            } else {
                expected_episodes.len() as i64
            };
            assert_eq!(row.i64(column).unwrap(), count);
        }
        let (sql, args) = statement(db, &query, None, false, dense);
        assert_eq!(
            read_total(db, &sql, &args).await.unwrap() as usize,
            titles.len()
        );
    }
    let detail = Window::new((), Paging::default()).unwrap();
    for reasons in [false, true] {
        let episodes = rows(db, episode_statement(db, &query, "show", &detail, reasons)).await;
        assert_eq!(episodes.len(), expected_episodes.len());
        for (episode, &expected) in episodes.iter().zip(expected_episodes) {
            assert_eq!(episode.text("episode_id").unwrap(), expected);
            assert!(episode.bool(column).unwrap());
        }
    }
}

#[tokio::test]
async fn missing_inventory_improvements_sqlite_equivalence() {
    let services = SqliteServices::new(":memory:").await.unwrap();
    sqlx::raw_sql(FIXTURE)
        .execute(services.pool())
        .await
        .unwrap();
    assert_equivalent(&services.datastore(), &[]).await;
    for spelling in [
        "Sem censura",
        "Sem.censura",
        "Sem-censura",
        "Sem_censura",
        "SemCensura",
        "S.E.M. Censura",
    ] {
        sqlx::query("UPDATE media_files SET grabbed_release_title = ? WHERE id = 'pack'")
            .bind(spelling)
            .execute(services.pool())
            .await
            .unwrap();
        assert_equivalent(&services.datastore(), &[]).await;
    }
    for (index, &(sql, movie, episodes)) in LEGACY_CASES.iter().enumerate() {
        sqlx::raw_sql(sql).execute(services.pool()).await.unwrap();
        assert_upgrade(
            &services.datastore(),
            ImprovementReason::LegacyContainer,
            movie,
            episodes,
        )
        .await;
        assert_library_rules(&services.datastore(), RuleStep::Legacy(index)).await;
    }
    for (index, &(sql, video, video_episodes, audio, audio_episodes)) in
        CODEC_CASES.iter().enumerate()
    {
        sqlx::raw_sql(sql).execute(services.pool()).await.unwrap();
        assert_upgrade(
            &services.datastore(),
            ImprovementReason::UnsupportedVideoCodec,
            video,
            video_episodes,
        )
        .await;
        assert_upgrade(
            &services.datastore(),
            ImprovementReason::UnsupportedAudioCodec,
            audio,
            audio_episodes,
        )
        .await;
        assert_library_rules(&services.datastore(), RuleStep::Codec(index)).await;
    }
    assert_equivalent(&services.datastore(), &[]).await;
    sqlx::raw_sql(MANUAL_AUDIO)
        .execute(services.pool())
        .await
        .unwrap();
    assert_library_rules(&services.datastore(), RuleStep::ManualAudio).await;
    let narrowed = [library_rules(
        SERIES,
        Some("MKV"),
        Some("H.265"),
        Some("DTSHD"),
    )];
    assert_equivalent(&services.datastore(), &narrowed).await;
}

#[tokio::test]
async fn missing_inventory_improvements_postgres_equivalence() {
    let Ok(url) = std::env::var("SCRYER_TEST_POSTGRES_URL") else {
        eprintln!("skipped: SCRYER_TEST_POSTGRES_URL must name an isolated test database");
        return;
    };
    let admin = sqlx::PgPool::connect(&url).await.unwrap();
    let namespace = format!(
        "ps_improvement_equivalence_{}",
        uuid::Uuid::new_v4().simple()
    );
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!("CREATE SCHEMA {namespace}")))
        .execute(&admin)
        .await
        .unwrap();
    let options: sqlx::postgres::PgConnectOptions = url.parse().unwrap();
    let pool = sqlx::postgres::PgPoolOptions::new()
        .connect_with(options.options([
            ("search_path", namespace.as_str()),
            ("statement_timeout", "120000"),
        ]))
        .await
        .unwrap();
    postgres::replay_source_catalog_for_fresh_install(&pool, None)
        .await
        .unwrap();
    ps_migrations::postgres::run_ps_migrations(&pool, MigrationMode::Apply)
        .await
        .unwrap();
    sqlx::raw_sql(FIXTURE).execute(&pool).await.unwrap();
    let db = StoreDatastore::Postgres { pool: pool.clone() };
    assert_equivalent(&db, &[]).await;
    for (index, &(sql, movie, episodes)) in LEGACY_CASES.iter().enumerate() {
        sqlx::raw_sql(sql).execute(&pool).await.unwrap();
        assert_upgrade(&db, ImprovementReason::LegacyContainer, movie, episodes).await;
        assert_library_rules(&db, RuleStep::Legacy(index)).await;
    }
    for (index, &(sql, video, video_episodes, audio, audio_episodes)) in
        CODEC_CASES.iter().enumerate()
    {
        sqlx::raw_sql(sql).execute(&pool).await.unwrap();
        assert_upgrade(
            &db,
            ImprovementReason::UnsupportedVideoCodec,
            video,
            video_episodes,
        )
        .await;
        assert_upgrade(
            &db,
            ImprovementReason::UnsupportedAudioCodec,
            audio,
            audio_episodes,
        )
        .await;
        assert_library_rules(&db, RuleStep::Codec(index)).await;
    }
    assert_equivalent(&db, &[]).await;
    sqlx::raw_sql(MANUAL_AUDIO).execute(&pool).await.unwrap();
    assert_library_rules(&db, RuleStep::ManualAudio).await;
    let narrowed = [library_rules(
        SERIES,
        Some("MKV"),
        Some("H.265"),
        Some("DTSHD"),
    )];
    assert_equivalent(&db, &narrowed).await;
    pool.close().await;
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "DROP SCHEMA {namespace} CASCADE"
    )))
    .execute(&admin)
    .await
    .unwrap();
}
