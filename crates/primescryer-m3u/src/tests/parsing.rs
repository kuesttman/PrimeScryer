//! Directive, attribute, tolerance and limit cases.

use std::io::{self, BufReader, Read};

use super::support::{parse, parse_chunked, parse_with};
use crate::reader::{LineRead, LineReader};
use crate::{M3uEntry, M3uError, M3uItem, M3uLimits, M3uParser, RejectReason};

const URL: &str = "https://example.invalid/stream/1";

fn one_entry(input: &str) -> M3uEntry {
    let parsed = parse(input.as_bytes());
    let entries = parsed.entries();
    assert_eq!(entries.len(), 1, "items: {:?}", parsed.items);
    entries[0].clone()
}

struct ExtinfCase {
    extinf: &'static str,
    duration: Option<f64>,
    title: &'static str,
    tvg_id: Option<&'static str>,
    tvg_name: Option<&'static str>,
    group: Option<&'static str>,
}

#[test]
fn extinf_table() {
    let cases = [
        ExtinfCase {
            extinf: "#EXTINF:-1,Plain",
            duration: Some(-1.0),
            title: "Plain",
            tvg_id: None,
            tvg_name: None,
            group: None,
        },
        ExtinfCase {
            extinf: "#EXTINF:0 tvg-id=\"a.b\" tvg-name=\"Name One\" group-title=\"News\",Channel One",
            duration: Some(0.0),
            title: "Channel One",
            tvg_id: Some("a.b"),
            tvg_name: Some("Name One"),
            group: Some("News"),
        },
        ExtinfCase {
            extinf: "#EXTINF:123.5 tvg-id=abc group-title=News,Unquoted",
            duration: Some(123.5),
            title: "Unquoted",
            tvg_id: Some("abc"),
            tvg_name: None,
            group: Some("News"),
        },
        ExtinfCase {
            extinf: "#EXTINF:-1 tvg-name=\"Doe, Jane\" group-title=\"A,B\",Title, with comma",
            duration: Some(-1.0),
            title: "Title, with comma",
            tvg_id: None,
            tvg_name: Some("Doe, Jane"),
            group: Some("A,B"),
        },
        ExtinfCase {
            extinf: "#EXTINF:,No Duration",
            duration: None,
            title: "No Duration",
            tvg_id: None,
            tvg_name: None,
            group: None,
        },
        ExtinfCase {
            extinf: "#EXTINF:abc tvg-id=\"x\",Bad Duration",
            duration: None,
            title: "Bad Duration",
            tvg_id: Some("x"),
            tvg_name: None,
            group: None,
        },
        ExtinfCase {
            extinf: "#EXTINF:-1 TVG-ID=\"Upper\" Group-Title=\"G\",Case",
            duration: Some(-1.0),
            title: "Case",
            tvg_id: Some("Upper"),
            tvg_name: None,
            group: Some("G"),
        },
        ExtinfCase {
            extinf: "#EXTINF:-1 tvg-id=\"x\" tvg-id=\"y\",Repeated",
            duration: Some(-1.0),
            title: "Repeated",
            tvg_id: Some("x"),
            tvg_name: None,
            group: None,
        },
        ExtinfCase {
            extinf: "#EXTINF:-1",
            duration: Some(-1.0),
            title: "",
            tvg_id: None,
            tvg_name: None,
            group: None,
        },
        ExtinfCase {
            extinf: "#EXTINF:-1 tvg-id=\"\" group-title=\"\",Empty Values",
            duration: Some(-1.0),
            title: "Empty Values",
            tvg_id: None,
            tvg_name: None,
            group: None,
        },
        ExtinfCase {
            extinf: "#EXTINF: -1   tvg-id=\"s p\"  ,   Spaced Title   ",
            duration: Some(-1.0),
            title: "Spaced Title",
            tvg_id: Some("s p"),
            tvg_name: None,
            group: None,
        },
        ExtinfCase {
            extinf: "#EXTINF:-1 bareword tvg-id=\"k\" other,After Bare",
            duration: Some(-1.0),
            title: "After Bare",
            tvg_id: Some("k"),
            tvg_name: None,
            group: None,
        },
    ];
    for case in cases {
        let entry = one_entry(&format!("{}\n{URL}\n", case.extinf));
        assert!(entry.has_extinf, "{}", case.extinf);
        assert_eq!(entry.duration_secs, case.duration, "{}", case.extinf);
        assert_eq!(entry.title, case.title, "{}", case.extinf);
        assert_eq!(entry.tvg_id.as_deref(), case.tvg_id, "{}", case.extinf);
        assert_eq!(entry.tvg_name.as_deref(), case.tvg_name, "{}", case.extinf);
        assert_eq!(entry.group(), case.group, "{}", case.extinf);
        assert_eq!(entry.url.expose_raw(), URL);
    }
}

