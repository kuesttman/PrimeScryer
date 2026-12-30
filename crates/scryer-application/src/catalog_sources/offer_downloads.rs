//! Durable identity for an explicit acquisition request.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use scryer_domain::download_identity::DownloadId;

use super::domain::{CatalogOffer, DomainViolation, OfferKey, OfferKind, check_id};
use super::offer_filename::output_stem;
use super::ports::EncryptedSourceUrl;
use super::refusal::{self, CatalogRefusal};
use crate::AppResult;

/// Maximum number of episodes associated with one explicit request.
pub const MAX_OFFER_TARGET_EPISODES: usize = 50;
/// Maximum number of offers in a single acquisition call.
pub const MAX_OFFER_DOWNLOAD_BATCH: usize = 50;
const OFFER_DOWNLOAD_LINK_PREFIX: &str = "ps:catalog-offer:";

/// Internal native HTTP completion marker, independent of the file name.
pub const OFFER_COMPLETION_PARAMETER: &str = "*scryer_catalog_offer";

pub(crate) fn is_offer_completion(completed: &scryer_domain::CompletedDownload) -> bool {
    completed.client_type == "http"
        && completed
            .parameters
            .iter()
            .any(|(key, value)| key == OFFER_COMPLETION_PARAMETER && value == "1")
}

pub(crate) fn offer_completion_download_id(
    completed: &scryer_domain::CompletedDownload,
) -> Option<DownloadId> {
    let value = completed.download_id.as_deref()?;
    DownloadId::from_wire(value).or_else(|| DownloadId::parse(value))
}

/// Restores the native marker on older import payloads before any placement
/// or retry policy reads the completion. A storage error never downgrades a
/// native HTTP download to the ordinary import policy.
pub(crate) async fn classify_offer_completion(
    app: &crate::AppUseCase,
    completed: &mut scryer_domain::CompletedDownload,
) -> AppResult<()> {
    if completed.client_type != "http" {
        return Ok(());
    }
    if completed.download_id.is_none()
        && let Some(binding) = app
            .services
            .workflow
            .download_registry
            .find_active_binding_by_locator(&crate::ClientJobLocator::new(
                Some(&completed.client_id),
                &completed.client_type,
                &completed.download_client_item_id,
            ))
            .await?
    {
        completed.download_id = Some(binding.download_id.to_wire());
    }
    let locator = crate::ClientJobLocator::new(
        Some(&completed.client_id),
        &completed.client_type,
        &completed.download_client_item_id,
    );
    if !is_offer_completion(completed)
        && (is_catalog_offer_download(
            app,
            &completed.client_type,
            offer_completion_download_id(completed),
            false,
        )
        .await?
            || live_offer_marker(app, &locator).await?)
    {
        completed
            .parameters
            .push((OFFER_COMPLETION_PARAMETER.into(), "1".into()));
    }
    Ok(())
}

pub(crate) async fn is_catalog_offer_download(
    app: &crate::AppUseCase,
    client_type: &str,
    id: Option<DownloadId>,
    marked: bool,
) -> AppResult<bool> {
    if client_type != "http" {
        return Ok(false);
    }
    if marked {
        return Ok(true);
    }
    match (
        id,
        app.catalog_sources()
            .and_then(|catalog| catalog.offer_downloads.as_ref()),
    ) {
        (Some(id), Some(repository)) => Ok(repository.offer_import_target(id).await?.is_some()),
        _ => Ok(false),
    }
}

/// The native job retains its marker after the durable catalog link is pruned.
pub(crate) async fn live_offer_marker(
    app: &crate::AppUseCase,
    locator: &crate::ClientJobLocator,
) -> AppResult<bool> {
    if locator.client_type != "http" {
        return Ok(false);
    }
    Ok(app
        .services
        .integrations
        .download_client
        .get_cleanup_payload_for_source(
            locator.client_id.as_deref().unwrap_or_default(),
            &locator.client_type,
            &locator.item_id,
        )
        .await?
        .as_ref()
        .is_some_and(|payload| is_offer_completion(&payload.download)))
}

pub(crate) fn strip_recovery_parameters(completed: &mut scryer_domain::CompletedDownload) {
    let offer = is_offer_completion(completed);
    completed.parameters.clear();
    if offer {
        completed
            .parameters
            .push((OFFER_COMPLETION_PARAMETER.into(), "1".into()));
    }
}

/// Single classification for file-retention rules. A missing saved target
/// still receives the restrictive policy and is refused by target validation.
pub(crate) fn retain_offer_files(completed: Option<&scryer_domain::CompletedDownload>) -> bool {
    completed.is_some_and(is_offer_completion)
}

