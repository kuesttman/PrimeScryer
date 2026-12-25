// Reads for the dashboard's operations block. Each document selects only what
// the block shows, and every list is bounded by the server or by a limit.

/**
 * Services, active runs, undismissed failures and the latest run of each
 * scheduled job. The services are held in memory, active runs are the few in
 * flight, failures stop at `$failedLimit`, and the latest runs are one per
 * job. `summaryJson` carries a scan's own counts.
 */
export const operationsJobsQuery = `query OperationsCenterJobs($failedLimit: Int!) {
  services {
    key
    state
  }
  activeJobRuns {
    id
    jobKey
    displayName
    status
    startedAt
    longRunning
    progress {
      done
      total
    }
    libraryScanProgress {
      updatedAt
    }
  }
  failedJobRuns(limit: $failedLimit) {
    id
    jobKey
    displayName
    completedAt
  }
  latestJobRuns {
    jobKey
    status
    startedAt
    completedAt
    summaryJson
  }
}`;

/**
 * Whether each root folder's filesystem answers. The catalog sizes
 * (`libraryBytes`, `rootBytes`) are left out on purpose: they are read from
 * the catalog only when selected, and this block does not show them.
 */
export const operationsStorageQuery = `query OperationsCenterStorage {
  storageRoots {
    path
    facet
    totalBytes
  }
}`;

/** The first catalog sources by name, with how their last sync ended. */
export const operationsCatalogSourcesQuery = `query OperationsCenterCatalogSources($limit: Int!) {
  catalogSources(limit: $limit) {
    items {
      id
      name
      lastSyncAt
      lastSyncOutcome
    }
    nextCursor
  }
}`;

/**
 * The comparison state of `count` sources in one request: `$s0`…`$sN` are
 * their ids and `s0`…`sN` the answers. No rows are selected, so the server
 * builds none; the counts per verdict are the ones the comparison stored
 * when it completed.
 */
export function operationsCatalogComparisonsQuery(count: number): string {
  const indexes = Array.from({ length: count }, (_, index) => index);
  const variables = indexes.map((index) => `$s${index}: ID!`).join(", ");
  const fields = indexes
    .map(
      (
        index,
      ) => `  s${index}: catalogComparisonPage(sourceId: $s${index}, verdict: UNCERTAIN, limit: 1) {
    comparison {
      status
      counts {
        uncertain
        total
      }
    }
  }`,
    )
    .join("\n");
  return `query OperationsCenterCatalogComparisons(${variables}) {\n${fields}\n}`;
}
