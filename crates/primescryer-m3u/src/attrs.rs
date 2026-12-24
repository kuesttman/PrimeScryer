//! `#EXTINF` and `#EXTM3U` attribute scanning.
//!
//! One forward pass over the line; every index lands on an ASCII delimiter or on
//! the end of the text, so slicing never splits a character.

use std::fmt;

use crate::limits::M3uLimits;

/// Longest attribute key kept, in bytes.
const MAX_KEY_BYTES: usize = 64;

/// Attributes of one entry or header, already bounded by the limits.
///
/// `Debug` shows counts only: every value comes from the list.
#[derive(Default, Clone, PartialEq, Eq)]
pub(crate) struct Attributes {
    pub(crate) tvg_id: Option<String>,
    pub(crate) tvg_name: Option<String>,
    pub(crate) tvg_logo: Option<String>,
    pub(crate) group_title: Option<String>,
    /// Lowercased key and raw value, in order of appearance.
    pub(crate) extras: Vec<(String, String)>,
}

impl fmt::Debug for Attributes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Attributes")
            .field("stored", &self.stored_count())
            .finish_non_exhaustive()
    }
}

impl Attributes {
    fn stored_count(&self) -> usize {
        [
            &self.tvg_id,
            &self.tvg_name,
            &self.tvg_logo,
            &self.group_title,
        ]
        .iter()
        .filter(|slot| slot.is_some())
        .count()
            + self.extras.len()
    }
}

/// Parsed `#EXTINF:` body.
///
/// `Debug` shows lengths and counts only: the title and the attributes come
/// from the list.
#[derive(Clone, PartialEq)]
pub(crate) struct Extinf {
    pub(crate) duration_secs: Option<f64>,
    pub(crate) title: String,
    pub(crate) attributes: Attributes,
    pub(crate) dropped: u64,
    /// An unclosed quote was recovered, or no title comma was found.
    pub(crate) malformed: bool,
    /// A comma sat between the duration and quoted `key="value"` attributes
    /// (`#EXTINF:-1,tvg-name="...", Title`) and was tolerated.
    pub(crate) tolerated_comma: bool,
}

impl fmt::Debug for Extinf {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Extinf")
            .field("duration_secs", &self.duration_secs)
            .field("title_len", &self.title.len())
            .field("attributes", &self.attributes)
            .field("dropped", &self.dropped)
            .field("malformed", &self.malformed)
            .field("tolerated_comma", &self.tolerated_comma)
            .finish()
    }
}

/// Parsed attributes of an `#EXTM3U` line.
pub(crate) struct HeaderAttributes {
    pub(crate) attributes: Attributes,
    pub(crate) dropped: u64,
}

struct Scan {
    attributes: Attributes,
    title: Option<String>,
    dropped: u64,
    malformed: bool,
}

/// How the attribute list ends and what a comma means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// `#EXTINF`: a comma outside quotes starts the title.
    Extinf,
    /// `#EXTM3U`: no title; a comma is an ordinary character, so an unquoted
    /// list such as `url-tvg=https://a.invalid/x,https://b.invalid/y` is one value.
    Header,
}

