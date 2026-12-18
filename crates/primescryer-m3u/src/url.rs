//! URL text that may carry credentials: strict parsing, redaction and
//! credential-free facts.
//!
//! Provider playlists put the account in the URL: as `user:pass@host`, as query
//! parameters, or as path segments (`/movie/<user>/<pass>/<id>.<ext>`). One rule
//! covers every URL the crate holds (stream, logo, guide, referrer): whatever is
//! printed is `scheme://host[:port]/…` and nothing else. Query, fragment and the
//! whole path never reach `Debug`, `Display` or [`SecretUrl::redacted`], and a
//! URL whose authority does not pass the strict parse prints a fixed marker with
//! no piece of the input.
//!
//! This module never resolves a name, checks reachability or makes a request;
//! that belongs to the outbound layer.

use std::fmt;
use std::net::Ipv6Addr;

/// Longest scheme accepted by the URL splitter, in bytes.
const MAX_SCHEME_BYTES: usize = 16;
/// Longest host accepted, in bytes.
const MAX_HOST_BYTES: usize = 253;
/// Longest host label accepted, in bytes.
const MAX_LABEL_BYTES: usize = 63;
/// Longest file extension considered, in bytes.
const MAX_EXTENSION_BYTES: usize = 8;
/// Printed when the text is not a URL the strict parse accepts. Fixed: it never
/// contains a piece of the input.
const UNPARSEABLE: &str = "<unparseable url redacted>";

/// Query keys that contain one of these words mark the URL as carrying a
/// credential ([`UrlFacts::has_credentials`]). The key is never printed anyway.
const SENSITIVE_KEY_WORDS: &[&str] = &[
    "user", "usr", "login", "pass", "pwd", "token", "secret", "key", "auth", "sig", "sess", "cred",
    "hash", "otp", "ticket", "bearer",
];

/// URL text that must never reach a log by accident.
///
/// `Debug` and `Display` print the [redacted](Self::redacted) form. The raw text
/// is only reachable through [`expose_raw`](Self::expose_raw), which names the
/// intent at the call site: encrypt it, or use it to fetch, never to log it.
///
/// The redacted form is `scheme://host[:port]/…`: user information, the whole
/// path, the query and the fragment are always dropped. When the authority is
/// not valid (see [`facts`](Self::facts)) it is a fixed marker instead.
#[derive(Clone, PartialEq, Eq)]
pub struct SecretUrl {
    raw: String,
}

impl SecretUrl {
    /// Wraps raw URL text.
    pub fn new(raw: impl Into<String>) -> Self {
        Self { raw: raw.into() }
    }

    /// The raw URL, credentials included. Call it only to encrypt or to use
    /// the URL; never to log it.
    pub fn expose_raw(&self) -> &str {
        &self.raw
    }

    /// Text that is safe to log: `scheme://host[:port]/…`, or a fixed marker.
    pub fn redacted(&self) -> String {
        match Parts::split(&self.raw) {
            Some(parts) => {
                let mut text = String::new();
                text.push_str(&parts.scheme.to_ascii_lowercase());
                text.push_str("://");
                text.push_str(&parts.host.to_ascii_lowercase());
                if let Some(port) = parts.port {
                    text.push(':');
                    text.push_str(&port.to_string());
                }
                text.push_str("/…");
                text
            }
            None => UNPARSEABLE.to_owned(),
        }
    }

