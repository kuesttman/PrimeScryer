//! Domain types of the five `ps_catalog_*` tables and the common domain that
//! every write (and every restore) of them goes through.
//!
//! Common domain (DOMAIN-MODEL section 3): text is UTF-8 with no NUL and no
//! control character (C0 `U+0000..=U+001F`, DEL `U+007F` and C1
//! `U+0080..=U+009F`); limits count characters, JSON limits count bytes;
//! every integer is an `i64` when bound. A value outside the domain is refused
//! before it reaches SQL: an operator-facing value with a
//! [`CatalogRefusal`] code, an internal one with a typed [`DomainViolation`].
//! Neither ever carries the offending text.

use std::collections::BTreeMap;
use std::fmt;

use chrono::{DateTime, Utc};

use super::refusal::{self, CatalogRefusal};

/// Most sources per instance, archived ones included.
pub const MAX_SOURCES: i64 = 100;
/// Maximum transfer concurrency an operator can set for one source.
pub const MAX_SOURCE_ACQUISITION_CONNECTIONS: i64 = 50;
/// Longest source name, in characters.
pub const MAX_SOURCE_NAME_CHARS: usize = 120;
/// Longest id, in characters.
pub const MAX_ID_CHARS: usize = 64;
/// Shortest sync interval, in seconds (one hour).
pub const MIN_SYNC_INTERVAL_SECONDS: i64 = 3_600;
/// Longest sync interval, in seconds (thirty days).
pub const MAX_SYNC_INTERVAL_SECONDS: i64 = 2_592_000;
/// Sync interval of a new source, in seconds (one day).
pub const DEFAULT_SYNC_INTERVAL_SECONDS: i64 = 86_400;
/// Most accepted entries per snapshot.
pub const MAX_ENTRIES_PER_SNAPSHOT: i64 = 500_000;
/// Most distinct credentials tracked by one sync; reaching it fails the sync.
pub const MAX_CREDENTIALS_PER_SYNC: usize = 1_024;
/// Highest duplicate ordinal of one offer key in one snapshot.
pub const MAX_DUPLICATE_ORDINAL: i64 = 64;
/// Highest key version the tables accept.
pub const MAX_KEY_VERSION: i64 = 100;
/// Length of an offer key: lowercase hex of a 32-byte digest.
pub const OFFER_KEY_HEX_LEN: usize = 64;
/// Longest raw or normalized offer title, and longest decision title.
pub const MAX_TITLE_CHARS: usize = 512;
/// Longest group title.
pub const MAX_GROUP_TITLE_CHARS: usize = 256;
/// Longest `tvg-id`.
pub const MAX_TVG_ID_CHARS: usize = 128;
/// Longest `tvg-name`.
pub const MAX_TVG_NAME_CHARS: usize = 512;
/// Lowest offer year.
pub const MIN_YEAR: i64 = 1_870;
/// Highest offer year.
pub const MAX_YEAR: i64 = 2_200;
/// Highest season number.
pub const MAX_SEASON_NUMBER: i64 = 9_999;
/// Highest episode number.
pub const MAX_EPISODE_NUMBER: i64 = 99_999;
/// Longest canonical resolution, codec or audio hint.
pub const MAX_CANONICAL_HINT_CHARS: usize = 16;
/// Largest `audio_hints_json`, in bytes.
pub const MAX_AUDIO_HINTS_JSON_BYTES: usize = 512;
/// Largest `rejections_json`, in bytes.
pub const MAX_REJECTIONS_JSON_BYTES: usize = 4_096;
/// Largest `candidates_json`, in bytes.
pub const MAX_CANDIDATES_JSON_BYTES: usize = 768;
/// Most candidates kept per comparison row.
pub const MAX_CANDIDATES: usize = 5;
/// Highest confidence and candidate score.
pub const MAX_CONFIDENCE: i64 = 100;
/// Longest policy version label.
pub const MAX_POLICY_VERSION_CHARS: usize = 64;
/// Longest facet name.
pub const MAX_FACET_CHARS: usize = 32;
/// Snapshot summaries kept per source after pruning.
pub const SNAPSHOTS_RETAINED_PER_SOURCE: i64 = 30;
/// Accepted entries written per transaction while building a snapshot.
pub const BUILD_BATCH_SIZE: usize = 1_000;
/// Offers compared per batch.
pub const COMPARE_BATCH_SIZE: usize = 1_000;
/// Offers deleted per pruning batch.
pub const PURGE_BATCH_SIZE: usize = 5_000;

/// Page size bounds of one kind of list: the default and the maximum.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageLimits {
    /// Rows returned when the caller asks for no size.
    pub default: i64,
    /// Most rows one page may return.
    pub max: i64,
}

impl PageLimits {
    /// The page size to use for a requested size: the default when none was
    /// asked, the maximum when more was asked, and at least one row.
    pub fn clamp(self, requested: Option<i64>) -> i64 {
        requested.unwrap_or(self.default).clamp(1, self.max)
    }
}

/// Sources, by name: one page holds every source an instance may keep.
pub const SOURCE_PAGE: PageLimits = PageLimits {
    default: MAX_SOURCES,
    max: MAX_SOURCES,
};
/// Offers and comparison rows.
pub const OFFER_PAGE: PageLimits = PageLimits {
    default: 100,
    max: 200,
};
/// Snapshot history.
pub const SNAPSHOT_PAGE: PageLimits = PageLimits {
    default: 20,
    max: 100,
};
/// Review decisions.
pub const DECISION_PAGE: PageLimits = PageLimits {
    default: 50,
    max: 100,
};

