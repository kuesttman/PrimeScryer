//! The `#EXTINF` and `#EXTM3U` grammar: where the title starts, how quotes
//! close, and the header's own mode.

use super::support::parse;
use crate::M3uEntry;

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
