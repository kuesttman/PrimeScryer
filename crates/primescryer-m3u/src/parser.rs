//! The streaming parser: a line-oriented state machine with one open entry.

use std::borrow::Cow;
use std::collections::VecDeque;
use std::fmt;
use std::io::BufRead;
use std::iter::FusedIterator;

use crate::attrs::{self, Attributes, Extinf};
use crate::classify::classify;
use crate::entry::{M3uEntry, M3uHeader, M3uItem, RequestHints};
use crate::error::M3uError;
use crate::limits::M3uLimits;
use crate::reader::{LineRead, LineReader, ReadFailure};
use crate::stats::{M3uStats, RejectReason, Rejection, bump};
use crate::title::parse_title;
use crate::url::SecretUrl;

/// Streaming parser over any [`BufRead`]. It is an iterator of
/// `Result<M3uItem, M3uError>`.
///
/// Memory is proportional to one entry (bounded by
/// [`M3uLimits::max_line_bytes`] per line), never to the playlist. Bad input
/// never stops the iteration: it becomes an [`M3uItem::Rejected`] and a counter.
/// Only a reader failure, or more than
/// [`M3uLimits::max_total_bytes`] bytes, ends it, with one [`M3uError`]
/// followed by `None`. The parser has no clock: a reader that stalls blocks
/// `next()`, so the caller imposes the deadline (in the reader it passes in).
///
/// Input rules:
/// - a UTF-8 BOM at the start of any line (concatenated lists) and leading
///   spaces or tabs are skipped before the line limit applies; `\n`, `\r\n` and a lone `\r` end a line;
/// - bytes that are not valid UTF-8 are replaced with U+FFFD;
/// - a missing `#EXTM3U` is fine; unknown `#` lines are ignored and counted;
/// - the first line that does not start with `#` after an `#EXTINF` is the URL
///   and closes the entry; a URL with no `#EXTINF` before it is accepted with an
///   empty title (`has_extinf == false`);
/// - an `#EXTINF` followed by another `#EXTINF` (or by the end of the input)
///   is rejected as [`RejectReason::ExtinfWithoutUrl`];
/// - a URL without a valid authority is rejected as
///   [`RejectReason::UrlInvalid`], and one whose scheme is not `http` or
///   `https` as [`RejectReason::UrlSchemeUnsupported`]; nothing is resolved or
///   contacted;
/// - a line over the limit is rejected as [`RejectReason::LineTooLong`], once,
///   and the entry it belonged to is dropped with it (the pending metadata
///   never moves to the next entry); a plain `#` comment is the only overlong
///   line that leaves the pending entry alone.
pub struct M3uParser<R> {
    reader: LineReader<R>,
    limits: M3uLimits,
    stats: M3uStats,
    header_seen: bool,
    open: Option<EntryBuilder>,
    queue: VecDeque<M3uItem>,
    line_buf: Vec<u8>,
    line_no: u64,
    done: bool,
}

/// Entry under construction.
///
/// `Debug` shows line numbers and flags only: the rest comes from the list.
struct EntryBuilder {
    first_line: u64,
    /// Lines consumed by this entry so far.
    lines: u64,
    /// Already rejected (its `#EXTINF` was too long); the URL that closes it is
    /// dropped without a second rejection.
    poisoned: bool,
    extinf: Option<Extinf>,
    extgrp: Option<String>,
    hints: RequestHints,
}

impl fmt::Debug for EntryBuilder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EntryBuilder")
            .field("first_line", &self.first_line)
            .field("lines", &self.lines)
            .field("poisoned", &self.poisoned)
            .field("has_extinf", &self.extinf.is_some())
            .field("has_extgrp", &self.extgrp.is_some())
            .finish_non_exhaustive()
    }
}

impl EntryBuilder {
    fn new(first_line: u64) -> Self {
        Self {
            first_line,
            lines: 0,
            poisoned: false,
            extinf: None,
            extgrp: None,
            hints: RequestHints::default(),
        }
    }
}

