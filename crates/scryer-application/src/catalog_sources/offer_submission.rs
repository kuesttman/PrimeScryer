//! Explicit, bounded batch submission from local catalog offers.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use chrono::Utc;
use scryer_domain::{MediaFacet, ProfileSlot, Title, User, download_identity::DownloadId};

use super::domain::{OfferKind, check_id};
use super::offer::offer_episode_span;
use super::offer_downloads::{
    CatalogOfferJobState, OfferDownloadAdmission, OfferDownloadFacts, OfferDownloadInput,
    OfferDownloadReservation, OfferDownloadTarget, OfferTargetSelection,
    check_offer_download_limits, offer_download_link_key, select_offer_download_targets,
};
use super::refusal::{self, CatalogRefusal};
use crate::acquisition::submission::{
    CanonicalDownloadSubmissionIntent, CanonicalDownloadSubmissionOutcome,
};
use crate::{
    AppResult, AppUseCase, DownloadClientAddRequest, DownloadSourceKind, DownloadSubmissionPurpose,
    SubmissionConflictPolicy, SubmissionScope, http_release_refusal,
};

/// One ordered result of requesting an offer download.
#[derive(Clone, Copy)]
pub enum CatalogOfferDownloadResult {
    /// The HTTP queue accepted the request.
    Created(DownloadId),
    /// Another request already reserved this offer and exact local target.
    Existing(DownloadId),
    /// A stable reason for refusing this item.
    Refused(&'static str),
}

impl AppUseCase {
    /// Validates all local facts in batches before submitting explicit downloads.
    pub async fn request_catalog_offer_downloads(
        &self,
        actor: &User,
        input: Vec<OfferDownloadInput>,
    ) -> AppResult<Vec<CatalogOfferDownloadResult>> {
        check_offer_download_limits(&input).map_err(CatalogRefusal::into_app_error)?;
        if input.is_empty() {
            return Ok(Vec::new());
        }
        let repository = self
            .catalog_source_runtime()?
            .offer_downloads
            .as_ref()
            .ok_or_else(|| CatalogRefusal::new(refusal::ACQUISITION_DISABLED).into_app_error())?;
        let offer_ids = input
            .iter()
            .filter(|item| check_id("offer_id", &item.offer_id).is_ok())
            .map(|item| item.offer_id.clone())
            .collect::<HashSet<_>>();
        let mut offers = HashMap::new();
        let mut links = HashMap::new();
        for candidate in repository
            .offer_download_candidates(&offer_ids.into_iter().collect::<Vec<_>>())
            .await?
        {
            if let Some(link) = candidate.linked_target {
                links.insert(candidate.offer.id.clone(), link);
            }
            offers.insert(candidate.offer.id.clone(), candidate.offer);
        }
        let selections = select_offer_download_targets(&input, &links);
        let mut title_ids = HashSet::new();
        let mut episode_ids = HashSet::new();
        for (input, selection) in input.iter().zip(&selections) {
            if offers.contains_key(&input.offer_id)
                && let OfferTargetSelection::Selected(target) = selection
            {
                title_ids.insert(target.title_id().to_owned());
                episode_ids.extend(target.episode_ids().iter().cloned());
            }
        }
        let titles = self
            .get_titles_by_ids_for_management(actor, &title_ids.into_iter().collect::<Vec<_>>())
            .await?
            .into_iter()
            .map(|title| (title.id.clone(), title))
            .collect::<HashMap<_, _>>();
        let episodes = if episode_ids.is_empty() {
            HashMap::new()
        } else {
            self.services
                .catalog
                .shows
                .get_episodes_by_ids(&episode_ids.into_iter().collect::<Vec<_>>())
                .await?
                .into_iter()
                .map(|episode| (episode.id, episode.title_id))
                .collect::<HashMap<_, _>>()
        };
        let disabled = self.disabled_facets().await?;
        let mut results =
            vec![CatalogOfferDownloadResult::Refused(refusal::ACQUISITION_WITHDRAWN); input.len()];
        let mut reservations = Vec::new();
        let mut originals = Vec::new();
        let mut first_by_offer = HashMap::new();
        let mut duplicates = Vec::new();
        for (index, (input, selection)) in input.iter().zip(selections).enumerate() {
            let target = match selection {
                OfferTargetSelection::Selected(target) => target,
                OfferTargetSelection::Divergent => {
                    results[index] =
                        CatalogOfferDownloadResult::Refused(refusal::ACQUISITION_TARGET_DIVERGENT);
                    continue;
                }
                OfferTargetSelection::InvalidId => {
                    results[index] = CatalogOfferDownloadResult::Refused(refusal::ID_INVALID);
                    continue;
                }
                OfferTargetSelection::Required => {
                    if offers.contains_key(&input.offer_id) {
                        results[index] = CatalogOfferDownloadResult::Refused(
                            refusal::ACQUISITION_TARGET_REQUIRED,
                        );
                    }
                    continue;
                }
            };
            let Some(offer) = offers.get(&input.offer_id) else {
                continue;
            };
            let Some(title) = titles.get(target.title_id()) else {
                results[index] =
                    CatalogOfferDownloadResult::Refused(refusal::ACQUISITION_TARGET_INVALID);
                continue;
            };
            if disabled.contains(&title.facet) {
                results[index] = CatalogOfferDownloadResult::Refused(
                    crate::error_reasons::settings::FACET_DISABLED,
                );
                continue;
            }
            if let Err(reason) = validate_offer_target(
                offer,
                title,
                &target,
                &episodes,
                links.contains_key(&input.offer_id),
            ) {
                results[index] = CatalogOfferDownloadResult::Refused(reason);
                continue;
            }
            if let Some(first) = first_by_offer.get(&input.offer_id) {
                duplicates.push((index, *first));
                continue;
            }
            match OfferDownloadReservation::new(offer.clone(), target) {
                Ok(reservation) => {
                    first_by_offer.insert(input.offer_id.clone(), index);
                    originals.push((index, title.clone(), reservation.clone()));
                    reservations.push(reservation);
                }
                Err(error) => results[index] = CatalogOfferDownloadResult::Refused(error.reason()),
            }
        }

        let repository = Arc::clone(repository);
        let app = self.clone();
        // Once a reservation is durable, finishing the enqueue does not
        // depend on whether the requester keeps its connection open.
        tokio::spawn(async move {
            let runtime = app.catalog_source_runtime()?;
            let _submission = runtime.offer_submission_lock.lock().await;
            let admissions = repository
                .reserve_offer_downloads(reservations, Utc::now())
                .await?;
            let mut batch = originals.into_iter().zip(admissions).collect::<Vec<_>>();
            for retry in [false, true] {
                let mut existing = Vec::new();
                let mut refused = Vec::new();
                for ((index, title, reservation), admission) in batch {
                    results[index] = match admission {
                        OfferDownloadAdmission::Created(download_id) => {
                            let (outcome, can_close) = app
                                .submit_catalog_offer(&title, &reservation, download_id)
                                .await;
                            if can_close
                                && let CatalogOfferDownloadResult::Refused(reason) = outcome
                            {
                                refused.push((download_id, Some(reason)));
                            }
                            outcome
                        }
                        OfferDownloadAdmission::Existing(id) => {
                            existing.push((id, (index, title, reservation)));
                            continue;
                        }
                        OfferDownloadAdmission::Withdrawn => {
                            CatalogOfferDownloadResult::Refused(refusal::ACQUISITION_WITHDRAWN)
                        }
                        OfferDownloadAdmission::PlaylistUnavailable => {
                            CatalogOfferDownloadResult::Refused(
                                refusal::ACQUISITION_UPLOAD_UNAVAILABLE,
                            )
                        }
                        OfferDownloadAdmission::Unauthorized => {
                            CatalogOfferDownloadResult::Refused(refusal::ACQUISITION_DISABLED)
                        }
                        OfferDownloadAdmission::Divergent => CatalogOfferDownloadResult::Refused(
                            refusal::ACQUISITION_TARGET_DIVERGENT,
                        ),
                        OfferDownloadAdmission::TargetGone => {
                            CatalogOfferDownloadResult::Refused(refusal::ACQUISITION_TARGET_INVALID)
                        }
                    };
                }
                if !refused.is_empty()
                    && repository
                        .finish_offer_download_batch(refused, Utc::now(), &|keys| {
                            app.forget_catalog_offer_urls(keys)
                        })
                        .await
                        .is_err()
                {
                    tracing::warn!("could not close refused catalog offer requests");
                }
                if existing.is_empty() {
                    break;
                }
                let mut reopen = Vec::new();
                let mut retire = Vec::new();
                let unavailable =
                    CatalogOfferDownloadResult::Refused(http_release_refusal::LINK_UNAVAILABLE);
                let jobs = app
                    .services
                    .integrations
                    .download_client
                    .catalog_offer_jobs(None, true)
                    .await;
                for (id, (index, title, reservation)) in existing {
                    results[index] = unavailable;
                    let Ok(Some(jobs)) = &jobs else {
                        continue;
                    };
                    let reason = match jobs.get(&id) {
                        Some(CatalogOfferJobState::Active) => {
                            results[index] = CatalogOfferDownloadResult::Existing(id);
                            continue;
                        }
                        Some(CatalogOfferJobState::Completed) => None,
                        Some(CatalogOfferJobState::Failed) | None => Some(refusal::SYNC_ABORTED),
                    };
                    if retry {
                        continue;
                    }
                    retire.push((id, reason));
                    reopen.push((index, title, reservation));
                }
                if reopen.is_empty() {
                    break;
                }
                if repository
                    .finish_offer_download_batch(retire, Utc::now(), &|keys| {
                        app.forget_catalog_offer_urls(keys)
                    })
                    .await
                    .is_err()
                {
                    tracing::warn!("could not close terminal catalog offer reservations");
                    break;
                }
                let reservations = reopen
                    .iter()
                    .map(|(_, _, reservation)| reservation.clone())
                    .collect();
                match repository
                    .reserve_offer_downloads(reservations, Utc::now())
                    .await
                {
                    Ok(admissions) => batch = reopen.into_iter().zip(admissions).collect(),
                    Err(_) => {
                        tracing::warn!(
                            "could not reserve new requests for terminal catalog offer reservations"
                        );
                        break;
                    }
                }
            }
            for (index, first) in duplicates {
                results[index] = match results[first] {
                    CatalogOfferDownloadResult::Created(id) => {
                        CatalogOfferDownloadResult::Existing(id)
                    }
                    other => other,
                };
            }
            Ok(results)
        })
        .await
        .map_err(|_| CatalogRefusal::new(refusal::SYNC_ABORTED).into_app_error())?
    }

