//! Title cleanup and classification rule tables.

use super::support::parse;
use crate::classify::GROUP_RULES;
use crate::title::parse_title;
use crate::{ClassificationReason, ContentKind, M3uEntry, SegmentedFormat, TitleInfo};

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
        // The year only counts at the end of the title (or before technical
        // tags): inside the name it is part of the name.
        title_case("Route (2001) North", "Route (2001) North", None, None, None),
        title_case(
            "Fake Film (2001) 1080p HD",
            "Fake Film 1080p HD",
            Some(2001),
            None,
            None,
        ),
        title_case(
            "Fake Show (2001) S01E02",
            "Fake Show",
            Some(2001),
            Some(1),
            Some(2),
        ),
        // A marker needs a boundary on both sides, Unicode letters included.
        title_case("CaféS01E02", "CaféS01E02", None, None, None),
        title_case("S01E02é", "S01E02é", None, None, None),
        // `NxNNN` with a video height is a size, not an episode.
        title_case("Video 8x480", "Video 8x480", None, None, None),
        title_case("Fake Show 2x480", "Fake Show 2x480", None, None, None),
        title_case("Fake Show 2x481", "Fake Show", None, Some(2), Some(481)),
        // Marks and punctuation after the year do not hide it, but text does.
        title_case("Filme (2023) [4K]", "Filme [4K]", Some(2023), None, None),
        title_case("Filme (2023) [L]", "Filme [L]", Some(2023), None, None),
        title_case(
            "Filme (2023) - 1080p",
            "Filme - 1080p",
            Some(2023),
            None,
            None,
        ),
        title_case(
            "Filme (2023) - Dublado",
            "Filme - Dublado",
            Some(2023),
            None,
            None,
        ),
        title_case(
            "Filme (2023) Dual Áudio",
            "Filme Dual Áudio",
            Some(2023),
            None,
            None,
        ),
        title_case(
            "Filme [2023] (Nacional)",
            "Filme (Nacional)",
            Some(2023),
            None,
            None,
        ),
        title_case(
            "Filme (2023) Dual-Audio [Leg]",
            "Filme Dual-Audio [Leg]",
            Some(2023),
            None,
            None,
        ),
        title_case(
            "Fake Show (2023) S01E02 [4K]",
            "Fake Show [4K]",
            Some(2023),
            Some(1),
            Some(2),
        ),
        // Hyphenated season/episode markers keep the year before them.
        title_case(
            "Nome (2017) - T1 - E1",
            "Nome",
            Some(2017),
            Some(1),
            Some(1),
        ),
        title_case("Nome S01 - E01", "Nome", None, Some(1), Some(1)),
        title_case(
            "Nome (2017) - S02-E05",
            "Nome",
            Some(2017),
            Some(2),
            Some(5),
        ),
        title_case(
            "Nome (2017) - T1 – E03",
            "Nome",
            Some(2017),
            Some(1),
            Some(3),
        ),
        title_case(
            "Filme (2023) - A Volta",
            "Filme (2023) - A Volta",
            None,
            None,
            None,
        ),
        title_case(
            "Filme (2023) L Word",
            "Filme (2023) L Word",
            None,
            None,
            None,
        ),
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
            name: "hyphenated title marker with tolerated extinf comma",
            extinf: "#EXTINF:-1,tvg-name=\"Nome (2017) - T1 - E1\" group-title=\"Nome (2017)\", Nome (2017) - T1 - E1",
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
        // A movie or episode group beats the extension: `.ts` alone is the
        // weakest evidence, and providers do serve films as `.ts`.
        ClassCase {
            name: "movie group beats a transport stream",
            extinf: "#EXTINF:-1 group-title=\"Movies HD\",Fake",
            extra: "",
            url: "https://example.invalid/v/1.ts",
            kind: K::Movie,
            reason: R::GroupKeyword,
        },
        ClassCase {
            name: "live group beats a movie container",
            extinf: "#EXTINF:-1 group-title=\"Live HD\",Fake",
            extra: "",
            url: "https://example.invalid/v/1.mkv",
            kind: K::Live,
            reason: R::GroupKeyword,
        },
        ClassCase {
            name: "live group beats the episode marker",
            extinf: "#EXTINF:-1 group-title=\"Canais | HD\",Canal Fake S01E02",
            extra: "",
            url: "https://example.invalid/v/1.ts",
            kind: K::Live,
            reason: R::GroupKeyword,
        },
        ClassCase {
            name: "live shows is live, not an episode",
            extinf: "#EXTINF:-1 group-title=\"Live Shows\",Fake",
            extra: "",
            url: "https://example.invalid/v/1.mkv",
            kind: K::Live,
            reason: R::GroupKeyword,
        },
        ClassCase {
            name: "channels beat movies",
            extinf: "#EXTINF:-1 group-title=\"Channels | Movies\",Fake",
            extra: "",
            url: "https://example.invalid/v/1.mkv",
            kind: K::Live,
            reason: R::GroupKeyword,
        },
        ClassCase {
            name: "24/7 beats movies",
            extinf: "#EXTINF:-1 group-title=\"24/7 Movies\",Fake",
            extra: "",
            url: "https://example.invalid/v/1.mkv",
            kind: K::Live,
            reason: R::GroupKeyword,
        },
        ClassCase {
            name: "serie a is a league, not episodes",
            extinf: "#EXTINF:-1 group-title=\"Serie A\",Fake",
            extra: "",
            url: "https://example.invalid/v/1",
            kind: K::Unknown,
            reason: R::NoEvidence,
        },
        ClassCase {
            name: "talk show is not episodes",
            extinf: "#EXTINF:-1 group-title=\"Talk Show\",Fake",
            extra: "",
            url: "https://example.invalid/v/1",
            kind: K::Unknown,
            reason: R::NoEvidence,
        },
        ClassCase {
            name: "plural series are episodes",
            extinf: "#EXTINF:-1 group-title=\"Series HD\",Fake",
            extra: "",
            url: "https://example.invalid/v/1",
            kind: K::Episode,
            reason: R::GroupKeyword,
        },
        // The unprefixed `/<user>/<pass>/<id>` form is only a guess from the
        // path shape: an explicit group or a title marker outranks it.
        ClassCase {
            name: "movie group beats the unprefixed path",
            extinf: "#EXTINF:-1 group-title=\"Filmes\",Fake",
            extra: "",
            url: "https://example.invalid/vod/2021/123.ts",
            kind: K::Movie,
            reason: R::GroupKeyword,
        },
        ClassCase {
            name: "episode group beats the unprefixed path",
            extinf: "#EXTINF:-1 group-title=\"Series\",Fake",
            extra: "",
            url: "https://example.invalid/u/p/123",
            kind: K::Episode,
            reason: R::GroupKeyword,
        },
        ClassCase {
            name: "title marker beats the unprefixed path",
            extinf: "#EXTINF:-1,Fake Show S01E02",
            extra: "",
            url: "https://example.invalid/u/p/123",
            kind: K::Episode,
            reason: R::TitleEpisodeMarker,
        },
        ClassCase {
            name: "explicit path beats a movie group on a transport stream",
            extinf: "#EXTINF:-1 group-title=\"Filmes\",Fake",
            extra: "",
            url: "https://example.invalid/live/u/p/123.ts",
            kind: K::Live,
            reason: R::UrlPathFormat,
        },
        ClassCase {
            name: "unprefixed path with ts is live",
            extinf: "#EXTINF:-1,Fake",
            extra: "",
            url: "https://example.invalid/u/p/1.ts",
            kind: K::Live,
            reason: R::UrlPathFormat,
        },
        ClassCase {
            name: "unprefixed three segments with a film extension is a plain path",
            extinf: "#EXTINF:-1,Fake",
            extra: "",
            url: "https://example.invalid/vod/2021/123.mp4",
            kind: K::Movie,
            reason: R::ContainerExtension,
        },
        ClassCase {
            name: "unprefixed three segments with hls is a plain path",
            extinf: "#EXTINF:-1,Fake",
            extra: "",
            url: "https://example.invalid/u/p/1.m3u8",
            kind: K::Unknown,
            reason: R::NoEvidence,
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
fn classification_codes_are_literal_and_stable() {
    // Released codes are API: this table is the contract. A new variant adds
    // a row; no row is ever edited.
    let reasons = [
        (
            ClassificationReason::UrlPathFormat,
            "M3U_CLASS_URL_PATH_FORMAT",
        ),
        (
            ClassificationReason::TitleEpisodeMarker,
            "M3U_CLASS_TITLE_EPISODE_MARKER",
        ),
        (
            ClassificationReason::GroupKeyword,
            "M3U_CLASS_GROUP_KEYWORD",
        ),
        (
            ClassificationReason::ContainerExtension,
            "M3U_CLASS_CONTAINER_EXTENSION",
        ),
        (ClassificationReason::NoEvidence, "M3U_CLASS_NO_EVIDENCE"),
    ];
    assert_eq!(reasons.len(), ClassificationReason::ALL.len());
    for (position, reason) in ClassificationReason::ALL.iter().enumerate() {
        assert_eq!(reasons[position], (*reason, reason.as_code()));
    }
    let kinds = [
        (ContentKind::Live, "M3U_KIND_LIVE"),
        (ContentKind::Movie, "M3U_KIND_MOVIE"),
        (ContentKind::Episode, "M3U_KIND_EPISODE"),
        (ContentKind::Unknown, "M3U_KIND_UNKNOWN"),
    ];
    for (kind, code) in kinds {
        assert_eq!(kind.as_code(), code);
    }
}

#[test]
fn group_rules_are_lowercase_unique_and_live_comes_first() {
    let mut seen = std::collections::HashSet::new();
    for (phrase, _) in GROUP_RULES {
        assert!(!phrase.is_empty());
        for word in *phrase {
            assert_eq!(*word, word.to_lowercase(), "group word {word:?}");
            assert!(
                word.chars().all(char::is_alphanumeric),
                "{word:?} must survive the word split"
            );
        }
        assert!(seen.insert(*phrase), "duplicate phrase {phrase:?}");
    }
    // Live evidence wins over every other row because it is listed first.
    let first_other = GROUP_RULES
        .iter()
        .position(|(_, kind)| *kind != ContentKind::Live)
        .expect("a non-live row");
    assert!(
        GROUP_RULES[first_other..]
            .iter()
            .all(|(_, kind)| *kind != ContentKind::Live),
        "a live row after a non-live one"
    );
    // The loose singular words are not rules: they match league and talk
    // show names.
    for loose in ["serie", "show", "shows"] {
        assert!(
            !GROUP_RULES.iter().any(|(phrase, _)| *phrase == [loose]),
            "{loose}"
        );
    }
}
