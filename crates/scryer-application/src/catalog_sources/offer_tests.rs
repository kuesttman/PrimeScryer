use super::*;
use primescryer_m3u::{M3uLimits, M3uParser};

/// Every item the parser yields for `playlist`.
pub(crate) fn items(playlist: &str) -> Vec<M3uItem> {
    items_with(playlist, M3uLimits::default())
}

fn items_with(playlist: &str, limits: M3uLimits) -> Vec<M3uItem> {
    M3uParser::with_limits(playlist.as_bytes(), limits)
        .map(|item| item.expect("an in-memory read cannot fail"))
        .collect()
}

/// The outcome of the single entry of a one-entry playlist.
fn outcome(extinf: &str, url: &str) -> ItemOutcome {
    let playlist = format!("#EXTM3U\n{extinf}\n{url}\n");
    let outcomes: Vec<ItemOutcome> = items(&playlist)
        .iter()
        .map(normalize_item)
        .filter(|outcome| *outcome != ItemOutcome::Header)
        .collect();
    assert_eq!(outcomes.len(), 1, "{extinf}");
    outcomes.into_iter().next().expect("one outcome")
}

fn offer_of(extinf: &str, url: &str) -> NormalizedOffer {
    match outcome(extinf, url) {
        ItemOutcome::Offer(offer) => offer,
        other => panic!("expected an offer for {extinf}, got {other:?}"),
    }
}

const MOVIE_URL: &str = "https://example.invalid/movie/fakeuser/fakepass/101.mkv";
const SERIES_URL: &str = "https://example.invalid/series/fakeuser/fakepass/202.mkv";
const OPAQUE_URL: &str = "https://example.invalid/vod/item";

struct Expected {
    kind: OfferKind,
    normalized: &'static str,
    year: Option<i64>,
    season: Option<i64>,
    episode: Option<i64>,
    resolution: Option<Resolution>,
    codec: Option<VideoCodec>,
    audio: &'static str,
}

