use chrono::{DateTime, Utc};

use async_graphql::{Context, Enum, ID, InputObject, Object, Result as GqlResult, SimpleObject};
use scryer_application::missing_inventory::{
    Counts, Filter, Gap, ImprovementEpisode, ImprovementReason, ImprovementTitle, MissingEpisode,
    MissingLibrary, MissingSeason, MissingTitle, MovieFileReview, Page, Paging, TitleSelection,
    Totals,
};
use scryer_application::missing_offers::{
    Language, MissingOffer, OfferDoubt, OfferIndex, OfferSourceKind, ProducerState,
};
use scryer_domain::CollectionType;
use scryer_interface_core::missing_inventory::{
    MissingInventoryPriority, MissingMovieFileReviewReason,
};
use scryer_interface_core::{actor_from_ctx, app_from_ctx, to_gql_error};
use scryer_interface_media::types::{CollectionTypeValue, EpisodeTypeValue, Long, MediaFacetValue};

/// Which gaps to keep in the inventory.
#[derive(Clone, Copy, Eq, PartialEq, Default, Enum)]
enum MissingLibraryGap {
    /// Include absent movies and any collection with missing episodes.
    #[default]
    AnyGap,
    /// Include seasons whose eligible episodes are all missing.
    WholeSeasonMissing,
    /// Include collections with exactly one missing episode.
    ExactlyOneEpisodeMissing,
}

/// Filters for the missing library inventory.
#[derive(Default, InputObject)]
struct MissingLibraryFilter {
    /// Media facets to include. Empty or omitted includes all enabled facets.
    facets: Option<Vec<MediaFacetValue>>,
    /// Library IDs to intersect with permitted libraries. Empty includes all permitted libraries.
    library_ids: Option<Vec<ID>>,
    /// Gap to include.
    #[graphql(default)]
    gap: MissingLibraryGap,
}

impl From<MissingLibraryFilter> for Filter {
    fn from(filter: MissingLibraryFilter) -> Self {
        Self {
            facets: filter
                .facets
                .unwrap_or_default()
                .into_iter()
                .map(MediaFacetValue::into_domain)
                .collect(),
            library_ids: filter
                .library_ids
                .unwrap_or_default()
                .into_iter()
                .map(|id| id.0)
                .collect(),
            gap: match filter.gap {
                MissingLibraryGap::AnyGap => Gap::AnyGap,
                MissingLibraryGap::WholeSeasonMissing => Gap::WholeSeasonMissing,
                MissingLibraryGap::ExactlyOneEpisodeMissing => Gap::ExactlyOneEpisodeMissing,
            },
        }
    }
}

/// Where a missing inventory page ends.
#[derive(SimpleObject)]
struct MissingLibraryPageInfo {
    /// Cursor of the last item, or null on an empty page.
    end_cursor: Option<String>,
    /// Whether another page is available.
    has_next_page: bool,
}

/// Gaps found in one title.
#[derive(SimpleObject)]
struct MissingLibraryCounts {
    /// Movies without a live copy that counts toward presence.
    movies: i64,
    /// Aired episodes without a live file.
    episodes: i64,
    /// Seasons whose aired episodes are all missing.
    whole_seasons: i64,
}

impl From<Counts> for MissingLibraryCounts {
    fn from(counts: Counts) -> Self {
        Self {
            movies: counts.movies,
            episodes: counts.episodes,
            whole_seasons: counts.whole_seasons,
        }
    }
}

/// Gaps found across every matching title.
#[derive(SimpleObject)]
struct MissingLibraryTotals {
    /// Titles with at least one matching gap.
    titles: i64,
    /// Movies without a live copy that counts toward presence.
    movies: i64,
    /// Aired episodes without a live file.
    episodes: i64,
    /// Seasons whose aired episodes are all missing.
    whole_seasons: i64,
}

impl From<Totals> for MissingLibraryTotals {
    fn from(totals: Totals) -> Self {
        Self {
            titles: totals.titles,
            movies: totals.counts.movies,
            episodes: totals.counts.episodes,
            whole_seasons: totals.counts.whole_seasons,
        }
    }
}

