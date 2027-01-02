import { useEffect, useRef, useState } from "react";
import { Link } from "react-router";
import { useClient, useQuery } from "urql";
import {
  AlertTriangle,
  ChevronLeft,
  ChevronRight,
  ClipboardList,
  LayoutGrid,
  List,
  Pause,
  Play,
  Server,
  Square,
  X,
} from "lucide-react";
import { ConfirmDialog } from "@/components/common/confirm-dialog";
import { Button } from "@/components/ui/button";
import { OperationServers, OperationSummary } from "./operation-servers";
import { OperationCard } from "@/components/views/operation-run";
import { useJobRunToasts } from "@/components/root/job-run-provider";
import { useTranslate } from "@/lib/context/translate-context";
import {
  useActiveOperations,
  useOperationsVisible,
} from "@/lib/hooks/use-active-operations";
import { useSessionUser } from "@/lib/hooks/use-auth";
import { operationHistoryQuery } from "@/lib/graphql/operations-center";
import { dismissFailedJobRunsMutation } from "@/lib/graphql/mutations";
import { onWsReconnected } from "@/lib/graphql/ws-client";
import { jobRunDisplayName } from "@/lib/i18n/native-jobs";
import { cn } from "@/lib/utils";
import {
  JOB_RUN_STATUS_KEYS,
  jobRunErrorMessage,
  type JobRunControl,
} from "@/lib/utils/activity-jobs";
import {
  groupOperations,
  operationRun,
  RESULT_STATUSES,
  type OperationGroup,
  type OperationRun,
  type OperationPayload,
  type OperationCursor,
  type ResultFilter,
} from "@/lib/utils/operation-runs";
import { APP_PERMISSIONS, hasAppPermission } from "@/lib/utils/permissions";
import { SYSTEM_SECTION_PATH } from "@/lib/utils/routing";

const GROUPS = [
  ["running", "operations.running", Play],
  ["paused", "operations.paused", Pause],
  ["problem", "operations.problem", AlertTriangle],
] as const;
const ACTIONS = {
  pause: ["activity.jobs.pause", Pause],
  resume: ["auth.continue", Play],
  cancel: ["operations.stop", Square],
} as const;
const PAGE_SIZE = 20;

function LoadState({
  error,
  retry,
  empty,
  filtered,
}: {
  error?: unknown;
  retry: () => void;
  empty?: boolean;
  filtered?: boolean;
}) {
  const t = useTranslate();
  return (
    <div
      role={error ? "alert" : "status"}
      className="flex flex-wrap items-center justify-center gap-3 rounded-2xl border bg-card p-8 text-sm"
    >
      {error ? (
        <>
          {jobRunErrorMessage(error, t, t("status.failedToLoad"))}
          <Button variant="outline" onClick={retry}>
            {t("label.retry")}
          </Button>
        </>
      ) : empty ? (
        t(filtered ? "status.nothingFound" : "settings.pp.noRuns")
      ) : (
        t("label.loading")
      )}
    </div>
  );
}