    async fn submit_catalog_offer(
        &self,
        title: &Title,
        reservation: &OfferDownloadReservation,
        download_id: DownloadId,
    ) -> (CatalogOfferDownloadResult, bool) {
        let source = offer_download_link_key(download_id);
        let mut request = DownloadClientAddRequest::from_legacy(
            title,
            Some(source.clone()),
            Some(DownloadSourceKind::HttpResource),
            Some(reservation.output_stem().to_owned()),
            None,
            None,
        );
        request.download_id = Some(download_id);
        request.release_title = Some(reservation.output_stem().to_owned());
        request.purpose = DownloadSubmissionPurpose::OperatorQueued;
        let scope = match reservation.target().episode_ids() {
            [] => SubmissionScope::Title,
            [episode_id] => SubmissionScope::Episode {
                episode_id: episode_id.clone(),
            },
            episode_ids => SubmissionScope::EpisodeSet {
                episode_ids: episode_ids.to_vec(),
            },
        };
        let outcome = self
            .submit_canonical_download(CanonicalDownloadSubmissionIntent {
                automatic: false,
                request,
                scope,
                conflict_policy: SubmissionConflictPolicy::Abort,
                request_signature: Some(source),
                source_provider_name: None,
                release_size_bytes: None,
                release_listing_json: None,
                http_release: None,
                profile_slot: ProfileSlot::main(),
            })
            .await;
        match outcome {
            Ok(CanonicalDownloadSubmissionOutcome::Accepted(accepted))
                if accepted.grab.download_id == Some(download_id) =>
            {
                (CatalogOfferDownloadResult::Created(download_id), false)
            }
            Err(error) if error.is_download_submit_ambiguous() => {
                let owner = error
                    .ambiguous_download_submission_client()
                    .and_then(|(id, _)| id);
                let jobs = self
                    .services
                    .integrations
                    .download_client
                    .catalog_offer_jobs(owner, false)
                    .await;
                match jobs {
                    Ok(Some(jobs)) if jobs.contains_key(&download_id) => {
                        (CatalogOfferDownloadResult::Existing(download_id), false)
                    }
                    other => (
                        CatalogOfferDownloadResult::Refused(http_release_refusal::LINK_UNAVAILABLE),
                        matches!(other, Ok(Some(_))),
                    ),
                }
            }
            Err(error) => (
                CatalogOfferDownloadResult::Refused(
                    error
                        .validation_reason()
                        .unwrap_or(http_release_refusal::LINK_UNAVAILABLE),
                ),
                true,
            ),
            _ => (
                CatalogOfferDownloadResult::Refused(refusal::ACQUISITION_TARGET_BUSY),
                true,
            ),
        }
    }
}

fn validate_offer_target(
    offer: &OfferDownloadFacts,
    title: &Title,
    target: &OfferDownloadTarget,
    episodes: &HashMap<String, String>,
    linked: bool,
) -> Result<(), &'static str> {
    let expected = if linked {
        target.episode_ids().len()
    } else {
        match offer.kind {
            OfferKind::Movie => 0,
            OfferKind::Episode => 1,
            OfferKind::Unknown => {
                let (_, first, last) = offer_episode_span(&offer.title_raw)
                    .ok_or(refusal::ACQUISITION_KIND_UNSUPPORTED)?;
                usize::try_from(last - first + 1)
                    .map_err(|_| refusal::ACQUISITION_TARGET_INVALID)?
            }
        }
    };
    if target.episode_ids().len() != expected
        || (title.facet == MediaFacet::Movie) != (expected == 0)
        || target
            .episode_ids()
            .iter()
            .any(|id| episodes.get(id) != Some(&title.id))
    {
        return Err(refusal::ACQUISITION_TARGET_INVALID);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog_sources::OfferKey;

    fn series() -> Title {
        Title {
            id: "show".into(),
            library_id: scryer_domain::default_library_id_for_facet(&MediaFacet::Anime),
            name: "Lantern Verge".into(),
            facet: MediaFacet::Anime,
            monitored: true,
            tags: vec![],
            external_ids: vec![],
            root_folder_id: String::new(),
            created_by: None,
            created_at: Utc::now(),
            year: None,
            overview: None,
            poster_url: None,
            poster_source_url: None,
            background_url: None,
            background_source_url: None,
            sort_title: None,
            catalog_sort_key: String::new(),
            slug: None,
            imdb_id: None,
            runtime_minutes: None,
            popularity: None,
            canonical_tags: vec![],
            content_status: None,
            language: None,
            first_aired: None,
            network: None,
            studio: None,
            country: None,
            aliases: vec![],
            tagged_aliases: vec![],
            metadata_language: Some("eng".into()),
            metadata_fetched_at: None,
            min_availability: None,
            digital_release_date: None,
            automatic_naming: None,
            movie_release_dates: None,
            folder_path: None,
        }
    }

    /// A comparison may still point at an episode the catalog has merged into
    /// another since. Its download is refused, never sent for a missing row.
    #[test]
    fn an_episode_that_is_gone_is_no_target() {
        let offer = OfferDownloadFacts {
            id: "offer".into(),
            source_id: "source".into(),
            snapshot_id: "snapshot".into(),
            offer_key: OfferKey::parse(&"a".repeat(64)).expect("a key"),
            key_version: 1,
            kind: OfferKind::Episode,
            title_raw: "Lantern Verge S02E01".into(),
            title_normalized: "lantern verge".into(),
            year: None,
            season_number: Some(2),
            episode_number: Some(1),
        };
        let target =
            OfferDownloadTarget::new("show".into(), vec!["merged".into()]).expect("a target");
        let check = |stored: &str, linked: bool| {
            let episodes = HashMap::from([(stored.to_string(), "show".to_string())]);
            validate_offer_target(&offer, &series(), &target, &episodes, linked)
        };
        for linked in [true, false] {
            assert_eq!(check("merged", linked), Ok(()));
            assert_eq!(
                check("kept", linked),
                Err(refusal::ACQUISITION_TARGET_INVALID)
            );
        }
    }
}
