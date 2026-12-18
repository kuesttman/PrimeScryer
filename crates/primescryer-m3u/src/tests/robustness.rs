//! Pseudo-random input must never panic, hang, or unbalance the counters, and
//! the result must not depend on how the reader chunks the bytes.

use super::support::{Lcg, parse_chunked, parse_with};
use crate::M3uLimits;

const SEED: u64 = 0x0BAD_5EED_0000_0007;
const BLOCKS: usize = 2000;

const FRAGMENTS: &[&[u8]] = &[
    b"#EXTM3U",
    b"#EXTINF:-1 tvg-id=\"",
    b"\",",
    b"#EXTINF:",
    b"#EXTGRP:",
    b"#EXTVLCOPT:http-user-agent=",
    b"#EXTVLCOPT:http-referrer=",
    b"https://example.invalid/movie/user/pass/1.mkv",
    b"\n",
    b"\r\n",
    b"\r",
    b"\"",
    b",",
    b"=",
    b" ",
    b"\xff\xfe",
    b"\xEF\xBB\xBF",
    b"#",
    b"#EXT-X-VERSION:3",
    b"tvg-name=",
    b"group-title=",
];

const ALPHABET: &[u8] = b"#EXTINF:,=\" \r\nabc012-.";

fn block(rng: &mut Lcg, mode: u32) -> Vec<u8> {
    let mut bytes = Vec::new();
    match mode {
        0 => {
            for _ in 0..rng.below(2048) {
                bytes.push(rng.next_u32().to_le_bytes()[0]);
            }
        }
        1 => {
            for _ in 0..rng.below(300) {
                bytes.extend_from_slice(FRAGMENTS[rng.below(FRAGMENTS.len() as u32) as usize]);
            }
        }
        _ => {
            for _ in 0..rng.below(2048) {
                bytes.push(ALPHABET[rng.below(ALPHABET.len() as u32) as usize]);
            }
        }
    }
    bytes
}

fn limits_for(rng: &mut Lcg, index: usize) -> M3uLimits {
    if index.is_multiple_of(2) {
        return M3uLimits::default();
    }
    M3uLimits {
        max_line_bytes: rng.below(48) as usize,
        max_attributes: rng.below(4) as usize,
        max_attribute_value_bytes: rng.below(16) as usize,
        ..M3uLimits::default()
    }
}

#[test]
fn random_blocks_never_panic_and_counts_balance() {
    let mut rng = Lcg::new(SEED);
    let mut total_entries = 0u64;
    let mut total_rejected = 0u64;
    for index in 0..BLOCKS {
        let bytes = block(&mut rng, (index % 3) as u32);
        let limits = limits_for(&mut rng, index);
        // `parse_with` asserts the counters balance and match the items.
        let whole = parse_with(&bytes, limits);
        assert_eq!(whole.stats.bytes_read, bytes.len() as u64, "block {index}");
        total_entries += whole.stats.entries_accepted;
        total_rejected += whole.stats.entries_rejected;

        // The same bytes through one-byte and odd-sized buffers: same result.
        for capacity in [1, 3] {
            let chunked = parse_chunked(&bytes, capacity, limits);
            assert_eq!(
                chunked.items, whole.items,
                "block {index}, capacity {capacity}"
            );
            assert_eq!(
                chunked.stats, whole.stats,
                "block {index}, capacity {capacity}"
            );
        }
    }
    // The generators are structured enough to exercise both outcomes.
    assert!(total_entries > 0, "no block produced an entry");
    assert!(total_rejected > 0, "no block produced a rejection");
}