/// Parses what follows `#EXTINF:`: `<duration> key="value" …,<title>`.
///
/// Grammar:
/// - the title is everything after the first comma that sits outside quotes
///   (the specification said "last"; that would cut titles such as
///   `Show, The`), so commas inside the title are kept;
/// - a quoted value has no escape sequences. It closes at the next `"` that is
///   followed by whitespace, a comma, the end of the line or the next
///   `key=` (attributes written without a space), so
///   `tvg-name="Canal,Show "Final"` is the value `Canal,Show "Final` and no
///   title follows (an inner quote glued to a word does not close it);
/// - if no such closing quote exists the opening quote is dropped and the value
///   is read as unquoted (up to whitespace or a comma), and the line is counted
///   as malformed;
/// - an unquoted value ends at whitespace or a comma;
/// - a first token that is not a number is not a duration and is scanned as an
///   attribute instead;
/// - when a comma sits right after the duration (before any attribute) and the
///   entire block between that comma and the next unquoted comma consists of
///   quoted `key="value"` pairs containing at least one recognized M3U key
///   (`tvg-id`, `tvg-name`, `tvg-logo`, `group-title`), that first comma is
///   tolerated, the attributes are read as usual, the title starts after the
///   closing comma, and `tolerated_comma` is set. Otherwise the first comma
///   starts the title as usual, preserving any title that happens to begin
///   with `key="value"`.
pub(crate) fn parse_extinf(body: &str, limits: &M3uLimits) -> Extinf {
    let bytes = body.as_bytes();
    let mut pos = skip_whitespace(bytes, 0);
    let token_end = find_from(bytes, pos, |b| b.is_ascii_whitespace() || b == b',');
    let duration_secs = parse_duration(text(body, pos, token_end));
    if duration_secs.is_some() {
        pos = token_end;
    }
    let mut tolerated_comma = false;
    let after_duration = skip_whitespace(bytes, pos);
    if bytes.get(after_duration) == Some(&b',') {
        let after_comma = skip_whitespace(bytes, after_duration.saturating_add(1));
        if has_tolerated_attribute_block(body, after_comma) {
            pos = after_comma;
            tolerated_comma = true;
        }
    }
    let scan = scan(body, pos, limits, Mode::Extinf);
    let mut malformed = scan.malformed;
    let title = match scan.title {
        Some(title) => title,
        None => {
            malformed = true;
            String::new()
        }
    };
    Extinf {
        duration_secs,
        title,
        attributes: scan.attributes,
        dropped: scan.dropped,
        malformed,
        tolerated_comma,
    }
}

/// Parses the attributes that may follow `#EXTM3U`, in header mode (no title).
pub(crate) fn parse_header_attributes(rest: &str, limits: &M3uLimits) -> HeaderAttributes {
    let scan = scan(rest, 0, limits, Mode::Header);
    HeaderAttributes {
        attributes: scan.attributes,
        dropped: scan.dropped,
    }
}

fn scan(body: &str, start: usize, limits: &M3uLimits, mode: Mode) -> Scan {
    let bytes = body.as_bytes();
    let mut scan = Scan {
        attributes: Attributes::default(),
        title: None,
        dropped: 0,
        malformed: false,
    };
    let mut pos = start;
    // Once a search for a closing quote reaches the end of the line without
    // one, no later search can find any (whether a quote closes depends only
    // on what follows it), so the rest of the line is never scanned again.
    let mut quotes_exhausted = false;
    loop {
        pos = skip_whitespace(bytes, pos);
        match bytes.get(pos) {
            None => break,
            Some(b',') if mode == Mode::Extinf => {
                // The title starts at the first comma outside quotes and keeps
                // any later commas ("Show, The"). Quoted values never reach
                // here, so a comma inside them is not a separator. Taking the
                // last comma instead would cut such titles short.
                let title = text(body, pos.saturating_add(1), bytes.len());
                scan.title = Some(title.trim().to_owned());
                break;
            }
            Some(_) => {}
        }
        let key_end = find_from(bytes, pos, |b| {
            b.is_ascii_whitespace() || b == b'=' || (mode == Mode::Extinf && b == b',')
        });
        if bytes.get(key_end) != Some(&b'=') {
            // A bare word without `=`: skip it. `key_end > pos` here because the
            // byte at `pos` is not whitespace, a comma or `=`.
            pos = key_end;
            continue;
        }
        let key = text(body, pos, key_end);
        let value_start = key_end.saturating_add(1);
        let (value, next) = if bytes.get(value_start) == Some(&b'"') {
            let inner_start = value_start.saturating_add(1);
            let close = if quotes_exhausted {
                None
            } else {
                let found = find_closing_quote(bytes, inner_start);
                quotes_exhausted = found.is_none();
                found
            };
            match close {
                Some(close) => (text(body, inner_start, close), close.saturating_add(1)),
                None => {
                    // Unclosed quote: treat the quote as a plain character and
                    // read an unquoted value, so the title after it survives.
                    scan.malformed = true;
                    let end = find_from(bytes, inner_start, |b| is_value_end(b, mode));
                    (text(body, inner_start, end), end)
                }
            }
        } else {
            let end = find_from(bytes, value_start, |b| is_value_end(b, mode));
            (text(body, value_start, end), end)
        };
        store(&mut scan, key, value, limits);
        pos = next;
    }
    scan
}