/// Kind of source an external program can fetch from.
#[derive(Clone, Copy, Eq, PartialEq, Enum)]
#[graphql(remote = "OfferSourceKind")]
enum MissingOfferSourceKind {
    /// A shared drive.
    Drive,
    /// A playlist account.
    Playlist,
    /// A private indexer, or one of unknown privacy.
    Indexer,
    /// Telegram channels and groups.
    Telegram,
    /// A download service.
    DownloadService,
    /// Anything else an external program fetches from.
    Program,
    /// A public indexer.
    PublicIndexer,
}

/// Why an offer may not be the item it is listed for.
#[derive(Clone, Copy, Eq, PartialEq, Enum)]
#[graphql(remote = "OfferDoubt")]
enum MissingOfferDoubt {
    /// The source may number the episodes in another way.
    Numbering,
    /// Only the name points to the title.
    Identity,
    /// The running time does not match.
    Duration,
    /// The program is not certain for another reason.
    Other,
}

/// Language of an offer, relative to the operator's own.
#[derive(Clone, Copy, Eq, PartialEq, Enum)]
#[graphql(remote = "Language")]
enum MissingOfferLanguage {
    /// Original and translated audio.
    Dual,
    /// Translated audio only.
    Dubbed,
    /// Original audio with translated subtitles.
    Subtitled,
    /// Neither translated audio nor translated subtitles.
    Original,
}

/// What the external program is doing with an item.
#[derive(Clone, Copy, Eq, PartialEq, Enum)]
#[graphql(remote = "ProducerState")]
enum MissingOfferState {
    /// Nothing yet.
    None,
    /// The item waits in the program's own queue.
    Queued,
    /// The program sent the file, and the library has not read it yet.
    Delivered,
}

/// The best source of a missing item, as external programs listed it.
#[derive(SimpleObject)]
struct MissingLibraryOffer {
    /// Name of the source.
    source_name: String,
    /// Kind of the source.
    source_kind: MissingOfferSourceKind,
    /// Why this may be another item. Null when the program is certain.
    doubt: Option<MissingOfferDoubt>,
    /// What the program is doing with the item, through this source or another.
    state: MissingOfferState,
    /// Height of the picture in pixels, when known.
    height: Option<u32>,
    /// Overall bitrate in kilobits per second, when known.
    bitrate_kbps: Option<u32>,
    /// Video codec as the program names it, when known.
    video_codec: Option<String>,
    /// File container as the program names it, when known.
    container: Option<String>,
    /// Audio and subtitle language, when known.
    language: Option<MissingOfferLanguage>,
    /// Size in bytes, when the source tells it.
    size_bytes: Option<Long>,
    /// File name at the source, without its folder.
    file_name: String,
}

impl From<MissingOffer> for MissingLibraryOffer {
    fn from(offer: MissingOffer) -> Self {
        let details = offer.details;
        Self {
            source_name: offer.source.name,
            source_kind: offer.source.kind.into(),
            doubt: details.doubt.map(Into::into),
            state: offer.item_state.into(),
            height: details.height,
            bitrate_kbps: details.bitrate_kbps,
            video_codec: details.video_codec,
            container: details.container,
            language: details.language.map(Into::into),
            size_bytes: details
                .size_bytes
                .and_then(|size| i64::try_from(size).ok())
                .map(Long::from),
            file_name: details.file_name,
        }
    }
}

/// The last complete list of offers external programs sent.
#[derive(SimpleObject)]
struct MissingOfferIndex {
    /// When the program built the list.
    built_at: DateTime<Utc>,
    /// When the list was last received.
    received_at: DateTime<Utc>,
    /// Offers listed for items of the catalog.
    offers: i64,
    /// Offers left out because their item is not in the catalog.
    unmatched: i64,
}

impl From<OfferIndex> for MissingOfferIndex {
    fn from(index: OfferIndex) -> Self {
        Self {
            built_at: index.built_at,
            received_at: index.received_at,
            offers: index.accepted,
            unmatched: index.unmatched,
        }
    }
}

