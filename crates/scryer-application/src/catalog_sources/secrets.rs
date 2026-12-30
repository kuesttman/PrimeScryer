//! Secret sanitizing (DOMAIN-MODEL section 10, items a to d; owner decision
//! D5, provisional; component rule of model version 3.3).
//!
//! Before an offer is bound, each of its text fields is compared with three
//! sets of sensitive components: those of the entry's own URLs, those of the
//! source's configured URL and of the guide URLs of the list header, and the
//! in-memory set of credentials already seen in the same sync.
//!
//! A URL has three classes of sensitive components:
//! - **credentials**: the user and password of the user information, the user
//!   and password segments of the prefixed Xtream form
//!   `/{movie|series|live}/{u}/{p}/{numeric id}[.ext]`, and the value of every
//!   query pair whose key is one of [`CREDENTIAL_QUERY_KEYS`]. They count from
//!   4 characters. Those of stream URLs join the sync's set and count toward
//!   its limit;
//! - **unprefixed Xtream segments**: the first two segments of
//!   `/{u}/{p}/{numeric id}[.ext]`, when the parser reports that form. The
//!   form is ambiguous (`/catalog/2024/123.ts`), so they count from 6
//!   characters, only for the fields of their own entry, never toward the
//!   limit;
//! - **other values**: every other query value, whole, and the fragment.
//!   They count from 8 characters, only for the fields of their own entry,
//!   never toward the limit.
//!
//! Components of the configured URL and of the header's guide URLs, of any
//! class, are compared with every entry and never count toward the limit;
//! those of an entry's logo and referrer only with that entry's fields.
//!
//! Values are compared without regard to case, both as written and
//! percent-decoded (a query value's `+` reads as a space), on both sides. A
//! field that contains one becomes absent and is counted
//! (`CATALOG_SOURCE_ENTRY_SECRET_IN_METADATA`); an entry whose title would be
//! left empty is rejected. Reaching 1 024 distinct credentials fails the sync
//! with `CATALOG_SOURCE_TOO_MANY_CREDENTIALS`: nothing is dropped silently.
//! A credential is told apart by a digest of its whole canonical value, and at
//! most its two forms (as written and decoded, in lowercase) are kept.
//!
//! Out of the guarantee, as the model declares: metadata that repeats a
//! credential first seen in a later entry, and a secret in a form this module
//! cannot recognize (base64, a generic path segment, fewer than 4 characters).
//!
//! No type here prints a value in `Debug`: each prints counts or a redacted
//! form; the outcome only wraps offers, whose `Debug` hides their text.

use std::collections::{HashMap, HashSet};
use std::fmt;

use primescryer_m3u::{M3uEntry, M3uHeader, SecretUrl, UrlFormat};
use zeroize::Zeroizing;

use super::domain::{MAX_CREDENTIALS_PER_SYNC, SourceName};
use super::offer::{EntryRejection, NormalizedOffer};
use super::refusal::{self, CatalogRefusal};
use crate::helpers::{HashDomain, blake3_identity_bytes};

/// Shortest credential that counts as a secret, in characters.
pub const MIN_SECRET_CHARS: usize = 4;

/// Shortest other query value or fragment that counts as a secret, in
/// characters.
pub const MIN_LOCAL_SECRET_CHARS: usize = 8;

/// Shortest user or password segment of the unprefixed Xtream form that
/// counts as a secret, in characters.
pub const MIN_UNPREFIXED_XTREAM_CHARS: usize = 6;

/// Longest extension of an Xtream stream file, in bytes (as in the parser).
const MAX_STREAM_EXTENSION_BYTES: usize = 8;

/// Query keys whose value is a credential, compared without regard to ASCII
/// case after percent-decoding the key.
pub const CREDENTIAL_QUERY_KEYS: [&str; 21] = [
    "u",
    "user",
    "username",
    "login",
    "p",
    "pass",
    "passwd",
    "password",
    "pwd",
    "token",
    "access_token",
    "auth",
    "key",
    "apikey",
    "api_key",
    "secret",
    "sig",
    "signature",
    "hash",
    "session",
    "sid",
];

/// Header attributes that name a guide URL, lowercase as the parser keeps
/// them. The parser hands the first one as `epg_url` and keeps the others as
/// attributes.
const GUIDE_URL_KEYS: [&str; 3] = ["url-tvg", "x-tvg-url", "tvg-url"];