    /// Facts about the URL that carry no secret, or `None` when the text is not
    /// an absolute URL with a valid authority.
    ///
    /// The authority is parsed strictly, without any network access: the host
    /// is a DNS name (ASCII letters, digits, `-`, `_`) or a bracketed IPv6
    /// literal, the port is a non-empty number, and no whitespace or control
    /// character is allowed. An `@` anywhere after the authority makes the URL
    /// invalid, because it can mean an unencoded credential that ended the
    /// authority early (`user:12#34@host`).
    pub fn facts(&self) -> Option<UrlFacts> {
        let parts = Parts::split(&self.raw)?;
        let scheme = parts.scheme.to_ascii_lowercase();
        let scheme_accepted = scheme == "http" || scheme == "https";
        let extension = path_extension(parts.path);
        let segmented = match extension {
            Some(MediaExtension::M3u8) => Some(SegmentedFormat::Hls),
            Some(MediaExtension::Mpd) => Some(SegmentedFormat::Dash),
            _ => None,
        };
        let xtream = xtream_path(parts.path);
        let has_credentials = parts.has_userinfo
            || xtream.is_some()
            || parts.query.is_some_and(query_has_sensitive_key);
        let format = match xtream {
            Some(found) => UrlFormat::XtreamPath {
                kind: found.kind.unwrap_or(XtreamKind::Live),
                stream_id: found.stream_id,
                extension: found.extension,
            },
            None => UrlFormat::Opaque,
        };
        Some(UrlFacts {
            scheme,
            scheme_accepted,
            host: parts.host.to_ascii_lowercase(),
            port: parts.port,
            has_credentials,
            format,
            extension,
            segmented,
        })
    }
}

impl fmt::Debug for SecretUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SecretUrl({})", self.redacted())
    }
}

impl fmt::Display for SecretUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.redacted())
    }
}

/// Which stream family an account-style path names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum XtreamKind {
    /// `/live/<user>/<pass>/<id>.<ext>`, and the unprefixed
    /// `/<user>/<pass>/<id>` form.
    Live,
    /// `/movie/<user>/<pass>/<id>.<ext>`.
    Movie,
    /// `/series/<user>/<pass>/<id>.<ext>`: one episode stream.
    Series,
}

impl XtreamKind {
    fn from_segment(segment: &str) -> Option<Self> {
        match segment {
            "live" => Some(Self::Live),
            "movie" => Some(Self::Movie),
            "series" => Some(Self::Series),
            _ => None,
        }
    }
}

/// A media file extension the crate recognizes. The URL's extension is never
/// reported as free text: it is one of these or nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum MediaExtension {
    /// `.mp4`
    Mp4,
    /// `.mkv`
    Mkv,
    /// `.avi`
    Avi,
    /// `.mov`
    Mov,
    /// `.wmv`
    Wmv,
    /// `.flv`
    Flv,
    /// `.mpg`
    Mpg,
    /// `.mpeg`
    Mpeg,
    /// `.m4v`
    M4v,
    /// `.webm`
    Webm,
    /// `.ogv`
    Ogv,
    /// `.divx`
    Divx,
    /// `.ts` (MPEG transport stream)
    Ts,
    /// `.m3u8` (HLS)
    M3u8,
    /// `.mpd` (MPEG-DASH)
    Mpd,
}

impl MediaExtension {
    const ALL: [(&'static str, MediaExtension); 15] = [
        ("mp4", Self::Mp4),
        ("mkv", Self::Mkv),
        ("avi", Self::Avi),
        ("mov", Self::Mov),
        ("wmv", Self::Wmv),
        ("flv", Self::Flv),
        ("mpg", Self::Mpg),
        ("mpeg", Self::Mpeg),
        ("m4v", Self::M4v),
        ("webm", Self::Webm),
        ("ogv", Self::Ogv),
        ("divx", Self::Divx),
        ("ts", Self::Ts),
        ("m3u8", Self::M3u8),
        ("mpd", Self::Mpd),
    ];

    /// Case-insensitive lookup; `None` for anything not in the table.
    fn from_text(text: &str) -> Option<Self> {
        Self::ALL
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(text))
            .map(|(_, extension)| *extension)
    }

    /// Lowercase extension without the dot.
    pub fn as_str(self) -> &'static str {
        Self::ALL
            .iter()
            .find(|(_, extension)| *extension == self)
            .map_or("", |(name, _)| *name)
    }

    /// Whether the extension is a film container (not a stream or a manifest).
    pub(crate) fn is_movie_container(self) -> bool {
        !matches!(self, Self::Ts | Self::M3u8 | Self::Mpd)
    }
}