function ActiveOperations({ manager }: { manager: boolean }) {
  const t = useTranslate();
  const [compact, setCompact] = useState(false);
  const [filter, setFilter] = useState<OperationGroup | null>(null);
  const [confirm, setConfirm] = useState<{
    targets: OperationRun[];
    action: "pause" | "cancel";
  } | null>(null);
  const { runs, error, retry, busy, controls, control, results, clearResults } =
    useActiveOperations(manager);
  if (error || !runs) return <LoadState error={error} retry={retry} />;
  const groups = groupOperations(runs);
  const shown = filter ? groups[filter] : runs;
  const pausable = runs.filter((run) => controls(run).includes("pause"));
  const command = (run: OperationRun, action: JobRunControl) => {
    if (action === "cancel") setConfirm({ targets: [run], action });
    else void control([run], action);
  };
  return (
    <>
      <div className="grid grid-cols-3 divide-x rounded-2xl border bg-card">
        {GROUPS.map(([id, label, Icon]) => (
          <Button
            key={id}
            variant="ghost"
            aria-pressed={id === filter}
            className={cn(
              "h-auto min-w-0 flex-col items-start gap-1 rounded-xl px-3 py-4 text-left text-foreground whitespace-normal sm:px-6",
              id === filter && "bg-muted ring-2 ring-inset ring-primary",
            )}
            onClick={() => setFilter(filter === id ? null : id)}
          >
            <span className="flex items-center gap-2 text-xl font-semibold tabular-nums">
              <Icon
                className={
                  id === "problem"
                    ? "text-[var(--scry-danger-text)]"
                    : "text-[var(--scry-info-text)]"
                }
              />
              {groups[id].length}
            </span>
            <span className="max-w-full text-xs [overflow-wrap:anywhere] sm:text-sm">
              {t(label)}
            </span>
          </Button>
        ))}
      </div>
      {manager && <OperationSummary runs={runs} />}
      <div className="flex flex-wrap items-center gap-2">
        <h2 className="mr-auto font-semibold">{t("jobs.title")}</h2>
        <div className="flex rounded-xl border p-0.5">
          {(
            [
              [false, LayoutGrid, "operations.cards"],
              [true, List, "title.viewModePosterTable"],
            ] as const
          ).map(([list, Icon, key]) => (
            <Button
              key={key}
              size="icon"
              aria-label={t(key)}
              title={t(key)}
              aria-pressed={compact === list}
              variant={compact === list ? "default" : "ghost"}
              className={
                compact === list ? "ring-1 ring-foreground" : undefined
              }
              onClick={() => setCompact(list)}
            >
              <Icon />
            </Button>
          ))}
        </div>
        {pausable.length > 0 && (
          <Button
            disabled={busy !== null}
            variant="outline"
            onClick={() => setConfirm({ targets: pausable, action: "pause" })}
          >
            <Pause />
            {t("operations.pauseAll")}
          </Button>
        )}
      </div>
      {results.length > 0 && (
        <div
          role="status"
          className="flex items-start justify-between rounded-xl border bg-card p-3 text-sm"
        >
          <ul className="min-w-0">
            {results.map((result) => (
              <li
                key={result.id}
                className={
                  result.failed ? "text-[var(--scry-danger-text)]" : undefined
                }
              >
                {result.name} · {result.message}
              </li>
            ))}
          </ul>
          <Button
            variant="ghost"
            size="icon"
            aria-label={t("label.dismiss")}
            onClick={clearResults}
          >
            <X />
          </Button>
        </div>
      )}
      {!shown.length ? (
        <LoadState empty filtered={filter !== null} retry={retry} />
      ) : (
        <div
          className={cn(
            "grid min-w-0 grid-cols-1 gap-4",
            compact ? "gap-2" : "xl:grid-cols-2",
          )}
        >
          {shown.map((run) => {
            const actions = controls(run);
            return (
              <OperationCard
                key={run.id}
                run={run}
                compact={compact}
                busy={busy?.id === run.id ? busy.action : undefined}
              >
                {actions.length > 0
                  ? actions.map((action) => {
                      const [label, Icon] = ACTIONS[action];
                      return (
                        <Button
                          key={action}
                          disabled={busy !== null}
                          variant={action === "cancel" ? "ghost" : "outline"}
                          className="text-foreground"
                          onClick={() => command(run, action)}
                        >
                          <Icon />
                          {t(label)}
                        </Button>
                      );
                    })
                  : null}
              </OperationCard>
            );
          })}
        </div>
      )}
      {confirm && (
        <ConfirmDialog
          open
          title={t(
            confirm.action === "pause"
              ? "operations.pauseAll"
              : "operations.stop",
          )}
          description={t(
            confirm.action === "pause"
              ? "operations.confirmPause"
              : "operations.confirmStop",
          )}
          confirmLabel={t(
            confirm.action === "pause"
              ? "operations.pauseAll"
              : "operations.stop",
          )}
          confirmButtonVariant={
            confirm.action === "pause" ? "outline" : "destructive"
          }
          cancelLabel={t("label.cancel")}
          contentClassName="[overflow-wrap:anywhere] max-sm:[&_button]:min-h-11 max-sm:[&_button]:h-auto max-sm:[&_button]:whitespace-normal max-sm:[&_button]:shrink"
          onCancel={() => setConfirm(null)}
          onConfirm={() => {
            setConfirm(null);
            void control(confirm.targets, confirm.action);
          }}
        >
          <ul className="text-sm">
            {confirm.targets.map((run) => (
              <li key={run.id}>
                {jobRunDisplayName(run, t)} {run.worker}
              </li>
            ))}
          </ul>
        </ConfirmDialog>
      )}
    </>
  );
}

