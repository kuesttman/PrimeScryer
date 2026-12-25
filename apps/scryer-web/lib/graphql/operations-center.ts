// Reads for the dashboard's operations block. Each document selects only what
// the block shows, and every list is bounded by the server or by a limit.

/**
 * The job activity every signed-in user may read: the runs in flight and the
 * failures nobody dismissed. The server lists a system settings manager every
 * run and anyone else their own, and stops the failures at `$failedLimit`. It
 * selects nothing a permission guards, so it answers for every viewer.
 */
export const operationsActivityQuery = `query OperationsCenterActivity($failedLimit: Int!) {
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
}`;

/**
 * What only a system settings manager may read, asked only of one: the
 * services (held in memory), the latest run of each scheduled job (one per
 * job) and the newest finished run of each scan job (at most six), whose
 * `summaryJson` carries the scan's own counts. A scan now running, or a
 * newer one that failed, is the latest run and does not hide the finished
 * one.
 */
export const operationsSystemQuery = `query OperationsCenterSystem {
  services {
    key
    state
  }
  latestJobRuns {
    jobKey
    status
    startedAt
    completedAt
  }
  latestCompletedLibraryScanRuns {
    jobKey
    completedAt
    summaryJson
  }
}`;

/**
 * The first catalog sources by name, with how their last sync ended and the
 * comparison state of each one's active list. The server reads the states of
 * the whole page in one statement, from the counts a comparison stored when
 * it completed; no comparison row is selected or read.
 */
export const operationsCatalogSourcesQuery = `query OperationsCenterCatalogSources($limit: Int!) {
  catalogSources(limit: $limit) {
    items {
      id
      name
      lastSyncAt
      lastSyncOutcome
    }
    nextCursor
    comparisons {
      sourceId
      comparison {
        status
        counts {
          uncertain
          total
        }
      }
    }
  }
}`;