#[test]
fn duration_table() {
    let cases: [(&str, Option<f64>); 11] = [
        ("-1", Some(-1.0)),
        ("0", Some(0.0)),
        ("30", Some(30.0)),
        ("12.5", Some(12.5)),
        ("+7", Some(7.0)),
        ("5.", Some(5.0)),
        (".5", Some(0.5)),
        ("1e5", None),
        ("-", None),
        (".", None),
        ("", None),
    ];
    for (token, expected) in cases {
        let entry = one_entry(&format!("#EXTINF:{token},Title\n{URL}\n"));
        assert_eq!(entry.duration_secs, expected, "token {token:?}");
        assert_eq!(entry.title, "Title", "token {token:?}");
    }
}

#[test]
fn repeated_attribute_keeps_the_first_and_counts_the_drop() {
    let parsed = parse(format!("#EXTINF:-1 tvg-id=\"x\" tvg-id=\"y\",T\n{URL}\n").as_bytes());
    assert_eq!(parsed.stats.attributes_dropped, 1);
}

#[test]
fn extra_attributes_keep_order_and_lowercase_keys() {
    let entry = one_entry(&format!(
        "#EXTINF:-1 tvg-chno=\"5\" TVG-Language=\"pt\",T\n{URL}\n"
    ));
    assert_eq!(
        entry.extra_attributes,
        [
            ("tvg-chno".to_owned(), "5".to_owned()),
            ("tvg-language".to_owned(), "pt".to_owned())
        ]
    );
}

#[test]
fn unclosed_quote_is_recovered_and_counted() {
    let entry = one_entry(&format!("#EXTINF:-1 tvg-name=\"Broken,Title\n{URL}\n"));
    assert_eq!(entry.tvg_name.as_deref(), Some("Broken"));
    assert_eq!(entry.title, "Title");

    let parsed = parse(format!("#EXTINF:-1 tvg-name=\"Broken,Title\n{URL}\n").as_bytes());
    assert_eq!(parsed.stats.malformed_extinf, 1);

    let entry = one_entry(&format!("#EXTINF:-1 tvg-name=\"NoComma\n{URL}\n"));
    assert_eq!(entry.tvg_name.as_deref(), Some("NoComma"));
    assert_eq!(entry.title, "");
}

#[test]
fn attribute_limits() {
    let limits = M3uLimits {
        max_attributes: 2,
        ..M3uLimits::default()
    };
    let parsed = parse_with(
        format!("#EXTINF:-1 tvg-id=\"a\" tvg-name=\"b\" x=\"1\" y=\"2\",T\n{URL}\n").as_bytes(),
        limits,
    );
    let entries = parsed.entries();
    assert_eq!(entries[0].tvg_id.as_deref(), Some("a"));
    assert_eq!(entries[0].tvg_name.as_deref(), Some("b"));
    assert!(entries[0].extra_attributes.is_empty());
    assert_eq!(parsed.stats.attributes_dropped, 2);

    let limits = M3uLimits {
        max_attribute_value_bytes: 5,
        ..M3uLimits::default()
    };
    let parsed = parse_with(
        format!("#EXTINF:-1 tvg-id=\"123456\" tvg-name=\"12345\",T\n{URL}\n").as_bytes(),
        limits,
    );
    let entries = parsed.entries();
    assert_eq!(entries[0].tvg_id, None);
    assert_eq!(entries[0].tvg_name.as_deref(), Some("12345"));
    assert_eq!(parsed.stats.attributes_dropped, 1);
}