/// Why an internal value is outside the common domain. Typed, so callers
/// match the variant; it names the field, never the value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DomainViolation {
    /// The text carries NUL or another control character.
    ControlCharacter {
        /// Column the value was meant for.
        field: &'static str,
    },
    /// The text is shorter or longer than the column allows.
    Length {
        /// Column the value was meant for.
        field: &'static str,
    },
    /// The id is empty, too long or uses a character ids never carry.
    Id {
        /// Column the value was meant for.
        field: &'static str,
    },
    /// The number is outside the column's range.
    OutOfRange {
        /// Column the value was meant for.
        field: &'static str,
    },
    /// The stored value is not one this build knows.
    UnknownValue {
        /// Column the value was read from.
        field: &'static str,
    },
    /// The JSON text is not in the column's fixed format.
    Json {
        /// Column the value was meant for.
        field: &'static str,
    },
    /// Two fields of the row contradict a table invariant.
    Invariant {
        /// The invariant, as a stable label.
        rule: &'static str,
    },
}

impl fmt::Display for DomainViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ControlCharacter { field } => {
                write!(f, "catalog sources: {field} contains a control character")
            }
            Self::Length { field } => write!(f, "catalog sources: {field} has an invalid length"),
            Self::Id { field } => write!(f, "catalog sources: {field} is not a valid id"),
            Self::OutOfRange { field } => write!(f, "catalog sources: {field} is out of range"),
            Self::UnknownValue { field } => {
                write!(f, "catalog sources: {field} holds an unknown value")
            }
            Self::Json { field } => write!(f, "catalog sources: {field} is not in its format"),
            Self::Invariant { rule } => write!(f, "catalog sources: invariant {rule} violated"),
        }
    }
}

impl std::error::Error for DomainViolation {}

/// Whether `c` is outside the text domain: C0, DEL or C1.
pub const fn is_forbidden_control(c: char) -> bool {
    matches!(c, '\u{0}'..='\u{1F}' | '\u{7F}'..='\u{9F}')
}

/// Whether `value` carries NUL or another forbidden control character.
pub fn has_forbidden_control(value: &str) -> bool {
    value.chars().any(is_forbidden_control)
}

/// Number of characters in `value`, counting no further than `limit + 1`, so
/// a hostile value costs no more than the limit to measure.
fn chars_up_to(value: &str, limit: usize) -> usize {
    value.chars().take(limit.saturating_add(1)).count()
}

/// Checks `value` against the text domain and a character range.
pub fn check_text(
    field: &'static str,
    value: &str,
    min_chars: usize,
    max_chars: usize,
) -> Result<(), DomainViolation> {
    let count = chars_up_to(value, max_chars);
    if count < min_chars || count > max_chars {
        return Err(DomainViolation::Length { field });
    }
    if has_forbidden_control(value) {
        return Err(DomainViolation::ControlCharacter { field });
    }
    Ok(())
}

/// Checks an optional text column.
pub fn check_optional_text(
    field: &'static str,
    value: Option<&str>,
    max_chars: usize,
) -> Result<(), DomainViolation> {
    value.map_or(Ok(()), |value| check_text(field, value, 0, max_chars))
}

/// Checks an id: 1 to 64 ASCII letters, digits, `-` or `_`. Application ids
/// are UUIDs; the narrow alphabet is also what `candidates_json` allows
/// without escaping.
pub fn check_id(field: &'static str, value: &str) -> Result<(), DomainViolation> {
    let valid = !value.is_empty()
        && value.len() <= MAX_ID_CHARS
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if valid {
        Ok(())
    } else {
        Err(DomainViolation::Id { field })
    }
}

fn check_optional_id(field: &'static str, value: Option<&str>) -> Result<(), DomainViolation> {
    value.map_or(Ok(()), |value| check_id(field, value))
}

fn check_range(field: &'static str, value: i64, min: i64, max: i64) -> Result<(), DomainViolation> {
    if (min..=max).contains(&value) {
        Ok(())
    } else {
        Err(DomainViolation::OutOfRange { field })
    }
}

fn check_non_negative(field: &'static str, value: i64) -> Result<(), DomainViolation> {
    check_range(field, value, 0, i64::MAX)
}

fn check_optional_range(
    field: &'static str,
    value: Option<i64>,
    min: i64,
    max: i64,
) -> Result<(), DomainViolation> {
    value.map_or(Ok(()), |value| check_range(field, value, min, max))
}

/// Checks a short ASCII label: 1 to `max` characters of `[a-z0-9._-]`.
fn check_label(field: &'static str, value: &str, max: usize) -> Result<(), DomainViolation> {
    let valid = !value.is_empty()
        && value.len() <= max
        && value.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-')
        });
    if valid {
        Ok(())
    } else {
        Err(DomainViolation::Length { field })
    }
}

/// The reason code of the area that `value` names, if it names one. Stored
/// reasons are codes, never text, so reading one back goes through here.
pub fn known_reason(value: &str) -> Option<&'static str> {
    refusal::ALL.iter().copied().find(|reason| *reason == value)
}

fn check_optional_reason(field: &'static str, value: Option<&str>) -> Result<(), DomainViolation> {
    match value {
        Some(value) if known_reason(value).is_none() => {
            Err(DomainViolation::UnknownValue { field })
        }
        _ => Ok(()),
    }
}