/// Longest prefix of a component kept for matching, in characters. A field
/// that contains a component also contains its prefix, so clipping can only
/// redact more, never less; it bounds memory at 1 024 credentials.
const MAX_NEEDLE_CHARS: usize = 128;

/// Path families of the prefixed Xtream form whose next two segments are the
/// user and the password.
const XTREAM_FAMILIES: [&str; 3] = ["movie", "series", "live"];

/// Whether a query key names a credential (see [`CREDENTIAL_QUERY_KEYS`]).
pub fn is_credential_key(key: &str) -> bool {
    let decoded = decode(key, true);
    let key = decoded.as_deref().unwrap_or(key).trim();
    CREDENTIAL_QUERY_KEYS
        .iter()
        .any(|known| key.eq_ignore_ascii_case(known))
}

/// The class of a sensitive component.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Class {
    /// Counts from 4 characters and joins the sync's set.
    Credential,
    /// A segment of the unprefixed Xtream form: counts from 6 characters, for
    /// its own entry only.
    UnprefixedXtream,
    /// Counts from 8 characters, for its own entry only.
    Other,
}

impl Class {
    const fn min_chars(self) -> usize {
        match self {
            Self::Credential => MIN_SECRET_CHARS,
            Self::UnprefixedXtream => MIN_UNPREFIXED_XTREAM_CHARS,
            Self::Other => MIN_LOCAL_SECRET_CHARS,
        }
    }
}

/// End of the authority in `rest`, the URL after `scheme://`. The standard
/// reading ends it at `/`, `?` or `#`. The lenient one ends it only at `/` or
/// `?`, which may not appear unencoded in user information, so a password with
/// an unencoded `#` (`user:12#34@host`) is still seen. An `@` after the end
/// is path, query or fragment, never user information.
fn authority_end(rest: &str, lenient: bool) -> usize {
    if lenient {
        rest.find(['/', '?'])
    } else {
        rest.find(['/', '?', '#'])
    }
    .unwrap_or(rest.len())
}

/// Whether `file` is an Xtream stream file: a numeric id of up to 19 digits,
/// with an optional short alphanumeric extension (as the parser reads it).
fn is_stream_file(file: &str) -> bool {
    let (stem, extension) = match file.rsplit_once('.') {
        Some((stem, extension)) => (stem, Some(extension)),
        None => (file, None),
    };
    !stem.is_empty()
        && stem.len() <= 19
        && stem.bytes().all(|byte| byte.is_ascii_digit())
        && extension.is_none_or(|extension| {
            !extension.is_empty()
                && extension.len() <= MAX_STREAM_EXTENSION_BYTES
                && extension.bytes().all(|byte| byte.is_ascii_alphanumeric())
        })
}

/// One sensitive component as written in the URL.
struct RawComponent<'a> {
    text: &'a str,
    class: Class,
    /// A query value, where `+` reads as a space once decoded.
    query_value: bool,
}

// Path classification and redaction don't need the query. Preserve the
// parser's ambiguous-authority signal without copying Xtream credentials.
fn path_for_inspection(raw: &str) -> SecretUrl {
    match raw.split_once('?') {
        Some((base, query)) if query.contains('@') => SecretUrl::new(format!("{base}?@")),
        Some((base, _)) => SecretUrl::new(format!("{base}?")),
        None => SecretUrl::new(raw),
    }
}

/// Whether the parser reads `url` as the unprefixed Xtream form
/// `/{user}/{password}/{id}`.
fn is_unprefixed_xtream(url: &str) -> bool {
    path_for_inspection(url).facts().is_some_and(|facts| {
        matches!(
            facts.format,
            UrlFormat::XtreamPath {
                prefixed: false,
                ..
            }
        )
    })
}