#[test]
fn attribute_limit_has_a_hard_cap() {
    let mut extinf = String::from("#EXTINF:-1");
    for index in 0..300 {
        extinf.push_str(&format!(" k{index}=\"v\""));
    }
    let limits = M3uLimits {
        max_attributes: usize::MAX,
        ..M3uLimits::default()
    };
    let parsed = parse_with(format!("{extinf},T\n{URL}\n").as_bytes(), limits);
    let entries = parsed.entries();
    assert_eq!(
        entries[0].extra_attributes.len(),
        crate::limits::MAX_ATTRIBUTES_HARD_CAP
    );
    assert_eq!(
        parsed.stats.attributes_dropped,
        300 - crate::limits::MAX_ATTRIBUTES_HARD_CAP as u64
    );
}

#[test]
fn header_attributes_are_exposed() {
    let parsed = parse(
        format!(
            "#EXTM3U url-tvg=\"https://example.invalid/epg.xml\" x-tvg-url=\"https://example.invalid/other.xml\" cache=500\n#EXTINF:-1,T\n{URL}\n#EXTM3U\n"
        )
        .as_bytes(),
    );
    let header = parsed.header().expect("header item");
    assert_eq!(
        header.epg_url.as_ref().map(|url| url.expose_raw()),
        Some("https://example.invalid/epg.xml")
    );
    let keys: Vec<&str> = header.attributes.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(keys, ["x-tvg-url", "cache"]);
    // The second `#EXTM3U` is counted but not emitted again.
    assert_eq!(parsed.stats.header_lines, 2);
    let headers = parsed
        .items
        .iter()
        .filter(|item| matches!(item, M3uItem::Header(_)))
        .count();
    assert_eq!(headers, 1);
}

#[test]
fn header_without_attributes_and_lookalikes() {
    let parsed = parse(format!("#EXTM3U\n#EXTM3U8 nonsense\n#EXTINF:-1,T\n{URL}\n").as_bytes());
    let header = parsed.header().expect("header item");
    assert!(header.epg_url.is_none() && header.attributes.is_empty());
    assert_eq!(parsed.stats.header_lines, 1);
    assert_eq!(parsed.stats.ignored_directives, 1);
}

#[test]
fn missing_header_is_fine() {
    let parsed = parse(format!("#EXTINF:-1,T\n{URL}\n").as_bytes());
    assert!(parsed.header().is_none());
    assert_eq!(parsed.stats.entries_accepted, 1);
    assert_eq!(parsed.stats.header_lines, 0);
}

#[test]
fn extgrp_is_the_group_only_without_group_title() {
    let entry = one_entry(&format!("#EXTINF:-1,A\n#EXTGRP:Docs\n{URL}\n"));
    assert_eq!(entry.extgrp.as_deref(), Some("Docs"));
    assert_eq!(entry.group(), Some("Docs"));

    let entry = one_entry(&format!(
        "#EXTINF:-1 group-title=\"Attr\",A\n#EXTGRP:Docs\n{URL}\n"
    ));
    assert_eq!(entry.group(), Some("Attr"));

    // `#EXTGRP` before `#EXTINF` still belongs to the same entry.
    let entry = one_entry(&format!("#EXTGRP:Before\n#EXTINF:-1,A\n{URL}\n"));
    assert_eq!(entry.group(), Some("Before"));
    assert_eq!(entry.title, "A");
}

#[test]
fn vlc_options_become_request_hints() {
    let parsed = parse(
        format!(
            "#EXTINF:-1,A\n#EXTVLCOPT:http-user-agent=Agent/1.0 (synthetic)\n#EXTVLCOPT:http-referrer=https://example.invalid/ref\n#EXTVLCOPT:network-caching=1000\n#EXTVLCOPT:http-user-agent=\"Agent/2.0\"\n{URL}\n"
        )
        .as_bytes(),
    );
    let entries = parsed.entries();
    assert_eq!(
        entries[0].request_hints.user_agent.as_deref(),
        Some("Agent/2.0"),
        "the last option wins"
    );
    assert_eq!(
        entries[0]
            .request_hints
            .referrer
            .as_ref()
            .map(|url| url.expose_raw()),
        Some("https://example.invalid/ref")
    );
    assert_eq!(parsed.stats.ignored_directives, 1);
    // Six lines were read; the ignored `network-caching` option is not part of
    // the entry, so the entry owns the other five.
    assert_eq!(parsed.stats.lines_read, 6);
    assert_eq!(parsed.stats.lines_accepted, 5);
}

