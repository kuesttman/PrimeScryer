//! Recovery after a line that is too long, leading blanks and BOMs, the total
//! byte budget and interrupted reads.

use std::io::{self, BufReader, Read};

use super::support::{parse, parse_chunked, parse_with};
use crate::{M3uError, M3uItem, M3uLimits, M3uParser, RejectReason};

const LIMIT: usize = 60;
const BOM: &str = "\u{feff}";

fn limits() -> M3uLimits {
    M3uLimits {
        max_line_bytes: LIMIT,
        ..M3uLimits::default()
    }
}

fn long(fill: char) -> String {
    fill.to_string().repeat(200)
}

/// Every capacity from one byte up to bigger than the input must give the
/// same items and counters as the in-memory run.
fn assert_same_for_every_buffer(input: &str) {
    let reference = parse_with(input.as_bytes(), limits());
    for capacity in [1, 2, 3, 7, 16, 64, 4096] {
        let chunked = parse_chunked(input.as_bytes(), capacity, limits());
        assert_eq!(chunked.items, reference.items, "capacity {capacity}");
        assert_eq!(chunked.stats, reference.stats, "capacity {capacity}");
    }
}

#[test]
fn overlong_extgrp_does_not_leak_into_the_next_entry() {
    let input = format!(
        "#EXTGRP:{}\n#EXTINF:-1,A\nhttps://example.invalid/a\n#EXTINF:-1,B\nhttps://example.invalid/b\n",
        long('g')
    );
    let parsed = parse_with(input.as_bytes(), limits());
    assert_eq!(parsed.stats.rejected(RejectReason::LineTooLong), 1);
    assert_eq!(parsed.stats.entries_rejected, 1, "one event, no other");
    let entries = parsed.entries();
    assert_eq!(entries.len(), 2);
    assert!(entries[0].extgrp.is_none() && entries[1].extgrp.is_none());
    assert_eq!(parsed.stats.lines_rejected, 1);
    assert_same_for_every_buffer(&input);
}

#[test]
fn overlong_vlc_option_drops_the_entry_it_belonged_to() {
    let input = format!(
        "#EXTINF:-1,A\n#EXTVLCOPT:http-user-agent={}\nhttps://example.invalid/a\n#EXTINF:-1,B\nhttps://example.invalid/b\n",
        long('x')
    );
    let parsed = parse_with(input.as_bytes(), limits());
    assert_eq!(parsed.stats.rejected(RejectReason::LineTooLong), 1);
    assert_eq!(parsed.stats.entries_rejected, 1, "one event per entry");
    assert_eq!(parsed.stats.lines_rejected, 3);
    let entries = parsed.entries();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].title, "B");
    assert!(entries[0].request_hints.user_agent.is_none());
    assert_same_for_every_buffer(&input);
}

#[test]
fn overlong_url_line_drops_the_pending_metadata_with_it() {
    let input = format!(
        "#EXTINF:-1 group-title=\"G\",A\n#EXTGRP:Docs\nhttps://example.invalid/{}\n#EXTINF:-1,B\nhttps://example.invalid/b\nhttps://example.invalid/c\n",
        long('u')
    );
    let parsed = parse_with(input.as_bytes(), limits());
    assert_eq!(parsed.stats.entries_rejected, 1);
    assert_eq!(parsed.stats.lines_rejected, 3);
    let entries = parsed.entries();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].title, "B");
    assert!(entries[0].group().is_none(), "A's group did not move to B");
    assert!(!entries[1].has_extinf, "the next URL is a bare one");
    assert_same_for_every_buffer(&input);
}

#[test]
fn overlong_extinf_and_overlong_url_are_one_event() {
    let input = format!(
        "#EXTINF:-1,{}\nhttps://example.invalid/{}\n#EXTINF:-1,B\nhttps://example.invalid/b\n",
        long('t'),
        long('u')
    );
    let parsed = parse_with(input.as_bytes(), limits());
    assert_eq!(parsed.stats.rejected(RejectReason::LineTooLong), 1);
    assert_eq!(parsed.stats.entries_rejected, 1);
    assert_eq!(parsed.stats.lines_rejected, 2);
    assert_eq!(parsed.entries().len(), 1);
    assert_same_for_every_buffer(&input);
}