fn store(scan: &mut Scan, key: &str, value: &str, limits: &M3uLimits) {
    if key.is_empty() || key.len() > MAX_KEY_BYTES || value.len() > limits.max_attribute_value_bytes
    {
        scan.dropped = scan.dropped.saturating_add(1);
        return;
    }
    let value = value.trim();
    if value.is_empty() {
        return;
    }
    let key = key.to_ascii_lowercase();
    let attributes = &mut scan.attributes;
    let stored = attributes.stored_count();
    let full = stored >= limits.effective_max_attributes();
    let known_slot = match key.as_str() {
        "tvg-id" => Some(&mut attributes.tvg_id),
        "tvg-name" => Some(&mut attributes.tvg_name),
        "tvg-logo" => Some(&mut attributes.tvg_logo),
        "group-title" => Some(&mut attributes.group_title),
        _ => None,
    };
    let kept = match known_slot {
        Some(slot) => {
            if slot.is_some() || full {
                false
            } else {
                *slot = Some(value.to_owned());
                true
            }
        }
        None => {
            if full
                || attributes
                    .extras
                    .iter()
                    .any(|(existing, _)| *existing == key)
            {
                false
            } else {
                attributes.extras.push((key, value.to_owned()));
                true
            }
        }
    };
    if !kept {
        scan.dropped = scan.dropped.saturating_add(1);
    }
}

/// Parses `-1`, `0`, `120`, `12.5`, `+3`. Rejects exponents and anything else.
fn parse_duration(token: &str) -> Option<f64> {
    if token.is_empty() || token.len() > 32 {
        return None;
    }
    let (negative, digits) = match token.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, token.strip_prefix('+').unwrap_or(token)),
    };
    let (int_part, frac_part) = digits.split_once('.').unwrap_or((digits, ""));
    if int_part.is_empty() && frac_part.is_empty() {
        return None;
    }
    if !int_part.bytes().all(|b| b.is_ascii_digit())
        || !frac_part.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let value: f64 = digits.parse().ok()?;
    if !value.is_finite() {
        return None;
    }
    Some(if negative { -value } else { value })
}

fn is_value_end(byte: u8, mode: Mode) -> bool {
    byte.is_ascii_whitespace() || (mode == Mode::Extinf && byte == b',')
}

fn skip_whitespace(bytes: &[u8], from: usize) -> usize {
    find_from(bytes, from, |b| !b.is_ascii_whitespace())
}

/// Index of the first byte at or after `from` that satisfies `stop`, or the
/// length of `bytes`.
fn find_from(bytes: &[u8], from: usize, stop: impl Fn(u8) -> bool) -> usize {
    match bytes.get(from..) {
        Some(rest) => {
            let end = rest
                .iter()
                .position(|&b| stop(b))
                .map_or(bytes.len(), |offset| from.saturating_add(offset));
            examined(end.saturating_sub(from).saturating_add(1));
            end
        }
        None => bytes.len(),
    }
}