/// A catalog title with something missing.
#[derive(SimpleObject)]
struct MissingLibraryTitle {
    /// Title ID.
    id: ID,
    /// Library that holds the title.
    library_id: ID,
    /// Title name.
    name: String,
    /// Release year, when known.
    year: Option<i32>,
    /// Media facet of the title.
    facet: MediaFacetValue,
    /// High for a prioritized movie or when a matching missing episode is prioritized.
    priority: MissingInventoryPriority,
    /// Gaps in this title that match the inventory filter.
    counts: MissingLibraryCounts,
    /// Best source of a missing movie. Null for series and when no usable source has it.
    offer: Option<MissingLibraryOffer>,
}

impl From<MissingTitle> for MissingLibraryTitle {
    fn from(item: MissingTitle) -> Self {
        Self {
            id: item.key.id.into(),
            library_id: item.key.library_id.into(),
            name: item.name,
            year: item.key.year,
            facet: MediaFacetValue::from_domain(item.facet),
            priority: MissingInventoryPriority::from_high(item.key.high_priority),
            counts: item.counts.into(),
            offer: item.offer.map(Into::into),
        }
    }
}

/// A season or other episode collection with missing episodes.
#[derive(SimpleObject)]
struct MissingLibrarySeason {
    /// Collection ID.
    id: ID,
    /// Kind of episode collection.
    collection_type: CollectionTypeValue,
    /// Season or collection number as cataloged.
    number: String,
    /// Collection label, when it has one.
    label: Option<String>,
    /// Aired episodes in the collection.
    eligible_episodes: i64,
    /// Aired episodes without a live file.
    missing_episodes: i64,
    /// Whether every aired episode of a season is missing. Always false for other collections.
    whole_season_missing: bool,
}

impl From<MissingSeason> for MissingLibrarySeason {
    fn from(item: MissingSeason) -> Self {
        Self {
            id: item.key.id.into(),
            collection_type: item.collection_type.into(),
            number: item.number,
            label: item.label,
            eligible_episodes: item.eligible_episodes,
            missing_episodes: item.missing_episodes,
            whole_season_missing: item.collection_type == CollectionType::Season
                && item.eligible_episodes == item.missing_episodes,
        }
    }
}

/// An aired episode without a live file.
#[derive(SimpleObject)]
struct MissingLibraryEpisode {
    /// Episode ID.
    id: ID,
    /// Episode number within its season.
    number: Option<String>,
    /// Absolute episode number, when known.
    absolute_number: Option<String>,
    /// Episode label, when it has one.
    label: Option<String>,
    /// Episode name, when known.
    name: Option<String>,
    /// Kind of episode.
    episode_type: EpisodeTypeValue,
    /// Editorial priority of this episode.
    priority: MissingInventoryPriority,
    /// Best source of the episode. Null when no usable source has it.
    offer: Option<MissingLibraryOffer>,
}

impl From<MissingEpisode> for MissingLibraryEpisode {
    fn from(item: MissingEpisode) -> Self {
        Self {
            id: item.key.id.into(),
            priority: MissingInventoryPriority::from_high(item.key.high_priority),
            number: item.number,
            absolute_number: item.absolute_number,
            label: item.label,
            name: item.name,
            episode_type: item.episode_type.into(),
            offer: item.offer.map(Into::into),
        }
    }
}

/// A library the caller may include in the inventory.
#[derive(SimpleObject)]
struct MissingLibraryOption {
    /// Library ID.
    id: ID,
    /// Library name.
    name: String,
    /// Media facet of the library.
    facet: MediaFacetValue,
}

impl From<MissingLibrary> for MissingLibraryOption {
    fn from(library: MissingLibrary) -> Self {
        Self {
            id: library.id.into(),
            name: library.name,
            facet: MediaFacetValue::from_domain(library.facet),
        }
    }
}

/// One page of titles with gaps.
#[derive(SimpleObject)]
struct MissingLibraryTitlePage {
    /// High-priority titles first, in catalog order within each priority.
    items: Vec<MissingLibraryTitle>,
    /// Where this page ends.
    page_info: MissingLibraryPageInfo,
    /// Counts across every matching title, independent of the page.
    totals: Option<MissingLibraryTotals>,
    /// Libraries the caller may include, independent of the inventory filter.
    libraries: Vec<MissingLibraryOption>,
}

/// One page of collections with gaps.
#[derive(SimpleObject)]
struct MissingLibrarySeasonPage {
    /// Collections in catalog order.
    items: Vec<MissingLibrarySeason>,
    /// Where this page ends.
    page_info: MissingLibraryPageInfo,
}

