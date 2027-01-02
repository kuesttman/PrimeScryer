//! Editorial inventory from the library catalog.

use std::collections::{HashMap, HashSet};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, NaiveDate, Utc};
use scryer_domain::file_tags::{
    DEFAULT_AUDIO_CODEC_ALLOWLIST, DEFAULT_CONTAINER_ALLOWLIST, DEFAULT_VIDEO_CODEC_ALLOWLIST,
};
use scryer_domain::{
    CollectionType, EpisodeType, Library, LibraryPermission, MediaFacet, ProfileSlot, User,
};
use serde::{Deserialize, Serialize};

use crate::authorization::privileged_library_access;
use crate::error_reasons::authorization::LIBRARY_ACCESS_DENIED;
use crate::missing_offers::{MissingOffer, OfferIndex, OfferItem};
use crate::{AppError, AppResult, AppUseCase, SETTINGS_SCOPE_SYSTEM};

pub const MEDIUM_PROFILE_KEY: &str = "catalog.missing_inventory_medium_profile";

pub mod refusal {
    /// The cursor is malformed or belongs to a different inventory scope.
    pub const CURSOR_INVALID: &str = "MISSING_INVENTORY_CURSOR_INVALID";
    /// The title or collection does not exist in the requested scope.
    pub const SCOPE_NOT_FOUND: &str = "MISSING_INVENTORY_SCOPE_NOT_FOUND";

    /// The request does not contain between one and one hundred priority targets.
    pub const PRIORITY_BATCH_SIZE: &str = "MISSING_INVENTORY_PRIORITY_BATCH_SIZE";
    /// The supplied file is not a live copy of this movie.
    pub const REVIEW_FILE_INVALID: &str = "MISSING_INVENTORY_REVIEW_FILE_INVALID";

    pub const ALL: &[&str] = &[
        CURSOR_INVALID,
        SCOPE_NOT_FOUND,
        PRIORITY_BATCH_SIZE,
        REVIEW_FILE_INVALID,
    ];

    #[test]
    fn codes_are_unique_and_area_prefixed() {
        let mut codes = std::collections::HashSet::new();
        for &code in ALL {
            assert!(codes.insert(code));
            assert!(code.starts_with("MISSING_INVENTORY_"));
            assert!(code.bytes().all(|b| b.is_ascii_uppercase() || b == b'_'));
        }
    }
}

