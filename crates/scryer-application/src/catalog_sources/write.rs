//! The write form of an offer: the only value the offer store inserts.
//!
//! [`CatalogOffer`](super::domain::CatalogOffer) has public fields because the
//! store also reads rows back into it. Writing goes through
//! [`CatalogOfferWrite`] instead: its fields are private, and it is built only
//! from an offer that went through the secret sanitizer, with its ordinal and
//! duplicate ordinal. The constructor checks the final values against the
//! common domain (DOMAIN-MODEL section 3) and the column limits of the DDL, so
//! a value outside them is refused with an entry code before any bind, never
//! by the database. The normalized title is checked as stored: NFKC can make
//! it longer than the raw title.

use std::fmt;

use super::domain::{
    MAX_AUDIO_HINTS_JSON_BYTES, MAX_DUPLICATE_ORDINAL, MAX_ENTRIES_PER_SNAPSHOT,
    MAX_EPISODE_NUMBER, MAX_GROUP_TITLE_CHARS, MAX_KEY_VERSION, MAX_SEASON_NUMBER, MAX_TITLE_CHARS,
    MAX_TVG_ID_CHARS, MAX_TVG_NAME_CHARS, MAX_YEAR, MIN_YEAR, OfferKey, OfferKind, Resolution,
    VideoCodec, has_forbidden_control,
};
use super::key::{KEY_VERSION, PreparedOffer, offer_key};
use super::offer::NormalizedOffer;
use super::refusal::{self, CatalogRefusal};
use super::secrets::SanitizedOffer;

/// One offer ready to insert. Built only by [`CatalogOfferWrite::new`] from a
/// [`SanitizedOffer`], or by [`CatalogOfferWrite::from_prepared`] from the
/// [`PreparedOffer`] that [`SnapshotKeys::admit`](super::key::SnapshotKeys::admit)
/// built from one.
#[derive(Clone, PartialEq, Eq)]
pub struct CatalogOfferWrite {
    ordinal: i64,
    offer_key: OfferKey,
    key_version: i64,
    duplicate_ordinal: i64,
    kind: OfferKind,
    title_raw: String,
    title_normalized: String,
    year: Option<i64>,
    season_number: Option<i64>,
    episode_number: Option<i64>,
    group_title: Option<String>,
    tvg_id: Option<String>,
    tvg_name: Option<String>,
    resolution: Option<Resolution>,
    video_codec: Option<VideoCodec>,
    audio_hints_json: String,
}

impl CatalogOfferWrite {
    /// The write form of a sanitized offer at `ordinal` (its position among
    /// the accepted entries of the snapshot, from 1) with `duplicate_ordinal`
    /// (its position among the accepted entries with the same key, from 1).
    /// The key is computed from the offer.
    ///
    /// Refusals name an existing code: an ordinal outside 1 to 500 000 is
    /// `CATALOG_SOURCE_TOO_MANY_ENTRIES`; a duplicate ordinal outside 1 to 64
    /// is `CATALOG_SOURCE_ENTRY_DUPLICATE_LIMIT`; an empty raw title is
    /// `CATALOG_SOURCE_ENTRY_TITLE_MISSING`; text with NUL or another control
    /// character, or a number outside its column, is
    /// `CATALOG_SOURCE_ENTRY_DIRECTIVE_MALFORMED`; text longer than its column
    /// is `CATALOG_SOURCE_ENTRY_FIELD_TOO_LONG`.
    pub fn new(
        offer: SanitizedOffer,
        ordinal: i64,
        duplicate_ordinal: i64,
    ) -> Result<Self, CatalogRefusal> {
        let offer = offer.into_offer();
        let key = offer_key(&offer);
        Self::checked(offer, key, KEY_VERSION, ordinal, duplicate_ordinal)
    }

    /// The write form of an offer the snapshot builder keyed. A
    /// [`PreparedOffer`] is only ever built from a [`SanitizedOffer`], and it
    /// carries the key and ordinals computed from it; the same checks as
    /// [`Self::new`] apply.
    pub fn from_prepared(prepared: PreparedOffer) -> Result<Self, CatalogRefusal> {
        let key_version = prepared.key_version();
        let ordinal = prepared.ordinal();
        let duplicate_ordinal = prepared.duplicate_ordinal();
        // The row form hands the offer's fields over without copying them;
        // the ids it asks for are not used.
        let row = prepared.into_row(String::new(), String::new(), String::new());
        let offer = NormalizedOffer {
            kind: row.kind,
            title_raw: row.title_raw,
            title_normalized: row.title_normalized,
            year: row.year,
            season_number: row.season_number,
            episode_number: row.episode_number,
            group_title: row.group_title,
            tvg_id: row.tvg_id,
            tvg_name: row.tvg_name,
            resolution: row.resolution,
            video_codec: row.video_codec,
            audio_hints: row.audio_hints,
        };
        Self::checked(
            offer,
            row.offer_key,
            key_version,
            ordinal,
            duplicate_ordinal,
        )
    }