macro_rules! stored_enum {
    (
        $(#[$meta:meta])*
        $name:ident {
            $( $(#[$vmeta:meta])* $variant:ident => $text:literal ),+ $(,)?
        }
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub enum $name {
            $( $(#[$vmeta])* $variant ),+
        }

        impl $name {
            /// Every value, in declaration order.
            pub const ALL: &'static [$name] = &[$($name::$variant),+];

            /// The stored text.
            pub const fn as_str(self) -> &'static str {
                match self {
                    $( $name::$variant => $text ),+
                }
            }

            /// Reads a stored value; `None` for one this build does not know.
            pub fn parse(value: &str) -> Option<Self> {
                match value {
                    $( $text => Some($name::$variant), )+
                    _ => None,
                }
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }
    };
}

stored_enum! {
    /// How a source reads its list (`ps_catalog_sources.adapter`).
    SourceAdapter {
        /// An M3U or M3U8 playlist.
        M3u => "m3u",
    }
}

stored_enum! {
    /// Where the list comes from (`ps_catalog_sources.origin`).
    SourceOrigin {
        /// Fetched from the stored, encrypted URL.
        Url => "url",
        /// Uploaded by the operator.
        Upload => "upload",
    }
}

stored_enum! {
    /// Which destinations a URL source may reach (`network_policy`).
    NetworkPolicy {
        /// Public destinations only.
        PublicOnly => "public_only",
    }
}

stored_enum! {
    /// What started a sync (`ps_catalog_source_snapshots.trigger_source`).
    SyncTrigger {
        /// The scheduled job.
        Schedule => "schedule",
        /// The operator's sync button.
        Manual => "manual",
        /// An upload.
        Upload => "upload",
    }
}

stored_enum! {
    /// Life cycle of a snapshot (`ps_catalog_source_snapshots.status`).
    SnapshotStatus {
        /// Being written by a sync.
        Building => "building",
        /// The snapshot the source currently offers.
        Active => "active",
        /// Replaced by a newer active snapshot.
        Superseded => "superseded",
        /// The sync failed or was interrupted.
        Failed => "failed",
    }
}

impl SnapshotStatus {
    /// Whether the status may move to `next`. States only move forward:
    /// `building -> active -> superseded` and `building -> failed`.
    pub const fn can_advance_to(self, next: Self) -> bool {
        matches!(
            (self, next),
            (Self::Building, Self::Active)
                | (Self::Building, Self::Failed)
                | (Self::Active, Self::Superseded)
        )
    }

    /// Whether no further transition leaves this status.
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Superseded | Self::Failed)
    }
}

stored_enum! {
    /// State of the comparison of an active snapshot (`comparison_status`).
    ComparisonStatus {
        /// A new round is due.
        Pending => "pending",
        /// A round is running; it continues from the stored cursor.
        Running => "running",
        /// The round finished; counts are valid.
        Complete => "complete",
        /// Reading the local catalog failed.
        Failed => "failed",
    }
}

stored_enum! {
    /// Result of the last sync of a source (`last_sync_outcome`).
    SyncOutcome {
        /// A snapshot was activated.
        Activated => "activated",
        /// The sync failed; `last_sync_reason` names why.
        Failed => "failed",
    }
}

stored_enum! {
    /// What an offer is (`ps_catalog_offers.kind`).
    OfferKind {
        /// A film.
        Movie => "movie",
        /// One episode of a series.
        Episode => "episode",
        /// Nothing in the entry says, or it names a range of episodes.
        Unknown => "unknown",
    }
}

stored_enum! {
    /// Verdict of the comparison of one offer (`ps_catalog_matches.verdict`).
    MatchVerdict {
        /// The local catalog has a file linked to the target now.
        Owned => "owned",
        /// The target exists locally with no linked file now.
        Missing => "missing",
        /// Owned, but the offer has a higher resolution.
        VersionDiffers => "version_differs",
        /// No local title fits the offer, or the operator rejected it.
        NotInCatalog => "not_in_catalog",
        /// Anything else.
        Uncertain => "uncertain",
    }
}

stored_enum! {
    /// The operator's decision on an offer key.
    ReviewDecision {
        /// The offer is the decided target.
        Accept => "accept",
        /// The offer is not in the catalog.
        Reject => "reject",
        /// Keep the heuristic verdict, out of plan and review.
        Ignore => "ignore",
    }
}

stored_enum! {
    /// Canonical resolution read from a closed list of list tags.
    Resolution {
        /// 480 lines.
        P480 => "480p",
        /// 576 lines.
        P576 => "576p",
        /// 720 lines.
        P720 => "720p",
        /// 1080 lines.
        P1080 => "1080p",
        /// 2160 lines.
        P2160 => "2160p",
    }
}

impl Resolution {
    /// Frame height in lines, for comparing with a file's `video_height`.
    pub const fn height(self) -> i64 {
        match self {
            Self::P480 => 480,
            Self::P576 => 576,
            Self::P720 => 720,
            Self::P1080 => 1_080,
            Self::P2160 => 2_160,
        }
    }
}

stored_enum! {
    /// Canonical video codec read from a closed list of list tags.
    VideoCodec {
        /// H.264 / AVC.
        H264 => "h264",
        /// H.265 / HEVC.
        Hevc => "hevc",
        /// AV1.
        Av1 => "av1",
        /// VP9.
        Vp9 => "vp9",
        /// Xvid.
        Xvid => "xvid",
    }
}

stored_enum! {
    /// Canonical audio hint read from a closed list of list tags.
    AudioHint {
        /// Two audio tracks ("dual áudio").
        Dual => "dual",
        /// Dubbed.
        Dub => "dub",
        /// Subtitled.
        Leg => "leg",
        /// National (original Brazilian) audio.
        Nacional => "nacional",
        /// AAC.
        Aac => "aac",
        /// Dolby Digital.
        Ac3 => "ac3",
        /// Dolby Digital Plus.
        Eac3 => "eac3",
        /// DTS.
        Dts => "dts",
        /// Dolby TrueHD.
        Truehd => "truehd",
        /// Dolby Atmos.
        Atmos => "atmos",
    }
}

/// The audio hints of an offer: a set of canonical values, kept in
/// declaration order so the stored JSON is deterministic.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AudioHints(std::collections::BTreeSet<AudioHint>);

impl AudioHints {
    /// No hint.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a hint; a repeated one is kept once.
    pub fn insert(&mut self, hint: AudioHint) {
        self.0.insert(hint);
    }

    /// Whether there is no hint.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The hints, in declaration order.
    pub fn iter(&self) -> impl Iterator<Item = AudioHint> + '_ {
        self.0.iter().copied()
    }

    /// The stored form: a compact JSON array of strings, `[]` when empty.
    pub fn to_json(&self) -> String {
        let mut out = String::from("[");
        for (index, hint) in self.0.iter().enumerate() {
            if index > 0 {
                out.push(',');
            }
            out.push('"');
            out.push_str(hint.as_str());
            out.push('"');
        }
        out.push(']');
        out
    }

    /// Reads the stored form back. Only the exact form [`to_json`] writes is
    /// accepted: known hints, no spaces, no repeats, in declaration order.
    ///
    /// [`to_json`]: Self::to_json
    pub fn parse_json(value: &str) -> Result<Self, DomainViolation> {
        const FIELD: &str = "audio_hints_json";
        let invalid = DomainViolation::Json { field: FIELD };
        if value.len() > MAX_AUDIO_HINTS_JSON_BYTES {
            return Err(invalid);
        }
        let inner = value
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
            .ok_or(invalid)?;
        let mut hints = Self::new();
        if inner.is_empty() {
            return Ok(hints);
        }
        let mut previous: Option<AudioHint> = None;
        for item in inner.split(',') {
            let text = item
                .strip_prefix('"')
                .and_then(|rest| rest.strip_suffix('"'))
                .ok_or(invalid)?;
            let hint = AudioHint::parse(text).ok_or(invalid)?;
            if previous.is_some_and(|previous| previous >= hint) {
                return Err(invalid);
            }
            previous = Some(hint);
            hints.insert(hint);
        }
        Ok(hints)
    }
}

/// A source name an operator gave: trimmed, 1 to 120 characters, no control
/// character. Whether it repeats a secret of the source URL is checked
/// separately, against the configured URL.
#[derive(Clone, PartialEq, Eq)]
pub struct SourceName(String);

impl SourceName {
    /// Reads an operator's name: blank is `CATALOG_SOURCE_NAME_REQUIRED`, too
    /// long or with a control character is `CATALOG_SOURCE_NAME_INVALID`.
    pub fn parse(raw: &str) -> Result<Self, CatalogRefusal> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(CatalogRefusal::new(refusal::NAME_REQUIRED));
        }
        check_text("name", trimmed, 1, MAX_SOURCE_NAME_CHARS)
            .map_err(|_| CatalogRefusal::new(refusal::NAME_INVALID))?;
        Ok(Self(trimmed.to_owned()))
    }

    /// The name.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Prints the length only: a name is operator text.
impl fmt::Debug for SourceName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SourceName")
            .field("chars", &self.0.chars().count())
            .finish()
    }
}