#[test]
fn entries_normalize_into_offers() {
    let cases: Vec<(&str, &str, Expected)> = vec![
        (
            "#EXTINF:-1 tvg-id=\"Fake.Film.2001\" group-title=\"Movies\",Fake Film (2001) [1080p] Dual Áudio",
            MOVIE_URL,
            Expected {
                kind: OfferKind::Movie,
                normalized: "fake film",
                year: Some(2001),
                season: None,
                episode: None,
                resolution: Some(Resolution::P1080),
                codec: None,
                audio: "[\"dual\"]",
            },
        ),
        (
            "#EXTINF:-1 group-title=\"Series\",Fake Show S02E05 720p x265",
            SERIES_URL,
            Expected {
                kind: OfferKind::Episode,
                normalized: "fake show",
                year: None,
                season: Some(2),
                episode: Some(5),
                resolution: Some(Resolution::P720),
                codec: Some(VideoCodec::Hevc),
                audio: "[]",
            },
        ),
        (
            "#EXTINF:-1 group-title=\"Filmes 4K\",Fake Film (2001) x265",
            OPAQUE_URL,
            Expected {
                kind: OfferKind::Movie,
                normalized: "fake film",
                year: Some(2001),
                season: None,
                episode: None,
                resolution: Some(Resolution::P2160),
                codec: Some(VideoCodec::Hevc),
                audio: "[]",
            },
        ),
        (
            "#EXTINF:-1 group-title=\"Movies\",Fake Film 1080p (2001) H.264 AAC Dublado",
            MOVIE_URL,
            Expected {
                kind: OfferKind::Movie,
                normalized: "fake film",
                year: Some(2001),
                season: None,
                episode: None,
                resolution: Some(Resolution::P1080),
                codec: Some(VideoCodec::H264),
                audio: "[\"dub\",\"aac\"]",
            },
        ),
        (
            "#EXTINF:-1 group-title=\"Movies 4K\",4K Restoration Story (2020) 1080p",
            MOVIE_URL,
            Expected {
                kind: OfferKind::Movie,
                normalized: "4k restoration story",
                year: Some(2020),
                season: None,
                episode: None,
                resolution: Some(Resolution::P2160),
                codec: None,
                audio: "[]",
            },
        ),
        (
            "#EXTINF:-1 group-title=\"Series\",Fake Show S01E01E02",
            SERIES_URL,
            Expected {
                kind: OfferKind::Unknown,
                normalized: "fake show",
                year: None,
                season: None,
                episode: None,
                resolution: None,
                codec: None,
                audio: "[]",
            },
        ),
        (
            "#EXTINF:-1 group-title=\"Series\",Fake Show S01E01-E03",
            SERIES_URL,
            Expected {
                kind: OfferKind::Unknown,
                normalized: "fake show e03",
                year: None,
                season: None,
                episode: None,
                resolution: None,
                codec: None,
                audio: "[]",
            },
        ),
        (
            "#EXTINF:-1 group-title=\"Misc\",Fake Documentary",
            OPAQUE_URL,
            Expected {
                kind: OfferKind::Unknown,
                normalized: "fake documentary",
                year: None,
                season: None,
                episode: None,
                resolution: None,
                codec: None,
                audio: "[]",
            },
        ),
        (
            "#EXTINF:-1 group-title=\"Movies\",Fake Film S01E02",
            MOVIE_URL,
            Expected {
                kind: OfferKind::Movie,
                normalized: "fake film",
                year: None,
                season: None,
                episode: None,
                resolution: None,
                codec: None,
                audio: "[]",
            },
        ),
        (
            "#EXTINF:-1 group-title=\"Movies\",1080p",
            MOVIE_URL,
            Expected {
                kind: OfferKind::Movie,
                normalized: "1080p",
                year: None,
                season: None,
                episode: None,
                resolution: Some(Resolution::P1080),
                codec: None,
                audio: "[]",
            },
        ),
    ];
    for (extinf, url, expected) in cases {
        let offer = offer_of(extinf, url);
        assert_eq!(offer.kind, expected.kind, "{extinf}");
        assert_eq!(offer.title_normalized, expected.normalized, "{extinf}");
        assert_eq!(offer.year, expected.year, "{extinf}");
        assert_eq!(offer.season_number, expected.season, "{extinf}");
        assert_eq!(offer.episode_number, expected.episode, "{extinf}");
        assert_eq!(offer.resolution, expected.resolution, "{extinf}");
        assert_eq!(offer.video_codec, expected.codec, "{extinf}");
        assert_eq!(offer.audio_hints.to_json(), expected.audio, "{extinf}");
        let title = extinf
            .rsplit_once(',')
            .map(|(_, title)| title)
            .unwrap_or("");
        assert_eq!(offer.title_raw, title, "{extinf}");
    }
}

#[test]
fn list_fields_are_kept_trimmed_and_checked() {
    let offer = offer_of(
        "#EXTINF:-1 tvg-id=\" fake.film \" tvg-name=\"Fake Film\" group-title=\"Movies\",Fake Film",
        MOVIE_URL,
    );
    assert_eq!(offer.tvg_id.as_deref(), Some("fake.film"));
    assert_eq!(offer.tvg_name.as_deref(), Some("Fake Film"));
    assert_eq!(offer.group_title.as_deref(), Some("Movies"));

    let long_group = "g".repeat(MAX_GROUP_TITLE_CHARS + 1);
    let long_id = "i".repeat(MAX_TVG_ID_CHARS + 1);
    let offer = offer_of(
        &format!(
            "#EXTINF:-1 tvg-id=\"{long_id}\" tvg-name=\"bad\u{85}name\" group-title=\"{long_group}\",Fake Film"
        ),
        MOVIE_URL,
    );
    assert_eq!(offer.group_title, None);
    assert_eq!(offer.tvg_id, None);
    assert_eq!(offer.tvg_name, None);
    assert_eq!(offer.title_raw, "Fake Film");

    let offer = offer_of("#EXTGRP:Movies\n#EXTINF:-1,Fake Film", MOVIE_URL);
    assert_eq!(offer.group_title.as_deref(), Some("Movies"));
}

