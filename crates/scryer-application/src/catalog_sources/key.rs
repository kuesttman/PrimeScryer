//! Offer key (DOMAIN-MODEL section 11), duplicate ordinals and the snapshot
//! key fingerprint.
//!
//! The key is a weak, textual identity: `key_version` 1, kind, normalized
//! title, year, season, episode and canonical `tvg-id`. Resolution, codec,
//! audio, group, `tvg-name` and the raw title stay out, so entries that differ
//! only in them are duplicates told apart by `duplicate_ordinal`. Nothing of
//! the entry URL is in the key. Every field has already been sanitized.

use std::collections::HashMap;
use std::fmt::Write as _;

use crate::helpers::{HashDomain, blake3_identity_bytes, blake3_identity_hex};

use super::domain::{
    CatalogOffer, MAX_DUPLICATE_ORDINAL, MAX_ENTRIES_PER_SNAPSHOT, MAX_TVG_ID_CHARS, OfferKey,
};
use super::offer::{EntryRejection, NormalizedOffer};
use super::refusal::{self, CatalogRefusal};
use super::secrets::SanitizedOffer;

/// Version of the key formula. A new formula needs a new version and an ADR.
pub const KEY_VERSION: i64 = 1;

/// Pairs hashed per fingerprint chunk; bounds the text held while hashing.
const FINGERPRINT_CHUNK_PAIRS: usize = 4_096;

/// The canonical `tvg-id` that enters the key: trimmed, lowercase,
/// 1 to 128 characters of `[a-z0-9._-]`; anything else is absent.
pub fn canonical_tvg_id(tvg_id: Option<&str>) -> Option<String> {
    let lowered = tvg_id?.trim().to_ascii_lowercase();
    let valid = !lowered.is_empty()
        && lowered.len() <= MAX_TVG_ID_CHARS
        && lowered.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-')
        });
    valid.then_some(lowered)
}

/// The text the key hashes: each field as `<bytes>:<value>`, an absent one
/// as `~`, in key order.
pub fn offer_key_input(offer: &NormalizedOffer) -> String {
    fn push(out: &mut String, value: Option<&str>) {
        match value {
            Some(value) => {
                let _ = write!(out, "{}:{value}", value.len());
            }
            None => out.push('~'),
        }
    }
    let number = |value: Option<i64>| value.map(|value| value.to_string());
    let mut out = String::with_capacity(offer.title_normalized.len() + 96);
    push(&mut out, Some(&KEY_VERSION.to_string()));
    push(&mut out, Some(offer.kind.as_str()));
    push(&mut out, Some(&offer.title_normalized));
    push(&mut out, number(offer.year).as_deref());
    push(&mut out, number(offer.season_number).as_deref());
    push(&mut out, number(offer.episode_number).as_deref());
    push(
        &mut out,
        canonical_tvg_id(offer.tvg_id.as_deref()).as_deref(),
    );
    out
}

fn offer_key_digest(offer: &NormalizedOffer) -> [u8; 32] {
    blake3_identity_bytes(HashDomain::CatalogSourceOfferKey, offer_key_input(offer))
}

/// The offer key: 64 lowercase hex digits.
pub fn offer_key(offer: &NormalizedOffer) -> OfferKey {
    OfferKey::from_digest(&offer_key_digest(offer))
}

/// An offer ready to write: the sanitized offer with its key and ordinals.
///
/// Only [`SnapshotKeys::admit`] builds one, from a [`SanitizedOffer`], so no
/// offer reaches a row without passing the secret sanitizer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedOffer {
    offer: NormalizedOffer,
    offer_key: OfferKey,
    key_version: i64,
    ordinal: i64,
    duplicate_ordinal: i64,
}

impl PreparedOffer {
    /// The sanitized, normalized offer.
    pub fn offer(&self) -> &NormalizedOffer {
        &self.offer
    }

    /// Its key.
    pub fn offer_key(&self) -> &OfferKey {
        &self.offer_key
    }

    /// Version of the key formula.
    pub fn key_version(&self) -> i64 {
        self.key_version
    }

    /// Position among the accepted entries of the snapshot, from 1.
    pub fn ordinal(&self) -> i64 {
        self.ordinal
    }

    /// Position among the accepted entries with the same key, from 1.
    pub fn duplicate_ordinal(&self) -> i64 {
        self.duplicate_ordinal
    }

    /// The row to insert.
    pub fn into_row(self, id: String, snapshot_id: String, source_id: String) -> CatalogOffer {
        let offer = self.offer;
        CatalogOffer {
            id,
            snapshot_id,
            source_id,
            ordinal: self.ordinal,
            offer_key: self.offer_key,
            key_version: self.key_version,
            duplicate_ordinal: self.duplicate_ordinal,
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
            audio_hints: offer.audio_hints,
        }
    }
}

/// What [`SnapshotKeys::admit`] did with an offer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Admission {
    /// Accepted with its key and ordinals (boxed: the rejection is one byte).
    Accepted(Box<PreparedOffer>),
    /// Left out and counted.
    Rejected(EntryRejection),
}

