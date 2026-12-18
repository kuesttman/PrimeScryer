//! `#EXTINF` and `#EXTM3U` attribute scanning.
//!
//! One forward pass over the line; every index lands on an ASCII delimiter or on
//! the end of the text, so slicing never splits a character.

use crate::limits::M3uLimits;

/// Longest attribute key kept, in bytes.
const MAX_KEY_BYTES: usize = 64;

/// Attributes of one entry or header, already bounded by the limits.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Attributes {
    pub(crate) tvg_id: Option<String>,
    pub(crate) tvg_name: Option<String>,
    pub(crate) tvg_logo: Option<String>,
    pub(crate) group_title: Option<String>,
    /// Lowercased key and raw value, in order of appearance.
    pub(crate) extras: Vec<(String, String)>,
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
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Extinf {
    pub(crate) duration_secs: Option<f64>,
    pub(crate) title: String,
    pub(crate) attributes: Attributes,
    pub(crate) dropped: u64,
    /// An unclosed quote was recovered, or no title comma was found.
    pub(crate) malformed: bool,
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

/// Parses what follows `#EXTINF:`: `<duration> key="value" …,<title>`.
///
/// The title is everything after the first comma that sits outside quotes, so
/// commas inside the title are kept. A first token that is not a number is not a
/// duration and is scanned as an attribute instead.
pub(crate) fn parse_extinf(body: &str, limits: &M3uLimits) -> Extinf {
    let bytes = body.as_bytes();
    let mut pos = skip_whitespace(bytes, 0);
    let token_end = find_from(bytes, pos, |b| b.is_ascii_whitespace() || b == b',');
    let duration_secs = parse_duration(text(body, pos, token_end));
    if duration_secs.is_some() {
        pos = token_end;
    }
    let scan = scan(body, pos, limits);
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
    }
}

/// Parses the attributes that may follow `#EXTM3U`.
pub(crate) fn parse_header_attributes(rest: &str, limits: &M3uLimits) -> HeaderAttributes {
    let scan = scan(rest, 0, limits);
    HeaderAttributes {
        attributes: scan.attributes,
        dropped: scan.dropped,
    }
}

fn scan(body: &str, start: usize, limits: &M3uLimits) -> Scan {
    let bytes = body.as_bytes();
    let mut scan = Scan {
        attributes: Attributes::default(),
        title: None,
        dropped: 0,
        malformed: false,
    };
    let mut pos = start;
    loop {
        pos = skip_whitespace(bytes, pos);
        match bytes.get(pos) {
            None => break,
            Some(b',') => {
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
            b.is_ascii_whitespace() || b == b'=' || b == b','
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
            match find_byte(bytes, inner_start, b'"') {
                Some(close) => (text(body, inner_start, close), close.saturating_add(1)),
                None => {
                    // Unclosed quote: treat the quote as a plain character and
                    // read an unquoted value, so the title after it survives.
                    scan.malformed = true;
                    let end = find_from(bytes, inner_start, is_value_end);
                    (text(body, inner_start, end), end)
                }
            }
        } else {
            let end = find_from(bytes, value_start, is_value_end);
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

fn is_value_end(byte: u8) -> bool {
    byte.is_ascii_whitespace() || byte == b','
}

fn skip_whitespace(bytes: &[u8], from: usize) -> usize {
    find_from(bytes, from, |b| !b.is_ascii_whitespace())
}

/// Index of the first byte at or after `from` that satisfies `stop`, or the
/// length of `bytes`.
fn find_from(bytes: &[u8], from: usize, stop: impl Fn(u8) -> bool) -> usize {
    match bytes.get(from..) {
        Some(rest) => rest
            .iter()
            .position(|&b| stop(b))
            .map_or(bytes.len(), |offset| from.saturating_add(offset)),
        None => bytes.len(),
    }
}

fn find_byte(bytes: &[u8], from: usize, wanted: u8) -> Option<usize> {
    let rest = bytes.get(from..)?;
    rest.iter()
        .position(|&b| b == wanted)
        .map(|offset| from.saturating_add(offset))
}

/// `body[start..end]`, or `""` when the range is not valid.
fn text(body: &str, start: usize, end: usize) -> &str {
    body.get(start..end).unwrap_or("")
}