/// First `"` at or after `from` that closes a value: it is followed by
/// whitespace, a comma, the end of the line, or the next attribute written
/// without a space (`key=`, as in `tvg-logo="x.png"group-title="Filmes"`).
fn find_closing_quote(bytes: &[u8], from: usize) -> Option<usize> {
    let rest = bytes.get(from..)?;
    rest.iter().enumerate().find_map(|(offset, &byte)| {
        examined(1);
        if byte != b'"' {
            return None;
        }
        let at = from.saturating_add(offset);
        let after = at.saturating_add(1);
        let closes = match bytes.get(after) {
            None => true,
            Some(next) => {
                next.is_ascii_whitespace() || *next == b',' || starts_attribute(bytes, after)
            }
        };
        closes.then_some(at)
    })
}

/// Whether a valid attribute name followed by `=` starts at `from`. The look
/// is bounded by the longest key kept, so it costs a constant per quote.
fn starts_attribute(bytes: &[u8], from: usize) -> bool {
    attribute_name_end(bytes, from).is_some()
}

/// Whether `key` is one of the `#EXTINF` attribute names the parser recognizes
/// directly (`tvg-id`, `tvg-name`, `tvg-logo`, `group-title`).
fn is_known_extinf_key(key: &str) -> bool {
    key.eq_ignore_ascii_case("tvg-id")
        || key.eq_ignore_ascii_case("tvg-name")
        || key.eq_ignore_ascii_case("tvg-logo")
        || key.eq_ignore_ascii_case("group-title")
}

/// Whether `body[start..]` is a complete sequence of quoted `key="value"`
/// attributes containing at least one known `#EXTINF` key and closed by an
/// unquoted comma. Mirrors `scan`'s quote-closing and unclosed-quote recovery
/// in one linear pass (`quotes_exhausted` ensures `find_closing_quote` scans
/// to the end of the line at most once).
fn has_tolerated_attribute_block(body: &str, start: usize) -> bool {
    let bytes = body.as_bytes();
    let mut pos = start;
    let mut saw_pair = false;
    let mut saw_known_key = false;
    let mut quotes_exhausted = false;
    loop {
        pos = skip_whitespace(bytes, pos);
        match bytes.get(pos) {
            None => return false,
            Some(b',') => return saw_pair && saw_known_key,
            Some(_) => {}
        }
        let Some(eq_at) = attribute_name_end(bytes, pos) else {
            return false;
        };
        let quote_at = eq_at.saturating_add(1);
        if bytes.get(quote_at) != Some(&b'"') {
            return false;
        }
        if is_known_extinf_key(text(body, pos, eq_at)) {
            saw_known_key = true;
        }
        let inner_start = quote_at.saturating_add(1);
        let close = if quotes_exhausted {
            None
        } else {
            let found = find_closing_quote(bytes, inner_start);
            quotes_exhausted = found.is_none();
            found
        };
        pos = match close {
            Some(close) => close.saturating_add(1),
            None => find_from(bytes, inner_start, |b| is_value_end(b, Mode::Extinf)),
        };
        saw_pair = true;
    }
}

/// Index of the `=` that ends a valid attribute name at `from`.
fn attribute_name_end(bytes: &[u8], from: usize) -> Option<usize> {
    let window = bytes.get(from..).unwrap_or(&[]);
    let name_len = window
        .iter()
        .take(MAX_KEY_BYTES.saturating_add(1))
        .take_while(|&&b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
        .count();
    examined(name_len.saturating_add(1));
    (name_len > 0 && name_len <= MAX_KEY_BYTES && window.get(name_len) == Some(&b'='))
        .then_some(from.saturating_add(name_len))
}

// Counts the byte positions the scanner looks at, so a test can prove the
// work is linear in the line length without measuring time.
#[cfg(test)]
thread_local! {
    pub(crate) static EXAMINED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Records `count` examined positions (a no-op outside tests).
#[cfg(test)]
fn examined(count: usize) {
    EXAMINED.with(|total| total.set(total.get().saturating_add(count as u64)));
}

#[cfg(not(test))]
#[inline]
fn examined(_count: usize) {}

/// `body[start..end]`, or `""` when the range is not valid.
fn text(body: &str, start: usize, end: usize) -> &str {
    body.get(start..end).unwrap_or("")
}