/// One page of missing episodes.
#[derive(SimpleObject)]
struct MissingLibraryEpisodePage {
    /// High-priority episodes first, in catalog order within each priority.
    items: Vec<MissingLibraryEpisode>,
    /// Where this page ends.
    page_info: MissingLibraryPageInfo,
}

/// An editorial decision recorded for a movie copy.
#[derive(SimpleObject)]
struct MissingMovieFileReview {
    /// Canonical file ID, retained after the file leaves the catalog.
    file_id: ID,
    /// Decision recorded for this copy.
    reason: MissingMovieFileReviewReason,
    /// Whether this live copy is a priority for replacement.
    replacement_priority: bool,
}

impl From<MovieFileReview> for MissingMovieFileReview {
    fn from(review: MovieFileReview) -> Self {
        Self {
            file_id: review.key.file_id.into(),
            reason: review.reason.into(),
            replacement_priority: review.replacement_priority,
        }
    }
}

/// One page of current decisions recorded for a movie.
#[derive(SimpleObject)]
struct MissingMovieFileReviewPage {
    /// Decisions from most recent to oldest.
    items: Vec<MissingMovieFileReview>,
    /// Where this page ends.
    page_info: MissingLibraryPageInfo,
}

fn payload<T, U: From<T>>(page: Page<T>) -> (Vec<U>, MissingLibraryPageInfo) {
    (
        page.items.into_iter().map(Into::into).collect(),
        MissingLibraryPageInfo {
            end_cursor: page.end_cursor,
            has_next_page: page.has_next_page,
        },
    )
}

/// Why an existing title or episode has a version to improve.
/// For container and codec reasons, a replacement must have none of the three
/// file tags for unsupported containers, video codecs or audio codecs.
#[derive(Clone, Copy, Eq, PartialEq, Enum)]
enum MissingLibraryImprovementReason {
    /// An ordinary live copy has the low-quality tag.
    LowQuality,
    /// An ordinary tagged copy lacks an allowed container alternative of equal or greater height.
    LegacyContainer,
    /// No analyzed alternative of equal or greater height has an allowed video codec and container.
    UnsupportedVideoCodec,
    /// No analyzed alternative of equal or greater height has an allowed audio codec and container.
    UnsupportedAudioCodec,
    /// The chosen medium profile lacks a valid copy, or the file tag applies.
    MissingMedium,
    /// The operator confirmed a live movie copy is cut.
    CutConfirmed,
}

impl From<MissingLibraryImprovementReason> for ImprovementReason {
    fn from(reason: MissingLibraryImprovementReason) -> Self {
        match reason {
            MissingLibraryImprovementReason::LowQuality => Self::LowQuality,
            MissingLibraryImprovementReason::LegacyContainer => Self::LegacyContainer,
            MissingLibraryImprovementReason::UnsupportedVideoCodec => Self::UnsupportedVideoCodec,
            MissingLibraryImprovementReason::UnsupportedAudioCodec => Self::UnsupportedAudioCodec,
            MissingLibraryImprovementReason::MissingMedium => Self::MissingMedium,
            MissingLibraryImprovementReason::CutConfirmed => Self::CutConfirmed,
        }
    }
}

impl From<ImprovementReason> for MissingLibraryImprovementReason {
    fn from(reason: ImprovementReason) -> Self {
        match reason {
            ImprovementReason::LowQuality => Self::LowQuality,
            ImprovementReason::LegacyContainer => Self::LegacyContainer,
            ImprovementReason::UnsupportedVideoCodec => Self::UnsupportedVideoCodec,
            ImprovementReason::UnsupportedAudioCodec => Self::UnsupportedAudioCodec,
            ImprovementReason::MissingMedium => Self::MissingMedium,
            ImprovementReason::CutConfirmed => Self::CutConfirmed,
        }
    }
}

/// A reason to improve a title and its affected episode count.
#[derive(SimpleObject)]
struct MissingLibraryImprovementCount {
    /// Reason present in the title.
    reason: MissingLibraryImprovementReason,
    /// Number of affected episodes. Null for movies.
    count: Option<i64>,
}

