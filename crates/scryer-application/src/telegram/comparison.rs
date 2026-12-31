//! Telegram supplies release facts. Candidate selection, confidence, numbering
//! and possession decisions belong to the catalog comparison policy.
use super::{
    COMPLETE, FileRelease, IdentificationSource, TelegramService, comparison_reason as reason,
    refusal::*,
};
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
        use regex::Regex;
        use std::sync::LazyLock;
        static MARKER: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(
                r"(?ix)(?:^|[^\pL\pN])(?:
                (?:18|19|20)[0-9]{2}
                | s[0-9]+\s*-\s*[0-9]+
                | (?:s[0-9]{1,3}[\s._-]*)?e(?:p)?[0-9]{1,5}(?:e[0-9]{1,5})*
                | [0-9]{1,3}x[0-9]{1,5} | [0-9]{3}-[0-9]{3}
                | [0-9]{3,4}x[0-9]{3,4} | (?:360|480|576|720|1080|1440|2160|4320)[pi] | [48]k
                | web(?:[\s._-]?(?:dl|rip))? | blu[\s._-]?ray | bd(?:rip|remux)
                | brrip | dvd(?:rip)? | hdtv | uhd
            )(?:$|[^\pL\pN])",
            )
            .unwrap()
        });
        static LABEL: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"\[[^\[\]]*\]|\([^()]*\)").unwrap());
        if let Some(tag) = edition.and_then(|text| Self::tag(text, false)) {
            return tag;
        }
        let filename = filename.rsplit(['/', '\\']).next().unwrap_or_default();
        let marker = MARKER.find(filename);
        if let Some(tag) = marker.and_then(|m| Self::tag(&filename[m.end()..], false)) {
            return tag;
        }
        // A word in the title may also be an edition (e.g. Uncut Gems).
        LABEL
            .find_iter(filename)
            .take_while(|label| marker.is_none_or(|m| label.start() < m.start()))
            .find_map(|label| Self::tag(label.as_str(), true))
            .unwrap_or_default()
    }

    /// Drops the words that only accompany an edition in a label, such as
    /// "Extended Edition", "Versão Estendida" and "Uncut 1080p".
    fn label_core(token: &str) -> String {
        let mut words: Vec<&str> = token
            .split('_')
            .filter(|word| {
                let resolution = word
                    .strip_suffix(['p', 'i'])
                    .is_some_and(|n| n.len() >= 3 && n.bytes().all(|b| b.is_ascii_digit()));
                !word.is_empty() && !resolution && !matches!(*word, "edition" | "version")
            })
            .collect();
        if matches!(words.as_slice(), ["versao" | "edicao", next, ..] if *next != "do") {
            words.remove(0);
        }
        format!("_{}_", words.join("_"))
    }

    fn tag(text: &str, whole_label: bool) -> Option<Self> {
        use crate::overlays::edition_token;
        use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};
        let folded: String = text.nfd().filter(|&ch| !is_combining_mark(ch)).collect();
        let mut token = format!("_{}_", edition_token(&folded));
        if whole_label {
            token = Self::label_core(&token);
        }
        let has = |tags: &[&str]| {
            if whole_label {
                tags.contains(&token.as_str())
            } else {
                tags.iter().any(|&tag| token.contains(tag))
            }
        };
        if has(&[
            "_uncut_",
            "_uncensored_",
            "_unrated_",
            "_sem_cortes_",
            "_sem_censura_",
            "_sem_censuras_",
        ]) {
            Some(Self::Uncut)
        } else if has(&[
            "_extended_",
            "_estendida_",
            "_estendido_",
            "_extendida_",
            "_extended_cut_",
        ]) {
            Some(Self::Extended)
        } else if has(&[
            "_directors_cut_",
            "_director_cut_",
            "_versao_do_diretor_",
            "_corte_do_diretor_",
        ]) {
            Some(Self::DirectorsCut)
        } else if has(&[
            "_remaster_",
            "_remastered_",
            "_remasterizado_",
            "_remasterizada_",
        ]) {
            Some(Self::Remaster)
        } else {
            None
        }
    }
}

pub struct ComparisonInput {
    pub form: String,
    release: Option<FileRelease>,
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
    pub fn new(release: impl Into<Option<FileRelease>>, status: String) -> Self {
        let release = release.into();
        Self {
            form: release
                .as_ref()
                .map(|r| title_lookup_form(&r.title))
                .unwrap_or_default(),
            release,
            status,
        }
    }