impl<R: BufRead> M3uParser<R> {
    /// Parser with the default [`M3uLimits`].
    pub fn new(reader: R) -> Self {
        Self::with_limits(reader, M3uLimits::default())
    }

    /// Parser with explicit limits.
    pub fn with_limits(reader: R, limits: M3uLimits) -> Self {
        Self {
            reader: LineReader::new(reader),
            limits,
            stats: M3uStats::default(),
            header_seen: false,
            open: None,
            queue: VecDeque::new(),
            line_buf: Vec::new(),
            line_no: 0,
            done: false,
        }
    }

    /// The limits in use.
    pub fn limits(&self) -> &M3uLimits {
        &self.limits
    }

    /// Counters so far. See [`M3uStats`] for the identity that holds at the end.
    pub fn stats(&self) -> &M3uStats {
        &self.stats
    }

    fn on_line(&mut self, raw: &[u8], overlong: bool) {
        bump(&mut self.stats.lines_read, 1);
        self.line_no = self.stats.lines_read;
        let decoded = String::from_utf8_lossy(raw);
        if matches!(decoded, Cow::Owned(_)) {
            bump(&mut self.stats.invalid_utf8_lines, 1);
        }
        let text = decoded.trim();
        if overlong {
            self.on_overlong(text);
        } else if text.is_empty() {
            bump(&mut self.stats.blank_lines, 1);
        } else if text.starts_with('#') {
            self.on_directive(text);
        } else {
            self.on_url_line(text);
        }
    }

    /// `prefix` is the first `max_line_bytes` of a line that was too long,
    /// after the reader trimmed leading blanks and any BOM.
    ///
    /// Recovery policy, one `LineTooLong` event per entry that loses a line:
    /// - an `#EXTINF` loses its entry: the entry is poisoned, so the URL that
    ///   would close it is dropped too (an `#EXTINF` still open before it is
    ///   rejected on its own as `ExtinfWithoutUrl`);
    /// - another `#EXT…` directive (it may have been `#EXTGRP` or
    ///   `#EXTVLCOPT`) poisons the pending entry, so its metadata cannot be
    ///   lost silently and its URL cannot be attached to the wrong entry;
    /// - a plain `#` comment leaves the pending entry alone;
    /// - anything else (a URL, or a prefix that says nothing after trimming)
    ///   ends the pending entry as rejected: its URL line was the lost one.
    fn on_overlong(&mut self, prefix: &str) {
        let line_no = self.line_no;
        match overlong_kind(prefix) {
            OverlongKind::Extinf => {
                let mut builder = match self.open.take() {
                    Some(builder) if builder.extinf.is_none() && !builder.poisoned => builder,
                    Some(previous) => {
                        self.reject_builder(previous, RejectReason::ExtinfWithoutUrl);
                        EntryBuilder::new(line_no)
                    }
                    None => EntryBuilder::new(line_no),
                };
                builder.poisoned = true;
                builder.lines = builder.lines.saturating_add(1);
                self.open = Some(builder);
            }
            OverlongKind::Directive => {
                let mut builder = self
                    .open
                    .take()
                    .unwrap_or_else(|| EntryBuilder::new(line_no));
                let counted = builder.poisoned;
                builder.poisoned = true;
                builder.lines = builder.lines.saturating_add(1);
                self.open = Some(builder);
                if counted {
                    return;
                }
            }
            OverlongKind::Comment => bump(&mut self.stats.lines_rejected, 1),
            OverlongKind::Ambiguous => match self.open.take() {
                Some(mut builder) => {
                    builder.lines = builder.lines.saturating_add(1);
                    bump(&mut self.stats.lines_rejected, builder.lines);
                    if builder.poisoned {
                        // This entry already has its `LineTooLong` event.
                        return;
                    }
                }
                None => bump(&mut self.stats.lines_rejected, 1),
            },
        }
        self.record_rejection(RejectReason::LineTooLong, line_no);
    }