/// Keys of the snapshot being built, in file order.
///
/// It hands out the ordinal and the duplicate ordinal of each accepted offer
/// and computes the fingerprint at the end. The state depends only on the
/// sequence of offers, so how the caller splits its write batches changes
/// nothing. Memory is one 33-byte entry per distinct key, at most 500 000.
pub struct SnapshotKeys {
    multiplicities: HashMap<[u8; 32], u8>,
    accepted: i64,
    duplicate_entries: i64,
    max_entries: i64,
}

/// Prints the counts only.
impl std::fmt::Debug for SnapshotKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SnapshotKeys")
            .field("accepted", &self.accepted)
            .field("duplicate_entries", &self.duplicate_entries)
            .field("distinct_keys", &self.multiplicities.len())
            .finish()
    }
}

impl Default for SnapshotKeys {
    fn default() -> Self {
        Self::new()
    }
}

impl SnapshotKeys {
    /// No offer yet.
    pub fn new() -> Self {
        Self::with_max_entries(MAX_ENTRIES_PER_SNAPSHOT)
    }

    fn with_max_entries(max_entries: i64) -> Self {
        Self {
            multiplicities: HashMap::new(),
            accepted: 0,
            duplicate_entries: 0,
            max_entries,
        }
    }

    /// Keys the next offer of the list. More than 64 offers with one key
    /// reject the extra ones; more than 500 000 accepted offers fail the sync
    /// with `CATALOG_SOURCE_TOO_MANY_ENTRIES`.
    pub fn admit(&mut self, offer: SanitizedOffer) -> Result<Admission, CatalogRefusal> {
        let offer = offer.into_offer();
        let digest = offer_key_digest(&offer);
        let seen = self.multiplicities.get(&digest).copied().unwrap_or(0);
        if i64::from(seen) >= MAX_DUPLICATE_ORDINAL {
            return Ok(Admission::Rejected(EntryRejection::DuplicateLimit));
        }
        if self.accepted >= self.max_entries {
            return Err(CatalogRefusal::new(refusal::TOO_MANY_ENTRIES));
        }
        let duplicate_ordinal = seen.saturating_add(1);
        self.multiplicities.insert(digest, duplicate_ordinal);
        self.accepted += 1;
        if seen > 0 {
            self.duplicate_entries += 1;
        }
        Ok(Admission::Accepted(Box::new(PreparedOffer {
            offer,
            offer_key: OfferKey::from_digest(&digest),
            key_version: KEY_VERSION,
            ordinal: self.accepted,
            duplicate_ordinal: i64::from(duplicate_ordinal),
        })))
    }

    /// Offers accepted so far.
    pub fn accepted(&self) -> i64 {
        self.accepted
    }

    /// Accepted offers whose key an earlier offer already had.
    pub fn duplicate_entries(&self) -> i64 {
        self.duplicate_entries
    }

    /// Distinct keys so far.
    pub fn distinct_keys(&self) -> usize {
        self.multiplicities.len()
    }

    /// The `key_fingerprint`: equality of keys and multiplicities. It hashes
    /// the pairs `(offer_key, duplicate_ordinal)` in binary order, so it does
    /// not depend on the order of the list, and two lists whose entries differ
    /// only outside the key (a 720p and a 2160p copy) share it. It decides
    /// nothing; it is only shown.
    ///
    /// The pairs are hashed in chunks of 4 096 and the chunk digests once
    /// more, so the text held at a time stays small.
    pub fn fingerprint(&self) -> String {
        let mut keys: Vec<&[u8; 32]> = self.multiplicities.keys().collect();
        keys.sort_unstable();
        let mut chunk = String::new();
        let mut chunk_pairs = 0usize;
        let mut pairs = 0u64;
        let mut chunk_digests = String::new();
        fn flush(chunk: &mut String, chunk_digests: &mut String) {
            let digest = blake3_identity_hex(
                HashDomain::CatalogSourceKeyFingerprint,
                format!("chunk\n{chunk}"),
            );
            chunk_digests.push_str(&digest);
            chunk_digests.push('\n');
            chunk.clear();
        }
        for key in keys {
            let hex = OfferKey::from_digest(key);
            let count = self.multiplicities.get(key).copied().unwrap_or(0);
            for duplicate_ordinal in 1..=count {
                let _ = writeln!(chunk, "{hex}:{duplicate_ordinal}");
                chunk_pairs += 1;
                pairs += 1;
                if chunk_pairs == FINGERPRINT_CHUNK_PAIRS {
                    flush(&mut chunk, &mut chunk_digests);
                    chunk_pairs = 0;
                }
            }
        }
        if chunk_pairs > 0 {
            flush(&mut chunk, &mut chunk_digests);
        }
        blake3_identity_hex(
            HashDomain::CatalogSourceKeyFingerprint,
            format!("root\n{KEY_VERSION}\n{pairs}\n{chunk_digests}"),
        )
    }
}

#[cfg(test)]
#[path = "key_tests.rs"]
mod tests;
