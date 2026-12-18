//! URL text that may carry credentials: redaction and credential-free facts.
//!
//! Provider playlists put the account in the URL: as `user:pass@host`, as query
//! parameters, or as path segments (`/movie/<user>/<pass>/<id>.<ext>`). This
//! module never resolves a name, checks reachability or makes a request; that
//! belongs to the outbound layer.

use std::fmt;

/// Longest scheme accepted by the URL splitter, in bytes.
const MAX_SCHEME_BYTES: usize = 16;
/// Longest file extension reported, in bytes.
const MAX_EXTENSION_BYTES: usize = 8;
/// Text printed in place of a secret.
const MASK: &str = "***";
/// Printed by [`SecretUrl::redacted`] when the text is not a URL at all.
const UNPARSEABLE: &str = "<unparseable url redacted>";

/// Query keys whose name contains one of these words are treated as secrets.
/// Their name is hidden too, because it often repeats the secret's meaning
/// (`username`, `password`).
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
/// The redacted form keeps the scheme, host and port, hides `user:pass@`, hides
/// every query value (and the name of credential-looking keys), and hides the
/// path unless it has the known account layout, whose account segments are
/// masked and whose item id stays visible.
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

    /// Text that is safe to log.
    pub fn redacted(&self) -> String {
        match Parts::split(&self.raw) {
            Some(parts) => redact(&parts).text,
            None => UNPARSEABLE.to_owned(),
        }
    }

    /// Facts about the URL that carry no secret, or `None` when the text is
    /// not an absolute URL with a host.
    pub fn facts(&self) -> Option<UrlFacts> {
        let parts = Parts::split(&self.raw)?;
        let scheme = parts.scheme.to_ascii_lowercase();
        let scheme_accepted = scheme == "http" || scheme == "https";
        let extension = path_extension(parts.path);
        let segmented = match extension.as_deref() {
            Some("m3u8") => Some(SegmentedFormat::Hls),
            Some("mpd") => Some(SegmentedFormat::Dash),
            _ => None,
        };
        let format = match xtream_path(parts.path) {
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
            has_credentials: redact(&parts).had_credentials,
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

    fn as_segment(self) -> &'static str {
        match self {
            Self::Live => "live",
            Self::Movie => "movie",
            Self::Series => "series",
        }
    }
}

/// Layout of the URL path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UrlFormat {
    /// Account-style path with the user and password in the path.
    XtreamPath {
        /// Stream family.
        kind: XtreamKind,
        /// Numeric id of the stream or episode at the provider.
        stream_id: u64,
        /// File extension in lowercase, when the id has one.
        extension: Option<String>,
    },
    /// Anything else.
    Opaque,
}

/// Segmented streaming formats. Acquisition refuses them later.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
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
    /// Whether the URL carries something that was redacted: embedded
    /// credentials, an account-style path or a credential-looking query key.
    pub has_credentials: bool,
    /// Layout of the path.
    pub format: UrlFormat,
    /// Extension of the last path segment, lowercase (at most 8 ASCII
    /// alphanumerics).
    pub extension: Option<String>,
    /// Set for `.m3u8` and `.mpd`.
    pub segmented: Option<SegmentedFormat>,
}