/// A sync interval between one hour and thirty days, in seconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyncInterval(i64);

impl SyncInterval {
    /// Checks an interval; outside the range is
    /// `CATALOG_SOURCE_INTERVAL_INVALID`.
    pub fn new(seconds: i64) -> Result<Self, CatalogRefusal> {
        if (MIN_SYNC_INTERVAL_SECONDS..=MAX_SYNC_INTERVAL_SECONDS).contains(&seconds) {
            Ok(Self(seconds))
        } else {
            Err(CatalogRefusal::new(refusal::INTERVAL_INVALID))
        }
    }

    /// The interval in seconds.
    pub const fn seconds(self) -> i64 {
        self.0
    }
}

impl Default for SyncInterval {
    fn default() -> Self {
        Self(DEFAULT_SYNC_INTERVAL_SECONDS)
    }
}

/// An offer key: 64 lowercase hex digits.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct OfferKey(String);

impl OfferKey {
    /// Reads a stored key.
    pub fn parse(value: &str) -> Result<Self, DomainViolation> {
        let valid = value.len() == OFFER_KEY_HEX_LEN
            && value
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        if valid {
            Ok(Self(value.to_owned()))
        } else {
            Err(DomainViolation::Length { field: "offer_key" })
        }
    }

    /// The key of a 32-byte digest, as lowercase hex.
    pub fn from_digest(digest: &[u8; 32]) -> Self {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut out = String::with_capacity(OFFER_KEY_HEX_LEN);
        for byte in digest {
            out.push(char::from(HEX[usize::from(byte >> 4)]));
            out.push(char::from(HEX[usize::from(byte & 0x0f)]));
        }
        Self(out)
    }

    /// The key.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for OfferKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Counts of entry rejections and redactions of one snapshot, keyed by the
/// codes of [`refusal::ENTRY_REJECTIONS`] (`rejections_json`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RejectionCounts(BTreeMap<&'static str, i64>);

impl RejectionCounts {
    /// No count.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds one to `code`. A code outside [`refusal::ENTRY_REJECTIONS`] is a
    /// programming error and is refused.
    pub fn record(&mut self, code: &'static str) -> Result<(), DomainViolation> {
        if !refusal::ENTRY_REJECTIONS.contains(&code) {
            return Err(DomainViolation::UnknownValue {
                field: "rejections_json",
            });
        }
        let slot = self.0.entry(code).or_insert(0);
        *slot = slot.saturating_add(1);
        Ok(())
    }

    /// The count of `code`.
    pub fn get(&self, code: &str) -> i64 {
        self.0.get(code).copied().unwrap_or(0)
    }