#[derive(Clone, Copy, Default, Serialize, Deserialize)]
pub enum Gap {
    #[default]
    #[serde(alias = "ANY_GAP")]
    AnyGap,
    #[serde(alias = "WHOLE_SEASON_MISSING")]
    WholeSeasonMissing,
    #[serde(alias = "EXACTLY_ONE_EPISODE_MISSING")]
    ExactlyOneEpisodeMissing,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Filter {
    pub facets: Vec<MediaFacet>,
    #[serde(alias = "libraryIds")]
    pub library_ids: Vec<String>,
    pub gap: Gap,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExportFormat {
    M3u,
    Csv,
}

#[derive(Default)]
pub struct ExportEntry {
    pub id: String,
    pub title: String,
    pub year: Option<i32>,
    pub episode: Option<ExportEpisode>,
    pub library: String,
    pub external_ids: Option<serde_json::Value>,
    pub date: Option<String>,
}

pub struct ExportEpisode {
    pub season: String,
    pub number: Option<String>,
    pub title: Option<String>,
}

/// A pull-based read of one catalog snapshot. Dropping it releases the snapshot.
#[async_trait::async_trait]
pub trait ExportReader: Send {
    /// Read the next bounded batch. An empty batch marks the end of the export.
    async fn next_page(&mut self) -> AppResult<Vec<ExportEntry>>;
}

#[derive(Default)]
pub struct Counts {
    pub movies: i64,
    pub episodes: i64,
    pub whole_seasons: i64,
}

#[derive(Default)]
pub struct Totals {
    pub titles: i64,
    pub counts: Counts,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct TitleKey {
    #[serde(default)]
    pub high_priority: bool,
    pub library_id: String,
    pub sort_key: String,
    pub tie_key: String,
    pub year: Option<i32>,
    pub id: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct SeasonKey {
    pub collection_type: String,
    pub number: Option<f64>,
    pub id: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct EpisodeKey {
    #[serde(default)]
    pub high_priority: bool,
    pub number: Option<f64>,
    pub id: String,
}

pub const MAX_PRIORITY_TARGETS: usize = 100;

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct PriorityTarget {
    pub title_id: String,
    pub episode_id: Option<String>,
}

impl PriorityTarget {
    pub fn scope_key(&self) -> String {
        match &self.episode_id {
            Some(id) => format!("episode:{id}"),
            None => format!("movie:{}", self.title_id),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MovieFileReviewReason {
    CutConfirmed,
    CamRejected,
}

impl MovieFileReviewReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CutConfirmed => "CUT_CONFIRMED",
            Self::CamRejected => "CAM_REJECTED",
        }
    }

    pub fn from_stored(reason: &str) -> AppResult<Self> {
        match reason {
            "CUT_CONFIRMED" => Ok(Self::CutConfirmed),
            "CAM_REJECTED" => Ok(Self::CamRejected),
            _ => Err(AppError::Repository(
                "invalid movie file review reason".into(),
            )),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct MovieFileReviewKey {
    pub recorded_at: DateTime<Utc>,
    pub file_id: String,
}

pub struct MovieFileReview {
    pub key: MovieFileReviewKey,
    pub reason: MovieFileReviewReason,
    pub replacement_priority: bool,
}

pub struct MissingLibrary {
    pub id: String,
    pub name: String,
    pub facet: MediaFacet,
}

pub struct TitlePage {
    pub page: Page<MissingTitle>,
    pub totals: Option<Totals>,
    pub libraries: Vec<MissingLibrary>,
}

pub struct MissingTitle {
    pub key: TitleKey,
    pub name: String,
    pub facet: MediaFacet,
    pub counts: Counts,
    /// Where a missing movie could come from, when asked for.
    pub offer: Option<MissingOffer>,
}

pub struct MissingSeason {
    pub key: SeasonKey,
    pub collection_type: CollectionType,
    pub number: String,
    pub label: Option<String>,
    pub eligible_episodes: i64,
    pub missing_episodes: i64,
}

pub struct MissingEpisode {
    pub key: EpisodeKey,
    pub number: Option<String>,
    pub absolute_number: Option<String>,
    pub label: Option<String>,
    pub name: Option<String>,
    pub episode_type: EpisodeType,
    /// Where the episode could come from, when asked for.
    pub offer: Option<MissingOffer>,
}

pub struct Page<T> {
    pub items: Vec<T>,
    pub end_cursor: Option<String>,
    pub has_next_page: bool,
}

#[derive(Default)]
pub struct Paging {
    pub first: Option<i32>,
    pub after: Option<String>,
}

#[derive(Default)]
pub struct TitleSelection {
    pub page: bool,
    pub counts: bool,
    pub totals: bool,
    pub libraries: bool,
    pub offers: bool,
}

pub struct TitleQuery<'a> {
    pub library_ids: &'a [String],
    pub filter: &'a Filter,
    pub window: &'a Window<TitleKey>,
    pub selection: TitleSelection,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub enum ImprovementReason {
    LowQuality,
    LegacyContainer,
    UnsupportedVideoCodec,
    UnsupportedAudioCodec,
    MissingMedium,
    CutConfirmed,
}

pub struct ImprovementTitle {
    pub key: TitleKey,
    pub name: String,
    pub facet: MediaFacet,
    pub reasons: Vec<(ImprovementReason, i64)>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ImprovementEpisodeKey {
    pub season: Option<f64>,
    pub episode: EpisodeKey,
}

pub struct ImprovementEpisode {
    pub key: ImprovementEpisodeKey,
    pub season_number: Option<String>,
    pub episode_number: Option<String>,
    pub episode_name: Option<String>,
    pub reasons: Vec<ImprovementReason>,
    pub medium_present: Option<bool>,
}

#[derive(Default, Debug, Eq, PartialEq)]
pub struct ImprovementTotal {
    pub count: i64,
    pub truncated: bool,
}

/// The formats one library accepts, as comma-separated canonical codes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AcceptedFormats {
    pub containers: String,
    pub video_codecs: String,
    pub audio_codecs: String,
}

pub struct ImprovementQuery<'a> {
    pub library_ids: &'a [String],
    pub filter: &'a Filter,
    pub medium_profiles: &'a [(String, ProfileSlot)],
    /// The libraries whose rules differ from the built-in lists. A tag that
    /// records a list of its own ignores them.
    pub accepted_formats: &'a [(String, AcceptedFormats)],
    pub reason: Option<ImprovementReason>,
}

pub struct DetailQuery<'a, K> {
    pub library_id: &'a str,
    pub title_id: &'a str,
    pub filter: &'a Filter,
    pub window: &'a Window<K>,
}

#[derive(Serialize, Deserialize)]
struct Cursor<K> {
    scope: String,
    day: NaiveDate,
    key: K,
}

pub struct Window<K> {
    scope: String,
    pub day: NaiveDate,
    pub after: Option<K>,
    pub limit: i64,
}

fn serialization_error(error: serde_json::Error) -> AppError {
    AppError::Repository(error.to_string())
}

impl<K: Serialize + for<'de> Deserialize<'de>> Window<K> {
    /// Build a page window bound to the normalized query scope.
    pub fn new(scope: impl Serialize, paging: Paging) -> AppResult<Self> {
        let encoded_scope = serde_json::to_vec(&scope).map_err(serialization_error)?;
        let scope = blake3::hash(&encoded_scope).to_hex().to_string();
        let today = Utc::now().date_naive();
        let mut window = Self {
            scope,
            day: today,
            after: None,
            limit: i64::from(paging.first.unwrap_or(50).clamp(1, 100)) + 1,
        };
        if let Some(after) = paging.after {
            let invalid = || {
                AppError::validation_refused(
                    refusal::CURSOR_INVALID,
                    "Invalid missing inventory cursor",
                )
            };
            if after.len() > 32_768 {
                return Err(invalid());
            }
            let bytes = URL_SAFE_NO_PAD.decode(after).map_err(|_| invalid())?;
            let cursor: Cursor<K> = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
            if cursor.scope != window.scope || cursor.day > today {
                return Err(invalid());
            }
            window.day = cursor.day;
            window.after = Some(cursor.key);
        }
        Ok(window)
    }

    fn page<T>(self, mut items: Vec<T>, key: impl Fn(&T) -> K) -> AppResult<Page<T>> {
        let has_next_page = items.len() as i64 == self.limit;
        if has_next_page {
            items.pop();
        }
        let end_cursor = if let Some(item) = items.last() {
            let bytes = serde_json::to_vec(&Cursor {
                scope: self.scope,
                day: self.day,
                key: key(item),
            })
            .map_err(serialization_error)?;
            Some(URL_SAFE_NO_PAD.encode(bytes))
        } else {
            None
        };
        Ok(Page {
            items,
            end_cursor,
            has_next_page,
        })
    }
}

pub fn scope_not_found() -> AppError {
    AppError::not_found_reason(
        refusal::SCOPE_NOT_FOUND,
        "Missing inventory scope not found",
    )
}

fn library_access_denied() -> AppError {
    AppError::unauthorized_reason(
        LIBRARY_ACCESS_DENIED,
        "You do not have access to this library".to_string(),
    )
}

impl Filter {
    fn normalize(&mut self, disabled: &[MediaFacet]) {
        if self.facets.is_empty() {
            self.facets = vec![MediaFacet::Movie, MediaFacet::Series, MediaFacet::Anime];
        }
        self.facets.retain(|facet| !disabled.contains(facet));
        self.facets.sort_unstable_by_key(MediaFacet::as_str);
        self.facets.dedup();
        self.library_ids.sort_unstable();
        self.library_ids.dedup();
    }
}

impl AppUseCase {
    async fn improvement_profiles(
        &self,
        library_ids: &[String],
        needed: bool,
    ) -> AppResult<Vec<(String, ProfileSlot)>> {
        if !needed || library_ids.is_empty() {
            return Ok(Vec::new());
        }
        self.services
            .config
            .settings
            .list_setting_json_explicit_for_scope_ids(
                SETTINGS_SCOPE_SYSTEM,
                MEDIUM_PROFILE_KEY,
                library_ids,
            )
            .await?
            .into_iter()
            .map(|(id, value)| {
                serde_json::from_str(&value)
                    .map(|slot| (id, slot))
                    .map_err(serialization_error)
            })
            .collect()
    }

    /// What the libraries among `library_ids` accept, where their rules differ
    /// from the built-in lists. Read only for the reasons that compare formats.
    async fn improvement_formats(
        &self,
        mut libraries: Vec<Library>,
        library_ids: &[String],
        filter: &Filter,
        reason: Option<ImprovementReason>,
        reasons: bool,
    ) -> AppResult<Vec<(String, AcceptedFormats)>> {
        let compares = reasons
            || matches!(
                reason,
                None | Some(
                    ImprovementReason::LegacyContainer
                        | ImprovementReason::UnsupportedVideoCodec
                        | ImprovementReason::UnsupportedAudioCodec
                )
            );
        if !compares || filter.facets.is_empty() || library_ids.is_empty() {
            return Ok(Vec::new());
        }
        let wanted: HashSet<&str> = library_ids.iter().map(String::as_str).collect();
        libraries.retain(|library| wanted.contains(library.id.as_str()));
        let built_in = AcceptedFormats {
            containers: DEFAULT_CONTAINER_ALLOWLIST.to_owned(),
            video_codecs: DEFAULT_VIDEO_CODEC_ALLOWLIST.to_owned(),
            audio_codecs: DEFAULT_AUDIO_CODEC_ALLOWLIST.to_owned(),
        };
        Ok(self
            .accepted_formats(libraries)
            .await?
            .into_iter()
            .map(|(id, rules)| {
                let accepted = AcceptedFormats {
                    containers: rules.containers.value.join(","),
                    video_codecs: rules.video_codecs.value.join(","),
                    audio_codecs: rules.audio_codecs.value.join(","),
                };
                (id, accepted)
            })
            .filter(|(_, accepted)| *accepted != built_in)
            .collect())
    }

    pub async fn missing_library_improvements(
        &self,
        actor: &User,
        mut filter: Filter,
        reason: Option<ImprovementReason>,
        paging: Paging,
        reasons: bool,
    ) -> AppResult<Page<ImprovementTitle>> {
        let allowed = self.missing_inventory_libraries(actor).await?;
        filter.normalize(&self.disabled_facets().await?);
        let library_ids = permitted_library_ids(&allowed, &filter);
        let window = Window::new(
            ("library-improvement-titles", &filter, &library_ids, reason),
            paging,
        )?;
        let medium_profiles = self
            .improvement_profiles(
                &library_ids,
                !filter.facets.is_empty()
                    && (reasons || matches!(reason, None | Some(ImprovementReason::MissingMedium))),
            )
            .await?;
        let accepted_formats = self
            .improvement_formats(allowed, &library_ids, &filter, reason, reasons)
            .await?;
        let items = self
            .services
            .catalog
            .libraries
            .missing_inventory_improvements(
                &ImprovementQuery {
                    library_ids: &library_ids,
                    filter: &filter,
                    medium_profiles: &medium_profiles,
                    accepted_formats: &accepted_formats,
                    reason,
                },
                &window,
                reasons,
            )
            .await?;
        window.page(items, |item| item.key.clone())
    }

    pub async fn missing_library_improvement_total(
        &self,
        actor: &User,
        mut filter: Filter,
        reason: Option<ImprovementReason>,
    ) -> AppResult<ImprovementTotal> {
        let allowed = self.missing_inventory_libraries(actor).await?;
        filter.normalize(&self.disabled_facets().await?);
        let library_ids = permitted_library_ids(&allowed, &filter);
        let medium_profiles = self
            .improvement_profiles(
                &library_ids,
                !filter.facets.is_empty()
                    && matches!(reason, None | Some(ImprovementReason::MissingMedium)),
            )
            .await?;
        let accepted_formats = self
            .improvement_formats(allowed, &library_ids, &filter, reason, false)
            .await?;
        self.services
            .catalog
            .libraries
            .missing_inventory_improvement_total(&ImprovementQuery {
                library_ids: &library_ids,
                filter: &filter,
                medium_profiles: &medium_profiles,
                accepted_formats: &accepted_formats,
                reason,
            })
            .await
    }

    pub async fn missing_library_improvement_episodes(
        &self,
        actor: &User,
        title_id: &str,
        mut filter: Filter,
        reason: Option<ImprovementReason>,
        paging: Paging,
        (reasons, medium_present): (bool, bool),
    ) -> AppResult<Page<ImprovementEpisode>> {
        let library = self.missing_inventory_library(actor, title_id).await?;
        let library_ids = [library.id.clone()];
        filter.normalize(&self.disabled_facets().await?);
        let window = Window::new(
            (
                "library-improvement-episodes",
                title_id,
                &library_ids,
                &filter,
                reason,
            ),
            paging,
        )?;
        let medium_profiles = self
            .improvement_profiles(
                &library_ids,
                !filter.facets.is_empty()
                    && (reasons
                        || medium_present
                        || matches!(reason, None | Some(ImprovementReason::MissingMedium))),
            )
            .await?;
        let accepted_formats = self
            .improvement_formats(vec![library], &library_ids, &filter, reason, reasons)
            .await?;
        let items = self
            .services
            .catalog
            .libraries
            .missing_inventory_improvement_episodes(
                &ImprovementQuery {
                    library_ids: &library_ids,
                    filter: &filter,
                    medium_profiles: &medium_profiles,
                    accepted_formats: &accepted_formats,
                    reason,
                },
                title_id,
                &window,
                reasons,
                medium_present,
            )
            .await?;
        window.page(items, |item| item.key.clone())
    }

    pub async fn missing_library_medium_profile(
        &self,
        actor: &User,
        library_id: &str,
    ) -> AppResult<Option<ProfileSlot>> {
        let slots = self.list_library_profile_slots(actor, library_id).await?;
        let value = self
            .services
            .config
            .settings
            .get_setting_json_explicit(
                SETTINGS_SCOPE_SYSTEM,
                MEDIUM_PROFILE_KEY,
                Some(library_id.to_string()),
            )
            .await?;
        value
            .map(|json| serde_json::from_str::<ProfileSlot>(&json))
            .transpose()
            .map(|key| key.filter(|key| slots.iter().any(|slot| &slot.profile_slot == key)))
            .map_err(serialization_error)
    }

    pub async fn set_missing_library_medium_profile(
        &self,
        actor: &User,
        library_id: &str,
        profile_slot: Option<&str>,
    ) -> AppResult<bool> {
        let library = self.profile_slot_library(library_id).await?;
        self.require_library_management_permission(actor, library_id)
            .await?;
        self.ensure_facet_enabled(&library.facet, "select a medium quality profile")
            .await?;
        if let Some(key) = profile_slot {
            let slots = self
                .services
                .library
                .quality_profile_slots
                .list_library_profile_slots(library_id)
                .await?;
            let slot = slots
                .iter()
                .find(|slot| slot.profile_slot.as_str() == key)
                .ok_or_else(|| {
                    AppError::validation_refused(
                        crate::error_reasons::profile_slots::UNKNOWN_KEY,
                        "The library does not add a quality profile under that key.",
                    )
                })?;
            self.upsert_scoped_system_setting_json(
                MEDIUM_PROFILE_KEY,
                library_id,
                &slot.profile_slot,
                Some(actor.id.clone()),
            )
            .await?;
        } else {
            self.delete_scoped_system_setting(MEDIUM_PROFILE_KEY, library_id)
                .await?;
        }
        Ok(true)
    }

    pub async fn missing_library_titles(
        &self,
        actor: &User,
        mut filter: Filter,
        paging: Paging,
        selection: TitleSelection,
    ) -> AppResult<TitlePage> {
        let allowed = self.missing_inventory_libraries(actor).await?;
        let disabled = self.disabled_facets().await?;
        filter.normalize(&disabled);
        let library_ids = permitted_library_ids(&allowed, &filter);
        let window = Window::new(
            ("missing-inventory-v3-titles", &filter, &library_ids),
            paging,
        )?;
        let libraries = if selection.libraries {
            allowed
                .into_iter()
                .filter(|library| !disabled.contains(&library.facet))
                .map(|library| MissingLibrary {
                    id: library.id,
                    name: library.name,
                    facet: library.facet,
                })
                .collect()
        } else {
            Vec::new()
        };
        let offers = selection.offers;
        let (items, totals) = if selection.page || selection.totals {
            self.services
                .catalog
                .libraries
                .missing_inventory_titles(&TitleQuery {
                    library_ids: &library_ids,
                    filter: &filter,
                    window: &window,
                    selection,
                })
                .await?
        } else {
            (Vec::new(), None)
        };
        let mut page = window.page(items, |item| item.key.clone())?;
        if offers {
            let movies: Vec<_> = page
                .items
                .iter()
                .filter(|item| item.facet == MediaFacet::Movie)
                .map(|item| OfferItem::movie(&item.key.id))
                .collect();
            let mut best = self.best_missing_offers(&movies).await?;
            for item in &mut page.items {
                item.offer = best.remove(&OfferItem::movie(&item.key.id).scope_key);
            }
        }
        Ok(TitlePage {
            page,
            totals,
            libraries,
        })
    }

    pub async fn set_missing_inventory_priority(
        &self,
        actor: &User,
        mut targets: Vec<PriorityTarget>,
        high: bool,
    ) -> AppResult<i32> {
        if !(1..=MAX_PRIORITY_TARGETS).contains(&targets.len()) {
            return Err(AppError::validation_refused(
                refusal::PRIORITY_BATCH_SIZE,
                "Supply between 1 and 100 missing inventory priority targets",
            ));
        }
        targets.sort_unstable();
        targets.dedup();
        let context = self.library_permission_context(actor, None).await?;
        let libraries: Vec<_> = context
            .libraries_with_any(&[LibraryPermission::ManageTitles])
            .map(|library| library.id.clone())
            .collect();
        if libraries.is_empty() {
            return Err(library_access_denied());
        }
        self.services
            .catalog
            .libraries
            .set_missing_inventory_priority(&libraries, targets, high, &actor.id)
            .await
            .map(|count| count as i32)
    }

    pub async fn set_missing_movie_file_review(
        &self,
        actor: &User,
        title_id: &str,
        file_id: &str,
        reason: Option<MovieFileReviewReason>,
    ) -> AppResult<bool> {
        let library_id = self
            .services
            .catalog
            .libraries
            .title_library_id(title_id)
            .await?
            .ok_or_else(scope_not_found)?;
        self.require_library_permission(actor, &library_id, LibraryPermission::ManageTitles)
            .await?;
        self.services
            .catalog
            .libraries
            .set_missing_movie_file_review(&library_id, title_id, file_id, reason, actor)
            .await
    }

    pub async fn missing_library_movie_file_reviews(
        &self,
        actor: &User,
        title_id: &str,
        paging: Paging,
    ) -> AppResult<Page<MovieFileReview>> {
        let library_id = self.missing_inventory_library(actor, title_id).await?.id;
        let window = Window::new(
            (
                "missing-inventory-movie-file-reviews",
                &library_id,
                title_id,
            ),
            paging,
        )?;
        let items = self
            .services
            .catalog
            .libraries
            .missing_inventory_movie_file_reviews(&library_id, title_id, &window)
            .await?
            .ok_or_else(scope_not_found)?;
        window.page(items, |item| item.key.clone())
    }

    pub async fn missing_inventory_export(
        &self,
        actor: &User,
        mut filter: Filter,
        format: ExportFormat,
    ) -> AppResult<Box<dyn ExportReader>> {
        let allowed = self.missing_inventory_libraries(actor).await?;
        filter.normalize(&self.disabled_facets().await?);
        let library_ids = permitted_library_ids(&allowed, &filter);
        self.services
            .catalog
            .libraries
            .missing_inventory_export(library_ids, filter, format)
            .await
    }

    /// The last complete list of offers, for anyone who may read missing items.
    pub async fn missing_offer_index(&self, actor: &User) -> AppResult<Option<OfferIndex>> {
        self.missing_inventory_libraries(actor).await?;
        match &self.services.missing_offers {
            Some(offers) => offers.index().await,
            None => Ok(None),
        }
    }

    async fn best_missing_offers(
        &self,
        items: &[OfferItem],
    ) -> AppResult<HashMap<String, MissingOffer>> {
        match &self.services.missing_offers {
            Some(offers) => offers.best(items, self.runtime.environment.now()).await,
            None => Ok(HashMap::new()),
        }
    }

    async fn missing_inventory_libraries(&self, actor: &User) -> AppResult<Vec<Library>> {
        let authorization = self.authorization_for_actor(actor).await?;
        let allowed: Vec<_> = self
            .services
            .catalog
            .libraries
            .list(None)
            .await?
            .into_iter()
            .filter(|library| privileged_library_access(&authorization, &library.id))
            .collect();
        if allowed.is_empty() {
            return Err(library_access_denied());
        }
        Ok(allowed)
    }

    async fn missing_inventory_library(&self, actor: &User, title_id: &str) -> AppResult<Library> {
        let allowed = self.missing_inventory_libraries(actor).await?;
        let id = self
            .services
            .catalog
            .libraries
            .title_library_id(title_id)
            .await?;
        allowed
            .into_iter()
            .find(|library| Some(&library.id) == id.as_ref())
            .ok_or_else(scope_not_found)
    }

    pub async fn missing_library_seasons(
        &self,
        actor: &User,
        title_id: &str,
        mut filter: Filter,
        paging: Paging,
    ) -> AppResult<Page<MissingSeason>> {
        let library_id = self.missing_inventory_library(actor, title_id).await?.id;
        filter.normalize(&self.disabled_facets().await?);
        let window = Window::new(
            (
                "missing-inventory-v2-seasons",
                &library_id,
                title_id,
                &filter,
            ),
            paging,
        )?;
        let query = DetailQuery {
            library_id: &library_id,
            title_id,
            filter: &filter,
            window: &window,
        };
        let items = self
            .services
            .catalog
            .libraries
            .missing_inventory_seasons(&query)
            .await?;
        window.page(items, |item| item.key.clone())
    }

    pub async fn missing_library_episodes(
        &self,
        actor: &User,
        title_id: &str,
        collection_id: &str,
        facets: Vec<MediaFacet>,
        paging: Paging,
        offers: bool,
    ) -> AppResult<Page<MissingEpisode>> {
        let library_id = self.missing_inventory_library(actor, title_id).await?.id;
        let mut filter = Filter {
            facets,
            ..Filter::default()
        };
        filter.normalize(&self.disabled_facets().await?);
        let window = Window::new(
            (
                "missing-inventory-v3-episodes",
                &library_id,
                title_id,
                collection_id,
                &filter,
            ),
            paging,
        )?;
        let query = DetailQuery {
            library_id: &library_id,
            title_id,
            filter: &filter,
            window: &window,
        };
        let items = self
            .services
            .catalog
            .libraries
            .missing_inventory_episodes(&query, collection_id)
            .await?
            .ok_or_else(scope_not_found)?;
        let mut page = window.page(items, |item| item.key.clone())?;
        if offers {
            let episodes: Vec<_> = page
                .items
                .iter()
                .map(|item| OfferItem::episode(title_id, &item.key.id))
                .collect();
            let mut best = self.best_missing_offers(&episodes).await?;
            for (item, episode) in page.items.iter_mut().zip(episodes) {
                item.offer = best.remove(&episode.scope_key);
            }
        }
        Ok(page)
    }
}

fn permitted_library_ids(allowed: &[Library], filter: &Filter) -> Vec<String> {
    let requested: HashSet<&str> = filter.library_ids.iter().map(String::as_str).collect();
    let mut ids: Vec<String> = allowed
        .iter()
        .filter(|library| requested.is_empty() || requested.contains(library.id.as_str()))
        .map(|library| library.id.clone())
        .collect();
    ids.sort_unstable();
    ids
}