/// The raw sensitive components of `url`, as written. Both readings of an
/// ambiguous authority are taken: the standard one, where `/`, `?` or `#`
/// end it, and the lenient one, where only `/` does (`user:12#34@host`).
/// `unprefixed_xtream` says whether the parser reads the URL as the
/// unprefixed Xtream form.
fn raw_components(url: &str, unprefixed_xtream: bool) -> Vec<RawComponent<'_>> {
    let url = url.trim();
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let mut components = Vec::new();
    let credential = |text| RawComponent {
        text,
        class: Class::Credential,
        query_value: false,
    };
    for lenient in [false, true] {
        let host_end = |text: &str| authority_end(text, lenient);
        let authority = rest.get(..host_end(rest)).unwrap_or(rest);
        let after_userinfo = match authority.rfind('@') {
            Some(at) => {
                let userinfo = authority.get(..at).unwrap_or("");
                match userinfo.split_once(':') {
                    Some((user, password)) => {
                        components.push(credential(user));
                        components.push(credential(password));
                    }
                    None => components.push(credential(userinfo)),
                }
                rest.get(at + 1..).unwrap_or("")
            }
            None => rest,
        };
        let remainder = after_userinfo.get(host_end(after_userinfo)..).unwrap_or("");
        let (before_fragment, fragment) = match remainder.split_once('#') {
            Some((before, fragment)) => (before, Some(fragment)),
            None => (remainder, None),
        };
        let (path, query) = match before_fragment.split_once('?') {
            Some((path, query)) => (path, Some(query)),
            None => (before_fragment, None),
        };
        if let Some(query) = query {
            for pair in query.split('&') {
                let (key, value) = match pair.split_once('=') {
                    Some((key, value)) => (Some(key), value),
                    None => (None, pair),
                };
                let class = if key.is_some_and(is_credential_key) {
                    Class::Credential
                } else {
                    Class::Other
                };
                components.push(RawComponent {
                    text: value,
                    class,
                    query_value: true,
                });
            }
        }
        if let Some(fragment) = fragment {
            components.push(RawComponent {
                text: fragment,
                class: Class::Other,
                query_value: false,
            });
        }
        let mut segments = path.split('/').filter(|segment| !segment.is_empty());
        let first = [
            segments.next(),
            segments.next(),
            segments.next(),
            segments.next(),
            segments.next(),
        ];
        match first {
            [Some(family), Some(user), Some(password), Some(file), None]
                if is_stream_file(file)
                    && XTREAM_FAMILIES
                        .iter()
                        .any(|known| family.eq_ignore_ascii_case(known)) =>
            {
                components.push(credential(user));
                components.push(credential(password));
            }
            [Some(user), Some(password), Some(file), None, None]
                if unprefixed_xtream && is_stream_file(file) =>
            {
                for text in [user, password] {
                    components.push(RawComponent {
                        text,
                        class: Class::UnprefixedXtream,
                        query_value: false,
                    });
                }
            }
            _ => {}
        }
    }
    components
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// `value` with every `%XX` decoded (and `+` read as a space when
/// `plus_as_space`), or `None` when there is nothing to decode. Invalid
/// escapes stay as written; invalid UTF-8 becomes U+FFFD.
fn decode(value: &str, plus_as_space: bool) -> Option<String> {
    if !value.contains('%') && !(plus_as_space && value.contains('+')) {
        return None;
    }
    let bytes = value.as_bytes();
    let mut out = Zeroizing::new(Vec::with_capacity(bytes.len()));
    let mut index = 0usize;
    while let Some(&byte) = bytes.get(index) {
        if byte == b'%'
            && let (Some(high), Some(low)) = (
                bytes.get(index + 1).copied().and_then(hex_value),
                bytes.get(index + 2).copied().and_then(hex_value),
            )
        {
            out.push((high << 4) | low);
            index += 3;
            continue;
        }
        out.push(if plus_as_space && byte == b'+' {
            b' '
        } else {
            byte
        });
        index += 1;
    }
    Some(String::from_utf8_lossy(&out).into_owned())
}

/// `value` with every `%XX` decoded, or `None` when it has no `%`. Invalid
/// escapes stay as written; invalid UTF-8 becomes U+FFFD.
pub fn percent_decode(value: &str) -> Option<String> {
    decode(value, false)
}

/// `lowered` clipped to [`MAX_NEEDLE_CHARS`]; `None` under `min` characters.
fn needle_form(lowered: &str, min: usize) -> Option<String> {
    let clipped = match lowered.char_indices().nth(MAX_NEEDLE_CHARS) {
        Some((end, _)) => lowered.get(..end).unwrap_or(lowered),
        None => lowered,
    };
    (clipped.chars().take(min).count() >= min).then(|| clipped.to_owned())
}

/// One sensitive component: at most two forms to match, the digest of its
/// whole canonical value, and its class.
struct Component {
    forms: Vec<String>,
    identity: [u8; 32],
    class: Class,
}

