//! URL facts, redaction and credential safety.

use super::support::parse;
use crate::{M3uEntry, RejectReason, SecretUrl, SegmentedFormat, UrlFacts, UrlFormat, XtreamKind};

/// The synthetic account from the spec, plus one that cannot collide with
/// other words in the output.
const ACCOUNTS: [(&str, &str); 2] = [("user", "pass"), ("u5er7731", "p4ss9042")];

fn single_entry(url: &str) -> M3uEntry {
    let parsed = parse(format!("#EXTINF:-1,Fake Title\n{url}\n").as_bytes());
    let entries = parsed.entries();
    assert_eq!(entries.len(), 1, "{url}: {:?}", parsed.items);
    entries[0].clone()
}

#[test]
fn debug_and_display_never_contain_the_account() {
    for (user, pass) in ACCOUNTS {
        let urls = [
            // user:password@host
            format!("https://{user}:{pass}@example.invalid:8443/stream/1.ts"),
            // query parameters
            format!("https://example.invalid/get.php?username={user}&password={pass}&type=m3u"),
            format!("https://example.invalid/stream.ts?token={pass}"),
            // path segments, prefixed and unprefixed
            format!("https://example.invalid/live/{user}/{pass}/123.ts"),
            format!("https://example.invalid/movie/{user}/{pass}/123.mkv"),
            format!("https://example.invalid/series/{user}/{pass}/123.mp4"),
            format!("https://example.invalid/{user}/{pass}/123"),
        ];
        for url in urls {
            let parsed = parse(format!("#EXTINF:-1,Fake Title\n{url}\n").as_bytes());
            let entries = parsed.entries();
            assert_eq!(entries.len(), 1, "{url}");
            let entry = entries[0];
            assert_eq!(entry.url.expose_raw(), url, "the raw URL stays reachable");
            let outputs = [
                format!("{entry:?}"),
                format!("{:?}", parsed.items),
                format!("{:#?}", entry),
                format!("{:?}", entry.url),
                format!("{}", entry.url),
                entry.url.redacted(),
                format!("{:?}", entry.url_facts),
            ];
            for output in outputs {
                assert!(
                    !output.contains(user),
                    "{user:?} leaked from {url}: {output}"
                );
                assert!(
                    !output.contains(pass),
                    "{pass:?} leaked from {url}: {output}"
                );
            }
            assert!(entry.url_facts.has_credentials, "{url}");
        }
    }
}

#[test]
fn credentials_in_other_url_fields_are_not_printed_either() {
    for (user, pass) in ACCOUNTS {
        let input = format!(
            "#EXTM3U url-tvg=\"https://example.invalid/xmltv.php?username={user}&password={pass}\"\n\
             #EXTINF:-1 tvg-logo=\"https://{user}:{pass}@example.invalid/logo.png\" tvg-note=\"{pass}\",Fake Title\n\
             #EXTVLCOPT:http-referrer=https://{user}:{pass}@example.invalid/ref\n\
             https://example.invalid/stream.ts\n"
        );
        let parsed = parse(input.as_bytes());
        let debug = format!("{:?}", parsed.items);
        assert!(!debug.contains(user), "{user:?} leaked: {debug}");
        assert!(!debug.contains(pass), "{pass:?} leaked: {debug}");
        let entry = parsed.entries()[0];
        assert_eq!(
            entry
                .request_hints
                .referrer
                .as_ref()
                .map(SecretUrl::expose_raw),
            Some(format!("https://{user}:{pass}@example.invalid/ref").as_str())
        );
    }
}