    fn on_directive(&mut self, text: &str) {
        if let Some(rest) = header_rest(text) {
            self.on_header(rest);
        } else if let Some(body) = strip_prefix_ci(text, "#EXTINF:") {
            self.on_extinf(body);
        } else if let Some(body) = strip_prefix_ci(text, "#EXTGRP:") {
            self.on_extgrp(body);
        } else if let Some(body) = strip_prefix_ci(text, "#EXTVLCOPT:") {
            self.on_vlcopt(body);
        } else {
            if strip_prefix_ci(text, "#EXT-X-").is_some() {
                bump(&mut self.stats.hls_tags, 1);
            }
            bump(&mut self.stats.ignored_directives, 1);
        }
    }

    fn on_header(&mut self, rest: &str) {
        bump(&mut self.stats.header_lines, 1);
        if self.header_seen {
            return;
        }
        self.header_seen = true;
        let parsed = attrs::parse_header_attributes(rest, &self.limits);
        bump(&mut self.stats.attributes_dropped, parsed.dropped);
        let mut epg_url = None;
        let mut attributes = Vec::new();
        let mut extras = parsed.attributes.extras;
        // The four known keys have no meaning on the header; keep them as plain
        // attributes so nothing is lost.
        for (key, value) in [
            ("tvg-id", parsed.attributes.tvg_id),
            ("tvg-name", parsed.attributes.tvg_name),
            ("tvg-logo", parsed.attributes.tvg_logo),
            ("group-title", parsed.attributes.group_title),
        ] {
            if let Some(value) = value {
                extras.push((key.to_owned(), value));
            }
        }
        for (key, value) in extras {
            if epg_url.is_none() && (key == "url-tvg" || key == "x-tvg-url") {
                epg_url = Some(SecretUrl::new(value));
            } else {
                attributes.push((key, value));
            }
        }
        self.queue.push_back(M3uItem::Header(M3uHeader {
            epg_url,
            attributes,
        }));
    }

    fn on_extinf(&mut self, body: &str) {
        let parsed = attrs::parse_extinf(body, &self.limits);
        bump(&mut self.stats.attributes_dropped, parsed.dropped);
        if parsed.malformed {
            bump(&mut self.stats.malformed_extinf, 1);
        }
        if parsed.tolerated_comma {
            bump(&mut self.stats.tolerated_extinf, 1);
        }
        let line_no = self.line_no;
        let mut builder = match self.open.take() {
            Some(builder) if builder.extinf.is_none() && !builder.poisoned => builder,
            Some(previous) => {
                self.reject_builder(previous, RejectReason::ExtinfWithoutUrl);
                EntryBuilder::new(line_no)
            }
            None => EntryBuilder::new(line_no),
        };
        builder.lines = builder.lines.saturating_add(1);
        builder.extinf = Some(parsed);
        self.open = Some(builder);
    }

    fn on_extgrp(&mut self, body: &str) {
        let value = body.trim();
        if value.is_empty() {
            bump(&mut self.stats.ignored_directives, 1);
            return;
        }
        if value.len() > self.limits.max_attribute_value_bytes {
            bump(&mut self.stats.attributes_dropped, 1);
            bump(&mut self.stats.ignored_directives, 1);
            return;
        }
        let builder = self.metadata_builder();
        builder.lines = builder.lines.saturating_add(1);
        builder.extgrp = Some(value.to_owned());
    }

    fn on_vlcopt(&mut self, body: &str) {
        let Some((name, value)) = body.split_once('=') else {
            bump(&mut self.stats.ignored_directives, 1);
            return;
        };
        let name = name.trim().to_ascii_lowercase();
        let is_agent = name == "http-user-agent";
        let is_referrer = name == "http-referrer" || name == "http-referer";
        let value = value.trim();
        let value = value
            .strip_prefix('"')
            .and_then(|inner| inner.strip_suffix('"'))
            .unwrap_or(value);
        if !(is_agent || is_referrer) || value.is_empty() {
            bump(&mut self.stats.ignored_directives, 1);
            return;
        }
        if value.len() > self.limits.max_attribute_value_bytes {
            bump(&mut self.stats.attributes_dropped, 1);
            bump(&mut self.stats.ignored_directives, 1);
            return;
        }
        let builder = self.metadata_builder();
        builder.lines = builder.lines.saturating_add(1);
        if is_agent {
            builder.hints.user_agent = Some(value.to_owned());
        } else {
            builder.hints.referrer = Some(SecretUrl::new(value));
        }
    }