/// Layout of the URL path.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum UrlFormat {
    /// Account-style path with the user and password in the path.
    XtreamPath {
        /// Stream family.
        kind: XtreamKind,
        /// Numeric id of the stream or episode at the provider.
        stream_id: u64,
        /// File extension, when the id has a recognized one.
        extension: Option<MediaExtension>,
    },
    /// Anything else.
    Opaque,
}

/// Segmented streaming formats. Acquisition refuses them later.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum SegmentedFormat {
    /// `.m3u8` (HLS).
    Hls,
    /// `.mpd` (MPEG-DASH).
    Dash,
}

/// Facts about a URL that are safe to store and log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UrlFacts {
    /// Scheme in lowercase.
    pub scheme: String,
    /// Whether the scheme is `http` or `https`. Other schemes are rejected.
    pub scheme_accepted: bool,
    /// Host in lowercase (IPv6 keeps its brackets).
    pub host: String,
    /// Explicit port, if any.
    pub port: Option<u16>,
    /// Whether the URL carries something that is a credential: user
    /// information, an account-style path or a credential-looking query key.
    pub has_credentials: bool,
    /// Layout of the path.
    pub format: UrlFormat,
    /// Recognized media extension of the last path segment, if any.
    pub extension: Option<MediaExtension>,
    /// Set for `.m3u8` and `.mpd`.
    pub segmented: Option<SegmentedFormat>,
}

/// A URL split into its parts, borrowing from the raw text.
struct Parts<'a> {
    scheme: &'a str,
    has_userinfo: bool,
    host: &'a str,
    port: Option<u16>,
    path: &'a str,
    query: Option<&'a str>,
}

impl<'a> Parts<'a> {
    /// Splits `scheme://[userinfo@]host[:port][/path][?query][#fragment]`.
    fn split(raw: &'a str) -> Option<Self> {
        let raw = raw.trim();
        let (scheme, rest) = raw.split_once("://")?;
        if !is_valid_scheme(scheme) {
            return None;
        }
        // The authority ends at the first `/`, `?` or `#`.
        let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let (authority, remainder) = rest.split_at(end);
        if remainder.contains('@') {
            // `user:12#34@host`: the authority was cut inside a credential.
            return None;
        }
        if authority
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
        {
            return None;
        }
        let (has_userinfo, host_and_port) = match authority.rsplit_once('@') {
            Some((_, host_and_port)) => (true, host_and_port),
            None => (false, authority),
        };
        let (host, port) = split_host_port(host_and_port)?;
        let before_fragment = remainder
            .split_once('#')
            .map_or(remainder, |(before, _)| before);
        let (path, query) = match before_fragment.split_once('?') {
            Some((path, query)) => (path, Some(query)),
            None => (before_fragment, None),
        };
        Some(Self {
            scheme,
            has_userinfo,
            host,
            port,
            path,
            query,
        })
    }
}

fn is_valid_scheme(scheme: &str) -> bool {
    let mut chars = scheme.chars();
    let first_ok = chars.next().is_some_and(|c| c.is_ascii_alphabetic());
    first_ok
        && scheme.len() <= MAX_SCHEME_BYTES
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

/// Splits and validates `host[:port]`. A bracketed host must be an IPv6
/// literal; a port, when the colon is present, must be a non-empty number.
fn split_host_port(host_and_port: &str) -> Option<(&str, Option<u16>)> {
    if let Some(after_bracket) = host_and_port.strip_prefix('[') {
        let close = after_bracket.find(']')?;
        let literal = after_bracket.get(..close)?;
        literal.parse::<Ipv6Addr>().ok()?;
        let host = host_and_port.get(..close.checked_add(2)?)?;
        let tail = after_bracket.get(close.checked_add(1)?..)?;
        if tail.is_empty() {
            return Some((host, None));
        }
        return Some((host, Some(parse_port(tail.strip_prefix(':')?)?)));
    }
    match host_and_port.rsplit_once(':') {
        Some((host, port)) if is_valid_host(host) => Some((host, Some(parse_port(port)?))),
        Some(_) => None,
        None => is_valid_host(host_and_port).then_some((host_and_port, None)),
    }
}

/// DNS name or IPv4 literal: dot-separated labels of ASCII letters, digits, `-`
/// and `_`, none empty (one trailing dot is allowed), none starting or ending
/// with `-`.
fn is_valid_host(host: &str) -> bool {
    let host = host.strip_suffix('.').unwrap_or(host);
    !host.is_empty()
        && host.len() <= MAX_HOST_BYTES
        && host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= MAX_LABEL_BYTES
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        })
}

