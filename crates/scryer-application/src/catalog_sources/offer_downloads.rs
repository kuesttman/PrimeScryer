//! Durable identity for an explicit acquisition request.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use scryer_domain::download_identity::DownloadId;

use super::domain::{CatalogOffer, DomainViolation, check_id};
use super::offer_filename::offer_output_stem;
use crate::AppResult;

/// Maximum number of episodes associated with one explicit request.
pub const MAX_OFFER_TARGET_EPISODES: usize = 50;

/// The canonical, sorted set of local episode IDs in a request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OfferDownloadTarget {
    title_id: String,
    episode_ids: Vec<String>,
}

impl OfferDownloadTarget {
    /// Validates ID syntax and makes equivalent episode selections identical.
    pub fn new(title_id: String, mut episode_ids: Vec<String>) -> Result<Self, DomainViolation> {
        check_id("target_title_id", &title_id)?;
        if episode_ids.len() > MAX_OFFER_TARGET_EPISODES {
            return Err(DomainViolation::Length {
                field: "target_episode_ids",
            });
        }
        for id in &episode_ids {
            check_id("target_episode_id", id)?;
        }
        episode_ids.sort_unstable();
        episode_ids.dedup();
        Ok(Self {
            title_id,
            episode_ids,
        })
    }

    /// ID of the owning local title.
    pub fn title_id(&self) -> &str {
        &self.title_id
    }

    /// Sorted, distinct episode IDs, or an empty set for a movie.
    pub fn episode_ids(&self) -> &[String] {
        &self.episode_ids
    }
}

/// The facts known when an offer and its local target have been validated.
#[derive(Clone)]
pub struct OfferDownloadReservation {
    offer: CatalogOffer,
    target: OfferDownloadTarget,
    output_stem: String,
    download_id: DownloadId,
}

impl OfferDownloadReservation {
    /// Prepares the canonical download ID and checks the output stem.
    pub fn new(
        offer: CatalogOffer,
        target: OfferDownloadTarget,
    ) -> Result<Self, super::CatalogRefusal> {
        let output_stem = offer_output_stem(&offer)?;
        Ok(Self {
            offer,
            target,
            output_stem,
            download_id: DownloadId::new(),
        })
    }

    /// Offer whose snapshot is rechecked at reservation.
    pub fn offer(&self) -> &CatalogOffer {
        &self.offer
    }

    /// Local target of the request.
    pub fn target(&self) -> &OfferDownloadTarget {
        &self.target
    }

    /// Basename without a container extension.
    pub fn output_stem(&self) -> &str {
        &self.output_stem
    }

    /// Download identity to allocate if there is no open request.
    pub fn download_id(&self) -> DownloadId {
        self.download_id
    }
}

/// Result of reserving an open acquisition request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OfferDownloadAdmission {
    /// An open request acquired the unique key.
    Created(DownloadId),
    /// The existing open request covers the same offer and target.
    Existing(DownloadId),
    /// Source or snapshot stopped offering the requested item.
    Withdrawn,
    /// The source is an upload with no recoverable playlist.
    PlaylistUnavailable,
    /// Source acquisition was never enabled or was revoked.
    Unauthorized,
}

/// Persistence boundary for the offer-to-download link.
#[async_trait]
pub trait CatalogOfferDownloadRepository: Send + Sync {
    /// Creates a single open request, or returns the matching open request.
    async fn reserve_offer_download(
        &self,
        reservation: OfferDownloadReservation,
        now: DateTime<Utc>,
    ) -> AppResult<OfferDownloadAdmission>;
}