    /// Every code with its count, codes in byte order.
    pub fn iter(&self) -> impl Iterator<Item = (&'static str, i64)> + '_ {
        self.0.iter().map(|(code, count)| (*code, *count))
    }

    /// Sum of every count.
    pub fn total(&self) -> i64 {
        self.0
            .values()
            .fold(0i64, |total, count| total.saturating_add(*count))
    }

    /// The stored form: compact JSON object, keys in byte order, `{}` when
    /// empty. Six codes of at most 48 bytes and an `i64` each stay well under
    /// the 4096-byte column.
    pub fn to_json(&self) -> String {
        let mut out = String::from("{");
        for (index, (code, count)) in self.0.iter().enumerate() {
            if index > 0 {
                out.push(',');
            }
            out.push('"');
            out.push_str(code);
            out.push_str("\":");
            out.push_str(&count.to_string());
        }
        out.push('}');
        out
    }

    /// Reads the stored form back: known codes with non-negative integer
    /// counts, nothing else.
    pub fn parse_json(value: &str) -> Result<Self, DomainViolation> {
        let invalid = DomainViolation::Json {
            field: "rejections_json",
        };
        if value.len() > MAX_REJECTIONS_JSON_BYTES {
            return Err(invalid);
        }
        let parsed: BTreeMap<String, serde_json::Value> =
            serde_json::from_str(value).map_err(|_| invalid)?;
        let mut counts = Self::new();
        for (key, count) in parsed {
            let code = refusal::ENTRY_REJECTIONS
                .iter()
                .copied()
                .find(|code| *code == key)
                .ok_or(invalid)?;
            let count = count.as_i64().filter(|count| *count >= 0).ok_or(invalid)?;
            counts.0.insert(code, count);
        }
        Ok(counts)
    }
}

/// One candidate of a comparison row (`candidates_json`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatchCandidate {
    /// Local title id.
    pub title_id: String,
    /// Score from 0 to 100.
    pub score: i64,
    /// Evidence code, at most 48 ASCII characters of `[A-Za-z0-9_-]`.
    pub reason: String,
}

impl MatchCandidate {
    fn check(&self) -> Result<(), DomainViolation> {
        let field = "candidates_json";
        check_id(field, &self.title_id)?;
        check_range(field, self.score, 0, MAX_CONFIDENCE)?;
        let reason_ok = !self.reason.is_empty()
            && self.reason.len() <= refusal::MAX_COMPARE_REASON_CHARS
            && self
                .reason
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
        if reason_ok {
            Ok(())
        } else {
            Err(DomainViolation::Json { field })
        }
    }

    /// The stored form of up to five candidates: compact JSON, keys
    /// `title_id`, `score` and `reason` in that order, no escapes.
    pub fn encode_all(candidates: &[MatchCandidate]) -> Result<String, DomainViolation> {
        if candidates.len() > MAX_CANDIDATES {
            return Err(DomainViolation::Json {
                field: "candidates_json",
            });
        }
        let mut out = String::from("[");
        for (index, candidate) in candidates.iter().enumerate() {
            candidate.check()?;
            if index > 0 {
                out.push(',');
            }
            out.push_str("{\"title_id\":\"");
            out.push_str(&candidate.title_id);
            out.push_str("\",\"score\":");
            out.push_str(&candidate.score.to_string());
            out.push_str(",\"reason\":\"");
            out.push_str(&candidate.reason);
            out.push_str("\"}");
        }
        out.push(']');
        if out.len() > MAX_CANDIDATES_JSON_BYTES {
            return Err(DomainViolation::Json {
                field: "candidates_json",
            });
        }
        Ok(out)
    }

    /// Reads the stored form back. Anything [`encode_all`] would not write is
    /// refused: spaces, other keys or key order, escapes, signs, fractions,
    /// exponents, leading zeros, more than five objects.
    ///
    /// [`encode_all`]: Self::encode_all
    pub fn decode_all(value: &str) -> Result<Vec<MatchCandidate>, DomainViolation> {
        let invalid = DomainViolation::Json {
            field: "candidates_json",
        };
        if value.len() > MAX_CANDIDATES_JSON_BYTES {
            return Err(invalid);
        }
        let mut rest = value.strip_prefix('[').ok_or(invalid)?;
        let mut candidates = Vec::new();
        if let Some(after) = rest.strip_prefix(']') {
            return if after.is_empty() {
                Ok(candidates)
            } else {
                Err(invalid)
            };
        }
        loop {
            rest = rest.strip_prefix("{\"title_id\":\"").ok_or(invalid)?;
            let (title_id, after) = rest.split_once('"').ok_or(invalid)?;
            rest = after.strip_prefix(",\"score\":").ok_or(invalid)?;
            let digits_end = rest.find(|c: char| !c.is_ascii_digit()).ok_or(invalid)?;
            let (digits, after) = rest.split_at(digits_end);
            if digits.is_empty()
                || (digits.len() > 1 && digits.starts_with('0'))
                || digits.len() > 3
            {
                return Err(invalid);
            }
            let score: i64 = digits.parse().map_err(|_| invalid)?;
            rest = after.strip_prefix(",\"reason\":\"").ok_or(invalid)?;
            let (reason, after) = rest.split_once('"').ok_or(invalid)?;
            rest = after.strip_prefix('}').ok_or(invalid)?;
            let candidate = MatchCandidate {
                title_id: title_id.to_owned(),
                score,
                reason: reason.to_owned(),
            };
            candidate.check()?;
            candidates.push(candidate);
            if candidates.len() > MAX_CANDIDATES {
                return Err(invalid);
            }
            if let Some(after) = rest.strip_prefix(',') {
                rest = after;
                continue;
            }
            return if rest == "]" {
                Ok(candidates)
            } else {
                Err(invalid)
            };
        }
    }
}

/// A row of `ps_catalog_sources`.
#[derive(Clone, PartialEq)]
pub struct CatalogSource {
    /// Id.
    pub id: String,
    /// Operator's name.
    pub name: SourceName,
    /// How the list is read.
    pub adapter: SourceAdapter,
    /// Where the list comes from.
    pub origin: SourceOrigin,
    /// The encrypted source URL; required for a URL source.
    pub url_encrypted: Option<String>,
    /// Bumped whenever the URL or the network policy changes.
    pub url_revision: i64,
    /// Whether the schedule syncs it.
    pub enabled: bool,
    /// Whether the operator authorized acquisition from this source.
    pub acquisition_enabled: bool,
    /// Maximum simultaneous transfers from this source.
    pub acquisition_connections: i64,
    /// Destinations it may reach.
    pub network_policy: NetworkPolicy,
    /// Sync interval.
    pub sync_interval: SyncInterval,
    /// Next scheduled sync.
    pub next_sync_at: Option<DateTime<Utc>>,
    /// Last generation handed out.
    pub last_generation: i64,
    /// When the last sync ended.
    pub last_sync_at: Option<DateTime<Utc>>,
    /// How the last sync ended.
    pub last_sync_outcome: Option<SyncOutcome>,
    /// Reason code of the last failed sync.
    pub last_sync_reason: Option<&'static str>,
    /// Generation of the last sync.
    pub last_sync_generation: Option<i64>,
    /// Entries accepted by the last sync.
    pub last_sync_entries_accepted: Option<i64>,
    /// Entries rejected by the last sync.
    pub last_sync_entries_rejected: Option<i64>,
    /// When it was archived.
    pub archived_at: Option<DateTime<Utc>>,
    /// Who archived it.
    pub archived_by_user_id: Option<String>,
    /// Who created it.
    pub created_by_user_id: Option<String>,
    /// Creation time.
    pub created_at: DateTime<Utc>,
    /// Last update time.
    pub updated_at: DateTime<Utc>,
}

impl CatalogSource {
    /// Checks the row against the common domain and the table invariants.
    pub fn validate(&self) -> Result<(), DomainViolation> {
        check_id("id", &self.id)?;
        check_text("name", self.name.as_str(), 1, MAX_SOURCE_NAME_CHARS)?;
        check_range(
            "acquisition_connections",
            self.acquisition_connections,
            1,
            MAX_SOURCE_ACQUISITION_CONNECTIONS,
        )?;
        if let Some(url) = &self.url_encrypted {
            check_text("url_encrypted", url, 1, usize::MAX)?;
        }
        check_non_negative("url_revision", self.url_revision)?;
        check_non_negative("last_generation", self.last_generation)?;
        check_optional_range(
            "last_sync_generation",
            self.last_sync_generation,
            1,
            i64::MAX,
        )?;
        check_optional_range(
            "last_sync_entries_accepted",
            self.last_sync_entries_accepted,
            0,
            i64::MAX,
        )?;
        check_optional_range(
            "last_sync_entries_rejected",
            self.last_sync_entries_rejected,
            0,
            i64::MAX,
        )?;
        check_optional_reason("last_sync_reason", self.last_sync_reason)?;
        check_optional_id("archived_by_user_id", self.archived_by_user_id.as_deref())?;
        check_optional_id("created_by_user_id", self.created_by_user_id.as_deref())?;
        if self.origin == SourceOrigin::Upload && self.url_encrypted.is_some() {
            return Err(DomainViolation::Invariant {
                rule: "upload_origin_has_no_url",
            });
        }
        if self.archived_at.is_some() && (self.enabled || self.next_sync_at.is_some()) {
            return Err(DomainViolation::Invariant {
                rule: "archived_source_is_disabled_and_unscheduled",
            });
        }
        Ok(())
    }
}

/// Never prints the encrypted URL or the name.
impl fmt::Debug for CatalogSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CatalogSource")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("adapter", &self.adapter)
            .field("origin", &self.origin)
            .field("has_url", &self.url_encrypted.is_some())
            .field("url_revision", &self.url_revision)
            .field("enabled", &self.enabled)
            .field("network_policy", &self.network_policy)
            .field("sync_interval", &self.sync_interval)
            .field("last_generation", &self.last_generation)
            .field("last_sync_outcome", &self.last_sync_outcome)
            .field("last_sync_reason", &self.last_sync_reason)
            .field("archived", &self.archived_at.is_some())
            .finish_non_exhaustive()
    }
}