/// A catalog title with versions to improve.
#[derive(SimpleObject)]
struct MissingLibraryImprovement {
    /// Title ID.
    id: ID,
    /// Library that holds the title.
    library_id: ID,
    /// Title name.
    name: String,
    /// Title release year, when known.
    year: Option<i32>,
    /// Media facet of the title.
    facet: MediaFacetValue,
    /// Every reason present in the title, including reasons outside the active filter.
    reasons: Vec<MissingLibraryImprovementCount>,
}

impl From<ImprovementTitle> for MissingLibraryImprovement {
    fn from(item: ImprovementTitle) -> Self {
        let movie = item.facet == scryer_domain::MediaFacet::Movie;
        Self {
            id: item.key.id.into(),
            library_id: item.key.library_id.into(),
            name: item.name,
            year: item.key.year,
            facet: MediaFacetValue::from_domain(item.facet),
            reasons: item
                .reasons
                .into_iter()
                .map(|(reason, count)| MissingLibraryImprovementCount {
                    reason: reason.into(),
                    count: (!movie).then_some(count),
                })
                .collect(),
        }
    }
}

/// A page of titles with versions to improve.
#[derive(SimpleObject)]
struct MissingLibraryImprovementPage {
    /// Titles in library and catalog order.
    items: Vec<MissingLibraryImprovement>,
    /// Where this page ends.
    page_info: MissingLibraryPageInfo,
}

/// An episode with versions to improve.
#[derive(SimpleObject)]
struct MissingLibraryImprovementEpisode {
    /// Episode ID.
    id: ID,
    /// Season number, when known.
    season_number: Option<String>,
    /// Episode number, when known.
    episode_number: Option<String>,
    /// Episode name or catalog label, when known.
    episode_name: Option<String>,
    /// Every applicable reason, including reasons outside the active filter.
    reasons: Vec<MissingLibraryImprovementReason>,
    /// Whether the chosen medium profile has a valid copy. Null when no medium profile applies.
    medium_present: Option<bool>,
}

impl From<ImprovementEpisode> for MissingLibraryImprovementEpisode {
    fn from(item: ImprovementEpisode) -> Self {
        Self {
            id: item.key.episode.id.into(),
            season_number: item.season_number,
            episode_number: item.episode_number,
            episode_name: item.episode_name,
            reasons: item.reasons.into_iter().map(Into::into).collect(),
            medium_present: item.medium_present,
        }
    }
}

/// A page of episodes with versions to improve.
#[derive(SimpleObject)]
struct MissingLibraryImprovementEpisodePage {
    /// Episodes ordered by numeric season, numeric episode number, then ID. Missing or nonnumeric numbers sort last at each level.
    items: Vec<MissingLibraryImprovementEpisode>,
    /// Where this page ends.
    page_info: MissingLibraryPageInfo,
}

/// Bounded count of titles with versions to improve.
#[derive(SimpleObject)]
struct MissingLibraryImprovementTotal {
    /// Number of matching titles, up to 1000.
    count: i64,
    /// Whether more titles match than the count reports.
    truncated: bool,
}

fn improvement_filter(
    facets: Option<Vec<MediaFacetValue>>,
    library_ids: Option<Vec<ID>>,
) -> Filter {
    Filter {
        facets: facets
            .unwrap_or_default()
            .into_iter()
            .map(MediaFacetValue::into_domain)
            .collect(),
        library_ids: library_ids
            .unwrap_or_default()
            .into_iter()
            .map(|id| id.0)
            .collect(),
        ..Filter::default()
    }
}

#[derive(Default)]
pub(crate) struct MissingInventoryQueries;

