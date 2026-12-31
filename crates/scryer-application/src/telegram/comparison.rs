//! Telegram supplies release facts. Candidate selection, confidence, numbering
//! and possession decisions belong to the catalog comparison policy.
use super::{COMPLETE, FileRelease, TelegramService, comparison_reason as reason, refusal::*};
use crate::{
    AppResult, AppUseCase,
    catalog_sources::{
        CATALOG_COMPARE_V3, CompareOffer, LocalFacts, MatchVerdict, OfferKind, Resolution, compare,
        refusal::{COMPARE_AMBIGUOUS, COMPARE_TOO_MANY_CANDIDATES},
    },
};
use scryer_domain::{MediaFacet, title_spelling::title_lookup_form};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

#[derive(Default)]
pub struct ComparisonCursor {
    pub owner: Option<i64>,
    pub sequence: i64,
}

/// Bound the number of files independently of the catalog offer budget.
pub const COMPARISON_PAGE: usize = 40;
const MAX_EPISODES: usize = crate::catalog_sources::LOCAL_FACTS_BATCH_MAX;

#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    serde::Serialize,
    serde::Deserialize,
)]
pub enum Edition {
    #[default]
    Standard,
    Uncut,
    Extended,
    DirectorsCut,
    Remaster,
}

impl Edition {
    pub fn of(edition: Option<&str>, filename: &str) -> Self {
        use crate::overlays::edition_token;
        let filename = filename.rsplit(['/', '\\']).next().unwrap_or_default();
        for text in edition.into_iter().chain([filename]) {
            let token = format!("_{}_", edition_token(text));
            if token.contains("_uncut_")
                || token.contains("_sem_censura_")
                || token.contains("_uncensored_")
            {
                return Self::Uncut;
            }
            if token.contains("_extended_") {
                return Self::Extended;
            }
            if token.contains("_directors_cut_") || token.contains("_director_cut_") {
                return Self::DirectorsCut;
            }
            if token.contains("_remaster_") || token.contains("_remastered_") {
                return Self::Remaster;
            }
        }
        Self::Standard
    }
}

pub struct ComparisonInput {
    pub form: String,
    release: FileRelease,
    status: String,
}

pub struct Comparison {
    pub situation: &'static str,
    pub reason: &'static str,
    pub title_id: Option<String>,
    pub episode_ids: Vec<String>,
    pub kind: &'static str,
}

impl ComparisonInput {
    pub fn new(release: FileRelease, status: String) -> Self {
        Self {
            form: title_lookup_form(&release.title),
            release,
            status,
        }
    }

    pub fn edition(&self) -> Edition {
        self.release.edition
    }

    pub fn offers(&self) -> Vec<CompareOffer<'_>> {
        let r = &self.release;
        if self.status != COMPLETE
            || !r.accepted
            || self.form.is_empty()
            || r.episodes.len() > MAX_EPISODES
        {
            return Vec::new();
        }
        let offer = |number: Option<u32>| CompareOffer {
            kind: if r.episodic {
                OfferKind::Episode
            } else {
                OfferKind::Movie
            },
            title_normalized: &self.form,
            year: r.year.map(i64::from),
            season_number: r.season.map(i64::from),
            episode_number: number.map(i64::from),
            tvg_id: None,
            resolution: r.resolution.as_deref().and_then(Resolution::parse),
        };
        if r.episodes.is_empty() {
            vec![offer(r.episode)]
        } else {
            r.episodes.iter().map(|&n| offer(Some(n))).collect()
        }
    }

    pub fn decide(&self, facts: &[LocalFacts]) -> AppResult<Comparison> {
        let kind = if self.form.is_empty() {
            "UNKNOWN"
        } else if self.release.episodic {
            "SERIES"
        } else {
            "MOVIE"
        };
        let unresolved = |situation, reason| Comparison {
            situation,
            reason,
            title_id: None,
            episode_ids: vec![],
            kind,
        };
        let offers = self.offers();
        if offers.len() != facts.len() {
            return Err(refused(STORE));
        }
        if offers.is_empty() {
            let reason = match self.status.as_str() {
                super::INCOMPLETE => return Ok(unresolved(super::INCOMPLETE, reason::INCOMPLETE)),
                super::DELETED => return Ok(unresolved(super::DELETED, reason::DELETED)),
                _ if !self.release.accepted => reason::UNSUPPORTED_FORMAT,
                _ if self.form.is_empty() => reason::NO_TITLE,
                _ => reason::EPISODE_LIMIT,
            };
            return Ok(unresolved("UNKNOWN", reason));
        }
        let mut result = unresolved("OWNED", reason::LINKED_FILE);
        // Every episode must resolve to the same title. A missing episode
        // takes precedence over a resolution upgrade in a mixed span.
        for (offer, facts) in offers.iter().zip(facts) {
            let outcome = compare(offer, facts, None, &CATALOG_COMPARE_V3);
            match outcome.verdict {
                MatchVerdict::Uncertain => {
                    let reason = outcome.reason_code.ok_or_else(|| refused(STORE))?;
                    let ambiguous =
                        matches!(reason, COMPARE_AMBIGUOUS | COMPARE_TOO_MANY_CANDIDATES);
                    return Ok(unresolved(
                        if ambiguous { "AMBIGUOUS" } else { "UNKNOWN" },
                        reason,
                    ));
                }
                MatchVerdict::NotInCatalog => {
                    return Ok(unresolved("UNKNOWN", reason::NOT_IN_CATALOG));
                }
                MatchVerdict::Missing => {
                    result.situation = "MISSING";
                    result.reason = reason::NO_LINKED_FILE;
                }
                MatchVerdict::VersionDiffers if result.situation != "MISSING" => {
                    result.situation = "BETTER";
                    result.reason = reason::HIGHER_RESOLUTION;
                }
                MatchVerdict::VersionDiffers | MatchVerdict::Owned => {}
            }
            if result.title_id.is_some() && result.title_id != outcome.target_title_id {
                return Ok(unresolved("AMBIGUOUS", COMPARE_AMBIGUOUS));
            }
            result.title_id = outcome.target_title_id;
            result.episode_ids.extend(outcome.target_episode_id);
            if outcome.target_facet == Some(MediaFacet::Anime) {
                result.kind = "ANIME";
            }
        }
        Ok(result)
    }
}

impl TelegramService {
    pub async fn compare_page(
        &self,
        cursor: &mut ComparisonCursor,
        disabled: &[MediaFacet],
    ) -> AppResult<bool> {
        self.store.compare_page(cursor, disabled).await
    }

    pub async fn run_comparisons(self: Arc<Self>, app: AppUseCase, shutdown: CancellationToken) {
        let mut cursor = ComparisonCursor::default();
        while !shutdown.is_cancelled() {
            let result = async {
                let disabled = app.disabled_facets().await?;
                self.compare_page(&mut cursor, &disabled).await
            }
            .await;
            match result {
                Ok(true) => {
                    tokio::task::yield_now().await;
                    continue;
                }
                Ok(false) => {}
                Err(_) => tracing::warn!("Telegram library comparison unavailable"),
            }
            tokio::select! {
                _ = shutdown.cancelled() => break,
                _ = self.compare_wake.notified() => {},
                _ = self.clock.until(self.clock.now() + chrono::Duration::minutes(1)) => {},
            }
        }
    }
}