/// A row of `ps_catalog_source_snapshots`.
#[derive(Debug, Clone, PartialEq)]
pub struct CatalogSnapshot {
    /// Id.
    pub id: String,
    /// Source id.
    pub source_id: String,
    /// Generation, from 1.
    pub generation: i64,
    /// What started the sync.
    pub trigger: SyncTrigger,
    /// Life-cycle state.
    pub status: SnapshotStatus,
    /// Reason code of a failed snapshot.
    pub failure_reason: Option<&'static str>,
    /// URL revision the sync read.
    pub url_revision: i64,
    /// Entries read.
    pub entries_read: i64,
    /// Entries accepted.
    pub entries_accepted: i64,
    /// Entries rejected.
    pub entries_rejected: i64,
    /// Rejection and redaction counts by code.
    pub rejections: RejectionCounts,
    /// Accepted entries that repeat an earlier key.
    pub duplicate_entries: i64,
    /// Bytes read.
    pub bytes_read: i64,
    /// Equality fingerprint of keys and multiplicities.
    pub key_fingerprint: Option<String>,
    /// Comparison state.
    pub comparison_status: ComparisonStatus,
    /// Comparison round.
    pub comparison_run: i64,
    /// Last compared ordinal of the round.
    pub comparison_cursor: i64,
    /// Policy of the last complete round.
    pub comparison_policy_version: Option<String>,
    /// Reason code of a failed comparison.
    pub comparison_failure_reason: Option<&'static str>,
    /// When the last round completed.
    pub comparison_completed_at: Option<DateTime<Utc>>,
    /// Owned verdicts of the round.
    pub owned_count: i64,
    /// Missing verdicts of the round.
    pub missing_count: i64,
    /// Version-differs verdicts of the round.
    pub version_differs_count: i64,
    /// Not-in-catalog verdicts of the round.
    pub not_in_catalog_count: i64,
    /// Uncertain verdicts of the round.
    pub uncertain_count: i64,
    /// When its offers finished pruning.
    pub offers_purged_at: Option<DateTime<Utc>>,
    /// When the sync started.
    pub started_at: DateTime<Utc>,
    /// When the sync ended.
    pub completed_at: Option<DateTime<Utc>>,
    /// When it became active.
    pub activated_at: Option<DateTime<Utc>>,
    /// When it was superseded.
    pub superseded_at: Option<DateTime<Utc>>,
}