    /// Open entry that metadata lines attach to, created if there is none.
    fn metadata_builder(&mut self) -> &mut EntryBuilder {
        let line_no = self.line_no;
        self.open.get_or_insert_with(|| EntryBuilder::new(line_no))
    }

    fn on_url_line(&mut self, url_text: &str) {
        let line_no = self.line_no;
        let mut builder = self
            .open
            .take()
            .unwrap_or_else(|| EntryBuilder::new(line_no));
        builder.lines = builder.lines.saturating_add(1);
        self.finish_entry(builder, url_text);
    }

    fn finish_entry(&mut self, builder: EntryBuilder, url_text: &str) {
        if builder.poisoned {
            bump(&mut self.stats.lines_rejected, builder.lines);
            return;
        }
        let url = SecretUrl::new(url_text);
        let url_facts = match url.facts() {
            Some(facts) if facts.scheme_accepted => facts,
            Some(_) => {
                self.reject_builder(builder, RejectReason::UrlSchemeUnsupported);
                return;
            }
            None => {
                self.reject_builder(builder, RejectReason::UrlInvalid);
                return;
            }
        };
        let has_extinf = builder.extinf.is_some();
        let extinf = builder.extinf.unwrap_or_else(|| Extinf {
            duration_secs: None,
            title: String::new(),
            attributes: Attributes::default(),
            dropped: 0,
            malformed: false,
            tolerated_comma: false,
        });
        let title_info = parse_title(&extinf.title);
        let group = extinf
            .attributes
            .group_title
            .as_deref()
            .or(builder.extgrp.as_deref());
        let classification = classify(&title_info, group, &url_facts);
        let entry = M3uEntry {
            line: builder.first_line,
            has_extinf,
            duration_secs: extinf.duration_secs,
            title: extinf.title,
            tvg_id: extinf.attributes.tvg_id,
            tvg_name: extinf.attributes.tvg_name,
            tvg_logo: extinf.attributes.tvg_logo.map(SecretUrl::new),
            group_title: extinf.attributes.group_title,
            extgrp: builder.extgrp,
            extra_attributes: extinf.attributes.extras,
            request_hints: builder.hints,
            url,
            url_facts,
            title_info,
            classification,
        };
        bump(&mut self.stats.lines_accepted, builder.lines);
        bump(&mut self.stats.entries_accepted, 1);
        self.queue.push_back(M3uItem::Entry(Box::new(entry)));
    }

    /// Closes a builder as rejected. The event is skipped for a poisoned one,
    /// whose rejection was already counted.
    fn reject_builder(&mut self, builder: EntryBuilder, reason: RejectReason) {
        bump(&mut self.stats.lines_rejected, builder.lines);
        if !builder.poisoned {
            self.record_rejection(reason, builder.first_line);
        }
    }

    fn record_rejection(&mut self, reason: RejectReason, line: u64) {
        self.stats.add_rejection(reason);
        self.queue
            .push_back(M3uItem::Rejected(Rejection { line, reason }));
    }

    /// End of input: settle the entry that is still open.
    fn finish(&mut self) {
        let Some(builder) = self.open.take() else {
            return;
        };
        if builder.poisoned || builder.extinf.is_some() {
            self.reject_builder(builder, RejectReason::ExtinfWithoutUrl);
        } else {
            // Metadata with no `#EXTINF` and no URL: nothing to build.
            bump(&mut self.stats.ignored_directives, builder.lines);
        }
    }
}

