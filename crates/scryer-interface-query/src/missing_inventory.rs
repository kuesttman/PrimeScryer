use async_graphql::{Context, Enum, ID, InputObject, Object, Result as GqlResult, SimpleObject};
use scryer_application::missing_inventory::{
    Counts, Filter, Gap, MissingEpisode, MissingLibrary, MissingSeason, MissingTitle, Page, Paging,
    TitleSelection, Totals,
};
use scryer_domain::CollectionType;
use scryer_interface_core::{actor_from_ctx, app_from_ctx, to_gql_error};
use scryer_interface_media::types::{CollectionTypeValue, EpisodeTypeValue, MediaFacetValue};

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

#[derive(SimpleObject)]
struct MissingLibraryPageInfo {
    /// Cursor of the last item, or null on an empty page.
    end_cursor: Option<String>,
    /// Whether another page is available.
    has_next_page: bool,
}

#[derive(SimpleObject)]
struct MissingLibraryCounts {
    movies: i64,
    episodes: i64,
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

#[derive(SimpleObject)]
struct MissingLibraryTotals {
    titles: i64,
    movies: i64,
    episodes: i64,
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

#[derive(SimpleObject)]
struct MissingLibraryTitle {
    id: ID,
    library_id: ID,
    name: String,
    year: Option<i32>,
    facet: MediaFacetValue,
    /// Gaps in this title that match the inventory filter.
    counts: MissingLibraryCounts,
}

impl From<MissingTitle> for MissingLibraryTitle {
    fn from(item: MissingTitle) -> Self {
        Self {
            id: item.key.id.into(),
            library_id: item.key.library_id.into(),
            name: item.name,
            year: item.key.year,
            facet: MediaFacetValue::from_domain(item.facet),
            counts: item.counts.into(),
        }
    }
}

#[derive(SimpleObject)]
struct MissingLibrarySeason {
    id: ID,
    collection_type: CollectionTypeValue,
    number: String,
    label: Option<String>,
    eligible_episodes: i64,
    missing_episodes: i64,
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

#[derive(SimpleObject)]
struct MissingLibraryEpisode {
    id: ID,
    number: Option<String>,
    absolute_number: Option<String>,
    label: Option<String>,
    name: Option<String>,
    episode_type: EpisodeTypeValue,
}

impl From<MissingEpisode> for MissingLibraryEpisode {
    fn from(item: MissingEpisode) -> Self {
        Self {
            id: item.key.id.into(),
            number: item.number,
            absolute_number: item.absolute_number,
            label: item.label,
            name: item.name,
            episode_type: item.episode_type.into(),
        }
    }
}

#[derive(SimpleObject)]
struct MissingLibraryOption {
    id: ID,
    name: String,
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

#[derive(SimpleObject)]
struct MissingLibraryTitlePage {
    items: Vec<MissingLibraryTitle>,
    page_info: MissingLibraryPageInfo,
    /// Counts across every matching title, independent of the page.
    totals: Option<MissingLibraryTotals>,
    /// Libraries the caller may include, independent of the inventory filter.
    libraries: Vec<MissingLibraryOption>,
}

#[derive(SimpleObject)]
struct MissingLibrarySeasonPage {
    items: Vec<MissingLibrarySeason>,
    page_info: MissingLibraryPageInfo,
}

#[derive(SimpleObject)]
struct MissingLibraryEpisodePage {
    items: Vec<MissingLibraryEpisode>,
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

#[derive(Default)]
pub(crate) struct MissingInventoryQueries;

#[Object]
impl MissingInventoryQueries {
    /// List catalog titles with absent movies or aired episodes in catalog order.
    /// Episodes without a collection are excluded.
    async fn missing_library_titles(
        &self,
        ctx: &Context<'_>,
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
        title_id: ID,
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
        title_id: ID,
        collection_id: ID,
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
            )
            .await
            .map_err(to_gql_error)?;
        let (items, page_info) = payload(page);
        Ok(MissingLibraryEpisodePage { items, page_info })
    }
}
