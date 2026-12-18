//! URL facts, redaction and credential safety.

use super::support::parse;
use crate::{
    ClassificationReason, ContentKind, M3uEntry, MediaExtension, RejectReason, SecretUrl,
    SegmentedFormat, UrlFacts, UrlFormat, XtreamKind,
};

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
                format!("{entry:#?}"),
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
    // One rule for every URL: `scheme://host[:port]/…`, nothing else.
    let cases = [
        (
            "https://user:pass@example.invalid/a.ts",
            "https://example.invalid/…",
        ),
        (
            "http://example.invalid:8080/live/user/pass/12.ts",
            "http://example.invalid:8080/…",
        ),
        (
            "http://example.invalid/movie/user/pass/12.MKV",
            "http://example.invalid/…",
        ),
        (
            "http://example.invalid/series/user/pass/12.mp4",
            "http://example.invalid/…",
        ),
        (
            "http://example.invalid/user/pass/12",
            "http://example.invalid/…",
        ),
        (
            "http://example.invalid/get.php?username=user&password=pass&type=m3u",
            "http://example.invalid/…",
        ),
        (
            "http://example.invalid/a.ts?a&b=1&token=x",
            "http://example.invalid/…",
        ),
        (
            "http://example.invalid/auth/user.pass",
            "http://example.invalid/…",
        ),
        (
            "http://example.invalid/a.ts?z42=1",
            "http://example.invalid/…",
        ),
        (
            "HTTP://Example.Invalid/x.m3u8#frag",
            "http://example.invalid/…",
        ),
        ("http://[::1]:8080/a.ts", "http://[::1]:8080/…"),
        (
            "rtsp://user:pass@example.invalid/s",
            "rtsp://example.invalid/…",
        ),
        ("http://example.invalid", "http://example.invalid/…"),
        ("http://example.invalid/", "http://example.invalid/…"),
        (
            "http://example.invalid.:81/x",
            "http://example.invalid.:81/…",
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

/// Text the strict parse refuses.
const INVALID_URLS: [&str; 15] = [
    "",
    "not a url",
    "/relative/path.ts",
    "segment1.ts",
    "http:///x",
    "http://:80/x",
    "http://example.invalid:99999/x",
    "http://example.invalid:abc/x",
    "http://example.invalid:/x",
    "http://[::1/x",
    "http://a:b:c/x",
    "1http://example.invalid/x",
    // The host is validated, not just split.
    "https://bad host.invalid/a.ts",
    "https://[bogus]/a.ts",
    "https://bad..invalid/a.ts",
];

#[test]
fn invalid_urls_print_a_fixed_marker_with_nothing_of_the_input() {
    for raw in INVALID_URLS {
        let url = SecretUrl::new(raw);
        assert_eq!(url.redacted(), "<unparseable url redacted>", "{raw:?}");
        assert_eq!(format!("{url}"), "<unparseable url redacted>", "{raw:?}");
        assert_eq!(
            format!("{url:?}"),
            "SecretUrl(<unparseable url redacted>)",
            "{raw:?}"
        );
    }
}

/// Every printing path of a URL with `user`/`pass` placed in each spot the
/// providers use, including the ones a path-masking scheme would miss.
#[test]
fn every_formatter_prints_only_scheme_host_and_port() {
    for (user, pass) in ACCOUNTS {
        for raw in [
            format!("https://{user}:{pass}@example.invalid:8443/a.ts"),
            format!("https://example.invalid:8443/auth/{user}.{pass}"),
            format!("https://example.invalid:8443/a.ts?{user}={pass}"),
            format!("https://example.invalid:8443/a.ts#{user}{pass}"),
            format!("https://example.invalid:8443/{user}/{pass}/1.ts"),
        ] {
            let url = SecretUrl::new(raw.clone());
            let expected = "https://example.invalid:8443/…";
            assert_eq!(url.redacted(), expected, "{raw}");
            assert_eq!(url.to_string(), expected, "{raw}");
            assert_eq!(
                format!("{url:?}"),
                format!("SecretUrl({expected})"),
                "{raw}"
            );
            assert_eq!(
                format!("{url:#?}"),
                format!("SecretUrl({expected})"),
                "{raw}"
            );
        }
    }
}

struct FactsCase {
    raw: &'static str,
    scheme: &'static str,
    accepted: bool,
    host: Option<&'static str>,
    port: Option<u16>,
    format: UrlFormat,
    extension: Option<MediaExtension>,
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
            host: Some("example.invalid"),
            port: None,
            format: UrlFormat::XtreamPath {
                kind: XtreamKind::Live,
                prefixed: true,
                stream_id: 7,
                extension: Some(MediaExtension::M3u8),
            },
            extension: Some(MediaExtension::M3u8),
            segmented: Some(SegmentedFormat::Hls),
            has_credentials: true,
        },
        FactsCase {
            raw: "http://Example.Invalid:81/stream.mpd",
            scheme: "http",
            accepted: true,
            host: Some("example.invalid"),
            port: Some(81),
            format: UrlFormat::Opaque,
            extension: Some(MediaExtension::Mpd),
            segmented: Some(SegmentedFormat::Dash),
            has_credentials: false,
        },
        FactsCase {
            raw: "ftp://example.invalid/file.mkv",
            scheme: "ftp",
            accepted: false,
            host: Some("example.invalid"),
            port: None,
            format: UrlFormat::Opaque,
            extension: Some(MediaExtension::Mkv),
            segmented: None,
            has_credentials: false,
        },
        FactsCase {
            raw: "https://example.invalid/series/u/p/9",
            scheme: "https",
            accepted: true,
            host: Some("example.invalid"),
            port: None,
            format: UrlFormat::XtreamPath {
                kind: XtreamKind::Series,
                prefixed: true,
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
            host: Some("example.invalid"),
            port: None,
            format: UrlFormat::XtreamPath {
                kind: XtreamKind::Movie,
                prefixed: true,
                stream_id: 42,
                extension: Some(MediaExtension::Mp4),
            },
            extension: Some(MediaExtension::Mp4),
            segmented: None,
            has_credentials: true,
        },
        FactsCase {
            raw: "https://example.invalid/u/p/5.ts",
            scheme: "https",
            accepted: true,
            host: Some("example.invalid"),
            port: None,
            format: UrlFormat::XtreamPath {
                kind: XtreamKind::Live,
                prefixed: false,
                stream_id: 5,
                extension: Some(MediaExtension::Ts),
            },
            extension: Some(MediaExtension::Ts),
            segmented: None,
            has_credentials: true,
        },
        FactsCase {
            raw: "https://example.invalid/a/b/c/d.mkv",
            scheme: "https",
            accepted: true,
            host: Some("example.invalid"),
            port: None,
            format: UrlFormat::Opaque,
            extension: Some(MediaExtension::Mkv),
            segmented: None,
            has_credentials: false,
        },
        FactsCase {
            raw: "https://example.invalid/movie/u/p/notnumeric.mkv",
            scheme: "https",
            accepted: true,
            host: Some("example.invalid"),
            port: None,
            format: UrlFormat::Opaque,
            extension: Some(MediaExtension::Mkv),
            segmented: None,
            has_credentials: false,
        },
        FactsCase {
            raw: "https://example.invalid/x.verylongextension",
            scheme: "https",
            accepted: true,
            host: Some("example.invalid"),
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
            host: Some("example.invalid"),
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
            host: Some("[::1]"),
            port: Some(9),
            format: UrlFormat::Opaque,
            extension: Some(MediaExtension::Ts),
            segmented: None,
            has_credentials: true,
        },
        // The unprefixed three-segment form is only live without an
        // extension or with `.ts`: this is a plain path.
        FactsCase {
            raw: "https://example.invalid/vod/2021/123.mp4",
            scheme: "https",
            accepted: true,
            host: Some("example.invalid"),
            port: None,
            format: UrlFormat::Opaque,
            extension: Some(MediaExtension::Mp4),
            segmented: None,
            has_credentials: false,
        },
        FactsCase {
            raw: "https://example.invalid/u/p/5.m3u8",
            scheme: "https",
            accepted: true,
            host: Some("example.invalid"),
            port: None,
            format: UrlFormat::Opaque,
            extension: Some(MediaExtension::M3u8),
            segmented: Some(SegmentedFormat::Hls),
            has_credentials: false,
        },
        // The extension is a recognized medium or nothing: a dotted name in
        // the path is never reported.
        FactsCase {
            raw: "https://example.invalid/auth/user.pass",
            scheme: "https",
            accepted: true,
            host: Some("example.invalid"),
            port: None,
            format: UrlFormat::Opaque,
            extension: None,
            segmented: None,
            has_credentials: false,
        },
        FactsCase {
            raw: "https://example.invalid/a.ts?z42=1",
            scheme: "https",
            accepted: true,
            host: Some("example.invalid"),
            port: None,
            format: UrlFormat::Opaque,
            extension: Some(MediaExtension::Ts),
            segmented: None,
            has_credentials: false,
        },
        FactsCase {
            raw: "https://example.invalid/movie/u/p/42.xyz",
            scheme: "https",
            accepted: true,
            host: Some("example.invalid"),
            port: None,
            format: UrlFormat::XtreamPath {
                kind: XtreamKind::Movie,
                prefixed: true,
                stream_id: 42,
                extension: None,
            },
            extension: None,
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
            host: case.host.map(str::to_owned),
            port: case.port,
            has_credentials: case.has_credentials,
            format: case.format,
            extension: case.extension,
            segmented: case.segmented,
        };
        assert_eq!(facts, expected, "{}", case.raw);
    }
}

#[test]
fn text_that_is_not_an_absolute_url_has_no_facts() {
    for raw in INVALID_URLS {
        assert!(SecretUrl::new(raw).facts().is_none(), "{raw:?}");
    }
}

/// Authorities that cannot be told apart from a credential: an `@` after the
/// computed end of the authority, or a backslash inside it.
const AMBIGUOUS_URLS: [&str; 9] = [
    "http://user:12#34@example.invalid/live/user/12#34/1.ts",
    "http://user:/pass@example.invalid/x",
    "https://example.invalid/live/user@mail.example/pass/1.ts",
    "https://example.invalid/i/canal@123/master.m3u8",
    "https://example.invalid/a.ts?mail=user@mail.example",
    r"http://h\@leaksecret",
    r"http://example.invalid\@leaksecret/a.ts",
    r"https://leaksecret\example.invalid/a.ts",
    r"http://user:pa\ss@example.invalid/a.ts",
];

#[test]
fn ambiguous_authority_is_accepted_but_has_no_host() {
    for raw in AMBIGUOUS_URLS {
        let url = SecretUrl::new(raw);
        let facts = url.facts().unwrap_or_else(|| panic!("{raw} has facts"));
        assert_eq!(facts.host, None, "{raw}");
        assert_eq!(facts.port, None, "{raw}");
        assert!(facts.has_credentials, "{raw}");
        assert!(facts.scheme_accepted, "{raw}");
        assert_eq!(url.redacted(), "<unparseable url redacted>", "{raw}");
        assert_eq!(url.to_string(), "<unparseable url redacted>", "{raw}");
        assert_eq!(
            format!("{url:?}"),
            "SecretUrl(<unparseable url redacted>)",
            "{raw}"
        );

        // The entry is accepted, not rejected, and its raw text is intact.
        let entry = single_entry(raw);
        assert_eq!(entry.url.expose_raw(), raw);
        assert_eq!(entry.url_facts.host, None, "{raw}");
        for output in [format!("{entry:?}"), format!("{entry:#?}")] {
            for word in ["leaksecret", "mail.example", "canal@123", "pa\\ss"] {
                assert!(!output.contains(word), "{word:?} leaked from {raw}");
            }
        }
    }
}

#[test]
fn ambiguous_authority_keeps_the_path_layout_for_classification() {
    let entry = single_entry("https://example.invalid/live/user@mail.example/pass/1.ts");
    assert!(matches!(
        entry.url_facts.format,
        UrlFormat::XtreamPath {
            kind: XtreamKind::Live,
            prefixed: true,
            stream_id: 1,
            extension: Some(MediaExtension::Ts),
        }
    ));
    assert_eq!(entry.classification.kind, ContentKind::Live);
    assert_eq!(
        entry.classification.reason,
        ClassificationReason::UrlPathFormat
    );

    let entry = single_entry("https://example.invalid/i/canal@123/master.m3u8");
    assert_eq!(entry.url_facts.format, UrlFormat::Opaque);
    assert_eq!(entry.url_facts.extension, Some(MediaExtension::M3u8));
    assert!(entry.is_segmented_streaming());

    let entry = single_entry("https://example.invalid/a.ts?mail=user@mail.example");
    assert_eq!(entry.url_facts.extension, Some(MediaExtension::Ts));
    assert_eq!(entry.url_facts.host, None);
}

#[test]
fn a_backslash_after_the_authority_is_just_path() {
    let url = SecretUrl::new(r"https://example.invalid/a\b.ts");
    assert_eq!(url.redacted(), "https://example.invalid/…");
    assert_eq!(
        url.facts().expect("facts").host.as_deref(),
        Some("example.invalid")
    );
}

#[test]
fn ambiguous_authority_never_prints_in_any_url_field() {
    let raw = r"http://h\@leaksecret";
    let input = format!(
        "#EXTM3U url-tvg=\"{raw}\"\n\
         #EXTINF:-1 tvg-logo=\"{raw}\",Fake Title\n\
         #EXTVLCOPT:http-referrer={raw}\n\
         {raw}\n"
    );
    let parsed = parse(input.as_bytes());
    let entry = parsed.entries()[0];
    // Every field holds the URL, and none of them prints it.
    assert_eq!(entry.url.expose_raw(), raw);
    assert_eq!(
        entry.tvg_logo.as_ref().map(SecretUrl::expose_raw),
        Some(raw)
    );
    assert_eq!(
        entry
            .request_hints
            .referrer
            .as_ref()
            .map(SecretUrl::expose_raw),
        Some(raw)
    );
    assert_eq!(
        parsed
            .header()
            .and_then(|header| header.epg_url.as_ref())
            .map(SecretUrl::expose_raw),
        Some(raw)
    );
    let debug = format!("{:?}", parsed.items);
    assert!(!debug.contains("leaksecret"), "{debug}");
    assert_eq!(
        debug.matches("<unparseable url redacted>").count(),
        4,
        "{debug}"
    );
}

#[test]
fn empty_port_is_invalid() {
    let url = "http://example.invalid:/x";
    let parsed = parse(format!("#EXTINF:-1,A\n{url}\n").as_bytes());
    assert!(parsed.entries().is_empty(), "{url}");
    assert_eq!(
        parsed.rejections()[0].reason,
        RejectReason::UrlInvalid,
        "{url}"
    );
}

#[test]
fn invalid_hosts_are_rejected() {
    for url in [
        "https://bad host.invalid/a.ts",
        "https://[bogus]/a.ts",
        "https://-bad.invalid/a.ts",
        "https://bad..invalid/a.ts",
    ] {
        let parsed = parse(format!("#EXTINF:-1,A\n{url}\n").as_bytes());
        assert!(parsed.entries().is_empty(), "{url}");
        assert_eq!(
            parsed.rejections()[0].reason,
            RejectReason::UrlInvalid,
            "{url}"
        );
    }
    for url in [
        "https://example.invalid/a.ts",
        "https://sub_domain.example.invalid./a.ts",
        "https://192.0.2.1:8080/a.ts",
        "https://[2001:db8::1]/a.ts",
    ] {
        assert_eq!(single_entry(url).url.expose_raw(), url);
    }
}

#[test]
fn entries_carry_facts_and_segmented_marker() {
    let entry = single_entry("https://example.invalid/movie/user/pass/123.mkv");
    assert!(matches!(
        entry.url_facts.format,
        UrlFormat::XtreamPath {
            kind: XtreamKind::Movie,
            prefixed: true,
            stream_id: 123,
            ..
        }
    ));
    assert_eq!(entry.url_facts.extension, Some(MediaExtension::Mkv));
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