#[test]
fn redaction_table() {
    let cases = [
        (
            "https://user:pass@example.invalid/a.ts",
            "https://***@example.invalid/***.ts",
        ),
        (
            "http://example.invalid:8080/live/user/pass/12.ts",
            "http://example.invalid:8080/live/***/***/12.ts",
        ),
        (
            "http://example.invalid/movie/user/pass/12.MKV",
            "http://example.invalid/movie/***/***/12.mkv",
        ),
        (
            "http://example.invalid/series/user/pass/12.mp4",
            "http://example.invalid/series/***/***/12.mp4",
        ),
        (
            "http://example.invalid/user/pass/12",
            "http://example.invalid/***/***/12",
        ),
        (
            "http://example.invalid/get.php?username=user&password=pass&type=m3u",
            "http://example.invalid/***.php?redacted=***&redacted=***&type=***",
        ),
        (
            "http://example.invalid/a.ts?a&b=1&token=x",
            "http://example.invalid/***.ts?***&b=***&redacted=***",
        ),
        (
            "http://example.invalid/a?k%20e=1",
            "http://example.invalid/***?***=***",
        ),
        (
            "HTTP://Example.Invalid/x.m3u8#frag",
            "http://example.invalid/***.m3u8",
        ),
        ("http://[::1]:8080/a.ts", "http://[::1]:8080/***.ts"),
        (
            "rtsp://user:pass@example.invalid/s",
            "rtsp://***@example.invalid/***",
        ),
        ("http://example.invalid", "http://example.invalid"),
        ("http://example.invalid/", "http://example.invalid/"),
        ("not a url", "<unparseable url redacted>"),
        ("/relative/path.ts", "<unparseable url redacted>"),
        ("http:///x", "<unparseable url redacted>"),
        (
            "http://example.invalid:99999/x",
            "<unparseable url redacted>",
        ),
    ];
    for (raw, expected) in cases {
        assert_eq!(SecretUrl::new(raw).redacted(), expected, "{raw}");
        assert_eq!(format!("{}", SecretUrl::new(raw)), expected, "{raw}");
        assert_eq!(
            format!("{:?}", SecretUrl::new(raw)),
            format!("SecretUrl({expected})"),
            "{raw}"
        );
    }
}

struct FactsCase {
    raw: &'static str,
    scheme: &'static str,
    accepted: bool,
    host: &'static str,
    port: Option<u16>,
    format: UrlFormat,
    extension: Option<&'static str>,
    segmented: Option<SegmentedFormat>,
    has_credentials: bool,
}

#[test]
fn facts_table() {
    let cases = [
        FactsCase {
            raw: "https://example.invalid/live/user/pass/7.m3u8",
            scheme: "https",
            accepted: true,
            host: "example.invalid",
            port: None,
            format: UrlFormat::XtreamPath {
                kind: XtreamKind::Live,
                stream_id: 7,
                extension: Some("m3u8".to_owned()),
            },
            extension: Some("m3u8"),
            segmented: Some(SegmentedFormat::Hls),
            has_credentials: true,
        },
        FactsCase {
            raw: "http://Example.Invalid:81/stream.mpd",
            scheme: "http",
            accepted: true,
            host: "example.invalid",
            port: Some(81),
            format: UrlFormat::Opaque,
            extension: Some("mpd"),
            segmented: Some(SegmentedFormat::Dash),
            has_credentials: false,
        },
        FactsCase {
            raw: "ftp://example.invalid/file.mkv",
            scheme: "ftp",
            accepted: false,
            host: "example.invalid",
            port: None,
            format: UrlFormat::Opaque,
            extension: Some("mkv"),
            segmented: None,
            has_credentials: false,
        },
        FactsCase {
            raw: "https://example.invalid/series/u/p/9",
            scheme: "https",
            accepted: true,
            host: "example.invalid",
            port: None,
            format: UrlFormat::XtreamPath {
                kind: XtreamKind::Series,
                stream_id: 9,
                extension: None,
            },
            extension: None,
            segmented: None,
            has_credentials: true,
        },
        FactsCase {
            raw: "https://example.invalid/movie/u/p/42.MP4?x=1",
            scheme: "https",
            accepted: true,
            host: "example.invalid",
            port: None,
            format: UrlFormat::XtreamPath {
                kind: XtreamKind::Movie,
                stream_id: 42,
                extension: Some("mp4".to_owned()),
            },
            extension: Some("mp4"),
            segmented: None,
            has_credentials: true,
        },
        FactsCase {
            raw: "https://example.invalid/u/p/5.ts",
            scheme: "https",
            accepted: true,
            host: "example.invalid",
            port: None,
            format: UrlFormat::XtreamPath {
                kind: XtreamKind::Live,
                stream_id: 5,
                extension: Some("ts".to_owned()),
            },
            extension: Some("ts"),
            segmented: None,
            has_credentials: true,
        },
        FactsCase {
            raw: "https://example.invalid/a/b/c/d.mkv",
            scheme: "https",
            accepted: true,
            host: "example.invalid",
            port: None,
            format: UrlFormat::Opaque,
            extension: Some("mkv"),
            segmented: None,
            has_credentials: false,
        },
        FactsCase {
            raw: "https://example.invalid/movie/u/p/notnumeric.mkv",
            scheme: "https",
            accepted: true,
            host: "example.invalid",
            port: None,
            format: UrlFormat::Opaque,
            extension: Some("mkv"),
            segmented: None,
            has_credentials: false,
        },
        FactsCase {
            raw: "https://example.invalid/x.verylongextension",
            scheme: "https",
            accepted: true,
            host: "example.invalid",
            port: None,
            format: UrlFormat::Opaque,
            extension: None,
            segmented: None,
            has_credentials: false,
        },
        FactsCase {
            raw: "https://example.invalid/stream?token=abc",
            scheme: "https",
            accepted: true,
            host: "example.invalid",
            port: None,
            format: UrlFormat::Opaque,
            extension: None,
            segmented: None,
            has_credentials: true,
        },
        FactsCase {
            raw: "https://user:pass@[::1]:9/a.ts",
            scheme: "https",
            accepted: true,
            host: "[::1]",
            port: Some(9),
            format: UrlFormat::Opaque,
            extension: Some("ts"),
            segmented: None,
            has_credentials: true,
        },
    ];
    for case in cases {
        let facts = SecretUrl::new(case.raw)
            .facts()
            .unwrap_or_else(|| panic!("{} should parse", case.raw));
        let expected = UrlFacts {
            scheme: case.scheme.to_owned(),
            scheme_accepted: case.accepted,
            host: case.host.to_owned(),
            port: case.port,
            has_credentials: case.has_credentials,
            format: case.format,
            extension: case.extension.map(str::to_owned),
            segmented: case.segmented,
        };
        assert_eq!(facts, expected, "{}", case.raw);
    }
}

