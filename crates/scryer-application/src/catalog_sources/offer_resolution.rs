//! Resolves a bounded batch of offer keys against one fresh playlist read.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::io::BufRead;

use primescryer_m3u::{M3uItem, M3uLimits, M3uParser, RejectReason, SecretUrl};
use tokio::runtime::Handle;

use super::domain::OfferKey;
use super::fetch::CatalogListFetcher;
use super::key::offer_key;
use super::offer::normalize_entry;
use super::refusal::{self, CatalogRefusal};
use super::secrets::{SanitizeOutcome, SecretSanitizer, SourceUrl};
use super::sync_service::{BodyReader, SyncLimits, read_refusal};

/// Results of a complete read. Both the keys and the redacted URL values
/// are held in memory. An absent key carries the missing-offer refusal.
pub type OfferUrls = HashMap<OfferKey, Result<OfferUrl, CatalogRefusal>>;

/// A transfer URL with no printable URL components.
#[derive(Clone, PartialEq, Eq)]
pub struct OfferUrl(SecretUrl);

impl OfferUrl {
    /// Reads the URL to initiate the transfer.
    pub fn expose_raw(&self) -> &str {
        self.0.expose_raw()
    }
}

impl fmt::Debug for OfferUrl {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("OfferUrl([redacted])")
    }
}

/// Opens the original source using its configured fetch policy. The caller
/// supplies one set of pending keys for the source and owns serialization
/// of refreshes and the lifetime of the results.
pub async fn read_offer_urls(
    fetcher: &dyn CatalogListFetcher,
    source_url: SourceUrl,
    limits: SyncLimits,
    keys: HashSet<OfferKey>,
) -> Result<OfferUrls, CatalogRefusal> {
    if keys.is_empty() {
        return Ok(HashMap::new());
    }
    let body = fetcher.open(&source_url).await?;
    let handle = Handle::current();
    tokio::task::spawn_blocking(move || {
        scan(
            BodyReader::new(body, handle, None),
            source_url.expose_raw(),
            M3uLimits {
                max_total_bytes: limits.max_list_bytes,
                ..M3uLimits::default()
            },
            keys,
        )
    })
    .await
    .map_err(|_| CatalogRefusal::new(refusal::SYNC_ABORTED))?
}

fn scan(
    reader: impl BufRead,
    config_url: &str,
    limits: M3uLimits,
    keys: HashSet<OfferKey>,
) -> Result<OfferUrls, CatalogRefusal> {
    let mut parser = M3uParser::with_limits(reader, limits);
    let mut sanitizer = SecretSanitizer::new(Some(config_url));
    let missing = CatalogRefusal::new(refusal::OFFER_URL_MISSING);
    let ambiguous = CatalogRefusal::new(refusal::OFFER_URL_AMBIGUOUS);
    let mut results: OfferUrls = keys.into_iter().map(|key| (key, Err(missing))).collect();

    let mut accepted = false;
    while let Some(item) = parser.next() {
        if parser.stats().looks_like_hls_manifest() {
            return Err(CatalogRefusal::new(refusal::HLS_MANIFEST));
        }
        let entry = match item.map_err(|error| read_refusal(&error))? {
            M3uItem::Header(header) => {
                sanitizer.observe_header(&header);
                continue;
            }
            M3uItem::Entry(entry) => entry,
            // The sync refuses such a list as a whole, so its offers cannot
            // be told missing here.
            M3uItem::Rejected(rejection) if rejection.reason == RejectReason::LineTooLong => {
                return Err(CatalogRefusal::new(refusal::LINE_TOO_LONG).at_line(rejection.line));
            }
            _ => continue,
        };
        let own = sanitizer.observe(&entry)?;
        let Ok(offer) = normalize_entry(&entry) else {
            continue;
        };
        let offer = match sanitizer.sanitize(&own, offer) {
            SanitizeOutcome::Clean(offer) | SanitizeOutcome::Redacted { offer, .. } => offer,
            SanitizeOutcome::Rejected(_) => continue,
        };
        accepted = true;
        if let Some(result) = results.get_mut(&offer_key(offer.offer())) {
            match result {
                Ok(url) if url.0 != entry.url => {
                    *result = Err(ambiguous);
                }
                Err(reason) if *reason == missing => *result = Ok(OfferUrl(entry.url)),
                _ => {}
            }
        }
    }
    if parser.stats().looks_like_hls_manifest() {
        return Err(CatalogRefusal::new(refusal::HLS_MANIFEST));
    }
    if !accepted {
        let stats = parser.stats();
        let looks_like_m3u =
            stats.bytes_read == 0 || stats.header_lines > 0 || stats.entries_accepted > 0;
        return Err(CatalogRefusal::new(if looks_like_m3u {
            refusal::EMPTY
        } else {
            refusal::NOT_M3U
        }));
    }
    Ok(results)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog_sources::SnapshotBuilder;

    const CONFIG: &str = "https://example.invalid/catalog";
    const SINGLE: &str = "#EXTM3U\n#EXTINF:-1,Example Film (2024)\nhttps://example.invalid/movie/user/synthetic-secret/1.mkv\n";
    const DUPLICATE: &str = "#EXTINF:-1,Example Film (2024)\nhttps://example.invalid/movie/user/synthetic-secret/1.mkv\n";
    const CONFLICT: &str = "#EXTINF:-1,Example Film (2024)\nhttps://example.invalid/movie/user/synthetic-secret/2.mkv\n";

    fn key_from_sync() -> OfferKey {
        let mut builder = SnapshotBuilder::new(Some(CONFIG));
        M3uParser::with_limits(SINGLE.as_bytes(), M3uLimits::default())
            .find_map(|item| builder.push(&item.unwrap()).unwrap())
            .expect("fixture produces a synchronized offer")
            .offer_key()
            .clone()
    }

    #[test]
    fn repeated_url_is_accepted_and_later_distinct_url_is_ambiguous() {
        let key = key_from_sync();
        let duplicates = format!("{SINGLE}{DUPLICATE}");
        let read = |playlist: &str| {
            scan(
                playlist.as_bytes(),
                CONFIG,
                M3uLimits::default(),
                HashSet::from([key.clone()]),
            )
            .unwrap()
        };
        let result = read(&duplicates);
        assert!(result[&key].is_ok());
        assert!(!format!("{result:?}").contains("synthetic-secret"));
        let conflict = format!("{duplicates}{CONFLICT}{DUPLICATE}");
        assert_eq!(
            read(&conflict)[&key].as_ref().unwrap_err().reason(),
            refusal::OFFER_URL_AMBIGUOUS
        );
        assert_eq!(
            read(&SINGLE.replace("Example Film", "Different Film"))[&key]
                .as_ref()
                .unwrap_err()
                .reason(),
            refusal::OFFER_URL_MISSING
        );
        let too_long = format!(
            "{SINGLE}{}\n",
            "x".repeat(M3uLimits::default().max_line_bytes + 1)
        );
        for (playlist, reason) in [
            ("", refusal::EMPTY),
            ("#EXTM3U\n", refusal::EMPTY),
            ("<html>error</html>\n", refusal::NOT_M3U),
            (too_long.as_str(), refusal::LINE_TOO_LONG),
        ] {
            assert_eq!(
                scan(
                    playlist.as_bytes(),
                    CONFIG,
                    M3uLimits::default(),
                    HashSet::from([key.clone()])
                )
                .unwrap_err()
                .reason(),
                reason
            );
        }
    }
}