    pub fn edition(&self) -> Edition {
        self.release.as_ref().map(|r| r.edition).unwrap_or_default()
    }

    fn review_reason(&self) -> Option<&'static str> {
        match self.release.as_ref()?.identification_source? {
            IdentificationSource::Conflict => Some(reason::CONFLICT),
            IdentificationSource::Poster => Some(reason::POSTER),
            _ => None,
        }
    }

    pub fn offers(&self) -> Vec<CompareOffer<'_>> {
        let Some(r) = &self.release else {
            return Vec::new();
        };
        if self.status != COMPLETE
            || self.review_reason().is_some()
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
            // A seasonless counter (for example an OVA) is not evidence
            // of an absolute anime range.
            episode_number: number
                .filter(|_| r.season.is_some() || r.absolute_range)
                .map(i64::from),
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
        } else if self.release.as_ref().is_some_and(|r| r.episodic) {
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
            if self.status == COMPLETE
                && let Some(reason) = self.review_reason()
            {
                return Ok(unresolved("AMBIGUOUS", reason));
            }
            let reason = match self.status.as_str() {
                super::INCOMPLETE => return Ok(unresolved(super::INCOMPLETE, reason::INCOMPLETE)),
                super::DELETED => return Ok(unresolved(super::DELETED, reason::DELETED)),
                _ if self.release.is_none() => reason::INVALID_PARSED,
                _ if !self.release.as_ref().is_some_and(|r| r.accepted) => {
                    reason::UNSUPPORTED_FORMAT
                }
                _ if self.form.is_empty() => reason::NO_TITLE,
                _ => reason::EPISODE_LIMIT,
            };
            return Ok(unresolved("UNKNOWN", reason));
        }
        let mut result = unresolved("OWNED", reason::LINKED_FILE);
        // Every episode must resolve to the same title. A missing episode
        // takes precedence over a resolution upgrade in a mixed span.
        for (mut offer, facts) in offers.into_iter().zip(facts) {
            // For absolute numbering the collector returns only the episode
            // at this position. Give V3 its real catalog pair, never guess S01.
            if offer.kind == OfferKind::Episode
                && offer.season_number.is_none()
                && offer.episode_number.is_some()
                && let [title] = facts.titles()
                && title.facet == MediaFacet::Anime
                && let [episode] = title.episodes.as_slice()
                && episode.season_number >= 0
                && episode.episode_number >= 0
            {
                offer.season_number = Some(episode.season_number);
                offer.episode_number = Some(episode.episode_number);
            }
            let outcome = compare(&offer, facts, None, &CATALOG_COMPARE_V3);
            match outcome.verdict {
                MatchVerdict::Uncertain => {
                    let reason = outcome.reason_code.ok_or_else(|| refused(STORE))?;
                    let ambiguous =
                        matches!(reason, COMPARE_AMBIGUOUS | COMPARE_TOO_MANY_CANDIDATES);
                    let mut item =
                        unresolved(if ambiguous { "AMBIGUOUS" } else { "UNKNOWN" }, reason);
                    // An unknown episode can have no target at all. The
                    // facet is still known when all candidates agree.
                    if outcome.target_facet == Some(MediaFacet::Anime)
                        || (outcome.target_facet.is_none()
                            && !facts.titles().is_empty()
                            && facts.titles().iter().all(|t| t.facet == MediaFacet::Anime))
                    {
                        item.kind = "ANIME";
                    }
                    return Ok(item);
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

fn entered_failure(unavailable: &mut bool, failed: bool) -> bool {
    let was_unavailable = *unavailable;
    *unavailable = failed;
    failed && !was_unavailable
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
        let mut unavailable = false;
        while !shutdown.is_cancelled() {
            let result = async {
                let disabled = app.disabled_facets().await?;
                self.compare_page(&mut cursor, &disabled).await
            }
            .await;
            if entered_failure(&mut unavailable, result.is_err()) {
                tracing::warn!("Telegram library comparison unavailable");
            }
            if matches!(result, Ok(true)) {
                tokio::task::yield_now().await;
                continue;
            }
            tokio::select! {
                _ = shutdown.cancelled() => break,
                _ = self.compare_wake.notified() => {},
                _ = self.clock.until(self.clock.now() + chrono::Duration::minutes(1)) => {},
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warns_once_per_outage_and_rearms_after_recovery() {
        let mut unavailable = false;
        let warnings = [false, true, true, true, false, true]
            .map(|failed| entered_failure(&mut unavailable, failed));
        assert_eq!(warnings, [false, true, false, false, false, true]);
    }
}
