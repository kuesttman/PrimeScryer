// The background evaluations the lifecycle runs pane follows. The event
// stream carries every job's events, so it selects only what moves while a
// run works; the stored result is read once the run has ended.

const LIVE_FIELDS = `
  id
  jobKey
  status
  triggerSource
  triggerRefId
  startedAt
  completedAt
  outcomeReason
  progress {
    done
    total
    unit
  }
  controls {
    cancellable
    pausable
  }
`;

export const lifecycleEvaluationJobsQuery = `query LifecycleEvaluationJobs($limit: Int!) {
  recentJobRuns(
    limit: $limit
    filter: { jobKey: LIFECYCLE_RULE_EVALUATION, triggerSources: [MANUAL] }
  ) {
${LIVE_FIELDS}
    errorText
    summaryJson
  }
}`;

export const lifecycleEvaluationJobEventsSubscription = `subscription LifecycleEvaluationJobEvents {
  jobRunEvents {
${LIVE_FIELDS}
  }
}`;

export const runLifecycleEvaluationNowMutation = `mutation RunLifecycleEvaluationNow($ruleSetId: ID) {
  runLifecycleEvaluationNow(ruleSetId: $ruleSetId) {
    started
    message
    reason
    jobRun {
${LIVE_FIELDS}
    }
  }
}`;

export const cancelLifecycleEvaluationMutation = `mutation CancelLifecycleEvaluation($id: ID!) {
  cancelJobRun(id: $id) {
${LIVE_FIELDS}
  }
}`;