/// A URL split into its parts, borrowing from the raw text.
struct Parts<'a> {
    scheme: &'a str,
    userinfo: Option<&'a str>,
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
        let rest = rest.split_once('#').map_or(rest, |(before, _)| before);
        let (authority, path_and_query) = match rest.find(['/', '?']) {
            Some(index) => rest.split_at(index),
            None => (rest, ""),
        };
        let (path, query) = match path_and_query.split_once('?') {
            Some((path, query)) => (path, Some(query)),
            None => (path_and_query, None),
        };
        let (userinfo, host_and_port) = match authority.rsplit_once('@') {
            Some((userinfo, host_and_port)) => (Some(userinfo), host_and_port),
            None => (None, authority),
        };
        let (host, port) = split_host_port(host_and_port)?;
        if host.is_empty() || host == "[]" {
            return None;
        }
        Some(Self {
            scheme,
            userinfo,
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

/// Splits `host[:port]`, with `[v6]` hosts keeping their brackets.
fn split_host_port(host_and_port: &str) -> Option<(&str, Option<u16>)> {
    if let Some(after_bracket) = host_and_port.strip_prefix('[') {
        let close = after_bracket.find(']')?;
        let host = host_and_port.get(..close.checked_add(2)?)?;
        let tail = after_bracket.get(close.checked_add(1)?..)?;
        if tail.is_empty() {
            return Some((host, None));
        }
        return Some((host, parse_port(tail.strip_prefix(':')?)?));
    }
    match host_and_port.rsplit_once(':') {
        Some((host, port)) if !host.contains(':') => Some((host, parse_port(port)?)),
        Some(_) => None,
        None => Some((host_and_port, None)),
    }
}

/// `Some(None)` for an empty port, `None` for an invalid one.
fn parse_port(port: &str) -> Option<Option<u16>> {
    if port.is_empty() {
        return Some(None);
    }
    if port.len() > 5 || !port.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    port.parse::<u16>().ok().map(Some)
}

/// Extension of the last path segment: lowercase, 1..=8 ASCII alphanumerics.
fn path_extension(path: &str) -> Option<String> {
    let last = path.rsplit('/').next()?;
    let (_, extension) = last.rsplit_once('.')?;
    let valid = !extension.is_empty()
        && extension.len() <= MAX_EXTENSION_BYTES
        && extension.bytes().all(|b| b.is_ascii_alphanumeric());
    valid.then(|| extension.to_ascii_lowercase())
}

/// Account-style path found by [`xtream_path`].
struct XtreamMatch {
    /// `None` for the unprefixed form, which counts as live.
    kind: Option<XtreamKind>,
    stream_id: u64,
    extension: Option<String>,
}

/// Recognizes `/<kind>/<user>/<pass>/<id>[.<ext>]` and `/<user>/<pass>/<id>[.<ext>]`
/// where `<id>` is numeric. Empty segments are ignored.
fn xtream_path(path: &str) -> Option<XtreamMatch> {
    let segments: Vec<&str> = path
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect();
    let (kind, last) = match segments.as_slice() {
        [first, _user, _pass, last] => (Some(XtreamKind::from_segment(first)?), *last),
        [first, _pass, last] if XtreamKind::from_segment(first).is_none() => (None, *last),
        _ => return None,
    };
    let (stream_id, extension) = parse_stream_file(last)?;
    Some(XtreamMatch {
        kind,
        stream_id,
        extension,
    })
}

/// `<digits>` or `<digits>.<ext>`.
fn parse_stream_file(file: &str) -> Option<(u64, Option<String>)> {
    let (stem, extension) = match file.rsplit_once('.') {
        Some((stem, extension)) => (stem, Some(extension)),
        None => (file, None),
    };
    if stem.is_empty() || stem.len() > 19 || !stem.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let extension = match extension {
        Some(extension) => {
            let valid = !extension.is_empty()
                && extension.len() <= MAX_EXTENSION_BYTES
                && extension.bytes().all(|b| b.is_ascii_alphanumeric());
            if !valid {
                return None;
            }
            Some(extension.to_ascii_lowercase())
        }
        None => None,
    };
    Some((stem.parse().ok()?, extension))
}

struct Redaction {
    text: String,
    had_credentials: bool,
}

fn redact(parts: &Parts<'_>) -> Redaction {
    let mut text = String::new();
    let mut had_credentials = false;
    text.push_str(&parts.scheme.to_ascii_lowercase());
    text.push_str("://");
    if parts.userinfo.is_some() {
        had_credentials = true;
        text.push_str(MASK);
        text.push('@');
    }
    text.push_str(&parts.host.to_ascii_lowercase());
    if let Some(port) = parts.port {
        text.push(':');
        text.push_str(&port.to_string());
    }
    match xtream_path(parts.path) {
        Some(found) => {
            had_credentials = true;
            if let Some(kind) = found.kind {
                text.push('/');
                text.push_str(kind.as_segment());
            }
            text.push_str(&format!("/{MASK}/{MASK}/{}", found.stream_id));
            if let Some(extension) = &found.extension {
                text.push('.');
                text.push_str(extension);
            }
        }
        None if parts.path.is_empty() || parts.path == "/" => text.push_str(parts.path),
        None => {
            text.push('/');
            text.push_str(MASK);
            if let Some(extension) = path_extension(parts.path) {
                text.push('.');
                text.push_str(&extension);
            }
        }
    }
    if let Some(query) = parts.query {
        let mut separator = '?';
        for pair in query.split('&').filter(|pair| !pair.is_empty()) {
            text.push(separator);
            separator = '&';
            match pair.split_once('=') {
                Some((key, _)) if is_sensitive_key(key) => {
                    had_credentials = true;
                    text.push_str("redacted=");
                    text.push_str(MASK);
                }
                Some((key, _)) => {
                    text.push_str(&sanitize_key(key));
                    text.push('=');
                    text.push_str(MASK);
                }
                None => text.push_str(MASK),
            }
        }
    }
    Redaction {
        text,
        had_credentials,
    }
}

fn is_sensitive_key(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    SENSITIVE_KEY_WORDS.iter().any(|word| key.contains(word))
}

/// Keeps a harmless key readable: short and made of safe characters, else masked.
fn sanitize_key(key: &str) -> String {
    let safe = !key.is_empty()
        && key.len() <= 32
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'[' | b']'));
    if safe {
        key.to_owned()
    } else {
        MASK.to_owned()
    }
}
