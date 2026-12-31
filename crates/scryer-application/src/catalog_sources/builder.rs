//! From parser items to offers ready to write: normalize, sanitize, key.
//!
//! [`SnapshotBuilder`] is the pure half of building a snapshot. The sync
//! feeds it every parser item in file order and writes the offers it returns
//! in batches; at the end it reads the counts and the fingerprint. Its state
//! depends only on the sequence of items, so batch boundaries change nothing,
//! and its memory is bounded by the declared limits (distinct keys and
//! credentials), never by the size of the list.

use primescryer_m3u::M3uItem;

use super::domain::RejectionCounts;
use super::key::{Admission, PreparedOffer, SnapshotKeys};
use super::offer::{EntryRejection, ItemOutcome, normalize_entry, normalize_item};
use super::refusal::CatalogRefusal;
use super::secrets::{SanitizeOutcome, SecretSanitizer};

/// The counts a snapshot stores when its reading ends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildSummary {
    /// Entries read: accepted plus rejected.
    pub entries_read: i64,
    /// Entries accepted.
    pub entries_accepted: i64,
    /// Entries rejected, whatever the number of fields that caused it.
    pub entries_rejected: i64,
    /// Rejections and redactions by code. `CATALOG_SOURCE_ENTRY_SECRET_IN_METADATA`
    /// counts fields: each field left absent, or the title of a rejected
    /// entry. The other codes count entries.
    pub rejections: RejectionCounts,
    /// Accepted entries that repeat an earlier key.
    pub duplicate_entries: i64,
}

/// Builds the offers of one snapshot.
#[derive(Debug)]
pub struct SnapshotBuilder {
    sanitizer: SecretSanitizer,
    keys: SnapshotKeys,
    rejections: RejectionCounts,
    entries_read: i64,
    entries_rejected: i64,
}

impl SnapshotBuilder {
    /// A builder for a sync of a source configured with `config_url` (none for
    /// an upload).
    pub fn new(config_url: Option<&str>) -> Self {
        Self {
            sanitizer: SecretSanitizer::new(config_url),
            keys: SnapshotKeys::new(),
            rejections: RejectionCounts::new(),
            entries_read: 0,
            entries_rejected: 0,
        }
    }

    /// Takes the next parser item. Returns the offer to write, `None` when
    /// the item yields none (the header, whose guide URLs join the configured
    /// URL's secrets, or a rejected entry), or the refusal that fails the
    /// whole sync.
    pub fn push(&mut self, item: &M3uItem) -> Result<Option<PreparedOffer>, CatalogRefusal> {
        self.push_from(item, false)
    }

    pub(super) fn push_from(
        &mut self,
        item: &M3uItem,
        stored_file: bool,
    ) -> Result<Option<PreparedOffer>, CatalogRefusal> {
        if let M3uItem::Header(header) = item {
            // Guide URLs of the header often repeat the account.
            self.sanitizer.observe_header(header);
            return Ok(None);
        }
        let M3uItem::Entry(entry) = item else {
            return match normalize_item(item) {
                ItemOutcome::Header => Ok(None),
                ItemOutcome::Refused(refusal) => Err(refusal),
                ItemOutcome::Rejected(rejection) => {
                    self.entries_read += 1;
                    self.reject(rejection);
                    Ok(None)
                }
                ItemOutcome::Offer(_) => Ok(None),
            };
        };
        self.entries_read += 1;
        let own = self.sanitizer.observe(entry)?;
        if stored_file && super::fetch::validate_file_address(entry.url.expose_raw()).is_err() {
            self.reject(EntryRejection::DirectiveMalformed);
            return Ok(None);
        }
        let offer = match normalize_entry(entry) {
            Ok(offer) => offer,
            Err(rejection) => {
                self.reject(rejection);
                return Ok(None);
            }
        };
        let offer = match self.sanitizer.sanitize(&own, offer) {
            SanitizeOutcome::Clean(offer) => offer,
            SanitizeOutcome::Redacted { offer, fields } => {
                // `rejections_json` counts fields; the entry is kept.
                for _ in 0..fields {
                    self.count(EntryRejection::SecretInMetadata);
                }
                offer
            }
            SanitizeOutcome::Rejected(rejection) => {
                self.reject(rejection);
                return Ok(None);
            }
        };
        match self.keys.admit(offer)? {
            Admission::Accepted(prepared) => Ok(Some(*prepared)),
            Admission::Rejected(rejection) => {
                self.reject(rejection);
                Ok(None)
            }
        }
    }

    fn reject(&mut self, rejection: EntryRejection) {
        self.entries_rejected += 1;
        self.count(rejection);
    }

    fn count(&mut self, rejection: EntryRejection) {
        // Every `EntryRejection` code is one of `ENTRY_REJECTIONS`, which
        // `record` accepts.
        let _ = self.rejections.record(rejection.code());
    }

    /// The counts so far.
    pub fn summary(&self) -> BuildSummary {
        BuildSummary {
            entries_read: self.entries_read,
            entries_accepted: self.keys.accepted(),
            entries_rejected: self.entries_rejected,
            rejections: self.rejections.clone(),
            duplicate_entries: self.keys.duplicate_entries(),
        }
    }

    /// The `key_fingerprint` of the offers accepted so far.
    pub fn fingerprint(&self) -> String {
        self.keys.fingerprint()
    }
}

#[cfg(test)]
#[path = "builder_tests.rs"]
mod tests;
