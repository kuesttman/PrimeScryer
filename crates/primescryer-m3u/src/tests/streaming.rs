//! A generated playlist of 200 000 entries read through a `BufReader`: the
//! parser must pull only what the current entry needs, plus one buffer.

use std::cell::Cell;
use std::io::{self, BufReader, Read};
use std::rc::Rc;

use super::support::Lcg;
use crate::{M3uItem, M3uParser, RejectReason};

const SEED: u64 = 0x5EED_0000_0000_0001;
const ENTRIES: u64 = 200_000;
const BUFFER: usize = 8192;
const HEADER: &str = "#EXTM3U\n";

/// Every 1000th entry has no URL line (rejected when the next one starts).
fn is_urlless(index: u64) -> bool {
    index % 1000 == 999
}

/// Every 5000th entry is preceded by an over-long comment line.
fn has_long_comment(index: u64) -> bool {
    index % 5000 == 2500
}

/// Text of entry `index`; a pure function of the index, so the test can
/// recompute the byte offsets without keeping the playlist.
fn entry_text(index: u64) -> String {
    let mut rng = Lcg::new(SEED.wrapping_add(index.wrapping_mul(0x9E37_79B9)));
    let eol = ["\n", "\r\n", "\r"][rng.below(3) as usize];
    let mut text = String::new();
    if has_long_comment(index) {
        text.push_str("# ");
        text.push_str(&"x".repeat(70_000));
        text.push_str(eol);
    }
    text.push_str(&format!(
        "#EXTINF:-1 tvg-id=\"id{index}\" tvg-name=\"Name {index}\" group-title=\"Group {}\",Title {index}{eol}",
        rng.below(7)
    ));
    if !is_urlless(index) {
        let url = match rng.below(3) {
            0 => format!("https://example.invalid/live/user/pass/{index}.ts"),
            1 => format!("https://example.invalid/movie/user/pass/{index}.mkv"),
            _ => format!("https://example.invalid/series/user/pass/{index}.mp4"),
        };
        text.push_str(&url);
        text.push_str(eol);
    }
    text
}

/// Produces the playlist on demand and reports how many bytes it has handed out.
struct SyntheticPlaylist {
    next_index: u64,
    pending: Vec<u8>,
    pending_pos: usize,
    produced: Rc<Cell<u64>>,
}

impl Read for SyntheticPlaylist {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let mut written = 0;
        while written < out.len() {
            if self.pending_pos >= self.pending.len() {
                if self.next_index >= ENTRIES {
                    break;
                }
                self.pending = entry_text(self.next_index).into_bytes();
                self.pending_pos = 0;
                self.next_index += 1;
            }
            let n = (out.len() - written).min(self.pending.len() - self.pending_pos);
            out[written..written + n]
                .copy_from_slice(&self.pending[self.pending_pos..self.pending_pos + n]);
            written += n;
            self.pending_pos += n;
        }
        self.produced.set(self.produced.get() + written as u64);
        Ok(written)
    }
}

#[test]
fn two_hundred_thousand_entries_stream_in_bounded_memory() {
    let produced = Rc::new(Cell::new(0));
    let source = SyntheticPlaylist {
        next_index: 0,
        pending: HEADER.as_bytes().to_vec(),
        pending_pos: 0,
        produced: Rc::clone(&produced),
    };
    let mut parser = M3uParser::new(BufReader::with_capacity(BUFFER, source));

    // Offset (in the generated text) where the entry with `covered_through`
    // ended, recomputed on the fly from the pure generator.
    let mut covered_through = 0u64;
    let mut end_offset = HEADER.len() as u64;
    let mut seen = 0u64;
    let mut worst_lead = 0u64;

    for item in &mut parser {
        let M3uItem::Entry(entry) = item.expect("the generator never fails") else {
            continue;
        };
        seen += 1;
        let index: u64 = entry
            .title
            .strip_prefix("Title ")
            .and_then(|digits| digits.parse().ok())
            .expect("synthetic titles carry their index");
        while covered_through <= index {
            end_offset += entry_text(covered_through).len() as u64;
            covered_through += 1;
        }
        // The parser has consumed up to the end of this entry; the reader may
        // be ahead by at most one buffer.
        let lead = produced.get().saturating_sub(end_offset);
        worst_lead = worst_lead.max(lead);
        assert!(
            lead <= BUFFER as u64,
            "entry {index}: reader is {lead} bytes ahead of the parser (buffer {BUFFER})"
        );
    }

    let urlless = ENTRIES / 1000;
    let long_comments = ENTRIES / 5000;
    let accepted = ENTRIES - urlless;
    let stats = parser.stats();
    assert_eq!(seen, accepted);
    assert_eq!(stats.entries_accepted, accepted);
    assert_eq!(stats.rejected(RejectReason::ExtinfWithoutUrl), urlless);
    assert_eq!(stats.rejected(RejectReason::LineTooLong), long_comments);
    assert_eq!(stats.entries_rejected, urlless + long_comments);
    assert_eq!(stats.header_lines, 1);
    assert_eq!(stats.lines_accepted, accepted * 2);
    assert_eq!(stats.lines_rejected, urlless + long_comments);
    assert_eq!(stats.lines_read, 1 + accepted * 2 + urlless + long_comments);
    assert!(stats.is_balanced(), "{stats:?}");
    assert_eq!(stats.bytes_read, produced.get(), "everything was consumed");
    assert!(worst_lead > 0, "the check must have had something to bound");
}
