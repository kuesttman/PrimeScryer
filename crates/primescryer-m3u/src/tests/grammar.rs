//! The `#EXTINF` and `#EXTM3U` grammar: where the title starts, how quotes
//! close, and the header's own mode.

use super::support::parse;
use crate::attrs::{EXAMINED, parse_extinf, parse_header_attributes};
use crate::{M3uEntry, M3uLimits};

const URL: &str = "https://example.invalid/stream/1";

fn one_entry(extinf: &str) -> M3uEntry {
    let parsed = parse(format!("{extinf}\n{URL}\n").as_bytes());
    let entries = parsed.entries();
    assert_eq!(entries.len(), 1, "{extinf}: {:?}", parsed.items);
    entries[0].clone()
}

#[test]
fn title_starts_at_the_first_comma_outside_quotes() {
    let entry = one_entry("#EXTINF:-1 tvg-name=\"Doe, Jane\",Show, The");
    assert_eq!(entry.tvg_name.as_deref(), Some("Doe, Jane"));
    assert_eq!(entry.title, "Show, The");

    // Several commas after the first one all belong to the title.
    let entry = one_entry("#EXTINF:-1,A, B, C");
    assert_eq!(entry.title, "A, B, C");
}

#[test]
fn quotes_have_no_escape_and_close_before_whitespace_comma_or_end() {
    // The inner quote is glued to a word, so it does not close the value; the
    // last one is at the end of the line. No title follows.
    let parsed = parse(format!("#EXTINF:-1 tvg-name=\"Canal,Show \"Final\"\n{URL}\n").as_bytes());
    let entries = parsed.entries();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].tvg_name.as_deref(), Some("Canal,Show \"Final"));
    assert_eq!(entries[0].title, "");
    assert_eq!(parsed.stats.malformed_extinf, 1, "the title is missing");

    // An inner quote followed by a comma closes the value; the rest is title.
    let entry = one_entry("#EXTINF:-1 tvg-name=\"A\"B\",T");
    assert_eq!(entry.tvg_name.as_deref(), Some("A\"B"));
    assert_eq!(entry.title, "T");

    // An inner quote followed by whitespace closes it (no escape exists).
    let entry = one_entry("#EXTINF:-1 tvg-name=\"Say \"hi\" now\",T");
    assert_eq!(entry.tvg_name.as_deref(), Some("Say \"hi"));
    assert_eq!(entry.title, "T");
}

#[test]
fn header_is_read_in_its_own_mode_without_a_title() {
    let parsed =
        parse(b"#EXTM3U url-tvg=https://example.invalid/a,https://example.invalid/b foo=ok\n");
    let header = parsed.header().expect("header");
    assert_eq!(
        header.epg_url.as_ref().map(|url| url.expose_raw()),
        Some("https://example.invalid/a,https://example.invalid/b")
    );
    assert_eq!(header.attributes, [("foo".to_owned(), "ok".to_owned())]);
    assert_eq!(parsed.stats.malformed_extinf, 0);
    assert_eq!(parsed.stats.attributes_dropped, 0);

    // Quoted, the same list is the same value.
    let parsed =
        parse(b"#EXTM3U url-tvg=\"https://example.invalid/a,https://example.invalid/b\" foo=ok\n");
    let header = parsed.header().expect("header");
    assert_eq!(
        header.epg_url.as_ref().map(|url| url.expose_raw()),
        Some("https://example.invalid/a,https://example.invalid/b")
    );
    assert_eq!(header.attributes, [("foo".to_owned(), "ok".to_owned())]);

    // A comma is an ordinary character in a header value.
    let parsed = parse(b"#EXTM3U x-note=1,rest foo=ok\n");
    let header = parsed.header().expect("header");
    assert_eq!(
        header.attributes,
        [
            ("x-note".to_owned(), "1,rest".to_owned()),
            ("foo".to_owned(), "ok".to_owned())
        ]
    );
}

#[test]
fn attributes_written_without_a_space_are_all_kept() {
    let entry = one_entry("#EXTINF:-1 tvg-logo=\"x.png\"group-title=\"Filmes\",T");
    assert_eq!(
        entry.tvg_logo.as_ref().map(|u| u.expose_raw()),
        Some("x.png")
    );
    assert_eq!(entry.group_title.as_deref(), Some("Filmes"));
    assert_eq!(entry.title, "T");

    let entry =
        one_entry("#EXTINF:-1 tvg-id=\"a\"tvg-name=\"B C\"group-title=\"G\"tvg-chno=\"5\",T, U");
    assert_eq!(entry.tvg_id.as_deref(), Some("a"));
    assert_eq!(entry.tvg_name.as_deref(), Some("B C"));
    assert_eq!(entry.group_title.as_deref(), Some("G"));
    assert_eq!(
        entry.extra_attributes,
        [("tvg-chno".to_owned(), "5".to_owned())]
    );
    assert_eq!(entry.title, "T, U");

    // Inside a value, a quote glued to plain text still does not close it.
    let entry = one_entry("#EXTINF:-1 tvg-name=\"A\"B\" group-title=\"G\",T");
    assert_eq!(entry.tvg_name.as_deref(), Some("A\"B"));
    assert_eq!(entry.group_title.as_deref(), Some("G"));
}