function DismissFailure({ id }: { id: string }) {
  const t = useTranslate();
  const client = useClient();
  const [state, setState] = useState<"busy" | "done" | null>(null);
  const [error, setError] = useState<unknown>(null);
  const dismiss = async () => {
    setState("busy");
    setError(null);
    const { error, data } = await client
      .mutation<{ dismissFailedJobRuns: number }>(
        dismissFailedJobRunsMutation,
        { ids: [id] },
      )
      .toPromise();
    if (error || data?.dismissFailedJobRuns == null) {
      setError(error ?? true);
      setState(null);
      return;
    }
    setState("done");
  };
  return state === "done" ? (
    <span role="status">{t("requests.status.dismissed")}</span>
  ) : (
    <>
      <Button
        variant="outline"
        disabled={!!state}
        onClick={() => void dismiss()}
      >
        {t("label.dismiss")}
      </Button>
      {error ? (
        <span role="alert">
          {jobRunErrorMessage(error, t, t("activity.jobs.controlFailed"))}
        </span>
      ) : null}
    </>
  );
}

// Only the refresh button subscribes to the shared provider. Progress
// updates must not re-render an entire page of completed jobs.
function HistoryRefresh({
  filter,
  reload,
}: {
  filter: ResultFilter;
  reload: () => void;
}) {
  const t = useTranslate();
  const { runs } = useJobRunToasts();
  const [changed, setChanged] = useState(false);
  useEffect(() => {
    if (
      runs.some((run) =>
        RESULT_STATUSES.some(
          (status) =>
            status === run.status && (filter === "ALL" || filter === status),
        ),
      )
    )
      setChanged(true);
  }, [filter, runs]);
  return changed ? (
    <Button
      variant="outline"
      onClick={() => {
        setChanged(false);
        reload();
      }}
    >
      {t("label.refresh")}
    </Button>
  ) : null;
}

function ResultsPage({
  filter,
  before,
  next,
  previous,
}: {
  filter: ResultFilter;
  before?: OperationCursor;
  next: (cursor: OperationCursor) => void;
  previous?: () => void;
}) {
  const t = useTranslate();
  const visible = useOperationsVisible();
  const statuses = filter === "ALL" ? RESULT_STATUSES : [filter];
  const [{ data, error, fetching }, refresh] = useQuery<{
    recentJobRuns: OperationPayload[];
  }>({
    query: operationHistoryQuery,
    variables: { limit: PAGE_SIZE + 1, filter: { statuses }, before },
    pause: !visible,
    requestPolicy: "network-only",
  });
  const reload = () => refresh({ requestPolicy: "network-only" });
  useEffect(() => {
    if (visible)
      return onWsReconnected(() => refresh({ requestPolicy: "network-only" }));
  }, [visible, refresh]);

  if (error || !data) return <LoadState error={error} retry={reload} />;
  const page = data.recentJobRuns
    .slice(0, PAGE_SIZE)
    .map(operationRun)
    .filter((run) => run !== null);
  const last = page.at(-1);
  return (
    <>
      {!before && visible && !fetching && (
        <HistoryRefresh filter={filter} reload={reload} />
      )}
      {page.length === 0 && <LoadState empty retry={reload} />}
      {page.map((run) => (
        <OperationCard key={run.id} run={run} history>
          {run.status === "FAILED" && run.longRunning ? (
            <DismissFailure id={run.id} />
          ) : null}
        </OperationCard>
      ))}
      <div className="flex flex-wrap justify-between gap-2">
        <Button
          variant="outline"
          disabled={!previous || fetching}
          onClick={previous}
        >
          <ChevronLeft />
          {t("mediaIssue.previousPage")}
        </Button>
        <Button
          variant="outline"
          disabled={!last || fetching || data.recentJobRuns.length <= PAGE_SIZE}
          onClick={() =>
            last && next({ id: last.id, startedAt: last.startedAt })
          }
        >
          {t("mediaIssue.nextPage")}
          <ChevronRight />
        </Button>
      </div>
    </>
  );
}