#[test]
fn unknown_directives_are_ignored_and_counted() {
    let parsed = parse(format!("# a comment\n#EXTFOO:1\n#EXTINF:-1,A\n{URL}\n").as_bytes());
    assert_eq!(parsed.stats.ignored_directives, 2);
    assert_eq!(parsed.stats.entries_accepted, 1);
}

#[test]
fn hls_tags_are_counted_so_manifests_can_be_refused() {
    let parsed = parse(b"#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:10\n");
    assert_eq!(parsed.stats.hls_tags, 2);
    assert_eq!(parsed.stats.ignored_directives, 2);
    assert!(parsed.stats.looks_like_hls_manifest());
    assert!(!parse(b"#EXTM3U\n").stats.looks_like_hls_manifest());
}

#[test]
fn url_without_extinf_is_accepted_and_marked() {
    let entry = one_entry(&format!("{URL}\n"));
    assert!(!entry.has_extinf);
    assert_eq!(entry.title, "");
    assert_eq!(entry.duration_secs, None);
    assert_eq!(entry.line, 1);
}

#[test]
fn extinf_followed_by_extinf_rejects_the_first() {
    let parsed = parse(format!("#EXTINF:-1,A\n#EXTINF:-1,B\n{URL}\n").as_bytes());
    let rejections = parsed.rejections();
    assert_eq!(rejections.len(), 1);
    assert_eq!(rejections[0].reason, RejectReason::ExtinfWithoutUrl);
    assert_eq!(rejections[0].line, 1);
    let entries = parsed.entries();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].title, "B");
    assert_eq!(entries[0].line, 2);
    assert_eq!(parsed.stats.lines_rejected, 1);
    assert_eq!(parsed.stats.lines_accepted, 2);
}

#[test]
fn extinf_at_end_of_input_is_rejected() {
    let parsed = parse(b"#EXTINF:-1,A\n#EXTGRP:G\n");
    assert_eq!(parsed.stats.rejected(RejectReason::ExtinfWithoutUrl), 1);
    assert_eq!(parsed.stats.lines_rejected, 2);
    assert_eq!(parsed.stats.entries_accepted, 0);
}

#[test]
fn metadata_without_extinf_or_url_is_ignored() {
    let parsed = parse(b"#EXTGRP:G\n");
    assert_eq!(parsed.stats.entries_rejected, 0);
    assert_eq!(parsed.stats.ignored_directives, 1);
}

#[test]
fn blank_lines_inside_an_entry_are_skipped() {
    let parsed = parse(format!("#EXTINF:-1,A\n\n   \n{URL}\n").as_bytes());
    assert_eq!(parsed.stats.entries_accepted, 1);
    assert_eq!(parsed.stats.blank_lines, 2);
}

#[test]
fn line_terminators_are_equivalent() {
    let lines = [
        "#EXTM3U",
        "#EXTINF:-1,First",
        "https://example.invalid/a",
        "",
        "#EXTINF:-1,Second",
        "https://example.invalid/b",
    ];
    let reference = parse(lines.join("\n").as_bytes());
    assert_eq!(reference.stats.entries_accepted, 2);
    let crlf = lines.join("\r\n");
    let cr = lines.join("\r");
    let mut mixed = String::new();
    for (index, line) in lines.iter().enumerate() {
        mixed.push_str(line);
        // A blank line after a lone `\r` would merge into `\r\n`, so the blank
        // line (index 3) is preceded by a `\n`.
        mixed.push_str(["\n", "\r\n", "\n", "\r\n", "\r", "\n"][index]);
    }
    for input in [crlf, cr, mixed, format!("{}\n", lines.join("\n"))] {
        for capacity in [1, 2, 3, 7, 8192] {
            let parsed = parse_chunked(input.as_bytes(), capacity, M3uLimits::default());
            assert_eq!(parsed.items, reference.items, "capacity {capacity}");
            assert_eq!(parsed.stats.lines_read, 6, "capacity {capacity}");
        }
    }
}

#[test]
fn utf8_bom_is_skipped() {
    let mut input = b"\xEF\xBB\xBF".to_vec();
    input.extend_from_slice(format!("#EXTM3U\n#EXTINF:-1,T\n{URL}\n").as_bytes());
    let parsed = parse(&input);
    assert!(parsed.header().is_some());
    assert_eq!(parsed.stats.ignored_directives, 0);
    assert_eq!(parsed.stats.entries_accepted, 1);

    // A BOM before a URL line (no header) must not corrupt the URL.
    let mut input = b"\xEF\xBB\xBF".to_vec();
    input.extend_from_slice(format!("{URL}\n").as_bytes());
    assert_eq!(parse(&input).entries()[0].url.expose_raw(), URL);
}