    fn checked(
        offer: NormalizedOffer,
        offer_key: OfferKey,
        key_version: i64,
        ordinal: i64,
        duplicate_ordinal: i64,
    ) -> Result<Self, CatalogRefusal> {
        let malformed = CatalogRefusal::new(refusal::ENTRY_DIRECTIVE_MALFORMED);
        if !(1..=MAX_ENTRIES_PER_SNAPSHOT).contains(&ordinal) {
            return Err(CatalogRefusal::new(refusal::TOO_MANY_ENTRIES));
        }
        if !(1..=MAX_DUPLICATE_ORDINAL).contains(&duplicate_ordinal) {
            return Err(CatalogRefusal::new(refusal::ENTRY_DUPLICATE_LIMIT));
        }
        if !(1..=MAX_KEY_VERSION).contains(&key_version) {
            return Err(malformed);
        }
        if offer.title_raw.is_empty() {
            return Err(CatalogRefusal::new(refusal::ENTRY_TITLE_MISSING));
        }
        check_text(&offer.title_raw, MAX_TITLE_CHARS)?;
        check_text(&offer.title_normalized, MAX_TITLE_CHARS)?;
        for (value, max) in [
            (offer.group_title.as_deref(), MAX_GROUP_TITLE_CHARS),
            (offer.tvg_id.as_deref(), MAX_TVG_ID_CHARS),
            (offer.tvg_name.as_deref(), MAX_TVG_NAME_CHARS),
        ] {
            if let Some(value) = value {
                check_text(value, max)?;
            }
        }
        for (value, min, max) in [
            (offer.year, MIN_YEAR, MAX_YEAR),
            (offer.season_number, 0, MAX_SEASON_NUMBER),
            (offer.episode_number, 0, MAX_EPISODE_NUMBER),
        ] {
            if value.is_some_and(|value| !(min..=max).contains(&value)) {
                return Err(malformed);
            }
        }
        let audio_hints_json = offer.audio_hints.to_json();
        if audio_hints_json.len() > MAX_AUDIO_HINTS_JSON_BYTES {
            return Err(CatalogRefusal::new(refusal::ENTRY_FIELD_TOO_LONG));
        }
        Ok(Self {
            ordinal,
            offer_key,
            key_version,
            duplicate_ordinal,
            kind: offer.kind,
            title_raw: offer.title_raw,
            title_normalized: offer.title_normalized,
            year: offer.year,
            season_number: offer.season_number,
            episode_number: offer.episode_number,
            group_title: offer.group_title,
            tvg_id: offer.tvg_id,
            tvg_name: offer.tvg_name,
            resolution: offer.resolution,
            video_codec: offer.video_codec,
            audio_hints_json,
        })
    }

    /// Position among the accepted entries of the snapshot, from 1.
    pub fn ordinal(&self) -> i64 {
        self.ordinal
    }

    /// The offer key.
    pub fn offer_key(&self) -> &OfferKey {
        &self.offer_key
    }

    /// Version of the key formula.
    pub fn key_version(&self) -> i64 {
        self.key_version
    }

    /// Position among the accepted entries with the same key, from 1.
    pub fn duplicate_ordinal(&self) -> i64 {
        self.duplicate_ordinal
    }

    /// What the offer is.
    pub fn kind(&self) -> OfferKind {
        self.kind
    }

    /// Title as written in the list.
    pub fn title_raw(&self) -> &str {
        &self.title_raw
    }

    /// Lookup form of the cleaned title, as stored.
    pub fn title_normalized(&self) -> &str {
        &self.title_normalized
    }

    /// Year.
    pub fn year(&self) -> Option<i64> {
        self.year
    }

    /// Season.
    pub fn season_number(&self) -> Option<i64> {
        self.season_number
    }

    /// Episode.
    pub fn episode_number(&self) -> Option<i64> {
        self.episode_number
    }

    /// Group.
    pub fn group_title(&self) -> Option<&str> {
        self.group_title.as_deref()
    }

    /// `tvg-id`.
    pub fn tvg_id(&self) -> Option<&str> {
        self.tvg_id.as_deref()
    }

    /// `tvg-name`.
    pub fn tvg_name(&self) -> Option<&str> {
        self.tvg_name.as_deref()
    }

    /// Canonical resolution.
    pub fn resolution(&self) -> Option<Resolution> {
        self.resolution
    }

    /// Canonical video codec.
    pub fn video_codec(&self) -> Option<VideoCodec> {
        self.video_codec
    }

    /// The stored `audio_hints_json`.
    pub fn audio_hints_json(&self) -> &str {
        &self.audio_hints_json
    }
}

/// Text of an offer column: no NUL or other control character, then at most
/// `max_chars` characters. A control character is checked first, so it is
/// reported as such even in a text that is also too long.
fn check_text(value: &str, max_chars: usize) -> Result<(), CatalogRefusal> {
    if has_forbidden_control(value) {
        return Err(CatalogRefusal::new(refusal::ENTRY_DIRECTIVE_MALFORMED));
    }
    if value.chars().take(max_chars.saturating_add(1)).count() > max_chars {
        return Err(CatalogRefusal::new(refusal::ENTRY_FIELD_TOO_LONG));
    }
    Ok(())
}

/// Prints structured fields and lengths, never list text.
impl fmt::Debug for CatalogOfferWrite {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CatalogOfferWrite")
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
            .field("audio_hints_json", &self.audio_hints_json)
            .finish()
    }
}

#[cfg(test)]
#[path = "write_tests.rs"]
mod tests;
