//! Durable identity for an explicit acquisition request.

use std::collections::{HashMap, HashSet};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use scryer_domain::download_identity::DownloadId;

use super::domain::{CatalogOffer, DomainViolation, check_id};
use super::offer_filename::offer_output_stem;
use super::refusal::{self, CatalogRefusal};
use crate::AppResult;

/// Maximum number of episodes associated with one explicit request.
pub const MAX_OFFER_TARGET_EPISODES: usize = 50;
/// Maximum number of offers in a single acquisition call.
pub const MAX_OFFER_DOWNLOAD_BATCH: usize = 50;
const OFFER_DOWNLOAD_LINK_PREFIX: &str = "ps:catalog-offer:";

/// A queue link identifier that can be persisted without the offer URL.
pub fn offer_download_link_key(download_id: DownloadId) -> String {
    format!("{OFFER_DOWNLOAD_LINK_PREFIX}{download_id}")
}

/// Reads the catalog download identity from its queue link identifier.
pub fn parse_offer_download_link_key(key: &str) -> Option<DownloadId> {
    DownloadId::parse(key.strip_prefix(OFFER_DOWNLOAD_LINK_PREFIX)?)
}

/// One batch item as provided by the caller.
pub struct OfferDownloadInput {
    /// Offer whose snapshot must still be active.
    pub offer_id: String,
    /// Explicit local target, or the current comparison link when absent.
    pub target: Option<OfferDownloadTargetInput>,
}

/// A local target before canonicalization.
pub struct OfferDownloadTargetInput {
    /// ID of the local title.
    pub title_id: String,
    /// Episode IDs, in the caller's order.
    pub episode_ids: Vec<String>,
}

/// Checks both limits before any write, including repeated input entries.
pub fn check_offer_download_limits(input: &[OfferDownloadInput]) -> Result<(), CatalogRefusal> {
    if input.len() > MAX_OFFER_DOWNLOAD_BATCH {
        return Err(CatalogRefusal::new(refusal::ACQUISITION_OFFER_LIMIT));
    }
    if input.iter().any(|item| {
        item.target
            .as_ref()
            .is_some_and(|target| target.episode_ids.len() > MAX_OFFER_TARGET_EPISODES)
    }) {
        return Err(CatalogRefusal::new(refusal::ACQUISITION_EPISODE_LIMIT));
    }
    Ok(())
}

/// Target selection before local ownership and facet checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OfferTargetSelection {
    /// The canonical target, in the same order as the input item.
    Selected(OfferDownloadTarget),
    /// Neither the comparison nor the caller supplied a target.
    Required,
    /// The caller selected conflicting targets.
    Divergent,
    /// An ID violates the catalog ID domain.
    InvalidId,
}

/// Defaults to the effective comparison link and rejects contradictory
/// requests for the same offer, including duplicates later in the batch.
pub fn select_offer_download_targets(
    input: &[OfferDownloadInput],
    links: &HashMap<String, OfferDownloadTarget>,
) -> Vec<OfferTargetSelection> {
    let candidates = input
        .iter()
        .map(|item| {
            check_id("offer_id", &item.offer_id)?;
            let target = item
                .target
                .as_ref()
                .map(|target| {
                    OfferDownloadTarget::new(target.title_id.clone(), target.episode_ids.clone())
                })
                .transpose()?;
            Ok::<_, DomainViolation>(target.or_else(|| links.get(&item.offer_id).cloned()))
        })
        .collect::<Vec<_>>();

    let mut first_targets = HashMap::new();
    let mut conflicts = HashSet::new();
    for (item, candidate) in input.iter().zip(&candidates) {
        if let Ok(Some(target)) = candidate {
            let first = first_targets
                .entry(item.offer_id.as_str())
                .or_insert(target);
            if *first != target {
                conflicts.insert(item.offer_id.as_str());
            }
        }
    }
    input
        .iter()
        .zip(candidates)
        .map(|(item, candidate)| {
            if conflicts.contains(item.offer_id.as_str()) {
                return OfferTargetSelection::Divergent;
            }
            match candidate {
                Ok(Some(target))
                    if links
                        .get(&item.offer_id)
                        .is_some_and(|link| link != &target) =>
                {
                    OfferTargetSelection::Divergent
                }
                Ok(Some(target)) => OfferTargetSelection::Selected(target),
                Ok(None) => OfferTargetSelection::Required,
                Err(_) => OfferTargetSelection::InvalidId,
            }
        })
        .collect()
}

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

#[cfg(test)]
mod tests {
    use super::*;

    fn input(offer_id: &str, episodes: Option<&[&str]>) -> OfferDownloadInput {
        OfferDownloadInput {
            offer_id: offer_id.to_owned(),
            target: episodes.map(|episodes| OfferDownloadTargetInput {
                title_id: "title-a".into(),
                episode_ids: episodes.iter().map(|id| (*id).to_owned()).collect(),
            }),
        }
    }

    #[test]
    fn limits_apply_independently_to_the_raw_lists() {
        let offers = (0..=MAX_OFFER_DOWNLOAD_BATCH)
            .map(|_| input("offer-a", None))
            .collect::<Vec<_>>();
        assert_eq!(
            check_offer_download_limits(&offers).unwrap_err().reason(),
            refusal::ACQUISITION_OFFER_LIMIT
        );
        let episodes = vec!["episode-a"; MAX_OFFER_TARGET_EPISODES + 1];
        assert_eq!(
            check_offer_download_limits(&[input("offer-a", Some(&episodes))])
                .unwrap_err()
                .reason(),
            refusal::ACQUISITION_EPISODE_LIMIT
        );
    }

    #[test]
    fn linked_targets_match_as_sets_and_conflicts_refuse_every_repeat() {
        let linked = OfferDownloadTarget::new(
            "title-a".into(),
            vec!["episode-a".into(), "episode-b".into()],
        )
        .unwrap();
        let links = HashMap::from([("offer-a".into(), linked.clone())]);
        assert_eq!(
            select_offer_download_targets(
                &[
                    input("offer-a", None),
                    input("offer-a", Some(&["episode-b", "episode-a", "episode-a"])),
                    input("offer-b", None),
                ],
                &links,
            ),
            [
                OfferTargetSelection::Selected(linked.clone()),
                OfferTargetSelection::Selected(linked),
                OfferTargetSelection::Required,
            ]
        );
        for divergent in [
            &["episode-a"][..],
            &["episode-a", "episode-b", "episode-c"][..],
        ] {
            assert_eq!(
                select_offer_download_targets(
                    &[input("offer-a", None), input("offer-a", Some(divergent))],
                    &links,
                ),
                [
                    OfferTargetSelection::Divergent,
                    OfferTargetSelection::Divergent
                ]
            );
        }
    }
}