function OperationHistory() {
  const t = useTranslate();
  const [filter, setFilter] = useState<ResultFilter>("ALL");
  const [cursors, setCursors] = useState<OperationCursor[]>([]);
  // The page remounts on every turn, so focus moves to the list that stays.
  const list = useRef<HTMLDivElement>(null);
  const turn = (to: OperationCursor[]) => {
    setCursors(to);
    list.current?.focus();
  };
  return (
    <>
      <div className="flex flex-wrap gap-1">
        {(["ALL", ...RESULT_STATUSES] as const).map((status) => (
          <Button
            key={status}
            variant={filter === status ? "secondary" : "ghost"}
            aria-pressed={filter === status}
            className={cn(
              "text-foreground",
              filter === status && "underline underline-offset-4",
            )}
            onClick={() => {
              setFilter(status);
              setCursors([]);
            }}
          >
            {t(status === "ALL" ? "label.all" : JOB_RUN_STATUS_KEYS[status])}
          </Button>
        ))}
      </div>
      <div
        ref={list}
        role="region"
        tabIndex={-1}
        aria-labelledby="operation-results"
        className="space-y-4 outline-none"
      >
        <h2 id="operation-results" className="sr-only">
          {t("operations.results")}
        </h2>
        <ResultsPage
          key={`${filter}-${cursors.length}`}
          filter={filter}
          before={cursors.at(-1)}
          next={(cursor) => turn([...cursors, cursor])}
          previous={
            cursors.length ? () => turn(cursors.slice(0, -1)) : undefined
          }
        />
      </div>
    </>
  );
}

export function OperationsContainer({
  section,
}: {
  section: "operations" | "operationResults" | "operationServers";
}) {
  const t = useTranslate();
  const manager = hasAppPermission(
    useSessionUser(),
    APP_PERMISSIONS.manageSystemSettings,
  );
  return (
    <section className="mx-auto w-full min-w-0 max-w-[1280px] space-y-4 px-4 pb-12 pt-5 [overflow-wrap:anywhere] sm:px-6 max-sm:[&_button]:h-auto max-sm:[&_button]:min-h-11 max-sm:[&_button]:min-w-11 max-sm:[&_button]:max-w-full max-sm:[&_button]:whitespace-normal">
      <h1 className="sr-only">{t("operations.title")}</h1>
      <nav
        aria-label={t("operations.title")}
        className="flex justify-center border-b"
      >
        {(
          [
            [Play, "operations.now", "operations"],
            [ClipboardList, "operations.results", "operationResults"],
            [Server, "operations.serversTab", "operationServers"],
          ] as const
        ).map(
          ([Icon, label, id]) =>
            (manager || id === "operations") && (
              <Link
                key={label}
                aria-current={section === id ? "page" : undefined}
                to={`/system/${SYSTEM_SECTION_PATH[id]}`}
                className={cn(
                  "flex min-h-12 min-w-0 flex-1 flex-col items-center justify-center gap-1 rounded-t-xl border-b-2 border-transparent px-1 py-2 text-center sm:flex-none sm:flex-row sm:gap-2 text-sm font-semibold hover:bg-muted focus-visible:outline-2 focus-visible:outline-primary sm:px-5",
                  section === id && "border-primary bg-muted",
                )}
              >
                <Icon className="size-4 shrink-0" />
                {t(label)}
              </Link>
            ),
        )}
      </nav>
      {section === "operations" ? (
        <ActiveOperations manager={manager} />
      ) : !manager ? (
        <p role="alert">{t("status.permissionDenied")}</p>
      ) : section === "operationServers" ? (
        <OperationServers />
      ) : (
        <OperationHistory />
      )}
    </section>
  );
}
