//! A choice is scoped to one quality profile and, on a series, one link.
//! Both automatic paths use the read-only preview and respect manual pins.
mod automatic;
use crate::EpisodeScopedMediaFile;
use crate::domain_events::{new_title_domain_event, title_context_snapshot};
use crate::library::movie_scan_scope::MovieScanScope;
use crate::quality::canonical_context::{ResolvedScoringContext, incumbent_facts};
use crate::{AppError, AppResult, AppUseCase, DomainEventActor};
pub use automatic::*;
use scryer_domain::ProfileSlot;
use scryer_domain::{
    DomainEventPayload, LibraryPermission, MediaFacet, NewDomainEvent, PrimaryFileChangedEventData,
    Title, User,
};
use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet};

/// File id -> (owning title, scopes in which the file is manually primary).
pub type ManualPrimaries = HashMap<String, (String, HashSet<String>)>;

pub enum PrimaryAction<'a> {
    Set { expected: Option<&'a str> },
    Clear,
}

#[derive(Clone)]
pub struct ManualPrimary {
    pub title: Title,
    pub actor: DomainEventActor,
    pub file_id: String,
    pub episode_id: Option<String>,
    pub series_movie_link_id: Option<String>,
    pub clear: bool,
    pub expected_primary_file_id: Option<String>,
}

pub enum Coverage {
    Movie,
    Episode(String),
    SeriesMovie(String),
}

impl Coverage {
    pub fn key(&self) -> String {
        match self {
            Self::Movie => String::new(),
            Self::Episode(id) => format!("episode:{id}"),
            Self::SeriesMovie(id) => format!("film:{id}"),
        }
    }

    pub fn episode(&self) -> Option<&str> {
        match self {
            Self::Episode(id) => Some(id),
            _ => None,
        }
    }
}

impl ManualPrimary {
    pub fn missing(&self) -> AppError {
        if self.expected_primary_file_id.is_some() {
            return AppError::validation_refused(
                crate::error_reasons::catalog::PRIMARY_UNDO_FILE_MISSING,
                "The previous primary file is no longer available for this selection.",
            );
        }
        AppError::not_found_reason(
            crate::error_reasons::catalog::MEDIA_FILE_NOT_FOUND,
            format!("media file {}", self.file_id),
        )
    }

    /// Keep the legacy movie mutation's series-film and episode support.
    /// An explicit link must match the chosen file and its owning title.
    pub fn coverage(
        &self,
        episode: Option<String>,
        film: Option<String>,
        multiple_films: bool,
    ) -> AppResult<Coverage> {
        use crate::error_reasons::catalog;
        // Undo never infers an episode or film from a legacy movie request.
        if self.expected_primary_file_id.is_some()
            && (self.series_movie_link_id.is_some()
                || (self.episode_id.is_none() && self.title.facet != MediaFacet::Movie))
        {
            return Err(self.missing());
        }
        if let Some(id) = &self.series_movie_link_id {
            if self.episode_id.is_some()
                || self.title.facet == MediaFacet::Movie
                || film.as_ref() != Some(id)
            {
                return Err(AppError::not_found_reason(
                    catalog::SERIES_MOVIE_LINK_NOT_FOUND,
                    "series movie link not found for this file",
                ));
            }
            return Ok(Coverage::SeriesMovie(id.clone()));
        }
        if self.episode_id.is_none() && multiple_films {
            return Err(AppError::validation_refused(
                catalog::PRIMARY_SERIES_MOVIE_LINK_REQUIRED,
                "This file belongs to several series movies. Choose the movie to update.",
            ));
        }
        if self.episode_id.is_some()
            && (self.episode_id != episode || self.title.facet == MediaFacet::Movie)
        {
            return Err(self.missing());
        }
        if self.title.facet == MediaFacet::Movie {
            return Ok(Coverage::Movie);
        }
        if let Some(id) = episode {
            if self.clear && self.episode_id.is_none() {
                return Err(self.missing());
            }
            return Ok(Coverage::Episode(id));
        }
        film.map(Coverage::SeriesMovie).ok_or_else(|| AppError::validation_refused(
            crate::error_reasons::catalog::PRIMARY_MOVIE_FILE_ONLY_SET_MOVIE_TITLES_SERIES_MOVIE_FILES_EPISODE_FILES,
            "primary movie file can only be set for movie titles, series movie files, or episode files"))
    }

    pub fn previous_files(
        &self,
        path: &str,
        mut primaries: Vec<(String, String)>,
    ) -> AppResult<Vec<String>> {
        if self.title.facet == MediaFacet::Movie {
            let scope =
                MovieScanScope::from_title_folder_or_file(self.title.folder_path.as_deref(), path)
                    .ok_or_else(|| {
                        AppError::validation_refused(
                    crate::error_reasons::catalog::MOVIE_TITLE_DOES_NOT_CANONICAL_FOLDER_PATH,
                    "movie title does not have a canonical folder path",
                )
                    })?;
            if !scope.file_is_inside_canonical_folder(path) {
                return Err(AppError::validation_refused(crate::error_reasons::catalog::SELECTED_FILE_OUTSIDE_TITLE_S_CANONICAL_MOVIE_FOLDER, "selected file is outside the title's canonical movie folder"));
            }
            primaries.retain(|(_, p)| scope.file_is_inside_canonical_folder(p));
        }
        if let Some(expected) = &self.expected_primary_file_id
            && (expected == &self.file_id || primaries.len() != 1 || &primaries[0].0 != expected)
        {
            return Err(AppError::validation_refused(
                crate::error_reasons::catalog::PRIMARY_UNDO_STALE,
                "The primary file has changed since this event.",
            ));
        }
        Ok(primaries.into_iter().map(|(id, _)| id).collect())
    }

