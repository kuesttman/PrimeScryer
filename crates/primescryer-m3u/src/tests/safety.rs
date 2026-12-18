//! What `Debug`, `Display` and errors may print: nothing taken from the list.

use std::io::{self, BufReader, Read};

use super::support::parse;
use crate::{M3uError, M3uParser, SecretUrl, UrlFormat};

/// Words that must never reach a formatter: the synthetic account, a query
/// credential, and markers planted in every field the list controls.
const FORBIDDEN: [&str; 14] = [
    "leaksecret",
    "424242",
    "user",
    "pass",
    "token",
    "LEAKID",
    "LEAKNAME",
    "LEAKGROUP",
    "LEAKEXTGRP",
    "LEAKTITLE",
    "LEAKKEY",
    "LEAKVALUE",
    "LEAKAGENT",
    "LEAKREF",
];

fn assert_clean(output: &str, what: &str) {
    for word in FORBIDDEN {
        assert!(
            !output.contains(word),
            "{word:?} leaked from {what}: {output}"
        );
    }
}

fn leaky_playlist() -> String {
    let creds = "https://user:pass@example.invalid";
    format!(
        "#EXTM3U url-tvg=\"{creds}/epg?token=pass\" x-LEAKKEY-pass=\"LEAKVALUE\"\n\
         #EXTINF:-1 tvg-id=\"{creds}/LEAKID\" tvg-name=\"{creds}/LEAKNAME\" \
         tvg-logo=\"{creds}/logo.png?token=pass\" group-title=\"{creds}/LEAKGROUP\" \
         x-LEAKKEY-user=\"LEAKVALUE\",{creds}/LEAKTITLE S01E02 (2001)\n\
         #EXTGRP:{creds}/LEAKEXTGRP\n\
         #EXTVLCOPT:http-user-agent=LEAKAGENT user pass\n\
         #EXTVLCOPT:http-referrer={creds}/LEAKREF\n\
         https://example.invalid/live/user/pass/1.ts\n"
    )
}

#[test]
fn entry_debug_never_repeats_text_from_the_list() {
    let parsed = parse(leaky_playlist().as_bytes());
    let entries = parsed.entries();
    assert_eq!(entries.len(), 1, "{:?}", parsed.items);
    let entry = entries[0];

    // The text is all there for whoever asks for it.
    assert!(entry.original_title().contains("LEAKTITLE"));
    assert!(
        entry
            .tvg_id
            .as_deref()
            .is_some_and(|v| v.contains("LEAKID"))
    );
    assert!(entry.group().is_some_and(|v| v.contains("LEAKGROUP")));
    assert!(
        entry
            .extgrp
            .as_deref()
            .is_some_and(|v| v.contains("LEAKEXTGRP"))
    );
    assert!(
        entry
            .extra_attributes
            .iter()
            .any(|(k, _)| k.contains("leakkey"))
    );
    assert!(entry.request_hints.user_agent.is_some());
    assert_eq!(entry.title_info.season, Some(1));

    assert_clean(&format!("{entry:?}"), "M3uEntry");
    assert_clean(&format!("{entry:#?}"), "M3uEntry {:#?}");
    assert_clean(&format!("{:?}", parsed.items), "the item list");
    assert_clean(&format!("{:?}", parsed.items[1]), "M3uItem::Entry");
    assert_clean(&format!("{:?}", entry.title_info), "TitleInfo");
    assert_clean(&format!("{:#?}", entry.title_info), "TitleInfo {:#?}");
    assert_clean(&format!("{:?}", entry.request_hints), "RequestHints");
    assert_clean(&format!("{:?}", entry.url_facts), "UrlFacts");
    assert_clean(&format!("{:?}", entry.classification), "Classification");

    // What Debug does show: structure only.
    let debug = format!("{entry:?}");
    for shown in [
        "line: 2",
        "has_extinf: true",
        "has_tvg_id: true",
        "has_group: true",
        "extra_attribute_count: 1",
        "year: Some(2001)",
        "season: Some(1)",
        "episode: Some(2)",
        "https://example.invalid/…",
    ] {
        assert!(debug.contains(shown), "{shown:?} missing from {debug}");
    }
}

#[test]
fn header_debug_never_repeats_text_from_the_list() {
    let parsed = parse(leaky_playlist().as_bytes());
    let header = parsed.header().expect("header");
    assert!(header.epg_url.is_some());
    assert_eq!(header.attributes.len(), 1);
    assert_clean(&format!("{header:?}"), "M3uHeader");
    assert_clean(&format!("{:?}", parsed.items[0]), "M3uItem::Header");
    assert!(format!("{header:?}").contains("attribute_count: 1"));
}

