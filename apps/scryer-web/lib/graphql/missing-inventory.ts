const PAGE_INFO = "pageInfo { endCursor hasNextPage }";
export const missingInventoryTitlesQuery = `query MissingInventoryTitles($filter: MissingLibraryFilter, $after: String) {
  page: missingLibraryTitles(filter: $filter, after: $after) {
    items { id libraryId name year facet counts { movies episodes wholeSeasons } }
    ${PAGE_INFO}
  }
}`;
export const missingInventoryTotalsQuery = `query MissingInventoryTotals($filter: MissingLibraryFilter) {
  missingLibraryTitles(filter: $filter) { totals { titles movies episodes wholeSeasons } }
}`;
export const missingInventorySeasonsQuery = `query MissingInventorySeasons($titleId: ID!, $filter: MissingLibraryFilter, $after: String) {
  page: missingLibrarySeasons(titleId: $titleId, filter: $filter, after: $after) {
    items { id collectionType number label eligibleEpisodes missingEpisodes wholeSeasonMissing }
    ${PAGE_INFO}
  }
}`;
export const missingInventoryEpisodesQuery = `query MissingInventoryEpisodes($titleId: ID!, $collectionId: ID!, $facets: [MediaFacetValue!], $after: String) {
  page: missingLibraryEpisodes(titleId: $titleId, collectionId: $collectionId, facets: $facets, after: $after) {
    items { id number absoluteNumber label name }
    ${PAGE_INFO}
  }
}`;
export const missingInventoryLibrariesQuery =
  "query MissingInventoryLibraries { missingLibraryTitles { libraries { id name facet } } }";
