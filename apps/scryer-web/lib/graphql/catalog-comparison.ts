// Operations for the comparison of a catalog source's active list with the
// local catalog: the rows per verdict, the review queue, the decisions and
// the dry-run acquisition plan. Each view selects only what its tab shows,
// and offers carry their text fields only, never a stream URL.

/** The comparison state every view shows above its rows. */
const COMPARISON_STATE = `
      status
      run
      completedAt
      failureReason`;

/**
 * The page fields every view reads besides its rows. Only the plan asks for
 * `warning`, the one view the server sends it on.
 */
const PAGE_FIELDS = `
    nextCursor
    partial`;

/** The offer as every row names it: its text fields, never a stream URL. */
const OFFER_TEXT = `
      offerId
      kind
      title
      year
      seasonNumber
      episodeNumber
      resolution
      videoCodec`;

/** The candidates a row lists, with the evidence and score of each. */
const CANDIDATES = `
      candidates {
        titleId
        reason
        score
      }`;

/**
 * The comparison by verdict: the only view with the counts per verdict,
 * which its verdict filter shows.
 */
export const catalogComparisonPageQuery = `query CatalogComparisonPage($sourceId: ID!, $verdict: CatalogMatchVerdict!, $limit: Int, $cursor: String) {
  catalogComparisonPage(sourceId: $sourceId, verdict: $verdict, limit: $limit, cursor: $cursor) {
    comparison {${COMPARISON_STATE}
      counts {
        owned
        missing
        versionDiffers
        notInCatalog
        uncertain
      }
    }${PAGE_FIELDS}
    items {${OFFER_TEXT}
      targetTitleId
      targetFacet
      comparisonRun
      reasonCode
      confidence${CANDIDATES}
      appliedDecision
    }
  }
}`;

/**
 * The review queue: uncertain offers with no decision on their key. A row
 * names its candidates, not a target.
 */
export const catalogReviewQueueQuery = `query CatalogReviewQueue($sourceId: ID!, $limit: Int, $cursor: String) {
  catalogReviewQueue(sourceId: $sourceId, limit: $limit, cursor: $cursor) {
    comparison {${COMPARISON_STATE}
    }${PAGE_FIELDS}
    items {${OFFER_TEXT}
      offerKey
      comparisonRun
      reasonCode
      confidence${CANDIDATES}
    }
  }
}`;

/** The dry-run plan: missing offers and better versions. Nothing downloads. */
export const catalogAcquisitionPlanQuery = `query CatalogAcquisitionPlan($sourceId: ID!, $limit: Int, $cursor: String) {
  catalogAcquisitionPlan(sourceId: $sourceId, limit: $limit, cursor: $cursor) {
    comparison {${COMPARISON_STATE}
    }${PAGE_FIELDS}
    warning
    items {${OFFER_TEXT}
      targetTitleId
      targetFacet
      verdict
    }
  }
}`;

export const catalogOfferDecisionsQuery = `query CatalogOfferDecisions($sourceId: ID!, $limit: Int, $cursor: String) {
  catalogOfferDecisions(sourceId: $sourceId, limit: $limit, cursor: $cursor) {
    items {
      offerKey
      decision
      targetTitleId
      offerTitle
      decidedAt
    }
    nextCursor
  }
}`;

/**
 * The names of the local titles one page names, in one read by id. Only the
 * page's own ids are asked for, so no aggregate of the catalog is computed.
 */
export const catalogComparisonTitlesQuery = `query CatalogComparisonTitles($ids: [ID!]!, $limit: Int) {
  titles(filter: { titleIds: $ids }, limit: $limit) {
    items {
      id
      name
      year
      facet
    }
  }
}`;

export const decideCatalogOfferMutation = `mutation DecideCatalogOffer($sourceId: ID!, $offerKey: String!, $decision: CatalogOfferDecision!, $targetTitleId: ID) {
  decideCatalogOffer(sourceId: $sourceId, offerKey: $offerKey, decision: $decision, targetTitleId: $targetTitleId) {
    offerKey
    decision
  }
}`;

export const clearCatalogOfferDecisionMutation = `mutation ClearCatalogOfferDecision($sourceId: ID!, $offerKey: String!) {
  clearCatalogOfferDecision(sourceId: $sourceId, offerKey: $offerKey)
}`;

export const recomputeCatalogComparisonMutation = `mutation RecomputeCatalogComparison($sourceId: ID!) {
  recomputeCatalogComparison(sourceId: $sourceId)
}`;
