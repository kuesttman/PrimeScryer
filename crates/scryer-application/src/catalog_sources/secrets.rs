//! Secret sanitizing (DOMAIN-MODEL section 10, items a to d; owner decision
//! D5, provisional).
//!
//! Before an offer is bound, each of its text fields is compared with three
//! sets of sensitive components: those of the entry's own URL, those of the
//! source's configured URL, and the in-memory set of credentials already seen
//! in the same sync. Sensitive components are the user and password of the
//! user information, every query value, the fragment, and the user and
//! password segments of the Xtream form `/{movie|series|live}/{u}/{p}/…`.
//! Only values of 4 or more characters count; they are compared without
//! regard to case, both as written and percent-decoded, on both sides. A field
//! that contains one becomes absent and is counted
//! (`CATALOG_SOURCE_ENTRY_SECRET_IN_METADATA`); an entry whose title would be
//! left empty is rejected. Reaching 1 024 distinct credentials fails the sync
//! with `CATALOG_SOURCE_TOO_MANY_CREDENTIALS`: nothing is dropped silently.
//!
//! Out of the guarantee, as the model declares: metadata that repeats a
//! credential first seen in a later entry, and a secret in a form this module
//! cannot recognize (base64, a generic path segment, fewer than 4 characters).
//!
//! No type here prints a value in `Debug`: each prints counts or a redacted
//! form; the outcome only wraps offers, whose `Debug` hides their text.

use std::collections::{HashMap, HashSet};
use std::fmt;

use primescryer_m3u::{M3uEntry, SecretUrl};

use super::domain::{MAX_CREDENTIALS_PER_SYNC, SourceName};
use super::offer::{EntryRejection, NormalizedOffer};
use super::refusal::{self, CatalogRefusal};

/// Shortest component that counts as a secret, in characters.
pub const MIN_SECRET_CHARS: usize = 4;

/// Longest prefix of a component kept for matching, in characters. A field
/// that contains a component also contains its prefix, so clipping can only
/// redact more, never less; it bounds memory at 1 024 credentials.
const MAX_NEEDLE_CHARS: usize = 128;

/// Path families of the Xtream form whose next two segments are the user and
/// the password.
const XTREAM_FAMILIES: [&str; 3] = ["movie", "series", "live"];