    pub fn event(&self, scope: &Coverage, previous_file_ids: Vec<String>) -> NewDomainEvent {
        new_title_domain_event(
            self.actor.clone(),
            &self.title,
            DomainEventPayload::PrimaryFileChanged(PrimaryFileChangedEventData {
                title: title_context_snapshot(&self.title),
                previous_file_ids,
                file_id: self.file_id.clone(),
                episode_ids: scope.episode().map(str::to_owned).into_iter().collect(),
                manual: true,
                automatic: false,
                previous_path: None,
                selected_path: None,
            }),
        )
    }
}

impl AppUseCase {
    pub async fn manual_primary_files_for_actor(
        &self,
        actor: &User,
        ids: &[String],
    ) -> AppResult<HashMap<String, HashSet<String>>> {
        let choices = self
            .services
            .library
            .media_files
            .manual_primary_files(ids)
            .await?;
        let titles = choices
            .values()
            .map(|(id, _)| id.clone())
            .collect::<HashSet<_>>();
        if titles.is_empty() {
            return Ok(HashMap::new());
        }
        let allowed = self
            .filter_title_ids_for_permission(
                actor,
                &titles.into_iter().collect::<Vec<_>>(),
                LibraryPermission::View,
            )
            .await?
            .into_iter()
            .collect::<HashSet<_>>();
        Ok(choices
            .into_iter()
            .filter_map(|(file, (title, scopes))| {
                allowed.contains(&title).then_some((file, scopes))
            })
            .collect())
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum ProposalReason {
    NoPrimary,
    IneligiblePrimary,
    ProfileOrder,
    HigherScore,
}

#[derive(Debug)]
pub struct PrimaryProposal {
    pub title_id: String,
    pub episode_id: Option<String>,
    pub profile_slot: ProfileSlot,
    pub current_file_id: Option<String>,
    pub proposed_file_id: String,
    pub reason: ProposalReason,
}

#[derive(Default)]
pub struct PrimaryPreview {
    pub proposals: Vec<PrimaryProposal>,
    /// Last examined episode, even if no change was proposed on this page.
    pub next_cursor: Option<String>,
}

impl AppUseCase {
    /// Internal preview for an already authorized title and one profile. A
    /// movie is a single scope. Episode pages never split a comparison.
    pub async fn preview_primary_files(
        &self,
        title: &Title,
        slot: &ProfileSlot,
        after: Option<&str>,
        first: u32,
    ) -> AppResult<PrimaryPreview> {
        let repo = &self.services.library.media_files;
        let mut page = Vec::new();
        let mut next_cursor = None;
        let mut files = if title.facet == MediaFacet::Movie {
            if after.is_some() {
                return Ok(PrimaryPreview::default());
            }
            repo.list_film_files_for_title(&title.id, None)
                .await?
                .into_iter()
                .filter(|f| f.episode_id.is_none())
                .map(|f| EpisodeScopedMediaFile {
                    title_role: f.role,
                    media_file: f,
                    episode_ids: vec![],
                    primary_episode_ids: vec![],
                })
                .collect()
        } else {
            let limit = first.clamp(1, 200);
            page = repo
                .primary_episode_page(&title.id, after.unwrap_or_default(), limit + 1)
                .await?;
            if page.len() > limit as usize {
                page.pop();
                next_cursor = page.last().cloned();
            }
            repo.list_live_media_files_for_episode_ids(&title.id, &page)
                .await?
        };
        files.retain(|f| &f.media_file.profile_slot == slot);
        if files.is_empty() {
            return Ok(PrimaryPreview {
                proposals: vec![],
                next_cursor,
            });
        }
        let ids = files
            .iter()
            .map(|f| f.media_file.id.clone())
            .collect::<Vec<_>>();
        let manual = repo.manual_primary_files(&ids).await?;
        let mut protected = repo.primary_segment_files(&ids).await?;
        protected.extend(
            self.services
                .workflow
                .blocklist_repo
                .marked_bad_file_ids(&ids)
                .await?,
        );
        let episode_ids = files
            .iter()
            .flat_map(|f| f.episode_ids.iter().cloned())
            .collect::<HashSet<_>>();
        let runtimes = repo
            .primary_episode_runtimes(&title.id, &episode_ids.into_iter().collect::<Vec<_>>())
            .await?;
        let category = crate::post_download_gate::facet_to_category_hint(&title.facet);
        let profile = self
            .resolve_quality_profile_for_title_in_slot(title, Some(category), slot)
            .await?;
        let context = self
            .resolve_canonical_scoring_context(title, &profile)
            .await
            .for_profile_slot(slot.clone());
        let title = title.clone();
        let proposals = tokio::task::spawn_blocking(move || {
            preview(
                &title, &context, files, &page, &runtimes, &manual, &protected,
            )
        })
        .await
        .map_err(|e| AppError::Repository(format!("primary preview: {e}")))?;
        Ok(PrimaryPreview {
            proposals,
            next_cursor,
        })
    }
}

type Rank = (crate::decision_pipeline::GateKey, Reverse<i32>);

#[derive(Default)]
struct Comparison {
    current: Option<(String, Option<Rank>)>,
    best: Option<(Rank, String)>,
    protected: bool,
}

impl Comparison {
    fn observe(
        &mut self,
        id: &str,
        primary: bool,
        rank: Option<Rank>,
        pinned: bool,
        unavailable: bool,
    ) {
        if primary {
            // Conflicting primaries belong to the existing repair workflow.
            self.protected |= pinned || unavailable || self.current.is_some();
            self.current = Some((id.to_owned(), rank));
        } else if let Some(rank) = rank
            && self
                .best
                .as_ref()
                .is_none_or(|(other, file)| (rank, id) < (*other, file.as_str()))
        {
            self.best = Some((rank, id.to_owned()));
        }
    }

    fn proposal(
        self,
        title: &Title,
        slot: &ProfileSlot,
        episode_id: Option<String>,
    ) -> Option<PrimaryProposal> {
        if self.protected {
            return None;
        }
        let (best, proposed_file_id) = self.best?;
        let reason = match &self.current {
            None => ProposalReason::NoPrimary,
            Some((_, None)) => ProposalReason::IneligiblePrimary,
            Some((_, Some(current))) if best >= *current => return None,
            Some((_, Some(current))) if best.0 != current.0 => ProposalReason::ProfileOrder,
            _ => ProposalReason::HigherScore,
        };
        Some(PrimaryProposal {
            title_id: title.id.clone(),
            episode_id,
            profile_slot: slot.clone(),
            current_file_id: self.current.map(|(id, _)| id),
            proposed_file_id,
            reason,
        })
    }
}

pub(crate) fn preview(
    title: &Title,
    context: &ResolvedScoringContext,
    files: Vec<EpisodeScopedMediaFile>,
    page: &[String],
    runtimes: &HashMap<String, i32>,
    manual: &ManualPrimaries,
    protected: &HashSet<String>,
) -> Vec<PrimaryProposal> {
    use scryer_media_types::ProbeStatus;
    let page = page.iter().collect::<HashSet<_>>();
    let mut comparisons = BTreeMap::<Option<String>, Comparison>::new();
    let folder = files
        .iter()
        .find(|f| f.title_role.is_primary())
        .or_else(|| files.first())
        .and_then(|f| {
            MovieScanScope::from_title_folder_or_file(
                title.folder_path.as_deref(),
                &f.media_file.file_path,
            )
        });
    for file in files {
        let row = &file.media_file;
        if title.facet == MediaFacet::Movie
            && !folder
                .as_ref()
                .is_some_and(|s| s.file_is_inside_canonical_folder(&row.file_path))
        {
            continue;
        }
        let unavailable = protected.contains(&row.id);
        let valid = !unavailable
            && row.scan_status == "scanned"
            && row.video_height.is_some_and(|h| h > 0)
            && row.analysis_attempt.as_ref().is_none_or(|a| a.succeeded)
            && !matches!(
                row.analysis_details.report.status,
                ProbeStatus::Malformed | ProbeStatus::Encrypted | ProbeStatus::Unsupported
            );
        let rank = valid.then(|| {
            let basis = crate::acquisition_coverage::episode_span_basis_by(
                &file.episode_ids,
                title.runtime_minutes,
                |id| runtimes.get(id).copied(),
            );
            let bar = incumbent_facts(row, context, basis, &file.episode_ids);
            (
                bar.ladder_key(&context.profile().criteria.decision_pipeline),
                Reverse(bar.score),
            )
        });
        let pinned = |scope: &str| {
            manual
                .get(&row.id)
                .is_some_and(|(_, scopes)| scopes.contains(scope))
        };
        if title.facet == MediaFacet::Movie {
            comparisons.entry(None).or_default().observe(
                &row.id,
                file.title_role.is_primary(),
                rank,
                pinned(""),
                unavailable,
            );
        } else {
            let primary = file.primary_episode_ids.iter().collect::<HashSet<_>>();
            for ep in &file.episode_ids {
                if page.contains(ep) {
                    comparisons.entry(Some(ep.clone())).or_default().observe(
                        &row.id,
                        primary.contains(ep),
                        rank,
                        pinned(&format!("episode:{ep}")),
                        unavailable,
                    );
                }
            }
        }
    }
    comparisons
        .into_iter()
        .filter_map(|(ep, c)| c.proposal(title, context.profile_slot(), ep))
        .collect()
}
