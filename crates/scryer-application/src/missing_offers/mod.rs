//! Where missing items could come from, as external programs list it.
//!
//! The programs compare their own sources and send the result; this module
//! keeps the last complete list and, when a page of missing items is read,
//! picks the best usable offer of each. Whether an item is missing is never
//! taken from the list, and neither is the order of the sources, so an item
//! that arrived or a source that expired needs no new send.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};
use scryer_domain::{AppPermission, User};
use serde::{Deserialize, Serialize};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::{AppError, AppResult, AppUseCase};

pub mod refusal;
#[cfg(test)]
mod tests;
mod wire;

use wire::{Parser, Target, WireOffer};

/// The most bytes one send may have, after decompression.
pub const MAX_BYTES: usize = 64 * 1024 * 1024;
/// The most offers one send may have.
pub const MAX_OFFERS: usize = 300_000;
/// The most sources one send may name.
pub const MAX_SOURCES: usize = 500;
/// The list is removed when no send completed for this many days.
pub const RETENTION_DAYS: i64 = 30;
/// A program that keeps sending the same list is still alive, and this is how
/// often that is recorded.
const SAME_LIST_RECORDED_EVERY: TimeDelta = TimeDelta::days(1);
/// Clocks differ; a list built further ahead than this is a mistake.
const MAX_CLOCK_SKEW: TimeDelta = TimeDelta::hours(1);
/// What a program needs to send the list. The only place that names it.
const SEND_PERMISSION: AppPermission = AppPermission::ManageSystemSettings;

/// Declared in the order the kinds are tried in when nothing else tells two
/// offers apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum OfferSourceKind {
    Drive,
    Playlist,
    /// A private indexer, or one of unknown privacy.
    Indexer,
    Telegram,
    DownloadService,
    /// Anything else an external program fetches from.
    Program,
    PublicIndexer,
}

/// A source as the send describes it. Holds no address, login or key.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OfferSource {
    pub key: String,
    pub kind: OfferSourceKind,
    pub name: String,
    pub enabled: bool,
    #[serde(default)]
    pub valid_until: Option<DateTime<Utc>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Intent {
    /// The item has no copy.
    Missing,
    /// The item has a copy, and the offer is a better one.
    Better,
}

impl Intent {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Missing => "MISSING",
            Self::Better => "BETTER",
        }
    }
}

/// Why an offer may not be the item it is listed for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum OfferDoubt {
    /// The source may number the episodes in another way.
    Numbering,
    /// Only the name points to the title.
    Identity,
    /// The running time does not match.
    Duration,
    /// Any other reason, including one this version does not know.
    #[serde(other)]
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Language {
    /// Original and translated audio.
    Dual,
    Dubbed,
    Subtitled,
    /// Neither audio nor subtitles in the operator's language.
    Original,
}

/// What the program that sent the offer is doing with it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ProducerState {
    #[default]
    None,
    Queued,
    Delivered,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct OfferDetails {
    pub intent: Intent,
    /// None when the program is certain of the item.
    pub doubt: Option<OfferDoubt>,
    /// Place among the offers of one item, by quality. Lower is better.
    pub rank: u32,
    /// Code of what a better copy gains.
    pub gain: Option<String>,
    pub height: Option<u32>,
    pub bitrate_kbps: Option<u32>,
    pub video_codec: Option<String>,
    pub container: Option<String>,
    pub language: Option<Language>,
    pub size_bytes: Option<u64>,
    pub duration_ms: Option<u64>,
    pub file_name: String,
    pub state: ProducerState,
}

/// One offer for one item of the catalog, ready to store.
#[derive(Clone, Debug)]
pub struct StoredOffer {
    pub id: String,
    pub source_key: String,
    pub offer_ref: String,
    pub item: OfferItem,
    pub details: OfferDetails,
    pub hash: String,
}

/// An item of the catalog, by the scope key the priorities also use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OfferItem {
    pub title_id: String,
    pub scope_key: String,
}

impl OfferItem {
    pub fn movie(title_id: &str) -> Self {
        Self {
            title_id: title_id.to_owned(),
            scope_key: format!("movie:{title_id}"),
        }
    }