#[test]
fn entries_are_rejected_with_a_counted_code() {
    let long_title = "t".repeat(MAX_TITLE_CHARS + 1);
    let cases: Vec<(String, &str, EntryRejection)> = vec![
        (
            "#EXTINF:-1 group-title=\"Movies\",Fake Channel".into(),
            "https://example.invalid/live/fakeuser/fakepass/1.ts",
            EntryRejection::LiveChannel,
        ),
        (
            "#EXTINF:-1 group-title=\"Canais Abertos\",Fake Channel".into(),
            OPAQUE_URL,
            EntryRejection::LiveChannel,
        ),
        (
            "#EXTINF:-1 group-title=\"Movies\",Fake Film".into(),
            "https://example.invalid/vod/stream.m3u8",
            EntryRejection::LiveChannel,
        ),
        (
            "#EXTINF:-1 group-title=\"Movies\",Fake Film".into(),
            "https://example.invalid/vod/stream.mpd",
            EntryRejection::LiveChannel,
        ),
        (
            "#EXTINF:-1 group-title=\"Movies\",Fake\u{85}Film".into(),
            MOVIE_URL,
            EntryRejection::DirectiveMalformed,
        ),
        (
            "#EXTINF:-1 group-title=\"Movies\",Fake\u{7f}Film".into(),
            MOVIE_URL,
            EntryRejection::DirectiveMalformed,
        ),
        (
            format!("#EXTINF:-1 group-title=\"Movies\",{long_title}"),
            MOVIE_URL,
            EntryRejection::FieldTooLong,
        ),
        (
            "#EXTINF:-1 group-title=\"Movies\",(2001)".into(),
            MOVIE_URL,
            EntryRejection::TitleMissing,
        ),
        (
            "#EXTINF:-1 group-title=\"Movies\",???".into(),
            MOVIE_URL,
            EntryRejection::TitleMissing,
        ),
        (
            "#EXTINF:-1 group-title=\"Movies\",".into(),
            MOVIE_URL,
            EntryRejection::TitleMissing,
        ),
    ];
    for (extinf, url, expected) in cases {
        assert_eq!(
            outcome(&extinf, url),
            ItemOutcome::Rejected(expected),
            "{extinf}"
        );
    }
}

#[test]
fn parser_items_map_to_outcomes() {
    let playlist = concat!(
        "#EXTM3U\n",
        "https://example.invalid/movie/fakeuser/fakepass/1.mkv\n",
        "#EXTINF:-1,Fake Film\n",
        "#EXTINF:-1,Fake Film\n",
        "ftp://example.invalid/movie/1.mkv\n",
        "#EXTINF:-1,Fake Film\n",
        "not a url\n",
    );
    let outcomes: Vec<ItemOutcome> = items(playlist).iter().map(normalize_item).collect();
    assert_eq!(
        outcomes,
        vec![
            ItemOutcome::Header,
            ItemOutcome::Rejected(EntryRejection::TitleMissing),
            ItemOutcome::Rejected(EntryRejection::DirectiveMalformed),
            ItemOutcome::Rejected(EntryRejection::DirectiveMalformed),
            ItemOutcome::Rejected(EntryRejection::DirectiveMalformed),
        ]
    );

    let long_line = format!("#EXTINF:-1,{}\n{MOVIE_URL}\n", "x".repeat(200));
    let limits = M3uLimits {
        max_line_bytes: 64,
        ..M3uLimits::default()
    };
    let outcomes: Vec<ItemOutcome> = items_with(&long_line, limits)
        .iter()
        .map(normalize_item)
        .collect();
    assert!(
        outcomes.contains(&ItemOutcome::Refused(
            CatalogRefusal::new(refusal::LINE_TOO_LONG).at_line(1)
        )),
        "{outcomes:?}"
    );
}