fn components_of(url: &str, unprefixed_xtream: bool) -> Vec<Component> {
    let mut out: Vec<Component> = Vec::new();
    let mut positions: HashMap<[u8; 32], usize> = HashMap::new();
    for raw in raw_components(url, unprefixed_xtream) {
        let min = raw.class.min_chars();
        let written = raw.text.to_lowercase();
        let decoded = decode(raw.text, raw.query_value).map(|text| text.to_lowercase());
        let written_form = needle_form(&written, min);
        let decoded_form = decoded.as_deref().and_then(|text| needle_form(text, min));
        let canonical = match (&decoded_form, &written_form, &decoded) {
            (Some(_), _, Some(decoded)) => decoded.as_str(),
            (_, Some(_), _) => written.as_str(),
            _ => continue,
        };
        let identity =
            blake3_identity_bytes(HashDomain::CatalogSourceCredentialIdentity, canonical);
        if let Some(&position) = positions.get(&identity) {
            // The same value seen again; a credential reading outranks.
            if raw.class == Class::Credential
                && let Some(known) = out.get_mut(position)
            {
                known.class = Class::Credential;
            }
            continue;
        }
        let mut forms: Vec<String> = Vec::with_capacity(2);
        for form in [written_form, decoded_form].into_iter().flatten() {
            if !forms.contains(&form) {
                forms.push(form);
            }
        }
        positions.insert(identity, out.len());
        out.push(Component {
            forms,
            identity,
            class: raw.class,
        });
    }
    out
}

/// Lowercase needles of at least four bytes, indexed by their first four
/// bytes, so a field is scanned once whatever the number of needles.
#[derive(Default)]
struct NeedleSet {
    needles: Vec<String>,
    by_prefix: HashMap<[u8; 4], Vec<usize>>,
    present: HashSet<String>,
}

impl NeedleSet {
    fn insert(&mut self, needle: String) {
        if self.present.contains(&needle) {
            return;
        }
        let Some(prefix) = needle
            .as_bytes()
            .get(..4)
            .and_then(|bytes| <[u8; 4]>::try_from(bytes).ok())
        else {
            return;
        };
        self.by_prefix
            .entry(prefix)
            .or_default()
            .push(self.needles.len());
        self.present.insert(needle.clone());
        self.needles.push(needle);
    }

    /// Every component of `url`, whatever its class.
    fn insert_url(&mut self, url: &str) {
        for component in components_of(url, is_unprefixed_xtream(url)) {
            for form in component.forms {
                self.insert(form);
            }
        }
    }

    fn len(&self) -> usize {
        self.needles.len()
    }

    /// Whether `haystack` (already lowercase) contains a needle.
    fn found_in(&self, haystack: &str) -> bool {
        if self.needles.is_empty() {
            return false;
        }
        let bytes = haystack.as_bytes();
        for (start, window) in bytes.windows(4).enumerate() {
            let Ok(prefix) = <[u8; 4]>::try_from(window) else {
                continue;
            };
            let Some(candidates) = self.by_prefix.get(&prefix) else {
                continue;
            };
            let rest = bytes.get(start..).unwrap_or(&[]);
            if candidates.iter().any(|id| {
                self.needles
                    .get(*id)
                    .is_some_and(|needle| rest.starts_with(needle.as_bytes()))
            }) {
                return true;
            }
        }
        false
    }
}

/// A text field as compared: lowercase as written, and lowercase
/// percent-decoded when it has an escape.
struct Haystack {
    written: String,
    decoded: Option<String>,
}

impl Haystack {
    fn of(field: &str) -> Self {
        Self {
            written: field.to_lowercase(),
            decoded: percent_decode(field).map(|decoded| decoded.to_lowercase()),
        }
    }

    fn found_in(&self, set: &NeedleSet) -> bool {
        set.found_in(&self.written) || self.decoded.as_deref().is_some_and(|d| set.found_in(d))
    }
}

/// The sensitive components of one entry's URLs: the stream URL, the logo and
/// the referrer, of both classes.
pub struct EntryCredentials(NeedleSet);

impl fmt::Debug for EntryCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EntryCredentials")
            .field("forms", &self.0.len())
            .finish()
    }
}

/// An offer that went through [`SecretSanitizer::sanitize`]. Only the
/// sanitizer builds one, and [`SnapshotKeys::admit`](super::key::SnapshotKeys::admit)
/// takes nothing else, so an offer cannot become a row without being
/// sanitized.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SanitizedOffer(NormalizedOffer);

impl SanitizedOffer {
    /// The offer, as sanitized.
    pub fn offer(&self) -> &NormalizedOffer {
        &self.0
    }