#[test]
fn plain_overlong_comment_leaves_the_pending_entry_alone() {
    let input = format!("#EXTINF:-1,A\n# {}\nhttps://example.invalid/a\n", long('c'));
    let parsed = parse_with(input.as_bytes(), limits());
    assert_eq!(parsed.stats.entries_rejected, 1);
    let entries = parsed.entries();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].title, "A");
    assert_same_for_every_buffer(&input);
}

#[test]
fn bom_and_blanks_before_an_overlong_extinf_do_not_hide_it() {
    for prefix in [BOM, "   ", "\t", "\u{a0}", "\u{a0}\u{a0}"] {
        let input = format!(
            "{prefix}#EXTINF:-1,{}\nhttps://example.invalid/a\n#EXTINF:-1,B\nhttps://example.invalid/b\n",
            long('t')
        );
        let parsed = parse_with(input.as_bytes(), limits());
        let entries = parsed.entries();
        assert_eq!(entries.len(), 1, "prefix {prefix:?}: {:?}", parsed.items);
        assert_eq!(entries[0].title, "B", "prefix {prefix:?}");
        assert_eq!(parsed.stats.entries_rejected, 1, "prefix {prefix:?}");
        assert_eq!(parsed.stats.lines_rejected, 2, "prefix {prefix:?}");
        assert_same_for_every_buffer(&input);
    }
}

#[test]
fn the_limit_is_exact_and_blanks_and_bom_do_not_count_against_it() {
    // `#EXTINF:-1,` is 11 bytes.
    let at_limit = format!("#EXTINF:-1,{}", "a".repeat(LIMIT - 11));
    let over_limit = format!("#EXTINF:-1,{}", "a".repeat(LIMIT - 10));
    assert_eq!(at_limit.len(), LIMIT);
    assert_eq!(over_limit.len(), LIMIT + 1);
    let url = "https://example.invalid/a";

    let parsed = parse_with(format!("{at_limit}\n{url}\n").as_bytes(), limits());
    assert_eq!(parsed.entries().len(), 1);
    assert_eq!(parsed.stats.entries_rejected, 0);

    let parsed = parse_with(format!("{over_limit}\n{url}\n").as_bytes(), limits());
    assert!(parsed.entries().is_empty());
    assert_eq!(parsed.stats.rejected(RejectReason::LineTooLong), 1);

    for lead in ["    ", "\t \t", BOM, "  \u{feff}  "] {
        let input = format!("{lead}{at_limit}\n{url}\n");
        let parsed = parse_with(input.as_bytes(), limits());
        assert_eq!(
            parsed.entries().len(),
            1,
            "lead {lead:?}: {:?}",
            parsed.items
        );
        assert_same_for_every_buffer(&input);
    }
}

#[test]
fn a_bom_in_the_middle_of_the_file_is_removed_at_line_start() {
    // Two lists concatenated: the second one starts with its own BOM.
    let input = format!(
        "{BOM}#EXTM3U\n#EXTINF:-1,A\nhttps://example.invalid/a\n{BOM}#EXTM3U\n{BOM}#EXTINF:-1,B\n{BOM}https://example.invalid/b\n"
    );
    let parsed = parse(input.as_bytes());
    let entries = parsed.entries();
    let titles: Vec<&str> = entries.iter().map(|entry| entry.title.as_str()).collect();
    assert_eq!(titles, ["A", "B"]);
    assert_eq!(parsed.stats.header_lines, 2);
    assert_eq!(parsed.stats.ignored_directives, 0);
    assert_eq!(parsed.stats.entries_rejected, 0);
    assert_eq!(entries[1].url.expose_raw(), "https://example.invalid/b");
    // The BOM split across every buffer boundary gives the same result.
    for capacity in [1, 2, 3, 4, 5, 64] {
        let chunked = parse_chunked(input.as_bytes(), capacity, M3uLimits::default());
        assert_eq!(chunked.items, parsed.items, "capacity {capacity}");
        assert_eq!(chunked.stats, parsed.stats, "capacity {capacity}");
    }

    // Only a BOM at line start goes: inside a line it is text.
    let parsed = parse(format!("#EXTINF:-1,A{BOM}B\nhttps://example.invalid/a\n").as_bytes());
    assert_eq!(parsed.entries()[0].title, format!("A{BOM}B"));
}