#[test]
fn url_facts_never_carry_free_text_from_the_path() {
    for raw in [
        "https://example.invalid/auth/user.pass",
        "https://example.invalid/a/user.pass?token=pass",
        "https://example.invalid/x.verylongextension",
    ] {
        let facts = SecretUrl::new(raw).facts().expect("valid url");
        assert!(facts.extension.is_none(), "{raw}");
        assert_clean(&format!("{facts:?}"), raw);
    }
}

/// Fails with a message that quotes a URL with credentials, as a reader that
/// talks to a provider might.
struct LeakyReader;

impl Read for LeakyReader {
    fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
        Err(io::Error::other(
            "GET https://user:pass@example.invalid/live/user/pass/1.ts?token=pass failed",
        ))
    }
}

#[test]
fn reader_error_prints_only_its_kind() {
    let mut parser = M3uParser::new(BufReader::new(LeakyReader));
    let item = parser.next().expect("the failure is reported once");
    let error = item.expect_err("a read error");
    assert_eq!(error.as_code(), "M3U_READ_FAILED");
    assert_eq!(format!("{error:?}"), "M3uError::Read { kind: Other }");
    assert_eq!(
        format!("{error:#?}"),
        "M3uError::Read {\n    kind: Other,\n}"
    );
    assert_clean(&format!("{error:?}"), "M3uError Debug");
    assert_clean(&format!("{error:#?}"), "M3uError {:#?}");
    assert_clean(&error.to_string(), "M3uError Display");
    assert_clean(
        &format!("{:?}", Err::<(), _>(&error)),
        "Result<_, M3uError>",
    );
    // `source()` is the raw I/O error and may carry sensitive data: callers
    // must not log it. The test pins that it is the reason for the warning.
    let source = std::error::Error::source(&error).expect("source");
    assert!(source.to_string().contains("pass"));
    assert!(parser.next().is_none());
}

#[test]
fn total_limit_error_prints_only_the_limit() {
    let error = M3uError::TotalBytesExceeded { limit: 7 };
    assert_eq!(
        format!("{error:?}"),
        "M3uError::TotalBytesExceeded { limit: 7 }"
    );
    assert!(error.io_kind().is_none());
    assert!(std::error::Error::source(&error).is_none());
}

#[test]
fn backslash_and_at_sign_urls_never_print_in_any_field() {
    for raw in [
        r"http://h\@leaksecret",
        r"http://example.invalid\@leaksecret/a.ts",
        "https://example.invalid/live/leaksecret@mail.example/pass/1.ts",
    ] {
        let input = format!(
            "#EXTM3U url-tvg=\"{raw}\"\n\
             #EXTINF:-1 tvg-logo=\"{raw}\" group-title=\"{raw}\",{raw}\n\
             #EXTGRP:{raw}\n\
             #EXTVLCOPT:http-referrer={raw}\n\
             {raw}\n"
        );
        let parsed = parse(input.as_bytes());
        assert_eq!(parsed.entries().len(), 1, "{raw}: {:?}", parsed.items);
        let entry = parsed.entries()[0];
        assert_clean(&format!("{entry:?}"), raw);
        assert_clean(&format!("{entry:#?}"), raw);
        assert_clean(&format!("{:?}", parsed.items), raw);
        assert_clean(&format!("{:?}", entry.url_facts), raw);
        assert_clean(&entry.url.to_string(), raw);
        assert_clean(&entry.url.redacted(), raw);
    }
}

#[test]
fn stream_id_from_the_path_is_not_in_debug() {
    let parsed = parse(b"#EXTINF:-1,A\nhttps://example.invalid/live/u/p/424242.ts\n");
    let entry = parsed.entries()[0];
    // The number stays available as a field.
    match entry.url_facts.format {
        UrlFormat::XtreamPath { stream_id, .. } => assert_eq!(stream_id, 424_242),
        ref other => panic!("expected an account path, got {other:?}"),
    }
    assert_clean(&format!("{entry:?}"), "M3uEntry");
    assert_clean(&format!("{entry:#?}"), "M3uEntry {:#?}");
    assert_clean(&format!("{:?}", entry.url_facts), "UrlFacts");
    assert_clean(&format!("{:?}", entry.url_facts.format), "UrlFormat");
    assert!(format!("{:?}", entry.url_facts.format).contains(".."));
}