pub(crate) fn require_empty_offer_target(
    completed: Option<&scryer_domain::CompletedDownload>,
    occupied: bool,
) -> AppResult<()> {
    if occupied && retain_offer_files(completed) {
        return Err(crate::AppError::validation_refused(
            crate::error_reasons::import::OFFER_DESTINATION_OCCUPIED,
            "A library file already exists for the offer's target. Both files were kept.",
        ));
    }
    Ok(())
}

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
    offer: OfferDownloadFacts,
    target: OfferDownloadTarget,
    output_stem: String,
    download_id: DownloadId,
}

impl OfferDownloadReservation {
    /// Prepares the canonical download ID and checks the output stem.
    pub fn new(
        offer: impl Into<OfferDownloadFacts>,
        target: OfferDownloadTarget,
    ) -> Result<Self, super::CatalogRefusal> {
        let offer = offer.into();
        let span = super::offer::offer_episode_span(&offer.title_raw);
        let mut output_stem = output_stem(
            &offer.title_raw,
            &offer.title_normalized,
            offer.year,
            span.map(|(season, first, _)| (season, first))
                .or_else(|| offer.season_number.zip(offer.episode_number)),
        )?;
        if let Some((_, first, last)) = span
            && last > first
        {
            let _ = write!(output_stem, "-E{last:02}");
        }
        Ok(Self {
            offer,
            target,
            output_stem,
            download_id: DownloadId::new(),
        })
    }