fn total_limits(max_total_bytes: u64) -> M3uLimits {
    M3uLimits {
        max_total_bytes,
        ..M3uLimits::default()
    }
}

#[test]
fn a_line_that_never_ends_stops_at_the_total_limit() {
    let reader = BufReader::new(io::repeat(b'a'));
    let mut parser = M3uParser::with_limits(reader, total_limits(100_000));
    match parser.next() {
        Some(Err(M3uError::TotalBytesExceeded { limit })) => assert_eq!(limit, 100_000),
        other => panic!("expected the total limit, got {other:?}"),
    }
    assert!(parser.stats().bytes_read > 100_000);
    assert!(parser.next().is_none());
}

#[test]
fn endless_blank_lines_stop_at_the_total_limit() {
    let reader = BufReader::new(io::repeat(b'\n'));
    let mut parser = M3uParser::with_limits(reader, total_limits(50_000));
    assert!(matches!(
        parser.next(),
        Some(Err(M3uError::TotalBytesExceeded { limit: 50_000 }))
    ));
    assert_eq!(parser.stats().blank_lines, 50_000);
    assert!(parser.next().is_none());
}

#[test]
fn the_total_limit_is_exact_and_keeps_what_was_complete() {
    let first = "#EXTINF:-1,A\nhttps://example.invalid/a\n";
    let second = "#EXTINF:-1,B\nhttps://example.invalid/b\n";
    let input = format!("{first}{second}");
    let size = input.len() as u64;

    // Exactly the input size: everything fits.
    let parsed = parse_with(input.as_bytes(), total_limits(size));
    assert_eq!(parsed.entries().len(), 2);

    // One byte short: the second entry is not emitted, the first is.
    let mut parser = M3uParser::with_limits(input.as_bytes(), total_limits(size - 1));
    assert!(matches!(parser.next(), Some(Ok(M3uItem::Entry(_)))));
    assert!(matches!(
        parser.next(),
        Some(Err(M3uError::TotalBytesExceeded { .. }))
    ));
    assert!(parser.next().is_none());

    // The `\n` that follows a `\r` is a byte too: the entry is complete at the
    // `\r`, and the next read hits the limit on that last byte.
    let crlf = "#EXTINF:-1,A\r\nhttps://example.invalid/a\r\n";
    let mut parser = M3uParser::with_limits(crlf.as_bytes(), total_limits(crlf.len() as u64 - 1));
    assert!(matches!(parser.next(), Some(Ok(M3uItem::Entry(_)))));
    assert!(matches!(
        parser.next(),
        Some(Err(M3uError::TotalBytesExceeded { .. }))
    ));
    assert!(parser.next().is_none());
}

/// Serves `data` one byte at a time, failing with `Interrupted` `burst` times
/// before each byte.
struct FlakyReader {
    data: &'static [u8],
    burst: u32,
    pending: u32,
}

impl Read for FlakyReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pending > 0 {
            self.pending -= 1;
            return Err(io::ErrorKind::Interrupted.into());
        }
        self.pending = self.burst;
        match (self.data.split_first(), buf.first_mut()) {
            (Some((&byte, rest)), Some(slot)) => {
                *slot = byte;
                self.data = rest;
                Ok(1)
            }
            _ => Ok(0),
        }
    }
}

fn flaky(burst: u32) -> BufReader<FlakyReader> {
    BufReader::with_capacity(
        1,
        FlakyReader {
            data: b"https://example.invalid/1\n",
            burst,
            pending: burst,
        },
    )
}

#[test]
fn the_interrupt_counter_resets_after_a_successful_read() {
    // 64 in a row is tolerated, and it happens before every one of the 26
    // bytes: far more than 64 interrupts in total.
    let items: Vec<_> = M3uParser::new(flaky(64)).collect();
    assert_eq!(items.len(), 1, "{items:?}");
    assert!(matches!(items[0], Ok(M3uItem::Entry(_))));
}

#[test]
fn sixty_five_interrupts_in_a_row_are_too_many() {
    let mut parser = M3uParser::new(flaky(65));
    match parser.next() {
        Some(Err(error)) => assert_eq!(error.io_kind(), Some(io::ErrorKind::Interrupted)),
        other => panic!("expected an error, got {other:?}"),
    }
    assert!(parser.next().is_none());
}