impl<R: BufRead> Iterator for M3uParser<R> {
    type Item = Result<M3uItem, M3uError>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some(item) = self.queue.pop_front() {
                return Some(Ok(item));
            }
            if self.done {
                return None;
            }
            let mut buf = std::mem::take(&mut self.line_buf);
            let read = self.reader.read_line(
                &mut buf,
                self.limits.max_line_bytes,
                self.limits.max_total_bytes,
            );
            self.stats.bytes_read = self.reader.bytes_read();
            match read {
                Ok(LineRead::Eof) => {
                    self.finish();
                    self.done = true;
                }
                Ok(LineRead::Line) => self.on_line(&buf, false),
                Ok(LineRead::Overlong) => self.on_line(&buf, true),
                Err(failure) => {
                    self.done = true;
                    self.line_buf = buf;
                    return Some(Err(match failure {
                        ReadFailure::Io(error) => M3uError::Read(error),
                        ReadFailure::TotalLimit => M3uError::TotalBytesExceeded {
                            limit: self.limits.max_total_bytes,
                        },
                    }));
                }
            }
            self.line_buf = buf;
        }
    }
}

impl<R: BufRead> FusedIterator for M3uParser<R> {}

/// `#EXTM3U` alone or followed by whitespace; returns what follows.
fn header_rest(text: &str) -> Option<&str> {
    let rest = strip_prefix_ci(text, "#EXTM3U")?;
    if rest.is_empty() || rest.starts_with(char::is_whitespace) {
        Some(rest)
    } else {
        None
    }
}

/// What a line that exceeded the limit looked like from its retained prefix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OverlongKind {
    Extinf,
    Directive,
    Comment,
    Ambiguous,
}

fn overlong_kind(prefix: &str) -> OverlongKind {
    if strip_prefix_ci(prefix, "#EXTINF")
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(':'))
    {
        return OverlongKind::Extinf;
    }
    if !prefix.starts_with('#') {
        return OverlongKind::Ambiguous;
    }
    // `#EXTM3U` and HLS tags carry no entry metadata.
    if header_rest(prefix).is_some() || strip_prefix_ci(prefix, "#EXT-X-").is_some() {
        return OverlongKind::Comment;
    }
    // A prefix no longer than `#EXT` could still become one.
    if prefix.len() <= 4 {
        let could_be_directive = "#EXT"
            .get(..prefix.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(prefix));
        return if could_be_directive {
            OverlongKind::Directive
        } else {
            OverlongKind::Comment
        };
    }
    if strip_prefix_ci(prefix, "#EXT").is_some() {
        OverlongKind::Directive
    } else {
        OverlongKind::Comment
    }
}

/// ASCII case-insensitive `strip_prefix`; `prefix` must be ASCII.
fn strip_prefix_ci<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let head = text.get(..prefix.len())?;
    if head.eq_ignore_ascii_case(prefix) {
        text.get(prefix.len()..)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn internal_debug_never_prints_text_from_the_list() {
        let limits = M3uLimits::default();
        let extinf = attrs::parse_extinf(
            "-1 tvg-id=\"LEAKID\" x-leakkey=\"LEAKVALUE\",LEAKTITLE",
            &limits,
        );
        let header = attrs::parse_header_attributes("tvg-id=\"LEAKID\"", &limits);
        let mut builder = EntryBuilder::new(3);
        builder.extgrp = Some("LEAKEXTGRP".to_owned());
        builder.extinf = Some(extinf.clone());
        for output in [
            format!("{extinf:?}"),
            format!("{extinf:#?}"),
            format!("{:?}", extinf.attributes),
            format!("{:?}", header.attributes),
            format!("{builder:?}"),
            format!("{builder:#?}"),
        ] {
            assert!(!output.contains("LEAK"), "{output}");
        }
        assert!(format!("{builder:?}").contains("first_line: 3"));
        assert!(format!("{extinf:?}").contains("title_len: 9"));
    }
}
