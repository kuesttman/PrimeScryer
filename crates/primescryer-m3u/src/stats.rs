//! Rejection reasons and the counters accumulated while parsing.

/// Why a line or an entry was rejected. Rejections never stop the parse.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum RejectReason {
    /// A line was longer than [`M3uLimits::max_line_bytes`](crate::M3uLimits).
    LineTooLong,
    /// An `#EXTINF` was followed by another `#EXTINF`, or the input ended,
    /// before any URL line closed the entry.
    ExtinfWithoutUrl,
    /// The URL line is not an absolute URL with a valid authority (host and
    /// port). An authority that is only ambiguous (an `@` after it, a
    /// backslash in it) is accepted without a known host.
    UrlInvalid,
    /// The URL scheme is not `http` or `https`.
    UrlSchemeUnsupported,
}

impl RejectReason {
    /// Every reason, in the order of [`index`](Self::index).
    pub(crate) const ALL: [RejectReason; 4] = [
        Self::LineTooLong,
        Self::ExtinfWithoutUrl,
        Self::UrlInvalid,
        Self::UrlSchemeUnsupported,
    ];

    /// Number of reasons.
    pub(crate) const COUNT: usize = Self::ALL.len();

    /// Stable `SCREAMING_SNAKE` code. A released code is never renamed or reused.
    pub const fn as_code(self) -> &'static str {
        match self {
            Self::LineTooLong => "M3U_LINE_TOO_LONG",
            Self::ExtinfWithoutUrl => "M3U_EXTINF_WITHOUT_URL",
            Self::UrlInvalid => "M3U_URL_INVALID",
            Self::UrlSchemeUnsupported => "M3U_URL_SCHEME_UNSUPPORTED",
        }
    }

    /// Position of the reason in `ALL` and in the stats array.
    pub(crate) const fn index(self) -> usize {
        self as usize
    }
}

/// A rejection reported in the item stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rejection {
    /// 1-based number of the first line of the rejected entry, or of the line
    /// itself for [`RejectReason::LineTooLong`].
    pub line: u64,
    /// Why it was rejected.
    pub reason: RejectReason,
}

/// Counters accumulated while parsing, readable at any time from
/// [`M3uParser::stats`](crate::M3uParser::stats).
///
/// # Line accounting
///
/// Every physical line lands in exactly one bucket, so once the iterator has
/// returned `None` (end of input, not an I/O error):
///
/// ```text
/// lines_read == lines_accepted + lines_rejected + lines_ignored()
/// lines_ignored() == blank_lines + header_lines + ignored_directives
/// ```
///
/// [`is_balanced`](Self::is_balanced) checks it. `lines_accepted` and
/// `lines_rejected` count all the lines of the entries that were accepted or
/// rejected (`#EXTINF`, `#EXTGRP`, `#EXTVLCOPT` and the URL). While an entry is
/// still open the identity does not hold yet.
///
/// `entries_rejected` counts rejection events, one per
/// [`Rejection`], and equals the sum of `rejected_by_reason`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct M3uStats {
    /// Bytes consumed from the reader, line terminators included.
    pub bytes_read: u64,
    /// Physical lines read, blank ones included.
    pub lines_read: u64,
    /// Lines that belong to an accepted entry.
    pub lines_accepted: u64,
    /// Lines that belong to a rejected entry or were too long.
    pub lines_rejected: u64,
    /// Blank lines.
    pub blank_lines: u64,
    /// `#EXTM3U` lines.
    pub header_lines: u64,
    /// `#` lines that do not belong to an entry: unknown directives, ignored
    /// `#EXTVLCOPT` options and metadata left without a URL at the end.
    pub ignored_directives: u64,
    /// Entries accepted.
    pub entries_accepted: u64,
    /// Rejection events (see the type docs).
    pub entries_rejected: u64,
    /// Rejection events per reason, indexed by `RejectReason::index`; read
    /// them through [`rejected`](Self::rejected).
    pub(crate) rejected_by_reason: [u64; RejectReason::COUNT],
    /// Attributes dropped for being too many, too long, empty-keyed or repeated.
    pub attributes_dropped: u64,
    /// `#EXTINF` lines that needed recovery: unclosed quote or no title comma.
    pub malformed_extinf: u64,
    /// `#EXTINF` lines accepted with a tolerated comma between the duration and
    /// quoted attributes (`#EXTINF:-1,key="value", Title`).
    pub tolerated_extinf: u64,
    /// Lines that contained bytes that are not valid UTF-8.
    pub invalid_utf8_lines: u64,
    /// `#EXT-X-` lines seen. Also counted in `ignored_directives`. A playlist
    /// with any of them is an HLS manifest, not a catalog.
    pub hls_tags: u64,
}

impl M3uStats {
    /// Rejection events for one reason.
    pub fn rejected(&self, reason: RejectReason) -> u64 {
        self.rejected_by_reason
            .get(reason.index())
            .copied()
            .unwrap_or(0)
    }

    /// Lines that carry no entry: blank, header and ignored directives.
    pub fn lines_ignored(&self) -> u64 {
        self.blank_lines
            .saturating_add(self.header_lines)
            .saturating_add(self.ignored_directives)
    }

    /// Whether the line identity in the type docs holds. Only meaningful once
    /// the iterator has finished.
    pub fn is_balanced(&self) -> bool {
        self.lines_read
            == self
                .lines_accepted
                .saturating_add(self.lines_rejected)
                .saturating_add(self.lines_ignored())
            && self.entries_rejected
                == self
                    .rejected_by_reason
                    .iter()
                    .fold(0u64, |total, count| total.saturating_add(*count))
    }

    /// Whether any `#EXT-X-` tag was seen, which marks an HLS manifest.
    pub fn looks_like_hls_manifest(&self) -> bool {
        self.hls_tags > 0
    }

    pub(crate) fn add_rejection(&mut self, reason: RejectReason) {
        self.entries_rejected = self.entries_rejected.saturating_add(1);
        if let Some(slot) = self.rejected_by_reason.get_mut(reason.index()) {
            *slot = slot.saturating_add(1);
        }
    }
}

/// Saturating `counter += by`.
pub(crate) fn bump(counter: &mut u64, by: u64) {
    *counter = counter.saturating_add(by);
}
