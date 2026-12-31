import { useCallback, useEffect, useRef, useState } from "react";
import { jobRunDisplayName } from "@/lib/i18n/native-jobs";
import { useClient } from "urql";
import { useDeferredWsSubscription } from "./use-deferred-ws-subscription";
import {
  activeOperationsQuery,
  operationEventsSubscription,
  externalWorkControlMutation,
  operationControlMutations,
} from "@/lib/graphql/operations-center";
import {
  applyOperationEvent,
  operationStatusKey,
  externalCommands,
  nextSignalCheck,
  operationRun,
  type OperationRun,
  type OperationPayload,
} from "@/lib/utils/operation-runs";
import {
  jobRunControls,
  jobRunErrorMessage,
  type JobRunControl,
} from "@/lib/utils/activity-jobs";
import { useTranslate } from "@/lib/context/translate-context";
import { useTranscodingAvailable } from "@/lib/hooks/use-transcoding-available";

export function useOperationsVisible() {
  const [visible, setVisible] = useState(
    () =>
      typeof document === "undefined" || document.visibilityState === "visible",
  );
  useEffect(() => {
    const update = () => setVisible(document.visibilityState === "visible");
    document.addEventListener("visibilitychange", update);
    return () => document.removeEventListener("visibilitychange", update);
  }, []);
  return visible;
}

type ControlResult = {
  id: string;
  name: string;
  message: string;
  failed: boolean;
};
type ControlReply = Pick<OperationRun, "status" | "controls">;

export function useActiveOperations(manager: boolean) {
  const t = useTranslate();
  const client = useClient();
  const visible = useOperationsVisible();
  const transcoding = useTranscodingAvailable();
  const [runs, setRuns] = useState<OperationRun[] | null>(null);
  const [error, setError] = useState<unknown>(null);
  const [attempt, setAttempt] = useState(0);
  const [busy, setBusy] = useState<{
    id: string;
    action: JobRunControl;
  } | null>(null);
  const [results, setResults] = useState<ControlResult[]>([]);
  const current = useRef(new Map<string, OperationRun>());
  const loading = useRef<Map<string, OperationRun> | null>(null);

  // Replay only the latest event for each ID over a racing snapshot.
  const apply = (run: OperationRun) => {
    loading.current?.set(run.id, run);
    applyOperationEvent(current.current, run);
    setRuns(Array.from(current.current.values()));
  };
  const refresh = useCallback(async () => {
    const events = new Map<string, OperationRun>();
    loading.current = events;
    const response = await client
      .query<{ activeJobRuns: OperationPayload[] }>(
        activeOperationsQuery,
        {},
        { requestPolicy: "network-only" },
      )
      .toPromise();
    if (loading.current !== events) return;
    loading.current = null;
    if (response.error || !response.data) {
      setError(response.error ?? true);
      return;
    }
    const snapshot = new Map<string, OperationRun>();
    for (const payload of response.data.activeJobRuns) {
      const run = operationRun(payload);
      if (run) applyOperationEvent(snapshot, run);
    }
    for (const run of events.values()) applyOperationEvent(snapshot, run);
    current.current = snapshot;
    setRuns(Array.from(snapshot.values()));
    setError(null);
  }, [client]);

  useDeferredWsSubscription<{
    data?: { jobRunEvents?: OperationPayload };
    errors?: unknown[];
  }>({
    enabled: visible,
    requestKey: `jobRunEvents.operations.${attempt}`,
    request: { query: operationEventsSubscription },
    startDelayMs: 0,
    onStart: () => void refresh(),
    onNext({ data, errors }) {
      const run = data?.jobRunEvents && operationRun(data.jobRunEvents);
      if (run) apply(run);
      else if (errors) {
        loading.current = null;
        setError({ graphQLErrors: errors });
      }
    },
    onError: (reason) => {
      loading.current = null;
      setError(reason);
    },
    onComplete: () => {
      loading.current = null;
      setError(true);
    },
  });
  const deadline = nextSignalCheck(runs ?? []);
  useEffect(() => {
    if (!visible || deadline === null || error) return;
    const timer = setTimeout(
      () => void refresh(),
      Math.max(1000, deadline - Date.now() + 250),
    );
    return () => clearTimeout(timer);
  }, [deadline, visible, refresh, error]);

  const controls = (run: OperationRun) =>
    jobRunControls(run, manager, transcoding);
  const control = async (targets: OperationRun[], action: JobRunControl) => {
    setResults([]);
    const outcomes: ControlResult[] = [];
    // One command at a time bounds load. Recheck capabilities for every
    // confirmed ID, including jobs that changed while the dialog was open.
    try {
      for (const target of targets) {
        const { id } = target;
        const run = current.current.get(id);
        const name = [jobRunDisplayName(target, t), target.worker]
          .filter(Boolean)
          .join(" · ");
        if (!run || !controls(run).includes(action)) {
          outcomes.push({
            id,
            name,
            failed: true,
            message: t(
              !run
                ? "activity.jobs.refusal.notActive"
                : "activity.jobs.controlFailed",
            ),
          });
          continue;
        }
        setBusy({ id, action });
        const external = run.jobKey === "EXTERNAL_WORK";
        const { data, error } = await client
          .mutation<{ run: ControlReply }>(
            external
              ? externalWorkControlMutation
              : operationControlMutations[action],
            external ? { id, command: externalCommands[action] } : { id },
          )
          .toPromise();
        if (error || !data?.run) {
          outcomes.push({
            id,
            name,
            failed: true,
            message: jobRunErrorMessage(
              error,
              t,
              t("activity.jobs.controlFailed"),
            ),
          });
          continue;
        }
        // Never resurrect a finished job, or replace more recent progress
        // with the state captured when the request began.
        const latest = current.current.get(id);
        if (
          latest &&
          (latest.status === run.status || latest.status === data.run.status)
        )
          apply({ ...latest, ...data.run });
        outcomes.push({
          id,
          name,
          failed: false,
          message: t(operationStatusKey(data.run.status)),
        });
      }
    } finally {
      setBusy(null);
      setResults(outcomes);
    }
  };
  return {
    runs,
    error,
    retry: () => {
      setError(null);
      setAttempt((n) => n + 1);
    },
    busy,
    results,
    clearResults: () => setResults([]),
    controls,
    control,
  };
}