fn examined_by_extinf(body: &str) -> u64 {
    EXAMINED.with(|total| total.set(0));
    let _ = parse_extinf(body, &M3uLimits::default());
    EXAMINED.with(std::cell::Cell::get)
}

fn examined_by_header(rest: &str) -> u64 {
    EXAMINED.with(|total| total.set(0));
    let _ = parse_header_attributes(rest, &M3uLimits::default());
    EXAMINED.with(std::cell::Cell::get)
}

/// A line of `units` filling the default 64 KiB limit.
fn full_line(prefix: &str, unit: &str) -> String {
    let mut line = String::from(prefix);
    while line.len() + unit.len() <= M3uLimits::default().max_line_bytes {
        line.push_str(unit);
    }
    line
}

#[test]
fn attribute_scanning_is_linear_in_the_line_length() {
    // Counts the positions the scanner looks at instead of timing it. A
    // scanner that searched for the closing quote again at every attribute
    // would look at about len^2 / 10 positions on the first unit (hundreds of
    // millions); the ceiling is a small multiple of the line length.
    for unit in [
        "a=\"x ",
        "a=\"x\"b ",
        "a=\" ",
        "k=\"v\"k2=\"",
        "\"\"\"",
        "=\"x ",
        "a=\"x,",
        "a=\"\"a ",
        "tvg-name=\"x ",
        "tvg-name=\"x\" ",
    ] {
        for prefix in ["-1 ", "-1,"] {
            let body = full_line(prefix, unit);
            let steps = examined_by_extinf(&body);
            assert!(
                steps <= 10 * body.len() as u64,
                "extinf {prefix:?} {unit:?}: {steps} positions for {} bytes",
                body.len()
            );
            let steps = examined_by_header(&body);
            assert!(
                steps <= 10 * body.len() as u64,
                "header {prefix:?} {unit:?}: {steps} positions for {} bytes",
                body.len()
            );
        }
    }
}

#[test]
fn work_grows_with_the_line_not_with_its_square() {
    // Whole units only, so both lines have the same shape and differ in
    // length alone: doubling the line may at most double the work.
    for prefix in ["-1 ", "-1,"] {
        for unit in ["a=\"x ", "tvg-name=\"x "] {
            let units = |count: usize| format!("{prefix}{}", unit.repeat(count));
            let small = examined_by_extinf(&units(6_000));
            let large = examined_by_extinf(&units(12_000));
            assert!(
                large * 10 <= small * 23,
                "{prefix:?} {unit:?}: {small} -> {large}"
            );
        }
    }
}

#[test]
fn unclosed_quotes_still_recover_every_attribute() {
    let parsed = parse_extinf("-1 a=\"x b=\"y ,T", &M3uLimits::default());
    assert_eq!(parsed.title, "T");
    assert!(parsed.malformed);
    assert!(!parsed.tolerated_comma);
    assert_eq!(
        parsed.attributes.extras,
        [
            ("a".to_owned(), "x".to_owned()),
            ("b".to_owned(), "y".to_owned())
        ]
    );
}