#[test]
fn text_that_is_not_an_absolute_url_has_no_facts() {
    for raw in [
        "",
        "not a url",
        "/relative/path.ts",
        "segment1.ts",
        "http:///x",
        "http://:80/x",
        "http://example.invalid:99999/x",
        "http://example.invalid:abc/x",
        "http://[::1/x",
        "1http://example.invalid/x",
        "http://a:b:c/x",
    ] {
        assert!(SecretUrl::new(raw).facts().is_none(), "{raw:?}");
    }
}

#[test]
fn entries_carry_facts_and_segmented_marker() {
    let entry = single_entry("https://example.invalid/movie/user/pass/123.mkv");
    assert!(matches!(
        entry.url_facts.format,
        UrlFormat::XtreamPath {
            kind: XtreamKind::Movie,
            stream_id: 123,
            ..
        }
    ));
    assert_eq!(entry.url_facts.extension.as_deref(), Some("mkv"));
    assert_eq!(entry.url_facts.segmented, None);

    let entry = single_entry("https://example.invalid/channel/1.m3u8");
    assert_eq!(entry.url_facts.segmented, Some(SegmentedFormat::Hls));
    let entry = single_entry("https://example.invalid/channel/1.mpd");
    assert_eq!(entry.url_facts.segmented, Some(SegmentedFormat::Dash));
    // Upper-case scheme is accepted.
    assert!(
        single_entry("HTTP://example.invalid/a.ts")
            .url_facts
            .scheme_accepted
    );
}

#[test]
fn unsupported_schemes_and_invalid_urls_are_rejected() {
    let cases = [
        (
            "ftp://example.invalid/a.ts",
            RejectReason::UrlSchemeUnsupported,
        ),
        (
            "rtsp://example.invalid/a",
            RejectReason::UrlSchemeUnsupported,
        ),
        ("udp://@239.0.0.1:1234", RejectReason::UrlSchemeUnsupported),
        ("file:///tmp/a.ts", RejectReason::UrlInvalid),
        ("segment1.ts", RejectReason::UrlInvalid),
        ("http://example.invalid:99999/x", RejectReason::UrlInvalid),
        ("http://", RejectReason::UrlInvalid),
    ];
    for (url, reason) in cases {
        let parsed = parse(format!("#EXTINF:-1,A\n{url}\n").as_bytes());
        assert!(parsed.entries().is_empty(), "{url}");
        let rejections = parsed.rejections();
        assert_eq!(rejections.len(), 1, "{url}");
        assert_eq!(rejections[0].reason, reason, "{url}");
        assert_eq!(rejections[0].line, 1, "{url}");
        assert_eq!(parsed.stats.lines_rejected, 2, "{url}");
        assert_eq!(parsed.stats.rejected(reason), 1, "{url}");

        // A bare URL (no `#EXTINF`) is judged the same way.
        let parsed = parse(format!("{url}\n").as_bytes());
        assert_eq!(parsed.rejections()[0].reason, reason, "{url}");
    }
}

#[test]
fn rejection_does_not_leak_into_the_next_entry() {
    let parsed = parse(
        b"#EXTINF:-1,A\nftp://example.invalid/a\n#EXTINF:-1,B\nhttps://example.invalid/b.ts\n",
    );
    let entries = parsed.entries();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].title, "B");
    assert_eq!(entries[0].line, 3);
}
