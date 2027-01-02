const PAGE_INFO = "pageInfo { endCursor hasNextPage }";
const OFFER = `offer {
      sourceName doubt state height bitrateKbps videoCodec container language sizeBytes fileName
    }`;
export const missingInventoryTitlesQuery = `query MissingInventoryTitles($filter: MissingLibraryFilter, $after: String) {
  page: missingLibraryTitles(filter: $filter, after: $after) {
    items { id libraryId name year facet counts { movies episodes wholeSeasons } ${OFFER} }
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
    items { id number absoluteNumber label name ${OFFER} }
    ${PAGE_INFO}
  }
}`;
export const missingOfferIndexQuery =
  "query MissingOfferIndex { missingOfferIndex { builtAt offers unmatched } }";
export const missingInventoryLibrariesQuery =
  "query MissingInventoryLibraries { missingLibraryTitles { libraries { id name facet } } }";

const IMPROVEMENT_FILTER = `
  $facets: [MediaFacetValue!], $libraryIds: [ID!], $reason: MissingLibraryImprovementReason
`;
export const missingLibraryImprovementsQuery = `query MissingLibraryImprovements(
  ${IMPROVEMENT_FILTER}, $after: String
) {
  page: missingLibraryImprovements(facets: $facets, libraryIds: $libraryIds, reason: $reason, after: $after) {
    items { id name year libraryId facet reasons { reason count } }
    ${PAGE_INFO}
  }
}`;

export const missingLibraryImprovementTotalQuery = `query MissingLibraryImprovementTotal(${IMPROVEMENT_FILTER}) {
  missingLibraryImprovementTotal(facets: $facets, libraryIds: $libraryIds, reason: $reason) {
    count truncated
  }
}`;

export const missingLibraryImprovementEpisodesQuery = `query MissingLibraryImprovementEpisodes(
  $titleId: ID!, $facets: [MediaFacetValue!], $reason: MissingLibraryImprovementReason, $after: String
) {
  page: missingLibraryImprovementEpisodes(titleId: $titleId, facets: $facets, reason: $reason, after: $after) {
    items { id seasonNumber episodeNumber episodeName reasons mediumPresent }
    ${PAGE_INFO}
  }
}`;

export const missingLibraryMediumProfileQuery = `query MissingLibraryMediumProfile($libraryId: ID!) {
  missingLibraryMediumProfile(libraryId: $libraryId)
  libraryAddedQualityProfiles(libraryId: $libraryId) { key qualityProfileName }
}`;

export const setMissingLibraryMediumProfileMutation = `mutation SetMissingLibraryMediumProfile(
  $libraryId: ID!, $profileSlot: String
) {
  setMissingLibraryMediumProfile(libraryId: $libraryId, profileSlot: $profileSlot)
}`;