#[Object]
impl MissingInventoryQueries {
    /// List catalog titles with absent movies or aired episodes, high priority first.
    /// Episodes without a collection are excluded.
    async fn missing_library_titles(
        &self,
        ctx: &Context<'_>,
        #[graphql(
            desc = "Which gaps to include. Omitted includes every gap in permitted libraries."
        )]
        filter: Option<MissingLibraryFilter>,
        #[graphql(
            desc = "Page size; defaults to 50 and is clamped to 1 through 100.",
            default_with = "Some(50)"
        )]
        first: Option<i32>,
        #[graphql(desc = "Cursor from the preceding page.")] after: Option<String>,
    ) -> GqlResult<MissingLibraryTitlePage> {
        let app = app_from_ctx(ctx)?;
        let actor = actor_from_ctx(ctx)?;
        let fields = ctx.look_ahead();
        let selected = fields.field("items");
        let result = app
            .missing_library_titles(
                &actor,
                filter.unwrap_or_default().into(),
                Paging { first, after },
                TitleSelection {
                    page: selected.exists() || fields.field("pageInfo").exists(),
                    counts: selected.field("counts").exists(),
                    totals: fields.field("totals").exists(),
                    libraries: fields.field("libraries").exists(),
                    offers: selected.field("offer").exists(),
                },
            )
            .await
            .map_err(to_gql_error)?;
        let (items, page_info) = payload(result.page);
        Ok(MissingLibraryTitlePage {
            items,
            page_info,
            totals: result.totals.map(Into::into),
            libraries: result.libraries.into_iter().map(Into::into).collect(),
        })
    }

    /// List seasons and other episode collections with gaps for an authorized title.
    async fn missing_library_seasons(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "Title to inspect.")] title_id: ID,
        #[graphql(
            desc = "Which gaps to include. Omitted includes every gap in permitted libraries."
        )]
        filter: Option<MissingLibraryFilter>,
        #[graphql(
            desc = "Page size; defaults to 50 and is clamped to 1 through 100.",
            default_with = "Some(50)"
        )]
        first: Option<i32>,
        #[graphql(desc = "Cursor from the preceding page.")] after: Option<String>,
    ) -> GqlResult<MissingLibrarySeasonPage> {
        let page = app_from_ctx(ctx)?
            .missing_library_seasons(
                &actor_from_ctx(ctx)?,
                &title_id.0,
                filter.unwrap_or_default().into(),
                Paging { first, after },
            )
            .await
            .map_err(to_gql_error)?;
        let (items, page_info) = payload(page);
        Ok(MissingLibrarySeasonPage { items, page_info })
    }

    /// List aired episodes without a live file in an authorized title's collection.
    /// Episodes without a collection are excluded.
    async fn missing_library_episodes(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "Title to inspect.")] title_id: ID,
        #[graphql(desc = "Collection to inspect.")] collection_id: ID,
        #[graphql(desc = "Media facets to include. Empty or omitted includes all enabled facets.")]
        facets: Option<Vec<MediaFacetValue>>,
        #[graphql(
            desc = "Page size; defaults to 50 and is clamped to 1 through 100.",
            default_with = "Some(50)"
        )]
        first: Option<i32>,
        #[graphql(desc = "Cursor from the preceding page.")] after: Option<String>,
    ) -> GqlResult<MissingLibraryEpisodePage> {
        let page = app_from_ctx(ctx)?
            .missing_library_episodes(
                &actor_from_ctx(ctx)?,
                &title_id.0,
                &collection_id.0,
                facets
                    .unwrap_or_default()
                    .into_iter()
                    .map(MediaFacetValue::into_domain)
                    .collect(),
                Paging { first, after },
                ctx.look_ahead().field("items").field("offer").exists(),
            )
            .await
            .map_err(to_gql_error)?;
        let (items, page_info) = payload(page);
        Ok(MissingLibraryEpisodePage { items, page_info })
    }

    /// Describe the last list of offers external programs sent. Null before the first one.
    async fn missing_offer_index(&self, ctx: &Context<'_>) -> GqlResult<Option<MissingOfferIndex>> {
        app_from_ctx(ctx)?
            .missing_offer_index(&actor_from_ctx(ctx)?)
            .await
            .map(|index| index.map(Into::into))
            .map_err(to_gql_error)
    }

    /// List current copy decisions, including removed CAM copies while the movie is missing.
    /// A confirmed cut is listed only while the copy is live in the catalog.
    async fn missing_library_movie_file_reviews(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "Canonical ID of the movie.")] title_id: ID,
        #[graphql(desc = "Page size, clamped to 1 through 100.", default = 50)] first: i32,
        #[graphql(desc = "Cursor of the previous page.")] after: Option<String>,
    ) -> GqlResult<MissingMovieFileReviewPage> {
        let app = app_from_ctx(ctx)?;
        let actor = actor_from_ctx(ctx)?;
        let page = app
            .missing_library_movie_file_reviews(
                &actor,
                &title_id.0,
                Paging {
                    first: Some(first),
                    after,
                },
            )
            .await
            .map_err(to_gql_error)?;
        let (items, page_info) = payload(page);
        Ok(MissingMovieFileReviewPage { items, page_info })
    }

    /// List titles with versions to improve in permitted libraries.
    async fn missing_library_improvements(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "Media facets to include. Empty or omitted includes all enabled facets.")]
        facets: Option<Vec<MediaFacetValue>>,
        #[graphql(desc = "Library IDs to intersect with permitted libraries.")] library_ids: Option<
            Vec<ID>,
        >,
        #[graphql(desc = "Return titles with this reason. Omit to include every reason.")]
        reason: Option<MissingLibraryImprovementReason>,
        #[graphql(desc = "Page size, clamped to 1 through 100.", default = 50)] first: i32,
        #[graphql(desc = "Cursor of the previous page.")] after: Option<String>,
    ) -> GqlResult<MissingLibraryImprovementPage> {
        let page = app_from_ctx(ctx)?
            .missing_library_improvements(
                &actor_from_ctx(ctx)?,
                improvement_filter(facets, library_ids),
                reason.map(Into::into),
                Paging {
                    first: Some(first),
                    after,
                },
                ctx.look_ahead().field("items").field("reasons").exists(),
            )
            .await
            .map_err(to_gql_error)?;
        let (items, page_info) = payload(page);
        Ok(MissingLibraryImprovementPage { items, page_info })
    }

    /// List episodes with versions to improve in a permitted title.
    async fn missing_library_improvement_episodes(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "Title whose episodes to list.")] title_id: ID,
        #[graphql(desc = "Media facets to include. Empty or omitted includes all enabled facets.")]
        facets: Option<Vec<MediaFacetValue>>,
        #[graphql(desc = "Return episodes with this reason. Omit to include every reason.")]
        reason: Option<MissingLibraryImprovementReason>,
        #[graphql(desc = "Page size, clamped to 1 through 100.", default = 50)] first: i32,
        #[graphql(desc = "Cursor of the previous page.")] after: Option<String>,
    ) -> GqlResult<MissingLibraryImprovementEpisodePage> {
        let fields = ctx.look_ahead();
        let items = fields.field("items");
        let page = app_from_ctx(ctx)?
            .missing_library_improvement_episodes(
                &actor_from_ctx(ctx)?,
                &title_id.0,
                improvement_filter(facets, None),
                reason.map(Into::into),
                Paging {
                    first: Some(first),
                    after,
                },
                (
                    items.field("reasons").exists(),
                    items.field("mediumPresent").exists(),
                ),
            )
            .await
            .map_err(to_gql_error)?;
        let (items, page_info) = payload(page);
        Ok(MissingLibraryImprovementEpisodePage { items, page_info })
    }

    /// Count titles with versions to improve independently of the page.
    async fn missing_library_improvement_total(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "Media facets to include. Empty or omitted includes all enabled facets.")]
        facets: Option<Vec<MediaFacetValue>>,
        #[graphql(desc = "Library IDs to intersect with permitted libraries.")] library_ids: Option<
            Vec<ID>,
        >,
        #[graphql(desc = "Count titles with this reason. Omit to include every reason.")]
        reason: Option<MissingLibraryImprovementReason>,
    ) -> GqlResult<MissingLibraryImprovementTotal> {
        let total = app_from_ctx(ctx)?
            .missing_library_improvement_total(
                &actor_from_ctx(ctx)?,
                improvement_filter(facets, library_ids),
                reason.map(Into::into),
            )
            .await
            .map_err(to_gql_error)?;
        Ok(MissingLibraryImprovementTotal {
            count: total.count,
            truncated: total.truncated,
        })
    }

    /// Opaque key of the library's chosen medium profile, if it still exists.
    async fn missing_library_medium_profile(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "Library whose medium profile is selected.")] library_id: ID,
    ) -> GqlResult<Option<String>> {
        app_from_ctx(ctx)?
            .missing_library_medium_profile(&actor_from_ctx(ctx)?, &library_id.0)
            .await
            .map(|slot| slot.map(|key| key.as_str().to_owned()))
            .map_err(to_gql_error)
    }
}