    pub fn episode(title_id: &str, episode_id: &str) -> Self {
        Self {
            title_id: title_id.to_owned(),
            scope_key: format!("episode:{episode_id}"),
        }
    }
}

/// The last complete send.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OfferIndex {
    /// When the program built the list.
    pub built_at: DateTime<Utc>,
    pub received_at: DateTime<Utc>,
    pub digest: String,
    /// Offers stored for items of the catalog.
    pub accepted: i64,
    /// Lines whose item is not in the catalog.
    pub unmatched: i64,
    pub sources: Vec<OfferSource>,
}

impl OfferIndex {
    /// The sources offers may be taken from now, in the order they are tried.
    fn usable(&self, now: DateTime<Utc>) -> Vec<&OfferSource> {
        let mut usable: Vec<_> = self
            .sources
            .iter()
            .filter(|source| source.enabled && source.valid_until.is_none_or(|end| end > now))
            .collect();
        usable.sort_by_key(|source| source.kind);
        usable
    }
}

/// The best offer of an item, with the source it comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MissingOffer {
    pub source: OfferSource,
    pub details: OfferDetails,
    /// What the program is doing with the item, through this offer or another.
    pub item_state: ProducerState,
}

pub struct BestOffer {
    pub scope_key: String,
    pub source_key: String,
    pub details: OfferDetails,
    pub item_state: ProducerState,
}

pub struct NumberedEpisode {
    pub id: String,
    pub title_id: String,
    pub season: u32,
    pub episode: u32,
}

/// What one send did to the stored list.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct SendSummary {
    pub accepted: i64,
    pub unmatched: i64,
    pub written: usize,
    pub removed: usize,
}

/// Every call is bounded by the caller or by the store; lists of ids of any
/// size are split into statements by the store.
#[async_trait]
pub trait MissingOfferRepository: Send + Sync {
    async fn index(&self) -> AppResult<Option<OfferIndex>>;
    /// Titles of the catalog that carry these TMDB ids: movies, or anything
    /// with episodes. One id may be in several libraries.
    async fn titles(&self, movies: bool, tmdb: &[u32]) -> AppResult<Vec<(u32, String)>>;
    /// The numbered episodes of these seasons, as title and season number.
    async fn episodes(&self, seasons: &[(String, u32)]) -> AppResult<Vec<NumberedEpisode>>;
    /// Ids and hashes of the stored offers after `after`, in id order; empty
    /// at the end.
    async fn hashes(&self, after: Option<&str>) -> AppResult<Vec<(String, String)>>;
    async fn save(&self, offers: Vec<StoredOffer>) -> AppResult<()>;
    async fn remove(&self, ids: &[String]) -> AppResult<()>;
    async fn save_index(&self, index: &OfferIndex) -> AppResult<()>;
    /// The best offer of each item among the sources, given in their order.
    async fn best(
        &self,
        intent: Intent,
        sources: &[&str],
        items: &[OfferItem],
    ) -> AppResult<Vec<BestOffer>>;
    /// Removes the list when it was last received before `cutoff`.
    async fn prune(&self, cutoff: DateTime<Utc>) -> AppResult<()>;
}

pub struct MissingOffers {
    store: Arc<dyn MissingOfferRepository>,
    sending: Arc<Semaphore>,
}

impl MissingOffers {
    pub fn new(store: Arc<dyn MissingOfferRepository>) -> Self {
        Self {
            store,
            sending: Arc::new(Semaphore::new(1)),
        }
    }

    /// Start receiving a list. One at a time: the next one replaces it anyway.
    /// The caller has already checked who sends it.
    pub fn begin(&self, now: DateTime<Utc>) -> AppResult<OfferSend> {
        let slot = self
            .sending
            .clone()
            .try_acquire_owned()
            .map_err(|_| refusal::busy())?;
        Ok(OfferSend {
            store: self.store.clone(),
            now,
            parser: Parser::default(),
            _slot: slot,
        })
    }

    /// The last complete list.
    pub async fn index(&self) -> AppResult<Option<OfferIndex>> {
        self.store.index().await
    }

