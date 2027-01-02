import { useState, type ReactNode } from "react";
import {
  ChevronDown,
  Check,
  Clock,
  Layers,
  Server,
  WifiOff,
} from "lucide-react";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Progress } from "@/components/ui/progress";
import { useTranslate } from "@/lib/context/translate-context";
import { useUiDateTimeFormat } from "@/lib/context/ui-settings-context";
import { jobRunDisplayName } from "@/lib/i18n/native-jobs";
import { cn } from "@/lib/utils";
import {
  jobRunOutcomeText,
  jobRunPhaseKey,
  type JobRunControl,
} from "@/lib/utils/activity-jobs";
import { formatUiDateTime } from "@/lib/utils/date-format";
import {
  progressText,
  progressPercent,
  statusTone,
} from "@/lib/utils/job-progress";
import {
  operationMoving,
  operationRate,
  operationStatusKey,
  type OperationRun,
  type WorkItem,
} from "@/lib/utils/operation-runs";

const itemLabels = {
  OK: "jobs.status.completed",
  FAILED: "jobs.status.failed",
  SKIPPED: "intake.archive.skipped",
};

function RecentItems({ items }: { items: WorkItem[] }) {
  const t = useTranslate();
  return (
    <ul className="divide-y border-t text-sm">
      {items.map((item, index) => {
        const reason =
          item.errorCode &&
          (jobRunOutcomeText(
            { outcomeReason: item.errorCode, outcomeFacts: [] },
            t,
          ) ??
            item.errorCode);
        return (
          <li key={index} className="flex flex-wrap items-center gap-2 p-4">
            <div className="min-w-0 flex-[1_1_14rem]">
              <div className="font-medium">{item.name}</div>
              {item.before && (
                <div className="text-[var(--scry-text2)]">
                  {t("episodeMerge.before", { value: item.before })}
                </div>
              )}
              {item.after && (
                <div>{t("episodeMerge.after", { value: item.after })}</div>
              )}
              {reason && (
                <div className="text-[var(--scry-danger-text)]">{reason}</div>
              )}
            </div>
            <Badge
              className="max-w-full whitespace-normal text-foreground"
              tone={
                item.result === "FAILED"
                  ? "negative"
                  : item.result === "OK"
                    ? "positive"
                    : "neutral"
              }
            >
              {item.result === "OK" && <Check />}
              {t(itemLabels[item.result])}
            </Badge>
          </li>
        );
      })}
    </ul>
  );
}