#[test]
fn comma_before_quoted_attributes_is_tolerated_and_counted_separately() {
    // Space before the title.
    let parsed = parse(
        format!(
            "#EXTINF:-1,tvg-name=\"X (2021)\" tvg-logo=\"https://example.invalid/logo.png\" group-title=\"X (2021)\", X (2021)\n{URL}\n"
        )
        .as_bytes(),
    );
    let entries = parsed.entries();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].duration_secs, Some(-1.0));
    assert_eq!(entries[0].tvg_name.as_deref(), Some("X (2021)"));
    assert_eq!(
        entries[0].tvg_logo.as_ref().map(|u| u.expose_raw()),
        Some("https://example.invalid/logo.png")
    );
    assert_eq!(entries[0].group_title.as_deref(), Some("X (2021)"));
    assert_eq!(entries[0].title, "X (2021)");
    assert_eq!(entries[0].title_info.clean, "X");
    assert_eq!(entries[0].title_info.year, Some(2021));
    assert_eq!(parsed.stats.tolerated_extinf, 1);
    assert_eq!(parsed.stats.malformed_extinf, 0);
    assert_eq!(parsed.stats.entries_rejected, 0);
    assert!(parsed.stats.is_balanced());

    // No space before the title.
    let parsed = parse(
        format!("#EXTINF:-1,tvg-name=\"X (2021)\" group-title=\"Filmes\",X (2021)\n{URL}\n")
            .as_bytes(),
    );
    let entries = parsed.entries();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].tvg_name.as_deref(), Some("X (2021)"));
    assert_eq!(entries[0].group_title.as_deref(), Some("Filmes"));
    assert_eq!(entries[0].title, "X (2021)");
    assert_eq!(parsed.stats.tolerated_extinf, 1);
    assert_eq!(parsed.stats.malformed_extinf, 0);

    // Commas inside quoted attribute values and inside the title.
    let parsed = parse(
        format!("#EXTINF:-1,tvg-name=\"Doe, Jane\" group-title=\"A, B\", Show, The\n{URL}\n")
            .as_bytes(),
    );
    let entries = parsed.entries();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].tvg_name.as_deref(), Some("Doe, Jane"));
    assert_eq!(entries[0].group_title.as_deref(), Some("A, B"));
    assert_eq!(entries[0].title, "Show, The");
    assert_eq!(parsed.stats.tolerated_extinf, 1);
    assert_eq!(parsed.stats.malformed_extinf, 0);

    // Unclosed quote inside the tolerated form still recovers attributes and title,
    // counting both tolerated_extinf and malformed_extinf without rejecting.
    let parsed = parse(format!("#EXTINF:-1,tvg-name=\"Broken,Title\n{URL}\n").as_bytes());
    let entries = parsed.entries();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].tvg_name.as_deref(), Some("Broken"));
    assert_eq!(entries[0].title, "Title");
    assert_eq!(parsed.stats.tolerated_extinf, 1);
    assert_eq!(parsed.stats.malformed_extinf, 1);
    assert_eq!(parsed.stats.entries_rejected, 0);

    // Unclosed quote followed by plain title words is NOT tolerated; the full
    // original title after the first comma is preserved.
    let parsed = parse(format!("#EXTINF:-1,tvg-name=\"Broken words, Parte 2\n{URL}\n").as_bytes());
    let entries = parsed.entries();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].tvg_name, None);
    assert_eq!(entries[0].title, "tvg-name=\"Broken words, Parte 2");
    assert_eq!(parsed.stats.tolerated_extinf, 0);
    assert_eq!(parsed.stats.malformed_extinf, 0);

    // Missing closing comma after attributes is NOT tolerated: preserve original title.
    let parsed = parse(format!("#EXTINF:-1,tvg-name=\"X\" group-title=\"G\"\n{URL}\n").as_bytes());
    let entries = parsed.entries();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].tvg_name, None);
    assert_eq!(entries[0].group_title, None);
    assert_eq!(entries[0].title, "tvg-name=\"X\" group-title=\"G\"");
    assert_eq!(parsed.stats.tolerated_extinf, 0);
    assert_eq!(parsed.stats.malformed_extinf, 0);

    // Titles that start with key="value" followed by plain words or without a
    // recognized M3U key stay intact as already accepted in v1.
    let parsed = parse(
        format!(
            "#EXTINF:-1,code=\"blue\" A História\n{URL}\n\
             #EXTINF:-1,code=\"blue\" A História, Parte 2\n{URL}\n\
             #EXTINF:-1,code=\"blue\", Parte 2\n{URL}\n\
             #EXTINF:-1,tvg-name=\"X\" A História, Parte 2\n{URL}\n\
             #EXTINF:-1,a=b, Plain\n{URL}\n\
             #EXTINF:-1 tvg-id=\"1\",k=\"v\", Kept Title\n{URL}\n"
        )
        .as_bytes(),
    );
    let entries = parsed.entries();
    assert_eq!(entries.len(), 6);
    assert_eq!(entries[0].title, "code=\"blue\" A História");
    assert_eq!(entries[1].title, "code=\"blue\" A História, Parte 2");
    assert_eq!(entries[2].title, "code=\"blue\", Parte 2");
    assert_eq!(entries[3].title, "tvg-name=\"X\" A História, Parte 2");
    assert_eq!(entries[4].title, "a=b, Plain");
    assert_eq!(entries[5].tvg_id.as_deref(), Some("1"));
    assert_eq!(entries[5].title, "k=\"v\", Kept Title");
    assert_eq!(parsed.stats.tolerated_extinf, 0);
    assert_eq!(parsed.stats.malformed_extinf, 0);
}