    pub(super) fn into_offer(self) -> NormalizedOffer {
        self.0
    }

    /// Test fixtures that exercise keying alone.
    #[cfg(test)]
    pub(super) fn assume_sanitized(offer: NormalizedOffer) -> Self {
        Self(offer)
    }
}

/// What sanitizing did to an offer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SanitizeOutcome {
    /// No field repeated a secret.
    Clean(SanitizedOffer),
    /// At least one optional field repeated a secret and is now absent.
    Redacted {
        /// The offer without those fields.
        offer: SanitizedOffer,
        /// How many fields were left absent.
        fields: u8,
    },
    /// The title repeated a secret; nothing is left to store.
    Rejected(EntryRejection),
}

/// The sanitizer of one sync. It holds the components of the configured URL
/// and of the header's guide URLs, and every credential seen so far, at most
/// 1 024 distinct ones with two forms each.
pub struct SecretSanitizer {
    config: NeedleSet,
    seen: NeedleSet,
    seen_identities: HashSet<[u8; 32]>,
}

impl fmt::Debug for SecretSanitizer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SecretSanitizer")
            .field("config_forms", &self.config.len())
            .field("seen_credentials", &self.seen_identities.len())
            .finish()
    }
}

impl SecretSanitizer {
    /// A sanitizer for a sync of a source configured with `config_url` (none
    /// for an upload).
    pub fn new(config_url: Option<&str>) -> Self {
        let mut config = NeedleSet::default();
        if let Some(url) = config_url {
            config.insert_url(url);
        }
        Self {
            config,
            seen: NeedleSet::default(),
            seen_identities: HashSet::new(),
        }
    }

    /// Distinct credentials seen so far in the sync.
    pub fn seen_credentials(&self) -> usize {
        self.seen_identities.len()
    }

    /// Adds the components of the header's guide URLs (`url-tvg`,
    /// `x-tvg-url`, each possibly a comma-separated list) to those of the
    /// configured URL: they are compared with every entry and do not count
    /// toward the limit.
    pub fn observe_header(&mut self, header: &M3uHeader) {
        let guides = header.epg_url.iter().map(SecretUrl::expose_raw).chain(
            header
                .attributes
                .iter()
                .filter(|(key, _)| GUIDE_URL_KEYS.contains(&key.as_str()))
                .map(|(_, value)| value.as_str()),
        );
        for list in guides {
            for url in list.split(',').map(str::trim) {
                if !url.is_empty() {
                    self.config.insert_url(url);
                }
            }
        }
    }

    /// Records the credentials of one entry's stream URL, whatever becomes of
    /// the entry, and returns the components of all its URLs. Reaching 1 024
    /// distinct credentials fails the sync.
    pub fn observe(&mut self, entry: &M3uEntry) -> Result<EntryCredentials, CatalogRefusal> {
        let mut own = NeedleSet::default();
        let unprefixed = matches!(
            entry.url_facts.format,
            UrlFormat::XtreamPath {
                prefixed: false,
                ..
            }
        );
        for component in components_of(entry.url.expose_raw(), unprefixed) {
            for form in &component.forms {
                own.insert(form.clone());
            }
            if component.class == Class::Credential
                && self.seen_identities.insert(component.identity)
            {
                for form in component.forms {
                    self.seen.insert(form);
                }
                if self.seen_identities.len() >= MAX_CREDENTIALS_PER_SYNC {
                    return Err(CatalogRefusal::new(refusal::TOO_MANY_CREDENTIALS));
                }
            }
        }
        let extra: [Option<&SecretUrl>; 2] = [
            entry.tvg_logo.as_ref(),
            entry.request_hints.referrer.as_ref(),
        ];
        for url in extra.into_iter().flatten() {
            own.insert_url(url.expose_raw());
        }
        Ok(EntryCredentials(own))
    }

    fn repeats_secret(&self, own: &EntryCredentials, field: &str) -> bool {
        let haystack = Haystack::of(field);
        haystack.found_in(&own.0)
            || haystack.found_in(&self.config)
            || haystack.found_in(&self.seen)
    }