export function OperationCard({
  run,
  compact = false,
  history = false,
  busy,
  children,
}: {
  run: OperationRun;
  compact?: boolean;
  history?: boolean;
  busy?: JobRunControl;
  children?: ReactNode;
}) {
  const t = useTranslate();
  const dateFormat = useUiDateTimeFormat();
  const time = (value: string) =>
    formatUiDateTime(value, dateFormat, { fallback: value });
  const [open, setOpen] = useState(false);
  const name = jobRunDisplayName(run, t);
  const work = run.externalWork;
  const items = work?.items ?? [];
  const progress = progressText(run, t);
  const percent = progressPercent(run);
  const rate = operationRate(run, t);
  const eta = run.progress.estimatedFinishAt;
  const phase = jobRunPhaseKey(run.progress.phase);
  const message =
    jobRunOutcomeText(run, t, time) ??
    run.errorText ??
    work?.message ??
    run.summaryText ??
    (phase ? t(phase) : null);
  const failureCount = work ? Number(work.failed) : 0;
  const status =
    busy === "pause" && run.status !== "PAUSED" && run.status !== "CANCELLING"
      ? "operations.pausing"
      : operationStatusKey(run.status);
  const expandable = items.length > (history ? 3 : 0);
  const hasFooter = Boolean(children) || expandable;
  return (
    <article
      className={cn(
        "flex min-w-0 flex-col rounded-2xl border bg-card text-sm [overflow-wrap:anywhere]",
        work?.noSignal && "border-[var(--scry-warning-border)]",
        run.status === "FAILED" && "border-[var(--scry-danger-border)]",
      )}
    >
      <div
        className={cn(
          "grid grid-cols-1 flex-1 content-start gap-3 p-4",
          compact && "gap-1.5 p-3",
          compact &&
            "lg:grid-cols-[minmax(0,1fr)_minmax(0,1fr)_minmax(0,1fr)] lg:items-center",
          history && "rounded-t-2xl bg-[var(--scry-soft)]",
        )}
      >
        <header className="flex min-w-0 flex-wrap items-start gap-2">
          {work ? (
            <Server className="mt-0.5 size-4" />
          ) : (
            <Layers className="mt-0.5 size-4" />
          )}
          <div className="min-w-0 flex-[1_1_9rem]">
            <h3 className="font-semibold">{name}</h3>
            <div className="mt-0.5 text-xs text-[var(--scry-text2)]">
              {run.worker ?? t("activity.jobs.runsInScryer")}
            </div>
            {history && (
              <time
                className="text-xs"
                dateTime={run.completedAt ?? run.startedAt}
              >
                {time(run.completedAt ?? run.startedAt)}
              </time>
            )}
          </div>
          <div className="flex max-w-full flex-wrap gap-1">
            <Badge
              tone={statusTone(run.status)}
              className="max-w-full whitespace-normal text-foreground"
            >
              {t(status)}
            </Badge>
            {work?.noSignal && (
              <Badge tone="warning">
                <WifiOff />
                {t("operations.noSignal")}
              </Badge>
            )}
          </div>
        </header>
        <div className="min-w-0 space-y-2">
          {(progress || percent !== null) && (
            <div className="flex items-baseline justify-between gap-2 font-semibold tabular-nums">
              <span className={cn(!compact && !history && "text-lg")}>
                {progress}
              </span>
              {percent !== null && <span>{Math.floor(percent)}%</span>}
            </div>
          )}
          {!history && run.status !== "QUEUED" && (
            <Progress
              className="h-2"
              aria-label={name}
              aria-valuenow={percent ?? undefined}
              value={percent}
              indeterminate={percent === null}
              indicatorClassName={cn(
                "bg-[var(--scry-info-text)]",
                // A still bar must not read as a percentage.
                percent === null &&
                  "motion-reduce:w-full motion-reduce:opacity-30",
                run.status === "PAUSED" && "bg-[var(--scry-muted)]",
                work?.noSignal && "bg-[var(--scry-warning-text)]",
                percent === null &&
                  (work?.noSignal || run.status === "PAUSED") &&
                  "animate-none opacity-0",
              )}
            />
          )}
          {message && (
            <p
              className={cn(
                (run.status === "FAILED" || run.errorText) &&
                  "text-[var(--scry-danger-text)]",
              )}
            >
              {message}
            </p>
          )}
          {(work?.pauseReason === "SCHEDULE" ||
            work?.pauseReason === "DRIVE_QUOTA") && (
            <p className="text-[var(--scry-warning-text)]">
              {t(
                work.pauseReason === "SCHEDULE"
                  ? "operations.waitingSchedule"
                  : "operations.waitingQuota",
              )}
            </p>
          )}
          {work?.noSignal && work.lastReportAt && (
            <p className="text-[var(--scry-warning-text)]">
              {t("operations.lastSignal", { value: time(work.lastReportAt) })}
            </p>
          )}
        </div>
        <div className="flex flex-wrap items-center justify-between gap-2 text-[var(--scry-text2)] tabular-nums empty:hidden">
          {rate && (
            <span>
              {t("operations.speed")}{" "}
              <strong className="text-foreground">{rate}</strong>
            </span>
          )}
          {eta && operationMoving(run) && (
            <span>
              <Clock className="mr-1 inline size-3.5" />
              {t("activity.jobs.finishesAt", { value: time(eta) })}
            </span>
          )}
          {failureCount > 0 && (
            <span className="font-medium text-[var(--scry-danger-text)]">
              {t("operations.errors", { count: failureCount })}
            </span>
          )}
        </div>
      </div>
      {hasFooter && (
        <div className="flex flex-wrap items-center gap-1 border-t px-3 py-2">
          {children}
          {expandable && (
            <Button
              variant="ghost"
              aria-expanded={open}
              className="ml-auto text-foreground"
              onClick={() => setOpen(!open)}
            >
              {t("operations.latest")} ({items.length})
              <ChevronDown className={open ? "rotate-180" : ""} />
            </Button>
          )}
        </div>
      )}
      {items.length > 0 && (history || open) && (
        <RecentItems items={history && !open ? items.slice(0, 3) : items} />
      )}
    </article>
  );
}