/// The raw sensitive components of `url`, as written. Both readings of an
/// ambiguous authority are taken: the standard one, where `/`, `?` or `#`
/// end it, and the lenient one, where only `/` does (`user:12#34@host`).
fn raw_components(url: &str) -> Vec<&str> {
    let url = url.trim();
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let mut components = Vec::new();
    for lenient in [false, true] {
        let host_end = |text: &str| {
            if lenient {
                text.find('/')
            } else {
                text.find(['/', '?', '#'])
            }
            .unwrap_or(text.len())
        };
        let authority = rest.get(..host_end(rest)).unwrap_or(rest);
        let after_userinfo = match authority.rfind('@') {
            Some(at) => {
                let userinfo = authority.get(..at).unwrap_or("");
                match userinfo.split_once(':') {
                    Some((user, password)) => {
                        components.push(user);
                        components.push(password);
                    }
                    None => components.push(userinfo),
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
            push_pair_values(query, &mut components);
        }
        if let Some(fragment) = fragment {
            components.push(fragment);
            push_pair_values(fragment, &mut components);
        }
        let mut segments = path.split('/').filter(|segment| !segment.is_empty());
        if let Some(family) = segments.next()
            && XTREAM_FAMILIES
                .iter()
                .any(|known| family.eq_ignore_ascii_case(known))
            && let (Some(user), Some(password), Some(_id)) =
                (segments.next(), segments.next(), segments.next())
        {
            components.push(user);
            components.push(password);
        }
    }
    components
}

/// Values of `key=value` pairs split on `&` or `;`; a piece without `=` is a
/// value as a whole.
fn push_pair_values<'a>(pairs: &'a str, out: &mut Vec<&'a str>) {
    for piece in pairs.split(['&', ';']) {
        out.push(piece.split_once('=').map_or(piece, |(_, value)| value));
    }
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// `value` with every `%XX` decoded, or `None` when it has no `%`. Invalid
/// escapes stay as written; invalid UTF-8 becomes U+FFFD.
pub fn percent_decode(value: &str) -> Option<String> {
    if !value.contains('%') {
        return None;
    }
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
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
        out.push(byte);
        index += 1;
    }
    Some(String::from_utf8_lossy(&out).into_owned())
}

/// Lowercase, clipped to [`MAX_NEEDLE_CHARS`]; `None` under the minimum.
fn needle_form(value: &str) -> Option<String> {
    let lowered = value.to_lowercase();
    let clipped = match lowered.char_indices().nth(MAX_NEEDLE_CHARS) {
        Some((end, _)) => lowered.get(..end).unwrap_or(&lowered).to_owned(),
        None => lowered,
    };
    (clipped.chars().take(MIN_SECRET_CHARS).count() >= MIN_SECRET_CHARS).then_some(clipped)
}

/// One sensitive component: its forms to match and its identity to count.
struct Component {
    forms: Vec<String>,
    identity: String,
}

fn components_of(url: &str) -> Vec<Component> {
    let mut out: Vec<Component> = Vec::new();
    let mut identities: HashSet<String> = HashSet::new();
    for raw in raw_components(url) {
        let decoded = percent_decode(raw);
        let raw_form = needle_form(raw);
        let decoded_form = decoded.as_deref().and_then(needle_form);
        let Some(identity) = decoded_form.clone().or_else(|| raw_form.clone()) else {
            continue;
        };
        if !identities.insert(identity.clone()) {
            continue;
        }
        let forms: Vec<String> = [raw_form, decoded_form].into_iter().flatten().collect();
        out.push(Component { forms, identity });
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

    fn insert_url(&mut self, url: &str) {
        for component in components_of(url) {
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
/// the referrer.
pub struct EntryCredentials(NeedleSet);

impl fmt::Debug for EntryCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EntryCredentials")
            .field("forms", &self.0.len())
            .finish()
    }
}

/// What sanitizing did to an offer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SanitizeOutcome {
    /// No field repeated a secret.
    Clean(NormalizedOffer),
    /// At least one optional field repeated a secret and is now absent.
    Redacted {
        /// The offer without those fields.
        offer: NormalizedOffer,
        /// How many fields were left absent.
        fields: u8,
    },
    /// The title repeated a secret; nothing is left to store.
    Rejected(EntryRejection),
}

/// The sanitizer of one sync. It holds the configured URL's components and
/// every credential seen so far, at most 1 024 distinct ones.
pub struct SecretSanitizer {
    config: NeedleSet,
    seen: NeedleSet,
    seen_identities: HashSet<String>,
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

    /// Records the credentials of one entry's stream URL, whatever becomes of
    /// the entry, and returns the components of all its URLs. Reaching 1 024
    /// distinct credentials fails the sync.
    pub fn observe(&mut self, entry: &M3uEntry) -> Result<EntryCredentials, CatalogRefusal> {
        let mut own = NeedleSet::default();
        for component in components_of(entry.url.expose_raw()) {
            for form in &component.forms {
                own.insert(form.clone());
                self.seen.insert(form.clone());
            }
            self.seen_identities.insert(component.identity);
            if self.seen_identities.len() >= MAX_CREDENTIALS_PER_SYNC {
                return Err(CatalogRefusal::new(refusal::TOO_MANY_CREDENTIALS));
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

    /// Compares every text field of `offer` with the three sets.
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
pub struct SourceUrl(SecretUrl);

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
        // The authority ends at the first `/` or `?`: neither may appear
        // unencoded in user information, so an `@` after them is path or
        // query. A `#` does not end it here, so a password with an unencoded
        // `#` (`user:12#34@host`) is still seen.
        let lenient_userinfo = trimmed
            .split_once("://")
            .map(|(_, rest)| {
                rest.get(..rest.find(['/', '?']).unwrap_or(rest.len()))
                    .unwrap_or(rest)
            })
            .is_some_and(|authority| authority.contains('@'));
        if !parsed.username().is_empty() || parsed.password().is_some() || lenient_userinfo {
            return Err(CatalogRefusal::new(refusal::URL_EMBEDDED_CREDENTIALS));
        }
        Ok(Self(SecretUrl::new(trimmed)))
    }

    /// The URL text. Encrypt it or fetch it; never log it.
    pub fn expose_raw(&self) -> &str {
        self.0.expose_raw()
    }
}

impl fmt::Debug for SourceUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SourceUrl({})", self.0.redacted())
    }
}

impl fmt::Display for SourceUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0.redacted())
    }
}

#[cfg(test)]
#[path = "secrets_tests.rs"]
mod tests;
