//! Title cleanup and classification rule tables.

use super::support::parse;
use crate::{ClassificationReason, ContentKind, M3uEntry, SegmentedFormat, TitleInfo, parse_title};

struct TitleCase {
    title: &'static str,
    clean: &'static str,
    year: Option<u16>,
    season: Option<u16>,
    episode: Option<u16>,
}

fn title_case(
    title: &'static str,
    clean: &'static str,
    year: Option<u16>,
    season: Option<u16>,
    episode: Option<u16>,
) -> TitleCase {
    TitleCase {
        title,
        clean,
        year,
        season,
        episode,
    }
}

#[test]
fn title_table() {
    let cases = [
        title_case("Fake Film (2001)", "Fake Film", Some(2001), None, None),
        title_case(
            "Fake Film [1999] 1080p",
            "Fake Film 1080p",
            Some(1999),
            None,
            None,
        ),
        title_case("Fake Show S01E02", "Fake Show", None, Some(1), Some(2)),
        title_case(
            "Fake Show S01 E02 - Pilot",
            "Fake Show - Pilot",
            None,
            Some(1),
            Some(2),
        ),
        title_case("Fake Show 1x02", "Fake Show", None, Some(1), Some(2)),
        title_case("Fake Show 10x12", "Fake Show", None, Some(10), Some(12)),
        title_case(
            "Fake Show T03E10 (2010)",
            "Fake Show",
            Some(2010),
            Some(3),
            Some(10),
        ),
        title_case("fake show s2e5", "fake show", None, Some(2), Some(5)),
        title_case("Fake Show S01E02E03", "Fake Show", None, Some(1), Some(2)),
        title_case("S1E1", "", None, Some(1), Some(1)),
        title_case(
            "Fake Show 1920x1080",
            "Fake Show 1920x1080",
            None,
            None,
            None,
        ),
        title_case(
            "Fake Show 720x480 (2001)",
            "Fake Show 720x480",
            Some(2001),
            None,
            None,
        ),
        title_case(
            "Blade Fake 2049 (2017)",
            "Blade Fake 2049",
            Some(2017),
            None,
            None,
        ),
        title_case("Old (1800)", "Old (1800)", None, None, None),
        title_case("Film (20011)", "Film (20011)", None, None, None),
        title_case("Film (2001] x", "Film (2001] x", None, None, None),
        title_case("Film (1990) (2005)", "Film (1990)", Some(2005), None, None),
        title_case("SeaS01E01", "SeaS01E01", None, None, None),
        title_case("Fake S0001E02", "Fake S0001E02", None, None, None),
        title_case("Fake S01", "Fake S01", None, None, None),
        title_case("Café   Fake\t Title", "Café Fake Title", None, None, None),
        title_case(" - Fake - ", "Fake", None, None, None),
        title_case("Fake: S02E03", "Fake", None, Some(2), Some(3)),
        title_case("", "", None, None, None),
    ];
    for case in cases {
        let info = parse_title(case.title);
        assert_eq!(
            info,
            TitleInfo {
                clean: case.clean.to_owned(),
                year: case.year,
                season: case.season,
                episode: case.episode,
            },
            "{:?}",
            case.title
        );
        assert_eq!(
            info.has_episode_marker(),
            case.season.is_some(),
            "{:?}",
            case.title
        );
    }
}

fn entry_of(extinf: &str, extra: &str, url: &str) -> M3uEntry {
    let parsed = parse(format!("{extinf}\n{extra}{url}\n").as_bytes());
    let entries = parsed.entries();
    assert_eq!(entries.len(), 1, "{extinf} {url}: {:?}", parsed.items);
    entries[0].clone()
}

struct ClassCase {
    name: &'static str,
    extinf: &'static str,
    extra: &'static str,
    url: &'static str,
    kind: ContentKind,
    reason: ClassificationReason,
}

