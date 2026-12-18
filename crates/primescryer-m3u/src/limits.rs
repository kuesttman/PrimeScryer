//! Configurable bounds that keep the parser's memory proportional to one entry.

/// Hard ceiling for [`M3uLimits::max_attributes`], whatever the caller asks for.
///
/// Duplicate detection scans the extra attributes of the current entry, so the
/// ceiling keeps that scan small even when a caller raises the limit.
pub(crate) const MAX_ATTRIBUTES_HARD_CAP: usize = 256;

/// Bounds applied while parsing. Every default is safe for untrusted input.
///
/// A line over [`max_line_bytes`](Self::max_line_bytes) is discarded without
/// storing its excess and counts as a rejection. An attribute that does not fit
/// the other two limits is dropped, the entry itself is kept, and the drop is
/// counted in [`M3uStats::attributes_dropped`](crate::M3uStats::attributes_dropped).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct M3uLimits {
    /// Longest accepted line in bytes, terminator excluded. Default 64 KiB.
    pub max_line_bytes: usize,
    /// Most attributes kept per entry (the four known ones count too). Values
    /// above 256 are lowered to 256. Default 64.
    pub max_attributes: usize,
    /// Longest accepted attribute value, and longest `#EXTGRP` or
    /// `#EXTVLCOPT` value, in bytes. Default 4096.
    pub max_attribute_value_bytes: usize,
    /// Most bytes consumed from the reader in total. A reader that never ends,
    /// or a line that never terminates, stops here with
    /// [`M3uError::TotalBytesExceeded`](crate::M3uError::TotalBytesExceeded).
    /// Default 1 GiB. The parser sets no time limit: the caller imposes the
    /// deadline (for instance in the reader it passes in).
    pub max_total_bytes: u64,
}

impl Default for M3uLimits {
    fn default() -> Self {
        Self {
            max_line_bytes: 64 * 1024,
            max_attributes: 64,
            max_attribute_value_bytes: 4096,
            max_total_bytes: 1 << 30,
        }
    }
}

impl M3uLimits {
    /// The attribute limit after applying [`MAX_ATTRIBUTES_HARD_CAP`].
    pub(crate) fn effective_max_attributes(&self) -> usize {
        self.max_attributes.min(MAX_ATTRIBUTES_HARD_CAP)
    }
}
