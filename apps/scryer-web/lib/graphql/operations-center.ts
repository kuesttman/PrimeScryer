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

/** Services and the latest run of each job, which carries a failed scan. */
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

// Operations uses Activity's job stream with a narrower projection. The
// external item list is bounded by the reporting contract (20 per run).
const operationFields = `
  id jobKey displayName status
  runsOn { worker }
  summaryText errorText
`;
const workDetails = `
  failed message
  items { name result before after errorCode }
`;
const activeFields = `
  ${operationFields}
  controls { cancellable pausable }
  progress { done total unit rate estimatedFinishAt phase }
  externalWork { ${workDetails} noSignal lastReportAt timeoutMinutes pauseReason }
`;

export const activeOperationsQuery = `query ActiveOperations {
  activeJobRuns { ${activeFields} }
}`;
export const operationEventsSubscription = `subscription OperationEvents {
  jobRunEvents { ${activeFields} }
}`;

export const operationHistoryQuery = `query OperationHistory($limit:Int!, $filter:JobRunHistoryFilterInput!, $before:JobRunCursorInput) {
  recentJobRuns(limit:$limit, filter:$filter, before:$before) {
    ${operationFields}
    startedAt completedAt longRunning
    outcomeReason outcomeFacts { key value values }
    progress { done total unit }
    externalWork { ${workDetails} }
  }
}`;

export const externalWorkControlMutation = `mutation ControlExternalWork($id:ID!, $command:ExternalWorkControl!) {
  run: controlExternalWork(id:$id, command:$command) { status controls { cancellable pausable } }
}`;

export const operationControlMutations = {
  pause: `mutation PauseOperation($id:ID!) {
    run: pauseJobRun(id:$id) { status controls { cancellable pausable } }
  }`,
  resume: `mutation ResumeOperation($id:ID!) {
    run: resumeJobRun(id:$id) { status controls { cancellable pausable } }
  }`,
  cancel: `mutation StopOperation($id:ID!) {
    run: cancelJobRun(id:$id) { status controls { cancellable pausable } }
  }`,
};

export const operationSummaryQuery = `query OperationSummary {
  externalServers { bandwidthMbps noSignal }
  operationsLimits { driveQuotaGb bandwidth { mbps } pauses { enabled } }
  externalDriveUsage { totalBytes }
}`;

export const operationServersQuery = `query OperationServers {
  externalServers {
    id name diskFreeBytes diskTotalBytes cpuPercent memoryPercent
    bandwidthMbps lastReportAt noSignal
    activeRuns { id displayName externalWork { kind } }
  }
  externalDriveUsage { totalBytes byKind { kind bytes } }
}`;

const limitFields = `
  driveQuotaGb quotaAction
  bandwidth { serverId mbps }
  pauses { name days from until kind enabled }
`;
export const operationLimitsQuery = `query OperationLimits {
  operationsLimits { ${limitFields} }
}`;
export const setOperationLimitsMutation = `mutation SetOperationLimits($input:OperationsLimitsInput!) {
  setOperationsLimits(input:$input) { ${limitFields} }
}`;