impl CatalogSnapshot {
    /// Checks the row against the common domain and the table invariants.
    pub fn validate(&self) -> Result<(), DomainViolation> {
        check_id("id", &self.id)?;
        check_id("source_id", &self.source_id)?;
        check_range("generation", self.generation, 1, i64::MAX)?;
        check_optional_reason("failure_reason", self.failure_reason)?;
        check_optional_reason("comparison_failure_reason", self.comparison_failure_reason)?;
        for (field, value) in [
            ("url_revision", self.url_revision),
            ("entries_read", self.entries_read),
            ("entries_accepted", self.entries_accepted),
            ("entries_rejected", self.entries_rejected),
            ("duplicate_entries", self.duplicate_entries),
            ("bytes_read", self.bytes_read),
            ("comparison_run", self.comparison_run),
            ("comparison_cursor", self.comparison_cursor),
            ("owned_count", self.owned_count),
            ("missing_count", self.missing_count),
            ("version_differs_count", self.version_differs_count),
            ("not_in_catalog_count", self.not_in_catalog_count),
            ("uncertain_count", self.uncertain_count),
        ] {
            check_non_negative(field, value)?;
        }
        check_range(
            "entries_accepted",
            self.entries_accepted,
            0,
            MAX_ENTRIES_PER_SNAPSHOT,
        )?;
        if self.rejections.to_json().len() > MAX_REJECTIONS_JSON_BYTES {
            return Err(DomainViolation::Json {
                field: "rejections_json",
            });
        }
        if let Some(fingerprint) = &self.key_fingerprint {
            OfferKey::parse(fingerprint).map_err(|_| DomainViolation::Length {
                field: "key_fingerprint",
            })?;
        }
        if let Some(version) = &self.comparison_policy_version {
            check_label(
                "comparison_policy_version",
                version,
                MAX_POLICY_VERSION_CHARS,
            )?;
        }
        if self.status == SnapshotStatus::Failed && self.failure_reason.is_none() {
            return Err(DomainViolation::Invariant {
                rule: "failed_snapshot_names_reason",
            });
        }
        Ok(())
    }
}

/// A row of `ps_catalog_offers`.
#[derive(Clone, PartialEq, Eq)]
pub struct CatalogOffer {
    /// Id.
    pub id: String,
    /// Snapshot id.
    pub snapshot_id: String,
    /// Source id.
    pub source_id: String,
    /// Position among the accepted entries, from 1.
    pub ordinal: i64,
    /// Weak identity of the offer.
    pub offer_key: OfferKey,
    /// Version of the key formula.
    pub key_version: i64,
    /// Position among the offers with the same key, from 1.
    pub duplicate_ordinal: i64,
    /// What it is.
    pub kind: OfferKind,
    /// Title as written in the list.
    pub title_raw: String,
    /// Lookup form of the cleaned title.
    pub title_normalized: String,
    /// Year.
    pub year: Option<i64>,
    /// Season.
    pub season_number: Option<i64>,
    /// Episode.
    pub episode_number: Option<i64>,
    /// Group.
    pub group_title: Option<String>,
    /// `tvg-id`.
    pub tvg_id: Option<String>,
    /// `tvg-name`.
    pub tvg_name: Option<String>,
    /// Canonical resolution.
    pub resolution: Option<Resolution>,
    /// Canonical video codec.
    pub video_codec: Option<VideoCodec>,
    /// Canonical audio hints.
    pub audio_hints: AudioHints,
}

impl CatalogOffer {
    /// Checks the row against the common domain and the column limits.
    pub fn validate(&self) -> Result<(), DomainViolation> {
        check_id("id", &self.id)?;
        check_id("snapshot_id", &self.snapshot_id)?;
        check_id("source_id", &self.source_id)?;
        check_range("ordinal", self.ordinal, 1, MAX_ENTRIES_PER_SNAPSHOT)?;
        check_range("key_version", self.key_version, 1, MAX_KEY_VERSION)?;
        check_range(
            "duplicate_ordinal",
            self.duplicate_ordinal,
            1,
            MAX_DUPLICATE_ORDINAL,
        )?;
        check_text("title_raw", &self.title_raw, 1, MAX_TITLE_CHARS)?;
        check_text(
            "title_normalized",
            &self.title_normalized,
            0,
            MAX_TITLE_CHARS,
        )?;
        check_optional_range("year", self.year, MIN_YEAR, MAX_YEAR)?;
        check_optional_range("season_number", self.season_number, 0, MAX_SEASON_NUMBER)?;
        check_optional_range("episode_number", self.episode_number, 0, MAX_EPISODE_NUMBER)?;
        check_optional_text(
            "group_title",
            self.group_title.as_deref(),
            MAX_GROUP_TITLE_CHARS,
        )?;
        check_optional_text("tvg_id", self.tvg_id.as_deref(), MAX_TVG_ID_CHARS)?;
        check_optional_text("tvg_name", self.tvg_name.as_deref(), MAX_TVG_NAME_CHARS)?;
        if self.audio_hints.to_json().len() > MAX_AUDIO_HINTS_JSON_BYTES {
            return Err(DomainViolation::Json {
                field: "audio_hints_json",
            });
        }
        Ok(())
    }
}

/// Prints structured fields and lengths, never list text.
impl fmt::Debug for CatalogOffer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CatalogOffer")
            .field("id", &self.id)
            .field("snapshot_id", &self.snapshot_id)
            .field("ordinal", &self.ordinal)
            .field("offer_key", &self.offer_key)
            .field("key_version", &self.key_version)
            .field("duplicate_ordinal", &self.duplicate_ordinal)
            .field("kind", &self.kind)
            .field("title_chars", &self.title_raw.chars().count())
            .field("year", &self.year)
            .field("season_number", &self.season_number)
            .field("episode_number", &self.episode_number)
            .field("has_group", &self.group_title.is_some())
            .field("has_tvg_id", &self.tvg_id.is_some())
            .field("has_tvg_name", &self.tvg_name.is_some())
            .field("resolution", &self.resolution)
            .field("video_codec", &self.video_codec)
            .field("audio_hints", &self.audio_hints)
            .finish_non_exhaustive()
    }
}