/// A non-empty decimal port that fits `u16`.
fn parse_port(port: &str) -> Option<u16> {
    if port.is_empty() || port.len() > 5 || !port.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    port.parse::<u16>().ok()
}

/// Recognized media extension of the last path segment.
fn path_extension(path: &str) -> Option<MediaExtension> {
    let last = path.rsplit('/').next()?;
    let (_, extension) = last.rsplit_once('.')?;
    MediaExtension::from_text(extension)
}

/// Account-style path found by [`xtream_path`].
struct XtreamMatch {
    /// `None` for the unprefixed form, which counts as live.
    kind: Option<XtreamKind>,
    stream_id: u64,
    extension: Option<MediaExtension>,
}

/// Recognizes `/<kind>/<user>/<pass>/<id>[.<ext>]` and `/<user>/<pass>/<id>[.<ext>]`
/// where `<id>` is numeric. Empty segments are ignored.
///
/// The unprefixed form is also a plausible plain path (`/vod/2021/123.mp4`), so
/// it only counts when the id has no extension or the extension is `ts`.
fn xtream_path(path: &str) -> Option<XtreamMatch> {
    let mut segments = path.split('/').filter(|segment| !segment.is_empty());
    let found = (
        segments.next(),
        segments.next(),
        segments.next(),
        segments.next(),
        segments.next(),
    );
    match found {
        (Some(kind), Some(_), Some(_), Some(file), None) => {
            let kind = XtreamKind::from_segment(kind)?;
            let (stream_id, extension) = parse_stream_file(file)?;
            Some(XtreamMatch {
                kind: Some(kind),
                stream_id,
                extension: extension.and_then(MediaExtension::from_text),
            })
        }
        (Some(first), Some(_), Some(file), None, None)
            if XtreamKind::from_segment(first).is_none() =>
        {
            let (stream_id, extension) = parse_stream_file(file)?;
            let extension = match extension {
                None => None,
                Some(text) => match MediaExtension::from_text(text) {
                    Some(MediaExtension::Ts) => Some(MediaExtension::Ts),
                    _ => return None,
                },
            };
            Some(XtreamMatch {
                kind: None,
                stream_id,
                extension,
            })
        }
        _ => None,
    }
}

/// `<digits>` or `<digits>.<ext>` with a short alphanumeric extension; returns
/// the id and the raw extension text.
fn parse_stream_file(file: &str) -> Option<(u64, Option<&str>)> {
    let (stem, extension) = match file.rsplit_once('.') {
        Some((stem, extension)) => (stem, Some(extension)),
        None => (file, None),
    };
    if stem.is_empty() || stem.len() > 19 || !stem.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if let Some(extension) = extension {
        let valid = !extension.is_empty()
            && extension.len() <= MAX_EXTENSION_BYTES
            && extension.bytes().all(|b| b.is_ascii_alphanumeric());
        if !valid {
            return None;
        }
    }
    Some((stem.parse().ok()?, extension))
}

fn query_has_sensitive_key(query: &str) -> bool {
    query
        .split('&')
        .map(|pair| pair.split_once('=').map_or(pair, |(key, _)| key))
        .any(|key| {
            let key = key.to_ascii_lowercase();
            SENSITIVE_KEY_WORDS.iter().any(|word| key.contains(word))
        })
}
