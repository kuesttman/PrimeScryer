import { useEffect, useRef, useState } from "react";
import { Gauge, HardDrive, TriangleAlert } from "lucide-react";
import { useClient, useQuery } from "urql";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { ServerList } from "@/components/views/operation-servers";
import { OperationLimits } from "@/components/views/operation-limits";
import { useTranslate } from "@/lib/context/translate-context";
import { hasGraphQlErrorCode } from "@/lib/graphql/error-message";
import {
  operationLimitsQuery,
  operationServersQuery,
  operationSummaryQuery,
  setOperationLimitsMutation,
} from "@/lib/graphql/operations-center";
import { useOperationsVisible } from "@/lib/hooks/use-active-operations";
import { jobRunErrorMessage } from "@/lib/utils/activity-jobs";
import {
  decimalSize,
  GB,
  latestGood,
  operationSummary,
  pollServers,
  type Limits,
  type ServerData,
  type Summary,
} from "@/lib/utils/operation-servers";
import type { OperationRun } from "@/lib/utils/operation-runs";

// Matches the external work checkpoint cadence.
const WRITE_INTERVAL = 15_000;
const network = { requestPolicy: "network-only" } as const;

function isDenied(error: unknown) {
  return (
    hasGraphQlErrorCode(error, "UNAUTHORIZED") ||
    hasGraphQlErrorCode(error, "FORBIDDEN")
  );
}

function LoadFailure({ error, retry }: { error: unknown; retry: () => void }) {
  const t = useTranslate();
  const denied = isDenied(error);
  return (
    <div
      role="alert"
      className="flex flex-wrap items-center justify-center gap-3 rounded-2xl border bg-card p-4 text-sm"
    >
      {denied ? (
        t("status.permissionDenied")
      ) : (
        <>
          {jobRunErrorMessage(error, t, t("status.failedToLoad"))}
          <Button variant="outline" className="max-sm:min-h-11" onClick={retry}>
            {t("label.retry")}
          </Button>
        </>
      )}
    </div>
  );
}

export function OperationSummary({ runs }: { runs: OperationRun[] }) {
  const t = useTranslate();
  const visible = useOperationsVisible();
  const [{ data, error, fetching }, refresh] = useQuery<Summary>({
    query: operationSummaryQuery,
    pause: !visible,
    ...network,
  });
  const last = useRef(0);
  const previous = useRef(runs);
  // Now already has a live job stream. Refresh on activity, never on a timer.
  useEffect(() => {
    if (!visible || fetching) last.current = Date.now();
    if (previous.current === runs) return;
    const external =
      previous.current.some((r) => r.externalWork) ||
      runs.some((r) => r.externalWork);
    previous.current = runs;
    if (visible && external && Date.now() - last.current >= WRITE_INTERVAL) {
      last.current = Date.now();
      refresh(network);
    }
  }, [visible, fetching, runs, refresh]);
  if (error)
    return <LoadFailure error={error} retry={() => refresh(network)} />;
  const summary = data && operationSummary(data);
  if (!summary) return null;
  return (
    <div className="flex flex-wrap items-center justify-between gap-3 rounded-xl border bg-card px-4 py-3 text-sm tabular-nums">
      <span className="flex flex-wrap items-center gap-2">
        <Gauge className="size-4" />
        {t("operations.bandwidth")}{" "}
        <strong>
          {summary.mbps === null
            ? "—"
            : `${summary.mbps.toLocaleString()} Mbps`}
        </strong>
      </span>
      <span className="flex flex-wrap items-center gap-2">
        <HardDrive className="size-4" />
        {t("operations.driveToday")}{" "}
        <strong>
          {decimalSize(summary.used)}
          {summary.quota && ` / ${decimalSize(summary.quota * GB)}`}
        </strong>
        {summary.quota && Number(summary.used) >= summary.quota * GB && (
          <Badge tone="warning">
            <TriangleAlert />
            {t("operations.quotaReached")}
          </Badge>
        )}
      </span>
    </div>
  );
}

export function OperationServers() {
  const t = useTranslate();
  const client = useClient();
  const visible = useOperationsVisible();
  const [{ data, error, fetching }, refresh] = useQuery<ServerData>({
    query: operationServersQuery,
    pause: !visible,
    ...network,
  });
  const [good, setGood] = useState<ServerData>();
  const servers = latestGood(good, { data, error });
  if (servers !== good) setGood(servers);
  const refused = isDenied(error);
  const [limits, setLimits] = useState<Limits>();
  const [loadError, setLoadError] = useState<unknown>();
  const [attempt, setAttempt] = useState(0);
  const [saving, setSaving] = useState(false);
  const revision = useRef(0);

  useEffect(() => {
    if (!pollServers({ visible, fetching, denied: refused })) return;
    const timer = setTimeout(() => {
      if (document.visibilityState === "visible") refresh(network);
    }, WRITE_INTERVAL);
    return () => clearTimeout(timer);
  }, [visible, fetching, refused, refresh]);

  // Load settings on entry and on visibility restoration only. Never let a
  // response started before a successful save replace the accepted settings.
  useEffect(() => {
    if (!visible) return;
    const version = revision.current;
    const request = client
      .query<{ operationsLimits: Limits }>(operationLimitsQuery, {}, network)
      .subscribe((result) => {
        if (version !== revision.current) return;
        setLoadError(result.error);
        if (result.data) setLimits(result.data.operationsLimits);
      });
    return () => request.unsubscribe();
  }, [client, visible, attempt]);

  async function save(input: Limits) {
    setSaving(true);
    try {
      const result = await client
        .mutation<{ setOperationsLimits: Limits }>(setOperationLimitsMutation, {
          input,
        })
        .toPromise();
      if (result.error || !result.data) return result.error ?? true;
      revision.current++;
      setLimits(result.data.setOperationsLimits);
      setLoadError(null);
      return null;
    } finally {
      setSaving(false);
    }
  }
  const failure = error || loadError;
  const denied = isDenied(failure);
  return (
    <>
      {failure ? (
        <LoadFailure
          error={failure}
          retry={() => {
            if (error) refresh(network);
            if (loadError) setAttempt((n) => n + 1);
          }}
        />
      ) : null}
      {servers && limits && !denied ? (
        <>
          <ServerList servers={servers.externalServers} />
          <OperationLimits
            limits={limits}
            data={servers}
            saving={saving}
            save={save}
          />
        </>
      ) : (
        !failure && (
          <p
            role="status"
            className="rounded-2xl border bg-card p-8 text-center text-sm"
          >
            {t("label.loading")}
          </p>
        )
      )}
    </>
  );
}