/// A row of `ps_catalog_matches`.
#[derive(Clone, PartialEq)]
pub struct CatalogMatch {
    /// Offer id.
    pub offer_id: String,
    /// Snapshot id.
    pub snapshot_id: String,
    /// Round that wrote the row, from 1.
    pub comparison_run: i64,
    /// Copy of the offer key.
    pub offer_key: OfferKey,
    /// Copy of the offer's normalized title.
    pub sort_key: String,
    /// Verdict.
    pub verdict: MatchVerdict,
    /// Comparison reason, one of [`refusal::COMPARE_REASONS`].
    pub reason_code: Option<&'static str>,
    /// Confidence from 0 to 100.
    pub confidence: i64,
    /// Target title.
    pub target_title_id: Option<String>,
    /// Target episode.
    pub target_episode_id: Option<String>,
    /// Facet of the target title.
    pub target_facet: Option<String>,
    /// Up to five candidates.
    pub candidates: Vec<MatchCandidate>,
    /// Decision applied by the round.
    pub decision: Option<ReviewDecision>,
    /// In the acquisition plan.
    pub in_plan: bool,
    /// In the review queue.
    pub in_review: bool,
    /// Comparison policy.
    pub policy_version: String,
    /// When the round computed it.
    pub computed_at: DateTime<Utc>,
}

impl CatalogMatch {
    /// Checks the row against the common domain and the table invariants.
    pub fn validate(&self) -> Result<(), DomainViolation> {
        check_id("offer_id", &self.offer_id)?;
        check_id("snapshot_id", &self.snapshot_id)?;
        check_range("comparison_run", self.comparison_run, 1, i64::MAX)?;
        check_text("sort_key", &self.sort_key, 0, MAX_TITLE_CHARS)?;
        check_range("confidence", self.confidence, 0, MAX_CONFIDENCE)?;
        if let Some(reason) = self.reason_code
            && !refusal::COMPARE_REASONS.contains(&reason)
        {
            return Err(DomainViolation::UnknownValue {
                field: "reason_code",
            });
        }
        check_optional_id("target_title_id", self.target_title_id.as_deref())?;
        check_optional_id("target_episode_id", self.target_episode_id.as_deref())?;
        if let Some(facet) = &self.target_facet {
            check_label("target_facet", facet, MAX_FACET_CHARS)?;
        }
        MatchCandidate::encode_all(&self.candidates)?;
        check_label(
            "policy_version",
            &self.policy_version,
            MAX_POLICY_VERSION_CHARS,
        )?;
        if self.target_episode_id.is_some() && self.target_title_id.is_none() {
            return Err(DomainViolation::Invariant {
                rule: "episode_target_requires_title_target",
            });
        }
        if self.in_plan && self.in_review {
            return Err(DomainViolation::Invariant {
                rule: "plan_and_review_are_exclusive",
            });
        }
        Ok(())
    }
}

/// Prints structured fields, never the title.
impl fmt::Debug for CatalogMatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CatalogMatch")
            .field("offer_id", &self.offer_id)
            .field("snapshot_id", &self.snapshot_id)
            .field("comparison_run", &self.comparison_run)
            .field("offer_key", &self.offer_key)
            .field("verdict", &self.verdict)
            .field("reason_code", &self.reason_code)
            .field("confidence", &self.confidence)
            .field("target_title_id", &self.target_title_id)
            .field("target_episode_id", &self.target_episode_id)
            .field("target_facet", &self.target_facet)
            .field("candidates", &self.candidates)
            .field("decision", &self.decision)
            .field("in_plan", &self.in_plan)
            .field("in_review", &self.in_review)
            .field("policy_version", &self.policy_version)
            .finish_non_exhaustive()
    }
}

/// A row of `ps_catalog_review_decisions`.
#[derive(Clone, PartialEq, Eq)]
pub struct CatalogReviewDecision {
    /// Source id.
    pub source_id: String,
    /// Decided key.
    pub offer_key: OfferKey,
    /// Version of the key formula.
    pub key_version: i64,
    /// The decision.
    pub decision: ReviewDecision,
    /// Target title of an accept.
    pub target_title_id: Option<String>,
    /// Target episode of an accept.
    pub target_episode_id: Option<String>,
    /// Normalized title of the decided offer.
    pub offer_title: String,
    /// Who decided.
    pub decided_by_user_id: String,
    /// When.
    pub decided_at: DateTime<Utc>,
}

impl CatalogReviewDecision {
    /// Checks the row against the common domain and the table invariants.
    pub fn validate(&self) -> Result<(), DomainViolation> {
        check_id("source_id", &self.source_id)?;
        check_range("key_version", self.key_version, 1, MAX_KEY_VERSION)?;
        check_optional_id("target_title_id", self.target_title_id.as_deref())?;
        check_optional_id("target_episode_id", self.target_episode_id.as_deref())?;
        check_text("offer_title", &self.offer_title, 0, MAX_TITLE_CHARS)?;
        check_id("decided_by_user_id", &self.decided_by_user_id)?;
        if self.target_episode_id.is_some() && self.target_title_id.is_none() {
            return Err(DomainViolation::Invariant {
                rule: "episode_target_requires_title_target",
            });
        }
        match self.decision {
            ReviewDecision::Accept if self.target_title_id.is_none() => {
                Err(DomainViolation::Invariant {
                    rule: "accept_requires_target",
                })
            }
            ReviewDecision::Reject | ReviewDecision::Ignore
                if self.target_title_id.is_some() || self.target_episode_id.is_some() =>
            {
                Err(DomainViolation::Invariant {
                    rule: "reject_and_ignore_have_no_target",
                })
            }
            _ => Ok(()),
        }
    }
}

/// Prints the decision and ids, never the title.
impl fmt::Debug for CatalogReviewDecision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CatalogReviewDecision")
            .field("source_id", &self.source_id)
            .field("offer_key", &self.offer_key)
            .field("key_version", &self.key_version)
            .field("decision", &self.decision)
            .field("target_title_id", &self.target_title_id)
            .field("target_episode_id", &self.target_episode_id)
            .field("offer_title_chars", &self.offer_title.chars().count())
            .field("decided_by_user_id", &self.decided_by_user_id)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
#[path = "domain_tests.rs"]
mod tests;