    /// Compares every text field of `offer` with the three sets. A blanked
    /// field takes its technical values with it.
    pub fn sanitize(&self, own: &EntryCredentials, mut offer: NormalizedOffer) -> SanitizeOutcome {
        if self.repeats_secret(own, &offer.title_raw)
            || self.repeats_secret(own, &offer.title_normalized)
        {
            return SanitizeOutcome::Rejected(EntryRejection::SecretInMetadata);
        }
        let mut fields = 0u8;
        for field in [
            &mut offer.group_title,
            &mut offer.tvg_id,
            &mut offer.tvg_name,
        ] {
            if field
                .as_deref()
                .is_some_and(|value| self.repeats_secret(own, value))
            {
                *field = None;
                fields += 1;
            }
        }
        if fields > 0 {
            // Technical values come only from the text that is left.
            offer.read_technical_hints();
        }
        let offer = SanitizedOffer(offer);
        if fields == 0 {
            SanitizeOutcome::Clean(offer)
        } else {
            SanitizeOutcome::Redacted { offer, fields }
        }
    }
}

/// Checks an operator's source name, on creation and on every edit, against
/// the configured URL: a name that repeats one of its sensitive components is
/// `CATALOG_SOURCE_NAME_CONTAINS_SECRET`.
pub fn validate_source_name(
    raw_name: &str,
    config_url: Option<&str>,
) -> Result<SourceName, CatalogRefusal> {
    let name = SourceName::parse(raw_name)?;
    if let Some(url) = config_url {
        let mut set = NeedleSet::default();
        set.insert_url(url);
        if Haystack::of(name.as_str()).found_in(&set) {
            return Err(CatalogRefusal::new(refusal::NAME_CONTAINS_SECRET));
        }
    }
    Ok(name)
}

/// A source URL an operator gave: absolute `http` or `https` with a host and
/// no user information. `Debug` and `Display` print the parser's redacted
/// form (`scheme://host[:port]/…`); [`expose_raw`](Self::expose_raw) is the
/// one way to the text, to encrypt it or fetch it.
#[derive(Clone, PartialEq, Eq)]
pub struct SourceUrl(Zeroizing<String>);

impl SourceUrl {
    /// Checks an operator's URL. Blank is `CATALOG_SOURCE_URL_REQUIRED`; not
    /// an absolute URL with a host is `_URL_INVALID`; another scheme is
    /// `_URL_SCHEME_UNSUPPORTED`; a user or password before the host is
    /// `_URL_EMBEDDED_CREDENTIALS`.
    pub fn parse(raw: &str) -> Result<Self, CatalogRefusal> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(CatalogRefusal::new(refusal::URL_REQUIRED));
        }
        if super::domain::has_forbidden_control(trimmed) {
            return Err(CatalogRefusal::new(refusal::URL_INVALID));
        }
        let parsed =
            url::Url::parse(trimmed).map_err(|_| CatalogRefusal::new(refusal::URL_INVALID))?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err(CatalogRefusal::new(refusal::URL_SCHEME_UNSUPPORTED));
        }
        if !parsed.has_host() {
            return Err(CatalogRefusal::new(refusal::URL_INVALID));
        }
        let lenient_userinfo = trimmed
            .split_once("://")
            .map(|(_, rest)| rest.get(..authority_end(rest, true)).unwrap_or(rest))
            .is_some_and(|authority| authority.contains('@'));
        if !parsed.username().is_empty() || parsed.password().is_some() || lenient_userinfo {
            return Err(CatalogRefusal::new(refusal::URL_EMBEDDED_CREDENTIALS));
        }
        Ok(Self(Zeroizing::new(trimmed.to_owned())))
    }

    // The caller has already validated the server and built a query-free
    // get.php URL. Reserve for worst-case percent encoding before writing
    // either secret, so a reallocation cannot leave a partial password behind.
    pub(super) fn with_xtream_credentials(mut self, username: &str, password: &str) -> Self {
        let fixed = "?username=&password=&type=m3u_plus&output=ts";
        self.0
            .reserve(fixed.len() + 3 * (username.len() + password.len()));
        self.0.push('?');
        let start = self.0.len();
        url::form_urlencoded::Serializer::for_suffix(&mut *self.0, start)
            .append_pair("username", username)
            .append_pair("password", password)
            .append_pair("type", "m3u_plus")
            .append_pair("output", "ts")
            .finish();
        self
    }

    /// The URL text. Encrypt it or fetch it; never log it.
    pub fn expose_raw(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SourceUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "SourceUrl({})",
            path_for_inspection(self.expose_raw()).redacted()
        )
    }
}

impl fmt::Display for SourceUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&path_for_inspection(self.expose_raw()).redacted())
    }
}

#[cfg(test)]
#[path = "secrets_tests.rs"]
mod tests;
