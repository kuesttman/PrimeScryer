// Operations for the comparison of a catalog source's active list with the
// local catalog: the rows per verdict, the review queue, the decisions and
// the dry-run acquisition plan. Each view selects only what it shows, and
// offers carry their text fields only, never a stream URL.

const COMPARISON_STATE_FIELDS = `
    comparison {
      snapshotId
      status
      run
      completedAt
      failureReason
      counts {
        owned
        missing
        versionDiffers
        notInCatalog
        uncertain
      }
    }
    nextCursor
    partial
    warning
`;

/** The offer as a row of each view shows it. */
const OFFER_FIELDS = `
      offerId
      kind
      title
      year
      seasonNumber
      episodeNumber
      resolution
      videoCodec
      targetTitleId
      targetFacet
      comparisonRun
`;

export const catalogComparisonPageQuery = `query CatalogComparisonPage($sourceId: ID!, $verdict: CatalogMatchVerdict!, $limit: Int, $cursor: String) {
  catalogComparisonPage(sourceId: $sourceId, verdict: $verdict, limit: $limit, cursor: $cursor) {${COMPARISON_STATE_FIELDS}
    items {${OFFER_FIELDS}
      reasonCode
      confidence
      candidates {
        titleId
        reason
        score
      }
      appliedDecision
    }
  }
}`;

/** The review queue: uncertain offers with no decision on their key. */
export const catalogReviewQueueQuery = `query CatalogReviewQueue($sourceId: ID!, $limit: Int, $cursor: String) {
  catalogReviewQueue(sourceId: $sourceId, limit: $limit, cursor: $cursor) {${COMPARISON_STATE_FIELDS}
    items {${OFFER_FIELDS}
      offerKey
      reasonCode
      confidence
      candidates {
        titleId
        reason
        score
      }
    }
  }
}`;

/** The dry-run plan: missing offers and better versions. Nothing downloads. */
export const catalogAcquisitionPlanQuery = `query CatalogAcquisitionPlan($sourceId: ID!, $limit: Int, $cursor: String) {
  catalogAcquisitionPlan(sourceId: $sourceId, limit: $limit, cursor: $cursor) {${COMPARISON_STATE_FIELDS}
    items {${OFFER_FIELDS}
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