#[test]
fn nothing_of_the_url_reaches_the_offer() {
    let extinf = "#EXTINF:-1 tvg-id=\"fake.film\" tvg-logo=\"https://logo.example.invalid/img/777.png?tok=logotoken\" group-title=\"Movies\",Fake Film (2001)";
    let urls = [
        "https://alpha.example.invalid/movie/fakeuser/fakepass/101.mkv",
        "http://beta.example.invalid:8080/movie/otheruser/otherpass/999.mp4",
        "https://gamma.example.invalid/vod/abc/def.avi?token=querytoken#fragment",
    ];
    let offers: Vec<NormalizedOffer> = urls.iter().map(|url| offer_of(extinf, url)).collect();
    for offer in &offers {
        assert_eq!(offer, &offers[0]);
        let stored = [
            Some(offer.title_raw.as_str()),
            Some(offer.title_normalized.as_str()),
            offer.group_title.as_deref(),
            offer.tvg_id.as_deref(),
            offer.tvg_name.as_deref(),
        ];
        for text in stored.into_iter().flatten() {
            for piece in [
                "example",
                "alpha",
                "beta",
                "gamma",
                "8080",
                "fakeuser",
                "fakepass",
                "101",
                "999",
                "mkv",
                "mp4",
                "avi",
                "querytoken",
                "fragment",
                "logo",
                "777",
                "png",
                "logotoken",
            ] {
                assert!(!text.contains(piece), "{piece}");
            }
        }
    }
}

#[test]
fn episode_ranges_are_recognized() {
    for (title, range) in [
        ("Show S01E01E02", true),
        ("Show S01E01-E02", true),
        ("Show S01E01-02", true),
        ("Show s1e1e2", true),
        ("Show 1x01-02", true),
        ("Show 1x01-1x02", true),
        ("Show S01E01", false),
        ("Show S01E01 - Pilot", false),
        ("Nome (2017) - T1 - E1", false),
        ("Nome S01 - E01", false),
        ("Nome S01 - E01-E02", true),
        ("Show 1x01", false),
        ("Mass01E01E02", false),
        ("Show 8x480-2", false),
        ("Show S01E01\u{2013}E02", true),
        ("Show S01E01\u{2013}02", true),
        ("Show S01E01\u{2014}E02", true),
        ("Show S01E01-S01E02", true),
        ("Show S01E05-1080p", false),
        ("Show S01E05-720p", false),
        ("Show S01E05-1080i", false),
        ("Show S01E05-1080P", false),
        ("Show S01E359-360", true),
        ("Show S01E05-720", true),
        ("Show S01E05-2160p HEVC", false),
        ("Show S01E05\u{2013}1080p", false),
        ("Show S01E05-12a", false),
        ("Show S01E01\u{2013}", false),
        ("", false),
        ("S", false),
    ] {
        assert_eq!(has_episode_range(title), range, "{title}");
    }
}

#[test]
fn titles_lose_only_trailing_technical_tags() {
    for (clean, normalized) in [
        ("Fake Film [1080p] Dual Áudio", "fake film"),
        ("Fake Film - 4K HDR", "fake film"),
        ("Fake Film H.265", "fake film"),
        (
            "Fake Film (Director's Cut) [UHD]",
            "fake film director s cut",
        ),
        ("HD Stories", "hd stories"),
        ("Dual", "dual"),
        ("Fake Film (2001) x264", "fake film"),
        ("Fake Film L", "fake film"),
    ] {
        assert_eq!(normalize_title(clean), normalized, "{clean}");
    }
}

#[test]
fn every_rejection_names_an_entry_code() {
    for rejection in EntryRejection::ALL {
        assert!(refusal::ENTRY_REJECTIONS.contains(&rejection.code()));
    }
    assert_eq!(EntryRejection::ALL.len(), refusal::ENTRY_REJECTIONS.len());
}