    /// Offer whose snapshot is rechecked at reservation.
    pub fn offer(&self) -> &OfferDownloadFacts {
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

/// The columns an acquisition needs from its active offer and source.
#[derive(Clone)]
pub struct OfferDownloadFacts {
    pub id: String,
    pub source_id: String,
    pub snapshot_id: String,
    pub offer_key: OfferKey,
    pub key_version: i64,
    pub kind: OfferKind,
    pub title_raw: String,
    pub title_normalized: String,
    pub year: Option<i64>,
    pub season_number: Option<i64>,
    pub episode_number: Option<i64>,
}

impl From<CatalogOffer> for OfferDownloadFacts {
    fn from(offer: CatalogOffer) -> Self {
        Self {
            id: offer.id,
            source_id: offer.source_id,
            snapshot_id: offer.snapshot_id,
            offer_key: offer.offer_key,
            key_version: offer.key_version,
            kind: offer.kind,
            title_raw: offer.title_raw,
            title_normalized: offer.title_normalized,
            year: offer.year,
            season_number: offer.season_number,
            episode_number: offer.episode_number,
        }
    }
}

/// Active offer and the latest effective comparison link.
pub struct OfferDownloadCandidate {
    pub offer: OfferDownloadFacts,
    pub linked_target: Option<OfferDownloadTarget>,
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
    /// A comparison or review decision now points to another target.
    Divergent,
    /// An episode of the target left the catalog since it was checked, as when
    /// two rows of one episode became one.
    TargetGone,
}

/// The source and identity needed to start one reserved transfer.
pub struct OfferTransferTicket {
    pub source_id: String,
    pub account_id: String,
    pub account_expires_at: Option<DateTime<Utc>>,
    pub revision: i64,
    pub encrypted_playlist: EncryptedSourceUrl,
    pub offer_key: OfferKey,
}

/// The settings needed to reserve a transfer without opening a playlist.
#[derive(Clone, PartialEq, Eq)]
pub struct CatalogTransferAccount {
    pub id: String,
    pub url_revision: i64,
    pub expires_at: Option<DateTime<Utc>>,
    pub connections: usize,
    pub position: i32,
}

/// The selected account and its shared connection reservation. Dropping the
/// guard releases the slot even on cancellation or a failed playlist read.
pub struct CatalogPlaylistSlot {
    pub account_id: String,
    pub guard: Box<dyn Send + Sync>,
}

/// Playlist admission distinguishes a busy shared pool from an installation
/// without native catalog transfers.
pub enum CatalogPlaylistAdmission {
    Unmanaged,
    Busy,
    Reserved(CatalogPlaylistSlot),
}

/// A source's download ceiling and its enabled accounts with stored addresses.
pub struct CatalogTransferSettings {
    pub connection_limit: usize,
    pub accounts: Vec<CatalogTransferAccount>,
}

/// In-memory usage and provider cooldown for one account.
#[derive(Default)]
pub struct CatalogAccountTransferStatus {
    pub active_transfers: i32,
    pub cooldown_until: Option<DateTime<Utc>>,
    pub cooldown_reason: Option<&'static str>,
}

/// The durable native queue state of an offer request.
#[derive(Clone, Copy)]
pub enum CatalogOfferJobState {
    Active,
    Completed,
    Failed,
}

/// An authoritative snapshot of the configured native HTTP queues.
pub type CatalogOfferJobs = HashMap<DownloadId, CatalogOfferJobState>;

/// Called after each committed closure batch with the affected cache keys.
pub type ClosedOfferBatch<'a> = &'a (dyn Fn(Vec<(String, OfferKey)>) + Send + Sync);

#[async_trait]
pub trait OfferImportLock: Send {
    async fn release(self: Box<Self>);
}

#[async_trait]
impl OfferImportLock for () {
    async fn release(self: Box<Self>) {}
}

/// Persistence boundary for the offer-to-download link.
#[async_trait]
pub trait CatalogOfferDownloadRepository: Send + Sync {
    /// Owns import execution until dropped. A busy lock performs no writes.
    async fn try_lock_offer_import(
        &self,
        _download_id: DownloadId,
    ) -> AppResult<Option<Box<dyn OfferImportLock>>> {
        Err(crate::AppError::Repository(
            "catalog import lock unavailable".into(),
        ))
    }

    /// Current offers and effective comparison targets, read in one batch.
    async fn offer_download_candidates(
        &self,
        ids: &[String],
    ) -> AppResult<Vec<OfferDownloadCandidate>>;

    /// Creates a single open request, or returns the matching open request.
    async fn reserve_offer_download(
        &self,
        reservation: OfferDownloadReservation,
        now: DateTime<Utc>,
    ) -> AppResult<OfferDownloadAdmission> {
        self.reserve_offer_downloads(vec![reservation], now)
            .await?
            .into_iter()
            .next()
            .ok_or_else(|| crate::AppError::Repository("missing catalog reservation result".into()))
    }

    /// Reserves a batch in one database transaction, in input order.
    async fn reserve_offer_downloads(
        &self,
        reservations: Vec<OfferDownloadReservation>,
        now: DateTime<Utc>,
    ) -> AppResult<Vec<OfferDownloadAdmission>>;

    /// Looks up the source of an open transfer without loading settings or addresses.
    async fn offer_transfer_source(&self, download_id: DownloadId) -> AppResult<Option<String>>;

    /// Reads download settings once for all waiters of a source.
    async fn catalog_transfer_settings(
        &self,
        source_id: &str,
    ) -> AppResult<CatalogTransferSettings>;

    /// Revalidates the requested account on an open transfer and returns its playlist.
    async fn offer_transfer_ticket(
        &self,
        download_id: DownloadId,
        account_id: &str,
        now: DateTime<Utc>,
    ) -> AppResult<Option<OfferTransferTicket>>;

    /// Reads the original import target even after the transfer reservation closes.
    async fn offer_import_target(
        &self,
        download_id: DownloadId,
    ) -> AppResult<Option<OfferDownloadTarget>>;

    /// Identifies saved offer requests by canonical download ID without decoding targets.
    async fn linked_offer_download_ids(
        &self,
        _download_ids: &[DownloadId],
    ) -> AppResult<HashSet<DownloadId>> {
        Err(crate::AppError::Repository(
            "catalog offer identity lookup unavailable".into(),
        ))
    }

    /// Keys awaiting transfer from one source, served by its open-request index.
    async fn pending_offer_transfer_keys(
        &self,
        source_id: &str,
        limit: i64,
    ) -> AppResult<HashSet<OfferKey>>;

    /// Reconciles open reservations with a complete durable queue snapshot.
    async fn reconcile_offer_downloads(
        &self,
        jobs: &CatalogOfferJobs,
        now: DateTime<Utc>,
        on_closed: ClosedOfferBatch<'_>,
    ) -> AppResult<()>;

    /// Closes a submission batch of up to `MAX_OFFER_DOWNLOAD_BATCH` open reservations.
    async fn finish_offer_download_batch(
        &self,
        entries: Vec<(DownloadId, Option<&'static str>)>,
        now: DateTime<Utc>,
        on_closed: ClosedOfferBatch<'_>,
    ) -> AppResult<()>;

    /// Closes an open reservation and returns the source and offer key for cache invalidation.
    async fn finish_offer_download(
        &self,
        download_id: DownloadId,
        reason: Option<&'static str>,
        now: DateTime<Utc>,
    ) -> AppResult<Option<(String, OfferKey)>>;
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
