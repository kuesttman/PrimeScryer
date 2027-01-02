import { useRef, useState } from "react";
import { useClient } from "urql";
import {
  lifecycleEvaluationJobEventsSubscription,
  lifecycleEvaluationJobsQuery,
} from "@/lib/graphql/lifecycle-evaluation-jobs";
import { useOperationsVisible } from "@/lib/hooks/use-active-operations";
import { useDeferredWsSubscription } from "@/lib/hooks/use-deferred-ws-subscription";
import { activityJobRunEnded } from "@/lib/utils/activity-jobs";
import {
  lifecycleEvaluationEnded,
  lifecycleEvaluationJob,
  mergeLifecycleEvaluationJobs,
  type LifecycleEvaluationJob,
} from "@/lib/utils/lifecycle-evaluation-jobs";

/** How many recent evaluations are kept to find the last one of a rule. */
const EVALUATION_JOB_LIMIT = 20;

/**
 * Follows the background evaluations operators asked for through the job
 * event stream. A hidden tab holds no stream; coming back reads the current
 * state once. `endedCount` grows each time a followed evaluation ends.
 */
export function useLifecycleEvaluationJobs(enabled: boolean) {
  const client = useClient();
  const visible = useOperationsVisible();
  const [jobs, setJobs] = useState<LifecycleEvaluationJob[]>([]);
  const [endedCount, setEndedCount] = useState(0);
  const known = useRef<LifecycleEvaluationJob[]>([]);

  const merge = (incoming: readonly LifecycleEvaluationJob[]) => {
    const before = known.current;
    const after = mergeLifecycleEvaluationJobs(
      before,
      incoming,
      EVALUATION_JOB_LIMIT,
    );
    known.current = after;
    setJobs(after);
    if (lifecycleEvaluationEnded(before, after)) {
      setEndedCount((count) => count + 1);
    }
  };

  /** Read the recent evaluations, with the stored result of each. */
  const refresh = async () => {
    const { data } = await client
      .query<{ recentJobRuns: unknown[] }>(
        lifecycleEvaluationJobsQuery,
        { limit: EVALUATION_JOB_LIMIT },
        { requestPolicy: "network-only" },
      )
      .toPromise();
    // The pane works without this read, and its runs table reports a server
    // that does not answer.
    if (!data) return;
    merge(
      data.recentJobRuns
        .map(lifecycleEvaluationJob)
        .filter((job) => job !== null),
    );
  };

  /** Take one snapshot of a run, from an event or from a mutation. */
  const note = (value: unknown) => {
    const job = lifecycleEvaluationJob(value);
    if (job === null) return;
    merge([job]);
    // The stream does not carry the stored result.
    if (activityJobRunEnded(job)) void refresh();
  };

  useDeferredWsSubscription<{ data?: { jobRunEvents?: unknown } }>({
    enabled: enabled && visible,
    requestKey: "jobRunEvents.lifecycleEvaluation",
    request: { query: lifecycleEvaluationJobEventsSubscription },
    startDelayMs: 0,
    onStart: () => void refresh(),
    onNext: ({ data }) => note(data?.jobRunEvents),
  });

  return { jobs, endedCount, note, refresh };
}