#[test]
fn classification_table() {
    use ClassificationReason as R;
    use ContentKind as K;
    let cases = [
        ClassCase {
            name: "movie path",
            extinf: "#EXTINF:-1,Fake",
            extra: "",
            url: "https://example.invalid/movie/u/p/1.mkv",
            kind: K::Movie,
            reason: R::UrlPathFormat,
        },
        ClassCase {
            name: "series path",
            extinf: "#EXTINF:-1,Fake",
            extra: "",
            url: "https://example.invalid/series/u/p/1.mkv",
            kind: K::Episode,
            reason: R::UrlPathFormat,
        },
        ClassCase {
            name: "live path",
            extinf: "#EXTINF:-1,Fake",
            extra: "",
            url: "https://example.invalid/live/u/p/1.ts",
            kind: K::Live,
            reason: R::UrlPathFormat,
        },
        ClassCase {
            name: "unprefixed path counts as live",
            extinf: "#EXTINF:-1,Fake",
            extra: "",
            url: "https://example.invalid/u/p/1",
            kind: K::Live,
            reason: R::UrlPathFormat,
        },
        ClassCase {
            name: "path beats title marker and group",
            extinf: "#EXTINF:-1 group-title=\"Series\",Fake S01E02",
            extra: "",
            url: "https://example.invalid/movie/u/p/1.mkv",
            kind: K::Movie,
            reason: R::UrlPathFormat,
        },
        ClassCase {
            name: "title marker on an opaque url",
            extinf: "#EXTINF:-1,Fake Show S01E02",
            extra: "",
            url: "https://example.invalid/v/1.mkv",
            kind: K::Episode,
            reason: R::TitleEpisodeMarker,
        },
        ClassCase {
            name: "title marker beats group",
            extinf: "#EXTINF:-1 group-title=\"Movies\",Fake 2x05",
            extra: "",
            url: "https://example.invalid/v/1.mkv",
            kind: K::Episode,
            reason: R::TitleEpisodeMarker,
        },
        ClassCase {
            name: "group beats extension",
            extinf: "#EXTINF:-1 group-title=\"Movies HD\",Fake",
            extra: "",
            url: "https://example.invalid/v/1.ts",
            kind: K::Movie,
            reason: R::GroupKeyword,
        },
        ClassCase {
            name: "accented group, upper case",
            extinf: "#EXTINF:-1 group-title=\"SÉRIES | Fake\",Fake",
            extra: "",
            url: "https://example.invalid/v/1.mkv",
            kind: K::Episode,
            reason: R::GroupKeyword,
        },
        ClassCase {
            name: "live group",
            extinf: "#EXTINF:-1 group-title=\"Canais | HD\",Fake",
            extra: "",
            url: "https://example.invalid/v/1.mkv",
            kind: K::Live,
            reason: R::GroupKeyword,
        },
        ClassCase {
            name: "tv shows group",
            extinf: "#EXTINF:-1 group-title=\"TV Shows\",Fake",
            extra: "",
            url: "https://example.invalid/v/1.mkv",
            kind: K::Episode,
            reason: R::GroupKeyword,
        },
        ClassCase {
            name: "extgrp as group",
            extinf: "#EXTINF:-1,Fake",
            extra: "#EXTGRP:Filmes\n",
            url: "https://example.invalid/v/1",
            kind: K::Movie,
            reason: R::GroupKeyword,
        },
        ClassCase {
            name: "group words match whole words only",
            extinf: "#EXTINF:-1 group-title=\"Filmography\",Fake",
            extra: "",
            url: "https://example.invalid/v/1",
            kind: K::Unknown,
            reason: R::NoEvidence,
        },
        ClassCase {
            name: "movie container",
            extinf: "#EXTINF:-1,Fake",
            extra: "",
            url: "https://example.invalid/v/1.MKV",
            kind: K::Movie,
            reason: R::ContainerExtension,
        },
        ClassCase {
            name: "transport stream",
            extinf: "#EXTINF:-1,Fake",
            extra: "",
            url: "https://example.invalid/v/1.ts",
            kind: K::Live,
            reason: R::ContainerExtension,
        },
        ClassCase {
            name: "hls says nothing about content",
            extinf: "#EXTINF:-1,Fake",
            extra: "",
            url: "https://example.invalid/v/1.m3u8",
            kind: K::Unknown,
            reason: R::NoEvidence,
        },
        ClassCase {
            name: "dash says nothing about content",
            extinf: "#EXTINF:-1,Fake",
            extra: "",
            url: "https://example.invalid/v/1.mpd",
            kind: K::Unknown,
            reason: R::NoEvidence,
        },
        ClassCase {
            name: "no evidence",
            extinf: "#EXTINF:-1,Fake",
            extra: "",
            url: "https://example.invalid/v/1",
            kind: K::Unknown,
            reason: R::NoEvidence,
        },
    ];
    for case in cases {
        let entry = entry_of(case.extinf, case.extra, case.url);
        assert_eq!(entry.classification.kind, case.kind, "{}", case.name);
        assert_eq!(entry.classification.reason, case.reason, "{}", case.name);
    }
}

#[test]
fn bare_url_is_classified_from_the_url_alone() {
    let parsed = parse(b"https://example.invalid/movie/u/p/9.mp4\n");
    let entry = parsed.entries()[0];
    assert!(!entry.has_extinf);
    assert_eq!(entry.classification.kind, ContentKind::Movie);
    assert_eq!(entry.title_info.clean, "");
}

#[test]
fn entries_expose_original_and_clean_title() {
    let entry = entry_of(
        "#EXTINF:-1,  Fake Show S02E03 (2015)  ",
        "",
        "https://example.invalid/v/1.mkv",
    );
    assert_eq!(entry.title, "Fake Show S02E03 (2015)");
    assert_eq!(entry.title_info.clean, "Fake Show");
    assert_eq!(entry.title_info.year, Some(2015));
    assert_eq!(entry.title_info.season, Some(2));
    assert_eq!(entry.title_info.episode, Some(3));
}

#[test]
fn segmented_streaming_is_marked() {
    let hls = entry_of("#EXTINF:-1,A", "", "https://example.invalid/c/1.m3u8");
    assert!(hls.is_segmented_streaming());
    assert_eq!(hls.url_facts.segmented, Some(SegmentedFormat::Hls));
    let dash = entry_of("#EXTINF:-1,A", "", "https://example.invalid/c/1.mpd");
    assert!(dash.is_segmented_streaming());
    let plain = entry_of("#EXTINF:-1,A", "", "https://example.invalid/c/1.mkv");
    assert!(!plain.is_segmented_streaming());
}

#[test]
fn classification_reason_codes_are_distinct_screaming_snake() {
    let mut seen = std::collections::HashSet::new();
    for reason in ClassificationReason::ALL {
        let code = reason.as_code();
        assert!(code.starts_with("M3U_CLASS_"), "{code}");
        assert!(
            code.bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_'),
            "{code}"
        );
        assert!(seen.insert(code), "duplicate code {code}");
    }
}

#[test]
fn rule_tables_are_lowercase_and_do_not_overlap() {
    for (word, _) in crate::GROUP_WORDS {
        assert_eq!(*word, word.to_lowercase(), "group word {word:?}");
    }
    for extension in crate::MOVIE_EXTENSIONS.iter().chain(crate::LIVE_EXTENSIONS) {
        assert_eq!(*extension, extension.to_ascii_lowercase());
        let in_movies = crate::MOVIE_EXTENSIONS.contains(extension);
        let in_live = crate::LIVE_EXTENSIONS.contains(extension);
        assert!(in_movies != in_live, "{extension} is in both tables");
    }
}