    /// The best usable offer of each item, by scope key. The caller has
    /// already established who may read the items.
    pub async fn best(
        &self,
        items: &[OfferItem],
        now: DateTime<Utc>,
    ) -> AppResult<HashMap<String, MissingOffer>> {
        if items.is_empty() {
            return Ok(HashMap::new());
        }
        let Some(index) = self.index().await? else {
            return Ok(HashMap::new());
        };
        let sources = index.usable(now);
        if sources.is_empty() {
            return Ok(HashMap::new());
        }
        let keys: Vec<&str> = sources.iter().map(|source| source.key.as_str()).collect();
        let by_key: HashMap<&str, &OfferSource> = sources
            .iter()
            .map(|source| (source.key.as_str(), *source))
            .collect();
        Ok(self
            .store
            .best(Intent::Missing, &keys, items)
            .await?
            .into_iter()
            .filter_map(|best| {
                Some((
                    best.scope_key,
                    MissingOffer {
                        source: (*by_key.get(best.source_key.as_str())?).clone(),
                        details: best.details,
                        item_state: best.item_state,
                    },
                ))
            })
            .collect())
    }

    /// Removes the list once no send completed for [`RETENTION_DAYS`].
    pub async fn prune(&self, now: DateTime<Utc>) -> AppResult<()> {
        // A list being received replaces the old one.
        let Ok(_slot) = self.sending.try_acquire() else {
            return Ok(());
        };
        self.store
            .prune(now - TimeDelta::days(RETENTION_DAYS))
            .await
    }
}

/// One send being received. Nothing is stored before [`Self::finish`], so
/// dropping it leaves the list as it was.
pub struct OfferSend {
    store: Arc<dyn MissingOfferRepository>,
    now: DateTime<Utc>,
    parser: Parser,
    _slot: OwnedSemaphorePermit,
}

impl OfferSend {
    pub fn push(&mut self, bytes: &[u8]) -> AppResult<()> {
        self.parser.push(bytes)
    }

    pub async fn finish(self, allow_shrink: bool) -> AppResult<SendSummary> {
        let store = self.store.as_ref();
        let received = self.parser.finish()?;
        if received.built_at > self.now + MAX_CLOCK_SKEW {
            return Err(refusal::at_line(refusal::FORMAT_UNSUPPORTED, 1));
        }
        let items = catalog_items(store, received.offers.iter().map(|offer| offer.target)).await?;
        let (offers, sources) = (received.offers, received.sources);
        // Hashing a whole list takes a while.
        let (mut pending, unmatched, sources) = tokio::task::spawn_blocking(move || {
            let (pending, unmatched) = stored_offers(offers, &sources, &items)?;
            Ok::<_, AppError>((pending, unmatched, sources))
        })
        .await
        .map_err(|error| AppError::Repository(error.to_string()))??;
        let previous = store.index().await?;
        let accepted = pending.len() as i64;
        if let Some(previous) = &previous
            && !allow_shrink
            && accepted * 2 < previous.accepted
        {
            return Err(refusal::shrink(previous.accepted, accepted));
        }

        // Leave in `pending` only what changed.
        let mut stale = Vec::new();
        let mut after: Option<String> = None;
        loop {
            let page = store.hashes(after.as_deref()).await?;
            let Some((last, _)) = page.last() else { break };
            after = Some(last.clone());
            for (id, hash) in page {
                match pending.get(&id) {
                    Some(offer) if offer.hash == hash => {
                        pending.remove(&id);
                    }
                    Some(_) => {}
                    None => stale.push(id),
                }
            }
        }
        let summary = SendSummary {
            accepted,
            unmatched,
            written: pending.len(),
            removed: stale.len(),
        };
        if !pending.is_empty() {
            store.save(pending.into_values().collect()).await?;
        }
        if !stale.is_empty() {
            store.remove(&stale).await?;
        }
        let index = OfferIndex {
            built_at: received.built_at,
            received_at: self.now,
            digest: received.digest,
            accepted,
            unmatched,
            sources,
        };
        // The same list again writes nothing.
        if previous.is_none_or(|previous| {
            self.now - previous.received_at >= SAME_LIST_RECORDED_EVERY
                || (&previous.digest, previous.accepted, previous.unmatched)
                    != (&index.digest, accepted, unmatched)
        }) {
            store.save_index(&index).await?;
        }
        Ok(summary)
    }
}