#[test]
fn invalid_utf8_is_replaced_and_counted() {
    let mut input = b"#EXTINF:-1,Caf\xE9 Synthetic\n".to_vec();
    input.extend_from_slice(format!("{URL}\n").as_bytes());
    let parsed = parse(&input);
    assert_eq!(parsed.entries()[0].title, "Caf\u{FFFD} Synthetic");
    assert_eq!(parsed.stats.invalid_utf8_lines, 1);
}

#[test]
fn overlong_lines_are_rejected_and_parsing_continues() {
    let limits = M3uLimits {
        max_line_bytes: 40,
        ..M3uLimits::default()
    };
    let long = "x".repeat(500);
    let input = format!("#EXTM3U\n# {long}\n#EXTINF:-1,A\nhttps://example.invalid/a\n");
    let parsed = parse_with(input.as_bytes(), limits);
    assert_eq!(parsed.stats.rejected(RejectReason::LineTooLong), 1);
    assert_eq!(parsed.stats.entries_accepted, 1);
    assert_eq!(parsed.stats.lines_rejected, 1);
    assert_eq!(parsed.rejections()[0].line, 2);
    // Exactly at the limit is fine.
    let exact = "y".repeat(40);
    let parsed = parse_with(format!("# {}\n", &exact[..38]).as_bytes(), limits);
    assert_eq!(parsed.stats.entries_rejected, 0);
}

#[test]
fn overlong_extinf_drops_its_url_line_too() {
    let limits = M3uLimits {
        max_line_bytes: 60,
        ..M3uLimits::default()
    };
    let long = "t".repeat(200);
    let input = format!(
        "#EXTINF:-1,{long}\nhttps://example.invalid/a\n#EXTINF:-1,B\nhttps://example.invalid/b\n"
    );
    let parsed = parse_with(input.as_bytes(), limits);
    let rejections = parsed.rejections();
    assert_eq!(rejections.len(), 1, "one event for the lost entry");
    assert_eq!(rejections[0].reason, RejectReason::LineTooLong);
    assert_eq!(parsed.stats.lines_rejected, 2);
    let entries = parsed.entries();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].title, "B");
}

#[test]
fn overlong_url_line_closes_the_open_entry_as_rejected() {
    let limits = M3uLimits {
        max_line_bytes: 60,
        ..M3uLimits::default()
    };
    let long = "u".repeat(200);
    let input = format!(
        "#EXTINF:-1,A\nhttps://example.invalid/{long}\n#EXTINF:-1,B\nhttps://example.invalid/b\n"
    );
    let parsed = parse_with(input.as_bytes(), limits);
    assert_eq!(parsed.stats.rejected(RejectReason::LineTooLong), 1);
    assert_eq!(parsed.stats.rejected(RejectReason::ExtinfWithoutUrl), 0);
    assert_eq!(parsed.stats.lines_rejected, 2);
    assert_eq!(parsed.entries().len(), 1);
}

#[test]
fn overlong_line_is_not_buffered() {
    let max = 1024;
    let mut reader = LineReader::new(BufReader::new(io::repeat(b'a').take(5_000_000)));
    let mut buf = Vec::new();
    assert_eq!(
        reader.read_line(&mut buf, max, u64::MAX).expect("read"),
        LineRead::Overlong
    );
    assert_eq!(buf.len(), max);
    assert!(buf.capacity() <= max * 2, "capacity {}", buf.capacity());
    assert_eq!(
        reader.read_line(&mut buf, max, u64::MAX).expect("read"),
        LineRead::Eof
    );
    assert_eq!(reader.bytes_read(), 5_000_000);
}

#[test]
fn zero_line_limit_does_not_hang() {
    let limits = M3uLimits {
        max_line_bytes: 0,
        ..M3uLimits::default()
    };
    let parsed = parse_with(format!("#EXTINF:-1,A\n\n{URL}\n").as_bytes(), limits);
    assert_eq!(parsed.stats.entries_accepted, 0);
    assert_eq!(parsed.stats.rejected(RejectReason::LineTooLong), 2);
}

