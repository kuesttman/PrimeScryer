//! Shared helpers: a seeded LCG and parse-to-completion wrappers.

use std::io::BufReader;

use crate::{M3uEntry, M3uHeader, M3uItem, M3uLimits, M3uParser, M3uStats, Rejection};

/// Small linear congruential generator, so every run sees the same bytes.
pub(super) struct Lcg(u64);

impl Lcg {
    pub(super) fn new(seed: u64) -> Self {
        let mut lcg = Self(seed);
        // Adjacent seeds start correlated; spin a little.
        lcg.next_u32();
        lcg.next_u32();
        lcg
    }

    pub(super) fn next_u32(&mut self) -> u32 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) as u32
    }

    /// Value in `0..bound` (`bound` must be non-zero).
    pub(super) fn below(&mut self, bound: u32) -> u32 {
        self.next_u32() % bound
    }
}

pub(super) struct Parsed {
    pub(super) items: Vec<M3uItem>,
    pub(super) stats: M3uStats,
}

impl Parsed {
    pub(super) fn entries(&self) -> Vec<&M3uEntry> {
        self.items
            .iter()
            .filter_map(|item| match item {
                M3uItem::Entry(entry) => Some(entry.as_ref()),
                _ => None,
            })
            .collect()
    }

    pub(super) fn rejections(&self) -> Vec<Rejection> {
        self.items
            .iter()
            .filter_map(|item| match item {
                M3uItem::Rejected(rejection) => Some(*rejection),
                _ => None,
            })
            .collect()
    }

    pub(super) fn header(&self) -> Option<&M3uHeader> {
        self.items.iter().find_map(|item| match item {
            M3uItem::Header(header) => Some(header),
            _ => None,
        })
    }
}

pub(super) fn parse(input: &[u8]) -> Parsed {
    parse_with(input, M3uLimits::default())
}

pub(super) fn parse_with(input: &[u8], limits: M3uLimits) -> Parsed {
    finish(M3uParser::with_limits(input, limits))
}

/// Same input through a `BufReader` of `capacity` bytes, to move buffer
/// boundaries (and `\r\n` splits) around.
pub(super) fn parse_chunked(input: &[u8], capacity: usize, limits: M3uLimits) -> Parsed {
    finish(M3uParser::with_limits(
        BufReader::with_capacity(capacity, input),
        limits,
    ))
}

fn finish<R: std::io::BufRead>(mut parser: M3uParser<R>) -> Parsed {
    let mut items = Vec::new();
    for item in &mut parser {
        items.push(item.expect("reading from memory cannot fail"));
    }
    let stats = parser.stats().clone();
    assert!(stats.is_balanced(), "unbalanced stats: {stats:?}");
    let accepted = items
        .iter()
        .filter(|item| matches!(item, M3uItem::Entry(_)))
        .count() as u64;
    let rejected = items
        .iter()
        .filter(|item| matches!(item, M3uItem::Rejected(_)))
        .count() as u64;
    assert_eq!(stats.entries_accepted, accepted, "accepted counter");
    assert_eq!(stats.entries_rejected, rejected, "rejected counter");
    Parsed { items, stats }
}