/// The catalog items of each target. A target without one is absent.
async fn catalog_items(
    store: &dyn MissingOfferRepository,
    targets: impl Iterator<Item = Target>,
) -> AppResult<HashMap<Target, Vec<OfferItem>>> {
    let targets: HashSet<Target> = targets.collect();
    let mut movies = Vec::new();
    let mut shows = HashSet::new();
    let mut seasons: HashMap<u32, HashSet<u32>> = HashMap::new();
    for target in &targets {
        match *target {
            Target::Movie { tmdb } => movies.push(tmdb),
            Target::Episode { tmdb, season, .. } => {
                shows.insert(tmdb);
                seasons.entry(tmdb).or_default().insert(season);
            }
        }
    }
    let mut items: HashMap<Target, Vec<OfferItem>> = HashMap::new();
    if !movies.is_empty() {
        for (tmdb, title_id) in store.titles(true, &movies).await? {
            items
                .entry(Target::Movie { tmdb })
                .or_default()
                .push(OfferItem::movie(&title_id));
        }
    }
    if shows.is_empty() {
        return Ok(items);
    }
    let titles: HashMap<String, u32> = store
        .titles(false, &shows.into_iter().collect::<Vec<_>>())
        .await?
        .into_iter()
        .map(|(tmdb, title_id)| (title_id, tmdb))
        .collect();
    let wanted: Vec<(String, u32)> = titles
        .iter()
        .flat_map(|(title_id, tmdb)| {
            seasons[tmdb]
                .iter()
                .map(|season| (title_id.clone(), *season))
        })
        .collect();
    for episode in store.episodes(&wanted).await? {
        let Some(&tmdb) = titles.get(&episode.title_id) else {
            continue;
        };
        let target = Target::Episode {
            tmdb,
            season: episode.season,
            episode: episode.episode,
        };
        if targets.contains(&target) {
            items
                .entry(target)
                .or_default()
                .push(OfferItem::episode(&episode.title_id, &episode.id));
        }
    }
    Ok(items)
}

/// The offers by id, and how many lines have no item in the catalog.
fn stored_offers(
    offers: Vec<WireOffer>,
    sources: &[OfferSource],
    items: &HashMap<Target, Vec<OfferItem>>,
) -> AppResult<(HashMap<String, StoredOffer>, i64)> {
    let mut stored = HashMap::with_capacity(offers.len());
    let mut unmatched = 0;
    for offer in offers {
        let Some(items) = items.get(&offer.target) else {
            unmatched += 1;
            continue;
        };
        let source_key = &sources[offer.source].key;
        for item in items {
            let row = stored_offer(source_key, &offer.offer_ref, item, &offer.details)?;
            stored.insert(row.id.clone(), row);
        }
    }
    Ok((stored, unmatched))
}

fn stored_offer(
    source_key: &str,
    offer_ref: &str,
    item: &OfferItem,
    details: &OfferDetails,
) -> AppResult<StoredOffer> {
    let hash = |value: Vec<u8>| blake3::hash(&value).to_hex()[..32].to_owned();
    let json = |error: serde_json::Error| AppError::Repository(error.to_string());
    Ok(StoredOffer {
        id: hash(serde_json::to_vec(&(source_key, offer_ref, &item.scope_key)).map_err(json)?),
        hash: hash(serde_json::to_vec(&(&item.title_id, details)).map_err(json)?),
        source_key: source_key.to_owned(),
        offer_ref: offer_ref.to_owned(),
        item: item.clone(),
        details: details.clone(),
    })
}

impl AppUseCase {
    pub async fn begin_missing_offer_send(&self, actor: &User) -> AppResult<OfferSend> {
        self.require_app_permission(actor, SEND_PERMISSION).await?;
        self.services
            .missing_offers
            .as_ref()
            .ok_or_else(|| AppError::Repository("missing offer store is unavailable".into()))?
            .begin(self.runtime.environment.now())
    }
}