#[test]
fn reject_reason_codes_are_literal_and_stable() {
    // Released codes are API: this table is the contract, not the code
    // itself. A new reason adds a row; no row is ever edited.
    let expected = [
        (RejectReason::LineTooLong, "M3U_LINE_TOO_LONG"),
        (RejectReason::ExtinfWithoutUrl, "M3U_EXTINF_WITHOUT_URL"),
        (RejectReason::UrlInvalid, "M3U_URL_INVALID"),
        (
            RejectReason::UrlSchemeUnsupported,
            "M3U_URL_SCHEME_UNSUPPORTED",
        ),
    ];
    assert_eq!(RejectReason::COUNT, RejectReason::ALL.len());
    assert_eq!(expected.len(), RejectReason::COUNT);
    for (position, reason) in RejectReason::ALL.iter().enumerate() {
        assert_eq!(reason.index(), position);
        assert_eq!(expected[position], (*reason, reason.as_code()));
    }
    assert_eq!(
        M3uError::Read(io::Error::other("x")).as_code(),
        "M3U_READ_FAILED"
    );
    assert_eq!(
        M3uError::TotalBytesExceeded { limit: 1 }.as_code(),
        "M3U_TOTAL_BYTES_EXCEEDED"
    );
}

/// Serves `data`, then fails.
struct FailingReader {
    data: &'static [u8],
}

impl Read for FailingReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.data.is_empty() {
            return Err(io::Error::other("synthetic failure"));
        }
        let n = self.data.len().min(buf.len());
        buf[..n].copy_from_slice(&self.data[..n]);
        self.data = &self.data[n..];
        Ok(n)
    }
}

#[test]
fn reader_failure_ends_the_iteration_with_a_typed_error() {
    let reader = BufReader::new(FailingReader {
        data: b"#EXTINF:-1,A\nhttps://example.invalid/1\n#EXTINF:-1,B\n",
    });
    let mut parser = M3uParser::new(reader);
    assert!(matches!(parser.next(), Some(Ok(M3uItem::Entry(_)))));
    match parser.next() {
        Some(Err(error)) => {
            assert_eq!(error.as_code(), "M3U_READ_FAILED");
            assert_eq!(error.io_kind(), Some(io::ErrorKind::Other));
        }
        other => panic!("expected the read error, got {other:?}"),
    }
    assert!(parser.next().is_none());
    assert!(parser.next().is_none());
}

/// Fails with `Interrupted` `remaining` times, then serves `data`.
struct InterruptedReader {
    remaining: u32,
    data: &'static [u8],
}

impl Read for InterruptedReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.remaining > 0 {
            self.remaining -= 1;
            return Err(io::ErrorKind::Interrupted.into());
        }
        let n = self.data.len().min(buf.len());
        buf[..n].copy_from_slice(&self.data[..n]);
        self.data = &self.data[n..];
        Ok(n)
    }
}

#[test]
fn interrupted_reads_are_retried_but_not_forever() {
    let transient = BufReader::new(InterruptedReader {
        remaining: 3,
        data: b"https://example.invalid/1\n",
    });
    let items: Vec<_> = M3uParser::new(transient).collect();
    assert_eq!(items.len(), 1);
    assert!(matches!(items[0], Ok(M3uItem::Entry(_))));

    let endless = BufReader::new(InterruptedReader {
        remaining: u32::MAX,
        data: b"",
    });
    let mut parser = M3uParser::new(endless);
    match parser.next() {
        Some(Err(error)) => assert_eq!(error.io_kind(), Some(io::ErrorKind::Interrupted)),
        other => panic!("expected an error, got {other:?}"),
    }
    assert!(parser.next().is_none());
}

#[test]
fn entry_debug_never_prints_extra_attribute_values() {
    let entry = one_entry(&format!(
        "#EXTINF:-1 tvg-secret-token=\"s3cr3t-value\",T\n{URL}\n"
    ));
    let debug = format!("{entry:?}");
    assert!(
        !debug.contains("tvg-secret-token"),
        "the key is list text too"
    );
    assert!(!debug.contains("s3cr3t-value"));
    assert!(debug.contains("extra_attribute_count: 1"), "{debug}");
}
